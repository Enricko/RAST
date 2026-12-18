//! RAST DB Studio for the account's own databases
//! ([`crate::codeserver::DB_STUDIO`]). The `rast-db` package's window has
//! two parts: the account's own databases, served from a container of the
//! account's (here), and for administrators the server's, served by the
//! package's app server (`/api/db`).
//!
//! * `GET /api/dbstudio/status` → `{installed, version, mine, running,
//!   mysql: {installed, allowed, on}}`: `mine` is whether this version of
//!   the package runs for one account
//! * `POST /api/dbstudio/start` → `{state: "running", version, url}` once it
//!   answers on `url`, or `{state: "preparing", message}` while the server
//!   builds the container image (ask again in a few seconds). It runs while
//!   its window is open.
//! * `POST /api/dbstudio/stop` → `{}`
//! * `/api/dbstudio/mine/…`: the account's RAST DB Studio itself
//!   (`crate::codeserver::proxy`)

use axum::{extract::State, routing::get, routing::post, Json, Router};
use serde_json::{json, Value};

use super::{
    code::to_error,
    mysql::{preparing, running, start},
};
use crate::{
    auth::AuthUser,
    codeserver::{
        program::DB_STUDIO_SINCE,
        workspaces::{installed_version, not_installed, switched_on},
        DB_STUDIO, MYSQL,
    },
    error::{AppError, AppResult},
    packages::version::Version,
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/dbstudio/status", get(status))
        .route("/api/dbstudio/start", post(start_mine))
        .route("/api/dbstudio/stop", post(stop_mine))
}

/// Whether this version of the `rast-db` package runs for one account:
/// [`DB_STUDIO_SINCE`] and later, previews of it included (a preview is
/// installed by hand to try it before its release).
pub fn runs_for_accounts(version: &str) -> bool {
    let core = version.split(['-', '+']).next().unwrap_or(version);
    Version::parse(core) >= Version::parse(DB_STUDIO_SINCE)
}

async fn status(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let version = installed_version(&state, &DB_STUDIO);
    let mine = version.as_deref().is_some_and(runs_for_accounts);
    // The account's MySQL server, which it opens by itself once it runs.
    let mysql = installed_version(&state, &MYSQL).is_some();
    let allowed = mysql
        && crate::access::app_access(&state.db, &user, MYSQL.app_id)
            .await?
            .allowed;
    let on = allowed && switched_on(&state, &MYSQL, user.id).await?;
    Ok(Json(json!({
        "installed": version.is_some(),
        "version": version,
        "mine": mine,
        "running": running(&state.dbstudio, user.id).await,
        "mysql": {"installed": mysql, "allowed": allowed, "on": on},
    })))
}

/// Whether `user` may have a RAST DB Studio of its own now: the installed
/// version runs for accounts and its window is among the account's apps (a
/// version for administrators only is theirs). Asked at start and again for
/// every request to it, so a rollback or a changed window closes it at once.
pub async fn open_to(state: &AppState, user: &AuthUser) -> AppResult<()> {
    let Some(version) = installed_version(state, &DB_STUDIO) else {
        return Err(AppError::conflict(not_installed(&DB_STUDIO)));
    };
    if !runs_for_accounts(&version) {
        return Err(AppError::conflict(
            "this RAST DB Studio opens this server's databases only; update it in App Center",
        ));
    }
    let Some(app) = state.apps.get(DB_STUDIO.app_id) else {
        return Err(AppError::conflict(not_installed(&DB_STUDIO)));
    };
    if !crate::apphost::proxy::may_open(state, user, &app).await? {
        return Err(AppError::Forbidden(
            "RAST DB Studio is not among this account's apps; ask an administrator",
        ));
    }
    Ok(())
}

async fn start_mine(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    open_to(&state, &user).await?;
    match start(&state, &state.dbstudio, &user, "dbstudio.start").await? {
        Ok(version) => Ok(Json(json!({
            "state": "running",
            "version": version,
            "url": DB_STUDIO.url_prefix,
        }))),
        Err(message) => Ok(preparing(message)),
    }
}

async fn stop_mine(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    match state.dbstudio.stop(user.id).await {
        Ok(()) => Ok(Json(json!({}))),
        Err(refused) if refused.code == "off" => Ok(Json(json!({}))),
        Err(refused) => Err(to_error(refused)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accounts_get_it_from_0_4_0() {
        assert!(!runs_for_accounts("0.3.0"));
        assert!(!runs_for_accounts("0.3.9"));
        assert!(runs_for_accounts("0.4.0"));
        assert!(runs_for_accounts("0.4.1"));
        assert!(runs_for_accounts("1.0.0"));
        assert!(runs_for_accounts("0.4.0-preview.1"));
        assert!(!runs_for_accounts("0.3.1-preview.1"));
        assert!(!runs_for_accounts("not a version"));
    }
}
