//! Requests for an app: its API (forwarded to its server over
//! `app.sock`), its window files, and the list of app windows the desktop
//! adds to its own apps.
//!
//! A forwarded request has already passed RAST's sign-in, CSRF and app
//! access checks (the protected router's layers). It reaches the app without
//! cookies or `Authorization`, with `X-Rast-*` headers RAST sets itself:
//! `X-Rast-Token` (the app's secret), `X-Rast-User` (JSON: `id`, `username`,
//! `displayName`, `role`, `admin`) and `X-Rast-Client-Ip`.

use std::{path::Component, sync::atomic::Ordering, sync::Arc, time::Duration};

use axum::{
    body::Body,
    extract::{Path, Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue},
    response::{IntoResponse, Response},
    Json,
};
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use tokio::net::UnixStream;

use super::{site, App};
use crate::{
    access,
    auth::{AuthUser, ClientIp},
    encoding::{self, Encoding},
    error::{AppError, AppResult},
    state::AppState,
};

/// Headers never passed between the browser and an app.
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
];

/// Any `/api/<segment>/…` RAST itself does not answer: an app's API, or 404.
pub async fn forward(
    State(state): State<AppState>,
    user: AuthUser,
    ClientIp(ip): ClientIp,
    request: Request,
) -> Response {
    let path = request.uri().path().to_string();
    let Some(app) = state.apps.for_path(&path) else {
        return AppError::NotFound("not found").into_response();
    };
    to_app(&state, &app, &user, ip, request).await
}

/// Routes mounted beside RAST's own (RAST AI's `/api/ai` in its tests, see
/// [`crate::api::router_with`]) hand their requests to the app package
/// that serves the same paths while it runs; otherwise they answer them.
pub async fn hand_to_app(
    State(state): State<AppState>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    let app = state.apps.for_path(request.uri().path());
    let user = request.extensions().get::<AuthUser>().cloned();
    let ip = request
        .extensions()
        .get::<ClientIp>()
        .map(|ip| ip.0)
        .unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    match (app, user) {
        (Some(app), Some(user)) => to_app(&state, &app, &user, ip, request).await,
        _ => next.run(request).await,
    }
}

async fn to_app(
    state: &AppState,
    app: &Arc<App>,
    user: &AuthUser,
    ip: std::net::IpAddr,
    request: Request,
) -> Response {
    // The same rules as for its window (RAST's access layer has already
    // applied read-only grants to the apps it knows by path).
    match may_open(state, user, app).await {
        Ok(true) => {}
        Ok(false) => return AppError::Forbidden("access denied").into_response(),
        Err(error) => return error.into_response(),
    }
    // A WebSocket upgrade to one of the paths the app's signed manifest
    // lists in `webSockets` is passed through (host API 12). Every other
    // request, WebSocket upgrades to other paths included, goes on as plain
    // HTTP below: `HOP_BY_HOP` drops `Upgrade` and `Connection`.
    if super::ws::is_pass_through(app, &request) {
        return super::ws::open(state, app, user, ip, request).await;
    }
    match send(app, user, &ip.to_string(), request).await {
        Ok(response) => response,
        Err(error) => error.into_response(),
    }
}

/// Ask the root helper once to open the app's socket to the `rast` group
/// (package versions that chmod it 0600; `docs/PACKAGE-USERS.md` §4.4).
/// Whether it asked now.
async fn open_socket_once(app: &App) -> bool {
    if !app.helper_opens_socket() || app.socket_opened.swap(true, Ordering::SeqCst) {
        return false;
    }
    let Ok(id) = crate::terminal::AppId::new(app.app_id.clone()) else {
        return false;
    };
    if let Err(error) = app
        .helper
        .app(crate::terminal::AppAction::OpenSocket { app: id })
        .await
    {
        tracing::warn!(app = %app.app_id, %error, "cannot open the app's socket to RAST");
    }
    true
}

