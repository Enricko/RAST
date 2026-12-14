//! Web apps at domains of their own, wherever the domain was bought.
//!
//! A domain's DNS leads to this server's tunnel or reverse proxy, which hands
//! every name it has no rule for to RAST's listener for apps (`apps_bind`).
//! That listener answers for the domains in `web_app_domains` and nothing
//! else: RAST's desktop and API are not behind it.
//!
//! A domain is checked the way visitors reach it: RAST asks the domain's own
//! nameservers where it leads and fetches [`PROBE_PATH`] from there. Only
//! this server knows the answer ([`StudioManager::probe_answer`]).

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware,
    response::{IntoResponse, Redirect, Response},
    Router,
};
use hyper_util::rt::TokioIo;
use mail_auth::hickory_resolver::{
    config::{NameServerConfig, ResolverConfig},
    net::runtime::TokioRuntimeProvider,
    proto::rr::{Name, RData, RecordType},
    TokioResolver,
};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::TcpStream,
    time::timeout,
};

use super::{changed, get_project, owner_may_run, serve, SandboxProject};
use crate::{
    config::Config,
    db::{get_setting, now_ms, set_setting},
    error::{AppError, AppResult},
    state::AppState,
};

/// Where a domain's check is answered.
pub const PROBE_PATH: &str = "/.well-known/rast-web-app";
/// Asked by a web server before it gets a certificate for a name (Caddy's
/// `ask`): `?domain=` is an app's (200) or not (404).
pub const ASK_PATH: &str = "/.well-known/rast-web-app-domain";
const TARGET: &str = "webapps.domainTarget";
const BASE: &str = "webapps.baseDomain";
/// After an app's name, the address of its staged deployment.
pub const STAGING: &str = "--staging";
const MAX_DOMAINS: i64 = 20;
const STEP: Duration = Duration::from_secs(8);
/// How often the background looks for domains to check.
const ROUND: Duration = Duration::from_secs(30);
const MINUTE: i64 = 60_000;

// ---------------------------------------------------------------- target

/// Where domains have to lead, chosen once for the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
pub enum Target {
    /// A Cloudflare Tunnel, by its id.
    Tunnel(String),
    /// A host name that leads to this server.
    Hostname(String),
    /// This server's public address.
    Address(IpAddr),
}

/// A record to make at the domain's DNS provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Record {
    pub kind: &'static str,
    /// As providers ask for it: `@` for the domain itself, else the part in
    /// front of it.
    pub name: String,
    pub value: String,
}

impl Target {
    pub fn checked(self) -> AppResult<Self> {
        match self {
            Self::Tunnel(id) => {
                let id = id.trim().to_ascii_lowercase();
                let id = id.strip_suffix(".cfargotunnel.com").unwrap_or(&id);
                uuid::Uuid::parse_str(id)
                    .map(|id| Self::Tunnel(id.as_hyphenated().to_string()))
                    .map_err(|_| {
                        AppError::bad_request(
                            "a tunnel's ID looks like 1b2c3d4e-0000-4000-8000-123456789abc",
                        )
                    })
            }
            Self::Hostname(name) => clean_domain(&name).map(Self::Hostname),
            address => Ok(address),
        }
    }

    pub fn record(&self, domain: &str, zone: Option<&str>) -> Record {
        let name = match zone {
            Some(zone) if zone == domain => "@".to_string(),
            Some(zone) => domain
                .strip_suffix(zone)
                .and_then(|front| front.strip_suffix('.'))
                .unwrap_or(domain)
                .to_string(),
            None => domain.to_string(),
        };
        let (kind, value) = match self {
            Self::Tunnel(id) => ("CNAME", format!("{id}.cfargotunnel.com")),
            Self::Hostname(host) => ("CNAME", host.clone()),
            Self::Address(ip @ IpAddr::V4(_)) => ("A", ip.to_string()),
            Self::Address(ip) => ("AAAA", ip.to_string()),
        };
        Record { kind, name, value }
    }
}

pub async fn target(pool: &SqlitePool) -> Option<Target> {
    serde_json::from_str(&get_setting(pool, TARGET).await?).ok()
}

pub async fn set_target(pool: &SqlitePool, target: Target) -> AppResult<Target> {
    let target = target.checked()?;
    let text = serde_json::to_string(&target).map_err(|e| AppError::internal(e.to_string()))?;
    set_setting(pool, TARGET, &text).await?;
    Ok(target)
}

