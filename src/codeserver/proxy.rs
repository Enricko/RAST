//! `/code/…`: the signed-in account's own code-server, over its socket.
//!
//! RAST's sign-in and app access layers have run (the route is protected and
//! `/code` belongs to the `vscode` app, see `crate::access::middleware`).
//! code-server's own sign-in is off, so RAST is the only door:
//!
//! * the request goes to the account's own workspace only
//!   ([`super::Program::workspace_socket`] by account id), and only when the process
//!   on the other end is the home folder's owner;
//! * code-server's pages are not RAST's API, so they carry no CSRF token:
//!   anything that is not a plain read, and every WebSocket, must come from
//!   RAST's own page (`Origin`, checked in `require_auth` and here);
//! * RAST's cookies never reach code-server, and code-server can set none of
//!   them, clear site data, widen a service worker's scope, or be framed by
//!   another site (`X-Frame-Options: SAMEORIGIN`).
//!
//! Requests and WebSockets pass through unchanged otherwise: code-server is
//! served below `/code/` with the prefix removed, as it expects behind a
//! reverse proxy.
//!
//! `/api/android/phone/…` is the account's Android phone
//! ([`super::PHONE`]), and `/phpmyadmin/…` the account's phpMyAdmin
//! ([`super::PHPMYADMIN`]), passed through the same way; phpMyAdmin keeps the
//! prefix (its links and cookies name `/phpmyadmin/`). To an administrator's,
//! opened on the server's own MySQL, RAST adds the way in
//! ([`crate::server_mysql::phpmyadmin`]). `/api/dbstudio/mine/…` is the
//! account's RAST DB Studio ([`super::DB_STUDIO`]) and
//! `/api/rast-code/server/…` the server side of its RAST Code
//! ([`super::EDITOR`]), with the prefix removed; its answers are data for the
//! window, never pages ([`super::webviews`]).

use std::{os::unix::fs::MetadataExt, sync::Arc, time::Duration};

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri},
    response::{IntoResponse, Redirect, Response},
};
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;

use super::{
    workspaces::{installed_version, not_installed, Workspaces},
    Program, PHPMYADMIN, URL_PREFIX,
};
use crate::{
    api::terminal::same_origin,
    auth::{AdminUser, AuthUser},
    state::AppState,
};

/// How long a program gets to say whether it has work to finish.
const BUSY_ANSWER: Duration = Duration::from_secs(5);

/// Headers that belong to one connection, never passed on (`host` is kept:
/// code-server checks a WebSocket's `Origin` against it).
const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Response headers code-server never sends to the browser through RAST.
const DROPPED_FROM_CODE: &[&str] = &[
    "clear-site-data",
    "service-worker-allowed",
    "x-frame-options",
];

/// RAST's own cookies (`rast_session`, `rast_session_id`, …).
fn is_rast_cookie(name: &str) -> bool {
    name.trim().to_ascii_lowercase().starts_with("rast_")
}

/// Whether `path` is served by the account's code-server.
pub fn is_code_path(path: &str) -> bool {
    path == URL_PREFIX || path.starts_with("/code/")
}

