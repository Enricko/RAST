//! Host API 12's hardware routes (`docs/BROWSER-DESIGN.md` §17.3): what an
//! app may use, and video-encode leases.
//!
//! | Method | Path | Answer |
//! | --- | --- | --- |
//! | GET | `/v1/hardware` | `{granted, kinds, limits, probe, devices}`: the devices an administrator allowed this app to use, with vendor-level labels (no PCI address, node path or driver version), what each encodes and its free slots |
//! | POST | `/v1/hardware/leases` | `{kind: "video-encode", userId, codec, width, height, fps, software?}` → `{leaseId, kind, userId, api, codec, element, device, width, height, fps, slots, startedAt}`; 400 `bad_request` and `unsupported_kind`, 403 `not_granted` and `no_access`, 404 `unknown_user`, 409 `no_encoder`, `full` and `too_many_leases`, 503 `hardware_pending` and `unavailable` (the app's server has no running process yet) |
//! | GET | `/v1/hardware/leases?since&waitSecs` | `{revision, leases, ended}`: this app's leases and those RAST ended in the last ten minutes; with `since` at the current revision the answer waits up to `waitSecs` (0-60) for a change |
//! | DELETE | `/v1/hardware/leases/{leaseId}` | `{ended: true}`, `{ended: false, reason}` for a lease RAST ended already, or 404 `unknown_lease` |
//!
//! These routes answer every app; the grant is checked per device, at each
//! request. A lease reserves room on a device and names the API and
//! GStreamer element to use; it opens no device and gives no node path.

use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{host_api, App};
use crate::{
    error::AppError,
    hardware::{
        broker::{DeviceKind, DeviceView, Refusal, Request, MAX_FPS, MAX_SIDE},
        lease_service::LeaseError,
        leases::{Holder, Lease, Release, Snapshot, MAX_PER_ACCOUNT, MAX_PER_APP, MAX_WAIT},
        video::Codec,
    },
    monitor::gpu::State as GpuState,
    state::AppState,
};

/// What a client waits before asking again while RAST has no probe result.
const RETRY_AFTER_SECS: u64 = 30;
/// A lease request is a few hundred bytes.
const MAX_BODY: usize = 4 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/hardware", get(capabilities))
        .route(
            "/v1/hardware/leases",
            get(list_leases)
                .post(start_lease)
                .layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        .route("/v1/hardware/leases/{lease_id}", delete(end_lease))
}

/// An error answer in RAST's shape with a code of this API's own.
fn fail(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
        .into_response()
}

fn device_kind(kind: DeviceKind) -> &'static str {
    kind.as_str()
}

fn device_json(view: &DeviceView) -> Value {
    json!({
        "id": view.id,
        "kind": device_kind(view.kind),
        "vendor": view.vendor,
        "label": view.label,
        "state": match view.kind {
            DeviceKind::Gpu => Some(view.state.unwrap_or(GpuState::Waiting).as_str()),
            _ => None,
        },
        "encode": view.encode.iter().map(|e| json!({
            "api": e.api.as_str(),
            "codec": e.codec,
            "element": e.element,
        })).collect::<Vec<_>>(),
        "slots": view.slots,
        "free": view.slots.saturating_sub(view.used),
    })
}

async fn capabilities(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
) -> Response {
    let views = match state
        .hardware
        .granted_devices(&app.app_id, &app.package_id)
        .await
    {
        Ok(views) => views,
        Err(e) => return e.into_response(),
    };
    let (probe_state, scanned_at) = state.hardware.probe_summary();
    let granted = !views.is_empty();
    Json(json!({
        "granted": granted,
        "kinds": if granted { vec!["video-encode"] } else { Vec::new() },
        "limits": {
            "maxWidth": MAX_SIDE,
            "maxHeight": MAX_SIDE,
            "maxFps": MAX_FPS,
            "leasesPerAccount": MAX_PER_ACCOUNT,
            "leasesPerApp": MAX_PER_APP,
        },
        "probe": { "state": probe_state, "scannedAt": scanned_at },
        "devices": views.iter().map(device_json).collect::<Vec<_>>(),
    }))
    .into_response()
}

