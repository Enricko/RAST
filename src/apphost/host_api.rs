//! The host API: what an app's server may ask RAST for, over its own
//! `host.sock` (0660 in the app's `host/` folder, which only RAST can write
//! to; the peer must be the app's own user), each request carrying
//! `Authorization: Bearer <RAST_APP_TOKEN>`. Routes are under `/v1/…`;
//! `hostApi` in `/v1/info` says which (2 adds the rows marked *2*, 3 those
//! marked *3*, 4 those marked *4*, 5 those marked *5*, 6 those marked *6*, 7 those
//! marked *7*, 8 those marked *8*, 9 those marked *9*, 10 those marked *10*,
//! 11 those marked *11*, 12 those marked *12*, 13 those marked *13*, 14 those
//! marked *14*, 15 those marked *15*, 16 those marked *16*, 17 those marked
//! *17*, 18 those marked *18*, 19 those marked *19*,
//! 20 those marked *20*, 22 those marked *22*, 23 those marked *23*):
//!
//! | Method | Path | Answer |
//! | --- | --- | --- |
//! | GET | `/v1/info` | `{hostApi, rastVersion, appId, version, dataDir, publicUrl, localUrl, dockerEnabled, homesRoot, privatePaths, ownPorts}` (`ownPorts`: the ports RAST listens on, for an app that opens the server's ports to leave out; `privatePaths`: RAST's data, storage and settings folders, for an app to keep out of what it shows or runs; `localUrl` *2*: RAST's own address on this server, such as `http://127.0.0.1:8720`; `serverId` *14*: the server's own ID, which stays the same for good, such as `7KQ2M-X9D4R-0BWTF-6HN3C`: see [`crate::server_id`]) |
//! | GET | `/v1/users` | `{users:[{id, username, displayName, role, active, quotaBytes, groups:[id]}]}` |
//! | GET | `/v1/users/{id}` | `{user}` (404 when gone) |
//! | GET | `/v1/groups` | `{groups:[{id, name, workspace}]}` (`workspace` *7*: the group's shared workspace folder, like `/shared/DEVELOPER`, or null: see `docs/APP-PACKAGES.md`) |
//! | GET | `/v1/users/{id}/apps/{appId}` | `{allowed, readOnly, installed, web}`: may the account open that RAST app; `web` *2*: when allowed and its window is a web page, the page's path on `localUrl` (`/api/appweb/{key}/{page}?control`, served by the key alone, with RAST's scripts in the page; `?control` turns on the page command API of the Craft apps that wait for it) |
//! | GET | `/v1/users/{id}/apps` | `{apps:[{id, name, description, opens, commands, window}]}`: the apps the account may open now (built in and installed), in the desktop's order; `opens` as in an app window's manifest; `commands`: its window may answer other apps' requests (a web page window: one that follows the Craft web host contract does); `window` *3*: `web` (a web page window) or `desktop` (RAST's own window code) |
//! | POST | `/v1/users/{id}/window-sessions` | *3*, bound since *8*: `{app}` → `{cookie, token, sessionId, expiresAt, app}`: a session for the account's window of `app` on the server. *8*: `app` is required (400 without it) and is one of `files`, `mail`, `monitor`, `logs` that the account may open now; Control Panel, Terminal, Web Apps, Backup, App Center and Docker are refused (403); the account must have allowed the calling app to open that app's windows (Control Panel → Profile; otherwise 403 with code `consent_required`). The session reaches only that app's routes plus `GET /api/auth/me`, `/api/events` (that app's events only), `/api/appearance` and `/api/appfiles`, signs in requests from this server only, lasts 12 hours from its start (never extended), and ends when the consent, the account's role or its access to the app changes (the account's Sessions list shows it as "RAST app window on the server", and the audit log as `auth.window_session`); with the cookie `cookie=token` on `localUrl`, `/?window=<app>` shows that app's window alone (`window.__rastWindow`: `open(params)`, `request(method, params)`, `answers()`, `state()`, `text()`) |
//! | DELETE | `/v1/users/{id}/window-sessions/{sessionId}` | *3* `{closed}`: ends such a session |
//! | GET | `/v1/users/{id}/desktop/pages` | *10* `{open}`: how many desktop pages of the account are open now (in a browser) |
//! | POST | `/v1/users/{id}/desktop/requests` | *10* `{app, method, params?, page?, window?, waitMs?}` → `{ok, result \| error, page, window, code?}`: one request to the account's own window of `app` (one the account may open) on one of its open desktop pages, as `DesktopActions.request` hands it (the app opens there first when no window of it is open). `page` (from an earlier answer): only that page takes it; `window`: only that window of the app (`code` `window_closed` when it is not there; for `rast.open` a new window opens instead). A web page window answers `rast.*` methods itself (`rast.state`, `rast.open`, `rast.openFile`, `rast.pause`, `rast.copy`; see docs/APP-PACKAGES.md) and `rast.batch` runs several in order (*11*: a call's `when` runs it only when an earlier call's answer has a value; *11*: what the app saves for a method that names a path, `file.saveAs {path: "/Docs/A.docx"}`, goes there). Without a page: `{ok: false, code}`, `no_page` (none open, or none took it in 6 seconds), `page_gone` (the page closed), `timeout` (after `waitMs`, default 120000, at most 1800000) or `busy`. At most 48 MiB |
//! | POST | `/v1/users/{id}/desktop/windows` | *9* `{key, app, source}` → `{added}`: a live window on the account's desktop (saved in its desktop session and shown on its open pages; a page that opens later shows it too) of the app `app` (one the account may open), showing the app's own stream at `source` (a path below the calling app's `apiPrefix`, `text/event-stream`; see docs/APP-PACKAGES.md); one window per `key` (1-48 letters, digits, `-`, `_`), `added` false when it is there already; at most 4 live windows per desktop (the oldest gives way) |
//! | POST | `/v1/events` | `{kind, scope, data}` or `{events:[{kind, scope, data}, …]}` (published in order) → `{delivered}`; each `kind` starts with the app's `eventPrefix`; `scope` is `{to:"all"\|"admins"}`, `{to:"user", userId}`, `{to:"userAndAdmins", userId}` or `{to:"users", userIds}` |
//! | POST | `/v1/audit` | `{action, userId?, username?, objectType?, objectId?, objectPath?, result?, detail?, ip?}`; `action` starts with the app's `eventPrefix` |
//! | GET | `/v1/terminal/status` | the root helper's status, or 503 `terminal_off` |
//! | POST | `/v1/terminal/run` | `{userId, command, timeoutSecs, runId?}` → `RunOutput` (`{exitCode, stdout, stderr, truncated, timedOut}`): one command as root through the terminal helper; 503 `terminal_off`, 409 `refused` (`detail`: the helper's code). With `runId` *4* (1-64 letters, digits, `-`, `_`) the helper keeps its answer for an hour, and the command runs to its end when this request breaks (RAST restarting). `env` *6* (`{NAME: value}`, at most 32 names of letters, digits and `_`, 16 KiB in all): variables the command gets besides its login shell's own, kept out of its text (`ps` shows that to everyone); a helper from before runs it without them and the answer says `envDropped: true` |
//! | POST | `/v1/terminal/run-result` | *4* `{userId, runId, waitSecs}` → `{state: "done", …RunOutput}` once that command ended (waiting up to `waitSecs`, at most 600), or `{state: "running"}`; 409 `refused` with `detail` `unknown_run` when no such command ran in the last hour (or the helper started again since) |
//! | GET | `/v1/sandbox/{userId}` | `{allowed}`: whether the account has a Terminal sandbox |
//! | POST | `/v1/sandbox/run` | `{userId, command, timeoutSecs, runId?}` → `RunOutput`, in the account's sandbox (its home made ready first; `runId` *4* as for `/v1/terminal/run`; 400 with an `env`) |
//! | POST | `/v1/sandbox/run-result` | *4* as `/v1/terminal/run-result`, for the account's sandbox |
//! | POST | `/v1/files/list` | `{userId, path}` → File Station's listing (first 500 by name) |
//! | POST | `/v1/files/read` | `{userId, path, maxBytes}` → `{encoding, content, truncated, …}` |
//! | POST | `/v1/files/search` | `{userId, path, query}` → `{items, total, truncated, …}` (first 100) |
//! | POST | `/v1/files/write` | `{userId, path, content}` → `{entry, existed}`; File Station's checks and quota, and live updates for open windows |
//! | POST | `/v1/files/mkdir` | `{userId, path}` → `{entry}` |
//! | POST | `/v1/files/bytes` | *2* `{userId, path}` → the file's bytes (`application/octet-stream`, at most 64 MiB; 413 past that) |
//! | PUT | `/v1/files/bytes?userId=&path=` | *2* the file's new bytes (at most 64 MiB) → `{entry, existed}`, as `/v1/files/write` |
//! | GET, POST, DELETE | `/v1/users/{id}/webstorage/{appId}/…` | *2* the account's storage of a web page app it may open, as the account's own `/api/webstorage/{appId}/…` (see `api::webstorage`) |
//! | POST | `/v1/files/bytes` | *13* gains optional `offset` and `length` (at most 64 MiB per call; `offset` past the end of the file is 416 `range_not_satisfiable`; `length` past the end is cut there; `offset` alone reads to the end, at most 64 MiB): `X-Rast-File-Size` carries the file's size on every answer |
//! | POST, PUT, DELETE | `/v1/files/upload/…` | *13* a chunked upload into an account's files: `POST …/init` `{userId, dir, name, size}` → `{uploadId, name}`, `PUT …/chunk?uploadId&offset` (up to 8 MiB) → `{received}`, `POST …/complete?uploadId` → `{entry}`, `DELETE /v1/files/upload?uploadId` → `{cancelled}`; at most 4 open uploads per app, idle ones dropped after an hour (see [`super::host_sessions`]) |
//! | GET, POST | `/v1/sessions` | *13* GET `?since&waitSecs` → `{granted, kinds, limits, requirements, revision, sessions, ended}`, waiting up to 60 seconds for a change; POST `{kind: "browser", userId, leaseId, width, height, scale, audio, locale?, timezone?}` → the session, with its CDP and stream sockets and folders; only for an app whose manifest declares `app.server.sessions` and that an administrator allowed (see [`super::host_sessions`]) |
//! | GET, DELETE | `/v1/sessions/{sessionId}` | *13* the session as POST answers it; `{ended}` for DELETE (404 `unknown_session` for another app's) |
//! | GET | `/v1/hardware` | *12* `{granted, kinds, limits, probe, devices}`: the video-encode devices an administrator allowed this app to use, at vendor level (see [`super::host_hardware`]) |
//! | POST, GET | `/v1/hardware/leases` | *12* POST `{kind: "video-encode", userId, codec, width, height, fps, software?}` → `{leaseId, api, element, device, …}`: a lease on an encoder for the account's work (409 `full` when every fitting device is in use); GET `?since&waitSecs` → `{revision, leases, ended}`, waiting up to 60 seconds for a change (see [`super::host_hardware`]) |
//! | DELETE | `/v1/hardware/leases/{leaseId}` | *12* `{ended}`: ends a lease of this app (404 `unknown_lease` for any other) |
//! | GET, POST | `/v1/webapps…` | *14* the server's web apps: list and read them, deploy one as Deploy does, follow a deploy, and a fingerprint of an app's folder; only for an app whose manifest declares `app.server.webApps` and that an administrator allowed (see [`super::host_webapps`]). *15* hand over the files of an app from a repository, and make previews |
//! | GET, POST, PUT, PATCH, DELETE | `/v1/engine…` | *16* the app engine: make or adopt web apps, give each release its files, build, start, check and stage them, put one live, its database and domains; *19* adds the Web App Catalog (`/v1/engine/catalog`, `/v1/engine/catalog/{id}`, `POST /v1/engine/apps/{id}/releases/{n}/template`); only for an app whose manifest declares `app.server.engine` and that an administrator allowed (see [`super::host_engine`]) |
//! | GET | `/v1/pro/license` | *20* `{open}`: whether a RAST Pro license opens the asking app on this server; 503 `unavailable` when RAST Pro does not answer |
//! | GET | `/v1/alerts?after=` | *18* `{epoch, seq, enabled, active, events}`: RAST's own alerts (Control Panel → Alerts: disks, CPU, memory, containers). `active`: those on now (`{key, title, severity, since, notified}`); `events`: those that started or ended since the event numbered `after` (all RAST keeps, the last 200, without it), each `{seq, key, kind: "firing" \| "resolved", severity, title, body, at}`; `seq`: the newest number. The numbers start over when RAST starts again, and `epoch` (RAST's start, ms) then changes. For a package that passes them on, such as to a chat |
//! | GET, POST | `/v1/users/{id}/visits` | *22* GET `{allowed, same}`: whether the account lets this app bring people onto its desktop while no page of its own is open, and (*23*) with the same access as itself; POST `{name, device?, full?, same?, guest?}` → `{id, ticket}`: a visit (docs/API.md, *Visits*), whose ticket signs one browser in within a minute. `guest`: somebody who came by the app's page for people without an account; while that is off, 403 `guests_off`, and turning it off ends these visits. 403 `consent_required` until the account allowed it (`POST /api/auth/window-consents` with `app: "visits"`, its password and 2FA code), and `same_consent_required` for `same` until it allowed `visits-same`; 409 with 6 visits there already. RAST Remote only |
//! | POST | `/v1/visits/keep` | *22* `{ids}` → `{visits: [{id, userId, entered}]}`: those named go on (without this for 90 seconds a visit ends); the answer has all visits the app made that are not over |
//! | DELETE | `/v1/visits/{id}` | *22* `{ended}`: signs that visitor out at once |
//! | GET, POST | `/v1/migrate/ai…` | RAST AI only: its data from RAST, once (see [`super::migrate`]) |
//!
//! File and command routes act as the account `userId`, with its rights.
//!
//! The command and session routes (`/v1/terminal/*`, `/v1/sandbox/*`,
//! `/v1/users/{id}/window-sessions…`) answer only RAST AI (app `agent` of
//! package `ai-agent`, see [`PRIVILEGED_HOST_APPS`]): any other app gets 403
//! with the code `not_granted`. `/v1/sandbox/*` keeps its per-account
//! sandbox check. The administrator rule for `/v1/terminal/*` is deferred:
//! RAST AI's fixed jobs move to narrow helper routes first
//! (docs/PACKAGE-USERS.md §11).
//!
//! Later versions add routes; a route of a version never changes meaning.

