//! Control Panel → Security (see [`crate::security`]): administrators only.

use axum::{
    extract::{Query, State},
    routing::{get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    auth::{AdminUser, ClientIp, PeerAddr},
    error::AppResult,
    security::{advisor, autoblock, certs, fail2ban, firewall, guard, policy, ports},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/security/firewall", get(get_firewall))
        .route("/api/security/advisor", get(get_advisor))
        .route("/api/security/ports", get(get_ports))
        .route("/api/security/ports/access", post(port_access))
        .route("/api/security/guard", get(get_guard))
        .route("/api/security/guard/keep", post(guard_keep))
        .route("/api/security/guard/undo", post(guard_undo))
        .route("/api/security/fail2ban/unban", post(unban))
        .route("/api/security/fail2ban/ban", post(ban))
        .route("/api/security/fail2ban/service", post(fail2ban_service))
        .route("/api/security/fail2ban/settings", put(fail2ban_settings))
        .route("/api/security/firewall/enable", post(firewall_enable))
        .route("/api/security/firewall/rules", post(firewall_add_rule))
        .route(
            "/api/security/firewall/rules/delete",
            post(firewall_delete_rule),
        )
        .route("/api/security/policy", get(get_policy).put(put_policy))
        .route(
            "/api/security/autoblock",
            get(get_autoblock).post(autoblock_add),
        )
        .route("/api/security/autoblock/remove", post(autoblock_remove))
        .route(
            "/api/security/certificates",
            get(get_certificates).post(add_certificate),
        )
        .route("/api/security/certificates/check", post(check_certificates))
        .route(
            "/api/security/certificates/remove",
            post(remove_certificate),
        )
        .route(
            "/api/security/certificates/restore",
            post(restore_certificate),
        )
        .route(
            "/api/security/certificates/settings",
            put(certificate_settings),
        )
}

#[derive(Debug, Deserialize)]
pub struct FirewallQuery {
    /// `1`: look now instead of sharing a recent answer.
    pub fresh: Option<String>,
}

/// GET /api/security/firewall — firewall, fail2ban, blocked traffic, SSH
/// failures and open ports (through the root helper).
async fn get_firewall(
    State(state): State<AppState>,
    _admin: AdminUser,
    Query(query): Query<FirewallQuery>,
) -> Json<Value> {
    let fresh = matches!(query.fresh.as_deref(), Some("1" | "true"));
    let report = firewall::report(&state, fresh).await;
    Json(firewall::report_json(&report))
}

/// GET /api/security/advisor — what is safe and what needs a look.
async fn get_advisor(State(state): State<AppState>, _admin: AdminUser) -> Json<Value> {
    Json(advisor::view(&state).await)
}

/// GET /api/security/ports — every port in use and who reaches it.
async fn get_ports(
    State(state): State<AppState>,
    _admin: AdminUser,
    Query(query): Query<FirewallQuery>,
) -> Json<Value> {
    let fresh = matches!(query.fresh.as_deref(), Some("1" | "true"));
    let report = ports::report(&state, fresh).await;
    Json(ports::report_json(&report))
}

/// POST /api/security/ports/access — `{proto, port, access: {network,
/// tailscale, everyone}, name, dropOthers, preview}`: who may use a port.
async fn port_access(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<ports::AccessBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(ports::set_access(&state, &admin.0, ip.0, body).await?))
}

/// GET /api/security/guard — a firewall change that waits for "keep".
async fn get_guard(_admin: AdminUser) -> Json<Value> {
    Json(guard::view())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct KeepBody {
    /// Keep it though this device could not come back.
    pub anyway: bool,
}

/// POST /api/security/guard/keep — `{anyway}`: still connected, so the
/// change stays.
async fn guard_keep(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    peer: PeerAddr,
    Json(body): Json<KeepBody>,
) -> AppResult<Json<Value>> {
    let peer = Some(peer.0.ip().to_canonical());
    Ok(Json(
        guard::keep(&state, &admin.0, &ip.as_string(), peer, body.anyway).await?,
    ))
}

/// POST /api/security/guard/undo — the rules from before, now.
async fn guard_undo(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
) -> AppResult<Json<Value>> {
    Ok(Json(guard::undo(&state, &admin.0, &ip.as_string()).await?))
}

#[derive(Debug, Deserialize)]
pub struct UnbanBody {
    pub jail: String,
    pub ip: String,
}

/// POST /api/security/fail2ban/unban — `{jail, ip}`.
async fn unban(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<UnbanBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        firewall::unban(&state, &admin.0, &ip.as_string(), &body.jail, &body.ip).await?,
    ))
}

/// POST /api/security/fail2ban/ban — `{jail, ip}`: ban an address by hand.
async fn ban(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<UnbanBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        fail2ban::ban(&state, &admin.0, Some(ip.0), &body.jail, &body.ip).await?,
    ))
}

/// POST /api/security/fail2ban/service — `{enabled}`: turn fail2ban on
/// (now and at start) or off.
async fn fail2ban_service(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<EnableBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        fail2ban::set_service(&state, &admin.0, &ip.as_string(), body.enabled).await?,
    ))
}