/// Whether `path` is served by the account's phpMyAdmin.
pub fn is_phpmyadmin_path(path: &str) -> bool {
    path == PHPMYADMIN.url_prefix
        || path
            .strip_prefix(PHPMYADMIN.url_prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Whether `path` is served by a program of the account's own, not by RAST:
/// its requests carry no CSRF token (see [`request_allowed`]).
pub fn is_program_path(path: &str) -> bool {
    is_code_path(path) || is_phpmyadmin_path(path)
}

/// Whether the request asks for a WebSocket.
pub(crate) fn is_websocket(headers: &HeaderMap) -> bool {
    let has = |name: header::HeaderName, token: &str| {
        headers.get_all(name).iter().any(|value| {
            value.to_str().is_ok_and(|v| {
                v.split(',')
                    .any(|part| part.trim().eq_ignore_ascii_case(token))
            })
        })
    };
    has(header::UPGRADE, "websocket") && has(header::CONNECTION, "upgrade")
}

/// Whether a request to `/code/…` comes from RAST's own page, as required for
/// anything but a plain read (no CSRF token: these are code-server's
/// requests). Browsers send `Origin` with every such request and WebSocket.
pub fn request_allowed(method: &Method, headers: &HeaderMap, cfg: &crate::config::Config) -> bool {
    let reads = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if reads && !is_websocket(headers) {
        return true;
    }
    same_origin(headers, cfg)
}

/// Whether a page elsewhere had the browser ask for this: a link, picture or
/// frame on another site, or at another name under RAST's own domain, such as
/// a web app's. RAST's session goes along with some of these requests; the
/// browser says where they come from, and pages cannot change that.
fn asked_from_elsewhere(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-site")
        .is_some_and(|from| from != "same-origin" && from != "none")
}

/// `/code` → `/code/` (code-server's pages use relative addresses).
pub async fn redirect(uri: Uri) -> Response {
    let target = match uri.query() {
        Some(query) => format!("{URL_PREFIX}/?{query}"),
        None => format!("{URL_PREFIX}/"),
    };
    Redirect::permanent(&target).into_response()
}

/// `/phpmyadmin` → `/phpmyadmin/`.
pub async fn redirect_phpmyadmin(uri: Uri) -> Response {
    let prefix = PHPMYADMIN.url_prefix;
    let target = match uri.query() {
        Some(query) => format!("{prefix}/?{query}"),
        None => format!("{prefix}/"),
    };
    Redirect::permanent(&target).into_response()
}

/// `/phpmyadmin/{*rest}`, any method. It is signed in to accounts that may do
/// everything in their MySQL, so other pages open none of its own, not even
/// to read.
pub async fn serve_phpmyadmin(
    State(state): State<AppState>,
    user: AuthUser,
    request: Request,
) -> Response {
    if asked_from_elsewhere(request.headers()) {
        return page(
            StatusCode::FORBIDDEN,
            "Cross-origin request rejected",
            "Open phpMyAdmin from the RAST desktop.",
        );
    }
    let phpmyadmin = state.phpmyadmin.clone();
    serve_from(state, phpmyadmin, user, request).await
}

/// `/api/dbstudio/mine/{*rest}`, any method: the account's RAST DB Studio.
/// It is signed in to the account's databases, so other pages open none of
/// it, not even to read; changes carry RAST's CSRF token, as any of RAST's
/// own requests (it is not a [`is_program_path`]).
pub async fn serve_db_studio(
    State(state): State<AppState>,
    user: AuthUser,
    request: Request,
) -> Response {
    if asked_from_elsewhere(request.headers()) {
        return page(
            StatusCode::FORBIDDEN,
            "Cross-origin request rejected",
            "Open RAST DB Studio from the RAST desktop.",
        );
    }
    if let Err(refused) = crate::api::dbstudio::open_to(&state, &user).await {
        return refused.into_response();
    }
    let dbstudio = state.dbstudio.clone();
    serve_from(state, dbstudio, user, request).await
}

/// `/api/rast-code/server/{*rest}`: the server side of the account's RAST
/// Code, a WebSocket. It has the account's terminals, so a page elsewhere
/// opens none of it (`Origin`, see [`request_allowed`]).
pub async fn serve_editor(
    State(state): State<AppState>,
    user: AuthUser,
    request: Request,
) -> Response {
    if asked_from_elsewhere(request.headers()) {
        return page(
            StatusCode::FORBIDDEN,
            "Cross-origin request rejected",
            "Open RAST Code from the RAST desktop.",
        );
    }
    if let Err(refused) = crate::api::editor::open_to(&state, &user).await {
        return refused.into_response();
    }
    let editor = state.editor.clone();
    let answer = serve_from(state, editor, user, request).await;
    match answer.status() {
        StatusCode::SWITCHING_PROTOCOLS => answer,
        _ => super::webviews::as_data(answer),
    }
}

/// `/code/{*rest}`, any method, WebSockets included.
pub async fn serve(State(state): State<AppState>, user: AuthUser, request: Request) -> Response {
    let code = state.code.clone();
    serve_from(state, code, user, request).await
}

/// `/api/android/phone/{*rest}`, any method, WebSockets included.
pub async fn serve_phone(
    State(state): State<AppState>,
    admin: AdminUser,
    request: Request,
) -> Response {
    let phones = state.phones.clone();
    serve_from(state, phones, admin.0, request).await
}

pub(super) async fn serve_from(
    state: AppState,
    workspaces: Arc<Workspaces>,
    user: AuthUser,
    request: Request,
) -> Response {
    let program = workspaces.program();
    let name = program.name;
    if installed_version(&state, program).is_none() {
        return page(
            StatusCode::NOT_FOUND,
            &format!("{name} is not installed"),
            &not_installed(program),
        );
    }
    if !request_allowed(request.method(), request.headers(), &state.config) {
        return page(
            StatusCode::FORBIDDEN,
            "Cross-origin request rejected",
            &format!("Open {name} from the RAST desktop."),
        );
    }
    let stream = match connect(&state, program, &user).await {
        Ok(stream) => stream,
        Err(()) => {
            return page(
                StatusCode::SERVICE_UNAVAILABLE,
                &format!("{name} is not running"),
                &format!("Open {name} from the RAST desktop to start it."),
            )
        }
    };
    workspaces.touch(user.id);
    let result = if is_websocket(request.headers()) {
        websocket(&state, &workspaces, &user, stream, request).await
    } else {
        let way_in = match program.id == PHPMYADMIN.id {
            true => state.doors.header(&user),
            false => None,
        };
        http(program, stream, request, way_in).await
    };
    result.unwrap_or_else(|message| {
        tracing::debug!(user = user.id, %message, name, "a workspace did not answer");
        page(
            StatusCode::BAD_GATEWAY,
            &format!("{name} did not answer"),
            &format!("Close the {name} window and open it again."),
        )
    })
}

/// The account's code-server socket, when the process on the other end is
/// the account's (the home folder's owner): nothing is written before then.
async fn connect(state: &AppState, program: &Program, user: &AuthUser) -> Result<UnixStream, ()> {
    let socket = program.workspace_socket(&state.config.worker_socket, user.id);
    let home = state.storage.home_dir(&user.username);
    let owner = std::fs::metadata(&home).map_err(|_| ())?.uid();
    let stream = UnixStream::connect(&socket).await.map_err(|_| ())?;
    match stream.peer_cred() {
        Ok(peer) if peer.uid() == owner => Ok(stream),
        _ => {
            tracing::warn!(
                user = user.id,
                program = program.name,
                "a workspace socket is not the account's; not used"
            );
            Err(())
        }
    }
}

/// Whether the account's program says it has work to finish
/// ([`Program::busy_path`]). One that does not answer in time, or not in this
/// way (an older version), has none.
pub(super) async fn busy(state: &AppState, program: &Program, user: &AuthUser) -> bool {
    let Some(path) = program.busy_path else {
        return false;
    };
    let asked = async {
        let stream = connect(state, program, user).await.ok()?;
        let request = Request::builder().uri(path).body(Body::empty()).ok()?;
        let answer = http(program, stream, request, None).await.ok()?;
        if answer.status() != StatusCode::OK {
            return None;
        }
        let body = axum::body::to_bytes(answer.into_body(), 4096).await.ok()?;
        let body: serde_json::Value = serde_json::from_slice(&body).ok()?;
        body.get("busy")?.as_bool()
    };
    tokio::time::timeout(BUSY_ANSWER, asked)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

/// `/code/x?y` → `/x?y`; unchanged for a program that keeps the prefix.
fn target(program: &Program, uri: &Uri) -> String {
    let path = uri.path();
    let rest = match program.keep_prefix {
        true => path,
        false => path.strip_prefix(program.url_prefix).unwrap_or(path),
    };
    let rest = if rest.is_empty() { "/" } else { rest };
    match uri.query() {
        Some(query) => format!("{rest}?{query}"),
        None => rest.to_string(),
    }
}

/// The request's headers as code-server gets them.
fn to_code(from: &HeaderMap) -> HeaderMap {
    let mut to = HeaderMap::new();
    for (name, value) in from {
        let lower = name.as_str();
        if HOP_BY_HOP.contains(&lower)
            || lower == "authorization"
            // RAST's own: the program has no use for the session's token.
            || lower == "x-csrf-token"
            || lower == "forwarded"
            || lower.starts_with("x-forwarded-")
            || lower.starts_with("x-rast-")
        {
            continue;
        }
        if lower == "cookie" {
            let kept: Vec<&str> = value
                .to_str()
                .unwrap_or_default()
                .split(';')
                .map(str::trim)
                .filter(|pair| {
                    !pair.is_empty()
                        && !is_rast_cookie(pair.split_once('=').map_or(*pair, |(name, _)| name))
                })
                .collect();
            if let Ok(value) = HeaderValue::from_str(&kept.join("; ")) {
                if !kept.is_empty() {
                    to.append(header::COOKIE, value);
                }
            }
            continue;
        }
        to.append(name.clone(), value.clone());
    }
    to
}

/// code-server's response headers as the browser gets them.
fn to_browser(from: &HeaderMap) -> HeaderMap {
    let mut to = HeaderMap::new();
    for (name, value) in from {
        let lower = name.as_str();
        if HOP_BY_HOP.contains(&lower) || DROPPED_FROM_CODE.contains(&lower) {
            continue;
        }
        if lower == "set-cookie" {
            let cookie = value.to_str().unwrap_or_default();
            let name = cookie.split_once('=').map_or(cookie, |(name, _)| name);
            if is_rast_cookie(name) {
                continue;
            }
        }
        to.append(name.clone(), value.clone());
    }
    to.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("SAMEORIGIN"),
    );
    to
}

/// `way_in`: phpMyAdmin's, to the server's own MySQL.
async fn http(
    program: &Program,
    stream: UnixStream,
    request: Request,
    way_in: Option<HeaderValue>,
) -> Result<Response, String> {
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let (parts, body) = request.into_parts();
    let mut outgoing = hyper::Request::builder()
        .method(parts.method)
        .uri(target(program, &parts.uri))
        .body(body)
        .map_err(|e| e.to_string())?;
    *outgoing.headers_mut() = to_code(&parts.headers);
    if let Some(way_in) = way_in {
        let name = HeaderName::from_static(crate::server_mysql::phpmyadmin::HEADER);
        outgoing.headers_mut().insert(name, way_in);
    }
    if !outgoing.headers().contains_key(header::HOST) {
        outgoing
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static("localhost"));
    }
    let incoming = sender
        .send_request(outgoing)
        .await
        .map_err(|e| e.to_string())?;
    let (parts, body) = incoming.into_parts();
    let mut response = Response::new(Body::new(body));
    *response.status_mut() = parts.status;
    *response.headers_mut() = to_browser(&parts.headers);
    Ok(response)
}

/// Pass a WebSocket through: the upgrade goes to code-server; once it
/// answers 101, the browser's connection and code-server's are joined.
async fn websocket(
    state: &AppState,
    workspaces: &Arc<Workspaces>,
    user: &AuthUser,
    stream: UnixStream,
    mut request: Request,
) -> Result<Response, String> {
    let program = workspaces.program();
    let Some(from_browser) = request
        .extensions_mut()
        .remove::<hyper::upgrade::OnUpgrade>()
    else {
        return Err("the connection cannot be upgraded".into());
    };
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| e.to_string())?;
    tokio::spawn(async move {
        let _ = connection.with_upgrades().await;
    });
    let (parts, _) = request.into_parts();
    let mut headers = to_code(&parts.headers);
    // RAST has checked `Origin` against this server; code-server checks it
    // against `Host`, which a reverse proxy in front of RAST may change.
    if let Some(authority) = parts
        .headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(|origin| origin.split_once("://").map(|(_, authority)| authority))
        .and_then(|authority| HeaderValue::from_str(authority).ok())
    {
        headers.insert(header::HOST, authority);
    }
    headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    let mut outgoing = hyper::Request::builder()
        .method(Method::GET)
        .uri(target(program, &parts.uri))
        .body(Body::empty())
        .map_err(|e| e.to_string())?;
    *outgoing.headers_mut() = headers;
    let mut incoming = sender
        .send_request(outgoing)
        .await
        .map_err(|e| e.to_string())?;
    if incoming.status() != StatusCode::SWITCHING_PROTOCOLS {
        let (parts, body) = incoming.into_parts();
        let mut response = Response::new(Body::new(body));
        *response.status_mut() = parts.status;
        *response.headers_mut() = to_browser(&parts.headers);
        return Ok(response);
    }
    let from_code = hyper::upgrade::on(&mut incoming);
    let guard = workspaces.socket_opened(user.id);
    let (state, user) = (state.clone(), user.clone());
    tokio::spawn(async move {
        let _in_use = guard;
        let (Ok(browser), Ok(code)) = tokio::join!(from_browser, from_code) else {
            return;
        };
        // Signing out, a revoked session, a new role or a lost grant ends
        // the connection (the window shows code-server's reconnect prompt,
        // whose retry then meets RAST's sign-in).
        tokio::select! {
            () = crate::net::tunnel(TokioIo::new(browser), TokioIo::new(code)) => {}
            _ = watch_session(&state, program, &user) => {
                tracing::info!(user = user.id, program = program.name, "closing a workspace connection: signed out or no access");
            }
        }
    });
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let mut headers = to_browser(incoming.headers());
    headers.remove("x-frame-options");
    headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    *response.headers_mut() = headers;
    Ok(response)
}

