//! Domains for programs of this server (Control Panel → Security →
//! Domains): `notes.example.com` opens what answers on port 3080.
//!
//! They take the same way as the web apps' domains ([`super::domains`]): DNS
//! leads to this server's tunnel or proxy, which hands the name to RAST's
//! listener for domains, in RAST's server and in `rast domains` alike. From
//! there a request goes to the program, on an address of this server only.
//!
//! Each domain says who may pass: everyone, people signed in to RAST, or
//! the owner's network. RAST's own cookie never leaves RAST's address, so a
//! visitor of a domain for accounts is sent to RAST, which lets them sign in
//! and gives a ticket ([`enter`]) that works once, for a minute, at that
//! domain. The domain trades it for a cookie of its own, which ends with the
//! RAST session.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{
    extract::{ConnectInfo, Request},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri},
    response::{IntoResponse, Redirect, Response},
};
use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use tokio::{net::TcpStream, time::timeout};

use super::{
    domains::{self, Dns, SOON},
    serve::{self, Front, Site},
};
use crate::{
    apphost::site,
    auth::{self, session, AuthUser},
    config::Config,
    db::{get_setting, now_ms, set_setting},
    error::{AppError, AppResult},
    security::{self, ports, reach},
    state::AppState,
};

/// Where a visitor hands the ticket in.
pub const ENTER_PATH: &str = "/.well-known/rast-enter";
/// The cookie of a domain for accounts. `__Host-` keeps other names of the
/// same site from setting it.
const PASS: &str = "__Host-rast-pass";
/// The same where the domain has no HTTPS yet.
const PLAIN_PASS: &str = "rast-pass";
const TICKET_MS: i64 = 60_000;
const PASS_MS: i64 = 12 * 3_600_000;
const MAX_DOMAINS: i64 = 200;
const CONNECT: Duration = Duration::from_secs(4);
/// The owner's address on the internet, as Cloudflare sees it.
const HOME: &str = "domains.homeAddress";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Who {
    Everyone,
    Accounts,
    Network,
}

impl Who {
    fn as_str(self) -> &'static str {
        match self {
            Self::Everyone => "everyone",
            Self::Accounts => "accounts",
            Self::Network => "network",
        }
    }

    fn words(self) -> &'static str {
        match self {
            Self::Everyone => "everyone",
            Self::Accounts => "people signed in to RAST",
            Self::Network => "your network",
        }
    }

    fn parse(text: &str) -> Self {
        match text {
            "everyone" => Self::Everyone,
            "network" => Self::Network,
            _ => Self::Accounts,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerDomain {
    pub domain: String,
    pub label: String,
    pub address: IpAddr,
    pub port: u16,
    pub tls: bool,
    pub who: Who,
    pub enabled: bool,
    /// `waiting`, `insecure` (leads here, without HTTPS) or `live`.
    pub state: String,
    pub detail: String,
    pub dns: Dns,
    pub created_at: i64,
    #[serde(skip)]
    pub changed_at: i64,
    pub checked_at: Option<i64>,
}

fn from_row(row: &sqlx::sqlite::SqliteRow) -> ServerDomain {
    ServerDomain {
        domain: row.get("domain"),
        label: row.get("label"),
        address: row
            .get::<String, _>("address")
            .parse()
            .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        port: row.get::<i64, _>("port") as u16,
        tls: row.get::<i64, _>("tls") != 0,
        who: Who::parse(row.get("who")),
        enabled: row.get::<i64, _>("enabled") != 0,
        state: row.get("state"),
        detail: row.get("detail"),
        dns: serde_json::from_str(row.get("dns")).unwrap_or_default(),
        created_at: row.get("created_at"),
        changed_at: row.get("changed_at"),
        checked_at: row.get("checked_at"),
    }
}

pub async fn find(pool: &SqlitePool, domain: &str) -> AppResult<Option<ServerDomain>> {
    let row = sqlx::query("SELECT * FROM server_domains WHERE domain = ?")
        .bind(domain)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(from_row))
}

async fn all(pool: &SqlitePool) -> AppResult<Vec<ServerDomain>> {
    let rows = sqlx::query("SELECT * FROM server_domains ORDER BY domain")
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(from_row).collect())
}

fn changed(state: &AppState) {
    security::changed(state, "domains", json!({}));
}

// ---------------------------------------------------------------- the list

/// Programs a domain can lead to: they answer on TCP and may speak HTTP.
fn is_page(port: &ports::PortView, config: &Config) -> bool {
    /// Never HTTP: mail, files, databases and remote desktops.
    const NEVER: &[u16] = &[
        21, 22, 25, 53, 110, 139, 143, 445, 465, 587, 993, 995, 1433, 2049, 3306, 3389, 5432, 5900,
        6379, 11211, 25565, 27017, 33060,
    ];
    port.proto == "tcp"
        && port.listening
        && !port.passing
        && port.care != Some("ssh")
        && !NEVER.contains(&port.port)
        && !is_rasts(port.port, config)
}

