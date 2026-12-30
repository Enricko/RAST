//! A page of an app's for people without an account (`app.guests` in its
//! manifest, host API 21), such as the one RAST Remote's invitations open.
//!
//! An administrator allows it for each app; until then, and for an app that
//! has none, `/guest/<app id>` answers as if there were nothing. The page has
//! no session: RAST looks at no cookie here, and hands the app no account.
//! It gets
//!
//! - the files in the folder of `app.guests.entry` (they are public),
//! - one WebSocket, `/guest/<app id>/live`, which RAST passes on to
//!   `app.guests.webSocket` with `X-Rast-Guest: 1` and the visitor's address
//!   (`super::ws`), on limits of its own, apart from the accounts'. Until the
//!   app says that it knows them the visitor is a stranger: they have seconds,
//!   and places apart from those of the guests the app knows.
//!
//! Who may do what is the app's to decide: an invitation is a secret that
//! the app made, which the page takes from its address's `#…` (that part
//! never reaches a server or a log) and tells the app as its first message.

use std::{net::IpAddr, path::Path as FsPath, sync::Arc, sync::OnceLock, time::Duration};

use axum::{
    extract::{Path, Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{proxy, ws, App};
use crate::{
    access,
    audit::{self, AuditLog},
    auth::{
        self,
        rate_limit::{Decision, RateLimiter},
        AdminUser, AuthUser, ClientIp, PeerAddr,
    },
    db,
    error::{AppError, AppResult},
    state::AppState,
};

/// An administrator allowed or closed an app's page: `{app}`. Open
/// connections are looked at again at once.
pub const EVENT: &str = "app.guests";

/// What the page may do: run the app's own files, and talk to RAST's address
/// alone. No other page shows it in a frame.
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
img-src 'self' data: blob:; font-src 'self' data: blob:; connect-src 'self'; media-src 'self' blob:; \
frame-src 'self'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

fn key(app_id: &str) -> String {
    format!("apps.guests.{app_id}")
}

/// Since when (unix milliseconds) the app's page is open: an administrator
/// allowed it then, and the app is installed and has one. `None`: closed.
/// The app hears the time, so that an invitation from before it was closed
/// stays dead when it is allowed again.
///
/// An error is no answer: nobody new comes in then, and who is inside stays.
pub async fn allowed_since(state: &AppState, app: &App) -> Result<Option<i64>, sqlx::Error> {
    if app.spec.guests.is_none() {
        return Ok(None);
    }
    let installed = access::app_installed(&state.db, &app.app_id).await;
    let since: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(key(&app.app_id))
        .fetch_optional(&state.db)
        .await?;
    // (That one takes an error for "no": asked again once the database answers.)
    if !installed && !access::app_installed(&state.db, &app.app_id).await {
        return Ok(None);
    }
    Ok(since
        .and_then(|since| since.parse().ok())
        .filter(|since| *since > 0))
}

/// The app was removed: installed again, its page starts closed.
pub async fn forget(pool: &sqlx::SqlitePool, app_id: &str) {
    if let Err(error) = sqlx::query("DELETE FROM settings WHERE key = ?")
        .bind(key(app_id))
        .execute(pool)
        .await
    {
        tracing::warn!(app = %app_id, %error, "cannot forget who may open the app's page");
    }
}

/// A visitor's address as limits count it: one household's IPv6 addresses
/// (a /64) are one.
pub(super) fn neighborhood(ip: IpAddr) -> i64 {
    match ip.to_canonical() {
        IpAddr::V4(ip) => i64::from(u32::from(ip)),
        IpAddr::V6(ip) => (u128::from(ip) >> 64) as i64,
    }
}

/// Pages and connections opened from one address.
fn limiter() -> &'static RateLimiter {
    static LIMITER: OnceLock<RateLimiter> = OnceLock::new();
    LIMITER.get_or_init(|| RateLimiter::new(60, Duration::from_secs(5 * 60)))
}

fn too_often(ip: IpAddr) -> Option<Response> {
    match limiter().check(&neighborhood(ip).to_string()) {
        Decision::Allowed => None,
        Decision::Limited { retry_after_secs } => Some(
            AppError::TooManyRequests {
                message: "too many visits from your address; try again in a few minutes",
                retry_after_secs,
            }
            .into_response(),
        ),
    }
}

async fn open_app(state: &AppState, app_id: &str) -> Option<Arc<App>> {
    let app = state.apps.get(app_id)?;
    let since = allowed_since(state, &app).await.ok().flatten();
    since.map(|_| app)
}

/// Headers of everything a visitor gets.
fn guarded(mut response: Response) -> Response {
    let headers = response.headers_mut();
    for (name, value) in [
        ("content-security-policy", CSP),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
        ("x-robots-tag", "noindex, nofollow"),
    ] {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    response
}

fn page_of(status: StatusCode, title: &str, head: &str, body: &str) -> Response {
    let title = title
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let html = format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1, viewport-fit=cover\">\n\
         <title>{title}</title>\n{head}</head>\n<body>{body}</body>\n</html>\n"
    );
    let mut response = guarded((status, html).into_response());
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn nothing_here() -> Response {
    page_of(
        StatusCode::NOT_FOUND,
        "404",
        "",
        "<main style=\"margin:0;min-height:100vh;display:grid;place-content:center;text-align:center;\
         font:16px/1.5 system-ui,sans-serif;color-scheme:light dark\"><h1 style=\"margin:0;font-size:3rem\">404</h1>\
         <p style=\"margin:0;opacity:.65\">Not found</p></main>",
    )
}

/// GET /guest/{app} — the page, which loads the app's module.
pub async fn page(
    State(state): State<AppState>,
    peer: PeerAddr,
    Path(app_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let ip = auth::client_ip(&headers, peer.0.ip(), &state.config);
    if let Some(refusal) = too_often(ip) {
        return guarded(refusal);
    }
    let Some(app) = open_app(&state, &app_id).await else {
        return nothing_here();
    };
    let Some(guests) = &app.spec.guests else {
        return nothing_here();
    };
    // (Letters, digits and `._-/+` alone: the manifest's rules.)
    let base = format!(
        "/guest/{}/files/{}/{}",
        app.app_id, app.version, app.revision
    );
    let styles: String = guests
        .styles
        .iter()
        .map(|style| format!("<link rel=\"stylesheet\" href=\"{base}/{style}\">\n"))
        .collect();
    let head = format!(
        "{styles}<script type=\"module\" src=\"{base}/{}\"></script>\n",
        guests.entry
    );
    // (The page says what it is once it knows that its link leads somewhere.)
    page_of(StatusCode::OK, "", &head, "")
}

/// GET /guest/{app}/files/{version}/{revision}/{*path} — a file of the page.
pub async fn files(
    State(state): State<AppState>,
    Path((app_id, version, revision, path)): Path<(String, String, u32, String)>,
    headers: HeaderMap,
) -> AppResult<Response> {
    let missing = || AppError::NotFound("app file not found");
    let app = open_app(&state, &app_id)
        .await
        .filter(|app| app.version == version && app.revision == revision)
        .ok_or_else(missing)?;
    let guests = app.spec.guests.as_ref().ok_or_else(missing)?;
    let folder = FsPath::new(&guests.entry)
        .parent()
        .unwrap_or(FsPath::new(""));
    let mut response = guarded(proxy::file_in(&state, &app, folder, &path, &headers).await?);
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    Ok(response)
}

/// GET /guest/{app}/live — the page's connection to the app's server.
pub async fn live(
    State(state): State<AppState>,
    peer: PeerAddr,
    Path(app_id): Path<String>,
    request: Request,
) -> Response {
    let ip = auth::client_ip(request.headers(), peer.0.ip(), &state.config);
    if let Some(refusal) = too_often(ip) {
        return refusal;
    }
    let missing = || AppError::NotFound("app not found").into_response();
    let Some(app) = state.apps.get(&app_id) else {
        return missing();
    };
    match allowed_since(&state, &app).await {
        Ok(Some(since)) => ws::open_guest(&state, &app, ip, since, request).await,
        Ok(None) => missing(),
        Err(_) => AppError::unavailable("try again in a moment").into_response(),
    }
}

/// Signs out whoever came by this app's page and works on a desktop itself.
pub(super) async fn end_visits(state: &AppState, app: &App) {
    let ended = auth::visit::end_guests_of(&app.app_id);
    let why = "links for people without an account were turned off";
    crate::api::visits::over(state, ended, why).await;
}

// ---------------------------------------------------------- who decides it

async fn the_app(state: &AppState, user: &AuthUser, app_id: &str) -> AppResult<Arc<App>> {
    let missing = || AppError::NotFound("app not found");
    let app = state
        .apps
        .get(app_id)
        .filter(|app| app.spec.guests.is_some())
        .ok_or_else(missing)?;
    if !proxy::may_open(state, user, &app).await? {
        return Err(missing());
    }
    Ok(app)
}

async fn view(state: &AppState, app: &App) -> AppResult<Value> {
    let since = allowed_since(state, app).await?;
    Ok(json!({
        "allowed": since.is_some(),
        "since": since,
        "path": format!("/guest/{}", app.app_id),
        "origin": state.config.public_url.as_deref().map(|url| url.trim_end_matches('/')),
    }))
}

/// GET /api/appguests/{app}: whether people without an account may open the
/// app's page, and where it is.
pub async fn get(
    State(state): State<AppState>,
    user: AuthUser,
    Path(app_id): Path<String>,
) -> AppResult<Json<Value>> {
    let app = the_app(&state, &user, &app_id).await?;
    Ok(Json(view(&state, &app).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Change {
    allowed: bool,
}

/// PUT /api/appguests/{app}: administrators allow it, or close it, which
/// ends the connections that are open.
pub async fn put(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(app_id): Path<String>,
    Json(change): Json<Change>,
) -> AppResult<Json<Value>> {
    let app = the_app(&state, &admin.0, &app_id).await?;
    let value = match (change.allowed, allowed_since(&state, &app).await?) {
        (false, _) => 0,
        // Said twice, it changes nothing for those who were invited since.
        (true, Some(since)) => since,
        (true, None) => db::now_ms(),
    };
    db::set_setting(&state.db, &key(&app.app_id), &value.to_string()).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("app.guests")
            .actor(&admin.0)
            .ip(ip.as_string())
            .object("app", app.app_id.clone())
            .detail(if change.allowed {
                "people without an account may open its page by invitation"
            } else {
                "closed for people without an account"
            })
            .success(),
    )
    .await;
    state.events.publish(EVENT, json!({ "app": app.app_id }));
    if !change.allowed {
        end_visits(&state, &app).await;
    }
    Ok(Json(view(&state, &app).await?))
}