use std::{os::unix::fs::PermissionsExt, sync::Arc};

use axum::{
    body::Bytes,
    extract::{
        connect_info::Connected, ConnectInfo, DefaultBodyLimit, Path, Query, Request, State,
    },
    http::{header, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    serve::IncomingStream,
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::Row;
use tokio::{net::UnixListener, sync::watch, task::JoinHandle};

use super::App;
use crate::{
    access,
    audit::{self, AuditLog},
    auth::{AuthUser, Role},
    error::{AppError, AppResult},
    events::EventScope,
    state::AppState,
};

/// Apps the command and session routes answer: `(app id, package id)`.
/// RAST AI only. The package id is the one of the signed install, not a name
/// an app picks.
pub const PRIVILEGED_HOST_APPS: &[(&str, &str)] = &[("agent", "ai-agent")];

/// Whether `app` may use the command and session routes.
pub fn is_privileged(app: &App) -> bool {
    PRIVILEGED_HOST_APPS
        .iter()
        .any(|(app_id, package_id)| app.app_id == *app_id && app.package_id == *package_id)
}

/// Apps that may let people onto an account's desktop (`auth::visit`), for
/// the accounts that allowed it. As above: the package of the signed install.
const VISIT_HOST_APPS: &[(&str, &str)] = &[("remote", "rast-remote")];

pub fn may_let_in(app: &App) -> bool {
    VISIT_HOST_APPS
        .iter()
        .any(|(app_id, package_id)| app.app_id == *app_id && app.package_id == *package_id)
}

/// The user id of the process on the other end of a host API connection.
#[derive(Clone, Copy, Debug)]
struct PeerUid(Option<u32>);

impl Connected<IncomingStream<'_, UnixListener>> for PeerUid {
    fn connect_info(stream: IncomingStream<'_, UnixListener>) -> Self {
        Self(stream.io().peer_cred().ok().map(|cred| cred.uid()))
    }
}

/// Listen on the app's `host.sock` until the app stops.
pub async fn serve(
    state: AppState,
    app: Arc<App>,
    stop: watch::Receiver<bool>,
) -> std::io::Result<JoinHandle<()>> {
    let path = app.host_socket();
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path)?;
    // The folder decides who connects: the package's group (setgid) in
    // own-user mode, RAST alone in same-user mode.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660))?;
    Ok(serve_on(
        listener,
        guarded(routes(), app).with_state(state),
        stop,
    ))
}