/// RAST's own ports: RAST keeps the address it has.
fn is_rasts(port: u16, config: &Config) -> bool {
    port == config.bind.port() || config.apps_bind.is_some_and(|bind| bind.port() == port)
}

/// What the page shows.
pub async fn view(state: &AppState) -> AppResult<Value> {
    let tunnel = domains::tunnel(state).await;
    let target = domains::target(&state.db).await;
    let ways = domains::ways(&state.db).await;
    let report = ports::report(state, false).await;
    let listed = all(&state.db).await?;
    let mine: Vec<Value> = listed
        .iter()
        .map(|one| {
            let mut value = serde_json::to_value(one).unwrap_or_default();
            let zone = one.dns.zone.as_deref();
            let record = ways
                .for_domain(one.dns.cloudflare, target.as_ref())
                .map(|target| target.record(&one.domain, zone));
            value["record"] = json!(record);
            // Whether something answers on the port; unknown without the helper.
            value["running"] = json!(report.helper.then(|| report
                .ports
                .iter()
                .any(|p| p.proto == "tcp" && p.port == one.port && p.listening)));
            value
        })
        .collect();
    let programs: Vec<Value> = report
        .ports
        .iter()
        .filter(|port| is_page(port, &state.config))
        .map(|port| json!({ "port": port.port, "name": port.name, "local": port.local }))
        .collect();
    Ok(json!({
        "domains": mine,
        "others": others(state, tunnel.as_ref(), &listed).await?,
        "programs": programs,
        "tunnel": tunnel,
        "ways": ways,
        "listening": state.studio.domains_listen.load(std::sync::atomic::Ordering::Relaxed),
        "cloudflare": super::cloudflare::has_token(state).await,
        "rast": state.config.public_url,
    }))
}

/// Names that lead somewhere already and are looked after elsewhere.
async fn others(
    state: &AppState,
    tunnel: Option<&super::tunnel::Tunnel>,
    mine: &[ServerDomain],
) -> AppResult<Vec<Value>> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = mine.iter().map(|one| one.domain.clone()).collect();
    let mut add = |name: String, kind: &str, to: String, state: Option<String>| {
        if !seen.contains(&name) {
            seen.push(name.clone());
            out.push(json!({ "domain": name, "kind": kind, "to": to, "state": state }));
        }
    };
    if let Some(host) = domains::rast_host(&state.config) {
        add(host, "rast", "RAST".into(), Some("live".into()));
    }
    let apps = sqlx::query(
        "SELECT d.domain, d.state, p.name FROM web_app_domains d
         JOIN sandbox_projects p ON p.id = d.project_id ORDER BY d.domain",
    )
    .fetch_all(&state.db)
    .await?;
    for row in &apps {
        add(
            row.get("domain"),
            "app",
            row.get("name"),
            Some(row.get("state")),
        );
    }
    for rule in tunnel.iter().flat_map(|tunnel| &tunnel.rules) {
        if !rule.host.is_empty() && !rule.here {
            add(rule.host.clone(), "tunnel", rule.service.clone(), None);
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------- changing

/// Where a program answers on this server, for a connection from here.
async fn address_of(state: &AppState, port: u16) -> AppResult<IpAddr> {
    if is_rasts(port, &state.config) {
        return Err(AppError::conflict(
            "This is RAST's own port. RAST stays at the address it has.",
        ));
    }
    let report = ports::report(state, true).await;
    Ok(report
        .ports
        .iter()
        .find(|p| p.proto == "tcp" && p.port == port)
        .and_then(|p| p.only_at)
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)))
}

