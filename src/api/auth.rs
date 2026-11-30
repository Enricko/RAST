//! Authentication, session and first-run setup endpoints.

use std::{collections::BTreeMap, sync::OnceLock};

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::Row;

use crate::{
    access::{self, app_label},
    audit::{self, AuditLog},
    auth::{self, csrf, password, qr_login, session, totp, AuthUser, PeerAddr, Role},
    db,
    error::{AppError, AppResult},
    state::AppState,
    users::{self, UserDto},
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/auth/me", get(me))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/password", post(change_password))
        .route(
            "/api/auth/sessions",
            get(list_sessions).delete(revoke_all_sessions),
        )
        .route("/api/auth/sessions/{id}", delete(revoke_session))
        .route("/api/auth/2fa", get(two_factor_status))
        .route("/api/auth/2fa/setup", post(two_factor_setup))
        .route("/api/auth/2fa/confirm", post(two_factor_confirm))
        .route("/api/auth/2fa/recovery-codes", post(two_factor_regenerate_codes))
        .route("/api/auth/2fa/disable", post(two_factor_disable))
        .route("/api/auth/qr/inspect", get(qr_inspect))
        .route("/api/auth/qr/respond", post(qr_respond))
}

fn peer_ip(peer: PeerAddr) -> std::net::IpAddr {
    peer.0.ip()
}

/// Constant-time-ish dummy hash so unknown usernames cost the same as known
/// ones (mitigates username enumeration by timing).
fn dummy_hash() -> &'static str {
    static DUMMY: OnceLock<String> = OnceLock::new();
    DUMMY.get_or_init(|| {
        password::hash_password("Dummy-Password-For-Timing-1!")
            .unwrap_or_else(|_| "$argon2id$v=19$m=19456,t=2,p=1$c2FsdHNhbHQ$aGFzaGhhc2g".into())
    })
}

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginResponse {
    pub user: UserDto,
    pub csrf_token: String,
    pub expires_at: i64,
}

/// POST /api/auth/login
pub async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: PeerAddr,
    Json(body): Json<LoginRequest>,
) -> AppResult<Response> {
    let ip = auth::client_ip(&headers, peer_ip(peer), &state.config);
    let ip_str = ip.to_string();
    let username_raw = body.username.trim().to_string();

    // Cheap input sanity checks before any expensive work.
    if username_raw.is_empty() || username_raw.len() > 64 || body.password.len() > 512 {
        return Err(AppError::Unauthorized("invalid username or password"));
    }

    // IP-based throttle first: protects against password spraying.
    match state.login_ip_limiter.check(&ip_str) {
        auth::rate_limit::Decision::Allowed => {}
        auth::rate_limit::Decision::Limited { retry_after_secs } => {
            return Err(AppError::TooManyRequests {
                retry_after_secs,
                message: "too many login attempts, try again later",
            })
        }
    }
    let user_key = username_raw.to_ascii_lowercase();
    match state.login_user_limiter.check(&user_key) {
        auth::rate_limit::Decision::Allowed => {}
        auth::rate_limit::Decision::Limited { retry_after_secs } => {
            return Err(AppError::TooManyRequests {
                retry_after_secs,
                message: "too many login attempts for this account, try again later",
            })
        }
    }

    // Persistent per-account lockout after repeated failures.
    let row = sqlx::query(
        "SELECT id, username, display_name, password_hash, role, active, quota_bytes,
                must_change_password, failed_attempts, locked_until
         FROM users WHERE username = ?",
    )
    .bind(&username_raw)
    .fetch_optional(&state.db)
    .await?;

    let Some(row) = row else {
        // Burn comparable CPU for unknown users.
        let _ =
            password::verify_password_async(body.password.clone(), dummy_hash().to_string()).await;
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.login")
                .anonymous(&username_raw)
                .failure()
                .detail("unknown username")
                .ip(&ip_str),
        )
        .await;
        return Err(AppError::Unauthorized("invalid username or password"));
    };

    let user_id: i64 = row.get("id");
    let username: String = row.get("username");
    let active: bool = row.get("active");
    let locked_until: i64 = row.get("locked_until");
    let failed_attempts: i64 = row.get("failed_attempts");
    let stored_hash: String = row.get("password_hash");
    let now = db::now_ms();

    if !active {
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.login")
                .object("user", user_id.to_string())
                .anonymous(&username)
                .denied()
                .detail("account disabled")
                .ip(&ip_str),
        )
        .await;
        return Err(AppError::Unauthorized("account is disabled"));
    }
    if locked_until > now {
        let retry = ((locked_until - now) as u64).div_ceil(1000).max(1);
        return Err(AppError::TooManyRequests {
            retry_after_secs: retry,
            message: "account temporarily locked after too many failed attempts",
        });
    }

    let ok = password::verify_password_async(body.password.clone(), stored_hash.clone()).await?;
    if !ok {
        let attempts = failed_attempts + 1;
        let lock_until = if attempts >= 5 { now + 15 * 60_000 } else { 0 };
        sqlx::query("UPDATE users SET failed_attempts = ?, locked_until = ? WHERE id = ?")
            .bind(if lock_until > 0 { 0 } else { attempts })
            .bind(lock_until)
            .bind(user_id)
            .execute(&state.db)
            .await?;
        if lock_until > 0 {
            account_noted(&state, user_id, "locked", false);
        }
        sqlx::query(
            "INSERT INTO login_attempts (username, ip, success, created_at) VALUES (?, ?, 0, ?)",
        )
        .bind(&username)
        .bind(&ip_str)
        .bind(now)
        .execute(&state.db)
        .await?;
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.login")
                .object("user", user_id.to_string())
                .anonymous(&username)
                .failure()
                .detail(if lock_until > 0 {
                    "invalid password; account locked for 15 minutes"
                } else {
                    "invalid password"
                })
                .ip(&ip_str),
        )
        .await;
        if lock_until > 0 {
            return Err(AppError::TooManyRequests {
                retry_after_secs: 900,
                message: "account temporarily locked after too many failed attempts",
            });
        }
        return Err(AppError::Unauthorized("invalid username or password"));
    }

    // Password verified: reset password failure counters and transparently upgrade weak hashes.
    let new_hash = if password::needs_rehash(&stored_hash) {
        password::hash_password_async(body.password.clone())
            .await
            .ok()
    } else {
        None
    };
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    if totp::is_enabled(&state.db, user_id).await? {
        sqlx::query(
            "UPDATE users SET failed_attempts = 0, locked_until = 0,
                    password_hash = COALESCE(?, password_hash) WHERE id = ?",
        )
        .bind(new_hash)
        .bind(user_id)
        .execute(&state.db)
        .await?;
        let challenge = totp::create_challenge(&state.db, user_id, &ip_str, &user_agent).await?;
        let mut response = Json(serde_json::json!({
            "twoFactorRequired": true,
            "challengeToken": challenge.token,
            "expiresAt": challenge.expires_at,
        }))
        .into_response();
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return Ok(response);
    }

    sqlx::query(
        "UPDATE users SET failed_attempts = 0, locked_until = 0, last_login_at = ?,
                password_hash = COALESCE(?, password_hash) WHERE id = ?",
    )
    .bind(now)
    .bind(new_hash)
    .bind(user_id)
    .execute(&state.db)
    .await?;
    sqlx::query(
        "INSERT INTO login_attempts (username, ip, success, created_at) VALUES (?, ?, 1, ?)",
    )
    .bind(&username)
    .bind(&ip_str)
    .bind(now)
    .execute(&state.db)
    .await?;
    state.login_user_limiter.reset(&user_key);
    state.login_ip_limiter.reset(&ip_str);

    issue_login_session(&state, user_id, &username, &ip_str, &user_agent, "auth.login", None).await
}