/// Whether the process on the other end of `stream` is the app's user.
fn is_the_apps_user(app: &App, stream: &UnixStream) -> bool {
    match (stream.peer_cred(), app.peer_uid()) {
        (Ok(peer), Some(uid)) => peer.uid() == uid,
        _ => false,
    }
}

/// A server that is starting gets 15 seconds to open its socket.
const TRIES: u32 = 100;
const BETWEEN_TRIES: Duration = Duration::from_millis(if cfg!(test) { 10 } else { 150 });
/// One that keeps ending, once a request waited all that time for nothing,
/// gets this many tries. Its window asks again by itself, and a browser has
/// six connections for all of RAST: requests that wait take them all.
const TRIES_WHILE_FAILING: u32 = 5;

pub(crate) async fn connect(app: &App) -> AppResult<UnixStream> {
    let mut last = None;
    for tried in 1..=TRIES {
        match UnixStream::connect(app.app_socket()).await {
            // Nothing is written before the peer is known: a socket another
            // user put in the package's place gets nothing from RAST.
            Ok(stream) if is_the_apps_user(app, &stream) => {
                app.waited_in_vain.store(false, Ordering::Relaxed);
                return Ok(stream);
            }
            Ok(_) => {
                tracing::warn!(app = %app.app_id, "the app's socket is not the app user's; not used");
                return Err(AppError::unavailable(format!(
                    "{} is not answering as itself; try again in a moment",
                    app.name
                )));
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
                // A package that chmod'ed its socket 0600: the helper opens
                // it once, then the next try goes through.
                let asked = open_socket_once(app).await;
                last = Some(error);
                if asked {
                    continue;
                }
            }
            Err(error) => last = Some(error),
        }
        let state = app.status().state;
        if state == "stopped" || state == "none" {
            break;
        }
        if tried == TRIES {
            app.waited_in_vain.store(true, Ordering::Relaxed);
        } else if tried >= TRIES_WHILE_FAILING
            && state == "restarting"
            && app.waited_in_vain.load(Ordering::Relaxed)
        {
            break;
        }
        tokio::time::sleep(BETWEEN_TRIES).await;
    }
    tracing::warn!(app = %app.app_id, error = ?last, "the app is not answering");
    Err(AppError::unavailable(format!(
        "{} is starting or stopped; try again in a moment",
        app.name
    )))
}

async fn send(app: &App, user: &AuthUser, ip: &str, request: Request) -> AppResult<Response> {
    let stream = connect(app).await?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| AppError::unavailable(format!("cannot reach {}: {e}", app.name)))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let (parts, body) = request.into_parts();
    let target = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str().to_string())
        .unwrap_or_else(|| "/".into());
    let mut builder = hyper::Request::builder()
        .method(parts.method)
        .uri(target)
        .header(header::HOST, "rast-app");
    let headers = builder.headers_mut().expect("fresh request");
    copy_headers(&parts.headers, headers, true);
    insert_identity(headers, app, user, ip);
    let outgoing = builder
        .body(body)
        .map_err(|e| AppError::internal(format!("cannot forward the request: {e}")))?;
    let incoming = sender
        .send_request(outgoing)
        .await
        .map_err(|e| AppError::unavailable(format!("{} did not answer: {e}", app.name)))?;
    let (parts, body) = incoming.into_parts();
    let mut response = Response::new(Body::new(body));
    *response.status_mut() = parts.status;
    copy_headers(&parts.headers, response.headers_mut(), false);
    Ok(response)
}

/// The headers RAST sets on every request it passes to an app (the
/// pass-through's upgrade request included): the app's secret, the account
/// and the client's address.
pub(super) fn insert_identity(headers: &mut HeaderMap, app: &App, user: &AuthUser, ip: &str) {
    let identity = json!({
        "id": user.id,
        "username": user.username,
        "displayName": user.display_name,
        "role": user.acts_as(),
        "admin": user.is_admin(),
    });
    insert(headers, "x-rast-token", &app.token);
    insert(headers, "x-rast-user", &identity.to_string());
    insert(headers, "x-rast-client-ip", ip);
}

