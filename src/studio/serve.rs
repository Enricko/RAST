//! A deployed app's pages: files of a release without a server, or the way
//! to the app's own server in its container, WebSockets included.

use std::path::{Component, Path};

use axum::{
    body::Body,
    extract::Request,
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

/// Answer a request for the project's live release. `base_prefix` is the
/// address it is served at (`/app/<slug>/`).
pub async fn serve_project_request(
    state: &AppState,
    project: &SandboxProject,
    subpath: &str,
    request: Request,
    base_prefix: &str,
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
        let root = dir.join(&live.public_dir);
        return serve_static_from_dir(&dir, &root, subpath, base_prefix).await;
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
    let proto = match state.config.public_url.as_deref() {
        Some(url) if url.starts_with("https://") => "https",
        _ => "http",
    };
    proxy(stream, subpath, request, base_prefix, proto).await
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
    base_prefix: &str,
    proto: &'static str,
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
    let mut headers = to_app(&parts.headers);
    let host = parts
        .headers
        .get(header::HOST)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("localhost"));
    headers.insert(header::HOST, host);
    headers.insert("x-forwarded-proto", HeaderValue::from_static(proto));
    if let Ok(prefix) = HeaderValue::from_str(base_prefix.trim_end_matches('/')) {
        headers.insert("x-forwarded-prefix", prefix);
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
        *headers = to_browser(incoming.headers(), base_prefix);
        headers.insert(header::CONNECTION, HeaderValue::from_static("upgrade"));
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        return response;
    }
    let (parts, body) = incoming.into_parts();
    let mut response = Response::new(Body::new(body));
    *response.status_mut() = parts.status;
    *response.headers_mut() = to_browser(&parts.headers, base_prefix);
    response
}

/// The request's headers as the app gets them: never RAST's cookies, nor
/// what says who is signed in to RAST.
fn to_app(from: &HeaderMap) -> HeaderMap {
    let mut to = HeaderMap::new();
    for (name, value) in from {
        let lower = name.as_str();
        if HOP_BY_HOP.contains(&lower)
            || lower == "cookie"
            || lower == "x-csrf-token"
            || lower == "x-forwarded-prefix"
            || lower.starts_with("x-rast-")
        {
            continue;
        }
        to.append(name.clone(), value.clone());
    }
    to
}

/// The app's response headers as the visitor gets them.
fn to_browser(from: &HeaderMap, base_prefix: &str) -> HeaderMap {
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
            if let Some(path) = value
                .to_str()
                .ok()
                .filter(|to| to.starts_with('/') && !to.starts_with("//"))
                .filter(|to| !to.starts_with(base_prefix))
            {
                let moved = format!("{}{path}", base_prefix.trim_end_matches('/'));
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
        let response = proxy(stream, "/", request, "/app/demo/", "https").await;
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        for name in ["set-cookie", "clear-site-data", "service-worker-allowed"] {
            assert!(headers.get(name).is_none(), "{name}: {headers:?}");
        }
        assert_eq!(headers.get("x-app").unwrap(), "kept");
        assert_eq!(headers.get(header::LOCATION).unwrap(), "/app/demo/login");
        assert_eq!(headers.get(header::CONTENT_TYPE).unwrap(), "text/plain");
    }
}
