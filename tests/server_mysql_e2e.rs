//! The MySQL a whole server runs, for what runs in RAST: web apps' databases
//! and administrators' phpMyAdmin (`rast::server_mysql`).
//!
//! Nothing of the computer this runs on is asked: the root helper, the
//! Docker worker, phpMyAdmin and the MySQL server are stand-ins made here.
//! What the SQL does on a real MySQL and MariaDB was tried by hand; here it
//! is what RAST sends, to whom, and when.
#![cfg(target_os = "linux")]

use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use axum::{
    body::Body,
    http::{header, HeaderMap, Request, StatusCode},
};
use http_body_util::BodyExt;
use ring::digest::{digest, SHA1_FOR_LEGACY_USE_ONLY as SHA1};
use serde_json::{json, Value};
use tower::ServiceExt;

use rast::{
    api,
    auth::{AuthUser, Role},
    codeserver::{Listed, PHPMYADMIN},
    config::{Config, FileConfig},
    packages::{manifest, store},
    server_mysql::{phpmyadmin::Doors, relay::Address, Place},
    state::AppState,
    studio, users,
};

/// Fictional password of the throwaway accounts these tests create.
const TEST_PASSWORD: &str = "Secret-pass-123";

/// One run of the root helper: for whom, what, and the SQL it was handed.
#[derive(Debug, Clone)]
struct Asked {
    user: String,
    command: String,
    sql: String,
}

/// What every test of this program shares: the sockets named by the
/// environment. Each test looks at what its own accounts asked.
struct Outside {
    asked: Mutex<Vec<Asked>>,
    /// Who signed in to the MySQL stand-in, and to which database.
    signed_in: Mutex<Vec<(String, String)>>,
    /// The next root command for this account fails, saying this. By account:
    /// the tests of this program run at the same time.
    refuse: Mutex<HashMap<String, String>>,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Outside {
    fn get() -> &'static Outside {
        static OUTSIDE: OnceLock<&'static Outside> = OnceLock::new();
        OUTSIDE.get_or_init(|| {
            let outside: &'static Outside = Box::leak(Box::new(Outside {
                asked: Mutex::default(),
                signed_in: Mutex::default(),
                refuse: Mutex::default(),
            }));
            let bind = |name: &str| {
                let path = std::env::temp_dir().join(format!("rast-{name}-{}", std::process::id()));
                let _ = std::fs::remove_file(&path);
                (UnixListener::bind(&path).unwrap(), path)
            };
            let (helper, path) = bind("root");
            std::env::set_var("RAST_TERMINAL_SOCKET", path);
            let (mysql, path) = bind("sql");
            std::env::set_var("RAST_SERVER_MYSQL_SOCKET", path);
            std::thread::spawn(move || {
                for stream in helper.incoming().flatten() {
                    outside.run_as_root(stream);
                }
            });
            std::thread::spawn(move || {
                for stream in mysql.incoming().flatten() {
                    std::thread::spawn(move || outside.serve_mysql(stream));
                }
            });
            outside
        })
    }

    fn run_as_root(&self, mut stream: UnixStream) {
        let mut line = String::new();
        let _ = BufReader::new(&stream).read_line(&mut line);
        let request: Value = serde_json::from_str(&line).unwrap_or_default();
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let asked = Asked {
            user: text(&request["userName"]),
            command: text(&request["command"]),
            sql: text(&request["env"]["RAST_SQL"]),
        };
        let stdout = match asked.sql.contains("information_schema.schemata") {
            true => "orders\ninformation_schema\nmy shop\nmysql\nperformance_schema\nsys\n",
            false => "",
        };
        let refused = locked(&self.refuse).remove(&asked.user);
        let (code, stderr) = match &refused {
            Some(said) => (1, said.as_str()),
            None => (0, ""),
        };
        locked(&self.asked).push(asked);
        let answer = json!({"ok": true, "exitCode": code, "stdout": stdout, "stderr": stderr, "truncated": false, "timedOut": false});
        let _ = stream.write_all(format!("{answer}\n").as_bytes());
    }

    /// The SQL run as root for this account, newest last.
    fn sql_for(&self, user: &str) -> Vec<String> {
        locked(&self.asked)
            .iter()
            .filter(|one| one.user == user && !one.sql.contains("information_schema.schemata"))
            .map(|one| one.sql.clone())
            .collect()
    }

    /// The password `account` has now: of the SQL that set it last.
    fn password_of(&self, account: &str) -> Option<String> {
        let says = format!("ALTER USER '{account}'@'localhost' ");
        let asked = locked(&self.asked);
        let last = asked
            .iter()
            .rev()
            .find_map(|one| Some(one.sql.split_once(&says)?.1.to_string()))?;
        let (_, rest) = last.split_once("IDENTIFIED BY '")?;
        let (password, rest) = rest.split_once('\'')?;
        rest.starts_with(" ACCOUNT UNLOCK").then(|| password.into())
    }

    /// A MySQL server that knows the accounts RAST made as root, with their
    /// passwords, and says yes to every query.
    fn serve_mysql(&self, mut stream: UnixStream) {
        const CAN: u32 = 0x0108_a209;
        let salt = *b"abcdefghijklmnopqrst";
        let mut hello = vec![10u8];
        hello.extend(b"8.4.13\0");
        hello.extend(7u32.to_le_bytes());
        hello.extend(&salt[..8]);
        hello.push(0);
        hello.extend((CAN as u16).to_le_bytes());
        hello.extend([255, 2, 0]);
        hello.extend(((CAN >> 16) as u16).to_le_bytes());
        hello.push(21);
        hello.extend([0; 10]);
        hello.extend(&salt[8..]);
        hello.push(0);
        hello.extend(b"mysql_native_password\0");
        if send(&mut stream, 0, &hello).is_err() {
            return;
        }
        let Some((number, answer)) = receive(&mut stream) else {
            return;
        };
        let name_end = 32 + answer[32..].iter().position(|b| *b == 0).unwrap();
        let name = String::from_utf8_lossy(&answer[32..name_end]).into_owned();
        let proof_end = name_end + 2 + usize::from(answer[name_end + 1]);
        let proof = &answer[name_end + 2..proof_end];
        let database = answer[proof_end..].split(|b| *b == 0).next().unwrap();
        let database = String::from_utf8_lossy(database).into_owned();
        let right = self
            .password_of(&name)
            .is_some_and(|password| proof == native_proof(&password, &salt));
        if !right {
            let _ = send(&mut stream, number + 1, b"\xff\x15\x04#28000Access denied");
            return;
        }
        locked(&self.signed_in).push((name, database));
        const YES: &[u8] = &[0, 0, 0, 2, 0, 0, 0];
        let _ = send(&mut stream, number + 1, YES);
        while let Some((number, asked)) = receive(&mut stream) {
            if asked.first() == Some(&1) || send(&mut stream, number + 1, YES).is_err() {
                return;
            }
        }
    }
}

