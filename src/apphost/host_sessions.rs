//! Host API 13's session routes and chunked upload (`docs/BROWSER-DESIGN.md`
//! §18.3).
//!
//! | Method | Path | Answer |
//! | --- | --- | --- |
//! | GET | `/v1/sessions?since&waitSecs` | `{granted, kinds, limits, requirements, revision, sessions, ended}`, or `{granted: false}`; with `since` at the current revision the answer waits up to `waitSecs` (0-60) for a change |
//! | POST | `/v1/sessions` | `{kind: "browser", userId, leaseId, width, height, scale, audio, locale?, timezone?}` → the session (`sessionId`, `sockets`, `folders`, …); 400 `bad_request` and `unsupported_kind`, 403 `not_granted` and `no_access`, 404 `unknown_user` and `unknown_lease`, 409 `session_exists`, `too_many_sessions`, `lease_in_use`, `lease_mismatch` and `lease_unsupported`, 503 `not_ready`, `helper_off`, `helper_old`, `low_memory`, `busy`, `unavailable` and `start_failed` |
//! | GET | `/v1/sessions/{sessionId}` | the session as POST answers it, or 404 `unknown_session` |
//! | DELETE | `/v1/sessions/{sessionId}` | `{ended: true}`, `{ended: false, reason}` for a session RAST ended already, or 404 `unknown_session` |
//! | POST | `/v1/files/upload/init` | `{userId, dir, name, size}` → `{uploadId, name}`; File Station's name rules and quota; `name` comes back changed (`file (1).pdf`) when taken |
//! | PUT | `/v1/files/upload/chunk?uploadId&offset` | up to 8 MiB of bytes (with `Content-Length`) → `{received}`; 409 `conflict` when `offset` is not the bytes received |
//! | POST | `/v1/files/upload/complete?uploadId` | → `{entry}`, with File Station's live events |
//! | DELETE | `/v1/files/upload?uploadId` | → `{cancelled: true}` |
//!
//! Only an app whose manifest declares `app.server.sessions` uses
//! `/v1/sessions`; any other app reads `granted: false` from the list and
//! 403 `not_granted` from the rest. An app that declares sessions reads and
//! stops its own sessions without the grant too, so one whose grant was
//! taken back learns the reason (`revoked`) and cleans up. The upload
//! routes answer every app, like `/v1/files/*`; an upload belongs to the app
//! that opened it.

use std::{collections::HashMap, sync::Arc, time::Duration};

use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{host_api, App};
use crate::{
    auth::{AuthUser, Role},
    error::{AppError, AppResult},
    hardware::{grants, leases::MAX_WAIT},
    sessions::{
        service::{AppRef, StartRequest},
        Release,
    },
    state::AppState,
};

/// A start request is a few hundred bytes.
const MAX_BODY: usize = 4 * 1024;
/// The most one upload chunk holds.
pub const MAX_CHUNK: u64 = 8 * 1024 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/sessions",
            get(list_sessions)
                .post(start_session)
                .layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        .route(
            "/v1/sessions/{session_id}",
            get(get_session).delete(end_session),
        )
        .route(
            "/v1/files/upload/init",
            post(upload_init).layer(DefaultBodyLimit::max(MAX_BODY)),
        )
        .route(
            "/v1/files/upload/chunk",
            // The body streams to disk; `Content-Length` is checked against
            // `MAX_CHUNK` and the stream against `Content-Length`.
            axum::routing::put(upload_chunk),
        )
        .route("/v1/files/upload/complete", post(upload_complete))
        .route("/v1/files/upload", delete(upload_cancel))
}

/// An error answer in RAST's shape with a code of this API's own.
fn fail(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
        .into_response()
}

fn not_granted() -> Response {
    fail(
        StatusCode::FORBIDDEN,
        "not_granted",
        "an administrator allows browser sessions in Control Panel → Hardware",
    )
}

/// Whether the app's manifest declares `app.server.sessions`.
fn declares_sessions(app: &App) -> bool {
    app.spec
        .server
        .as_ref()
        .is_some_and(|server| server.sessions.is_some())
}

/// The service's refusal as the answer (`busy` also sets `Retry-After`).
fn refused(refused: &crate::sessions::service::Refused) -> Response {
    let mut response = (refused.status, Json(refused.body())).into_response();
    if let Some(secs) = refused.retry_after_secs {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from(secs));
    }
    response
}

// ---------------------------------------------------------------- sessions

