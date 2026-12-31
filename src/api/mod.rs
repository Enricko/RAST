//! HTTP API router.
//!
//! Public endpoints (login/setup/health) are mounted unauthenticated. Every
//! other endpoint passes through the session + CSRF middleware and must check
//! object-level permissions in its handler.

use axum::{http::StatusCode, middleware, response::IntoResponse, routing::get, Router};

use crate::{
    auth::middleware::{one_session, require_auth},
    error::AppError,
    server,
    state::AppState,
};

pub mod alerts;
pub mod android;
pub mod appearance;
pub mod apps;
pub mod auth;
pub mod backup;
pub mod cli;
pub mod code;
pub mod dbstudio;
pub mod desktop;
pub mod desktop_requests;
pub mod docker;
pub mod editor;
pub mod events;
pub mod files;
pub mod fonts;
pub mod groups;
pub mod hardware;
pub mod host_terminal;
pub mod jobs;
pub mod links;
pub mod logs;
pub mod mail;
pub mod monitor;
pub mod mysql;
pub mod network;
pub mod notifications;
pub mod overload;
pub mod packages;
pub mod prefs;
pub mod security;
pub mod settings;
pub mod studio;
pub mod system;
pub mod terminal;
pub mod together;
pub mod update;
pub mod users;
pub mod visits;
pub mod webstorage;

/// Build the complete application router (API + embedded frontend).
pub fn router(state: AppState) -> Router {
    router_with(state, Router::new())
}

/// The router with more signed-in routes, behind the same sign-in and app
/// access checks as RAST's own: an app package's API served in the same
/// program (RAST AI's tests mount `/api/ai/*` this way).
pub fn router_with(state: AppState, extra: Router<AppState>) -> Router {
    let protected = signed_in(&state, extra)
        // What an AI program's click made the page send.
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::cli::hand::check,
        ))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

    Router::new()
        .merge(public_routes())
        .merge(protected)
        .fallback(server::static_files)
        // Control Panel → Security → Auto Block: blocked addresses get 403.
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::security::autoblock::guard,
        ))
        .layer(middleware::from_fn_with_state(state.clone(), one_session))
        .layer(middleware::from_fn(crate::encoding::compress_json))
        .layer(middleware::map_response(says_rast))
        .with_state(state)
}

/// The same signed-in routes for requests that are an account's already (its
/// [`crate::auth::AuthUser`] is in the request): the command line of its
/// workspace ([`crate::cli`]). Never reachable from the network.
pub fn router_for_accounts(state: AppState) -> Router {
    signed_in(&state, Router::new()).with_state(state)
}

/// Every signed-in route with the rules about apps, without the sign-in.
fn signed_in(state: &AppState, extra: Router<AppState>) -> Router<AppState> {
    Router::new()
        .merge(auth::routes())
        .merge(users::routes())
        .merge(settings::routes())
        .merge(logs::routes())
        .merge(jobs::routes())
        .merge(system::protected_routes())
        .merge(update::routes())
        .merge(files::routes())
        .merge(links::routes())
        .merge(fonts::routes())
        .merge(groups::routes())
        .merge(appearance::routes())
        .merge(notifications::routes())
        .merge(desktop::routes())
        .merge(desktop_requests::routes())
        .merge(together::routes())
        .merge(visits::routes())
        .merge(apps::routes())
        .merge(docker::routes())
        .merge(terminal::routes())
        .merge(code::routes())
        .merge(cli::routes())
        .merge(crate::circuit::routes())
        .merge(android::routes())
        .merge(mysql::routes())
        .merge(dbstudio::routes())
        .merge(editor::routes())
        .merge(host_terminal::routes())
        .merge(monitor::routes())
        .merge(alerts::routes())
        .merge(overload::routes())
        .merge(backup::routes())
        .merge(security::routes())
        .merge(hardware::routes())
        .merge(network::routes())
        .merge(packages::routes())
        .merge(webstorage::routes())
        .merge(prefs::routes())
        .merge(studio::routes())
        .merge(mail::routes().route_layer(middleware::from_fn_with_state(
            state.clone(),
            mail::announce_admin_changes,
        )))
        .merge(extra)
        .route("/api/events", get(events::stream))
        // VS Code: the account's own code-server (`crate::codeserver`).
        .route(
            crate::codeserver::URL_PREFIX,
            axum::routing::any(crate::codeserver::proxy::redirect),
        )
        .route(
            "/code/",
            axum::routing::any(crate::codeserver::proxy::serve),
        )
        .route(
            "/code/{*rest}",
            axum::routing::any(crate::codeserver::proxy::serve),
        )
        // The account's own Android phone (`crate::codeserver::PHONE`).
        .route(
            "/api/android/phone/{*rest}",
            axum::routing::any(crate::codeserver::proxy::serve_phone),
        )
        // The account's own phpMyAdmin (`crate::codeserver::PHPMYADMIN`).
        .route(
            "/phpmyadmin",
            axum::routing::any(crate::codeserver::proxy::redirect_phpmyadmin),
        )
        .route(
            "/phpmyadmin/",
            axum::routing::any(crate::codeserver::proxy::serve_phpmyadmin),
        )
        .route(
            "/phpmyadmin/{*rest}",
            axum::routing::any(crate::codeserver::proxy::serve_phpmyadmin),
        )
        // The account's own RAST DB Studio (`crate::codeserver::DB_STUDIO`).
        .route(
            "/api/dbstudio/mine/{*rest}",
            axum::routing::any(crate::codeserver::proxy::serve_db_studio),
        )
        // The server side of the account's RAST Code (`crate::codeserver::EDITOR`).
        .route(
            "/api/rast-code/server/{*rest}",
            axum::routing::any(crate::codeserver::proxy::serve_editor),
        )
        // Package Center apps: their windows, and their APIs (any
        // `/api/<segment>` RAST does not answer itself).
        .route("/api/appfiles", get(crate::apphost::proxy::windows))
        .route(
            "/api/appfiles/{app_id}/{version}/{revision}/{*path}",
            get(crate::apphost::proxy::files),
        )
        // Their web addresses of their own.
        .route(
            "/api/appsites/{app_id}",
            get(crate::apphost::site::get).put(crate::apphost::site::put),
        )
        .route(
            "/api/appsites/{app_id}/check",
            axum::routing::post(crate::apphost::site::check),
        )
        // Whether people without an account may open an app's page.
        .route(
            "/api/appguests/{app_id}",
            get(crate::apphost::guests::get).put(crate::apphost::guests::put),
        )
        .route(
            "/api/{segment}",
            axum::routing::any(crate::apphost::proxy::forward),
        )
        .route(
            "/api/{segment}/{*rest}",
            axum::routing::any(crate::apphost::proxy::forward),
        )
        .route_layer(middleware::from_fn_with_state(
            state.clone(),
            crate::access::middleware::enforce_app_policy,
        ))
}