/// The same for somebody without an account (`super::guests`): the app hears
/// that it is a guest, and no account's name. `since`: when an administrator
/// allowed guests.
pub(super) fn insert_guest(headers: &mut HeaderMap, app: &App, ip: &str, since: i64) {
    insert(headers, "x-rast-token", &app.token);
    insert(headers, "x-rast-guest", "1");
    insert(headers, "x-rast-guests-since", &since.to_string());
    insert(headers, "x-rast-client-ip", ip);
}

fn insert(headers: &mut HeaderMap, name: &'static str, value: &str) {
    if let Ok(value) = HeaderValue::from_str(value) {
        headers.insert(HeaderName::from_static(name), value);
    }
}

/// Copy end-to-end headers. Towards the app: no cookies, no credentials and
/// no `X-Rast-*` a browser made up. Towards the browser: no cookies either.
fn copy_headers(from: &HeaderMap, to: &mut HeaderMap, towards_app: bool) {
    for (name, value) in from {
        let lower = name.as_str();
        if HOP_BY_HOP.contains(&lower) {
            continue;
        }
        if towards_app
            && (lower == "cookie" || lower == "authorization" || lower.starts_with("x-rast-"))
        {
            continue;
        }
        if !towards_app && lower == "set-cookie" {
            continue;
        }
        to.append(name.clone(), value.clone());
    }
}

/// What a web page window's files may do: run their own scripts and
/// WebAssembly in an opaque origin (`sandbox` without `allow-same-origin`,
/// also when opened in a tab of their own), so they reach neither the
/// session nor RAST's API, and keep no storage; they may reach the web
/// (as the same app would on the person's own computer).
const WEB_CSP: &str = "sandbox allow-scripts allow-forms allow-modals allow-popups allow-downloads allow-pointer-lock; \
default-src 'self'; \
script-src 'self' 'unsafe-inline' 'wasm-unsafe-eval' blob:; \
style-src 'self' 'unsafe-inline'; img-src 'self' data: blob: https:; font-src 'self' data:; \
media-src 'self' data: blob:; worker-src 'self' blob:; connect-src 'self' data: blob: https:; \
frame-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'self'";

/// RAST's script in a web page window's page (see `web_bridge.js`): it joins
/// the window to an app that follows the Craft web host contract, so the app
/// opens and saves the person's RAST files and answers other apps' requests.
const WEB_BRIDGE: &str = include_str!("web_bridge.js");
/// RAST's storage in a web page window's page (see `web_storage.js`): the
/// page's localStorage and IndexedDB, which the window keeps for the
/// account (`/api/webstorage`). It goes before the bridge.
const WEB_STORAGE: &str = include_str!("web_storage.js");
/// The size of a file that goes out compressed (`web-window.ts` reads it).
const WHOLE_SIZE: HeaderName = HeaderName::from_static("x-rast-size");
/// Largest page RAST adds its script to (a larger one is served as it is).
const MAX_BRIDGED_PAGE: u64 = 2 * 1024 * 1024;

/// The page with RAST's scripts in it, just before `</body>`: the page's
/// canvas is there by then, and its module scripts run only after the whole
/// document is read, so the page has its storage and the bridge's listeners
/// are in place before the app starts. The page's preloads of its own files
/// (`<link rel="preload" as="fetch">`, a Craft app's WebAssembly) go: the
/// bridge has the window fetch them from the browser's cache, which a frame
/// of no origin of its own never gets, so a preload would download them
/// again every time.
fn page_with_bridge(html: &str) -> String {
    let html = without_fetch_preloads(html);
    let script = format!("<script>{WEB_STORAGE}</script><script>{WEB_BRIDGE}</script>");
    match html.to_ascii_lowercase().rfind("</body>") {
        Some(at) => format!("{}{script}\n{}", &html[..at], &html[at..]),
        None => format!("{html}\n{script}\n"),
    }
}