async fn list_sessions(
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
    if !declares_sessions(&app) {
        return Json(json!({ "granted": false })).into_response();
    }
    match state
        .sessions
        .overview(
            &app.app_id,
            &app.package_id,
            since,
            Duration::from_secs(wait),
        )
        .await
    {
        Ok(answer) => Json(answer).into_response(),
        Err(e) => e.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartBody {
    // Read before this struct (`unsupported_kind`); kept so the field is
    // known.
    #[allow(dead_code)]
    kind: String,
    user_id: i64,
    lease_id: String,
    width: u32,
    height: u32,
    scale: f64,
    audio: bool,
    #[serde(default)]
    locale: Option<String>,
    #[serde(default)]
    timezone: Option<String>,
}

async fn start_session(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    body: axum::body::Bytes,
) -> Response {
    // The grant first: an app without it learns nothing about accounts.
    let Some(stream) = app
        .spec
        .server
        .as_ref()
        .and_then(|server| server.sessions.as_ref())
        .map(|sessions| sessions.stream.clone())
    else {
        return not_granted();
    };
    match grants::sessions_allowed(&state.db, &app.app_id, &app.package_id).await {
        Ok(true) => {}
        Ok(false) => return not_granted(),
        Err(e) => return e.into_response(),
    }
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
    // `kind` before the other fields: any kind but `browser` is its own
    // answer.
    if let Some(kind) = value.get("kind").and_then(Value::as_str) {
        if kind != "browser" {
            return fail(
                StatusCode::BAD_REQUEST,
                "unsupported_kind",
                "sessions are for the kind browser",
            );
        }
    }
    let body: StartBody = match serde_json::from_value(value) {
        Ok(body) => body,
        Err(e) => {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                &format!("the session request is not valid: {e}"),
            )
        }
    };

    // The account must exist, be active and be allowed to open this app.
    let user = match host_api::acting_user(&state, body.user_id).await {
        Ok(user) => user,
        Err(AppError::NotFound(_)) => {
            return fail(StatusCode::NOT_FOUND, "unknown_user", "no such account")
        }
        Err(AppError::Forbidden(_)) => {
            return no_access(&state, &app, body.user_id, "the account is turned off").await
        }
        Err(e) => return e.into_response(),
    };
    match super::proxy::may_open(&state, &user, &app).await {
        Ok(true) => {}
        Ok(false) | Err(AppError::BadRequest(_)) => {
            return no_access(&state, &app, user.id, "the account may not open this app").await
        }
        Err(e) => return e.into_response(),
    }

    let status = app.status();
    let server_pid = match (status.state.as_str(), status.pid) {
        ("running", Some(pid)) if pid > 0 => Some(pid),
        _ => None,
    };
    let request = StartRequest {
        app: AppRef {
            app_id: app.app_id.clone(),
            package_id: app.package_id.clone(),
            version: app.version.clone(),
            stream,
            server_pid,
        },
        user_id: user.id,
        lease_id: body.lease_id,
        width: body.width,
        height: body.height,
        scale: body.scale,
        audio: body.audio,
        locale: body.locale,
        timezone: body.timezone,
    };
    match state.sessions.start(request).await {
        Ok(session) => Json(state.sessions.session_json(&session)).into_response(),
        Err(why) => refused(&why),
    }
}

/// 403 `no_access`, and its entry in the activity log (at most one per app,
/// account and code a minute).
async fn no_access(state: &AppState, app: &App, user_id: i64, message: &str) -> Response {
    state
        .sessions
        .audit_refusal(&app.app_id, user_id, "no_access")
        .await;
    fail(StatusCode::FORBIDDEN, "no_access", message)
}

async fn get_session(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(session_id): Path<String>,
) -> Response {
    if !declares_sessions(&app) {
        return not_granted();
    }
    // Another app's session reads the same as none.
    match state
        .sessions
        .table()
        .get(&session_id)
        .filter(|s| s.app_id == app.app_id)
    {
        Some(session) => Json(state.sessions.session_json(&session)).into_response(),
        None => unknown_session(),
    }
}

fn unknown_session() -> Response {
    fail(StatusCode::NOT_FOUND, "unknown_session", "no such session")
}

async fn end_session(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(session_id): Path<String>,
) -> Response {
    if !declares_sessions(&app) {
        return not_granted();
    }
    match state.sessions.stop(&app.app_id, &session_id).await {
        Release::Ended(_) => Json(json!({ "ended": true })).into_response(),
        Release::AlreadyEnded(reason) => {
            Json(json!({ "ended": false, "reason": reason.as_str() })).into_response()
        }
        Release::Unknown => unknown_session(),
    }
}

// ------------------------------------------------------------------ upload

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InitBody {
    user_id: i64,
    #[serde(default)]
    dir: Option<String>,
    name: String,
    size: u64,
}

/// POST /v1/files/upload/init
async fn upload_init(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    body: axum::body::Bytes,
) -> AppResult<Json<Value>> {
    let body: InitBody = serde_json::from_slice(&body)
        .map_err(|e| AppError::bad_request(format!("the upload request is not valid: {e}")))?;
    let user = host_api::acting_user(&state, body.user_id).await?;
    let dir = body.dir.as_deref().unwrap_or("/");
    let (init, name) = state
        .storage
        .init_app_upload(&state.db, &user, &app.app_id, dir, &body.name, body.size)
        .await?;
    Ok(Json(json!({ "uploadId": init.upload_id, "name": name })))
}

/// `uploadId` of the query, and `offset` when `with_offset`.
fn upload_query(
    query: &HashMap<String, String>,
    with_offset: bool,
) -> AppResult<(String, Option<u64>)> {
    let id = query
        .get("uploadId")
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AppError::bad_request("uploadId is required"))?
        .clone();
    if !with_offset {
        return Ok((id, None));
    }
    let offset = query
        .get("offset")
        .ok_or_else(|| AppError::bad_request("offset is required"))?
        .parse::<u64>()
        .map_err(|_| AppError::bad_request("offset is a number of bytes"))?;
    Ok((id, Some(offset)))
}

