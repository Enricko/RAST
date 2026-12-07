//! The server's hardware (see [`crate::hardware`]): administrators only.

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::{AdminUser, ClientIp},
    error::AppError,
    hardware::{
        grants::{self, valid_device_key},
        install::{self, Refusal},
        lease_service::AdminDevice,
        leases::{EndReason, Lease},
        Rescan,
    },
    state::AppState,
};

/// The bodies of the two PUT routes are one small field.
const MAX_BODY: usize = 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/hardware", get(get_hardware))
        .route("/api/hardware/rescan", post(rescan))
        .route(
            "/api/hardware/install",
            post(install).layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        .route("/api/hardware/leases", get(list_leases))
        .route("/api/hardware/leases/{lease_id}", delete(end_lease))
        .route(
            "/api/hardware/devices/{key}/slots",
            put(set_slots).layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        .route("/api/hardware/grants", get(list_grants))
        .route(
            "/api/hardware/grants/{app_id}/{key}",
            put(set_grant).layer(DefaultBodyLimit::max(MAX_BODY)),
        )
}

/// GET /api/hardware: the inventory and the codecs the devices confirmed.
/// Always answers at once; a running scan shows as `scanning: true`.
async fn get_hardware(State(state): State<AppState>, _admin: AdminUser) -> Json<Value> {
    Json(state.hardware.report().await)
}

/// POST /api/hardware/rescan: starts a scan that ignores the stored probe
/// (unless one runs) and answers the report with `scanning: true`. Devices
/// with leases are left out and keep their earlier results; a helper that
/// cannot do that answers 409 `in_use`. The protected router's middleware
/// checks the CSRF token.
async fn rescan(State(state): State<AppState>, admin: AdminUser, ip: ClientIp) -> Response {
    let outcome = match state.hardware.rescan().await {
        Ok(outcome) => outcome,
        Err(in_use) => return fail(StatusCode::CONFLICT, "in_use", &in_use.message),
    };
    let detail = match outcome {
        Rescan::Joined => "joined a running scan".to_string(),
        Rescan::AfterInstall => "an install is running; its own scan follows".to_string(),
        Rescan::Started { skipped } if skipped.is_empty() => "started a scan".to_string(),
        Rescan::Started { skipped } => {
            format!(
                "started a scan, skipping devices in use: {}",
                skipped.join(", ")
            )
        }
    };
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("hardware.rescan")
            .actor(&admin.0)
            .ip(ip.as_string())
            .object("hardware", "server")
            .detail(&detail)
            .success(),
    )
    .await;
    Json(state.hardware.report().await).into_response()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallBody {
    package: String,
}

/// POST /api/hardware/install `{package}`: installs a package the current
/// probe suggests (a video row's `install`), as a job → `{jobId}`. 409
/// `in_progress` while an install or a scan runs, 404 `not_suggested` for
/// any other name, 409 `repository_off` (with the `repository`) while the
/// package's repository is off, 409 `helper_restart` when NVIDIA's download
/// needs a newer root helper than the one that runs. The package may be an
/// NVIDIA installer name (`NVIDIA-Linux-x86_64-595.112.07`): the job then
/// downloads it from NVIDIA; a distribution package that has no match at the
/// loaded driver's version continues with NVIDIA's download by itself, and
/// the job and its audit line say which source was used. The CSRF token is
/// checked by the protected router.
async fn install(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    body: Bytes,
) -> Response {
    let Some(body) = parse_object::<InstallBody>(&body) else {
        return AppError::bad_request("package is the name of a suggested package").into_response();
    };
    match install::start(&state, &admin.0, ip.as_string(), &body.package).await {
        Ok(job_id) => Json(json!({ "jobId": job_id })).into_response(),
        Err(Refusal::InProgress) => fail(
            StatusCode::CONFLICT,
            "in_progress",
            "An install or a scan is running; try again when it is done.",
        ),
        Err(Refusal::NotSuggested) => fail(
            StatusCode::NOT_FOUND,
            "not_suggested",
            "The last scan does not suggest this package.",
        ),
        Err(Refusal::RepositoryOff(repository)) => {
            let name = repository["name"].as_str().unwrap_or("its repository");
            (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": {
                        "code": "repository_off",
                        "message": format!("{name} is off; turn it on, then Rescan."),
                    },
                    "repository": repository,
                })),
            )
                .into_response()
        }
        Err(Refusal::HelperRestart) => fail(
            StatusCode::CONFLICT,
            "helper_restart",
            "NVIDIA's download needs the root helper restarted: sudo systemctl restart rast-terminal.service, then Install again.",
        ),
        Err(Refusal::Failed(error)) => error.into_response(),
    }
}

