//! A deployed app's pages: files of a release without a server, or the way
//! to the app's own server in its container, WebSockets included.

use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    path::{Component, Path, PathBuf},
};

use axum::{
    body::Body,
    extract::{ConnectInfo, Request},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use super::{containers, deploy, SandboxProject, StudioManager};
use crate::{config::Config, state::AppState};

/// What serving a deployed app takes. RAST's server has it, and so has
/// `rast domains`, which keeps the apps' domains open while RAST restarts
/// or is stopped.
#[derive(Clone)]
pub struct Front {
    pub db: sqlx::SqlitePool,
    pub config: std::sync::Arc<Config>,
    pub studio: std::sync::Arc<StudioManager>,
}

impl From<&AppState> for Front {
    fn from(state: &AppState) -> Self {
        Self {
            db: state.db.clone(),
            config: state.config.clone(),
            studio: state.studio.clone(),
        }
    }
}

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

/// Where an app is served.
pub enum Site {
    /// Under a path of RAST's own address (`/app/<slug>/`): the app shares
    /// RAST's origin, so its cookies and RAST's are kept apart.
    Path(String),
    /// At a domain of its own, which is the app's to use as it likes.
    Domain {
        proto: &'static str,
        /// RAST's own host: an app on a sibling name sets no cookie for it.
        rast_host: Option<String>,
    },
}

impl Site {
    /// The path in front of the app's own; empty at a domain.
    fn base(&self) -> &str {
        match self {
            Self::Path(base) => base,
            Self::Domain { .. } => "",
        }
    }
}

/// A page for people who open an app that cannot answer now.
pub fn notice(status: StatusCode, title: &str, text: &str) -> Response {
    let (title, text) = (html_escape(title), html_escape(text));
    (
        status,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        format!(
            "<!doctype html><meta charset=utf-8><meta name=viewport content=\"width=device-width\"><title>{title}</title>\
             <style>body{{font:15px/1.6 system-ui;background:#0e1217;color:#e5ebf3;display:grid;place-items:center;min-height:100vh;margin:0;text-align:center}}\
             div{{max-width:460px;padding:24px}}</style><div><h2>{title}</h2><p>{text}</p></div>"
        ),
    )
        .into_response()
}

/// Answer a request for the project's live release.
pub async fn serve_project_request(
    state: &Front,
    project: &SandboxProject,
    subpath: &str,
    request: Request,
    site: &Site,
) -> Response {
    let live = match project.live_release {
        Some(number) if project.deployed => {
            match deploy::release(&state.db, &project.id, number).await {
                Ok(live) => live,
                Err(e) => return e.into_response(),
            }
        }
        _ => None,
    };
    let Some(live) = live else {
        return notice(
            StatusCode::NOT_FOUND,
            "Not deployed yet",
            "Deploy this app in Web Apps to see it here.",
        );
    };
    serve_release(state, project, &live, subpath, request, site).await
}

/// Answer a request for the project's staged deployment: the newest that
/// passed its checks and waits for Promote.
pub async fn serve_staged_request(
    state: &Front,
    project: &SandboxProject,
    subpath: &str,
    request: Request,
    site: &Site,
) -> Response {
    match deploy::staged(&state.db, &project.id).await {
        Ok(Some(staged)) => serve_release(state, project, &staged, subpath, request, site).await,
        Ok(None) => notice(
            StatusCode::NOT_FOUND,
            "Nothing staged",
            "No deployment of this app waits for Promote.",
        ),
        Err(e) => e.into_response(),
    }
}

async fn serve_release(
    state: &Front,
    project: &SandboxProject,
    live: &deploy::Release,
    subpath: &str,
    request: Request,
    site: &Site,
) -> Response {
    if project.stopped {
        return notice(
            StatusCode::SERVICE_UNAVAILABLE,
            &project.name,
            "This app is stopped.",
        );
    }
    if live.mode == "static" {
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            return StatusCode::METHOD_NOT_ALLOWED.into_response();
        }
        let dir =
            containers::release_dir(&state.config.data_dir, &project.id, live.number).join("app");
        // The folder RAST made, never a link in its place.
        if !tokio::fs::symlink_metadata(&dir)
            .await
            .is_ok_and(|meta| meta.is_dir())
        {
            return (StatusCode::NOT_FOUND, "file not found").into_response();
        }
        let root = dir.join(&live.public_dir);
        let page = !asked_by_a_script(request.headers());
        return serve_static_from_dir(&dir, &root, subpath, site.base(), page).await;
    }
    let serving = &live.serving;
    let path = format!("/{}", subpath.trim_start_matches('/'));
    if serving.background {
        return notice(
            StatusCode::OK,
            &project.name,
            "This app works in the background. It has no pages to show here.",
        );
    }
    if let Some(pages) = &serving.pages {
        let dir =
            containers::release_dir(&state.config.data_dir, &project.id, live.number).join("app");
        let of_server = !matches!(*request.method(), Method::GET | Method::HEAD)
            || crate::codeserver::proxy::is_websocket(request.headers())
            || serving.is_the_servers(&path);
        if !of_server {
            let (found, root) = find_page(&dir, &dir.join(pages), subpath).await;
            let file = match found {
                Found::File(file) => Some(file),
                Found::Page(page) if opens_a_page(request.headers()) => Some(page),
                _ => None,
            };
            if let Some(file) = file {
                let page = !asked_by_a_script(request.headers());
                return send_page(&file, &root, site.base(), page).await;
            }
        }
    }
    let stream = match state.studio.port(&project.id, live.number).await {
        Some(port) => TcpStream::connect(("127.0.0.1", port)).await.ok(),
        None => None,
    };
    let stream = match stream {
        Some(stream) => Some(stream),
        None => match state.studio.port_again(&project.id, live.number).await {
            Some(port) => TcpStream::connect(("127.0.0.1", port)).await.ok(),
            None => None,
        },
    };
    let Some(stream) = stream else {
        return notice(
            StatusCode::BAD_GATEWAY,
            &project.name,
            "This app is not running right now. Try again in a moment.",
        );
    };
    let _ = stream.set_nodelay(true);
    let proto = match site {
        Site::Domain { proto, .. } => proto,
        Site::Path(_) => match state.config.public_url.as_deref() {
            Some(url) if url.starts_with("https://") => "https",
            _ => "http",
        },
    };
    let visitor = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| crate::auth::client_ip(request.headers(), info.0.ip(), &state.config));
    let (known, front) = serving.for_the_server(&path);
    let asked = request.headers().get(header::HOST).cloned();
    let mut response = proxy(stream, known, request, site, proto, visitor).await;
    if let Some(to) = response.headers().get(header::LOCATION) {
        let host = asked.as_ref().and_then(|host| host.to_str().ok());
        let back = to
            .to_str()
            .ok()
            .and_then(|to| with_front(to, front, site.base(), host.unwrap_or_default()))
            .and_then(|to| HeaderValue::from_str(&to).ok());
        if let Some(back) = back {
            response.headers_mut().insert(header::LOCATION, back);
        }
    }
    response
}

