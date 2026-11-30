//! Off-site backup target (S3-compatible: Cloudflare R2, AWS S3, Backblaze B2, MinIO).
//!
//! Storing backups off-site guarantees that even if an attacker gains root access
//! and wipes or encrypts the entire server, verified recovery snapshots remain
//! intact outside the host.
//!
//! Uses AWS Signature Version 4 (SigV4) over HTTPS with `UNSIGNED-PAYLOAD` so
//! large full-server archives can be streamed without buffering them in RAM.

use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};

use chrono::Utc;
use hmac::{Hmac, Mac};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;

use crate::{
    db,
    error::{AppError, AppResult},
    secrets::Secrets,
};

type HmacSha256 = Hmac<Sha256>;

const SETTING_KEY: &str = "backup.remote.s3";

/// AWS SigV4 URI encoding set (unreserved characters per RFC 3986, keeping `/`).
const AWS_PATH_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'/');

/// AWS SigV4 query parameter encoding set (encodes `/` as well).
const AWS_QUERY_ENCODE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// Persisted S3/R2 configuration (stored as JSON in `settings` with the secret
/// access key AES-256-GCM encrypted via [`Secrets`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredRemoteConfig {
    pub enabled: bool,
    pub provider: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub access_key_id: String,
    /// Encrypted via `Secrets::encrypt_str`.
    pub secret_access_key_enc: String,
    pub auto_upload: bool,
    pub prune_remote: bool,
    pub last_upload_at: Option<i64>,
    pub last_error: Option<String>,
}

/// Decrypted runtime S3/R2 configuration used to sign HTTP requests.
#[derive(Debug, Clone)]
pub struct RemoteConfig {
    pub enabled: bool,
    pub provider: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub auto_upload: bool,
    pub prune_remote: bool,
    pub last_upload_at: Option<i64>,
    pub last_error: Option<String>,
}

/// Safe public view returned to the Backup Center UI (never includes secret key).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicRemoteConfig {
    pub enabled: bool,
    pub provider: String,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub prefix: String,
    pub access_key_id: String,
    pub has_secret_key: bool,
    pub auto_upload: bool,
    pub prune_remote: bool,
    pub last_upload_at: Option<i64>,
    pub last_error: Option<String>,
}

impl Default for PublicRemoteConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: "r2".to_string(),
            endpoint: String::new(),
            region: "auto".to_string(),
            bucket: String::new(),
            prefix: "rast-backups".to_string(),
            access_key_id: String::new(),
            has_secret_key: false,
            auto_upload: true,
            prune_remote: true,
            last_upload_at: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRemoteRequest {
    pub enabled: bool,
    #[serde(default = "default_provider")]
    pub provider: String,
    pub endpoint: String,
    #[serde(default = "default_region")]
    pub region: String,
    pub bucket: String,
    #[serde(default)]
    pub prefix: String,
    pub access_key_id: String,
    /// Optional when updating: if omitted/empty and a secret is already saved,
    /// the existing encrypted secret is preserved.
    #[serde(default)]
    pub secret_access_key: Option<String>,
    #[serde(default = "default_true")]
    pub auto_upload: bool,
    #[serde(default = "default_true")]
    pub prune_remote: bool,
}

fn default_provider() -> String {
    "r2".to_string()
}