fn send(stream: &mut UnixStream, number: u8, packet: &[u8]) -> std::io::Result<()> {
    let length = packet.len().to_le_bytes();
    stream.write_all(&[length[0], length[1], length[2], number])?;
    stream.write_all(packet)
}

fn receive(stream: &mut UnixStream) -> Option<(u8, Vec<u8>)> {
    let mut head = [0u8; 4];
    stream.read_exact(&mut head).ok()?;
    let mut packet = vec![0; u32::from_le_bytes([head[0], head[1], head[2], 0]) as usize];
    stream.read_exact(&mut packet).ok()?;
    Some((head[3], packet))
}

/// What `mysql_native_password` sends instead of the password.
fn native_proof(password: &str, salt: &[u8]) -> Vec<u8> {
    let once = digest(&SHA1, password.as_bytes());
    let twice = digest(&SHA1, once.as_ref());
    let mixed = digest(&SHA1, &[salt, twice.as_ref()].concat());
    let pairs = once.as_ref().iter().zip(mixed.as_ref());
    pairs.map(|(a, b)| a ^ b).collect()
}

/// The Docker worker: it starts no container. Every app it "runs" answers on
/// one port here.
#[derive(Default)]
struct Worker {
    asked: Mutex<Vec<Value>>,
    running: Mutex<HashSet<(String, u64)>>,
    port: u16,
}

