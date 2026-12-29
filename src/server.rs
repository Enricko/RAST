//! Static asset serving: the frontend is embedded in the binary for release
//! builds (and read from `frontend/dist` in debug builds). And how RAST
//! listens until it is asked to stop ([`listen_until`]).

use std::{
    borrow::Cow,
    future::{Future, IntoFuture},
    net::SocketAddr,
    time::Duration,
};

use axum::{
    body::Bytes,
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode, Uri},
    response::{IntoResponse, Response},
    Router,
};
use rust_embed::RustEmbed;
use tokio::net::TcpListener;

use crate::{encoding, state::AppState};

#[derive(RustEmbed)]
#[folder = "frontend/dist/"]
struct Assets;

/// The page's policy. Frames may show RAST itself and HTTPS sites (AI
/// Agent's panel shows web pages that allow it, each in a sandboxed frame of
/// its own origin, which reaches nothing of RAST's; an app's own address, see
/// `apphost::site`), and names on the person's own computer; scripts, styles and
/// connections stay RAST's own.
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'; media-src 'self' blob:; \
frame-src 'self' https: http://*.localhost:*; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// How long requests that still run may go on once RAST is asked to stop.
/// Ordinary ones take milliseconds. One that never ends by itself (a paused
/// download or video, a half sent upload) would hold the stop until systemd
/// kills RAST, with every page away meanwhile and the last steps of a stop
/// left out.
pub const LAST_REQUESTS: Duration = Duration::from_secs(3);

/// Serve `app` until `stop` resolves, then take no new connections and give
/// the requests that run `grace` to end. What is open after that ends with
/// the process.
pub async fn listen_until(
    listener: TcpListener,
    app: Router,
    stop: impl Future<Output = ()> + Send + 'static,
    grace: Duration,
) -> std::io::Result<()> {
    let (stopping, asked) = tokio::sync::oneshot::channel();
    let service = app.into_make_service_with_connect_info::<SocketAddr>();
    let serving = axum::serve(crate::net::watched(listener), service)
        .with_graceful_shutdown(async move {
            stop.await;
            let _ = stopping.send(());
        })
        .into_future();
    let overdue = async {
        if asked.await.is_err() {
            // It ended without being asked: `serving` says why.
            std::future::pending::<()>().await;
        }
        tokio::time::sleep(grace).await;
    };
    tokio::select! {
        ended = serving => ended,
        () = overdue => {
            tracing::warn!(
                waited_ms = grace.as_millis() as u64,
                "requests are still open (a paused download, for one); stopping without them"
            );
            Ok(())
        }
    }
}

/// Fallback handler for every non-API route: serve the asset when it exists,
/// otherwise serve the SPA shell so client-side routes survive a refresh.
pub async fn static_files(
    State(_state): State<AppState>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    file_answer(uri.path(), &headers, built)
}

/// A file of the desktop's build.
struct Asset {
    data: Cow<'static, [u8]>,
    hash: [u8; 32],
}

fn built(path: &str) -> Option<Asset> {
    let file = Assets::get(path)?;
    Some(Asset {
        hash: file.metadata.sha256_hash(),
        data: file.data,
    })
}

fn file_answer(path: &str, headers: &HeaderMap, file: impl Fn(&str) -> Option<Asset>) -> Response {
    let path = path.trim_start_matches('/');
    if path == "api" || path.starts_with("api/") {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "error": {"code": "not_found", "message": "endpoint not found"}
            })),
        )
            .into_response();
    }

    let candidate = if path.is_empty() { "index.html" } else { path };
    // The build's compressed copies are for `Accept-Encoding` alone.
    if candidate.ends_with(".br") || candidate.ends_with(".gz") {
        return (StatusCode::NOT_FOUND, "not found").into_response();
    }
    if let Some(asset) = file(candidate) {
        return asset_response(candidate, asset, is_immutable(candidate), headers, file);
    }
    let looks_like_file = candidate
        .rsplit('/')
        .next()
        .is_some_and(|last| last.contains('.'));
    if !looks_like_file {
        if let Some(index) = file("index.html") {
            return asset_response("index.html", index, false, headers, file);
        }
    }
    (StatusCode::NOT_FOUND, "not found").into_response()
}

