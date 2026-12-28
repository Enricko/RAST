//! Control Panel → Overload protection (administrators): what is held now,
//! what happened lately, and which programs are never limited.

use axum::{
    extract::{Path, State},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::Value;

use crate::{
    auth::{AdminUser, ClientIp},
    error::AppResult,
    overload::{
        names::Program,
        service::{self, Action},
    },
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/overload", get(view).put(update))
        .route("/api/overload/programs", get(programs))
        .route("/api/overload/holds/{id}", post(act))
}

/// GET /api/overload
async fn view(State(state): State<AppState>, _admin: AdminUser) -> AppResult<Json<Value>> {
    Ok(Json(service::view(&state).await))
}

/// GET /api/overload/programs — what runs here, to choose from.
async fn programs(State(state): State<AppState>, _admin: AdminUser) -> AppResult<Json<Value>> {
    Ok(Json(service::programs(&state).await))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    enabled: bool,
    never: Vec<Program>,
    /// Programs that were let go on, and still are. Left out: all of them.
    #[serde(default)]
    free: Option<Vec<Program>>,
}

/// PUT /api/overload — the switch and the programs that are never limited.
async fn update(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<Update>,
) -> AppResult<Json<Value>> {
    let ip = ip.as_string();
    service::update(&state, &admin.0, &ip, body.enabled, body.never, body.free).await?;
    Ok(Json(service::view(&state).await))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Act {
    action: Action,
}

/// POST /api/overload/holds/{id} — end the program, let it go on, never
/// limit it, or restart its service.
async fn act(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(id): Path<u64>,
    Json(body): Json<Act>,
) -> AppResult<Json<Value>> {
    service::act(&state, &admin.0, &ip.as_string(), id, body.action).await?;
    Ok(Json(service::view(&state).await))
}
