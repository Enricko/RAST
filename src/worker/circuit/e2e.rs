//! Loopback HTTP and WebSocket clients. Run the ignored tests alone: the
//! access evaluator's installed-app list is process-wide.
use std::{fs, net::SocketAddr, panic::AssertUnwindSafe, path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{header, HeaderMap, Request, StatusCode},
};
use futures::{FutureExt, SinkExt, StreamExt};
use http_body_util::BodyExt;
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::{
    net::{TcpListener, TcpStream},
    time::{sleep, timeout},
};
use tokio_tungstenite::{
    client_async,
    tungstenite::{client::IntoClientRequest, Message},
    WebSocketStream,
};

use super::{Board, Broker, WorkerOptions, MAX_PZW};
use crate::{
    access, api,
    apphost::App,
    auth::Role,
    circuit::APP_ID,
    config::{Config, FileConfig},
    state::AppState,
};

const API: &str = "/api/circuit-studio/v1";
const PATH: &str = "/experiment.pzw";

struct Policy(Vec<access::PackageApp>);
impl Drop for Policy {
    fn drop(&mut self) {
        access::set_package_apps(std::mem::take(&mut self.0));
    }
}

fn install(state: &AppState) -> Policy {
    let lab = PathBuf::from(std::env::var_os("CIRCUIT_LAB").expect("set CIRCUIT_LAB"));
    let package = lab.parent().unwrap();
    let version = fs::read_to_string(package.join("VERSION")).unwrap();
    let version = version.trim();
    assert!(crate::codeserver::valid_version(version) && version != "current");
    let root = state
        .config
        .packages_dir()
        .join("runtimes")
        .join(APP_ID)
        .join(version);
    let dst = root.join("lab");
    fs::create_dir_all(&dst).unwrap();
    // No image.tar: even if the image disappears mid-test, the worker cannot
    // load it into the daemon. The worker itself uses --pull=never.
    for file in [
        Board::Classic.fixture(),
        Board::C3.fixture(),
        "relay.py",
        "image.id",
        "image.sha256",
    ] {
        fs::copy(lab.join(file), dst.join(file)).unwrap();
    }
    if std::env::var_os("CIRCUIT_LIVE_UI").is_some() {
        fn stage_ui(src: &std::path::Path, dst: &std::path::Path) {
            fs::create_dir_all(dst).unwrap();
            for item in fs::read_dir(src).unwrap() {
                let file = item.unwrap();
                let dest = dst.join(file.file_name());
                let kind = file.file_type().unwrap();
                if kind.is_dir() {
                    stage_ui(&file.path(), &dest);
                } else if kind.is_file() {
                    fs::copy(file.path(), dest).unwrap();
                }
            }
        }
        stage_ui(&package.join("ui"), &root.join("ui"));
    }
    let spec = serde_json::from_slice(&fs::read(package.join("app.json")).unwrap()).unwrap();
    let mut app =
        App::for_tests_in_package(APP_ID, APP_ID, spec, state.config.apps_dir().join(APP_ID));
    let installed = Arc::get_mut(&mut app).unwrap();
    assert_eq!(installed.spec.id, APP_ID);
    assert!(installed.spec.server.is_none());
    installed.root = root;
    installed.version = version.into();
    state.apps.insert_for_tests(app);
    policy()
}

fn policy() -> Policy {
    let previous = Policy(
        access::app_ids()
            .iter()
            .filter_map(|id| access::package_app(id))
            .collect(),
    );
    let mut apps = previous.0.clone();
    apps.push(access::PackageApp {
        id: APP_ID.into(),
        name: "RAST Circuit Studio".into(),
        description: String::new(),
        window_only: true,
    });
    access::set_package_apps(apps);
    previous
}

struct Session {
    addr: SocketAddr,
    cookie: String,
    csrf: String,
    id: i64,
}

impl Session {
    fn anonymous(state: &AppState) -> Self {
        Self {
            addr: state.config.bind,
            cookie: String::new(),
            csrf: String::new(),
            id: 0,
        }
    }

