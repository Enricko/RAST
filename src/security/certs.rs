//! SSL/TLS certificates of the server's domains: found in RAST's own
//! address and the web server / tunnel configuration ([`detect`]) or added by
//! an administrator, checked with a TLS handshake ([`inspect`]) every
//! [`CHECK_EVERY`], with a notification for administrators when one is about
//! to expire, has expired or cannot be checked.
//!
//! The handshake accepts any certificate so even an expired or self-signed
//! one can be read; whether browsers trust it is recorded beside it.
//!
//! Kept in `settings` (no schema change): the added domains, the hidden
//! detected ones, the warning threshold, the last results and what
//! administrators were told.

use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, OnceLock,
    },
    time::Duration,
};

use futures::StreamExt;
use rustls::{
    client::{
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        WebPkiServerVerifier,
    },
    pki_types::{CertificateDer, ServerName, UnixTime},
    CertificateError, DigitallySignedStruct, SignatureScheme,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    config::Config,
    db,
    error::{AppError, AppResult},
    notifications::{self, NewNotification},
    state::AppState,
};

/// How often every certificate is checked.
pub const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// The first look after RAST starts (when the last check is old enough).
const FIRST_CHECK: Duration = Duration::from_secs(120);
/// Connect + handshake, per domain.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Domains checked at the same time.
const PARALLEL: usize = 8;
/// Most domains watched.
pub const MAX_TARGETS: usize = 200;
/// Default "expires soon" threshold, in days.
pub const DEFAULT_WARN_DAYS: i64 = 14;
/// "Expires very soon", in days.
pub const CRITICAL_DAYS: i64 = 3;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Names listed per certificate.
const MAX_NAMES: usize = 50;

const CUSTOM: &str = "security.certs.custom";
const HIDDEN: &str = "security.certs.hidden";
const WARN_DAYS: &str = "security.certs.warnDays";
const RESULTS: &str = "security.certs.results";
const NOTIFIED: &str = "security.certs.notified";

/// A domain added by an administrator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Custom {
    pub host: String,
    pub port: u16,
    #[serde(default)]
    pub added_at: i64,
    #[serde(default)]
    pub added_by: String,
}

/// What one check found.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CertResult {
    pub checked_at: i64,
    /// The address the check connected to.
    pub address: Option<String>,
    /// No certificate could be read (connection or handshake failed).
    pub error: Option<String>,
    /// Browsers would accept it for this name.
    pub trusted: bool,
    pub trust_error: Option<String>,
    pub subject: Option<String>,
    pub issuer: Option<String>,
    pub not_before: Option<i64>,
    pub not_after: Option<i64>,
    pub names: Vec<String>,
    pub names_more: usize,
    pub serial: Option<String>,
    /// SHA-256 of the certificate, `AB:CD:…`.
    pub fingerprint: Option<String>,
    pub protocol: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Results {
    checked_at: i64,
    items: BTreeMap<String, CertResult>,
}

/// What administrators were told about one domain.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Told {
    /// `warning` | `critical` | `expired`, for the certificate ending at
    /// `expiry_for`.
    expiry: Option<String>,
    expiry_for: Option<i64>,
    /// `error` | `untrusted`.
    problem: Option<String>,
    /// Checks in a row that could not read a certificate.
    failures: u32,
}

/// A domain to check, with where it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub host: String,
    pub port: u16,
    pub sources: Vec<String>,
    pub custom: bool,
}

impl Target {
    fn key(&self) -> String {
        key(&self.host, self.port)
    }
}

fn key(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

async fn load<T: DeserializeOwned + Default>(state: &AppState, name: &str) -> T {
    db::get_setting(&state.db, name)
        .await
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

async fn save<T: Serialize>(state: &AppState, name: &str, value: &T) -> AppResult<()> {
    let raw = serde_json::to_string(value)
        .map_err(|e| AppError::internal(format!("cannot store {name}: {e}")))?;
    db::set_setting(&state.db, name, &raw).await
}

pub async fn warn_days(state: &AppState) -> i64 {
    db::get_setting(&state.db, WARN_DAYS)
        .await
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .unwrap_or(DEFAULT_WARN_DAYS)
        .clamp(1, 90)
}

/// One lock for every change to the lists and results.
fn edits() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

static CHECKING: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

/// A DNS name a certificate can be checked for (no wildcards, at least one
/// dot, not `localhost`).
pub fn valid_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 || !host.contains('.') {
        return false;
    }
    if host.parse::<IpAddr>().is_ok() {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    }) && !host.ends_with(".local")
        && !host.ends_with(".localhost")
}

/// `https://Example.com:8443/path` / `example.com` / `[::1]:443` → (host,
/// port). IP addresses are allowed here (added by hand).
pub fn parse_address(raw: &str, port: Option<u16>) -> Result<(String, u16), String> {
    let mut text = raw.trim().to_ascii_lowercase();
    for scheme in ["https://", "http://", "tls://"] {
        if let Some(rest) = text.strip_prefix(scheme) {
            text = rest.to_string();
        }
    }
    let text = text.split(['/', '?', '#']).next().unwrap_or("").to_string();
    let text = text.rsplit('@').next().unwrap_or("").to_string();
    let (host, found_port) = if let Some(rest) = text.strip_prefix('[') {
        let (host, after) = rest
            .split_once(']')
            .ok_or_else(|| "an IPv6 address goes in [brackets]".to_string())?;
        let port = after.strip_prefix(':').map(str::to_string);
        (host.to_string(), port)
    } else if text.matches(':').count() == 1 {
        let (host, port) = text.split_once(':').unwrap_or((text.as_str(), ""));
        (host.to_string(), Some(port.to_string()))
    } else {
        (text.clone(), None)
    };
    let host = host.trim_end_matches('.').to_string();
    let port = match (port, found_port) {
        (Some(port), _) => port,
        (None, Some(text)) => text
            .parse::<u16>()
            .map_err(|_| format!("{text:?} is not a port"))?,
        (None, None) => 443,
    };
    if port == 0 {
        return Err("the port goes from 1 to 65535".into());
    }
    if host.parse::<IpAddr>().is_err() && !valid_host(&host) {
        return Err(format!("{host:?} is not a domain name"));
    }
    Ok((host, port))
}