/// Whether the program speaks HTTPS only: it answers a TLS greeting.
async fn speaks_tls(address: IpAddr, port: u16) -> bool {
    let look = async {
        let stream = TcpStream::connect((address, port)).await.ok()?;
        any_certificate()?
            .connect(server_name(), stream)
            .await
            .ok()
            .map(|_| ())
    };
    timeout(Duration::from_secs(2), look).await == Ok(Some(()))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewDomain {
    pub domain: String,
    pub port: u16,
    #[serde(default)]
    pub label: String,
    pub who: Who,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DomainPatch {
    pub port: Option<u16>,
    pub label: Option<String>,
    pub who: Option<Who>,
    pub enabled: Option<bool>,
}

fn clean_label(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect::<String>()
        .trim()
        .to_string()
}

fn who_fits(state: &AppState, who: Who) -> AppResult<()> {
    if who == Who::Accounts && state.config.public_url.is_none() {
        return Err(AppError::conflict(
            "People sign in at RAST's own address, and RAST does not know it yet: set public_url in rast.toml.",
        ));
    }
    Ok(())
}

pub async fn add(state: &AppState, user: &AuthUser, ip: &str, new: NewDomain) -> AppResult<String> {
    let domain = domains::clean_domain(&new.domain)?;
    if new.port == 0 {
        return Err(AppError::bad_request("choose a program or a port"));
    }
    who_fits(state, new.who)?;
    domains::refuse_taken(state, &domain).await?;
    if let Some(name) = site::owner(&state.db, &domain).await? {
        return Err(AppError::conflict(format!("{domain} belongs to {name}")));
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM server_domains")
        .fetch_one(&state.db)
        .await?;
    if count >= MAX_DOMAINS {
        return Err(AppError::conflict(format!(
            "this server may have {MAX_DOMAINS} domains"
        )));
    }
    let address = address_of(state, new.port).await?;
    let tls = speaks_tls(address, new.port).await;
    let label = match clean_label(&new.label) {
        label if label.is_empty() => format!("Port {}", new.port),
        label => label,
    };
    let now = now_ms();
    sqlx::query(
        "INSERT INTO server_domains (domain, label, address, port, tls, who, created_at, changed_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&domain)
    .bind(&label)
    .bind(address.to_string())
    .bind(new.port)
    .bind(tls)
    .bind(new.who.as_str())
    .bind(now)
    .bind(now)
    .execute(&state.db)
    .await?;
    audit(
        state,
        user,
        ip,
        "security.domains.add",
        &domain,
        format!(
            "leads to {label} (port {}), open to {}",
            new.port,
            new.who.words()
        ),
    );
    changed(state);
    refresh_home_soon(state);
    check_soon(state, &domain);
    Ok(domain)
}

pub async fn update(
    state: &AppState,
    user: &AuthUser,
    ip: &str,
    domain: &str,
    patch: DomainPatch,
) -> AppResult<()> {
    let mut one = find(&state.db, domain)
        .await?
        .ok_or(AppError::NotFound("RAST has no such domain"))?;
    if let Some(who) = patch.who {
        who_fits(state, who)?;
        one.who = who;
    }
    if let Some(port) = patch.port {
        if port == 0 {
            return Err(AppError::bad_request("choose a program or a port"));
        }
        one.address = address_of(state, port).await?;
        one.port = port;
        one.tls = speaks_tls(one.address, port).await;
    }
    if let Some(label) = patch.label.as_deref().map(clean_label) {
        if !label.is_empty() {
            one.label = label;
        }
    }
    if let Some(enabled) = patch.enabled {
        one.enabled = enabled;
    }
    sqlx::query(
        "UPDATE server_domains SET label = ?, address = ?, port = ?, tls = ?, who = ?, enabled = ?
         WHERE domain = ?",
    )
    .bind(&one.label)
    .bind(one.address.to_string())
    .bind(one.port)
    .bind(one.tls)
    .bind(one.who.as_str())
    .bind(one.enabled)
    .bind(domain)
    .execute(&state.db)
    .await?;
    audit(
        state,
        user,
        ip,
        "security.domains.change",
        domain,
        format!(
            "{}, leads to {} (port {}), open to {}",
            if one.enabled { "on" } else { "off" },
            one.label,
            one.port,
            one.who.words()
        ),
    );
    changed(state);
    refresh_home_soon(state);
    Ok(())
}

pub async fn remove(state: &AppState, user: &AuthUser, ip: &str, domain: &str) -> AppResult<()> {
    let gone = sqlx::query("DELETE FROM server_domains WHERE domain = ?")
        .bind(domain)
        .execute(&state.db)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(AppError::NotFound("RAST has no such domain"));
    }
    audit(
        state,
        user,
        ip,
        "security.domains.remove",
        domain,
        "removed".into(),
    );
    changed(state);
    Ok(())
}

/// Make its DNS record at Cloudflare. A record that is there stays.
pub async fn make_record(
    state: &AppState,
    user: &AuthUser,
    ip: &str,
    domain: &str,
) -> AppResult<bool> {
    find(&state.db, domain)
        .await?
        .ok_or(AppError::NotFound("RAST has no such domain"))?;
    let made = super::cloudflare::make_record(state, domain).await?;
    let added = made == super::cloudflare::Made::Added;
    audit(
        state,
        user,
        ip,
        "security.domains.record",
        domain,
        if added {
            "made its DNS record".into()
        } else {
            "its DNS record was there".into()
        },
    );
    check_soon(state, domain);
    Ok(added)
}

fn audit(
    state: &AppState,
    user: &AuthUser,
    ip: &str,
    action: &'static str,
    domain: &str,
    detail: String,
) {
    let log = crate::audit::AuditLog::new(action)
        .actor(user)
        .ip(ip)
        .object("domain", domain)
        .detail(detail)
        .success();
    let state = state.clone();
    tokio::spawn(async move {
        crate::audit::record_with_events(&state.db, &state.events, log).await;
    });
}

// ---------------------------------------------------------------- checking

/// Look where a domain leads now, and keep what was found.
pub async fn check(state: &AppState, domain: &str) -> AppResult<()> {
    let before = find(&state.db, domain)
        .await?
        .ok_or(AppError::NotFound("RAST has no such domain"))?;
    let found = domains::follow(
        state,
        domain,
        &before.state,
        &before.detail,
        &before.dns,
        before.checked_at,
    )
    .await;
    let detail = found
        .detail
        .replace("opens this app", &format!("opens {}", before.label));
    let now = now_ms();
    let moved = before.state != found.state;
    sqlx::query(
        "UPDATE server_domains SET state = ?, detail = ?, dns = ?, checked_at = ?, changed_at = ?
         WHERE domain = ?",
    )
    .bind(&found.state)
    .bind(&detail)
    .bind(serde_json::to_string(&found.dns).unwrap_or_else(|_| "{}".into()))
    .bind(now)
    .bind(if moved { now } else { before.changed_at })
    .bind(domain)
    .execute(&state.db)
    .await?;
    if moved || detail != before.detail || found.dns != before.dns || before.checked_at.is_none() {
        changed(state);
    }
    Ok(())
}

/// Now and a few times more: a record made just now is there within seconds.
fn check_soon(state: &AppState, domain: &str) {
    let (state, domain) = (state.clone(), domain.to_string());
    tokio::spawn(async move {
        for wait in std::iter::once(Duration::ZERO).chain(SOON) {
            tokio::time::sleep(wait).await;
            match find(&state.db, &domain).await {
                Ok(Some(one)) if one.state != "live" || one.checked_at.is_none() => {}
                _ => return,
            }
            if check(&state, &domain).await.is_err() {
                return;
            }
        }
    });
}

/// Check what is due; with `all_waiting`, everything that waits. Old passes
/// go as well.
pub async fn round(state: &AppState, all_waiting: bool) -> AppResult<()> {
    sqlx::query("DELETE FROM server_domain_passes WHERE expires_at < ?")
        .bind(now_ms())
        .execute(&state.db)
        .await?;
    let listed = all(&state.db).await?;
    for one in &listed {
        let due = domains::is_due(&one.state, one.changed_at, one.checked_at, now_ms());
        if due || (all_waiting && one.state != "live") {
            if let Err(error) = check(state, &one.domain).await {
                tracing::debug!(domain = one.domain, %error, "a domain's check failed");
            }
        }
    }
    if listed.iter().any(|one| one.who == Who::Network) {
        refresh_home(&state.db).await;
    }
    Ok(())
}

// ---------------------------------------------------------------- the owner's network

/// What the internet sees of this network: devices at home arrive through a
/// tunnel with the same address as this server.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Home {
    v4: Option<IpAddr>,
    v6: Option<IpAddr>,
    asked_at: i64,
}

async fn home(pool: &SqlitePool) -> Home {
    get_setting(pool, HOME)
        .await
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn refresh_home_soon(state: &AppState) {
    let pool = state.db.clone();
    tokio::spawn(async move {
        let wanted: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM server_domains WHERE who = 'network'")
                .fetch_one(&pool)
                .await
                .unwrap_or(0);
        if wanted > 0 {
            refresh_home(&pool).await;
        }
    });
}

/// Ask Cloudflare which address this server has, at most every ten minutes
/// and only while a domain is for the owner's network.
async fn refresh_home(pool: &SqlitePool) {
    let before = home(pool).await;
    if now_ms() - before.asked_at < 10 * 60_000 {
        return;
    }
    let (v4, v6) = tokio::join!(
        domains::own_address("1.1.1.1"),
        domains::own_address("2606:4700:4700::1111")
    );
    let now = Home {
        // No answer now: the last one still stands.
        v4: v4.or(before.v4),
        v6: v6.or(before.v6),
        asked_at: now_ms(),
    };
    if let Ok(text) = serde_json::to_string(&now) {
        let _ = set_setting(pool, HOME, &text).await;
    }
}

/// The first half of an IPv6 address is the network, the rest the device.
fn same_network(a: IpAddr, b: IpAddr) -> bool {
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => a == b,
        (IpAddr::V6(a), IpAddr::V6(b)) => a.segments()[..4] == b.segments()[..4],
        _ => false,
    }
}

/// Every address a request says it came from, by the `proxies` RAST trusts;
/// empty: nobody can tell.
///
/// A web server in front of RAST adds the visitor to `X-Forwarded-For` but
/// may pass a made-up `CF-Connecting-IP` on, so that one never counts alone
/// and has to agree.
fn came_from(headers: &HeaderMap, peer: IpAddr, proxies: &[IpNet]) -> Vec<IpAddr> {
    let trusted = |ip: &IpAddr| proxies.iter().any(|net| net.contains(ip));
    let forwarded = [
        "cf-connecting-ip",
        "x-forwarded-for",
        "x-real-ip",
        "forwarded",
    ]
    .iter()
    .any(|name| headers.contains_key(*name));
    if !forwarded {
        return vec![peer];
    }
    if !trusted(&peer) {
        return Vec::new();
    }
    let chain: Vec<IpAddr> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|part| part.trim().parse().ok())
        .collect();
    let Some(last) = chain.into_iter().rev().find(|ip| !trusted(ip)) else {
        return Vec::new();
    };
    let mut from = vec![last];
    for value in headers.get_all("cf-connecting-ip") {
        match value
            .to_str()
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            Some(ip) => from.push(ip),
            None => return Vec::new(),
        }
    }
    from
}