    async fn login(state: &AppState, name: &str, role: Role) -> Self {
        let password = format!("Pw-{}-A1!", uuid::Uuid::new_v4());
        let user =
            crate::users::create(&state.db, &state.config, name, &password, role, None, None)
                .await
                .unwrap();
        fs::create_dir_all(state.storage.home_dir(name)).unwrap();
        let mut session = Self {
            id: user.id,
            ..Self::anonymous(state)
        };
        let (headers, body) = session
            .send(
                "POST",
                "/api/auth/login",
                json!({"username": name, "password": password}),
                StatusCode::OK,
            )
            .await;
        assert_eq!(body["user"]["id"], user.id);
        session.cookie = headers[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        session.csrf = body["csrfToken"].as_str().unwrap().to_owned();
        session
    }

    async fn send(
        &self,
        method: &str,
        path: &str,
        data: Value,
        expected: StatusCode,
    ) -> (HeaderMap, Value) {
        let stream = TcpStream::connect(self.addr).await.unwrap();
        let (mut client, connection) = http1::handshake(TokioIo::new(stream)).await.unwrap();
        tokio::spawn(connection);
        let mut req = Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, self.addr.to_string())
            .header(header::ORIGIN, format!("http://{}", self.addr))
            .header(header::CONTENT_TYPE, "application/json");
        if !self.cookie.is_empty() {
            req = req
                .header(header::COOKIE, &self.cookie)
                .header("x-csrf-token", &self.csrf);
        }
        let payload = if data.is_null() {
            Body::empty()
        } else {
            Body::from(data.to_string())
        };
        let response = client
            .send_request(req.body(payload).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        assert_eq!(
            parts.status,
            expected,
            "{method} {path}: {}",
            String::from_utf8_lossy(&bytes)
        );
        (parts.headers, serde_json::from_slice(&bytes).unwrap())
    }

    async fn rule(&self, user: &Self, rule: &str) {
        let path = format!("/api/users/{}/access-rules", user.id);
        let rules = json!({"appRules": [{"appId": APP_ID, "rule": rule}]});
        let (_, saved) = self.send("PUT", &path, rules, StatusCode::OK).await;
        assert_eq!(saved["appRules"][0]["rule"], rule);
    }

    async fn circuit(&self, op: &str, data: Value, expected: StatusCode) -> Value {
        let method = if op == "status" { "GET" } else { "POST" };
        self.send(method, &format!("{API}/{op}"), data, expected)
            .await
            .1
    }

    async fn display(&self, csrf: &str, generation: &Value) -> WebSocketStream<TcpStream> {
        let mut req = format!("ws://{}{API}/display", self.addr)
            .into_client_request()
            .unwrap();
        req.headers_mut()
            .insert(header::COOKIE, self.cookie.parse().unwrap());
        req.headers_mut().insert(
            header::ORIGIN,
            format!("http://{}", self.addr).parse().unwrap(),
        );
        let stream = TcpStream::connect(self.addr).await.unwrap();
        let (mut ws, _) = client_async(req, stream).await.unwrap();
        let hello = json!({"type": "rast.start", "csrf": csrf, "generation": generation});
        ws.send(Message::Text(hello.to_string().into()))
            .await
            .unwrap();
        ws
    }
}

async fn frame(ws: &mut WebSocketStream<TcpStream>) -> Message {
    timeout(Duration::from_secs(18), ws.next())
        .await
        .expect("display timed out")
        .unwrap()
        .unwrap()
}

async fn exercise(state: &AppState, broker: &Broker) {
    use StatusCode as S;
    Session::anonymous(state)
        .circuit("status", Value::Null, S::UNAUTHORIZED)
        .await;
    let boss = Session::login(state, "boss", Role::Admin).await;
    if let Some(test) = std::env::var_os("CIRCUIT_LIVE_UI") {
        use tokio::io::AsyncWriteExt;
        let password = format!("A1-{}!z", uuid::Uuid::new_v4());
        crate::users::create(
            &state.db,
            &state.config,
            "labviewer",
            &password,
            Role::Admin,
            None,
            None,
        )
        .await
        .unwrap();
        fs::create_dir_all(state.storage.home_dir("labviewer")).unwrap();
        let mut child = tokio::process::Command::new("node")
            .arg(test)
            .arg(format!("http://{}", state.config.bind))
            .stdin(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(password.as_bytes())
            .await
            .unwrap();
        assert!(child.wait().await.unwrap().success());
        assert!(broker.inventory().await.unwrap().is_empty());
    }
    let alice = Session::login(state, "alice", Role::User).await;
    let fixture = json!({"board": "classic"});
    alice.circuit("start", fixture.clone(), S::FORBIDDEN).await;
    assert!(broker.inventory().await.unwrap().is_empty());
    boss.rule(&alice, "allow").await;
    let started = alice.circuit("start", fixture.clone(), S::OK).await;
    assert_eq!(started["state"], "running");
    assert_eq!(started["board"], "classic");
    alice.circuit("start", fixture, S::CONFLICT).await;
    assert_eq!(
        boss.circuit("status", Value::Null, S::OK).await["state"],
        "stopped"
    );
    assert_eq!(
        alice.circuit("status", Value::Null, S::OK).await["state"],
        "running"
    );
    assert_eq!(broker.inventory().await.unwrap().len(), 1);

    // A valid CSRF token for a different session is still the wrong one.
    let mut rejected = alice.display(&boss.csrf, &started["generation"]).await;
    assert!(
        matches!(frame(&mut rejected).await, Message::Close(Some(f)) if u16::from(f.code) == 4403)
    );
    let saved = alice
        .circuit(
            "save",
            json!({"path": PATH,"generation":started["generation"]}),
            S::OK,
        )
        .await;
    assert_eq!(saved["path"], PATH);
    let file = state.storage.home_dir("alice").join("experiment.pzw");
    let bytes = fs::read(&file).unwrap();
    assert!(bytes.starts_with(b"PK\x03\x04") && bytes.len() <= MAX_PZW);
    assert_eq!(saved["revision"], hex::encode(Sha256::digest(&bytes)));
    let stat = format!("/api/files/stat?path={PATH}");
    assert_eq!(
        alice.send("GET", &stat, Value::Null, S::OK).await.1["size"],
        bytes.len()
    );
    boss.send("GET", &stat, Value::Null, S::NOT_FOUND).await;
    alice
        .circuit(
            "save",
            json!({"path": PATH, "revision": "0".repeat(64), "generation":started["generation"]}),
            S::CONFLICT,
        )
        .await;
    assert_eq!(fs::read(file).unwrap(), bytes);
    assert_eq!(
        alice
            .circuit("stop", json!({"generation":started["generation"]}), S::OK)
            .await["state"],
        "stopped"
    );
    assert!(broker.inventory().await.unwrap().is_empty());

    // Pass the opposite board: the actual saved archive decides on reopen.
    let reopened = alice
        .circuit("start", json!({"path": PATH, "board": "c3"}), S::OK)
        .await;
    assert_ne!(reopened["generation"], saved["generation"]);
    for key in ["state", "board", "path", "revision"] {
        assert_eq!(reopened[key], saved[key]);
    }
    let mut ws = alice.display(&alice.csrf, &reopened["generation"]).await;
    let Message::Text(ready) = frame(&mut ws).await else {
        panic!("expected rast.ready")
    };
    assert_eq!(
        serde_json::from_str::<Value>(&ready).unwrap()["type"],
        "rast.ready"
    );
    let mut banner = Vec::new();
    while banner.len() < 12 {
        let Message::Binary(chunk) = frame(&mut ws).await else {
            panic!("expected binary RFB greeting")
        };
        banner.extend_from_slice(&chunk);
    }
    assert!(banner.starts_with(b"RFB ") && banner[11] == b'\n');
    boss.rule(&alice, "none").await;
    let closed = frame(&mut ws).await;
    // The reaper may observe revocation before the WS event handler does.
    assert!(
        matches!(&closed, Message::Close(Some(f)) if matches!(u16::from(f.code), 4403 | 1001)),
        "{closed:?}"
    );
    alice.circuit("status", Value::Null, S::FORBIDDEN).await;
    // Check *before* worker shutdown: Core's revocation sweep stopped the lab.
    timeout(Duration::from_secs(45), async {
        while !broker.inventory().await.unwrap().is_empty() {
            sleep(Duration::from_millis(500)).await;
        }
    })
    .await
    .expect("revoked account's lab was not reaped");
}

async fn setup(dir: &tempfile::TempDir) -> (AppState, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let cfg = Config::from_parts(
        None,
        FileConfig {
            data_dir: Some(dir.path().join("data")),
            storage_dir: Some(dir.path().join("storage")),
            worker_socket: Some(dir.path().join("run/worker.sock")),
            bind: Some(addr.to_string()),
            apps_bind: Some("off".into()),
            public_url: Some(format!("http://{addr}")),
            secure_cookies: Some(false),
            docker_enabled: Some(false),
            max_upload_bytes: Some(MAX_PZW as u64),
            packages_check_interval_minutes: Some(0),
            packages_catalog_url: Some(format!("file://{}/catalog.json", dir.path().display())),
            ..Default::default()
        },
        |_| None,
    )
    .unwrap();
    let state = AppState::new(cfg).await.unwrap();
    (state, listener)
}

fn serve(
    listener: TcpListener,
    router: axum::Router,
) -> tokio::task::JoinHandle<std::io::Result<()>> {
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
    })
}