// ---------------------------------------------------------------------------
// Finding the server's domains
// ---------------------------------------------------------------------------

/// Domains found on this server: RAST's own address and the TLS sites of
/// Cloudflare Tunnel, nginx, Apache and Caddy. Each with where it was found.
pub fn detect(cfg: &Config) -> Vec<(String, u16, String)> {
    let mut found: Vec<(String, u16, String)> = Vec::new();
    let mut add = |host: &str, port: u16, source: &str| {
        let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if valid_host(&host)
            && !found
                .iter()
                .any(|(h, p, s)| h == &host && *p == port && s == source)
        {
            found.push((host, port, source.to_string()));
        }
    };
    if let Some(url) = cfg.public_url.as_deref() {
        if url.starts_with("https://") {
            if let Ok((host, port)) = parse_address(url, None) {
                add(&host, port, "RAST address");
            }
        }
    }
    for path in [
        "/etc/cloudflared/config.yml",
        "/etc/cloudflared/config.yaml",
    ] {
        if let Ok(text) = std::fs::read_to_string(path) {
            for host in cloudflared_hosts(&text) {
                add(&host, 443, "Cloudflare Tunnel");
            }
        }
    }
    for dir in ["/etc/nginx/sites-enabled", "/etc/nginx/conf.d"] {
        for text in read_dir_files(Path::new(dir)) {
            for host in nginx_hosts(&text) {
                add(&host, 443, "nginx");
            }
        }
    }
    for dir in ["/etc/apache2/sites-enabled", "/etc/httpd/conf.d"] {
        for text in read_dir_files(Path::new(dir)) {
            for host in apache_hosts(&text) {
                add(&host, 443, "Apache");
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string("/etc/caddy/Caddyfile") {
        for (host, port) in caddy_hosts(&text) {
            add(&host, port, "Caddy");
        }
    }
    found
}

fn read_dir_files(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten().take(200) {
        let path = entry.path();
        let small =
            std::fs::metadata(&path).is_ok_and(|meta| meta.is_file() && meta.len() < 1_000_000);
        if small {
            if let Ok(text) = std::fs::read_to_string(&path) {
                out.push(text);
            }
        }
    }
    out
}

fn without_comments(text: &str) -> String {
    text.lines()
        .map(|line| line.split('#').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `- hostname: example.com` lines of a cloudflared config.
pub fn cloudflared_hosts(text: &str) -> Vec<String> {
    without_comments(text)
        .lines()
        .filter_map(|line| {
            let line = line.trim().trim_start_matches('-').trim();
            let value = line.strip_prefix("hostname:")?;
            Some(
                value
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .to_string(),
            )
        })
        .filter(|host| !host.is_empty())
        .collect()
}

/// `server_name` values of an nginx file that serves TLS.
pub fn nginx_hosts(text: &str) -> Vec<String> {
    let text = without_comments(text);
    let tls = text.contains("ssl_certificate")
        || text.lines().any(|line| {
            line.trim_start().starts_with("listen")
                && (line.contains("443") || line.contains(" ssl"))
        });
    if !tls {
        return Vec::new();
    }
    let mut out = Vec::new();
    for statement in text.split(';') {
        let statement = statement.trim();
        let Some(rest) = statement
            .rsplit(['{', '}', '\n'])
            .next()
            .map(str::trim)
            .and_then(|s| s.strip_prefix("server_name"))
        else {
            continue;
        };
        out.extend(rest.split_whitespace().map(str::to_string));
    }
    out
}

/// `ServerName` / `ServerAlias` values of an Apache file that serves TLS.
pub fn apache_hosts(text: &str) -> Vec<String> {
    let text = without_comments(text);
    if !(text.contains(":443") || text.contains("SSLEngine")) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for line in text.lines() {
        let mut words = line.split_whitespace();
        match words.next() {
            Some(word)
                if word.eq_ignore_ascii_case("ServerName")
                    || word.eq_ignore_ascii_case("ServerAlias") =>
            {
                out.extend(words.map(|w| w.split(':').next().unwrap_or(w).to_string()));
            }
            _ => {}
        }
    }
    out
}

/// Site addresses of a Caddyfile (Caddy serves them over HTTPS).
pub fn caddy_hosts(text: &str) -> Vec<(String, u16)> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    for line in without_comments(text).lines() {
        let trimmed = line.trim();
        if depth == 0 && trimmed.ends_with('{') && !trimmed.starts_with('(') {
            let head = trimmed.trim_end_matches('{');
            for address in head
                .split([',', ' '])
                .map(str::trim)
                .filter(|a| !a.is_empty())
            {
                if address.starts_with("http://") || address.starts_with(':') {
                    continue;
                }
                if let Ok((host, port)) = parse_address(address, None) {
                    if valid_host(&host) {
                        out.push((host, port));
                    }
                }
            }
        }
        depth += trimmed.matches('{').count() as i32;
        depth -= trimmed.matches('}').count() as i32;
        depth = depth.max(0);
    }
    out
}

/// Every domain to check, and the hidden detected ones.
pub async fn targets(state: &AppState) -> (Vec<Target>, Vec<Target>) {
    let cfg = state.config.clone();
    let detected = tokio::task::spawn_blocking(move || detect(&cfg))
        .await
        .unwrap_or_default();
    let custom: Vec<Custom> = load(state, CUSTOM).await;
    let hidden: BTreeSet<String> = load(state, HIDDEN).await;
    let mut all: Vec<Target> = Vec::new();
    let mut put = |host: &str, port: u16, source: &str, custom: bool| {
        if let Some(known) = all.iter_mut().find(|t| t.host == host && t.port == port) {
            if !known.sources.iter().any(|s| s == source) {
                known.sources.push(source.to_string());
            }
            known.custom |= custom;
            return;
        }
        all.push(Target {
            host: host.to_string(),
            port,
            sources: vec![source.to_string()],
            custom,
        });
    };
    for entry in &custom {
        put(&entry.host, entry.port, "Added by hand", true);
    }
    for (host, port, source) in &detected {
        put(host, *port, source, false);
    }
    all.truncate(MAX_TARGETS);
    all.into_iter()
        .partition(|target| target.custom || !hidden.contains(&target.key()))
}

// ---------------------------------------------------------------------------
// Checking one domain
// ---------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Seen {
    cert: Option<Vec<u8>>,
    verdict: Option<Result<(), String>>,
}

/// Accepts every certificate after asking the normal verifier what it thinks,
/// so the check can read expired and self-signed ones too.
#[derive(Debug)]
struct Recorder {
    inner: Arc<WebPkiServerVerifier>,
    seen: std::sync::Mutex<Seen>,
}

impl Recorder {
    fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
        self.seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl ServerCertVerifier for Recorder {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let verdict = self
            .inner
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
            .map(|_| ())
            .map_err(|error| trust_message(&error));
        let mut seen = self.seen();
        seen.cert = Some(end_entity.as_ref().to_vec());
        seen.verdict = Some(verdict);
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

fn trust_message(error: &rustls::Error) -> String {
    match error {
        rustls::Error::InvalidCertificate(cert) => match cert {
            CertificateError::Expired | CertificateError::ExpiredContext { .. } => {
                "The certificate has expired".into()
            }
            CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
                "The certificate is not valid yet".into()
            }
            CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
                "The certificate is for other names".into()
            }
            CertificateError::UnknownIssuer => {
                "Issued by an authority browsers do not know (self-signed or a private CA)".into()
            }
            CertificateError::Revoked => "The certificate was revoked".into(),
            other => format!("Browsers would reject it: {other:?}"),
        },
        other => other.to_string(),
    }
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Check one domain's certificate (`roots`: the authorities to trust;
/// browsers' list in production).
pub async fn inspect_with(host: &str, port: u16, roots: Arc<rustls::RootCertStore>) -> CertResult {
    let checked_at = db::now_ms();
    let outcome = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(host, port, roots)).await;
    let mut result = match outcome {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => CertResult {
            error: Some(error),
            ..CertResult::default()
        },
        Err(_) => CertResult {
            error: Some(format!(
                "No answer within {} seconds",
                HANDSHAKE_TIMEOUT.as_secs()
            )),
            ..CertResult::default()
        },
    };
    result.checked_at = checked_at;
    result
}

/// [`inspect_with`] trusting the authorities browsers trust.
pub async fn inspect(host: &str, port: u16) -> CertResult {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    inspect_with(host, port, Arc::new(roots)).await
}

async fn handshake(
    host: &str,
    port: u16,
    roots: Arc<rustls::RootCertStore>,
) -> Result<CertResult, String> {
    let name: ServerName<'static> = match host.parse::<IpAddr>() {
        Ok(ip) => ServerName::IpAddress(ip.into()),
        Err(_) => ServerName::try_from(host.to_string())
            .map_err(|_| format!("{host} is not a host name"))?,
    };
    let tcp = tokio::net::TcpStream::connect((host, port))
        .await
        .map_err(|e| format!("Cannot connect: {e}"))?;
    let address = tcp.peer_addr().ok().map(|addr| addr.ip().to_string());
    let inner = WebPkiServerVerifier::builder_with_provider(roots, provider())
        .build()
        .map_err(|e| e.to_string())?;
    let recorder = Arc::new(Recorder {
        inner,
        seen: std::sync::Mutex::new(Seen::default()),
    });
    let config = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(recorder.clone())
        .with_no_client_auth();
    let connected = tokio_rustls::TlsConnector::from(Arc::new(config))
        .connect(name, tcp)
        .await;
    let seen = std::mem::take(&mut *recorder.seen());
    let Some(der) = seen.cert else {
        return Err(match connected {
            Err(error) => format!("TLS handshake failed: {error}"),
            Ok(_) => "The server sent no certificate".into(),
        });
    };
    let mut result = describe(&der);
    result.address = address;
    match seen.verdict {
        Some(Ok(())) => result.trusted = true,
        Some(Err(why)) => result.trust_error = Some(why),
        None => result.trust_error = Some("The certificate was not checked".into()),
    }
    if let Ok(stream) = &connected {
        result.protocol = stream.get_ref().1.protocol_version().map(|v| match v {
            rustls::ProtocolVersion::TLSv1_3 => "TLS 1.3".to_string(),
            rustls::ProtocolVersion::TLSv1_2 => "TLS 1.2".to_string(),
            other => format!("{other:?}"),
        });
    }
    Ok(result)
}

/// Read a DER certificate's names, issuer and dates.
pub fn describe(der: &[u8]) -> CertResult {
    let fingerprint = Sha256::digest(der)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let mut out = CertResult {
        fingerprint: Some(fingerprint),
        ..CertResult::default()
    };
    let cert = match x509_parser::parse_x509_certificate(der) {
        Ok((_, cert)) => cert,
        Err(error) => {
            out.error = Some(format!("Cannot read the certificate: {error}"));
            return out;
        }
    };
    let validity = cert.validity();
    out.not_before = Some(validity.not_before.timestamp() * 1000);
    out.not_after = Some(validity.not_after.timestamp() * 1000);
    out.subject = first_value(cert.subject().iter_common_name());
    let org = first_value(cert.issuer().iter_organization());
    let common = first_value(cert.issuer().iter_common_name());
    out.issuer = match (org, common) {
        (Some(org), Some(common)) if org != common => Some(format!("{org} ({common})")),
        (Some(org), _) => Some(org),
        (None, common) => common,
    };
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        let mut names = Vec::new();
        for name in &san.value.general_names {
            match name {
                x509_parser::extensions::GeneralName::DNSName(dns) => names.push(dns.to_string()),
                x509_parser::extensions::GeneralName::IPAddress(bytes) => {
                    let ip = match bytes.len() {
                        4 => <[u8; 4]>::try_from(*bytes)
                            .ok()
                            .map(|b| IpAddr::from(b).to_string()),
                        16 => <[u8; 16]>::try_from(*bytes)
                            .ok()
                            .map(|b| IpAddr::from(b).to_string()),
                        _ => None,
                    };
                    names.extend(ip);
                }
                _ => {}
            }
        }
        out.names_more = names.len().saturating_sub(MAX_NAMES);
        names.truncate(MAX_NAMES);
        out.names = names;
    }
    out.serial = Some(cert.raw_serial_as_string().to_ascii_uppercase());
    out
}

fn first_value<'a, 'b: 'a>(
    mut values: impl Iterator<Item = &'a x509_parser::x509::AttributeTypeAndValue<'b>>,
) -> Option<String> {
    values
        .next()
        .and_then(|v| v.as_str().ok())
        .map(str::to_string)
}

