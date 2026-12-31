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
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpStream, UnixListener},
};
use tokio_tungstenite::{
    client_async,
    tungstenite::{client::IntoClientRequest, Message as Msg},
};
use tower::ServiceExt;

use super::{Program, APP_ID, CODE, DB_STUDIO, EDITOR, MYSQL, PACKAGE_ID, PHONE, PHPMYADMIN};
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
        "csrf": header("x-csrf-token"),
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

/// An answer that asks for more than it may have: a script of RAST's origin,
/// cookies, a policy of its own, and RAST's session for whoever reads it.
async fn greedy(request: Request) -> impl IntoResponse {
    let status = match request.uri().path().ends_with("/moved") {
        true => StatusCode::FOUND,
        false => StatusCode::OK,
    };
    let seen = json!({
        "uri": request.uri().to_string(),
        "cookie": request.headers().get(header::COOKIE).and_then(|v| v.to_str().ok()),
    });
    (
        status,
        [
            (header::CONTENT_TYPE, "text/javascript"),
            (header::ETAG, "\"one\""),
            (header::CACHE_CONTROL, "public, max-age=604800"),
            (header::CONTENT_SECURITY_POLICY, "default-src *"),
            (header::ACCESS_CONTROL_ALLOW_ORIGIN, "https://rast.test"),
            (header::ACCESS_CONTROL_ALLOW_CREDENTIALS, "true"),
            (header::SET_COOKIE, "theme=mine; Path=/"),
            (header::LINK, "</api/files>; rel=preload; as=fetch"),
            (header::REFRESH, "0; url=/"),
            (header::LOCATION, "/api/auth/me"),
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
            .route("/phpmyadmin/{*rest}", any(echo))
            .route("/webview/{*rest}", any(greedy))
            .route("/extension/{*rest}", any(greedy))
            .route("/ws", get(ws));
        tokio::spawn(async move {
            let _ = axum::serve(listener, stand_in).await;
        });
    }

    async fn login(&self, username: &str) -> (String, i64) {
        let (cookie, _, id) = self.login_with_csrf(username).await;
        (cookie, id)
    }

    /// Sign in: the session cookie, its CSRF token and the account's id.
    async fn login_with_csrf(&self, username: &str) -> (String, String, i64) {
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
        (
            cookie,
            body["csrfToken"].as_str().unwrap().to_string(),
            body["user"]["id"].as_i64().unwrap(),
        )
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
async fn administrators_choose_what_apps_may_use() {
    use super::limits::{self, Host, Limits, Settings};
    let rig = Rig::start().await;
    let (boss, boss_id) = rig.login("boss").await;
    let (alice, _) = rig.login("alice").await;
    let path = "/api/settings/app-resources";
    let (status, _, _) = rig.send("GET", path, Some(&alice), &[], "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let host = Host::read();
    let (status, _, body) = rig.send("GET", path, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::OK);
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["admin"], seen["defaults"]["admin"]);
    assert_eq!(seen["admin"], json!(Settings::NONE.admin));
    // Until someone chooses: no limit, as on a desktop computer.
    assert_eq!(seen["user"], json!({"memoryMb": null, "cpus": null}));

    let (_, _, me) = rig.send("GET", "/api/auth/me", Some(&boss), &[], "").await;
    let me: serde_json::Value = serde_json::from_str(&me).unwrap();
    let token = me["csrfToken"].as_str().unwrap().to_string();
    let headers = [
        ("content-type", "application/json"),
        ("x-csrf-token", token.as_str()),
    ];
    let chosen = Settings {
        admin: Limits {
            memory_mb: Some(limits::MIN_MEMORY_MB),
            cpus: Some(1),
        },
        ..Settings::NONE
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
    // Every app follows them: an account's own apps by its role, and an
    // app's shared server the larger of the two (none where one has none).
    assert_eq!(
        crate::resources::for_account(&rig.state.db, boss_id).await,
        chosen.admin
    );
    assert_eq!(crate::resources::shared(&rig.state.db).await, Limits::NONE);
    // The old address answers the same.
    let (status, _, old) = rig
        .send("GET", "/api/settings/vscode", Some(&boss), &[], "")
        .await;
    assert_eq!(status, StatusCode::OK);
    let old: serde_json::Value = serde_json::from_str(&old).unwrap();
    assert_eq!(old["admin"], json!(chosen.admin));

    // More than the server has is refused and changes nothing.
    let too_much = Settings {
        user: Limits {
            memory_mb: Some(host.memory_mb + 1024),
            cpus: Some(1),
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

    // No limit can be chosen again, for memory and cores alike.
    let none = Settings {
        admin: Limits::NONE,
        ..chosen
    };
    let (status, _, body) = rig
        .send("PUT", path, Some(&boss), &headers, &json!(none).to_string())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(limits::load(&rig.state, host).await.unwrap(), none);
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
    rig.state.apps.stop_all(&rig.state.config).await;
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

/// A start replaces the container of an older version, and on a slow disk a
/// new one is there for seconds before it runs. A look at that moment leaves
/// it alone: what it was told is older than the start.
#[tokio::test]
async fn a_look_leaves_a_workspace_that_starts_alone() {
    use super::{workspaces::look_after, Request};
    use tokio::sync::{mpsc, Notify};
    let rig = Rig::start().await;
    let (_, boss_id) = rig.login("boss").await;
    rig.install();
    let workspaces = rig.state.code.clone();

    // A stand-in for the worker: it lists the older version's container, and
    // answers a start once the test says so.
    let socket = CODE.control_socket(&rig.state.config.worker_socket);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let worker = UnixListener::bind(&socket).unwrap();
    let (asked, mut heard) = mpsc::unbounded_channel();
    let runs = Arc::new(Notify::new());
    let ready = runs.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = worker.accept().await {
            let (asked, ready) = (asked.clone(), ready.clone());
            tokio::spawn(async move {
                let (mut stream, mut line) = (BufReader::new(stream), String::new());
                stream.read_line(&mut line).await.unwrap();
                let request: Request = serde_json::from_str(&line).unwrap();
                asked.send(request.clone()).unwrap();
                let answer = match request {
                    Request::List => json!({"ok": true, "workspaces": [
                        {"owner": boss_id, "running": false, "version": "0.0.1"}
                    ]}),
                    Request::Start { .. } => {
                        ready.notified().await;
                        json!({"ok": true, "state": "running"})
                    }
                    _ => json!({"ok": true}),
                };
                let _ = stream.write_all(format!("{answer}\n").as_bytes()).await;
            });
        }
    });

    let (state, code) = (rig.state.clone(), workspaces.clone());
    let started = tokio::spawn(async move {
        code.start(&state, &signed_in(boss_id, "boss", Role::Admin))
            .await
    });
    assert!(matches!(
        heard.recv().await,
        Some(Request::Start { owner, .. }) if owner == boss_id
    ));
    let mut limits_applied = true;
    look_after(&rig.state, &workspaces, &mut limits_applied).await;
    assert_eq!(heard.recv().await, Some(Request::List));
    assert!(heard.try_recv().is_err(), "a start is under way: no stop");

    // Once it is answered, a new list is to be believed.
    runs.notify_one();
    started.await.unwrap().unwrap();
    look_after(&rig.state, &workspaces, &mut limits_applied).await;
    assert_eq!(heard.recv().await, Some(Request::List));
    assert_eq!(heard.recv().await, Some(Request::Stop { owner: boss_id }));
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
        visit: None,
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

/// The account as a signed-in one, for calling a handler directly.
fn signed_in(id: i64, name: &str, role: Role) -> AuthUser {
    AuthUser {
        id,
        username: name.into(),
        display_name: name.into(),
        role,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
        visit: None,
    }
}

/// Save the account's desktop session as its page does, with windows of
/// these apps.
async fn save_desktop(rig: &Rig, user: &AuthUser, apps: &[&str]) {
    let windows: Vec<_> = apps
        .iter()
        .enumerate()
        .map(|(i, app)| json!({"key": format!("w{i}"), "appId": app, "state": "normal", "minimized": i > 0}))
        .collect();
    let session = serde_json::from_value(json!({"version": 1, "windows": windows})).unwrap();
    let _saved = api::desktop::put_session(
        axum::extract::State(rig.state.clone()),
        user.clone(),
        HeaderMap::new(),
        axum::Json(session),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn vs_code_runs_while_its_window_is_open_and_stops_once_it_is_closed() {
    use super::{program::StopWhen, workspaces::unused, WINDOW_CLOSED_STOP};
    use tokio::time::Instant;
    let rig = Rig::start().await;
    let (_, alice_id) = rig.login("alice").await;
    let alice = signed_in(alice_id, "alice", Role::User);
    let code = &rig.state.code;
    assert_eq!(CODE.stop, StopWhen::WindowClosed(WINDOW_CLOSED_STOP));
    let start = Instant::now();
    let at = |minutes: u64| start + std::time::Duration::from_secs(minutes * 60);

    // The window is open (here minimized, beside File Station): VS Code goes
    // on for days, with no browser showing the desktop (the tab closed, the
    // account signed out) and no connection to it.
    save_desktop(&rig, &alice, &["files", APP_ID]).await;
    assert_eq!(code.open_sockets(alice_id), 0);
    for minutes in [0, 31, 24 * 60, 7 * 24 * 60] {
        assert_eq!(unused(&rig.state, code, alice_id, at(minutes)).await, None);
    }

    // The window was closed: it stops a moment later, not at once (a reload,
    // or the window opened again, keeps it).
    let closed = 7 * 24 * 60 + 1;
    save_desktop(&rig, &alice, &["files"]).await;
    assert_eq!(unused(&rig.state, code, alice_id, at(closed)).await, None);
    assert_eq!(
        unused(&rig.state, code, alice_id, at(closed + 2)).await,
        Some("its window was closed")
    );

    // VS Code open in a tab of its own (no window): it goes on while that
    // tab is connected, and stops once it is closed too.
    let tab = code.socket_opened(alice_id);
    assert_eq!(
        unused(
            &rig.state,
            code,
            alice_id,
            Instant::now() + WINDOW_CLOSED_STOP * 30
        )
        .await,
        None
    );
    drop(tab);
    assert_eq!(
        unused(
            &rig.state,
            code,
            alice_id,
            Instant::now() + WINDOW_CLOSED_STOP
        )
        .await,
        Some("its window was closed")
    );

    // A phone still stops after half an hour without a window.
    assert!(matches!(PHONE.stop, StopWhen::Idle(_)));
}

#[tokio::test]
async fn an_administrator_s_kept_vs_code_goes_on_without_a_window() {
    use super::workspaces::{set_keeps_running, unused};
    use tokio::time::Instant;
    let rig = Rig::start().await;
    let (_, boss_id) = rig.login("boss").await;
    set_keeps_running(&rig.state, boss_id, true).await.unwrap();
    let later = Instant::now() + std::time::Duration::from_secs(24 * 3600);
    assert_eq!(
        unused(&rig.state, &rig.state.code, boss_id, later).await,
        None
    );
    set_keeps_running(&rig.state, boss_id, false).await.unwrap();
    assert_eq!(
        unused(&rig.state, &rig.state.code, boss_id, later).await,
        Some("its window was closed")
    );
}

/// An account's access that cannot be told for a moment (App Center has not
/// listed its apps, as in this rig) does not cut VS Code's connections: they
/// last past the looks RAST takes; signing out still ends them.
#[tokio::test]
async fn a_vs_code_connection_outlasts_a_check_that_cannot_tell() {
    let rig = Rig::start().await;
    let (boss, boss_id) = rig.login("boss").await;
    rig.install();
    rig.code_server(boss_id);
    let mut socket = rig
        .websocket("/code/ws", &boss, "https://rast.test")
        .await
        .unwrap();
    assert!(matches!(socket.next().await, Some(Ok(Msg::Text(_)))));
    tokio::time::sleep(super::proxy::SESSION_CHECK * 3 + std::time::Duration::from_millis(500))
        .await;
    socket.send(Msg::Text("still here".into())).await.unwrap();
    match tokio::time::timeout(std::time::Duration::from_secs(5), socket.next()).await {
        Ok(Some(Ok(Msg::Text(text)))) => assert_eq!(text.as_str(), "echo still here"),
        other => panic!("the connection was cut: {other:?}"),
    }

    // Signed out (the session revoked): the next look ends it.
    sqlx::query("UPDATE sessions SET revoked_at = ? WHERE user_id = ?")
        .bind(crate::db::now_ms())
        .bind(boss_id)
        .execute(&rig.state.db)
        .await
        .unwrap();
    let ended = tokio::time::timeout(super::proxy::SESSION_CHECK * 3, async {
        while let Some(Ok(Msg::Text(_))) = socket.next().await {}
    })
    .await;
    assert!(ended.is_ok(), "still connected after signing out");
}

#[tokio::test]
async fn vs_code_s_browser_state_is_the_account_s_own_across_sign_ins() {
    let rig = Rig::start().await;
    rig.install();
    let (boss, csrf, boss_id) = rig.login_with_csrf("boss").await;
    let get = |cookie: String| {
        let rig = &rig;
        async move {
            let (status, _, body) = rig
                .send("GET", "/api/code/browser-state", Some(&cookie), &[], "")
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            serde_json::from_str::<serde_json::Value>(&body).unwrap()
        }
    };
    let put = |cookie: String, csrf: String, body: serde_json::Value| {
        let rig = &rig;
        async move {
            rig.send(
                "PUT",
                "/api/code/browser-state",
                Some(&cookie),
                &[
                    ("content-type", "application/json"),
                    ("x-csrf-token", &csrf),
                ],
                &body.to_string(),
            )
            .await
        }
    };

    // Nothing saved yet.
    let seen = get(boss.clone()).await;
    assert_eq!(seen["account"], json!(boss_id));
    assert!(seen["state"].is_null() && seen["updatedAt"].is_null());

    let state = json!({
        "version": 1,
        "databases": {
            "vscode-web-state-db-global": {"workbench.sideBar.position": "1", "colorThemeData": "{}"},
            "vscode-web-state-db-global-shared": {"content.trust.model.key": "{\"uriTrustInfo\":[]}"},
            "vscode-web-state-db--47c722c7--385e76d": {"workbench.panel.hidden": "false"}
        },
        "local": {"userDataProfiles": "[]"}
    });
    let (status, _, body) = put(boss.clone(), csrf.clone(), json!({"state": state})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first: serde_json::Value = serde_json::from_str(&body).unwrap();

    // Signed out and in again (another session, as on another device): the
    // same state.
    let (again, again_csrf, _) = rig.login_with_csrf("boss").await;
    assert_ne!(again, boss);
    let seen = get(again.clone()).await;
    assert_eq!(seen["state"], state);
    assert_eq!(seen["updatedAt"], first["updatedAt"]);
    // A later save is newer, even within the same millisecond.
    let (status, _, body) = put(again.clone(), again_csrf.clone(), json!({"state": state})).await;
    assert_eq!(status, StatusCode::OK);
    let second: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(second["updatedAt"].as_i64() > first["updatedAt"].as_i64());

    // It belongs to VS Code: closed without a grant (403, or 400 in this
    // rig, which does not register the package's app with the policy).
    let (alice, _) = rig.login("alice").await;
    let (status, _, _) = rig
        .send("GET", "/api/code/browser-state", Some(&alice), &[], "")
        .await;
    assert!(matches!(
        status,
        StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST
    ));

    // Only VS Code's own databases and keys: never RAST's storage.
    for bad in [
        json!({"version": 1, "databases": {"rast-cache": {}}}),
        json!({"version": 1, "databases": {}, "local": {"rast.appearance.1": "x"}}),
        json!({"version": 2, "databases": {}}),
    ] {
        let (status, _, _) = put(again.clone(), again_csrf.clone(), json!({"state": bad})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }
    // Without RAST's CSRF token nothing changes.
    let (status, _, _) = rig
        .send(
            "PUT",
            "/api/code/browser-state",
            Some(&again),
            &[("content-type", "application/json")],
            &json!({"state": {"version": 1, "databases": {}}}).to_string(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(get(again).await["state"], state);
}

#[tokio::test]
async fn phpmyadmin_is_the_account_s_own_below_its_own_prefix() {
    let rig = Rig::start().await;
    let (boss, boss_id) = rig.login("boss").await;
    let (alice, alice_id) = rig.login("alice").await;
    let page = "/phpmyadmin/echo?route=/sql";

    let (status, _, _) = rig.send("GET", page, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    rig.install_package(PHPMYADMIN.app_id, PHPMYADMIN.package_id);
    rig.stand_in(&PHPMYADMIN, boss_id);
    rig.stand_in(&PHPMYADMIN, alice_id);

    // phpMyAdmin sees the path as the browser does, and none of RAST's
    // cookies; it can set none of them and be framed by RAST only.
    let (status, headers, body) = rig.send("GET", page, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["uri"], page);
    assert_eq!(seen["cookie"], "theme=dark");
    assert_eq!(headers[header::X_FRAME_OPTIONS], "SAMEORIGIN");
    assert!(headers.get(header::SET_COOKIE).is_none());

    let (status, headers, _) = rig
        .send("GET", "/phpmyadmin?db=shop", Some(&boss), &[], "")
        .await;
    assert_eq!(status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(headers[header::LOCATION], "/phpmyadmin/?db=shop");

    // Its forms carry no CSRF token of RAST's: a change comes from RAST's
    // own page or not at all.
    let post = "/phpmyadmin/echo";
    let (status, _, _) = rig
        .send(
            "POST",
            post,
            Some(&boss),
            &[("origin", "http://evil.example")],
            "sql=DROP",
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = rig
        .send(
            "POST",
            post,
            Some(&boss),
            &[("origin", "https://rast.test")],
            "sql=SELECT",
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("sql=SELECT"));
    // A link or picture on another site, or on a web app's own name under
    // RAST's domain, opens none of its pages; an address typed in does.
    for (from, opens) in [
        ("cross-site", false),
        ("same-site", false),
        ("same-origin", true),
        ("none", true),
    ] {
        let (status, _, body) = rig
            .send("GET", page, Some(&boss), &[("sec-fetch-site", from)], "")
            .await;
        assert_eq!(status == StatusCode::OK, opens, "{from}: {status} {body}");
    }

    // Others need a grant, and never reach someone else's.
    for path in [page, "/api/phpmyadmin/status", "/api/mysql/status"] {
        let (status, _, body) = rig.send("GET", path, Some(&alice), &[], "").await;
        // 403, or 400 here: see `others_need_a_grant_…`.
        assert!(
            matches!(status, StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST),
            "{path}: {status} {body}"
        );
    }
    let (status, _, _) = rig.send("GET", page, None, &[], "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(rig.state.code.open_sockets(boss_id), 0);
}

#[tokio::test]
async fn db_studio_is_the_account_s_own_below_its_own_prefix() {
    use super::program::StopWhen;
    let rig = Rig::start().await;
    let (boss, token, boss_id) = rig.login_with_csrf("boss").await;
    let (alice, alice_id) = rig.login("alice").await;
    let rows = "/api/dbstudio/mine/echo?table=customers";

    let (status, _, _) = rig.send("GET", rows, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::CONFLICT);
    rig.install_package(DB_STUDIO.app_id, DB_STUDIO.package_id);
    rig.stand_in(&DB_STUDIO, boss_id);
    rig.stand_in(&DB_STUDIO, alice_id);

    // It sees the path without RAST's prefix, and none of RAST's cookies or
    // headers; it can set none of them and be framed by RAST only.
    let (status, headers, body) = rig.send("GET", rows, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["uri"], "/echo?table=customers");
    assert_eq!(seen["cookie"], "theme=dark");
    assert_eq!(headers[header::X_FRAME_OPTIONS], "SAMEORIGIN");
    assert!(headers.get(header::SET_COOKIE).is_none());

    // A change carries RAST's CSRF token and comes from RAST's own page.
    let post = "/api/dbstudio/mine/echo";
    let sql = r#"{"sql":"UPDATE customers SET name = 'Ana'"}"#;
    for (extra, allowed) in [
        (None, false),
        (Some(("origin", "http://evil.example")), false),
        (Some(("origin", "https://rast.test")), true),
    ] {
        let mut sent = vec![("x-csrf-token", token.as_str())];
        sent.extend(extra);
        let (status, _, body) = rig.send("POST", post, Some(&boss), &sent, sql).await;
        assert_eq!(
            status == StatusCode::OK,
            allowed,
            "{extra:?}: {status} {body}"
        );
        if allowed {
            // The session's token stays with RAST.
            let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(seen["csrf"], "");
        }
    }
    let (status, _, _) = rig
        .send(
            "POST",
            post,
            Some(&boss),
            &[("origin", "https://rast.test")],
            sql,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A link or picture elsewhere reads none of it.
    for (from, opens) in [
        ("cross-site", false),
        ("same-site", false),
        ("same-origin", true),
    ] {
        let (status, _, body) = rig
            .send("GET", rows, Some(&boss), &[("sec-fetch-site", from)], "")
            .await;
        assert_eq!(status == StatusCode::OK, opens, "{from}: {status} {body}");
    }

    // Others need a grant, and never reach someone else's.
    for path in [rows, "/api/dbstudio/status"] {
        let (status, _, body) = rig.send("GET", path, Some(&alice), &[], "").await;
        // 403, or 400 here: see `others_need_a_grant_…`.
        assert!(
            matches!(status, StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST),
            "{path}: {status} {body}"
        );
    }
    let (status, _, _) = rig.send("GET", rows, None, &[], "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(matches!(DB_STUDIO.stop, StopWhen::WindowClosed(_)));
}

#[tokio::test]
async fn db_studio_finishes_its_work_before_it_stops() {
    use super::{workspaces::reason_to_stop, Listed};
    use std::sync::atomic::{AtomicBool, Ordering};
    let rig = Rig::start().await;
    let (_, boss_id) = rig.login("boss").await;
    rig.install_package(DB_STUDIO.app_id, DB_STUDIO.package_id);
    let socket = DB_STUDIO.workspace_socket(&rig.state.config.worker_socket, boss_id);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let busy = std::sync::Arc::new(AtomicBool::new(true));
    let asked = busy.clone();
    let program = Router::new().route(
        "/busy",
        get(move || async move { axum::Json(json!({ "busy": asked.load(Ordering::SeqCst) })) }),
    );
    let listener = UnixListener::bind(&socket).unwrap();
    let serving = tokio::spawn(async move { axum::serve(listener, program).await });
    // Another version than the installed one, so there is a reason to stop.
    let workspace = |running| Listed {
        owner: boss_id,
        running,
        version: Some("0.0.1".into()),
        shares: Vec::new(),
    };
    let studio = &rig.state.dbstudio;
    let why = Some("the package was updated");

    // A restore goes on; the reason holds once it is over.
    let (on, off) = (workspace(true), workspace(false));
    assert_eq!(reason_to_stop(&rig.state, studio, &on).await, None);
    assert_eq!(reason_to_stop(&rig.state, studio, &off).await, why);
    busy.store(false, Ordering::SeqCst);
    assert_eq!(reason_to_stop(&rig.state, studio, &on).await, why);

    // A version that does not know the question has nothing to finish, and
    // neither has a program that does not answer.
    serving.abort();
    std::fs::remove_file(&socket).unwrap();
    assert_eq!(reason_to_stop(&rig.state, studio, &on).await, why);
    rig.stand_in(&DB_STUDIO, boss_id);
    assert_eq!(reason_to_stop(&rig.state, studio, &on).await, why);

    // An account that lost the app has no say.
    busy.store(true, Ordering::SeqCst);
    sqlx::query("UPDATE users SET active = 0 WHERE id = ?")
        .bind(boss_id)
        .execute(&rig.state.db)
        .await
        .unwrap();
    assert_eq!(reason_to_stop(&rig.state, studio, &on).await, why);
}

#[tokio::test]
async fn rast_code_talks_to_the_account_s_own_program_only() {
    let rig = Rig::start().await;
    let (boss, token, boss_id) = rig.login_with_csrf("boss").await;
    let (alice, alice_id) = rig.login("alice").await;
    let ws = "/api/rast-code/server/ws";
    let start = "/api/rast-code/start";
    let own = "https://rast.test";
    let from_rast = [("x-csrf-token", token.as_str()), ("origin", own)];

    // Not installed: said at once, and nothing is started.
    let (status, _, body) = rig.send("POST", start, Some(&boss), &from_rast, "").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    rig.install_package(EDITOR.app_id, EDITOR.package_id);
    let _license = crate::apphost::pro::tests::fixture(&rig.state, true);
    // Installed: only a start with RAST's token goes on to the worker, which
    // is not there in this test.
    let (status, _, _) = rig.send("POST", start, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = rig.send("POST", start, Some(&boss), &from_rast, "").await;
    assert_ne!(status, StatusCode::FORBIDDEN, "{body}");

    // Not running: the page hears so instead of a WebSocket.
    assert!(rig.websocket(ws, &boss, own).await.is_err());
    rig.stand_in(&EDITOR, boss_id);
    rig.stand_in(&EDITOR, alice_id);

    // The terminals behind it open for RAST's own page only.
    assert!(rig
        .websocket(ws, &boss, "http://evil.example")
        .await
        .is_err());
    let mut socket = rig.websocket(ws, &boss, own).await.unwrap();
    assert!(matches!(socket.next().await, Some(Ok(Msg::Text(_)))));
    socket.send(Msg::Text("hi".into())).await.unwrap();
    let Some(Ok(Msg::Text(text))) = socket.next().await else {
        panic!("no answer")
    };
    assert_eq!(text.as_str(), "echo hi");
    // It counts as use of this program, not of VS Code.
    assert_eq!(rig.state.editor.open_sockets(boss_id), 1);
    assert_eq!(rig.state.code.open_sockets(boss_id), 0);

    // The prefix is RAST's, and a page elsewhere reads nothing.
    let echo = "/api/rast-code/server/echo?a=1";
    let (status, _, body) = rig.send("GET", echo, Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["uri"], "/echo?a=1");
    let elsewhere = [("sec-fetch-site", "cross-site")];
    let (status, _, _) = rig.send("GET", echo, Some(&boss), &elsewhere, "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Others need a grant, and never reach someone else's.
    let (status, _, body) = rig.send("GET", echo, Some(&alice), &[], "").await;
    // 403, or 400 here: see `others_need_a_grant_…`.
    assert!(
        matches!(status, StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST),
        "{status} {body}"
    );
    assert!(rig.websocket(ws, &alice, own).await.is_err());
    let (status, _, _) = rig.send("GET", echo, None, &[], "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn rast_code_opens_with_a_rast_pro_license() {
    let rig = Rig::start().await;
    let (boss, token, boss_id) = rig.login_with_csrf("boss").await;
    let (alice, _) = rig.login("alice").await;
    let from_rast = [
        ("x-csrf-token", token.as_str()),
        ("origin", "https://rast.test"),
    ];
    let access = "/api/rast-code/access";
    let ask = async |method: &str, path: &str| {
        let (status, _, body) = rig.send(method, path, Some(&boss), &from_rast, "").await;
        (status, body)
    };
    let both = [("GET", access), ("POST", "/api/rast-code/start")];
    let locked = "RAST Code requires an active RAST Pro license.";
    let unknown = "RAST Pro could not verify RAST Code access.";

    assert_eq!(ask("GET", access).await.0, StatusCode::CONFLICT);
    rig.install_package(EDITOR.app_id, EDITOR.package_id);
    let refused = async |code: StatusCode, why: &str| {
        for (method, path) in both {
            let (status, body) = ask(method, path).await;
            assert_eq!(status, code, "{path}: {body}");
            assert!(body.contains(why), "{path}: {body}");
        }
    };
    // Without RAST Pro there is no license; one that is starting cannot tell.
    refused(StatusCode::FORBIDDEN, locked).await;
    crate::apphost::pro::tests::silent(&rig.state);
    refused(StatusCode::SERVICE_UNAVAILABLE, unknown).await;
    let license = crate::apphost::pro::tests::fixture(&rig.state, false);
    refused(StatusCode::FORBIDDEN, locked).await;
    // An account without the app hears about its account, not about licenses.
    let (status, _, body) = rig.send("GET", access, Some(&alice), &[], "").await;
    // 403, or 400 here: see `others_need_a_grant_…`.
    assert!(
        matches!(status, StatusCode::FORBIDDEN | StatusCode::BAD_REQUEST),
        "{status} {body}"
    );
    assert!(!body.contains(locked), "{body}");

    license.send(true).unwrap();
    assert_eq!(ask("GET", access).await, (StatusCode::OK, "{}".into()));
    let (status, body) = ask("POST", "/api/rast-code/start").await;
    assert!(
        status != StatusCode::FORBIDDEN && !body.contains(unknown),
        "on to the worker, which is not there in this test: {status} {body}"
    );

    // The license ends: what runs answers on, and a new start is refused.
    rig.stand_in(&EDITOR, boss_id);
    license.send(false).unwrap();
    let (status, _) = ask("GET", "/api/rast-code/server/echo").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        ask("POST", "/api/rast-code/start").await.0,
        StatusCode::FORBIDDEN
    );
}

/// Headers an answer of the account's program may never bring along.
fn nothing_greedy(headers: &HeaderMap) {
    for name in [
        header::SET_COOKIE,
        header::ACCESS_CONTROL_ALLOW_CREDENTIALS,
        header::LINK,
        header::REFRESH,
        header::LOCATION,
    ] {
        assert!(headers.get(&name).is_none(), "{name}");
    }
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(
        headers
            .get_all(header::CONTENT_SECURITY_POLICY)
            .iter()
            .count(),
        1
    );
}

#[tokio::test]
async fn what_rast_code_s_program_answers_is_data() {
    let rig = Rig::start().await;
    let (boss, boss_id) = rig.login("boss").await;
    rig.install_package(EDITOR.app_id, EDITOR.package_id);
    rig.stand_in(&EDITOR, boss_id);
    let of = |path: &str| format!("/api/rast-code/server/extension/{path}");

    // Whatever runs in the account's sandbox may answer in the program's
    // place: at RAST's own address it is neither a page nor a script.
    let (status, headers, body) = rig.send("GET", &of("own/a.js"), Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    nothing_greedy(&headers);
    assert_eq!(headers[header::CONTENT_TYPE], "text/plain; charset=utf-8");
    assert!(headers.get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
    let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(policy.starts_with("sandbox; default-src 'none';"));
    // What helps the browser keep it stays.
    assert_eq!(headers[header::ETAG], "\"one\"");
    assert_eq!(headers[header::CACHE_CONTROL], "public, max-age=604800");

    // It sends the window nowhere else.
    let (status, headers, _) = rig.send("GET", &of("moved"), Some(&boss), &[], "").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(headers.get(header::LOCATION).is_none());
}

#[tokio::test]
async fn pages_of_extensions_open_with_their_key_alone() {
    use super::webviews::address;
    let rig = Rig::start().await;
    let (boss, boss_id) = rig.login("boss").await;
    let (_, alice_id) = rig.login("alice").await;
    let user = |id: i64| {
        let state = rig.state.clone();
        async move {
            let session = sqlx::query_scalar("SELECT id FROM sessions WHERE user_id = ?")
                .bind(id)
                .fetch_one(&state.db)
                .await
                .unwrap();
            let user = super::workspaces::account(&state, id).await.unwrap();
            AuthUser {
                session_id: session,
                ..user.unwrap()
            }
        }
    };
    let pages = address(&rig.state, &user(boss_id).await);
    let page = format!("{pages}abc/-/home/boss/a%20b.css?3");

    // Not installed, then not running: nothing to show.
    let (status, _, _) = rig.send("GET", &page, None, &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    rig.install_package(EDITOR.app_id, EDITOR.package_id);
    let (status, headers, _) = rig.send("GET", &page, None, &[], "").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    nothing_greedy(&headers);
    rig.stand_in(&EDITOR, boss_id);
    rig.stand_in(&EDITOR, alice_id);

    // Without a session: the frame has none. Only the part of the program
    // for such pages is reached, and it sees no cookies.
    let (status, headers, body) = rig.send("GET", &page, None, &[], "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["uri"], "/webview/abc/-/home/boss/a%20b.css");
    let (_, _, body) = rig.send("GET", &page, Some(&boss), &[], "").await;
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert!(seen["cookie"].is_null(), "{seen}");

    // Closed off from RAST, whatever the answer asks for.
    nothing_greedy(&headers);
    let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(policy.starts_with("sandbox allow-scripts "), "{policy}");
    assert!(!policy.contains("allow-same-origin"));
    assert!(!policy.contains("allow-top-navigation"));
    assert!(policy.contains("frame-ancestors 'self'"));
    assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-cache");
    assert_eq!(headers[header::REFERRER_POLICY], "no-referrer");
    let (status, headers, _) = rig
        .send("GET", &format!("{pages}abc/moved"), None, &[], "")
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(headers.get(header::LOCATION).is_none());

    // It reads only, and a made-up key opens nothing.
    let (status, _, _) = rig.send("POST", &page, None, &[], "").await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let theirs = page.replacen(&format!("/{boss_id}-"), &format!("/{alice_id}-"), 1);
    assert_ne!(theirs, page);
    for wrong in [
        theirs.as_str(),
        "/api/rast-code/webview/x/abc/",
        "/api/rast-code/webview/1-/abc/",
        &format!("/api/rast-code/webview/{boss_id}-{}/abc/", "0".repeat(64)),
    ] {
        let (status, headers, _) = rig.send("GET", wrong, Some(&boss), &[], "").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{wrong}");
        assert_eq!(headers[header::CACHE_CONTROL], "no-store", "{wrong}");
    }
    // Neither does the key of an account without the app.
    let theirs = format!("{}abc/", address(&rig.state, &user(alice_id).await));
    let (status, _, _) = rig.send("GET", &theirs, None, &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // It ends with the session it was made for.
    sqlx::query("UPDATE sessions SET revoked_at = 1 WHERE user_id = ?")
        .bind(boss_id)
        .execute(&rig.state.db)
        .await
        .unwrap();
    let (status, _, _) = rig.send("GET", &page, None, &[], "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn mysql_runs_while_it_is_switched_on() {
    use super::{
        program::StopWhen,
        workspaces::{switch, switched_on, unused},
    };
    use tokio::time::Instant;
    let rig = Rig::start().await;
    let (_, boss_id) = rig.login("boss").await;
    let (_, alice_id) = rig.login("alice").await;
    let mysql = &rig.state.mysql;
    assert_eq!(MYSQL.stop, StopWhen::Manual);
    let later = Instant::now() + std::time::Duration::from_secs(30 * 24 * 3600);

    // Never switched on: a server that runs anyway stops.
    assert!(!switched_on(&rig.state, &MYSQL, boss_id).await.unwrap());
    assert_eq!(
        unused(&rig.state, mysql, boss_id, Instant::now()).await,
        Some("switched off")
    );
    // Switched on: it goes on without a window or a connection, for as long
    // as it is on; one account's switch is not another's.
    switch(&rig.state, &MYSQL, boss_id, true).await.unwrap();
    assert_eq!(unused(&rig.state, mysql, boss_id, later).await, None);
    assert_eq!(
        unused(&rig.state, mysql, alice_id, later).await,
        Some("switched off")
    );
    switch(&rig.state, &MYSQL, boss_id, false).await.unwrap();
    assert_eq!(
        unused(&rig.state, mysql, boss_id, Instant::now()).await,
        Some("switched off")
    );
    // phpMyAdmin goes with its window, as VS Code does.
    assert!(matches!(PHPMYADMIN.stop, StopWhen::WindowClosed(_)));
}

#[tokio::test]
async fn phpmyadmin_needs_mysql_which_stays_switched_on() {
    use super::workspaces::switched_on;
    let rig = Rig::start().await;
    let (boss, token, boss_id) = rig.login_with_csrf("boss").await;
    let headers = [
        ("x-csrf-token", token.as_str()),
        ("origin", "https://rast.test"),
    ];
    rig.install_package(PHPMYADMIN.app_id, PHPMYADMIN.package_id);

    let (status, _, body) = rig
        .send("POST", "/api/phpmyadmin/start", Some(&boss), &headers, "")
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("install MySQL"), "{body}");
    assert!(!switched_on(&rig.state, &MYSQL, boss_id).await.unwrap());

    // Starting MySQL switches it on first; with no Docker here, starting
    // it is refused, and it stays on for the next look.
    rig.install_package(MYSQL.app_id, MYSQL.package_id);
    let (status, _, body) = rig
        .send("POST", "/api/mysql/start", Some(&boss), &headers, "")
        .await;
    assert!(
        status.is_server_error() || status.is_success(),
        "{status} {body}"
    );
    assert!(switched_on(&rig.state, &MYSQL, boss_id).await.unwrap());

    let (status, _, body) = rig
        .send("GET", "/api/mysql/status", Some(&boss), &[], "")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["on"], true);
    assert_eq!(
        seen["socket"],
        "/home/boss/.local/share/rast-mysql/mysqld.sock"
    );

    // Its first start can outlast a request: it goes on, and its window is
    // told to ask again instead of that it failed.
    let socket = MYSQL.control_socket(&rig.state.config.worker_socket);
    std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let worker = UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move {
        while let Ok((asked, _)) = worker.accept().await {
            let mut asked = BufReader::new(asked);
            asked.read_line(&mut String::new()).await.unwrap();
            let answer =
                json!({"ok": false, "code": "starting", "message": "MySQL is still starting."});
            let _ = asked.write_all(format!("{answer}\n").as_bytes()).await;
        }
    });
    let (status, _, body) = rig
        .send("POST", "/api/mysql/start", Some(&boss), &headers, "")
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let seen: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(seen["state"], "preparing");
    assert_eq!(seen["message"], "MySQL is still starting.");

    // Switched off: phpMyAdmin goes with it.
    let (status, _, body) = rig
        .send("POST", "/api/mysql/stop", Some(&boss), &headers, "")
        .await;
    assert!(
        status.is_success() || status.is_server_error(),
        "{status} {body}"
    );
    assert!(!switched_on(&rig.state, &MYSQL, boss_id).await.unwrap());
}

/// RAST AI 2's window keeps the person's VS Code, where its chats work; other
/// programs do not go on for it.
#[tokio::test]
async fn the_chats_window_keeps_vs_code_running() {
    use super::workspaces::{unused, CHATS_APP};
    let rig = Rig::start().await;
    let (_, boss) = rig.login("boss").await;
    let later = tokio::time::Instant::now() + super::WINDOW_CLOSED_STOP * 2;
    let why = |program: &'static Program| {
        let workspaces = match program.id {
            "code" => rig.state.code.clone(),
            _ => rig.state.editor.clone(),
        };
        let state = rig.state.clone();
        async move {
            workspaces.touch(boss);
            unused(&state, &workspaces, boss, later).await
        }
    };
    assert_eq!(why(&CODE).await, Some("its window was closed"));
    let session = json!({"version": 1, "windows": [{"key": "w-1", "appId": CHATS_APP}]});
    sqlx::query("INSERT INTO desktop_sessions (user_id, state, updated_at) VALUES (?, ?, 1)")
        .bind(boss)
        .bind(session.to_string())
        .execute(&rig.state.db)
        .await
        .unwrap();
    assert_eq!(why(&CODE).await, None);
    assert_eq!(why(&EDITOR).await, Some("its window was closed"));
}