/// A redirect of a server that does not know what was taken off its paths
/// (`front`), with that in it again.
fn with_front(to: &str, front: &str, base: &str, host: &str) -> Option<String> {
    let own = own_path(to, host).filter(|_| !front.is_empty())?;
    let origin = to.strip_suffix(own).unwrap_or(to);
    let base = base.trim_end_matches('/');
    let rest = own.strip_prefix(base).unwrap_or(own);
    let knows = rest
        .strip_prefix(front)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'));
    (!knows).then(|| format!("{origin}{base}{front}{rest}"))
}

/// What a path is among a folder of pages.
enum Found {
    /// A file, or a folder's own page.
    File(PathBuf),
    /// No file, but what may be the address of a page that the app's first
    /// one draws itself.
    Page(PathBuf),
    Nothing(StatusCode, &'static str),
}

/// Whether a browser opens this as a page, and no script or picture asks.
fn opens_a_page(headers: &HeaderMap) -> bool {
    let value = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    match value("sec-fetch-mode") {
        Some(mode) => mode == "navigate",
        None => value("accept").is_some_and(|types| types.contains("text/html")),
    }
}

/// Whether a script asks, which shows what it gets inside its own page.
fn asked_by_a_script(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-dest")
        .is_some_and(|dest| dest == "empty")
}

/// Serve `subpath` from `root`, a folder of the project at `project_dir`.
async fn serve_static_from_dir(
    project_dir: &Path,
    root: &Path,
    subpath: &str,
    base_prefix: &str,
    page: bool,
) -> Response {
    let (found, root) = find_page(project_dir, root, subpath).await;
    match found {
        Found::File(file) | Found::Page(file) => send_page(&file, &root, base_prefix, page).await,
        Found::Nothing(status, why) => (status, why).into_response(),
    }
}

/// What `subpath` is in `root`, a folder of the project at `project_dir`, and
/// where that folder really is. The project folder is the anchor: a public
/// folder (or any part of its path) that is a link out of the project serves
/// nothing.
async fn find_page(project_dir: &Path, root: &Path, subpath: &str) -> (Found, PathBuf) {
    let nothing = |status, why| (Found::Nothing(status, why), PathBuf::new());
    let rel = subpath.trim_start_matches('/');
    let mut target = root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            // `.env`, `.git`, `.htpasswd`: part of the project, not of its
            // pages. `.well-known` is meant for the public.
            Component::Normal(part)
                if part.as_encoded_bytes().starts_with(b".") && part != ".well-known" =>
            {
                return nothing(StatusCode::NOT_FOUND, "file not found");
            }
            Component::Normal(part) => target.push(part),
            Component::CurDir => {}
            _ => return nothing(StatusCode::BAD_REQUEST, "invalid path"),
        }
    }

    let (Ok(canon_project), Ok(canon_root)) = (
        tokio::fs::canonicalize(project_dir).await,
        tokio::fs::canonicalize(root).await,
    ) else {
        return nothing(StatusCode::NOT_FOUND, "project directory not found");
    };
    if !canon_root.starts_with(&canon_project) {
        return nothing(
            StatusCode::NOT_FOUND,
            "the public folder is outside the project",
        );
    }

    if target.is_dir() {
        target = target.join("index.html");
    }

    let found = match tokio::fs::canonicalize(&target).await {
        Ok(p) if p.starts_with(&canon_root) && p.is_file() => Found::File(p),
        _ => {
            let looks_like_asset = rel
                .rsplit('/')
                .next()
                .is_some_and(|last| last.contains('.'));
            // The page apps fall back to, held to the same rule: a link
            // named index.html serves nothing from outside.
            match tokio::fs::canonicalize(canon_root.join("index.html")).await {
                Ok(p) if !looks_like_asset && p.starts_with(&canon_root) && p.is_file() => {
                    Found::Page(p)
                }
                _ => Found::Nothing(StatusCode::NOT_FOUND, "file not found"),
            }
        }
    };
    (found, canon_root)
}

/// A file of an app's pages, whose folder really is `canon_root`. `page`: a
/// browser opens it, and no script asks.
async fn send_page(chosen: &Path, canon_root: &Path, base_prefix: &str, page: bool) -> Response {
    let bytes = match tokio::fs::read(chosen).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::NOT_FOUND, "cannot read file").into_response(),
    };
    let mime = mime_guess::from_path(chosen).first_or_octet_stream();
    let is_html =
        mime.type_() == mime_guess::mime::TEXT && mime.subtype() == mime_guess::mime::HTML;
    let is_css = mime.type_() == mime_guess::mime::TEXT && mime.subtype() == mime_guess::mime::CSS;
    let is_js = (mime.type_() == mime_guess::mime::TEXT
        || mime.type_() == mime_guess::mime::APPLICATION)
        && matches!(mime.subtype().as_str(), "javascript" | "ecmascript");

    let body = if !base_prefix.is_empty() && is_html {
        rewrite_html(&String::from_utf8_lossy(&bytes), base_prefix, page).into_bytes()
    } else if !base_prefix.is_empty() && is_css {
        rewrite_css(&String::from_utf8_lossy(&bytes), base_prefix).into_bytes()
    } else if !base_prefix.is_empty() && is_js {
        rewrite_js_static_assets(&String::from_utf8_lossy(&bytes), canon_root, base_prefix)
            .into_bytes()
    } else {
        bytes
    };

    let mut resp = body.into_response();
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime.as_ref())
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if is_html {
            "no-cache"
        } else if base_prefix.starts_with("/api/studio/") {
            "private, no-cache"
        } else {
            "public, max-age=60"
        }),
    );
    headers.insert(
        HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("SAMEORIGIN"),
    );
    resp
}

