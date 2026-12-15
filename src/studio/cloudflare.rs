//! DNS records made at Cloudflare for the apps' domains and the base domain,
//! with an API token the administrator gives once (Zone → Read and DNS →
//! Edit). The token is kept encrypted and never shown again.
//!
//! A record is only added: one that is there already and leads elsewhere is
//! left as it is, and RAST says so.

use std::time::Duration;

use serde_json::{json, Value};

use super::domains::{self, Record, Target};
use crate::{
    db::{get_setting, set_setting},
    error::{AppError, AppResult},
    state::AppState,
};

const TOKEN: &str = "webapps.cloudflareToken";
const API: &str = "https://api.cloudflare.com/client/v4";
const COMMENT: &str = "Made by RAST Web Apps";

/// Whether a token was given.
pub async fn has_token(state: &AppState) -> bool {
    get_setting(&state.db, TOKEN)
        .await
        .is_some_and(|kept| !kept.is_empty())
}

/// Keep the token once Cloudflare says it works, or forget it with an
/// empty one.
pub async fn set_token(state: &AppState, raw: &str) -> AppResult<()> {
    let token = raw.trim();
    if token.is_empty() {
        return set_setting(&state.db, TOKEN, "").await;
    }
    if !plain_token(token) {
        return Err(AppError::bad_request(
            "a Cloudflare API token is letters, digits, - and _",
        ));
    }
    let given = token.to_string();
    let answer = blocking(move || call(&given, "GET", "/user/tokens/verify", None)).await?;
    if answer["result"]["status"] != "active" {
        return Err(AppError::bad_request(
            "Cloudflare says this token is not active",
        ));
    }
    let kept = state
        .secrets
        .encrypt_str(token)
        .map_err(|_| AppError::internal("cannot keep the token"))?;
    set_setting(&state.db, TOKEN, &kept).await
}

fn plain_token(token: &str) -> bool {
    (20..=200).contains(&token.len())
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// What became of a record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Made {
    Added,
    There,
}

async fn token(state: &AppState) -> AppResult<Option<String>> {
    let kept = get_setting(&state.db, TOKEN).await.unwrap_or_default();
    if kept.is_empty() {
        return Ok(None);
    }
    state
        .secrets
        .decrypt_string(&kept)
        .map(Some)
        .map_err(|_| AppError::internal("cannot read the Cloudflare token"))
}

/// The names of the zones the token may see; none without a token.
pub async fn zones(state: &AppState) -> AppResult<Vec<String>> {
    let Some(token) = token(state).await? else {
        return Ok(Vec::new());
    };
    let found =
        blocking(move || call(&token, "GET", "/zones?status=active&per_page=50", None)).await?;
    Ok(found["result"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|zone| domains::clean_domain(zone["name"].as_str()?).ok())
        .collect())
}

/// Add the record `name` needs (a domain, or `*.<base>`) to its Cloudflare
/// zone.
pub async fn make_record(state: &AppState, name: &str) -> AppResult<Made> {
    let token = token(state).await?.ok_or_else(|| {
        AppError::bad_request("give RAST a Cloudflare API token first (Domains → Cloudflare)")
    })?;
    let target = domains::target(&state.db)
        .await
        .ok_or_else(|| AppError::bad_request("tell RAST first how people reach this server"))?;
    let name = name.to_string();
    blocking(move || add(&token, &name, &target)).await
}

/// The zones `name` may be in, the longest first: `a.shop.example.com`
/// may be in `shop.example.com` or `example.com`.
pub fn zones_of(name: &str) -> Vec<String> {
    let name = name.strip_prefix("*.").unwrap_or(name);
    let labels: Vec<&str> = name.split('.').collect();
    (0..labels.len().saturating_sub(1))
        .map(|start| labels[start..].join("."))
        .collect()
}

/// The record as Cloudflare takes it: a tunnel's goes through its proxy,
/// the others lead straight here so the web server gets the certificates.
pub fn body_of(name: &str, target: &Target) -> Value {
    let Record { kind, value, .. } = target.record(name, None);
    json!({
        "type": kind,
        "name": name,
        "content": value,
        "ttl": 1,
        "proxied": matches!(target, Target::Tunnel(_)),
        "comment": COMMENT,
    })
}

