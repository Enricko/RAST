//! The installed Pro server owns the license decision. Never forward a
//! browser request or impersonate an administrator for this host-only call.
use std::{sync::Arc, time::Duration};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, StatusCode},
};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use tokio::time::timeout;

use crate::{
    apphost::{proxy, App},
    error::{AppError, AppResult},
    state::AppState,
};

const ENDPOINT: &str = "/api/pro/entitlements/circuit-studio";
const LOCKED: &str = "RAST Circuit Studio requires an active RAST Pro license.";
const DEADLINE: Duration = Duration::from_secs(3);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    allowed: bool,
}

fn unavailable() -> AppError {
    AppError::unavailable("RAST Pro could not verify RAST Circuit Studio access.")
}

async fn decision(app: &App) -> Option<Decision> {
    // The regular proxy verifies the socket peer UID before any bytes are sent.
    let stream = proxy::connect(app).await.ok()?;
    let (mut client, connection) = http1::handshake(TokioIo::new(stream)).await.ok()?;
    let request = Request::get(ENDPOINT)
        .header(header::HOST, "rast-app")
        .header("x-rast-token", &app.token)
        .body(Body::empty())
        .ok()?;
    // Drive the connection in this task: a timeout drops the socket too.
    let read = async {
        let response = client.send_request(request).await.ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let bytes = to_bytes(Body::new(response.into_body()), 4096).await.ok()?;
        serde_json::from_slice(&bytes).ok()
    };
    tokio::pin!(read);
    tokio::select! {
        result = &mut read => result,
        _ = connection => read.await,
    }
}

pub(super) async fn require(state: &AppState) -> AppResult<()> {
    // AppHost registers only official packages. Bind both identities: the
    // API prefix or an app named `pro` alone is not an authority.
    let app = state
        .apps
        .get("pro")
        .filter(|a| a.package_id == "rast-pro" && a.api_prefix() == Some("/api/pro"))
        .ok_or_else(unavailable)?;
    let result = timeout(DEADLINE, decision(&app))
        .await
        .ok()
        .flatten()
        .ok_or_else(unavailable)?;
    if !state
        .apps
        .get("pro")
        .is_some_and(|now| Arc::ptr_eq(&app, &now))
        || !state.apps.known()
    {
        return Err(unavailable());
    }
    if !result.allowed {
        return Err(AppError::Forbidden(LOCKED));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
        sync::watch,
    };

    /// Only the wire protocol is under test; no license material is needed.
    pub(crate) fn fixture(state: &AppState, allowed: bool) -> watch::Sender<bool> {
        let app = test_app(state, "rast-pro");
        // SAFETY: geteuid has no preconditions.
        app.trust_test_peer(unsafe { libc::geteuid() });
        let socket = app.app_socket();
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(socket).unwrap();
        state.apps.insert_for_tests(app.clone());
        let (control, mut response) = watch::channel(allowed);
        tokio::spawn(async move {
            loop {
                let (io, _) = tokio::select! {
                    stream = listener.accept() => stream.unwrap(),
                    changed = response.changed() => {
                        if changed.is_err() { break; }
                        continue;
                    }
                };
                let mut io = BufReader::new(io);
                let mut line = String::new();
                io.read_line(&mut line).await.unwrap();
                assert_eq!(line, format!("GET {ENDPOINT} HTTP/1.1\r\n"));
                let mut token = false;
                loop {
                    line.clear();
                    io.read_line(&mut line).await.unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    match name.to_ascii_lowercase().as_str() {
                        "x-rast-token" => {
                            assert!(!token && value.trim() == app.token);
                            token = true;
                        }
                        "host" | "content-length" => (),
                        _ => panic!("unexpected host header {name}"),
                    }
                }
                assert!(token);
                let body = json!({"allowed": *response.borrow()}).to_string();
                let reply = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                io.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        control
    }

    fn test_app(state: &AppState, package: &str) -> Arc<App> {
        let spec = serde_json::from_value(json!({
            "id": "pro", "window": {"sdk":1,"entry":"index.js","adminOnly":true},
            "server": {"executable":"bin/pro","hostApi":11,"apiPrefix":"/api/pro","eventPrefix":"pro."}
        })).unwrap();
        App::for_tests_in_package("pro", package, spec, state.config.apps_dir().join("pro"))
    }

    #[tokio::test]
    async fn only_a_verified_pro_peer_and_an_explicit_boolean_can_grant_access() {
        use crate::api::apps::access_test_support::TestServer;
        let dir = tempfile::tempdir().unwrap();
        let server = TestServer::start_with_docker(&dir.path().join("worker.sock")).await;
        let state = &server.state;
        let app = test_app(state, "rast-pro");
        let wrong = test_app(state, "different-package");
        let socket = app.app_socket();
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(socket).unwrap();
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        wrong.trust_test_peer(uid);
        state.apps.insert_for_tests(wrong);
        assert!(matches!(
            require(state).await,
            Err(AppError::Unavailable(_))
        ));
        state.apps.insert_for_tests(app.clone());
        app.trust_test_peer(uid.wrapping_add(1));
        assert!(matches!(
            require(state).await,
            Err(AppError::Unavailable(_))
        ));
        let (mut rejected, _) = listener.accept().await.unwrap();
        let mut buf = Vec::new();
        tokio::io::AsyncReadExt::read_to_end(&mut rejected, &mut buf)
            .await
            .unwrap();
        assert!(buf.is_empty());
        app.trust_test_peer(uid);
        for (status, body) in [
            ("204 No Content", r#"{"allowed":true}"#),
            ("503 Unavailable", r#"{"allowed":true}"#),
            ("200 OK", r#"{"allowed":"true"}"#),
            ("200 OK", r#"{"allowed":1}"#),
            ("200 OK", r#"{"allowed":false,"allowed":true}"#),
            ("200 OK", "{}"),
            ("200 OK", "not JSON"),
            (
                "200 OK",
                &format!(r#"{{"allowed":true}}{}"#, " ".repeat(4096)),
            ),
        ] {
            let reply = async {
                let (io, _) = listener.accept().await.unwrap();
                let mut io = BufReader::new(io);
                let mut head = String::new();
                while !head.ends_with("\r\n\r\n") {
                    assert!(io.read_line(&mut head).await.unwrap() > 0);
                }
                io.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            };
            let (result, ()) = tokio::join!(require(state), reply);
            assert!(matches!(result, Err(AppError::Unavailable(_))));
        }
        assert!(
            matches!(require(state).await, Err(AppError::Unavailable(_))),
            "a stalled socket must fail closed"
        );
    }
}