/// PUT /api/security/fail2ban/settings — the fail2ban tab's settings.
async fn fail2ban_settings(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<fail2ban::Settings>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        fail2ban::set_settings(&state, &admin.0, &ip.as_string(), body).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct EnableBody {
    pub enabled: bool,
}

/// POST /api/security/firewall/enable — `{enabled}`: turn ufw on or off.
async fn firewall_enable(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<EnableBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        firewall::set_enabled(&state, &admin.0, &ip.as_string(), body.enabled).await?,
    ))
}

/// POST /api/security/firewall/rules — add a ufw rule
/// (`{action, port, proto, from, interface, comment}`).
async fn firewall_add_rule(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<firewall::RuleInput>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        firewall::add_rule(&state, &admin.0, &ip.as_string(), &body).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct DeleteRuleBody {
    /// The rule's `spec` from the report (`ufw show added`).
    pub spec: String,
}

/// POST /api/security/firewall/rules/delete — `{spec}`.
async fn firewall_delete_rule(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<DeleteRuleBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        firewall::delete_rule(&state, &admin.0, &ip.as_string(), &body.spec).await?,
    ))
}

/// GET /api/security/policy — the Security, Account, Protection and
/// Advanced settings plus what the server configuration fixes.
async fn get_policy(State(state): State<AppState>, _admin: AdminUser) -> Json<Value> {
    Json(policy::view(&state).await)
}

/// PUT /api/security/policy — change some of them (absent fields stay).
async fn put_policy(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<policy::PolicyPatch>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        policy::update(&state, &admin.0, &ip.as_string(), body).await?,
    ))
}

/// GET /api/security/autoblock — blocked and allowed addresses.
async fn get_autoblock(_admin: AdminUser) -> Json<Value> {
    Json(autoblock::view())
}

/// POST /api/security/autoblock — `{list: "block"|"allow", value, note, days}`.
async fn autoblock_add(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<autoblock::AddressBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(autoblock::add(&state, &admin.0, ip.0, body).await?))
}

#[derive(Debug, Deserialize)]
pub struct RemoveAddressBody {
    pub list: String,
    pub value: String,
}

/// POST /api/security/autoblock/remove — `{list, value}`.
async fn autoblock_remove(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<RemoveAddressBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        autoblock::remove(&state, &admin.0, &ip.as_string(), &body.list, &body.value).await?,
    ))
}

/// GET /api/security/certificates — the watched domains and their
/// certificates.
async fn get_certificates(State(state): State<AppState>, _admin: AdminUser) -> Json<Value> {
    Json(certs::view(&state).await)
}

#[derive(Debug, Deserialize)]
pub struct AddressBody {
    /// A domain, `domain:port` or an https:// address.
    pub host: String,
    pub port: Option<u16>,
}

/// POST /api/security/certificates — add a domain and check it.
async fn add_certificate(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<AddressBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        certs::add(&state, &admin.0, &ip.as_string(), &body.host, body.port).await?,
    ))
}

#[derive(Debug, Default, Deserialize)]
pub struct CheckBody {
    pub host: Option<String>,
    pub port: Option<u16>,
}

/// POST /api/security/certificates/check — `{}` checks every domain (in the
/// background; pages hear `security.changed`), `{host, port}` checks one and
/// answers when it is done.
async fn check_certificates(
    State(state): State<AppState>,
    _admin: AdminUser,
    body: Option<Json<CheckBody>>,
) -> AppResult<Json<Value>> {
    let body = body.map(|Json(body)| body).unwrap_or_default();
    match body
        .host
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
    {
        Some(host) => {
            let host = host.to_ascii_lowercase();
            certs::check(&state, Some((&host, body.port.unwrap_or(443)))).await?;
        }
        None => {
            let background = state.clone();
            tokio::spawn(async move {
                if let Err(error) = certs::check(&background, None).await {
                    tracing::warn!(%error, "checking certificates failed");
                }
            });
            // Let the page show "Checking…" straight away.
            tokio::task::yield_now().await;
        }
    }
    Ok(Json(certs::view(&state).await))
}

/// POST /api/security/certificates/remove — `{host, port}`: an added domain
/// is removed, a detected one hidden.
async fn remove_certificate(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<AddressBody>,
) -> AppResult<Json<Value>> {
    let host = body.host.trim().to_ascii_lowercase();
    Ok(Json(
        certs::remove(
            &state,
            &admin.0,
            &ip.as_string(),
            &host,
            body.port.unwrap_or(443),
        )
        .await?,
    ))
}

/// POST /api/security/certificates/restore — show a hidden detected domain.
async fn restore_certificate(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<AddressBody>,
) -> AppResult<Json<Value>> {
    let host = body.host.trim().to_ascii_lowercase();
    Ok(Json(
        certs::restore(
            &state,
            &admin.0,
            &ip.as_string(),
            &host,
            body.port.unwrap_or(443),
        )
        .await?,
    ))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsBody {
    pub warn_days: i64,
}

/// PUT /api/security/certificates/settings — `{warnDays}` (1–90).
async fn certificate_settings(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<SettingsBody>,
) -> AppResult<Json<Value>> {
    Ok(Json(
        certs::set_warn_days(&state, &admin.0, &ip.as_string(), body.warn_days).await?,
    ))
}