fn window(state: &AppState) {
    let spec =
        serde_json::from_value(json!({"id":APP_ID,"window":{"sdk":1,"entry":"app.js"}})).unwrap();
    state.apps.insert_for_tests(App::for_tests(
        APP_ID,
        spec,
        state.config.apps_dir().join(APP_ID),
    ));
}

#[tokio::test]
async fn open_rechecks_the_workspace_after_worker_start() {
    open_race(false).await;
}

#[tokio::test]
async fn lost_start_reply_checks_the_workspace_only_after_boot() {
    open_race(true).await;
}

async fn open_race(lost_reply: bool) {
    use std::io::{Cursor, Write};
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
    };
    use StatusCode as S;

    fn workspace(model: &str) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            "picsimlab_workspace/picsimlab.ini",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        writeln!(zip, "picsimlab_lab = \"{model}\"").unwrap();
        zip.finish().unwrap().into_inner()
    }

    let dir = tempfile::tempdir().unwrap();
    let (state, listener) = setup(&dir).await;
    window(&state);
    let _pro = crate::apphost::pro::tests::fixture(&state, true);
    let server = serve(listener, api::router(state.clone()));
    let tab = Session::login(&state, "viewer", Role::Admin).await;
    let socket = state.config.worker_socket.with_file_name("circuit.sock");
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let worker = UnixListener::bind(socket).unwrap();
    let path = state.storage.home_dir("viewer").join("experiment.pzw");
    let original = workspace("ESP32_DevKitC");
    let replacement = workspace("ESP32_C3_DevKitC_02");
    fs::write(&path, &original).unwrap();

    let peer = async {
        let mut active = Value::Null;
        let mut launches = 0;
        let mut failed_stops = 0;
        let mut probes = 0;
        let ops: &[&str] = if lost_reply {
            &[
                "status", "start", "status", "stop", // lost reply, changed
                "status", "start", "status", "status", "status",
                "stop", // lost reply, unchanged
            ]
        } else {
            &[
                "status", "start", "stop", "status", // replaced while opening
                "status", "start", // reopen the replacement
                "status", "stop", "start", "stop", "stop", "stop",
                "status", // deleted during restart
            ]
        };
        for &op in ops {
            let (stream, _) = worker.accept().await.unwrap();
            let mut io = BufReader::new(stream);
            let mut line = String::new();
            io.read_line(&mut line).await.unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["op"], op);
            assert_eq!(req["owner"], tab.id);
            match op {
                "start" => {
                    assert!(active.is_null());
                    active = req["generation"].clone();
                    assert!(active.is_string());
                    let mut input = vec![0; req["size"].as_u64().unwrap() as usize];
                    io.read_exact(&mut input).await.unwrap();
                    launches += 1;
                    assert_eq!(
                        &input,
                        if launches == 1 {
                            &original
                        } else {
                            &replacement
                        }
                    );
                    if lost_reply {
                        continue; // The worker is still booting after Core loses the reply.
                    }
                    if launches == 1 {
                        let temp = path.with_extension("tmp");
                        fs::write(&temp, &replacement).unwrap();
                        fs::rename(temp, &path).unwrap();
                    } else if launches == 3 {
                        fs::remove_file(&path).unwrap();
                        continue;
                    }
                }
                "status" if lost_reply && launches == 2 && active.is_string() => {
                    assert_eq!(req["generation"], active);
                    probes += 1;
                    if probes == 1 {
                        continue; // No running confirmation yet.
                    }
                }
                "status" if lost_reply && launches == 1 && active.is_string() => {
                    let temp = path.with_extension("tmp");
                    fs::write(&temp, &replacement).unwrap();
                    fs::rename(temp, &path).unwrap();
                }
                "stop" => {
                    assert!(active.is_string());
                    assert_eq!(req["generation"], active);
                    if launches == 3 && failed_stops < 2 {
                        failed_stops += 1;
                        continue; // Status must retry this generation, not report it.
                    }
                    active = Value::Null;
                }
                _ => (),
            }
            let run = if active.is_null() {
                "stopped"
            } else {
                "running"
            };
            let reply = json!({"ok":true,"state":run,"size":0,"generation":active});
            io.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        }
    };
    let client = async {
        let open = json!({"board":"classic", "path":PATH});
        let failed_status = async || {
            let failed = tab.circuit("status", Value::Null, S::OK).await;
            assert_eq!(failed["state"], "failed");
            assert!(failed["error"].is_string());
            for field in ["generation", "board", "path", "revision"] {
                assert!(failed[field].is_null());
            }
        };
        if lost_reply {
            tab.circuit("start", open.clone(), S::SERVICE_UNAVAILABLE)
                .await;
            let err = tab.circuit("status", Value::Null, S::CONFLICT).await;
            assert!(err["error"]["message"].as_str().unwrap().contains("Reopen"));
            assert_eq!(fs::read(&path).unwrap(), replacement);
            tab.circuit("start", open, S::SERVICE_UNAVAILABLE).await;
            failed_status().await;
            let fresh = tab.circuit("status", Value::Null, S::OK).await;
            assert_eq!(fresh["state"], "running");
            assert_eq!(fresh["revision"], hex::encode(Sha256::digest(&replacement)));
            tab.circuit("stop", json!({"generation":fresh["generation"]}), S::OK)
                .await;
            return;
        }
        let err = tab.circuit("start", open.clone(), S::CONFLICT).await;
        assert!(err["error"]["message"].as_str().unwrap().contains("Reopen"));
        assert_eq!(fs::read(&path).unwrap(), replacement);
        let idle = tab.circuit("status", Value::Null, S::OK).await;
        assert_eq!(idle["state"], "stopped");
        assert!(idle["generation"].is_null() && idle["revision"].is_null());
        let fresh = tab.circuit("start", open, S::OK).await;
        assert_eq!(fresh["board"], "c3");
        assert_eq!(fresh["revision"], hex::encode(Sha256::digest(&replacement)));
        tab.circuit(
            "restart",
            json!({"generation":fresh["generation"]}),
            S::CONFLICT,
        )
        .await;
        assert!(!path.exists());
        failed_status().await;
        let idle = tab.circuit("status", Value::Null, S::OK).await;
        assert_eq!(idle["state"], "stopped");
        assert!(idle["generation"].is_null() && idle["revision"].is_null());
    };
    timeout(Duration::from_secs(10), async {
        tokio::join!(peer, client)
    })
    .await
    .unwrap();
    server.abort();
    state.events.begin_shutdown();
}