impl Worker {
    fn start(run: &Path) -> Arc<Self> {
        std::fs::create_dir_all(run).unwrap();
        let site = TcpListener::bind("127.0.0.1:0").unwrap();
        let worker = Arc::new(Self {
            port: site.local_addr().unwrap().port(),
            ..Default::default()
        });
        std::thread::spawn(move || {
            for mut stream in site.incoming().flatten() {
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                while lines.next().is_some_and(|l| l.is_ok_and(|l| !l.is_empty())) {}
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nhi",
                );
            }
        });
        for (socket, phpmyadmin) in [("webapps.sock", false), ("phpmyadmin.sock", true)] {
            let listener = UnixListener::bind(run.join(socket)).unwrap();
            let worker = worker.clone();
            std::thread::spawn(move || {
                for mut stream in listener.incoming().flatten() {
                    let mut line = String::new();
                    let _ = BufReader::new(&stream).read_line(&mut line);
                    let request: Value = serde_json::from_str(&line).unwrap_or_default();
                    let answer = match phpmyadmin {
                        true => {
                            json!({"ok": true, "state": "running", "version": request["version"], "workspaces": []})
                        }
                        false => worker.answer(&request),
                    };
                    let _ = stream.write_all(format!("{answer}\n").as_bytes());
                    locked(&worker.asked).push(request);
                }
            });
        }
        worker
    }

    fn answer(&self, request: &Value) -> Value {
        let app = request["app"].as_str().unwrap_or_default().to_string();
        let release = request["release"].as_u64();
        let mut running = locked(&self.running);
        match request["do"].as_str().unwrap_or_default() {
            "run" => {
                running.insert((app, release.unwrap()));
                json!({"ok": true, "port": self.port})
            }
            "keep" => {
                running.retain(|(a, r)| *a != app || Some(*r) == release);
                json!({"ok": true})
            }
            "stop" => {
                running.retain(|(a, r)| *a != app || release.is_some_and(|one| one != *r));
                json!({"ok": true})
            }
            "list" => {
                let listed: Vec<Value> = running
                    .iter()
                    .map(|(a, r)| json!({"app": a, "release": r, "running": true, "port": self.port}))
                    .collect();
                json!({"ok": true, "containers": listed})
            }
            _ => json!({"ok": true, "success": true, "error": ""}),
        }
    }

    /// The last `run` it was asked for.
    fn last_run(&self) -> Value {
        let asked = locked(&self.asked);
        asked
            .iter()
            .rev()
            .find(|one| one["do"] == "run")
            .cloned()
            .expect("an app was started")
    }
}

struct Server {
    dir: tempfile::TempDir,
    state: AppState,
    app: axum::Router,
    worker: Arc<Worker>,
}

impl Server {
    async fn start() -> Self {
        Outside::get();
        let dir = tempfile::tempdir().unwrap();
        let worker = Worker::start(&dir.path().join("run"));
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
        let app = api::router(state.clone());
        Self {
            dir,
            state,
            app,
            worker,
        }
    }

    async fn account(&self, name: &str, role: Role) -> (i64, HeaderMap) {
        let (db, cfg) = (&self.state.db, &self.state.config);
        users::create(db, cfg, name, TEST_PASSWORD, role, None, None)
            .await
            .unwrap();
        std::fs::create_dir_all(self.state.storage.home_dir(name)).unwrap();
        let login = json!({"username": name, "password": TEST_PASSWORD});
        let (status, headers, body) = self
            .ask("POST", "/api/auth/login", Some(login), &HeaderMap::new())
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let cookie = headers[header::SET_COOKIE].to_str().unwrap();
        let mut session = HeaderMap::new();
        session.insert(
            header::COOKIE,
            cookie.split(';').next().unwrap().parse().unwrap(),
        );
        session.insert(
            "x-csrf-token",
            body["csrfToken"].as_str().unwrap().parse().unwrap(),
        );
        session.insert(header::ORIGIN, "https://rast.test".parse().unwrap());
        (body["user"]["id"].as_i64().unwrap(), session)
    }

    async fn ask(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        headers: &HeaderMap,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut request = Request::builder().method(method).uri(path);
        *request.headers_mut().unwrap() = headers.clone();
        let body = match body {
            Some(value) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let request = request.body(body).unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.unwrap().to_bytes();
        let text = || Value::String(String::from_utf8_lossy(&bytes).into());
        let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| text());
        (parts.status, parts.headers, value)
    }