/// The domain every app gets a name under (`<name>.<base>`), when chosen.
pub async fn base_domain(pool: &SqlitePool) -> Option<String> {
    get_setting(pool, BASE)
        .await
        .filter(|base| !base.is_empty())
}

/// Choose the base domain, or none with an empty name.
pub async fn set_base_domain(state: &AppState, raw: &str) -> AppResult<Option<String>> {
    if raw.trim().is_empty() {
        set_setting(&state.db, BASE, "").await?;
        return Ok(None);
    }
    let base = clean_domain(raw)?;
    if let Some(rast) = rast_host(&state.config) {
        if rast == base {
            return Err(AppError::conflict(
                "this is RAST's own address; choose a domain for the apps only, such as apps.example.com",
            ));
        }
    }
    set_setting(&state.db, BASE, &base).await?;
    Ok(Some(base))
}

/// The app's own name under the base domain, and its staging name.
pub fn base_urls(base: &str, slug: &str) -> (String, String) {
    (
        format!("https://{slug}.{base}/"),
        format!("https://{slug}{STAGING}.{base}/"),
    )
}

/// The app a name under the base domain is for, and whether it is the
/// staging name.
async fn under_base(pool: &SqlitePool, host: &str) -> AppResult<Option<(SandboxProject, bool)>> {
    let Some(base) = base_domain(pool).await else {
        return Ok(None);
    };
    let Some(label) = host.strip_suffix(&format!(".{base}")) else {
        return Ok(None);
    };
    if label.is_empty() || label.contains('.') {
        return Ok(None);
    }
    let (slug, staged) = match label.strip_suffix(STAGING) {
        Some(slug) => (slug, true),
        None => (label, false),
    };
    Ok(super::get_project_by_slug(pool, slug)
        .await?
        .map(|project| (project, staged)))
}

/// Whether the app answers at that name now: it is live, or it has a
/// staged deployment.
async fn answers(state: &AppState, project: &SandboxProject, staged: bool) -> AppResult<bool> {
    if !owner_may_run(&state.db, project.owner_id).await? {
        return Ok(false);
    }
    if staged {
        return Ok(super::deploy::staged(&state.db, &project.id)
            .await?
            .is_some());
    }
    Ok(project.deployed)
}

// ---------------------------------------------------------------- domains

/// What DNS said about a domain.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Dns {
    /// The domain whose DNS it is part of (`example.com` for
    /// `shop.example.com`).
    pub zone: Option<String>,
    pub nameservers: Vec<String>,
    /// The zone's DNS is at Cloudflare.
    pub cloudflare: bool,
    pub cname: Option<String>,
    pub addresses: Vec<IpAddr>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Domain {
    pub domain: String,
    #[serde(skip)]
    pub project_id: String,
    /// `waiting`, `insecure` (leads here, without HTTPS) or `live`.
    pub state: String,
    pub detail: String,
    pub dns: Dns,
    /// What to make at the DNS provider, once [`target`] is chosen.
    pub record: Option<Record>,
    pub created_at: i64,
    #[serde(skip)]
    pub changed_at: i64,
    pub checked_at: Option<i64>,
}

/// A domain name as it is kept: lower case ASCII. Names in other scripts
/// arrive in their `xn--` form (the window converts them).
pub fn clean_domain(raw: &str) -> AppResult<String> {
    let name = raw.trim().trim_end_matches('.').to_ascii_lowercase();
    let labels: Vec<&str> = name.split('.').collect();
    let good = |label: &&str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let last_is_a_number = labels
        .last()
        .is_some_and(|last| last.bytes().all(|b| b.is_ascii_digit()));
    if name.len() > 253 || labels.len() < 2 || !labels.iter().all(good) || last_is_a_number {
        return Err(AppError::bad_request(
            "write the domain on its own, such as example.com or shop.example.com",
        ));
    }
    Ok(name)
}

/// The host RAST itself is at.
fn rast_host(config: &Config) -> Option<String> {
    let url: axum::http::Uri = config.public_url.as_deref()?.parse().ok()?;
    Some(url.host()?.to_ascii_lowercase())
}

