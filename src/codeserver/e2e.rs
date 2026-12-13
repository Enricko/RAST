//! `/code/…` end to end: RAST's real router on a TCP port, a stand-in for
//! code-server on the account's workspace socket.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    body::Body,
    extract::{ws::Message, Request, WebSocketUpgrade},
    http::{header, HeaderMap, Request as HttpRequest, StatusCode},
    response::IntoResponse,
    routing::{any, get},
    Router,
};
use futures::{SinkExt, StreamExt};
use http_body_util::BodyExt;
use serde_json::json;
use tokio::net::{TcpStream, UnixListener};
use tokio_tungstenite::{
    client_async,
    tungstenite::{client::IntoClientRequest, Message as Msg},
};
use tower::ServiceExt;

use super::{Program, APP_ID, CODE, PACKAGE_ID, PHONE};
use crate::{
    api,
    apphost::App,
    auth::{AuthUser, Role},
    config::{Config, FileConfig},
    state::AppState,
};

/// The test accounts' password: made up for each run, never a fixed value.
fn password() -> &'static str {
    static PASSWORD: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    PASSWORD.get_or_init(|| format!("Pw-{}-A1!", uuid::Uuid::new_v4().simple()))
}

struct Rig {
    state: AppState,
    addr: SocketAddr,
    _dir: tempfile::TempDir,
}

/// What the stand-in answers on `/echo`: what it was sent.
async fn echo(request: Request) -> impl IntoResponse {
    let (parts, body) = request.into_parts();
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string()
    };
    let body = body.collect().await.unwrap().to_bytes();
    let seen = json!({
        "method": parts.method.as_str(),
        "uri": parts.uri.to_string(),
        "cookie": header("cookie"),
        "authorization": header("authorization"),
        "body": String::from_utf8_lossy(&body),
    });
    (
        [
            (header::SET_COOKIE, "rast_session=forged; Path=/"),
            (header::X_FRAME_OPTIONS, "DENY"),
            (header::CONTENT_TYPE, "application/json"),
        ],
        seen.to_string(),
    )
}

/// A WebSocket that says which `Host` it saw, then echoes.
async fn ws(upgrade: WebSocketUpgrade, headers: HeaderMap) -> impl IntoResponse {
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    upgrade.on_upgrade(move |mut socket| async move {
        let _ = socket
            .send(Message::Text(format!("host {host}").into()))
            .await;
        while let Some(Ok(message)) = socket.recv().await {
            if let Message::Text(text) = message {
                let _ = socket
                    .send(Message::Text(format!("echo {text}").into()))
                    .await;
            }
        }
    })
}

impl Rig {
    async fn start() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::from_parts(
            None,
            FileConfig {
                data_dir: Some(dir.path().join("data")),
                storage_dir: Some(dir.path().join("storage")),
                public_url: Some("https://rast.test".into()),
                secure_cookies: Some(false),
                packages_check_interval_minutes: Some(0),
                worker_socket: Some(dir.path().join("run/worker.sock")),
                ..Default::default()
            },
            |_| None,
        )
        .unwrap();
        let state = AppState::new(cfg).await.unwrap();
        for (name, role) in [("boss", Role::Admin), ("alice", Role::User)] {
            crate::users::create(&state.db, &state.config, name, password(), role, None, None)
                .await
                .unwrap();
            std::fs::create_dir_all(state.storage.home_dir(name)).unwrap();
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = api::router(state.clone());
        tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        Rig {
            state,
            addr,
            _dir: dir,
        }
    }

    fn install(&self) {
        self.install_package(APP_ID, PACKAGE_ID);
    }

    fn install_package(&self, app_id: &str, package_id: &str) {
        let spec = serde_json::from_value(json!({
            "id": app_id, "window": {"entry": "ui/app.js", "sdk": 1}
        }))
        .unwrap();
        let app: Arc<App> =
            App::for_tests_in_package(app_id, package_id, spec, self._dir.path().join(app_id));
        self.state.apps.insert_for_tests(app);
    }

