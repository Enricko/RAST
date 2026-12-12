//! VS Code workspaces (`crate::codeserver`), for the code-server package's
//! window.
//!
//! * `GET /api/code/status` → `{installed, version, network}`
//! * `POST /api/code/start` → `{state: "running", version, url}` once the
//!   account's code-server answers, or `{state: "preparing", message}` while
//!   the server builds the container image (ask again in a few seconds)
//! * `POST /api/code/stop` → `{}`: the account's workspace stops (its files
//!   stay)
//!
//! `/api/code` belongs to the `vscode` app: accounts that are not
//! administrators need an administrator's grant, like Terminal.

use axum::{extract::State, routing::get, routing::post, Json, Router};
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::{AuthUser, Role},
    codeserver::{workspaces::installed_version, Refused, URL_PREFIX},
    error::{AppError, AppResult},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/code/status", get(status))
        .route("/api/code/start", post(start))
        .route("/api/code/stop", post(stop))
}

async fn status(State(state): State<AppState>, user: AuthUser) -> Json<Value> {
    let version = installed_version(&state);
    Json(json!({
        "installed": version.is_some(),
        "version": version,
        "network": user.role == Role::Admin,
    }))
}

async fn start(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    if installed_version(&state).is_none() {
        return Err(AppError::conflict(
            "VS Code (code-server) is not installed; install it from App Center",
        ));
    }
    crate::sandbox::ready_home(&state.db, &state.storage, &user).await?;
    match state.code.start(&state, &user).await {
        Ok(started) => {
            if started.get("created").and_then(Value::as_bool) == Some(true) {
                let entry = AuditLog::new("code.start").actor(&user).detail(
                    started
                        .get("version")
                        .and_then(Value::as_str)
                        .unwrap_or_default(),
                );
                audit::record_with_events(&state.db, &state.events, entry.success()).await;
            }
            let name = user.username.to_ascii_lowercase();
            Ok(Json(json!({
                "state": "running",
                "version": started.get("version").cloned().unwrap_or(Value::Null),
                "url": format!("{URL_PREFIX}/?folder=/home/{name}"),
                "home": format!("/home/{name}"),
            })))
        }
        Err(refused) if refused.code == "preparing" => Ok(Json(json!({
            "state": "preparing",
            "message": refused.message,
        }))),
        Err(refused) => Err(to_error(refused)),
    }
}

async fn stop(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    match state.code.stop(user.id).await {
        Ok(()) => Ok(Json(json!({}))),
        Err(refused) if refused.code == "off" => Ok(Json(json!({}))),
        Err(refused) => Err(to_error(refused)),
    }
}

fn to_error(refused: Refused) -> AppError {
    match refused.code.as_str() {
        "invalid" | "busy" | "missing" => AppError::conflict(refused.message),
        _ => AppError::unavailable(refused.message),
    }
}
