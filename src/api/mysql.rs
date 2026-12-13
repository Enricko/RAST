//! MySQL ([`crate::codeserver::MYSQL`]) and phpMyAdmin
//! ([`crate::codeserver::PHPMYADMIN`]), for the windows of the `mysql` and
//! `phpmyadmin` packages. Each account has a MySQL server of its own: its
//! databases are files in its home folder, and it listens on a socket there
//! and on no port, so the account's own programs (Terminal, VS Code,
//! phpMyAdmin) reach it and no one else's do.
//!
//! * `GET /api/mysql/status` → `{installed, version, on, running, socket,
//!   clientFile, dataDir}`
//! * `POST /api/mysql/start` → `{state: "running", version, …}` once the
//!   server answers, or `{state: "preparing", message}` while the server
//!   builds the container image (ask again in a few seconds). It stays
//!   switched on: it starts again by itself after the server restarted.
//! * `POST /api/mysql/stop` → `{}`: switched off (its databases stay)
//! * `GET /api/phpmyadmin/status` → `{installed, version, mysql}`
//! * `POST /api/phpmyadmin/start` → `{state: "running", version, url}`:
//!   switches the account's MySQL on first, then starts phpMyAdmin, which
//!   runs while its window is open
//! * `POST /api/phpmyadmin/stop` → `{}`
//! * `/phpmyadmin/…`: phpMyAdmin itself (`crate::codeserver::proxy`)

use axum::{extract::State, routing::get, routing::post, Json, Router};
use serde_json::{json, Value};

use super::code::to_error;
use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    codeserver::{
        program::{MYSQL_CLIENT_FILE, MYSQL_DIR, MYSQL_SOCKET},
        workspaces::{installed_version, not_installed, switch, switched_on},
        Program, Refused, Workspaces, MYSQL, PHPMYADMIN,
    },
    error::{AppError, AppResult},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/mysql/status", get(mysql_status))
        .route("/api/mysql/start", post(mysql_start))
        .route("/api/mysql/stop", post(mysql_stop))
        .route("/api/phpmyadmin/status", get(phpmyadmin_status))
        .route("/api/phpmyadmin/start", post(phpmyadmin_start))
        .route("/api/phpmyadmin/stop", post(phpmyadmin_stop))
}

/// The account's home folder as its programs see it.
fn home(user: &AuthUser) -> String {
    format!("/home/{}", user.username.to_ascii_lowercase())
}

/// Where the account's MySQL server is, as its programs reach it.
fn connection(user: &AuthUser) -> Value {
    let home = home(user);
    json!({
        "socket": format!("{home}/{MYSQL_SOCKET}"),
        "clientFile": format!("{home}/{MYSQL_CLIENT_FILE}"),
        "dataDir": format!("{home}/{MYSQL_DIR}/data"),
        "user": "root",
    })
}

/// Whether the account's program runs now; `None` without Docker.
async fn running(workspaces: &Workspaces, owner: i64) -> Option<bool> {
    let listed = workspaces.client().list().await.ok()?;
    Some(
        listed
            .iter()
            .any(|workspace| workspace.owner == owner && workspace.running),
    )
}

async fn mysql_status(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let version = installed_version(&state, &MYSQL);
    let on = switched_on(&state, &MYSQL, user.id).await?;
    let mut answer = connection(&user);
    answer["installed"] = json!(version.is_some());
    answer["version"] = json!(version);
    answer["on"] = json!(on);
    answer["running"] = json!(running(&state.mysql, user.id).await);
    Ok(Json(answer))
}

/// Start the account's program and say how it went: `Ok(None)` while the
/// server prepares the container image (with its message).
async fn start(
    state: &AppState,
    workspaces: &Workspaces,
    user: &AuthUser,
    action: &'static str,
) -> AppResult<Result<Value, String>> {
    let program: &Program = workspaces.program();
    if installed_version(state, program).is_none() {
        return Err(AppError::conflict(not_installed(program)));
    }
    crate::sandbox::ready_home(&state.db, &state.storage, user).await?;
    match workspaces.start(state, user).await {
        Ok(started) => {
            let version = started.get("version").cloned().unwrap_or(Value::Null);
            if started.get("created").and_then(Value::as_bool) == Some(true) {
                let entry = AuditLog::new(action)
                    .actor(user)
                    .detail(version.as_str().unwrap_or_default());
                audit::record_with_events(&state.db, &state.events, entry.success()).await;
            }
            Ok(Ok(version))
        }
        Err(Refused { code, message }) if code == "preparing" => Ok(Err(message)),
        Err(refused) => Err(to_error(refused)),
    }
}