    /// Start the stand-in code-server for `user`.
    fn code_server(&self, user: i64) {
        self.stand_in(&CODE, user);
    }

    fn stand_in(&self, program: &Program, user: i64) {
        let socket = program.workspace_socket(&self.state.config.worker_socket, user);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = UnixListener::bind(&socket).unwrap();
        let stand_in = Router::new()
            .route("/echo", any(echo))
            .route("/", any(echo))
            .route("/ws", get(ws));
        tokio::spawn(async move {
            let _ = axum::serve(listener, stand_in).await;
        });
    }

    async fn login(&self, username: &str) -> (String, i64) {
        let request = HttpRequest::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"username": username, "password": password()}).to_string(),
            ))
            .unwrap();
        let response = api::router(self.state.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        (cookie, body["user"]["id"].as_i64().unwrap())
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        cookie: Option<&str>,
        extra: &[(&str, &str)],
        body: &str,
    ) -> (StatusCode, HeaderMap, String) {
        let mut builder = HttpRequest::builder().method(method).uri(path);
        if let Some(cookie) = cookie {
            builder = builder.header(header::COOKIE, format!("{cookie}; theme=dark"));
        }
        for (name, value) in extra {
            builder = builder.header(*name, *value);
        }
        let response = api::router(self.state.clone())
            .oneshot(builder.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, headers, String::from_utf8_lossy(&bytes).to_string())
    }

    async fn websocket(
        &self,
        path: &str,
        cookie: &str,
        origin: &str,
    ) -> Result<tokio_tungstenite::WebSocketStream<TcpStream>, tokio_tungstenite::tungstenite::Error>
    {
        let mut request = format!("ws://{}{path}", self.addr)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert(header::COOKIE, cookie.parse().unwrap());
        request
            .headers_mut()
            .insert(header::ORIGIN, origin.parse().unwrap());
        let stream = TcpStream::connect(self.addr).await.unwrap();
        client_async(request, stream)
            .await
            .map(|(socket, _)| socket)
    }
}