/// Pass a request to the app's server and its answer back.
pub(super) async fn proxy<S>(
    stream: S,
    subpath: &str,
    mut request: Request,
    site: &Site,
    proto: &'static str,
    visitor: Option<IpAddr>,
) -> Response
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let bad = |message: String| {
        tracing::debug!(%message, "a web app did not answer");
        (StatusCode::BAD_GATEWAY, "the app did not answer").into_response()
    };
    let (mut sender, connection) =
        match hyper::client::conn::http1::handshake(TokioIo::new(stream)).await {
            Ok(pair) => pair,
            Err(e) => return bad(e.to_string()),
        };
    tokio::spawn(async move {
        let _ = connection.with_upgrades().await;
    });

    let query = request
        .uri()
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let path = format!("/{}{query}", subpath.trim_start_matches('/'));
    let socket = crate::codeserver::proxy::is_websocket(request.headers());
    let from_browser = socket
        .then(|| {
            request
                .extensions_mut()
                .remove::<hyper::upgrade::OnUpgrade>()
        })
        .flatten();
    let (parts, body) = request.into_parts();
    let is_head = parts.method == Method::HEAD;
    let page = !asked_by_a_script(&parts.headers);
    let mut headers = to_app(&parts.headers, site);
    let host = parts
        .headers
        .get(header::HOST)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("localhost"));
    let asked = host.to_str().unwrap_or_default().to_string();
    headers.insert(header::HOST, host);
    headers.insert("x-forwarded-proto", HeaderValue::from_static(proto));
    if let Site::Path(base) = site {
        if let Ok(prefix) = HeaderValue::from_str(base.trim_end_matches('/')) {
            headers.insert("x-forwarded-prefix", prefix);
        }
    }
    // The visitor as RAST knows them, not as the request claims.
    for name in ["x-forwarded-for", "x-real-ip"] {
        headers.remove(name);
        if let Some(ip) = visitor.and_then(|ip| HeaderValue::from_str(&ip.to_string()).ok()) {
            headers.insert(name, ip);
        }
    }
    if from_browser.is_some() {
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    }
    let mut outgoing = match hyper::Request::builder()
        .method(parts.method)
        .uri(path)
        .body(body)
    {
        Ok(outgoing) => outgoing,
        Err(e) => return bad(e.to_string()),
    };
    *outgoing.headers_mut() = headers;
    let mut incoming = match sender.send_request(outgoing).await {
        Ok(incoming) => incoming,
        Err(e) => return bad(e.to_string()),
    };

    if incoming.status() == StatusCode::SWITCHING_PROTOCOLS {
        let Some(from_browser) = from_browser else {
            return bad("an upgrade nobody asked for".into());
        };
        let from_app = hyper::upgrade::on(&mut incoming);
        tokio::spawn(async move {
            if let (Ok(browser), Ok(app)) = tokio::join!(from_browser, from_app) {
                crate::net::tunnel(TokioIo::new(browser), TokioIo::new(app)).await;
            }
        });
        let mut response = Response::new(Body::empty());
        *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
        let headers = response.headers_mut();
        *headers = to_browser(incoming.headers(), site, &asked);
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        return response;
    }
    let (parts, body) = incoming.into_parts();
    let mut resp_headers = to_browser(&parts.headers, site, &asked);
    if let Site::Path(base_prefix) = site {
        if !is_head && resp_headers.get(header::CONTENT_ENCODING).is_none() {
            let media_type = resp_headers
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.split(';').next())
                .map(|v| v.trim().to_ascii_lowercase());
            let declared_len = resp_headers
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<usize>().ok());
            if matches!(media_type.as_deref(), Some("text/html" | "text/css"))
                && declared_len.is_none_or(|n| n <= MAX_PROXY_REWRITE_BYTES)
            {
                if let Ok(bytes) =
                    axum::body::to_bytes(Body::new(body), MAX_PROXY_REWRITE_BYTES).await
                {
                    let text = String::from_utf8_lossy(&bytes);
                    let rewritten = if media_type.as_deref() == Some("text/html") {
                        rewrite_html(&text, base_prefix, page)
                    } else {
                        rewrite_css(&text, base_prefix)
                    };
                    let out = rewritten.into_bytes();
                    resp_headers.insert(header::CONTENT_LENGTH, HeaderValue::from(out.len()));
                    let mut response = Response::new(Body::from(out));
                    *response.status_mut() = parts.status;
                    *response.headers_mut() = resp_headers;
                    return response;
                }
                return bad("the app's page was too large to rewrite".into());
            }
        }
    }
    let mut response = Response::new(Body::new(body));
    *response.status_mut() = parts.status;
    *response.headers_mut() = resp_headers;
    response
}

const MAX_PROXY_REWRITE_BYTES: usize = 4 * 1024 * 1024;

/// The request's headers as the app gets them: under RAST's address never
/// the cookies, nor what says who is signed in to RAST.
fn to_app(from: &HeaderMap, site: &Site) -> HeaderMap {
    let shared = matches!(site, Site::Path(_));
    let mut to = HeaderMap::new();
    for (name, value) in from {
        let lower = name.as_str();
        if HOP_BY_HOP.contains(&lower)
            || (shared
                && (lower == "cookie" || lower == "x-csrf-token" || lower == "accept-encoding"))
            || lower == "x-forwarded-prefix"
            || lower.starts_with("x-rast-")
        {
            continue;
        }
        to.append(name.clone(), value.clone());
    }
    to
}

/// A cookie without its `Domain` when that would send it to RAST as well
/// (`Domain=example.com` from `shop.example.com`, RAST at
/// `desktop.example.com`).
fn own_cookie(cookie: &HeaderValue, rast_host: &str) -> HeaderValue {
    let reaches_rast = |part: &str| {
        let Some((name, domain)) = part.split_once('=') else {
            return false;
        };
        let domain = domain.trim().trim_start_matches('.').to_ascii_lowercase();
        name.trim().eq_ignore_ascii_case("domain")
            && (rast_host == domain
                || rast_host
                    .strip_suffix(&domain)
                    .is_some_and(|front| front.ends_with('.')))
    };
    let Ok(text) = cookie.to_str() else {
        return cookie.clone();
    };
    let kept: Vec<&str> = text.split(';').filter(|part| !reaches_rast(part)).collect();
    HeaderValue::from_str(&kept.join(";")).unwrap_or_else(|_| cookie.clone())
}

/// The path of a redirect that stays in the app: `/login`, or the same with
/// the host that the visitor asked (many frameworks write it out, and with
/// `http` behind a proxy).
fn own_path<'a>(to: &'a str, host: &str) -> Option<&'a str> {
    if to.starts_with('/') {
        return (!to.starts_with("//")).then_some(to);
    }
    let rest = to
        .strip_prefix("http://")
        .or_else(|| to.strip_prefix("https://"))?;
    let at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (asked, path) = rest.split_at(at);
    if host.is_empty() || !asked.eq_ignore_ascii_case(host) {
        return None;
    }
    match path {
        "" => Some("/"),
        path => path.starts_with('/').then_some(path),
    }
}