fn default_region() -> String {
    "auto".to_string()
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadResult {
    pub bucket: String,
    pub key: String,
    pub size_bytes: u64,
    pub etag: Option<String>,
}

impl RemoteConfig {
    pub fn to_public(&self) -> PublicRemoteConfig {
        PublicRemoteConfig {
            enabled: self.enabled,
            provider: self.provider.clone(),
            endpoint: self.endpoint.clone(),
            region: self.region.clone(),
            bucket: self.bucket.clone(),
            prefix: self.prefix.clone(),
            access_key_id: self.access_key_id.clone(),
            has_secret_key: !self.secret_access_key.is_empty(),
            auto_upload: self.auto_upload,
            prune_remote: self.prune_remote,
            last_upload_at: self.last_upload_at,
            last_error: self.last_error.clone(),
        }
    }

    pub fn object_key(&self, file_name: &str) -> String {
        let prefix = self.prefix.trim().trim_matches('/');
        let file = file_name.trim().trim_start_matches('/');
        if prefix.is_empty() {
            file.to_string()
        } else {
            format!("{prefix}/{file}")
        }
    }

    /// Load an ephemeral config from environment variables for bare-metal CLI
    /// disaster recovery (`RAST_S3_ENDPOINT`, `RAST_S3_BUCKET`, `RAST_S3_ACCESS_KEY`,
    /// `RAST_S3_SECRET_KEY`, optional `RAST_S3_REGION`, `RAST_S3_PREFIX`).
    pub fn from_env() -> Option<Self> {
        let endpoint = std::env::var("RAST_S3_ENDPOINT").ok()?.trim().to_string();
        let bucket = std::env::var("RAST_S3_BUCKET").ok()?.trim().to_string();
        let access_key_id = std::env::var("RAST_S3_ACCESS_KEY").ok()?.trim().to_string();
        let secret_access_key = std::env::var("RAST_S3_SECRET_KEY").ok()?.trim().to_string();
        if endpoint.is_empty()
            || bucket.is_empty()
            || access_key_id.is_empty()
            || secret_access_key.is_empty()
        {
            return None;
        }
        let region = std::env::var("RAST_S3_REGION")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "auto".to_string());
        let prefix = std::env::var("RAST_S3_PREFIX").unwrap_or_default();
        Some(Self {
            enabled: true,
            provider: "custom".to_string(),
            endpoint,
            region,
            bucket,
            prefix,
            access_key_id,
            secret_access_key,
            auto_upload: false,
            prune_remote: false,
            last_upload_at: None,
            last_error: None,
        })
    }
}

/// Load the stored remote config (if configured).
pub async fn load_stored(pool: &SqlitePool) -> Option<StoredRemoteConfig> {
    let raw = db::get_setting(pool, SETTING_KEY).await?;
    serde_json::from_str(&raw).ok()
}

/// Load the decrypted remote config using the server's `Secrets`.
pub async fn load(pool: &SqlitePool, secrets: &Secrets) -> Option<RemoteConfig> {
    let stored = load_stored(pool).await?;
    let secret = if stored.secret_access_key_enc.is_empty() {
        String::new()
    } else {
        secrets
            .decrypt_string(&stored.secret_access_key_enc)
            .unwrap_or_default()
    };
    Some(RemoteConfig {
        enabled: stored.enabled,
        provider: stored.provider,
        endpoint: stored.endpoint,
        region: stored.region,
        bucket: stored.bucket,
        prefix: stored.prefix,
        access_key_id: stored.access_key_id,
        secret_access_key: secret,
        auto_upload: stored.auto_upload,
        prune_remote: stored.prune_remote,
        last_upload_at: stored.last_upload_at,
        last_error: stored.last_error,
    })
}

/// Load the public (redacted) remote config for API responses.
pub async fn load_public(pool: &SqlitePool) -> PublicRemoteConfig {
    match load_stored(pool).await {
        Some(s) => PublicRemoteConfig {
            enabled: s.enabled,
            provider: s.provider,
            endpoint: s.endpoint,
            region: s.region,
            bucket: s.bucket,
            prefix: s.prefix,
            access_key_id: s.access_key_id,
            has_secret_key: !s.secret_access_key_enc.is_empty(),
            auto_upload: s.auto_upload,
            prune_remote: s.prune_remote,
            last_upload_at: s.last_upload_at,
            last_error: s.last_error,
        },
        None => PublicRemoteConfig::default(),
    }
}