fn row_to_domain(row: &sqlx::sqlite::SqliteRow, target: Option<&Target>) -> Domain {
    let domain: String = row.get("domain");
    let dns: Dns = serde_json::from_str(row.get("dns")).unwrap_or_default();
    Domain {
        record: target.map(|target| target.record(&domain, dns.zone.as_deref())),
        domain,
        project_id: row.get("project_id"),
        state: row.get("state"),
        detail: row.get("detail"),
        dns,
        created_at: row.get("created_at"),
        changed_at: row.get("changed_at"),
        checked_at: row.get("checked_at"),
    }
}

pub async fn of_project(pool: &SqlitePool, project: &str) -> AppResult<Vec<Domain>> {
    let target = target(pool).await;
    let rows =
        sqlx::query("SELECT * FROM web_app_domains WHERE project_id = ? ORDER BY created_at")
            .bind(project)
            .fetch_all(pool)
            .await?;
    Ok(rows
        .iter()
        .map(|row| row_to_domain(row, target.as_ref()))
        .collect())
}

async fn find(pool: &SqlitePool, domain: &str) -> AppResult<Option<Domain>> {
    let row = sqlx::query("SELECT * FROM web_app_domains WHERE domain = ?")
        .bind(domain)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(|row| row_to_domain(row, None)))
}

pub async fn add(state: &AppState, project: &SandboxProject, raw: &str) -> AppResult<String> {
    let domain = clean_domain(raw)?;
    if rast_host(&state.config).as_deref() == Some(&domain) {
        return Err(AppError::conflict(
            "RAST itself is at this address; choose another one for the app",
        ));
    }
    if let Some(there) = find(&state.db, &domain).await? {
        let owner = get_project(&state.db, &there.project_id).await?;
        return Err(AppError::conflict(format!(
            "{domain} belongs to {} already",
            owner.map_or_else(|| "another app".into(), |p| p.name)
        )));
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM web_app_domains WHERE project_id = ?")
            .bind(&project.id)
            .fetch_one(&state.db)
            .await?;
    if count >= MAX_DOMAINS {
        return Err(AppError::conflict(format!(
            "an app may have {MAX_DOMAINS} domains"
        )));
    }
    let now = now_ms();
    sqlx::query(
        "INSERT INTO web_app_domains (domain, project_id, created_at, changed_at)
         VALUES (?, ?, ?, ?)",
    )
    .bind(&domain)
    .bind(&project.id)
    .bind(now)
    .bind(now)
    .execute(&state.db)
    .await?;
    changed(state, project, "domains");
    Ok(domain)
}

pub async fn remove(state: &AppState, project: &SandboxProject, domain: &str) -> AppResult<()> {
    let gone = sqlx::query("DELETE FROM web_app_domains WHERE domain = ? AND project_id = ?")
        .bind(domain)
        .bind(&project.id)
        .execute(&state.db)
        .await?;
    if gone.rows_affected() == 0 {
        return Err(AppError::NotFound("this app has no such domain"));
    }
    changed(state, project, "domains");
    Ok(())
}

// ---------------------------------------------------------------- checking

/// Look where a domain leads now, and keep what was found.
pub async fn check(state: &AppState, project: &SandboxProject, domain: &str) -> AppResult<()> {
    let before = find(&state.db, domain)
        .await?
        .filter(|one| one.project_id == project.id)
        .ok_or(AppError::NotFound("this app has no such domain"))?;
    let dns = look_up(domain).await;
    let (now_state, detail) = judge(domain, &dns, &state.studio.probe_answer).await;
    let now = now_ms();
    let moved = before.state != now_state;
    sqlx::query(
        "UPDATE web_app_domains SET state = ?, detail = ?, dns = ?, checked_at = ?, changed_at = ?
         WHERE domain = ? AND project_id = ?",
    )
    .bind(now_state)
    .bind(&detail)
    .bind(serde_json::to_string(&dns).unwrap_or_else(|_| "{}".into()))
    .bind(now)
    .bind(if moved { now } else { before.changed_at })
    .bind(domain)
    .bind(&project.id)
    .execute(&state.db)
    .await?;
    if moved {
        tracing::info!(domain, state = now_state, "a web app's domain changed");
    }
    if moved || detail != before.detail || dns != before.dns {
        changed(state, project, "domains");
    }
    Ok(())
}

/// Check domains that wait every minute for a day after something changed,
/// later every half hour, and the live ones four times a day.
fn due(domain: &Domain, now: i64) -> bool {
    let Some(checked) = domain.checked_at else {
        return true;
    };
    let every = if domain.state == "live" {
        6 * 60 * MINUTE
    } else if now - domain.changed_at < 24 * 60 * MINUTE {
        MINUTE
    } else {
        30 * MINUTE
    };
    now - checked >= every
}

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(ROUND).await;
            let rows = match sqlx::query("SELECT * FROM web_app_domains")
                .fetch_all(&state.db)
                .await
            {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::warn!(%error, "cannot read the web apps' domains");
                    continue;
                }
            };
            for row in &rows {
                let domain = row_to_domain(row, None);
                if !due(&domain, now_ms()) {
                    continue;
                }
                let Ok(Some(project)) = get_project(&state.db, &domain.project_id).await else {
                    continue;
                };
                if let Err(error) = check(&state, &project, &domain.domain).await {
                    tracing::debug!(domain = domain.domain, %error, "a domain's check failed");
                }
            }
        }
    });
}