/// How often an open connection's session is checked.
pub(super) const SESSION_CHECK: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 1 } else { 60 });

/// Returns once the account's session or access to the program has ended.
async fn watch_session(state: &AppState, program: &Program, user: &AuthUser) {
    let mut ticker = tokio::time::interval(SESSION_CHECK);
    ticker.tick().await;
    let mut events = state.events.subscribe();
    loop {
        crate::auth::session::check_due(&mut ticker, &mut events, user.id).await;
        let row = sqlx::query_as::<_, (String,)>(
            "SELECT u.role FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.id = ? AND s.user_id = ? AND s.revoked_at IS NULL AND s.expires_at > ?
               AND u.active = 1",
        )
        .bind(&user.session_id)
        .bind(user.id)
        .bind(crate::db::now_ms())
        .fetch_optional(&state.db)
        .await;
        match row {
            // A database error ends nothing.
            Err(_) => continue,
            Ok(None) => return,
            Ok(Some((role,))) if role != user.role.as_str() => return,
            Ok(Some(_)) => {}
        }
        // Like the reaper: access that cannot be told now (RAST is starting,
        // App Center has not listed its apps yet) ends nothing.
        if matches!(
            super::workspaces::may_use(state, program, user.id).await,
            Ok(false)
        ) {
            return;
        }
    }
}