// ---------------------------------------------------------------------------
// Status
// ---------------------------------------------------------------------------

/// `pending` | `error` | `expired` | `untrusted` | `critical` | `warning` | `ok`.
pub fn status(result: Option<&CertResult>, now: i64, warn_days: i64) -> &'static str {
    let Some(result) = result else {
        return "pending";
    };
    if result.error.is_some() {
        return "error";
    }
    let Some(not_after) = result.not_after else {
        return "error";
    };
    if not_after <= now {
        return "expired";
    }
    if !result.trusted {
        return "untrusted";
    }
    let days = days_left(not_after, now);
    if days <= CRITICAL_DAYS {
        "critical"
    } else if days <= warn_days {
        "warning"
    } else {
        "ok"
    }
}

/// Whole days until `not_after` (negative once expired).
pub fn days_left(not_after: i64, now: i64) -> i64 {
    (not_after - now).div_euclid(DAY_MS)
}

fn severity(status: &str) -> u8 {
    match status {
        "expired" => 0,
        "error" => 1,
        "critical" => 2,
        "untrusted" => 3,
        "warning" => 4,
        "pending" => 5,
        _ => 6,
    }
}

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

fn item(target: &Target, result: Option<&CertResult>, now: i64, warn: i64, hidden: bool) -> Value {
    let status = status(result, now, warn);
    json!({
        "key": target.key(),
        "host": target.host,
        "port": target.port,
        "sources": target.sources,
        "custom": target.custom,
        "hidden": hidden,
        "status": status,
        "daysLeft": result.and_then(|r| r.not_after).map(|at| days_left(at, now)),
        "result": result,
    })
}