/// Whether all of these are on the owner's network or Tailscale.
fn are_at_home(from: &[IpAddr], home: &Home) -> bool {
    !from.is_empty()
        && from.iter().all(|ip| {
            let ip = ip.to_canonical();
            ip.is_loopback()
                || reach::is_private(ip)
                || reach::is_tailscale(ip)
                || [home.v4, home.v6]
                    .into_iter()
                    .flatten()
                    .any(|ours| same_network(ours, ip))
        })
}

/// What a domain that is not for everyone answers belongs to that visitor
/// alone: a tunnel or proxy on the way (Cloudflare keeps files by their
/// ending) must not hand it to the next one.
fn for_this_visitor_only(response: &mut Response) {
    let headers = response.headers_mut();
    let kept: Vec<String> = headers
        .get_all(header::CACHE_CONTROL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(|part| part.trim().to_ascii_lowercase())
        .filter(|part| {
            !part.is_empty()
                && part != "public"
                && !part.starts_with("private")
                && !part.starts_with("s-maxage")
        })
        .collect();
    let mut all = vec!["private".to_string()];
    all.extend(kept);
    if let Ok(value) = HeaderValue::from_str(&all.join(", ")) {
        headers.insert(header::CACHE_CONTROL, value);
    }
    for name in ["cdn-cache-control", "cloudflare-cdn-cache-control"] {
        headers.insert(name, HeaderValue::from_static("no-store"));
    }
}

// ---------------------------------------------------------------- serving

fn page(status: StatusCode, title: &str, text: &str) -> Response {
    let mut response = serve::notice(status, title, text);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A path on the same site: never another host.
fn safe_path(raw: &str) -> &str {
    let fine = raw.starts_with('/')
        && !raw.starts_with("//")
        && !raw.contains('\\')
        && !raw.chars().any(char::is_control)
        && !raw.starts_with(ENTER_PATH);
    if fine {
        raw
    } else {
        "/"
    }
}

fn query_of(uri: &Uri, wanted: &str) -> Option<String> {
    let value = uri.query()?.split('&').find_map(|part| {
        let (name, value) = part.split_once('=')?;
        (name == wanted).then_some(value)
    })?;
    percent_encoding::percent_decode_str(value)
        .decode_utf8()
        .ok()
        .map(|text| text.into_owned())
}

fn encoded(text: &str) -> String {
    percent_encoding::utf8_percent_encode(text, percent_encoding::NON_ALPHANUMERIC).to_string()
}

/// Answer a visitor of `found`.
pub(super) async fn serve(
    state: &Front,
    found: ServerDomain,
    host: &str,
    proto: Option<&'static str>,
    request: Request,
) -> Response {
    let everyones = found.who == Who::Everyone;
    let mut response = answer(state, found, host, proto, request).await;
    if !everyones {
        for_this_visitor_only(&mut response);
    }
    response
}

async fn answer(
    state: &Front,
    found: ServerDomain,
    host: &str,
    proto: Option<&'static str>,
    mut request: Request,
) -> Response {
    if !found.enabled {
        return page(
            StatusCode::NOT_FOUND,
            "Nothing here now",
            "The owner of this server turned this address off.",
        );
    }
    let live = found.state == "live";
    if proto == Some("http") && live {
        let rest = request
            .uri()
            .path_and_query()
            .map_or("/", |rest| rest.as_str());
        return Redirect::permanent(&format!("https://{host}{rest}")).into_response();
    }
    // A proxy that says nothing: HTTPS once RAST saw it work here.
    let proto = proto.unwrap_or(if live { "https" } else { "http" });
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let visitor = peer.map(|peer| auth::client_ip(request.headers(), peer, &state.config));
    match found.who {
        Who::Everyone => {}
        Who::Network => {
            let from = peer
                .map(|peer| {
                    // Without its trust in them, RAST listens to no proxy.
                    let proxies: &[IpNet] = match state.config.trust_forwarded_headers {
                        true => &state.config.trusted_proxies,
                        false => &[],
                    };
                    came_from(request.headers(), peer, proxies)
                })
                .unwrap_or_default();
            if !are_at_home(&from, &home(&state.db).await) {
                return page(
                    StatusCode::FORBIDDEN,
                    &found.label,
                    "This address is open on the owner's own network only.",
                );
            }
        }
        Who::Accounts => {
            if request.uri().path() == ENTER_PATH {
                return hand_in(state, &found, proto, request.uri()).await;
            }
            if !has_pass(&state.db, &found.domain, request.headers()).await {
                return send_to_rast(state, &found, &request);
            }
        }
    }
    // The pass is RAST's business, not the program's.
    hide_pass(request.headers_mut());
    let subpath = request.uri().path().to_string();
    let site = Site::Domain {
        proto,
        rast_host: domains::rast_host(&state.config),
    };
    let away = || {
        page(
            StatusCode::BAD_GATEWAY,
            &found.label,
            "This program is not running right now. Try again in a moment.",
        )
    };
    let stream = match timeout(CONNECT, TcpStream::connect((found.address, found.port))).await {
        Ok(Ok(stream)) => stream,
        _ => return away(),
    };
    let _ = stream.set_nodelay(true);
    if !found.tls {
        return serve::proxy(stream, &subpath, request, &site, proto, visitor).await;
    }
    let Some(connector) = any_certificate() else {
        return away();
    };
    match timeout(CONNECT, connector.connect(server_name(), stream)).await {
        Ok(Ok(stream)) => serve::proxy(stream, &subpath, request, &site, proto, visitor).await,
        _ => away(),
    }
}

/// Without a pass: people go to RAST and come back; programs get an answer
/// they understand.
fn send_to_rast(state: &Front, found: &ServerDomain, request: &Request) -> Response {
    let is_page = matches!(*request.method(), Method::GET | Method::HEAD)
        && request
            .headers()
            .get(header::ACCEPT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|accept| accept.contains("text/html"));
    let Some(rast) = state.config.public_url.as_deref().filter(|_| is_page) else {
        return page(
            StatusCode::UNAUTHORIZED,
            &found.label,
            "Sign in to RAST to open this address.",
        );
    };
    let path = request
        .uri()
        .path_and_query()
        .map_or("/", |path| path.as_str());
    // The sign-in page, which goes on to [`enter`] when they are signed in.
    let to = format!(
        "{}/?enter={}&to={}",
        rast.trim_end_matches('/'),
        encoded(&found.domain),
        encoded(safe_path(path)),
    );
    let mut response = Redirect::to(&to).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// Trade a ticket for a pass.
async fn hand_in(state: &Front, found: &ServerDomain, proto: &str, uri: &Uri) -> Response {
    let expired = || {
        page(
            StatusCode::FORBIDDEN,
            &found.label,
            "This sign-in took too long. Open the address again.",
        )
    };
    let Some(ticket) = query_of(uri, "ticket") else {
        return expired();
    };
    // Gone with its first use.
    let session: Option<String> = sqlx::query_scalar(
        "DELETE FROM server_domain_passes
         WHERE token_hash = ? AND kind = 'ticket' AND domain = ? AND expires_at > ?
         RETURNING session_id",
    )
    .bind(session::hash_token(&ticket))
    .bind(&found.domain)
    .bind(now_ms())
    .fetch_optional(&state.db)
    .await
    .unwrap_or(None);
    let Some(session) = session else {
        return expired();
    };
    let Ok(pass) = keep(&state.db, "pass", &found.domain, &session, PASS_MS).await else {
        return expired();
    };
    let secure = proto == "https";
    let cookie = format!(
        "{}={pass}; Path=/; HttpOnly; SameSite=Lax; Max-Age={}{}",
        if secure { PASS } else { PLAIN_PASS },
        PASS_MS / 1000,
        if secure { "; Secure" } else { "" },
    );
    let to = query_of(uri, "to").unwrap_or_default();
    let mut response = Redirect::to(safe_path(&to)).into_response();
    let headers = response.headers_mut();
    headers.insert(header::SET_COOKIE, auth::cookie_header(cookie));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

/// Keep a new secret's hash; the secret itself goes to the visitor.
async fn keep(
    pool: &SqlitePool,
    kind: &str,
    domain: &str,
    session: &str,
    lasts: i64,
) -> AppResult<String> {
    let token = session::random_token();
    sqlx::query(
        "INSERT INTO server_domain_passes (token_hash, kind, domain, session_id, expires_at)
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(session::hash_token(&token))
    .bind(kind)
    .bind(domain)
    .bind(session)
    .bind(now_ms() + lasts)
    .execute(pool)
    .await?;
    Ok(token)
}

/// Whether the visitor's cookie is a pass for this domain whose RAST session
/// and account are still good.
async fn has_pass(pool: &SqlitePool, domain: &str, headers: &HeaderMap) -> bool {
    let given = auth::cookie_values(headers, PASS)
        .into_iter()
        .chain(auth::cookie_values(headers, PLAIN_PASS));
    for pass in given.take(4) {
        let good: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM server_domain_passes p
             JOIN sessions s ON s.id = p.session_id
             JOIN users u ON u.id = s.user_id
             WHERE p.token_hash = ? AND p.kind = 'pass' AND p.domain = ? AND p.expires_at > ?
               AND s.revoked_at IS NULL AND s.expires_at > ? AND u.active = 1",
        )
        .bind(session::hash_token(&pass))
        .bind(domain)
        .bind(now_ms())
        .bind(now_ms())
        .fetch_optional(pool)
        .await
        .unwrap_or(None);
        if good.is_some() {
            return true;
        }
    }
    false
}

fn hide_pass(headers: &mut HeaderMap) {
    let kept: Vec<String> = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .map(str::trim)
        .filter(|part| {
            let name = part.split('=').next().unwrap_or("").trim();
            !part.is_empty() && name != PASS && name != PLAIN_PASS
        })
        .map(str::to_string)
        .collect();
    headers.remove(header::COOKIE);
    if !kept.is_empty() {
        if let Ok(value) = HeaderValue::from_str(&kept.join("; ")) {
            headers.insert(header::COOKIE, value);
        }
    }
}

/// GET /api/domains/enter: where RAST gives somebody who is signed in a
/// ticket for a domain, and sends them back there.
pub async fn enter(state: &AppState, user: &AuthUser, uri: &Uri) -> Response {
    let domain = query_of(uri, "domain").unwrap_or_default();
    let to = query_of(uri, "to").unwrap_or_default();
    let to = safe_path(&to);
    // Only to a domain an administrator added here for accounts.
    let found = match find(&state.db, &domain).await {
        Ok(Some(found)) if found.enabled && found.who == Who::Accounts => found,
        Ok(_) => {
            return page(
                StatusCode::NOT_FOUND,
                "Nothing here",
                "This address does not ask for a RAST account.",
            )
        }
        Err(error) => return error.into_response(),
    };
    // The session of one app's window is not the person's own.
    let whole: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM sessions WHERE id = ? AND window_app IS NULL")
            .bind(&user.session_id)
            .fetch_optional(&state.db)
            .await
            .unwrap_or(None);
    if whole.is_none() || user.must_change_password {
        return page(
            StatusCode::FORBIDDEN,
            &found.label,
            "Open this address in your own browser, signed in to RAST.",
        );
    }
    let ticket = match keep(
        &state.db,
        "ticket",
        &found.domain,
        &user.session_id,
        TICKET_MS,
    )
    .await
    {
        Ok(ticket) => ticket,
        Err(error) => return error.into_response(),
    };
    let scheme = if found.state == "live" {
        "https"
    } else {
        "http"
    };
    let mut response = Redirect::to(&format!(
        "{scheme}://{}{ENTER_PATH}?ticket={ticket}&to={}",
        found.domain,
        encoded(to)
    ))
    .into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

// ---------------------------------------------------------------- HTTPS inside

fn server_name() -> rustls_pki_types::ServerName<'static> {
    rustls_pki_types::ServerName::try_from("localhost").expect("a name")
}

/// Programs on this server have certificates they made themselves; the
/// connection never leaves the server.
fn any_certificate() -> Option<tokio_rustls::TlsConnector> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .ok()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(OwnServer(provider)))
        .with_no_client_auth();
    Some(tokio_rustls::TlsConnector::from(Arc::new(config)))
}

#[derive(Debug)]
struct OwnServer(Arc<rustls::crypto::CryptoProvider>);

impl rustls::client::danger::ServerCertVerifier for OwnServer {
    fn verify_server_cert(
        &self,
        _: &rustls_pki_types::CertificateDer<'_>,
        _: &[rustls_pki_types::CertificateDer<'_>],
        _: &rustls_pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls_pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls_pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    #[test]
    fn at_home_is_the_network_tailscale_or_the_same_connection() {
        let home = Home {
            v4: Some(ip("203.0.113.7")),
            v6: Some(ip("2001:db8:1:2::9")),
            asked_at: 0,
        };
        for visitor in [
            "127.0.0.1",
            "192.168.1.20",
            "10.0.0.4",
            "100.101.102.103",
            "203.0.113.7",
            "2001:db8:1:2:aaaa::1",
            "::ffff:192.168.1.20",
        ] {
            assert!(are_at_home(&[ip(visitor)], &home), "{visitor}");
        }
        for visitor in ["203.0.113.8", "198.51.100.1", "2001:db8:1:3::9"] {
            assert!(!are_at_home(&[ip(visitor)], &home), "{visitor}");
        }
        // One made-up address does not help, and neither does none.
        assert!(!are_at_home(
            &[ip("198.51.100.1"), ip("192.168.1.20")],
            &home
        ));
        assert!(!are_at_home(&[], &home));
    }

    #[test]
    fn a_made_up_address_is_seen_through() {
        let proxies: Vec<IpNet> = vec!["127.0.0.1/32".parse().unwrap()];
        let proxy = ip("127.0.0.1");
        let headers = |list: &[(&'static str, &'static str)]| {
            let mut headers = HeaderMap::new();
            for (name, value) in list {
                headers.append(*name, HeaderValue::from_static(value));
            }
            headers
        };
        let from =
            |list: &[(&'static str, &'static str)]| came_from(&headers(list), proxy, &proxies);
        // Cloudflare says both.
        assert_eq!(
            from(&[
                ("cf-connecting-ip", "198.51.100.1"),
                ("x-forwarded-for", "198.51.100.1")
            ]),
            [ip("198.51.100.1"), ip("198.51.100.1")]
        );
        // The visitor's own claims stand in front of what the proxy adds.
        assert_eq!(
            from(&[("x-forwarded-for", "192.168.1.5, 198.51.100.1")]),
            [ip("198.51.100.1")]
        );
        assert_eq!(
            from(&[
                ("x-forwarded-for", "198.51.100.1"),
                ("cf-connecting-ip", "192.168.1.5")
            ]),
            [ip("198.51.100.1"), ip("192.168.1.5")]
        );
        assert!(from(&[("cf-connecting-ip", "192.168.1.5")]).is_empty());
        assert!(from(&[("x-real-ip", "192.168.1.5")]).is_empty());
        assert_eq!(from(&[]), [proxy]);
        // A proxy RAST was not told about.
        let unknown = headers(&[("x-forwarded-for", "192.168.1.5")]);
        assert!(came_from(&unknown, proxy, &[]).is_empty());
    }

    #[test]
    fn private_answers_stay_out_of_shared_caches() {
        let answer = |given: &'static str| {
            let mut response = StatusCode::OK.into_response();
            if !given.is_empty() {
                response
                    .headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static(given));
            }
            for_this_visitor_only(&mut response);
            assert_eq!(
                response.headers()["cloudflare-cdn-cache-control"],
                "no-store"
            );
            response.headers()[header::CACHE_CONTROL]
                .to_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(answer(""), "private");
        assert_eq!(
            answer("public, max-age=600, s-maxage=900"),
            "private, max-age=600"
        );
        assert_eq!(answer("no-store"), "private, no-store");
    }

    #[test]
    fn people_only_come_back_to_the_same_site() {
        assert_eq!(safe_path("/notes?x=1#a"), "/notes?x=1#a");
        for bad in [
            "",
            "https://evil.example",
            "//evil.example",
            "/\\evil.example",
            "javascript:alert(1)",
            "/a\nb",
            "/.well-known/rast-enter?ticket=x",
        ] {
            assert_eq!(safe_path(bad), "/", "{bad:?}");
        }
    }

    #[test]
    fn the_program_never_sees_the_pass() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("a=1; __Host-rast-pass=secret; b=2"),
        );
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("rast-pass=secret; rast-passage=3"),
        );
        hide_pass(&mut headers);
        assert_eq!(headers[header::COOKIE], "a=1; b=2; rast-passage=3");
        let mut only = HeaderMap::new();
        only.insert(header::COOKIE, HeaderValue::from_static("rast-pass=x"));
        hide_pass(&mut only);
        assert!(!only.contains_key(header::COOKIE));
    }

    async fn pool() -> (tempfile::TempDir, SqlitePool) {
        let folder = tempfile::tempdir().unwrap();
        let pool = crate::db::connect(&folder.path().join("rast.db"), 2)
            .await
            .unwrap();
        let now = now_ms();
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash, role, active, created_at, updated_at)
             VALUES (1, 'ana', 'Ana', 'x', 'user', 1, ?, ?)",
        )
        .bind(now)
        .bind(now)
        .execute(&pool)
        .await
        .unwrap();
        for id in ["one", "two"] {
            sqlx::query("INSERT INTO sessions (id, user_id, token_hash, created_at, expires_at, last_seen_at) VALUES (?, 1, ?, ?, ?, ?)")
                .bind(id).bind(id.as_bytes()).bind(now).bind(now + 1_000_000).bind(now)
                .execute(&pool).await.unwrap();
        }
        for name in ["notes.example.com", "game.example.com"] {
            sqlx::query("INSERT INTO server_domains (domain, port, created_at, changed_at) VALUES (?, 3080, 0, 0)")
                .bind(name).execute(&pool).await.unwrap();
        }
        (folder, pool)
    }

    fn with(cookie: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, HeaderValue::from_str(cookie).unwrap());
        headers
    }

    #[tokio::test]
    async fn a_pass_is_for_one_domain_and_ends_with_the_session() {
        let (_folder, pool) = pool().await;
        let name = "notes.example.com";
        let pass = keep(&pool, "pass", name, "one", PASS_MS).await.unwrap();
        let ticket = keep(&pool, "ticket", name, "one", TICKET_MS).await.unwrap();
        let mine = with(&format!("{PASS}={pass}"));
        assert!(has_pass(&pool, name, &mine).await);
        assert!(!has_pass(&pool, "game.example.com", &mine).await);
        assert!(!has_pass(&pool, name, &with(&format!("{PASS}={ticket}"))).await);
        assert!(!has_pass(&pool, name, &with(&format!("{PASS}=guess"))).await);
        assert!(!has_pass(&pool, name, &HeaderMap::new()).await);
        // Signing out of RAST ends it, and so does a disabled account.
        sqlx::query("UPDATE sessions SET revoked_at = 1 WHERE id = 'one'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(!has_pass(&pool, name, &mine).await);
        let other = keep(&pool, "pass", name, "two", PASS_MS).await.unwrap();
        let other = with(&format!("{PASS}={other}"));
        assert!(has_pass(&pool, name, &other).await);
        sqlx::query("UPDATE users SET active = 0")
            .execute(&pool)
            .await
            .unwrap();
        assert!(!has_pass(&pool, name, &other).await);
        // An old one is over.
        let old = keep(&pool, "pass", name, "two", -1).await.unwrap();
        assert!(!has_pass(&pool, name, &with(&format!("{PASS}={old}"))).await);
    }
}