/// `html` without its `<link rel="preload" as="fetch" …>` tags.
fn without_fetch_preloads(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut from = 0;
    while let Some(found) = lower[from..].find("<link") {
        let start = from + found;
        let Some(len) = lower[start..].find('>') else {
            break;
        };
        let end = start + len + 1;
        let tag = &lower[start..end];
        out.push_str(&html[from..start]);
        if !(attribute(tag, "rel") == Some("preload") && attribute(tag, "as") == Some("fetch")) {
            out.push_str(&html[start..end]);
        }
        from = end;
    }
    out.push_str(&html[from..]);
    out
}

/// The value of attribute `name` in a start `tag` (quoted or not).
fn attribute<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let pattern = format!("{name}=");
    tag.match_indices(&pattern).find_map(|(at, _)| {
        if !tag[..at].ends_with(char::is_whitespace) {
            return None;
        }
        let rest = &tag[at + pattern.len()..];
        match rest.chars().next()? {
            quote @ ('"' | '\'') => rest[1..].split(quote).next(),
            _ => rest.split(|c: char| c.is_whitespace() || c == '>').next(),
        }
    })
}

/// What a web page window's address key signs: the app's version, and the
/// bridge's generation, so a page browsers kept from before a change of
/// [`WEB_BRIDGE`] that matters is asked for again at a new address (its
/// files are cached for good under the old one).
fn web_key_message(app: &App) -> String {
    format!(
        "{}\n{}\n{}\nbridge 4",
        app.app_id, app.version, app.revision
    )
}

/// The secret part of a web page window's address: the same for a version's
/// files on this server, unguessable without the server's secret.
fn web_key(state: &AppState, app: &App) -> String {
    state
        .secrets
        .hmac_hex("app web files", web_key_message(app).as_bytes())
}

/// A web page window's page address on this server (None: the app's
/// window is not a web page).
pub(crate) fn web_page(state: &AppState, app: &App) -> Option<String> {
    let window = &app.spec.window;
    window
        .is_web()
        .then(|| web_page_path(&web_key(state, app), &window.entry))
}

/// `/api/appweb/{key}/{page}?control`: `?control` is the Craft web host
/// contract's opt-in for the page command API (craft-web-api), which puts
/// `window.<app>` on the page in the apps that wait for it (PdfCraft,
/// FigCraft; the others put it there always), so other apps (RAST AI) can
/// work in them through RAST's bridge. A page that knows no such flag
/// ignores it.
fn web_page_path(key: &str, entry: &str) -> String {
    let page = std::path::Path::new(entry)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("index.html");
    format!("/api/appweb/{key}/{page}?control")
}

/// The media type RAST serves an app's file as.
pub(super) fn media_type(file: &std::path::Path) -> &'static str {
    let ext = file
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "wasm" => "application/wasm",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// What the desktop needs to add an app window. `lastError` (the unit's last
/// journal lines) goes to administrators only.
pub fn window_view(state: &AppState, app: &App, admin: bool) -> Value {
    let base = format!(
        "/api/appfiles/{}/{}/{}/",
        app.app_id, app.version, app.revision
    );
    let window = &app.spec.window;
    json!({
        "appId": app.app_id,
        "packageId": app.package_id,
        "name": app.name,
        "description": app.description,
        "version": app.version,
        "icon": app.icon,
        "entry": format!("{base}{}", window.entry),
        "styles": window.styles.iter().map(|s| format!("{base}{s}")).collect::<Vec<_>>(),
        "sdk": window.sdk,
        "singleton": window.singleton,
        "adminOnly": window.admin_only,
        "defaultSize": window.default_size,
        "minSize": window.min_size,
        "opens": window.opens,
        "widgets": window.widgets,
        "webAppTabs": window.web_app_tabs,
        "web": web_page(state, app),
        "apiPrefix": app.api_prefix(),
        "server": server_view(app.status(), admin),
    })
}