/// The app's response headers as the visitor, who asked `host`, gets them.
fn to_browser(from: &HeaderMap, site: &Site, host: &str) -> HeaderMap {
    let base_prefix = match site {
        Site::Path(base) => base,
        Site::Domain { proto, rast_host } => {
            let mut to = HeaderMap::new();
            for (name, value) in from {
                if HOP_BY_HOP.contains(&name.as_str()) {
                    continue;
                }
                let value = match (name, rast_host) {
                    (&header::SET_COOKIE, Some(rast)) => own_cookie(value, rast),
                    // Back to `http` would be blocked for a page's script.
                    (&header::LOCATION, _) => value
                        .to_str()
                        .ok()
                        .filter(|to| *proto == "https" && to.starts_with("http://"))
                        .and_then(|to| own_path(to, host))
                        .and_then(|path| {
                            HeaderValue::from_str(&format!("https://{host}{path}")).ok()
                        })
                        .unwrap_or_else(|| value.clone()),
                    _ => value.clone(),
                };
                to.append(name.clone(), value);
            }
            return to;
        }
    };
    let mut to = HeaderMap::new();
    for (name, value) in from {
        let lower = name.as_str();
        if HOP_BY_HOP.contains(&lower)
            || lower == "x-frame-options"
            || ORIGIN_STATE.contains(&lower)
        {
            continue;
        }
        // A redirect to the app's own `/login` is `/app/<slug>/login` here.
        if lower == "location" {
            if let Some(path) = value.to_str().ok().and_then(|to| own_path(to, host)) {
                let moved = if path.starts_with(base_prefix) {
                    path.to_string()
                } else {
                    format!("{}{path}", base_prefix.trim_end_matches('/'))
                };
                if let Ok(moved) = HeaderValue::from_str(&moved) {
                    to.append(name.clone(), moved);
                    continue;
                }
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

/// Response headers that would change RAST's own origin for the visitor
/// (its cookies, including `rast_session`, its storage, or the reach of a
/// service worker). The app's answer arrives on RAST's origin, so these
/// never pass, as in the package-app proxy (`apphost::proxy`).
const ORIGIN_STATE: &[&str] = &[
    "set-cookie",
    "set-cookie2",
    "clear-site-data",
    "service-worker-allowed",
];

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Prefix a root-absolute path (`/assets/app.js`) with `base_prefix`
/// (`/app/demo/`), leaving protocol-relative (`//cdn.example`), external,
/// relative, and already-prefixed URLs untouched.
fn prefix_path(url: &str, base_prefix: &str) -> Option<String> {
    if base_prefix.is_empty() || !url.starts_with('/') || url.starts_with("//") {
        return None;
    }
    let prefix = base_prefix.trim_end_matches('/');
    if url == prefix || url.starts_with(base_prefix) {
        return None;
    }
    Some(format!("{prefix}{url}"))
}

/// Rewrite root-absolute URLs in an HTML page served under `base_prefix`
/// (e.g. `/app/<slug>/` or `/api/studio/projects/<id>/preview/`), and inject
/// `<base href="...">` when absent so relative paths also stay under the app.
/// `page`: it is one, and no part that a script puts into one, whose `<base>`
/// is there already.
fn rewrite_html(html: &str, base_prefix: &str, page: bool) -> String {
    if base_prefix.is_empty() {
        return html.to_string();
    }
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + base_prefix.len() + 64);
    let mut i = 0;
    let mut has_base = false;
    let mut head_insert_at: Option<usize> = None;

    while i < bytes.len() {
        let Some(rel_lt) = html[i..].find('<') else {
            out.push_str(&html[i..]);
            break;
        };
        let lt = i + rel_lt;
        out.push_str(&html[i..lt]);

        if html[lt..].starts_with("<!--") {
            let end = html[lt + 4..]
                .find("-->")
                .map(|off| lt + 4 + off + 3)
                .unwrap_or(bytes.len());
            out.push_str(&html[lt..end]);
            i = end;
            continue;
        }
        if bytes
            .get(lt + 1)
            .is_some_and(|b| matches!(b, b'/' | b'!' | b'?'))
        {
            let end = html[lt + 1..]
                .find('>')
                .map(|off| lt + 1 + off + 1)
                .unwrap_or(bytes.len());
            out.push_str(&html[lt..end]);
            i = end;
            continue;
        }
        if !bytes.get(lt + 1).is_some_and(u8::is_ascii_alphabetic) {
            out.push('<');
            i = lt + 1;
            continue;
        }

        // Opening tag `<tag ...>`
        let mut p = lt + 1;
        while p < bytes.len()
            && (bytes[p].is_ascii_alphanumeric() || matches!(bytes[p], b'-' | b':' | b'_'))
        {
            p += 1;
        }
        let tag_raw = &html[lt + 1..p];
        let tag = tag_raw.to_ascii_lowercase();

        enum AttrPart<'a> {
            Raw(&'a str),
            Owned(String),
            Integrity(&'a str),
        }
        let mut parts: Vec<AttrPart<'_>> = Vec::new();
        let mut tag_rewrote_url = false;
        let mut self_closing = false;

        while p < bytes.len() {
            let ws_start = p;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p >= bytes.len() {
                parts.push(AttrPart::Raw(&html[ws_start..p]));
                break;
            }
            if bytes[p] == b'>' {
                parts.push(AttrPart::Raw(&html[ws_start..=p]));
                p += 1;
                break;
            }
            if bytes[p] == b'/' && bytes.get(p + 1) == Some(&b'>') {
                self_closing = true;
                parts.push(AttrPart::Raw(&html[ws_start..p + 2]));
                p += 2;
                break;
            }

            let attr_start = p;
            while p < bytes.len()
                && !bytes[p].is_ascii_whitespace()
                && !matches!(bytes[p], b'=' | b'>' | b'/')
            {
                p += 1;
            }
            if p == attr_start {
                // Unexpected stray char (e.g. lone `/`) inside tag; preserve it.
                parts.push(AttrPart::Raw(&html[ws_start..=p]));
                p += 1;
                continue;
            }
            let name_lower = html[attr_start..p].to_ascii_lowercase();
            let after_name = p;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if bytes.get(p) != Some(&b'=') {
                // Boolean attribute without value.
                parts.push(AttrPart::Raw(&html[ws_start..after_name]));
                p = after_name;
                continue;
            }
            p += 1; // skip '='
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            let eq_prefix = &html[attr_start..p];
            let (quote, val_start, val_end, next_p) = match bytes.get(p) {
                Some(&q @ (b'"' | b'\'')) => {
                    let vs = p + 1;
                    let ve = html[vs..]
                        .find(q as char)
                        .map(|off| vs + off)
                        .unwrap_or(bytes.len());
                    let np = if ve < bytes.len() { ve + 1 } else { ve };
                    (Some(q as char), vs, ve, np)
                }
                _ => {
                    let vs = p;
                    let mut ve = vs;
                    while ve < bytes.len() && !bytes[ve].is_ascii_whitespace() && bytes[ve] != b'>'
                    {
                        ve += 1;
                    }
                    (None, vs, ve, ve)
                }
            };
            let val = &html[val_start..val_end];
            let full_attr = &html[ws_start..next_p];
            p = next_p;

            if name_lower == "integrity" {
                parts.push(AttrPart::Integrity(full_attr));
                continue;
            }

            let rewritten = match name_lower.as_str() {
                "src" | "href" | "action" | "poster" | "data" | "xlink:href" => {
                    prefix_path(val.trim(), base_prefix)
                }
                "srcset" => rewrite_srcset(val, base_prefix),
                "style" => {
                    let css = rewrite_css(val, base_prefix);
                    (css != val).then_some(css)
                }
                _ => None,
            };

            if let Some(new_val) = rewritten {
                if matches!(name_lower.as_str(), "src" | "href") {
                    tag_rewrote_url = true;
                }
                let ws = &html[ws_start..attr_start];
                let rendered = match quote {
                    Some(q) => format!("{ws}{eq_prefix}{q}{new_val}{q}"),
                    None => format!("{ws}{eq_prefix}{new_val}"),
                };
                parts.push(AttrPart::Owned(rendered));
            } else {
                parts.push(AttrPart::Raw(full_attr));
            }
        }

        out.push('<');
        out.push_str(tag_raw);
        for part in parts {
            match part {
                AttrPart::Raw(s) => out.push_str(s),
                AttrPart::Owned(s) => out.push_str(&s),
                AttrPart::Integrity(s) => {
                    if !tag_rewrote_url {
                        out.push_str(s);
                    }
                }
            }
        }

        if tag == "base" {
            has_base = true;
        }
        if tag == "head" && !self_closing && head_insert_at.is_none() {
            head_insert_at = Some(out.len());
        }

        i = p;
        if !self_closing && matches!(tag.as_str(), "script" | "style") {
            let needle = if tag == "script" {
                "</script"
            } else {
                "</style"
            };
            let end = find_ascii_case_insensitive(&html[i..], needle)
                .map(|off| i + off)
                .unwrap_or(bytes.len());
            if tag == "style" {
                out.push_str(&rewrite_css(&html[i..end], base_prefix));
            } else {
                out.push_str(&html[i..end]);
            }
            i = end;
        }
    }

    if page && !has_base {
        let base_tag = format!("<base href=\"{}\">", html_escape(base_prefix));
        let pos = head_insert_at.unwrap_or(0);
        out.insert_str(pos, &base_tag);
    }
    out
}

fn find_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> Option<usize> {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return None;
    }
    h.windows(n.len()).position(|w| w.eq_ignore_ascii_case(n))
}

fn rewrite_srcset(val: &str, base_prefix: &str) -> Option<String> {
    let bytes = val.as_bytes();
    let mut out = String::with_capacity(val.len() + 32);
    let mut i = 0;
    let mut changed = false;

    while i < bytes.len() {
        let ws_start = i;
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        out.push_str(&val[ws_start..i]);
        if i >= bytes.len() {
            break;
        }
        let url_start = i;
        let is_data = val[i..].len() >= 5 && val[i..i + 5].eq_ignore_ascii_case("data:");
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && (is_data || bytes[i] != b',') {
            i += 1;
        }
        let url = &val[url_start..i];
        if let Some(prefixed) = prefix_path(url, base_prefix) {
            out.push_str(&prefixed);
            changed = true;
        } else {
            out.push_str(url);
        }
        // Descriptor up to the next comma.
        let desc_start = i;
        while i < bytes.len() && bytes[i] != b',' {
            i += 1;
        }
        out.push_str(&val[desc_start..i]);
    }
    changed.then_some(out)
}

/// Rewrite root-absolute `url(/...)` and `@import "/..."` references in CSS.
fn rewrite_css(css: &str, base_prefix: &str) -> String {
    if base_prefix.is_empty() {
        return css.to_string();
    }
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len() + 32);
    let mut i = 0;

    while i < bytes.len() {
        // Comments `/* ... */`
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = css[i + 2..]
                .find("*/")
                .map(|off| i + 2 + off + 2)
                .unwrap_or(bytes.len());
            out.push_str(&css[i..end]);
            i = end;
            continue;
        }
        // Quoted strings outside url()/@import
        if matches!(bytes[i], b'"' | b'\'') {
            let end = scan_quoted(css, i);
            out.push_str(&css[i..end]);
            i = end;
            continue;
        }
        // `@import "/..."` or `@import '/...'`
        if bytes[i] == b'@'
            && bytes.len() >= i + 7
            && css[i..i + 7].eq_ignore_ascii_case("@import")
            && bytes.get(i + 7).is_some_and(u8::is_ascii_whitespace)
        {
            let mut p = i + 7;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if bytes.get(p).is_some_and(|b| matches!(b, b'"' | b'\'')) {
                out.push_str(&css[i..p]);
                let end = scan_quoted(css, p);
                emit_rewritten_quoted(&css[p..end], base_prefix, &mut out);
                i = end;
                continue;
            }
        }
        // `url(...)`
        if (bytes[i] == b'u' || bytes[i] == b'U')
            && bytes.len() >= i + 4
            && css[i..i + 4].eq_ignore_ascii_case("url(")
            && !i.checked_sub(1).is_some_and(|prev| {
                bytes[prev].is_ascii_alphanumeric() || matches!(bytes[prev], b'_' | b'-')
            })
        {
            let mut p = i + 4;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            out.push_str(&css[i..p]);
            if bytes.get(p).is_some_and(|b| matches!(b, b'"' | b'\'')) {
                let end = scan_quoted(css, p);
                emit_rewritten_quoted(&css[p..end], base_prefix, &mut out);
                i = end;
                continue;
            }
            let url_start = p;
            while p < bytes.len() && !bytes[p].is_ascii_whitespace() && bytes[p] != b')' {
                p += 1;
            }
            let url = &css[url_start..p];
            if let Some(prefixed) = prefix_path(url, base_prefix) {
                out.push_str(&prefixed);
            } else {
                out.push_str(url);
            }
            i = p;
            continue;
        }
        let ch = css[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn scan_quoted(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let quote = bytes[start];
    let mut p = start + 1;
    while p < bytes.len() {
        if bytes[p] == b'\\' {
            p = (p + 2).min(bytes.len());
            continue;
        }
        if bytes[p] == quote {
            return p + 1;
        }
        p += 1;
    }
    bytes.len()
}

fn emit_rewritten_quoted(quoted: &str, base_prefix: &str, out: &mut String) {
    if quoted.len() >= 2 && quoted.as_bytes()[0] == quoted.as_bytes()[quoted.len() - 1] {
        let q = quoted.as_bytes()[0] as char;
        let inner = &quoted[1..quoted.len() - 1];
        if let Some(prefixed) = prefix_path(inner.trim(), base_prefix) {
            out.push(q);
            out.push_str(&prefixed);
            out.push(q);
            return;
        }
    }
    out.push_str(quoted);
}

/// Rewrite root-absolute static asset string literals in JavaScript bundles
/// (such as Vite's `"/assets/hero-xxx.png"` or `"/icons.svg"`) ONLY when the
/// referenced path actually exists on disk inside `canon_root`.
///
/// Checking against `canon_root` ensures client-side router paths (`"/"`,
/// `"/about"`) and API paths (`API_BASE + "/users"`) are never altered.
fn rewrite_js_static_assets(js: &str, canon_root: &Path, base_prefix: &str) -> String {
    if base_prefix.is_empty() {
        return js.to_string();
    }
    let prefix = base_prefix.trim_end_matches('/');
    let bytes = js.as_bytes();
    let mut out = String::with_capacity(js.len() + 64);
    let mut i = 0;
    let mut regex_allowed = true;
    let mut template_braces: Vec<usize> = Vec::new();
    let mut cache: HashMap<&str, bool> = HashMap::new();

    while i < bytes.len() {
        let b = bytes[i];

        // Line comment `// ...`
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let end = js[i + 2..]
                .find('\n')
                .map(|off| i + 2 + off + 1)
                .unwrap_or(bytes.len());
            out.push_str(&js[i..end]);
            i = end;
            continue;
        }
        // Block comment `/* ... */`
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = js[i + 2..]
                .find("*/")
                .map(|off| i + 2 + off + 2)
                .unwrap_or(bytes.len());
            out.push_str(&js[i..end]);
            i = end;
            continue;
        }
        // Whitespace
        if b.is_ascii_whitespace() {
            out.push(b as char);
            i += 1;
            continue;
        }
        // Single- or double-quoted string literal
        if matches!(b, b'"' | b'\'') {
            let end = scan_quoted(js, i);
            let slice = &js[i..end];
            if slice.len() >= 2 && slice.as_bytes()[0] == slice.as_bytes()[slice.len() - 1] {
                let inner = &slice[1..slice.len() - 1];
                if static_asset_exists(inner, canon_root, base_prefix, false, &mut cache) {
                    out.push(b as char);
                    out.push_str(prefix);
                    out.push_str(inner);
                    out.push(b as char);
                } else {
                    out.push_str(slice);
                }
            } else {
                out.push_str(slice);
            }
            i = end;
            regex_allowed = false;
            continue;
        }
        // Template literal `` `...` ``
        if b == b'`' {
            let (end, hit_expr) = scan_template_chunk(js, i + 1);
            let inner = &js[i + 1..end];
            let rewrite = if hit_expr {
                static_asset_exists(inner, canon_root, base_prefix, true, &mut cache)
            } else {
                static_asset_exists(inner, canon_root, base_prefix, false, &mut cache)
            };
            out.push('`');
            if rewrite {
                out.push_str(prefix);
            }
            out.push_str(inner);
            if hit_expr {
                out.push_str("${");
                i = end + 2;
                template_braces.push(0);
                regex_allowed = true;
            } else if end < bytes.len() {
                out.push('`');
                i = end + 1;
                regex_allowed = false;
            } else {
                i = end;
                regex_allowed = false;
            }
            continue;
        }
        // Closing `}` inside a template literal `${ ... }` expression
        if b == b'}' && !template_braces.is_empty() {
            if *template_braces.last().unwrap() == 0 {
                template_braces.pop();
                out.push('}');
                let (end, hit_expr) = scan_template_chunk(js, i + 1);
                out.push_str(&js[i + 1..end]);
                if hit_expr {
                    out.push_str("${");
                    i = end + 2;
                    template_braces.push(0);
                    regex_allowed = true;
                } else if end < bytes.len() {
                    out.push('`');
                    i = end + 1;
                    regex_allowed = false;
                } else {
                    i = end;
                    regex_allowed = false;
                }
            } else {
                *template_braces.last_mut().unwrap() -= 1;
                out.push('}');
                i += 1;
                regex_allowed = true;
            }
            continue;
        }
        if b == b'{' && !template_braces.is_empty() {
            *template_braces.last_mut().unwrap() += 1;
            out.push('{');
            i += 1;
            regex_allowed = true;
            continue;
        }
        // Regex literal `/pattern/flags`
        if b == b'/' && regex_allowed {
            let mut p = i + 1;
            let mut in_class = false;
            let mut closed = false;
            while p < bytes.len() {
                match bytes[p] {
                    b'\\' => {
                        p = (p + 2).min(bytes.len());
                    }
                    b'[' => {
                        in_class = true;
                        p += 1;
                    }
                    b']' => {
                        in_class = false;
                        p += 1;
                    }
                    b'/' if !in_class => {
                        p += 1;
                        while p < bytes.len() && bytes[p].is_ascii_alphabetic() {
                            p += 1;
                        }
                        closed = true;
                        break;
                    }
                    b'\n' | b'\r' => break,
                    _ => p += 1,
                }
            }
            if closed {
                out.push_str(&js[i..p]);
                i = p;
                regex_allowed = false;
                continue;
            }
            // Fallback: treat as `/` operator
            out.push('/');
            i += 1;
            regex_allowed = true;
            continue;
        }
        // Identifier or keyword
        if b.is_ascii_alphabetic() || matches!(b, b'_' | b'$') {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'$'))
            {
                i += 1;
            }
            let ident = &js[start..i];
            out.push_str(ident);
            regex_allowed = matches!(
                ident,
                "return"
                    | "case"
                    | "throw"
                    | "in"
                    | "of"
                    | "typeof"
                    | "void"
                    | "delete"
                    | "new"
                    | "yield"
                    | "await"
                    | "else"
                    | "do"
                    | "export"
                    | "default"
            );
            continue;
        }
        // Number literal
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'.' | b'_'))
            {
                i += 1;
            }
            out.push_str(&js[start..i]);
            regex_allowed = false;
            continue;
        }
        // `++` / `--`
        if matches!(b, b'+' | b'-') && bytes.get(i + 1) == Some(&b) {
            out.push_str(&js[i..i + 2]);
            i += 2;
            regex_allowed = false;
            continue;
        }
        if matches!(b, b')' | b']') {
            out.push(b as char);
            i += 1;
            regex_allowed = false;
            continue;
        }
        if b < 0x80 {
            out.push(b as char);
            i += 1;
            regex_allowed = true;
            continue;
        }
        let ch = js[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
        regex_allowed = false;
    }
    out
}