/// The checks every host API request passes, in this order: the peer is the
/// app's user, then the app's token.
fn guarded<S: Clone + Send + Sync + 'static>(router: Router<S>, app: Arc<App>) -> Router<S> {
    router
        .layer(middleware::from_fn(require_token))
        .layer(middleware::from_fn(require_peer))
        .layer(Extension(app))
}

fn serve_on(
    listener: UnixListener,
    router: Router,
    mut stop: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let shutdown = async move {
            let _ = stop.wait_for(|stopped| *stopped).await;
        };
        if let Err(error) = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<PeerUid>(),
        )
        .with_graceful_shutdown(shutdown)
        .await
        {
            tracing::warn!(%error, "app host API stopped");
        }
    })
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/info", get(info))
        .route("/v1/pro/license", get(pro_license))
        .route("/v1/users", get(users))
        .route("/v1/users/{id}", get(user))
        .route("/v1/users/{id}/apps/{app_id}", get(user_app))
        .route("/v1/users/{id}/apps", get(user_apps))
        .route("/v1/users/{id}/desktop/windows", post(desktop_window_add))
        .route("/v1/users/{id}/desktop/pages", get(desktop_pages))
        .route(
            "/v1/users/{id}/desktop/requests",
            post(desktop_request).layer(DefaultBodyLimit::max(
                crate::api::desktop_requests::MAX_BODY,
            )),
        )
        .route("/v1/groups", get(groups))
        .route("/v1/alerts", get(alerts))
        .route("/v1/events", post(events))
        .route("/v1/notifications", post(notifications_push))
        .route("/v1/audit", post(audit_entry))
        .route("/v1/db/local", post(db_local_provision))
        .route("/v1/files/list", post(files_list))
        .route("/v1/files/read", post(files_read))
        .route("/v1/files/search", post(files_search))
        .route(
            "/v1/files/write",
            post(files_write).layer(DefaultBodyLimit::max(2 * MAX_WRITE_BYTES + 64 * 1024)),
        )
        .route("/v1/files/mkdir", post(files_mkdir))
        .route(
            "/v1/files/bytes",
            post(files_bytes)
                .put(files_put_bytes)
                .layer(DefaultBodyLimit::max(MAX_BYTES + 64 * 1024)),
        )
        .merge(privileged_routes())
        .merge(visit_routes())
        .merge(crate::api::webstorage::host_routes())
        .merge(super::host_hardware::routes())
        .merge(super::host_sessions::routes())
        .merge(super::host_engine::routes())
        .route("/v1/migrate/ai", get(super::migrate::dump))
        .route("/v1/migrate/ai/decrypt", post(super::migrate::decrypt))
        .route("/v1/migrate/ai/done", post(super::migrate::done))
}

/// The command and session routes, for [`PRIVILEGED_HOST_APPS`] only.
fn privileged_routes() -> Router<AppState> {
    Router::new()
        .route("/v1/users/{id}/window-sessions", post(window_session_open))
        .route(
            "/v1/users/{id}/window-sessions/{session_id}",
            axum::routing::delete(window_session_close),
        )
        .route("/v1/terminal/status", get(terminal_status))
        .route("/v1/terminal/run", post(terminal_run))
        .route("/v1/terminal/run-result", post(terminal_run_result))
        .route("/v1/sandbox/{user_id}", get(sandbox_allowed))
        .route("/v1/sandbox/run", post(sandbox_run))
        .route("/v1/sandbox/run-result", post(sandbox_run_result))
        .route_layer(middleware::from_fn(require_grant))
}

/// Visits to an account's desktop, for [`VISIT_HOST_APPS`] only.
fn visit_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/users/{id}/visits",
            get(visits_allowed).post(visit_make),
        )
        .route("/v1/visits/keep", post(visits_keep))
        .route("/v1/visits/{id}", axum::routing::delete(visit_end))
        .route_layer(middleware::from_fn(require_visits))
}

async fn require_visits(request: Request, next: Next) -> Response {
    let app = request.extensions().get::<Arc<App>>().cloned();
    if !app.is_some_and(|app| may_let_in(&app)) {
        return not_granted("this app lets nobody onto a desktop");
    }
    next.run(request).await
}

/// Whether the account lets this app bring people in: it said so, it is
/// active, and it may open the app.
async fn lets_in(state: &AppState, user: &AuthUser, app: &Arc<App>) -> AppResult<bool> {
    use crate::auth::window;
    Ok(super::proxy::may_open(state, user, app).await?
        && window::consented(&state.db, user.id, &app.app_id, window::VISITS).await?)
}

/// The same for people with all the account has.
async fn lets_same(state: &AppState, user: &AuthUser, app: &Arc<App>) -> AppResult<bool> {
    use crate::auth::window;
    window::consented(&state.db, user.id, &app.app_id, window::SAME).await
}

async fn visits_allowed(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<i64>,
) -> AppResult<Json<Value>> {
    let user = acting_user(&state, id).await?;
    let allowed = lets_in(&state, &user, &app).await?;
    let same = allowed && lets_same(&state, &user, &app).await?;
    Ok(Json(json!({ "allowed": allowed, "same": same })))
}

async fn visit_make(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<i64>,
    Json(asked): Json<crate::api::visits::Open>,
) -> AppResult<Response> {
    let user = acting_user(&state, id).await?;
    if !lets_in(&state, &user, &app).await? {
        let message = "the account lets this app bring nobody in";
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({"error": {"code": "consent_required", "message": message}})),
        )
            .into_response());
    }
    if asked.same && !lets_same(&state, &user, &app).await? {
        let message = "the account lets this app bring nobody in with all it has";
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({"error": {"code": "same_consent_required", "message": message}})),
        )
            .into_response());
    }
    if asked.guest && super::guests::allowed_since(&state, &app).await?.is_none() {
        let message = "links for people without an account are off on this server";
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({"error": {"code": "guests_off", "message": message}})),
        )
            .into_response());
    }
    let by = crate::auth::visit::Maker::App(app.app_id.clone());
    let made = crate::api::visits::make(&state, &user, by, &asked);
    // (Turned off while it was made: it is among those that end.)
    if asked.guest && super::guests::allowed_since(&state, &app).await?.is_none() {
        super::guests::end_visits(&state, &app).await;
    }
    made
}

#[derive(Deserialize)]
struct KeepVisits {
    #[serde(default)]
    ids: Vec<String>,
}

async fn visits_keep(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Json(body): Json<KeepVisits>,
) -> AppResult<Json<Value>> {
    let (visits, sessions) = crate::auth::visit::keep_of_app(&app.app_id, &body.ids);
    crate::api::visits::prolong(&state, &sessions).await?;
    Ok(Json(json!({ "visits": visits })))
}

async fn visit_end(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let ended = crate::auth::visit::end_of_app(&app.app_id, Some(&id), None);
    let any = !ended.is_empty();
    crate::api::visits::over(&state, ended, "ended by the account").await;
    Ok(Json(json!({ "ended": any })))
}

fn not_granted(message: &str) -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"error": {"code": "not_granted", "message": message}})),
    )
        .into_response()
}

async fn require_grant(request: Request, next: Next) -> Response {
    let Some(app) = request.extensions().get::<Arc<App>>().cloned() else {
        return AppError::Unauthorized("no app").into_response();
    };
    if !is_privileged(&app) {
        return not_granted("this app may not run commands or open window sessions on the server");
    }
    next.run(request).await
}

/// The connection's peer must be the app's own user (RAST's in same-user
/// mode); until RAST knows that user, nobody is.
async fn require_peer(
    ConnectInfo(peer): ConnectInfo<PeerUid>,
    request: Request,
    next: Next,
) -> Response {
    let Some(app) = request.extensions().get::<Arc<App>>().cloned() else {
        return AppError::Unauthorized("no app").into_response();
    };
    match (peer.0, app.peer_uid()) {
        (Some(peer), Some(expected)) if peer == expected => next.run(request).await,
        _ => AppError::Forbidden("this socket answers the app's own user only").into_response(),
    }
}