/// A small page for the window when its program cannot answer.
fn page(status: StatusCode, title: &str, text: &str) -> Response {
    let escape = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let html = format!(
        "<!doctype html><meta charset=utf-8><title>{t}</title>\
         <body style=\"font:14px system-ui,sans-serif;padding:2em;color:#444\">\
         <h1 style=\"font-size:18px\">{t}</h1><p>{x}</p>",
        t = escape(title),
        x = escape(text)
    );
    let mut response = (status, html).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("SAMEORIGIN"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn paths_lose_the_prefix() {
        assert!(is_code_path("/code"));
        assert!(is_code_path("/code/stable-x/static/a.js"));
        assert!(!is_code_path("/codex"));
        assert!(!is_code_path("/api/code/start"));
        let uri: Uri = "/code/?folder=/home/alice".parse().unwrap();
        assert_eq!(target(&super::super::CODE, &uri), "/?folder=/home/alice");
        let uri: Uri = "/code/stable-1/static/out/a.js".parse().unwrap();
        assert_eq!(
            target(&super::super::CODE, &uri),
            "/stable-1/static/out/a.js"
        );
        let uri: Uri = "/api/android/phone/screen?w=1".parse().unwrap();
        assert_eq!(target(&super::super::PHONE, &uri), "/screen?w=1");
        assert!(!is_code_path("/api/android/phone/screen"));
    }

    #[test]
    fn phpmyadmin_keeps_its_prefix() {
        for path in ["/phpmyadmin", "/phpmyadmin/", "/phpmyadmin/index.php"] {
            assert!(is_phpmyadmin_path(path) && is_program_path(path), "{path}");
        }
        for path in ["/phpmyadminx", "/api/phpmyadmin/start", "/php"] {
            assert!(!is_phpmyadmin_path(path), "{path}");
        }
        assert!(is_program_path("/code/") && !is_program_path("/api/files"));
        let uri: Uri = "/phpmyadmin/index.php?route=/sql&db=shop".parse().unwrap();
        assert_eq!(
            target(&PHPMYADMIN, &uri),
            "/phpmyadmin/index.php?route=/sql&db=shop"
        );
    }

    #[test]
    fn rasts_cookies_and_credentials_stay_with_rast() {
        let to = to_code(&headers(&[
            (
                "cookie",
                "rast_session=secret; theme=dark; RAST_session_id=x",
            ),
            ("authorization", "Basic abc"),
            ("x-rast-user", "{}"),
            ("x-forwarded-host", "evil.example"),
            ("host", "nas.local:8080"),
            ("connection", "keep-alive"),
            ("accept", "text/html"),
        ]));
        assert_eq!(to.get("cookie").unwrap(), "theme=dark");
        for gone in [
            "authorization",
            "x-rast-user",
            "x-forwarded-host",
            "connection",
        ] {
            assert!(!to.contains_key(gone), "{gone}");
        }
        assert_eq!(to.get("host").unwrap(), "nas.local:8080");
        let only_rast = to_code(&headers(&[("cookie", "rast_session=secret")]));
        assert!(!only_rast.contains_key("cookie"));
    }

    #[test]
    fn code_server_cannot_touch_rasts_session_or_be_framed_elsewhere() {
        let to = to_browser(&headers(&[
            ("set-cookie", "rast_session=forged; Path=/"),
            ("set-cookie", "vscode-tkn=ok; Path=/code/"),
            ("clear-site-data", "\"cookies\""),
            ("service-worker-allowed", "/"),
            ("x-frame-options", "ALLOWALL"),
            ("content-type", "text/html"),
        ]));
        let cookies: Vec<_> = to.get_all("set-cookie").iter().collect();
        assert_eq!(cookies, ["vscode-tkn=ok; Path=/code/"]);
        assert!(!to.contains_key("clear-site-data"));
        assert!(!to.contains_key("service-worker-allowed"));
        assert_eq!(to.get("x-frame-options").unwrap(), "SAMEORIGIN");
        assert_eq!(to.get("content-type").unwrap(), "text/html");
    }

    #[test]
    fn changes_and_websockets_come_from_rasts_page_only() {
        let cfg = crate::storage::tests::test_config(std::path::Path::new("/tmp/x"));
        let ws = [("upgrade", "websocket"), ("connection", "Upgrade")];
        // Plain reads: anyone signed in (a page load has no Origin).
        assert!(request_allowed(&Method::GET, &headers(&[]), &cfg));
        // A WebSocket or a POST without Origin, or from another site: no.
        assert!(!request_allowed(&Method::GET, &headers(&ws), &cfg));
        assert!(!request_allowed(
            &Method::POST,
            &headers(&[("host", "nas:8080")]),
            &cfg
        ));
        let mut other = ws.to_vec();
        other.extend([("host", "nas:8080"), ("origin", "http://evil.example")]);
        assert!(!request_allowed(&Method::GET, &headers(&other), &cfg));
        // From this server's page: yes.
        let mut same = ws.to_vec();
        same.extend([("host", "nas:8080"), ("origin", "http://nas:8080")]);
        assert!(request_allowed(&Method::GET, &headers(&same), &cfg));
        assert!(request_allowed(
            &Method::POST,
            &headers(&[("host", "nas:8080"), ("origin", "http://nas:8080")]),
            &cfg
        ));
    }
}