/// What a check means for people who open the domain.
async fn judge(domain: &str, dns: &Dns, answer: &str) -> (&'static str, String) {
    if dns.addresses.is_empty() {
        let why = match &dns.cname {
            Some(to) if to.ends_with(".cfargotunnel.com") => format!(
                "{domain} leads to a tunnel, which works once its DNS is at Cloudflare, in the tunnel's account, with the record's proxy on."
            ),
            Some(to) => format!("{domain} leads to {to}, which has no address."),
            None => format!("DNS has no record for {domain} yet."),
        };
        return ("waiting", why);
    }
    let secure = probe(domain, &dns.addresses, 443, true).await;
    if secure.as_ref().is_ok_and(|found| found.is(answer)) {
        return ("live", format!("https://{domain} opens this app."));
    }
    let plain = probe(domain, &dns.addresses, 80, false).await;
    if plain.as_ref().is_ok_and(|found| found.is(answer)) {
        return (
            "insecure",
            format!("{domain} leads here. Its certificate for HTTPS is still missing."),
        );
    }
    let why = match secure.or(plain) {
        Ok(Found { status, .. }) => format!(
            "{domain} leads to a server that answers with HTTP {status} instead of this app. Check the record's value, and that the tunnel or proxy hands this name to RAST."
        ),
        Err(why) => format!("{domain} has an address, but nothing answers there yet ({why})."),
    };
    ("waiting", why)
}

struct Found {
    status: u16,
    text: String,
}

impl Found {
    fn is(&self, answer: &str) -> bool {
        self.status == 200 && self.text == answer
    }
}

/// Fetch [`PROBE_PATH`] from the addresses DNS gave, as a browser would reach
/// them.
async fn probe(domain: &str, at: &[IpAddr], port: u16, tls: bool) -> Result<Found, String> {
    let mut last = "no address".to_string();
    for ip in at.iter().take(3) {
        let attempt = async {
            let stream = TcpStream::connect(SocketAddr::new(*ip, port))
                .await
                .map_err(|e| e.to_string())?;
            if !tls {
                return fetch(stream, domain).await;
            }
            let roots = rustls::RootCertStore {
                roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
            };
            let config = rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_root_certificates(roots)
            .with_no_client_auth();
            let name = rustls_pki_types::ServerName::try_from(domain.to_string())
                .map_err(|e| e.to_string())?;
            let stream = tokio_rustls::TlsConnector::from(Arc::new(config))
                .connect(name, stream)
                .await
                .map_err(|e| e.to_string())?;
            fetch(stream, domain).await
        };
        match timeout(STEP, attempt).await {
            Ok(Ok(found)) => return Ok(found),
            Ok(Err(why)) => last = why,
            Err(_) => last = "no answer in time".into(),
        }
    }
    Err(last)
}

async fn fetch<S>(stream: S, domain: &str) -> Result<Found, String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = hyper::Request::get(PROBE_PATH)
        .header(header::HOST, domain)
        .header(header::USER_AGENT, "RAST")
        .header(header::ACCEPT, "text/plain")
        .body(Body::empty())
        .map_err(|e| e.to_string())?;
    let answer = sender
        .send_request(request)
        .await
        .map_err(|e| e.to_string())?;
    let status = answer.status().as_u16();
    let text = axum::body::to_bytes(Body::new(answer.into_body()), 4096)
        .await
        .map(|body| String::from_utf8_lossy(&body).trim().to_string())
        .unwrap_or_default();
    Ok(Found { status, text })
}

// ---------------------------------------------------------------- DNS

