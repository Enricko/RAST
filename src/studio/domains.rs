//! Web apps at domains of their own, wherever the domain was bought.
//!
//! A domain's DNS leads to this server's tunnel or reverse proxy, which hands
//! every name it has no rule for to RAST's listener for apps (`apps_bind`).
//! That listener answers for the domains in `web_app_domains` and nothing
//! else: RAST's desktop and API are not behind it.
//!
//! Where they have to lead is the Cloudflare Tunnel RAST finds on this server
//! ([`super::tunnel`]), or what an administrator chose instead.
//!
//! A domain is checked the way visitors reach it: RAST asks the domain's own
//! nameservers where it leads and fetches [`PROBE_PATH`] from there. Only
//! this server knows the answer ([`StudioManager::probe_answer`]). When that
//! fails, [`judge`] says where the way to the app stops.
//!
//! The listener runs twice on one port: in RAST's server, and in `rast
//! domains` ([`run`], unit `rast-domains.service`), which has nothing else
//! to do. While RAST restarts or is stopped, the apps stay open there.

use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::Arc,
    time::{Duration, Instant},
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

use super::{
    changed, get_project, owner_may_run,
    serve::{self, Front},
    server_domains,
    tunnel::Tunnel,
    SandboxProject,
};
use crate::{
    apphost::site,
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
/// All ways visitors can reach this server simultaneously (Cloudflare Tunnel,
/// Public IP forwarding, and/or a Hostname / DDNS).
const WAYS: &str = "webapps.domainWays";
/// The tunnel RAST found last: it stays known while its client restarts.
const FOUND: &str = "webapps.foundTunnel";
const BASE: &str = "webapps.baseDomain";
/// What the last check of the base domain found.
const BASE_CHECK: &str = "webapps.baseDomainCheck";
/// The name under the base domain that a check asks for.
const CHECK: &str = "rast-check";
/// After an app's name, the address of its staged deployment.
pub const STAGING: &str = "--staging";
const MAX_DOMAINS: i64 = 20;
const MAX_PROBE: usize = 4096;
const STEP: Duration = Duration::from_secs(8);
const CONNECT: Duration = Duration::from_secs(4);
/// How often the background looks for domains to check.
const ROUND: Duration = Duration::from_secs(30);
/// The pauses between the checks after a domain or a record was added.
pub(super) const SOON: [Duration; 5] = [
    Duration::from_secs(3),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(20),
    Duration::from_secs(40),
];
const MINUTE: i64 = 60_000;

// ---------------------------------------------------------------- target

/// Where domains have to lead, one way for the whole server.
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

/// One concrete DNS option for a domain (Cloudflare Tunnel, Public IP, or Hostname).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordOption {
    /// `"tunnel"`, `"address"`, or `"hostname"`.
    pub via: &'static str,
    pub kind: &'static str,
    pub name: String,
    pub value: String,
    pub proxied: bool,
}

/// Multiple simultaneous ways visitors can reach this server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Ways {
    pub tunnel: Option<String>,
    pub address: Option<IpAddr>,
    pub hostname: Option<String>,
}

/// Patch for [`Ways`]: `Some(Some(v))` sets, `Some(None)` clears, `None` leaves as is.
#[derive(Debug, Clone, Default)]
pub struct WaysPatch {
    pub tunnel: Option<Option<String>>,
    pub address: Option<Option<IpAddr>>,
    pub hostname: Option<Option<String>>,
}

impl Ways {
    pub fn from_target(target: Option<&Target>) -> Self {
        let mut out = Self::default();
        if let Some(target) = target {
            match target {
                Target::Tunnel(id) => out.tunnel = Some(id.clone()),
                Target::Address(ip) => out.address = Some(*ip),
                Target::Hostname(host) => out.hostname = Some(host.clone()),
            }
        }
        out
    }

    /// A non-Cloudflare direct way (Public IP first, then Hostname).
    pub fn direct_target(&self) -> Option<Target> {
        if let Some(ip) = self.address {
            return Some(Target::Address(ip));
        }
        self.hostname.clone().map(Target::Hostname)
    }

    /// Best target for a domain given whether its DNS is at Cloudflare and the
    /// server's primary target.
    pub fn for_domain(&self, cloudflare_dns: bool, primary: Option<&Target>) -> Option<Target> {
        if !cloudflare_dns {
            if let Some(direct) = self.direct_target() {
                return Some(direct);
            }
        }
        if cloudflare_dns {
            if let Some(id) = &self.tunnel {
                if matches!(primary, None | Some(Target::Tunnel(_))) {
                    return Some(Target::Tunnel(id.clone()));
                }
            }
        }
        primary
            .cloned()
            .or_else(|| self.direct_target())
            .or_else(|| self.tunnel.clone().map(Target::Tunnel))
    }

    /// Every DNS record option available on this server for `domain`.
    pub fn records_for(&self, domain: &str, zone: Option<&str>) -> Vec<RecordOption> {
        let mut out = Vec::new();
        if let Some(id) = &self.tunnel {
            let rec = Target::Tunnel(id.clone()).record(domain, zone);
            out.push(RecordOption {
                via: "tunnel",
                kind: rec.kind,
                name: rec.name,
                value: rec.value,
                proxied: true,
            });
        }
        if let Some(ip) = self.address {
            let rec = Target::Address(ip).record(domain, zone);
            out.push(RecordOption {
                via: "address",
                kind: rec.kind,
                name: rec.name,
                value: rec.value,
                proxied: false,
            });
        }
        if let Some(host) = &self.hostname {
            let rec = Target::Hostname(host.clone()).record(domain, zone);
            out.push(RecordOption {
                via: "hostname",
                kind: rec.kind,
                name: rec.name,
                value: rec.value,
                proxied: false,
            });
        }
        out
    }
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

/// The way in an administrator chose.
pub async fn chosen(pool: &SqlitePool) -> Option<Target> {
    serde_json::from_str(&get_setting(pool, TARGET).await?).ok()
}

/// Where domains have to lead: what was chosen, else the tunnel RAST found,
/// else any configured direct way.
pub async fn target(pool: &SqlitePool) -> Option<Target> {
    if let Some(chosen) = chosen(pool).await {
        return Some(chosen);
    }
    if let Some(found) = get_setting(pool, FOUND).await {
        if let Ok(target) = Target::Tunnel(found).checked() {
            return Some(target);
        }
    }
    let stored = stored_ways(pool).await;
    stored
        .direct_target()
        .or_else(|| stored.tunnel.map(Target::Tunnel))
}

async fn stored_ways(pool: &SqlitePool) -> Ways {
    get_setting(pool, WAYS)
        .await
        .and_then(|text| serde_json::from_str::<Ways>(&text).ok())
        .unwrap_or_default()
}

/// Every way visitors can reach this server right now (Cloudflare Tunnel +
/// Public IP forwarding + Hostname / DDNS).
pub async fn ways(pool: &SqlitePool) -> Ways {
    let mut all = stored_ways(pool).await;
    if let Some(chosen) = chosen(pool).await {
        match chosen {
            Target::Tunnel(id) => {
                if all.tunnel.is_none() {
                    all.tunnel = Some(id);
                }
            }
            Target::Address(ip) => {
                if all.address.is_none() {
                    all.address = Some(ip);
                }
            }
            Target::Hostname(host) => {
                if all.hostname.is_none() {
                    all.hostname = Some(host);
                }
            }
        }
    }
    if all.tunnel.is_none() {
        if let Some(found) = get_setting(pool, FOUND).await {
            if let Ok(Target::Tunnel(id)) = Target::Tunnel(found).checked() {
                all.tunnel = Some(id);
            }
        }
    }
    all
}

/// Update one or more ways visitors reach this server simultaneously.
pub async fn set_ways(pool: &SqlitePool, patch: WaysPatch) -> AppResult<Ways> {
    let mut current = stored_ways(pool).await;
    if let Some(tunnel) = patch.tunnel {
        current.tunnel = match tunnel {
            Some(id) => match Target::Tunnel(id).checked()? {
                Target::Tunnel(clean) => Some(clean),
                _ => None,
            },
            None => None,
        };
    }
    if let Some(address) = patch.address {
        current.address = address;
    }
    if let Some(hostname) = patch.hostname {
        current.hostname = match hostname {
            Some(name) => match Target::Hostname(name).checked()? {
                Target::Hostname(clean) => Some(clean),
                _ => None,
            },
            None => None,
        };
    }
    let text = serde_json::to_string(&current).map_err(|e| AppError::internal(e.to_string()))?;
    set_setting(pool, WAYS, &text).await?;
    // Keep legacy `chosen` consistent when a previously chosen address/hostname
    // was cleared or replaced.
    if let Some(old) = chosen(pool).await {
        match old {
            Target::Address(_) if current.address.is_none() => {
                let _ = set_target(pool, None).await;
            }
            Target::Address(_) if current.address.is_some() => {
                let _ = set_target(pool, current.address.map(Target::Address)).await;
            }
            Target::Hostname(_) if current.hostname.is_none() => {
                let _ = set_target(pool, None).await;
            }
            Target::Hostname(_) if current.hostname.is_some() => {
                let _ = set_target(pool, current.hostname.clone().map(Target::Hostname)).await;
            }
            _ => {}
        }
    }
    Ok(ways(pool).await)
}

/// Per-app public access controls for each address (RAST path `/app/<slug>`,
/// base-domain name `<slug>.<base>`, and each connected custom domain).
/// All addresses are public by default; turning one off closes that address
/// (returning 404) without affecting the others or RAST's internal preview.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AddressAccess {
    #[serde(default = "default_true")]
    pub path: bool,
    #[serde(default = "default_true")]
    pub base: bool,
    #[serde(default)]
    pub disabled_domains: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for AddressAccess {
    fn default() -> Self {
        Self {
            path: true,
            base: true,
            disabled_domains: Vec::new(),
        }
    }
}

impl AddressAccess {
    pub fn domain_public(&self, domain: &str) -> bool {
        let lower = domain.trim().to_ascii_lowercase();
        !self.disabled_domains.iter().any(|d| d == &lower)
    }
}

/// Patch for one or more per-address public toggles.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddressAccessPatch {
    pub path: Option<bool>,
    pub base: Option<bool>,
    pub domain: Option<String>,
    pub public: Option<bool>,
}