/// The lease as the app reads it: the device at vendor level, no key, no
/// address, no node.
fn lease_json(lease: &Lease, views: &[DeviceView]) -> Value {
    let device = views.iter().find(|v| v.key == lease.device_key);
    let kind = match (device, lease.device_id.as_str()) {
        (Some(v), _) => device_kind(v.kind),
        (None, id) if id.starts_with("gpu") => "gpu",
        (None, id) if id.starts_with("video") => "v4l2",
        (None, _) => "cpu",
    };
    json!({
        "leaseId": lease.id,
        "kind": lease.kind.as_str(),
        "userId": lease.user_id,
        "api": lease.api.as_str(),
        "codec": lease.codec,
        "element": lease.element,
        "device": {
            "id": lease.device_id,
            "kind": kind,
            "vendor": device.and_then(|v| v.vendor.clone()),
            "label": device.map(|v| v.label.clone()).unwrap_or_else(|| "Video encoder".into()),
        },
        "width": lease.width,
        "height": lease.height,
        "fps": lease.fps,
        "slots": lease.slots,
        "startedAt": lease.started_at,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LeaseBody {
    // Read before this struct (`unsupported_kind`); kept so the field is
    // known.
    #[allow(dead_code)]
    kind: String,
    user_id: i64,
    codec: String,
    width: u32,
    height: u32,
    fps: u32,
    #[serde(default = "yes")]
    software: bool,
}

fn yes() -> bool {
    true
}

fn parse_codec(text: &str) -> Option<Codec> {
    match text {
        "h264" => Some(Codec::H264),
        "hevc" => Some(Codec::Hevc),
        "av1" => Some(Codec::Av1),
        _ => None,
    }
}

async fn start_lease(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    body: Bytes,
) -> Response {
    // `kind` first: `render` and anything else is its own answer, whatever
    // else the body holds.
    let value: Value = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "the body is not JSON",
            )
        }
    };
    if let Some(kind) = value.get("kind").and_then(Value::as_str) {
        if kind != "video-encode" {
            return fail(
                StatusCode::BAD_REQUEST,
                "unsupported_kind",
                if kind == "render" {
                    "render leases are reserved; leases are for video-encode"
                } else {
                    "leases are for video-encode"
                },
            );
        }
    }
    let body: LeaseBody = match serde_json::from_value(value) {
        Ok(body) => body,
        Err(e) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                &format!("the lease request is not valid: {e}"),
            )
        }
    };
    let Some(codec) = parse_codec(&body.codec) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_request",
            "codec is h264, hevc or av1",
        );
    };
    let request = Request {
        codec,
        width: body.width,
        height: body.height,
        fps: body.fps,
        software: body.software,
    };
    if let Err(Refusal::BadRequest(message)) = crate::hardware::broker::check_request(&request) {
        return fail(StatusCode::BAD_REQUEST, "bad_request", message);
    }

    // The account must exist, be active and be allowed to open this app.
    let user = match host_api::acting_user(&state, body.user_id).await {
        Ok(user) => user,
        Err(AppError::NotFound(_)) => {
            return fail(StatusCode::NOT_FOUND, "unknown_user", "no such account")
        }
        Err(AppError::Forbidden(_)) => {
            return refused(
                &state,
                &app,
                body.user_id,
                "no_access",
                StatusCode::FORBIDDEN,
                "the account is turned off",
            )
            .await
        }
        Err(e) => return e.into_response(),
    };
    // The same rule as every other route that acts for an account: the app's
    // window may be admin-only, and the account needs the app.
    match super::proxy::may_open(&state, &user, &app).await {
        Ok(true) => {}
        Ok(false) | Err(AppError::BadRequest(_)) => {
            return refused(
                &state,
                &app,
                user.id,
                "no_access",
                StatusCode::FORBIDDEN,
                "the account may not open this app",
            )
            .await
        }
        Err(e) => return e.into_response(),
    }

    // Every lease belongs to one running server process.
    let status = app.status();
    let server_pid = match (status.state.as_str(), status.pid) {
        ("running", Some(pid)) if pid > 0 => pid,
        _ => {
            return fail(
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "the app's server is starting",
            )
        }
    };

    let holder = Holder {
        app_id: app.app_id.clone(),
        package_id: app.package_id.clone(),
        server_pid,
        user_id: user.id,
    };
    match state.hardware.lease(&holder, &request).await {
        Ok(lease) => {
            let views = state
                .hardware
                .granted_devices(&app.app_id, &app.package_id)
                .await
                .unwrap_or_default();
            Json(lease_json(&lease, &views)).into_response()
        }
        Err(LeaseError::Pending) => {
            let mut response = (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": {
                    "code": "hardware_pending",
                    "message": "RAST is still testing this server's video hardware",
                    "retryAfterSecs": RETRY_AFTER_SECS,
                }})),
            )
                .into_response();
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(RETRY_AFTER_SECS));
            response
        }
        Err(LeaseError::TooMany) => {
            refused(
                &state,
                &app,
                user.id,
                "too_many_leases",
                StatusCode::CONFLICT,
                "the app holds 32 leases, or 2 for this account",
            )
            .await
        }
        Err(LeaseError::Refused(refusal)) => match refusal {
            Refusal::BadRequest(message) => fail(StatusCode::BAD_REQUEST, "bad_request", message),
            Refusal::NotGranted => {
                refused(
                    &state,
                    &app,
                    user.id,
                    "not_granted",
                    StatusCode::FORBIDDEN,
                    "an administrator allows apps to use encoders in Control Panel → Hardware",
                )
                .await
            }
            Refusal::NoEncoder => {
                refused(
                    &state,
                    &app,
                    user.id,
                    "no_encoder",
                    StatusCode::CONFLICT,
                    "none of the devices this app may use confirmed that codec",
                )
                .await
            }
            Refusal::Full => {
                refused(
                    &state,
                    &app,
                    user.id,
                    "full",
                    StatusCode::CONFLICT,
                    "every device that can encode this is full",
                )
                .await
            }
        },
        Err(LeaseError::Internal(e)) => e.into_response(),
    }
}