async fn issue_login_session(
    state: &AppState,
    user_id: i64,
    username: &str,
    ip_str: &str,
    user_agent: &str,
    audit_action: &'static str,
    detail: Option<&str>,
) -> AppResult<Response> {
    let new_session = session::create(
        &state.db,
        user_id,
        state.config.session_ttl_hours,
        ip_str,
        user_agent,
    )
    .await?;
    let csrf_token = csrf::token(&state.secrets, &new_session.session_id);
    sessions_changed(state, user_id);
    account_noted(state, user_id, "signed_in", false);

    let mut log = AuditLog::new(audit_action)
        .object("user", user_id.to_string())
        .anonymous(username)
        .success()
        .ip(ip_str);
    if let Some(d) = detail {
        log = log.detail(d);
    }
    audit::record_with_events(&state.db, &state.events, log).await;

    let record = users::find_by_id(&state.db, user_id)
        .await?
        .ok_or(AppError::internal("user vanished during login"))?;
    let cookie = auth::session_cookie(
        &new_session.token,
        state.config.session_ttl_hours,
        state.config.secure_cookies,
    );
    let body = LoginResponse {
        user: UserDto::from(record),
        csrf_token,
        expires_at: new_session.expires_at,
    };
    let mut response = Json(body).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).map_err(|_| AppError::internal("invalid cookie"))?,
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeResponse {
    pub user: UserDto,
    pub csrf_token: String,
    pub session_expires_at: i64,
    pub features: Features,
    /// Effective application permissions and group memberships for the
    /// launcher/UI. Group policy can hide or read-only-limit an application.
    pub permissions: PermissionsDto,
    pub server_time: i64,
    /// A session of an app's window on the server (`session::WINDOW_SESSION_AGENT`):
    /// the page shows the one window its address names (`?window=<appId>`).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub window: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppPermissionDto {
    pub allowed: bool,
    pub read_only: bool,
    pub label: String,
    /// False when the app was uninstalled in App Center (then `allowed`
    /// is false for everyone, administrators included).
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionsDto {
    pub apps: BTreeMap<String, AppPermissionDto>,
    pub groups: Vec<access::GroupRef>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Features {
    pub docker: bool,
    pub apps: bool,
    pub backup: bool,
    pub monitor: bool,
    pub activity_logs: bool,
    pub file_station: bool,
}

/// GET /api/auth/me
pub async fn me(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<MeResponse>> {
    let record = users::find_by_id(&state.db, user.id)
        .await?
        .ok_or(AppError::Unauthorized("account no longer exists"))?;
    let session: Option<(i64, String)> = sqlx::query_as(
        "SELECT expires_at, user_agent FROM sessions WHERE id = ? AND revoked_at IS NULL",
    )
    .bind(&user.session_id)
    .fetch_optional(&state.db)
    .await?;
    let window = session
        .as_ref()
        .is_some_and(|(_, agent)| agent == crate::auth::session::WINDOW_SESSION_AGENT);
    let expires_at = session
        .map(|(expires, _)| expires)
        .unwrap_or_else(|| db::now_ms() + state.config.session_ttl_hours * 3_600_000);
    let mut apps = BTreeMap::new();
    for app_id in access::app_ids() {
        let grant = access::app_access(&state.db, &user, &app_id).await?;
        apps.insert(
            app_id.clone(),
            AppPermissionDto {
                allowed: grant.allowed,
                read_only: grant.read_only,
                label: app_label(&app_id),
                installed: grant.fallback != "not-installed",
            },
        );
    }
    let allowed = |app: &str| apps.get(app).is_some_and(|entry| entry.allowed);
    let groups = access::group_refs_for_user(&state.db, user.id).await?;
    Ok(Json(MeResponse {
        csrf_token: csrf::token(&state.secrets, &user.session_id),
        session_expires_at: expires_at,
        features: Features {
            docker: state.docker.enabled,
            apps: state.docker.enabled && allowed("applications"),
            backup: allowed("backup"),
            monitor: allowed("monitor"),
            activity_logs: allowed("logs"),
            file_station: allowed("files"),
        },
        permissions: PermissionsDto { apps, groups },
        server_time: db::now_ms(),
        user: UserDto::from(record),
        window,
    }))
}

/// POST /api/auth/logout
/// Tell the account (Control Panel → Profile) and administrators (Users)
/// that its sessions changed.
pub(crate) fn sessions_changed(state: &AppState, user_id: i64) {
    state.events.publish_user_and_admin(
        "session.changed",
        user_id,
        serde_json::json!({ "userId": user_id }),
    );
}

/// Tell administrators (Users) about an account change that is no edit of
/// its settings: a sign-in, a lockout, a new password.
pub(crate) fn account_noted(state: &AppState, user_id: i64, event: &str, to_user: bool) {
    let data = serde_json::json!({ "userId": user_id, "event": event });
    if to_user {
        state
            .events
            .publish_user_and_admin("user.changed", user_id, data);
    } else {
        state.events.publish_admin("user.changed", data);
    }
}

pub async fn logout(State(state): State<AppState>, user: AuthUser) -> AppResult<Response> {
    session::revoke(&state.db, &user.session_id).await?;
    sessions_changed(&state, user.id);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.logout").actor(&user).success(),
    )
    .await;
    let mut response = Json(serde_json::json!({"ok": true})).into_response();
    for cookie in auth::clear_cookies(state.config.secure_cookies) {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    Ok(response)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

/// POST /api/auth/password
pub async fn change_password(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<ChangePasswordRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let ok = users::verify_password(&state.db, user.id, &body.current_password).await?;
    if !ok {
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("auth.password_change").actor(&user).denied(),
        )
        .await;
        return Err(AppError::Unauthorized("current password is incorrect"));
    }
    if body.new_password == body.current_password {
        return Err(AppError::bad_request(
            "new password must differ from the current password",
        ));
    }
    users::set_password(
        &state.db,
        user.id,
        &body.new_password,
        false,
        Some(&user.session_id),
    )
    .await?;
    sessions_changed(&state, user.id);
    account_noted(&state, user.id, "password", true);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.password_change").actor(&user).success(),
    )
    .await;
    Ok(Json(serde_json::json!({"ok": true})))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDto {
    pub id: String,
    pub ip: String,
    pub user_agent: String,
    pub created_at: i64,
    pub last_seen_at: i64,
    pub expires_at: i64,
    pub current: bool,
}

/// GET /api/auth/sessions
pub async fn list_sessions(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Vec<SessionDto>>> {
    let rows = sqlx::query(
        "SELECT id, ip, user_agent, created_at, last_seen_at, expires_at
         FROM sessions WHERE user_id = ? AND revoked_at IS NULL AND expires_at > ?
         ORDER BY last_seen_at DESC",
    )
    .bind(user.id)
    .bind(db::now_ms())
    .fetch_all(&state.db)
    .await?;
    Ok(Json(
        rows.into_iter()
            .map(|r| {
                let id: String = r.get("id");
                SessionDto {
                    current: id == user.session_id,
                    id,
                    ip: r.get("ip"),
                    user_agent: r.get("user_agent"),
                    created_at: r.get("created_at"),
                    last_seen_at: r.get("last_seen_at"),
                    expires_at: r.get("expires_at"),
                }
            })
            .collect(),
    ))
}

/// DELETE /api/auth/sessions/{id}
pub async fn revoke_session(
    State(state): State<AppState>,
    user: AuthUser,
    Path(session_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let owner: Option<i64> = sqlx::query_scalar("SELECT user_id FROM sessions WHERE id = ?")
        .bind(&session_id)
        .fetch_optional(&state.db)
        .await?;
    let owner_id = match owner {
        Some(owner_id) if owner_id == user.id || user.is_admin() => owner_id,
        _ => return Err(AppError::NotFound("session not found")),
    };
    session::revoke(&state.db, &session_id).await?;
    sessions_changed(&state, owner_id);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.session_revoke")
            .actor(&user)
            .object("session", session_id)
            .success(),
    )
    .await;
    Ok(Json(serde_json::json!({"ok": true})))
}

/// DELETE /api/auth/sessions — revoke every other session of the current user.
pub async fn revoke_all_sessions(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<serde_json::Value>> {
    let n = session::revoke_all_for_user(&state.db, user.id, Some(&user.session_id)).await?;
    sessions_changed(&state, user.id);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.session_revoke_all")
            .actor(&user)
            .success()
            .detail(format!("{n} sessions revoked")),
    )
    .await;
    Ok(Json(serde_json::json!({"ok": true, "revoked": n})))
}

// ---------------------------------------------------------------------------
// First-run setup
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupStatus {
    pub setup_required: bool,
    pub token_required: bool,
    pub version: &'static str,
    pub product: &'static str,
}

/// GET /api/setup/status
pub async fn setup_status(State(state): State<AppState>) -> Json<SetupStatus> {
    Json(SetupStatus {
        setup_required: !db::has_admin(&state.db).await,
        token_required: state.config.setup_token_required,
        version: crate::VERSION,
        product: crate::NAME,
    })
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupRequest {
    #[serde(default)]
    pub token: Option<String>,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub display_name: Option<String>,
}

/// POST /api/setup — create the first administrator exactly once.
///
/// This endpoint is disabled as soon as an active admin exists. When
/// `setup_token_required` is set (default) the operator must first run
/// `rast setup-token` on the server and paste the printed token.
pub async fn setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: PeerAddr,
    Json(body): Json<SetupRequest>,
) -> AppResult<Response> {
    if db::has_admin(&state.db).await {
        return Err(AppError::Forbidden("setup has already been completed"));
    }
    let ip = auth::client_ip(&headers, peer_ip(peer), &state.config).to_string();
    if state.config.setup_token_required {
        let provided = body.token.as_deref().unwrap_or("").trim().to_string();
        if provided.is_empty() {
            return Err(AppError::Forbidden(
                "a setup token is required; run `rast setup-token` on the server",
            ));
        }
        let expires: Option<i64> = db::get_setting(&state.db, "setup_token_expires")
            .await
            .and_then(|v| v.parse().ok());
        let stored_hash = db::get_setting(&state.db, "setup_token_hash").await;
        let valid = match (stored_hash, expires) {
            (Some(hash), Some(exp)) if exp > db::now_ms() => {
                let provided_hash = hex::encode(Sha256::digest(provided.as_bytes()));
                use subtle::ConstantTimeEq;
                provided_hash.as_bytes().ct_eq(hash.as_bytes()).into()
            }
            _ => false,
        };
        if !valid {
            audit::record_with_events(
                &state.db,
                &state.events,
                AuditLog::new("setup")
                    .anonymous(&body.username)
                    .denied()
                    .detail("invalid or expired setup token")
                    .ip(&ip),
            )
            .await;
            return Err(AppError::Forbidden(
                "invalid or expired setup token; generate a new one with `rast setup-token`",
            ));
        }
    }
    let user = users::create(
        &state.db,
        &state.config,
        &body.username,
        &body.password,
        Role::Admin,
        body.display_name.as_deref(),
        Some(0),
    )
    .await?;
    // Invalidate the token: one-shot.
    let _ = db::set_setting(&state.db, "setup_token_hash", "").await;
    let _ = db::set_setting(&state.db, "setup_token_expires", "0").await;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("setup")
            .object("user", user.id.to_string())
            .anonymous(&user.username)
            .success()
            .detail("first administrator created via setup endpoint")
            .ip(&ip),
    )
    .await;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "user": UserDto::from(user),
            "message": "administrator created; sign in to continue"
        })),
    )
        .into_response())
}

