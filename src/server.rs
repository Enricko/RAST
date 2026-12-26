//! Static asset serving: the frontend is embedded in the binary for release
//! builds (and read from `frontend/dist` in debug builds). And how RAST
//! listens until it is asked to stop ([`listen_until`]).

use std::{
    future::{Future, IntoFuture},
    net::SocketAddr,
    time::Duration,
};

use axum::{
    extract::State,
    http::{header, HeaderMap, HeaderValue, StatusCode, Uri},
    response::{IntoResponse, Response},
    Router,
};
use rust_embed::RustEmbed;
use tokio::net::TcpListener;

use crate::state::AppState;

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
    let serving = axum::serve(listener, service)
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
    let path = uri.path().trim_start_matches('/');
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
    if let Some(asset) = Assets::get(candidate) {
        return asset_response(candidate, asset, is_immutable(candidate), &headers);
    }
    let looks_like_file = candidate
        .rsplit('/')
        .next()
        .is_some_and(|last| last.contains('.'));
    if !looks_like_file {
        if let Some(index) = Assets::get("index.html") {
            return asset_response("index.html", index, false, &headers);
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
    asset: rust_embed::EmbeddedFile,
    immutable: bool,
    request_headers: &HeaderMap,
) -> Response {
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    let hash = asset.metadata.sha256_hash();
    let etag = format!("\"{}\"", hex::encode(&hash[..8]));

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

    let mut response = asset.data.into_owned().into_response();
    *response.status_mut() = StatusCode::OK;
    let response_headers = response.headers_mut();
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