/// A refusal: the answer, and its entry in the activity log (at most one per
/// app, account and code a minute).
async fn refused(
    state: &AppState,
    app: &App,
    user_id: i64,
    code: &'static str,
    status: StatusCode,
    message: &str,
) -> Response {
    state
        .hardware
        .audit_refusal(&app.app_id, user_id, code)
        .await;
    fail(status, code, message)
}

fn snapshot_json(snapshot: &Snapshot, views: &[DeviceView]) -> Value {
    json!({
        "revision": snapshot.revision,
        "leases": snapshot.leases.iter().map(|l| lease_json(l, views)).collect::<Vec<_>>(),
        "ended": snapshot.ended.iter().map(|e| json!({
            "leaseId": e.lease_id,
            "reason": e.reason.as_str(),
            "endedAt": e.ended_at,
        })).collect::<Vec<_>>(),
    })
}

async fn list_leases(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let since = match query.get("since").map(|s| s.parse::<u64>()) {
        None => None,
        Some(Ok(n)) => Some(n),
        Some(Err(_)) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "since is a revision number",
            )
        }
    };
    let wait = match query.get("waitSecs").map(|s| s.parse::<u64>()) {
        None => 0,
        Some(Ok(n)) if n <= MAX_WAIT.as_secs() => n,
        _ => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "waitSecs is 0 to 60",
            )
        }
    };
    let snapshot = state
        .hardware
        .leases()
        .changes(&app.app_id, since, Duration::from_secs(wait))
        .await;
    let views = state
        .hardware
        .granted_devices(&app.app_id, &app.package_id)
        .await
        .unwrap_or_default();
    Json(snapshot_json(&snapshot, &views)).into_response()
}

async fn end_lease(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(lease_id): Path<String>,
) -> Response {
    match state.hardware.release(&app.app_id, &lease_id).await {
        Release::Ended(_) => Json(json!({ "ended": true })).into_response(),
        Release::AlreadyEnded(reason) => {
            Json(json!({ "ended": false, "reason": reason.as_str() })).into_response()
        }
        // Another app's lease reads the same as none.
        Release::Unknown => fail(StatusCode::NOT_FOUND, "unknown_lease", "no such lease"),
    }
}