/// The system's DNS without a cache of our own.
fn system_dns() -> Option<TokioResolver> {
    let mut builder = TokioResolver::builder_tokio().ok()?;
    let options = builder.options_mut();
    options.cache_size = 0;
    options.timeout = Duration::from_secs(3);
    options.attempts = 2;
    builder.build().ok()
}

/// Ask these nameservers themselves: a record made a minute ago is there,
/// while other resolvers may remember for a while that there was none.
fn dns_at(servers: &[IpAddr]) -> Option<TokioResolver> {
    let servers = servers
        .iter()
        .copied()
        .map(NameServerConfig::udp_and_tcp)
        .collect::<Vec<_>>();
    if servers.is_empty() {
        return None;
    }
    let mut builder = TokioResolver::builder_with_config(
        ResolverConfig::from_name_servers(servers),
        TokioRuntimeProvider::default(),
    );
    let options = builder.options_mut();
    options.cache_size = 0;
    options.timeout = Duration::from_secs(3);
    options.attempts = 2;
    options.recursion_desired = false;
    options.preserve_intermediates = true;
    builder.build().ok()
}

async fn ask(dns: &TokioResolver, name: &str, kind: RecordType) -> Vec<RData> {
    let Ok(mut name) = Name::from_ascii(name) else {
        return Vec::new();
    };
    name.set_fqdn(true);
    match timeout(STEP, dns.lookup(name, kind)).await {
        Ok(Ok(found)) => found
            .answers()
            .iter()
            .map(|record| record.data.clone())
            .collect(),
        _ => Vec::new(),
    }
}

fn host_of(name: &Name) -> String {
    name.to_ascii().trim_end_matches('.').to_ascii_lowercase()
}

async fn addresses(dns: &TokioResolver, name: &str) -> (Vec<IpAddr>, Option<String>) {
    let (four, six) = tokio::join!(
        ask(dns, name, RecordType::A),
        ask(dns, name, RecordType::AAAA)
    );
    let mut ips = Vec::new();
    let mut cname = None;
    for data in four.into_iter().chain(six) {
        match data {
            RData::A(ip) => ips.push(IpAddr::V4(ip.0)),
            RData::AAAA(ip) => ips.push(IpAddr::V6(ip.0)),
            RData::CNAME(to) if cname.is_none() => cname = Some(host_of(&to.0)),
            _ => {}
        }
    }
    (ips, cname)
}

async fn look_up(domain: &str) -> Dns {
    let mut found = Dns::default();
    let Some(system) = system_dns() else {
        return found;
    };
    // The zone: the nearest name upwards that has nameservers.
    let mut name = domain;
    while name.contains('.') {
        let servers: Vec<String> = ask(&system, name, RecordType::NS)
            .await
            .iter()
            .filter_map(|data| match data {
                RData::NS(server) => Some(host_of(&server.0)),
                _ => None,
            })
            .collect();
        if !servers.is_empty() {
            found.zone = Some(name.to_string());
            found.nameservers = servers;
            found.nameservers.sort();
            break;
        }
        name = name.split_once('.').map_or("", |(_, rest)| rest);
    }
    found.cloudflare = found
        .nameservers
        .iter()
        .any(|server| server.ends_with(".ns.cloudflare.com"));

    let mut servers = Vec::new();
    for server in found.nameservers.iter().take(3) {
        let (ips, _) = addresses(&system, server).await;
        // One of each family per server; IPv4 first.
        servers.extend(ips.iter().find(|ip| ip.is_ipv4()));
        if servers.is_empty() {
            servers.extend(ips.first());
        }
    }
    if let Some(own) = dns_at(&servers) {
        (found.addresses, found.cname) = addresses(&own, domain).await;
    }
    if found.addresses.is_empty() {
        // A CNAME that leaves the zone, or nameservers that keep quiet.
        let (ips, cname) = match &found.cname {
            Some(to) => (addresses(&system, to).await.0, None),
            None => addresses(&system, domain).await,
        };
        found.addresses = ips;
        found.cname = found.cname.or(cname);
    }
    found.addresses.truncate(8);
    found
}

// ---------------------------------------------------------------- serving

/// The listener for domains: no route of RAST's own.
pub fn router(state: AppState) -> Router {
    Router::new()
        .fallback(serve_domain)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::security::autoblock::guard,
        ))
        .with_state(state)
}