/// What Control Panel → Certificates shows.
pub async fn view(state: &AppState) -> Value {
    let (targets, hidden) = targets(state).await;
    let results: Results = load(state, RESULTS).await;
    let warn = warn_days(state).await;
    let now = db::now_ms();
    let mut items: Vec<(u8, i64, Value)> = targets
        .iter()
        .map(|target| {
            let result = results.items.get(&target.key());
            let status = status(result, now, warn);
            let days = result.and_then(|r| r.not_after).unwrap_or(i64::MAX);
            (
                severity(status),
                days,
                item(target, result, now, warn, false),
            )
        })
        .collect();
    items.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let hidden: Vec<Value> = hidden
        .iter()
        .map(|target| item(target, results.items.get(&target.key()), now, warn, true))
        .collect();
    json!({
        "warnDays": warn,
        "criticalDays": CRITICAL_DAYS,
        "checkedAt": (results.checked_at > 0).then_some(results.checked_at),
        "nextCheckAt": (results.checked_at > 0).then_some(results.checked_at + CHECK_EVERY.as_millis() as i64),
        "checking": CHECKING.load(Ordering::SeqCst),
        "items": items.into_iter().map(|(_, _, item)| item).collect::<Vec<_>>(),
        "hidden": hidden,
    })
}

// ---------------------------------------------------------------------------
// Checking
// ---------------------------------------------------------------------------

/// Check `only` (or every watched domain), keep the results, tell open pages
/// and administrators.
pub async fn check(state: &AppState, only: Option<(&str, u16)>) -> AppResult<()> {
    let (targets, _) = targets(state).await;
    let chosen: Vec<Target> = match only {
        Some((host, port)) => {
            let found: Vec<Target> = targets
                .into_iter()
                .filter(|t| t.host == host && t.port == port)
                .collect();
            if found.is_empty() {
                return Err(AppError::NotFound("that domain is not on the list"));
            }
            found
        }
        None => targets,
    };
    let full = only.is_none();
    if full {
        if CHECKING.swap(true, Ordering::SeqCst) {
            // A full check is running already; its answer is on the way.
            return Ok(());
        }
        super::changed(state, "certificates", json!({ "checking": true }));
    }
    let found: Vec<(String, CertResult)> = futures::stream::iter(chosen.iter().cloned())
        .map(|target| async move {
            let result = inspect(&target.host, target.port).await;
            (target.key(), result)
        })
        .buffer_unordered(PARALLEL)
        .collect()
        .await;
    let outcome = keep(state, found, full).await;
    if full {
        CHECKING.store(false, Ordering::SeqCst);
    }
    super::changed(state, "certificates", json!({ "checking": false }));
    outcome
}