async fn require_token(request: Request, next: Next) -> Response {
    let Some(app) = request.extensions().get::<Arc<App>>().cloned() else {
        return AppError::Unauthorized("no app").into_response();
    };
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if !constant_time_eq(given.as_bytes(), app.token.as_bytes()) {
        return AppError::Unauthorized("the app token is missing or wrong").into_response();
    }
    next.run(request).await
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

async fn info(State(state): State<AppState>, Extension(app): Extension<Arc<App>>) -> Json<Value> {
    let config = &state.config;
    let server_id = crate::server_id::get(&state.db).await.ok();
    Json(json!({
        "hostApi": 24,
        "rastVersion": crate::VERSION,
        "serverId": server_id,
        "appId": app.app_id,
        "version": app.version,
        "dataDir": app.data_dir(),
        "publicUrl": config.public_url,
        "localUrl": local_url(config.bind),
        "ownPorts": own_ports(config),
        "dockerEnabled": config.docker_enabled,
        "homesRoot": state.storage.homes_root,
        "privatePaths": private_paths(config),
    }))
}

/// Whether a RAST Pro license opens the asking app on this server.
async fn pro_license(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
) -> AppResult<Json<Value>> {
    let open = super::pro::opens_package_app(&state, &app.app_id).await?;
    Ok(Json(json!({ "open": open })))
}

/// RAST's own address on this server: where it listens (its loopback
/// address when it listens on every address).
pub fn local_url(bind: std::net::SocketAddr) -> String {
    let ip = match bind.ip() {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => std::net::Ipv4Addr::LOCALHOST.into(),
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => std::net::Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    format!("http://{}", std::net::SocketAddr::new(ip, bind.port()))
}

/// The ports RAST itself listens on (its own, and the web apps' names): an
/// app that opens the server's ports for people leaves them out.
pub fn own_ports(config: &crate::config::Config) -> Vec<u16> {
    let mut ports = vec![config.bind.port()];
    ports.extend(config.apps_bind.map(|bind| bind.port()));
    ports
}

/// Places on the server an app must keep out of what it shows or runs:
/// RAST's data and storage folders and its settings folder (real paths too).
pub fn private_paths(config: &crate::config::Config) -> Vec<std::path::PathBuf> {
    let mut out = vec![config.data_dir.clone(), config.storage_dir.clone()];
    if let Some(dir) = config
        .loaded_from
        .as_deref()
        .and_then(std::path::Path::parent)
    {
        if dir != std::path::Path::new("/") {
            out.push(dir.to_path_buf());
        }
    }
    for path in [&config.data_dir, &config.storage_dir] {
        if let Ok(real) = std::fs::canonicalize(path) {
            out.push(real);
        }
    }
    out.sort();
    out.dedup();
    out
}

fn user_json(row: &sqlx::sqlite::SqliteRow, groups: Vec<i64>) -> Value {
    json!({
        "id": row.get::<i64, _>("id"),
        "username": row.get::<String, _>("username"),
        "displayName": row.get::<String, _>("display_name"),
        "role": row.get::<String, _>("role"),
        "active": row.get::<i64, _>("active") != 0,
        "quotaBytes": row.get::<i64, _>("quota_bytes"),
        "groups": groups,
    })
}

async fn memberships(state: &AppState) -> AppResult<Vec<(i64, i64)>> {
    Ok(
        sqlx::query_as::<_, (i64, i64)>("SELECT user_id, group_id FROM group_members")
            .fetch_all(&state.db)
            .await?,
    )
}

async fn users(State(state): State<AppState>) -> AppResult<Json<Value>> {
    let rows = sqlx::query(
        "SELECT id, username, display_name, role, active, quota_bytes FROM users
         ORDER BY username COLLATE NOCASE",
    )
    .fetch_all(&state.db)
    .await?;
    let members = memberships(&state).await?;
    let users: Vec<Value> = rows
        .iter()
        .map(|row| {
            let id: i64 = row.get("id");
            let groups = members
                .iter()
                .filter(|(user, _)| *user == id)
                .map(|(_, group)| *group)
                .collect();
            user_json(row, groups)
        })
        .collect();
    Ok(Json(json!({ "users": users })))
}

async fn load_user(state: &AppState, id: i64) -> AppResult<sqlx::sqlite::SqliteRow> {
    sqlx::query(
        "SELECT id, username, display_name, role, active, quota_bytes FROM users WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(&state.db)
    .await?
    .ok_or(AppError::NotFound("user not found"))
}

async fn user(State(state): State<AppState>, Path(id): Path<i64>) -> AppResult<Json<Value>> {
    let row = load_user(&state, id).await?;
    let groups = memberships(&state)
        .await?
        .into_iter()
        .filter(|(user, _)| *user == id)
        .map(|(_, group)| group)
        .collect();
    Ok(Json(json!({ "user": user_json(&row, groups) })))
}

async fn groups(State(state): State<AppState>) -> AppResult<Json<Value>> {
    let rows = sqlx::query_as::<_, (i64, String, Option<String>)>(
        "SELECT g.id, g.name, (SELECT s.name FROM shares s WHERE s.id = g.workspace_share_id)
         FROM groups g ORDER BY g.name COLLATE NOCASE",
    )
    .fetch_all(&state.db)
    .await?;
    let groups: Vec<Value> = rows
        .into_iter()
        .map(|(id, name, share)| {
            let workspace = share.map(|share| format!("/shared/{share}"));
            json!({"id": id, "name": name, "workspace": workspace})
        })
        .collect();
    Ok(Json(json!({ "groups": groups })))
}

#[derive(Deserialize)]
struct AlertsQuery {
    after: Option<u64>,
}

/// GET /v1/alerts — RAST's own alerts: those on now, and the events after
/// a number.
async fn alerts(State(state): State<AppState>, Query(query): Query<AlertsQuery>) -> Json<Value> {
    let since = state.alerts.since(query.after);
    let enabled = crate::alerts::load(&state.db).await.enabled;
    Json(json!({
        "epoch": since.epoch,
        "seq": since.seq,
        "enabled": enabled,
        "active": state.alerts.active(),
        "events": since.events,
    }))
}

/// The account, as RAST's own checks see it (active accounts only).
pub async fn acting_user(state: &AppState, id: i64) -> AppResult<AuthUser> {
    let row = load_user(state, id).await?;
    if row.get::<i64, _>("active") == 0 {
        return Err(AppError::Forbidden("this account is turned off"));
    }
    Ok(AuthUser {
        id,
        username: row.get("username"),
        display_name: row.get("display_name"),
        role: Role::parse(&row.get::<String, _>("role")).unwrap_or(Role::User),
        session_id: String::new(),
        quota_bytes: row.get("quota_bytes"),
        must_change_password: false,
        visit: None,
    })
}

/// The account behind a host API call (no session of its own).
fn host_user(id: i64, row: &sqlx::sqlite::SqliteRow) -> AuthUser {
    AuthUser {
        id,
        username: row.get("username"),
        display_name: row.get("display_name"),
        role: Role::parse(&row.get::<String, _>("role")).unwrap_or(Role::User),
        session_id: String::new(),
        quota_bytes: row.get("quota_bytes"),
        must_change_password: false,
        visit: None,
    }
}

async fn user_apps(State(state): State<AppState>, Path(id): Path<i64>) -> AppResult<Json<Value>> {
    let row = load_user(&state, id).await?;
    let user = host_user(id, &row);
    let mut apps = Vec::new();
    if row.get::<i64, _>("active") != 0 {
        for app_id in access::app_ids() {
            if app_id == access::SERVER_FILES || !access::app_installed(&state.db, &app_id).await {
                continue;
            }
            let window = state.apps.get(&app_id).map(|app| app.spec.window.clone());
            if window.as_ref().is_some_and(|w| w.admin_only) && !user.is_admin() {
                continue;
            }
            if !user.is_admin() && !access::app_access(&state.db, &user, &app_id).await?.allowed {
                continue;
            }
            let commands = state
                .apps
                .get(&app_id)
                .is_some_and(|app| takes_commands(&app));
            apps.push(json!({
                "id": app_id,
                "name": access::app_label(&app_id),
                "description": access::app_description(&app_id),
                "opens": window.map(|w| w.opens).unwrap_or_default(),
                "commands": commands,
                "window": if commands { "web" } else { "desktop" },
            }));
            // Notepad goes with File Station (see access::access_app).
            if app_id == "files" {
                apps.push(json!({
                    "id": access::NOTEPAD_APP,
                    "name": access::app_label(access::NOTEPAD_APP),
                    "description": access::app_description(access::NOTEPAD_APP),
                    "opens": ["text"],
                    "commands": false,
                    "window": "desktop",
                }));
            }
        }
    }
    Ok(Json(json!({ "apps": apps })))
}

async fn user_app(
    State(state): State<AppState>,
    Path((id, app_id)): Path<(i64, String)>,
) -> AppResult<Json<Value>> {
    let row = load_user(&state, id).await?;
    let user = host_user(id, &row);
    let app_id = access::access_app(&app_id).to_string();
    let installed = access::app_installed(&state.db, &app_id).await;
    let active = row.get::<i64, _>("active") != 0;
    if !active || !installed {
        return Ok(Json(
            json!({"allowed": false, "readOnly": false, "installed": installed}),
        ));
    }
    let (allowed, read_only) = if user.is_admin() {
        (true, false)
    } else {
        let grant = access::app_access(&state.db, &user, &app_id).await?;
        (grant.allowed, grant.read_only)
    };
    // A web page window's page, for an account that may open it.
    let mut web = None;
    if allowed {
        if let Some(app) = state.apps.get(&app_id) {
            if super::proxy::may_open(&state, &user, &app).await? {
                web = super::proxy::web_page(&state, &app);
            }
        }
    }
    Ok(Json(json!({
        "allowed": allowed,
        "readOnly": read_only,
        "installed": true,
        "web": web,
    })))
}

fn event_prefix(app: &App) -> AppResult<&str> {
    app.spec
        .server
        .as_ref()
        .map(|s| s.event_prefix.as_str())
        .ok_or(AppError::Forbidden("this app has no server"))
}

#[derive(Deserialize)]
#[serde(rename_all_fields = "camelCase", tag = "to")]
enum Scope {
    #[serde(rename = "all")]
    All,
    #[serde(rename = "admins")]
    Admins,
    #[serde(rename = "user")]
    User { user_id: i64 },
    #[serde(rename = "userAndAdmins")]
    UserAndAdmins { user_id: i64 },
    #[serde(rename = "users")]
    Users { user_ids: Vec<i64> },
}

#[derive(Deserialize)]
struct EventBody {
    kind: String,
    scope: Scope,
    #[serde(default)]
    data: Value,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Events {
    Many { events: Vec<EventBody> },
    One(EventBody),
}

async fn events(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Json(body): Json<Events>,
) -> AppResult<Json<Value>> {
    let prefix = event_prefix(&app)?;
    let list = match body {
        Events::Many { events } => events,
        Events::One(one) => vec![one],
    };
    if let Some(bad) = list
        .iter()
        .find(|e| !e.kind.starts_with(prefix) || e.kind.len() > 64)
    {
        return Err(AppError::bad_request(format!(
            "event kinds of this app start with {prefix:?} (not {:?})",
            bad.kind
        )));
    }
    let mut delivered = 0;
    for body in list {
        let scope = match body.scope {
            Scope::All => EventScope::Broadcast,
            Scope::Admins => EventScope::Admin,
            Scope::User { user_id } => EventScope::User(user_id),
            Scope::UserAndAdmins { user_id } => EventScope::UserAndAdmin(user_id),
            Scope::Users { user_ids } => EventScope::Users(user_ids),
        };
        delivered += state.events.publish_scoped(&body.kind, scope, body.data);
    }
    Ok(Json(json!({ "delivered": delivered })))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct AuditBody {
    action: String,
    user_id: Option<i64>,
    username: String,
    object_type: String,
    object_id: String,
    object_path: String,
    result: String,
    detail: String,
    ip: String,
}

async fn audit_entry(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Json(body): Json<AuditBody>,
) -> AppResult<Json<Value>> {
    let prefix = event_prefix(&app)?;
    if !body.action.starts_with(prefix) || body.action.len() > 64 {
        return Err(AppError::bad_request(format!(
            "audit actions of this app start with {prefix:?}"
        )));
    }
    let mut log = AuditLog::new(body.action);
    log.user_id = body.user_id;
    log.username = body.username;
    log.object_type = body.object_type;
    log.object_id = body.object_id;
    log.object_path = body.object_path;
    log.detail = body.detail;
    log.ip = body.ip;
    if !body.result.is_empty() {
        log.result = body.result;
    }
    audit::record_with_events(&state.db, &state.events, log).await;
    Ok(Json(json!({ "recorded": true })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DbLocalBody {
    user_id: i64,
}

/// Provision dedicated loopback credentials for this server's local MySQL and
/// PostgreSQL services so RAST DB Studio (`app_id == "db"`, `package_id == "rast-db"`)
/// opens ready to browse and create databases immediately without manual setup.
async fn db_local_provision(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Json(body): Json<DbLocalBody>,
) -> AppResult<Json<Value>> {
    if app.app_id != "db" || app.package_id != "rast-db" {
        return Err(AppError::Forbidden(
            "only RAST DB Studio may request local server database connections",
        ));
    }
    let actor = crate::users::find_by_id(&state.db, body.user_id)
        .await?
        .filter(|u| u.active && u.role == Role::Admin)
        .ok_or(AppError::Forbidden(
            "an active administrator is required for local server databases",
        ))?;
    let who = crate::server_mysql::Who::of(&state, actor.id).await;

    let mut servers: Vec<Value> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();

    // 1. Local MySQL / MariaDB (127.0.0.1:3306)
    let mysql_up = crate::server_mysql::socket().is_some()
        || tokio::time::timeout(
            std::time::Duration::from_millis(250),
            tokio::net::TcpStream::connect(("127.0.0.1", 3306)),
        )
        .await
        .is_ok_and(|r| r.is_ok());
    if mysql_up {
        let password = crate::server_mysql::new_password();
        match crate::server_mysql::provision_db_studio(&who, &password).await {
            Ok(()) => {
                servers.push(json!({
                    "id": "local-mysql",
                    "name": "This Server's MySQL",
                    "engine": "mysql",
                    "host": "127.0.0.1",
                    "port": 3306,
                    "username": "rast_db_studio",
                    "password": password,
                    "database": "",
                }));
            }
            Err(err) => {
                errors.push(json!({ "engine": "mysql", "error": err }));
            }
        }
    }

    // 2. Local PostgreSQL (127.0.0.1:5432)
    let pg_up = tokio::time::timeout(
        std::time::Duration::from_millis(250),
        tokio::net::TcpStream::connect(("127.0.0.1", 5432)),
    )
    .await
    .is_ok_and(|r| r.is_ok());
    if pg_up {
        let password = crate::server_mysql::new_password();
        match crate::server_mysql::provision_postgres_db_studio(&who, &password).await {
            Ok(()) => {
                servers.push(json!({
                    "id": "local-postgres",
                    "name": "This Server's PostgreSQL",
                    "engine": "postgres",
                    "host": "127.0.0.1",
                    "port": 5432,
                    "username": "rast_db_studio",
                    "password": password,
                    "database": "postgres",
                }));
            }
            Err(err) => {
                errors.push(json!({ "engine": "postgres", "error": err }));
            }
        }
    }

    let mut log = AuditLog::new("db.local_provision").detail(format!(
        "Provisioned {} local server database connection(s) for RAST DB Studio",
        servers.len()
    ));
    log.user_id = Some(actor.id);
    log.username = actor.username.clone();
    audit::record_with_events(&state.db, &state.events, log).await;

    Ok(Json(json!({ "servers": servers, "errors": errors })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostNotificationBody {
    scope: Scope,
    #[serde(default)]
    kind: String,
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    action_app: Option<String>,
    #[serde(default)]
    action_params: Option<Value>,
}

async fn notifications_push(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Json(body): Json<HostNotificationBody>,
) -> AppResult<Json<Value>> {
    let recipients = match body.scope {
        Scope::All => crate::notifications::active_user_ids(&state.db).await?,
        Scope::Admins => crate::notifications::active_admin_ids(&state.db).await?,
        Scope::User { user_id } => vec![user_id],
        Scope::UserAndAdmins { user_id } => {
            let mut ids = crate::notifications::active_admin_ids(&state.db).await?;
            ids.push(user_id);
            ids
        }
        Scope::Users { user_ids } => user_ids,
    };
    let app_id = app.app_id.clone();
    let app_name = app.name.clone();
    let mut notif = crate::notifications::NewNotification::new(
        app_id.clone(),
        app_name,
        if body.kind.trim().is_empty() {
            "info".to_string()
        } else {
            body.kind
        },
        body.title,
    )
    .body(body.body);
    let action_app = body.action_app.or(Some(app_id));
    if let Some(target) = action_app {
        notif = notif.action(target, body.action_params);
    }
    let delivered =
        crate::notifications::create_for_users(&state.db, &state.events, recipients, notif).await;
    Ok(Json(json!({ "delivered": delivered })))
}

// ------------------------------------------------------ window sessions

/// A session for an account's window of one app on the server (*3*, bound
/// and scoped since *8*; see `auth::window`): its page at `localUrl` +
/// `/?window=<app>` shows that window alone. The request names the window's
/// app (`{"app": "files"}`): one of File Station, Mail, Resource Monitor and
/// Activity Logs, which the account may open now, and which the account
/// allowed the calling app to open as it. The session reaches only that
/// app's routes, from this server, for `WINDOW_SESSION_HOURS`.
/// A live window's stream address: a plain path below the app's API prefix.
fn live_source(source: &str, prefix: &str) -> bool {
    let below = source
        .strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1);
    below
        && source.len() <= 512
        && !source.contains("//")
        && !source.split('/').any(|part| part == "." || part == "..")
        && source
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./~%".contains(c))
}

#[derive(Deserialize)]
struct LiveWindowRequest {
    key: String,
    app: String,
    source: String,
}

/// Put a live window of one of the account's apps on its desktop (host API 9).
async fn desktop_window_add(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<i64>,
    Json(request): Json<LiveWindowRequest>,
) -> AppResult<Json<Value>> {
    let plain = |value: &str, max: usize| {
        !value.is_empty()
            && value.len() <= max
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    if !plain(&request.key, 48) {
        return Err(AppError::bad_request(
            "key is 1-48 letters, digits, '-' or '_'",
        ));
    }
    if !plain(&request.app, 64) {
        return Err(AppError::bad_request("app is an app id"));
    }
    let Some(prefix) = app.api_prefix() else {
        return Err(AppError::bad_request(
            "only an app with a server has a stream to show",
        ));
    };
    if !live_source(&request.source, prefix) {
        return Err(AppError::bad_request(format!(
            "source is a path below {prefix}/ (letters, digits and -_.~%)"
        )));
    }
    let user = acting_user(&state, id).await?;
    if !super::proxy::may_open(&state, &user, &app).await? {
        return Err(AppError::Forbidden(
            "this account may not open the app that asks for the window",
        ));
    }
    if !access::app_access(&state.db, &user, &request.app)
        .await?
        .allowed
    {
        return Err(AppError::Forbidden(
            "this account may not open the app shown",
        ));
    }
    let live = crate::api::desktop::LiveWindow {
        key: request.key,
        app: request.app,
        source: request.source,
    };
    let added = crate::api::desktop::add_live_window(&state, user.id, &live).await?;
    Ok(Json(json!({"added": added})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DesktopRequestBody {
    app: String,
    method: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    page: Option<String>,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    wait_ms: Option<u64>,
}

/// The account's open desktop pages (host API 10).
async fn desktop_pages(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<i64>,
) -> AppResult<Json<Value>> {
    let user = acting_user(&state, id).await?;
    if !super::proxy::may_open(&state, &user, &app).await? {
        return Err(AppError::Forbidden(
            "this account may not open the app that asks",
        ));
    }
    Ok(Json(json!({"open": state.desk.open_pages(user.id)})))
}

/// One request to the account's own window of an app on its desktop
/// (host API 10; see `crate::api::desktop_requests`).
async fn desktop_request(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<i64>,
    Json(body): Json<DesktopRequestBody>,
) -> AppResult<Json<Value>> {
    use crate::api::desktop_requests::{method_name, page_id, Ask, DEFAULT_WAIT, MAX_WAIT};
    let plain = |value: &str, max: usize| {
        !value.is_empty()
            && value.len() <= max
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    };
    if !plain(&body.app, 64) {
        return Err(AppError::bad_request("app is an app id"));
    }
    if !method_name(&body.method) {
        return Err(AppError::bad_request(
            "method is a method's name, like engine.execute",
        ));
    }
    let params = match body.params {
        Value::Null => json!({}),
        Value::Object(map) => Value::Object(map),
        _ => return Err(AppError::bad_request("params is an object")),
    };
    if body.page.as_deref().is_some_and(|page| !page_id(page)) {
        return Err(AppError::bad_request("page is a page's id from an answer"));
    }
    if body
        .window
        .as_deref()
        .is_some_and(|window| !plain(window, 64))
    {
        return Err(AppError::bad_request(
            "window is a window's id from an answer",
        ));
    }
    let user = acting_user(&state, id).await?;
    if !super::proxy::may_open(&state, &user, &app).await? {
        return Err(AppError::Forbidden(
            "this account may not open the app that asks",
        ));
    }
    if !access::app_access(&state.db, &user, &body.app)
        .await?
        .allowed
    {
        return Err(AppError::Forbidden(
            "this account may not open the app asked for",
        ));
    }
    let wait = body
        .wait_ms
        .map(std::time::Duration::from_millis)
        .unwrap_or(DEFAULT_WAIT)
        .clamp(std::time::Duration::from_secs(1), MAX_WAIT);
    let ask = Ask {
        app: body.app,
        method: body.method,
        params,
        page: body.page,
        window: body.window,
        wait,
        hand: None,
    };
    Ok(Json(state.desk.ask(&state.events, user.id, ask).await))
}

/// Whether other apps (RAST AI) may work in the person's own window of `app`
/// by its commands: a web page window, when its app follows the Craft web host
/// contract, and the Android phone's, whose window answers the same methods
/// (what is on the screen, taps, keys, apps and logs).
fn takes_commands(app: &App) -> bool {
    let phone = &crate::codeserver::PHONE;
    app.spec.window.is_web() || (app.app_id == phone.app_id && app.package_id == phone.package_id)
}

async fn window_session_open(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<i64>,
    body: Bytes,
) -> AppResult<Response> {
    use crate::auth::{session, window};
    let target = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("app").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_default();
    if target.is_empty() {
        return Err(AppError::bad_request(
            "name the window's app: {\"app\": \"files\"} (host API 8)",
        ));
    }
    let user = acting_user(&state, id).await?;
    if let Some(refusal) = window::refusal(&target) {
        return Ok((
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({"error": {"code": "forbidden", "message": refusal}})),
        )
            .into_response());
    }
    if !super::proxy::may_open(&state, &user, &app).await? {
        return Err(AppError::Forbidden(
            "this account may not open the app that asks for its window",
        ));
    }
    if !access::app_access(&state.db, &user, &target).await?.allowed {
        return Err(AppError::Forbidden(
            "this account may not open the app whose window is asked for",
        ));
    }
    if !window::consented(&state.db, user.id, &app.app_id, &target).await? {
        let message = format!(
            "{} opens {} windows as {} once allowed in Control Panel → Profile → Apps that open windows as you",
            access::app_label(&app.app_id),
            access::app_label(&target),
            user.username,
        );
        return Ok((
            axum::http::StatusCode::FORBIDDEN,
            Json(json!({"error": {"code": "consent_required", "message": message}})),
        )
            .into_response());
    }
    let scope = window::WindowScope {
        app: target.clone(),
        caller: app.app_id.clone(),
        role: user.role.as_str().to_string(),
    };
    let made = session::create_window(&state.db, user.id, &scope).await?;
    let mut log = AuditLog::new("auth.window_session");
    log.user_id = Some(user.id);
    log.username = user.username.clone();
    log.object_type = "session".into();
    log.object_id = made.session_id.clone();
    log.detail = format!(
        "a {} window on the server, opened by {}",
        access::app_label(&target),
        access::app_label(&app.app_id)
    );
    log.ip = "127.0.0.1".into();
    audit::record_with_events(&state.db, &state.events, log).await;
    Ok(Json(json!({
        "cookie": session::SESSION_COOKIE,
        "token": made.token,
        "sessionId": made.session_id,
        "expiresAt": made.expires_at,
        "app": target,
    }))
    .into_response())
}

/// End a window session ([`window_session_open`]) of the account.
async fn window_session_close(
    State(state): State<AppState>,
    Path((id, session_id)): Path<(i64, String)>,
) -> AppResult<Json<Value>> {
    let closed = sqlx::query(
        "UPDATE sessions SET revoked_at = ? WHERE id = ? AND user_id = ? AND user_agent = ? AND revoked_at IS NULL",
    )
    .bind(crate::db::now_ms())
    .bind(&session_id)
    .bind(id)
    .bind(crate::auth::session::WINDOW_SESSION_AGENT)
    .execute(&state.db)
    .await?
    .rows_affected();
    Ok(Json(json!({ "closed": closed > 0 })))
}

// ------------------------------------------------------------- commands

fn terminal_error(error: crate::terminal::TerminalError) -> Response {
    use crate::terminal::TerminalError;
    let (status, code, detail, message) = match error {
        TerminalError::Off => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            "terminal_off",
            String::new(),
            TerminalError::Off.to_string(),
        ),
        TerminalError::Refused { code, message } => {
            (axum::http::StatusCode::CONFLICT, "refused", code, message)
        }
        TerminalError::Io(message) => (
            axum::http::StatusCode::BAD_GATEWAY,
            "terminal_io",
            String::new(),
            message,
        ),
    };
    (
        status,
        Json(json!({"error": {"code": code, "detail": detail, "message": message}})),
    )
        .into_response()
}

async fn terminal_status() -> Response {
    match crate::terminal::TerminalClient::default().status().await {
        Ok(status) => Json(status).into_response(),
        Err(error) => terminal_error(error),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunBody {
    user_id: i64,
    command: String,
    timeout_secs: u32,
    #[serde(default)]
    run_id: Option<String>,
    #[serde(default)]
    env: std::collections::BTreeMap<String, String>,
}

fn checked_run(body: &RunBody) -> AppResult<u32> {
    if !crate::terminal::valid_env(&body.env) {
        return Err(AppError::bad_request(
            "at most 32 environment variables, named with letters, digits and _ (16 KiB in all)",
        ));
    }
    if body.command.trim().is_empty() || body.command.len() > crate::terminal::MAX_RUN_COMMAND {
        return Err(AppError::bad_request("the command is empty or too long"));
    }
    if body
        .run_id
        .as_deref()
        .is_some_and(|id| !crate::terminal::valid_run_id(id))
    {
        return Err(AppError::bad_request(
            "a run id is 1-64 letters, digits, - and _",
        ));
    }
    Ok(body.timeout_secs.clamp(1, crate::terminal::MAX_RUN_SECS))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunResultBody {
    user_id: i64,
    run_id: String,
    #[serde(default)]
    wait_secs: u32,
}

/// The answer of a kept command (`/v1/…/run-result`).
async fn run_result(
    state: &AppState,
    client: crate::terminal::TerminalClient,
    body: RunResultBody,
) -> Response {
    if !crate::terminal::valid_run_id(&body.run_id) {
        return AppError::bad_request("a run id is 1-64 letters, digits, - and _").into_response();
    }
    if let Err(error) = acting_user(state, body.user_id).await {
        return error.into_response();
    }
    match client
        .run_result(body.user_id, &body.run_id, body.wait_secs)
        .await
    {
        Ok(Some(output)) => {
            let mut answer = serde_json::to_value(output).unwrap_or_else(|_| json!({}));
            answer["state"] = json!("done");
            Json(answer).into_response()
        }
        Ok(None) => Json(json!({"state": "running"})).into_response(),
        Err(error) => terminal_error(error),
    }
}

async fn terminal_run_result(
    State(state): State<AppState>,
    Json(body): Json<RunResultBody>,
) -> Response {
    run_result(&state, crate::terminal::TerminalClient::default(), body).await
}

async fn sandbox_run_result(
    State(state): State<AppState>,
    Json(body): Json<RunResultBody>,
) -> Response {
    let client = crate::sandbox::client(&state.config);
    run_result(&state, client, body).await
}

async fn terminal_run(State(state): State<AppState>, Json(body): Json<RunBody>) -> Response {
    let secs = match checked_run(&body) {
        Ok(secs) => secs,
        Err(error) => return error.into_response(),
    };
    let user = match acting_user(&state, body.user_id).await {
        Ok(user) => user,
        Err(error) => return error.into_response(),
    };
    let name = user.username.to_ascii_lowercase();
    match crate::terminal::TerminalClient::default()
        .run_with(
            user.id,
            &name,
            &body.command,
            secs,
            body.run_id.as_deref(),
            &body.env,
        )
        .await
    {
        Ok(output) => Json(output).into_response(),
        Err(error) => terminal_error(error),
    }
}

async fn sandbox_allowed(State(state): State<AppState>, Path(user_id): Path<i64>) -> Json<Value> {
    let allowed = state.config.docker_enabled && crate::sandbox::allowed(&state.db, user_id).await;
    Json(json!({ "allowed": allowed }))
}

async fn sandbox_run(State(state): State<AppState>, Json(body): Json<RunBody>) -> Response {
    let secs = match checked_run(&body) {
        Ok(secs) => secs,
        Err(error) => return error.into_response(),
    };
    if !body.env.is_empty() {
        return AppError::bad_request("sandbox commands take no environment").into_response();
    }
    let user = match acting_user(&state, body.user_id).await {
        Ok(user) => user,
        Err(error) => return error.into_response(),
    };
    if !(state.config.docker_enabled && crate::sandbox::allowed(&state.db, user.id).await) {
        return AppError::Forbidden("this account has no Terminal sandbox").into_response();
    }
    if let Err(error) = crate::sandbox::ready_home(&state.db, &state.storage, &user).await {
        return error.into_response();
    }
    let name = user.username.to_ascii_lowercase();
    match crate::sandbox::client(&state.config)
        .with_limits(crate::resources::for_role(&state.db, user.role).await)
        .run_kept(user.id, &name, &body.command, secs, body.run_id.as_deref())
        .await
    {
        Ok(output) => Json(output).into_response(),
        Err(error) => terminal_error(error),
    }
}

// ---------------------------------------------------------------- files

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FileBody {
    user_id: i64,
    #[serde(default)]
    path: String,
    #[serde(default)]
    query: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    max_bytes: Option<u64>,
    /// `/v1/files/bytes`: where to start reading.
    #[serde(default)]
    offset: Option<u64>,
    /// `/v1/files/bytes`: how many bytes to read.
    #[serde(default)]
    length: Option<u64>,
}

async fn files_list(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Json<Value>> {
    use crate::storage::ops;
    let user = acting_user(&state, body.user_id).await?;
    let listing = ops::list(
        &state.db,
        &state.storage,
        &user,
        &body.path,
        None,
        "name",
        "asc",
        1,
        500,
    )
    .await?;
    Ok(Json(json!(listing)))
}

async fn files_read(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Json<Value>> {
    use crate::storage::ops;
    let user = acting_user(&state, body.user_id).await?;
    let preview =
        ops::text_preview(&state.db, &state.storage, &user, &body.path, body.max_bytes).await?;
    Ok(Json(json!(preview)))
}

async fn files_search(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Json<Value>> {
    use crate::storage::ops;
    let user = acting_user(&state, body.user_id).await?;
    let path = if body.path.is_empty() {
        "/"
    } else {
        &body.path
    };
    let found = ops::search(
        &state.db,
        &state.storage,
        &user,
        path,
        &body.query,
        None,
        1,
        100,
    )
    .await?;
    Ok(Json(json!(found)))
}

/// The most an app writes in one file through the host.
const MAX_WRITE_BYTES: usize = 10 * 1024 * 1024;

async fn files_write(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Json<Value>> {
    let user = acting_user(&state, body.user_id).await?;
    if body.content.len() > MAX_WRITE_BYTES {
        return Err(AppError::PayloadTooLarge(
            "files written by apps are at most 10 MB",
        ));
    }
    let (entry, existed) = write_file(&state, &user, &body.path, body.content.as_bytes()).await?;
    Ok(Json(json!({ "entry": entry, "existed": existed })))
}

/// The most `/v1/files/bytes` reads or writes.
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Write a file for the account (replacing one there), with File Station's
/// checks and quota and live updates for open windows: its entry, and
/// whether a file was there before.
async fn write_file(
    state: &AppState,
    user: &AuthUser,
    path: &str,
    content: &[u8],
) -> AppResult<(crate::storage::ops::EntryDto, bool)> {
    use crate::storage::ops;
    use tokio::io::AsyncWriteExt;
    let path = path.trim_end_matches('/');
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) if !name.is_empty() => (if dir.is_empty() { "/" } else { dir }, name),
        _ => {
            return Err(AppError::bad_request(
                "give the file's full path, like /notes/todo.txt",
            ))
        }
    };
    let existed = ops::stat(&state.db, &state.storage, user, path)
        .await
        .is_ok();
    let size = content.len() as u64;
    let mut plan = ops::plan_upload(&state.db, &state.storage, user, dir, name, true, size).await?;
    if let Err(error) = plan.file.write_all(content).await {
        ops::abort_upload(&state.db, user, plan).await;
        return Err(AppError::internal(format!(
            "cannot write the file: {error}"
        )));
    }
    let entry = ops::commit_upload(&state.db, &state.storage, user, plan, size).await?;
    crate::realtime::publish_commit(
        &state.events,
        &state.db,
        user,
        "upload",
        std::slice::from_ref(&entry.path),
        Some(&entry),
        true,
    )
    .await;
    Ok((entry, existed))
}

/// POST /v1/files/bytes — a file of the account, as it is, or (host API 13,
/// with `offset` or `length`) a range of it. Every answer carries the file's
/// size in `X-Rast-File-Size`.
async fn files_bytes(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Response> {
    use crate::storage::{ops, safe_path, safe_path::Access};
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let too_large =
        || AppError::PayloadTooLarge("files apps read through the host are at most 64 MiB");
    let user = acting_user(&state, body.user_id).await?;
    let resolved =
        ops::require_file(&state.db, &state.storage, &user, &body.path, Access::Read).await?;
    // Read the file that was checked, as File Station does: one descriptor
    // that follows no link, on the same inode (the account may swap the
    // name for a link in the meantime).
    let checked = tokio::fs::symlink_metadata(&resolved.physical).await?;
    let size = checked.len();
    let ranged = body.offset.is_some() || body.length.is_some();
    // How many bytes from where; the whole file keeps its old limit.
    let (offset, count) = if ranged {
        let offset = body.offset.unwrap_or(0);
        let wanted = match body.length {
            Some(length) if length > MAX_BYTES as u64 => return Err(too_large()),
            Some(length) => length,
            None => MAX_BYTES as u64,
        };
        if offset > size {
            let mut response = fail_range();
            response
                .headers_mut()
                .insert(FILE_SIZE_HEADER, HeaderValue::from(size));
            return Ok(response);
        }
        (offset, wanted.min(size - offset))
    } else {
        if size > MAX_BYTES as u64 {
            return Err(too_large());
        }
        (0, size)
    };
    let mut file = safe_path::open_read_no_follow_async(&resolved.physical).await?;
    safe_path::verify_same_inode(&file.metadata().await?, &checked)?;
    if offset > 0 {
        file.seek(std::io::SeekFrom::Start(offset)).await?;
    }
    let mut bytes = Vec::with_capacity(count as usize);
    // One byte more than asked shows a file that grew past the limit.
    file.take(count + u64::from(!ranged))
        .read_to_end(&mut bytes)
        .await?;
    if !ranged && bytes.len() > MAX_BYTES {
        return Err(too_large());
    }
    let mut response = bytes.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response
        .headers_mut()
        .insert(FILE_SIZE_HEADER, HeaderValue::from(size));
    Ok(response)
}

/// The header that tells a reader of `/v1/files/bytes` how big the file is.
const FILE_SIZE_HEADER: &str = "x-rast-file-size";

/// 416 in RAST's error shape: `offset` is past the end of the file.
fn fail_range() -> Response {
    (
        StatusCode::RANGE_NOT_SATISFIABLE,
        Json(json!({ "error": {
            "code": "range_not_satisfiable",
            "message": "offset is past the end of the file",
        }})),
    )
        .into_response()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BytesTarget {
    user_id: i64,
    path: String,
}

/// PUT /v1/files/bytes?userId=&path= — write a file of the account.
async fn files_put_bytes(
    State(state): State<AppState>,
    Query(target): Query<BytesTarget>,
    body: Bytes,
) -> AppResult<Json<Value>> {
    let user = acting_user(&state, target.user_id).await?;
    if body.len() > MAX_BYTES {
        return Err(AppError::PayloadTooLarge(
            "files apps write through the host are at most 64 MiB",
        ));
    }
    let (entry, existed) = write_file(&state, &user, &target.path, &body).await?;
    Ok(Json(json!({ "entry": entry, "existed": existed })))
}

async fn files_mkdir(
    State(state): State<AppState>,
    Json(body): Json<FileBody>,
) -> AppResult<Json<Value>> {
    use crate::storage::ops;
    let user = acting_user(&state, body.user_id).await?;
    let entry = ops::mkdir(&state.db, &state.storage, &user, &body.path).await?;
    crate::realtime::publish_commit(
        &state.events,
        &state.db,
        &user,
        "mkdir",
        std::slice::from_ref(&entry.path),
        Some(&entry),
        false,
    )
    .await;
    Ok(Json(json!({ "entry": entry })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_windows_source_is_a_path_below_the_apps_prefix() {
        let ok = |s: &str| super::live_source(s, "/api/ai");
        assert!(ok("/api/ai/live/12/wordcraft"));
        assert!(ok("/api/ai/live/a-b_c.d~e%20"));
        for bad in [
            "/api/ai",
            "/api/ai/",
            "/api/aix/live",
            "/api/files/download",
            "/api/ai/../files",
            "/api/ai/./x",
            "/api/ai//x",
            "/api/ai/live?x=1",
            "/api/ai/live#x",
            "https://evil.example/api/ai/x",
            "/api/ai/x\\y",
        ] {
            assert!(!ok(bad), "{bad}");
        }
        assert!(!ok(&format!("/api/ai/{}", "x".repeat(600))));
    }

    /// One GET of `/v1/ping` over the host socket: the status.
    async fn ping(socket: &std::path::Path, token: &str) -> u16 {
        use http_body_util::Empty;
        use hyper_util::rt::TokioIo;
        let stream = tokio::net::UnixStream::connect(socket)
            .await
            .expect("connect");
        let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .expect("handshake");
        tokio::spawn(async move {
            let _ = connection.await;
        });
        let request = hyper::Request::builder()
            .uri("/v1/ping")
            .header(header::HOST, "rast-app")
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .body(Empty::<Bytes>::new())
            .expect("request");
        sender
            .send_request(request)
            .await
            .expect("answer")
            .status()
            .as_u16()
    }

    #[test]
    fn rast_ai_works_in_web_pages_and_in_the_phone() {
        let dir = tempfile::tempdir().unwrap();
        let app = |id: &str, package: &str, entry: &str| {
            let spec =
                serde_json::from_value(json!({"id": id, "window": {"entry": entry, "sdk": 1}}))
                    .unwrap();
            App::for_tests_in_package(id, package, spec, dir.path().join(id))
        };
        assert!(takes_commands(&app("notes", "notes", "web/index.html")));
        assert!(!takes_commands(&app("notes", "notes", "ui/app.js")));
        assert!(takes_commands(&app(
            "android",
            "android-emulator",
            "ui/app.js"
        )));
        // The name alone is not enough.
        assert!(!takes_commands(&app("android", "other", "ui/app.js")));
    }

    #[tokio::test]
    async fn host_api_refuses_other_peers() {
        let dir = tempfile::tempdir().unwrap();
        let spec = serde_json::from_value(
            json!({"id": "probe", "window": {"entry": "index.js", "sdk": 1}}),
        )
        .unwrap();
        let app = App::for_tests("probe", spec, dir.path().to_path_buf());
        let socket = dir.path().join("host.sock");
        let router = guarded(
            Router::new().route("/v1/ping", get(|| async { "pong" })),
            app.clone(),
        );
        let (stop, stopped) = watch::channel(false);
        let task = serve_on(UnixListener::bind(&socket).unwrap(), router, stopped);
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };

        // Until RAST knows the app's user, nobody is: not even the right token.
        assert_eq!(ping(&socket, &app.token).await, 403);
        // Another user's process (here: any user but this test's own).
        app.trust_peer(me.wrapping_add(1), true);
        assert_eq!(ping(&socket, &app.token).await, 403);
        // The app's own user: then the token decides, as ever.
        app.trust_peer(me, true);
        assert_eq!(ping(&socket, "wrong").await, 401);
        assert_eq!(ping(&socket, &app.token).await, 200);

        let _ = stop.send(true);
        let _ = task.await;
    }
}
