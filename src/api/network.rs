//! Control Panel → Network (see [`crate::network`]): administrators only.

use axum::{routing::get, Json, Router};

use crate::{auth::AdminUser, network, state::AppState};

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/network", get(get_network))
}

/// GET /api/network — the server's name, gateways, DNS, proxy, interfaces and
/// routes as the system has them (read-only).
async fn get_network(_admin: AdminUser) -> Json<network::NetworkView> {
    Json(network::view().await)
}
