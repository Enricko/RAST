//! RAST Code for one account ([`crate::codeserver::EDITOR`]). The window of
//! the `rast-code` package is a page of RAST's own, and the files in it go
//! through File Station's API; its terminals, searches, Git and language
//! servers are answered by the package's server program in a container of the
//! account's, like VS Code's.
//!
//! * `POST /api/rast-code/start` → `{state: "running", version, url, pages}`
//!   once it answers on `url`, or `{state: "preparing", message}` while the
//!   server builds the container image (ask again in a few seconds). It runs
//!   while its window is open, and until what runs in its terminals is done.
//! * `POST /api/rast-code/stop` → `{}`; the window starts it again
//! * `/api/rast-code/server/…`: the program itself, one WebSocket at `ws`
//!   (`crate::codeserver::proxy`)
//! * `/api/rast-code/webview/{key}/…` (`pages`): pages its extensions show,
//!   closed off from RAST (`crate::codeserver::webviews`)

use axum::{extract::State, routing::post, Json, Router};
use serde_json::{json, Value};

use super::{
    code::to_error,
    mysql::{preparing, start},
};
use crate::{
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
        .route("/api/rast-code/start", post(start_editor))
        .route("/api/rast-code/stop", post(stop_editor))
}

/// Whether `user` may have RAST Code's server program now: the package is
/// installed and its window is among the account's apps. Asked at start and
/// again for every request to it.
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

async fn start_editor(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    open_to(&state, &user).await?;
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