#[tokio::test]
async fn the_account_reaches_its_own_code_server_and_nothing_of_rasts() {
    let rig = Rig::start().await;
    let (boss, boss_id) = rig.login("boss").await;

    // Not installed: nothing to open.
    let (status, _, _) = rig.send("GET", "/code/echo", Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    rig.install();
    // Installed, not started: says so.
    let (status, headers, body) = rig.send("GET", "/code/echo", Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("VS Code is not running"));
    assert_eq!(headers.get("x-frame-options").unwrap(), "SAMEORIGIN");

    rig.code_server(boss_id);
    // Signed out: RAST's sign-in answers, not code-server.
    let (status, _, _) = rig.send("GET", "/code/echo", None, &[], "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A page: prefix gone, query kept, RAST's cookie kept back, code-server's
    // own cookie for RAST's session dropped, framed by RAST only.
    let (status, headers, body) = rig
        .send(
            "GET",
            "/code/echo?folder=/home/boss",
            Some(&boss),
            &[("authorization", "Basic x")],
            "",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["uri"], "/echo?folder=/home/boss");
    assert_eq!(seen["cookie"], "theme=dark");
    assert_eq!(seen["authorization"], "");
    assert!(headers.get(header::SET_COOKIE).is_none());
    assert_eq!(headers.get("x-frame-options").unwrap(), "SAMEORIGIN");

    // `/code` → `/code/`.
    let (status, headers, _) = rig.send("GET", "/code?x=1", Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(headers.get(header::LOCATION).unwrap(), "/code/?x=1");

    // Changes: from RAST's page only (no CSRF token on code-server's pages).
    let (status, _, _) = rig
        .send("POST", "/code/echo", Some(&boss), &[], "hello")
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = rig
        .send(
            "POST",
            "/code/echo",
            Some(&boss),
            &[("origin", "https://evil.test")],
            "hello",
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = rig
        .send(
            "POST",
            "/code/echo",
            Some(&boss),
            &[("origin", "https://rast.test")],
            "hello",
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["body"],
        "hello"
    );

    // WebSockets: from RAST's page, passed through both ways; code-server
    // sees the page's own host (its origin check).
    assert!(rig
        .websocket("/code/ws", &boss, "https://evil.test")
        .await
        .is_err());
    let mut socket = rig
        .websocket("/code/ws", &boss, "https://rast.test")
        .await
        .unwrap();
    let first = socket.next().await.unwrap().unwrap();
    assert_eq!(first, Msg::Text("host rast.test".into()));
    socket.send(Msg::Text("hi".into())).await.unwrap();
    assert_eq!(
        socket.next().await.unwrap().unwrap(),
        Msg::Text("echo hi".into())
    );
    assert_eq!(rig.state.code.open_sockets(boss_id), 1);
    socket.close(None).await.unwrap();
    while socket.next().await.is_some() {}
    drop(socket);
    for _ in 0..50 {
        if rig.state.code.open_sockets(boss_id) == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(rig.state.code.open_sockets(boss_id), 0);
}

#[tokio::test]
async fn an_administrator_keeps_their_own_workspace_running() {
    use super::workspaces::keeps_running;
    let rig = Rig::start().await;
    rig.install();
    let (boss, boss_id) = rig.login("boss").await;
    let (_, alice_id) = rig.login("alice").await;
    let (status, _, body) = rig
        .send("GET", "/api/code/status", Some(&boss), &[], "")
        .await;
    assert_eq!(status, StatusCode::OK);
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (&seen["canKeepRunning"], &seen["keepRunning"]),
        (&json!(true), &json!(false))
    );
    assert!(!keeps_running(&rig.state, boss_id).await.unwrap());

    // Without RAST's CSRF token nothing changes.
    let json_type = ("content-type", "application/json");
    let (status, _, _) = rig
        .send(
            "POST",
            "/api/code/keep",
            Some(&boss),
            &[json_type],
            r#"{"on":true}"#,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!keeps_running(&rig.state, boss_id).await.unwrap());

    super::workspaces::set_keeps_running(&rig.state, boss_id, true)
        .await
        .unwrap();
    assert!(keeps_running(&rig.state, boss_id).await.unwrap());
    let (_, _, body) = rig
        .send("GET", "/api/code/status", Some(&boss), &[], "")
        .await;
    assert!(body.contains(r#""keepRunning":true"#), "{body}");

    // Only administrators: a setting left from before a role change is
    // worth nothing.
    super::workspaces::set_keeps_running(&rig.state, alice_id, true)
        .await
        .unwrap();
    assert!(!keeps_running(&rig.state, alice_id).await.unwrap());

    super::workspaces::set_keeps_running(&rig.state, boss_id, false)
        .await
        .unwrap();
    assert!(!keeps_running(&rig.state, boss_id).await.unwrap());
}

#[tokio::test]
async fn administrators_choose_what_vs_code_may_use() {
    use super::limits::{self, Host, Limits, Settings};
    let rig = Rig::start().await;
    let (boss, _) = rig.login("boss").await;
    let (alice, _) = rig.login("alice").await;
    let path = "/api/settings/vscode";
    let (status, _, _) = rig.send("GET", path, Some(&alice), &[], "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let host = Host::read();
    let (status, _, body) = rig.send("GET", path, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["installed"], json!(false));
    assert_eq!(seen["admin"], seen["defaults"]["admin"]);
    assert_eq!(seen["admin"], json!(Settings::defaults(host).admin));

    let (_, _, me) = rig.send("GET", "/api/auth/me", Some(&boss), &[], "").await;
    let me: serde_json::Value = serde_json::from_str(&me).unwrap();
    let token = me["csrfToken"].as_str().unwrap().to_string();
    let headers = [
        ("content-type", "application/json"),
        ("x-csrf-token", token.as_str()),
    ];
    let chosen = Settings {
        admin: Limits {
            memory_mb: limits::MIN_MEMORY_MB,
            cpus: 1,
        },
        ..Settings::defaults(host)
    };
    let (status, _, body) = rig
        .send(
            "PUT",
            path,
            Some(&boss),
            &headers,
            &json!(chosen).to_string(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["admin"], json!(chosen.admin));
    // Nothing runs here.
    assert_eq!(seen["applied"], json!({"now": 0, "later": 0, "failed": 0}));
    assert_eq!(limits::load(&rig.state, host).await.unwrap(), chosen);

    // More than the server has is refused and changes nothing.
    let too_much = Settings {
        user: Limits {
            memory_mb: host.memory_mb + 1024,
            cpus: 1,
        },
        ..chosen
    };
    let (status, _, body) = rig
        .send(
            "PUT",
            path,
            Some(&boss),
            &headers,
            &json!(too_much).to_string(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(limits::load(&rig.state, host).await.unwrap(), chosen);
}

#[tokio::test]
async fn a_workspace_stops_only_for_a_reason_that_is_sure() {
    use super::{workspaces::reason_to_stop, Listed};
    let rig = Rig::start().await;
    let (_, boss_id) = rig.login("boss").await;
    let workspace = |version: &str, running| Listed {
        owner: boss_id,
        running,
        version: Some(version.into()),
        shares: Vec::new(),
    };

    // RAST just started and has not read the installed packages: the list of
    // apps is empty, which does not say that VS Code was removed.
    assert!(!rig.state.apps.known());
    assert_eq!(
        reason_to_stop(&rig.state, &rig.state.code, &workspace("1.0.0", true)).await,
        None
    );

    rig.install();
    let version = super::workspaces::installed_version(&rig.state, &CODE).unwrap();
    assert_eq!(
        reason_to_stop(&rig.state, &rig.state.code, &workspace("0.0.1", true)).await,
        Some("the package was updated")
    );
    // The same while RAST shuts down.
    rig.state.apps.stop_all().await;
    assert_eq!(
        reason_to_stop(&rig.state, &rig.state.code, &workspace(&version, true)).await,
        None
    );
    rig.install();
    rig.state.apps.remove_for_tests(APP_ID);
    assert_eq!(
        reason_to_stop(&rig.state, &rig.state.code, &workspace(&version, true)).await,
        Some("the package was removed")
    );
}

#[tokio::test]
async fn shared_folders_follow_rast_s_access_and_stop_a_workspace_that_lost_one() {
    use super::{
        workspaces::{lost_a_share, share_mounts},
        Listed, ShareMount,
    };
    use crate::storage::shares::{self, CreateShareInput, MemberInput};
    let rig = Rig::start().await;
    rig.install();
    let (_, boss_id) = rig.login("boss").await;
    let (_, alice_id) = rig.login("alice").await;
    let account = |id: i64, name: &str, role| AuthUser {
        id,
        username: name.into(),
        display_name: name.into(),
        role,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
    };
    let boss = account(boss_id, "boss", Role::Admin);
    let alice = account(alice_id, "alice", Role::User);
    let make = |name: &str, members: Vec<MemberInput>| CreateShareInput {
        name: name.into(),
        description: None,
        members: Some(members),
    };
    let team = shares::create(
        &rig.state.db,
        &rig.state.storage,
        &boss,
        make(
            "Team",
            vec![MemberInput {
                user_id: alice_id,
                perms: Some("read".into()),
            }],
        ),
    )
    .await
    .unwrap();
    let docs = shares::create(
        &rig.state.db,
        &rig.state.storage,
        &boss,
        make("Docs", vec![]),
    )
    .await
    .unwrap();
    let mount = |name: &str, write| ShareMount {
        name: name.into(),
        container: name.into(),
        write,
    };

    // As File Station: she reads Team only; the administrator writes in all.
    assert_eq!(
        share_mounts(&rig.state, &alice).await.unwrap(),
        [mount("Team", false)]
    );
    assert_eq!(
        share_mounts(&rig.state, &boss).await.unwrap(),
        [mount("Docs", true), mount("Team", true)]
    );

    let workspace = |owner, shares| Listed {
        owner,
        running: true,
        version: None,
        shares,
    };
    let both = || vec![mount("Docs", true), mount("Team", true)];
    assert_eq!(
        lost_a_share(&rig.state, &workspace(boss_id, both())).await,
        Some(false)
    );
    assert_eq!(
        lost_a_share(&rig.state, &workspace(alice_id, vec![mount("Team", false)])).await,
        Some(false)
    );
    // She may only read Team: a workspace that writes in it stops, as one
    // with a shared folder she was never given.
    assert_eq!(
        lost_a_share(&rig.state, &workspace(alice_id, vec![mount("Team", true)])).await,
        Some(true)
    );
    assert_eq!(
        lost_a_share(&rig.state, &workspace(alice_id, vec![mount("Docs", false)])).await,
        Some(true)
    );
    // Docs is deleted: a workspace that has it stops.
    shares::delete(&rig.state.db, &docs.id).await.unwrap();
    assert_eq!(
        lost_a_share(&rig.state, &workspace(boss_id, both())).await,
        Some(true)
    );
    assert_eq!(
        lost_a_share(&rig.state, &workspace(boss_id, vec![mount("Team", true)])).await,
        Some(false)
    );
    let _ = team;
}

#[tokio::test]
async fn others_need_a_grant_and_never_reach_someone_elses_workspace() {
    let rig = Rig::start().await;
    rig.install();
    let (boss, _) = rig.login("boss").await;
    let (alice, alice_id) = rig.login("alice").await;
    rig.code_server(alice_id);

    // No grant: VS Code is closed to her (it runs her code).
    for path in ["/code/echo", "/api/code/status"] {
        let (status, _, _) = rig.send("GET", path, Some(&alice), &[], "").await;
        // 403, or 400 here: this test does not register the package's app
        // with the access policy (the app host does when it installs).
        assert!(
            matches!(status, StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST),
            "{path}: {status}"
        );
    }
    // A workspace answers its own account only: hers is not the
    // administrator's.
    let (status, _, _) = rig.send("GET", "/code/echo", Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn a_phone_is_its_administrators_only() {
    let rig = Rig::start().await;
    let (boss, boss_id) = rig.login("boss").await;
    let (alice, alice_id) = rig.login("alice").await;
    let echo = "/api/android/phone/echo?w=1";

    let (status, _, _) = rig.send("GET", echo, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Another package under the app's name is not the phone.
    rig.install_package(PHONE.app_id, "someone-elses");
    let (status, _, _) = rig.send("GET", echo, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    rig.install_package(PHONE.app_id, PHONE.package_id);
    rig.stand_in(&PHONE, boss_id);
    rig.stand_in(&PHONE, alice_id);
    let (status, _, body) = rig.send("GET", echo, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["uri"], "/echo?w=1");
    assert_eq!(seen["cookie"], "theme=dark");

    // Not for other accounts.
    for path in [echo, "/api/android/status"] {
        let (status, _, body) = rig.send("GET", path, Some(&alice), &[], "").await;
        // 403, or 400 here: see the test above.
        assert!(
            matches!(status, StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST),
            "{path}: {status} {body}"
        );
    }
    let (status, _, _) = rig.send("GET", echo, None, &[], "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Its WebSocket: from RAST's page only, and it counts as use.
    let ws = "/api/android/phone/ws";
    assert!(rig
        .websocket(ws, &boss, "http://evil.example")
        .await
        .is_err());
    let origin = format!("http://{}", rig.addr);
    let mut socket = rig.websocket(ws, &boss, &origin).await.unwrap();
    assert!(matches!(socket.next().await, Some(Ok(Msg::Text(_)))));
    socket.send(Msg::Text("hi".into())).await.unwrap();
    let Some(Ok(Msg::Text(text))) = socket.next().await else {
        panic!("no answer")
    };
    assert_eq!(text.as_str(), "echo hi");
    assert_eq!(rig.state.phones.open_sockets(boss_id), 1);
    assert_eq!(rig.state.code.open_sockets(boss_id), 0);
}