/// Issue a one-shot setup token (used by `rast setup-token`).
pub async fn issue_setup_token(pool: &sqlx::SqlitePool) -> AppResult<String> {
    use rand::RngCore;
    let mut bytes = [0u8; 24];
    rand::rng().fill_bytes(&mut bytes);
    let token = format!("rast_setup_{}", hex::encode(bytes));
    let hash = hex::encode(Sha256::digest(token.as_bytes()));
    db::set_setting(pool, "setup_token_hash", &hash).await?;
    db::set_setting(
        pool,
        "setup_token_expires",
        &(db::now_ms() + 3_600_000).to_string(),
    )
    .await?;
    Ok(token)
}


// ---------------------------------------------------------------------------
// Two-factor authentication (TOTP + recovery codes)
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoginTwoFactorRequest {
    pub challenge_token: String,
    pub code: String,
}

/// POST /api/auth/login/2fa — complete a password-verified login with a TOTP or recovery code.
pub async fn login_2fa(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: PeerAddr,
    Json(body): Json<LoginTwoFactorRequest>,
) -> AppResult<Response> {
    let ip = auth::client_ip(&headers, peer_ip(peer), &state.config);
    let ip_str = ip.to_string();
    match state.login_ip_limiter.check(&ip_str) {
        auth::rate_limit::Decision::Allowed => {}
        auth::rate_limit::Decision::Limited { retry_after_secs } => {
            return Err(AppError::TooManyRequests {
                retry_after_secs,
                message: "too many verification attempts, try again later",
            });
        }
    }
    let token = body.challenge_token.trim();
    let code = body.code.trim();
    if token.is_empty() || code.is_empty() || code.len() > 32 {
        return Err(AppError::Unauthorized("invalid verification code"));
    }
    let Some(challenge) = totp::lookup_challenge(&state.db, token).await? else {
        return Err(AppError::Unauthorized(
            "verification session expired; sign in again",
        ));
    };
    let Some(user) = users::find_by_id(&state.db, challenge.user_id).await? else {
        let _ = totp::delete_challenge(&state.db, &challenge.id).await;
        return Err(AppError::Unauthorized("account no longer exists"));
    };
    if !user.active {
        let _ = totp::delete_challenge(&state.db, &challenge.id).await;
        return Err(AppError::Unauthorized("account is disabled"));
    }

    match totp::verify_user_second_factor(&state.db, &state.secrets, user.id, code).await? {
        Some(used_recovery) => {
            totp::delete_challenge(&state.db, &challenge.id).await?;
            let now = db::now_ms();
            sqlx::query("UPDATE users SET last_login_at = ? WHERE id = ?")
                .bind(now)
                .bind(user.id)
                .execute(&state.db)
                .await?;
            sqlx::query(
                "INSERT INTO login_attempts (username, ip, success, created_at) VALUES (?, ?, 1, ?)",
            )
            .bind(&user.username)
            .bind(&ip_str)
            .bind(now)
            .execute(&state.db)
            .await?;
            state
                .login_user_limiter
                .reset(&user.username.to_ascii_lowercase());
            state.login_ip_limiter.reset(&ip_str);
            let ua = headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or(&challenge.user_agent)
                .to_string();
            let detail = if used_recovery {
                Some("signed in with 2FA recovery code")
            } else {
                Some("signed in with 2FA TOTP")
            };
            issue_login_session(
                &state,
                user.id,
                &user.username,
                &ip_str,
                &ua,
                "auth.login",
                detail,
            )
            .await
        }
        None => {
            let exhausted = totp::record_challenge_failure(&state.db, &challenge.id).await?;
            audit::record_with_events(
                &state.db,
                &state.events,
                AuditLog::new("auth.login_2fa")
                    .object("user", user.id.to_string())
                    .anonymous(&user.username)
                    .failure()
                    .detail(if exhausted {
                        "invalid 2FA code; challenge expired after too many attempts"
                    } else {
                        "invalid 2FA code"
                    })
                    .ip(&ip_str),
            )
            .await;
            if exhausted {
                Err(AppError::Unauthorized(
                    "too many invalid codes; please sign in again",
                ))
            } else {
                Err(AppError::Unauthorized(
                    "invalid verification code; try again or use a recovery code",
                ))
            }
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TwoFactorStatusResponse {
    pub enabled: bool,
    pub confirmed_at: Option<i64>,
    pub recovery_codes_remaining: i64,
}

/// GET /api/auth/2fa
pub async fn two_factor_status(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<TwoFactorStatusResponse>> {
    let st = totp::status(&state.db, user.id).await?;
    Ok(Json(TwoFactorStatusResponse {
        enabled: st.enabled,
        confirmed_at: st.confirmed_at,
        recovery_codes_remaining: st.recovery_codes_remaining,
    }))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TwoFactorSetupResponse {
    pub secret: String,
    pub otpauth_url: String,
    pub qr_svg: String,
    pub issuer: String,
    pub account: String,
}

/// POST /api/auth/2fa/setup — start enrollment and return QR SVG + Base32 secret.
pub async fn two_factor_setup(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<TwoFactorSetupResponse>> {
    let secret = totp::begin_enrollment(&state.db, &state.secrets, user.id).await?;
    let issuer = db::get_setting(&state.db, "siteName")
        .await
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::NAME.to_string());
    let otpauth_url = totp::otpauth_uri(&issuer, &user.username, &secret);
    let qr_svg = totp::render_qr_svg(&otpauth_url)?;
    Ok(Json(TwoFactorSetupResponse {
        secret,
        otpauth_url,
        qr_svg,
        issuer,
        account: user.username,
    }))
}

#[derive(Debug, Deserialize)]
pub struct TwoFactorConfirmRequest {
    pub code: String,
}

/// POST /api/auth/2fa/confirm — verify one 6-digit code, activate 2FA, and return recovery codes.
pub async fn two_factor_confirm(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<TwoFactorConfirmRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let recovery_codes =
        totp::confirm_enrollment(&state.db, &state.secrets, user.id, body.code.trim()).await?;
    account_noted(&state, user.id, "2fa_enabled", true);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.2fa_enable").actor(&user).success(),
    )
    .await;
    Ok(Json(serde_json::json!({
        "enabled": true,
        "recoveryCodes": recovery_codes,
    })))
}

#[derive(Debug, Deserialize)]
pub struct PasswordOnlyRequest {
    pub password: String,
}

/// POST /api/auth/2fa/recovery-codes — replace recovery codes after password check.
pub async fn two_factor_regenerate_codes(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<PasswordOnlyRequest>,
) -> AppResult<Json<serde_json::Value>> {
    if !totp::is_enabled(&state.db, user.id).await? {
        return Err(AppError::bad_request(
            "two-factor authentication is not enabled",
        ));
    }
    if !users::verify_password(&state.db, user.id, &body.password).await? {
        return Err(AppError::Unauthorized("current password is incorrect"));
    }
    let codes = totp::replace_recovery_codes(&state.db, user.id).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.2fa_recovery_regenerate")
            .actor(&user)
            .success(),
    )
    .await;
    Ok(Json(serde_json::json!({ "recoveryCodes": codes })))
}

#[derive(Debug, Deserialize)]
pub struct TwoFactorDisableRequest {
    pub password: String,
    pub code: String,
}

/// POST /api/auth/2fa/disable — disable 2FA after verifying current password + 2FA code.
pub async fn two_factor_disable(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<TwoFactorDisableRequest>,
) -> AppResult<Json<serde_json::Value>> {
    if !totp::is_enabled(&state.db, user.id).await? {
        return Err(AppError::bad_request(
            "two-factor authentication is not enabled",
        ));
    }
    if !users::verify_password(&state.db, user.id, &body.password).await? {
        return Err(AppError::Unauthorized("current password is incorrect"));
    }
    if totp::verify_user_second_factor(&state.db, &state.secrets, user.id, body.code.trim())
        .await?
        .is_none()
    {
        return Err(AppError::Unauthorized(
            "invalid 6-digit code or recovery code",
        ));
    }
    totp::disable(&state.db, user.id).await?;
    account_noted(&state, user.id, "2fa_disabled", true);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("auth.2fa_disable").actor(&user).success(),
    )
    .await;
    Ok(Json(serde_json::json!({ "enabled": false })))
}

// ---------------------------------------------------------------------------
// QR Device Login
// ---------------------------------------------------------------------------

fn request_origin(state: &AppState, headers: &HeaderMap) -> String {
    if let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
    {
        return origin.trim_end_matches('/').to_string();
    }
    if let Some(public) = state
        .config
        .public_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return public.trim_end_matches('/').to_string();
    }
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .unwrap_or("localhost:8720");
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .unwrap_or(if state.config.secure_cookies {
            "https"
        } else {
            "http"
        });
    format!("{proto}://{host}")
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrStartResponse {
    pub request_id: String,
    pub poll_secret: String,
    pub verification_code: String,
    pub approve_url: String,
    pub qr_svg: String,
    pub expires_at: i64,
}

/// POST /api/auth/qr/start — generate a short-lived QR code for device sign-in.
pub async fn qr_start(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: PeerAddr,
) -> AppResult<Response> {
    let ip = auth::client_ip(&headers, peer_ip(peer), &state.config).to_string();
    match state.login_ip_limiter.check(&format!("qr:{ip}")) {
        auth::rate_limit::Decision::Allowed => {}
        auth::rate_limit::Decision::Limited { retry_after_secs } => {
            return Err(AppError::TooManyRequests {
                retry_after_secs,
                message: "too many QR sign-in requests, wait a moment",
            });
        }
    }
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let started = qr_login::start(&state.db, &ip, ua).await?;
    let origin = request_origin(&state, &headers);
    let approve_url = format!("{origin}/?qr_login={}", started.approve_token);
    let qr_svg = totp::render_qr_svg(&approve_url)?;
    let mut response = Json(QrStartResponse {
        request_id: started.id,
        poll_secret: started.poll_secret,
        verification_code: started.verification_code,
        approve_url,
        qr_svg,
        expires_at: started.expires_at,
    })
    .into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrPollRequest {
    pub request_id: String,
    pub poll_secret: String,
}

/// POST /api/auth/qr/poll — polled by the requesting browser until approved/denied/expired.
pub async fn qr_poll(
    State(state): State<AppState>,
    headers: HeaderMap,
    peer: PeerAddr,
    Json(body): Json<QrPollRequest>,
) -> AppResult<Response> {
    match qr_login::poll(&state.db, body.request_id.trim(), body.poll_secret.trim()).await? {
        qr_login::PollOutcome::Pending { expires_at } => {
            let mut resp = Json(serde_json::json!({
                "status": "pending",
                "expiresAt": expires_at,
            }))
            .into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(resp)
        }
        qr_login::PollOutcome::Denied => {
            let mut resp = Json(serde_json::json!({ "status": "denied" })).into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(resp)
        }
        qr_login::PollOutcome::Expired => {
            let mut resp = Json(serde_json::json!({ "status": "expired" })).into_response();
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(resp)
        }
        qr_login::PollOutcome::Approved { user_id } => {
            let Some(user) = users::find_by_id(&state.db, user_id).await? else {
                return Err(AppError::Unauthorized("account no longer exists"));
            };
            if !user.active {
                return Err(AppError::Unauthorized("account is disabled"));
            }
            let ip_str = auth::client_ip(&headers, peer_ip(peer), &state.config).to_string();
            let ua = headers
                .get(header::USER_AGENT)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let now = db::now_ms();
            sqlx::query("UPDATE users SET last_login_at = ? WHERE id = ?")
                .bind(now)
                .bind(user.id)
                .execute(&state.db)
                .await?;
            let new_session = session::create(
                &state.db,
                user.id,
                state.config.session_ttl_hours,
                &ip_str,
                &ua,
            )
            .await?;
            let csrf_token = csrf::token(&state.secrets, &new_session.session_id);
            sessions_changed(&state, user.id);
            account_noted(&state, user.id, "signed_in", false);
            audit::record_with_events(
                &state.db,
                &state.events,
                AuditLog::new("auth.qr_login")
                    .object("user", user.id.to_string())
                    .anonymous(&user.username)
                    .success()
                    .detail("signed in via approved QR device login")
                    .ip(&ip_str),
            )
            .await;
            let cookie = auth::session_cookie(
                &new_session.token,
                state.config.session_ttl_hours,
                state.config.secure_cookies,
            );
            let mut response = Json(serde_json::json!({
                "status": "approved",
                "user": UserDto::from(user),
                "csrfToken": csrf_token,
                "expiresAt": new_session.expires_at,
            }))
            .into_response();
            response.headers_mut().insert(
                header::SET_COOKIE,
                HeaderValue::from_str(&cookie)
                    .map_err(|_| AppError::internal("invalid cookie"))?,
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            Ok(response)
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct QrInspectQuery {
    pub token: Option<String>,
    pub code: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QrInspectResponse {
    pub request_id: String,
    pub verification_code: String,
    pub requester_ip: String,
    pub requester_ua: String,
    pub created_at: i64,
    pub expires_at: i64,
}

/// GET /api/auth/qr/inspect — inspect a pending QR sign-in request from a signed-in device.
pub async fn qr_inspect(
    State(state): State<AppState>,
    _user: AuthUser,
    Query(q): Query<QrInspectQuery>,
) -> AppResult<Json<QrInspectResponse>> {
    let info = qr_login::inspect(&state.db, q.token.as_deref(), q.code.as_deref()).await?;
    Ok(Json(QrInspectResponse {
        request_id: info.id,
        verification_code: info.verification_code,
        requester_ip: info.requester_ip,
        requester_ua: info.requester_ua,
        created_at: info.created_at,
        expires_at: info.expires_at,
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrRespondRequest {
    pub request_id: String,
    pub approve: bool,
}

/// POST /api/auth/qr/respond — explicitly approve or deny a QR sign-in request.
pub async fn qr_respond(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<QrRespondRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let info =
        qr_login::respond(&state.db, body.request_id.trim(), user.id, body.approve).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new(if body.approve {
            "auth.qr_approve"
        } else {
            "auth.qr_deny"
        })
        .actor(&user)
        .object("qr_login", &info.id)
        .success()
        .detail(format!("requester ip={}", info.requester_ip)),
    )
    .await;
    Ok(Json(serde_json::json!({
        "ok": true,
        "status": info.status,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;


    use axum::{
        body::Body,
        http::{Method, Request},
    };
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    async fn test_app() -> (tempfile::TempDir, axum::Router, AppState) {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::config::Config::from_parts(
            None,
            crate::config::FileConfig {
                data_dir: Some(dir.path().join("data")),
                storage_dir: Some(dir.path().join("storage")),
                docker_enabled: Some(false),
                setup_token_required: Some(false),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        cfg.secure_cookies = false;
        let state = AppState::new(cfg).await.unwrap();
        users::create(
            &state.db,
            &state.config,
            "alice",
            "Sup3r-Secret-1!",
            Role::Admin,
            Some("Alice"),
            Some(0),
        )
        .await
        .unwrap();
        let app = crate::api::router(state.clone());
        (dir, app, state)
    }

    async fn send_json(
        app: &axum::Router,
        method: Method,
        uri: &str,
        body: Option<serde_json::Value>,
        cookie: Option<&str>,
        csrf: Option<&str>,
    ) -> (StatusCode, HeaderMap, serde_json::Value) {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, c);
        }
        if let Some(t) = csrf {
            req = req.header("x-csrf-token", t);
        }
        let body = if let Some(b) = body {
            req = req.header(header::CONTENT_TYPE, "application/json");
            Body::from(b.to_string())
        } else {
            Body::empty()
        };
        let mut request = req.body(body).unwrap();
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                54321,
            ))));
        let resp = app.clone().oneshot(request).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
        (status, headers, json)
    }

    fn extract_cookie(headers: &HeaderMap) -> String {
        headers
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(';').next())
            .unwrap()
            .to_string()
    }

    #[tokio::test]
    async fn full_2fa_and_qr_login_http_flow() {
        let (_dir, app, _state) = test_app().await;

        // 1. Password login before 2FA is enabled.
        let (st, hdrs, body) = send_json(
            &app,
            Method::POST,
            "/api/auth/login",
            Some(serde_json::json!({"username": "alice", "password": "Sup3r-Secret-1!"})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let cookie = extract_cookie(&hdrs);
        let csrf = body["csrfToken"].as_str().unwrap().to_string();

        // 2. Enroll 2FA (setup + confirm).
        let (st, _, setup) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/setup",
            None,
            Some(&cookie),
            Some(&csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let secret = setup["secret"].as_str().unwrap();
        assert!(setup["qrSvg"].as_str().unwrap().contains("<svg"));

        let secret_bytes = totp::base32_decode(secret).unwrap();
        let step = (db::now_secs() as u64) / 30;
        let code = totp::code_for_step(&secret_bytes, step);

        let (st, _, confirm) = send_json(
            &app,
            Method::POST,
            "/api/auth/2fa/confirm",
            Some(serde_json::json!({"code": code})),
            Some(&cookie),
            Some(&csrf),
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        let recovery_code = confirm["recoveryCodes"][0].as_str().unwrap().to_string();

        // 3. New login now requires 2FA challenge.
        let (st, hdrs2, chal) = send_json(
            &app,
            Method::POST,
            "/api/auth/login",
            Some(serde_json::json!({"username": "alice", "password": "Sup3r-Secret-1!"})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(chal["twoFactorRequired"], true);
        assert!(hdrs2.get(header::SET_COOKIE).is_none());
        let challenge_token = chal["challengeToken"].as_str().unwrap();

        // Wrong code rejected.
        let (st, _, _) = send_json(
            &app,
            Method::POST,
            "/api/auth/login/2fa",
            Some(serde_json::json!({"challengeToken": challenge_token, "code": "000000"})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);

        // Recovery code succeeds and issues a valid session cookie.
        let (st, hdrs3, login2) = send_json(
            &app,
            Method::POST,
            "/api/auth/login/2fa",
            Some(serde_json::json!({"challengeToken": challenge_token, "code": recovery_code})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(login2["user"]["twoFactorEnabled"], true);
        let cookie2 = extract_cookie(&hdrs3);
        let csrf2 = login2["csrfToken"].as_str().unwrap().to_string();

        // 4. QR Device Login: unauthenticated browser starts -> signed-in device inspects & approves -> browser polls & gets session.
        let (st, _, qr) = send_json(&app, Method::POST, "/api/auth/qr/start", None, None, None).await;
        assert_eq!(st, StatusCode::OK);
        assert!(qr["qrSvg"].as_str().unwrap().contains("<svg"));
        let req_id = qr["requestId"].as_str().unwrap();
        let poll_secret = qr["pollSecret"].as_str().unwrap();
        let vcode = qr["verificationCode"].as_str().unwrap();

        let (st, _, poll1) = send_json(
            &app,
            Method::POST,
            "/api/auth/qr/poll",
            Some(serde_json::json!({"requestId": req_id, "pollSecret": poll_secret})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(poll1["status"], "pending");

        // Signed-in device inspects by 6-digit code and approves.
        let (st, _, inspected) = send_json(
            &app,
            Method::GET,
            &format!("/api/auth/qr/inspect?code={vcode}"),
            None,
            Some(&cookie2),
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(inspected["requestId"], req_id);

        let (st, _, _) = send_json(
            &app,
            Method::POST,
            "/api/auth/qr/respond",
            Some(serde_json::json!({"requestId": req_id, "approve": true})),
            Some(&cookie2),
            Some(&csrf2),
        )
        .await;
        assert_eq!(st, StatusCode::OK);

        // Requesting browser polls again -> receives approved + session cookie!
        let (st, hdrs4, poll2) = send_json(
            &app,
            Method::POST,
            "/api/auth/qr/poll",
            Some(serde_json::json!({"requestId": req_id, "pollSecret": poll_secret})),
            None,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(poll2["status"], "approved");
        let qr_cookie = extract_cookie(&hdrs4);

        // New session from QR works on /api/auth/me.
        let (st, _, me) = send_json(&app, Method::GET, "/api/auth/me", None, Some(&qr_cookie), None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(me["user"]["username"], "alice");
    }

    #[test]
    fn setup_token_hash_is_not_reversible() {
        let token = "rast_setup_abcdef";
        let hash = hex::encode(Sha256::digest(token.as_bytes()));
        assert_eq!(hash.len(), 64);
        assert!(!hash.contains(token));
    }
}