/// Every answer says that RAST gives it, also through a web server in front
/// of it: RAST Browser keeps the ports that lead to RAST closed by it.
async fn says_rast(mut response: axum::response::Response) -> axum::response::Response {
    response
        .headers_mut()
        .insert("x-rast", axum::http::HeaderValue::from_static("1"));
    response
}

fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/healthz", get(system::healthz))
        .route("/api/bootstrap", get(system::bootstrap))
        .route("/api/setup/status", get(auth::setup_status))
        .route("/api/setup", axum::routing::post(auth::setup))
        .route("/api/auth/login", axum::routing::post(auth::login))
        .route("/api/auth/login/2fa", axum::routing::post(auth::login_2fa))
        // Web page windows' files: their pages run in an opaque origin, so
        // their requests carry no session; the address's key is the check.
        .route(
            "/api/appweb/{key}/{*path}",
            get(crate::apphost::proxy::web_files),
        )
        // The same for pages of RAST Code's extensions.
        .route(
            "/api/rast-code/webview/{key}/{*path}",
            get(crate::codeserver::webviews::serve),
        )
        // An app's page for people without an account, once an
        // administrator allows it.
        .route("/guest/{app_id}", get(crate::apphost::guests::page))
        .route(
            "/guest/{app_id}/files/{version}/{revision}/{*path}",
            get(crate::apphost::guests::files),
        )
        .route("/guest/{app_id}/live", get(crate::apphost::guests::live))
        .merge(visits::public_routes())
        .merge(studio::public_routes())
        .merge(links::public_routes())
        .merge(mail::public_routes())
}

/// Shared helper: JSON 501 for features not yet available on this host.
pub fn not_implemented(what: &'static str) -> axum::response::Response {
    (
        StatusCode::NOT_IMPLEMENTED,
        axum::Json(serde_json::json!({
            "error": {"code": "not_implemented", "message": format!("{what} is not implemented")}
        })),
    )
        .into_response()
}

/// Convert an optional query parameter into a bounded usize.
pub fn parse_bounded(value: Option<&str>, default: usize, max: usize) -> usize {
    value
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(default)
        .clamp(1, max)
}

/// Reject paths containing traversal or control characters before any
/// filesystem call. Backend handlers still re-check after resolution.
pub fn validate_logical_path(path: &str) -> Result<(), AppError> {
    if path.contains('\0') || path.contains('\\') {
        return Err(AppError::bad_request("invalid path"));
    }
    for segment in path.split('/') {
        if segment == ".." {
            return Err(AppError::bad_request("path traversal is not allowed"));
        }
        if segment.chars().any(|c| c.is_control()) {
            return Err(AppError::bad_request("invalid path"));
        }
    }
    Ok(())
}
