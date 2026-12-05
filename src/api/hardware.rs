//! The server's hardware (see [`crate::hardware`]): administrators only.

use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde_json::Value;

use crate::{
    audit::{self, AuditLog},
    auth::{AdminUser, ClientIp},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/hardware", get(get_hardware))
        .route("/api/hardware/rescan", post(rescan))
}

/// GET /api/hardware: the inventory and the codecs the devices confirmed.
/// Always answers at once; a running scan shows as `scanning: true`.
async fn get_hardware(State(state): State<AppState>, _admin: AdminUser) -> Json<Value> {
    Json(state.hardware.report().await)
}

/// POST /api/hardware/rescan: starts a scan that ignores the stored probe
/// (unless one runs) and answers the report with `scanning: true`. The
/// protected router's middleware checks the CSRF token.
async fn rescan(State(state): State<AppState>, admin: AdminUser, ip: ClientIp) -> Json<Value> {
    let started = state.hardware.rescan();
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("hardware.rescan")
            .actor(&admin.0)
            .ip(ip.as_string())
            .object("hardware", "server")
            .detail(if started {
                "started a scan"
            } else {
                "joined a running scan"
            })
            .success(),
    )
    .await;
    Json(state.hardware.report().await)
}
