//! App Center API: signed catalog checks (rollback/tamper refusal),
//! compatibility, permissions, default selection, consumer protection and
//! the audit trail. Uses a local `file://` catalog signed with a test key, so
//! no network access is needed. Real downloads are covered by
//! `packages::install` unit tests and the isolated verification run.
//!
//! Linux only: the fixture catalog publishes Linux builds and package checks
//! need the Linux sandbox; on macOS the App Center installs nothing.
#![cfg(target_os = "linux")]

use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use axum::{
    body::Body,
    http::{header, HeaderMap, Request, StatusCode},
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use http_body_util::BodyExt;
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{json, Value};
use tower::ServiceExt;

use rast::{
    api,
    auth::Role,
    config::{Config, FileConfig},
    packages::{
        host_service::{Found, HostOffer, HostService},
        install::Layout,
        manifest, shell, store,
        system::SystemInstall,
    },
    state::AppState,
    users,
};

struct Signer {
    pair: Ed25519KeyPair,
}

impl Signer {
    fn new() -> Self {
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        Self {
            pair: Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap(),
        }
    }
    fn config_key(&self) -> String {
        format!("e2e-test:{}", B64.encode(self.pair.public_key().as_ref()))
    }
    fn sign(&self, bytes: &[u8]) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "keyId": "e2e-test",
            "algorithm": "ed25519",
            "signature": B64.encode(self.pair.sign(bytes).as_ref()),
        }))
        .unwrap()
    }
}

/// Fictional password of the throwaway accounts these tests create.
const TEST_PASSWORD: &str = "Secret-pass-123";

fn version(v: &str, min_rast: Option<&str>) -> Value {
    let artifact = |target: &str| {
        json!({
            "target": target,
            "url": format!("https://github.com/example/lua/releases/download/v{v}/lua-{v}-{target}.tar.gz"),
            "sha256": "a".repeat(64),
            "size": 1234,
            "format": "tar.gz",
            "stripComponents": 1,
            "provenance": {"kind": "built", "source": format!("https://www.lua.org/ftp/lua-{v}.tar.gz")}
        })
    };
    let mut m = json!({
        "schemaVersion": 1,
        "kind": "rast-package",
        "id": "lua",
        "type": "runtime",
        "name": "Lua",
        "description": "Lua scripting language",
        "publisher": {"id": "example", "name": "Example Publisher"},
        "version": v,
        "revision": 1,
        "runtime": {
            "executables": [{"name": "lua", "path": "bin/lua"}],
            "checks": [{"executable": "lua", "args": ["-v"], "expect": format!("Lua {v}")}]
        },
        "artifacts": [artifact("linux-x86_64"), artifact("linux-aarch64")]
    });
    if let Some(min) = min_rast {
        m["minRastVersion"] = min.into();
    }
    m
}

fn catalog(sequence: u64) -> Vec<u8> {
    catalog_expiring(sequence, "2099-01-01T00:00:00Z")
}

fn catalog_expiring(sequence: u64, expires_at: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "schemaVersion": 1,
        "kind": "rast-catalog",
        "name": "E2E catalog",
        "publisher": {"id": "example", "name": "Example Publisher"},
        "sequence": sequence,
        "generatedAt": "2026-11-11T00:00:00Z",
        "expiresAt": expires_at,
        "allowedHosts": ["github.com"],
        "packages": [{
            "id": "lua", "type": "runtime", "name": "Lua",
            "description": "Lua scripting language",
            "channels": [{"id": "5.4", "label": "Lua 5.4", "status": "stable"}],
            "versions": [version("5.5.0", Some("99.0.0")), version("5.4.8", None), version("5.4.7", None)],
            "detected": [{"version": "5.4.9", "channel": "5.4", "state": "verifying",
                          "detectedAt": "2026-11-11T00:00:00Z"}]
        }]
    }))
    .unwrap()
}

/// Stands in for the root terminal helper in this whole test program, so no
/// test asks the real one of the computer it runs on: it remembers what RAST
/// gave it to run, runs nothing, and answers that the work is done.
struct Helper {
    asked: Mutex<Vec<String>>,
    /// The `result` file of an install or update of the server's own service.
    result: Mutex<String>,
}

fn helper() -> &'static Helper {
    static HELPER: OnceLock<&'static Helper> = OnceLock::new();
    HELPER.get_or_init(|| {
        let helper: &'static Helper = Box::leak(Box::new(Helper {
            asked: Mutex::new(Vec::new()),
            result: Mutex::new(String::new()),
        }));
        let socket = std::env::temp_dir().join(format!("rast-helper-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        std::env::set_var("RAST_TERMINAL_SOCKET", &socket);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut line = String::new();
                let _ = BufReader::new(stream.try_clone().unwrap()).read_line(&mut line);
                let request: Value = serde_json::from_str(&line).unwrap_or_default();
                let command = request["command"].as_str().unwrap_or_default().to_string();
                let stdout = if command.starts_with("systemctl show -p ActiveState") {
                    "inactive\n".to_string()
                } else if command.starts_with("cat /run/rast-mysql-setup/result") {
                    helper.result.lock().unwrap().clone()
                } else {
                    String::new()
                };
                helper.asked.lock().unwrap().push(command);
                let answer = json!({"ok": true, "exitCode": 0, "stdout": stdout, "stderr": "", "truncated": false, "timedOut": false});
                let _ = stream.write_all(format!("{answer}\n").as_bytes());
            }
        });
        helper
    })
}

struct Server {
    dir: tempfile::TempDir,
    state: AppState,
    app: axum::Router,
    signer: Signer,
}

impl Server {
    async fn start() -> Self {
        helper();
        let dir = tempfile::tempdir().unwrap();
        let signer = Signer::new();
        let catalog_path = dir.path().join("mirror/catalog.json");
        std::fs::create_dir_all(catalog_path.parent().unwrap()).unwrap();
        let cfg = Config::from_parts(
            None,
            FileConfig {
                data_dir: Some(dir.path().join("data")),
                storage_dir: Some(dir.path().join("storage")),
                public_url: Some("https://rast.test".into()),
                secure_cookies: Some(false),
                setup_token_required: Some(true),
                packages_catalog_url: Some(format!("file://{}", catalog_path.display())),
                packages_catalog_keys: Some(vec![signer.config_key()]),
                packages_check_interval_minutes: Some(0),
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
            signer,
        }
    }

    fn publish(&self, bytes: &[u8], signature: &[u8]) {
        let path = self.dir.path().join("mirror/catalog.json");
        std::fs::write(&path, bytes).unwrap();
        std::fs::write(path.with_extension("json.sig"), signature).unwrap();
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        headers: HeaderMap,
    ) -> (StatusCode, Value) {
        let mut builder = Request::builder().method(method).uri(path);
        for (k, v) in headers.iter() {
            builder = builder.header(k, v);
        }
        let body = match body {
            Some(v) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(&v).unwrap())
            }
            None => Body::empty(),
        };
        let response = self
            .app
            .clone()
            .oneshot(builder.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, value)
    }

    async fn login(&self, username: &str, role: Role) -> HeaderMap {
        users::create(
            &self.state.db,
            &self.state.config,
            username,
            TEST_PASSWORD,
            role,
            None,
            None,
        )
        .await
        .unwrap();
        let req = Request::builder()
            .method("POST")
            .uri("/api/auth/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                serde_json::to_vec(&json!({"username": username, "password": TEST_PASSWORD}))
                    .unwrap(),
            ))
            .unwrap();
        let response = self.app.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let cookie = response.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, cookie.parse().unwrap());
        headers.insert(
            "x-csrf-token",
            body["csrfToken"].as_str().unwrap().parse().unwrap(),
        );
        headers
    }

    /// Simulate a finished install: files on disk + the database record.
    async fn record_installed(&self, v: &str) -> PathBuf {
        let m = manifest::parse(&serde_json::to_vec(&version(v, None)).unwrap()).unwrap();
        let root = self.state.packages.layout.version_dir("lua", v);
        std::fs::create_dir_all(root.join("bin")).unwrap();
        write_script(&root.join("bin/lua"), &format!("Lua {v}"));
        let target = self.state.packages.host.target.clone();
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
                check_output: &format!("lua -v: Lua {v}"),
                installed_by: "admin",
                installed_at: None,
            },
        )
        .await
        .unwrap();
        root
    }

    async fn audit(&self, action: &str) -> Vec<(String, String)> {
        sqlx::query_as::<_, (String, String)>(
            "SELECT result, object_path FROM audit_logs WHERE action = ? ORDER BY id",
        )
        .bind(action)
        .fetch_all(&self.state.db)
        .await
        .unwrap()
    }
}

