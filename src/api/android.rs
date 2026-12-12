//! Android phones (`crate::codeserver::PHONE`), for the android-emulator
//! package's window. Administrators only.
//!
//! * `GET /api/android/status` → `{installed, version}`
//! * `POST /api/android/start` → `{state: "running", version, url, home}` once
//!   the account's phone program answers, or `{state: "preparing", message}`
//!   while the server builds the container image (ask again in a few seconds)
//! * `POST /api/android/stop` → `{}`: the phone turns off (its data stays)
//! * `/api/android/phone/…`: the program itself (`crate::codeserver::proxy`)

use axum::{extract::State, routing::get, routing::post, Json, Router};
use serde_json::{json, Value};

use super::code::to_error;
use crate::{
    audit::{self, AuditLog},
    auth::AdminUser,
    codeserver::{
        workspaces::{installed_version, not_installed},
        PHONE,
    },
    error::{AppError, AppResult},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/android/status", get(status))
        .route("/api/android/start", post(start))
        .route("/api/android/stop", post(stop))
}

async fn status(State(state): State<AppState>, _admin: AdminUser) -> AppResult<Json<Value>> {
    let version = installed_version(&state, &PHONE);
    Ok(Json(
        json!({"installed": version.is_some(), "version": version}),
    ))
}

async fn start(State(state): State<AppState>, admin: AdminUser) -> AppResult<Json<Value>> {
    let user = admin.0;
    if installed_version(&state, &PHONE).is_none() {
        return Err(AppError::conflict(not_installed(&PHONE)));
    }
    crate::sandbox::ready_home(&state.db, &state.storage, &user).await?;
    match state.phones.start(&state, &user).await {
        Ok(started) => {
            let version = started.get("version").cloned().unwrap_or(Value::Null);
            if started.get("created").and_then(Value::as_bool) == Some(true) {
                let entry = AuditLog::new("android.start")
                    .actor(&user)
                    .detail(version.as_str().unwrap_or_default());
                audit::record_with_events(&state.db, &state.events, entry.success()).await;
            }
            Ok(Json(json!({
                "state": "running",
                "version": version,
                "url": PHONE.url_prefix,
                "home": format!("/home/{}", user.username.to_ascii_lowercase()),
            })))
        }
        Err(refused) if refused.code == "preparing" => Ok(Json(json!({
            "state": "preparing",
            "message": refused.message,
        }))),
        Err(refused) => Err(to_error(refused)),
    }
}

async fn stop(State(state): State<AppState>, admin: AdminUser) -> AppResult<Json<Value>> {
    match state.phones.stop(admin.0.id).await {
        Ok(()) => Ok(Json(json!({}))),
        Err(refused) if refused.code == "off" => Ok(Json(json!({}))),
        Err(refused) => Err(to_error(refused)),
    }
}