#[tokio::test]
async fn lost_start_reply_preserves_new_generation_and_rejects_stale_tabs() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
    };
    use StatusCode as S;
    let dir = tempfile::tempdir().unwrap();
    let (state, listener) = setup(&dir).await;
    window(&state);
    let _pro = crate::apphost::pro::tests::fixture(&state, true);
    let server = serve(listener, api::router(state.clone()));
    let tab = Session::login(&state, "viewer", Role::Admin).await;
    let socket = state.config.worker_socket.with_file_name("circuit.sock");
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let worker = UnixListener::bind(socket).unwrap();
    let peer = tokio::spawn(async move {
        let mut active = Value::Null;
        let mut launches = 0;
        for expected in [
            "status", "start", "status", "stop", "status", "start", "status", "status", "status",
            "stop", "start", "status", "stop",
        ] {
            let (stream, _) = worker.accept().await.unwrap();
            let mut io = BufReader::new(stream);
            let mut line = String::new();
            io.read_line(&mut line).await.unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["op"], expected);
            match expected {
                "start" => {
                    assert!(active.is_null());
                    launches += 1;
                    active = req["generation"].clone();
                    assert!(active.is_string());
                    if launches == 2 {
                        // Core loses the response. B finishes only after the
                        // next probe is already queued, with the same board as A.
                        drop(io);
                        sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                }
                "stop" => {
                    assert_eq!(req["generation"], active);
                    active = Value::Null;
                }
                _ => (),
            }
            let run = if active.is_null() {
                "stopped"
            } else {
                "running"
            };
            let reply = json!({"ok":true,"state":run,"size":0,"generation":active});
            io.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
        }
    });
    let a = tab
        .circuit("start", json!({"board":"classic"}), S::OK)
        .await;
    let old = json!({"generation":a["generation"]});
    let idle = tab.circuit("stop", old.clone(), S::OK).await;
    assert!(idle["generation"].is_null());
    tab.circuit("start", json!({"board":"classic"}), S::SERVICE_UNAVAILABLE)
        .await;
    let b = tab.circuit("status", Value::Null, S::OK).await;
    assert!(b["generation"].is_string());
    assert_ne!(a["generation"], b["generation"]);
    tab.circuit("start", json!({"board":"c3"}), S::CONFLICT)
        .await;
    tab.circuit(
        "save",
        json!({"generation": a["generation"], "path": PATH}),
        S::CONFLICT,
    )
    .await;
    for op in ["stop", "restart"] {
        tab.circuit(op, old.clone(), S::CONFLICT).await;
    }
    let mut stale = tab.display(&tab.csrf, &a["generation"]).await;
    assert!(
        matches!(frame(&mut stale).await, Message::Close(Some(f)) if u16::from(f.code) == 4409)
    );
    let c = tab
        .circuit("restart", json!({"generation":b["generation"]}), S::OK)
        .await;
    assert_ne!(b["generation"], c["generation"]);
    tab.circuit("stop", json!({"generation":c["generation"]}), S::OK)
        .await;
    peer.await.unwrap();
    server.abort();
    state.events.begin_shutdown();
}