/// A server's status as an account may see it: the journal lines in
/// `lastError` stay with administrators.
fn server_view(mut status: crate::apphost::ServerStatus, admin: bool) -> Value {
    if !admin {
        status.last_error = None;
    }
    json!(status)
}

/// GET /api/appfiles — the installed apps' windows (each account sees the
/// ones its access rules open; administrators all).
pub async fn windows(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let mut out = Vec::new();
    for app in state.apps.list() {
        if may_open(&state, &user, &app).await? {
            let mut window = window_view(&state, &app, user.is_admin());
            window["site"] = site::addresses(&state, &app).await;
            out.push(window);
        } else if app.app_id == crate::auth::visit::LETS_IN
            && user.visit.as_ref().is_some_and(|visit| visit.same)
        {
            // It is on the desktop they see, and works with the account only.
            let mut window = window_view(&state, &app, false);
            window["stays"] = json!(true);
            out.push(window);
        }
    }
    Ok(Json(json!({ "apps": out })))
}

/// GET /api/appweb/{key}/{*path} — a file of a web page window (the folder
/// of its page), under [`WEB_CSP`]. The key in the address comes only with
/// `/api/appfiles` (to accounts that may open the app); the page runs in an
/// opaque origin, so its own requests carry no session and the files are
/// served by the key alone. A version's files never change.
pub async fn web_files(
    State(state): State<AppState>,
    Path((key, path)): Path<(String, String)>,
    request_headers: HeaderMap,
) -> AppResult<Response> {
    let not_found = || AppError::NotFound("app file not found");
    let app = state
        .apps
        .list()
        .into_iter()
        .filter(|app| app.spec.window.is_web())
        .find(|app| {
            state
                .secrets
                .verify_hmac_hex("app web files", web_key_message(app).as_bytes(), &key)
        })
        .ok_or_else(not_found)?;
    let relative = std::path::Path::new(&path);
    if !relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(not_found());
    }
    let folder = std::path::Path::new(&app.spec.window.entry)
        .parent()
        .unwrap_or(std::path::Path::new(""));
    let root = tokio::fs::canonicalize(app.root.join(folder))
        .await
        .map_err(|_| not_found())?;
    let file = tokio::fs::canonicalize(root.join(relative))
        .await
        .map_err(|_| not_found())?;
    if !file.starts_with(&root) {
        return Err(not_found());
    }
    let meta = tokio::fs::metadata(&file).await.map_err(|_| not_found())?;
    if !meta.is_file() {
        return Err(not_found());
    }
    // The window's own page carries RAST's script, which changes with RAST
    // (not with the app): asked for again each time.
    let page = std::path::Path::new(&app.spec.window.entry)
        .file_name()
        .is_some_and(|name| relative.as_os_str() == name);
    let bridged = if page && meta.len() <= MAX_BRIDGED_PAGE {
        tokio::fs::read(&file)
            .await
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .map(|html| page_with_bridge(&html))
    } else {
        None
    };
    let (mut response, cache) = match bridged {
        Some(html) => (page_response(html, &request_headers), "no-cache"),
        None => (
            file_response(&state, &app, &file, &meta, &request_headers)
                .await
                .map_err(|_| not_found())?,
            "public, max-age=31536000, immutable",
        ),
    };
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(media_type(&file)),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(WEB_CSP),
    );
    // The page's origin is opaque: its scripts and WebAssembly load with CORS.
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("SAMEORIGIN"),
    );
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

pub(crate) async fn may_open(state: &AppState, user: &AuthUser, app: &App) -> AppResult<bool> {
    // (Also with an administrator's rights: some stay the account's own.)
    let visit = user.visit.as_ref();
    if visit.is_some_and(|visit| !crate::auth::visit::opens(visit, &app.app_id)) {
        return Ok(false);
    }
    if app.spec.window.admin_only && !user.is_admin() {
        return Ok(false);
    }
    if !access::is_app_id(&app.app_id) {
        // An app RAST has no access rules for: administrators only.
        return Ok(user.is_admin());
    }
    if !access::app_installed(&state.db, &app.app_id).await {
        return Ok(false);
    }
    if user.is_admin() {
        return Ok(true);
    }
    Ok(access::app_access(&state.db, user, &app.app_id)
        .await?
        .allowed)
}