    /// Calls the host API as `package`.
    async fn host(
        &self,
        package: &Arc<rast::apphost::App>,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let router = rast::apphost::host_api::routes().with_state(self.state.clone());
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .extension(package.clone());
        let body = match body {
            Some(value) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(value.to_string())
            }
            None => Body::empty(),
        };
        let response = router.oneshot(request.body(body).unwrap()).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn engine_provider(&self, admin: &HeaderMap) -> Arc<rast::apphost::App> {
        let spec: manifest::AppSpec = serde_json::from_value(json!({
            "id": "pro",
            "window": {"entry": "index.js", "sdk": 1},
            "server": {
                "executable": "bin/run",
                "hostApi": 1,
                "apiPrefix": "/api/pro",
                "eventPrefix": "pro.",
                "engine": true,
            },
        }))
        .unwrap();
        let app = rast::apphost::App::for_tests_in_package(
            "pro",
            "rast-pro",
            spec,
            self.state.config.data_dir.join("apps/pro"),
        );
        self.state.apps.insert_for_tests(app.clone());
        let (status, _, body) = self
            .ask(
                "PUT",
                "/api/hardware/grants/pro/engine",
                Some(json!({"allowed": true})),
                admin,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        app
    }

    async fn install_phpmyadmin(&self, version: &str) {
        let target = self.state.packages.host.target.clone();
        let raw = json!({
            "schemaVersion": 1, "kind": "rast-package", "id": "phpmyadmin", "type": "app",
            "name": "phpMyAdmin", "description": "MySQL in the browser",
            "publisher": {"id": "example", "name": "Example Publisher"},
            "version": version, "revision": 1,
            "app": {"id": "phpmyadmin", "window": {"entry": "ui/app.js", "sdk": 1}},
            "artifacts": [{
                "target": target,
                "url": format!("https://github.com/example/pma/releases/download/v{version}/pma.tar.gz"),
                "sha256": "a".repeat(64), "size": 1234, "format": "tar.gz", "stripComponents": 1,
                "provenance": {"kind": "built", "source": "https://example.com/pma.tar.gz"},
            }],
        });
        let m = manifest::parse(&serde_json::to_vec(&raw).unwrap()).expect("manifest");
        let root = self
            .state
            .packages
            .layout
            .version_dir("phpmyadmin", version);
        std::fs::create_dir_all(&root).unwrap();
        store::record_install(
            &self.state.db,
            store::NewVersion {
                manifest: &m,
                source: "official",
                source_repo: None,
                target: &target,
                artifact_url: &m.artifacts[0].url,
                artifact_sha256: &m.artifacts[0].sha256,
                release_tag: None,
                install_path: &root.display().to_string(),
                size_bytes: 10,
                check_output: "",
                installed_by: "admin",
                installed_at: None,
            },
        )
        .await
        .unwrap();
        store::set_default(&self.state.db, "phpmyadmin", Some(version))
            .await
            .unwrap();
        self.state.apps.sync(&self.state).await;
    }
}

#[tokio::test]
async fn a_web_app_uses_a_database_on_the_servers_mysql() {
    let server = Server::start().await;
    let outside = Outside::get();
    let (boss_id, boss) = server.account("shopkeeper", Role::Admin).await;
    let pro = server.engine_provider(&boss).await;
    let folder = server.state.storage.home_dir("shopkeeper").join("shop");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("server.js"), "// answers").unwrap();