/// Validate and save the remote S3/R2 configuration.
pub async fn save(
    pool: &SqlitePool,
    secrets: &Secrets,
    req: UpdateRemoteRequest,
) -> AppResult<PublicRemoteConfig> {
    let existing = load_stored(pool).await;
    let provider = match req.provider.trim().to_ascii_lowercase().as_str() {
        "r2" | "s3" | "b2" | "minio" | "custom" => req.provider.trim().to_ascii_lowercase(),
        _ => "custom".to_string(),
    };
    let endpoint = req.endpoint.trim().trim_end_matches('/').to_string();
    let region = {
        let r = req.region.trim();
        if r.is_empty() {
            "auto".to_string()
        } else {
            r.to_string()
        }
    };
    let bucket = req.bucket.trim().to_string();
    let prefix = req.prefix.trim().trim_matches('/').to_string();
    let access_key_id = req.access_key_id.trim().to_string();

    let secret_enc = match req
        .secret_access_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(new_secret) => secrets
            .encrypt_str(new_secret)
            .map_err(|e| AppError::internal(format!("cannot encrypt S3 secret key: {e}")))?,
        None => existing
            .as_ref()
            .map(|e| e.secret_access_key_enc.clone())
            .unwrap_or_default(),
    };

    if req.enabled {
        validate_endpoint(&endpoint)?;
        if bucket.is_empty()
            || !bucket
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_')
        {
            return Err(AppError::bad_request(
                "bucket name must contain only letters, digits, '.', '-' or '_'",
            ));
        }
        if access_key_id.is_empty() {
            return Err(AppError::bad_request("accessKeyId is required"));
        }
        if secret_enc.is_empty() {
            return Err(AppError::bad_request("secretAccessKey is required"));
        }
    } else if !endpoint.is_empty() {
        validate_endpoint(&endpoint)?;
    }

    let stored = StoredRemoteConfig {
        enabled: req.enabled,
        provider,
        endpoint,
        region,
        bucket,
        prefix,
        access_key_id,
        secret_access_key_enc: secret_enc,
        auto_upload: req.auto_upload,
        prune_remote: req.prune_remote,
        last_upload_at: existing.as_ref().and_then(|e| e.last_upload_at),
        last_error: None,
    };
    let raw = serde_json::to_string(&stored)
        .map_err(|e| AppError::internal(format!("cannot serialise remote config: {e}")))?;
    db::set_setting(pool, SETTING_KEY, &raw).await?;
    Ok(load_public(pool).await)
}

/// Update `last_upload_at` / `last_error` metadata on the stored config.
pub async fn record_status(pool: &SqlitePool, ok: bool, error: Option<String>) {
    let Some(mut stored) = load_stored(pool).await else {
        return;
    };
    if ok {
        stored.last_upload_at = Some(db::now_ms());
        stored.last_error = None;
    } else {
        stored.last_error = error;
    }
    if let Ok(raw) = serde_json::to_string(&stored) {
        let _ = db::set_setting(pool, SETTING_KEY, &raw).await;
    }
}

fn validate_endpoint(endpoint: &str) -> AppResult<()> {
    if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
        return Err(AppError::bad_request(
            "endpoint must start with https:// (or http:// for local MinIO)",
        ));
    }
    let after_scheme = endpoint
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    if after_scheme.is_empty() || after_scheme.contains(char::is_whitespace) {
        return Err(AppError::bad_request("endpoint URL is invalid"));
    }
    Ok(())
}

