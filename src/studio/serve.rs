//! A deployed app's pages: files of a release without a server, or the way
//! to the app's own server in its container, WebSockets included.

use std::{
    net::{IpAddr, SocketAddr},
    path::{Component, Path},
};

use axum::{
    body::Body,
    extract::{ConnectInfo, Request},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use super::{containers, deploy, SandboxProject};
use crate::state::AppState;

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
    state: &AppState,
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
    state: &AppState,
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
    state: &AppState,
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
        return serve_static_from_dir(&dir, &root, subpath, site.base()).await;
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
    proxy(stream, subpath, request, site, proto, visitor).await
}

/// Serve `subpath` from `root`, a folder of the project at `project_dir`.
/// The project folder is the anchor: a public folder (or any part of its
/// path) that is a link out of the project serves nothing.
async fn serve_static_from_dir(
    project_dir: &Path,
    root: &Path,
    subpath: &str,
    base_prefix: &str,
) -> Response {
    let rel = subpath.trim_start_matches('/');
    let mut target = root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            // `.env`, `.git`, `.htpasswd`: part of the project, not of its
            // pages. `.well-known` is meant for the public.
            Component::Normal(part)
                if part.as_encoded_bytes().starts_with(b".") && part != ".well-known" =>
            {
                return (StatusCode::NOT_FOUND, "file not found").into_response();
            }
            Component::Normal(part) => target.push(part),
            Component::CurDir => {}
            _ => return (StatusCode::BAD_REQUEST, "invalid path").into_response(),
        }
    }

    let (Ok(canon_project), Ok(canon_root)) = (
        tokio::fs::canonicalize(project_dir).await,
        tokio::fs::canonicalize(root).await,
    ) else {
        return (StatusCode::NOT_FOUND, "project directory not found").into_response();
    };
    if !canon_root.starts_with(&canon_project) {
        return (
            StatusCode::NOT_FOUND,
            "the public folder is outside the project",
        )
            .into_response();
    }

    if target.is_dir() {
        target = target.join("index.html");
    }

    let chosen = match tokio::fs::canonicalize(&target).await {
        Ok(p) if p.starts_with(&canon_root) && p.is_file() => p,
        _ => {
            let looks_like_asset = rel
                .rsplit('/')
                .next()
                .is_some_and(|last| last.contains('.'));
            // The page apps fall back to, held to the same rule: a link
            // named index.html serves nothing from outside.
            match tokio::fs::canonicalize(canon_root.join("index.html")).await {
                Ok(p) if !looks_like_asset && p.starts_with(&canon_root) && p.is_file() => p,
                _ => return (StatusCode::NOT_FOUND, "file not found").into_response(),
            }
        }
    };

    let bytes = match tokio::fs::read(&chosen).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::NOT_FOUND, "cannot read file").into_response(),
    };
    let mime = mime_guess::from_path(&chosen).first_or_octet_stream();
    let is_html =
        mime.type_() == mime_guess::mime::TEXT && mime.subtype() == mime_guess::mime::HTML;

    let body = if is_html {
        let html = String::from_utf8_lossy(&bytes);
        let lower = html.to_ascii_lowercase();
        if !lower.contains("<base ") && !base_prefix.is_empty() {
            let base_tag = format!("<base href=\"{}\">", html_escape(base_prefix));
            if let Some(pos) = lower.find("<head>") {
                let mut out = String::with_capacity(html.len() + base_tag.len());
                out.push_str(&html[..pos + 6]);
                out.push_str(&base_tag);
                out.push_str(&html[pos + 6..]);
                out.into_bytes()
            } else {
                format!("{base_tag}{html}").into_bytes()
            }
        } else {
            bytes
        }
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
async fn proxy(
    stream: TcpStream,
    subpath: &str,
    mut request: Request,
    site: &Site,
    proto: &'static str,
    visitor: Option<IpAddr>,
) -> Response {
    let bad = |message: String| {
        tracing::debug!(%message, "a web app did not answer");
        (StatusCode::BAD_GATEWAY, "the app did not answer").into_response()
    };
    let _ = stream.set_nodelay(true);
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
                let _ = tokio::io::copy_bidirectional(
                    &mut TokioIo::new(browser),
                    &mut TokioIo::new(app),
                )
                .await;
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
    let mut response = Response::new(Body::new(body));
    *response.status_mut() = parts.status;
    *response.headers_mut() = to_browser(&parts.headers, site, &asked);
    response
}

/// The request's headers as the app gets them: under RAST's address never
/// the cookies, nor what says who is signed in to RAST.
fn to_app(from: &HeaderMap, site: &Site) -> HeaderMap {
    let shared = matches!(site, Site::Path(_));
    let mut to = HeaderMap::new();
    for (name, value) in from {
        let lower = name.as_str();
        if HOP_BY_HOP.contains(&lower)
            || (shared && (lower == "cookie" || lower == "x-csrf-token"))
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
}
