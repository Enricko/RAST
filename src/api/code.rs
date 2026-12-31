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
//! * `GET /api/code/browser-state` → `{account, state, updatedAt}` and
//!   `PUT /api/code/browser-state` `{state}` → `{updatedAt}`: what VS Code
//!   keeps in the browser rather than in the home folder (its layout, trusted
//!   folders, disabled extensions, profiles, recently opened folders,
//!   terminal history), saved by its window for the account, so signing out
//!   and in, another browser or another device finds it again
//!   ([`BrowserState`]; `state` is null until the window saved one)
//!
//! `/api/code` belongs to the `vscode` app: accounts that are not
//! administrators need an administrator's grant, like Terminal.

use std::collections::BTreeMap;

use axum::{
    extract::{DefaultBodyLimit, State},
    routing::get,
    routing::post,
    Json, Router,
};
use serde::{Deserialize, Serialize};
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
        .route(
            "/api/code/browser-state",
            get(browser_state)
                .put(save_browser_state)
                .layer(DefaultBodyLimit::max(MAX_BROWSER_STATE + 64 * 1024)),
        )
}

/// What one account's VS Code may keep in RAST of its browser state, as
/// JSON: its own is some tens of kilobytes.
const MAX_BROWSER_STATE: usize = 4 * 1024 * 1024;
/// VS Code's databases in the browser that hold its state: the account's
/// (`-global`, `-global-shared`) and each folder's or workspace's.
const STATE_DATABASE_PREFIX: &str = "vscode-web-state-db";
/// The folders and workspaces kept, besides the account's own databases.
const MAX_STATE_DATABASES: usize = 64;
/// What VS Code keeps in the page's local storage: its profiles, and which
/// folder uses which.
const LOCAL_KEYS: &[&str] = &["userDataProfiles", "profileAssociations"];

/// VS Code's browser state, as its window reads it from the browser: each
/// database's `ItemTable` (keys and values are text), and its own keys of
/// the page's local storage. Nothing of RAST's own storage fits in it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserState {
    pub version: u32,
    pub databases: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    pub local: BTreeMap<String, String>,
}

impl BrowserState {
    fn validate(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!("unknown browser state version {}", self.version));
        }
        if self.databases.len() > MAX_STATE_DATABASES + 2 {
            return Err("too many VS Code databases".into());
        }
        if let Some(name) = self.databases.keys().find(|name| {
            !name.starts_with(STATE_DATABASE_PREFIX)
                || name.len() > 128
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        }) {
            return Err(format!("{name:?} is not one of VS Code's databases"));
        }
        if let Some(key) = self
            .local
            .keys()
            .find(|key| !LOCAL_KEYS.contains(&key.as_str()))
        {
            return Err(format!("{key:?} is not one of VS Code's own keys"));
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveBrowserState {
    state: BrowserState,
}

async fn browser_state(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT state, updated_at FROM code_browser_state WHERE user_id = ?")
            .bind(user.id)
            .fetch_optional(&state.db)
            .await?;
    let (saved, updated_at) = match row {
        Some((raw, updated_at)) => (
            serde_json::from_str::<Value>(&raw).unwrap_or(Value::Null),
            Value::from(updated_at),
        ),
        None => (Value::Null, Value::Null),
    };
    Ok(Json(json!({
        "account": user.id,
        "state": saved,
        "updatedAt": updated_at,
    })))
}

async fn save_browser_state(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<SaveBrowserState>,
) -> AppResult<Json<Value>> {
    body.state.validate().map_err(AppError::bad_request)?;
    let raw = serde_json::to_string(&body.state)
        .map_err(|e| AppError::internal(format!("cannot store VS Code's state: {e}")))?;
    if raw.len() > MAX_BROWSER_STATE {
        return Err(AppError::bad_request(
            "VS Code's state is larger than RAST keeps".to_string(),
        ));
    }
    // Only ever grows for the account, so a window can tell a save from
    // another browser apart from its own.
    let updated_at: i64 = sqlx::query_scalar(
        "INSERT INTO code_browser_state (user_id, state, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(user_id) DO UPDATE SET state = excluded.state,
             updated_at = MAX(excluded.updated_at, code_browser_state.updated_at + 1)
         RETURNING updated_at",
    )
    .bind(user.id)
    .bind(raw)
    .bind(crate::db::now_ms())
    .fetch_one(&state.db)
    .await?;
    Ok(Json(json!({"updatedAt": updated_at})))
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
        Err(refused) if refused.later() => Ok(Json(json!({
            "state": "preparing",
            "message": refused.message,
        }))),
        Err(refused) => Err(to_error(refused)),
    }
}

async fn stop(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    state.cli.close(&state, state.code.program(), user.id);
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