/// A window page with RAST's scripts in it, compressed for who takes it.
fn page_response(html: String, request_headers: &HeaderMap) -> Response {
    let takes_gzip = encoding::accepted(request_headers).contains(&Encoding::Gzip);
    let small = takes_gzip
        .then(|| encoding::gzip(html.as_bytes()))
        .flatten();
    match small {
        Some(small) => {
            let mut response = small.into_response();
            Encoding::Gzip.mark(response.headers_mut());
            response
        }
        None => {
            let mut response = html.into_response();
            encoding::vary(response.headers_mut());
            response
        }
    }
}

/// A file of an app's window, as it is or its compressed copy.
async fn file_response(
    state: &AppState,
    app: &App,
    file: &std::path::Path,
    meta: &std::fs::Metadata,
    request_headers: &HeaderMap,
) -> std::io::Result<Response> {
    let copies = &state.apps.copies;
    let copy = copies.open(&state.config, app, file, meta, request_headers);
    let (form, opened, length) = match copy.await {
        Some((form, opened, length)) => (Some(form), opened, length),
        None => (None, tokio::fs::File::open(file).await?, meta.len()),
    };
    // A file that grows meanwhile ends where its length says.
    let mut response = Response::new(encoding::body_of(opened, length));
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    match form {
        Some(form) => {
            form.mark(headers);
            // For the window's download progress: what arrives is counted
            // after the browser unpacked it.
            headers.insert(WHOLE_SIZE, HeaderValue::from(meta.len()));
        }
        None => encoding::vary(headers),
    }
    Ok(response)
}

/// GET /api/appfiles/{appId}/{version}/{revision}/{*path} — a file of the
/// app's window (the folder of its entry module), for accounts that may
/// open the app. A version's files never change: cached for a year.
pub async fn files(
    State(state): State<AppState>,
    user: AuthUser,
    Path((app_id, version, revision, path)): Path<(String, String, u32, String)>,
    request_headers: HeaderMap,
) -> AppResult<Response> {
    let app = state
        .apps
        .get(&app_id)
        .filter(|a| a.version == version && a.revision == revision)
        .ok_or(AppError::NotFound("app file not found"))?;
    if !may_open(&state, &user, &app).await? {
        return Err(AppError::NotFound("app file not found"));
    }
    if app.spec.window.is_web() {
        // A web page's files are served only sandboxed (`/api/appweb`).
        return Err(AppError::NotFound("app file not found"));
    }
    let folder = std::path::Path::new(&app.spec.window.entry)
        .parent()
        .unwrap_or(std::path::Path::new(""));
    let mut response = file_in(&state, &app, folder, &path, &request_headers).await?;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    Ok(response)
}