/// The name in a request's Host, without its port.
fn asked_host(request: &Request) -> Option<String> {
    let host = match request.uri().host() {
        Some(host) => host,
        None => request.headers().get(header::HOST)?.to_str().ok()?,
    };
    let host = host.rsplit_once(':').map_or(host, |(name, _)| name);
    Some(host.trim_end_matches('.').to_ascii_lowercase())
}

/// How the visitor came, as a proxy we trust says.
fn came_by(headers: &HeaderMap, peer: Option<IpAddr>, config: &Config) -> Option<&'static str> {
    let peer = peer?;
    let trusted = config.trust_forwarded_headers
        && config.trusted_proxies.iter().any(|net| net.contains(&peer));
    if !trusted {
        return Some("http");
    }
    match headers.get("x-forwarded-proto")?.to_str().ok()? {
        "https" => Some("https"),
        "http" => Some("http"),
        _ => None,
    }
}

async fn serve_domain(State(state): State<AppState>, request: Request) -> Response {
    let unknown = || {
        serve::notice(
            StatusCode::NOT_FOUND,
            "Nothing here yet",
            "This address is not connected to an app on this server.",
        )
    };
    if request.uri().path() == ASK_PATH {
        let name = request
            .uri()
            .query()
            .and_then(|query| {
                query
                    .split('&')
                    .find_map(|part| part.strip_prefix("domain="))
            })
            .unwrap_or_default()
            .to_ascii_lowercase();
        let known = async {
            if find(&state.db, &name).await?.is_some() {
                return Ok(true);
            }
            match under_base(&state.db, &name).await? {
                Some((project, staged)) => answers(&state, &project, staged).await,
                None => Ok(false),
            }
        };
        return match known.await {
            Ok(true) => StatusCode::OK.into_response(),
            Ok(false) => StatusCode::NOT_FOUND.into_response(),
            Err(e) => e.into_response(),
        };
    }
    let Some(host) = asked_host(&request) else {
        return unknown();
    };
    let domain = match find(&state.db, &host).await {
        Ok(Some(domain)) => domain,
        Ok(None) => return serve_base_name(&state, &host, request).await,
        Err(e) => return e.into_response(),
    };
    if request.uri().path() == PROBE_PATH {
        return (
            [(header::CACHE_CONTROL, "no-store")],
            state.studio.probe_answer.clone(),
        )
            .into_response();
    }
    let project = match get_project(&state.db, &domain.project_id).await {
        Ok(Some(project)) => project,
        Ok(None) => return unknown(),
        Err(e) => return e.into_response(),
    };
    match owner_may_run(&state.db, project.owner_id).await {
        Ok(true) if project.deployed => {}
        Ok(_) => return unknown(),
        Err(e) => return e.into_response(),
    }
    if project.visibility != "public" {
        // RAST's sign-in lives at RAST's own address.
        return serve::notice(
            StatusCode::FORBIDDEN,
            &project.name,
            "This app is open to people signed in to RAST, at its address there.",
        );
    }
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let proto = came_by(request.headers(), peer, &state.config);
    if proto == Some("http") && domain.state == "live" {
        let rest = request
            .uri()
            .path_and_query()
            .map_or("/", |rest| rest.as_str());
        return Redirect::permanent(&format!("https://{host}{rest}")).into_response();
    }
    let path = request.uri().path().to_string();
    let site = serve::Site::Domain {
        // A proxy that says nothing: HTTPS once RAST saw it work here.
        proto: proto.unwrap_or(if domain.state == "live" {
            "https"
        } else {
            "http"
        }),
        rast_host: rast_host(&state.config),
    };
    serve::serve_project_request(&state, &project, &path, request, &site).await
}

