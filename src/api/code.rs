//! VS Code workspaces (`crate::codeserver`), for the code-server package's
//! window.
//!
//! * `GET /api/code/status` → `{installed, version, network, canKeepRunning,
//!   keepRunning}`
//! * `POST /api/code/start` → `{state: "running", version, url, home, shares,
//!   workspace, restartForShares}` once the account's code-server answers
//!   (`shares`: the shared folders it shows, `[{name, path, write}]`;
//!   `workspace`: the workspace file that shows them beside the home folder,
//!   when there are any; `restartForShares`: shared folders changed since it
//!   started, and show once it starts again), or `{state: "preparing", message}` while
//!   the server builds the container image (ask again in a few seconds)
//! * `POST /api/code/stop` → `{}`: the account's workspace stops (its files
//!   stay)
//! * `POST /api/code/keep` `{on}` → `{keepRunning}`: administrators keep their
//!   own workspace running without an open window
//!
//! `/api/code` belongs to the `vscode` app: accounts that are not
//! administrators need an administrator's grant, like Terminal.

use axum::{extract::State, routing::get, routing::post, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::{AdminUser, AuthUser, Role},
    codeserver::{
        workspaces::{installed_version, keeps_running, set_keeps_running},
        Refused, CODE, SHARED_MOUNT, URL_PREFIX, WORKSPACE_FILE, WORKSPACE_MOUNT,
    },
    error::{AppError, AppResult},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/code/status", get(status))
        .route("/api/code/start", post(start))
        .route("/api/code/stop", post(stop))
        .route("/api/code/keep", post(keep))
}

async fn status(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let version = installed_version(&state, &CODE);
    Ok(Json(json!({
        "installed": version.is_some(),
        "version": version,
        "network": user.role == Role::Admin,
        "canKeepRunning": user.role == Role::Admin,
        "keepRunning": keeps_running(&state, user.id).await?,
    })))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Keep {
    on: bool,
}

async fn keep(
    State(state): State<AppState>,
    admin: AdminUser,
    Json(body): Json<Keep>,
) -> AppResult<Json<Value>> {
    let user = admin.0;
    set_keeps_running(&state, user.id, body.on).await?;
    let entry = AuditLog::new("code.keep").actor(&user);
    let entry = entry.detail(if body.on { "on" } else { "off" });
    audit::record_with_events(&state.db, &state.events, entry.success()).await;
    let answer = json!({"keepRunning": body.on});
    state
        .events
        .publish_user("code.changed", user.id, answer.clone());
    Ok(Json(answer))
}

async fn start(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    if installed_version(&state, &CODE).is_none() {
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
            let shares: Vec<Value> = started
                .get("shares")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|share| {
                    let name = share.get("name")?.as_str()?;
                    Some(json!({
                        "name": name,
                        "path": format!("{SHARED_MOUNT}/{name}"),
                        "write": share.get("write").and_then(Value::as_bool) == Some(true),
                    }))
                })
                .collect();
            let workspace =
                (!shares.is_empty()).then(|| format!("{WORKSPACE_MOUNT}/{WORKSPACE_FILE}"));
            let url = match &workspace {
                Some(file) => format!("{URL_PREFIX}/?workspace={file}"),
                None => format!("{URL_PREFIX}/?folder=/home/{name}"),
            };
            Ok(Json(json!({
                "state": "running",
                "version": started.get("version").cloned().unwrap_or(Value::Null),
                "url": url,
                "home": format!("/home/{name}"),
                "shares": shares,
                "workspace": workspace,
                "restartForShares": started.get("restartForShares").and_then(Value::as_bool) == Some(true),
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

pub(super) fn to_error(refused: Refused) -> AppError {
    match refused.code.as_str() {
        "invalid" | "busy" | "missing" => AppError::conflict(refused.message),
        _ => AppError::unavailable(refused.message),
    }
}