fn access_key(project_id: &str) -> String {
    format!("webapps.addressAccess.{project_id}")
}

/// Per-address public toggles for `project_id` (defaults to all open).
pub async fn address_access(pool: &SqlitePool, project_id: &str) -> AddressAccess {
    get_setting(pool, &access_key(project_id))
        .await
        .and_then(|text| serde_json::from_str::<AddressAccess>(&text).ok())
        .unwrap_or_default()
}

/// Update one or more per-address public toggles for `project_id`.
pub async fn set_address_access(
    pool: &SqlitePool,
    project_id: &str,
    patch: AddressAccessPatch,
) -> AppResult<AddressAccess> {
    let mut current = address_access(pool, project_id).await;
    if let Some(path) = patch.path {
        current.path = path;
    }
    if let Some(base) = patch.base {
        current.base = base;
    }
    if let Some(domain) = patch.domain {
        let clean = clean_domain(&domain)?;
        let open = patch.public.ok_or_else(|| {
            AppError::bad_request("domain access update requires public: true or false")
        })?;
        current.disabled_domains.retain(|d| d != &clean);
        if !open {
            current.disabled_domains.push(clean);
            current.disabled_domains.sort();
            current.disabled_domains.dedup();
        }
    }
    let key = access_key(project_id);
    if current == AddressAccess::default() {
        let _ = sqlx::query("DELETE FROM settings WHERE key = ?")
            .bind(&key)
            .execute(pool)
            .await;
    } else {
        let text =
            serde_json::to_string(&current).map_err(|e| AppError::internal(e.to_string()))?;
        set_setting(pool, &key, &text).await?;
    }
    Ok(current)
}

/// Remove stored per-address access settings when a project is deleted.
pub async fn clear_address_access(pool: &SqlitePool, project_id: &str) {
    let _ = sqlx::query("DELETE FROM settings WHERE key = ?")
        .bind(access_key(project_id))
        .execute(pool)
        .await;
}

/// The Cloudflare Tunnel that runs on this server now.
pub async fn tunnel(state: &AppState) -> Option<Tunnel> {
    let found = state.studio.tunnel.now(state.config.apps_bind).await;
    if let Some(Tunnel { id, .. }) = &found {
        if get_setting(&state.db, FOUND).await.as_ref() != Some(id) {
            if let Err(error) = set_setting(&state.db, FOUND, id).await {
                tracing::warn!(%error, "cannot keep the tunnel that was found");
            }
        }
    }
    found
}

/// Choose the way in, or leave it to what RAST finds.
pub async fn set_target(pool: &SqlitePool, target: Option<Target>) -> AppResult<Option<Target>> {
    let target = target.map(Target::checked).transpose()?;
    let text = match &target {
        Some(target) => {
            serde_json::to_string(target).map_err(|e| AppError::internal(e.to_string()))?
        }
        None => String::new(),
    };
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
    let base = match raw.trim() {
        "" => None,
        name => Some(clean_domain(name)?),
    };
    if base.is_some() && base == rast_host(&state.config) {
        return Err(AppError::conflict(
            "this is RAST's own address; choose a domain whose names are free for the apps",
        ));
    }
    if base != base_domain(&state.db).await {
        // What was found about the one before says nothing about this one.
        set_setting(&state.db, BASE_CHECK, "").await?;
        set_setting(&state.db, BASE, base.as_deref().unwrap_or_default()).await?;
    }
    Ok(base)
}

/// What the last check of the base domain found.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct BaseCheck {
    state: String,
    detail: String,
    dns: Dns,
    changed_at: i64,
    checked_at: i64,
}

/// The base domain with what a check found, as a domain of an app is shown:
/// its record is the one for every name under it.
pub async fn base_view(pool: &SqlitePool) -> Option<Domain> {
    let base = base_domain(pool).await?;
    let check: BaseCheck = get_setting(pool, BASE_CHECK)
        .await
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let base_record_target = target(pool).await;
    let all_ways = ways(pool).await;
    let record = base_record_target
        .as_ref()
        .map(|target| target.record(&format!("*.{base}"), check.dns.zone.as_deref()));
    let records = all_ways.records_for(&format!("*.{base}"), check.dns.zone.as_deref());
    Some(Domain {
        domain: base,
        project_id: String::new(),
        state: match check.state.as_str() {
            "" => "waiting".into(),
            _ => check.state,
        },
        detail: check.detail,
        dns: check.dns,
        record,
        records,
        created_at: check.changed_at,
        changed_at: check.changed_at,
        checked_at: (check.checked_at > 0).then_some(check.checked_at),
    })
}

/// Look where the names under the base domain lead now.
pub async fn check_base(state: &AppState) -> AppResult<()> {
    let Some(before) = base_view(&state.db).await else {
        return Ok(());
    };
    let name = format!("{CHECK}.{}", before.domain);
    let found = look(state, &name, &format!("*.{}", before.domain), &before).await;
    let detail = match found.state.as_str() {
        "live" => format!("Every app opens at its own name under {}.", before.domain),
        _ => found.detail,
    };
    let now = now_ms();
    let moved = before.state != found.state || before.checked_at.is_none();
    let said = moved || before.detail != detail || before.dns != found.dns;
    let check = BaseCheck {
        state: found.state,
        detail,
        dns: found.dns,
        changed_at: if moved { now } else { before.changed_at },
        checked_at: now,
    };
    if base_domain(&state.db).await.as_ref() != Some(&before.domain) {
        // Another one was chosen meanwhile.
        return Ok(());
    }
    let text = serde_json::to_string(&check).map_err(|e| AppError::internal(e.to_string()))?;
    set_setting(&state.db, BASE_CHECK, &text).await?;
    if said {
        setup_changed(state);
    }
    Ok(())
}

/// What this server answers a domain's check with. Kept in the database so
/// RAST's server and `rast domains`, which share the port, answer the same.
pub async fn shared_probe_answer(pool: &SqlitePool) -> String {
    const KEY: &str = "webapps.probeAnswer";
    if let Some(answer) = get_setting(pool, KEY).await.filter(|it| !it.is_empty()) {
        return answer;
    }
    let made = uuid::Uuid::new_v4().simple().to_string();
    // The first of the two to start makes it; the other reads it.
    let _ = sqlx::query(
        "INSERT INTO settings (key, value, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(key) DO NOTHING",
    )
    .bind(KEY)
    .bind(&made)
    .bind(now_ms())
    .execute(pool)
    .await;
    get_setting(pool, KEY)
        .await
        .filter(|it| !it.is_empty())
        .unwrap_or(made)
}

/// The apps' listener, on a port RAST's server and `rast domains` share:
/// new visitors go to whichever of the two runs.
pub fn listen(bind: SocketAddr) -> std::io::Result<tokio::net::TcpListener> {
    let socket = if bind.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    socket.set_reuseaddr(true)?;
    socket.set_reuseport(true)?;
    socket.bind(bind)?;
    socket.listen(1024)
}