/// An error answer in RAST's shape with a code of this API's own.
fn fail(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
        .into_response()
}

fn device_json(device: &AdminDevice) -> Value {
    let view = &device.view;
    let mut apis: Vec<&str> = view.encode.iter().map(|e| e.api.as_str()).collect();
    apis.dedup();
    let mut codecs: Vec<Value> = Vec::new();
    for encoder in &view.encode {
        let codec = json!(encoder.codec);
        if !codecs.contains(&codec) {
            codecs.push(codec);
        }
    }
    json!({
        "key": view.key,
        "id": view.id,
        "kind": view.kind.as_str(),
        "vendor": view.vendor,
        "label": device.label,
        "apis": apis,
        "codecs": codecs,
        "available": view.available,
        "message": device.message,
        "state": match view.kind {
            crate::hardware::broker::DeviceKind::Gpu => Some(
                view.state
                    .unwrap_or(crate::monitor::gpu::State::Waiting)
                    .as_str(),
            ),
            _ => None,
        },
        "encoderPercent": view.encoder_percent,
        "slots": view.slots,
        "slotsDefault": device.default_slots,
        "used": view.used,
        "apps": device.apps,
    })
}

async fn lease_json(state: &AppState, lease: &Lease) -> Value {
    let app_name = state
        .apps
        .get(&lease.app_id)
        .map(|app| app.name.clone())
        .unwrap_or_else(|| lease.app_id.clone());
    let row: Option<(String, String)> =
        sqlx::query_as("SELECT username, display_name FROM users WHERE id = ?")
            .bind(lease.user_id)
            .fetch_optional(&state.db)
            .await
            .ok()
            .flatten();
    let (username, display) = row.unwrap_or_default();
    let display = if display.is_empty() {
        username.clone()
    } else {
        display
    };
    json!({
        "leaseId": lease.id,
        "app": { "id": lease.app_id, "name": app_name },
        "user": { "id": lease.user_id, "username": username, "displayName": display },
        "kind": lease.kind.as_str(),
        "codec": lease.codec,
        "width": lease.width,
        "height": lease.height,
        "fps": lease.fps,
        "api": lease.api.as_str(),
        "element": lease.element,
        "device": lease.device_key,
        "slots": lease.slots,
        "startedAt": lease.started_at,
    })
}

/// GET /api/hardware/leases: the devices with their slots and use, and
/// every lease.
async fn list_leases(State(state): State<AppState>, _admin: AdminUser) -> Json<Value> {
    // Read the revision first: a change after it shows in the next read.
    let revision = state.hardware.leases().revision();
    let devices = state.hardware.admin_devices().await;
    let mut leases = Vec::new();
    for lease in state.hardware.leases().all() {
        leases.push(lease_json(&state, &lease).await);
    }
    Json(json!({
        "revision": revision,
        "devices": devices.iter().map(device_json).collect::<Vec<_>>(),
        "leases": leases,
    }))
}