#[tokio::test]
async fn entitlement_revoked_while_display_is_open() {
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::UnixListener,
    };
    let dir = tempfile::tempdir().unwrap();
    let (state, listener) = setup(&dir).await;
    window(&state);
    let pro = crate::apphost::pro::tests::fixture(&state, true);
    let server = serve(listener, api::router(state.clone()));
    let user = Session::login(&state, "viewer", Role::Admin).await;
    let socket = state.config.worker_socket.with_file_name("circuit.sock");
    fs::create_dir_all(socket.parent().unwrap()).unwrap();
    let worker = UnixListener::bind(socket).unwrap();
    let owner = user.id;
    let peer = tokio::spawn(async move {
        for (op, run) in [
            ("status", "stopped"),
            ("start", "running"),
            ("display", "running"),
        ] {
            let (stream, _) = worker.accept().await.unwrap();
            let mut io = BufReader::new(stream);
            let mut line = String::new();
            io.read_line(&mut line).await.unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["owner"], owner);
            assert_eq!(req["op"], op);
            let reply = json!({"ok":true,"state":run,"size":0,"generation":req["generation"]});
            io.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            if op == "display" {
                let mut buf = [0u8; 1];
                assert_eq!(io.read(&mut buf).await.unwrap(), 0);
            }
        }
    });
    let started = user
        .circuit("start", json!({"board":"classic"}), StatusCode::OK)
        .await;
    let mut ws = user.display(&user.csrf, &started["generation"]).await;
    assert!(matches!(frame(&mut ws).await, Message::Text(msg) if msg.contains("rast.ready")));
    pro.send(false).unwrap();
    state.events.publish("settings.changed", json!({}));
    assert!(matches!(frame(&mut ws).await, Message::Close(Some(f)) if u16::from(f.code) == 4403));
    timeout(Duration::from_secs(3), peer)
        .await
        .unwrap()
        .unwrap();
    server.abort();
    state.events.begin_shutdown();
}

