//! Control Panel → Update (see [`crate::update_center`]): administrators
//! only.

use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde_json::Value;

use crate::{
    auth::{AdminUser, ClientIp},
    error::AppResult,
    state::AppState,
    update_center,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/system/update", get(get_update))
        .route("/api/system/update/check", post(check_update))
        .route("/api/system/update/install", post(install_update))
        .route("/api/system/update/helper-restart", post(restart_helper))
}

/// GET /api/system/update — this version, the latest release, a running
/// install and how the last one ended.
async fn get_update(State(state): State<AppState>, _admin: AdminUser) -> Json<Value> {
    Json(update_center::view(&state).await)
}

/// POST /api/system/update/check — look on GitHub now.
async fn check_update(State(state): State<AppState>, _admin: AdminUser) -> Json<Value> {
    Json(update_center::check_now(&state).await)
}

/// POST /api/system/update/install — install the latest release through the
/// root terminal helper; RAST restarts on the way.
async fn install_update(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
) -> AppResult<Json<Value>> {
    Ok(Json(
        update_center::install(&state, &admin.0, &ip.as_string()).await?,
    ))
}

/// POST /api/system/update/helper-restart — restart the root terminal
/// helper on the installed RAST (its open root shells close).
async fn restart_helper(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
) -> AppResult<Json<Value>> {
    Ok(Json(
        update_center::restart_helper(&state, &admin.0, &ip.as_string()).await?,
    ))
}