/// A name under the base domain: the app's live deployment, or its staged
/// one. The proxy in front of RAST gives these names their certificates.
async fn serve_base_name(state: &AppState, host: &str, request: Request) -> Response {
    let unknown = || {
        serve::notice(
            StatusCode::NOT_FOUND,
            "Nothing here yet",
            "This address is not connected to an app on this server.",
        )
    };
    let (project, staged) = match under_base(&state.db, host).await {
        Ok(Some(found)) => found,
        Ok(None) => return unknown(),
        Err(e) => return e.into_response(),
    };
    match answers(state, &project, staged).await {
        Ok(true) => {}
        Ok(false) => return unknown(),
        Err(e) => return e.into_response(),
    }
    if project.visibility != "public" {
        return serve::notice(
            StatusCode::FORBIDDEN,
            &project.name,
            "This app is open to people signed in to RAST, at its address there.",
        );
    }
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip());
    let site = serve::Site::Domain {
        proto: came_by(request.headers(), peer, &state.config).unwrap_or("https"),
        rast_host: rast_host(&state.config),
    };
    let path = request.uri().path().to_string();
    if staged {
        serve::serve_staged_request(state, &project, &path, request, &site).await
    } else {
        serve::serve_project_request(state, &project, &path, request, &site).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "1b2c3d4e-0000-4000-8000-123456789abc";

    #[test]
    fn domains_are_names_on_their_own() {
        assert_eq!(
            clean_domain(" Shop.Example.COM. ").unwrap(),
            "shop.example.com"
        );
        assert_eq!(
            clean_domain("xn--bcher-kva.example").unwrap(),
            "xn--bcher-kva.example"
        );
        for bad in [
            "",
            "localhost",
            "https://example.com",
            "example.com/path",
            "example.com:80",
            "*.example.com",
            "-a.example.com",
            "a..example.com",
            "192.168.1.1",
            "exa mple.com",
        ] {
            assert!(clean_domain(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn records_read_as_providers_ask_for_them() {
        let tunnel = Target::Tunnel(format!("{}.cfargotunnel.com", ID.to_uppercase()))
            .checked()
            .unwrap();
        assert_eq!(tunnel, Target::Tunnel(ID.into()));
        let record = tunnel.record("example.com", Some("example.com"));
        assert_eq!((record.kind, record.name.as_str()), ("CNAME", "@"));
        assert_eq!(record.value, format!("{ID}.cfargotunnel.com"));
        let address = Target::Address("203.0.113.9".parse().unwrap());
        let record = address.record("a.b.example.co.id", Some("example.co.id"));
        assert_eq!((record.kind, record.name.as_str()), ("A", "a.b"));
        assert_eq!(address.record("a.example.com", None).name, "a.example.com");
        assert!(Target::Tunnel("mine".into()).checked().is_err());
    }

    #[test]
    fn waiting_domains_are_checked_often_and_live_ones_rarely() {
        let mut domain = Domain {
            domain: "example.com".into(),
            project_id: String::new(),
            state: "waiting".into(),
            detail: String::new(),
            dns: Dns::default(),
            record: None,
            created_at: 0,
            changed_at: 0,
            checked_at: None,
        };
        assert!(due(&domain, 1));
        domain.checked_at = Some(0);
        assert!(!due(&domain, MINUTE - 1) && due(&domain, MINUTE));
        domain.checked_at = Some(48 * 60 * MINUTE);
        assert!(!due(&domain, 48 * 60 * MINUTE + MINUTE));
        domain.state = "live".into();
        domain.checked_at = Some(0);
        assert!(!due(&domain, 60 * MINUTE) && due(&domain, 6 * 60 * MINUTE));
    }

    #[tokio::test]
    async fn a_probe_tells_this_server_from_others() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let app = Router::new().route(PROBE_PATH, axum::routing::get(|| async { "mine" }));
            axum::serve(listener, app).await.unwrap();
        });
        let at = ["127.0.0.1".parse().unwrap()];
        let found = probe("example.com", &at, port, false).await.unwrap();
        assert!(found.is("mine") && !found.is("other"));
        // Speaks no TLS there.
        assert!(probe("example.com", &at, port, true).await.is_err());
        let (state, why) = judge("example.com", &Dns::default(), "mine").await;
        assert_eq!(state, "waiting");
        assert!(why.contains("no record"), "{why}");
    }

    /// `cargo test -- --ignored --nocapture real_domains`: needs the internet.
    #[tokio::test]
    #[ignore]
    async fn real_domains_are_looked_up_at_their_own_nameservers() {
        for name in ["example.com", "www.iana.org", "nothing-here.example.com"] {
            let dns = look_up(name).await;
            println!("{name}: {dns:?}");
            assert!(dns.zone.is_some() && !dns.nameservers.is_empty(), "{name}");
            assert_eq!(dns.addresses.is_empty(), name.starts_with("nothing"));
        }
        let dns = look_up("example.com").await;
        let (state, why) = judge("example.com", &dns, "mine").await;
        println!("{why}");
        assert_eq!(state, "waiting");
        assert!(why.contains("HTTP 404"), "{why}");
    }
}