/// DELETE /api/hardware/leases/{leaseId}: the app reads `ended-by-admin`.
async fn end_lease(
    State(state): State<AppState>,
    admin: AdminUser,
    Path(lease_id): Path<String>,
) -> Response {
    let Some(lease) = state
        .hardware
        .leases()
        .end_lease(&lease_id, EndReason::EndedByAdmin)
    else {
        return fail(
            StatusCode::NOT_FOUND,
            "unknown_lease",
            "No lease has this id.",
        );
    };
    state
        .hardware
        .ended(
            std::slice::from_ref(&lease),
            EndReason::EndedByAdmin.as_str(),
            Some(&admin.0),
        )
        .await;
    state.hardware.publish_leases();
    Json(json!({ "ended": true })).into_response()
}

/// A JSON object of `T` (serde would also read a struct from a list).
fn parse_object<T: serde::de::DeserializeOwned>(body: &[u8]) -> Option<T> {
    let value: Value = serde_json::from_slice(body).ok()?;
    if !value.is_object() {
        return None;
    }
    serde_json::from_value(value).ok()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlotsBody {
    /// Absent is refused: `null` means the default.
    #[serde(deserialize_with = "present")]
    slots: Option<u32>,
}

/// A field that must appear, as a number or `null`.
fn present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u32>, D::Error> {
    Option::<u32>::deserialize(d)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrantBody {
    allowed: bool,
}

/// PUT /api/hardware/devices/{key}/slots: 0 to 32, or `null` for the
/// default. Running leases stay; new ones wait for room.
async fn set_slots(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path(key): Path<String>,
    body: Bytes,
) -> Response {
    let Some(body) = parse_object::<SlotsBody>(&body) else {
        return AppError::bad_request("slots is a number from 0 to 32, or null").into_response();
    };
    if body.slots.is_some_and(|n| n > grants::MAX_SLOTS) {
        return AppError::bad_request("slots is a number from 0 to 32, or null").into_response();
    }
    let devices = state.hardware.admin_devices().await;
    let Some(before) = devices.iter().find(|d| d.view.key == key) else {
        return fail(
            StatusCode::NOT_FOUND,
            "unknown_device",
            "No device has this key.",
        );
    };
    let (label, old) = (before.label.clone(), before.view.slots);
    if let Err(e) = grants::set_slots(&state.db, &key, body.slots).await {
        return e.into_response();
    }
    let devices = state.hardware.admin_devices().await;
    let Some(after) = devices.iter().find(|d| d.view.key == key) else {
        return fail(
            StatusCode::NOT_FOUND,
            "unknown_device",
            "No device has this key.",
        );
    };
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("hardware.slots")
            .actor(&admin.0)
            .ip(ip.as_string())
            .object("hardware", key.clone())
            .detail(format!("{label}: {old} → {}", after.view.slots))
            .success(),
    )
    .await;
    state.hardware.publish_leases();
    Json(device_json(after)).into_response()
}

/// GET /api/hardware/grants: the devices, and the installed app packages
/// with a server and what each may use.
async fn list_grants(State(state): State<AppState>, _admin: AdminUser) -> Response {
    let devices = state.hardware.admin_devices().await;
    let rows = match grants::list(&state.db).await {
        Ok(rows) => rows,
        Err(e) => return e.into_response(),
    };
    let mut present: Vec<Value> = devices
        .iter()
        .map(|d| {
            json!({
                "key": d.view.key,
                "id": d.view.id,
                "kind": d.view.kind.as_str(),
                "label": d.label,
                "present": true,
            })
        })
        .collect();
    let mut apps = Vec::new();
    let mut installed: Vec<_> = state
        .apps
        .list()
        .into_iter()
        .filter(|app| app.spec.server.is_some())
        .collect();
    installed.sort_by(|a, b| a.app_id.cmp(&b.app_id));
    for app in installed {
        let mine: Vec<&grants::Grant> = rows
            .iter()
            .filter(|g| g.app_id == app.app_id && g.package_id == app.package_id)
            .collect();
        // A grant for a device that left stays listed.
        for grant in &mine {
            if !devices.iter().any(|d| d.view.key == grant.device)
                && !present.iter().any(|p| p["key"] == grant.device.as_str())
            {
                let kind = if grant.device == grants::CPU_KEY {
                    "cpu"
                } else if grant.device.starts_with("video") {
                    "v4l2"
                } else {
                    "gpu"
                };
                present.push(json!({
                    "key": grant.device,
                    "id": grant.device,
                    "kind": kind,
                    "label": grant.device,
                    "present": false,
                }));
            }
        }
        apps.push(json!({
            "appId": app.app_id,
            "packageId": app.package_id,
            "name": app.name,
            "running": app.status().state == "running",
            "devices": mine.iter().map(|g| g.device.clone()).collect::<Vec<_>>(),
            "leases": state.hardware.leases().count_for_app(&app.app_id),
        }));
    }
    Json(json!({ "devices": present, "apps": apps })).into_response()
}

/// PUT /api/hardware/grants/{appId}/{key}: allows the app to use a device,
/// or takes the grant back and ends the app's leases there in the same
/// request (reason `revoked`).
async fn set_grant(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Path((app_id, key)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let Some(body) = parse_object::<GrantBody>(&body) else {
        return AppError::bad_request("allowed is true or false").into_response();
    };
    let Some(app) = state
        .apps
        .get(&app_id)
        .filter(|app| app.spec.server.is_some())
    else {
        return fail(
            StatusCode::NOT_FOUND,
            "unknown_app",
            "No installed app package with a server has this id.",
        );
    };
    let audit_log = |action: &str, detail: String| {
        AuditLog::new(action)
            .actor(&admin.0)
            .ip(ip.as_string())
            .object("app", app.app_id.clone())
            .detail(detail)
            .success()
    };
    if body.allowed {
        if !valid_device_key(&key) {
            return fail(
                StatusCode::NOT_FOUND,
                "unknown_device",
                "No device has this key.",
            );
        }
        let devices = state.hardware.admin_devices().await;
        let Some(device) = devices.iter().find(|d| d.view.key == key) else {
            return fail(
                StatusCode::NOT_FOUND,
                "unknown_device",
                "No device has this key.",
            );
        };
        let had = grants::devices_for(&state.db, &app.app_id, &app.package_id)
            .await
            .map(|keys| keys.contains(&key))
            .unwrap_or(false);
        if let Err(e) = grants::allow(
            &state.db,
            &app.app_id,
            &app.package_id,
            &key,
            Some(admin.0.id),
        )
        .await
        {
            return e.into_response();
        }
        if !had {
            let detail = if device.view.kind == crate::hardware::broker::DeviceKind::Cpu {
                device
                    .label
                    .split(" · ")
                    .next()
                    .unwrap_or("CPU")
                    .to_string()
            } else {
                format!("{} ({key})", device.label)
            };
            audit::record_with_events(
                &state.db,
                &state.events,
                audit_log("hardware.grant", detail),
            )
            .await;
        }
        state.hardware.publish_grants(&app.app_id);
        return Json(json!({
            "appId": app.app_id, "key": key, "allowed": true, "endedLeases": 0,
        }))
        .into_response();
    }
    let removed = match grants::take_back(&state.db, &app.app_id, &key).await {
        Ok(removed) => removed,
        Err(e) => return e.into_response(),
    };
    let ended = state
        .hardware
        .leases()
        .end_app_device(&app.app_id, &key, EndReason::Revoked);
    if removed || !ended.is_empty() {
        let mut detail = state.hardware.device_label(&key).await;
        if !ended.is_empty() {
            detail.push_str(&format!(
                "; {} lease{} ended",
                ended.len(),
                if ended.len() == 1 { "" } else { "s" }
            ));
        }
        audit::record_with_events(
            &state.db,
            &state.events,
            audit_log("hardware.revoke", detail),
        )
        .await;
        state
            .hardware
            .ended(&ended, EndReason::Revoked.as_str(), Some(&admin.0))
            .await;
        state.hardware.publish_grants(&app.app_id);
    }
    Json(json!({
        "appId": app.app_id, "key": key, "allowed": false, "endedLeases": ended.len(),
    }))
    .into_response()
}