    let (status, body) = server
        .host(
            &pro,
            "POST",
            "/v1/engine/apps",
            Some(json!({"name": "Shop", "ownerId": boss_id, "folder": "/shop"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let path = format!("/v1/engine/apps/{id}");

    // Both servers, and what the server's has: none of MySQL's own.
    let servers = format!("/v1/engine/mysql?ownerId={boss_id}");
    let (status, body) = server.host(&pro, "GET", &servers, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["installed"], false, "{body}");
    assert_eq!(body["server"]["running"], true, "{body}");
    assert_eq!(body["server"]["databases"], json!(["orders"]), "{body}");

    let make_release = || async {
        let (status, body) = server
            .host(&pro, "POST", &format!("{path}/releases"), None)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let n = body["release"]["number"].as_u64().unwrap();
        let (status, body) = server
            .host(
                &pro,
                "POST",
                &format!("{path}/releases/{n}/files"),
                Some(json!({"from": "folder"})),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], true, "{body}");
        n
    };
    let run_release = |n: u64, database: Value, env: Value| {
        let (server, pro, path) = (&server, &pro, &path);
        async move {
            server
                .host(
                    pro,
                    "POST",
                    &format!("{path}/releases/{n}/run"),
                    Some(json!({"command": "node server.js", "env": env, "database": database})),
                )
                .await
        }
    };

    let first = make_release().await;
    for bad in ["mysql", "a b", "x`; DROP DATABASE y"] {
        let (status, body) =
            run_release(first, json!({"server": "server", "name": bad}), json!({})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }

    // The root helper makes the app's user, which may use this one only; the
    // password is in no command line.
    let (status, body) = run_release(
        first,
        json!({"server": "server", "name": "orders"}),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let (status, body) = server
        .host(
            &pro,
            "POST",
            &format!("{path}/live"),
            Some(json!({"release": first})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, app) = server.host(&pro, "GET", &path, None).await;
    let account = app["now"]["database"]["user"].as_str().unwrap().to_string();
    assert!(account.starts_with("web_shop_"), "{app}");
    let password = outside.password_of(&account).expect("a password");
    let sql = outside.sql_for("shopkeeper").join("\n");
    assert!(sql.contains(&format!(
        "GRANT ALL PRIVILEGES ON `orders`.* TO '{account}'@'localhost'"
    )));
    assert!(!sql.contains("*.*"), "{sql}");
    assert!(locked(&outside.asked)
        .iter()
        .all(|one| !one.command.contains(&password) && !one.command.contains("orders")));
    assert!(locked(&outside.signed_in).contains(&(account.clone(), "orders".into())));

    let run = server.worker.last_run();
    assert_eq!(run["database"], "server", "{run}");
    assert_eq!(run["env"]["DB_DATABASE"], "orders", "{run}");
    assert_eq!(run["env"]["DB_USERNAME"], account.as_str());
    assert_eq!(run["env"]["DB_PASSWORD"], password.as_str());
    let socket =
        studio::mysql::socket_dir(server.state.data_dir(), &id, Place::Server).join("mysqld.sock");
    assert!(answers(&socket));

    // What RAST adds is shown beside the app's own .env files.
    let (status, body) = server.host(&pro, "GET", &format!("{path}/env"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["given"]["DB_DATABASE"], "orders", "{body}");

    // The next deployment gets another database, and the app's own value of a
    // name RAST would set. The one before keeps its own.
    let second_release = make_release().await;
    let (status, body) = run_release(
        second_release,
        json!({"server": "server"}),
        json!({"DB_HOST": "127.0.0.1"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let (status, body) = server
        .host(
            &pro,
            "POST",
            &format!("{path}/live"),
            Some(json!({"release": second_release})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, app) = server.host(&pro, "GET", &path, None).await;
    assert_eq!(app["now"]["database"]["name"], "web_shop", "{app}");
    let run = server.worker.last_run();
    assert_eq!(run["env"]["DB_DATABASE"], "web_shop", "{run}");
    assert_eq!(run["env"]["DB_HOST"], "127.0.0.1", "{run}");
    assert_ne!(run["env"]["DB_USERNAME"], account.as_str());
    let second = run["env"]["DB_USERNAME"].as_str().unwrap().to_string();

    // Once no deployment that runs has it, the first user goes: locked
    // first. Its database is not touched.
    studio::mysql::settle(&server.state, &id).await;
    let last = outside.sql_for("shopkeeper").pop().unwrap();
    assert!(last.starts_with(&format!(
        "ALTER USER IF EXISTS '{account}'@'localhost' ACCOUNT LOCK"
    )));
    assert!(!last.contains(&second) && !last.contains("DROP DATABASE"));
    assert!(answers(&socket), "the second one's way");

    // Back to the first deployment: its database and user again.
    let (status, body) = server
        .host(&pro, "POST", &format!("{path}/stop"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = run_release(
        first,
        json!({"server": "server", "name": "orders"}),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let before_live = outside.sql_for("shopkeeper").len();
    let (status, body) = server
        .host(
            &pro,
            "POST",
            &format!("{path}/live"),
            Some(json!({"release": first})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let settled = outside
        .sql_for("shopkeeper")
        .split_off(before_live)
        .join("\n");
    assert!(
        settled.contains(&format!(
            "ALTER USER IF EXISTS '{second}'@'localhost' ACCOUNT LOCK"
        )),
        "{settled}"
    );
    assert!(!settled.contains("DROP DATABASE"), "{settled}");
    let run = server.worker.last_run();
    assert_eq!(run["release"], 1, "{run}");
    assert_eq!(run["env"]["DB_DATABASE"], "orders", "{run}");
    assert_eq!(run["env"]["DB_USERNAME"], account.as_str(), "{run}");
    let again = outside.password_of(&account).expect("its user is back");
    assert_eq!(run["env"]["DB_PASSWORD"], again.as_str());
    assert_ne!(again, password, "a new password each time it is given");

    // What MySQL says about a refusal reaches the caller, the password in
    // the statement does not.
    locked(&outside.refuse).insert(
        "shopkeeper".into(),
        format!("ERROR 1819 (HY000): not '{again}'\n"),
    );
    let third = make_release().await;
    let (status, body) = run_release(
        third,
        json!({"server": "server", "name": "orders"}),
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    let error = body["error"].as_str().unwrap();
    assert!(
        error.contains("ERROR 1819") && !error.contains(&again),
        "{error}"
    );
    let (_, app) = server.host(&pro, "GET", &path, None).await;
    assert_eq!(app["app"]["liveRelease"], first, "{app}");

    // Deleted: the live user goes, the databases stay, nothing answers any more.
    let before = outside.sql_for("shopkeeper").len();
    let (status, body) = server.host(&pro, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let left = outside.sql_for("shopkeeper").split_off(before).join("\n");
    let lock = format!("ALTER USER IF EXISTS '{account}'@'localhost' ACCOUNT LOCK");
    assert!(left.contains(&lock), "{left}");
    assert!(!left.contains("DROP DATABASE"), "{left}");
    assert!(!socket.exists());
}

/// What the stand-in for phpMyAdmin was sent.
async fn seen(request: axum::extract::Request) -> String {
    let all = request.headers().get_all("x-rast-server-mysql");
    let sent: Vec<&str> = all.iter().filter_map(|value| value.to_str().ok()).collect();
    json!({"uri": request.uri().to_string(), "wayIn": sent}).to_string()
}

#[tokio::test]
async fn phpmyadmin_opens_the_servers_mysql_for_administrators() {
    let server = Server::start().await;
    let outside = Outside::get();
    let (boss_id, boss) = server.account("dbadmin", Role::Admin).await;
    let (other_id, other) = server.account("dbother", Role::Admin).await;
    let (_, alice) = server.account("dbalice", Role::User).await;
    let ask_for = json!({"server": "server"});
    let start = |who: HeaderMap| {
        let (server, ask_for) = (&server, ask_for.clone());
        async move {
            let (status, _, body) = server
                .ask("POST", "/api/phpmyadmin/start", Some(ask_for), &who)
                .await;
            (status, body)
        }
    };
    let offered = || async {
        let (status, _, body) = server
            .ask("GET", "/api/phpmyadmin/status", None, &boss)
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["servers"].clone()
    };

    // A package from before knows the account's own only.
    server.install_phpmyadmin("5.2.3").await;
    assert_eq!(offered().await, json!([]));
    let (status, body) = start(boss.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("update it in App Center"));
    assert!(outside.sql_for("dbadmin").is_empty());

    server.install_phpmyadmin("5.2.3.1").await;
    let servers = offered().await;
    assert_eq!(servers[0]["id"], "server", "{servers}");
    for id in [boss_id, other_id] {
        let socket = PHPMYADMIN.workspace_socket(&server.state.config.worker_socket, id);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let listener = tokio::net::UnixListener::bind(&socket).unwrap();
        let pages = axum::Router::new().fallback(seen);
        tokio::spawn(async move { axum::serve(listener, pages).await });
    }
    let page = |who: &HeaderMap| {
        let mut headers = who.clone();
        headers.insert("x-rast-server-mysql", "root:mine".parse().unwrap());
        let server = &server;
        async move {
            let path = "/phpmyadmin/index.php?server=2";
            server.ask("GET", path, None, &headers).await
        }
    };

    // Not open yet: a browser's own header is dropped, and nothing is added.
    let (status, _, body) = page(&boss).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["wayIn"], json!([]), "{body}");

    let (status, body) = start(boss.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["url"], "/phpmyadmin/index.php?server=2", "{body}");
    let account = format!("rast_admin_{boss_id}");
    let password = outside.password_of(&account).expect("a password");
    let sql = outside.sql_for("dbadmin").join("\n");
    let grant = format!("GRANT ALL PRIVILEGES ON *.* TO '{account}'@'localhost' WITH GRANT OPTION");
    assert!(sql.contains(&grant), "{sql}");
    // Neither the socket nor the password is in the home folder.
    let socket = server
        .dir
        .path()
        .join(format!("data/phpmyadmin/{boss_id}/mysqld.sock"));
    assert!(answers(&socket));
    let home = server.state.storage.home_dir("dbadmin");
    assert!(holds(&home, &password).is_empty());
    // The Docker worker, another user in RAST's group, finds the folder;
    // only RAST's own user opens it.
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let dir = socket.parent().unwrap();
    assert_eq!(mode(dir.parent().unwrap()) & 0o050, 0o050);
    assert_eq!(mode(dir), 0o700);

    let way_in = format!("{account}:{password}");
    let (_, _, body) = page(&boss).await;
    assert_eq!(body["wayIn"], json!([way_in]), "{body}");
    assert_eq!(body["uri"], "/phpmyadmin/index.php?server=2", "{body}");
    // Another administrator's does not have it, and others may not ask.
    let (_, _, body) = page(&other).await;
    assert_eq!(body["wayIn"], json!([]), "{body}");
    let (status, body) = start(alice).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // RAST restarts while phpMyAdmin goes on: the same way in.
    let me = |role| AuthUser {
        id: boss_id,
        username: "dbadmin".into(),
        display_name: "dbadmin".into(),
        role,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
        visit: None,
    };
    let after_restart = Doors::default();
    after_restart.restore(&server.state).await;
    let header = after_restart.header(&me(Role::Admin)).expect("still open");
    assert_eq!(header.to_str().unwrap(), way_in);
    // An administrator who is none any more has lost it at once.
    assert!(after_restart.header(&me(Role::User)).is_none());
    drop(after_restart);

    // phpMyAdmin stopped: no header, no socket, and the account is locked,
    // not dropped (what it made may run in its name).
    let running: Vec<Listed> =
        serde_json::from_value(json!([{"owner": boss_id, "running": true}])).unwrap();
    server
        .state
        .doors
        .close_unused(&server.state, &running)
        .await;
    let (_, _, body) = page(&boss).await;
    assert_eq!(body["wayIn"], json!([way_in]), "it runs: {body}");
    let kept = || async {
        let kept: Vec<String> =
            sqlx::query_scalar("SELECT value FROM settings WHERE key LIKE 'phpmyadmin.server.%'")
                .fetch_all(&server.state.db)
                .await
                .unwrap();
        kept
    };
    // MySQL is off at that moment: the password is forgotten all the same,
    // and the account is locked later.
    locked(&outside.refuse).insert("dbadmin".into(), "Can't connect to MySQL server".into());
    server.state.doors.close(&server.state, boss_id).await;
    let (_, _, body) = page(&boss).await;
    assert_eq!(body["wayIn"], json!([]), "{body}");
    assert!(!socket.exists());
    assert_eq!(kept().await, [""]);
    let asked = outside.sql_for("dbadmin").len();
    server.state.doors.close_unused(&server.state, &[]).await;
    assert_eq!(outside.sql_for("dbadmin").len(), asked, "not over and over");
    Doors::default().restore(&server.state).await;
    assert_eq!(outside.sql_for("dbadmin").len(), asked + 1);
    let last = outside.sql_for("dbadmin").pop().unwrap();
    assert_eq!(
        last,
        format!("ALTER USER IF EXISTS '{account}'@'localhost' ACCOUNT LOCK;")
    );
    assert!(kept().await.is_empty());

    // Opened again: another password.
    let (status, body) = start(boss).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_ne!(outside.password_of(&account).unwrap(), password);
}

/// Whether something answers on the socket at `path`.
fn answers(path: &Path) -> bool {
    Address::of(path).is_ok_and(|at| UnixStream::connect(at.path()).is_ok())
}

/// The files below `dir` that hold `text`.
fn holds(dir: &Path, text: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(holds(&path, text));
        } else if std::fs::read(&path).is_ok_and(|bytes| {
            bytes
                .windows(text.len())
                .any(|part| part == text.as_bytes())
        }) {
            found.push(path);
        }
    }
    found
}