/// `rast domains`: only the apps' domains, on the port RAST's server uses
/// for them too, so the apps stay open while RAST restarts or is stopped.
/// It reads RAST's database (RAST's server keeps it up to date) and asks
/// the Docker worker where each app runs.
pub async fn run(cfg: Config) -> Result<std::process::ExitCode, Box<dyn std::error::Error>> {
    let Some(bind) = cfg.apps_bind else {
        println!("rast domains: apps_bind is off in rast.toml, so there is nothing to serve");
        return Ok(std::process::ExitCode::SUCCESS);
    };
    let db = crate::db::open_existing(&cfg.db_path(), 4).await?;
    let probe = shared_probe_answer(&db).await;
    let front = Front {
        studio: super::StudioManager::new(&cfg.worker_socket, probe),
        config: Arc::new(cfg),
        db: db.clone(),
    };
    // The apps' database sockets, while the server is down.
    tokio::spawn(super::mysql::stand_in(db.clone(), front.config.clone()));
    // Blocked addresses stay blocked here: the list is read again often.
    crate::security::autoblock::load(&db).await;
    let lists = db.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            crate::security::autoblock::load(&lists).await;
        }
    });
    let listener = listen(bind)?;
    tracing::info!("web apps' domains on http://{bind} (rast domains)");
    let service = router(front).into_make_service_with_connect_info::<SocketAddr>();
    axum::serve(crate::net::watched(listener), service)
        .with_graceful_shutdown(async {
            let mut term =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("signal handler");
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
        })
        .await?;
    Ok(std::process::ExitCode::SUCCESS)
}

/// Tell administrators that the way to the apps' domains changed.
pub fn setup_changed(state: &AppState) {
    state
        .events
        .publish_admin("studio.changed", serde_json::json!({ "reason": "domains" }));
}

/// Whether `host` is the name under the base domain that a check asks for.
async fn is_check_name(pool: &SqlitePool, host: &str) -> bool {
    match host.strip_prefix(CHECK).and_then(|it| it.strip_prefix('.')) {
        Some(rest) => base_domain(pool).await.as_deref() == Some(rest),
        None => false,
    }
}

/// An app's name under the base domain.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BaseName {
    pub domain: String,
    /// The base domain's own state.
    pub state: String,
    /// Where a rule of the tunnel's own sends this name, instead of here.
    pub taken: Option<String>,
}

impl BaseName {
    /// It opens the app now.
    pub fn opens(&self) -> bool {
        self.state == "live" && self.taken.is_none()
    }

    /// Where the deployment that waits for Promote is, under the same base.
    pub fn staging_url(&self) -> Option<String> {
        let (slug, base) = self.domain.split_once('.')?;
        Some(format!("https://{slug}{STAGING}.{base}/"))
    }
}

pub async fn base_name(state: &AppState, slug: &str) -> Option<BaseName> {
    let base = base_view(&state.db).await?;
    let domain = format!("{slug}.{}", base.domain);
    let tunnel = match target(&state.db).await {
        Some(Target::Tunnel(id)) => tunnel(state).await.filter(|it| it.id == id),
        _ => None,
    };
    Some(BaseName {
        taken: tunnel.and_then(|tunnel| tunnel.elsewhere(&domain)),
        state: base.state,
        domain,
    })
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
async fn answers(pool: &SqlitePool, project: &SandboxProject, staged: bool) -> AppResult<bool> {
    if !owner_may_run(pool, project.owner_id).await? {
        return Ok(false);
    }
    if staged {
        return Ok(super::deploy::staged(pool, &project.id).await?.is_some());
    }
    Ok(project.deployed)
}

// ---------------------------------------------------------------- domains

/// What a check found about a domain: what DNS said, and what is in the way.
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
    /// Where a rule of the tunnel's own sends this name, instead of to RAST.
    pub rule: Option<String>,
    /// Where the way to the app stops.
    pub stop: Stop,
}

/// The first thing that keeps a domain from its app.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stop {
    /// Nothing, or it was not checked yet.
    #[default]
    None,
    /// DNS does not know the name.
    Name,
    /// The tunnel needs the domain's DNS at Cloudflare.
    Nameservers,
    /// It has no record, or one that leads elsewhere.
    Record,
    /// The tunnel has a rule of its own for it.
    Rule,
    /// The tunnel is not connected, or hands other names to something else.
    Tunnel,
    /// It leads to this server, where RAST is not the one that answers.
    Server,
    /// Its certificate for HTTPS is missing.
    Certificate,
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
    /// What to make at the DNS provider, once [`target`] is known.
    pub record: Option<Record>,
    /// All DNS record options available on this server (Cloudflare Tunnel,
    /// Public IP forwarding, Hostname).
    #[serde(default)]
    pub records: Vec<RecordOption>,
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
pub(super) fn rast_host(config: &Config) -> Option<String> {
    let url: axum::http::Uri = config.public_url.as_deref()?.parse().ok()?;
    Some(url.host()?.to_ascii_lowercase())
}

fn row_to_domain(
    row: &sqlx::sqlite::SqliteRow,
    target: Option<&Target>,
    all_ways: &Ways,
) -> Domain {
    let domain: String = row.get("domain");
    let dns: Dns = serde_json::from_str(row.get("dns")).unwrap_or_default();
    let best = all_ways.for_domain(dns.cloudflare, target);
    Domain {
        record: best.map(|t| t.record(&domain, dns.zone.as_deref())),
        records: all_ways.records_for(&domain, dns.zone.as_deref()),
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
    let all_ways = ways(pool).await;
    let rows =
        sqlx::query("SELECT * FROM web_app_domains WHERE project_id = ? ORDER BY created_at")
            .bind(project)
            .fetch_all(pool)
            .await?;
    Ok(rows
        .iter()
        .map(|row| row_to_domain(row, target.as_ref(), &all_ways))
        .collect())
}

async fn find(pool: &SqlitePool, domain: &str) -> AppResult<Option<Domain>> {
    let row = sqlx::query("SELECT * FROM web_app_domains WHERE domain = ?")
        .bind(domain)
        .fetch_optional(pool)
        .await?;
    let empty = Ways::default();
    Ok(row.as_ref().map(|row| row_to_domain(row, None, &empty)))
}

pub async fn add(state: &AppState, project: &SandboxProject, raw: &str) -> AppResult<String> {
    let domain = clean_domain(raw)?;
    if rast_host(&state.config).as_deref() == Some(&domain) {
        return Err(AppError::conflict(
            "RAST itself is at this address; choose another one for the app",
        ));
    }
    if let Some(name) = site::owner(&state.db, &domain).await? {
        return Err(AppError::conflict(format!("{domain} belongs to {name}")));
    }
    if let Some(there) = server_domains::find(&state.db, &domain).await? {
        return Err(AppError::conflict(format!(
            "{domain} leads to {} (Control Panel → Security → Domains)",
            there.label
        )));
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
    let mut access = address_access(&state.db, &project.id).await;
    let lower = domain.trim().to_ascii_lowercase();
    if access.disabled_domains.iter().any(|d| d == &lower) {
        access.disabled_domains.retain(|d| d != &lower);
        let key = access_key(&project.id);
        if access == AddressAccess::default() {
            let _ = sqlx::query("DELETE FROM settings WHERE key = ?")
                .bind(&key)
                .execute(&state.db)
                .await;
        } else if let Ok(text) = serde_json::to_string(&access) {
            let _ = set_setting(&state.db, &key, &text).await;
        }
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
    let found = look(state, domain, domain, &before).await;
    let now = now_ms();
    let moved = before.state != found.state;
    sqlx::query(
        "UPDATE web_app_domains SET state = ?, detail = ?, dns = ?, checked_at = ?, changed_at = ?
         WHERE domain = ? AND project_id = ?",
    )
    .bind(&found.state)
    .bind(&found.detail)
    .bind(serde_json::to_string(&found.dns).unwrap_or_else(|_| "{}".into()))
    .bind(now)
    .bind(if moved { now } else { before.changed_at })
    .bind(domain)
    .bind(&project.id)
    .execute(&state.db)
    .await?;
    if moved {
        tracing::info!(domain, state = found.state, "a web app's domain changed");
    }
    if moved || found.detail != before.detail || found.dns != before.dns {
        changed(state, project, "domains");
    }
    Ok(())
}

/// Look again soon and a few times more: a record made just now is there
/// within seconds, and nobody should have to ask for that.
pub fn check_soon(state: &AppState, project: &SandboxProject, domain: &str) {
    let (state, project, domain) = (state.clone(), project.clone(), domain.to_string());
    tokio::spawn(async move {
        for wait in SOON {
            tokio::time::sleep(wait).await;
            let there = find(&state.db, &domain).await;
            if !matches!(there, Ok(Some(one)) if one.project_id == project.id && one.state != "live")
            {
                return;
            }
            if check(&state, &project, &domain).await.is_err() {
                return;
            }
        }
    });
}

/// The same for the base domain, beginning now.
pub fn check_base_soon(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        for wait in std::iter::once(Duration::ZERO).chain(SOON) {
            tokio::time::sleep(wait).await;
            if let Err(error) = check_base(&state).await {
                tracing::debug!(%error, "the base domain's check failed");
                return;
            }
            let found = base_view(&state.db).await;
            if found.is_none_or(|base| base.state == "live") {
                return;
            }
        }
    });
}

/// Check domains that wait every minute for a day after something changed,
/// later every half hour, and the live ones four times a day.
fn due(domain: &Domain, now: i64) -> bool {
    is_due(&domain.state, domain.changed_at, domain.checked_at, now)
}

pub(super) fn is_due(state: &str, changed_at: i64, checked_at: Option<i64>, now: i64) -> bool {
    let Some(checked) = checked_at else {
        return true;
    };
    let every = if state == "live" {
        6 * 60 * MINUTE
    } else if now - changed_at < 24 * 60 * MINUTE {
        MINUTE
    } else {
        30 * MINUTE
    };
    now - checked >= every
}

pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut before = None;
        loop {
            let found = tunnel(&state).await;
            // Its client started, stopped or got other rules: what waits may
            // be there now, and the window shows the tunnel.
            let other = before.as_ref().is_some_and(|before| *before != found);
            if other {
                setup_changed(&state);
            }
            before = Some(found);
            if let Err(error) = round(&state, other).await {
                tracing::warn!(%error, "cannot read the web apps' domains");
            }
            if let Err(error) = server_domains::round(&state, other).await {
                tracing::warn!(%error, "cannot read the programs' domains");
            }
            tokio::time::sleep(ROUND).await;
        }
    });
}