#[tokio::test]
#[ignore = "run alone: installs process-wide package access rules; no Docker needed"]
async fn circuit_grant_is_independent_of_pro_admin_rights() {
    use StatusCode as S;
    let dir = tempfile::tempdir().unwrap();
    let (state, listener) = setup(&dir).await;
    window(&state);
    let _policy = policy();
    let pro = crate::apphost::pro::tests::fixture(&state, true);
    let server = serve(listener, api::router(state.clone()));
    let boss = Session::login(&state, "boss", Role::Admin).await;
    let user = Session::login(&state, "viewer", Role::User).await;
    user.circuit("status", Value::Null, S::FORBIDDEN).await;
    boss.rule(&user, "allow").await;
    pro.send(false).unwrap();
    let locked = user.circuit("status", Value::Null, S::FORBIDDEN).await;
    assert_eq!(
        locked["error"]["message"],
        "RAST Circuit Studio requires an active RAST Pro license."
    );
    pro.send(true).unwrap();
    // Reaching the missing worker means that both checks passed.
    assert_eq!(
        user.circuit("status", Value::Null, S::OK).await["state"],
        "failed"
    );
    boss.rule(&user, "none").await;
    user.circuit("status", Value::Null, S::FORBIDDEN).await;
    server.abort();
    state.events.begin_shutdown();
}