fn parse_host_and_base_path(endpoint: &str) -> AppResult<(String, String)> {
    let (_scheme, rest) = endpoint
        .split_once("://")
        .ok_or_else(|| AppError::bad_request("invalid S3 endpoint URL"))?;
    let (host, base_path) = match rest.split_once('/') {
        Some((h, p)) => (h.to_string(), format!("/{}", p.trim_matches('/'))),
        None => (rest.to_string(), String::new()),
    };
    if host.is_empty() {
        return Err(AppError::bad_request("S3 endpoint host is empty"));
    }
    Ok((host, base_path))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key size");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Produce AWS Signature Version 4 headers for path-style S3/R2 requests.
pub fn sign_v4(
    cfg: &RemoteConfig,
    method: &str,
    canonical_uri: &str,
    query_params: &[(&str, &str)],
    payload_hash: &str,
    now: chrono::DateTime<Utc>,
) -> AppResult<(String, Vec<(String, String)>)> {
    let (host, base_path) = parse_host_and_base_path(&cfg.endpoint)?;
    let full_path = if base_path.is_empty() {
        canonical_uri.to_string()
    } else {
        format!("{base_path}{canonical_uri}")
    };
    let encoded_uri = utf8_percent_encode(&full_path, AWS_PATH_ENCODE).to_string();

    let mut sorted_q: Vec<(String, String)> = query_params
        .iter()
        .map(|(k, v)| {
            (
                utf8_percent_encode(k, AWS_QUERY_ENCODE).to_string(),
                utf8_percent_encode(v, AWS_QUERY_ENCODE).to_string(),
            )
        })
        .collect();
    sorted_q.sort();
    let canonical_query = sorted_q
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let region = if cfg.region.trim().is_empty() {
        "auto"
    } else {
        cfg.region.trim()
    };

    let canonical_headers =
        format!("host:{host}\nx-amz-content-sha256:{payload_hash}\nx-amz-date:{amz_date}\n");
    let signed_headers = "host;x-amz-content-sha256;x-amz-date";
    let canonical_request = format!(
        "{method}\n{encoded_uri}\n{canonical_query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
    );

    let scope = format!("{date_stamp}/{region}/s3/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(
        format!("AWS4{}", cfg.secret_access_key).as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, b"s3");
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let auth = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        cfg.access_key_id
    );

    let scheme = cfg
        .endpoint
        .split_once("://")
        .map(|(s, _)| s)
        .unwrap_or("https");
    let url = if canonical_query.is_empty() {
        format!("{scheme}://{host}{encoded_uri}")
    } else {
        format!("{scheme}://{host}{encoded_uri}?{canonical_query}")
    };

    let headers = vec![
        ("Host".to_string(), host),
        ("x-amz-date".to_string(), amz_date),
        ("x-amz-content-sha256".to_string(), payload_hash.to_string()),
        ("Authorization".to_string(), auth),
    ];
    Ok((url, headers))
}

fn s3_agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

/// Test connectivity & permissions against the configured S3/R2 bucket.
pub async fn test_connection(cfg: &RemoteConfig) -> AppResult<serde_json::Value> {
    let cfg = cfg.clone();
    tokio::task::spawn_blocking(move || test_connection_blocking(&cfg))
        .await
        .map_err(|e| AppError::internal(format!("remote test task failed: {e}")))?
}

fn test_connection_blocking(cfg: &RemoteConfig) -> AppResult<serde_json::Value> {
    let empty_hash = sha256_hex(b"");
    let uri = format!("/{}", cfg.bucket);
    let (url, headers) = sign_v4(
        cfg,
        "GET",
        &uri,
        &[("list-type", "2"), ("max-keys", "1")],
        &empty_hash,
        Utc::now(),
    )?;
    let agent = s3_agent(Duration::from_secs(20));
    let mut req = agent.get(&url);
    for (k, v) in headers {
        req = req.header(&k, &v);
    }
    let mut resp = req
        .call()
        .map_err(|e| AppError::bad_request(format!("cannot reach S3/R2 endpoint: {e}")))?;
    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        Ok(serde_json::json!({
            "ok": true,
            "status": status,
            "bucket": cfg.bucket,
            "endpoint": cfg.endpoint,
            "region": cfg.region,
            "detail": format!("Connected to bucket \"{}\" via {}", cfg.bucket, cfg.endpoint),
        }))
    } else {
        let body = resp.body_mut().read_to_string().unwrap_or_default();
        let snippet = body.chars().take(240).collect::<String>();
        Err(AppError::bad_request(format!(
            "S3/R2 rejected test request (HTTP {status}): {}",
            snippet.trim()
        )))
    }
}