fn add(token: &str, name: &str, target: &Target) -> AppResult<Made> {
    let mut zone = None;
    for candidate in zones_of(name) {
        let found = call(token, "GET", &format!("/zones?name={candidate}"), None)?;
        if let Some(id) = found["result"][0]["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            zone = Some(id.to_string());
            break;
        }
    }
    let zone = zone.ok_or_else(|| {
        AppError::bad_request(format!(
            "none of this token's Cloudflare zones holds {name}; is the domain on this account, and may the token read its zone?"
        ))
    })?;
    let wanted = body_of(name, target);
    let there = call(
        token,
        "GET",
        &format!("/zones/{zone}/dns_records?name={name}&per_page=100"),
        None,
    )?;
    for record in there["result"].as_array().into_iter().flatten() {
        let kind = record["type"].as_str().unwrap_or_default();
        if !matches!(kind, "A" | "AAAA" | "CNAME") {
            continue;
        }
        let content = record["content"].as_str().unwrap_or_default();
        if kind == wanted["type"]
            && content.eq_ignore_ascii_case(wanted["content"].as_str().unwrap_or_default())
        {
            if wanted["proxied"] == true && record["proxied"] == false {
                return Err(AppError::conflict(format!(
                    "{name} leads to the tunnel already, but its record's proxy is off; turn it on at Cloudflare (the orange cloud)"
                )));
            }
            return Ok(Made::There);
        }
        return Err(AppError::conflict(format!(
            "{name} already has a {kind} record at Cloudflare that leads to {content}; change or delete it there first"
        )));
    }
    call(
        token,
        "POST",
        &format!("/zones/{zone}/dns_records"),
        Some(&wanted),
    )?;
    Ok(Made::Added)
}

fn call(token: &str, method: &str, path: &str, body: Option<&Value>) -> AppResult<Value> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .https_only(true)
        .max_redirects(0)
        .build()
        .into();
    let url = format!("{API}{path}");
    let auth = format!("Bearer {token}");
    let sent = match (method, body) {
        ("POST", Some(body)) => agent
            .post(&url)
            .header("Authorization", &auth)
            .header("Content-Type", "application/json")
            .send(serde_json::to_vec(body).unwrap_or_default()),
        _ => agent.get(&url).header("Authorization", &auth).call(),
    };
    let mut response =
        sent.map_err(|e| AppError::bad_request(format!("cannot reach Cloudflare: {e}")))?;
    let text = response
        .body_mut()
        .with_config()
        .limit(4 * 1024 * 1024)
        .read_to_string()
        .map_err(|e| AppError::bad_request(format!("Cloudflare's answer: {e}")))?;
    let answer: Value = serde_json::from_str(&text)
        .map_err(|_| AppError::bad_request("Cloudflare's answer is not JSON"))?;
    if answer["success"] != Value::Bool(true) {
        let said = answer["errors"][0]["message"]
            .as_str()
            .unwrap_or("it refused")
            .chars()
            .take(200)
            .collect::<String>();
        return Err(AppError::bad_request(format!("Cloudflare: {said}")));
    }
    Ok(answer)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> AppResult<T> + Send + 'static,
) -> AppResult<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| AppError::internal("the Cloudflare call stopped"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_looked_for_in_each_zone_it_may_be_in() {
        assert_eq!(
            zones_of("a.shop.example.co.id"),
            [
                "a.shop.example.co.id",
                "shop.example.co.id",
                "example.co.id",
                "co.id"
            ]
        );
        assert_eq!(
            zones_of("*.apps.lufria.tech"),
            ["apps.lufria.tech", "lufria.tech"]
        );
        assert_eq!(zones_of("example.com"), ["example.com"]);
    }

    #[test]
    fn a_tunnels_record_goes_through_its_proxy_and_others_do_not() {
        let tunnel = Target::Tunnel("1b2c3d4e-0000-4000-8000-123456789abc".into());
        let body = body_of("shop.example.com", &tunnel);
        assert_eq!(body["type"], "CNAME");
        assert_eq!(body["name"], "shop.example.com");
        assert_eq!(
            body["content"],
            "1b2c3d4e-0000-4000-8000-123456789abc.cfargotunnel.com"
        );
        assert_eq!(body["proxied"], true);
        let address = Target::Address("203.0.113.9".parse().unwrap());
        let body = body_of("*.apps.example.com", &address);
        assert_eq!(body["type"], "A");
        assert_eq!(body["name"], "*.apps.example.com");
        assert_eq!(body["content"], "203.0.113.9");
        assert_eq!(body["proxied"], false);
    }

    #[test]
    fn tokens_are_plain() {
        assert!(plain_token(&"a".repeat(40)));
        assert!(!plain_token("short"));
        assert!(!plain_token(&format!("{}/x", "a".repeat(40))));
    }
}