/// Scan inside a JS template literal starting at `start`, stopping at an
/// unescaped `` ` `` (`hit_expr = false`) or `${` (`hit_expr = true`).
fn scan_template_chunk(js: &str, start: usize) -> (usize, bool) {
    let bytes = js.as_bytes();
    let mut p = start;
    while p < bytes.len() {
        match bytes[p] {
            b'\\' => p = (p + 2).min(bytes.len()),
            b'`' => return (p, false),
            b'$' if bytes.get(p + 1) == Some(&b'{') => return (p, true),
            _ => p += 1,
        }
    }
    (bytes.len(), false)
}

fn static_asset_exists<'a>(
    raw: &'a str,
    canon_root: &Path,
    base_prefix: &str,
    require_dir_slash: bool,
    cache: &mut HashMap<&'a str, bool>,
) -> bool {
    if raw.contains(['\\', '\n', '\r']) || raw.bytes().any(|b| b.is_ascii_whitespace()) {
        return false;
    }
    if prefix_path(raw, base_prefix).is_none() {
        return false;
    }
    let path_part = raw.split(['?', '#']).next().unwrap_or("");
    if require_dir_slash && !path_part.ends_with('/') {
        return false;
    }
    if let Some(&hit) = cache.get(path_part) {
        return hit;
    }
    let rel = path_part.trim_start_matches('/');
    if rel.is_empty() {
        cache.insert(path_part, false);
        return false;
    }
    let mut candidate = canon_root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(part)
                if !part.as_encoded_bytes().starts_with(b".") || part == ".well-known" =>
            {
                candidate.push(part);
            }
            _ => {
                cache.insert(path_part, false);
                return false;
            }
        }
    }
    let exists = std::fs::canonicalize(&candidate).is_ok_and(|canon| {
        canon.starts_with(canon_root)
            && if path_part.ends_with('/') {
                canon.is_dir()
            } else {
                canon.is_file()
            }
    });
    cache.insert(path_part, exists);
    exists
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn a_redirect_gets_back_what_was_taken_off() {
        let host = "shop.example.com";
        for (to, base, want) in [
            ("/login", "", Some("/api/login")),
            ("/app/shop/login", "/app/shop/", Some("/app/shop/api/login")),
            (
                "https://shop.example.com/login?next=/a",
                "",
                Some("https://shop.example.com/api/login?next=/a"),
            ),
            (
                "https://shop.example.com",
                "",
                Some("https://shop.example.com/api/"),
            ),
            // It knows its front, or leads away.
            ("/api/login", "", None),
            ("https://accounts.example.com/login", "", None),
            ("//cdn.example.com/x", "", None),
        ] {
            assert_eq!(with_front(to, "/api", base, host).as_deref(), want, "{to}");
        }
        assert_eq!(with_front("/login", "", "", host), None);
    }

    /// Audit: src/studio/serve.rs:proxy_to_loopback:set-cookie-passthrough (#30)
    /// A running project's answer reaches the visitor on RAST's origin
    /// without the headers that would set RAST's cookies (a `rast_session`
    /// of the owner's choosing), clear its storage or widen a service worker.
    #[tokio::test]
    async fn a_project_server_never_sets_rasts_cookies() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 4096];
            let n = socket.read(&mut request).await.unwrap();
            let seen = String::from_utf8_lossy(&request[..n]).to_ascii_lowercase();
            assert!(!seen.contains("visitors-token"), "{seen}");
            assert!(seen.contains("x-forwarded-prefix: /app/demo"), "{seen}");
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\n\
                      Content-Type: text/plain\r\n\
                      Set-Cookie: rast_session=owners-token; Path=/api; HttpOnly\r\n\
                      Set-Cookie: theme=dark\r\n\
                      Clear-Site-Data: \"cookies\", \"storage\"\r\n\
                      Service-Worker-Allowed: /\r\n\
                      X-App: kept\r\n\
                      Location: /login\r\n\
                      Content-Length: 5\r\n\
                      Connection: close\r\n\r\nhello",
                )
                .await
                .unwrap();
        });
        let request = Request::builder()
            .uri("/app/demo/")
            .header(header::COOKIE, "rast_session=visitors-token")
            .body(Body::empty())
            .unwrap();
        let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let response = proxy(
            stream,
            "/",
            request,
            &Site::Path("/app/demo/".into()),
            "https",
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        for name in ["set-cookie", "clear-site-data", "service-worker-allowed"] {
            assert!(headers.get(name).is_none(), "{name}: {headers:?}");
        }
        assert_eq!(headers.get("x-app").unwrap(), "kept");
        assert_eq!(headers.get(header::LOCATION).unwrap(), "/app/demo/login");
        assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), "text/plain");
    }

    #[test]
    fn an_app_at_its_own_domain_keeps_its_cookies_to_itself() {
        let site = Site::Domain {
            proto: "https",
            rast_host: Some("desktop.example.com".into()),
        };
        let mut headers = HeaderMap::new();
        headers.append("cookie", HeaderValue::from_static("sid=1"));
        headers.append("x-rast-user", HeaderValue::from_static("admin"));
        let seen = to_app(&headers, &site);
        assert_eq!(seen.get("cookie").unwrap(), "sid=1");
        assert!(seen.get("x-rast-user").is_none());

        let mut headers = HeaderMap::new();
        for cookie in [
            "a=1; Domain=.Example.com; Path=/",
            "b=2; Domain=shop.example.com; Secure",
            "c=3; Path=/; HttpOnly",
        ] {
            headers.append(header::SET_COOKIE, HeaderValue::from_static(cookie));
        }
        headers.append(header::LOCATION, HeaderValue::from_static("/login"));
        headers.append("x-frame-options", HeaderValue::from_static("DENY"));
        let sent = to_browser(&headers, &site, "shop.example.com");
        let cookies: Vec<_> = sent.get_all(header::SET_COOKIE).iter().collect();
        assert_eq!(
            cookies,
            [
                "a=1; Path=/",
                "b=2; Domain=shop.example.com; Secure",
                "c=3; Path=/; HttpOnly"
            ]
        );
        assert_eq!(sent.get(header::LOCATION).unwrap(), "/login");
        assert_eq!(sent.get("x-frame-options").unwrap(), "DENY");
    }

    #[test]
    fn redirects_that_name_the_host_stay_in_the_app() {
        let moved = |site: &Site, host: &str, to: &'static str| {
            let mut headers = HeaderMap::new();
            headers.append(header::LOCATION, HeaderValue::from_static(to));
            let sent = to_browser(&headers, site, host);
            sent[header::LOCATION].to_str().unwrap().to_string()
        };
        let site = Site::Path("/app/demo/".into());
        let host = "desktop.example.com";
        for (from, to) in [
            (
                "http://desktop.example.com/login?a=1",
                "/app/demo/login?a=1",
            ),
            ("https://Desktop.example.com", "/app/demo/"),
            ("https://desktop.example.com/app/demo/x", "/app/demo/x"),
            ("/app/demo/x", "/app/demo/x"),
            (
                "https://desktop.example.com.evil.example/x",
                "https://desktop.example.com.evil.example/x",
            ),
            ("https://github.com/login", "https://github.com/login"),
            ("//other.example/x", "//other.example/x"),
            ("next", "next"),
        ] {
            assert_eq!(moved(&site, host, from), to, "{from}");
        }
        let domain = |proto| Site::Domain {
            proto,
            rast_host: None,
        };
        let host = "shop.example.com";
        let (plain, other) = ("http://shop.example.com/login", "http://other.example/");
        assert_eq!(
            moved(&domain("https"), host, plain),
            "https://shop.example.com/login"
        );
        assert_eq!(moved(&domain("http"), host, plain), plain);
        assert_eq!(moved(&domain("https"), host, other), other);
    }

    #[test]
    fn html_rewriting_prefixes_root_absolute_urls_and_keeps_scripts_and_external_links() {
        let html = r#"<!doctype html>
<html lang="en">
  <head lang="en">
    <link rel="icon" href="/favicon.svg" />
    <script type="module" crossorigin src="/assets/index-abc.js" integrity="sha384-local"></script>
    <link rel="stylesheet" href="/assets/index-abc.css">
    <script src="https://cdn.example.com/lib.js" integrity="sha384-cdn"></script>
    <link rel="stylesheet" href="//cdn.example.com/style.css">
    <style>.hero{background:url(/assets/bg.png)}</style>
  </head>
  <body>
    <img src="/assets/logo.png" srcset="/assets/logo-1x.png 1x, /assets/logo-2x.png 2x">
    <a href="/">Home</a>
    <a href="/app/web-cetaphil/already">Already</a>
    <div style="background-image: url('/assets/tile.svg')"></div>
    <script>const x = "<a href='/not-rewritten'></a>";</script>
  </body>
</html>"#;

        let out = rewrite_html(html, "/app/web-cetaphil/", true);
        assert!(out.contains(r#"<head lang="en"><base href="/app/web-cetaphil/">"#));
        assert!(out.contains(r#"href="/app/web-cetaphil/favicon.svg""#));
        assert!(out.contains(r#"src="/app/web-cetaphil/assets/index-abc.js""#));
        assert!(
            !out.contains("sha384-local"),
            "local SRI should be stripped"
        );
        assert!(out.contains(r#"src="https://cdn.example.com/lib.js" integrity="sha384-cdn""#));
        assert!(out.contains(r#"href="//cdn.example.com/style.css""#));
        assert!(out.contains(r#"href="/app/web-cetaphil/assets/index-abc.css""#));
        assert!(out.contains("url(/app/web-cetaphil/assets/bg.png)"));
        assert!(out.contains(r#"src="/app/web-cetaphil/assets/logo.png""#));
        assert!(out.contains(
            r#"srcset="/app/web-cetaphil/assets/logo-1x.png 1x, /app/web-cetaphil/assets/logo-2x.png 2x""#
        ));
        assert!(out.contains(r#"<a href="/app/web-cetaphil/">Home</a>"#));
        assert!(out.contains(r#"<a href="/app/web-cetaphil/already">Already</a>"#));
        assert!(out.contains("url('/app/web-cetaphil/assets/tile.svg')"));
        assert!(out.contains(r#"const x = "<a href='/not-rewritten'></a>";"#));

        // Existing `<base href="/">` is rewritten in place without inserting a second `<base>`.
        let with_base = r#"<html><head><base href="/"></head></html>"#;
        let out_base = rewrite_html(with_base, "/api/studio/projects/1/preview/", true);
        assert_eq!(
            out_base,
            r#"<html><head><base href="/api/studio/projects/1/preview/"></head></html>"#
        );
    }

    #[test]
    fn css_rewriting_prefixes_root_absolute_urls_and_imports() {
        let css = r#"/* url(/ignored-comment.png) */
@import "/assets/theme.css";
.a { background: url(/assets/a.png); }
.b { background: url("/assets/b.png"); }
.c { background: url('//cdn.example/c.png'); }
.d { background: url(data:image/png;base64,AAA); }
.e::after { content: "url(/not-a-url.png)"; }
.f { background: url(/app/demo/assets/already.png); }"#;

        let out = rewrite_css(css, "/app/demo/");
        assert!(out.contains("/* url(/ignored-comment.png) */"));
        assert!(out.contains(r#"@import "/app/demo/assets/theme.css";"#));
        assert!(out.contains("url(/app/demo/assets/a.png)"));
        assert!(out.contains(r#"url("/app/demo/assets/b.png")"#));
        assert!(out.contains("url('//cdn.example/c.png')"));
        assert!(out.contains("url(data:image/png;base64,AAA)"));
        assert!(out.contains(r#"content: "url(/not-a-url.png)""#));
        assert!(out.contains("url(/app/demo/assets/already.png)"));
    }

    #[test]
    fn js_rewriting_only_prefixes_paths_that_exist_in_the_release() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(root.join("icons.svg"), "<svg/>").unwrap();
        std::fs::write(root.join("assets/hero.png"), b"png").unwrap();
        let canon = std::fs::canonicalize(root).unwrap();

        let js = r#"var re = /"(?:[^"\\]|\\[^])*"|'(?:[^'\\]|\\[^])*'|\/assets\/hero.png/;
var lo = `/icons.svg`, uo = `/assets/hero.png`, hash = "/icons.svg#github";
var dyn = `/assets/${name}.png`, api = base + "/users", home = "/";
var already = "/app/demo/icons.svg", ext = "//cdn.example/icons.svg";"#;

        let out = rewrite_js_static_assets(js, &canon, "/app/demo/");
        assert!(out
            .contains(r#"var re = /"(?:[^"\\]|\\[^])*"|'(?:[^'\\]|\\[^])*'|\/assets\/hero.png/;"#));
        assert!(out.contains("lo = `/app/demo/icons.svg`"));
        assert!(out.contains("uo = `/app/demo/assets/hero.png`"));
        assert!(out.contains(r#"hash = "/app/demo/icons.svg#github""#));
        assert!(out.contains("dyn = `/app/demo/assets/${name}.png`"));
        assert!(out.contains(r#"api = base + "/users""#));
        assert!(out.contains(r#"home = "/""#));
        assert!(out.contains(r#"already = "/app/demo/icons.svg""#));
        assert!(out.contains(r#"ext = "//cdn.example/icons.svg""#));
    }

    #[tokio::test]
    async fn proxied_html_under_path_prefix_rewrites_asset_urls_and_updates_length() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 4096];
            let n = socket.read(&mut request).await.unwrap();
            let seen = String::from_utf8_lossy(&request[..n]).to_ascii_lowercase();
            assert!(!seen.contains("accept-encoding"), "{seen}");
            let body = r#"<!doctype html><html><head><script type="module" src="/build/app.js"></script></head><body></body></html>"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        });
        let request = Request::builder()
            .uri("/app/demo/login")
            .header(header::ACCEPT_ENCODING, "gzip, br")
            .body(Body::empty())
            .unwrap();
        let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let response = proxy(
            stream,
            "/login",
            request,
            &Site::Path("/app/demo/".into()),
            "https",
            None,
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let declared: usize = response
            .headers()
            .get(header::CONTENT_LENGTH)
            .unwrap()
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(declared, bytes.len());
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains(r#"<base href="/app/demo/">"#), "{text}");
        assert!(text.contains(r#"src="/app/demo/build/app.js""#), "{text}");
    }

    /// Flask sends every text as HTML: a script that asked for one shows it
    /// as it is.
    #[tokio::test]
    async fn what_a_script_asks_for_gets_no_base() {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut request = vec![0u8; 4096];
                let _ = socket.read(&mut request).await.unwrap();
                let body = r#"<a href="/orders">3 orders</a>"#;
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let ask = async |dest: &str| -> String {
            let request = Request::builder()
                .uri("/app/demo/part")
                .header("sec-fetch-dest", dest)
                .body(Body::empty())
                .unwrap();
            let stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let site = Site::Path("/app/demo/".into());
            let response = proxy(stream, "/part", request, &site, "https", None).await;
            let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await;
            String::from_utf8(bytes.unwrap().to_vec()).unwrap()
        };
        let links = r#"<a href="/app/demo/orders">3 orders</a>"#;
        assert_eq!(ask("empty").await, links);
        let page = format!(r#"<base href="/app/demo/">{links}"#);
        assert_eq!(ask("document").await, page);
    }
}