/// The account an upload of this app is for, as it is now (turned off
/// since: 403).
async fn upload_user(
    state: &AppState,
    app: &App,
    upload_id: &str,
) -> AppResult<(AuthUser, crate::storage::chunked::ChunkedUpload)> {
    let session = state.storage.app_upload(upload_id, &app.app_id)?;
    let user = host_api::acting_user(state, session.user_id).await?;
    Ok((user, session))
}

/// PUT /v1/files/upload/chunk?uploadId=&offset=
async fn upload_chunk(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Body,
) -> AppResult<Json<Value>> {
    let (id, offset) = upload_query(&query, true)?;
    let content_length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if content_length.is_some_and(|n| n > MAX_CHUNK) {
        return Err(AppError::PayloadTooLarge("a chunk is at most 8 MiB"));
    }
    let (user, _) = upload_user(&state, &app, &id).await?;
    let answer = state
        .storage
        .write_chunk(&user, &id, offset.unwrap_or(0), content_length, body)
        .await?;
    Ok(Json(json!({ "received": answer.received })))
}

/// POST /v1/files/upload/complete?uploadId=
async fn upload_complete(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Value>> {
    let (id, _) = upload_query(&query, false)?;
    let (user, _) = upload_user(&state, &app, &id).await?;
    let entry = state
        .storage
        .complete_chunked_upload(&state.db, &user, &id)
        .await?;
    crate::realtime::publish_commit(
        &state.events,
        &state.db,
        &user,
        "chunk_complete",
        std::slice::from_ref(&entry.path),
        Some(&entry),
        true,
    )
    .await;
    Ok(Json(json!({ "entry": entry })))
}

/// DELETE /v1/files/upload?uploadId=
async fn upload_cancel(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Value>> {
    let (id, _) = upload_query(&query, false)?;
    let session = state.storage.app_upload(&id, &app.app_id)?;
    // Cancelling needs only the account's id (the quota it held), so an
    // account turned off since can still be cleaned up after.
    let owner = AuthUser {
        id: session.user_id,
        username: String::new(),
        display_name: String::new(),
        role: Role::User,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
        visit: None,
    };
    state
        .storage
        .cancel_chunked_upload(&state.db, &owner, &id)
        .await?;
    Ok(Json(json!({ "cancelled": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upload_query_needs_an_id_and_a_number() {
        let query = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<HashMap<_, _>>()
        };
        assert!(upload_query(&query(&[]), false).is_err());
        assert!(upload_query(&query(&[("uploadId", "")]), false).is_err());
        assert_eq!(
            upload_query(&query(&[("uploadId", "u")]), false).unwrap(),
            ("u".to_string(), None)
        );
        assert!(upload_query(&query(&[("uploadId", "u")]), true).is_err());
        assert!(upload_query(&query(&[("uploadId", "u"), ("offset", "-1")]), true).is_err());
        assert_eq!(
            upload_query(&query(&[("uploadId", "u"), ("offset", "7")]), true).unwrap(),
            ("u".to_string(), Some(7))
        );
    }

    #[test]
    fn a_refusal_keeps_its_shape_and_busy_says_when_to_come_back() {
        let busy = crate::sessions::service::Refused {
            code: "busy",
            status: StatusCode::SERVICE_UNAVAILABLE,
            message: "wait".into(),
            session_id: None,
            retry_after_secs: Some(2),
            requirements: None,
            detail: None,
        };
        let response = refused(&busy);
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[header::RETRY_AFTER], "2");
    }
}