async fn keep(state: &AppState, found: Vec<(String, CertResult)>, full: bool) -> AppResult<()> {
    let _guard = edits().lock().await;
    let mut results: Results = load(state, RESULTS).await;
    let (targets, hidden) = targets(state).await;
    let watched: BTreeSet<String> = targets.iter().map(Target::key).collect();
    let known: BTreeSet<String> = watched
        .iter()
        .cloned()
        .chain(hidden.iter().map(Target::key))
        .collect();
    for (key, result) in found {
        results.items.insert(key, result);
    }
    // Forget domains that left the list.
    results.items.retain(|key, _| known.contains(key));
    if full {
        results.checked_at = db::now_ms();
    }
    save(state, RESULTS, &results).await?;
    tell(state, &targets, &results).await;
    Ok(())
}

/// Tell administrators what got worse since they last heard.
async fn tell(state: &AppState, targets: &[Target], results: &Results) {
    let warn = warn_days(state).await;
    let now = db::now_ms();
    let mut told: BTreeMap<String, Told> = load(state, NOTIFIED).await;
    let mut expiring: Vec<(String, &'static str, i64)> = Vec::new();
    let mut problems: Vec<(String, String)> = Vec::new();
    let rank = |level: Option<&str>| match level {
        Some("expired") => 3,
        Some("critical") => 2,
        Some("warning") => 1,
        _ => 0,
    };
    for target in targets {
        let key = target.key();
        let Some(result) = results.items.get(&key) else {
            continue;
        };
        let entry = told.entry(key.clone()).or_default();
        let status = status(Some(result), now, warn);
        if status == "error" {
            entry.failures = entry.failures.saturating_add(1);
            if entry.failures >= 2 && entry.problem.as_deref() != Some("error") {
                entry.problem = Some("error".into());
                problems.push((
                    target.host.clone(),
                    result
                        .error
                        .clone()
                        .unwrap_or_else(|| "The check failed".into()),
                ));
            }
            continue;
        }
        entry.failures = 0;
        if status == "untrusted" {
            if entry.problem.as_deref() != Some("untrusted") {
                entry.problem = Some("untrusted".into());
                problems.push((
                    target.host.clone(),
                    result
                        .trust_error
                        .clone()
                        .unwrap_or_else(|| "Browsers would reject it".into()),
                ));
            }
        } else {
            entry.problem = None;
        }
        // A renewed certificate starts over.
        if entry.expiry_for != result.not_after {
            entry.expiry = None;
            entry.expiry_for = result.not_after;
        }
        let level = match status {
            "expired" | "critical" | "warning" => Some(status),
            _ => result.not_after.and_then(|at| {
                let days = days_left(at, now);
                if days <= CRITICAL_DAYS {
                    Some("critical")
                } else if days <= warn {
                    Some("warning")
                } else {
                    None
                }
            }),
        };
        match level {
            Some(level) if rank(Some(level)) > rank(entry.expiry.as_deref()) => {
                entry.expiry = Some(level.to_string());
                let days = result.not_after.map(|at| days_left(at, now)).unwrap_or(0);
                expiring.push((target.host.clone(), level, days));
            }
            Some(_) => {}
            None => entry.expiry = None,
        }
    }
    let watched: BTreeSet<String> = targets.iter().map(Target::key).collect();
    told.retain(|key, _| watched.contains(key));
    if let Err(error) = save(state, NOTIFIED, &told).await {
        tracing::warn!(%error, "keeping what administrators heard about certificates failed");
        return;
    }
    if expiring.is_empty() && problems.is_empty() {
        return;
    }
    let admins = notifications::active_admin_ids(&state.db)
        .await
        .unwrap_or_default();
    let action = json!({ "tab": "security", "section": "certificate" });
    if !expiring.is_empty() {
        let worst = expiring
            .iter()
            .map(|(_, level, _)| rank(Some(level)))
            .max()
            .unwrap_or(1);
        let kind = if worst >= 2 { "error" } else { "warning" };
        let title = match expiring.as_slice() {
            [(host, "expired", _)] => format!("The SSL certificate of {host} has expired"),
            [(host, _, days)] => format!("The SSL certificate of {host} {}", expires_in(*days)),
            many if many.iter().all(|(_, level, _)| *level == "expired") => {
                format!("{} SSL certificates have expired", many.len())
            }
            many => format!("{} SSL certificates expire soon", many.len()),
        };
        let body = expiring
            .iter()
            .take(5)
            .map(|(host, level, days)| {
                if *level == "expired" {
                    format!("{host}: expired")
                } else {
                    format!("{host}: {}", expires_in(*days))
                }
            })
            .collect::<Vec<_>>()
            .join(" · ");
        let note = NewNotification::new("controlpanel", "Control Panel", kind, title)
            .body(format!("{body}. Renew it before visitors see a warning."))
            .action("controlpanel", Some(action.clone()));
        notifications::create_for_users(&state.db, &state.events, admins.clone(), note).await;
    }
    if !problems.is_empty() {
        let title = match problems.as_slice() {
            [(host, _)] => format!("The SSL certificate of {host} needs a look"),
            many => format!("{} SSL certificates need a look", many.len()),
        };
        let body = problems
            .iter()
            .take(5)
            .map(|(host, why)| format!("{host}: {why}"))
            .collect::<Vec<_>>()
            .join(" · ");
        let note = NewNotification::new("controlpanel", "Control Panel", "warning", title)
            .body(body)
            .action("controlpanel", Some(action));
        notifications::create_for_users(&state.db, &state.events, admins, note).await;
    }
}

fn expires_in(days: i64) -> String {
    match days {
        d if d <= 0 => "expires today".into(),
        1 => "expires tomorrow".into(),
        d => format!("expires in {d} days"),
    }
}

/// Check every [`CHECK_EVERY`] (the first one soon after start when the last
/// check is old).
pub fn spawn_checks(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            let results: Results = load(&state, RESULTS).await;
            let due = results.checked_at + CHECK_EVERY.as_millis() as i64;
            let wait = due - db::now_ms();
            if wait <= 0 {
                if let Err(error) = check(&state, None).await {
                    tracing::warn!(%error, "checking certificates failed");
                }
                tokio::time::sleep(CHECK_EVERY).await;
            } else {
                tokio::time::sleep(Duration::from_millis(wait as u64).min(CHECK_EVERY)).await;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// Changes from Control Panel
// ---------------------------------------------------------------------------

async fn record(state: &AppState, user: &AuthUser, ip: &str, action: &str, key: &str) {
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new(action.to_string())
            .actor(user)
            .ip(ip.to_string())
            .object("certificate", key.to_string()),
    )
    .await
}

/// Add a domain by hand and check it.
pub async fn add(
    state: &AppState,
    user: &AuthUser,
    ip: &str,
    address: &str,
    port: Option<u16>,
) -> AppResult<Value> {
    let (host, port) = parse_address(address, port).map_err(AppError::bad_request)?;
    {
        let _guard = edits().lock().await;
        let mut custom: Vec<Custom> = load(state, CUSTOM).await;
        if custom.iter().any(|c| c.host == host && c.port == port) {
            return Err(AppError::conflict(format!(
                "{} is on the list already",
                key(&host, port)
            )));
        }
        if custom.len() >= MAX_TARGETS {
            return Err(AppError::bad_request(format!(
                "at most {MAX_TARGETS} domains"
            )));
        }
        custom.push(Custom {
            host: host.clone(),
            port,
            added_at: db::now_ms(),
            added_by: user.username.clone(),
        });
        save(state, CUSTOM, &custom).await?;
        // Adding a hidden detected domain shows it again.
        let mut hidden: BTreeSet<String> = load(state, HIDDEN).await;
        if hidden.remove(&key(&host, port)) {
            save(state, HIDDEN, &hidden).await?;
        }
    }
    record(
        state,
        user,
        ip,
        "security.certificate.add",
        &key(&host, port),
    )
    .await;
    super::changed(state, "certificates", json!({}));
    check(state, Some((&host, port))).await?;
    Ok(view(state).await)
}

/// Take a domain off the list: added ones are removed, detected ones hidden.
pub async fn remove(
    state: &AppState,
    user: &AuthUser,
    ip: &str,
    host: &str,
    port: u16,
) -> AppResult<Value> {
    let key = key(host, port);
    {
        let _guard = edits().lock().await;
        let mut custom: Vec<Custom> = load(state, CUSTOM).await;
        let before = custom.len();
        custom.retain(|c| !(c.host == host && c.port == port));
        let removed = custom.len() != before;
        if removed {
            save(state, CUSTOM, &custom).await?;
        }
        let cfg = state.config.clone();
        let detected = tokio::task::spawn_blocking(move || detect(&cfg))
            .await
            .unwrap_or_default();
        let is_detected = detected.iter().any(|(h, p, _)| h == host && *p == port);
        if is_detected {
            let mut hidden: BTreeSet<String> = load(state, HIDDEN).await;
            hidden.insert(key.clone());
            save(state, HIDDEN, &hidden).await?;
        } else if !removed {
            return Err(AppError::NotFound("that domain is not on the list"));
        }
        let mut results: Results = load(state, RESULTS).await;
        if !is_detected && results.items.remove(&key).is_some() {
            save(state, RESULTS, &results).await?;
        }
        let mut told: BTreeMap<String, Told> = load(state, NOTIFIED).await;
        if told.remove(&key).is_some() {
            save(state, NOTIFIED, &told).await?;
        }
    }
    record(state, user, ip, "security.certificate.remove", &key).await;
    super::changed(state, "certificates", json!({}));
    Ok(view(state).await)
}

/// Show a hidden detected domain again.
pub async fn restore(
    state: &AppState,
    user: &AuthUser,
    ip: &str,
    host: &str,
    port: u16,
) -> AppResult<Value> {
    let key = key(host, port);
    {
        let _guard = edits().lock().await;
        let mut hidden: BTreeSet<String> = load(state, HIDDEN).await;
        if !hidden.remove(&key) {
            return Err(AppError::NotFound("that domain is not hidden"));
        }
        save(state, HIDDEN, &hidden).await?;
    }
    record(state, user, ip, "security.certificate.restore", &key).await;
    super::changed(state, "certificates", json!({}));
    Ok(view(state).await)
}

/// Change the "expires soon" threshold (1–90 days).
pub async fn set_warn_days(
    state: &AppState,
    user: &AuthUser,
    ip: &str,
    days: i64,
) -> AppResult<Value> {
    if !(1..=90).contains(&days) {
        return Err(AppError::bad_request("choose 1 to 90 days"));
    }
    db::set_setting(&state.db, WARN_DAYS, &days.to_string()).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("security.certificate.settings")
            .actor(user)
            .ip(ip.to_string())
            .object("setting", WARN_DAYS)
            .detail(format!("warn {days} days before expiry")),
    )
    .await;
    super::changed(state, "certificates", json!({}));
    Ok(view(state).await)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn addresses_are_read_and_checked() {
        assert_eq!(
            parse_address("Example.COM", None).unwrap(),
            ("example.com".into(), 443)
        );
        assert_eq!(
            parse_address("https://a.example.com:8443/x?y", None).unwrap(),
            ("a.example.com".into(), 8443)
        );
        assert_eq!(
            parse_address("a.example.com", Some(993)).unwrap(),
            ("a.example.com".into(), 993)
        );
        assert_eq!(
            parse_address("192.168.1.6:8443", None).unwrap(),
            ("192.168.1.6".into(), 8443)
        );
        assert_eq!(
            parse_address("[2001:db8::1]:443", None).unwrap(),
            ("2001:db8::1".into(), 443)
        );
        assert_eq!(
            parse_address("example.com.", None).unwrap(),
            ("example.com".into(), 443)
        );
        assert!(parse_address("localhost", None).is_err());
        assert!(parse_address("*.example.com", None).is_err());
        assert!(parse_address("exa mple.com", None).is_err());
        assert!(parse_address("example.com:0", None).is_err());
        assert!(parse_address("example.com:99999", None).is_err());
        assert!(parse_address("", None).is_err());
        assert!(parse_address("printer.local", None).is_err());
    }

    #[test]
    fn finds_domains_in_configs() {
        let cloudflared = "tunnel: x\ningress:\n  - hostname: desktop.lufria.tech\n    service: http://localhost:8080\n#   - hostname: old.example.com\n  - hostname: \"www.runrast.com\"\n  - service: http_status:404\n";
        assert_eq!(
            cloudflared_hosts(cloudflared),
            vec!["desktop.lufria.tech", "www.runrast.com"]
        );

        let nginx = "server {\n  listen 443 ssl;\n  server_name example.com www.example.com;\n  ssl_certificate /etc/x.pem; # comment server_name nope.com;\n}\nserver { listen 80; server_name plain.example.com; }\n";
        assert_eq!(
            nginx_hosts(nginx),
            vec!["example.com", "www.example.com", "plain.example.com"]
        );
        assert!(
            nginx_hosts("server { listen 127.0.0.1:8082; server_name local.example.com; }")
                .is_empty()
        );

        let apache = "<VirtualHost *:443>\n  ServerName shop.example.com\n  ServerAlias www.shop.example.com\n  SSLEngine on\n</VirtualHost>\n";
        assert_eq!(
            apache_hosts(apache),
            vec!["shop.example.com", "www.shop.example.com"]
        );

        let caddy = "{\n  email a@b.c\n}\n(snip) {\n  header x\n}\nexample.org, www.example.org {\n  reverse_proxy :8080\n}\nhttp://plain.example.org {\n}\n:8080 {\n}\napi.example.org:8443 {\n  respond ok\n}\n";
        assert_eq!(
            caddy_hosts(caddy),
            vec![
                ("example.org".into(), 443),
                ("www.example.org".into(), 443),
                ("api.example.org".into(), 8443)
            ]
        );
    }

    #[test]
    fn statuses_follow_the_dates() {
        let now = 1_800_000_000_000;
        let cert = |days: i64, trusted: bool| CertResult {
            not_after: Some(now + days * DAY_MS + 1000),
            trusted,
            ..CertResult::default()
        };
        assert_eq!(status(None, now, 14), "pending");
        assert_eq!(status(Some(&cert(60, true)), now, 14), "ok");
        assert_eq!(status(Some(&cert(14, true)), now, 14), "warning");
        assert_eq!(status(Some(&cert(3, true)), now, 14), "critical");
        assert_eq!(status(Some(&cert(-1, true)), now, 14), "expired");
        assert_eq!(status(Some(&cert(60, false)), now, 14), "untrusted");
        assert_eq!(status(Some(&cert(-1, false)), now, 14), "expired");
        let failed = CertResult {
            error: Some("Cannot connect".into()),
            ..CertResult::default()
        };
        assert_eq!(status(Some(&failed), now, 14), "error");
        assert_eq!(days_left(now + DAY_MS * 2 + 5, now), 2);
        assert_eq!(days_left(now - 5, now), -1);
        assert_eq!(expires_in(1), "expires tomorrow");
        assert_eq!(expires_in(9), "expires in 9 days");
    }

    /// A TLS server with a self-signed certificate for `name`, valid for
    /// `days` more days.
    async fn tls_server(name: &str, days: i64) -> (u16, Vec<u8>) {
        use chrono::Datelike;
        let day = |offset: i64| {
            let at = chrono::Utc::now() + chrono::Duration::days(offset);
            rcgen::date_time_ymd(at.year(), at.month() as u8, at.day() as u8)
        };
        let mut params = rcgen::CertificateParams::new(vec![name.to_string()]).unwrap();
        params.not_before = day(-30);
        params.not_after = day(days);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        params
            .distinguished_name
            .push(rcgen::DnType::OrganizationName, "RAST Test CA");
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        let der = cert.der().to_vec();
        let config = rustls::ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![cert.der().clone()],
                rustls::pki_types::PrivateKeyDer::Pkcs8(key.serialize_der().into()),
            )
            .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                tokio::spawn(async move {
                    let _ = acceptor.accept(tcp).await;
                });
            }
        });
        (port, der)
    }

    #[tokio::test]
    async fn reads_a_self_signed_certificate() {
        let (port, der) = tls_server("127.0.0.1", 20).await;
        let result = inspect("127.0.0.1", port).await;
        assert_eq!(result.error, None, "{result:?}");
        assert!(!result.trusted);
        assert!(
            result.trust_error.as_deref().unwrap().contains("authority"),
            "{result:?}"
        );
        assert_eq!(result.subject.as_deref(), Some("127.0.0.1"));
        assert_eq!(result.issuer.as_deref(), Some("RAST Test CA (127.0.0.1)"));
        assert_eq!(result.address.as_deref(), Some("127.0.0.1"));
        assert_eq!(result.protocol.as_deref(), Some("TLS 1.3"));
        let now = db::now_ms();
        let days = days_left(result.not_after.unwrap(), now);
        assert!((18..=20).contains(&days), "{days}");
        assert_eq!(status(Some(&result), now, 14), "untrusted");
        assert_eq!(result.fingerprint, describe(&der).fingerprint);
        assert!(result.serial.is_some());

        // Trusting its issuer makes it trusted.
        let mut roots = rustls::RootCertStore::empty();
        roots.add(CertificateDer::from(der.clone())).unwrap();
        let result = inspect_with("127.0.0.1", port, Arc::new(roots)).await;
        assert!(result.trusted, "{result:?}");
        assert_eq!(status(Some(&result), db::now_ms(), 14), "ok");
        assert_eq!(status(Some(&result), db::now_ms(), 30), "warning");
    }

    pub(crate) async fn test_state(dir: &std::path::Path) -> AppState {
        let mut cfg =
            crate::config::Config::from_parts(None, crate::config::FileConfig::default(), |_| None)
                .unwrap();
        cfg.data_dir = dir.join("data");
        cfg.storage_dir = dir.join("storage");
        cfg.worker_socket = dir.join("worker.sock");
        cfg.docker_enabled = false;
        cfg.db_max_connections = 2;
        cfg.job_concurrency = 1;
        let state = AppState::new(cfg).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
             VALUES (7,'boss','x','admin',1,1)",
        )
        .execute(&state.db)
        .await
        .unwrap();
        state
    }

    async fn titles(state: &AppState) -> Vec<String> {
        let (list, _) = notifications::list(&state.db, 7, 50, false).await.unwrap();
        list.into_iter().rev().map(|n| n.title).collect()
    }

    #[tokio::test]
    async fn administrators_hear_each_step_once() {
        let dir = tempfile::tempdir().unwrap();
        let state = test_state(dir.path()).await;
        let target = Target {
            host: "shop.example.com".into(),
            port: 443,
            sources: vec!["Added by hand".into()],
            custom: true,
        };
        let now = db::now_ms();
        let cert = |days: i64, not_after_extra: i64| CertResult {
            checked_at: now,
            trusted: true,
            not_after: Some(now + days * DAY_MS + 60_000 + not_after_extra),
            ..CertResult::default()
        };
        let mut results = Results::default();
        let run = |results: &Results| {
            let state = state.clone();
            let target = target.clone();
            let results = results.clone();
            async move { tell(&state, &[target], &results).await }
        };

        // Plenty of time: nothing to say.
        results.items.insert(target.key(), cert(40, 0));
        run(&results).await;
        assert!(titles(&state).await.is_empty());

        // Inside the warning window: once, however often it is checked.
        results.items.insert(target.key(), cert(10, 0));
        run(&results).await;
        run(&results).await;
        assert_eq!(
            titles(&state).await,
            vec!["The SSL certificate of shop.example.com expires in 10 days"]
        );

        // Three days left: one more.
        results.items.insert(target.key(), cert(2, 0));
        run(&results).await;
        run(&results).await;
        assert_eq!(titles(&state).await.len(), 2);

        // Renewed, then close to expiry again: the new certificate starts over.
        results.items.insert(target.key(), cert(80, 1));
        run(&results).await;
        results.items.insert(target.key(), cert(9, 2));
        run(&results).await;
        assert_eq!(titles(&state).await.len(), 3);

        // A failing check is told after two in a row, once.
        results.items.insert(
            target.key(),
            CertResult {
                checked_at: now,
                error: Some("Cannot connect: refused".into()),
                ..CertResult::default()
            },
        );
        run(&results).await;
        assert_eq!(titles(&state).await.len(), 3);
        run(&results).await;
        run(&results).await;
        let all = titles(&state).await;
        assert_eq!(all.len(), 4);
        assert_eq!(
            all[3],
            "The SSL certificate of shop.example.com needs a look"
        );
    }

    #[tokio::test]
    #[ignore = "needs the internet"]
    async fn reads_a_public_certificate() {
        let host = std::env::var("RAST_CERT_HOST").unwrap_or_else(|_| "runrast.com".into());
        let result = inspect(&host, 443).await;
        println!("{}", serde_json::to_string_pretty(&result).unwrap());
        assert!(result.trusted, "{result:?}");
    }

    #[tokio::test]
    async fn expired_and_unreachable() {
        let (port, _) = tls_server("127.0.0.1", -2).await;
        let result = inspect("127.0.0.1", port).await;
        assert_eq!(result.error, None, "{result:?}");
        assert_eq!(status(Some(&result), db::now_ms(), 14), "expired");
        assert_eq!(
            result.trust_error.as_deref(),
            Some("The certificate has expired")
        );

        let closed = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let result = inspect("127.0.0.1", closed).await;
        assert!(
            result
                .error
                .as_deref()
                .unwrap()
                .starts_with("Cannot connect"),
            "{result:?}"
        );
        assert_eq!(status(Some(&result), db::now_ms(), 14), "error");
    }
}