fn preparing(message: String) -> Json<Value> {
    Json(json!({"state": "preparing", "message": message}))
}

async fn mysql_start(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    if installed_version(&state, &MYSQL).is_none() {
        return Err(AppError::conflict(not_installed(&MYSQL)));
    }
    // On before it starts: should it take longer than this request, it is
    // started again at the next look.
    switch(&state, &MYSQL, user.id, true).await?;
    match start(&state, &state.mysql, &user, "mysql.start").await? {
        Ok(version) => {
            let mut answer = connection(&user);
            answer["state"] = json!("running");
            answer["version"] = version;
            Ok(Json(answer))
        }
        Err(message) => Ok(preparing(message)),
    }
}

async fn mysql_stop(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    switch(&state, &MYSQL, user.id, false).await?;
    // phpMyAdmin has nothing to show without it.
    for workspaces in [&state.phpmyadmin, &state.mysql] {
        match workspaces.stop(user.id).await {
            Ok(()) => {}
            Err(refused) if refused.code == "off" => {}
            Err(refused) => return Err(to_error(refused)),
        }
    }
    Ok(Json(json!({})))
}

async fn phpmyadmin_status(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Value>> {
    let version = installed_version(&state, &PHPMYADMIN);
    Ok(Json(json!({
        "installed": version.is_some(),
        "version": version,
        "mysql": {
            "installed": installed_version(&state, &MYSQL).is_some(),
            "allowed": crate::access::app_access(&state.db, &user, MYSQL.app_id).await?.allowed,
        },
    })))
}

async fn phpmyadmin_start(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    if installed_version(&state, &PHPMYADMIN).is_none() {
        return Err(AppError::conflict(not_installed(&PHPMYADMIN)));
    }
    // phpMyAdmin shows the account's own MySQL server: it needs that app
    // too, and switches it on.
    if installed_version(&state, &MYSQL).is_none() {
        return Err(AppError::conflict(
            "phpMyAdmin needs MySQL; install MySQL from App Center",
        ));
    }
    if !crate::access::app_access(&state.db, &user, MYSQL.app_id)
        .await?
        .allowed
    {
        return Err(AppError::Forbidden(
            "phpMyAdmin needs MySQL, which this account may not use; ask an administrator",
        ));
    }
    switch(&state, &MYSQL, user.id, true).await?;
    if let Err(message) = start(&state, &state.mysql, &user, "mysql.start").await? {
        return Ok(preparing(message));
    }
    match start(&state, &state.phpmyadmin, &user, "phpmyadmin.start").await? {
        Ok(version) => Ok(Json(json!({
            "state": "running",
            "version": version,
            "url": format!("{}/", PHPMYADMIN.url_prefix),
        }))),
        Err(message) => Ok(preparing(message)),
    }
}

async fn phpmyadmin_stop(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    match state.phpmyadmin.stop(user.id).await {
        Ok(()) => Ok(Json(json!({}))),
        Err(refused) if refused.code == "off" => Ok(Json(json!({}))),
        Err(refused) => Err(to_error(refused)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_connection_is_in_the_accounts_home_folder() {
        let user = AuthUser {
            id: 7,
            username: "Alice".into(),
            display_name: "Alice".into(),
            role: crate::auth::Role::User,
            session_id: String::new(),
            quota_bytes: 0,
            must_change_password: false,
        };
        let shown = connection(&user);
        assert_eq!(
            shown["socket"],
            "/home/alice/.local/share/rast-mysql/mysqld.sock"
        );
        assert_eq!(
            shown["clientFile"],
            "/home/alice/.local/share/rast-mysql/client.cnf"
        );
        assert_eq!(shown["dataDir"], "/home/alice/.local/share/rast-mysql/data");
    }
}