/// Check what is due; with `all`, everything that waits.
async fn round(state: &AppState, all: bool) -> AppResult<()> {
    let rows = sqlx::query("SELECT * FROM web_app_domains")
        .fetch_all(&state.db)
        .await?;
    let empty = Ways::default();
    for row in &rows {
        let domain = row_to_domain(row, None, &empty);
        if !due(&domain, now_ms()) && !(all && domain.state != "live") {
            continue;
        }
        let Ok(Some(project)) = get_project(&state.db, &domain.project_id).await else {
            continue;
        };
        if let Err(error) = check(state, &project, &domain.domain).await {
            tracing::debug!(domain = domain.domain, %error, "a domain's check failed");
        }
    }
    if let Some(base) = base_view(&state.db).await {
        if due(&base, now_ms()) || (all && base.state != "live") {
            check_base(state).await?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- the way

/// What a check found.
pub(super) struct Look {
    pub state: String,
    pub detail: String,
    pub dns: Dns,
}

/// The way visitors are meant to take, as RAST knows it.
struct Way {
    target: Option<Target>,
    /// All active ways on this server (so non-Cloudflare domains can use
    /// Public IP / Hostname even when a Cloudflare Tunnel also runs here).
    ways: Ways,
    /// The tunnel they come through, when it runs here.
    tunnel: Option<Tunnel>,
    /// RAST's listener for apps runs.
    listening: bool,
}

/// What a visitor of a name meets.
#[derive(Debug)]
enum Met {
    /// This server's listener, with HTTPS.
    Here,
    /// The same, with plain HTTP only.
    Plain,
    /// A server, but no certificate that a browser takes.
    NoCertificate,
    /// No address to go to.
    Nowhere,
    /// Somebody else.
    Other(Found),
    /// No answer, and why.
    Silent(String),
}

/// Follow a name the way its visitors do. `shown` is what people call it:
/// itself, or `*.<base>` for the base domain's check.
async fn look(state: &AppState, name: &str, shown: &str, before: &Domain) -> Look {
    let found = tunnel(state).await;
    let target = target(&state.db).await;
    let all_ways = ways(&state.db).await;
    let way = Way {
        // Another tunnel than the chosen one says nothing about the way.
        tunnel: found.filter(|it| all_ways.tunnel.as_deref() == Some(it.id.as_str())),
        ways: all_ways,
        target,
        listening: state
            .studio
            .domains_listen
            .load(std::sync::atomic::Ordering::Relaxed),
    };
    let Some(mut dns) = look_up(name).await else {
        // This server's own DNS is away: what was found before still stands.
        return Look {
            state: before.state.clone(),
            detail: match before.checked_at {
                Some(_) => before.detail.clone(),
                None => "This server cannot ask DNS now; RAST tries again by itself.".into(),
            },
            dns: before.dns.clone(),
        };
    };
    let mut met = visit(name, &dns.addresses, &state.studio.probe_answer).await;
    if !matches!(met, Met::Here) && !is_reserved_domain(name) {
        let (fresh_ips, fresh_cname) = doh_addresses(name).await;
        if !fresh_ips.is_empty() && fresh_ips != dns.addresses {
            let fresh_met = visit(name, &fresh_ips, &state.studio.probe_answer).await;
            if matches!(fresh_met, Met::Here | Met::Plain | Met::NoCertificate)
                || dns.addresses.is_empty()
            {
                dns.addresses = fresh_ips;
                if fresh_cname.is_some() {
                    dns.cname = fresh_cname;
                }
                met = fresh_met;
            }
        }
    }
    let (state, stop, detail) = judge(name, shown, &dns, &met, &way);
    dns.stop = stop;
    dns.rule = match stop {
        Stop::None => None,
        _ => way.tunnel.and_then(|tunnel| tunnel.elsewhere(name)),
    };
    Look {
        state: state.into(),
        detail,
        dns,
    }
}

/// What a check means for people who open the name: its state, where the way
/// to the app stops, and that in a sentence.
fn judge(name: &str, shown: &str, dns: &Dns, met: &Met, way: &Way) -> (&'static str, Stop, String) {
    let waiting = |stop: Stop, why: String| ("waiting", stop, why);
    let zone = dns.zone.as_deref().unwrap_or_default();
    let certificate = match levels_below(name, zone) {
        Some(levels) if dns.cloudflare && levels > 1 => format!(
            "Cloudflare's free certificate is for {zone} and one level below it, not for {shown}."
        ),
        _ => format!("The certificate for {shown} is not there yet."),
    };
    match met {
        Met::Here => {
            return (
                "live",
                Stop::None,
                format!("https://{shown} opens this app."),
            )
        }
        Met::Plain => {
            return (
                "insecure",
                Stop::Certificate,
                format!("{shown} leads here. {certificate}"),
            )
        }
        Met::NoCertificate => return waiting(Stop::Certificate, certificate),
        Met::Nowhere | Met::Other(_) | Met::Silent(_) => {}
    }
    if zone.is_empty() || (matches!(met, Met::Nowhere) && is_registry(zone)) {
        let domain = shown.strip_prefix("*.").unwrap_or(shown);
        return waiting(
            Stop::Name,
            format!("DNS does not know {domain}. Is it spelled right, and registered?"),
        );
    }
    let effective_target = way.ways.for_domain(dns.cloudflare, way.target.as_ref());
    let to_tunnel = matches!(effective_target, Some(Target::Tunnel(_)));
    if to_tunnel && !dns.cloudflare {
        return waiting(
            Stop::Nameservers,
            format!("The DNS of {zone} is not at Cloudflare. Add a Public IP or Hostname way in, or move {zone}'s DNS to Cloudflare for the tunnel."),
        );
    }
    let wanted = effective_target
        .as_ref()
        .map(|target| target.record(name, None));
    let said = match met {
        Met::Other(found) => match found.elsewhere(name) {
            Some(host) => format!("sends visitors to {host}"),
            None => format!("answers with HTTP {}", found.status),
        },
        Met::Silent(why) => format!("does not answer ({why})"),
        // No address. A tunnel's name has none of its own: only
        // Cloudflare's proxy leads there.
        _ => {
            let why = match &dns.cname {
                None => format!("DNS has no record for {shown} yet."),
                Some(to) if wanted.as_ref().is_some_and(|it| it.value == *to) && to_tunnel => {
                    format!("{shown} leads to the tunnel, but the record's proxy is off, or it is in another Cloudflare account than the tunnel.")
                }
                Some(to) if to.ends_with(".cfargotunnel.com") => {
                    format!("{shown} leads to another tunnel, {to}.")
                }
                Some(to) => format!("{shown} leads to {to}, which has no address."),
            };
            return waiting(Stop::Record, why);
        }
    };
    // It leads somewhere. Is that here?
    let here = wanted.as_ref().and_then(|it| dns.follows(it, name == zone));
    if here == Some(false) && !to_tunnel {
        let to = match (&dns.cname, dns.addresses.first()) {
            (Some(to), _) => to.clone(),
            (None, Some(ip)) => ip.to_string(),
            (None, None) => "another server".into(),
        };
        return waiting(
            Stop::Record,
            format!("{shown} leads to {to}, not to this server."),
        );
    }
    if to_tunnel {
        if let Some(tunnel) = &way.tunnel {
            if let Some(service) = tunnel.elsewhere(name) {
                return waiting(
                    Stop::Rule,
                    format!("The tunnel has a rule of its own for {shown}: it goes to {service}."),
                );
            }
            if !tunnel.connected {
                return waiting(
                    Stop::Tunnel,
                    "The tunnel on this server is not connected to Cloudflare now.".into(),
                );
            }
        }
    }
    if !way.listening {
        return waiting(
            Stop::Server,
            "RAST does not listen for the apps' domains on this server.".into(),
        );
    }
    match way.tunnel.as_ref().filter(|_| to_tunnel) {
        Some(tunnel) if !tunnel.passes => waiting(
            Stop::Tunnel,
            match tunnel.others.as_str() {
                "" => format!("The tunnel does not hand {shown} to RAST."),
                others => format!(
                    "The tunnel hands names without a rule of their own to {others}, not to RAST."
                ),
            },
        ),
        // Every name that comes through it reaches RAST, so this one does not.
        Some(_) => waiting(
            Stop::Record,
            format!("{shown} leads to another server: it {said}."),
        ),
        None if here == Some(true) => waiting(
            Stop::Server,
            format!("{shown} leads to this server, where something else {said}."),
        ),
        None => waiting(
            Stop::Record,
            format!("{shown} {said}, and that is not this app."),
        ),
    }
}

/// How many levels `name` is below its zone; none when it is not in it.
fn levels_below(name: &str, zone: &str) -> Option<usize> {
    if name == zone {
        return Some(0);
    }
    let front = name.strip_suffix(zone)?.strip_suffix('.')?;
    Some(front.split('.').count())
}

/// Names are registered below this one, as below `co.id` or `com.au`: an
/// answer for it alone means that the name under it is nobody's yet.
fn is_registry(zone: &str) -> bool {
    const SECOND: [&str; 17] = [
        "ac", "biz", "co", "com", "desa", "edu", "go", "gov", "mil", "my", "ne", "net", "or",
        "org", "ponpes", "sch", "web",
    ];
    zone.split_once('.')
        .is_some_and(|(second, country)| country.len() == 2 && SECOND.contains(&second))
}

impl Dns {
    /// Whether the name leads where `wanted` says; none when that cannot be
    /// seen from outside: behind Cloudflare's proxy, or at the domain itself,
    /// where providers answer with addresses for a name.
    fn follows(&self, wanted: &Record, at_zone: bool) -> Option<bool> {
        let there = match wanted.kind {
            "CNAME" => self.cname.as_ref() == Some(&wanted.value),
            _ => self
                .addresses
                .iter()
                .any(|ip| ip.to_string() == wanted.value),
        };
        match there {
            true => Some(true),
            false if self.cloudflare || (at_zone && wanted.kind == "CNAME") => None,
            false => Some(false),
        }
    }
}

#[derive(Debug)]
pub(super) struct Found {
    pub status: u16,
    pub text: String,
    /// Where a redirect leads.
    to: Option<String>,
}

impl Found {
    fn is(&self, answer: &str) -> bool {
        self.status == 200 && self.text == answer
    }

    /// The other host a redirect leads to.
    fn elsewhere(&self, name: &str) -> Option<String> {
        let to: axum::http::Uri = self.to.as_deref()?.parse().ok()?;
        to.host()
            .filter(|host| !host.eq_ignore_ascii_case(name))
            .map(str::to_ascii_lowercase)
    }
}

/// Why a probe got no answer.
#[derive(Debug)]
enum Miss {
    /// The connection stands, without a certificate for the name.
    Certificate,
    Other(String),
}

/// Open the name as its visitors do.
async fn visit(name: &str, at: &[IpAddr], answer: &str) -> Met {
    if at.is_empty() {
        return Met::Nowhere;
    }
    let (secure, plain) = tokio::join!(probe(name, at, 443, true), probe(name, at, 80, false));
    if secure.as_ref().is_ok_and(|found| found.is(answer)) {
        return Met::Here;
    }
    if plain.as_ref().is_ok_and(|found| found.is(answer)) {
        return Met::Plain;
    }
    let to_itself = |found: &Found| {
        let to = found.to.as_deref().unwrap_or_default();
        to.starts_with("https://") && found.elsewhere(name).is_none()
    };
    match (secure, plain) {
        (Err(Miss::Certificate), Ok(found)) if to_itself(&found) => Met::NoCertificate,
        (Ok(found), _) | (_, Ok(found)) => Met::Other(found),
        (Err(Miss::Certificate), _) => Met::NoCertificate,
        (Err(Miss::Other(why)), _) => Met::Silent(why),
    }
}

/// Fetch [`PROBE_PATH`] from the addresses DNS gave, as a browser would reach
/// them: from the first one that takes a connection.
async fn probe(domain: &str, at: &[IpAddr], port: u16, tls: bool) -> Result<Found, Miss> {
    let late = || Miss::Other("no answer in time".into());
    let mut last = Miss::Other("no address".into());
    for ip in at.iter().take(3) {
        let connection = TcpStream::connect(SocketAddr::new(*ip, port));
        match timeout(CONNECT, connection).await {
            Ok(Ok(stream)) => {
                let answer = ask_over(stream, domain, tls);
                return timeout(STEP, answer).await.unwrap_or_else(|_| Err(late()));
            }
            Ok(Err(why)) => last = Miss::Other(why.to_string()),
            Err(_) => last = late(),
        }
    }
    Err(last)
}

fn tls_connector() -> Result<tokio_rustls::TlsConnector, String> {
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
    Ok(tokio_rustls::TlsConnector::from(Arc::new(config)))
}

async fn ask_over(stream: TcpStream, domain: &str, tls: bool) -> Result<Found, Miss> {
    let other = |e: String| Miss::Other(e);
    if !tls {
        return fetch(stream, domain, PROBE_PATH, MAX_PROBE)
            .await
            .map_err(other);
    }
    let connector = tls_connector().map_err(other)?;
    let name = rustls_pki_types::ServerName::try_from(domain.to_string())
        .map_err(|e| other(e.to_string()))?;
    let stream = connector
        .connect(name, stream)
        .await
        .map_err(|_| Miss::Certificate)?;
    fetch(stream, domain, PROBE_PATH, MAX_PROBE)
        .await
        .map_err(other)
}

/// One GET over a connection that stands, with at most `limit` bytes of its
/// answer.
pub(super) async fn fetch<S>(
    stream: S,
    host: &str,
    path: &str,
    limit: usize,
) -> Result<Found, String>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = hyper::Request::get(path)
        .header(header::HOST, host)
        .header(header::USER_AGENT, "RAST")
        .header(
            header::ACCEPT,
            "application/dns-json, text/plain, application/json",
        )
        .body(Body::empty())
        .map_err(|e| e.to_string())?;
    let answer = sender
        .send_request(request)
        .await
        .map_err(|e| e.to_string())?;
    let status = answer.status();
    let to = answer
        .headers()
        .get(header::LOCATION)
        .filter(|_| status.is_redirection())
        .and_then(|to| to.to_str().ok())
        .map(str::to_string);
    let text = axum::body::to_bytes(Body::new(answer.into_body()), limit)
        .await
        .map(|body| String::from_utf8_lossy(&body).trim().to_string())
        .unwrap_or_default();
    Ok(Found {
        status: status.as_u16(),
        text,
        to,
    })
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

/// The nearest name upwards that has nameservers, with them.
async fn zone_of(dns: &TokioResolver, name: &str) -> Option<(String, Vec<String>)> {
    let mut name = name;
    while name.contains('.') {
        let mut servers: Vec<String> = ask(dns, name, RecordType::NS)
            .await
            .iter()
            .filter_map(|data| match data {
                RData::NS(server) => Some(host_of(&server.0)),
                _ => None,
            })
            .collect();
        if !servers.is_empty() {
            servers.sort();
            return Some((name.to_string(), servers));
        }
        name = name.split_once('.').map_or("", |(_, rest)| rest);
    }
    None
}

fn at_cloudflare(nameservers: &[String]) -> bool {
    nameservers
        .iter()
        .any(|server| server.ends_with(".ns.cloudflare.com"))
}

/// What DNS says about a name; none when this server cannot ask it.
async fn look_up(domain: &str) -> Option<Dns> {
    let system = system_dns()?;
    let mut found = Dns::default();
    match zone_of(&system, domain).await {
        Some((zone, servers)) => {
            found.zone = Some(zone);
            found.nameservers = servers;
        }
        // The root always has nameservers.
        None if ask(&system, ".", RecordType::NS).await.is_empty() => return None,
        None => return Some(found),
    }
    found.cloudflare = at_cloudflare(&found.nameservers);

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
    // Local resolvers and transparent ISP port-53 caches can hold a negative
    // NXDOMAIN answer for up to 30 minutes after a record is added; DNS over
    // HTTPS bypasses port 53 so a new record is seen right away.
    if found.addresses.is_empty() && !is_reserved_domain(domain) {
        let (ips, cname) = doh_addresses(domain).await;
        if !ips.is_empty() || cname.is_some() {
            found.addresses = ips;
            found.cname = found.cname.or(cname);
        }
    }
    found.addresses.truncate(8);
    Some(found)
}

const MAX_DOH: usize = 16 * 1024;

/// Names reserved for tests or local networks: never sent to public DoH.
fn is_reserved_domain(domain: &str) -> bool {
    let lower = domain.trim_end_matches('.').to_ascii_lowercase();
    !lower.contains('.')
        || lower == "localhost"
        || [
            ".invalid",
            ".test",
            ".localhost",
            ".local",
            ".example",
            ".internal",
        ]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

/// Ask public DNS-over-HTTPS (Cloudflare `1.1.1.1`, fallback Google `8.8.8.8`)
/// over TLS port 443, bypassing local negative caches and port-53 proxies.
async fn doh_addresses(domain: &str) -> (Vec<IpAddr>, Option<String>) {
    const PROVIDERS: [(IpAddr, &str, &str); 2] = [
        (
            IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
            "cloudflare-dns.com",
            "/dns-query",
        ),
        (
            IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
            "dns.google",
            "/resolve",
        ),
    ];
    for (ip, host, prefix) in PROVIDERS {
        let (four, six) = tokio::join!(
            doh_query(ip, host, prefix, domain, "A"),
            doh_query(ip, host, prefix, domain, "AAAA"),
        );
        if four.is_none() && six.is_none() {
            continue;
        }
        let mut ips = Vec::new();
        let mut cname = None;
        for reply in [four, six].into_iter().flatten() {
            let (parsed_ips, parsed_cname) = parse_doh_answers(&reply);
            for addr in parsed_ips {
                if !ips.contains(&addr) {
                    ips.push(addr);
                }
            }
            if cname.is_none() {
                cname = parsed_cname;
            }
        }
        return (ips, cname);
    }
    (Vec::new(), None)
}

async fn doh_query(
    ip: IpAddr,
    host: &str,
    path_prefix: &str,
    domain: &str,
    qtype: &str,
) -> Option<serde_json::Value> {
    let stream = timeout(CONNECT, TcpStream::connect(SocketAddr::new(ip, 443)))
        .await
        .ok()?
        .ok()?;
    let connector = tls_connector().ok()?;
    let server_name = rustls_pki_types::ServerName::try_from(host.to_string()).ok()?;
    let tls = timeout(CONNECT, connector.connect(server_name, stream))
        .await
        .ok()?
        .ok()?;
    let path = format!("{path_prefix}?name={domain}&type={qtype}");
    let found = timeout(STEP, fetch(tls, host, &path, MAX_DOH))
        .await
        .ok()?
        .ok()?;
    if found.status != 200 {
        return None;
    }
    serde_json::from_str(&found.text).ok()
}

fn parse_doh_answers(reply: &serde_json::Value) -> (Vec<IpAddr>, Option<String>) {
    let mut ips = Vec::new();
    let mut cname = None;
    for answer in reply["Answer"].as_array().into_iter().flatten() {
        let kind = answer["type"].as_u64().unwrap_or(0);
        let data = answer["data"].as_str().unwrap_or_default().trim();
        match kind {
            1 | 28 => {
                if let Ok(ip) = data.parse::<IpAddr>() {
                    if !ips.contains(&ip) {
                        ips.push(ip);
                    }
                }
            }
            5 if cname.is_none() && !data.is_empty() => {
                cname = Some(data.trim_end_matches('.').to_ascii_lowercase());
            }
            _ => {}
        }
    }
    (ips, cname)
}

// ---------------------------------------------------------------- names

/// How long the zones that were found count as now.
const ZONES_FRESH: Duration = Duration::from_secs(300);
const MAX_ZONES: usize = 30;

/// The zones of the tunnel's names, kept for a while.
#[derive(Default)]
pub struct Zones(tokio::sync::Mutex<Option<KeptZones>>);

struct KeptZones {
    at: Instant,
    /// The names they were looked up for.
    names: BTreeSet<String>,
    zones: Vec<String>,
}

/// The domains whose names can lead to this server with a record alone: the
/// ones of the tunnel's own rules, of the apps' domains that work, and of
/// the Cloudflare account RAST may add records in. RAST's own comes first.
pub async fn zones(state: &AppState) -> Vec<String> {
    let mut found = BTreeSet::new();
    if let Some(Target::Tunnel(id)) = target(&state.db).await {
        if let Some(tunnel) = tunnel(state).await.filter(|it| it.id == id) {
            found.extend(zones_of_names(state, tunnel.names()).await);
        }
    }
    let rows = sqlx::query("SELECT * FROM web_app_domains WHERE state = 'live'")
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();
    let empty_ways = Ways::default();
    let live = rows.iter().map(|row| row_to_domain(row, None, &empty_ways));
    let base = base_view(&state.db).await.filter(|it| it.state == "live");
    found.extend(live.chain(base).filter_map(|it| it.dns.zone));
    match super::cloudflare::zones(state).await {
        Ok(zones) => found.extend(zones),
        Err(error) => tracing::debug!(%error, "cannot list the Cloudflare zones"),
    }
    let rast = rast_host(&state.config).unwrap_or_default();
    let mut found: Vec<String> = found.into_iter().collect();
    found.sort_by_key(|zone| levels_below(&rast, zone).is_none());
    found.truncate(MAX_ZONES);
    found
}

/// The zones at Cloudflare that these names are in.
async fn zones_of_names(state: &AppState, names: BTreeSet<String>) -> Vec<String> {
    let mut kept = state.studio.zones.0.lock().await;
    if let Some(it) = kept.as_ref() {
        if it.at.elapsed() < ZONES_FRESH && it.names == names {
            return it.zones.clone();
        }
    }
    let Some(system) = system_dns() else {
        return Vec::new();
    };
    // The shortest first: most others are in its zone.
    let mut left: Vec<&String> = names.iter().collect();
    left.sort_by_key(|name| name.split('.').count());
    let mut zones: Vec<String> = Vec::new();
    let work = async {
        for name in left {
            if zones.iter().any(|zone| levels_below(name, zone).is_some()) {
                continue;
            }
            match zone_of(&system, name).await {
                Some((zone, servers)) if at_cloudflare(&servers) => zones.push(zone),
                _ => {}
            }
            if zones.len() >= MAX_ZONES {
                break;
            }
        }
    };
    let whole = timeout(STEP, work).await.is_ok();
    if whole {
        *kept = Some(KeptZones {
            at: Instant::now(),
            names,
            zones: zones.clone(),
        });
    }
    zones
}

/// Names that would open this app with one record more, one for each zone.
pub async fn free_names(
    state: &AppState,
    project: &SandboxProject,
    zones: &[String],
) -> AppResult<Vec<String>> {
    let taken: BTreeSet<String> = sqlx::query_scalar("SELECT domain FROM web_app_domains")
        .fetch_all(&state.db)
        .await?
        .into_iter()
        .collect();
    let own = of_project(&state.db, &project.id).await?;
    let base = base_name(state, &project.slug).await;
    let tunnel = tunnel(state).await;
    let rast = rast_host(&state.config);
    Ok(zones
        .iter()
        // One name of each zone is enough.
        .filter(|zone| {
            !own.iter()
                .any(|it| levels_below(&it.domain, zone).is_some())
        })
        .map(|zone| format!("{}.{zone}", project.slug))
        .filter(|name| {
            !taken.contains(name)
                && rast.as_ref() != Some(name)
                && !base
                    .as_ref()
                    .is_some_and(|it| it.opens() && it.domain == *name)
                && tunnel
                    .as_ref()
                    .is_none_or(|it| it.elsewhere(name).is_none())
        })
        .collect())
}

// ---------------------------------------------------------------- serving

/// The listener for domains: no route of RAST's own.
pub fn router(front: Front) -> Router {
    Router::new()
        .fallback(serve_domain)
        .layer(middleware::from_fn_with_state(
            front.clone(),
            crate::security::autoblock::front_guard,
        ))
        .with_state(front)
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

/// Refuse a name for an app package's address ([`crate::apphost::site`]) or
/// a program ([`super::server_domains`]) that leads elsewhere already: to
/// RAST, to a web app or to a program.
pub(crate) async fn refuse_taken(state: &AppState, name: &str) -> AppResult<()> {
    if rast_host(&state.config).as_deref() == Some(name) {
        return Err(AppError::conflict(
            "RAST itself is at this address; choose another one",
        ));
    }
    if let Some(there) = server_domains::find(&state.db, name).await? {
        return Err(AppError::conflict(format!(
            "{name} leads to {} (Control Panel → Security → Domains)",
            there.label
        )));
    }
    let project = match find(&state.db, name).await? {
        Some(domain) => get_project(&state.db, &domain.project_id).await?,
        None => under_base(&state.db, name)
            .await?
            .map(|(project, _)| project),
    };
    if let Some(project) = project {
        return Err(AppError::conflict(format!(
            "{name} belongs to {}",
            project.name
        )));
    }
    if is_check_name(&state.db, name).await {
        return Err(AppError::conflict(format!(
            "RAST uses {name} for its own checks"
        )));
    }
    Ok(())
}

/// Follow a name the way visitors do: its state (`live` when it opens here)
/// and where the way stops, in a sentence.
pub(crate) async fn where_it_leads(state: &AppState, name: &str) -> (String, String) {
    let found = follow(state, name, "waiting", "", &Dns::default(), None).await;
    (found.state, found.detail)
}

/// The same with all that was found; what was known before stands while this
/// server cannot ask DNS.
pub(super) async fn follow(
    state: &AppState,
    name: &str,
    known: &str,
    detail: &str,
    dns: &Dns,
    checked_at: Option<i64>,
) -> Look {
    let before = Domain {
        domain: name.to_string(),
        project_id: String::new(),
        state: known.into(),
        detail: detail.into(),
        dns: dns.clone(),
        record: None,
        records: Vec::new(),
        created_at: 0,
        changed_at: 0,
        checked_at,
    };
    look(state, name, name, &before).await
}

/// The address the internet sees this server at, asked of Cloudflare at one
/// of its own addresses (`1.1.1.1` for IPv4).
pub(super) async fn own_address(at: &str) -> Option<IpAddr> {
    const HOST: &str = "one.one.one.one";
    let at: IpAddr = at.parse().ok()?;
    let stream = timeout(CONNECT, TcpStream::connect(SocketAddr::new(at, 443)))
        .await
        .ok()?
        .ok()?;
    let name = rustls_pki_types::ServerName::try_from(HOST).ok()?;
    let tls = timeout(CONNECT, tls_connector().ok()?.connect(name, stream))
        .await
        .ok()?
        .ok()?;
    let found = timeout(STEP, fetch(tls, HOST, "/cdn-cgi/trace", MAX_DOH))
        .await
        .ok()?
        .ok()?;
    traced_address(&found.text)
}

/// `ip=203.0.113.7` in Cloudflare's trace.
fn traced_address(text: &str) -> Option<IpAddr> {
    text.lines()
        .find_map(|line| line.trim().strip_prefix("ip="))?
        .parse()
        .ok()
}

async fn serve_domain(State(state): State<Front>, request: Request) -> Response {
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
            if find(&state.db, &name).await?.is_some()
                || is_check_name(&state.db, &name).await
                || site::find(&state.db, &name).await?.is_some()
                || server_domains::find(&state.db, &name).await?.is_some()
            {
                return Ok(true);
            }
            match under_base(&state.db, &name).await? {
                Some((project, staged)) => answers(&state.db, &project, staged).await,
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
        Ok(None) => {
            return match site::find(&state.db, &host).await {
                Ok(Some(_)) if request.uri().path() == PROBE_PATH => probe_answer(&state),
                Ok(Some(found)) => {
                    let peer = request
                        .extensions()
                        .get::<ConnectInfo<SocketAddr>>()
                        .map(|info| info.0.ip());
                    let proto = came_by(request.headers(), peer, &state.config);
                    site::serve(&state.config, &found, &host, proto, request).await
                }
                Ok(None) => match server_domains::find(&state.db, &host).await {
                    Ok(Some(_)) if request.uri().path() == PROBE_PATH => probe_answer(&state),
                    Ok(Some(found)) => {
                        let peer = request
                            .extensions()
                            .get::<ConnectInfo<SocketAddr>>()
                            .map(|info| info.0.ip());
                        let proto = came_by(request.headers(), peer, &state.config);
                        server_domains::serve(&state, found, &host, proto, request).await
                    }
                    Ok(None) => serve_base_name(&state, &host, request).await,
                    Err(e) => e.into_response(),
                },
                Err(e) => e.into_response(),
            }
        }
        Err(e) => return e.into_response(),
    };
    if request.uri().path() == PROBE_PATH {
        return probe_answer(&state);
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
    if !address_access(&state.db, &project.id)
        .await
        .domain_public(&domain.domain)
    {
        return unknown();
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

fn probe_answer(state: &Front) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        state.studio.probe_answer.clone(),
    )
        .into_response()
}

/// A name under the base domain: the app's live deployment, or its staged
/// one. The proxy in front of RAST gives these names their certificates.
async fn serve_base_name(state: &Front, host: &str, request: Request) -> Response {
    let unknown = || {
        serve::notice(
            StatusCode::NOT_FOUND,
            "Nothing here yet",
            "This address is not connected to an app on this server.",
        )
    };
    if request.uri().path() == PROBE_PATH && is_check_name(&state.db, host).await {
        return probe_answer(state);
    }
    let (project, staged) = match under_base(&state.db, host).await {
        Ok(Some(found)) => found,
        Ok(None) => return unknown(),
        Err(e) => return e.into_response(),
    };
    match answers(&state.db, &project, staged).await {
        Ok(true) => {}
        Ok(false) => return unknown(),
        Err(e) => return e.into_response(),
    }
    if !staged && !address_access(&state.db, &project.id).await.base {
        return unknown();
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

    #[tokio::test]
    async fn the_server_and_rast_domains_share_the_port_and_the_probe_answer() {
        // Two listeners on one port: either answers while the other stops.
        let first = listen("127.0.0.1:0".parse().unwrap()).unwrap();
        let bound = first.local_addr().unwrap();
        let second = listen(bound).unwrap();
        drop(first);
        let accept = tokio::spawn(async move { second.accept().await.map(|_| ()) });
        TcpStream::connect(bound).await.unwrap();
        accept.await.unwrap().unwrap();

        // The answer is made once and read by the other program.
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("rast.db");
        let pool = crate::db::connect(&path, 2).await.unwrap();
        let made = shared_probe_answer(&pool).await;
        assert_eq!(made.len(), 32);
        let other = crate::db::open_existing(&path, 2).await.unwrap();
        assert_eq!(shared_probe_answer(&other).await, made);
        // `rast domains` opens only a database the server made.
        assert!(crate::db::open_existing(&folder.path().join("none.db"), 1)
            .await
            .is_err());
    }

    const ID: &str = "1b2c3d4e-0000-4000-8000-123456789abc";

    #[test]
    fn reads_this_servers_address() {
        let text = "fl=1f1\nh=one.one.one.one\nip=203.0.113.7\nts=1\n";
        assert_eq!(traced_address(text), Some("203.0.113.7".parse().unwrap()));
        assert_eq!(traced_address("ip=nonsense"), None);
        assert_eq!(traced_address(""), None);
    }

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
            records: Vec::new(),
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
        assert!(matches!(
            probe("example.com", &at, port, true).await,
            Err(Miss::Certificate)
        ));
        assert!(matches!(
            visit("example.com", &[], "mine").await,
            Met::Nowhere
        ));
    }

    /// What DNS says about `shop.example.com`, at Cloudflare or elsewhere.
    fn dns(cloudflare: bool) -> Dns {
        Dns {
            zone: Some("example.com".into()),
            nameservers: vec![if cloudflare {
                "ada.ns.cloudflare.com".into()
            } else {
                "ns1.domaincontrol.com".into()
            }],
            cloudflare,
            addresses: vec!["198.51.100.7".parse().unwrap()],
            ..Dns::default()
        }
    }

    fn answered(status: u16, to: Option<&str>) -> Met {
        Met::Other(Found {
            status,
            text: String::new(),
            to: to.map(Into::into),
        })
    }

    fn through_tunnel() -> Way {
        let target = Some(Target::Tunnel(ID.into()));
        Way {
            ways: Ways::from_target(target.as_ref()),
            target,
            tunnel: Some(Tunnel {
                id: ID.into(),
                connected: true,
                others: "http://127.0.0.1:8722".into(),
                passes: true,
                dashboard: false,
                rules: vec![super::super::tunnel::Rule {
                    host: "drive.example.com".into(),
                    service: "http://127.0.0.1:8090".into(),
                    here: false,
                }],
            }),
            listening: true,
        }
    }

    fn judged(name: &str, dns: &Dns, met: &Met, way: &Way) -> (&'static str, Stop, String) {
        let found = judge(name, name, dns, met, way);
        assert_eq!(found.0 == "live", found.1 == Stop::None, "{found:?}");
        found
    }

    #[test]
    fn a_check_says_where_the_way_through_a_tunnel_stops() {
        let shop = "shop.example.com";
        let mut way = through_tunnel();
        let none = Dns {
            addresses: Vec::new(),
            ..dns(true)
        };
        let stop = |name: &str, dns: &Dns, met: &Met, way: &Way| judged(name, dns, met, way).1;

        assert_eq!(stop(shop, &Dns::default(), &Met::Nowhere, &way), Stop::Name);
        // Names for every app are asked for under the domain itself.
        let (_, _, why) = judge(
            "x1.example.test",
            "*.example.test",
            &Dns::default(),
            &Met::Nowhere,
            &way,
        );
        assert!(why.starts_with("DNS does not know example.test."), "{why}");
        // `co.id` answers, `tokoku.co.id` is nobody's.
        let registry = Dns {
            zone: Some("co.id".into()),
            ..Dns::default()
        };
        assert_eq!(
            stop("tokoku.co.id", &registry, &Met::Nowhere, &way),
            Stop::Name
        );
        assert_eq!(
            stop(shop, &dns(false), &answered(200, None), &way),
            Stop::Nameservers
        );

        let (_, at, why) = judged(shop, &none, &Met::Nowhere, &way);
        assert_eq!(at, Stop::Record);
        assert!(why.contains("no record"), "{why}");
        let mut direct = none.clone();
        direct.cname = Some(format!("{ID}.cfargotunnel.com"));
        let (_, at, why) = judged(shop, &direct, &Met::Nowhere, &way);
        assert_eq!(at, Stop::Record);
        assert!(why.contains("proxy is off"), "{why}");
        direct.cname = Some("11112222-0000-4000-8000-123456789abc.cfargotunnel.com".into());
        let (_, _, why) = judged(shop, &direct, &Met::Nowhere, &way);
        assert!(why.contains("another tunnel"), "{why}");

        // All names without a rule reach RAST, so this one went elsewhere.
        let (_, at, why) = judged(shop, &dns(true), &answered(404, None), &way);
        assert_eq!(at, Stop::Record);
        assert!(
            why.contains("another server") && why.contains("404"),
            "{why}"
        );
        let parked = answered(302, Some("https://parked.example.net/x"));
        let (_, _, why) = judged(shop, &dns(true), &parked, &way);
        assert!(
            why.contains("sends visitors to parked.example.net"),
            "{why}"
        );
        let (_, at, why) = judged("drive.example.com", &dns(true), &answered(200, None), &way);
        assert_eq!(at, Stop::Rule);
        assert!(why.contains("http://127.0.0.1:8090"), "{why}");

        let met = answered(404, None);
        let tunnel = way.tunnel.as_mut().unwrap();
        (tunnel.passes, tunnel.others) = (false, "http_status:404".into());
        let (_, at, why) = judged(shop, &dns(true), &met, &way);
        assert_eq!(at, Stop::Tunnel);
        assert!(why.contains("http_status:404"), "{why}");
        way.tunnel.as_mut().unwrap().connected = false;
        let (_, at, why) = judged(shop, &dns(true), &met, &way);
        assert_eq!(at, Stop::Tunnel);
        assert!(why.contains("not connected"), "{why}");
        // One that runs elsewhere: its record is what can be looked at.
        way.tunnel = None;
        assert_eq!(stop(shop, &dns(true), &met, &way), Stop::Record);

        // Whatever the rest says: it opens.
        assert_eq!(stop(shop, &dns(false), &Met::Here, &way), Stop::None);
    }

    #[test]
    fn a_check_says_where_the_way_to_an_address_stops() {
        let shop = "shop.example.com";
        let way = |listening| {
            let target = Some(Target::Address("203.0.113.9".parse().unwrap()));
            Way {
                ways: Ways::from_target(target.as_ref()),
                target,
                tunnel: None,
                listening,
            }
        };
        let met = answered(404, None);
        let (_, at, why) = judged(shop, &dns(false), &met, &way(true));
        assert_eq!(at, Stop::Record);
        assert!(why.contains("198.51.100.7, not to this server"), "{why}");
        let mut right = dns(false);
        right.addresses = vec!["203.0.113.9".parse().unwrap()];
        let (_, at, why) = judged(shop, &right, &met, &way(true));
        assert_eq!(at, Stop::Server);
        assert!(why.contains("HTTP 404"), "{why}");
        let quiet = Met::Silent("connection refused".into());
        let (_, at, why) = judged(shop, &right, &quiet, &way(true));
        assert_eq!(at, Stop::Server);
        assert!(why.contains("connection refused"), "{why}");
        let (_, at, why) = judged(shop, &right, &met, &way(false));
        assert_eq!(at, Stop::Server);
        assert!(why.contains("does not listen"), "{why}");
        // Cloudflare's proxy in front: its addresses say nothing.
        let (_, _, why) = judged(shop, &dns(true), &met, &way(true));
        assert!(!why.contains("198.51.100.7"), "{why}");
        // No way in yet: what DNS says is still said.
        let unknown = Way {
            target: None,
            ways: Ways::default(),
            tunnel: None,
            listening: true,
        };
        assert_eq!(judged(shop, &dns(false), &met, &unknown).1, Stop::Record);

        // Multi-way: Cloudflare Tunnel AND Public IP active together ->
        // non-Cloudflare domains (e.g. Hostinger/GoDaddy) use Public IP directly
        // instead of asking to move nameservers to Cloudflare.
        let mut both = through_tunnel();
        both.ways.address = Some("203.0.113.9".parse().unwrap());
        let (_, at, why) = judged(shop, &dns(false), &Met::Nowhere, &both);
        assert_eq!(at, Stop::Record, "{why}");
        let recs = both.ways.records_for(shop, Some("example.com"));
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].via, "tunnel");
        assert_eq!(recs[1].via, "address");
        assert_eq!(recs[1].kind, "A");
        assert_eq!(recs[1].value, "203.0.113.9");
    }

    #[test]
    fn a_missing_certificate_is_told_from_one_that_will_not_come() {
        let way = through_tunnel();
        let (state, stop, why) = judged("shop.example.com", &dns(true), &Met::Plain, &way);
        assert_eq!((state, stop), ("insecure", Stop::Certificate));
        assert!(why.contains("not there yet"), "{why}");
        let deep = "shop.apps.example.com";
        let (state, stop, why) = judged(deep, &dns(true), &Met::NoCertificate, &way);
        assert_eq!((state, stop), ("waiting", Stop::Certificate));
        assert!(why.contains("one level below"), "{why}");
        // A server's own certificates have no such limit.
        let (_, _, why) = judged(deep, &dns(false), &Met::Plain, &way);
        assert!(why.contains("not there yet"), "{why}");
        assert_eq!(levels_below("example.com", "example.com"), Some(0));
        assert_eq!(levels_below(deep, "example.com"), Some(2));
        assert_eq!(levels_below("myexample.com", "example.com"), None);
    }

    #[test]
    fn doh_answers_parse_ips_and_cnames_and_skip_reserved_domains() {
        let reply = serde_json::json!({
            "Status": 0,
            "Answer": [
                {"name": "app.runrast.com", "type": 5, "TTL": 300, "data": "abc.cfargotunnel.com."},
                {"name": "abc.cfargotunnel.com", "type": 1, "TTL": 300, "data": "104.21.1.8"},
                {"name": "abc.cfargotunnel.com", "type": 28, "TTL": 300, "data": "2606:4700:3031::6815:108"}
            ]
        });
        let (ips, cname) = parse_doh_answers(&reply);
        assert_eq!(cname.as_deref(), Some("abc.cfargotunnel.com"));
        assert_eq!(ips.len(), 2);
        assert!(ips.contains(&"104.21.1.8".parse::<IpAddr>().unwrap()));
        assert!(ips.contains(&"2606:4700:3031::6815:108".parse::<IpAddr>().unwrap()));

        assert!(is_reserved_domain("shop.example.invalid"));
        assert!(is_reserved_domain("app.local"));
        assert!(is_reserved_domain("localhost"));
        assert!(!is_reserved_domain("web-cetaphil.runrast.com"));
    }

    /// `cargo test -- --ignored --nocapture real_domains`: needs the internet.
    #[tokio::test]
    #[ignore]
    async fn real_domains_are_looked_up_at_their_own_nameservers() {
        for name in ["example.com", "www.iana.org", "nothing-here.example.com"] {
            let dns = look_up(name).await.unwrap();
            println!("{name}: {dns:?}");
            assert!(dns.zone.is_some() && !dns.nameservers.is_empty(), "{name}");
            assert_eq!(dns.addresses.is_empty(), name.starts_with("nothing"));
        }
        let nobodys = look_up("rast-nobody-has-this-one.com").await.unwrap();
        assert!(nobodys.zone.is_none(), "{nobodys:?}");
        let dns = look_up("example.com").await.unwrap();
        let met = visit("example.com", &dns.addresses, "mine").await;
        println!("{met:?}");
        assert!(matches!(met, Met::Other(ref found) if found.status == 404));
    }
}