/// A file of the installed version, `path` in it, when it lies in `folder`.
pub(super) async fn file_in(
    state: &AppState,
    app: &App,
    folder: &std::path::Path,
    path: &str,
    request_headers: &HeaderMap,
) -> AppResult<Response> {
    let relative = std::path::Path::new(path);
    let safe = relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
        && relative.starts_with(folder);
    if !safe {
        return Err(AppError::NotFound("app file not found"));
    }
    let root = tokio::fs::canonicalize(&app.root)
        .await
        .map_err(|_| AppError::NotFound("app file not found"))?;
    let file = tokio::fs::canonicalize(root.join(relative))
        .await
        .map_err(|_| AppError::NotFound("app file not found"))?;
    if !file.starts_with(&root) {
        return Err(AppError::NotFound("app file not found"));
    }
    let meta = tokio::fs::metadata(&file)
        .await
        .ok()
        .filter(std::fs::Metadata::is_file)
        .ok_or(AppError::NotFound("app file not found"))?;
    let mime = media_type(&file);
    let mut response = file_response(state, app, &file, &meta, request_headers)
        .await
        .map_err(|_| AppError::NotFound("app file not found"))?;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    headers.insert(
        HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    #[test]
    fn web_pages_open_with_the_craft_command_api_on() {
        assert_eq!(
            super::web_page_path("k3y", "web/index.html"),
            "/api/appweb/k3y/index.html?control"
        );
        assert_eq!(
            super::web_page_path("k", "app.html"),
            "/api/appweb/k/app.html?control"
        );
    }

    use super::*;

    #[test]
    fn last_error_is_for_administrators_only() {
        let failed = crate::apphost::ServerStatus {
            state: "restarting".into(),
            last_error: Some("exit status 1\nprovider key rejected for chat 42".into()),
            ..Default::default()
        };
        let admin = server_view(failed.clone(), true);
        assert!(admin["lastError"].as_str().unwrap().contains("chat 42"));
        let other = server_view(failed.clone(), false);
        assert!(other["lastError"].is_null(), "{other}");
        assert_eq!(other["state"], "restarting");
    }

    #[test]
    fn the_bridge_goes_in_before_the_end_of_the_body() {
        let html = "<html><head><script type=\"module\">import init from './a.js';</script></head><body>\n  <canvas id=\"wordcraft_canvas\"></canvas>\n</BODY>\n</html>\n";
        let out = page_with_bridge(html);
        let script =
            format!("<script>{WEB_STORAGE}</script><script>{WEB_BRIDGE}</script>\n</BODY>");
        assert!(out.contains(&script), "{out}");
        assert!(out.starts_with("<html><head><script type=\"module\">"));
        assert!(out.ends_with("</BODY>\n</html>\n"));
        assert_eq!(out.matches("<canvas").count(), 1);
    }

    #[test]
    fn a_page_without_a_body_end_gets_the_bridge_at_its_end() {
        let out = page_with_bridge("<canvas id=\"x\"></canvas>");
        assert_eq!(
            out,
            format!("<canvas id=\"x\"></canvas>\n<script>{WEB_STORAGE}</script><script>{WEB_BRIDGE}</script>\n")
        );
    }

    #[test]
    fn the_pages_own_fetch_preloads_go_and_the_rest_stays() {
        let html = "<head>\n<link rel=\"modulepreload\" href=\"./a.js\" crossorigin>\n<LINK REL=\"preload\" href=\"./a_bg.wasm\" crossorigin integrity=\"sha384-x\" AS=\"fetch\" type=\"application/wasm\">\n<link rel=preload as=fetch href=./b.bin>\n<link rel=\"preload\" as=\"font\" href=\"./f.woff2\">\n<link rel=\"stylesheet\" href=\"./fetch.css\">\n<link rel=\"preloaded\" as=\"fetch\" href=\"./x\">\n</head>";
        let out = without_fetch_preloads(html);
        assert!(!out.contains("a_bg.wasm"), "{out}");
        assert!(!out.contains("b.bin"), "{out}");
        for kept in ["modulepreload", "f.woff2", "fetch.css", "preloaded"] {
            assert!(out.contains(kept), "{kept}: {out}");
        }
        assert_eq!(
            without_fetch_preloads("<p>no links</p><link"),
            "<p>no links</p><link"
        );
        let page = page_with_bridge(html);
        assert!(!page.contains("a_bg.wasm") && page.contains("modulepreload"));
    }

    #[test]
    fn the_scripts_never_end_their_own_script_element() {
        for script in [WEB_BRIDGE, WEB_STORAGE] {
            assert!(!script.to_ascii_lowercase().contains("</script"));
            assert!(!script.contains("<!--"));
        }
    }

    use std::os::unix::fs::PermissionsExt;

    use super::super::{fake::FakeHelper, Trust};

    fn probe_app(dir: &std::path::Path, helper: crate::terminal::TerminalClient) -> App {
        let spec = serde_json::from_value(json!({
            "id": "probe", "window": {"entry": "index.js", "sdk": 1},
            "server": {"executable": "bin/probe", "hostApi": 11,
                       "apiPrefix": "/api/probe", "eventPrefix": "probe."}
        }))
        .unwrap();
        let app = App::blank("probe", "probe-pkg", spec, dir.to_path_buf(), helper);
        std::fs::create_dir_all(dir.join("app")).unwrap();
        app
    }

    fn me() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    #[tokio::test]
    async fn app_socket_peer_must_be_the_package_user() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let app = probe_app(
            dir.path(),
            crate::terminal::TerminalClient::new("/nonexistent"),
        );
        let listener = tokio::net::UnixListener::bind(app.app_socket()).unwrap();
        // What the socket's owner receives from RAST, per connection.
        let (got, mut heard) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut bytes = Vec::new();
                let _ = stream.read_to_end(&mut bytes).await;
                let _ = got.send(bytes);
            }
        });

        // The peer is this process's user; the app's user is another one (or
        // not known yet): RAST drops the connection before writing a byte.
        for expected in [None, Some(me().wrapping_add(1))] {
            *app.trust.lock().unwrap() = Trust {
                uid: expected,
                helper_opens_socket: false,
            };
            app.set_state_for_tests("stopped");
            assert!(connect(&app).await.is_err(), "{expected:?}");
            assert_eq!(heard.recv().await.unwrap(), Vec::<u8>::new());
        }
        // The app's own user: the connection is used.
        app.trust_peer(me(), false);
        let stream = connect(&app).await.expect("the app's user");
        drop(stream);
    }

    #[tokio::test]
    async fn only_the_first_request_waits_for_an_app_that_keeps_ending() {
        let dir = tempfile::tempdir().unwrap();
        let app = probe_app(
            dir.path(),
            crate::terminal::TerminalClient::new("/nonexistent"),
        );
        app.trust_peer(me(), false);
        let all = BETWEEN_TRIES * (TRIES - 1);
        app.set_state_for_tests("restarting");
        let asked = std::time::Instant::now();
        assert!(connect(&app).await.is_err());
        assert!(asked.elapsed() >= all, "it may still come");

        let asked = std::time::Instant::now();
        assert!(connect(&app).await.is_err());
        assert!(asked.elapsed() < all / 2, "{:?}", asked.elapsed());

        // Started again: its time to open the socket is the whole one, and
        // once it answers, so is the next restart's.
        app.set_state_for_tests("running");
        let (opened, at) = (BETWEEN_TRIES * (TRIES_WHILE_FAILING * 4), app.app_socket());
        let listener = tokio::spawn(async move {
            tokio::time::sleep(opened).await;
            tokio::net::UnixListener::bind(at).unwrap()
        });
        connect(&app).await.expect("it started");
        drop(listener.await.unwrap());
        assert!(!app.waited_in_vain.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn a_closed_socket_is_opened_once_through_the_helper() {
        if me() == 0 {
            eprintln!("skipped: root connects to any socket");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let rast = tempfile::tempdir().unwrap();
        let helper = FakeHelper::start(Some(1), rast.path(), me());
        let app = probe_app(dir.path(), helper.client());
        app.trust_peer(me(), true);
        let socket = app.app_socket();
        let _listener = tokio::net::UnixListener::bind(&socket).unwrap();
        // A package that chmod'ed its socket 0600 for itself: here 0000, so
        // that its owner (this test) cannot connect either.
        let close =
            || std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o000)).unwrap();
        close();
        helper.script().open_chmod = Some(socket.clone());

        connect(&app)
            .await
            .expect("opened by the helper, then retried");
        assert_eq!(helper.actions(), ["open-socket"]);

        // Closed again: RAST does not ask again for the same socket.
        close();
        app.set_state_for_tests("stopped");
        assert!(connect(&app).await.is_err());
        assert_eq!(helper.actions(), ["open-socket"], "once");
    }
}