fn write_script(path: &Path, prints: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, format!("#!/bin/sh\necho \"{prints}\"\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn lua(overview: &Value) -> &Value {
    overview["packages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "lua")
        .expect("lua package")
}

#[tokio::test]
async fn signed_catalog_is_verified_and_rollback_or_tampering_is_refused() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let viewer = server.login("viewer", Role::User).await;

    // Nothing loaded yet: stale, no packages.
    let (status, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["catalog"]["stale"], true);
    assert!(body["packages"].as_array().unwrap().is_empty());

    // Non-administrators are denied by default; mutations are admin-only.
    let (status, _) = server
        .request("GET", "/api/packages", None, viewer.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = server
        .request("POST", "/api/packages/check", None, viewer.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let bytes = catalog(5);
    server.publish(&bytes, &server.signer.sign(&bytes));
    let (status, body) = server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["catalog"]["sequence"], 5);
    assert_eq!(body["catalog"]["keyId"], "e2e-test");
    assert_eq!(body["catalog"]["officialKey"], false);
    assert_eq!(body["catalog"]["stale"], false);

    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    let pkg = lua(&body);
    assert_eq!(pkg["official"], true);
    assert_eq!(pkg["verification"]["kind"], "signed-catalog");
    assert_eq!(pkg["latest"]["version"], "5.4.8");
    let newest = &pkg["versions"][0];
    assert_eq!(newest["version"], "5.5.0");
    assert_eq!(newest["compatible"], false);
    assert!(
        newest["reason"].as_str().unwrap().contains("99.0.0"),
        "{newest}"
    );
    assert_eq!(
        pkg["versions"][1]["artifact"]["target"],
        body["host"]["target"]
    );

    // Incompatible or unknown versions are refused before any download.
    let (status, body) = server
        .request(
            "POST",
            "/api/packages/lua/install",
            Some(json!({"version": "5.5.0"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("99.0.0"),
        "{body}"
    );
    let (status, _) = server
        .request(
            "POST",
            "/api/packages/lua/install",
            Some(json!({"version": "1.0.0"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // An older sequence (rollback) is refused; the verified catalog stays.
    let old = catalog(4);
    server.publish(&old, &server.signer.sign(&old));
    let (_, body) = server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    assert_eq!(body["catalog"]["sequence"], 5);
    assert!(
        body["catalog"]["lastError"]
            .as_str()
            .unwrap()
            .contains("rollback"),
        "{body}"
    );
    assert_eq!(body["catalog"]["stale"], true);

    // A tampered document does not verify.
    let newer = catalog(6);
    let mut tampered = newer.clone();
    let at = tampered.iter().position(|b| *b == b'E').unwrap();
    tampered[at] = b'X';
    server.publish(&tampered, &server.signer.sign(&newer));
    let (_, body) = server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    assert_eq!(body["catalog"]["sequence"], 5);
    assert!(
        body["catalog"]["lastError"]
            .as_str()
            .unwrap()
            .contains("does not verify"),
        "{body}"
    );

    // A good newer catalog clears the error.
    server.publish(&newer, &server.signer.sign(&newer));
    let (_, body) = server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    assert_eq!(body["catalog"]["sequence"], 6);
    assert!(body["catalog"]["lastError"].is_null());

    let checks = server.audit("package.catalog_check").await;
    assert_eq!(
        checks.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(),
        ["success", "failure", "failure", "success"]
    );

    // GitHub links are validated before any request.
    let (status, body) = server
        .request(
            "POST",
            "/api/packages/github/inspect",
            Some(json!({"url": "https://gitlab.com/a/b"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn an_expired_catalog_blocks_installs_and_is_refused_on_check() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    // Accepted while valid ...
    let soon = (chrono::Utc::now() + chrono::Duration::seconds(2))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let bytes = catalog_expiring(1, &soon);
    server.publish(&bytes, &server.signer.sign(&bytes));
    let (_, body) = server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    assert_eq!(body["catalog"]["sequence"], 1, "{body}");
    assert!(body["catalog"]["lastError"].is_null(), "{body}");
    tokio::time::sleep(std::time::Duration::from_millis(3200)).await;

    // ... but once expired it cannot drive installs ...
    let (status, body) = server
        .request(
            "POST",
            "/api/packages/lua/install",
            Some(json!({"version": "5.4.8"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("expired"),
        "{body}"
    );
    // ... and a source still serving it is reported, not trusted again.
    let (_, body) = server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    assert!(
        body["catalog"]["lastError"]
            .as_str()
            .unwrap_or_default()
            .contains("expired"),
        "{body}"
    );
    assert_eq!(body["catalog"]["expired"], true, "{body}");
    assert_eq!(body["catalog"]["stale"], true, "{body}");

    // A fresh catalog recovers.
    let fresh = catalog(2);
    server.publish(&fresh, &server.signer.sign(&fresh));
    let (_, body) = server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    assert_eq!(body["catalog"]["sequence"], 2);
    assert!(body["catalog"]["lastError"].is_null(), "{body}");
}

/// Store a GitHub preview as `inspect` leaves it (no network needed).
async fn stored_preview(server: &Server, repo: &str, manifest: &Value) -> String {
    let id = format!("preview-{}", manifest["id"].as_str().unwrap());
    let now = chrono::Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT INTO package_inspections (id, input_url, repo, release_tag, release_id, manifest_json,
                                          manifest_sha256, created_by, created_at, expires_at)
         VALUES (?, ?, ?, 'v1', 1, ?, '00', NULL, ?, ?)",
    )
    .bind(&id)
    .bind(format!("https://github.com/{repo}"))
    .bind(repo)
    .bind(manifest.to_string())
    .bind(now)
    .bind(now + 600_000)
    .execute(&server.state.db)
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn imported_packages_are_rechecked_when_installed() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let mut squatter = version("5.4.8", None);
    squatter["publisher"] = json!({"id": "someone", "name": "Someone"});
    let preview = stored_preview(&server, "someone/lua", &squatter).await;
    let install = |id: String| {
        let admin = admin.clone();
        let server = &server;
        async move {
            server
                .request(
                    "POST",
                    "/api/packages/github/install",
                    Some(json!({"inspectionId": id, "approveSource": true})),
                    admin,
                )
                .await
        }
    };
    let message = |body: &Value| {
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    };

    // Without a verified catalog RAST cannot rule out an official id.
    let (status, body) = install(preview.clone()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(message(&body).contains("catalog first"), "{body}");

    // With it, the official id is refused at install time ...
    let bytes = catalog(1);
    server.publish(&bytes, &server.signer.sign(&bytes));
    server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    let (status, body) = install(preview).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(message(&body).contains("official catalog"), "{body}");

    // ... and so is another id that would provide an official command.
    let mut lookalike = squatter.clone();
    lookalike["id"] = "my-lua".into();
    let preview = stored_preview(&server, "someone/my-lua", &lookalike).await;
    let (status, body) = install(preview).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        message(&body).contains("command of an official package"),
        "{body}"
    );

    // Refused installs approve nothing.
    let approved: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM package_sources")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(approved, 0);
}

#[tokio::test]
async fn versions_side_by_side_default_switch_and_protected_removal() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let bytes = catalog(1);
    server.publish(&bytes, &server.signer.sign(&bytes));
    server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;

    // Consumers need an installed package.
    let (status, _) = server
        .request(
            "POST",
            "/api/packages/consumers",
            Some(json!({"name": "site", "packageId": "lua"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // 5.4.7 installed: an update to 5.4.8 is ready to install.
    let old_root = server.record_installed("5.4.7").await;
    let (status, body) = server
        .request(
            "PUT",
            "/api/packages/lua/default",
            Some(json!({"version": "5.4.7"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let layout = &server.state.packages.layout;
    assert_eq!(
        std::fs::read_link(layout.current_link("lua")).unwrap(),
        PathBuf::from("5.4.7")
    );
    let shim = layout.bin_dir().join("lua");
    assert_eq!(
        std::process::Command::new(&shim).output().unwrap().stdout,
        b"Lua 5.4.7\n"
    );
    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    let pkg = lua(&body);
    assert_eq!(pkg["updateState"], "ready");
    assert_eq!(pkg["updates"][0]["from"], "5.4.7");
    assert_eq!(pkg["updates"][0]["to"], "5.4.8");
    assert_eq!(pkg["updates"][0]["replacesDefault"], true);
    assert_eq!(body["counts"]["updatesReady"], 1);
    assert_eq!(
        pkg["installed"][0]["executables"][0]["path"],
        format!("{}/bin/lua", old_root.display())
    );

    // A pinned consumer and one that follows the default.
    let (status, body) = server
        .request(
            "POST",
            "/api/packages/consumers",
            Some(json!({"name": "legacy-site", "packageId": "lua", "version": "5.4.7"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let pinned_id = body["id"].as_i64().unwrap();
    let (status, _) = server
        .request(
            "POST",
            "/api/packages/consumers",
            Some(json!({"name": "scripts", "packageId": "lua"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Update installed alongside → only "new upstream version detected" left.
    server.record_installed("5.4.8").await;
    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    let pkg = lua(&body);
    assert_eq!(pkg["installed"].as_array().unwrap().len(), 2);
    assert_eq!(pkg["updateState"], "detected");
    assert_eq!(pkg["detected"][0]["version"], "5.4.9");
    assert_eq!(pkg["defaultVersion"], "5.4.7");

    // Switch the default; the pinned consumer keeps 5.4.7.
    let (status, _) = server
        .request(
            "PUT",
            "/api/packages/lua/default",
            Some(json!({"version": "5.4.8"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        std::process::Command::new(&shim).output().unwrap().stdout,
        b"Lua 5.4.8\n"
    );
    let (_, body) = server
        .request("GET", "/api/packages/lua", None, admin.clone())
        .await;
    let consumers = body["package"]["consumers"].as_array().unwrap();
    let legacy = consumers
        .iter()
        .find(|c| c["name"] == "legacy-site")
        .unwrap();
    assert_eq!(legacy["effectiveVersion"], "5.4.7");
    let scripts = consumers.iter().find(|c| c["name"] == "scripts").unwrap();
    assert_eq!(scripts["effectiveVersion"], "5.4.8");

    // Removal: confirmation required, pinned and default versions protected.
    let (status, _) = server
        .request(
            "DELETE",
            "/api/packages/lua/versions/5.4.7",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = server
        .request(
            "DELETE",
            "/api/packages/lua/versions/5.4.7?confirm=5.4.7",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("legacy-site"),
        "{body}"
    );
    let (status, _) = server
        .request(
            "DELETE",
            "/api/packages/lua/versions/5.4.8?confirm=5.4.8",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Roll back to the previous version, then unpin and remove 5.4.8.
    let (status, _) = server
        .request(
            "PUT",
            "/api/packages/lua/default",
            Some(json!({"version": "5.4.7"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        std::process::Command::new(&shim).output().unwrap().stdout,
        b"Lua 5.4.7\n"
    );
    let (status, _) = server
        .request(
            "DELETE",
            &format!("/api/packages/consumers/{pinned_id}"),
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = server
        .request(
            "DELETE",
            "/api/packages/lua/versions/5.4.8?confirm=5.4.8",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!layout.version_dir("lua", "5.4.8").exists());
    assert!(old_root.join("bin/lua").exists());

    let activations = server.audit("package.activate").await;
    assert_eq!(activations.len(), 3);
    assert!(activations.iter().all(|a| a.0 == "success"));
    let removals = server.audit("package.remove").await;
    assert_eq!(
        removals.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(),
        ["failure", "failure", "success"]
    );
    assert_eq!(removals[2].1, "lua 5.4.8");
}

#[tokio::test]
async fn a_system_runtime_is_listed_updated_alongside_and_restored() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let bytes = catalog(1);
    server.publish(&bytes, &server.signer.sign(&bytes));
    server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;

    // The server already has Lua 5.4.7 from apt.
    let sys_bin = server.dir.path().join("sys/usr/bin");
    std::fs::create_dir_all(&sys_bin).unwrap();
    write_script(&sys_bin.join("lua5.4"), "Lua 5.4.7");
    let system = SystemInstall {
        command: "lua".into(),
        path: sys_bin.join("lua").display().to_string(),
        real_path: sys_bin.join("lua5.4").display().to_string(),
        version: Some("5.4.7".into()),
        version_command: "lua -v".into(),
        output: "Lua 5.4.7".into(),
        source: "apt".into(),
        source_package: Some("lua5.4".into()),
        on_path: true,
        displaced: false,
        detected_at: 0,
    };
    let profile = server.dir.path().join("profile.d/rast-packages.sh");
    std::fs::create_dir_all(profile.parent().unwrap()).unwrap();
    let packages = &server.state.packages;
    packages.set_system_for_tests(
        [("lua".to_string(), system.clone())].into_iter().collect(),
        profile.clone(),
    );

    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    let pkg = lua(&body);
    assert_eq!(pkg["system"]["version"], "5.4.7");
    assert_eq!(pkg["system"]["sourcePackage"], "lua5.4");
    assert_eq!(
        body["counts"]["installed"], 1,
        "a system runtime counts as installed"
    );
    assert_eq!(pkg["updateState"], "ready");
    assert_eq!(pkg["updates"][0]["from"], "5.4.7");
    assert_eq!(pkg["updates"][0]["to"], "5.4.8");
    assert_eq!(pkg["updates"][0]["fromSystem"], true);
    assert_eq!(pkg["updates"][0]["replacesDefault"], true);
    assert_eq!(pkg["terminal"]["source"], "system");
    assert_eq!(pkg["terminal"]["version"], "5.4.7");
    assert_eq!(body["shell"]["active"], false);

    // The update is installed next to it and made the default.
    server.record_installed("5.4.8").await;
    let (status, body) = server
        .request(
            "PUT",
            "/api/packages/lua/default",
            Some(json!({"version": "5.4.8"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    let pkg = lua(&body);
    assert_eq!(pkg["updates"].as_array().unwrap().len(), 0, "{pkg}");
    assert_eq!(
        pkg["system"]["version"], "5.4.7",
        "the system runtime stays"
    );
    // Without the profile script, a terminal still finds the system one.
    assert_eq!(pkg["terminal"]["source"], "system");

    // With the PATH entry in place, the default's shim comes first.
    let data = server.state.config.data_dir.clone();
    let layout = Layout::new(server.state.config.packages_dir());
    shell::sync(true, &data, &layout, &profile).unwrap();
    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert_eq!(body["shell"]["active"], true);
    let pkg = lua(&body);
    assert_eq!(pkg["terminal"]["source"], "package-center");
    assert_eq!(pkg["terminal"]["version"], "5.4.8");
    let shim = layout.bin_dir().join("lua");
    assert_eq!(pkg["terminal"]["path"], shim.display().to_string());
    let out = std::process::Command::new("/bin/sh")
        .arg("-c")
        .arg(format!(". '{}'; lua", profile.display()))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", sys_bin.display()))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Lua 5.4.8\n");

    // Malformed requests are refused.
    for body in [json!({}), json!({"version": "5.4.8", "system": true})] {
        let (status, _) = server
            .request(
                "PUT",
                "/api/packages/lua/default",
                Some(body),
                admin.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    // Back to the system runtime: no shim, no default; 5.4.8 stays installed.
    let (status, body) = server
        .request(
            "PUT",
            "/api/packages/lua/default",
            Some(json!({"system": true})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!shim.exists());
    assert!(std::fs::symlink_metadata(layout.current_link("lua")).is_err());
    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    let pkg = lua(&body);
    assert!(pkg["defaultVersion"].is_null());
    assert_eq!(pkg["installed"].as_array().unwrap().len(), 1);
    assert_eq!(pkg["terminal"]["source"], "system");
    let audit = server.audit("package.activate").await;
    assert_eq!(
        audit.last().unwrap(),
        &("success".to_string(), "lua system".to_string())
    );

    // Without a system runtime there is nothing to go back to.
    packages.set_system_for_tests(Default::default(), profile);
    let (status, _) = server
        .request(
            "PUT",
            "/api/packages/lua/default",
            Some(json!({"system": true})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// The service the server runs by itself that [`lua`] is for.
fn lua_server() -> HostService {
    HostService {
        name: "Lua Server".into(),
        path: "/usr/sbin/luad".into(),
        // Older than the catalog's: that one is not its update.
        version: Some("5.4.1".into()),
        source: "apt".into(),
        source_package: Some("lua-server-core".into()),
        running: true,
        port: Some(3306),
        update: Some("5.4.2".into()),
        automatic_updates: true,
        detected_at: 0,
    }
}

fn found(service: HostService) -> Found {
    Found {
        services: [("lua".to_string(), service)].into_iter().collect(),
        ..Found::default()
    }
}

#[tokio::test]
async fn the_servers_own_service_shows_beside_its_package_and_is_never_its_install() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let bytes = catalog(1);
    server.publish(&bytes, &server.signer.sign(&bytes));
    server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    let packages = &server.state.packages;
    packages.set_host_services_for_tests(found(lua_server()));

    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    let pkg = lua(&body);
    assert_eq!(
        pkg["hostService"],
        json!({
            "name": "Lua Server", "path": "/usr/sbin/luad", "version": "5.4.1",
            "source": "apt", "sourcePackage": "lua-server-core", "running": true,
            "port": 3306, "update": "5.4.2", "automaticUpdates": true,
            "detectedAt": 0,
        })
    );
    assert!(pkg["hostOffer"].is_null());
    assert!(pkg["system"].is_null());
    assert_eq!(pkg["installed"], json!([]));
    assert_eq!(pkg["updates"], json!([]));
    assert_eq!(pkg["updateState"], "none");
    // It is there, and its update is one App Center installs.
    assert_eq!(body["counts"]["installed"], 1);
    assert_eq!(body["counts"]["updatesReady"], 1);

    // The package installs and goes as if the service were not there.
    server.record_installed("5.4.8").await;
    let (_, body) = server
        .request("GET", "/api/packages/lua", None, admin.clone())
        .await;
    assert_eq!(body["package"]["hostService"]["version"], "5.4.1");
    assert_eq!(body["package"]["installed"][0]["version"], "5.4.8");
    assert_eq!(body["package"]["updates"], json!([]));

    packages.set_host_services_for_tests(Found::default());
    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert!(lua(&body)["hostService"].is_null());

    // Where the server has none, its package sources may.
    packages.set_host_services_for_tests(Found {
        offers: [(
            "lua".to_string(),
            HostOffer {
                name: "Lua Server".into(),
                version: "5.4.2".into(),
                package: "lua-server".into(),
            },
        )]
        .into_iter()
        .collect(),
        ..Found::default()
    });
    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert_eq!(
        lua(&body)["hostOffer"],
        json!({"name": "Lua Server", "version": "5.4.2", "package": "lua-server"})
    );
}

#[tokio::test]
async fn administrators_install_and_update_the_servers_own_service_through_the_root_helper() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let keeper = server.login("keeper", Role::User).await;
    let bytes = catalog(1);
    server.publish(&bytes, &server.signer.sign(&bytes));
    server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    let packages = &server.state.packages;
    let (install, update) = (
        "/api/packages/services/lua/install",
        "/api/packages/services/lua/update",
    );
    let post = |path: &'static str, headers: HeaderMap| {
        let server = &server;
        async move { server.request("POST", path, None, headers).await }
    };
    // Ends when the job does, with its status and what it said.
    let finished = |job: String| {
        let (server, admin) = (&server, admin.clone());
        async move {
            // It looks at the whole computer again before it ends, which
            // takes a while on a busy one.
            for _ in 0..2400 {
                let (_, body) = server
                    .request("GET", &format!("/api/jobs/{job}"), None, admin.clone())
                    .await;
                if matches!(body["status"].as_str(), Some("done" | "failed")) {
                    return body;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            panic!("the job did not end");
        }
    };

    // Nothing there to install or update.
    packages.set_host_services_for_tests(Found::default());
    assert_eq!(post(update, admin.clone()).await.0, StatusCode::NOT_FOUND);
    assert_eq!(post(install, admin.clone()).await.0, StatusCode::CONFLICT);

    // Only administrators, not everyone App Center is granted to.
    packages.set_host_services_for_tests(found(lua_server()));
    assert_eq!(post(update, keeper.clone()).await.0, StatusCode::FORBIDDEN);
    let keeper_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'keeper'")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    let (status, body) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Runtime Keepers",
                "members": [keeper_id],
                "appRules": [{"appId": "packages", "rule": "allow"}]
            })),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(post(update, keeper.clone()).await.0, StatusCode::FORBIDDEN);
    // It is there already.
    assert_eq!(post(install, admin.clone()).await.0, StatusCode::CONFLICT);
    // Only what apt looks after.
    packages.set_host_services_for_tests(found(HostService {
        source: "manual".into(),
        source_package: None,
        ..lua_server()
    }));
    let (status, body) = post(update, admin.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    packages.set_host_services_for_tests(found(lua_server()));
    *helper().result.lock().unwrap() =
        "ok\nLua Server 5.4.2 runs.\n5.4.2\n/var/backups/rast-mysql/x.sql.gz\n".into();
    let (status, body) = post(update, admin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let job = body["jobId"].as_str().unwrap().to_string();
    let (_, overview) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert_eq!(lua(&overview)["hostJob"], job.as_str());
    // One at a time.
    assert_eq!(post(update, admin.clone()).await.0, StatusCode::CONFLICT);
    let done = finished(job).await.to_string();
    assert!(done.contains("Lua Server 5.4.2 runs."), "{done}");
    assert!(done.contains("/var/backups/rast-mysql/x.sql.gz"), "{done}");
    assert!(helper().asked.lock().unwrap().iter().any(|command| command
        .trim_end()
        .ends_with("/run/rast-mysql-setup/setup.sh update lua-server-core")));
    let (_, overview) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert!(lua(&overview)["hostJob"].is_null());
    assert_eq!(lua(&overview)["hostResult"]["ok"], true);
    assert_eq!(
        lua(&overview)["hostResult"]["message"],
        "Lua Server 5.4.2 runs."
    );

    // What went wrong is what the person reads.
    *helper().result.lock().unwrap() =
        "error\nThe backup failed, so nothing was changed\n\n\n".into();
    let (_, body) = post(update, admin.clone()).await;
    let failed = finished(body["jobId"].as_str().unwrap().to_string()).await;
    assert!(
        failed.to_string().contains("so nothing was changed"),
        "{failed}"
    );
    let (_, overview) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert_eq!(lua(&overview)["hostResult"]["ok"], false);
    // It may name databases and settings: for administrators.
    for path in ["/api/packages", "/api/packages/lua"] {
        let (status, body) = server.request("GET", path, None, keeper.clone()).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            !body.to_string().contains("so nothing was changed"),
            "{path}"
        );
    }
    let (_, log) = server
        .request("GET", "/api/logs?page=1&perPage=50", None, admin.clone())
        .await;
    let results: Vec<&str> = log["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["action"] == "package.host_update")
        .filter_map(|entry| entry["result"].as_str())
        .collect();
    assert_eq!(results, ["failure", "success"], "newest first");
}

#[tokio::test]
async fn granted_groups_manage_packages_and_uninstall_removes_everything() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let viewer = server.login("viewer", Role::User).await;
    let keeper = server.login("keeper", Role::User).await;
    let bytes = catalog(1);
    server.publish(&bytes, &server.signer.sign(&bytes));
    server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    let old_root = server.record_installed("5.4.7").await;
    let new_root = server.record_installed("5.4.8").await;
    let (status, body) = server
        .request(
            "PUT",
            "/api/packages/lua/default",
            Some(json!({"version": "5.4.8"})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let shim = server.state.packages.layout.bin_dir().join("lua");
    assert!(shim.is_symlink());

    // Without a grant App Center is closed, uninstall included.
    let (status, _) = server
        .request(
            "DELETE",
            "/api/packages/lua?confirm=lua",
            None,
            viewer.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // A group granted App Center manages packages.
    let keeper_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'keeper'")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    let (status, body) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Runtime Keepers",
                "members": [keeper_id],
                "appRules": [{"appId": "packages", "rule": "allow"}]
            })),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = server
        .request("GET", "/api/packages", None, keeper.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["canManage"], true);
    let (_, body) = server
        .request("GET", "/api/packages", None, viewer.clone())
        .await;
    assert_ne!(body["canManage"], true);

    // Uninstall must be confirmed and is refused while a consumer uses it.
    let (status, _) = server
        .request("DELETE", "/api/packages/lua", None, keeper.clone())
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = server
        .request(
            "POST",
            "/api/packages/consumers",
            Some(json!({"name": "site", "packageId": "lua", "version": "5.4.7"})),
            keeper.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let consumer = body["id"].as_i64().unwrap();
    let (status, body) = server
        .request(
            "DELETE",
            "/api/packages/lua?confirm=lua",
            None,
            keeper.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(old_root.exists() && new_root.exists(), "nothing removed");
    server
        .request(
            "DELETE",
            &format!("/api/packages/consumers/{consumer}"),
            None,
            keeper.clone(),
        )
        .await;

    let (status, body) = server
        .request(
            "DELETE",
            "/api/packages/lua?confirm=lua",
            None,
            keeper.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!old_root.exists() && !new_root.exists());
    assert!(!shim.exists() && !shim.is_symlink(), "commands removed");
    assert!(!server.state.packages.layout.package_dir("lua").exists());
    let (_, body) = server
        .request("GET", "/api/packages", None, keeper.clone())
        .await;
    let pkg = lua(&body);
    assert!(pkg["installed"].as_array().unwrap().is_empty(), "{pkg}");
    assert!(pkg["defaultVersion"].is_null());
    let audit = server.audit("package.uninstall").await;
    assert_eq!(
        audit.iter().map(|(r, _)| r.as_str()).collect::<Vec<_>>(),
        ["failure", "success"]
    );
    let (status, _) = server
        .request(
            "DELETE",
            "/api/packages/lua?confirm=lua",
            None,
            keeper.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nothing left to uninstall");

    // Approving a new GitHub source stays administrator-only.
    let (status, _) = server
        .request(
            "POST",
            "/api/packages/github/install",
            Some(json!({"inspectionId": "x", "approveSource": true})),
            keeper.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Any package manager may cancel a package job, others cannot see it.
    let (status, body) = server
        .request(
            "POST",
            "/api/packages/lua/install",
            Some(json!({"version": "5.4.8", "makeDefault": true})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let job = body["jobId"].as_str().unwrap().to_string();
    let (status, _) = server
        .request(
            "POST",
            &format!("/api/jobs/{job}/cancel"),
            None,
            viewer.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = server
        .request(
            "POST",
            &format!("/api/jobs/{job}/cancel"),
            None,
            keeper.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn server_components_are_listed_and_only_administrators_install_them() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let keeper = server.login("keeper", Role::User).await;
    let viewer = server.login("viewer", Role::User).await;
    let keeper_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'keeper'")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    let (status, body) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Runtime Keepers",
                "members": [keeper_id],
                "appRules": [{"appId": "packages", "rule": "allow"}]
            })),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // LibreOffice, with its parts and what Install would add.
    let (status, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let office = body["components"]
        .as_array()
        .and_then(|c| c.iter().find(|c| c["id"] == "libreoffice"))
        .cloned()
        .unwrap_or_else(|| panic!("LibreOffice is listed: {body}"));
    let parts: Vec<&str> = office["parts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["id"].as_str().unwrap())
        .collect();
    assert_eq!(parts, ["writer", "calc", "impress"]);
    assert_eq!(office["canInstall"], true);
    assert!(["all", "some", "none"].contains(&office["installed"].as_str().unwrap()));
    for package in office["packages"].as_array().unwrap() {
        assert!(
            package.as_str().unwrap().starts_with("libreoffice-"),
            "{office}"
        );
    }
    assert_eq!(office["jobId"], Value::Null);

    // A group granted App Center sees it, but apt runs as root: admins only.
    let (_, body) = server
        .request("GET", "/api/packages", None, keeper.clone())
        .await;
    let office = body["components"]
        .as_array()
        .and_then(|c| c.iter().find(|c| c["id"] == "libreoffice"))
        .cloned()
        .unwrap();
    assert_eq!(office["canInstall"], false);
    for (who, session) in [("keeper", keeper.clone()), ("viewer", viewer.clone())] {
        let (status, body) = server
            .request(
                "POST",
                "/api/packages/components/libreoffice/install",
                None,
                session,
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{who}: {body}");
    }
    let (status, _) = server
        .request(
            "POST",
            "/api/packages/components/curl/install",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "only the listed components");
}

#[tokio::test]
async fn optional_apps_are_uninstalled_and_installed_in_package_center() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let viewer = server.login("viewer", Role::User).await;

    let (status, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    let apps = body["apps"].as_array().unwrap();
    let app = |id: &str| apps.iter().find(|a| a["id"] == id).cloned().unwrap();
    assert_eq!(app("launcher")["name"], "Applications");
    assert_eq!(app("notepad")["name"], "Notepad");
    assert_eq!(app("notepad")["removable"], false);
    assert_eq!(app("applications")["name"], "Docker");
    assert_eq!(app("applications")["removable"], true);
    assert_eq!(app("backup")["installed"], true);
    assert_eq!(app("files")["removable"], false);

    // Built-in apps cannot be uninstalled; the confirmation is required.
    let (status, _) = server
        .request(
            "DELETE",
            "/api/packages/apps/files?confirm=files",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = server
        .request("DELETE", "/api/packages/apps/backup", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = server
        .request(
            "DELETE",
            "/api/packages/apps/backup?confirm=backup",
            None,
            viewer.clone(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "App Center is closed to viewers"
    );

    let (status, _) = server
        .request("GET", "/api/backups", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = server
        .request(
            "DELETE",
            "/api/packages/apps/backup?confirm=backup",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], true);

    // Uninstalled: closed for administrators too, and reported as such.
    let (status, _) = server
        .request("GET", "/api/backups", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, me) = server
        .request("GET", "/api/auth/me", None, admin.clone())
        .await;
    assert_eq!(me["permissions"]["apps"]["backup"]["installed"], false);
    assert_eq!(me["permissions"]["apps"]["backup"]["allowed"], false);
    assert_eq!(me["features"]["backup"], false);
    assert_eq!(me["permissions"]["apps"]["files"]["installed"], true);
    let audit = server.audit("package.app_uninstall").await;
    assert_eq!(
        audit,
        [
            ("failure".to_string(), "File Station".to_string()),
            ("success".to_string(), "Backup Center".to_string())
        ]
    );

    // Uninstalling again changes nothing; installing opens it again.
    let (_, body) = server
        .request(
            "DELETE",
            "/api/packages/apps/backup?confirm=backup",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(body["changed"], false);
    let (status, body) = server
        .request(
            "POST",
            "/api/packages/apps/backup/install",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = server
        .request("GET", "/api/backups", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, me) = server
        .request("GET", "/api/auth/me", None, admin.clone())
        .await;
    assert_eq!(me["permissions"]["apps"]["backup"]["installed"], true);
}

/// Write an installed tree with its install marker, as an install would,
/// but without a database record (lost to a restored backup or rollback).
fn unrecorded_tree(server: &Server, v: &str, prints: &str, sha256: &str) -> PathBuf {
    let layout = &server.state.packages.layout;
    let root = layout.version_dir("lua", v);
    std::fs::create_dir_all(root.join("bin")).unwrap();
    write_script(&root.join("bin/lua"), prints);
    std::fs::write(
        root.join(".rast-install.json"),
        serde_json::to_vec(&json!({
            "id": "lua",
            "version": v,
            "revision": 1,
            "target": server.state.packages.host.target,
            "sha256": sha256,
            "url": "https://github.com/example/lua/releases/download/lua.tar.gz",
            "installedAt": 1_700_000_000_000i64,
            "files": 1,
        }))
        .unwrap(),
    )
    .unwrap();
    root
}

#[tokio::test]
async fn installs_the_database_lost_are_recorded_again_from_their_files() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let layout = &server.state.packages.layout;
    // Lua 5.4.8 is installed and is what a terminal runs (`current` and the
    // shim point at it), but the database was restored from before it.
    let root = unrecorded_tree(&server, "5.4.8", "Lua 5.4.8", &"a".repeat(64));
    std::os::unix::fs::symlink("5.4.8", layout.current_link("lua")).unwrap();
    std::fs::create_dir_all(layout.bin_dir()).unwrap();
    std::os::unix::fs::symlink(
        "../runtimes/lua/current/bin/lua",
        layout.bin_dir().join("lua"),
    )
    .unwrap();
    // 5.4.7's files no longer pass its check, and 5.4.5 is not in the
    // catalog: both are left alone.
    let broken = unrecorded_tree(&server, "5.4.7", "Lua 9.9.9", &"a".repeat(64));
    let unknown = unrecorded_tree(&server, "5.4.5", "Lua 5.4.5", &"a".repeat(64));

    let bytes = catalog(1);
    server.publish(&bytes, &server.signer.sign(&bytes));
    let (status, _) = server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK);

    let (_, body) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    let pkg = lua(&body);
    let installed = pkg["installed"].as_array().unwrap();
    assert_eq!(installed.len(), 1, "{pkg}");
    assert_eq!(installed[0]["version"], "5.4.8");
    assert_eq!(installed[0]["installedBy"], "App Center (recovered)");
    assert_eq!(installed[0]["installedAt"], 1_700_000_000_000i64);
    assert_eq!(installed[0]["path"], root.display().to_string());
    assert_eq!(installed[0]["isDefault"], true);
    assert_eq!(pkg["defaultVersion"], "5.4.8");
    // Nothing to install: 5.4.8 is the newest verified 5.4 (5.4.9 is only
    // detected upstream).
    assert_eq!(pkg["updates"], json!([]));
    assert!(broken.is_dir() && unknown.is_dir());
    assert_eq!(
        server.audit("package.recover").await,
        vec![("success".to_string(), "lua 5.4.8".to_string())]
    );

    // Another check finds nothing new to record.
    server
        .request("POST", "/api/packages/check", None, admin.clone())
        .await;
    assert_eq!(server.audit("package.recover").await.len(), 1);
}

/// Uninstalling an app package takes its hardware grants back, ends its
/// leases (`revoked`) and records `hardware.revoke` under the account that
/// uninstalled it (docs/BROWSER-DESIGN.md §17.7).
#[tokio::test]
async fn uninstall_removes_the_apps_hardware_grants() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let mut raw = version("1.0.0", None);
    raw["id"] = "hwapp".into();
    raw["type"] = "app".into();
    raw["name"] = "Hardware App".into();
    raw.as_object_mut().unwrap().remove("runtime");
    raw["app"] = json!({
        "id": "mail",
        "window": {"entry": "index.js", "sdk": 1},
        "server": {"executable": "bin/hwapp", "hostApi": 1, "apiPrefix": "/api/hwapp", "eventPrefix": "hwapp."}
    });
    let m = manifest::parse(&serde_json::to_vec(&raw).unwrap()).expect("app manifest");
    let root = server.state.packages.layout.version_dir("hwapp", "1.0.0");
    std::fs::create_dir_all(root.join("bin")).unwrap();
    let target = server.state.packages.host.target.clone();
    store::record_install(
        &server.state.db,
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

    let db = &server.state.db;
    for key in ["cpu", "video11"] {
        rast::hardware::grants::allow(db, "mail", "hwapp", key, None)
            .await
            .unwrap();
    }
    // Another app's grant stays.
    rast::hardware::grants::allow(db, "agent", "ai-agent", "cpu", None)
        .await
        .unwrap();
    let mut events = server.state.events.subscribe();

    let (status, body) = server
        .request("DELETE", "/api/packages/hwapp?confirm=hwapp", None, admin)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(rast::hardware::grants::devices_for(db, "mail", "hwapp")
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        rast::hardware::grants::devices_for(db, "agent", "ai-agent")
            .await
            .unwrap(),
        ["cpu"]
    );
    let revoke: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT username, object_id, detail FROM audit_logs WHERE action = 'hardware.revoke'",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(revoke.len(), 1, "{revoke:?}");
    assert_eq!(revoke[0].0, "admin");
    assert_eq!(revoke[0].1, "mail");
    let mut grants_event = false;
    while let Ok(event) = events.try_recv() {
        grants_event |= event.kind == "hardware.grants" && event.data["appId"] == "mail";
    }
    assert!(grants_event, "hardware.grants is published");
}

/// Records `hwapp` `version` (an app package whose app is `mail`) as installed.
async fn install_hardware_app(server: &Server, version_text: &str) {
    let mut raw = version(version_text, None);
    raw["id"] = "hwapp".into();
    raw["type"] = "app".into();
    raw["name"] = "Hardware App".into();
    raw.as_object_mut().unwrap().remove("runtime");
    raw["app"] = json!({
        "id": "mail",
        "window": {"entry": "index.js", "sdk": 1},
        "server": {"executable": "bin/hwapp", "hostApi": 1, "apiPrefix": "/api/hwapp", "eventPrefix": "hwapp."}
    });
    let m = manifest::parse(&serde_json::to_vec(&raw).unwrap()).expect("app manifest");
    let root = server
        .state
        .packages
        .layout
        .version_dir("hwapp", version_text);
    std::fs::create_dir_all(root.join("bin")).unwrap();
    let target = server.state.packages.host.target.clone();
    store::record_install(
        &server.state.db,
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
}

/// App Center → Installed asks an administrator once about the versions that
/// updates left behind, and removes them on their word.
#[tokio::test]
async fn old_versions_wait_for_an_administrators_word() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let user = server.login("budi", Role::User).await;
    for version in ["1.0.0", "1.1.0", "2.0.0"] {
        install_hardware_app(&server, version).await;
        store::set_default(&server.state.db, "hwapp", Some(version))
            .await
            .unwrap();
    }
    // This server started without any: say that it did not.
    rast::db::set_setting(&server.state.db, "packages.removeOldVersions", "0")
        .await
        .unwrap();
    let (_, shown) = server
        .request("GET", "/api/packages", None, admin.clone())
        .await;
    assert_eq!(
        shown["oldVersions"],
        json!({"versions": 1, "bytes": 10, "apps": ["Hardware App"]})
    );
    let (status, _) = server
        .request("DELETE", "/api/packages/old-versions", None, user)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, body) = server
        .request("DELETE", "/api/packages/old-versions", None, admin.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["jobId"].is_string());
    let folder = |v: &str| server.state.packages.layout.version_dir("hwapp", v);
    for _ in 0..200 {
        let (_, now) = server
            .request("GET", "/api/packages", None, admin.clone())
            .await;
        if now["oldVersions"].is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(!folder("1.0.0").exists());
    assert!(folder("1.1.0").is_dir() && folder("2.0.0").is_dir());
    assert_eq!(
        server.audit("package.remove").await,
        vec![("success".to_string(), "hwapp".to_string())]
    );
}

/// Removing the last version of an app package takes its hardware grants
/// back as an uninstall does; removing another version keeps them.
#[tokio::test]
async fn removing_the_last_version_removes_the_apps_hardware_grants() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    install_hardware_app(&server, "1.0.0").await;
    install_hardware_app(&server, "2.0.0").await;
    let db = &server.state.db;
    rast::hardware::grants::allow(db, "mail", "hwapp", "cpu", None)
        .await
        .unwrap();
    // A grant for an app id an earlier version had.
    rast::hardware::grants::allow(db, "oldmail", "hwapp", "cpu", None)
        .await
        .unwrap();
    let mut events = server.state.events.subscribe();

    let (status, body) = server
        .request(
            "DELETE",
            "/api/packages/hwapp/versions/2.0.0?confirm=2.0.0",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        rast::hardware::grants::devices_for(db, "mail", "hwapp")
            .await
            .unwrap(),
        ["cpu"],
        "another version is left"
    );

    let (status, body) = server
        .request(
            "DELETE",
            "/api/packages/hwapp/versions/1.0.0?confirm=1.0.0",
            None,
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(rast::hardware::grants::devices_for(db, "mail", "hwapp")
        .await
        .unwrap()
        .is_empty());
    let left: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM app_grants WHERE package_id = 'hwapp'")
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(left, 0, "grants of earlier app ids go too");
    let revoke: Vec<(String, String)> = sqlx::query_as(
        "SELECT username, object_id FROM audit_logs WHERE action = 'hardware.revoke' ORDER BY id",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(
        revoke,
        [
            ("admin".to_string(), "mail".to_string()),
            ("admin".to_string(), "oldmail".to_string())
        ]
    );
    let mut grants_event = false;
    while let Ok(event) = events.try_recv() {
        grants_event |= event.kind == "hardware.grants" && event.data["appId"] == "mail";
    }
    assert!(grants_event, "hardware.grants is published");

    // A reinstall starts with none.
    install_hardware_app(&server, "1.0.0").await;
    assert!(rast::hardware::grants::devices_for(db, "mail", "hwapp")
        .await
        .unwrap()
        .is_empty());
}

/// Records `siteapp` (an app package with two web addresses of its own) as
/// installed, with files in and beside its folder.
async fn install_app_with_a_site(server: &Server) -> PathBuf {
    let mut raw = version("1.0.0", None);
    raw["id"] = "siteapp".into();
    raw["type"] = "app".into();
    raw["name"] = "Site App".into();
    raw.as_object_mut().unwrap().remove("runtime");
    raw["app"] = json!({
        "id": "siteapp",
        "window": {"entry": "ui/app.js", "sdk": 1, "opens": ["web"]},
        "site": {
            "folder": "site",
            "addresses": [
                {"name": "web", "title": "Websites"},
                {"name": "local", "title": "Localhost"}
            ]
        }
    });
    let m = manifest::parse(&serde_json::to_vec(&raw).unwrap()).expect("app manifest");
    let root = server.state.packages.layout.version_dir("siteapp", "1.0.0");
    std::fs::create_dir_all(root.join("site/lib")).unwrap();
    std::fs::create_dir_all(root.join("ui")).unwrap();
    std::fs::write(root.join("site/index.html"), "<!doctype html>hello").unwrap();
    std::fs::write(root.join("site/lib/a b.js"), "1").unwrap();
    std::fs::write(root.join("site/lib/core.wasm"), "wasm").unwrap();
    std::fs::write(root.join("ui/app.js"), "window code").unwrap();
    std::os::unix::fs::symlink(root.join("ui/app.js"), root.join("site/out.js")).unwrap();
    let target = server.state.packages.host.target.clone();
    store::record_install(
        &server.state.db,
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
    store::set_default(&server.state.db, "siteapp", Some("1.0.0"))
        .await
        .unwrap();
    server.state.apps.sync(&server.state).await;
    root
}

/// A visitor of the web apps' listener.
async fn visit(
    server: &Server,
    method: &str,
    host: &str,
    path: &str,
    more: &[(&str, &str)],
) -> (StatusCode, HeaderMap, String) {
    let front = rast::studio::serve::Front::from(&server.state);
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::HOST, host);
    for (name, value) in more {
        request = request.header(*name, *value);
    }
    let response = rast::studio::domains::router(front)
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    (
        parts.status,
        parts.headers,
        String::from_utf8_lossy(&bytes).into_owned(),
    )
}

/// RAST Browser keeps the ports that lead to RAST closed by this header.
#[tokio::test]
async fn every_answer_says_that_it_is_rasts() {
    let server = Server::start().await;
    for path in ["/", "/healthz", "/api/bootstrap", "/api/users", "/none"] {
        let request = Request::get(path).body(Body::empty()).unwrap();
        let response = server.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.headers()["x-rast"], "1", "{path}");
    }
}

/// A page at a neighbouring address can set a session cookie for the whole
/// domain: RAST's own still signs in, wherever the browser puts it.
#[tokio::test]
async fn a_neighbours_cookie_signs_nobody_out() {
    let server = Server::start().await;
    let own = server.login("admin", Role::Admin).await;
    let session = own[header::COOKIE].to_str().unwrap().to_string();
    for sent in [
        format!("rast_session=theirs; {session}"),
        format!("{session}; rast_session=theirs"),
        format!("x=é; rast_session=a; rast_session=; {session}"),
    ] {
        let mut headers = own.clone();
        headers.insert(header::COOKIE, sent.as_bytes().try_into().unwrap());
        let (status, body) = server
            .request("GET", "/api/auth/me", None, headers.clone())
            .await;
        assert_eq!(status, StatusCode::OK, "{sent}: {body}");
        let (_, body) = server.request("GET", "/api/bootstrap", None, headers).await;
        assert_eq!(body["authenticated"], true, "{sent}");
    }
    let mut headers = own.clone();
    headers.insert(
        header::COOKIE,
        "rast_session=a; rast_session=b".parse().unwrap(),
    );
    let (status, _) = server.request("GET", "/api/auth/me", None, headers).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// An app's web addresses (`app.site`): administrators choose the names, and
/// there RAST serves the files of one folder, without the rest of the
/// package, a sign-in or anything of RAST's own.
#[tokio::test]
async fn an_app_has_web_addresses_of_its_own() {
    let server = Server::start().await;
    let admin = server.login("admin", Role::Admin).await;
    let user = server.login("someone", Role::User).await;
    install_app_with_a_site(&server).await;
    let api = "/api/appsites/siteapp";

    // Nothing chosen yet, and nothing answers.
    let (status, body) = server.request("GET", api, None, admin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["addresses"][0]["name"], "web");
    assert_eq!(body["addresses"][0]["title"], "Websites");
    assert_eq!(body["addresses"][0]["host"], Value::Null);
    assert_eq!(body["setup"]["base"], Value::Null);
    assert_eq!(body["rast"], "https://rast.test");
    let (status, ..) = visit(&server, "GET", "browser.example.com", "/", &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // The desktop reads the same with the app's window: links go to an app
    // that opens them once its pages can show.
    let windows = |headers: HeaderMap| {
        let server = &server;
        async move {
            let (status, body) = server.request("GET", "/api/appfiles", None, headers).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body["apps"][0].clone()
        }
    };
    let window = windows(user.clone()).await;
    assert_eq!(window["opens"], json!(["web"]));
    assert_eq!(window["site"]["addresses"][0]["host"], Value::Null);
    assert_eq!(window["site"]["rast"], "https://rast.test");

    // Administrators choose.
    let names =
        json!({"addresses": {"web": "Browser.Example.com", "local": "browser-local.example.com"}});
    let (status, _) = server
        .request("PUT", api, Some(names.clone()), user.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = server
        .request("POST", "/api/appsites/siteapp/check", None, user.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut events = server.state.events.subscribe();
    let (status, body) = server.request("PUT", api, Some(names), admin.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["addresses"][0]["host"], "browser.example.com");
    assert_eq!(
        body["addresses"][1]["url"],
        "https://browser-local.example.com"
    );
    assert_eq!(server.audit("app.site").await.len(), 1);
    let mut told = false;
    while let Ok(event) = events.try_recv() {
        told |= event.kind == "app.site" && event.data["app"] == "siteapp";
    }
    assert!(told, "app.site is published");
    let window = windows(user.clone()).await;
    assert_eq!(
        window["site"]["addresses"][1]["host"],
        "browser-local.example.com"
    );

    // The folder's files, and only those.
    let https = [("x-forwarded-proto", "https")];
    let (status, headers, text) =
        visit(&server, "GET", "Browser.example.com:443", "/", &https).await;
    assert_eq!(
        (status, text.as_str()),
        (StatusCode::OK, "<!doctype html>hello")
    );
    assert_eq!(headers[header::CONTENT_TYPE], "text/html; charset=utf-8");
    assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
    assert_eq!(headers["origin-agent-cluster"], "?1");
    assert_eq!(
        headers[header::CONTENT_SECURITY_POLICY],
        "frame-ancestors 'self' https://rast.test"
    );
    assert!(headers.get(header::SET_COOKIE).is_none());
    let tag = headers[header::ETAG].to_str().unwrap().to_string();
    let known = [("if-none-match", tag.as_str())];
    let (status, _, text) = visit(&server, "GET", "browser.example.com", "/", &known).await;
    assert_eq!((status, text.as_str()), (StatusCode::NOT_MODIFIED, ""));
    let (status, _, text) = visit(
        &server,
        "GET",
        "browser-local.example.com",
        "/lib/a%20b.js",
        &https,
    )
    .await;
    assert_eq!((status, text.as_str()), (StatusCode::OK, "1"));
    let (_, headers, text) = visit(
        &server,
        "HEAD",
        "browser.example.com",
        "/lib/core.wasm",
        &https,
    )
    .await;
    assert_eq!(headers[header::CONTENT_TYPE], "application/wasm");
    assert_eq!(headers[header::CONTENT_LENGTH], "4");
    assert_eq!(text, "");
    for away in [
        "/ui/app.js",
        "/../ui/app.js",
        "/%2e%2e/ui/app.js",
        "/lib",
        "/lib/",
        "/out.js",
        "/none",
        "/api/bootstrap",
    ] {
        let (status, _, text) = visit(&server, "GET", "browser.example.com", away, &https).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{away}: {text}");
    }
    let (status, ..) = visit(&server, "POST", "browser.example.com", "/", &https).await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let (status, ..) = visit(&server, "GET", "other.example.com", "/", &https).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // A proxy that makes certificates on demand asks first.
    let ask = |name: &str| format!("/.well-known/rast-web-app-domain?domain={name}");
    let (status, ..) = visit(&server, "GET", "x", &ask("browser.example.com"), &[]).await;
    assert_eq!(status, StatusCode::OK);
    let (status, ..) = visit(&server, "GET", "x", &ask("other.example.com"), &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Names that lead elsewhere, or nowhere.
    for (body, refused) in [
        (json!({"web": "rast.test"}), StatusCode::CONFLICT),
        (
            json!({"web": "browser-local.example.com"}),
            StatusCode::CONFLICT,
        ),
        (json!({"web": "not a name"}), StatusCode::BAD_REQUEST),
        (json!({"other": "x.example.com"}), StatusCode::BAD_REQUEST),
    ] {
        let (status, answer) = server
            .request(
                "PUT",
                api,
                Some(json!({ "addresses": body })),
                admin.clone(),
            )
            .await;
        assert_eq!(status, refused, "{body}: {answer}");
    }

    // Given up, it answers no more; the other stays.
    let (status, body) = server
        .request(
            "PUT",
            api,
            Some(json!({"addresses": {"web": null}})),
            admin.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["addresses"][0]["host"], Value::Null);
    let (status, ..) = visit(&server, "GET", "browser.example.com", "/", &https).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, ..) = visit(&server, "GET", "browser-local.example.com", "/", &https).await;
    assert_eq!(status, StatusCode::OK);

    // Uninstalled, none does.
    let (status, body) = server
        .request(
            "DELETE",
            "/api/packages/siteapp?confirm=siteapp",
            None,
            admin,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, ..) = visit(&server, "GET", "browser-local.example.com", "/", &https).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