fn is_immutable(path: &str) -> bool {
    path.starts_with("assets/")
        && path.rsplit('.').next().is_some_and(|ext| {
            matches!(
                ext,
                "js" | "css" | "woff2" | "woff" | "png" | "jpg" | "jpeg" | "svg" | "webp" | "map"
            )
        })
}

fn asset_response(
    path: &str,
    asset: Asset,
    immutable: bool,
    request_headers: &HeaderMap,
    file: impl Fn(&str) -> Option<Asset>,
) -> Response {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    // The build's compressed copy that the browser takes, if there is one.
    let copy = encoding::accepted(request_headers)
        .into_iter()
        .find_map(|form| Some((form, file(&format!("{path}.{}", form.extension()))?)));
    let form = copy.as_ref().map(|(form, _)| *form);
    // Each form is a body of its own, and has a tag of its own.
    let hash = hex::encode(&asset.hash[..8]);
    let etag = match form {
        Some(form) => format!("\"{hash}-{}\"", form.extension()),
        None => format!("\"{hash}\""),
    };

    // Conditional request support (used by the service worker / browser cache).
    if let Some(inm) = request_headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    {
        if inm.split(',').any(|candidate| candidate.trim() == etag) {
            let mut response = StatusCode::NOT_MODIFIED.into_response();
            response.headers_mut().insert(
                header::ETAG,
                HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"0\"")),
            );
            encoding::vary(response.headers_mut());
            return response;
        }
    }

    let cache: &'static str = if immutable {
        "public, max-age=31536000, immutable"
    } else if path == "index.html" {
        "no-cache"
    } else {
        "public, max-age=3600"
    };

    // What is in the program goes out from there, without a copy of its own.
    let mut response = match copy.map_or(asset, |(_, copy)| copy).data {
        Cow::Borrowed(data) => Bytes::from_static(data),
        Cow::Owned(data) => Bytes::from(data),
    }
    .into_response();
    *response.status_mut() = StatusCode::OK;
    let response_headers = response.headers_mut();
    match form {
        Some(form) => form.mark(response_headers),
        None => encoding::vary(response_headers),
    }
    response_headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(mime.as_ref())
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    response_headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    response_headers.insert(
        header::ETAG,
        HeaderValue::from_str(&etag).unwrap_or_else(|_| HeaderValue::from_static("\"0\"")),
    );
    if mime.type_() == mime_guess::mime::TEXT && mime.subtype() == mime_guess::mime::HTML {
        response_headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(CSP),
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use axum::routing::get;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
        sync::oneshot,
    };

    use super::*;

    /// A build with a page, a script in all three forms and a plain icon.
    fn built_here(path: &str) -> Option<Asset> {
        let data: &'static str = match path {
            "index.html" => "<!doctype html>",
            "assets/app-1a2b.js" => "the script itself",
            "assets/app-1a2b.js.br" => "br",
            "assets/app-1a2b.js.gz" => "gzip",
            "icon.svg" => "<svg/>",
            _ => return None,
        };
        // As the build does it: every file has its own.
        let mut hash = [0; 32];
        hash[..path.len().min(32)].copy_from_slice(&path.as_bytes()[..path.len().min(32)]);
        Some(Asset {
            data: Cow::Borrowed(data.as_bytes()),
            hash,
        })
    }

    async fn ask(path: &str, takes: &str, has: Option<&HeaderValue>) -> (Response, String) {
        let mut headers = HeaderMap::new();
        headers.insert(header::ACCEPT_ENCODING, takes.parse().unwrap());
        if let Some(etag) = has {
            headers.insert(header::IF_NONE_MATCH, etag.clone());
        }
        let (parts, body) = file_answer(path, &headers, built_here).into_parts();
        let body = axum::body::to_bytes(body, 4096).await.unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        (Response::from_parts(parts, axum::body::Body::empty()), body)
    }

    #[tokio::test]
    async fn the_desktops_files_go_out_in_the_smallest_form_the_browser_takes() {
        let mut tags = Vec::new();
        for (takes, expected, form) in [
            ("gzip, deflate, br", "br", Some("br")),
            ("gzip, deflate", "gzip", Some("gzip")),
            ("identity", "the script itself", None),
        ] {
            let (response, body) = ask("/assets/app-1a2b.js", takes, None).await;
            assert_eq!(body, expected);
            let headers = response.headers();
            let said = headers.get(header::CONTENT_ENCODING);
            assert_eq!(said.map(|v| v.to_str().unwrap()), form);
            assert_eq!(headers[header::VARY], "accept-encoding", "{takes}");
            assert_eq!(headers[header::CONTENT_TYPE], "text/javascript");
            let cache = headers[header::CACHE_CONTROL].to_str().unwrap();
            assert!(cache.contains("immutable"));
            // A browser that has this form is told so, with nothing in it.
            let etag = headers[header::ETAG].clone();
            let (again, body) = ask("/assets/app-1a2b.js", takes, Some(&etag)).await;
            assert_eq!(again.status(), StatusCode::NOT_MODIFIED);
            assert!(body.is_empty());
            tags.push(etag);
        }
        tags.dedup();
        assert_eq!(tags.len(), 3, "each form has a tag of its own: {tags:?}");
        let (other, _) = ask("/assets/app-1a2b.js", "identity", Some(&tags[0])).await;
        assert_eq!(other.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_file_without_a_copy_goes_out_as_it_is() {
        let (icon, body) = ask("/icon.svg", "gzip, br", None).await;
        assert_eq!(body, "<svg/>");
        assert!(!icon.headers().contains_key(header::CONTENT_ENCODING));
        // Any page address opens the desktop, with its security policy.
        for path in ["/", "/files/shared"] {
            let (page, body) = ask(path, "gzip, br", None).await;
            assert_eq!(body, "<!doctype html>");
            assert!(page.headers().contains_key(header::CONTENT_SECURITY_POLICY));
            assert_eq!(page.headers()[header::CACHE_CONTROL], "no-cache");
        }
    }

    #[tokio::test]
    async fn the_copies_have_no_address_of_their_own() {
        for path in [
            "/assets/app-1a2b.js.br",
            "/assets/app-1a2b.js.gz",
            "/assets/gone.js",
            "/api/nothing",
        ] {
            let (response, _) = ask(path, "gzip, br", None).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
        }
    }

    const GRACE: Duration = Duration::from_millis(800);

    /// A server with a quick page, a slow one and one that never answers,
    /// one request to `path` under way, asked to stop: how long that took,
    /// and what the request got.
    async fn stop_during(path: Option<&str>) -> (Duration, String) {
        let app = Router::new()
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    "done"
                }),
            )
            .route("/never", get(std::future::pending::<&'static str>));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let stopped = async move {
            let _ = stopped.await;
        };
        let serving = tokio::spawn(listen_until(listener, app, stopped, GRACE));
        let mut client = TcpStream::connect(addr).await.unwrap();
        if let Some(path) = path {
            let request = format!("GET {path} HTTP/1.1\r\nHost: rast\r\n\r\n");
            client.write_all(request.as_bytes()).await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let begun = Instant::now();
        stop.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(20), serving)
            .await
            .expect("it stops")
            .unwrap()
            .unwrap();
        let took = begun.elapsed();
        assert!(TcpStream::connect(addr).await.is_err(), "still listening");
        let mut answer = Vec::new();
        let read = client.read_to_end(&mut answer);
        let _ = tokio::time::timeout(Duration::from_millis(100), read).await;
        (took, String::from_utf8(answer).unwrap())
    }

    #[tokio::test]
    async fn a_stop_waits_for_requests_but_not_forever() {
        // An open connection without a request holds nothing.
        let (took, _) = stop_during(None).await;
        assert!(took < GRACE, "{took:?}");
        let (took, answer) = stop_during(Some("/slow")).await;
        assert!(took < GRACE, "{took:?}");
        assert!(answer.ends_with("done"), "{answer}");
        let (took, answer) = stop_during(Some("/never")).await;
        assert!(took >= GRACE && took < GRACE * 5, "{took:?}");
        assert_eq!(answer, "");
    }
}
