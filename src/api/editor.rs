//! RAST Code for one account ([`crate::codeserver::EDITOR`]). The window of
//! the `rast-code` package is a page of RAST's own, and the files in it go
//! through File Station's API; its terminals, searches, Git and language
//! servers are answered by the package's server program in a container of the
//! account's, like VS Code's.
//!
//! RAST Code is an app of RAST Pro: the installed Pro server says whether a
//! license opens it ([`crate::apphost::pro`]). It is asked when a window
//! opens and before the program starts. What is open when a license ends stays
//! until its window is closed: unsaved texts and running programs are safe.
//!
//! * `GET /api/rast-code/access` → `{}` when the account may open it now; 403
//!   without a license or a grant, 503 while RAST Pro cannot tell
//! * `POST /api/rast-code/start` → `{state: "running", version, url, pages}`
//!   once it answers on `url`, or `{state: "preparing", message}` while the
//!   server builds the container image (ask again in a few seconds). It runs
//!   while its window is open, and until what runs in its terminals is done.
//! * `POST /api/rast-code/stop` → `{}`; the window starts it again
//! * `/api/rast-code/server/…`: the program itself, one WebSocket at `ws`
//!   (`crate::codeserver::proxy`)
//! * `/api/rast-code/webview/{key}/…` (`pages`): pages its extensions show,
//!   closed off from RAST (`crate::codeserver::webviews`)

use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};

use super::{
    code::to_error,
    mysql::{preparing, start},
};
use crate::{
    apphost::pro,
    auth::AuthUser,
    codeserver::{
        webviews,
        workspaces::{installed_version, not_installed},
        EDITOR,
    },
    error::{AppError, AppResult},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/rast-code/access", get(access))
        .route("/api/rast-code/start", post(start_editor))
        .route("/api/rast-code/stop", post(stop_editor))
}

/// Whether RAST Code is one of `user`'s apps now: the package is installed and
/// its window is among the account's. Asked at start and again for every
/// request to its program.
pub async fn open_to(state: &AppState, user: &AuthUser) -> AppResult<()> {
    let app = installed_version(state, &EDITOR).and_then(|_| state.apps.get(EDITOR.app_id));
    let Some(app) = app else {
        return Err(AppError::conflict(not_installed(&EDITOR)));
    };
    if !crate::apphost::proxy::may_open(state, user, &app).await? {
        return Err(AppError::Forbidden(
            "RAST Code is not among this account's apps; ask an administrator",
        ));
    }
    Ok(())
}

/// The same, and a license opens RAST Code on this server.
async fn licensed(state: &AppState, user: &AuthUser) -> AppResult<()> {
    open_to(state, user).await?;
    pro::require_license(state, &pro::RAST_CODE).await
}

async fn access(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    licensed(&state, &user).await?;
    Ok(Json(json!({})))
}

async fn start_editor(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    licensed(&state, &user).await?;
    match start(&state, &state.editor, &user, "editor.start").await? {
        Ok(version) => Ok(Json(json!({
            "state": "running",
            "version": version,
            "url": EDITOR.url_prefix,
            "pages": webviews::address(&state, &user),
        }))),
        Err(message) => Ok(preparing(message)),
    }
}

async fn stop_editor(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    match state.editor.stop(user.id).await {
        Ok(()) => Ok(Json(json!({}))),
        Err(refused) if refused.code == "off" => Ok(Json(json!({}))),
        Err(refused) => Err(to_error(refused)),
    }
}