/// Stream a backup archive from disk to S3/R2 using PUT with `UNSIGNED-PAYLOAD`.
pub async fn upload_file(
    cfg: &RemoteConfig,
    local_path: &Path,
    file_name: &str,
) -> AppResult<UploadResult> {
    let cfg = cfg.clone();
    let local_path = local_path.to_path_buf();
    let file_name = file_name.to_string();
    tokio::task::spawn_blocking(move || upload_file_blocking(&cfg, &local_path, &file_name))
        .await
        .map_err(|e| AppError::internal(format!("remote upload task failed: {e}")))?
}

fn upload_file_blocking(
    cfg: &RemoteConfig,
    local_path: &Path,
    file_name: &str,
) -> AppResult<UploadResult> {
    let file = File::open(local_path)
        .map_err(|e| AppError::internal(format!("cannot open archive for upload: {e}")))?;
    let size_bytes = file.metadata()?.len();
    let key = cfg.object_key(file_name);
    let uri = format!("/{}/{}", cfg.bucket, key);
    let (url, headers) = sign_v4(cfg, "PUT", &uri, &[], "UNSIGNED-PAYLOAD", Utc::now())?;

    let agent = s3_agent(Duration::from_secs(3600));
    let mut req = agent
        .put(&url)
        .header("Content-Type", "application/gzip")
        .header("Content-Length", &size_bytes.to_string());
    for (k, v) in headers {
        req = req.header(&k, &v);
    }
    let body = ureq::SendBody::from_owned_reader(file);
    let mut resp = req
        .send(body)
        .map_err(|e| AppError::internal(format!("S3/R2 upload failed: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let err_body = resp.body_mut().read_to_string().unwrap_or_default();
        return Err(AppError::internal(format!(
            "S3/R2 upload returned HTTP {status}: {}",
            err_body.chars().take(240).collect::<String>().trim()
        )));
    }
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim_matches('"').to_string());
    Ok(UploadResult {
        bucket: cfg.bucket.clone(),
        key,
        size_bytes,
        etag,
    })
}

/// Delete an object from S3/R2 (used when pruning expired backups).
pub async fn delete_object(cfg: &RemoteConfig, file_name: &str) -> AppResult<()> {
    let cfg = cfg.clone();
    let file_name = file_name.to_string();
    tokio::task::spawn_blocking(move || delete_object_blocking(&cfg, &file_name))
        .await
        .map_err(|e| AppError::internal(format!("remote delete task failed: {e}")))?
}

fn delete_object_blocking(cfg: &RemoteConfig, file_name: &str) -> AppResult<()> {
    let empty_hash = sha256_hex(b"");
    let key = cfg.object_key(file_name);
    let uri = format!("/{}/{}", cfg.bucket, key);
    let (url, headers) = sign_v4(cfg, "DELETE", &uri, &[], &empty_hash, Utc::now())?;

    let agent = s3_agent(Duration::from_secs(30));
    let mut req = agent.delete(&url);
    for (k, v) in headers {
        req = req.header(&k, &v);
    }
    let resp = req
        .call()
        .map_err(|e| AppError::internal(format!("S3/R2 delete failed: {e}")))?;
    let status = resp.status().as_u16();
    if (200..300).contains(&status) || status == 404 {
        Ok(())
    } else {
        Err(AppError::internal(format!(
            "S3/R2 delete returned HTTP {status}"
        )))
    }
}

/// Download a backup archive from S3/R2 directly to `dest_path` (for bare-metal
/// disaster recovery via `sudo rast restore --from-s3 <name> --system --yes`).
pub async fn download_object(
    cfg: &RemoteConfig,
    file_or_key: &str,
    dest_path: &Path,
) -> AppResult<u64> {
    let cfg = cfg.clone();
    let file_or_key = file_or_key.to_string();
    let dest_path = dest_path.to_path_buf();
    tokio::task::spawn_blocking(move || download_object_blocking(&cfg, &file_or_key, &dest_path))
        .await
        .map_err(|e| AppError::internal(format!("remote download task failed: {e}")))?
}

fn download_object_blocking(
    cfg: &RemoteConfig,
    file_or_key: &str,
    dest_path: &Path,
) -> AppResult<u64> {
    let empty_hash = sha256_hex(b"");
    let key = if file_or_key.contains('/') {
        file_or_key.trim_start_matches('/').to_string()
    } else {
        cfg.object_key(file_or_key)
    };
    let uri = format!("/{}/{}", cfg.bucket, key);
    let (url, headers) = sign_v4(cfg, "GET", &uri, &[], &empty_hash, Utc::now())?;

    let agent = s3_agent(Duration::from_secs(3600));
    let mut req = agent.get(&url);
    for (k, v) in headers {
        req = req.header(&k, &v);
    }
    let mut resp = req
        .call()
        .map_err(|e| AppError::internal(format!("S3/R2 download failed: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let err_body = resp.body_mut().read_to_string().unwrap_or_default();
        return Err(AppError::internal(format!(
            "S3/R2 download returned HTTP {status}: {}",
            err_body.chars().take(240).collect::<String>().trim()
        )));
    }
    let mut reader = resp.body_mut().as_reader();
    let mut out = File::create(dest_path)?;
    let mut buf = [0u8; 64 * 1024];
    let mut written = 0u64;
    loop {
        let n = reader.read(&mut buf).map_err(io::Error::other)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        written += n as u64;
    }
    out.sync_all().ok();
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn sigv4_signs_deterministic_authorization_header() {
        let cfg = RemoteConfig {
            enabled: true,
            provider: "r2".into(),
            endpoint: "https://acct123.r2.cloudflarestorage.com".into(),
            region: "auto".into(),
            bucket: "my-backups".into(),
            prefix: "prod".into(),
            access_key_id: "AKIAEXAMPLE".into(),
            secret_access_key: "SECRETEXAMPLE".into(),
            auto_upload: true,
            prune_remote: true,
            last_upload_at: None,
            last_error: None,
        };
        let dt = Utc.with_ymd_and_hms(2026, 11, 30, 12, 0, 0).unwrap();
        let (url, headers) = sign_v4(
            &cfg,
            "PUT",
            "/my-backups/prod/rast-test.tar.gz",
            &[],
            "UNSIGNED-PAYLOAD",
            dt,
        )
        .unwrap();
        assert_eq!(
            url,
            "https://acct123.r2.cloudflarestorage.com/my-backups/prod/rast-test.tar.gz"
        );
        let auth = headers
            .iter()
            .find(|(k, _)| k == "Authorization")
            .map(|(_, v)| v.as_str())
            .unwrap();
        assert!(auth.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE/20261130/auto/s3/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature="
        ));
        assert_eq!(auth.rsplit('=').next().unwrap().len(), 64);
    }

    #[test]
    fn object_key_joins_prefix_cleanly() {
        let mut cfg = RemoteConfig {
            enabled: true,
            provider: "r2".into(),
            endpoint: "https://example.com".into(),
            region: "auto".into(),
            bucket: "b".into(),
            prefix: "/server-1/".into(),
            access_key_id: "a".into(),
            secret_access_key: "s".into(),
            auto_upload: true,
            prune_remote: true,
            last_upload_at: None,
            last_error: None,
        };
        assert_eq!(cfg.object_key("a.tar.gz"), "server-1/a.tar.gz");
        cfg.prefix = String::new();
        assert_eq!(cfg.object_key("a.tar.gz"), "a.tar.gz");
    }
}