#[tokio::test]
#[ignore = "requires CIRCUIT_LAB, a local Docker socket and the pinned image already installed"]
async fn circuit_core_round_trip() {
    assert_eq!(
        std::env::var("DOCKER_HOST").as_deref(),
        Ok("unix:///var/run/docker.sock"),
        "set DOCKER_HOST to the local Unix socket"
    );
    let dir = tempfile::tempdir().unwrap();
    let (state, listener) = setup(&dir).await;
    let _policy = install(&state);
    let _pro = crate::apphost::pro::tests::fixture(&state, true);
    let mut opts = WorkerOptions::from_config(&state.config);
    opts.docker_bin = "docker".into();
    opts.allowed_peer_uid = Some(super::uid());
    let service = super::start(&state.config, &Arc::new(opts)).unwrap();
    let broker = service.broker.clone();
    assert!(broker.base.starts_with(dir.path().canonicalize().unwrap()));
    assert!(
        broker.have_image(super::IMAGE).await,
        "local Docker must already have {}",
        super::IMAGE
    );
    assert!(broker.inventory().await.unwrap().is_empty());
    let socket = service.socket.clone();
    let router = api::router(state.clone()).route(
        "/test-window",
        axum::routing::get(|| async { axum::response::Html(r#"<!doctype html><html lang="id" data-theme="light" data-accent="ocean"><meta charset="UTF-8"><link rel="icon" href="data:,"><link rel="stylesheet" href="/base.css"><link rel="stylesheet" href="/theme.css"><link rel="stylesheet" href="/tokens.css"><style>body{margin:0;display:flex;height:100vh;width:100vw}</style><body><div id="window" class="win-body"></div></body></html>"#) }),
    );
    let server = serve(listener, router);
    let worker = tokio::spawn(service.serve(state.events.shutdown_signal()));
    // Always drain the real service on assertion failure or timeout as well.
    let result = AssertUnwindSafe(timeout(Duration::from_secs(360), exercise(&state, &broker)))
        .catch_unwind()
        .await;
    server.abort();
    state.events.begin_shutdown();
    let stopped = worker.await;
    // A second scoped pass handles a failed remove or a panicked service.
    broker.reap(true).await.unwrap();
    assert!(broker.inventory().await.unwrap().is_empty());
    assert!(fs::read_dir(&broker.base).unwrap().next().is_none());
    assert!(!socket.exists());
    stopped.unwrap();
    match result {
        Ok(outcome) => outcome.expect("RAST Circuit Studio E2E timed out"),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}
