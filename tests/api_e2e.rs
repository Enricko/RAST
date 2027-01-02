//! End-to-end HTTP tests: authentication, sessions, CSRF, roles and the
//! administrative API, exercised through the real Axum router with a temporary
//! database and storage tree (no mocks of the business logic).

use std::net::SocketAddr;

use axum::{
    body::Body,
    http::{header, HeaderMap, Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use rast::{
    api,
    auth::Role,
    config::{Config, FileConfig},
    db,
    state::AppState,
    users,
};

struct TestServer {
    _dir: tempfile::TempDir,
    state: AppState,
    app: axum::Router,
}

impl TestServer {
    async fn start() -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let cfg = Config::from_parts(
            None,
            FileConfig {
                data_dir: Some(dir.path().join("data")),
                storage_dir: Some(dir.path().join("storage")),
                public_url: Some("https://rast.test".into()),
                secure_cookies: Some(false),
                setup_token_required: Some(true),
                trusted_proxies: Some(vec!["127.0.0.1/32".into()]),
                packages_check_interval_minutes: Some(0),
                // Not the Docker worker of the machine the tests run on.
                worker_socket: Some(dir.path().join("worker.sock")),
                ..Default::default()
            },
            |_| None,
        )
        .expect("config");
        let state = AppState::new(cfg).await.expect("state");
        // Not the Cloudflare Tunnel of the machine the tests run on.
        state.studio.tunnel.only(&[]);
        let app = api::router(state.clone());
        Self {
            _dir: dir,
            state,
            app,
        }
    }

    async fn create_user(&self, username: &str, password: &str, role: Role) {
        users::create(
            &self.state.db,
            &self.state.config,
            username,
            password,
            role,
            None,
            None,
        )
        .await
        .expect("create user");
    }

    async fn user_id(&self, username: &str) -> i64 {
        sqlx::query_scalar("SELECT id FROM users WHERE username = ?")
            .bind(username)
            .fetch_one(&self.state.db)
            .await
            .expect("user id")
    }

    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
        headers: HeaderMap,
    ) -> (StatusCode, HeaderMap, Value) {
        let mut builder = Request::builder().method(method).uri(path);
        for (key, value) in headers.iter() {
            builder = builder.header(key, value);
        }
        let body = match body {
            Some(value) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(&value).expect("json"))
            }
            None => Body::empty(),
        };
        let request = builder.body(body).expect("request");
        let response = self.app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes)
                .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()))
        };
        (status, headers, value)
    }

    async fn login(&self, username: &str, password: &str) -> Session {
        let (status, headers, body) = self
            .request(
                "POST",
                "/api/auth/login",
                Some(json!({"username": username, "password": password})),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "login failed: {body}");
        let cookie = headers
            .get(header::SET_COOKIE)
            .and_then(|v| v.to_str().ok())
            .expect("session cookie")
            .split(';')
            .next()
            .expect("cookie pair")
            .to_string();
        let csrf = body["csrfToken"].as_str().expect("csrf token").to_string();
        let user_id = body["user"]["id"].as_i64().expect("user id");
        Session {
            cookie,
            csrf,
            user_id,
        }
    }

    /// Send a raw request body (uploads/downloads) through the real router.
    async fn request_raw(
        &self,
        method: &str,
        path: &str,
        body: Vec<u8>,
        content_type: &str,
        headers: HeaderMap,
    ) -> (StatusCode, Vec<u8>) {
        let mut builder = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CONTENT_LENGTH, body.len());
        for (key, value) in headers.iter() {
            builder = builder.header(key, value);
        }
        let request = builder.body(Body::from(body)).expect("request");
        let response = self.app.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("body")
            .to_bytes()
            .to_vec();
        (status, bytes)
    }
}

struct Session {
    cookie: String,
    csrf: String,
    user_id: i64,
}

impl Session {
    fn headers(&self) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            self.cookie.parse().expect("valid cookie header"),
        );
        headers
    }

    fn headers_with_csrf(&self) -> HeaderMap {
        let mut headers = self.headers();
        headers.insert("x-csrf-token", self.csrf.parse().expect("csrf header"));
        headers
    }
}

const ADMIN_PASSWORD: &str = "Admin-Password-123!";
const USER_PASSWORD: &str = "User-Password-123!";

#[tokio::test]
async fn public_endpoints_work_without_auth() {
    let server = TestServer::start().await;
    let (status, _, _body) = server
        .request("GET", "/healthz", None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, body) = server
        .request("GET", "/api/bootstrap", None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["product"], "RAST");
    assert_eq!(body["setupRequired"], true);
    assert_eq!(body["registrationEnabled"], false);

    // Setup is token-gated by default.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/setup",
            Some(json!({"username": "first", "password": "First-Admin-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "setup must require a token: {body}"
    );
}

#[tokio::test]
async fn setup_token_flow_creates_admin_once() {
    let server = TestServer::start().await;
    let token = api::auth::issue_setup_token(&server.state.db)
        .await
        .expect("setup token");

    let (status, _, body) = server
        .request(
            "POST",
            "/api/setup",
            Some(json!({"token": token, "username": "boss", "password": "Boss-Admin-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "setup failed: {body}");
    assert_eq!(body["user"]["role"], "admin");

    // One-shot: a second attempt is rejected even with the same token.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/setup",
            Some(json!({"token": token, "username": "boss2", "password": "Boss-Admin-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn login_sets_cookie_and_requires_csrf_for_mutations() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;

    let session = server.login("admin", ADMIN_PASSWORD).await;

    // Session cookie works for reads.
    let (status, _, body) = server
        .request("GET", "/api/auth/me", None, session.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["user"]["username"], "admin");
    assert_eq!(body["user"]["role"], "admin");
    assert_eq!(body["csrfToken"], session.csrf);

    // The public bootstrap endpoint tells the SPA whether the cookie is valid,
    // so the boot path never has to probe a protected endpoint.
    let (status, _, body) = server
        .request("GET", "/api/bootstrap", None, session.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["authenticated"], true,
        "bootstrap should see the session"
    );
    let (_, _, anon) = server
        .request("GET", "/api/bootstrap", None, HeaderMap::new())
        .await;
    assert_eq!(anon["authenticated"], false);

    // Mutating without the CSRF header is rejected.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/demo"})),
            session.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Mutating with the wrong token is rejected.
    let mut wrong = session.headers();
    wrong.insert("x-csrf-token", "deadbeef".parse().expect("header"));
    let (status, _, _) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/demo"})),
            wrong,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn unauthenticated_api_requests_are_rejected() {
    let server = TestServer::start().await;
    for (method, path) in [
        ("GET", "/api/auth/me"),
        ("GET", "/api/users"),
        ("GET", "/api/logs"),
        ("GET", "/api/settings"),
        ("GET", "/api/system/info"),
        ("GET", "/api/files"),
    ] {
        let (status, _, _) = server.request(method, path, None, HeaderMap::new()).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} should require authentication"
        );
    }
}

#[tokio::test]
async fn login_rate_limiting_and_bad_credentials() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;

    // Wrong password returns the same generic error as a missing user.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/auth/login",
            Some(json!({"username": "admin", "password": "wrong-password-1"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["message"], "invalid username or password");

    let (status, _, _) = server
        .request(
            "POST",
            "/api/auth/login",
            Some(json!({"username": "nobody", "password": "wrong-password-1"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Repeated failures trip the per-account lockout / IP limiter.
    let mut saw_rate_limit = false;
    for _ in 0..12 {
        let (status, _, _) = server
            .request(
                "POST",
                "/api/auth/login",
                Some(json!({"username": "admin", "password": "wrong-password-1"})),
                HeaderMap::new(),
            )
            .await;
        if status == StatusCode::TOO_MANY_REQUESTS {
            saw_rate_limit = true;
            break;
        }
    }
    assert!(saw_rate_limit, "login attempts were not rate limited");
}

#[tokio::test]
async fn logout_revokes_the_session() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let session = server.login("admin", ADMIN_PASSWORD).await;

    let (status, headers, _) = server
        .request(
            "POST",
            "/api/auth/logout",
            Some(json!({})),
            session.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let cookies: Vec<String> = headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok().map(str::to_string))
        .collect();
    assert!(
        cookies.iter().any(|c| c.contains("Max-Age=0")),
        "logout must clear the cookie"
    );

    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, session.headers())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn role_enforcement_and_user_management() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;

    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    // Regular users cannot access admin endpoints.
    for (method, path, body) in [
        ("GET", "/api/users", None),
        ("GET", "/api/settings", None),
        ("GET", "/api/backups", None),
        ("GET", "/api/system/info", None),
    ] {
        let (status, _, _) = server.request(method, path, body, alice.headers()).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "non-admin must be forbidden from {method} {path}"
        );
    }

    // Admin can list users.
    let (status, _, body) = server
        .request("GET", "/api/users?page=1&perPage=10", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 2);

    // Create a user through the API.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({
                "username": "bob",
                "password": "Bob-Password-123!",
                "role": "user",
                "quotaBytes": 1024 * 1024 * 100
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "create user failed: {body}");
    let bob_id = body["id"].as_i64().expect("bob id");
    assert_eq!(body["username"], "bob");
    assert_eq!(body["quotaBytes"], 1024 * 1024 * 100);
    assert!(server.state.config.home_for("bob").is_dir());

    // Duplicate usernames are rejected.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({"username": "bob", "password": "Bob-Password-123!", "role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Weak password is rejected.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({"username": "weak", "password": "short", "role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The last administrator cannot be demoted or disabled.
    let (status, _, _) = server
        .request(
            "PATCH",
            &format!("/api/users/{}", admin.user_id),
            Some(json!({"role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _, _) = server
        .request(
            "DELETE",
            &format!("/api/users/{bob_id}"),
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Disabled user can no longer sign in.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/auth/login",
            Some(json!({"username": "bob", "password": "Bob-Password-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn password_change_revokes_other_sessions() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let first = server.login("alice", USER_PASSWORD).await;
    let second = server.login("alice", USER_PASSWORD).await;

    let (status, _, body) = server
        .request(
            "POST",
            "/api/auth/password",
            Some(json!({"currentPassword": USER_PASSWORD, "newPassword": "New-Password-456!"})),
            first.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The current session survives; the other one is revoked.
    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, first.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, second.headers())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn activity_log_records_actions_without_secrets() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let _ = server
        .request(
            "POST",
            "/api/users",
            Some(json!({"username": "carol", "password": "Carol-Password-123!", "role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;

    let (status, _, body) = server
        .request("GET", "/api/logs?page=1&perPage=50", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert!(body["total"].as_i64().unwrap_or(0) >= 2);
    let actions: Vec<&str> = items
        .iter()
        .filter_map(|item| item["action"].as_str())
        .collect();
    assert!(actions.contains(&"user.create"), "actions: {actions:?}");
    let serialized = serde_json::to_string(&body).expect("json");
    assert!(!serialized.contains(ADMIN_PASSWORD));
    assert!(!serialized.contains("Carol-Password-123!"));
}

#[tokio::test]
async fn system_info_and_components_report_real_data() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;

    let (status, _, body) = server
        .request("GET", "/api/system/info", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["product"], "RAST");
    assert_eq!(body["counts"]["admins"], 1);
    assert!(body["host"]["hostname"]
        .as_str()
        .is_some_and(|h| !h.is_empty()));
    assert!(body["storage"]["available"].as_bool().is_some());

    let (status, _, body) = server
        .request("GET", "/api/system/components", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let components = body["components"].as_array().expect("components");
    assert!(components
        .iter()
        .any(|c| c["id"] == "database" && c["status"] == "ok"));
}

#[tokio::test]
async fn backup_roundtrip_through_api() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;

    let (status, _, body) = server
        .request(
            "POST",
            "/api/backups",
            Some(json!({"scope": ["db", "config"], "note": "e2e test"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "backup start failed: {body}");
    let job_id = body["jobId"].as_str().expect("job id").to_string();

    // Wait for the background job.
    let mut job = Value::Null;
    for _ in 0..100 {
        let (_, _, value) = server
            .request("GET", &format!("/api/jobs/{job_id}"), None, admin.headers())
            .await;
        job = value;
        match job["status"].as_str() {
            Some("done") => break,
            Some("failed") | Some("cancelled") => panic!("backup job failed: {job}"),
            _ => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
    assert_eq!(job["status"], "done", "backup job did not finish: {job}");

    let (status, _, list) = server
        .request("GET", "/api/backups", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let items = list["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "backup not listed: {list}");
    let backup_id = items[0]["id"].as_str().expect("backup id").to_string();
    assert!(items[0]["sha256"].as_str().is_some_and(|s| s.len() == 64));

    let (status, _, verify) = server
        .request(
            "POST",
            &format!("/api/backups/{backup_id}/verify"),
            Some(json!({})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{verify}");
    assert_eq!(verify["ok"], true, "verification failed: {verify}");

    let (status, _, guide) = server
        .request(
            "GET",
            &format!("/api/backups/restore-guide?backupId={backup_id}"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(guide["steps"].as_array().is_some_and(|s| s.len() >= 4));

    // Delete removes the row.
    let (status, _, _) = server
        .request(
            "DELETE",
            &format!("/api/backups/{backup_id}"),
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, _, list) = server
        .request("GET", "/api/backups", None, admin.headers())
        .await;
    assert_eq!(list["items"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn setup_is_disabled_after_first_admin() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let (_, _, body) = server
        .request("GET", "/api/bootstrap", None, HeaderMap::new())
        .await;
    assert_eq!(body["setupRequired"], false);
    let (status, _, _) = server
        .request(
            "POST",
            "/api/setup",
            Some(json!({"username": "evil", "password": "Evil-Admin-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn terminal_is_for_administrators_and_off_until_enabled() {
    // No helper at this address: the Terminal reads as off.
    std::env::set_var(
        "RAST_TERMINAL_SOCKET",
        "/nonexistent/rast-terminal-test.sock",
    );
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    for (method, path) in [
        ("GET", "/api/terminal"),
        ("GET", "/api/terminal/ws"),
        ("DELETE", "/api/terminal/sessions/0123456789abcdef"),
        ("POST", "/api/terminal/paths"),
    ] {
        let (status, _, _) = server.request(method, path, None, alice.headers()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path} for a user");
        let (status, _, _) = server.request(method, path, None, HeaderMap::new()).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} signed out"
        );
    }

    let (status, _, body) = server
        .request("GET", "/api/terminal", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], false);
    assert_eq!(body["reason"], "off");
    assert_eq!(body["enableCommand"], "sudo rast terminal enable");
    // (Cross-site WebSockets: `api::terminal::same_origin`, unit tested.)

    // Files pasted or dropped on a terminal are typed as their paths:
    // administrators' shells run on the server, so they get its own paths.
    assert_eq!(
        upload_status(&server, &admin, "/", "notes.txt").await,
        StatusCode::OK
    );
    create_share(&server, &admin, "Team").await;
    assert_eq!(
        upload_status(&server, &admin, "/shared/Team", "a b.txt").await,
        StatusCode::OK
    );
    let paths = json!({"paths": ["/notes.txt", "/shared/Team/a b.txt", "/missing.txt", "/server/etc/hostname"]});
    let (status, _, body) = server
        .request(
            "POST",
            "/api/terminal/paths",
            Some(paths.clone()),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let home = server.state.storage.homes_root.join("admin");
    assert_eq!(
        body["paths"][0],
        home.join("notes.txt").display().to_string()
    );
    let shared = body["paths"][1].as_str().unwrap();
    assert!(
        shared.starts_with(&server.state.storage.shared_root.display().to_string())
            && shared.ends_with("/a b.txt"),
        "{shared}"
    );
    // Missing, and Server folders without the root helper: out of reach.
    assert_eq!(body["paths"][2], Value::Null);
    assert_eq!(body["paths"][3], Value::Null);
    let many = json!({"paths": vec!["/notes.txt"; 65]});
    let (status, _, _) = server
        .request(
            "POST",
            "/api/terminal/paths",
            Some(many),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // An administrator grants Terminal to alice: she gets a sandbox, which
    // needs Docker (not running here).
    let alice_id = server.user_id("alice").await;
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{alice_id}/access-rules"),
            Some(json!({"folderRules": [], "appRules": [{"appId": "terminal", "rule": "allow"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = server
        .request("GET", "/api/terminal", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["mode"], "sandbox");
    assert_eq!(body["available"], false);
    assert_eq!(body["reason"], "docker");
    assert_eq!(body.get("enableCommand"), None);

    // Her sandbox has her home folder only, at /home/alice.
    assert_eq!(
        upload_status(&server, &alice, "/", "hello.txt").await,
        StatusCode::OK
    );
    let (status, _, body) = server
        .request(
            "POST",
            "/api/terminal/paths",
            Some(paths),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["paths"], json!([null, null, null, null]));
    let (status, _, body) = server
        .request(
            "POST",
            "/api/terminal/paths",
            Some(json!({"paths": ["/hello.txt", "/"]})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["paths"],
        json!(["/home/alice/hello.txt", "/home/alice"])
    );
}

#[tokio::test]
async fn metrics_is_not_public() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    // Internal metrics endpoints must never be reachable unauthenticated.
    for path in [
        "/api/monitor/snapshot",
        "/api/monitor/history",
        "/api/monitor/containers",
        "/api/monitor/programs",
        "/api/events",
        "/api/system/components",
    ] {
        let (status, _, _) = server.request("GET", path, None, HeaderMap::new()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} leaked data");
    }
    // What the whole server runs is for administrators.
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let path = "/api/monitor/programs";
    let (status, _, _) = server.request("GET", path, None, alice.headers()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = server.request("GET", path, None, admin.headers()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["available"].is_boolean() && body["items"].is_array(),
        "{body}"
    );
}

#[tokio::test]
async fn tls_reverse_proxy_client_ip_is_trusted_only_from_proxy() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;

    // Trusted peer (127.0.0.1) + CF-Connecting-IP: the audit log records the real IP.
    let mut headers = HeaderMap::new();
    headers.insert("cf-connecting-ip", "203.0.113.50".parse().expect("header"));
    let (status, _, _) = server
        .request(
            "POST",
            "/api/auth/login",
            Some(json!({"username": "admin", "password": ADMIN_PASSWORD})),
            headers,
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let (_, _, body) = server
        .request("GET", "/api/logs?action=auth.login", None, admin.headers())
        .await;
    let ips: Vec<&str> = body["items"]
        .as_array()
        .map(|items| items.iter().filter_map(|i| i["ip"].as_str()).collect())
        .unwrap_or_default();
    assert!(
        ips.contains(&"203.0.113.50"),
        "forwarded client IP not honoured: {ips:?}"
    );
}

/// The log's kinds, problems, the next piece of the list, searches with
/// letters `LIKE` knows, and an export a spreadsheet runs nothing from.
#[tokio::test]
async fn activity_log_filters_and_export() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let entry = |action: &str, result: &str, path: &str, detail: &str| {
        let mut log = rast::audit::AuditLog::new(action).path(path).detail(detail);
        log.result = result.into();
        log
    };
    for log in [
        entry("file.upload", "success", "/a_b.txt", "first"),
        entry("file.upload", "success", "/axb.txt", "second"),
        entry("share.create", "denied", "/shared/x", "100% sure"),
        entry("filet.cut", "success", "", "not a file"),
        entry("db.backup", "done", "", ""),
        entry("file.delete", "failure", "/c.txt", "=1+1"),
    ] {
        rast::audit::record(&server.state.db, log).await;
    }
    let get = |query: &str| {
        let path = format!("/api/logs?{query}");
        let (server, headers) = (&server, admin.headers());
        async move {
            let (status, _, body) = server.request("GET", &path, None, headers).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            body
        }
    };
    let actions = |body: &Value| -> Vec<String> {
        let items = body["items"].as_array().expect("items");
        let action = |item: &Value| item["action"].as_str().unwrap_or_default().to_string();
        items.iter().map(action).collect()
    };
    let files = get("prefix=file.,share.").await;
    assert_eq!(
        actions(&files),
        ["file.delete", "share.create", "file.upload", "file.upload"]
    );
    assert_eq!(files["total"], 4);
    // What cannot begin an action asks for nothing, not for everything.
    assert_eq!(get("prefix=%25").await["total"], 0);
    assert_eq!(
        actions(&get("prefix=file.,share.,db.&result=problem").await),
        ["file.delete", "share.create"]
    );
    let seen = &files["items"][1];
    let after = format!("{}:{}", seen["createdAt"], seen["id"]);
    let next = get(&format!("prefix=file.,share.&before={after}")).await;
    assert_eq!(actions(&next), ["file.upload", "file.upload"]);
    let (status, _, _) = server
        .request("GET", "/api/logs?before=yesterday", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // `_` and `%` are letters like any other.
    assert_eq!(get("q=a_b").await["total"], 1);
    assert_eq!(get("q=100%25").await["total"], 1);

    let (status, _, csv) = server
        .request(
            "GET",
            "/api/logs/export?prefix=file.",
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let csv = csv.as_str().expect("text");
    let mut lines = csv.lines();
    assert_eq!(
        lines.next(),
        Some("time,timestamp,user,action,object_type,object_path,result,detail,ip")
    );
    let first = lines.next().expect("a row");
    assert!(first.starts_with("20") && first.contains("T"), "{first}");
    assert!(
        first.contains(",file.delete,") && first.contains(",'=1+1,"),
        "{first}"
    );
}

#[allow(dead_code)]
fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn state_is_send_sync() {
    assert_send_sync::<AppState>();
    assert_send_sync::<SocketAddr>();
    let _ = db::now_ms();
}

// ---------------------------------------------------------------------------
// Appearance axes + realtime event authorization
// ---------------------------------------------------------------------------

#[tokio::test]
async fn appearance_theme_accent_and_wallpaper_are_independent() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    // Defaults: light mode, Ocean Blue accent, bundled wallpaper.
    let (status, _, body) = server
        .request("GET", "/api/appearance", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["theme"], "light");
    assert_eq!(body["accent"], "ocean");
    assert_eq!(body["wallpaper"]["kind"], "builtin");

    // Change only the accent; theme and wallpaper must be preserved.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"accent": "forest"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accent"], "forest");
    assert_eq!(body["theme"], "light");
    assert_eq!(body["wallpaper"]["builtinId"], "alpine-dawn");

    // Change only the theme; accent stays.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"theme": "dark"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["theme"], "dark");
    assert_eq!(body["accent"], "forest");

    // Change only the wallpaper; both axes stay.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"wallpaper": {"kind": "builtin", "builtinId": "coastal-calm", "overlay": 35}})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["wallpaper"]["builtinId"], "coastal-calm");
    assert_eq!(body["theme"], "dark");
    assert_eq!(body["accent"], "forest");

    // Invalid accent is rejected.
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"accent": "neon"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Another account keeps its own defaults (isolation).
    let (_, _, other) = server
        .request("GET", "/api/appearance", None, admin.headers())
        .await;
    assert_eq!(other["accent"], "ocean");
    assert_eq!(other["theme"], "light");
    assert_eq!(other["wallpaper"]["builtinId"], "alpine-dawn");

    // Reset restores the wallpaper but keeps the chosen theme/accent.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/appearance/reset",
            Some(json!({})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["wallpaper"]["builtinId"], "alpine-dawn");
    assert_eq!(body["theme"], "dark");
    assert_eq!(body["accent"], "forest");
}

#[tokio::test]
async fn concurrent_partial_appearance_updates_keep_every_field() {
    // The tray theme toggle saves only `theme` while an editor in another tab
    // saves only the fields it changed: neither may undo the other's change.
    let server = TestServer::start().await;
    server.create_user("ada", USER_PASSWORD, Role::User).await;
    server.create_user("ben", USER_PASSWORD, Role::User).await;
    let ada = server.login("ada", USER_PASSWORD).await;
    let ben = server.login("ben", USER_PASSWORD).await;

    let rounds = [
        ("dark", "plum", 35),
        ("light", "teal", 10),
        ("system", "amber", 55),
        ("dark", "rose", 0),
    ];
    for (theme, accent, overlay) in rounds {
        let theme_put = server.request(
            "PUT",
            "/api/appearance",
            Some(json!({"theme": theme})),
            ada.headers_with_csrf(),
        );
        let editor_put = server.request(
            "PUT",
            "/api/appearance",
            Some(json!({"accent": accent, "wallpaper": {"builtinId": "desert-dusk", "overlay": overlay}})),
            ada.headers_with_csrf(),
        );
        let ((theme_status, _, _), (editor_status, _, _)) = tokio::join!(theme_put, editor_put);
        assert_eq!(theme_status, StatusCode::OK);
        assert_eq!(editor_status, StatusCode::OK);
        let (_, _, body) = server
            .request("GET", "/api/appearance", None, ada.headers())
            .await;
        assert_eq!(body["theme"], theme, "{body}");
        assert_eq!(body["accent"], accent, "{body}");
        assert_eq!(body["wallpaper"]["builtinId"], "desert-dusk", "{body}");
        assert_eq!(body["wallpaper"]["overlay"], overlay, "{body}");
    }

    // A theme-only save never resets the rest of the account's settings.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"theme": "light"})),
            ada.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["accent"], "rose");
    assert_eq!(body["wallpaper"]["builtinId"], "desert-dusk");
    assert_eq!(body["wallpaper"]["overlay"], 0);

    // Another account is untouched by all of the above.
    let (_, _, other) = server
        .request("GET", "/api/appearance", None, ben.headers())
        .await;
    assert_eq!(other["theme"], "light");
    assert_eq!(other["accent"], "ocean");
    assert_eq!(other["wallpaper"]["builtinId"], "alpine-dawn");
    assert_eq!(other["wallpaper"]["overlay"], 20);
}

#[tokio::test]
async fn realtime_events_are_authorized_and_ordered() {
    use std::time::Duration;

    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server
        .create_user("bob", "Bob-Password-123!", Role::User)
        .await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", "Bob-Password-123!").await;

    // Subscribe an SSE stream for Alice and collect frames for a short window.
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            alice.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let collector = tokio::spawn(collect_sse(
        response.into_body(),
        Duration::from_millis(1600),
    ));
    tokio::time::sleep(Duration::from_millis(150)).await;

    // One event for Bob only, one global event.
    server
        .state
        .events
        .publish_user("test.private", bob.user_id, json!({"secret": "bob-only"}));
    server
        .state
        .events
        .publish("test.broadcast", json!({"hello": "everyone"}));

    let joined = tokio::time::timeout(Duration::from_secs(5), collector)
        .await
        .expect("SSE collector timed out")
        .expect("SSE collector panicked");
    assert!(
        joined.contains("event: hello"),
        "missing hello frame: {joined}"
    );
    assert!(
        joined.contains("test.broadcast"),
        "missing broadcast frame: {joined}"
    );
    assert!(
        !joined.contains("bob-only"),
        "private event leaked to another user: {joined}"
    );

    // Every frame carries a strictly increasing sequence id.
    let seq_ids: Vec<u64> = joined
        .lines()
        .filter(|line| line.starts_with("id: "))
        .filter_map(|line| line.trim_start_matches("id: ").trim().parse::<u64>().ok())
        .collect();
    assert!(seq_ids.len() >= 2, "expected seq ids: {joined}");
    assert!(
        seq_ids.windows(2).all(|pair| pair[0] <= pair[1]),
        "sequence ids are not monotonic: {seq_ids:?}"
    );
}

/// Read an SSE body for a bounded window and return the raw concatenated text.
async fn collect_sse(body: Body, duration: std::time::Duration) -> String {
    use http_body_util::BodyExt;
    use std::time::Instant;

    let deadline = Instant::now() + duration;
    let mut text = String::new();
    tokio::pin!(body);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    text.push_str(&String::from_utf8_lossy(&data));
                }
            }
            Ok(Some(Err(_))) | Ok(None) => break,
            Err(_) => break,
        }
    }
    text
}

#[tokio::test]
async fn domain_mutations_publish_scoped_realtime_events() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let mut rx = server.state.events.subscribe();

    // Appearance changes are user-scoped and carry the new accent.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/appearance",
            Some(json!({"accent": "teal"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    let appearance = events
        .iter()
        .find(|event| event.kind == "appearance.changed")
        .expect("no appearance.changed event");
    assert_eq!(
        appearance.scope,
        rast::events::EventScope::User(alice.user_id),
        "appearance event must be user-scoped"
    );
    assert_eq!(appearance.data["appearance"]["accent"], "teal");
    let alice_audit = events
        .iter()
        .find(|event| event.kind == "audit.created" && event.data["userId"] == alice.user_id)
        .expect("no audit event for alice's appearance change");
    assert_eq!(
        alice_audit.scope,
        rast::events::EventScope::UserAndAdmin(alice.user_id),
        "audit events must be visible to the actor and admins only"
    );

    // User management events are admin-scoped.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({"username": "carol", "password": "Carol-Password-123!", "role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    let user_event = events
        .iter()
        .find(|event| event.kind == "user.changed")
        .expect("no user.changed event");
    assert_eq!(user_event.scope, rast::events::EventScope::Admin);
    assert_eq!(user_event.data["event"], "created");

    // Settings changes are admin-scoped.
    let (status, _, body) = server
        .request(
            "PATCH",
            "/api/settings",
            Some(json!({"siteName": "Realtime Test"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    let settings = events
        .iter()
        .find(|event| event.kind == "settings.changed")
        .expect("no settings.changed event");
    assert_eq!(settings.scope, rast::events::EventScope::Admin);
    assert!(settings.data["keys"]
        .as_array()
        .is_some_and(|keys| !keys.is_empty()));
}

/// Collect every event published within a bounded window.
async fn drain_events(
    rx: &mut tokio::sync::broadcast::Receiver<rast::events::Event>,
    window: std::time::Duration,
) -> Vec<rast::events::Event> {
    let deadline = tokio::time::Instant::now() + window;
    let mut events = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, rx.recv()).await {
            Ok(Ok(event)) => events.push(event),
            Ok(Err(_)) | Err(_) => break,
        }
    }
    events
}

// ---------------------------------------------------------------------------
// User groups & access policy
// ---------------------------------------------------------------------------

async fn create_share(server: &TestServer, admin: &Session, name: &str) -> Value {
    let (status, _, body) = server
        .request(
            "POST",
            "/api/shares",
            Some(json!({"name": name, "description": format!("{name} share")})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "create share {name}: {body}");
    body
}

#[tokio::test]
async fn groups_crud_membership_events_and_delete_retention() {
    use rast::events::EventScope;

    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server
        .create_user("bob", "Bob-Password-123!", Role::User)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", "Bob-Password-123!").await;
    let _projects = create_share(&server, &admin, "Projects").await;

    let mut rx = server.state.events.subscribe();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Editors",
                "description": "Writes into Projects",
                "members": [alice.user_id, bob.user_id],
                "folderRules": [{"shareName": "Projects", "rule": "write"}],
                "appRules": [{"appId": "files", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "create group: {body}");
    let group_id = body["id"].as_i64().expect("group id");
    assert_eq!(body["memberCount"], 2);
    assert_eq!(body["folderRuleCount"], 1);
    assert_eq!(body["appRuleCount"], 1);
    assert_eq!(body["members"][0]["username"], "alice");
    assert_eq!(body["folderRules"][0]["shareName"], "Projects");
    assert_eq!(body["folderRules"][0]["rule"], "write");

    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    let group_event = events
        .iter()
        .find(|event| event.kind == "group.changed")
        .expect("group.changed event");
    assert_eq!(
        group_event.scope,
        EventScope::Admin,
        "group changes are admin-scoped"
    );
    let access_event = events
        .iter()
        .find(|event| event.kind == "access.changed" && event.data["userId"] == alice.user_id)
        .expect("access.changed event for alice");
    assert_eq!(
        access_event.scope,
        EventScope::User(alice.user_id),
        "access changes are user-scoped"
    );

    // Search + list.
    let (status, _, list) = server
        .request(
            "GET",
            "/api/groups?page=1&perPage=10&q=Editor",
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["total"], 1);
    assert_eq!(list["items"][0]["id"], group_id);

    // Rename keeps the stable id and rules.
    let (status, _, renamed) = server
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            Some(json!({
                "name": "Editorial",
                "description": "Renamed group",
                "members": [alice.user_id],
                "folderRules": [{"shareName": "Projects", "rule": "read"}],
                "appRules": [{"appId": "files", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "rename group: {renamed}");
    assert_eq!(renamed["id"], group_id, "group id is stable across rename");
    assert_eq!(renamed["name"], "Editorial");
    assert_eq!(renamed["members"].as_array().unwrap().len(), 1);
    assert_eq!(renamed["folderRules"].as_array().unwrap().len(), 1);

    // Membership endpoints.
    let (status, _, memberships) = server
        .request(
            "GET",
            &format!("/api/users/{}/groups", alice.user_id),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(memberships["groupIds"][0], group_id);
    assert_eq!(memberships["groups"][0]["name"], "Editorial");
    let (status, _, updated) = server
        .request(
            "PUT",
            &format!("/api/users/{}/groups", bob.user_id),
            Some(json!({"groupIds": [group_id]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "set memberships: {updated}");
    assert_eq!(updated["groups"][0]["id"], group_id);
    let (status, _, removed) = server
        .request(
            "PUT",
            &format!("/api/users/{}/groups", bob.user_id),
            Some(json!({"groupIds": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(removed["groups"].as_array().unwrap().len(), 0);

    // Direct user rules.
    let (status, _, direct) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", bob.user_id),
            Some(json!({
                "folderRules": [{"shareName": "Projects", "rule": "none"}],
                "appRules": [{"appId": "backup", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "direct rules: {direct}");
    assert_eq!(direct["folderRules"][0]["rule"], "none");
    assert_eq!(direct["appRules"][0]["appId"], "backup");

    // Invalid policy input is rejected.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            Some(json!({"name": "Broken", "folderRules": [{"shareName": "Projects", "rule": "read-write"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({"name": "Broken", "appRules": [{"appId": "admin", "rule": "allow"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Delete reports the impact and keeps users/shares/files.
    let (status, _, deleted) = server
        .request(
            "DELETE",
            &format!("/api/groups/{group_id}"),
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "delete group: {deleted}");
    assert_eq!(deleted["deleted"], true);
    assert_eq!(deleted["affectedUsers"], 1);
    assert_eq!(deleted["affectedFolderRules"], 1);
    assert_eq!(deleted["affectedAppRules"], 1);
    let (status, _, _) = server
        .request(
            "GET",
            &format!("/api/groups/{group_id}"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, users) = server
        .request("GET", "/api/users?page=1&perPage=10", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(users["total"], 3, "users are retained after group deletion");
    let (status, _, shares) = server
        .request("GET", "/api/shares", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shares.as_array().unwrap().len(), 1);
    assert!(server
        .state
        .config
        .shared_dir()
        .join(
            shares[0]["path"]
                .as_str()
                .unwrap()
                .trim_start_matches("/shared/")
        )
        .is_dir());

    // Audit trail.
    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT action FROM audit_logs WHERE action LIKE 'group.%' OR action LIKE 'user.%'",
    )
    .fetch_all(&server.state.db)
    .await
    .expect("audit rows");
    for expected in [
        "group.create",
        "group.update",
        "group.members_update",
        "group.permissions_update",
        "group.delete",
        "user.groups_update",
        "user.access_update",
    ] {
        assert!(
            actions.iter().any(|action| action == expected),
            "missing audit action {expected}: {actions:?}"
        );
    }
}

/// Fetch the Effective Access explanation for a user as an administrator.
async fn effective_access_for(server: &TestServer, admin: &Session, user_id: i64) -> Value {
    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/users/{user_id}/effective-access"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

#[tokio::test]
async fn effective_access_precedence_and_legacy_fallback() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let _alice = server.login("alice", USER_PASSWORD).await;

    let _projects = create_share(&server, &admin, "Projects").await;
    let finance = create_share(&server, &admin, "Finance").await;
    let _archive = create_share(&server, &admin, "Archive").await;
    let finance_id = finance["id"].as_str().unwrap().to_string();

    // Legacy ACL: alice is a read member of Finance (pre-groups behaviour).
    let (status, _, _) = server
        .request(
            "PATCH",
            &format!("/api/shares/{finance_id}"),
            Some(json!({"members": [{"userId": _alice.user_id, "perms": "read"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let alice_id = _alice.user_id;
    // Viewers: read Projects + explicit deny on Finance. Editors: write Projects.
    let (status, _, viewers) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Viewers",
                "members": [alice_id],
                "folderRules": [
                    {"shareName": "Projects", "rule": "read"},
                    {"shareName": "Finance", "rule": "none"}
                ]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{viewers}");
    let (status, _, editors) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Editors",
                "members": [alice_id],
                "folderRules": [{"shareName": "Projects", "rule": "write"}],
                "appRules": [{"appId": "applications", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{editors}");

    let body = effective_access_for(&server, &admin, alice_id).await;
    let folders = body["folders"].as_array().unwrap();
    let find = |name: &str| {
        folders
            .iter()
            .find(|folder| folder["shareName"] == name)
            .unwrap_or_else(|| panic!("missing folder {name}: {folders:?}"))
    };
    // Strongest grant wins: group read + group write => write.
    let projects_row = find("Projects");
    assert_eq!(projects_row["level"], "write", "{projects_row}");
    let sources = projects_row["sources"].as_array().unwrap();
    assert!(sources.iter().any(|source| source["kind"] == "group"
        && source["groupName"] == "Project Editors"
        && source["rule"] == "write"));
    // Explicit No Access from a group beats the legacy read membership.
    let finance_row = find("Finance");
    assert_eq!(finance_row["level"], "none", "{finance_row}");
    assert!(finance_row["sources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|source| source["rule"] == "none" && source["groupName"] == "Project Viewers"));
    // No rules and no legacy membership on Archive: nothing grants access.
    let archive_row = find("Archive");
    assert_eq!(archive_row["level"], "none");
    assert_eq!(archive_row["fallback"], "none");

    // Direct explicit deny beats a stronger group grant.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{alice_id}/access-rules"),
            Some(json!({"folderRules": [{"shareName": "Projects", "rule": "none"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let body = effective_access_for(&server, &admin, alice_id).await;
    let projects_row = body["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|folder| folder["shareName"] == "Projects")
        .unwrap();
    assert_eq!(projects_row["level"], "none");
    assert!(projects_row["sources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|source| source["kind"] == "direct" && source["rule"] == "none"));

    // A direct read grant does not downgrade a stronger group write grant.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{alice_id}/access-rules"),
            Some(json!({"folderRules": [{"shareName": "Projects", "rule": "read"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let body = effective_access_for(&server, &admin, alice_id).await;
    let projects_row = body["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|folder| folder["shareName"] == "Projects")
        .unwrap();
    assert_eq!(projects_row["level"], "write");

    // Application defaults and group grants.
    let apps = body["apps"].as_array().unwrap();
    let app = |id: &str| {
        apps.iter()
            .find(|entry| entry["appId"] == id)
            .unwrap_or_else(|| panic!("missing app {id}: {apps:?}"))
    };
    assert_eq!(app("files")["allowed"], true);
    assert_eq!(app("applications")["allowed"], true);
    assert_eq!(app("applications")["readOnly"], true);
    assert_eq!(app("backup")["allowed"], false);

    // A direct application denial overrides the group allow.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{alice_id}/access-rules"),
            Some(json!({"appRules": [{"appId": "applications", "rule": "none"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let body = effective_access_for(&server, &admin, alice_id).await;
    let apps = body["apps"].as_array().unwrap();
    let applications = apps
        .iter()
        .find(|entry| entry["appId"] == "applications")
        .unwrap();
    assert_eq!(applications["allowed"], false);
}

/// A database at `<dir>/rast.db` with the migrations up to `last` only.
async fn database_at_schema(dir: &std::path::Path, last: u32) -> sqlx::SqlitePool {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.join("rast.db"))
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = sqlx::SqlitePool::connect_with(options).await.expect("db");
    let old_dir = dir.join("old-migrations");
    std::fs::create_dir_all(&old_dir).expect("old migrations dir");
    for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        if name[..4].parse::<u32>().unwrap() <= last {
            std::fs::copy(&path, old_dir.join(&name)).unwrap();
        }
    }
    sqlx::migrate::Migrator::new(old_dir)
        .await
        .expect("load old migrator")
        .run(&pool)
        .await
        .expect("run old migrations");
    pool
}

/// 0051: an app that has a database keeps it, its MySQL user and the password
/// RAST holds, and its deployments know it; one that had none gets none.
#[tokio::test]
async fn migration_0051_keeps_the_databases_web_apps_have() {
    let dir = tempfile::tempdir().expect("temp dir");
    let pool = database_at_schema(dir.path(), 50).await;
    sqlx::query(
        "INSERT INTO users (id, username, display_name, password_hash, role, active,
             quota_bytes, must_change_password, created_at, updated_at)
         VALUES (1, 'owner', 'owner', 'x', 'admin', 1, 0, 0, 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("user");
    let shop = "0AB2c3d4-9a44-4c55-8f0e-0a1b2c3d4e5f";
    for (id, slug, mysql, database, password) in [
        (shop, "shop", 1, "web_shop", "sealed"),
        // Switched off again: the database stays its own, for later.
        ("b", "blog", 0, "web_blog", "sealed-b"),
        // Switched on, not deployed since.
        ("c", "new", 1, "", ""),
        ("d", "plain", 0, "", ""),
    ] {
        sqlx::query(
            "INSERT INTO sandbox_projects (id, owner_id, name, slug, folder, mysql,
                 mysql_database, mysql_password, created_at, updated_at)
             VALUES (?, 1, ?, ?, '/x', ?, ?, ?, 1, 2)",
        )
        .bind(id)
        .bind(slug)
        .bind(slug)
        .bind(mysql)
        .bind(database)
        .bind(password)
        .execute(&pool)
        .await
        .expect("app");
    }
    for (id, number, mode) in [
        (shop, 1, "static"),
        (shop, 2, "server"),
        ("b", 1, "server"),
        ("c", 1, "server"),
        ("d", 1, "server"),
    ] {
        sqlx::query(
            "INSERT INTO web_app_releases (project_id, number, state, mode, created_by, created_at)
             VALUES (?, ?, 'ready', ?, 'owner', 1)",
        )
        .bind(id)
        .bind(number)
        .bind(mode)
        .execute(&pool)
        .await
        .expect("release");
    }

    rast::db::MIGRATOR.run(&pool).await.expect("upgrade");
    let kept: Vec<(String, String, String, String, String)> = sqlx::query_as(
        "SELECT project_id, server, name, user_name, password FROM web_app_databases ORDER BY name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let row = |id: &str, name: &str, user: &str, password: &str| {
        let text = |one: &str| one.to_string();
        (
            text(id),
            text("account"),
            text(name),
            text(user),
            text(password),
        )
    };
    assert_eq!(
        kept,
        [
            row("b", "web_blog", "web_b", "sealed-b"),
            row(shop, "web_shop", "web_0ab2c3d49a44", "sealed"),
        ]
    );
    let releases: Vec<(String, i64, Option<String>)> = sqlx::query_as(
        "SELECT r.project_id, r.number, d.name FROM web_app_releases r
         LEFT JOIN web_app_databases d ON d.id = r.database_id ORDER BY 1, 2",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    let release =
        |id: &str, number, name: Option<&str>| (id.to_string(), number, name.map(str::to_string));
    assert_eq!(
        releases,
        [
            release(shop, 1, None),
            release(shop, 2, Some("web_shop")),
            release("b", 1, None),
            release("c", 1, None),
            release("d", 1, None),
        ]
    );
    let servers: Vec<(String,)> =
        sqlx::query_as("SELECT DISTINCT mysql_server FROM sandbox_projects")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(servers, [("account".to_string(),)]);

    // An app's databases go with it; a release outlives a database row.
    sqlx::query("DELETE FROM web_app_databases WHERE name = 'web_shop'")
        .execute(&pool)
        .await
        .unwrap();
    let left: Option<i64> = sqlx::query_scalar(
        "SELECT database_id FROM web_app_releases WHERE project_id = ? AND number = 2",
    )
    .bind(shop)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(left, None);
    sqlx::query("DELETE FROM sandbox_projects")
        .execute(&pool)
        .await
        .unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM web_app_databases")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
}

/// 0021: sign-ins to one plan (same kind, address and owner) become
/// accounts of the oldest; chats, agents, limits and usage that named an
/// account name its provider, and usage keeps which account it was.
#[tokio::test]
async fn migration_0021_makes_plan_sign_ins_accounts_of_one_provider() {
    let dir = tempfile::tempdir().expect("temp dir");
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(dir.path().join("rast.db"))
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = sqlx::SqlitePool::connect_with(options).await.expect("db");
    let old_dir = dir.path().join("old-migrations");
    std::fs::create_dir_all(&old_dir).expect("old migrations dir");
    for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/migrations")).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let version: u32 = name[..4].parse().unwrap();
        if version <= 20 {
            std::fs::copy(&path, old_dir.join(&name)).unwrap();
        }
    }
    sqlx::migrate::Migrator::new(old_dir)
        .await
        .expect("load old migrator")
        .run(&pool)
        .await
        .expect("run old migrations");
    for (id, name) in [(1, "owner"), (2, "other")] {
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash, role, active,
                 quota_bytes, must_change_password, created_at, updated_at)
             VALUES (?, ?, ?, 'x', 'admin', 1, 0, 0, 1, 1)",
        )
        .bind(id)
        .bind(name)
        .bind(name)
        .execute(&pool)
        .await
        .expect("user");
    }
    // a and b: one person's two Antigravity sign-ins; c: someone else's;
    // d: an API key provider.
    for (id, kind, owner, sign_in, at) in [
        ("a", "antigravity", Some(1), "sealed-a", 10),
        ("b", "antigravity", Some(1), "sealed-b", 20),
        ("c", "antigravity", Some(2), "sealed-c", 30),
        ("d", "openai", None, "", 40),
    ] {
        sqlx::query(
            "INSERT INTO ai_providers (id, kind, name, owner_id, sign_in, created_at, updated_at)
             VALUES (?, ?, 'P', ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(kind)
        .bind(owner)
        .bind(sign_in)
        .bind(at)
        .bind(at)
        .execute(&pool)
        .await
        .expect("provider");
    }
    sqlx::query(
        "INSERT INTO ai_conversations (id, user_id, provider_id, created_at, updated_at)
         VALUES ('chat', 1, 'b', 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("conversation");
    sqlx::query(
        "INSERT INTO ai_agents (id, name, provider_id, created_at, updated_at)
         VALUES ('agent', 'A', 'b', 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("agent");
    sqlx::query(
        "INSERT INTO ai_limits (subject, providers, updated_at) VALUES ('default', '[\"b\",\"a\",\"d\"]', 1)",
    )
    .execute(&pool)
    .await
    .expect("limit");
    for provider in ["a", "b", "b", "c"] {
        sqlx::query(
            "INSERT INTO ai_usage (user_id, provider_id, model, input_tokens, created_at)
             VALUES (1, ?, 'm', 5, 1)",
        )
        .bind(provider)
        .execute(&pool)
        .await
        .expect("usage");
    }

    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("upgrade migrations");
    let rows: Vec<(String, Option<String>, i64)> =
        sqlx::query_as("SELECT id, pool_id, position FROM ai_providers ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            ("a".into(), None, 0),
            ("b".into(), Some("a".into()), 1),
            ("c".into(), None, 0),
            ("d".into(), None, 0),
        ]
    );
    let chat: String = sqlx::query_scalar("SELECT provider_id FROM ai_conversations")
        .fetch_one(&pool)
        .await
        .unwrap();
    let agent: String = sqlx::query_scalar("SELECT provider_id FROM ai_agents")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!((chat.as_str(), agent.as_str()), ("a", "a"));
    let limit: String = sqlx::query_scalar("SELECT providers FROM ai_limits")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut limit: Vec<String> = serde_json::from_str(&limit).unwrap();
    limit.sort();
    assert_eq!(limit, ["a", "d"]);
    let usage: Vec<(String, String)> =
        sqlx::query_as("SELECT provider_id, account_id FROM ai_usage ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    let pairs: Vec<(&str, &str)> = usage
        .iter()
        .map(|(p, a)| (p.as_str(), a.as_str()))
        .collect();
    assert_eq!(pairs, [("a", "a"), ("a", "b"), ("a", "b"), ("c", "c")]);
    let (rotation, quota, paused): (String, String, i64) =
        sqlx::query_as("SELECT rotation, quota, paused FROM ai_providers WHERE id = 'a'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((rotation.as_str(), quota.as_str(), paused), ("{}", "{}", 0));
}

#[tokio::test]
async fn migration_0004_applies_additively_and_preserves_legacy_access() {
    let dir = tempfile::tempdir().expect("temp dir");
    let db_dir = dir.path().join("data");
    std::fs::create_dir_all(&db_dir).expect("data dir");
    let db_path = db_dir.join("rast.db");
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&db_path)
        .create_if_missing(true)
        .foreign_keys(true);
    let pool = sqlx::SqlitePool::connect_with(options).await.expect("db");

    // Build a v0.1.8 database (migrations 1..3) through the real migrator so
    // the _sqlx_migrations checksums match what the current binary expects.
    let old_dir = dir.path().join("old-migrations");
    std::fs::create_dir_all(&old_dir).expect("old migrations dir");
    for (name, sql) in [
        ("0001_init.sql", include_str!("../migrations/0001_init.sql")),
        (
            "0002_appearance.sql",
            include_str!("../migrations/0002_appearance.sql"),
        ),
        (
            "0003_appearance_accent.sql",
            include_str!("../migrations/0003_appearance_accent.sql"),
        ),
    ] {
        std::fs::write(old_dir.join(name), sql).expect("write migration");
    }
    let old_migrator = sqlx::migrate::Migrator::new(old_dir)
        .await
        .expect("load old migrator");
    old_migrator.run(&pool).await.expect("run old migrations");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("versions");
    assert_eq!(applied, vec![1, 2, 3]);

    // Seed representative pre-upgrade data: a user, a shared folder, a legacy
    // membership and appearance settings.
    sqlx::query(
        "INSERT INTO users (username, display_name, password_hash, role, active,
             quota_bytes, must_change_password, created_at, updated_at)
         VALUES ('legacy', 'Legacy User', 'x', 'user', 1, 0, 0, 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("user");
    let user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'legacy'")
        .fetch_one(&pool)
        .await
        .expect("legacy user id");
    sqlx::query(
        "INSERT INTO shares (id, name, description, container_path, created_by, created_at, updated_at)
         VALUES ('share-legacy', 'Legacy Share', '', 'legacy', NULL, 1, 1)",
    )
    .execute(&pool)
    .await
    .expect("share");
    sqlx::query(
        "INSERT INTO share_members (share_id, user_id, perms) VALUES ('share-legacy', ?, 'write')",
    )
    .bind(user_id)
    .execute(&pool)
    .await
    .expect("member");
    sqlx::query("INSERT INTO user_appearance (user_id, theme, updated_at) VALUES (?, 'dark', 5)")
        .bind(user_id)
        .execute(&pool)
        .await
        .expect("appearance");

    // Upgrade with the current binary's embedded migrations.
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .expect("upgrade migrations");
    let applied: Vec<i64> =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
            .fetch_all(&pool)
            .await
            .expect("versions");
    assert_eq!(
        applied,
        sqlx::migrate!("./migrations")
            .iter()
            .map(|m| m.version)
            .collect::<Vec<i64>>(),
        "0004 and every later migration are applied"
    );
    // Migration 0005 runs on the same upgrade and records rule-mapping stats.
    for (key, expected) in [
        ("migration.0005.orphaned_rules", "0"),
        ("migration.0005.conflicts", "0"),
    ] {
        let value: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
            .bind(key)
            .fetch_one(&pool)
            .await
            .expect("migration 0005 stats");
        assert_eq!(value, expected, "{key}");
    }

    // Existing rows are intact; the new policy is empty and 0006 gives the
    // saved appearance an empty widget list.
    let (theme, widgets, customized, pins): (String, String, i64, String) = sqlx::query_as(
        "SELECT theme, widgets, widgets_customized, taskbar_pins
         FROM user_appearance WHERE user_id = ?",
    )
    .bind(user_id)
    .fetch_one(&pool)
    .await
    .expect("appearance row");
    assert_eq!(theme, "dark");
    assert_eq!(widgets, "[]");
    // Never chose widgets: the desktop offers the default set (0007).
    assert_eq!(customized, 0);
    assert_eq!(pins, r#"["files","monitor","controlpanel"]"#);
    let perms: String = sqlx::query_scalar("SELECT perms FROM share_members WHERE user_id = ?")
        .bind(user_id)
        .fetch_one(&pool)
        .await
        .expect("member row");
    assert_eq!(perms, "write");
    let groups: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM groups")
        .fetch_one(&pool)
        .await
        .expect("groups");
    assert_eq!(groups, 0);

    // Effective access after the upgrade is exactly the legacy ACL.
    let user = rast::auth::AuthUser {
        id: user_id,
        username: "legacy".into(),
        display_name: "Legacy User".into(),
        role: Role::User,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
        visit: None,
    };
    let access = rast::access::folder_access_by_name(&pool, &user, "Legacy Share")
        .await
        .expect("folder access");
    assert_eq!(access.level, Some(rast::storage::Perm::Write));
    assert_eq!(access.fallback.as_deref(), Some("legacy-acl"));

    // Invalid legacy share names are hidden, admins still bypass.
    let admin = rast::auth::AuthUser {
        id: 1,
        username: "admin".into(),
        display_name: "Admin".into(),
        role: Role::Admin,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
        visit: None,
    };
    let admin_access = rast::access::folder_access_by_name(&pool, &admin, "Legacy Share")
        .await
        .expect("admin access");
    assert_eq!(admin_access.level, Some(rast::storage::Perm::Admin));
    pool.close().await;
}

#[tokio::test]
async fn group_folder_and_app_permissions_are_enforced() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server
        .create_user("bob", "Bob-Password-123!", Role::User)
        .await;
    server
        .create_user("carol", "Carol-Password-123!", Role::User)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", "Bob-Password-123!").await;
    let carol = server.login("carol", "Carol-Password-123!").await;

    create_share(&server, &admin, "Projects").await;
    create_share(&server, &admin, "Finance").await;

    // Project Editors: write on Projects, read on Finance (alice).
    let (status, _, editors) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Editors",
                "members": [alice.user_id],
                "folderRules": [
                    {"shareName": "Projects", "rule": "write"},
                    {"shareName": "Finance", "rule": "read"}
                ]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{editors}");
    // Project Viewers: read on Projects (bob).
    let (status, _, viewers) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Viewers",
                "members": [bob.user_id],
                "folderRules": [{"shareName": "Projects", "rule": "read"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{viewers}");
    let viewers_id = viewers["id"].as_i64().expect("viewers id");
    // Analytics Readers: read-only Applications + Backup Center (alice).
    let (status, _, analytics) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Analytics Readers",
                "members": [alice.user_id],
                "appRules": [
                    {"appId": "applications", "rule": "allow"},
                    {"appId": "backup", "rule": "allow"}
                ]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{analytics}");

    // Editor can upload into Projects.
    let (status, bytes) = server
        .request_raw(
            "POST",
            "/api/files/upload?dir=%2Fshared%2FProjects&name=notes.txt",
            b"group-policy-content".to_vec(),
            "text/plain",
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "editor upload: {}",
        String::from_utf8_lossy(&bytes)
    );

    // Viewer can list, search, preview/download.
    let (status, _, listing) = server
        .request(
            "GET",
            "/api/files?path=%2Fshared%2FProjects&page=1&perPage=50",
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "viewer listing: {listing}");
    assert!(
        listing["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["name"] == "notes.txt"),
        "viewer sees the uploaded file: {listing}"
    );
    let (status, download) = server
        .request_raw(
            "GET",
            "/api/files/download?path=%2Fshared%2FProjects%2Fnotes.txt",
            Vec::new(),
            "application/octet-stream",
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(download, b"group-policy-content");
    let (status, _, search) = server
        .request(
            "GET",
            "/api/files/search?path=%2Fshared%2FProjects&q=notes",
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "viewer search: {search}");

    // Viewer cannot mutate.
    for (method, path, body) in [
        (
            "POST",
            "/api/files/rename",
            json!({"path": "/shared/Projects/notes.txt", "newName": "renamed.txt"}),
        ),
        (
            "POST",
            "/api/files/mkdir",
            json!({"path": "/shared/Projects/new"}),
        ),
        (
            "POST",
            "/api/files/delete",
            json!({"paths": ["/shared/Projects/notes.txt"]}),
        ),
    ] {
        let (status, _, denied) = server
            .request(method, path, Some(body), bob.headers_with_csrf())
            .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "viewer must not mutate via {path}: {denied}"
        );
    }
    let (status, _) = server
        .request_raw(
            "POST",
            "/api/files/upload?dir=%2Fshared%2FProjects&name=blocked.txt",
            b"x".to_vec(),
            "text/plain",
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "viewer upload denied");

    // Copy requires write on the destination (viewer only reads both sides).
    let (status, _, copy) = server
        .request(
            "POST",
            "/api/files/copy",
            Some(json!({"paths": ["/shared/Projects/notes.txt"], "destDir": "/shared/Finance"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert!(
        status == StatusCode::FORBIDDEN,
        "editor has read Finance but no write: {status} {copy}"
    );
    // Move requires write on both ends.
    let (status, _, mv) = server
        .request(
            "POST",
            "/api/files/move",
            Some(json!({"paths": ["/shared/Projects/notes.txt"], "destDir": "/shared/Finance"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert!(
        status == StatusCode::FORBIDDEN,
        "move needs write on both sides: {status} {mv}"
    );

    // Carol has no rules: Projects is hidden (roots + direct path 404).
    let (status, _, roots) = server
        .request("GET", "/api/files/roots", None, carol.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !roots
            .as_array()
            .unwrap()
            .iter()
            .any(|root| root["path"] == "/shared/Projects"),
        "hidden share must not be listed: {roots}"
    );
    let (status, _, _) = server
        .request(
            "GET",
            "/api/files?path=%2Fshared%2FProjects&page=1&perPage=50",
            None,
            carol.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "hidden share returns 404");

    // Removing the membership revokes access immediately in the signed-in session.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/groups/{viewers_id}"),
            Some(json!({"name": "Project Viewers", "members": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = server
        .request(
            "GET",
            "/api/files?path=%2Fshared%2FProjects&page=1&perPage=50",
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "revoked membership applies immediately"
    );

    // Group app grants: read-only Application/Backup access.
    let (status, _, apps) = server
        .request("GET", "/api/apps?page=1&perPage=10", None, alice.headers())
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "read-only application grant lists apps: {apps}"
    );
    let (status, _, apps_denied) = server
        .request("GET", "/api/apps?page=1&perPage=10", None, bob.headers())
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "default application access denied: {apps_denied}"
    );
    let (status, _, backups) = server
        .request(
            "GET",
            "/api/backups?page=1&perPage=10",
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "read-only backup grant lists backups: {backups}"
    );
    let (status, _, denied) = server
        .request(
            "POST",
            "/api/apps",
            Some(json!({"name": "probe", "compose": "services: {web: {image: nginx}}"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "read-only group cannot deploy: {denied}"
    );

    // Direct app denial blocks the API surface even though the default allows it.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", bob.user_id),
            Some(json!({"appRules": [{"appId": "files", "rule": "none"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = server
        .request("GET", "/api/files/roots", None, bob.headers())
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "denied File Station blocks the API"
    );

    // SSE filtering: a denied app receives no events for that app.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", carol.user_id),
            Some(json!({"appRules": [{"appId": "monitor", "rule": "none"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            carol.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let seen = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        collect_sse(response.into_body(), std::time::Duration::from_millis(1200)),
    )
    .await
    .expect("sse timeout");
    assert!(seen.contains("event: hello"), "expected hello: {seen}");
    assert!(
        !seen.contains("event: monitor"),
        "denied app must not receive monitor events: {seen}"
    );

    // Allowing the app again re-enables deliveries.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", carol.user_id),
            Some(json!({"appRules": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            carol.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    let seen = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        collect_sse(response.into_body(), std::time::Duration::from_millis(1200)),
    )
    .await
    .expect("sse timeout");
    assert!(
        seen.contains("event: monitor"),
        "restored app receives monitor events: {seen}"
    );
}

// ---------------------------------------------------------------------------
// Audit hardening regressions (v0.2.0 → v0.3.0)
// ---------------------------------------------------------------------------

async fn sse_frames_for(server: &TestServer, session: &Session, window_ms: u64) -> String {
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            session.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    collect_sse(
        response.into_body(),
        std::time::Duration::from_millis(window_ms),
    )
    .await
}

async fn upload_status(
    server: &TestServer,
    session: &Session,
    dir: &str,
    name: &str,
) -> StatusCode {
    let path = format!(
        "/api/files/upload?dir={}&name={}",
        urlencode(dir),
        urlencode(name)
    );
    let (status, _) = server
        .request_raw(
            "POST",
            &path,
            b"fictional content".to_vec(),
            "text/plain",
            session.headers_with_csrf(),
        )
        .await;
    status
}

fn urlencode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// Effective Access (admin view) must agree with what the API actually lets
/// each fictional account do: hidden ⇔ 404, read ⇔ list 200 + upload 403,
/// write ⇔ list 200 + upload 200 — for every (account, folder) pair, including
/// direct-deny conflicts, legacy ACL rows and a demoted share creator (F6).
#[tokio::test]
async fn effective_access_matches_api_decisions_for_every_account() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    for name in ["ada", "ben", "cara", "dina", "erin"] {
        server.create_user(name, USER_PASSWORD, Role::User).await;
    }
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let mut sessions = Vec::new();
    for name in ["ada", "ben", "cara", "dina", "erin"] {
        sessions.push((name, server.login(name, USER_PASSWORD).await));
    }
    let id = |name: &str| {
        sessions
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, s)| s.user_id)
            .unwrap()
    };

    let projects = create_share(&server, &admin, "Projects").await;
    let finance = create_share(&server, &admin, "Finance").await;
    let _archive = create_share(&server, &admin, "Archive").await;
    let finance_id = finance["id"].as_str().unwrap().to_string();
    let projects_id = projects["id"].as_str().unwrap().to_string();

    // Legacy ACL: erin is a write member of Finance (no group rules apply).
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/shares/{finance_id}"),
            Some(json!({"members": [{"userId": id("erin"), "perms": "write"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    for (name, members, folder_rules) in [
        (
            "Project Editors",
            vec![id("ada"), id("dina")],
            json!([{"shareId": projects_id, "rule": "write"}, {"shareName": "Finance", "rule": "read"}]),
        ),
        (
            "Project Viewers",
            vec![id("ben")],
            json!([{"shareName": "Projects", "rule": "read"}, {"shareName": "Finance", "rule": "none"}]),
        ),
    ] {
        let (status, _, body) = server
            .request(
                "POST",
                "/api/groups",
                Some(json!({"name": name, "members": members, "folderRules": folder_rules})),
                admin.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body["folderRules"]
                .as_array()
                .unwrap()
                .iter()
                .all(|rule| rule["shareId"].is_string() && rule["shareName"].is_string()),
            "rules return stable ids and current names: {body}"
        );
    }
    // Dina: direct No Access on Projects overrides her group write grant.
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", id("dina")),
            Some(
                json!({"folderRules": [{"shareName": "Projects", "rule": "none"}], "appRules": []}),
            ),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let mut checked = 0;
    for (name, session) in &sessions {
        let review = effective_access_for(&server, &admin, session.user_id).await;
        assert_eq!(review["foldersAll"], 3, "{review}");
        for folder in review["folders"].as_array().unwrap() {
            let share = folder["shareName"].as_str().unwrap();
            let level = folder["level"].as_str().unwrap();
            let dir = format!("/shared/{share}");
            let (list_status, _, _) = server
                .request(
                    "GET",
                    &format!("/api/files?path={}&page=1&perPage=10", urlencode(&dir)),
                    None,
                    session.headers(),
                )
                .await;
            let upload = upload_status(&server, session, &dir, &format!("{name}.txt")).await;
            match level {
                "none" => {
                    assert_eq!(list_status, StatusCode::NOT_FOUND, "{name} {share}");
                    assert_eq!(upload, StatusCode::NOT_FOUND, "{name} {share}");
                }
                "read" => {
                    assert_eq!(list_status, StatusCode::OK, "{name} {share}");
                    assert_eq!(upload, StatusCode::FORBIDDEN, "{name} {share}");
                }
                "write" | "admin" => {
                    assert_eq!(list_status, StatusCode::OK, "{name} {share}");
                    assert_eq!(upload, StatusCode::OK, "{name} {share}");
                }
                other => panic!("unexpected level {other}"),
            }
            checked += 1;
        }
    }
    assert_eq!(checked, 15, "5 accounts × 3 folders cross-checked");

    // Spot-check the expected decisions and the conflict explanation.
    let dina = effective_access_for(&server, &admin, id("dina")).await;
    let dina_projects = dina["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["shareName"] == "Projects")
        .unwrap()
        .clone();
    assert_eq!(dina_projects["level"], "none");
    assert_eq!(dina_projects["conflict"]["deniedBy"][0]["kind"], "direct");
    assert_eq!(
        dina_projects["conflict"]["overriddenGrants"][0]["groupName"],
        "Project Editors"
    );
    let erin = effective_access_for(&server, &admin, id("erin")).await;
    let erin_finance = erin["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["shareName"] == "Finance")
        .unwrap()
        .clone();
    assert_eq!(erin_finance["level"], "write");
    assert_eq!(erin_finance["fallback"], "legacy-acl");

    // Search, level filter and pagination use the same evaluator.
    let (status, _, page) = server
        .request(
            "GET",
            &format!(
                "/api/users/{}/effective-access?q=proj&level=all&page=1&perPage=1",
                id("ada")
            ),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["foldersTotal"], 1);
    assert_eq!(page["folders"][0]["shareName"], "Projects");
    assert_eq!(page["folders"][0]["level"], "write");
    assert_eq!(
        page["apps"]
            .as_array()
            .unwrap()
            .iter()
            // (A package's app that another test beside this one made known.)
            .filter(|app| app["appId"] != "remote")
            .count(),
        11,
        "apps always complete (Mail is the tenth, Server folders the eleventh)"
    );
    let (_, _, none_only) = server
        .request(
            "GET",
            &format!(
                "/api/users/{}/effective-access?level=none&perPage=2",
                id("ben")
            ),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(
        none_only["foldersTotal"], 2,
        "Finance + Archive: {none_only}"
    );
    assert_eq!(none_only["levelCounts"]["read"], 1);

    // The caller's own view never lists hidden folders.
    let ben = &sessions.iter().find(|(n, _)| *n == "ben").unwrap().1;
    let (status, _, mine) = server
        .request("GET", "/api/access/me", None, ben.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    let names: Vec<&str> = mine["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["shareName"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["Projects"]);
}

/// F6: a former administrator who created a shared folder must not keep an
/// implicit owner grant after demotion (v0.1.8 never had one).
#[tokio::test]
async fn demoted_share_creator_has_no_implicit_access() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server
        .create_user("frank", USER_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let frank = server.login("frank", USER_PASSWORD).await;
    let _share = create_share(&server, &frank, "Frank Projects").await;

    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/users/{}", frank.user_id),
            Some(json!({"role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let frank = server.login("frank", USER_PASSWORD).await;
    let (status, _, _) = server
        .request(
            "GET",
            "/api/files?path=%2Fshared%2FFrank%20Projects&page=1&perPage=10",
            None,
            frank.headers(),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "demoted creator keeps no access"
    );
    let review = effective_access_for(&server, &admin, frank.user_id).await;
    assert_eq!(review["folders"][0]["level"], "none", "{review}");
    assert_ne!(review["folders"][0]["fallback"], "owner");
}

/// F12/F13 support endpoints: searchable member pages (incl. deactivated
/// members) and a deletion impact computed with the real evaluator.
#[tokio::test]
async fn group_members_page_and_deletion_impact() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let mut ids = Vec::new();
    for index in 0..30 {
        let name = format!("member{index:02}");
        server.create_user(&name, USER_PASSWORD, Role::User).await;
        ids.push(
            users::find_by_username(&server.state.db, &name)
                .await
                .unwrap()
                .unwrap()
                .id,
        );
    }
    create_share(&server, &admin, "Projects").await;
    let (status, _, group) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Project Editors",
                "members": ids,
                "folderRules": [{"shareName": "Projects", "rule": "write"}],
                "appRules": [{"appId": "backup", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let group_id = group["id"].as_i64().unwrap();
    // Deactivate one member: it stays listed (flagged) for review/removal.
    let (status, _, _) = server
        .request(
            "PATCH",
            &format!("/api/users/{}", ids[3]),
            Some(json!({"active": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, page1) = server
        .request(
            "GET",
            &format!("/api/groups/{group_id}/members?page=1&perPage=25"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page1}");
    assert_eq!(page1["total"], 30);
    assert_eq!(page1["inactiveTotal"], 1);
    assert_eq!(page1["items"].as_array().unwrap().len(), 25);
    let (_, _, page2) = server
        .request(
            "GET",
            &format!("/api/groups/{group_id}/members?page=2&perPage=25"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(page2["items"].as_array().unwrap().len(), 5);
    let inactive: Vec<&Value> = page1["items"]
        .as_array()
        .unwrap()
        .iter()
        .chain(page2["items"].as_array().unwrap().iter())
        .filter(|m| m["active"] == false)
        .collect();
    assert_eq!(inactive.len(), 1);
    assert_eq!(inactive[0]["username"], "member03");
    let (_, _, search) = server
        .request(
            "GET",
            &format!("/api/groups/{group_id}/members?q=r0"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(search["total"], 10, "two-character search works: {search}");

    // Account search: short queries and the active filter.
    let (_, _, active_users) = server
        .request(
            "GET",
            "/api/users?q=member0&active=active&perPage=100",
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(
        active_users["total"], 9,
        "member00..09 minus the disabled one"
    );

    let (status, _, impact) = server
        .request(
            "GET",
            &format!("/api/groups/{group_id}/impact"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{impact}");
    assert_eq!(impact["members"], 30);
    assert_eq!(impact["folderRules"], 1);
    assert_eq!(impact["appRules"], 1);
    let first = &impact["users"][0];
    let changes = first["changes"].as_array().unwrap();
    assert!(changes.iter().any(|c| c["kind"] == "folder"
        && c["resource"] == "Projects"
        && c["before"] == "write"
        && c["after"] == "none"));
    assert!(changes.iter().any(|c| c["kind"] == "app"
        && c["resourceId"] == "backup"
        && c["before"] == "read-only"
        && c["after"] == "none"));
    // The preview never changes anything.
    let still: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM group_members WHERE group_id = ?")
        .bind(group_id)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(still, 30, "impact preview is read-only");
}

/// F9: a pending forced password change is enforced by the server, not only
/// by the UI dialog.
#[tokio::test]
async fn forced_password_change_is_enforced_server_side() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("gwen", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let gwen = server.login("gwen", USER_PASSWORD).await;
    let (status, _, body) = server
        .request(
            "POST",
            &format!("/api/users/{}/password", gwen.user_id),
            Some(json!({"password": "Temporary-Password-1!", "mustChangePassword": true})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let gwen = server.login("gwen", "Temporary-Password-1!").await;

    let (status, _, me) = server
        .request("GET", "/api/auth/me", None, gwen.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(me["user"]["mustChangePassword"], true);
    let (status, _, body) = server
        .request(
            "GET",
            "/api/files?path=%2F&page=1&perPage=5",
            None,
            gwen.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .contains("password change required"));

    let (status, _, body) = server
        .request(
            "POST",
            "/api/auth/password",
            Some(json!({"currentPassword": "Temporary-Password-1!", "newPassword": "Gwen-New-Password-9!"})),
            gwen.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, _) = server
        .request(
            "GET",
            "/api/files?path=%2F&page=1&perPage=5",
            None,
            gwen.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "access restored after the change");
}

/// F8 + live revocation: monitor samples delivered over SSE carry container
/// inventory only for accounts allowed to use Applications, and a grant or
/// revocation applies to the next sample on an already-open stream.
#[tokio::test]
async fn sse_monitor_container_inventory_follows_current_access() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("hana", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let hana = server.login("hana", USER_PASSWORD).await;
    let sample = json!({
        "ts": 1,
        "containers": [{"id": "c0ffee", "name": "fictional-db", "cpuPercent": 1.0}],
        "components": []
    });

    // Open Hana's stream and read it frame by frame, waiting for specific
    // frames instead of sleeping (deterministic under a loaded test runner).
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            hana.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    let mut buffer = String::new();
    async fn next_frame_matching(
        body: &mut Body,
        buffer: &mut String,
        predicate: impl Fn(&str) -> bool,
    ) -> String {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            while let Some(end) = buffer.find("\n\n") {
                let frame = buffer[..end].to_string();
                buffer.drain(..end + 2);
                if predicate(&frame) {
                    return frame;
                }
            }
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for an SSE frame");
            match tokio::time::timeout(remaining, body.frame()).await {
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        buffer.push_str(&String::from_utf8_lossy(&data));
                    }
                }
                other => panic!("SSE stream ended early: {:?}", other.is_ok()),
            }
        }
    }
    let is_sample = |frame: &str| {
        frame.contains("event: monitor")
            && (frame.contains("\"ts\":1}") || frame.contains("\"ts\":1,"))
    };
    // The hello frame proves the subscription exists before publishing.
    next_frame_matching(&mut body, &mut buffer, |f| f.contains("event: hello")).await;

    // Restricted: no inventory.
    server.state.events.publish("monitor", sample.clone());
    let restricted = next_frame_matching(&mut body, &mut buffer, is_sample).await;
    assert!(
        !restricted.contains("fictional-db"),
        "restricted sample leaked inventory: {restricted}"
    );
    assert!(restricted.contains("containersRestricted"));

    // Grant Applications while the stream is open; the next sample includes it.
    let (status, _, response_body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", hana.user_id),
            Some(json!({"folderRules": [], "appRules": [{"appId": "applications", "rule": "allow"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{response_body}");
    next_frame_matching(&mut body, &mut buffer, |f| {
        f.contains("event: access.changed")
    })
    .await;
    server.state.events.publish("monitor", sample.clone());
    let granted = next_frame_matching(&mut body, &mut buffer, is_sample).await;
    assert!(
        granted.contains("fictional-db"),
        "grant applies to the next sample: {granted}"
    );
    drop(body);

    // Admin streams are never redacted.
    let admin_frames = sse_frames_for(&server, &admin, 300).await;
    assert!(!admin_frames.contains("containersRestricted"));
}

/// Two GPUs in the monitor's cache, as the GPU task would leave them.
fn store_fixture_gpus(server: &TestServer) {
    use rast::monitor::gpu::{GpuView, Needs, State, Vendor};
    let mut intel = GpuView::new(
        "gpu0".into(),
        "0000:00:02.0",
        Vendor::Intel,
        "UHD Graphics 630".into(),
    );
    intel.state = State::Awake;
    intel.load_percent = Some(4.1);
    intel.clock_mhz = Some(350);
    intel.needs = Some(Needs::HelperRestart);
    intel.message = Some("restart rast-terminal.service to read NVIDIA and Intel load".into());
    let mut nvidia = GpuView::new(
        "gpu1".into(),
        "0000:01:00.0",
        Vendor::Nvidia,
        "GeForce GTX 1660 Ti".into(),
    );
    nvidia.state = State::Asleep;
    nvidia.memory_total_bytes = Some(6_442_450_944);
    let gpu = server.state.monitor.gpu();
    gpu.store(vec![intel.clone(), nvidia.clone()], 1000);
    gpu.store(vec![intel, nvidia], 6000);
}

/// `metric=gpu` follows the Resource Monitor's access: every account with it
/// reads the history, an account without it is refused, and labels follow
/// the role.
#[tokio::test]
async fn monitor_gpu_history_is_for_monitor_users() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("hana", USER_PASSWORD, Role::User).await;
    server.create_user("ivan", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let hana = server.login("hana", USER_PASSWORD).await;
    let ivan = server.login("ivan", USER_PASSWORD).await;
    let path = "/api/monitor/history?metric=gpu&points=60";

    // No GPU: 200 and nothing available.
    let (status, _, body) = server.request("GET", path, None, hana.headers()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["metric"], "gpu");
    assert_eq!(body["available"], false);
    assert_eq!(body["devices"], json!([]));

    store_fixture_gpus(&server);
    let (status, _, body) = server.request("GET", path, None, admin.headers()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], true);
    assert_eq!(body["devices"][1]["label"], "GeForce GTX 1660 Ti");
    assert_eq!(body["devices"][0]["points"].as_array().unwrap().len(), 2);
    assert_eq!(body["devices"][0]["points"][1]["value"], 4.1);
    assert_eq!(body["devices"][1]["points"][1]["state"], "asleep");

    // Other accounts get vendor labels, and no model anywhere.
    let (status, _, body) = server.request("GET", path, None, hana.headers()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["devices"][0]["label"], "Intel GPU");
    assert_eq!(body["devices"][1]["label"], "NVIDIA GPU");
    assert!(!body.to_string().contains("GeForce"), "{body}");

    // One GPU, by id.
    let (status, _, body) = server
        .request(
            "GET",
            "/api/monitor/history?metric=gpu&device=gpu1&points=1",
            None,
            hana.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["device"], "gpu1");
    assert_eq!(body["vendor"], "nvidia");
    assert_eq!(body["label"], "NVIDIA GPU");
    assert_eq!(body["points"].as_array().unwrap().len(), 1);
    let (status, _, body) = server
        .request(
            "GET",
            "/api/monitor/history?metric=gpu&device=gpu9",
            None,
            hana.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], false);
    assert_eq!(body["points"], json!([]));

    // Malformed devices and `device` with another metric: 400.
    for bad in [
        "/api/monitor/history?metric=gpu&device=gpu",
        "/api/monitor/history?metric=gpu&device=gpu123",
        "/api/monitor/history?metric=gpu&device=..%2Fetc",
        "/api/monitor/history?metric=cpu&device=gpu0",
    ] {
        let (status, _, body) = server.request("GET", bad, None, hana.headers()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }

    // An account without the Resource Monitor is refused.
    let (status, _, _) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", ivan.user_id),
            Some(json!({"appRules": [{"appId": "monitor", "rule": "none"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = server.request("GET", path, None, ivan.headers()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// The monitor stream carries the GPUs for everyone with Resource Monitor
/// access; the PCI address, the model and the helper's message reach
/// administrators only, in the hello sample and in each `monitor` event.
#[tokio::test]
async fn sse_monitor_gpu_identity_follows_the_role() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("hana", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let hana = server.login("hana", USER_PASSWORD).await;
    store_fixture_gpus(&server);
    // `latest` carries the GPUs: the hello sample reads it.
    let snapshot = server.state.monitor.sample().await;
    assert_eq!(snapshot["gpus"].as_array().unwrap().len(), 2);

    let hana_stream = open_sse(&server, &hana).await;
    let admin_stream = open_sse(&server, &admin).await;
    server.state.events.publish("monitor", snapshot.clone());
    let window = std::time::Duration::from_millis(700);
    let hana_text = collect_sse(hana_stream, window).await;
    let admin_text = collect_sse(admin_stream, window).await;

    // At least two monitor frames each: the hello sample and the published
    // one (the maintenance timer may add its own; each is redacted alike).
    assert!(
        hana_text.matches("event: monitor").count() >= 2,
        "{hana_text}"
    );
    assert!(
        admin_text.matches("event: monitor").count() >= 2,
        "{admin_text}"
    );
    for leaked in [
        "0000:01:00.0",
        "0000:00:02.0",
        "GeForce",
        "UHD Graphics",
        "rast-terminal",
        "helper-restart",
    ] {
        assert!(
            !hana_text.contains(leaked),
            "{leaked} reached an ordinary account: {hana_text}"
        );
    }
    assert!(hana_text.contains("NVIDIA GPU"));
    assert!(hana_text.contains("Intel GPU"));
    assert!(hana_text.contains("\"loadPercent\":4.1"), "values stay");
    assert!(hana_text.contains("\"clockMhz\":350"));
    for shown in [
        "0000:01:00.0",
        "GeForce GTX 1660 Ti",
        "UHD Graphics 630",
        "helper-restart",
        "restart rast-terminal.service",
    ] {
        assert!(admin_text.contains(shown), "{shown} missing for admin");
    }
}

// ---------------------------------------------------------------------------
// Desktop reliability: shared-folder updates across accounts
// ---------------------------------------------------------------------------

/// Open `/api/events` for a session and return the streaming body; events
/// published after this call are buffered and can be read later.
async fn open_sse(server: &TestServer, session: &Session) -> Body {
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            session.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    response.into_body()
}

/// `file.changed` frames (parsed JSON payloads) found in raw SSE text.
fn file_changed_frames(raw: &str) -> Vec<Value> {
    raw.split("\n\n")
        .filter(|frame| frame.lines().any(|line| line == "event: file.changed"))
        .filter_map(|frame| {
            let data: String = frame
                .lines()
                .filter_map(|line| line.strip_prefix("data: "))
                .collect();
            serde_json::from_str(&data).ok()
        })
        .collect()
}

async fn chunked_upload(server: &TestServer, session: &Session, dir: &str, name: &str) -> Value {
    let data = b"fictional chunked minutes".to_vec();
    let (status, _, init) = server
        .request(
            "POST",
            "/api/files/upload/init",
            Some(json!({"dir": dir, "name": name, "size": data.len()})),
            session.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "init: {init}");
    let upload_id = init["uploadId"].as_str().expect("upload id").to_string();
    let (status, body) = server
        .request_raw(
            "POST",
            &format!("/api/files/upload/chunk?uploadId={upload_id}&offset=0"),
            data,
            "application/octet-stream",
            session.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let (status, _, entry) = server
        .request(
            "POST",
            &format!("/api/files/upload/complete?uploadId={upload_id}"),
            None,
            session.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "complete: {entry}");
    entry
}

/// The reported workflow: a regular account with write access uploads into
/// `Projects`; an administrator who can open the folder under the existing
/// policy (admin bypass, no membership) must receive the update on the open
/// stream — for plain and chunked uploads — while an account without access
/// receives nothing, and the payload carries no audience list or the actor's
/// permission flags.
#[tokio::test]
async fn shared_folder_uploads_reach_authorized_admins_over_sse() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("ada", USER_PASSWORD, Role::User).await;
    server.create_user("ben", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let ada = server.login("ada", USER_PASSWORD).await;
    let ben = server.login("ben", USER_PASSWORD).await;
    let share = create_share(&server, &admin, "Projects").await;
    let share_id = share["id"].as_str().expect("share id").to_string();
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", ada.user_id),
            Some(json!({"folderRules": [{"shareId": share_id, "shareName": "Projects", "rule": "write"}], "appRules": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let admin_stream = open_sse(&server, &admin).await;
    let ben_stream = open_sse(&server, &ben).await;
    let ada_stream = open_sse(&server, &ada).await;

    assert_eq!(
        upload_status(&server, &ada, "/shared/Projects", "plain-notes.txt").await,
        StatusCode::OK
    );
    let entry = chunked_upload(&server, &ada, "/shared/Projects", "chunked-notes.txt").await;
    assert_eq!(entry["path"], "/shared/Projects/chunked-notes.txt");

    let window = std::time::Duration::from_millis(700);
    let (admin_raw, ben_raw, ada_raw) = tokio::join!(
        collect_sse(admin_stream, window),
        collect_sse(ben_stream, window),
        collect_sse(ada_stream, window),
    );
    for (who, raw) in [("admin", &admin_raw), ("ada", &ada_raw)] {
        let frames = file_changed_frames(raw);
        for name in ["plain-notes.txt", "chunked-notes.txt"] {
            let path = format!("/shared/Projects/{name}");
            let frame = frames
                .iter()
                .find(|frame| frame["path"] == path.as_str() && frame["source"] == "api")
                .unwrap_or_else(|| panic!("{who} did not receive {path}: {raw}"));
            assert_eq!(frame["paths"], json!(["/shared/Projects"]));
            assert_eq!(frame["shareId"], share_id.as_str());
            assert_eq!(frame["userId"], ada.user_id);
            assert!(
                frame.get("userIds").is_none(),
                "audience list leaked: {frame}"
            );
            assert!(
                frame["entry"].get("writable").is_none(),
                "actor flags leaked: {frame}"
            );
        }
    }
    assert!(
        file_changed_frames(&ben_raw).is_empty() && !ben_raw.contains("Projects"),
        "an account without access must not receive folder updates: {ben_raw}"
    );

    // A revocation applies to the very next event on an already-open stream.
    let ada_stream = open_sse(&server, &ada).await;
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", ada.user_id),
            Some(json!({"folderRules": [{"shareId": share_id, "rule": "none"}], "appRules": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let admin_stream = open_sse(&server, &admin).await;
    assert_eq!(
        upload_status(&server, &admin, "/shared/Projects", "after-revoke.txt").await,
        StatusCode::OK
    );
    let (admin_raw, ada_raw) = tokio::join!(
        collect_sse(admin_stream, window),
        collect_sse(ada_stream, window)
    );
    assert!(file_changed_frames(&admin_raw)
        .iter()
        .any(|frame| frame["path"] == "/shared/Projects/after-revoke.txt"));
    assert!(
        !ada_raw.contains("after-revoke.txt"),
        "a revoked account must not receive later folder updates: {ada_raw}"
    );
}

/// A stream opened after the server began shutting down ends immediately,
/// and open streams end on shutdown (restarts are not held by browsers).
#[tokio::test]
async fn event_streams_end_when_the_server_shuts_down() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let body = open_sse(&server, &admin).await;
    server.state.events.begin_shutdown();
    let started = std::time::Instant::now();
    let raw = collect_sse(body, std::time::Duration::from_secs(5)).await;
    assert!(raw.contains("event: hello"), "{raw}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "stream must end promptly on shutdown"
    );
}

/// The rule editors list every application, and a rule whose app was
/// uninstalled never blocks saving the group or account that has it.
#[tokio::test]
async fn app_rule_catalogue_is_complete_and_rules_of_removed_apps_still_save() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    let (status, _, _) = server
        .request("GET", "/api/access/apps", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "administrators only");

    let catalogue = || async {
        let (status, _, body) = server
            .request("GET", "/api/access/apps", None, admin.headers())
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["items"].as_array().expect("items").clone()
    };
    let items = catalogue().await;
    let find = |items: &[Value], id: &str| {
        items
            .iter()
            .find(|item| item["appId"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("{id} is missing"))
    };
    for id in rast::access::app_ids() {
        let item = find(&items, &id);
        assert!(!item["label"].as_str().unwrap().is_empty(), "{id}");
        assert!(!item["description"].as_str().unwrap().is_empty(), "{id}");
    }
    assert_eq!(find(&items, "controlpanel")["alwaysAllowed"], true);
    assert!(items.iter().all(|item| item["appId"] != "studio"));
    assert_eq!(find(&items, "mail")["defaultAllowed"], true);
    assert_eq!(find(&items, "applications")["allowReadOnly"], true);
    assert_eq!(find(&items, "terminal")["allowReadOnly"], false);
    // RAST AI comes from App Center and starts uninstalled.
    assert_eq!(find(&items, "agent")["appCenter"], true);
    assert_eq!(find(&items, "agent")["installed"], false);

    let (status, _, group) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({"name": "Writers", "appRules": [{"appId": "backup", "rule": "none"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let group_id = group["id"].as_i64().unwrap();

    // The rules an uninstalled App Center app leaves behind.
    sqlx::query(
        "INSERT INTO group_app_rules (group_id, app_id, rule) VALUES (?, 'gone-app', 'none')",
    )
    .bind(group_id)
    .execute(&server.state.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO user_app_rules (user_id, app_id, rule, updated_at) VALUES (?, 'gone-app', 'allow', 1)")
        .bind(alice.user_id)
        .execute(&server.state.db)
        .await
        .unwrap();
    let gone = find(&catalogue().await, "gone-app");
    assert_eq!(gone["installed"], false);
    assert_eq!(gone["label"], "gone-app");

    // An editor sends every rule back.
    let put_group = |rules: Value| {
        let admin = &admin;
        let server = &server;
        async move {
            server
                .request(
                    "PUT",
                    &format!("/api/groups/{group_id}"),
                    Some(json!({"name": "Writers", "appRules": rules})),
                    admin.headers_with_csrf(),
                )
                .await
        }
    };
    let (status, _, saved) = put_group(json!([
        {"appId": "backup", "rule": "none"},
        {"appId": "gone-app", "rule": "none"}
    ]))
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["appRules"].as_array().unwrap().len(), 2, "{saved}");
    let (status, _, saved) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", alice.user_id),
            Some(json!({"appRules": [{"appId": "gone-app", "rule": "allow"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");

    // Cleared, it is gone; a new rule for an app nobody knows is refused.
    let (status, _, saved) = put_group(json!([{"appId": "backup", "rule": "none"}])).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (status, _, refused) = put_group(json!([{"appId": "gone-app", "rule": "allow"}])).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
}

#[tokio::test]
async fn create_user_saves_groups_rules_and_options_with_the_account() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let projects = create_share(&server, &admin, "Projects").await;
    let _finance = create_share(&server, &admin, "Finance").await;
    let projects_id = projects["id"].as_str().expect("share id").to_string();
    let (status, _, group) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "Designers",
                "folderRules": [{"shareName": "Projects", "rule": "read"}],
                "appRules": [{"appId": "backup", "rule": "allow"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let group_id = group["id"].as_i64().unwrap();

    let user_count = |server: &TestServer| {
        let pool = server.state.db.clone();
        async move {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users")
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let before = user_count(&server).await;

    // Any invalid selection rejects the request before an account exists.
    for (case, extra) in [
        ("unknown group", json!({"groupIds": [group_id, 987_654]})),
        (
            "unknown share",
            json!({"folderRules": [{"shareName": "Missing", "rule": "read"}]}),
        ),
        (
            "bad folder rule",
            json!({"folderRules": [{"shareId": projects_id, "rule": "everything"}]}),
        ),
        (
            "unknown application",
            json!({"appRules": [{"appId": "rootshell", "rule": "allow"}]}),
        ),
        (
            "bad application rule",
            json!({"appRules": [{"appId": "files", "rule": "write"}]}),
        ),
    ] {
        let mut body = json!({"username": "erin", "password": "Erin-Password-123!"});
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        let (status, _, response) = server
            .request("POST", "/api/users", Some(body), admin.headers_with_csrf())
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {response}");
        assert_eq!(user_count(&server).await, before, "{case} created a user");
        assert!(!server.state.config.home_for("erin").exists(), "{case}");
    }

    let (status, _, created) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({
                "username": "erin",
                "displayName": "Erin Example",
                "password": "Erin-Password-123!",
                "role": "user",
                "quotaBytes": 5 * 1024 * 1024 * 1024_i64,
                "mustChangePassword": true,
                "groupIds": [group_id, group_id],
                "folderRules": [
                    {"shareId": projects_id, "rule": "write"},
                    {"shareName": "Finance", "rule": "none"}
                ],
                "appRules": [
                    {"appId": "monitor", "rule": "none"},
                    {"appId": "files", "rule": "inherit"}
                ]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let erin_id = created["id"].as_i64().unwrap();
    assert_eq!(created["mustChangePassword"], true);
    assert_eq!(created["active"], true);
    assert_eq!(created["displayName"], "Erin Example");

    let (_, _, membership) = server
        .request(
            "GET",
            &format!("/api/users/{erin_id}/groups"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(membership["groupIds"], json!([group_id]), "{membership}");

    let (_, _, rules) = server
        .request(
            "GET",
            &format!("/api/users/{erin_id}/access-rules"),
            None,
            admin.headers(),
        )
        .await;
    assert_eq!(
        rules["folderRules"],
        json!([
            {"shareId": rules["folderRules"][0]["shareId"], "shareName": "Finance", "rule": "none"},
            {"shareId": projects_id, "shareName": "Projects", "rule": "write"}
        ]),
        "{rules}"
    );
    assert_eq!(
        rules["appRules"],
        json!([{"appId": "monitor", "rule": "none"}]),
        "inherit rules are not stored: {rules}"
    );

    // The new account's effective access combines the group and its own rules.
    let access = effective_access_for(&server, &admin, erin_id).await;
    let folder = |name: &str| {
        access["folders"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["shareName"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("missing {name}: {access}"))
    };
    assert_eq!(folder("Projects")["level"], "write");
    assert_eq!(folder("Finance")["level"], "none");
    let app = |id: &str| {
        access["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["appId"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("missing app {id}: {access}"))
    };
    assert_eq!(app("monitor")["allowed"], false);
    assert_eq!(app("backup")["allowed"], true, "granted by the group");

    // The forced password change applies at the first sign-in.
    let erin = server.login("erin", "Erin-Password-123!").await;
    let (status, _, _) = server
        .request("GET", "/api/shares", None, erin.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "password change comes first");

    let detail: String = sqlx::query_scalar(
        "SELECT detail FROM audit_logs WHERE action = 'user.create' AND object_id = ?",
    )
    .bind(erin_id.to_string())
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    assert!(detail.contains("mustChangePassword=true"), "{detail}");
    assert!(detail.contains("groups=[Designers]"), "{detail}");
    assert!(detail.contains("Projects=write"), "{detail}");
    assert!(detail.contains("app:monitor=none"), "{detail}");

    // An account can be created disabled; it cannot sign in until enabled.
    let (status, _, dormant) = server
        .request(
            "POST",
            "/api/users",
            Some(json!({"username": "dormant", "password": "Dormant-Pass-123!", "active": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{dormant}");
    assert_eq!(dormant["active"], false);
    let (status, _, _) = server
        .request(
            "POST",
            "/api/auth/login",
            Some(json!({"username": "dormant", "password": "Dormant-Pass-123!"})),
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn desktop_sessions_follow_the_account_and_stay_private() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    // Nothing saved yet.
    let (status, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["session"], Value::Null);

    let session = json!({
        "version": 1,
        "windows": [
            {"key": "w-a", "appId": "files", "params": {"path": "/Documents"},
             "rect": {"x": 40, "y": 30, "w": 900, "h": 600}, "state": "normal", "minimized": false},
            {"key": "w-b", "appId": "monitor", "rect": null, "state": "maximized", "minimized": true}
        ],
        "focused": "w-a",
        "stage": {"w": 1920, "h": 1022}
    });
    // A write needs the CSRF token like every other change.
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(session.clone()),
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut rx = server.state.events.subscribe();
    let mut from_page = alice.headers_with_csrf();
    from_page.insert("x-rast-desktop", "p-tab1".parse().unwrap());
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(session.clone()),
            from_page.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = body["updatedAt"].as_i64().expect("a version");

    // The account's other open pages are told at once (live sync), with the
    // page that saved, so that page ignores its own save.
    let events = drain_events(&mut rx, std::time::Duration::from_millis(300)).await;
    let saved = events
        .iter()
        .find(|event| event.kind == "desktop.session")
        .expect("no desktop.session event");
    assert_eq!(
        saved.scope,
        rast::events::EventScope::User(alice.user_id),
        "only the owner's pages see where its windows are"
    );
    assert_eq!(saved.data["origin"], "p-tab1");
    assert_eq!(saved.data["updatedAt"], first);
    assert_eq!(saved.data["session"]["windows"][0]["key"], "w-a");
    // Every save is newer than the one before, even within a millisecond.
    let mut last = first;
    for _ in 0..3 {
        let (_, _, body) = server
            .request(
                "PUT",
                "/api/desktop/session",
                Some(session.clone()),
                alice.headers_with_csrf(),
            )
            .await;
        let next = body["updatedAt"].as_i64().expect("a version");
        assert!(next > last, "{next} after {last}");
        last = next;
    }
    let events = drain_events(&mut rx, std::time::Duration::from_millis(300)).await;
    let anonymous = events
        .iter()
        .filter(|event| event.kind == "desktop.session")
        .collect::<Vec<_>>();
    assert_eq!(anonymous.len(), 3);
    assert!(anonymous.iter().all(|event| event.data["origin"].is_null()));

    // Another browser of the same account (a new sign-in) gets it back.
    let alice_elsewhere = server.login("alice", USER_PASSWORD).await;
    let (_, _, body) = server
        .request(
            "GET",
            "/api/desktop/session",
            None,
            alice_elsewhere.headers(),
        )
        .await;
    assert_eq!(
        body["session"]["windows"][0]["params"]["path"],
        "/Documents"
    );
    assert_eq!(body["session"]["windows"][1]["state"], "maximized");
    assert_eq!(body["session"]["windows"][1]["minimized"], true);
    assert_eq!(body["session"]["focused"], "w-a");

    // What is inside a window comes back too: scroll positions, typed text.
    let mut with_view = session.clone();
    with_view["windows"][0]["view"] = json!({
        "scroll": [{"path": "div.app>div.fs-table-wrap", "x": 0, "y": 960, "ratio": 0.6, "width": 868}],
        "fields": [{"field": "input|Search this folder…|0", "value": "draft"}]
    });
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(with_view.clone()),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    let view = &body["session"]["windows"][0]["view"];
    assert_eq!(view["fields"], with_view["windows"][0]["view"]["fields"]);
    assert_eq!(view["scroll"][0]["path"], "div.app>div.fs-table-wrap");
    assert_eq!(view["scroll"][0]["y"].as_f64(), Some(960.0));
    assert_eq!(view["scroll"][0]["ratio"].as_f64(), Some(0.6));
    assert_eq!(view["scroll"][0]["width"].as_f64(), Some(868.0));
    assert!(body["session"]["windows"][1].get("view").is_none());
    // Dialogs open in a window, with what was typed in them.
    let mut with_dialog = with_view.clone();
    with_dialog["windows"][0]["dialogs"] = json!([{
        "name": "new-folder",
        "params": {"folder": "/Documents"},
        "view": {"fields": [{"field": "input|New folder|0", "value": "Reports"}]}
    }]);
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(with_dialog.clone()),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    assert_eq!(
        body["session"]["windows"][0]["dialogs"],
        with_dialog["windows"][0]["dialogs"]
    );
    // The desktop's own dialogs ("Sign out?").
    let mut signing_out = with_dialog.clone();
    signing_out["dialogs"] = json!([{"name": "sign-out"}]);
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(signing_out.clone()),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    assert_eq!(body["session"]["dialogs"], json!([{"name": "sign-out"}]));
    let mut bad_dialog = with_dialog.clone();
    bad_dialog["windows"][0]["dialogs"][0]["name"] = json!("new folder!");
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(bad_dialog),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let mut bad_view = with_view.clone();
    bad_view["windows"][0]["view"]["scroll"][0]["ratio"] = json!(3);
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(bad_view),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Other accounts, administrators included, only ever see their own.
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, admin.headers())
        .await;
    assert_eq!(body["session"], Value::Null);

    // Invalid sessions are refused and leave the saved one alone.
    for bad in [
        json!({"version": 1, "windows": [], "focused": "w-x"}),
        json!({"version": 1, "windows": [
            {"key": "w-a", "appId": "files", "rect": {"x": 0, "y": 0, "w": 0, "h": 10}, "state": "normal"}
        ]}),
        json!({"version": 1, "windows": [
            {"key": "w-a", "appId": "files", "state": "normal"},
            {"key": "w-a", "appId": "logs", "state": "normal"}
        ]}),
    ] {
        let (status, _, body) = server
            .request(
                "PUT",
                "/api/desktop/session",
                Some(bad),
                alice.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    }
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(json!({"version": 1, "windows": [], "secret": "x"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert!(status.is_client_error());
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    assert_eq!(body["session"]["windows"].as_array().map(Vec::len), Some(2));

    // Deleting the account deletes its session.
    let alice_id = server.user_id("alice").await;
    sqlx::query("DELETE FROM users WHERE id = ?")
        .bind(alice_id)
        .execute(&server.state.db)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM desktop_sessions")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// A page of an account, connected with the account's other pages.
struct LivePage {
    socket: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
}

impl LivePage {
    /// The server on a port of its own: a WebSocket needs a real connection.
    async fn listen(server: &TestServer) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = server.app.clone();
        tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
        });
        address
    }

    /// Open the connection and say who it is; the answer to that.
    async fn open(
        address: SocketAddr,
        session: &Session,
        origin: &str,
        start: Value,
    ) -> Result<(Self, Value), StatusCode> {
        use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Error};
        let mut request = format!("ws://{address}/api/desktop/live")
            .into_client_request()
            .unwrap();
        for (name, value) in session.headers().iter() {
            request.headers_mut().insert(name.clone(), value.clone());
        }
        request
            .headers_mut()
            .insert(header::ORIGIN, origin.parse().unwrap());
        let stream = tokio::net::TcpStream::connect(address).await.unwrap();
        match tokio_tungstenite::client_async(request, stream).await {
            Ok((socket, _)) => {
                let mut page = Self { socket };
                page.say(start).await;
                let answer = page.hears().await.expect("an answer");
                Ok((page, answer))
            }
            Err(Error::Http(answer)) => Err(answer.status()),
            Err(error) => panic!("{error}"),
        }
    }

    async fn join(address: SocketAddr, session: &Session, id: &str) -> (Self, Value) {
        let start = json!({"t": "start", "csrf": session.csrf, "page": id, "device": "Linux", "visible": true});
        let (page, hello) = Self::open(address, session, "https://rast.test", start)
            .await
            .expect("connected");
        assert_eq!(hello["t"], "hello", "{hello}");
        (page, hello)
    }

    async fn say(&mut self, word: Value) {
        use futures::SinkExt;
        use tokio_tungstenite::tungstenite::Message;
        self.socket
            .send(Message::Text(word.to_string().into()))
            .await
            .expect("sent");
    }

    /// The next message (`None`: the connection ended).
    async fn hears(&mut self) -> Option<Value> {
        use futures::StreamExt;
        use tokio_tungstenite::tungstenite::Message;
        loop {
            let next = tokio::time::timeout(std::time::Duration::from_secs(5), self.socket.next())
                .await
                .expect("something within five seconds");
            match next {
                Some(Ok(Message::Text(text))) => {
                    return Some(serde_json::from_str(text.as_str()).unwrap())
                }
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
                Some(Ok(_)) => {}
            }
        }
    }

    /// The next message named `t`; others before it are passed over.
    async fn until(&mut self, t: &str) -> Value {
        loop {
            let message = self.hears().await.expect("still connected");
            if message["t"] == t {
                return message;
            }
        }
    }
}

#[tokio::test]
async fn pages_open_at_the_same_time_work_on_one_desktop() {
    let server = TestServer::start().await;
    for name in ["alice", "bob"] {
        server.create_user(name, USER_PASSWORD, Role::User).await;
    }
    let one = server.login("alice", USER_PASSWORD).await;
    let two = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;
    let address = LivePage::listen(&server).await;

    // Only RAST's own page connects, and only with its token.
    let start = |csrf: &str| json!({"t": "start", "csrf": csrf, "page": "p-x", "visible": true});
    let foreign = LivePage::open(address, &one, "https://evil.test", start(&one.csrf)).await;
    assert_eq!(foreign.err(), Some(StatusCode::FORBIDDEN));
    let (_, answer) = LivePage::open(address, &one, "https://rast.test", start(&two.csrf))
        .await
        .unwrap();
    assert_eq!(answer, json!({"t": "bye", "why": "session"}));
    assert_eq!(server.state.together.connected(one.user_id), 0);

    let (mut first, hello) = LivePage::join(address, &one, "p-one").await;
    assert_eq!(hello["people"].as_array().unwrap().len(), 1);
    assert_eq!(hello["v"], Value::Null, "nothing saved yet");
    let (mut second, hello) = LivePage::join(address, &two, "p-two").await;
    let (a, b) = (hello["people"][0]["p"].clone(), hello["you"].clone());
    assert_eq!(first.until("who").await["who"]["p"], b);
    // Another account is in a room of its own.
    let (mut other, hello) = LivePage::join(address, &bob, "p-bob").await;
    assert_eq!(hello["people"].as_array().unwrap().len(), 1);

    // A window opened on one page is there on the other at once.
    first
        .say(json!({"t": "set", "id": 1, "changes": {
            "windows": [{"key": "w-a", "appId": "files", "params": {"path": "/Documents"},
                         "place": {"rect": {"x": 40, "y": 30, "w": 900, "h": 600}, "state": "normal"}}],
            "order": ["w-a"], "focused": "w-a"}}))
        .await;
    let ok = first.until("ok").await;
    assert_eq!((&ok["id"], &ok["b"]), (&json!(1), &Value::Null));
    let set = second.until("set").await;
    assert_eq!((&set["p"], &set["v"]), (&a, &ok["v"]));
    assert_eq!(set["changes"]["windows"][0]["params"]["path"], "/Documents");

    // Both work at the same moment: nothing of either is lost.
    first
        .say(
            json!({"t": "set", "id": 2, "changes": {"windows": [{"key": "w-a",
            "place": {"rect": {"x": 300, "y": 30, "w": 900, "h": 600}, "state": "normal"}}]}}),
        )
        .await;
    second
        .say(json!({"t": "set", "id": 1, "changes": {
            "windows": [{"key": "w-b", "appId": "logs", "place": {"state": "maximized"}}],
            "order": ["w-a", "w-b"]}}))
        .await;
    let (_, ok) = (first.until("ok").await, second.until("ok").await);
    let (status, _, body) = server
        .request("GET", "/api/desktop/session", None, one.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    let windows = body["session"]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 2, "{body}");
    assert_eq!(windows[0]["rect"]["x"].as_f64(), Some(300.0));
    assert_eq!(windows[1]["appId"], "logs");
    assert!(body["updatedAt"].as_i64() >= ok["v"].as_i64());

    // Pointers, a window on its way, words typed: passed on as they come.
    second
        .say(json!({"t": "at", "at": {"w": "w-a", "i": [10, 20, 900, 560], "d": true}}))
        .await;
    let at = first.until("at").await;
    assert_eq!((&at["p"], &at["at"]["i"][1]), (&b, &json!(20.0)));
    second.say(json!({"t": "grab", "w": "w-a"})).await;
    second
        .say(json!({"t": "move", "w": "w-a", "r": [320, 40, 900, 600]}))
        .await;
    assert_eq!(first.until("grab").await["w"], "w-a");
    assert_eq!(first.until("move").await["r"][0], json!(320.0));
    first.say(json!({"t": "grab", "w": "w-a"})).await;
    assert_eq!(first.until("held").await["p"], b);
    second
        .say(json!({"t": "text", "k": "w-a/input|Search|0", "edits": [{"at": 0, "ins": "tax"}], "start": ""}))
        .await;
    let text = first.until("text").await;
    let typed = json!([{"at": 0, "ins": "tax"}]);
    assert_eq!((&text["edits"], &text["v"]), (&typed, &json!(1)));
    // Numbers no text has are answered with the text as it is.
    second
        .say(json!({"t": "text", "n": 7, "k": "w-a/input|Search|0", "b": 1, "edits": [{"at": u64::MAX, "del": 2}]}))
        .await;
    let whole = second.until("whole").await;
    assert_eq!((&whole["text"], &whole["n"]), (&json!("tax"), &json!(7)));
    // What is not valid is refused, and says what counts.
    second
        .say(json!({"t": "set", "id": 9, "changes": {"windows": [{"key": "w-a", "place": {"state": "snapped"}}]}}))
        .await;
    let no = second.until("no").await;
    assert_eq!(no["id"], 9);
    assert_eq!(no["session"]["windows"][0]["rect"]["x"], json!(300.0));

    // Written soon, and what a page saves over HTTP reaches the others too.
    let in_database = || async {
        sqlx::query_scalar::<_, String>("SELECT state FROM desktop_sessions WHERE user_id = ?")
            .bind(one.user_id)
            .fetch_optional(&server.state.db)
            .await
            .unwrap()
            .unwrap_or_default()
    };
    let mut written = String::new();
    for _ in 0..50 {
        written = in_database().await;
        if written.contains("w-b") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(written.contains("w-b"), "{written}");
    let mut from_page = one.headers_with_csrf();
    from_page.insert("x-rast-desktop", "p-three".parse().unwrap());
    let change = json!({"base": 5, "changes": {"closed": ["w-b"]}});
    let (status, _, _) = server
        .request(
            "POST",
            "/api/desktop/session/changes",
            Some(change.clone()),
            one.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the token is needed");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/desktop/session/changes",
            Some(change),
            from_page.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["session"]["windows"].as_array().unwrap().len(),
        1,
        "the page was behind: it gets the whole"
    );
    let version = body["updatedAt"].clone();
    let set = second.until("set").await;
    assert_eq!(set["changes"], json!({"closed": ["w-b"]}));
    assert_eq!((&set["v"], &set["page"]), (&version, &json!("p-three")));
    assert!(!in_database().await.contains("w-b"));
    let (_, _, body) = server
        .request(
            "POST",
            "/api/desktop/session/changes",
            Some(json!({"base": version, "changes": {"focused": null}})),
            from_page,
        )
        .await;
    assert!(body.get("session").is_none(), "nothing it does not know");
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(json!({"version": 1, "windows": []})),
            two.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let all = first.until("all").await;
    assert_eq!(all["v"], body["updatedAt"]);
    assert_eq!(all["session"]["windows"], json!([]));

    // Nothing of this reached the other account.
    other.say(json!({"t": "all"})).await;
    assert_eq!(other.hears().await.unwrap()["t"], "all");

    // Signing out ends that page's connection; the others see it leave.
    let (status, _, _) = server
        .request("POST", "/api/auth/logout", None, two.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::OK);
    while second.hears().await.is_some() {}
    assert_eq!(first.until("gone").await["p"], b);
    assert_eq!(server.state.together.connected(one.user_id), 1);
}

#[tokio::test]
async fn a_live_desktop_is_written_later_when_the_database_would_not() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let address = LivePage::listen(&server).await;
    let (mut page, _) = LivePage::join(address, &alice, "p-one").await;
    let run = |statement: &'static str| sqlx::query(statement).execute(&server.state.db);
    run("CREATE TRIGGER full BEFORE INSERT ON desktop_sessions
         BEGIN SELECT RAISE(ABORT, 'the disk is full'); END")
    .await
    .unwrap();
    page.say(
        json!({"t": "set", "id": 1, "changes": {"windows": [{"key": "w-a", "appId": "files",
        "place": {"state": "maximized"}}], "order": ["w-a"]}}),
    )
    .await;
    page.until("ok").await;
    // Nobody is connected any more when it could not be written.
    drop(page);
    let written = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM desktop_sessions")
            .fetch_one(&server.state.db)
            .await
            .unwrap()
    };
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(written().await, 0);
    assert_eq!(server.state.together.connected(alice.user_id), 0);
    let (_, _, body) = server
        .request("GET", "/api/desktop/session", None, alice.headers())
        .await;
    assert_eq!(body["session"]["windows"][0]["key"], "w-a", "still here");
    run("DROP TRIGGER full").await.unwrap();
    for _ in 0..80 {
        if written().await == 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(written().await, 1);
}

/// Access decisions are cached per process; two servers in one process (as
/// in these tests) each have their own accounts with the same ids, and one
/// server's grant must never answer for the other.
#[tokio::test]
async fn access_decisions_are_not_shared_between_servers() {
    let granted = TestServer::start().await;
    let other = TestServer::start().await;
    for server in [&granted, &other] {
        server
            .create_user("admin", ADMIN_PASSWORD, Role::Admin)
            .await;
        server.create_user("alice", USER_PASSWORD, Role::User).await;
    }
    let id = granted.user_id("alice").await;
    assert_eq!(id, other.user_id("alice").await, "same account id on both");
    sqlx::query("INSERT INTO user_app_rules (user_id, app_id, rule) VALUES (?, 'backup', 'allow')")
        .bind(id)
        .execute(&granted.state.db)
        .await
        .unwrap();
    rast::access::bump_generation();

    let alice = granted.login("alice", USER_PASSWORD).await;
    let (status, _, body) = granted
        .request("GET", "/api/backups", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The decision above is cached; the other server's alice has no grant.
    let alice = other.login("alice", USER_PASSWORD).await;
    let (status, _, _) = other
        .request("GET", "/api/backups", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn host_api_reads_and_writes_files_as_they_are() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let id = server.user_id("alice").await;
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let call = |method: &str, uri: String, body: Body| {
        let host = host.clone();
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .expect("request");
        async move {
            let response = host.oneshot(request).await.expect("response");
            let status = response.status();
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            (status, bytes.to_vec())
        }
    };
    // Bytes that are not text, written and read back as they are.
    let bytes: Vec<u8> = (0..=255u8).cycle().take(70_000).collect();
    let (status, answer) = call(
        "PUT",
        format!("/v1/files/bytes?userId={id}&path=%2Fdocs%2Fa.bin"),
        Body::from(bytes.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    let (status, _) = call(
        "POST",
        "/v1/files/mkdir".into(),
        Body::from(json!({"userId": id, "path": "/docs"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, answer) = call(
        "PUT",
        format!("/v1/files/bytes?userId={id}&path=%2Fdocs%2Fa.bin"),
        Body::from(bytes.clone()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer)
    );
    let written: Value = serde_json::from_slice(&answer).unwrap();
    assert_eq!(written["existed"], false);
    assert_eq!(written["entry"]["path"], "/docs/a.bin");
    let (status, read) = call(
        "POST",
        "/v1/files/bytes".into(),
        Body::from(json!({"userId": id, "path": "/docs/a.bin"}).to_string()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(read, bytes);
    let (status, answer) = call(
        "PUT",
        format!("/v1/files/bytes?userId={id}&path=%2Fdocs%2Fa.bin"),
        Body::from(vec![1u8, 2, 3]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&answer).unwrap()["existed"],
        true
    );
    let (_, read) = call(
        "POST",
        "/v1/files/bytes".into(),
        Body::from(json!({"userId": id, "path": "/docs/a.bin"}).to_string()),
    )
    .await;
    assert_eq!(read, vec![1u8, 2, 3]);
    // Outside the account's files: refused.
    let (status, _) = call(
        "POST",
        "/v1/files/bytes".into(),
        Body::from(json!({"userId": id, "path": "/../etc/passwd"}).to_string()),
    )
    .await;
    assert!(status.is_client_error(), "{status}");

    assert_eq!(
        rast::apphost::host_api::local_url("0.0.0.0:8720".parse().unwrap()),
        "http://127.0.0.1:8720"
    );
    assert_eq!(
        rast::apphost::host_api::local_url("[::]:9000".parse().unwrap()),
        "http://[::1]:9000"
    );
    assert_eq!(
        rast::apphost::host_api::local_url("127.0.0.1:18748".parse().unwrap()),
        "http://127.0.0.1:18748"
    );
}

#[tokio::test]
async fn window_sessions_show_one_window_and_end() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let id = server.user_id("alice").await;
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let app = agent_app(&server).await;
    allow_agent(&server, id).await;
    force_consent(&server, id, "agent", "files").await;
    let call = |method: &str, uri: String| {
        let host = host.clone();
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .extension(app.clone())
            .body(Body::empty())
            .expect("request");
        async move {
            let response = host.oneshot(request).await.expect("response");
            let status = response.status();
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    let (status, made) = open_window(&server, &app, id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let session_id = made["sessionId"].as_str().expect("session id").to_string();
    let cookie = format!(
        "{}={}",
        made["cookie"].as_str().expect("cookie name"),
        made["token"].as_str().expect("token")
    );
    let mut window = HeaderMap::new();
    window.insert(header::COOKIE, cookie.parse().unwrap());

    // It signs the window in as the account, and says it is a window's.
    let (status, _, me) = server
        .request("GET", "/api/auth/me", None, window.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["user"]["id"], id);
    assert_eq!(me["window"], true);
    // The person's own sessions are not.
    let alice = server.login("alice", USER_PASSWORD).await;
    let (_, _, mine) = server
        .request("GET", "/api/auth/me", None, alice.headers())
        .await;
    assert!(mine.get("window").is_none(), "{mine}");

    // The window changes things from RAST's own address on the server.
    let mut changing = window.clone();
    changing.insert(
        "x-csrf-token",
        me["csrfToken"].as_str().unwrap().parse().unwrap(),
    );
    let local = rast::apphost::host_api::local_url(server.state.config.bind);
    changing.insert(header::ORIGIN, local.parse().unwrap());
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/from-window"})),
            changing,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Its end ends only window sessions: the person's own stays.
    let own: String = sqlx::query_scalar("SELECT id FROM sessions WHERE user_id = ? AND id != ?")
        .bind(id)
        .bind(&session_id)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    let (status, closed) = call("DELETE", format!("/v1/users/{id}/window-sessions/{own}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(closed["closed"], false);
    let (status, closed) = call(
        "DELETE",
        format!("/v1/users/{id}/window-sessions/{session_id}"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(closed["closed"], true);
    let (status, _, _) = server.request("GET", "/api/auth/me", None, window).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK);

    // A turned-off account gets none.
    sqlx::query("UPDATE users SET active = 0 WHERE id = ?")
        .bind(id)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, _) = open_window(&server, &app, id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn host_api_4_keeps_commands_by_run_id() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let id = server.user_id("alice").await;
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    // The command routes answer RAST AI only.
    let agent = agent_app(&server).await;
    let call = |method: &str, uri: &str, body: Value| {
        let host = host.clone();
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .extension(agent.clone())
            .body(Body::from(body.to_string()))
            .expect("request");
        async move {
            let response = host.oneshot(request).await.expect("response");
            let status = response.status();
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    // Run ids are checked before the helper is asked.
    for (path, body) in [
        (
            "/v1/terminal/run",
            json!({"userId": id, "command": "true", "timeoutSecs": 5, "runId": "a b"}),
        ),
        (
            "/v1/sandbox/run",
            json!({"userId": id, "command": "true", "timeoutSecs": 5, "runId": ""}),
        ),
        (
            "/v1/terminal/run-result",
            json!({"userId": id, "runId": "x".repeat(65), "waitSecs": 0}),
        ),
        (
            "/v1/sandbox/run-result",
            json!({"userId": id, "runId": "a/b", "waitSecs": 0}),
        ),
    ] {
        let (status, answer) = call("POST", path, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {answer}");
    }
}

/// The command and session routes answer RAST AI (app `agent` of package
/// `ai-agent`) only. The administrator rule for `/v1/terminal/*` is deferred
/// (docs/PACKAGE-USERS.md §11), so an ordinary account passes the grant too.
#[tokio::test]
async fn host_api_privileged_routes_are_for_granted_apps() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.user_id("admin").await;
    let alice = server.user_id("alice").await;
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let call = |app: &std::sync::Arc<rast::apphost::App>, method: &str, uri: &str, body: Value| {
        let host = host.clone();
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::CONTENT_TYPE, "application/json")
            .extension(app.clone())
            .body(Body::from(body.to_string()))
            .expect("request");
        async move {
            let response = host.oneshot(request).await.expect("response");
            let status = response.status();
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    let spec = |id: &str| -> rast::packages::manifest::AppSpec {
        serde_json::from_value(json!({"id": id, "window": {"entry": "index.js", "sdk": 1}}))
            .unwrap()
    };
    let dir = |id: &str| server.state.config.data_dir.join("apps").join(id);
    let granted = agent_app(&server).await;
    // Others: another app, an app that takes RAST AI's id from another
    // package, and RAST AI's package under another app id.
    let others = [
        rast::apphost::App::for_tests("rastweb", spec("rastweb"), dir("rastweb")),
        rast::apphost::App::for_tests("agent", spec("agent"), dir("agent")),
        rast::apphost::App::for_tests_in_package(
            "agent",
            "agent-lookalike",
            spec("agent"),
            dir("agent"),
        ),
        rast::apphost::App::for_tests_in_package(
            "assistant",
            "ai-agent",
            spec("assistant"),
            dir("assistant"),
        ),
    ];
    let routes = |user: i64| {
        [
            ("GET", "/v1/terminal/status".to_string(), json!({})),
            (
                "POST",
                "/v1/terminal/run".to_string(),
                json!({"userId": user, "command": "true", "timeoutSecs": 5}),
            ),
            (
                "POST",
                "/v1/terminal/run-result".to_string(),
                json!({"userId": user, "runId": "abc", "waitSecs": 0}),
            ),
            ("GET", format!("/v1/sandbox/{user}"), json!({})),
            (
                "POST",
                "/v1/sandbox/run".to_string(),
                json!({"userId": user, "command": "true", "timeoutSecs": 5}),
            ),
            (
                "POST",
                "/v1/sandbox/run-result".to_string(),
                json!({"userId": user, "runId": "abc", "waitSecs": 0}),
            ),
            (
                "POST",
                format!("/v1/users/{user}/window-sessions"),
                json!({"app": "files"}),
            ),
            (
                "DELETE",
                format!("/v1/users/{user}/window-sessions/abc"),
                json!({}),
            ),
        ]
    };

    // Every other app: 403 `not_granted` on every one of them, for an
    // administrator's account too; nothing ran.
    for app in &others {
        for (method, uri, body) in routes(admin) {
            let (status, answer) = call(app, method, &uri, body).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{} {uri}: {answer}",
                app.app_id
            );
            assert_eq!(
                answer["error"]["code"], "not_granted",
                "{} {uri}: {answer}",
                app.app_id
            );
        }
    }
    assert_eq!(window_session_count(&server).await, 0);

    // RAST AI passes the grant for an ordinary account and an
    // administrator alike (the helper decides after: 409 or 503 here, never
    // a 403). The administrator rule waits for narrow routes for RAST AI's
    // fixed jobs (docs/PACKAGE-USERS.md §11).
    for user in [alice, admin] {
        let (status, answer) = call(
            &granted,
            "POST",
            "/v1/terminal/run-result",
            json!({"userId": user, "runId": "abc", "waitSecs": 0}),
        )
        .await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{answer}");
    }
    // A turned-off account is refused.
    server
        .create_user("retired", ADMIN_PASSWORD, Role::Admin)
        .await;
    let retired = server.user_id("retired").await;
    sqlx::query("UPDATE users SET active = 0 WHERE id = ?")
        .bind(retired)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, answer) = call(
        &granted,
        "POST",
        "/v1/terminal/run-result",
        json!({"userId": retired, "runId": "abc", "waitSecs": 0}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");

    // The sandbox routes keep their own per-account check, not the
    // administrator rule: an ordinary account asks and is told (Docker is
    // off here, so it has no sandbox).
    let (status, answer) = call(&granted, "GET", &format!("/v1/sandbox/{alice}"), json!({})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["allowed"], false);
    let (status, answer) = call(
        &granted,
        "POST",
        "/v1/sandbox/run",
        json!({"userId": alice, "command": "true", "timeoutSecs": 5}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_ne!(answer["error"]["code"], "not_granted", "{answer}");

    // Routes that are not privileged stay open to every app.
    let (status, answer) = call(&others[0], "GET", "/v1/info", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

/// A group's shared workspace: one switch gives its members a shared folder
/// they read and write, first in File Station, told to apps through the
/// host API; turning it off keeps the folder and its files.
#[tokio::test]
async fn group_shared_workspace_gives_members_one_folder() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server
        .create_user("bob", "Bob-Password-123!", Role::User)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", "Bob-Password-123!").await;
    let _other = create_share(&server, &admin, "Archive").await;
    let roots = |session: &Session| {
        let headers = session.headers();
        let server = &server;
        async move {
            let (status, _, body) = server
                .request("GET", "/api/files/roots", None, headers)
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            body.as_array().cloned().unwrap()
        }
    };

    // On when the group is made: the folder is made, members write in it.
    let (status, _, group) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({"name": "DEVELOPER", "members": [alice.user_id], "sharedWorkspace": true})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    let group_id = group["id"].as_i64().unwrap();
    assert_eq!(group["workspace"]["path"], "/shared/DEVELOPER");
    assert_eq!(group["workspace"]["shareName"], "DEVELOPER");
    let share_id = group["workspace"]["shareId"].as_str().unwrap().to_string();
    assert_eq!(group["folderRules"][0]["shareName"], "DEVELOPER");
    assert_eq!(group["folderRules"][0]["rule"], "write");
    let mine = roots(&alice).await;
    assert_eq!(
        mine[0]["name"], "DEVELOPER",
        "first in File Station: {mine:?}"
    );
    assert_eq!(mine[0]["group"], "DEVELOPER");
    assert_eq!(mine[0]["perms"], "write");
    assert_eq!(mine[1]["kind"], "home");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/shared/DEVELOPER/src"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "a member writes there: {body}");
    assert!(
        !roots(&bob).await.iter().any(|r| r["name"] == "DEVELOPER"),
        "others see none of it"
    );
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let answer = {
        let request = Request::builder()
            .method("GET")
            .uri("/v1/groups")
            .body(Body::empty())
            .unwrap();
        let response = host.clone().oneshot(request).await.unwrap();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice::<Value>(&bytes).unwrap()
    };
    assert_eq!(
        answer["groups"][0]["workspace"], "/shared/DEVELOPER",
        "{answer}"
    );

    // Its folder stays Read & Write for members whatever the rules say.
    let (status, _, group) = server
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            Some(json!({"name": "DEVELOPER", "members": [alice.user_id], "folderRules": []})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    assert_eq!(group["workspace"]["shareId"], share_id.as_str());
    assert_eq!(group["folderRules"][0]["rule"], "write");

    // Off: the space closes, the folder and its files stay.
    let (status, _, group) = server
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            Some(json!({"name": "DEVELOPER", "members": [alice.user_id], "folderRules": [{"shareName": "DEVELOPER", "rule": "write"}], "sharedWorkspace": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    assert_eq!(group["workspace"], Value::Null);
    let mine = roots(&alice).await;
    assert_eq!(mine[0]["kind"], "home");
    assert!(mine
        .iter()
        .any(|r| r["name"] == "DEVELOPER" && r.get("group").is_none()));
    let (status, _, body) = server
        .request(
            "GET",
            "/api/files/stat?path=%2Fshared%2FDEVELOPER%2Fsrc",
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "its files stay: {body}");

    // On again: the same folder.
    let (_, _, group) = server
        .request(
            "PUT",
            &format!("/api/groups/{group_id}"),
            Some(json!({"name": "DEVELOPER", "members": [alice.user_id], "sharedWorkspace": true})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(group["workspace"]["shareId"], share_id.as_str());

    // A group named like a shared folder takes that folder.
    let (status, _, group) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({"name": "archive", "members": [bob.user_id], "sharedWorkspace": true})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{group}");
    assert_eq!(group["workspace"]["shareName"], "Archive");
    // A name no folder can have is refused before anything is saved.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({"name": "..", "sharedWorkspace": true})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, _, list) = server
        .request("GET", "/api/groups?perPage=50", None, admin.headers())
        .await;
    assert_eq!(list["total"], 2, "{list}");
}

/// Control Panel's hardware report: administrators only; Rescan needs the
/// CSRF token and is audited. No helper at this address: the report still
/// lists the hardware and says how to turn the helper on.
#[tokio::test]
async fn hardware_is_for_administrators_and_rescan_needs_csrf() {
    // No helper at this address (as in the Terminal test).
    std::env::set_var(
        "RAST_TERMINAL_SOCKET",
        "/nonexistent/rast-terminal-test.sock",
    );
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    for (method, path) in [("GET", "/api/hardware"), ("POST", "/api/hardware/rescan")] {
        let (status, _, _) = server.request(method, path, None, HeaderMap::new()).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} signed out"
        );
        let headers = if method == "POST" {
            alice.headers_with_csrf()
        } else {
            alice.headers()
        };
        let (status, _, _) = server.request(method, path, None, headers).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path} for a user");
    }

    let (status, _, body) = server
        .request("GET", "/api/hardware", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["scanning"], false);
    assert!(body["cpu"]["threads"].as_u64().unwrap_or(0) >= 1, "{body}");
    assert!(body["memory"]["totalBytes"].as_u64().unwrap_or(0) > 0);
    for key in ["gpus", "accelerators", "v4l2", "disks", "video"] {
        assert!(body[key].is_array(), "{key}: {body}");
    }
    assert!(body["summary"]["h264Encoders"].is_array());
    assert_eq!(body["probe"]["state"], "waiting");
    assert_eq!(body["probe"]["fromCache"], false);

    // Rescan: no CSRF token, no scan.
    let (status, _, _) = server
        .request("POST", "/api/hardware/rescan", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = server
        .request("GET", "/api/logs?page=1&perPage=50", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body["items"]
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["action"] == "hardware.rescan"));

    let (status, _, body) = server
        .request(
            "POST",
            "/api/hardware/rescan",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["gpus"].is_array(), "{body}");
    // The scan ends at once: the helper is off.
    let mut state = Value::Null;
    for _ in 0..100 {
        let (_, _, body) = server
            .request("GET", "/api/hardware", None, admin.headers())
            .await;
        if body["scanning"] == false && body["probe"]["state"] != "waiting" {
            state = body["probe"].clone();
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(state["state"], "helper-off", "{state}");
    assert!(state["message"]
        .as_str()
        .unwrap_or("")
        .contains("sudo rast terminal enable"));

    let (_, _, body) = server
        .request("GET", "/api/logs?page=1&perPage=50", None, admin.headers())
        .await;
    let entry = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["action"] == "hardware.rescan")
        .unwrap_or_else(|| panic!("hardware.rescan is audited: {body}"));
    assert_eq!(entry["result"], "success", "{entry}");
}

/// Control Panel → Update: administrators see this version and the latest
/// release (looked up in the background); installing goes through the root
/// terminal helper, and without one RAST says how to update by hand.
#[tokio::test]
async fn update_center_shows_releases_and_needs_the_root_helper() {
    // No helper at this address (as in the Terminal test).
    std::env::set_var(
        "RAST_TERMINAL_SOCKET",
        "/nonexistent/rast-terminal-test.sock",
    );
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    let (status, _, _) = server
        .request("GET", "/api/system/update", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = server
        .request("GET", "/api/system/update", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["current"], rast::VERSION);
    assert_eq!(body["available"], false);
    assert_eq!(body["latest"], Value::Null);
    assert_eq!(body["helper"]["on"], false);
    let (status, _, body) = server
        .request(
            "POST",
            "/api/system/update/install",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // What the background look found (just now: Check now answers from it).
    let latest = json!({
        "release": {"version": "99.0.0", "name": "RAST 99.0.0", "notes": "## Added\n- Mail",
                    "url": "https://github.com/Enricko/rast/releases/tag/v99.0.0",
                    "publishedAt": "2026-11-30T10:00:00Z"},
        "checkedAt": rast::state::now_ms(),
        "error": null
    });
    rast::db::set_setting(&server.state.db, "update.latest", &latest.to_string())
        .await
        .unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/system/update/check",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["available"], true);
    assert_eq!(body["latest"]["version"], "99.0.0");
    assert_eq!(body["latest"]["notes"], "## Added\n- Mail");
    assert_eq!(body["running"], Value::Null);

    let (status, _, body) = server
        .request(
            "POST",
            "/api/system/update/install",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("sudo rast update"),
        "{body}"
    );
    let (_, _, body) = server
        .request("GET", "/api/system/update", None, admin.headers())
        .await;
    assert_eq!(body["running"], Value::Null, "nothing started");
    let (status, _, _) = server
        .request(
            "POST",
            "/api/system/update/install",
            None,
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// A signed post from the Cloudflare Email Worker.
async fn post_inbound(
    server: &TestServer,
    secret: &str,
    from: &str,
    to: &str,
    raw: &[u8],
) -> (StatusCode, Value) {
    let time = (rast::db::now_ms() / 1000).to_string();
    let signature = rast::mail::inbound::sign(secret, &time, from, to, raw);
    let mut headers = HeaderMap::new();
    headers.insert("x-rast-mail-from", from.parse().unwrap());
    headers.insert("x-rast-mail-to", to.parse().unwrap());
    headers.insert("x-rast-mail-time", time.parse().unwrap());
    headers.insert("x-rast-mail-signature", signature.parse().unwrap());
    let (status, bytes) = server
        .request_raw(
            "POST",
            "/api/mail/inbound",
            raw.to_vec(),
            "message/rfc822",
            headers,
        )
        .await;
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn mail_keeps_personal_and_shared_addresses() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;

    // Before a domain: no addresses; the settings are administrators'.
    let (status, _, body) = server
        .request("GET", "/api/mail", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["domain"], Value::Null);
    assert_eq!(body["addresses"], json!([]));
    let (status, _, _) = server
        .request("GET", "/api/mail/admin", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/domain",
            Some(json!({"domain": "Lufria.Tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["domain"], "lufria.tech");
    let made: Vec<&str> = body["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["address"].as_str().unwrap())
        .collect();
    for address in ["admin@lufria.tech", "alice@lufria.tech", "bob@lufria.tech"] {
        assert!(made.contains(&address), "{made:?}");
    }

    // dev@ for the DEV group (alice is in it).
    let group: i64 = sqlx::query_scalar(
        "INSERT INTO groups (name, description, created_at, updated_at) VALUES ('DEV', '', 0, 0) RETURNING id",
    )
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO group_members (group_id, user_id, added_at) VALUES (?, ?, 0)")
        .bind(group)
        .bind(alice.user_id)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/addresses",
            Some(json!({"localPart": "dev", "displayName": "Dev Team",
                        "members": [{"kind": "group", "id": group}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/addresses",
            Some(json!({"localPart": "alice"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let (_, _, body) = server
        .request("GET", "/api/mail", None, alice.headers())
        .await;
    let held: Vec<(String, i64)> = body["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["address"].as_str().unwrap().to_string(),
                a["id"].as_i64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        held.iter().map(|(a, _)| a.as_str()).collect::<Vec<_>>(),
        vec!["alice@lufria.tech", "dev@lufria.tech"]
    );
    let alice_box = held[0].1;
    let dev_box = held[1].1;
    let (_, _, body) = server
        .request("GET", "/api/mail", None, bob.headers())
        .await;
    assert_eq!(body["addresses"].as_array().unwrap().len(), 1);
    let bob_box = body["addresses"][0]["id"].as_i64().unwrap();

    // Receiving: off until a secret is made; signed posts only.
    let raw = "Message-ID: <abc@example.com>\r\n\
From: \"Sari W\" <sari@example.com>\r\n\
To: dev@lufria.tech\r\n\
Subject: Server plan\r\n\
Date: Sat, 28 Nov 2026 10:00:00 +0700\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
\r\n\
--b1\r\n\
Content-Type: text/html; charset=utf-8\r\n\
\r\n\
<p>The plan is <b>ready</b>.</p><script>alert(1)</script><img src=\"https://tracker.example/p.png\">\r\n\
--b1\r\n\
Content-Type: application/pdf; name=\"plan.pdf\"\r\n\
Content-Disposition: attachment; filename=\"plan.pdf\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
JVBERi0xLjQK\r\n\
--b1--\r\n";
    let (status, _) = post_inbound(
        &server,
        "nothing yet",
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/inbound/secret",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().unwrap().to_string();
    let (status, _) = post_inbound(
        &server,
        "wrong",
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "nobody@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "Dev+alerts@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let first = body["id"].as_i64().unwrap();
    // The Worker posting again keeps one copy.
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!((status, body["id"].as_i64()), (StatusCode::OK, Some(first)));

    let (status, _, body) = server
        .request(
            "GET",
            "/api/mail/threads?box=all&folder=inbox",
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["total"], 1, "{body}");
    let listed = &body["threads"][0];
    assert_eq!(listed["subject"], "Server plan");
    assert_eq!(listed["unread"], 1);
    assert_eq!(listed["hasAttachments"], true);
    assert_eq!(listed["participants"][0]["name"], "Sari W");
    let thread = listed["threadId"].as_i64().unwrap();
    let (_, _, body) = server
        .request(
            "GET",
            "/api/mail/threads?box=all&folder=inbox",
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(body["total"], 0);
    let (_, _, body) = server
        .request("GET", "/api/notifications?limit=5", None, alice.headers())
        .await;
    let items = body["items"].as_array().cloned().unwrap_or_default();
    assert!(
        items
            .iter()
            .any(|n| n["appId"] == "mail" && n["title"] == "Sari W"),
        "{body}"
    );

    // Reading it.
    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["messages"][0]["hasHtml"], true);
    assert_eq!(body["messages"][0]["attachments"][0]["name"], "plan.pdf");
    let index = body["messages"][0]["attachments"][0]["index"]
        .as_i64()
        .unwrap();
    let (status, _, _) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, _, body) = server
        .request("GET", "/api/mail", None, alice.headers())
        .await;
    assert_eq!(body["addresses"][1]["counts"].get("inbox"), None, "{body}");
    let (status, headers, page) = server
        .request(
            "GET",
            &format!("/api/mail/messages/{first}/html"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
    assert!(
        policy.contains("script-src 'none'") && policy.contains("img-src data:;"),
        "{policy}"
    );
    assert!(!policy.contains("allow-scripts"));
    assert_eq!(headers["x-rast-remote-images"], "1");
    assert!(page.as_str().unwrap().contains("The plan is <b>ready</b>"));
    let (_, headers, _) = server
        .request(
            "GET",
            &format!("/api/mail/messages/{first}/html?images=1"),
            None,
            alice.headers(),
        )
        .await;
    assert!(headers[header::CONTENT_SECURITY_POLICY]
        .to_str()
        .unwrap()
        .contains("img-src data: https: http:"));
    let (status, bytes) = server
        .request_raw(
            "GET",
            &format!("/api/mail/messages/{first}/attachments/{index}"),
            Vec::new(),
            "text/plain",
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"%PDF-1.4\n");

    // Mail to other domains waits for sending to be set up; the server's
    // own addresses get theirs right away.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": dev_box, "to": ["sari@example.com"], "subject": "Re: Server plan", "text": "Thanks", "replyTo": first})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.to_string().contains("Control Panel"), "{body}");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": bob_box, "to": ["bob@lufria.tech"], "subject": "x", "text": "x"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, bytes) = server
        .request_raw(
            "POST",
            "/api/mail/uploads?name=notes.txt",
            b"hello".to_vec(),
            "text/plain",
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let upload: Value = serde_json::from_slice(&bytes).unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": dev_box, "to": ["Bob <bob@lufria.tech>"], "subject": "Re: Server plan",
                        "text": "Looks good", "html": "<p>Looks <b>good</b></p>", "replyTo": first,
                        "attachments": [upload]})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["threadId"], thread,
        "the answer joins the conversation"
    );
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            alice.headers(),
        )
        .await;
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1]["direction"], "out");
    assert_eq!(messages[1]["status"], "sent");
    assert_eq!(messages[1]["from"]["name"], "Dev Team");
    assert_eq!(messages[1]["sentBy"]["me"], true);
    assert_eq!(messages[1]["attachments"][0]["name"], "notes.txt");
    let (_, _, body) = server
        .request(
            "GET",
            "/api/mail/threads?box=all&folder=inbox",
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(body["total"], 1, "{body}");
    let bob_thread = body["threads"][0]["threadId"].as_i64().unwrap();
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{bob_thread}?folder=inbox"),
            None,
            bob.headers(),
        )
        .await;
    let to_bob = body["messages"][0]["id"].as_i64().unwrap();
    assert_eq!(body["messages"][0]["from"]["address"], "dev@lufria.tech");

    // Bob answers; it lands in dev@'s conversation.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": bob_box, "to": ["dev@lufria.tech"], "subject": "Re: Server plan", "text": "Great", "replyTo": to_bob})),
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["messages"].as_array().unwrap().len(), 3, "{body}");
    assert_eq!(body["messages"][2]["from"]["address"], "bob@lufria.tech");

    // Search.
    for (query, total) in [
        ("from:sari", 1),
        ("plan", 1),
        ("has:attachment", 1),
        ("nothing-here", 0),
    ] {
        let (_, _, body) = server
            .request(
                "GET",
                &format!("/api/mail/threads?box={dev_box}&folder=all&q={query}"),
                None,
                alice.headers(),
            )
            .await;
        assert_eq!(body["total"], total, "{query}: {body}");
    }

    // Archive, Trash, delete for good.
    let act = |action: &str, folder: &str| json!({"threadIds": [thread], "folder": folder, "action": action});
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/messages/action",
            Some(act("archive", "inbox")),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // Where they were: what the window's Undo puts back.
    assert!(
        body["before"]["inbox"]
            .as_array()
            .is_some_and(|ids| !ids.is_empty()),
        "{body}"
    );
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads?box={dev_box}&folder=inbox"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["total"], 0);
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/messages/action",
            Some(act("delete", "all")),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    server
        .request(
            "POST",
            "/api/mail/messages/action",
            Some(act("trash", "all")),
            alice.headers_with_csrf(),
        )
        .await;
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads?box={dev_box}&folder=trash"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["total"], 1);
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/messages/action",
            Some(act("delete", "trash")),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["changed"], 3);
    let (status, _, _) = server
        .request(
            "GET",
            &format!("/api/mail/messages/{first}/raw"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Drafts.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(json!({"from": alice_box, "to": ["x@example.com"], "subject": "Later", "text": "half"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let draft = body["id"].as_i64().unwrap();
    let (_, _, body) = server
        .request(
            "GET",
            "/api/mail/threads?box=all&folder=drafts",
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["total"], 1);
    assert_eq!(body["threads"][0]["participants"][0]["name"], "Draft");
    let (status, _, _) = server
        .request(
            "DELETE",
            &format!("/api/mail/drafts/{draft}"),
            None,
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, _, body) = server
        .request(
            "GET",
            "/api/mail/threads?box=all&folder=drafts",
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["total"], 0);

    // Turning dev@ off takes it from alice.
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/mail/admin/addresses/{dev_box}"),
            Some(json!({"enabled": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, body) = server
        .request("GET", "/api/mail", None, alice.headers())
        .await;
    assert_eq!(body["addresses"].as_array().unwrap().len(), 1);
    let (status, _) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dev@lufria.tech",
        b"Subject: x\r\n\r\ny",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A small SMTP server: takes one message and hands back what it got.
async fn fake_smtp() -> (u16, tokio::task::JoinHandle<(Vec<String>, String)>) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let (read, mut write) = socket.into_split();
        let mut lines = BufReader::new(read).lines();
        let mut commands = Vec::new();
        let mut data = String::new();
        write.write_all(b"220 fake ESMTP\r\n").await.unwrap();
        while let Ok(Some(line)) = lines.next_line().await {
            let upper = line.to_ascii_uppercase();
            commands.push(line.clone());
            let answer: &[u8] = if upper.starts_with("EHLO") {
                b"250-fake\r\n250 8BITMIME\r\n"
            } else if upper.starts_with("DATA") {
                write.write_all(b"354 go on\r\n").await.unwrap();
                while let Ok(Some(body)) = lines.next_line().await {
                    if body == "." {
                        break;
                    }
                    data.push_str(&body);
                    data.push('\n');
                }
                b"250 queued\r\n"
            } else if upper.starts_with("QUIT") {
                write.write_all(b"221 bye\r\n").await.unwrap();
                break;
            } else {
                b"250 ok\r\n"
            };
            write.write_all(answer).await.unwrap();
        }
        (commands, data)
    });
    (port, task)
}

#[tokio::test]
async fn mail_to_other_domains_goes_out_over_smtp() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    server
        .request(
            "PUT",
            "/api/mail/admin/domain",
            Some(json!({"domain": "lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    let (port, smtp) = fake_smtp().await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/smtp",
            Some(json!({"host": "127.0.0.1", "port": port, "security": "none"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["smtp"]["port"], port);
    let (_, _, body) = server
        .request("GET", "/api/mail", None, admin.headers())
        .await;
    assert_eq!(body["sending"], true);
    let from = body["addresses"][0]["id"].as_i64().unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(
                json!({"from": from, "to": ["Sari <sari@example.com>"], "bcc": ["boss@example.com"],
                        "subject": "Hello from RAST", "text": "Hi Sari"}),
            ),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["id"].as_i64().unwrap();
    let (commands, data) = tokio::time::timeout(std::time::Duration::from_secs(20), smtp)
        .await
        .expect("the message reached the SMTP server")
        .unwrap();
    assert!(
        commands
            .iter()
            .any(|c| c.eq_ignore_ascii_case("MAIL FROM:<admin@lufria.tech>")),
        "{commands:?}"
    );
    assert!(
        commands
            .iter()
            .any(|c| c.eq_ignore_ascii_case("RCPT TO:<sari@example.com>")),
        "{commands:?}"
    );
    assert!(
        commands
            .iter()
            .any(|c| c.eq_ignore_ascii_case("RCPT TO:<boss@example.com>")),
        "{commands:?}"
    );
    assert!(data.contains("Subject: Hello from RAST"), "{data}");
    assert!(data.contains("Hi Sari"), "{data}");
    assert!(
        !data.to_ascii_lowercase().contains("bcc:"),
        "Bcc stays out of the message: {data}"
    );
    // The sent copy says it went.
    let mut status = String::new();
    for _ in 0..50 {
        status = sqlx::query_scalar("SELECT status FROM mail_messages WHERE id = ?")
            .bind(id)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
        if status != "sending" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(status, "sent");
}

/// Talk SMTP: the greeting, then one reply per command (a whole multi-line
/// reply each).
async fn smtp_talk(port: u16, commands: &[&str]) -> Vec<String> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut replies = Vec::new();
    async fn reply(
        lines: &mut tokio::io::Lines<BufReader<tokio::net::tcp::OwnedReadHalf>>,
    ) -> String {
        let mut text = String::new();
        loop {
            let Ok(Some(line)) = lines.next_line().await else {
                return text;
            };
            text.push_str(&line);
            text.push('\n');
            if line.as_bytes().get(3) != Some(&b'-') {
                return text;
            }
        }
    }
    replies.push(reply(&mut lines).await);
    for command in commands {
        write
            .write_all(format!("{command}\r\n").as_bytes())
            .await
            .unwrap();
        replies.push(reply(&mut lines).await);
    }
    replies
}

/// Control Panel and Mail update live: every change they show is announced
/// on the event stream to the accounts that see it.
#[tokio::test]
async fn control_panel_and_mail_hear_their_changes() {
    use rast::events::EventScope;
    let server = TestServer::start().await;
    let mut rx = server.state.events.subscribe();
    let admin = mail_setup(&server).await;
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    // The domain: Control Panel (administrators) and every Mail window.
    let admin_event = events
        .iter()
        .find(|e| e.kind == "mail.admin")
        .expect("mail.admin");
    assert_eq!(admin_event.scope, EventScope::Admin);
    let everyone = events
        .iter()
        .find(|e| e.kind == "mail.changed" && e.data["reason"] == "settings")
        .expect("mail.changed for every account");
    assert_eq!(everyone.scope, EventScope::Broadcast);
    // Signing in: Profile's session list and Users' last sign-in.
    let signed_in = events
        .iter()
        .find(|e| e.kind == "session.changed" && e.data["userId"] == admin.user_id)
        .expect("session.changed on sign-in");
    assert_eq!(signed_in.scope, EventScope::UserAndAdmin(admin.user_id));
    assert!(events
        .iter()
        .any(|e| e.kind == "user.changed" && e.data["event"] == "signed_in"));

    // A queue action or another admin setting announces mail.admin only.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"hostname": "mail.lufria.tech", "receive": false, "port": 2525, "bind": "", "certPath": "", "keyPath": ""})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    assert!(
        events.iter().any(|e| e.kind == "mail.admin"),
        "{:?}",
        events.iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
    assert!(!events.iter().any(|e| e.kind == "mail.changed"));
    // Reading is no change.
    let (status, _, _) = server
        .request("GET", "/api/mail/admin", None, admin.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::OK);
    let events = drain_events(&mut rx, std::time::Duration::from_millis(300)).await;
    assert!(!events.iter().any(|e| e.kind == "mail.admin"));

    // Signing in and out elsewhere reaches Profile and Users.
    let dana = server.login("dana", USER_PASSWORD).await;
    let (status, _, body) = server
        .request("POST", "/api/auth/logout", None, dana.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(400)).await;
    let dana_sessions = events
        .iter()
        .filter(|e| e.kind == "session.changed" && e.data["userId"] == dana.user_id)
        .count();
    assert_eq!(dana_sessions, 2, "sign-in and sign-out");
}

async fn mail_setup(server: &TestServer) -> Session {
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("dana", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/domain",
            Some(json!({"domain": "lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    admin
}

async fn wait_for_status(server: &TestServer, id: i64, not: &str) -> (String, String) {
    let mut found = (String::new(), String::new());
    for _ in 0..200 {
        found = sqlx::query_as("SELECT status, status_detail FROM mail_messages WHERE id = ?")
            .bind(id)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
        if found.0 != not {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    found
}

#[tokio::test]
async fn mail_server_takes_mail_for_its_own_addresses_only() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": true, "port": 0, "bind": "127.0.0.1", "hostname": "mail.lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["server"]["status"]["running"], true, "{body}");
    assert_eq!(body["server"]["status"]["tls"], true, "{body}");
    let port = body["server"]["status"]["port"].as_u64().unwrap() as u16;
    assert_ne!(port, 0);

    let message = "From: Sari <sari@sender.invalid>\r\nTo: dana@lufria.tech\r\nSubject: Over SMTP\r\nMessage-ID: <smtp-1@sender.invalid>\r\n\r\nHello Dana\r\n..dot line\r\n.";
    let replies = smtp_talk(
        port,
        &[
            "EHLO sender.invalid",
            "MAIL FROM:<sari@sender.invalid> SIZE=200",
            "RCPT TO:<nobody@lufria.tech>",
            "RCPT TO:<someone@gmail.com>",
            "RCPT TO:<Dana@Lufria.tech>",
            "DATA",
            message,
            "QUIT",
        ],
    )
    .await;
    assert!(
        replies[0].starts_with("220 mail.lufria.tech"),
        "{replies:?}"
    );
    assert!(
        replies[1].contains("STARTTLS") && replies[1].contains("SIZE"),
        "{replies:?}"
    );
    assert!(replies[2].starts_with("250"), "{replies:?}");
    assert!(replies[3].starts_with("550 5.1.1"), "{replies:?}");
    assert!(
        replies[4].starts_with("550 5.7.1"),
        "never a relay: {replies:?}"
    );
    assert!(replies[5].starts_with("250"), "{replies:?}");
    assert!(replies[6].starts_with("354"), "{replies:?}");
    assert!(replies[7].starts_with("250 2.0.0"), "{replies:?}");
    assert!(replies[8].starts_with("221"), "{replies:?}");

    // Over STARTTLS too, with the certificate RAST made for itself.
    let tls = lettre::transport::smtp::client::TlsParameters::builder("mail.lufria.tech".into())
        .dangerous_accept_invalid_certs(true)
        .build_rustls()
        .unwrap();
    let mailer =
        lettre::AsyncSmtpTransport::<lettre::Tokio1Executor>::builder_dangerous("127.0.0.1")
            .port(port)
            .tls(lettre::transport::smtp::client::Tls::Required(tls))
            .build();
    let email = lettre::Message::builder()
        .from("Rina <rina@sender.invalid>".parse().unwrap())
        .to("dana@lufria.tech".parse().unwrap())
        .subject("Over TLS")
        .body("Hi again".to_string())
        .unwrap();
    use lettre::AsyncTransport;
    mailer.send(email).await.expect("sent over STARTTLS");

    let rows: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT m.subject, m.folder, m.file FROM mail_messages m
           JOIN mail_addresses a ON a.id = m.address_id
         WHERE a.address = 'dana@lufria.tech' ORDER BY m.id",
    )
    .fetch_all(&server.state.db)
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].0, "Over SMTP");
    assert_eq!(rows[0].1, "inbox");
    assert_eq!(rows[1].0, "Over TLS");
    let raw = std::fs::read_to_string(server.state.config.data_dir.join("mail").join(&rows[0].2))
        .unwrap();
    assert!(
        raw.starts_with("Authentication-Results: mail.lufria.tech"),
        "{raw}"
    );
    assert!(raw.contains("Received: from sender.invalid"), "{raw}");
    assert!(raw.contains("with ESMTP id"), "{raw}");
    assert!(
        raw.contains("\r\n.dot line\r\n"),
        "dots are unstuffed: {raw}"
    );
    let raw = std::fs::read_to_string(server.state.config.data_dir.join("mail").join(&rows[1].2))
        .unwrap();
    assert!(raw.contains("with ESMTPS id"), "{raw}");

    // Turning it off stops it.
    let (_, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": false, "port": 0})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(body["server"]["status"]["running"], false, "{body}");
}

#[tokio::test]
async fn mail_goes_straight_to_other_servers_signed_and_retries_through_a_queue() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/sending",
            Some(json!({"mode": "direct"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["sending"]["mode"], "direct");
    let record = body["dkim"]["recordValue"].as_str().unwrap().to_string();
    assert!(record.starts_with("v=DKIM1; k=rsa; p=MIIB"), "{record}");

    let (port, smtp) = fake_smtp().await;
    server
        .state
        .mail
        .set_direct_override(Some(("127.0.0.1".into(), port)));
    let (_, _, body) = server
        .request("GET", "/api/mail", None, admin.headers())
        .await;
    assert_eq!(body["sending"], true);
    let from = body["addresses"][0]["id"].as_i64().unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": from, "to": ["sari@example.com"], "subject": "Direct", "text": "Hi"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["id"].as_i64().unwrap();
    let (commands, data) = tokio::time::timeout(std::time::Duration::from_secs(20), smtp)
        .await
        .expect("the message reached the other server")
        .unwrap();
    assert!(
        commands
            .iter()
            .any(|c| c.to_ascii_uppercase().starts_with("EHLO MAIL.LUFRIA.TECH")),
        "{commands:?}"
    );
    assert!(
        data.starts_with("DKIM-Signature: v=1; a=rsa-sha256;"),
        "{data}"
    );
    assert!(data.contains("d=lufria.tech"), "{data}");
    assert_eq!(wait_for_status(&server, id, "sending").await.0, "sent");

    // A server that refuses for good: the message fails and says why.
    let (_, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": true, "port": 0, "bind": "127.0.0.1"})),
            admin.headers_with_csrf(),
        )
        .await;
    let own = body["server"]["status"]["port"].as_u64().unwrap() as u16;
    server
        .state
        .mail
        .set_direct_override(Some(("127.0.0.1".into(), own)));
    let (_, _, body) = server
        .request(
            "POST",
            "/api/mail/send",
            Some(json!({"from": from, "to": ["x@elsewhere.test"], "subject": "Refused", "text": "Hi"})),
            admin.headers_with_csrf(),
        )
        .await;
    let id = body["id"].as_i64().unwrap();
    let (status, detail) = wait_for_status(&server, id, "sending").await;
    assert_eq!(status, "failed");
    assert!(detail.contains("Relaying denied"), "{detail}");
    let (_, _, body) = server
        .request("GET", "/api/mail/admin", None, admin.headers())
        .await;
    assert_eq!(body["sending"]["queue"]["waiting"], 0, "{body}");
    assert_eq!(
        body["sending"]["queue"]["items"][0]["status"], "failed",
        "{body}"
    );
}

#[tokio::test]
async fn mail_services_post_to_a_webhook_with_a_key() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/hook/key",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let key = body["key"].as_str().unwrap().to_string();
    let raw = b"From: Mailgun Test <t@sender.invalid>\r\nTo: dana@lufria.tech\r\nSubject: Via hook\r\nMessage-ID: <hook-1@sender.invalid>\r\n\r\nHi\r\n";
    let (status, _) = server
        .request_raw(
            "POST",
            "/api/mail/inbound/hook/not-the-key",
            raw.to_vec(),
            "message/rfc822",
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, bytes) = server
        .request_raw(
            "POST",
            &format!("/api/mail/inbound/hook/{key}?to=dana@lufria.tech"),
            raw.to_vec(),
            "message/rfc822",
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let answer: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(answer["delivered"], 1);
    // Postmark's JSON, and a recipient the server does not have.
    let postmark = json!({
        "OriginalRecipient": "dana@lufria.tech",
        "RawEmail": "From: p@sender.invalid\r\nTo: dana@lufria.tech\r\nSubject: Postmark\r\n\r\nHi\r\n",
    });
    let (_, bytes) = server
        .request_raw(
            "POST",
            &format!("/api/mail/inbound/hook/{key}"),
            serde_json::to_vec(&postmark).unwrap(),
            "application/json",
            HeaderMap::new(),
        )
        .await;
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["delivered"],
        1
    );
    let (status, bytes) = server
        .request_raw(
            "POST",
            &format!("/api/mail/inbound/hook/{key}?to=nobody@lufria.tech"),
            raw.to_vec(),
            "message/rfc822",
            HeaderMap::new(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["delivered"],
        0
    );
    let subjects: Vec<String> = sqlx::query_scalar(
        "SELECT m.subject FROM mail_messages m JOIN mail_addresses a ON a.id = m.address_id
         WHERE a.address = 'dana@lufria.tech' ORDER BY m.id",
    )
    .fetch_all(&server.state.db)
    .await
    .unwrap();
    assert_eq!(subjects, vec!["Via hook", "Postmark"]);

    // IMAP mailboxes: a sign-in test that cannot connect says so.
    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/fetch/test",
            Some(json!({"host": "127.0.0.1", "port": port, "security": "none", "username": "me", "password": "pw"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/fetch",
            Some(json!({"host": "imap.example.com", "username": "me", "password": "pw", "enabled": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetch"][0]["port"], 993, "{body}");
    assert!(body["fetch"][0].get("password").is_none());
    let id = body["fetch"][0]["id"].as_i64().unwrap();
    let (status, _, body) = server
        .request(
            "DELETE",
            &format!("/api/mail/admin/fetch/{id}"),
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["fetch"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn studio_projects_are_announced_to_their_owner() {
    use rast::events::EventScope;
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/site"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert!(status.is_success(), "{body}");
    let pro = engine_provider(&server, &admin).await;
    let mut rx = server.state.events.subscribe();
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Site", "ownerId": admin.user_id, "folder": "/site"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().expect("app id").to_string();
    let events = drain_events(&mut rx, std::time::Duration::from_millis(300)).await;
    let created = events
        .iter()
        .find(|e| e.kind == "studio.changed")
        .expect("studio.changed on create");
    assert_eq!(created.data["projectId"], id.as_str());
    assert_eq!(created.data["reason"], "created");
    assert_eq!(created.scope, EventScope::UserAndAdmin(admin.user_id));

    let (status, body) = host_call(
        &server,
        &pro,
        "DELETE",
        &format!("/v1/engine/apps/{id}"),
        None,
    )
    .await;
    assert!(status.is_success(), "{body}");
    let events = drain_events(&mut rx, std::time::Duration::from_millis(300)).await;
    assert!(events
        .iter()
        .any(|e| e.kind == "studio.changed" && e.data["reason"] == "deleted"));
}

#[tokio::test]
async fn a_web_apps_terminal_is_for_administrators() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/site"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert!(status.is_success(), "{body}");
    let pro = engine_provider(&server, &admin).await;
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Site", "ownerId": admin.user_id, "folder": "/site"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().expect("app id");
    let path = format!("/api/studio/projects/{id}/terminal");

    let beside = format!("{path}?service=postgres");
    for path in [&path, &beside] {
        let (status, _, _) = server.request("GET", path, None, alice.headers()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "a user");
    }
    let (status, _, _) = server.request("GET", &path, None, HeaderMap::new()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "signed out");
    // An administrator gets as far as the WebSocket handshake, which this
    // plain request does not make. (Cross-site WebSockets:
    // `api::terminal::same_origin`, unit tested.)
    let (status, _, _) = server.request("GET", &path, None, admin.headers()).await;
    assert!(
        status.is_client_error() && status != StatusCode::FORBIDDEN,
        "{status}"
    );
}

#[tokio::test]
async fn a_web_apps_dockerfile_is_built_when_present() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    let site = server.state.storage.homes_root.join("admin/boxed");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "<p>boxed</p>").unwrap();
    std::fs::write(site.join("Dockerfile"), "FROM nginx:alpine\nEXPOSE 80\n").unwrap();
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Boxed", "ownerId": admin.user_id, "folder": "/boxed"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let app = format!("/v1/engine/apps/{id}");
    let (_, body) = host_call(&server, &pro, "POST", &format!("{app}/releases"), None).await;
    let first = body["release"]["number"].as_u64().unwrap();
    let (_, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{app}/releases/{first}/files"),
        Some(json!({"from": "folder"})),
    )
    .await;
    assert_eq!(body["ok"], true, "{body}");

    // Without Docker the image step stops in the build stage and says why.
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{app}/releases/{first}/image"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["release"]["stage"], "build", "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap_or_default()
            .contains("Docker"),
        "{body}"
    );

    // Without a Dockerfile, image refuses with no_dockerfile.
    std::fs::remove_file(site.join("Dockerfile")).unwrap();
    let (_, body) = host_call(&server, &pro, "POST", &format!("{app}/releases"), None).await;
    let second = body["release"]["number"].as_u64().unwrap();
    host_call(
        &server,
        &pro,
        "POST",
        &format!("{app}/releases/{second}/files"),
        Some(json!({"from": "folder"})),
    )
    .await;
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{app}/releases/{second}/image"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "no_dockerfile", "{body}");
}

#[tokio::test]
async fn a_web_apps_mysql_database_needs_mysql_and_a_server() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    let site = server.state.storage.homes_root.join("admin/stored");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "<p>stored</p>").unwrap();

    let (status, body) = host_call(
        &server,
        &pro,
        "GET",
        &format!("/v1/engine/mysql?ownerId={}", admin.user_id),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account"]["installed"], false, "{body}");

    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Stored", "ownerId": admin.user_id, "folder": "/stored"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let number = engine_release(&server, &pro, &id, &[("server.js", "1")]).await;

    // A server needs MySQL from App Center, which is not installed here.
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("/v1/engine/apps/{id}/releases/{number}/run"),
        Some(json!({
            "command": "node server.js",
            "database": {"server": "account"},
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["release"]["stage"], "database", "{body}");
    let error = body["error"].as_str().unwrap_or_default();
    assert!(error.contains("install MySQL in App Center"), "{body}");
}

#[tokio::test]
async fn a_web_app_comes_from_a_public_git_repository() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    for bad in [
        "file:///etc",
        "https://user:token@github.com/you/app.git",
        "ext::sh -c id",
        "git@github.com:you/shop.git",
        "ssh://git@github.com/you/shop.git",
    ] {
        let (status, body) = host_call(
            &server,
            &pro,
            "POST",
            "/v1/engine/apps",
            Some(json!({"name": "Bad", "ownerId": admin.user_id, "gitUrl": bad})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({
            "name": "Shop",
            "ownerId": admin.user_id,
            "gitUrl": " https://git.example.invalid/you/shop.git ",
            "gitBranch": "release/1",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let app = &body["app"];
    assert_eq!(app["gitUrl"], "https://git.example.invalid/you/shop.git");
    assert_eq!(app["gitBranch"], "release/1");
    assert_eq!(app["source"], "git");
    assert!(app["folder"].is_null(), "{body}");
    let id = app["id"].as_str().unwrap().to_string();
    let base = format!("/v1/engine/apps/{id}");

    let (status, body) = host_call(
        &server,
        &pro,
        "PATCH",
        &base,
        Some(json!({"gitBranch": "main"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["gitBranch"], "main");
    for bad in [
        json!({"gitUrl": "git@github.com:you/shop.git"}),
        json!({"gitBranch": "a..b"}),
        json!({"gitUrl": "/srv/repo"}),
    ] {
        let (status, body) = host_call(&server, &pro, "PATCH", &base, Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }

    // Git runs in a container: without Docker fetching stops in copy.
    let (_, body) = host_call(&server, &pro, "POST", &format!("{base}/releases"), None).await;
    let number = body["release"]["number"].as_u64().unwrap();
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{base}/releases/{number}/files"),
        Some(json!({"from": "git"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["release"]["stage"], "copy", "{body}");

    // A folder app can be moved to a repository in the engine.
    let site = server.state.storage.homes_root.join("admin/plain");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "<p>hi</p>").unwrap();
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Plain", "ownerId": admin.user_id, "folder": "/plain"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["source"], "folder");
    assert!(body["app"]["gitUrl"].is_null());
    let plain = body["app"]["id"].as_str().unwrap().to_string();
    let (status, body) = host_call(
        &server,
        &pro,
        "PATCH",
        &format!("/v1/engine/apps/{plain}"),
        Some(json!({"gitUrl": "https://github.com/you/plain.git"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["source"], "git");
    assert!(body["app"]["folder"].is_null());
}

#[tokio::test]
async fn a_web_apps_cloudflare_records_need_a_token_and_a_name() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let (status, _, body) = server
        .request("GET", "/api/studio/domains", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cloudflare"], false, "{body}");

    // Not a token: refused before Cloudflare is asked. None: forgotten.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/studio/cloudflare",
            Some(json!({"token": "not a token"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/studio/cloudflare",
            Some(json!({"token": ""})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["cloudflare"], false);

    // No base domain, then no token: nothing to make.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/studio/base-domain/cloudflare",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/studio/base-domain",
            Some(json!({"domain": "apps.example.com"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/studio/base-domain/cloudflare",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("token"),
        "{body}"
    );

    // Only a domain of the app's own.
    let pro = engine_provider(&server, &admin).await;
    let site = server.state.storage.homes_root.join("admin/site");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "<p>hi</p>").unwrap();
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Site", "ownerId": admin.user_id, "folder": "/site"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("/v1/engine/apps/{id}/domains/shop.example.com/record"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn control_panel_is_always_available_to_users_with_restricted_endpoints() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;

    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    // Group or direct rule attempting to deny Control Panel is rejected.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/groups",
            Some(json!({
                "name": "NoControlPanel",
                "appRules": [{"appId": "controlpanel", "rule": "none"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", alice.user_id),
            Some(json!({
                "folderRules": [],
                "appRules": [{"appId": "controlpanel", "rule": "none"}]
            })),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Even if a legacy DB row denied controlpanel, app_access keeps it allowed.
    sqlx::query(
        "INSERT INTO user_app_rules (user_id, app_id, rule) VALUES (?, 'controlpanel', 'none')",
    )
    .bind(alice.user_id)
    .execute(&server.state.db)
    .await
    .unwrap();
    rast::access::bump_generation();

    let (status, _, me) = server
        .request("GET", "/api/auth/me", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["permissions"]["apps"]["controlpanel"]["allowed"], true);

    // Non-admin can read safe basic system summary and redacted component health.
    let (status, _, summary) = server
        .request("GET", "/api/system/summary", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{summary}");
    assert_eq!(summary["product"], "RAST");
    assert!(summary.get("database").is_none());
    assert!(summary.get("counts").is_none());
    assert!(summary["server"].get("dataDir").is_none());
    assert!(summary["server"].get("storageDir").is_none());

    let (status, _, comps) = server
        .request("GET", "/api/system/components", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{comps}");
    let storage_comp = comps["components"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "storage")
        .unwrap();
    assert!(
        !storage_comp["detail"]
            .as_str()
            .unwrap_or("")
            .contains(&server.state.config.storage_dir.display().to_string()),
        "non-admin must not see raw server paths: {storage_comp}"
    );

    // Admin-only Control Panel endpoints remain strictly forbidden to regular users.
    for (method, path) in [
        ("GET", "/api/system/info"),
        ("GET", "/api/settings"),
        ("GET", "/api/settings/storage"),
        ("GET", "/api/users"),
        ("GET", "/api/groups"),
        ("GET", "/api/shares"),
        ("GET", "/api/system/update"),
        ("GET", "/api/mail/admin"),
    ] {
        let (status, _, _) = server.request(method, path, None, alice.headers()).await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "non-admin must stay forbidden from {method} {path}"
        );
    }
}

// ---------------------------------------------------------------------------
// Security audit regressions (security-audit-skill/RAST/run-1)
// ---------------------------------------------------------------------------

/// Mail on `lufria.tech` with `dev@` shared by `holders` (through a group).
/// Returns the shared address's id.
async fn mail_with_shared_address(server: &TestServer, admin: &Session, holders: &[i64]) -> i64 {
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/domain",
            Some(json!({"domain": "lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let group: i64 = sqlx::query_scalar(
        "INSERT INTO groups (name, description, created_at, updated_at) VALUES ('DEV', '', 0, 0) RETURNING id",
    )
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    for holder in holders {
        sqlx::query("INSERT INTO group_members (group_id, user_id, added_at) VALUES (?, ?, 0)")
            .bind(group)
            .bind(holder)
            .execute(&server.state.db)
            .await
            .unwrap();
    }
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/addresses",
            Some(json!({"localPart": "dev", "members": [{"kind": "group", "id": group}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    sqlx::query_scalar("SELECT id FROM mail_addresses WHERE address = 'dev@lufria.tech'")
        .fetch_one(&server.state.db)
        .await
        .unwrap()
}

/// frontend/src/apps/mail/compose.ts:editor-innerHTML:draft-html-from-shared-address
/// — a draft is its author's alone, also in a shared mailbox.
#[tokio::test]
async fn shared_mailbox_drafts_stay_with_their_author() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;
    let dev = mail_with_shared_address(&server, &admin, &[alice.user_id, bob.user_id]).await;

    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(json!({"from": dev, "to": ["x@example.com"], "subject": "Plan", "text": "half", "html": "<p>half</p>"})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let draft = body["id"].as_i64().unwrap();
    let thread: i64 = sqlx::query_scalar("SELECT thread_id FROM mail_messages WHERE id = ?")
        .bind(draft)
        .fetch_one(&server.state.db)
        .await
        .unwrap();

    // The author sees it.
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads?box={dev}&folder=drafts"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(body["total"], 1, "{body}");

    // The other holder of dev@ never does: not listed, counted, opened,
    // changed, thrown away or moved.
    let (_, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads?box={dev}&folder=drafts"),
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(body["total"], 0, "{body}");
    let (_, _, body) = server
        .request("GET", "/api/mail", None, bob.headers())
        .await;
    let counted = body["addresses"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["id"] == dev)
        .map(|a| a["counts"]["drafts"].clone())
        .unwrap_or(Value::Null);
    assert!(counted.is_null() || counted == 0, "{body}");
    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=drafts"),
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, _, _) = server
        .request(
            "GET",
            &format!("/api/mail/messages/{draft}"),
            None,
            bob.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(json!({"from": dev, "draftId": draft, "subject": "Plan", "text": "bob was here"})),
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = server
        .request(
            "DELETE",
            &format!("/api/mail/drafts/{draft}"),
            None,
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    for body in [
        json!({"ids": [draft], "action": "trash"}),
        json!({"threadIds": [thread], "folder": "drafts", "action": "trash"}),
    ] {
        let (status, _, _) = server
            .request(
                "POST",
                "/api/mail/messages/action",
                Some(body),
                bob.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    // The draft is untouched.
    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=drafts"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["messages"][0]["folder"], "drafts");
    assert_eq!(body["messages"][0]["draft"]["text"], "half");
}

/// Audit: frontend/src/apps/mail/compose.ts:editor-innerHTML:draft-html-from-shared-address
/// A draft keeps its HTML only when it is plain formatting the compose editor
/// can show inertly; anything else is kept as text alone.
#[tokio::test]
async fn mail_drafts_keep_only_inert_html() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let dev = mail_with_shared_address(&server, &admin, &[alice.user_id]).await;

    let save = |html: &'static str, draft: Option<i64>| {
        let mut body = json!({"from": dev, "to": ["x@example.com"], "subject": "Plan", "text": "half", "html": html});
        if let Some(id) = draft {
            body["draftId"] = json!(id);
        }
        body
    };
    let stored = |id: i64| {
        let pool = server.state.db.clone();
        async move {
            sqlx::query_scalar::<_, String>("SELECT draft_json FROM mail_messages WHERE id = ?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };

    // The audit's chain: a srcdoc frame that loads a same-origin script.
    let planted = "<p>half</p><iframe srcdoc=\"<script src=/api/mail/messages/1/attachments/0></script>\"></iframe>";
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(save(planted, None)),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let draft = body["id"].as_i64().unwrap();
    let thread: i64 = sqlx::query_scalar("SELECT thread_id FROM mail_messages WHERE id = ?")
        .bind(draft)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    let opened = || async {
        let (status, _, body) = server
            .request(
                "GET",
                &format!("/api/mail/threads/{thread}?folder=drafts"),
                None,
                alice.headers(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["messages"][0]["draft"].clone()
    };
    let body = opened().await;
    assert!(body.is_object(), "{body}");
    let html = body["html"].as_str().unwrap_or_default();
    assert!(
        !html.contains("iframe") && !html.contains("srcdoc"),
        "{body}"
    );
    assert_eq!(body["text"], "half", "{body}");
    assert!(!stored(draft).await.contains("srcdoc"));

    // Updating a draft is checked the same way.
    for planted in [
        "<img src=x onerror=alert(1)>",
        "<a href=\"jav&#x61;script:alert(1)\">x</a>",
        "<span style=\"position:fixed;inset:0\">cover</span>",
    ] {
        let (status, _, body) = server
            .request(
                "POST",
                "/api/mail/drafts",
                Some(save(planted, Some(draft))),
                alice.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let body = opened().await;
        assert_eq!(
            body["html"].as_str().unwrap_or_default(),
            "",
            "{planted}: {body}"
        );
    }

    // The editor's own formatting stays.
    let own = "<div>half <b>bold</b> <a href=\"https://example.com\">link</a></div>";
    server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(save(own, Some(draft))),
            alice.headers_with_csrf(),
        )
        .await;
    let body = opened().await;
    assert_eq!(body["html"], own, "{body}");
}

/// Audit: frontend/src/apps/mail/compose.ts:editor-innerHTML:draft-html-from-shared-address
/// (second half of the chain: a same-origin `<script src>` pointing at an
/// attachment). Attachments are downloads: always sent as
/// `application/octet-stream`, which a browser with `nosniff` never runs as a
/// script, style or page, whatever type the sender wrote.
#[tokio::test]
async fn mail_attachments_are_sent_as_plain_bytes() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    mail_with_shared_address(&server, &admin, &[alice.user_id]).await;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/inbound/secret",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().unwrap().to_string();
    let raw = "From: Sari <sari@example.com>\r\n\
To: dev@lufria.tech\r\n\
Subject: Files\r\n\
Message-ID: <files-1@example.com>\r\n\
MIME-Version: 1.0\r\n\
Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
\r\n\
--b1\r\n\
Content-Type: text/plain\r\n\
\r\n\
see attached\r\n\
--b1\r\n\
Content-Type: text/javascript; name=\"x.js\"\r\n\
Content-Disposition: attachment; filename=\"x.js\"\r\n\
\r\n\
parent.hits.push(document.cookie)\r\n\
--b1\r\n\
Content-Type: text/html; name=\"x.html\"\r\n\
Content-Disposition: attachment; filename=\"x.html\"\r\n\
\r\n\
<script>alert(1)</script>\r\n\
--b1\r\n\
Content-Type: text/css; name=\"x.css\"\r\n\
Content-Disposition: attachment; filename=\"x.css\"\r\n\
\r\n\
body{background:red}\r\n\
--b1--\r\n";
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["id"].as_i64().unwrap();
    for (index, content) in [
        (0, "parent.hits.push(document.cookie)"),
        (1, "<script>alert(1)</script>"),
        (2, "body{background:red}"),
    ] {
        let (status, headers, body) = server
            .request(
                "GET",
                &format!("/api/mail/messages/{id}/attachments/{index}"),
                None,
                alice.headers(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{index}: {body}");
        assert_eq!(
            headers.get("content-type").unwrap(),
            "application/octet-stream",
            "{index}"
        );
        assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
        assert!(headers
            .get("content-disposition")
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("attachment;"));
        assert_eq!(
            body.as_str().unwrap_or_default().trim_end(),
            content,
            "{index}"
        );
    }
}

/// Audit: studio-runner-spawn-inherits-service-uid-data-dir-secrets
/// Studio runs project code as RAST's own service account, so only
/// administrators use it: a direct or group allow rule gives a
/// non-administrator nothing.
#[tokio::test]
async fn studio_is_for_administrators_whatever_a_rule_says() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;

    // Legacy direct/group rules that existed for "studio" before it left:
    // the kept /api/studio/* routes stay administrators-only.
    let now = rast::db::now_ms();
    sqlx::query("INSERT INTO user_app_rules (user_id, app_id, rule, updated_at) VALUES (?, 'studio', 'allow', ?)")
        .bind(alice.user_id)
        .bind(now)
        .execute(&server.state.db)
        .await
        .unwrap();
    let group: i64 = sqlx::query_scalar(
        "INSERT INTO groups (name, description, created_at, updated_at) VALUES ('Builders', '', ?, ?) RETURNING id",
    )
    .bind(now)
    .bind(now)
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO group_members (group_id, user_id, added_at) VALUES (?, ?, ?)")
        .bind(group)
        .bind(bob.user_id)
        .bind(now)
        .execute(&server.state.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO group_app_rules (group_id, app_id, rule) VALUES (?, 'studio', 'allow')",
    )
    .bind(group)
    .execute(&server.state.db)
    .await
    .unwrap();

    for user in [&alice, &bob] {
        let (status, _, body) = server
            .request("GET", "/api/studio/domains", None, user.headers())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, _, body) = server
            .request(
                "PUT",
                "/api/studio/base-domain",
                Some(json!({"domain": "apps.example.com"})),
                user.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        let (status, _, body) = server
            .request("GET", "/api/studio/folder?folder=/x", None, user.headers())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    }

    // Administrators keep them.
    let (status, _, body) = server
        .request("GET", "/api/studio/domains", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Notepad has no rules of its own: RAST AI sees it, right after File
/// Station, while the account may open File Station, and not after a rule
/// closes File Station.
#[tokio::test]
async fn notepad_goes_with_file_station_in_the_host_api() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let id = server.user_id("alice").await;
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let app = agent_app(&server).await;
    allow_agent(&server, id).await;
    let call = |uri: String| {
        let host = host.clone();
        let request = Request::builder()
            .method("GET")
            .uri(uri)
            .extension(app.clone())
            .body(Body::empty())
            .expect("request");
        async move {
            let response = host.oneshot(request).await.expect("response");
            let status = response.status();
            let bytes = response
                .into_body()
                .collect()
                .await
                .expect("body")
                .to_bytes();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
            )
        }
    };
    let listed = |body: &Value| -> Vec<String> {
        body["apps"]
            .as_array()
            .expect("apps")
            .iter()
            .map(|a| a["id"].as_str().unwrap_or_default().to_string())
            .collect()
    };

    let (status, body) = call(format!("/v1/users/{id}/apps")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids = listed(&body);
    let files = ids.iter().position(|a| a == "files").expect("File Station");
    assert_eq!(
        ids.get(files + 1).map(String::as_str),
        Some("notepad"),
        "{ids:?}"
    );
    let notepad = &body["apps"][files + 1];
    assert_eq!(notepad["name"], "Notepad");
    assert_eq!(notepad["opens"], json!(["text"]));
    assert_eq!(notepad["window"], "desktop");
    let (status, one) = call(format!("/v1/users/{id}/apps/notepad")).await;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(one["allowed"], true);

    // A rule that closes File Station closes Notepad.
    sqlx::query(
        "INSERT OR REPLACE INTO user_app_rules (user_id, app_id, rule, updated_at) VALUES (?, 'files', 'none', 0)",
    )
    .bind(id)
    .execute(&server.state.db)
    .await
    .unwrap();
    rast::access::bump_generation();
    let (status, body) = call(format!("/v1/users/{id}/apps")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids = listed(&body);
    assert!(
        !ids.iter().any(|a| a == "files" || a == "notepad"),
        "{ids:?}"
    );
    let (status, one) = call(format!("/v1/users/{id}/apps/notepad")).await;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(one["allowed"], false);
}

// ---------------------------------------------------------------------------
// Scoped app window sessions (host API 8): Audit apphost/window-session-unbound-user
// ---------------------------------------------------------------------------

const SENSITIVE: [&str; 6] = [
    "controlpanel",
    "terminal",
    "deploy",
    "backup",
    "packages",
    "applications",
];

/// RAST AI (`agent`) installed and running, as the host API's token check
/// leaves it for its requests.
async fn agent_app(server: &TestServer) -> std::sync::Arc<rast::apphost::App> {
    rast::access::set_app_installed(&server.state.db, "agent", true)
        .await
        .expect("install agent");
    let spec =
        serde_json::from_value(json!({"id": "agent", "window": {"entry": "index.js", "sdk": 1}}))
            .unwrap();
    // RAST AI is the app of the package `ai-agent`: the host API's command
    // and session routes answer it (and no other app).
    let app = rast::apphost::App::for_tests_in_package(
        "agent",
        "ai-agent",
        spec,
        server.state.config.data_dir.join("apps/agent"),
    );
    server.state.apps.insert_for_tests(app.clone());
    app
}

/// Let a non-administrator open RAST AI (an explicit allow, as Control
/// Panel gives it).
async fn allow_agent(server: &TestServer, user: i64) {
    sqlx::query(
        "INSERT OR REPLACE INTO user_app_rules (user_id, app_id, rule, updated_at) VALUES (?, 'agent', 'allow', 0)",
    )
    .bind(user)
    .execute(&server.state.db)
    .await
    .unwrap();
    rast::access::bump_generation();
}

/// `POST /v1/users/{user}/window-sessions` from `caller`, naming `target`.
async fn open_window(
    server: &TestServer,
    caller: &std::sync::Arc<rast::apphost::App>,
    user: i64,
    target: Option<&str>,
) -> (StatusCode, Value) {
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let body = match target {
        Some(app) => Body::from(json!({ "app": app }).to_string()),
        None => Body::empty(),
    };
    let request = Request::builder()
        .method("POST")
        .uri(format!("/v1/users/{user}/window-sessions"))
        .header(header::CONTENT_TYPE, "application/json")
        .extension(caller.clone())
        .body(body)
        .expect("request");
    let response = host.oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
    )
}

/// The window session a host API answer made, with the CSRF token its
/// `/api/auth/me` gives.
async fn window_session(server: &TestServer, made: &Value, user_id: i64) -> Session {
    let cookie = format!(
        "{}={}",
        made["cookie"].as_str().expect("cookie name"),
        made["token"].as_str().expect("token")
    );
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().unwrap());
    let (status, _, me) = server.request("GET", "/api/auth/me", None, headers).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    Session {
        cookie,
        csrf: me["csrfToken"].as_str().expect("csrf").to_string(),
        user_id,
    }
}

/// `POST /api/auth/window-consents` from the account's own session.
async fn allow_window(
    server: &TestServer,
    session: &Session,
    caller: &str,
    app: &str,
    password: &str,
    code: &str,
) -> (StatusCode, Value) {
    let (status, _, body) = server
        .request(
            "POST",
            "/api/auth/window-consents",
            Some(json!({"caller": caller, "app": app, "password": password, "code": code})),
            session.headers_with_csrf(),
        )
        .await;
    (status, body)
}

async fn window_session_count(server: &TestServer) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM sessions WHERE window_app IS NOT NULL")
        .fetch_one(&server.state.db)
        .await
        .unwrap()
}

/// A consent row written straight to the database, as if the account had
/// given it: the host API must refuse what it may never open anyway.
async fn force_consent(server: &TestServer, user: i64, caller: &str, app: &str) {
    sqlx::query(
        "INSERT OR IGNORE INTO window_consents (user_id, caller, app_id, created_at) VALUES (?, ?, ?, 0)",
    )
    .bind(user)
    .bind(caller)
    .bind(app)
    .execute(&server.state.db)
    .await
    .unwrap();
}

/// The calling app as the host API's token check leaves it: here Files'
/// id, which every account may open unless a rule denies it.
fn files_app(server: &TestServer) -> std::sync::Arc<rast::apphost::App> {
    let spec =
        serde_json::from_value(json!({"id": "files", "window": {"entry": "index.js", "sdk": 1}}))
            .unwrap();
    rast::apphost::App::for_tests(
        "files",
        spec,
        server.state.config.data_dir.join("apps/files"),
    )
}

/// Audit: apphost/window-session-unbound-user
/// No consent, no window session; a consent needs the password; consent
/// for (RAST AI, File Station) opens nothing else; the sensitive apps never
/// get a window session, even with a consent row in the database.
#[tokio::test]
async fn window_sessions_open_only_with_consent_for_that_app() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;
    let agent = agent_app(&server).await;
    allow_agent(&server, alice.user_id).await;
    allow_agent(&server, bob.user_id).await;

    // The window's app must be named (host API 8).
    let (status, body) = open_window(&server, &agent, alice.user_id, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // No consent: no session.
    let (status, body) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "consent_required", "{body}");

    // Without the right password: no consent.
    for password in ["", "Not-Her-Password-1!"] {
        let (status, body) = allow_window(&server, &alice, "agent", "files", password, "").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{password:?}: {body}");
    }
    let consents: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM window_consents")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(consents, 0);
    let (status, body) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // The sensitive apps: no consent to give, and refused at creation even
    // with a consent row; RAST AI itself and unknown apps too.
    for app in SENSITIVE
        .iter()
        .copied()
        .chain(["agent", "some-package-app"])
    {
        let (status, body) = allow_window(&server, &alice, "agent", app, USER_PASSWORD, "").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{app}: {body}");
        force_consent(&server, alice.user_id, "agent", app).await;
        force_consent(&server, admin.user_id, "agent", app).await;
        for user in [alice.user_id, admin.user_id] {
            let (status, body) = open_window(&server, &agent, user, Some(app)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{app} for {user}: {body}");
        }
    }
    assert_eq!(window_session_count(&server).await, 0);

    // Consent for (RAST AI, File Station) ...
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["consents"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["caller"] == "agent" && c["app"] == "files"));
    let (status, made) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    assert_eq!(made["app"], "files");
    // ... opens no Mail window ...
    let (status, body) = open_window(&server, &agent, alice.user_id, Some("mail")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "consent_required", "{body}");
    // ... and lets no other calling app open File Station: the session
    // routes answer RAST AI only.
    let other_caller = files_app(&server);
    let (status, body) = open_window(&server, &other_caller, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "not_granted", "{body}");
    assert_eq!(window_session_count(&server).await, 1);

    // An account that may not open File Station gives no consent for it and
    // gets no window of it, whatever the database says.
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{}/access-rules", bob.user_id),
            Some(json!({"folderRules": [], "appRules": [
                {"appId": "files", "rule": "none"},
                {"appId": "agent", "rule": "allow"},
            ]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = allow_window(&server, &bob, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    force_consent(&server, bob.user_id, "agent", "files").await;
    let (status, body) = open_window(&server, &agent, bob.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(window_session_count(&server).await, 1);
}

/// Audit: apphost/window-session-unbound-user
/// A File Station window session reaches File Station and the few reads its
/// window frame needs: every account, password, 2FA, session, terminal,
/// update and package route answers 403. `/api/auth/me` gives it a CSRF
/// token, which works on its allowed routes only, and CSRF and Origin still
/// hold there. It signs in from this server only.
#[tokio::test]
async fn a_window_session_reaches_only_its_own_app() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let agent = agent_app(&server).await;
    allow_agent(&server, alice.user_id).await;
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, made) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let window = window_session(&server, &made, alice.user_id).await;

    let (status, _, me) = server
        .request("GET", "/api/auth/me", None, window.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["window"], true);
    assert_eq!(me["windowApp"], "files");
    assert_eq!(me["permissions"]["apps"]["files"]["allowed"], true);
    assert_eq!(me["permissions"]["apps"]["mail"]["allowed"], false);

    // Its own app, with the CSRF token /api/auth/me gave.
    let (status, _, body) = server
        .request("GET", "/api/files/roots", None, window.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/from-the-window"})),
            window.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // CSRF and Origin still hold on its own routes.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/no-token"})),
            window.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let mut cross = window.headers_with_csrf();
    cross.insert(header::ORIGIN, "https://evil.example".parse().unwrap());
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/cross-site"})),
            cross,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // Other apps' routes and everything about the account: 403, with the
    // valid CSRF token.
    for (method, path, body) in [
        ("GET", "/api/mail", None),
        ("GET", "/api/mail/threads", None),
        ("GET", "/api/monitor/snapshot", None),
        ("GET", "/api/logs", None),
        ("GET", "/api/users", None),
        (
            "POST",
            "/api/users",
            Some(json!({"username": "eve", "password": USER_PASSWORD})),
        ),
        ("GET", &format!("/api/users/{}", alice.user_id), None),
        (
            "POST",
            "/api/auth/password",
            Some(json!({"currentPassword": USER_PASSWORD, "newPassword": "Taken-Over-123!"})),
        ),
        ("GET", "/api/auth/2fa", None),
        ("POST", "/api/auth/2fa/setup", None),
        (
            "POST",
            "/api/auth/2fa/confirm",
            Some(json!({"code": "000000"})),
        ),
        (
            "POST",
            "/api/auth/2fa/disable",
            Some(json!({"password": USER_PASSWORD})),
        ),
        (
            "POST",
            "/api/auth/2fa/recovery-codes",
            Some(json!({"password": USER_PASSWORD})),
        ),
        ("GET", "/api/auth/sessions", None),
        ("DELETE", "/api/auth/sessions", None),
        ("DELETE", "/api/auth/sessions/some-id", None),
        ("GET", "/api/auth/window-consents", None),
        (
            "POST",
            "/api/auth/window-consents",
            Some(json!({"caller": "agent", "app": "mail", "password": USER_PASSWORD})),
        ),
        ("POST", "/api/auth/logout", None),
        ("GET", "/api/terminal", None),
        ("POST", "/api/terminal/setup", None),
        ("GET", "/api/terminal/ws", None),
        ("GET", "/api/system/update", None),
        ("POST", "/api/system/update", None),
        ("GET", "/api/packages", None),
        ("POST", "/api/packages/check", None),
        ("GET", "/api/settings", None),
        ("GET", "/api/studio/domains", None),
        ("PUT", "/api/appearance", Some(json!({"theme": "dark"}))),
        ("GET", "/api/ai/chats", None),
    ] {
        let (status, _, answer) = server
            .request(method, path, body, window.headers_with_csrf())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {answer}");
    }
    // ... and her password is unchanged.
    server.login("alice", USER_PASSWORD).await;

    // From anywhere but this server it signs nothing in.
    let mut outside = window.headers();
    outside.insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
    let (status, _, body) = server.request("GET", "/api/auth/me", None, outside).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    // The person's own sessions work from anywhere, as before.
    let mut theirs = alice.headers();
    theirs.insert("x-forwarded-for", "203.0.113.9".parse().unwrap());
    let (status, _, body) = server.request("GET", "/api/auth/me", None, theirs).await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Audit: apphost/window-session-unbound-user
/// An administrator with 2FA gives a consent with the password and a 2FA
/// code; the window session it opens still reaches no administration.
#[tokio::test]
async fn an_administrators_window_reaches_no_administration() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let agent = agent_app(&server).await;
    let (status, _, setup) = server
        .request(
            "POST",
            "/api/auth/2fa/setup",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{setup}");
    let secret = rast::auth::totp::base32_decode(setup["secret"].as_str().unwrap()).unwrap();
    let code = rast::auth::totp::code_for_step(&secret, (rast::db::now_secs() as u64) / 30);
    let (status, _, confirmed) = server
        .request(
            "POST",
            "/api/auth/2fa/confirm",
            Some(json!({"code": code, "password": ADMIN_PASSWORD})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{confirmed}");
    let recovery: Vec<String> = confirmed["recoveryCodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c.as_str().unwrap().to_string())
        .collect();

    // Password alone, or with a wrong code: no consent.
    for code in ["", "000000", "not-a-recovery-code"] {
        let (status, body) =
            allow_window(&server, &admin, "agent", "files", ADMIN_PASSWORD, code).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{code:?}: {body}");
    }
    let (status, body) = open_window(&server, &agent, admin.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // Password and a 2FA code: consent.
    let (status, body) = allow_window(
        &server,
        &admin,
        "agent",
        "files",
        ADMIN_PASSWORD,
        &recovery[0],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, made) = open_window(&server, &agent, admin.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let window = window_session(&server, &made, admin.user_id).await;

    let (status, _, body) = server
        .request("GET", "/api/files/roots", None, window.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (method, path) in [
        ("GET", "/api/users"),
        ("POST", "/api/users"),
        ("GET", "/api/settings"),
        ("GET", "/api/groups"),
        ("GET", "/api/shares"),
        ("GET", "/api/backups"),
        ("GET", "/api/apps"),
        ("GET", "/api/mail/admin"),
        ("GET", "/api/terminal"),
        ("GET", "/api/packages"),
        ("GET", "/api/system/update"),
        ("GET", "/api/auth/sessions"),
    ] {
        let (status, _, answer) = server
            .request(method, path, Some(json!({})), window.headers_with_csrf())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {answer}");
    }
    // Nor does any consent row open an administration window for them.
    for app in SENSITIVE {
        force_consent(&server, admin.user_id, "agent", app).await;
        let (status, body) = open_window(&server, &agent, admin.user_id, Some(app)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{app}: {body}");
    }
}

/// Read an SSE body until `want` shows up; `None` when the stream ended.
async fn read_sse_until(
    body: &mut Body,
    want: &str,
    within: std::time::Duration,
) -> Option<String> {
    let mut text = String::new();
    let deadline = tokio::time::Instant::now() + within;
    while !text.contains(want) {
        match tokio::time::timeout_at(deadline, body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    text.push_str(&String::from_utf8_lossy(&data));
                }
            }
            Ok(Some(Err(_))) | Ok(None) => return None,
            Err(_) => panic!("no {want:?} within {within:?}: {text}"),
        }
    }
    Some(text)
}

/// Audit: apphost/window-session-unbound-user
/// A File Station window's event stream carries File Station's events of
/// its account and nothing else: no other app's, no other account's.
#[tokio::test]
async fn a_window_event_stream_carries_its_own_app_only() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.user_id("bob").await;
    let agent = agent_app(&server).await;
    allow_agent(&server, alice.user_id).await;
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, made) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let window = window_session(&server, &made, alice.user_id).await;

    let mut window_stream = open_sse(&server, &window).await;
    let mut own_stream = open_sse(&server, &alice).await;
    let second = std::time::Duration::from_secs(5);
    read_sse_until(&mut window_stream, "event: hello", second)
        .await
        .expect("hello");
    read_sse_until(&mut own_stream, "event: hello", second)
        .await
        .expect("hello");

    let events = &server.state.events;
    events.publish_user("mail.changed", alice.user_id, json!({"mark": "alice-mail"}));
    events.publish_user(
        "notification",
        alice.user_id,
        json!({"mark": "alice-notice"}),
    );
    events.publish_user(
        "desktop.session",
        alice.user_id,
        json!({"mark": "alice-desktop"}),
    );
    events.publish_user("ai.chat", alice.user_id, json!({"mark": "alice-agent"}));
    events.publish_user("file.changed", bob, json!({"mark": "bob-file"}));
    events.publish("notice", json!({"mark": "everyone-notice"}));
    events.publish_user("file.changed", alice.user_id, json!({"mark": "alice-file"}));

    let window_text = read_sse_until(&mut window_stream, "alice-file", second)
        .await
        .expect("the window's own app event");
    for other in [
        "alice-mail",
        "alice-notice",
        "alice-desktop",
        "alice-agent",
        "bob-file",
        "everyone-notice",
    ] {
        assert!(
            !window_text.contains(other),
            "{other} reached the window: {window_text}"
        );
    }
    // Her own session hears them (the filter is the window's).
    let own_text = read_sse_until(&mut own_stream, "alice-file", second)
        .await
        .expect("own stream");
    assert!(own_text.contains("alice-mail"), "{own_text}");
    assert!(own_text.contains("alice-desktop"), "{own_text}");
}

/// Audit: apphost/window-session-unbound-user
/// Withdrawing the consent, a change of the account's role or its access to
/// the app, or turning the account off ends the window session at once
/// (its event stream too, without waiting for the 20-second check).
#[tokio::test]
async fn window_sessions_end_when_consent_role_access_or_account_change() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let id = alice.user_id;
    let agent = agent_app(&server).await;
    allow_agent(&server, id).await;
    let second = std::time::Duration::from_secs(5);
    let open = || async {
        let (status, made) = open_window(&server, &agent, id, Some("files")).await;
        assert_eq!(status, StatusCode::OK, "{made}");
        window_session(&server, &made, id).await
    };
    let works = |window: &Session| {
        let headers = window.headers();
        let server = &server;
        async move {
            server
                .request("GET", "/api/files/roots", None, headers)
                .await
                .0
        }
    };

    // Withdrawing the consent.
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let window = open().await;
    assert_eq!(works(&window).await, StatusCode::OK);
    let mut stream = open_sse(&server, &window).await;
    read_sse_until(&mut stream, "event: hello", second)
        .await
        .expect("hello");
    let (status, _, body) = server
        .request(
            "DELETE",
            "/api/auth/window-consents/agent/files",
            None,
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(works(&window).await, StatusCode::UNAUTHORIZED);
    read_sse_until(&mut stream, "event: session.revoked", second)
        .await
        .expect("the stream hears it at once");
    let (status, body) = open_window(&server, &agent, id, Some("files")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A change of her access to the app.
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let window = open().await;
    let mut stream = open_sse(&server, &window).await;
    read_sse_until(&mut stream, "event: hello", second)
        .await
        .expect("hello");
    let rules = |rule: &str| {
        json!({"folderRules": [], "appRules": [
            {"appId": "files", "rule": rule},
            {"appId": "agent", "rule": "allow"},
        ]})
    };
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{id}/access-rules"),
            Some(rules("none")),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(works(&window).await, StatusCode::UNAUTHORIZED);
    read_sse_until(&mut stream, "event: session.revoked", second)
        .await
        .expect("the stream hears it at once");
    let (status, _, body) = server
        .request(
            "PUT",
            &format!("/api/users/{id}/access-rules"),
            Some(json!({"folderRules": [], "appRules": [{"appId": "agent", "rule": "allow"}]})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A change of her role.
    let window = open().await;
    assert_eq!(works(&window).await, StatusCode::OK);
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/users/{id}"),
            Some(json!({"role": "admin"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(works(&window).await, StatusCode::UNAUTHORIZED);
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/users/{id}"),
            Some(json!({"role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Turning the account off.
    let window = open().await;
    assert_eq!(works(&window).await, StatusCode::OK);
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/users/{id}"),
            Some(json!({"active": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(works(&window).await, StatusCode::UNAUTHORIZED);

    let open_windows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sessions WHERE window_app IS NOT NULL AND revoked_at IS NULL",
    )
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    assert_eq!(open_windows, 0);
}

/// Audit: apphost/window-session-ttl-not-capped
/// A window session ends 12 hours after it opened, however it is used.
#[tokio::test]
async fn window_sessions_last_twelve_hours_from_their_start() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let agent = agent_app(&server).await;
    allow_agent(&server, alice.user_id).await;
    let (status, body) = allow_window(&server, &alice, "agent", "files", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let before = rast::db::now_ms();
    let (status, made) = open_window(&server, &agent, alice.user_id, Some("files")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let hour = 3_600_000;
    let expires = made["expiresAt"].as_i64().unwrap();
    assert!(
        expires >= before + 12 * hour && expires <= rast::db::now_ms() + 12 * hour,
        "{} h",
        (expires - before) as f64 / hour as f64
    );
    let window = window_session(&server, &made, alice.user_id).await;
    let session_id = made["sessionId"].as_str().unwrap().to_string();

    // Used again an hour on, eleven hours later: the end stays where it was.
    for hours_ago in [1, 11] {
        sqlx::query(
            "UPDATE sessions SET created_at = ?, last_seen_at = ?, expires_at = ? WHERE id = ?",
        )
        .bind(rast::db::now_ms() - hours_ago * hour)
        .bind(rast::db::now_ms() - hours_ago * hour)
        .bind(rast::db::now_ms() - hours_ago * hour + 12 * hour)
        .bind(&session_id)
        .execute(&server.state.db)
        .await
        .unwrap();
        let stored: i64 = sqlx::query_scalar("SELECT expires_at FROM sessions WHERE id = ?")
            .bind(&session_id)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
        let (status, _, me) = server
            .request("GET", "/api/auth/me", None, window.headers())
            .await;
        assert_eq!(status, StatusCode::OK, "{me}");
        assert_eq!(me["sessionExpiresAt"].as_i64(), Some(stored));
        let after: i64 = sqlx::query_scalar("SELECT expires_at FROM sessions WHERE id = ?")
            .bind(&session_id)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
        assert_eq!(after, stored, "use moved the end of a window session");
    }

    // Twelve hours after it opened it is over, whatever expires_at says.
    sqlx::query(
        "UPDATE sessions SET created_at = ?, last_seen_at = ?, expires_at = ? WHERE id = ?",
    )
    .bind(rast::db::now_ms() - 12 * hour - 1000)
    .bind(rast::db::now_ms() - 1000)
    .bind(rast::db::now_ms() + 24 * hour)
    .bind(&session_id)
    .execute(&server.state.db)
    .await
    .unwrap();
    let (status, _, body) = server
        .request("GET", "/api/auth/me", None, window.headers())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
}

/// One SMTP client connection, read a reply at a time.
struct SmtpClient {
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::net::tcp::OwnedReadHalf>>,
    write: tokio::net::tcp::OwnedWriteHalf,
}

impl SmtpClient {
    async fn open(port: u16) -> (Self, String) {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let (read, write) = stream.into_split();
        let mut client = Self {
            lines: BufReader::new(read).lines(),
            write,
        };
        let greeting = client.reply().await;
        (client, greeting)
    }

    async fn reply(&mut self) -> String {
        let mut text = String::new();
        loop {
            let Ok(Some(line)) = self.lines.next_line().await else {
                return text;
            };
            text.push_str(&line);
            text.push('\n');
            if line.as_bytes().get(3) != Some(&b'-') {
                return text;
            }
        }
    }

    async fn send(&mut self, text: &str) {
        use tokio::io::AsyncWriteExt;
        self.write.write_all(text.as_bytes()).await.unwrap();
    }

    async fn say(&mut self, command: &str) -> String {
        self.send(&format!("{command}\r\n")).await;
        self.reply().await
    }

    /// EHLO, MAIL and RCPT to dana@, then DATA: its reply.
    async fn start_data(&mut self) -> String {
        assert!(self.say("EHLO sender.invalid").await.starts_with("250"));
        assert!(self
            .say("MAIL FROM:<sari@sender.invalid>")
            .await
            .starts_with("250"));
        assert!(self
            .say("RCPT TO:<dana@lufria.tech>")
            .await
            .starts_with("250"));
        self.say("DATA").await
    }
}

/// Audit: src/mail/smtpd.rs:serve:data-buffer-aggregate-exhaustion
/// Anonymous SMTP clients cannot hold 25 MiB message buffers in every one
/// of the listener's sessions: only a few messages arrive at once, the
/// others are asked to try again later (4xx) before they send anything.
#[tokio::test]
async fn smtp_messages_arriving_at_once_are_bounded() {
    // smtpd::MAX_DATA_AT_ONCE
    const AT_ONCE: usize = 4;
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": true, "port": 0, "bind": "127.0.0.1", "hostname": "mail.lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let port = body["server"]["status"]["port"].as_u64().unwrap() as u16;

    let mut held = Vec::new();
    for n in 0..AT_ONCE {
        let (mut client, _) = SmtpClient::open(port).await;
        let reply = client.start_data().await;
        assert!(reply.starts_with("354"), "{n}: {reply}");
        client.send("Subject: held\r\n").await;
        held.push(client);
    }
    let (mut extra, _) = SmtpClient::open(port).await;
    let reply = extra.start_data().await;
    assert!(reply.starts_with("452"), "{reply}");

    // A finished message makes room again.
    let mut first = held.remove(0);
    first
        .send("Message-ID: <held-0@sender.invalid>\r\n\r\nbody\r\n")
        .await;
    assert!(first.say(".").await.starts_with("250"));
    let reply = extra.say("DATA").await;
    assert!(reply.starts_with("354"), "{reply}");
    extra
        .send("Subject: next\r\nMessage-ID: <next@sender.invalid>\r\n\r\nbody\r\n")
        .await;
    assert!(extra.say(".").await.starts_with("250"));
}

/// Audit: src/mail/smtpd.rs:serve:data-buffer-aggregate-exhaustion
/// (storage half). Anonymous mail never fills the data directory's disk:
/// short of the reserve, SMTP says "try again later" before DATA and the
/// other ways in store nothing.
#[tokio::test]
async fn mail_is_not_stored_when_the_disk_is_short_of_room() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": true, "port": 0, "bind": "127.0.0.1", "hostname": "mail.lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let port = body["server"]["status"]["port"].as_u64().unwrap() as u16;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/inbound/secret",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().unwrap().to_string();
    let stored = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mail_messages")
            .fetch_one(&server.state.db)
            .await
            .unwrap()
    };
    let before = stored().await;

    // No file system has this much free.
    server.state.mail.set_storage_reserve(Some(u64::MAX / 4));
    let (mut client, _) = SmtpClient::open(port).await;
    let reply = client.start_data().await;
    assert!(reply.starts_with("452 4.3.1"), "{reply}");
    let raw = b"From: Sari <sari@example.com>\r\nTo: dana@lufria.tech\r\nSubject: Full\r\nMessage-ID: <full-1@example.com>\r\n\r\nhi\r\n";
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dana@lufria.tech",
        raw,
    )
    .await;
    assert!(status.is_server_error(), "{status}: {body}");
    assert_eq!(stored().await, before);

    // With room again, mail comes in.
    server.state.mail.set_storage_reserve(None);
    let reply = client.say("DATA").await;
    assert!(reply.starts_with("354"), "{reply}");
    client
        .send("Subject: room\r\nMessage-ID: <room@sender.invalid>\r\n\r\nbody\r\n")
        .await;
    assert!(client.say(".").await.starts_with("250"));
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dana@lufria.tech",
        raw,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(stored().await, before + 2);
}

/// Audit: mail.thread.read.single-address-check
/// A conversation shows only the messages of addresses the reader holds:
/// a draft moved to the reader's own address does not keep a shared
/// conversation open after the reader leaves that address.
#[tokio::test]
async fn conversations_show_only_held_addresses() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("bob", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let bob = server.login("bob", USER_PASSWORD).await;
    let dev = mail_with_shared_address(&server, &admin, &[alice.user_id, bob.user_id]).await;
    let bob_own: i64 =
        sqlx::query_scalar("SELECT id FROM mail_addresses WHERE kind = 'personal' AND user_id = ?")
            .bind(bob.user_id)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/inbound/secret",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().unwrap().to_string();
    // Dated ahead, so a draft made now sorts before it.
    let date = (chrono::Utc::now() + chrono::Duration::hours(20)).to_rfc2822();
    let raw = format!(
        "From: Sari <sari@example.com>\r\nTo: dev@lufria.tech\r\nSubject: Salaries 2027\r\n\
         Date: {date}\r\nMessage-ID: <salaries@example.com>\r\n\r\nCONFIDENTIAL-FIGURES\r\n"
    );
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let inbound = body["id"].as_i64().unwrap();

    // bob drafts a reply from dev@, then moves the draft to his own address.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(json!({"from": dev, "to": ["sari@example.com"], "subject": "Re", "text": "x", "html": "", "replyTo": inbound})),
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let draft = body["id"].as_i64().unwrap();
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/drafts",
            Some(json!({"draftId": draft, "from": bob_own, "to": ["sari@example.com"], "subject": "Re", "text": "x", "html": "", "replyTo": inbound})),
            bob.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let thread: i64 = sqlx::query_scalar("SELECT thread_id FROM mail_messages WHERE id = ?")
        .bind(inbound)
        .fetch_one(&server.state.db)
        .await
        .unwrap();

    // bob leaves dev@.
    sqlx::query("DELETE FROM group_members WHERE user_id = ?")
        .bind(bob.user_id)
        .execute(&server.state.db)
        .await
        .unwrap();

    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            bob.headers(),
        )
        .await;
    assert!(
        !body.to_string().contains("CONFIDENTIAL-FIGURES")
            && !body.to_string().contains("Salaries 2027"),
        "{status}: {body}"
    );
    let (_, _, body) = server
        .request("GET", "/api/mail/threads?folder=inbox", None, bob.headers())
        .await;
    assert!(!body.to_string().contains("Salaries 2027"), "{body}");
    // ... and leaves it unread for those who hold it.
    let seen: bool = sqlx::query_scalar("SELECT seen FROM mail_messages WHERE id = ?")
        .bind(inbound)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert!(!seen);

    // alice still reads it.
    let (status, _, body) = server
        .request(
            "GET",
            &format!("/api/mail/threads/{thread}?folder=inbox"),
            None,
            alice.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.to_string().contains("CONFIDENTIAL-FIGURES"), "{body}");
}

/// Audit: src/mail/smtpd.rs:check:dmarc-timeout-fail-open
/// A sender cannot slip past DMARC by making its checks slow: many DKIM
/// signatures are refused before any lookup, and checks that do not
/// finish defer the message (451) instead of taking it unchecked.
#[tokio::test]
async fn smtp_checks_that_cannot_finish_never_let_mail_in_unchecked() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/server",
            Some(json!({"receive": true, "port": 0, "bind": "127.0.0.1", "hostname": "mail.lufria.tech"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let port = body["server"]["status"]["port"].as_u64().unwrap() as u16;
    let stored = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM mail_messages")
            .fetch_one(&server.state.db)
            .await
            .unwrap()
    };
    let before = stored().await;

    // Twenty signatures, each a lookup in the sender's DNS.
    let (mut client, _) = SmtpClient::open(port).await;
    assert!(client.start_data().await.starts_with("354"));
    let mut message = String::new();
    for n in 0..20 {
        message.push_str(&format!(
            "DKIM-Signature: v=1; a=rsa-sha256; d=sender.invalid; s=s{n}; h=from; bh=AAAA; b=AAAA\r\n"
        ));
    }
    message.push_str("From: <ceo@sender.invalid>\r\nSubject: wire\r\nMessage-ID: <dkim@sender.invalid>\r\n\r\npay\r\n");
    client.send(&message).await;
    let reply = client.say(".").await;
    assert!(reply.starts_with("550 5.7.1"), "{reply}");

    // Checks that run out of time defer the message.
    server
        .state
        .mail
        .set_check_timeout(Some(std::time::Duration::ZERO));
    let (mut client, _) = SmtpClient::open(port).await;
    assert!(client.start_data().await.starts_with("354"));
    client
        .send("From: <ceo@sender.invalid>\r\nSubject: slow\r\nMessage-ID: <slow@sender.invalid>\r\n\r\nhi\r\n")
        .await;
    let reply = client.say(".").await;
    assert!(reply.starts_with("451"), "{reply}");
    assert_eq!(stored().await, before);
}

/// Audit: src/api/auth.rs:change-password:unthrottled-current-password-check
/// A signed-in session cannot guess the account's password without limit
/// through the password change: the guesses count against the account's
/// sign-in attempts.
#[tokio::test]
async fn password_change_guesses_are_limited() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let change =
        |current: &str| json!({"currentPassword": current, "newPassword": "a-new-long-password-1"});
    for n in 0..10 {
        let (status, _, body) = server
            .request(
                "POST",
                "/api/auth/password",
                Some(change(&format!("guess-{n}"))),
                alice.headers_with_csrf(),
            )
            .await;
        // Not a 401: that is an ended session, and the desktop signs out on it.
        assert_eq!(status, StatusCode::FORBIDDEN, "{n}: {body}");
    }
    // Even the right password waits now.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/auth/password",
            Some(change(USER_PASSWORD)),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
}

/// Audit: src/api/studio.rs:handle_deployed:owner-deactivation-not-revoked
/// A Studio project runs and is served only while its owner is an active
/// administrator: demoting or deactivating the owner stops and undeploys
/// it, and a project whose owner lost those rights any other way is not
/// served.
#[tokio::test]
async fn studio_apps_end_with_their_owners_rights() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("ops", ADMIN_PASSWORD, Role::Admin).await;
    server.create_user("dev", ADMIN_PASSWORD, Role::Admin).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    let deploy = |owner: &'static str| {
        let (server, pro) = (&server, &pro);
        async move {
            let owner_id = server.user_id(owner).await;
            let site = server.state.storage.homes_root.join(owner).join("site");
            std::fs::create_dir_all(&site).unwrap();
            std::fs::write(site.join("index.html"), format!("<p>{owner} app</p>")).unwrap();
            let (id, slug) =
                engine_deploy_folder_pages(server, pro, owner_id, owner, "/site", "", "public")
                    .await;
            let (status, _, body) = server
                .request("GET", &format!("/app/{slug}/"), None, HeaderMap::new())
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            (id, slug)
        }
    };
    let (ops_project, ops_slug) = deploy("ops").await;
    let (_, dev_slug) = deploy("dev").await;

    // Demoted in Control Panel: stopped and undeployed.
    let ops = server.user_id("ops").await;
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/users/{ops}"),
            Some(json!({"role": "user"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, _) = server
        .request("GET", &format!("/app/{ops_slug}/"), None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let deployed: bool = sqlx::query_scalar("SELECT deployed FROM sandbox_projects WHERE id = ?")
        .bind(&ops_project)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert!(!deployed);

    // Rights lost another way (an older RAST, the CLI): not served either.
    sqlx::query("UPDATE users SET active = 0 WHERE username = 'dev'")
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, _, _) = server
        .request("GET", &format!("/app/{dev_slug}/"), None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Audit: src/apphost/host_api.rs:files-bytes-resolved-path-reopen
/// An account that swaps a file of its own for a link while an app reads
/// it through the host never gets the link's target: the host reads the
/// file it checked, through one descriptor that follows no link.
#[tokio::test]
async fn host_api_bytes_never_follow_a_swapped_link() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let id = server.user_id("alice").await;
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let home = server.state.storage.homes_root.join("alice");
    std::fs::create_dir_all(home.join("docs")).unwrap();
    let secret = server
        .state
        .storage
        .homes_root
        .parent()
        .unwrap()
        .join("not-alices.txt");
    std::fs::write(&secret, b"SECRET OUTSIDE ALICE'S FILES").unwrap();
    let target = home.join("docs/swap.txt");
    std::fs::write(&target, b"alice's own text").unwrap();

    // Alice (say, in a sandbox shell) flips the name between her file and
    // a link to the secret, as fast as she can.
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flipper = {
        let stop = stop.clone();
        let (target, secret) = (target.clone(), secret.clone());
        let docs = home.join("docs");
        std::thread::spawn(move || {
            let (file, link) = (docs.join(".file"), docs.join(".link"));
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = std::fs::write(&file, b"alice's own text");
                let _ = std::fs::rename(&file, &target);
                let _ = std::os::unix::fs::symlink(&secret, &link);
                let _ = std::fs::rename(&link, &target);
            }
            let _ = std::fs::remove_file(&link);
        })
    };
    let read = |host: axum::Router| async move {
        let request = Request::builder()
            .method("POST")
            .uri("/v1/files/bytes")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                json!({"userId": id, "path": "/docs/swap.txt"}).to_string(),
            ))
            .unwrap();
        let response = host.oneshot(request).await.unwrap();
        let status = response.status();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (status, body.to_vec())
    };
    let mut leaked = 0;
    for _ in 0..3000 {
        let (_, body) = read(host.clone()).await;
        if body.windows(6).any(|w| w == b"SECRET") {
            leaked += 1;
        }
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    flipper.join().unwrap();
    assert_eq!(leaked, 0, "the link's target came back {leaked} times");
    // Once the name holds her file again, it reads as before.
    std::fs::remove_file(&target).unwrap();
    std::fs::write(&target, b"alice's own text").unwrap();
    let (status, body) = read(host.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, b"alice's own text");
}

/// Audit: storage/shares/create-reuses-live-container
/// A new shared folder never takes the folder of a live one: renaming
/// "Team" to "Old Team" and creating a new "Team" gives the new share its
/// own, empty folder, so the new members never see the old share's files.
/// Two screens have one document open, and both save it.
#[tokio::test]
async fn a_save_writes_over_nobody_elses() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let save = |words: &'static str, was: Option<i64>| {
        let (server, alice) = (&server, &alice);
        async move {
            let was = was.map(|was| format!("&was={was}")).unwrap_or_default();
            let (status, bytes) = server
                .request_raw(
                    "POST",
                    &format!("/api/files/upload?dir=/&name=report.txt&overwrite=true{was}"),
                    words.as_bytes().to_vec(),
                    "text/plain",
                    alice.headers_with_csrf(),
                )
                .await;
            // (Two files of one moment would have the same time.)
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        }
    };
    let read = || async {
        let path = "/api/files/download?path=/report.txt";
        let (status, headers, words) = server.request("GET", path, None, alice.headers()).await;
        assert_eq!(status, StatusCode::OK);
        let version = headers["x-rast-modified"].to_str().unwrap();
        (
            version.parse::<i64>().unwrap(),
            words.as_str().unwrap().to_string(),
        )
    };
    let (status, first) = save("as it was", None).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (began, words) = read().await;
    assert_eq!(words, "as it was");
    assert_eq!(first["modifiedAt"], began);

    let (status, one) = save("one's words", Some(began)).await;
    assert_eq!(status, StatusCode::OK, "{one}");
    let (status, refused) = save("the other's", Some(began)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "changed");
    let (now, words) = read().await;
    assert_eq!(words, "one's words");
    assert_eq!(one["modifiedAt"], now);
    // Who read it again saves it; who asks for nothing writes over it, as before.
    let (status, two) = save("both", Some(now)).await;
    assert_eq!(status, StatusCode::OK, "{two}");
    let (status, any) = save("whatever is there", None).await;
    assert_eq!(status, StatusCode::OK, "{any}");
}

#[tokio::test]
async fn a_new_share_never_takes_a_live_shares_folder() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let team = create_share(&server, &admin, "Team").await;
    let team_id = team["id"].as_str().unwrap().to_string();
    let container = |id: String| {
        let server = &server;
        async move {
            let path: String = sqlx::query_scalar("SELECT container_path FROM shares WHERE id = ?")
                .bind(id)
                .fetch_one(&server.state.db)
                .await
                .unwrap();
            server.state.storage.shared_container_dir(&path)
        }
    };
    let old_dir = container(team_id.clone()).await;
    std::fs::write(old_dir.join("salaries.txt"), b"private").unwrap();
    let (status, _, body) = server
        .request(
            "PATCH",
            &format!("/api/shares/{team_id}"),
            Some(json!({"name": "Old Team"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let new_team = create_share(&server, &admin, "Team").await;
    let new_dir = container(new_team["id"].as_str().unwrap().to_string()).await;
    assert_ne!(new_dir, old_dir);
    assert!(!new_dir.join("salaries.txt").exists());
    assert!(old_dir.join("salaries.txt").exists());
    assert_eq!(new_team["name"], "Team");
}

/// Audit: src/api/events.rs:session-revoked-stream-not-closed
/// Once the event stream tells a browser its session ended, the stream
/// ends too: nothing published for the account afterwards reaches it.
#[tokio::test]
async fn the_event_stream_ends_with_its_session() {
    use http_body_util::BodyExt;
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/events")
        .header(
            header::COOKIE,
            alice.cookie.parse::<axum::http::HeaderValue>().unwrap(),
        )
        .body(Body::empty())
        .unwrap();
    let response = server.app.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut body = response.into_body();
    // Read until `want` shows up; `None` when the stream ended first.
    async fn read_until(
        body: &mut Body,
        want: &str,
        within: std::time::Duration,
    ) -> Option<String> {
        let mut text = String::new();
        let deadline = tokio::time::Instant::now() + within;
        while !text.contains(want) {
            match tokio::time::timeout_at(deadline, body.frame()).await {
                Ok(Some(Ok(frame))) => {
                    if let Ok(data) = frame.into_data() {
                        text.push_str(&String::from_utf8_lossy(&data));
                    }
                }
                Ok(Some(Err(_))) | Ok(None) => return None,
                Err(_) => panic!("no {want:?} within {within:?}: {text}"),
            }
        }
        Some(text)
    }
    read_until(&mut body, "event: hello", std::time::Duration::from_secs(5))
        .await
        .expect("hello");

    let (status, _, _) = server
        .request("POST", "/api/auth/logout", None, alice.headers_with_csrf())
        .await;
    assert!(status.is_success());
    // The stream looks at its session every 20 s.
    read_until(
        &mut body,
        "event: session.revoked",
        std::time::Duration::from_secs(30),
    )
    .await
    .expect("session.revoked");

    server.state.events.publish_user(
        "user.changed",
        alice.user_id,
        json!({"userId": alice.user_id, "event": "after-revocation"}),
    );
    let mut rest = String::new();
    let ended = loop {
        match tokio::time::timeout(std::time::Duration::from_secs(3), body.frame()).await {
            Ok(Some(Ok(frame))) => {
                if let Ok(data) = frame.into_data() {
                    rest.push_str(&String::from_utf8_lossy(&data));
                }
            }
            Ok(Some(Err(_))) | Ok(None) => break true,
            Err(_) => break false,
        }
    };
    assert!(!rest.contains("after-revocation"), "{rest}");
    assert!(ended, "the stream stayed open: {rest}");
}

/// Audit: src/api/auth.rs:login:success-resets-ip-limiter
/// Audit: src/security/autoblock.rs:signed_in-address-failure-budget-reset
/// Someone with an account of their own cannot wipe their address's failed
/// sign-ins by signing in between guesses: neither the per-address limit
/// nor Auto Block forgets the failures.
#[tokio::test]
async fn signing_in_never_forgives_an_addresss_failures() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server
        .create_user("mallory", USER_PASSWORD, Role::User)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let sign_in = |from: &'static str, username: String, password: &'static str| {
        let server = &server;
        async move {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-for", from.parse().unwrap());
            let (status, _, _) = server
                .request(
                    "POST",
                    "/api/auth/login",
                    Some(json!({"username": username, "password": password})),
                    headers,
                )
                .await;
            status
        }
    };

    // The per-address limit (10 tries in 5 minutes).
    let a = "198.51.100.20";
    for n in 0..9 {
        let status = sign_in(a, format!("ghost{n}"), "guess").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{n}");
    }
    assert_eq!(
        sign_in(a, "mallory".into(), USER_PASSWORD).await,
        StatusCode::OK
    );
    assert_eq!(
        sign_in(a, "ghost9".into(), "guess").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        sign_in(a, "ghost10".into(), "guess").await,
        StatusCode::TOO_MANY_REQUESTS
    );

    // Auto Block after 3 failures.
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/security/policy",
            Some(json!({"autoBlock": true, "blockAttempts": 3})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let b = "198.51.100.21";
    for n in 0..2 {
        assert_eq!(
            sign_in(b, format!("ghost{n}"), "guess").await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        sign_in(b, "mallory".into(), USER_PASSWORD).await,
        StatusCode::OK
    );
    sign_in(b, "ghost2".into(), "guess").await;
    // (The block itself is answered by a layer that reads the connection's
    // address, which these in-process requests do not carry.)
    let blocked = rast::security::autoblock::is_blocked(b.parse().unwrap());
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/security/policy",
            Some(json!({"autoBlock": false})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(blocked, "three failures from {b} must block it");
}

/// Audit: src/api/mail.rs:thread:state-changing-get-bypasses-csrf
/// Another site that sends the reader to a conversation (a link, a new
/// window) does not mark it read; RAST's own page and API clients do.
#[tokio::test]
async fn only_rast_itself_marks_a_conversation_read() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    mail_with_shared_address(&server, &admin, &[alice.user_id]).await;
    let (status, _, body) = server
        .request(
            "POST",
            "/api/mail/admin/inbound/secret",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let secret = body["secret"].as_str().unwrap().to_string();
    let raw = "From: Sari <sari@example.com>\r\nTo: dev@lufria.tech\r\nSubject: Hello\r\n\
               Message-ID: <hello@example.com>\r\n\r\nhi\r\n";
    let (status, body) = post_inbound(
        &server,
        &secret,
        "sari@example.com",
        "dev@lufria.tech",
        raw.as_bytes(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let message = body["id"].as_i64().unwrap();
    let (thread, seen): (i64, bool) =
        sqlx::query_as("SELECT thread_id, seen FROM mail_messages WHERE id = ?")
            .bind(message)
            .fetch_one(&server.state.db)
            .await
            .unwrap();
    assert!(!seen);
    let open = |site: Option<&'static str>| {
        let server = &server;
        let mut headers = alice.headers();
        if let Some(site) = site {
            headers.insert("sec-fetch-site", site.parse().unwrap());
        }
        async move {
            let (status, _, body) = server
                .request(
                    "GET",
                    &format!("/api/mail/threads/{thread}?folder=inbox"),
                    None,
                    headers,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            sqlx::query_scalar::<_, bool>("SELECT seen FROM mail_messages WHERE id = ?")
                .bind(message)
                .fetch_one(&server.state.db)
                .await
                .unwrap()
        }
    };
    assert!(
        !open(Some("cross-site")).await,
        "a cross-site visit marked it read"
    );
    assert!(
        !open(Some("same-site")).await,
        "a sibling site marked it read"
    );
    assert!(
        open(Some("same-origin")).await,
        "RAST's own page marks it read"
    );
    sqlx::query("UPDATE mail_messages SET seen = 0 WHERE id = ?")
        .bind(message)
        .execute(&server.state.db)
        .await
        .unwrap();
    assert!(open(None).await, "an API client marks it read");
}

/// Audit: src/api/auth.rs:login:account-wide-lockout (#13, owner decision B3)
/// Wrong passwords lock a name from the address they came from, not
/// everywhere: five failures from someone else's address never lock the
/// owner out. Only failures count; guessing from many addresses still meets
/// the per-account limit; and every answer is the same whether or not the
/// name has an account (or the account is disabled).
#[tokio::test]
async fn failed_sign_ins_lock_only_their_own_address() {
    let server = TestServer::start().await;
    server.create_user("sari", USER_PASSWORD, Role::User).await;
    server.create_user("budi", USER_PASSWORD, Role::User).await;
    sqlx::query("UPDATE users SET active = 0 WHERE username = 'budi'")
        .execute(&server.state.db)
        .await
        .unwrap();
    let sign_in = |from: String, username: &'static str, password: &'static str| {
        let server = &server;
        async move {
            let mut headers = HeaderMap::new();
            headers.insert("x-forwarded-for", from.parse().unwrap());
            let (status, _, body) = server
                .request(
                    "POST",
                    "/api/auth/login",
                    Some(json!({"username": username, "password": password})),
                    headers,
                )
                .await;
            (status, body["error"]["message"].clone())
        }
    };
    let answers = |from: &'static str, username: &'static str, password: &'static str| {
        let sign_in = &sign_in;
        async move {
            let mut out = Vec::new();
            for _ in 0..6 {
                out.push(sign_in(from.into(), username, password).await);
            }
            out
        }
    };

    // Five wrong passwords from the attacker's address lock "sari" there:
    // the fifth answers 429, and so does the next try, even a right one.
    let attacker = answers("198.51.100.40", "sari", "guess").await;
    let statuses: Vec<StatusCode> = attacker.iter().map(|(s, _)| *s).collect();
    assert_eq!(
        statuses,
        [
            StatusCode::UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::TOO_MANY_REQUESTS,
        ],
        "{attacker:?}"
    );
    assert_eq!(
        sign_in("198.51.100.40".into(), "sari", USER_PASSWORD)
            .await
            .0,
        StatusCode::TOO_MANY_REQUESTS
    );
    // The owner, from her own address, signs in with her password.
    let (status, message) = sign_in("198.51.100.41".into(), "sari", USER_PASSWORD).await;
    assert_eq!(status, StatusCode::OK, "{message}");

    // A name without an account, and a disabled account, answer exactly
    // the same way to the same wrong passwords.
    assert_eq!(answers("198.51.100.42", "nobody", "guess").await, attacker);
    assert_eq!(answers("198.51.100.43", "budi", "guess").await, attacker);
    // (Only the right password learns that an account is disabled.)
    let (status, message) = sign_in("198.51.100.44".into(), "budi", USER_PASSWORD).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(message, "account is disabled");

    // Guessing from many addresses: one try each never locks an address,
    // but the per-account limit (10 tries in 15 minutes) answers 429 from
    // the eleventh, for a real account and an unknown name alike.
    for username in ["sari", "nobody-else"] {
        for n in 0..10 {
            let (status, _) = sign_in(format!("203.0.113.{n}"), username, "guess").await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{username} {n}");
        }
        let (status, message) = sign_in("203.0.113.99".into(), username, USER_PASSWORD).await;
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{username}");
        assert_eq!(
            message, "too many login attempts for this account, try again later",
            "{username}"
        );
    }
}

/// Audit: studio/serve.rs:public_dir_symlink_escape (#38)
/// A project's public folder is served only when it resolves inside the
/// project: a `publicDir` that is a link to somewhere else publishes nothing
/// from there on the anonymous /app route.
#[tokio::test(flavor = "multi_thread")]
async fn a_web_app_is_served_from_its_releases() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let pro = engine_provider(&server, &admin).await;
    let site = server.state.storage.homes_root.join("admin/site");
    std::fs::create_dir_all(site.join(".well-known")).unwrap();
    std::fs::write(site.join("index.html"), "<p>one</p>").unwrap();
    std::fs::write(site.join(".env"), "SECRET=1").unwrap();
    std::fs::write(site.join(".well-known/security.txt"), "hello").unwrap();
    let page = |path: &'static str| {
        let server = &server;
        async move {
            let (status, _, body) = server.request("GET", path, None, HeaderMap::new()).await;
            (status, body.to_string())
        }
    };
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Site", "ownerId": admin_id, "folder": "/site"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let base = format!("/v1/engine/apps/{id}");
    assert_eq!(page("/app/site/").await.0, StatusCode::NOT_FOUND);

    let deploy_folder = || {
        let (server, pro, base) = (&server, &pro, &base);
        async move {
            let (_, body) = host_call(server, pro, "POST", &format!("{base}/releases"), None).await;
            let n = body["release"]["number"].as_u64().unwrap();
            let r = format!("{base}/releases/{n}");
            let (_, f) = host_call(
                server,
                pro,
                "POST",
                &format!("{r}/files"),
                Some(json!({"from": "folder"})),
            )
            .await;
            if f["ok"] != true {
                return (n, false);
            }
            let (_, p) = host_call(server, pro, "POST", &format!("{r}/pages"), None).await;
            if p["ok"] != true {
                return (n, false);
            }
            let (status, _) = host_call(
                server,
                pro,
                "POST",
                &format!("{base}/live"),
                Some(json!({"release": n})),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            (n, true)
        }
    };

    let (first, ok) = deploy_folder().await;
    assert!(ok && first == 1);
    assert!(page("/app/site/").await.1.contains("one"));
    // The project's hidden files are no pages; .well-known is.
    assert_eq!(page("/app/site/.env").await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        page("/app/site/.well-known/security.txt").await.0,
        StatusCode::OK
    );

    // An edit is online after the next deploy, and can be taken back.
    std::fs::write(site.join("index.html"), "<p>two</p>").unwrap();
    assert!(page("/app/site/").await.1.contains("one"));
    let (second, ok) = deploy_folder().await;
    assert!(ok && second == 2);
    assert!(page("/app/site/").await.1.contains("two"));
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{base}/live"),
        Some(json!({"release": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(page("/app/site/").await.1.contains("one"));

    // A release's folder that something replaced with a link serves nothing.
    let release = rast::studio::containers::release_dir(&server.state.config.data_dir, &id, 1);
    let outside = server.state.config.data_dir.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("index.html"), "<p>outside</p>").unwrap();
    std::fs::rename(release.join("app"), release.join("app.kept")).unwrap();
    std::os::unix::fs::symlink(&outside, release.join("app")).unwrap();
    let (status, served) = page("/app/site/").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{served}");
    assert!(!served.contains("outside"), "{served}");
    std::fs::remove_file(release.join("app")).unwrap();
    std::fs::rename(release.join("app.kept"), release.join("app")).unwrap();
    assert!(page("/app/site/").await.1.contains("one"));

    let (status, _) = host_call(
        &server,
        &pro,
        "GET",
        &format!("{base}/releases/1/log"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = host_call(
        &server,
        &pro,
        "GET",
        &format!("{base}/releases/99/log"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A deploy that fails leaves the live release.
    std::fs::remove_file(site.join("index.html")).unwrap();
    let (third, ok) = deploy_folder().await;
    assert!(!ok && third == 3);
    assert!(page("/app/site/").await.1.contains("one"));

    let (status, body) = host_call(&server, &pro, "POST", &format!("{base}/stop"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["stopped"], true, "{body}");
    assert_eq!(page("/app/site/").await.0, StatusCode::SERVICE_UNAVAILABLE);

    // Deleting it removes its releases and leaves the project's folder.
    let (status, _) = host_call(&server, &pro, "DELETE", &base, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(site.join(".env").is_file());
    let left = std::fs::read_dir(server.state.config.data_dir.join("webapps"))
        .unwrap()
        .count();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn a_web_app_is_packaged_from_its_own_pages() {
    let _list = APP_LIST.lock().await;
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let session = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let pro = engine_provider(&server, &session).await;
    let admin_user = rast::auth::AuthUser {
        id: admin_id,
        username: "admin".into(),
        display_name: "Admin".into(),
        role: Role::Admin,
        session_id: "test".into(),
        quota_bytes: 0,
        must_change_password: false,
        visit: None,
    };
    let home = server.state.storage.homes_root.join("admin");
    let site = home.join("site");
    for (file, text) in [
        ("site/index.html", "source"),
        ("site/pages/index.html", "pages"),
        ("site/pages/css/a.css", "a{}"),
        ("other/index.html", "other"),
    ] {
        std::fs::create_dir_all(home.join(file).parent().unwrap()).unwrap();
        std::fs::write(home.join(file), text).unwrap();
    }
    std::os::unix::fs::symlink("pages", site.join("www")).unwrap();
    std::os::unix::fs::symlink("../other", site.join("away")).unwrap();

    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({
            "name": "Site",
            "ownerId": admin_id,
            "folder": "/site",
            "visibility": "public",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let base = format!("/v1/engine/apps/{id}");
    let mut project = rast::studio::get_project(&server.state.db, &id)
        .await
        .unwrap()
        .unwrap();
    project.mode = "static".into();

    let packages = server.state.config.packages_dir().join("runtimes");
    let packaged = |version: &str, file: &str| {
        let web = packages.join("custom-site").join(version).join("web");
        std::fs::read_to_string(web.join(file)).ok()
    };

    // The project's folder; then a public folder, also by a link inside it.
    let body =
        rast::studio::package::package_as_rast_app(&server.state, &admin_user, &project, None)
            .await
            .expect("package 1.0.0");
    assert_eq!(body["version"], "1.0.0", "{body}");
    assert_eq!(packaged("1.0.0", "index.html").unwrap(), "source");
    assert_eq!(packaged("1.0.0", "pages/css/a.css").unwrap(), "a{}");
    assert_eq!(packaged("1.0.0", "www/index.html"), None);
    for (dir, pages) in [
        ("pages", Some("pages")),
        ("www", Some("pages")),
        ("away", None),
    ] {
        project.public_dir = dir.into();
        let version = format!("2.0-{dir}");
        let res = rast::studio::package::package_as_rast_app(
            &server.state,
            &admin_user,
            &project,
            Some(&version),
        )
        .await;
        match pages {
            Some(_) => assert!(res.is_ok(), "{dir}: {res:?}"),
            None => assert!(
                matches!(res, Err(rast::error::AppError::BadRequest(_))),
                "{dir}: {res:?}"
            ),
        }
        assert_eq!(packaged(&version, "index.html").as_deref(), pages, "{dir}");
    }

    // Once deployed, the pages of its live release.
    let (status, body) = host_call(&server, &pro, "POST", &format!("{base}/releases"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let number = body["release"]["number"].as_u64().unwrap();
    let release = format!("{base}/releases/{number}");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{release}/files"),
        Some(json!({"from": "folder"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{release}/pages"),
        Some(json!({"publicDir": "www"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{base}/live"),
        Some(json!({"release": number})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["liveRelease"], 1, "{body}");

    std::fs::write(site.join("pages/index.html"), "edited").unwrap();
    let project = rast::studio::get_project(&server.state.db, &id)
        .await
        .unwrap()
        .unwrap();
    let body = rast::studio::package::package_as_rast_app(
        &server.state,
        &admin_user,
        &project,
        Some("3.0.0"),
    )
    .await
    .expect("package 3.0.0");
    assert_eq!(body["version"], "3.0.0", "{body}");
    assert_eq!(packaged("3.0.0", "index.html").unwrap(), "pages");

    // A version names a folder of the package's own.
    let kept = server.state.config.data_dir.join("webapps");
    for version in ["../../../webapps", kept.to_str().unwrap(), ".."] {
        let res = rast::studio::package::package_as_rast_app(
            &server.state,
            &admin_user,
            &project,
            Some(version),
        )
        .await;
        assert!(
            matches!(res, Err(rast::error::AppError::BadRequest(_))),
            "{version}: {res:?}"
        );
    }
    assert_eq!(std::fs::read_dir(&kept).unwrap().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_web_app_answers_at_its_own_domain() {
    use tower::ServiceExt;

    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let session = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let pro = engine_provider(&server, &session).await;
    let site = server.state.storage.homes_root.join("admin/site");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "<head></head><p>shop</p>").unwrap();
    let call = |method: &'static str, path: String, body: Option<serde_json::Value>| {
        let (server, session) = (&server, &session);
        async move {
            let (status, _, body) = server
                .request(method, &path, body, session.headers_with_csrf())
                .await;
            (status, body)
        }
    };
    let visit = |host: &'static str, path: &'static str| {
        let router = rast::studio::domains::router((&server.state).into());
        async move {
            let request = axum::http::Request::get(path)
                .header("host", host)
                .body(axum::body::Body::empty())
                .unwrap();
            let answer = router.oneshot(request).await.unwrap();
            let status = answer.status();
            let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&body).into_owned())
        }
    };
    let (id, _) =
        engine_deploy_folder_pages(&server, &pro, admin_id, "Shop", "/site", "", "public").await;
    let base = format!("/v1/engine/apps/{id}");

    // A name under .invalid leads nowhere: the check says so.
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{base}/domains"),
        Some(json!({"domain": "Shop.Example.invalid."})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let domain = &body["domains"][0];
    assert_eq!(domain["domain"], "shop.example.invalid");
    assert_eq!(domain["state"], "waiting");
    assert!(domain["record"].is_null());
    let again = json!({"domain": "shop.example.invalid"});
    let (status, _) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{base}/domains"),
        Some(again),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Its record follows from where domains have to lead.
    let target = json!({"kind": "address", "value": "203.0.113.9"});
    let (status, body) = call("PUT", "/api/studio/domains".into(), Some(target)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = host_call(&server, &pro, "GET", &base, None).await;
    assert_eq!(body["domains"][0]["record"]["kind"], "A");
    let bad = json!({"kind": "tunnel", "value": "mine"});
    let (status, _) = call("PUT", "/api/studio/domains".into(), Some(bad)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The app is at the root of its domain, and nothing of RAST is there.
    let (status, page) = visit("shop.example.invalid:80", "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("shop") && !page.contains("<base"), "{page}");
    let (_, page) = visit("shop.example.invalid", "/api/auth/me").await;
    assert!(page.contains("shop") && !page.contains("csrf"), "{page}");
    let (_, answer) = visit("shop.example.invalid", "/.well-known/rast-web-app").await;
    assert_eq!(answer, server.state.studio.probe_answer);
    for path in [
        "/",
        "/app/shop/",
        "/api/auth/me",
        "/.well-known/rast-web-app",
    ] {
        assert_eq!(visit("other.example", path).await.0, StatusCode::NOT_FOUND);
    }

    // A web server asks before it gets a certificate.
    let ask = "/.well-known/rast-web-app-domain?domain=shop.example.invalid";
    assert_eq!(visit("127.0.0.1:8722", ask).await.0, StatusCode::OK);
    let ask = "/.well-known/rast-web-app-domain?domain=other.example";
    assert_eq!(visit("127.0.0.1:8722", ask).await.0, StatusCode::NOT_FOUND);

    // For people signed in to RAST: at RAST's address only.
    let auth = json!({"visibility": "auth"});
    host_call(&server, &pro, "PATCH", &base, Some(auth)).await;
    let (status, page) = visit("shop.example.invalid", "/").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(!page.contains("<p>shop"), "{page}");
    host_call(
        &server,
        &pro,
        "PATCH",
        &base,
        Some(json!({"visibility": "public"})),
    )
    .await;

    let gone = format!("{base}/domains/shop.example.invalid");
    let (status, _) = host_call(&server, &pro, "DELETE", &gone, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = visit("shop.example.invalid", "/").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A page that answers as `cloudflared`'s status page does.
async fn tunnel_page(diag: &'static str, config: &'static str) -> u16 {
    use axum::routing::get;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let app = axum::Router::new()
        .route("/diag/tunnel", get(move || async move { diag }))
        .route("/quicktunnel", get(|| async { r#"{"hostname":""}"# }))
        .route("/config", get(move || async move { config }));
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    port
}

#[tokio::test]
async fn a_web_apps_domains_lead_to_the_tunnel_rast_finds() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let session = server.login("admin", ADMIN_PASSWORD).await;
    let site = server.state.storage.homes_root.join("admin/site");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "<p>shop</p>").unwrap();
    let call = |method: &'static str, path: String, body: Option<Value>| {
        let (server, session) = (&server, &session);
        async move {
            let (status, _, body) = server
                .request(method, &path, body, session.headers_with_csrf())
                .await;
            (status, body)
        }
    };
    let setup = || "/api/studio/domains".to_string();
    let (_, body) = call("GET", setup(), None).await;
    assert!(
        body["target"].is_null() && body["tunnel"].is_null(),
        "{body}"
    );

    const ID: &str = "1b2c3d4e-0000-4000-8000-123456789abc";
    let port = tunnel_page(
        r#"{"tunnelID":"1b2c3d4e-0000-4000-8000-123456789abc","connections":[{"isConnected":true}]}"#,
        r#"{"version":-1,"config":{"ingress":[
            {"hostname":"drive.example.invalid","path":null,"service":"http://127.0.0.1:8090"},
            {"hostname":"","path":null,"service":"http_status:404"}]}}"#,
    )
    .await;
    server.state.studio.tunnel.only(&[port]);
    let (_, body) = call("GET", setup(), None).await;
    let tunnel = json!({"kind": "tunnel", "value": ID});
    assert_eq!(body["target"], tunnel, "{body}");
    assert_eq!(body["chosen"], false);
    assert_eq!(
        body["tunnel"],
        json!({"id": ID, "connected": true, "others": "http_status:404", "passes": false, "dashboard": false})
    );

    // Nobody had to say it: a domain's record leads there.
    let pro = engine_provider(&server, &session).await;
    let admin_id = server.user_id("admin").await;
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Shop", "ownerId": admin_id, "folder": "/site"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("/v1/engine/apps/{id}/domains"),
        Some(json!({"domain": "drive.example.invalid", "record": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // No token, so no record was made.
    assert!(body["recordError"].is_null(), "{body}");
    let domain = &body["domains"][0];
    assert_eq!(domain["record"]["kind"], "CNAME");
    assert_eq!(domain["record"]["value"], format!("{ID}.cfargotunnel.com"));

    // Another way in is chosen, and given back to what RAST finds.
    let address = json!({"kind": "address", "value": "203.0.113.9"});
    let (_, body) = call("PUT", setup(), Some(address.clone())).await;
    assert_eq!(body["target"], address, "{body}");
    assert_eq!(body["chosen"], true);
    let (status, _) = call("PUT", setup(), Some(json!({"kind": "carrier pigeon"}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = call("PUT", setup(), Some(json!({"kind": "found"}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["target"], &body["chosen"]),
        (&tunnel, &json!(false)),
        "{body}"
    );
    // Its client is away for a while: the way in stays known.
    server.state.studio.tunnel.only(&[]);
    let (_, body) = call("GET", setup(), None).await;
    assert!(body["tunnel"].is_null(), "{body}");
    assert_eq!(body["target"], tunnel, "{body}");

    let (status, body) = call("GET", format!("{}/names", setup()), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["zones"].is_array() && body["names"] == json!([]),
        "{body}"
    );
    let (status, _) = call("GET", format!("{}/names?project=nobodys", setup()), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_web_app_shows_the_env_files_of_its_folder() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let session = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let pro = engine_provider(&server, &session).await;
    let site = server.state.storage.homes_root.join("admin/shop");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "<p>shop</p>").unwrap();
    std::fs::write(site.join(".env"), "APP_ENV=local\nAPP_DEBUG=true\n").unwrap();
    std::fs::write(site.join(".env.example"), "APP_ENV=\nMAIL_HOST=\n").unwrap();

    // Before it is an app too.
    let (status, _, body) = server
        .request(
            "GET",
            "/api/studio/folder?folder=/shop",
            None,
            session.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["env"][0]["name"], ".env", "{body}");
    assert_eq!(body["env"][0]["text"], "APP_ENV=local\nAPP_DEBUG=true\n");
    assert_eq!(body["env"][1]["name"], ".env.example");

    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Shop", "ownerId": admin_id, "folder": "/shop"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let base = format!("/v1/engine/apps/{id}");
    let env = || async {
        let (status, body) = host_call(&server, &pro, "GET", &format!("{base}/env"), None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    };
    let body = env().await;
    assert_eq!(body["given"], json!({}));
    assert_eq!(body["files"]["from"], "folder", "{body}");
    assert_eq!(body["files"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(body["files"]["newer"], false);

    let (_, body) = host_call(&server, &pro, "POST", &format!("{base}/releases"), None).await;
    let n = body["release"]["number"].as_u64().unwrap();
    host_call(
        &server,
        &pro,
        "POST",
        &format!("{base}/releases/{n}/files"),
        Some(json!({"from": "folder"})),
    )
    .await;
    host_call(
        &server,
        &pro,
        "POST",
        &format!("{base}/releases/{n}/pages"),
        None,
    )
    .await;
    host_call(
        &server,
        &pro,
        "POST",
        &format!("{base}/live"),
        Some(json!({"release": n})),
    )
    .await;
    assert_eq!(env().await["files"]["newer"], false);
    // It is the app's, not its visitors'.
    let (status, _, _) = server
        .request("GET", "/app/shop/.env", None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Changed in the folder: the live one has the older copy until a deploy.
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    std::fs::write(site.join(".env"), "APP_ENV=production\n").unwrap();
    let body = env().await;
    assert_eq!(body["files"]["newer"], true, "{body}");
    assert_eq!(body["files"]["items"][0]["text"], "APP_ENV=production\n");

    // The folder is gone: the answer reports the problem without failing.
    std::fs::rename(&site, site.with_file_name("elsewhere")).unwrap();
    let body = env().await;
    assert_eq!(body["files"]["items"], json!([]));
    assert!(body["files"]["problem"].is_string(), "{body}");
}

#[tokio::test]
async fn a_web_app_waits_for_promote_at_its_staging_address() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let session = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let pro = engine_provider(&server, &session).await;
    let site = server.state.storage.homes_root.join("admin/staged");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "<p>first</p>").unwrap();
    let call = |method: &'static str, path: String, body: Option<serde_json::Value>| {
        let (server, session) = (&server, &session);
        async move {
            let (status, _, body) = server
                .request(method, &path, body, session.headers_with_csrf())
                .await;
            (status, body)
        }
    };
    let visit = |host: String, path: String| {
        let router = rast::studio::domains::router((&server.state).into());
        async move {
            let request = axum::http::Request::get(path)
                .header("host", host)
                .body(axum::body::Body::empty())
                .unwrap();
            let answer = router.oneshot(request).await.unwrap();
            let status = answer.status();
            let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&body).into_owned())
        }
    };
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Shop", "ownerId": admin_id, "folder": "/staged", "visibility": "public"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let base = format!("/v1/engine/apps/{id}");

    let stage_folder = || {
        let (server, pro, base) = (&server, &pro, &base);
        async move {
            let (_, body) = host_call(server, pro, "POST", &format!("{base}/releases"), None).await;
            let n = body["release"]["number"].as_u64().unwrap();
            let r = format!("{base}/releases/{n}");
            let (_, body) = host_call(
                server,
                pro,
                "POST",
                &format!("{r}/files"),
                Some(json!({"from": "folder"})),
            )
            .await;
            assert_eq!(body["ok"], true, "{body}");
            let (_, body) = host_call(server, pro, "POST", &format!("{r}/pages"), None).await;
            assert_eq!(body["ok"], true, "{body}");
            let (status, body) = host_call(server, pro, "POST", &format!("{r}/stage"), None).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            n
        }
    };

    // Release 1 is staged: nothing is live yet.
    let one = stage_folder().await;
    let (_, body) = host_call(&server, &pro, "GET", &base, None).await;
    assert_eq!(body["releases"][0]["state"], "staged", "{body}");
    assert!(body["app"]["liveRelease"].is_null(), "{body}");
    assert_eq!(
        body["now"]["stagingUrl"],
        format!("/api/studio/projects/{id}/staging/")
    );
    assert!(body["now"]["baseUrl"].is_null(), "{body}");
    let (status, page) = call("GET", format!("/api/studio/projects/{id}/staging/"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        page.as_str().unwrap_or_default().contains("first"),
        "{page}"
    );
    let (status, _, _) = server
        .request("GET", "/app/shop/", None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A base domain: every app at its name under it, staged ones too.
    let (status, _) = call(
        "PUT",
        "/api/studio/base-domain".into(),
        Some(json!({"domain": "apps"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, body) = call(
        "PUT",
        "/api/studio/base-domain".into(),
        Some(json!({"domain": " Apps.Example.invalid. "})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["baseDomain"], "apps.example.invalid");
    assert_eq!(body["base"]["state"], "waiting", "{body}");
    // Its name is known; it is no address of the app before it leads here.
    let (_, body) = host_call(&server, &pro, "GET", &base, None).await;
    assert_eq!(
        body["now"]["base"],
        json!({"domain": "shop.apps.example.invalid", "state": "waiting", "taken": null})
    );
    assert!(body["now"]["baseUrl"].is_null(), "{body}");
    assert_eq!(
        body["now"]["stagingUrl"],
        format!("/api/studio/projects/{id}/staging/")
    );
    let ask = |name: &str| format!("/.well-known/rast-web-app-domain?domain={name}");
    // The name a check asks for is answered, for that check only.
    let check = "rast-check.apps.example.invalid".to_string();
    let probe = || "/.well-known/rast-web-app".to_string();
    let (status, answer) = visit(check.clone(), probe()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer, server.state.studio.probe_answer);
    assert_eq!(
        visit(check.clone(), "/".into()).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        visit("127.0.0.1:8722".into(), ask(&check)).await.0,
        StatusCode::OK
    );
    for other in [
        "other.apps.example.invalid",
        "rast-check.example.invalid",
        "a.rast-check.apps.example.invalid",
    ] {
        assert_eq!(
            visit(other.into(), probe()).await.0,
            StatusCode::NOT_FOUND,
            "{other}"
        );
    }
    let at = || "127.0.0.1:8722".to_string();
    let staging = "shop--staging.apps.example.invalid".to_string();
    let live = "shop.apps.example.invalid".to_string();
    assert_eq!(visit(at(), ask(&staging)).await.0, StatusCode::OK);
    assert_eq!(visit(at(), ask(&live)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        visit(at(), ask("a.b.apps.example.invalid")).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        visit(at(), ask("other.apps.example.invalid")).await.0,
        StatusCode::NOT_FOUND
    );
    let (status, page) = visit(staging.clone(), "/".into()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("first"), "{page}");
    assert_eq!(
        visit(live.clone(), "/".into()).await.0,
        StatusCode::NOT_FOUND
    );

    // Making it live puts it at the live address and clears staging.
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{base}/live"),
        Some(json!({"release": one})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["liveRelease"], one, "{body}");
    let (status, page) = visit(live.clone(), "/".into()).await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("first"), "{page}");
    assert_eq!(visit(at(), ask(&staging)).await.0, StatusCode::NOT_FOUND);

    // The next deployment waits while the first stays live.
    std::fs::write(site.join("index.html"), "<p>second</p>").unwrap();
    let _two = stage_folder().await;
    assert!(visit(live.clone(), "/".into()).await.1.contains("first"));
    assert!(visit(staging.clone(), "/".into())
        .await
        .1
        .contains("second"));

    let (status, body) = call(
        "PUT",
        "/api/studio/base-domain".into(),
        Some(json!({"domain": ""})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["baseDomain"].is_null(), "{body}");
    assert_eq!(visit(live, "/".into()).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_studio_public_folder_stays_inside_its_project() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let session = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let pro = engine_provider(&server, &session).await;
    let home = server.state.storage.homes_root.join("admin");
    let site = home.join("site");
    let private = home.join("private");
    std::fs::create_dir_all(site.join("www")).unwrap();
    std::fs::create_dir_all(&private).unwrap();
    std::fs::write(site.join("www/index.html"), "<p>public</p>").unwrap();
    std::fs::write(private.join("index.html"), "<p>private page</p>").unwrap();
    std::fs::write(private.join("secret.txt"), "private bytes").unwrap();
    std::os::unix::fs::symlink(&private, site.join("dist")).unwrap();

    let try_publish = |name: &'static str, public_dir: &'static str| {
        let (server, pro) = (&server, &pro);
        async move {
            let (status, body) = host_call(
                server,
                pro,
                "POST",
                "/v1/engine/apps",
                Some(json!({
                    "name": name,
                    "ownerId": admin_id,
                    "folder": "/site",
                    "visibility": "public",
                })),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let id = body["app"]["id"].as_str().unwrap().to_string();
            let slug = body["app"]["slug"].as_str().unwrap().to_string();
            let base = format!("/v1/engine/apps/{id}");
            let (_, body) = host_call(server, pro, "POST", &format!("{base}/releases"), None).await;
            let n = body["release"]["number"].as_u64().unwrap();
            let release = format!("{base}/releases/{n}");
            let (_, files) = host_call(
                server,
                pro,
                "POST",
                &format!("{release}/files"),
                Some(json!({"from": "folder"})),
            )
            .await;
            assert_eq!(files["ok"], true, "{files}");
            let (_, pages) = host_call(
                server,
                pro,
                "POST",
                &format!("{release}/pages"),
                Some(json!({"publicDir": public_dir})),
            )
            .await;
            if pages["ok"] == true {
                let (status, body) = host_call(
                    server,
                    pro,
                    "POST",
                    &format!("{base}/live"),
                    Some(json!({"release": n})),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{body}");
            }
            (pages["ok"] == true, slug)
        }
    };

    // A real folder inside the project: served.
    let (ok, www) = try_publish("www", "www").await;
    assert!(ok);
    let (status, _, body) = server
        .request("GET", &format!("/app/{www}/"), None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // A link out of the project: nothing from its target.
    let (ok, dist) = try_publish("dist", "dist").await;
    assert!(!ok, "symlink out of project must not publish");
    for path in ["", "index.html", "secret.txt"] {
        let (status, _, body) = server
            .request(
                "GET",
                &format!("/app/{dist}/{path}"),
                None,
                HeaderMap::new(),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(!body.to_string().contains("private"), "{path}: {body}");
    }

    // Inside the project, an index.html that links out: neither the page
    // nor the fallback for app routes serves its target.
    std::fs::create_dir_all(site.join("spa")).unwrap();
    std::os::unix::fs::symlink(private.join("secret.txt"), site.join("spa/index.html")).unwrap();
    let (ok, spa) = try_publish("spa", "spa").await;
    assert!(!ok, "symlink index.html out of project must not publish");
    for path in ["", "index.html", "some/app/route"] {
        let (status, _, body) = server
            .request("GET", &format!("/app/{spa}/{path}"), None, HeaderMap::new())
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert!(!body.to_string().contains("private"), "{path}: {body}");
    }
}

#[tokio::test]
async fn every_account_gets_the_fonts_for_the_apps() {
    let server = TestServer::start().await;
    server
        .create_user("fontadmin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server
        .create_user("fontuser", USER_PASSWORD, Role::User)
        .await;
    let folder = rast::fonts::dir(&server.state.config);
    std::fs::create_dir_all(&folder).unwrap();
    // A TrueType file's first bytes are enough to be offered (named by its file).
    let font = b"\x00\x01\x00\x00 not much of a font".to_vec();
    std::fs::write(folder.join("Plain-Regular.ttf"), &font).unwrap();
    std::fs::write(folder.join("notes.ttf"), b"just text").unwrap();
    std::os::unix::fs::symlink("/etc/hostname", folder.join("Host.ttf")).unwrap();

    let (status, _, _) = server
        .request("GET", "/api/fonts", None, HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let user = server.login("fontuser", USER_PASSWORD).await;
    let (status, _, body) = server
        .request("GET", "/api/fonts", None, user.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let fonts = body["fonts"].as_array().unwrap();
    assert_eq!(fonts.len(), 1, "only font files, not links: {body}");
    assert_eq!(fonts[0]["file"], "Plain-Regular.ttf");
    assert_eq!(fonts[0]["family"], "Plain-Regular");
    assert_eq!(fonts[0]["postscriptName"], "Plain-Regular");
    let version = fonts[0]["version"].as_str().unwrap().to_string();

    let get = |path: String| {
        let headers = user.headers();
        let app = server.app.clone();
        async move {
            let mut builder = Request::builder().method("GET").uri(path);
            for (key, value) in headers.iter() {
                builder = builder.header(key, value);
            }
            let response = app
                .oneshot(builder.body(Body::empty()).unwrap())
                .await
                .unwrap();
            let status = response.status();
            let headers = response.headers().clone();
            let bytes = response.into_body().collect().await.unwrap().to_bytes();
            (status, headers, bytes.to_vec())
        }
    };
    let (status, headers, bytes) =
        get(format!("/api/fonts/file/Plain-Regular.ttf?v={version}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, font);
    assert_eq!(headers[header::CONTENT_TYPE], "font/ttf");
    assert_eq!(
        headers[header::CACHE_CONTROL],
        "private, max-age=31536000, immutable"
    );
    let (_, headers, _) = get("/api/fonts/file/Plain-Regular.ttf?v=old".into()).await;
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-cache");
    for path in [
        "/api/fonts/file/Host.ttf",
        "/api/fonts/file/notes.ttf",
        "/api/fonts/file/..%2Frast.db",
        "/api/fonts/file/missing.ttf",
    ] {
        let (status, _, _) = get(path.into()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
}

// ---------------------------------------------------------------------------
// Host API 12: hardware leases (docs/BROWSER-DESIGN.md §17.3)
// ---------------------------------------------------------------------------

type HostApp = std::sync::Arc<rast::apphost::App>;

/// One host API call as `app`.
async fn host_call(
    server: &TestServer,
    app: &HostApp,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .extension(app.clone());
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = host
        .oneshot(builder.body(body).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
    )
}

async fn host_text(server: &TestServer, app: &HostApp, uri: &str) -> (StatusCode, String) {
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let request = Request::builder()
        .method("GET")
        .uri(uri)
        .extension(app.clone())
        .body(Body::empty())
        .expect("request");
    let response = host.oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// The Intel fixture's inventory and a probe that confirmed VA-API H.264 on
/// its GPU and x264 on the CPU, seeded into the server's hardware. Returns
/// the GPU's PCI address.
fn seed_hardware(server: &TestServer) -> String {
    use rast::hardware::{detect::Inventory, Memory};
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/hardware/intel-igpu/root");
    let inventory = Inventory::read(&root, Memory::default());
    let address = inventory.gpus[0].pci_address.clone();
    let row = |device: &str, pci: Option<&str>, api: &str, element: &str| {
        json!({
            "device": device, "pciAddress": pci, "api": api, "codec": "h264",
            "direction": "encode", "element": element, "confirmed": true,
            "failure": null, "error": null, "hint": null, "ms": 600, "bytes": 1000
        })
    };
    let answer = serde_json::from_value(json!({
        "ok": true, "format": rast::hardware::PROBE_FORMAT, "state": "done", "message": null,
        "startedAt": 1000, "finishedAt": 2000, "tools": {"gstreamer": "1.28.2"},
        "nvml": null, "v4l2": [], "units": 2, "skipped": 0,
        "video": [
            row("/dev/dri/renderD128", Some(&address), "vaapi", "vah264enc"),
            row("cpu", None, "software", "x264enc"),
        ],
    }))
    .expect("probe answer");
    server.state.hardware.seed_for_tests(inventory, answer);
    // A Rescan reads the same fixture, whatever GPUs the test machine has.
    server.state.hardware.read_root_for_tests(root.clone());
    address
}

async fn grant_device(server: &TestServer, app: &HostApp, key: &str) {
    rast::hardware::grants::allow(&server.state.db, &app.app_id, &app.package_id, key, None)
        .await
        .expect("grant");
}

/// RAST AI (`agent`) and Mail (`mail`) as two running apps of two packages.
async fn two_hardware_apps(server: &TestServer) -> (HostApp, HostApp) {
    let agent = agent_app(server).await;
    let spec = |id: &str| -> rast::packages::manifest::AppSpec {
        serde_json::from_value(json!({"id": id, "window": {"entry": "index.js", "sdk": 1}}))
            .unwrap()
    };
    let mail = rast::apphost::App::for_tests_in_package(
        "mail",
        "pkg-mail",
        spec("mail"),
        server.state.config.data_dir.join("apps/mail"),
    );
    server.state.apps.insert_for_tests(mail.clone());
    // Every lease belongs to a running server process.
    agent.set_running_for_tests(4242);
    mail.set_running_for_tests(4243);
    (agent, mail)
}

fn encode_request(user: i64) -> Value {
    json!({"kind": "video-encode", "userId": user, "codec": "h264",
           "width": 1920, "height": 1080, "fps": 60})
}

async fn lease_for(server: &TestServer, app: &HostApp, user: i64) -> (StatusCode, Value) {
    host_call(
        server,
        app,
        "POST",
        "/v1/hardware/leases",
        Some(encode_request(user)),
    )
    .await
}

#[tokio::test]
async fn host_api_18_tells_apps_about_rasts_own_alerts() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let (agent, _mail) = two_hardware_apps(&server).await;

    let (status, body) = host_call(&server, &agent, "GET", "/v1/alerts", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["epoch"].as_i64().unwrap() > 0, "{body}");
    assert_eq!(body["seq"], 0);
    assert_eq!(body["enabled"], true);
    assert_eq!(body["active"], json!([]));
    assert_eq!(body["events"], json!([]));

    server.state.alerts.record(
        &[rast::alerts::Event {
            key: "disk:/".into(),
            kind: rast::alerts::Kind::Firing,
            severity: "error",
            title: "Disk / is 96% full".into(),
            body: "4.0 GB free of 100 GB.".into(),
            app: "monitor",
        }],
        1_000,
    );
    let (status, body) = host_call(&server, &agent, "GET", "/v1/alerts?after=0", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["seq"], 1);
    assert_eq!(body["events"][0]["kind"], "firing");
    assert_eq!(body["events"][0]["title"], "Disk / is 96% full");
    assert_eq!(body["events"][0]["at"], 1_000);
    let (_, body) = host_call(&server, &agent, "GET", "/v1/alerts?after=1", None).await;
    assert_eq!(body["events"], json!([]));
}

#[tokio::test]
async fn host_api_12_lists_granted_devices_only() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let (agent, mail) = two_hardware_apps(&server).await;
    let address = seed_hardware(&server);

    let (status, info) = host_call(&server, &agent, "GET", "/v1/info", None).await;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert_eq!(info["hostApi"], 26);

    // No grant: the list is empty, for every app.
    let (status, body) = host_call(&server, &agent, "GET", "/v1/hardware", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["granted"], false);
    assert_eq!(body["devices"], json!([]));
    assert_eq!(body["kinds"], json!([]));
    assert_eq!(body["limits"]["leasesPerAccount"], 2);
    assert_eq!(body["probe"]["state"], "done");

    // One grant: that device only, and the other app still sees none.
    grant_device(&server, &agent, &address).await;
    let (_, body) = host_call(&server, &agent, "GET", "/v1/hardware", None).await;
    assert_eq!(body["granted"], true);
    assert_eq!(body["kinds"], json!(["video-encode"]));
    let devices = body["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1, "{body}");
    assert_eq!(devices[0]["id"], "gpu0");
    assert_eq!(devices[0]["kind"], "gpu");
    assert_eq!(devices[0]["vendor"], "intel");
    assert_eq!(devices[0]["label"], "Intel GPU");
    assert_eq!(devices[0]["slots"], 4);
    assert_eq!(devices[0]["free"], 4);
    assert_eq!(
        devices[0]["encode"],
        json!([{"api": "vaapi", "codec": "h264", "element": "vah264enc"}])
    );
    let (_, other) = host_call(&server, &mail, "GET", "/v1/hardware", None).await;
    assert_eq!(other["devices"], json!([]));

    // The answer holds no address, node path, driver or other app's name.
    let text = body.to_string();
    for secret in [
        address.as_str(),
        "renderD",
        "/dev",
        "driver",
        "i915",
        "mail",
        "pkg-",
    ] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
}

#[tokio::test]
async fn a_rescan_beside_a_lease_audits_the_devices_it_skips() {
    // No helper at this address: the scan ends at once, after the request
    // named the leased device.
    std::env::set_var(
        "RAST_TERMINAL_SOCKET",
        "/nonexistent/rast-terminal-test.sock",
    );
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let (agent, _mail) = two_hardware_apps(&server).await;
    let address = seed_hardware(&server);
    grant_device(&server, &agent, &address).await;
    let (status, body) = lease_for(&server, &agent, admin_id).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _, body) = server
        .request(
            "POST",
            "/api/hardware/rescan",
            None,
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for _ in 0..100 {
        let (_, _, body) = server
            .request("GET", "/api/hardware", None, admin.headers())
            .await;
        if body["scanning"] == false {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let detail: String =
        sqlx::query_scalar("SELECT detail FROM audit_logs WHERE action = 'hardware.rescan'")
            .fetch_one(&server.state.db)
            .await
            .expect("hardware.rescan is audited");
    assert_eq!(
        detail,
        format!("started a scan, skipping devices in use: {address}")
    );
    // The lease is still there.
    let (_, mine) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(mine["leases"].as_array().map(Vec::len), Some(1), "{mine}");
}

#[tokio::test]
async fn a_lease_needs_a_grant_and_the_request_is_strict() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    server.create_user("gone", USER_PASSWORD, Role::User).await;
    let admin = server.user_id("admin").await;
    let alice = server.user_id("alice").await;
    let gone = server.user_id("gone").await;
    sqlx::query("UPDATE users SET active = 0 WHERE id = ?")
        .bind(gone)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (agent, _mail) = two_hardware_apps(&server).await;
    let address = seed_hardware(&server);

    // No grant: refused, and told where to ask.
    let (status, body) = lease_for(&server, &agent, admin).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "not_granted");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Control Panel"));

    grant_device(&server, &agent, &address).await;
    let post = |body: Value| host_call(&server, &agent, "POST", "/v1/hardware/leases", Some(body));
    let base = |change: &dyn Fn(&mut Value)| {
        let mut body = encode_request(admin);
        change(&mut body);
        body
    };

    // Unknown fields, a missing userId, odd sizes and rates: 400.
    for (label, body) in [
        ("unknown field", base(&|b| b["device"] = json!("gpu0"))),
        (
            "no userId",
            base(&|b| {
                b.as_object_mut().unwrap().remove("userId");
            }),
        ),
        ("odd width", base(&|b| b["width"] = json!(1919))),
        ("tiny height", base(&|b| b["height"] = json!(8))),
        ("huge width", base(&|b| b["width"] = json!(8192))),
        ("zero fps", base(&|b| b["fps"] = json!(0))),
        ("fast fps", base(&|b| b["fps"] = json!(120))),
        ("text width", base(&|b| b["width"] = json!("wide"))),
        ("unknown codec", base(&|b| b["codec"] = json!("vp9"))),
        (
            "no kind",
            base(&|b| {
                b.as_object_mut().unwrap().remove("kind");
            }),
        ),
    ] {
        let (status, answer) = post(body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{label}: {answer}");
        assert_eq!(answer["error"]["code"], "bad_request", "{label}");
    }

    // `render` is reserved.
    for kind in ["render", "decode"] {
        let (status, answer) = post(base(&|b| b["kind"] = json!(kind))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(answer["error"]["code"], "unsupported_kind");
    }

    // Accounts: unknown, turned off, and one that may not open the app.
    let (status, answer) = lease_for(&server, &agent, 9999).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["code"], "unknown_user");
    for user in [gone, alice] {
        let (status, answer) = lease_for(&server, &agent, user).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
        assert_eq!(answer["error"]["code"], "no_access");
    }
    allow_agent(&server, alice).await;
    let (status, answer) = lease_for(&server, &agent, alice).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    // A codec no granted device confirmed.
    let (status, answer) = post(base(&|b| b["codec"] = json!("av1"))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "no_encoder");

    // The CPU is a device that needs its own grant: with only the GPU
    // granted and its slots at 0, nothing fits.
    rast::hardware::grants::set_slots(&server.state.db, &address, Some(0))
        .await
        .unwrap();
    let (status, answer) = post(base(&|_| {})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "full");

    // Refusals are in the activity log, once per app, account and code.
    for _ in 0..3 {
        let _ = post(base(&|_| {})).await;
    }
    let fulls: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM audit_logs WHERE action = 'hardware.lease.start'
         AND result = 'failure' AND detail = 'full'",
    )
    .fetch_one(&server.state.db)
    .await
    .unwrap();
    assert_eq!(fulls, 1);
}

#[tokio::test]
async fn two_apps_lease_encoders_at_once() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.user_id("admin").await;
    let (agent, mail) = two_hardware_apps(&server).await;
    let address = seed_hardware(&server);
    for app in [&agent, &mail] {
        grant_device(&server, app, &address).await;
        grant_device(&server, app, "cpu").await;
    }
    let ((s1, first), (s2, second)) = tokio::join!(
        lease_for(&server, &agent, admin),
        lease_for(&server, &mail, admin)
    );
    assert_eq!(
        (s1, s2),
        (StatusCode::OK, StatusCode::OK),
        "{first} {second}"
    );
    for lease in [&first, &second] {
        assert_eq!(lease["api"], "vaapi");
        assert_eq!(lease["element"], "vah264enc");
        assert_eq!(lease["device"]["id"], "gpu0");
        assert_eq!(lease["slots"], 1);
        assert!(lease["leaseId"].as_str().unwrap().starts_with("hl_"));
        assert_eq!(lease["leaseId"].as_str().unwrap().len(), 25);
        assert!(!lease.to_string().contains(&address));
    }
    assert_ne!(first["leaseId"], second["leaseId"]);

    // Each app reads only its own lease, and the slots show the use.
    let (_, mine) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(mine["leases"].as_array().unwrap().len(), 1, "{mine}");
    assert_eq!(mine["leases"][0]["leaseId"], first["leaseId"]);
    assert_eq!(mine["ended"], json!([]));
    let (_, caps) = host_call(&server, &agent, "GET", "/v1/hardware", None).await;
    assert_eq!(caps["devices"][0]["free"], 2, "{caps}");
}

#[tokio::test]
async fn a_full_device_is_refused_cleanly_and_software_catches_the_rest() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.user_id("admin").await;
    let (agent, mail) = two_hardware_apps(&server).await;
    let address = seed_hardware(&server);
    for app in [&agent, &mail] {
        grant_device(&server, app, &address).await;
        grant_device(&server, app, "cpu").await;
    }
    rast::hardware::grants::set_slots(&server.state.db, &address, Some(1))
        .await
        .unwrap();
    rast::hardware::grants::set_slots(&server.state.db, "cpu", Some(1))
        .await
        .unwrap();

    let (status, gpu) = lease_for(&server, &agent, admin).await;
    assert_eq!(status, StatusCode::OK, "{gpu}");
    assert_eq!(gpu["api"], "vaapi");
    // The GPU is full: software on the CPU answers next, for any app.
    let (status, cpu) = lease_for(&server, &mail, admin).await;
    assert_eq!(status, StatusCode::OK, "{cpu}");
    assert_eq!(cpu["api"], "software");
    assert_eq!(cpu["element"], "x264enc");
    assert_eq!(cpu["device"]["id"], "cpu");
    assert_eq!(cpu["device"]["kind"], "cpu");
    assert_eq!(cpu["device"]["vendor"], Value::Null);
    // Everything is full now: 409 `full`, nothing is half made.
    let (status, full) = lease_for(&server, &agent, admin).await;
    assert_eq!(status, StatusCode::CONFLICT, "{full}");
    assert_eq!(full["error"]["code"], "full");
    let (_, mine) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(mine["leases"].as_array().unwrap().len(), 1);

    // With `software: false` the CPU stays out.
    let (status, answer) = host_call(
        &server,
        &mail,
        "POST",
        "/v1/hardware/leases",
        Some(
            json!({"kind": "video-encode", "userId": admin, "codec": "h264",
                    "width": 1280, "height": 720, "fps": 30, "software": false}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "full");

    // The third lease of one account in one app: 409 `too_many_leases`.
    rast::hardware::grants::set_slots(&server.state.db, &address, None)
        .await
        .unwrap();
    let (status, _) = lease_for(&server, &agent, admin).await;
    assert_eq!(status, StatusCode::OK);
    let (status, answer) = lease_for(&server, &agent, admin).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "too_many_leases");
}

#[tokio::test]
async fn an_app_ends_only_its_own_leases() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.user_id("admin").await;
    let (agent, mail) = two_hardware_apps(&server).await;
    let address = seed_hardware(&server);
    for app in [&agent, &mail] {
        grant_device(&server, app, &address).await;
    }
    let (_, lease) = lease_for(&server, &agent, admin).await;
    let id = lease["leaseId"].as_str().unwrap().to_string();
    let uri = format!("/v1/hardware/leases/{id}");

    // Another app's lease reads as none, and stays.
    let (status, answer) = host_call(&server, &mail, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["code"], "unknown_lease");
    let (status, answer) = host_call(
        &server,
        &agent,
        "DELETE",
        "/v1/hardware/leases/hl_nothing",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    let (_, listed) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(listed["leases"].as_array().unwrap().len(), 1);

    // The holder ends it; a second DELETE says how it ended.
    let (status, answer) = host_call(&server, &agent, "DELETE", &uri, None).await;
    assert_eq!((status, &answer), (StatusCode::OK, &json!({"ended": true})));
    let (status, answer) = host_call(&server, &agent, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer, json!({"ended": false, "reason": "released"}));
    let (_, listed) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(listed["leases"], json!([]));
    assert_eq!(listed["ended"][0]["leaseId"], id.as_str());
    assert_eq!(listed["ended"][0]["reason"], "released");
    // The other app's list has no trace of it.
    let (_, theirs) = host_call(&server, &mail, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(theirs["ended"], json!([]));
}

#[tokio::test]
async fn a_lease_needs_a_running_server() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.user_id("admin").await;
    let (agent, _mail) = two_hardware_apps(&server).await;
    let address = seed_hardware(&server);
    grant_device(&server, &agent, &address).await;
    // A server that starts again has no process yet.
    agent.set_running_for_tests(0);
    let (status, answer) = lease_for(&server, &agent, admin).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert_eq!(answer["error"]["code"], "unavailable");
    assert_eq!(answer["error"]["message"], "the app's server is starting");
    agent.set_running_for_tests(4242);
    let (status, answer) = lease_for(&server, &agent, admin).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

/// An app whose window is for administrators only does not lease for
/// another account, and the access sweep ends such a lease.
#[tokio::test]
async fn an_admin_only_app_leases_for_administrators_only() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.user_id("admin").await;
    let alice = server.user_id("alice").await;
    allow_agent(&server, alice).await;
    let address = seed_hardware(&server);
    let spec = |admin_only: bool| -> rast::packages::manifest::AppSpec {
        serde_json::from_value(json!({
            "id": "agent",
            "window": {"entry": "index.js", "sdk": 1, "adminOnly": admin_only}
        }))
        .unwrap()
    };
    let app_with = |admin_only: bool| {
        let app = rast::apphost::App::for_tests_in_package(
            "agent",
            "ai-agent",
            spec(admin_only),
            server.state.config.data_dir.join("apps/agent"),
        );
        app.set_running_for_tests(4242);
        server.state.apps.insert_for_tests(app.clone());
        app
    };
    rast::access::set_app_installed(&server.state.db, "agent", true)
        .await
        .unwrap();
    let open = app_with(false);
    grant_device(&server, &open, &address).await;
    let (status, lease) = lease_for(&server, &open, alice).await;
    assert_eq!(status, StatusCode::OK, "{lease}");

    // The app's window turns admin-only: the lease of the account that
    // may no longer open it ends at the next sweep; administrators stay.
    let (_, admins) = lease_for(&server, &open, admin).await;
    assert!(admins["leaseId"].is_string(), "{admins}");
    let closed = app_with(true);
    rast::hardware::lease_service::sweep_access(&server.state).await;
    let (_, listed) = host_call(&server, &closed, "GET", "/v1/hardware/leases", None).await;
    let leases = listed["leases"].as_array().unwrap();
    assert_eq!(leases.len(), 1, "{listed}");
    assert_eq!(leases[0]["leaseId"], admins["leaseId"]);
    assert_eq!(listed["ended"][0]["leaseId"], lease["leaseId"]);
    assert_eq!(listed["ended"][0]["reason"], "access-lost");
    let (status, answer) = lease_for(&server, &closed, alice).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["error"]["code"], "no_access");
    let (status, _) = lease_for(&server, &closed, admin).await;
    assert_eq!(status, StatusCode::OK);
}

/// The sweep ends the leases of an app RAST no longer has.
#[tokio::test]
async fn the_sweep_ends_the_leases_of_an_app_that_is_gone() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.user_id("admin").await;
    let (agent, _mail) = two_hardware_apps(&server).await;
    let address = seed_hardware(&server);
    grant_device(&server, &agent, &address).await;
    let (status, lease) = lease_for(&server, &agent, admin).await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    server.state.apps.remove_for_tests("agent");
    rast::hardware::lease_service::sweep_access(&server.state).await;
    let snapshot = server.state.hardware.leases().snapshot("agent");
    assert!(snapshot.leases.is_empty());
    assert_eq!(snapshot.ended[0].reason.as_str(), "server-stopped");
}

#[tokio::test]
async fn ended_leases_say_why() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin_id = server.user_id("admin").await;
    let alice = server.user_id("alice").await;
    allow_agent(&server, alice).await;
    let (agent, _mail) = two_hardware_apps(&server).await;
    let address = seed_hardware(&server);
    grant_device(&server, &agent, &address).await;
    grant_device(&server, &agent, "cpu").await;

    // The account is turned off: its lease ends at the next check.
    let (_, lease) = lease_for(&server, &agent, alice).await;
    let alice_lease = lease["leaseId"].as_str().unwrap().to_string();
    sqlx::query("UPDATE users SET active = 0 WHERE id = ?")
        .bind(alice)
        .execute(&server.state.db)
        .await
        .unwrap();
    rast::hardware::lease_service::sweep_access(&server.state).await;
    let (_, listed) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(listed["leases"], json!([]), "{listed}");
    assert_eq!(listed["ended"][0]["leaseId"], alice_lease.as_str());
    assert_eq!(listed["ended"][0]["reason"], "access-lost");

    // An uninstall takes the grants back and ends the leases as `revoked`.
    let (_, lease) = lease_for(&server, &agent, admin_id).await;
    let admin_lease = lease["leaseId"].as_str().unwrap().to_string();
    let admin = rast::auth::AuthUser {
        id: admin_id,
        username: "admin".into(),
        display_name: String::new(),
        role: Role::Admin,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
        visit: None,
    };
    server.state.hardware.revoke_app("agent", &admin).await;
    let (_, listed) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(listed["leases"], json!([]));
    assert_eq!(listed["ended"][0]["leaseId"], admin_lease.as_str());
    assert_eq!(listed["ended"][0]["reason"], "revoked");
    let (_, caps) = host_call(&server, &agent, "GET", "/v1/hardware", None).await;
    assert_eq!(caps["devices"], json!([]));
    let (status, answer) = lease_for(&server, &agent, admin_id).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    let (_, delete) = host_call(
        &server,
        &agent,
        "DELETE",
        &format!("/v1/hardware/leases/{admin_lease}"),
        None,
    )
    .await;
    assert_eq!(delete, json!({"ended": false, "reason": "revoked"}));
}

#[tokio::test]
async fn leases_wait_for_changes() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.user_id("admin").await;
    let (agent, _mail) = two_hardware_apps(&server).await;
    let address = seed_hardware(&server);
    grant_device(&server, &agent, &address).await;
    let (_, lease) = lease_for(&server, &agent, admin).await;
    let (_, now) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    let revision = now["revision"].as_u64().unwrap();
    assert!(revision >= 1);

    // Another revision: answers at once. The same one: waits for the change.
    let started = std::time::Instant::now();
    let (_, stale) = host_call(
        &server,
        &agent,
        "GET",
        &format!("/v1/hardware/leases?since={}&waitSecs=30", revision - 1),
        None,
    )
    .await;
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert_eq!(stale["revision"], revision);

    let uri = format!("/v1/hardware/leases?since={revision}&waitSecs=30");
    let id = lease["leaseId"].as_str().unwrap().to_string();
    let (waited, ended) = tokio::join!(host_call(&server, &agent, "GET", &uri, None), async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        host_call(
            &server,
            &agent,
            "DELETE",
            &format!("/v1/hardware/leases/{id}"),
            None,
        )
        .await
    });
    assert_eq!(ended.0, StatusCode::OK);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert_eq!(waited.1["revision"], revision + 1, "{}", waited.1);
    assert_eq!(waited.1["leases"], json!([]));

    // No change: the wait runs out and answers the same revision.
    let uri = format!("/v1/hardware/leases?since={}&waitSecs=1", revision + 1);
    let began = std::time::Instant::now();
    let (_, same) = host_call(&server, &agent, "GET", &uri, None).await;
    assert!(began.elapsed() >= std::time::Duration::from_millis(900));
    assert_eq!(same["revision"], revision + 1);

    // Bad parameters.
    for query in ["since=abc", "waitSecs=61", "waitSecs=-1", "waitSecs=x"] {
        let (status, answer) = host_call(
            &server,
            &agent,
            "GET",
            &format!("/v1/hardware/leases?{query}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {answer}");
        assert_eq!(answer["error"]["code"], "bad_request");
    }
}

// ---------------------------------------------------------------------------
// Administrator hardware routes (docs/BROWSER-DESIGN.md §17.3)
// ---------------------------------------------------------------------------

/// Two running apps of two packages, each with a server program.
async fn two_server_apps(server: &TestServer) -> (HostApp, HostApp) {
    rast::access::set_app_installed(&server.state.db, "agent", true)
        .await
        .expect("install agent");
    let spec = |id: &str| -> rast::packages::manifest::AppSpec {
        serde_json::from_value(json!({
            "id": id,
            "window": {"entry": "index.js", "sdk": 1},
            "server": {
                "executable": "bin/run", "hostApi": 1,
                "apiPrefix": format!("/api/{id}x"), "eventPrefix": format!("{id}x."),
            },
        }))
        .unwrap()
    };
    let make = |id: &str, package: &str| {
        let app = rast::apphost::App::for_tests_in_package(
            id,
            package,
            spec(id),
            server.state.config.data_dir.join(format!("apps/{id}")),
        );
        // Every lease belongs to a running server process.
        app.set_running_for_tests(4242);
        server.state.apps.insert_for_tests(app.clone());
        app
    };
    (make("agent", "ai-agent"), make("mail", "pkg-mail"))
}

async fn admin_call(
    server: &TestServer,
    session: &Session,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, value) = server
        .request(method, uri, body, session.headers_with_csrf())
        .await;
    (status, value)
}

async fn audit_rows(server: &TestServer, action: &str) -> Vec<(String, String, String, String)> {
    sqlx::query_as(
        "SELECT username, object_id, result, detail FROM audit_logs WHERE action = ? ORDER BY id",
    )
    .bind(action)
    .fetch_all(&server.state.db)
    .await
    .unwrap()
}

/// The Install button's route: administrators with the CSRF token, only a
/// package the last scan suggests, and every answer is audited or refused
/// before apt is near. No helper at this address: an accepted install ends
/// as a failed job at once.
#[tokio::test]
async fn hardware_install_takes_only_suggested_packages() {
    std::env::set_var(
        "RAST_TERMINAL_SOCKET",
        "/nonexistent/rast-terminal-test.sock",
    );
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    seed_hardware(&server);
    // A row stored by an earlier build (it names a Debian package). The
    // intel-igpu fixture root reads as Ubuntu with apt.
    {
        use rast::hardware::{detect::Inventory, Memory};
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/hardware/intel-igpu/root");
        let inventory = Inventory::read(&root, Memory::default());
        let answer = serde_json::from_value(json!({
            "ok": true, "format": rast::hardware::PROBE_FORMAT, "state": "done", "message": null,
            "startedAt": 1000, "finishedAt": 2000, "tools": {"gstreamer": "1.28.2"},
            "nvml": null, "v4l2": [], "units": 0, "skipped": 0,
            "video": [{
                "device": "cpu", "pciAddress": null, "api": "software", "codec": "h264",
                "direction": "encode", "element": null, "confirmed": false,
                "failure": "missing-element", "error": "GStreamer has no x264enc",
                "hint": "Install gstreamer1.0-plugins-ugly (Debian/Ubuntu package name).",
                "install": {"package": "gstreamer1.0-plugins-ugly", "version": null},
                "ms": 5, "bytes": null
            }],
        }))
        .expect("probe answer");
        server.state.hardware.seed_for_tests(inventory, answer);
    }
    let path = "/api/hardware/install";
    let body = Some(json!({"package": "gstreamer1.0-plugins-ugly"}));

    let (status, _, _) = server
        .request("POST", path, body.clone(), HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = server
        .request("POST", path, body.clone(), alice.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = server
        .request("POST", path, body.clone(), admin.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "no CSRF");

    // The report offers it.
    let (_, _, report) = server
        .request("GET", "/api/hardware", None, admin.headers())
        .await;
    assert_eq!(
        report["install"][0]["package"], "gstreamer1.0-plugins-ugly",
        "{}",
        report["system"]
    );
    assert_eq!(report["install"][0]["installing"], false);
    assert_eq!(report["install"][0]["manager"], "apt");
    assert_eq!(report["install"][0]["source"], "distro");
    assert_eq!(report["install"][0]["needs"][0], "h264-encoder");
    assert_eq!(report["video"][0]["install"]["version"], Value::Null);
    assert_eq!(report["video"][0]["install"]["manager"], "apt");
    assert_eq!(report["video"][0]["need"]["id"], "h264-encoder");
    assert_eq!(report["system"]["id"], "ubuntu");
    assert_eq!(report["system"]["family"], "apt");
    assert_eq!(report["system"]["flavor"], "ubuntu");
    assert_eq!(report["system"]["manager"], "apt");
    assert_eq!(report["system"]["immutable"], false);

    // Anything else is 404, and nothing is audited.
    for name in [
        "gstreamer1.0-libav",
        "libnvidia-encode-595",
        "gstreamer1.0-plugins-ugly; reboot",
        "../etc/passwd",
        "",
    ] {
        let (status, _, answer) = server
            .request(
                "POST",
                path,
                Some(json!({"package": name})),
                admin.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{name}: {answer}");
        assert_eq!(answer["error"]["code"], "not_suggested", "{answer}");
    }
    let (status, _, _) = server
        .request(
            "POST",
            path,
            Some(json!({"name": "x"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(audit_rows(&server, "hardware.install").await.is_empty());

    // The suggested one starts a job; without a helper it fails and is
    // audited with the package.
    let (status, _, answer) = server
        .request("POST", path, body, admin.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert!(answer["jobId"].as_str().is_some_and(|j| !j.is_empty()));
    let mut rows = Vec::new();
    for _ in 0..100 {
        rows = audit_rows(&server, "hardware.install").await;
        if !rows.is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].2, "failure", "{rows:?}");
    assert!(
        rows[0].3.contains("gstreamer1.0-plugins-ugly") && rows[0].3.contains("failed"),
        "{rows:?}"
    );
}

#[tokio::test]
async fn hardware_leases_grants_and_slots_are_for_administrators() {
    std::env::set_var(
        "RAST_TERMINAL_SOCKET",
        "/nonexistent/rast-terminal-test.sock",
    );
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let (agent, _mail) = two_server_apps(&server).await;
    let address = seed_hardware(&server);
    grant_device(&server, &agent, &address).await;
    let (st, lease) = lease_for(&server, &agent, server.user_id("admin").await).await;
    assert_eq!(st, StatusCode::OK, "{lease}");
    let lease_id = lease["leaseId"].as_str().unwrap().to_string();

    let slots = format!("/api/hardware/devices/{address}/slots");
    let grant = format!("/api/hardware/grants/agent/{address}");
    let end = format!("/api/hardware/leases/{lease_id}");
    let routes: Vec<(&str, String, Option<Value>)> = vec![
        ("GET", "/api/hardware/leases".into(), None),
        ("DELETE", end.clone(), None),
        ("PUT", slots, Some(json!({"slots": 2}))),
        ("GET", "/api/hardware/grants".into(), None),
        ("PUT", grant, Some(json!({"allowed": false}))),
    ];
    for (method, path, body) in &routes {
        // Signed out.
        let (status, _, _) = server
            .request(method, path, body.clone(), HeaderMap::new())
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        // An account that is not an administrator.
        let (status, _, _) = server
            .request(method, path, body.clone(), alice.headers_with_csrf())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path} for a user");
        // An administrator without the CSRF token: changes are refused.
        if *method != "GET" {
            let (status, _, _) = server
                .request(method, path, body.clone(), admin.headers())
                .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path} no CSRF");
        }
    }
    // Nothing changed: the lease is still there and no entry was written.
    assert_eq!(server.state.hardware.leases().all().len(), 1);
    assert!(audit_rows(&server, "hardware.slots").await.is_empty());
    assert!(audit_rows(&server, "hardware.revoke").await.is_empty());
    assert!(audit_rows(&server, "hardware.lease.end").await.is_empty());

    // The administrator reads the devices, the lease and the grants.
    let (status, _, body) = server
        .request("GET", "/api/hardware/leases", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["revision"].as_u64().unwrap() >= 1);
    let devices = body["devices"].as_array().unwrap();
    let gpu = devices
        .iter()
        .find(|d| d["key"] == address.as_str())
        .unwrap();
    assert_eq!(gpu["id"], "gpu0");
    assert_eq!(gpu["kind"], "gpu");
    assert_eq!(gpu["vendor"], "intel");
    assert_eq!(gpu["apis"], json!(["vaapi"]));
    assert_eq!(gpu["codecs"], json!(["h264"]));
    assert_eq!(gpu["available"], true);
    assert_eq!(gpu["slots"], 4);
    assert_eq!(gpu["slotsDefault"], 4);
    assert_eq!(gpu["used"], 1);
    assert_eq!(gpu["apps"], 1);
    let cpu = devices.iter().find(|d| d["key"] == "cpu").unwrap();
    assert_eq!(cpu["kind"], "cpu");
    assert_eq!(cpu["apis"], json!(["software"]));
    assert!(cpu["label"].as_str().unwrap().starts_with("CPU · "));
    assert!(cpu["slotsDefault"].as_u64().unwrap() >= 1);
    assert_eq!(cpu["apps"], 0);
    let leases = body["leases"].as_array().unwrap();
    assert_eq!(leases.len(), 1, "{body}");
    assert_eq!(leases[0]["leaseId"], lease_id.as_str());
    assert_eq!(leases[0]["app"]["id"], "agent");
    assert_eq!(leases[0]["user"]["username"], "admin");
    assert_eq!(leases[0]["device"], address.as_str());
    assert_eq!(leases[0]["api"], "vaapi");
    assert_eq!(leases[0]["slots"], 1);

    let (status, _, body) = server
        .request("GET", "/api/hardware/grants", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let apps = body["apps"].as_array().unwrap();
    assert_eq!(apps.len(), 2, "{body}");
    assert_eq!(apps[0]["appId"], "agent");
    assert_eq!(apps[0]["packageId"], "ai-agent");
    assert_eq!(apps[0]["devices"], json!([address.as_str()]));
    assert_eq!(apps[0]["leases"], 1);
    assert_eq!(apps[1]["devices"], json!([]));
    assert!(body["devices"]
        .as_array()
        .unwrap()
        .iter()
        .all(|d| d["present"] == true));
}

#[tokio::test]
async fn revoking_a_grant_ends_the_apps_leases() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let (agent, mail) = two_server_apps(&server).await;
    let address = seed_hardware(&server);
    let grant = |app: &str, key: &str| format!("/api/hardware/grants/{app}/{key}");

    // No grant yet: the app is refused, then allowed by the administrator.
    let (status, body) = lease_for(&server, &agent, admin_id).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    for app in ["agent", "mail"] {
        let (status, body) = admin_call(
            &server,
            &admin,
            "PUT",
            &grant(app, &address),
            Some(json!({"allowed": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            body,
            json!({"appId": app, "key": address, "allowed": true, "endedLeases": 0})
        );
    }
    let (status, first) = lease_for(&server, &agent, admin_id).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (status, second) = lease_for(&server, &mail, admin_id).await;
    assert_eq!(status, StatusCode::OK, "{second}");

    // Taking the grant back ends that app's lease in the same request.
    let (status, body) = admin_call(
        &server,
        &admin,
        "PUT",
        &grant("agent", &address),
        Some(json!({"allowed": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"appId": "agent", "key": address, "allowed": false, "endedLeases": 1})
    );
    let (_, listed) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(listed["leases"], json!([]), "{listed}");
    assert_eq!(listed["ended"][0]["leaseId"], first["leaseId"]);
    assert_eq!(listed["ended"][0]["reason"], "revoked");
    let (status, caps) = host_call(&server, &agent, "GET", "/v1/hardware", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(caps["devices"], json!([]));
    // The other app keeps its grant and its lease.
    let (_, other) = host_call(&server, &mail, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(other["leases"].as_array().unwrap().len(), 1, "{other}");
    assert_eq!(other["ended"], json!([]));

    // The grants page follows.
    let (_, _, grants) = server
        .request("GET", "/api/hardware/grants", None, admin.headers())
        .await;
    assert_eq!(grants["apps"][0]["devices"], json!([]));
    assert_eq!(grants["apps"][1]["devices"], json!([address.as_str()]));

    // Taking back again changes nothing and writes nothing more.
    let (status, body) = admin_call(
        &server,
        &admin,
        "PUT",
        &grant("agent", &address),
        Some(json!({"allowed": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["endedLeases"], 0);

    // Audit: who, which app, which device; no URL anywhere.
    let grants = audit_rows(&server, "hardware.grant").await;
    assert_eq!(grants.len(), 2, "{grants:?}");
    assert!(grants
        .iter()
        .all(|(user, _, result, detail)| user == "admin"
            && result == "success"
            && detail.contains(&format!("({address})"))));
    assert_eq!(
        grants.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(),
        ["agent", "mail"]
    );
    let revokes = audit_rows(&server, "hardware.revoke").await;
    assert_eq!(revokes.len(), 1, "{revokes:?}");
    assert_eq!(revokes[0].0, "admin");
    assert_eq!(revokes[0].1, "agent");
    assert!(revokes[0].3.ends_with("; 1 lease ended"), "{revokes:?}");
    let ends = audit_rows(&server, "hardware.lease.end").await;
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].0, "admin");
    assert!(ends[0].3.starts_with("revoked after "), "{ends:?}");
    for rows in [&grants, &revokes, &ends] {
        assert!(rows.iter().all(|r| !r.3.contains("://")), "{rows:?}");
    }
}

#[tokio::test]
async fn an_administrator_ends_a_lease() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let (agent, _mail) = two_server_apps(&server).await;
    let address = seed_hardware(&server);
    grant_device(&server, &agent, &address).await;
    let (_, lease) = lease_for(&server, &agent, admin_id).await;
    let id = lease["leaseId"].as_str().unwrap();
    let uri = format!("/api/hardware/leases/{id}");

    let (status, body) = admin_call(&server, &admin, "DELETE", &uri, None).await;
    assert_eq!((status, &body), (StatusCode::OK, &json!({"ended": true})));
    let (_, listed) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(listed["leases"], json!([]));
    assert_eq!(listed["ended"][0]["reason"], "ended-by-admin");
    let (_, caps) = host_call(&server, &agent, "GET", "/v1/hardware", None).await;
    assert_eq!(caps["devices"][0]["free"], 4);

    let (status, body) = admin_call(&server, &admin, "DELETE", &uri, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "unknown_lease");

    let ends = audit_rows(&server, "hardware.lease.end").await;
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!((ends[0].0.as_str(), ends[0].1.as_str()), ("admin", "agent"));
    assert!(ends[0].3.starts_with("ended-by-admin after "), "{ends:?}");
    assert!(!ends[0].3.contains("://"));
}

#[tokio::test]
async fn slots_are_checked() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let (agent, _mail) = two_server_apps(&server).await;
    let address = seed_hardware(&server);
    grant_device(&server, &agent, &address).await;
    let (status, lease) = lease_for(&server, &agent, admin_id).await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    let uri = format!("/api/hardware/devices/{address}/slots");

    // 0 slots: the running lease stays, new ones are refused as full.
    let (status, body) = admin_call(&server, &admin, "PUT", &uri, Some(json!({"slots": 0}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["key"], address.as_str());
    assert_eq!(body["slots"], 0);
    assert_eq!(body["slotsDefault"], 4);
    assert_eq!(body["used"], 1);
    assert_eq!(server.state.hardware.leases().all().len(), 1);
    let (status, refused) = lease_for(&server, &agent, admin_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "full");
    let (_, listed) = host_call(&server, &agent, "GET", "/v1/hardware/leases", None).await;
    assert_eq!(listed["leases"].as_array().unwrap().len(), 1);
    assert_eq!(listed["ended"], json!([]));

    // A number again, then the default.
    let (_, body) = admin_call(&server, &admin, "PUT", &uri, Some(json!({"slots": 32}))).await;
    assert_eq!(body["slots"], 32);
    let (status, body) =
        admin_call(&server, &admin, "PUT", &uri, Some(json!({"slots": null}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["slots"], 4);

    // Out of range, wrong type, missing or extra fields: 400.
    for bad in [
        json!({"slots": 33}),
        json!({"slots": -1}),
        json!({"slots": "4"}),
        json!({"slots": 1.5}),
        json!({}),
        json!({"slots": 1, "extra": true}),
        json!([1]),
    ] {
        let (status, body) = admin_call(&server, &admin, "PUT", &uri, Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
        assert_eq!(body["error"]["code"], "bad_request");
    }
    // A device that is not there.
    let (status, body) = admin_call(
        &server,
        &admin,
        "PUT",
        "/api/hardware/devices/0000:09:00.0/slots",
        Some(json!({"slots": 1})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "unknown_device");

    let rows = audit_rows(&server, "hardware.slots").await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows.iter().all(|r| r.0 == "admin" && r.1 == address));
    let details: Vec<&str> = rows.iter().map(|r| r.3.as_str()).collect();
    assert!(details[0].ends_with(": 4 → 0"), "{details:?}");
    assert!(details[1].ends_with(": 0 → 32"), "{details:?}");
    assert!(details[2].ends_with(": 32 → 4"), "{details:?}");
    assert!(details.iter().all(|d| !d.contains("://")));
}

#[tokio::test]
async fn grants_name_known_apps_and_devices() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let (_agent, _mail) = two_server_apps(&server).await;
    // An app without a server program is no candidate.
    let window_only = rast::apphost::App::for_tests(
        "notes",
        serde_json::from_value(json!({"id": "notes", "window": {"entry": "index.js", "sdk": 1}}))
            .unwrap(),
        server.state.config.data_dir.join("apps/notes"),
    );
    server.state.apps.insert_for_tests(window_only);
    let address = seed_hardware(&server);
    let grant = |app: &str, key: &str| format!("/api/hardware/grants/{app}/{key}");
    let allow = json!({"allowed": true});

    for app in ["nothing", "notes"] {
        for body in [json!({"allowed": true}), json!({"allowed": false})] {
            let (status, answer) =
                admin_call(&server, &admin, "PUT", &grant(app, "cpu"), Some(body)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{app}: {answer}");
            assert_eq!(answer["error"]["code"], "unknown_app");
        }
    }
    for key in ["0000:09:00.0", "video99", "gpu0", "not%20a%20key"] {
        let (status, answer) = admin_call(
            &server,
            &admin,
            "PUT",
            &grant("agent", key),
            Some(allow.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{key}: {answer}");
        assert_eq!(answer["error"]["code"], "unknown_device");
    }
    // Taking back a device that is not known is not an error.
    let (status, answer) = admin_call(
        &server,
        &admin,
        "PUT",
        &grant("agent", "video99"),
        Some(json!({"allowed": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["endedLeases"], 0);
    // A malformed body is 400.
    for body in [
        json!({}),
        json!({"allowed": "yes"}),
        json!({"allowed": true, "x": 1}),
        json!([true]),
    ] {
        let (status, answer) = admin_call(
            &server,
            &admin,
            "PUT",
            &grant("agent", &address),
            Some(body),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(answer["error"]["code"], "bad_request");
    }
    assert!(audit_rows(&server, "hardware.grant").await.is_empty());

    // The CPU needs its own grant, and a grant for a device that left stays
    // listed with present: false.
    let (status, _) = admin_call(&server, &admin, "PUT", &grant("agent", "cpu"), Some(allow)).await;
    assert_eq!(status, StatusCode::OK);
    let (agent, _) = two_server_apps(&server).await;
    grant_device(&server, &agent, "video11").await;
    let (_, _, body) = server
        .request("GET", "/api/hardware/grants", None, admin.headers())
        .await;
    let gone = body["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "video11")
        .expect("video11 listed");
    assert_eq!(gone["present"], false);
    assert!(body["apps"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["appId"] != "notes"));
    let detail = &audit_rows(&server, "hardware.grant").await[0].3;
    assert_eq!(detail, "CPU");
}

// ---------------------------------------------------------------------------
// Install from NVIDIA's download (docs/BROWSER-DESIGN.md §17.18.7)
// ---------------------------------------------------------------------------

/// A plain-HTTP stand-in for `download.nvidia.com` on a local port (tests
/// only: the server never reads an address from its configuration).
struct NvidiaSite {
    port: u16,
    files: std::sync::Arc<std::sync::RwLock<std::collections::HashMap<String, Vec<u8>>>>,
}

impl NvidiaSite {
    fn start() -> Self {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().unwrap().port();
        let files: std::sync::Arc<std::sync::RwLock<std::collections::HashMap<String, Vec<u8>>>> =
            Default::default();
        let served = files.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let files = served.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut request = String::new();
                    let _ = reader.read_line(&mut request);
                    let path = request.split(' ').nth(1).unwrap_or("/").to_string();
                    let mut range = None;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                            break;
                        }
                        if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                            range = Some(v.trim().to_string());
                        }
                    }
                    let mut out = stream;
                    let Some(body) = files.read().unwrap().get(&path).cloned() else {
                        let _ = write!(out, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
                    };
                    let ranged = range.as_deref().and_then(|r| {
                        let (a, b) = r.split_once('-')?;
                        Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?))
                    });
                    match ranged {
                        Some((from, to)) if from < body.len() => {
                            let to = to.min(body.len() - 1);
                            let _ = write!(out, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{to}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len(), to - from + 1);
                            let _ = out.write_all(&body[from..=to]);
                        }
                        _ => {
                            let _ = write!(out, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                            let _ = out.write_all(&body);
                        }
                    }
                });
            }
        });
        Self { port, files }
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}/XFree86", self.port)
    }

    fn put(&self, name: &str, version: &str, body: Vec<u8>) {
        self.files
            .write()
            .unwrap()
            .insert(format!("/XFree86/Linux-x86_64/{version}/{name}"), body);
    }
}

/// The root helper of these tests: answers `status` with a `hardware`
/// version and serves `nvidia-libs` with the helper's own folder code, the
/// unpack running in this process instead of a unit.
struct NvidiaHelper {
    libs: std::sync::Arc<rast::hardware::nvidia_dir::NvidiaLibs>,
    version: u32,
}

struct InProcessUnpack;

impl rast::hardware::nvidia_dir::Unpacker for InProcessUnpack {
    fn unpack(
        &self,
        input: std::fs::File,
        arch: rast::hardware::makeself::Arch,
        version: &str,
        want: rast::hardware::makeself::Want,
    ) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        rast::hardware::makeself::unpack(input, arch, version, want, &mut out)?;
        Ok(out)
    }
}

#[async_trait::async_trait]
impl rast::terminal::helper::Launcher for NvidiaHelper {
    async fn status(&self) -> Value {
        json!({"user": "test", "hardware": self.version})
    }
    async fn command(
        &self,
        _: i64,
        _: &str,
    ) -> Result<tokio::process::Command, rast::terminal::helper::Refusal> {
        Err(rast::terminal::helper::Refusal::new(
            "unsupported",
            "no shells",
        ))
    }
    async fn run_command(
        &self,
        _: i64,
        _: &str,
        _: &str,
        _: &std::collections::BTreeMap<String, String>,
        _: std::time::Duration,
    ) -> Result<tokio::process::Command, rast::terminal::helper::Refusal> {
        Err(rast::terminal::helper::Refusal::new(
            "unsupported",
            "no shells",
        ))
    }
    async fn nvidia_libs(
        &self,
        version: &str,
        arch: rast::hardware::makeself::Arch,
        sha256: &str,
        want: rast::hardware::makeself::Want,
    ) -> Result<Value, rast::terminal::helper::Refusal> {
        let libs = self.libs.clone();
        let (version, sha256) = (version.to_string(), sha256.to_string());
        let done = tokio::task::spawn_blocking(move || libs.serve(&version, arch, &sha256, want))
            .await
            .map_err(|_| rast::terminal::helper::Refusal::new("failed", "stopped"))?;
        match done {
            Ok(answer) => {
                let mut value = serde_json::to_value(answer).unwrap();
                value["ok"] = json!(true);
                Ok(value)
            }
            Err(failure) => Err(rast::terminal::helper::Refusal::new(
                failure.code,
                failure.message,
            )),
        }
    }
}

/// Serves the helper on a socket in `dir` until the returned sender drops.
async fn serve_nvidia_helper(
    dir: &std::path::Path,
    helper: NvidiaHelper,
) -> (
    rast::terminal::TerminalClient,
    tokio::sync::oneshot::Sender<()>,
) {
    let socket = dir.join(format!("helper-{}.sock", helper.version));
    let _ = std::fs::remove_file(&socket);
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind helper");
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let launcher = std::sync::Arc::new(helper);
    let served = rast::terminal::helper::Helper::new(
        launcher,
        rast::terminal::helper::Limits {
            total: 4,
            per_owner: 2,
        },
    );
    // SAFETY: getuid has no inputs and cannot fail.
    let uid = unsafe { libc::getuid() };
    tokio::spawn(rast::terminal::helper::serve(
        served,
        listener,
        uid,
        async move {
            let _ = stopped.await;
        },
    ));
    (rast::terminal::TerminalClient::new(&socket), stop)
}

const NV_VERSION: &str = "999.1.2";
const NV_PACKAGE: &str = "NVIDIA-Linux-x86_64-999.1.2";
const NV_FILE: &str = "NVIDIA-Linux-x86_64-999.1.2-no-compat32.run";

/// An NVIDIA machine that runs a distribution RAST has no package manager
/// for, so NVIDIA's download is the suggestion: a copy of the NVIDIA fixture
/// whose module and libraries read as 999.1.2 (the committed synthetic
/// installer's version), probe rows that miss the encode library, and a data
/// folder whose library folders belong to this test's account.
struct NvidiaMachine {
    _dir: tempfile::TempDir,
    data: std::path::PathBuf,
    root: std::path::PathBuf,
}

fn nvidia_machine(server: &TestServer) -> NvidiaMachine {
    use rast::hardware::{detect::Inventory, nvidia_dir::DataDir, Memory};
    let dir = tempfile::tempdir().expect("temp dir");
    let root = dir.path().join("root");
    let status = std::process::Command::new("cp")
        .arg("-a")
        .arg(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/hardware/nvidia/root"),
        )
        .arg(&root)
        .status()
        .expect("cp");
    assert!(status.success());
    std::fs::create_dir_all(root.join("etc")).unwrap();
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/os-release/nixos"),
        root.join("etc/os-release"),
    )
    .unwrap();
    std::fs::write(
        root.join("sys/module/nvidia/version"),
        format!("{NV_VERSION}\n"),
    )
    .unwrap();
    let lib = root.join("usr/lib/x86_64-linux-gnu");
    for (link, target) in [
        ("libcuda.so.1", format!("libcuda.so.{NV_VERSION}")),
        ("libnvidia-ml.so.1", format!("libnvidia-ml.so.{NV_VERSION}")),
    ] {
        std::fs::remove_file(lib.join(link)).unwrap();
        std::os::unix::fs::symlink(target, lib.join(link)).unwrap();
    }
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    // SAFETY: geteuid has no inputs and cannot fail.
    let me = unsafe { libc::geteuid() };
    let folder = DataDir {
        path: data.clone(),
        owner: me,
    };
    server
        .state
        .hardware
        .set_library_folder_for_tests(folder.clone());
    let inventory = Inventory::read_with(&root, Memory::default(), Some(&folder));
    let nvidia_address = inventory.gpus[1].pci_address.clone();
    let answer = serde_json::from_value(json!({
        "ok": true, "format": rast::hardware::PROBE_FORMAT, "state": "done", "message": null,
        "startedAt": 1000, "finishedAt": 2000, "tools": {"gstreamer": "1.28.2"},
        "nvml": null, "v4l2": [], "units": 2, "skipped": 0,
        "video": [{
            "device": nvidia_address, "pciAddress": nvidia_address, "api": "nvenc",
            "codec": "h264", "direction": "encode", "element": null, "confirmed": false,
            "failure": "missing-element", "error": null, "hint": null,
            "need": {"id": "nvidia-encode", "version": NV_VERSION},
            "ms": 600, "bytes": null
        }],
    }))
    .expect("probe answer");
    server.state.hardware.seed_for_tests(inventory, answer);
    server.state.hardware.read_root_for_tests(root.clone());
    NvidiaMachine {
        _dir: dir,
        data,
        root,
    }
}

async fn wait_for_job(server: &TestServer, admin: &Session, job_id: &str) -> Value {
    let mut job = Value::Null;
    for _ in 0..200 {
        let (_, _, value) = server
            .request("GET", &format!("/api/jobs/{job_id}"), None, admin.headers())
            .await;
        job = value;
        if matches!(
            job["status"].as_str(),
            Some("done" | "failed" | "cancelled")
        ) {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    job
}

/// NVIDIA's download inside the Install button: offered without a package
/// manager, refused while the helper is older, then downloaded (with
/// NVIDIA's checksum), unpacked by the helper into RAST's root-owned folder,
/// audited with its source, and seen by detection. A checksum NVIDIA does not
/// publish, or one that differs, ends the job with one sentence.
#[tokio::test]
async fn nvidia_download_is_offered_without_a_manager_and_installs_the_libraries() {
    if std::env::consts::ARCH != "x86_64" {
        return;
    }
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let machine = nvidia_machine(&server);
    let site = NvidiaSite::start();
    server
        .state
        .hardware
        .set_download_base_for_tests(site.base());

    // The suggestion: NVIDIA's download, no manager, the license to show.
    let (status, _, report) = server
        .request("GET", "/api/hardware", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["system"]["manager"], Value::Null, "{report}");
    assert_eq!(report["system"]["nvidiaDownload"], true);
    let entry = &report["install"][0];
    assert_eq!(entry["package"], NV_PACKAGE, "{report}");
    assert_eq!(entry["source"], "nvidia");
    assert_eq!(entry["manager"], Value::Null);
    assert_eq!(entry["fallback"], Value::Null);
    assert_eq!(entry["version"], NV_VERSION);
    assert_eq!(
        entry["licenseUrl"],
        format!("https://download.nvidia.com/XFree86/Linux-x86_64/{NV_VERSION}/license.txt")
    );
    assert_eq!(
        report["video"][0]["install"]["package"], NV_PACKAGE,
        "{report}"
    );
    assert_eq!(report["gpus"][1]["nvidia"]["rastFolder"], Value::Null);

    let post = |package: &str| {
        server.request(
            "POST",
            "/api/hardware/install",
            Some(json!({ "package": package })),
            admin.headers_with_csrf(),
        )
    };
    // Administrators only, with the CSRF token; only a suggested name.
    let (status, ..) = server
        .request(
            "POST",
            "/api/hardware/install",
            Some(json!({"package": NV_PACKAGE})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, ..) = server
        .request(
            "POST",
            "/api/hardware/install",
            Some(json!({"package": NV_PACKAGE})),
            admin.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    for other in [
        "NVIDIA-Linux-x86_64-595.112.07",
        "NVIDIA-Linux-aarch64-999.1.2",
        "bash",
    ] {
        let (status, _, body) = post(other).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{other}: {body}");
        assert_eq!(body["error"]["code"], "not_suggested");
    }

    // A helper from before `nvidia-libs`: restart it first.
    let (old_client, stop_old) = serve_nvidia_helper(
        machine._dir.path(),
        NvidiaHelper {
            libs: std::sync::Arc::new(libs_for(&machine)),
            version: rast::terminal::HARDWARE_NVIDIA_SINCE - 1,
        },
    )
    .await;
    server.state.hardware.set_client_for_tests(old_client);
    let (status, _, body) = post(NV_PACKAGE).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "helper_restart");
    drop(stop_old);

    // The current helper; NVIDIA's own files on the local stand-in.
    let run = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/nvidia/NVIDIA-Linux-x86_64-999.1.2.run"),
    )
    .unwrap();
    use sha2::Digest;
    let sha256 = hex::encode(sha2::Sha256::digest(&run));
    let (client, _stop) = serve_nvidia_helper(
        machine._dir.path(),
        NvidiaHelper {
            libs: std::sync::Arc::new(libs_for(&machine)),
            version: rast::terminal::HARDWARE_VERSION,
        },
    )
    .await;
    server.state.hardware.set_client_for_tests(client);

    // NVIDIA publishes no checksum for this version: one sentence, and the
    // claim is released.
    let (status, _, body) = post(NV_PACKAGE).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let job = wait_for_job(&server, &admin, body["jobId"].as_str().unwrap()).await;
    assert_eq!(job["status"], "failed", "{job}");
    assert!(
        job["error"]
            .as_str()
            .unwrap_or("")
            .contains("NVIDIA publishes no checksum"),
        "{job}"
    );
    let rows = audit_rows(&server, "hardware.install").await;
    assert_eq!(rows[0].2, "failure", "{rows:?}");
    assert!(
        rows[0].3.contains("from NVIDIA: failed (") && !rows[0].3.contains("http"),
        "{rows:?}"
    );

    // A body that differs from NVIDIA's checksum is deleted.
    site.put(NV_FILE, NV_VERSION, {
        let mut other = run.clone();
        let last = other.len() - 1;
        other[last] ^= 1;
        other
    });
    site.put(
        &format!("{NV_FILE}.sha256sum"),
        NV_VERSION,
        format!("{sha256}  {NV_FILE}\n").into_bytes(),
    );
    let (status, _, body) = post(NV_PACKAGE).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let job = wait_for_job(&server, &admin, body["jobId"].as_str().unwrap()).await;
    assert_eq!(job["status"], "failed", "{job}");
    assert!(
        job["error"]
            .as_str()
            .unwrap_or("")
            .contains("does not match NVIDIA's checksum"),
        "{job}"
    );
    assert_eq!(
        std::fs::read_dir(machine.data.join("hardware-downloads"))
            .unwrap()
            .count(),
        0,
        "nothing stays after a bad download"
    );
    assert!(!machine.data.join("hardware/nvidia").exists());

    // The real thing.
    site.put(NV_FILE, NV_VERSION, run.clone());
    let (status, _, body) = post(NV_PACKAGE).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let job_id = body["jobId"].as_str().unwrap().to_string();
    // One at a time: the report shows it installing, and a second Install waits.
    let job = wait_for_job(&server, &admin, &job_id).await;
    assert_eq!(job["status"], "done", "{job}");
    assert_eq!(job["result"]["source"], "nvidia");
    assert_eq!(job["result"]["fallback"], false);
    assert_eq!(job["result"]["package"], NV_PACKAGE);
    assert_eq!(job["result"]["sha256"], sha256);
    assert_eq!(job["result"]["file"], NV_FILE);
    let names: Vec<&str> = job["result"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    // The system has libcuda at this version: encode and decode only.
    assert_eq!(
        names,
        ["libnvidia-encode.so.999.1.2", "libnvcuvid.so.999.1.2"],
        "{job}"
    );

    // The folder: RAST's own files, links, the installer gone.
    let folder = machine.data.join("hardware/nvidia").join(NV_VERSION);
    assert!(folder.join("libnvidia-encode.so.1").exists());
    assert!(folder.join("libnvcuvid.so.999.1.2").is_file());
    assert!(folder.join("SHA256SUMS").is_file() && folder.join("source.json").is_file());
    assert!(!folder.join("libcuda.so.999.1.2").exists());
    assert_eq!(
        std::fs::read_dir(machine.data.join("hardware-downloads"))
            .unwrap()
            .count(),
        0
    );

    // The audit line names the source and the hash, with no address.
    let rows = audit_rows(&server, "hardware.install").await;
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!(rows[2].2, "success", "{rows:?}");
    let detail = &rows[2].3;
    assert!(
        detail.starts_with(&format!(
            "NVIDIA video encoding library: {NV_PACKAGE} from NVIDIA (sha256 {}…): kept ",
            &sha256[..8]
        )),
        "{detail}"
    );
    assert!(
        detail.ends_with("libnvidia-encode.so.999.1.2, libnvcuvid.so.999.1.2"),
        "{detail}"
    );
    assert!(
        !detail.contains("http") && !detail.contains("127.0.0.1"),
        "{detail}"
    );

    // Detection sees the folder at the loaded version and the claim is free.
    let (_, _, report) = server
        .request("GET", "/api/hardware", None, admin.headers())
        .await;
    let found = &report["gpus"][1]["nvidia"]["rastFolder"];
    assert_eq!(found["version"], NV_VERSION, "{report}");
    assert_eq!(found["encode"], true);
    assert_eq!(found["decode"], true);
    assert_eq!(found["cuda"], false);
    assert_eq!(
        report["gpus"][1]["nvidia"]["libraries"]["nvidia-encode"],
        Value::Null,
        "the system's own libraries are left as they are"
    );
    assert!(machine.root.join("sys/module/nvidia/version").exists());
}

/// The helper side of [`serve_nvidia_helper`] for this machine.
fn libs_for(machine: &NvidiaMachine) -> rast::hardware::nvidia_dir::NvidiaLibs {
    // SAFETY: geteuid has no inputs and cannot fail.
    let me = unsafe { libc::geteuid() };
    rast::hardware::nvidia_dir::NvidiaLibs {
        data: rast::hardware::nvidia_dir::DataDir {
            path: machine.data.clone(),
            owner: me,
        },
        sys_root: machine.root.clone(),
        downloads_owner: me,
        unpacker: Box::new(InProcessUnpack),
    }
}

// ---------------------------------------------------------------------------
// Host API 13: sessions, chunked upload, byte ranges (docs/BROWSER-DESIGN.md §18.3)
// ---------------------------------------------------------------------------

/// One host API call with a raw body: the status, the headers and the bytes.
async fn host_raw(
    server: &TestServer,
    app: &HostApp,
    method: &str,
    uri: &str,
    body: Vec<u8>,
    content_length: Option<usize>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .extension(app.clone());
    if let Some(length) = content_length {
        builder = builder.header(header::CONTENT_LENGTH, length);
    }
    let response = host
        .oneshot(builder.body(Body::from(body)).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, bytes.to_vec())
}

/// The root helper as far as sessions go, on a socket in the server's
/// folder: answers `status` and the `session` area from a script.
fn scripted_session_helper(server: &TestServer) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let socket = server._dir.path().join("sessions-helper.sock");
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                if tokio::io::BufReader::new(read)
                    .read_line(&mut line)
                    .await
                    .is_err()
                {
                    return;
                }
                let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                let answer = match request["op"].as_str() {
                    Some("status") => {
                        json!({"ok": true, "user": "root", "sessions": 0, "max": 8, "session": 1})
                    }
                    Some("session") => match request["action"]["do"].as_str() {
                        Some("start") => json!({
                            "ok": true, "started": true, "browserUid": 976, "streamUid": 972,
                            "audio": request["action"]["audio"],
                            "browser": {"name": "Google Chrome", "version": "158.0.8127.36"},
                        }),
                        Some("stop") => json!({"ok": true, "stopped": true}),
                        _ => json!({
                            "ok": true, "sessions": [], "ready": true,
                            "requirements": {
                                "ready": true,
                                "browser": {"state": "ok", "name": "Google Chrome", "version": "158.0.8127.36"},
                                "pasta": {"state": "ok"}, "xvfb": {"state": "ok"},
                                "nft": {"state": "ok", "version": "1.1.6"}, "ip": {"state": "ok"},
                                "pulseaudio": {"state": "ok"},
                            },
                        }),
                    },
                    _ => json!({"ok": false, "code": "invalid", "message": "malformed request"}),
                };
                let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
            });
        }
    });
    server
        .state
        .sessions
        .set_client_for_tests(rast::terminal::TerminalClient::new(&socket));
}

/// RAST Browser as a running app that declares `app.server.sessions`, the
/// scripted helper behind the service, and the CPU as a leasable encoder.
async fn sessions_app(server: &TestServer, grant: bool) -> HostApp {
    let spec: rast::packages::manifest::AppSpec = serde_json::from_value(json!({
        "id": "browser",
        "window": {"entry": "index.js", "sdk": 1},
        "server": {
            "executable": "bin/run", "hostApi": 1,
            "apiPrefix": "/api/browser", "eventPrefix": "browser.",
            "sessions": {"kinds": ["browser"], "stream": "bin/stream"},
        },
    }))
    .unwrap();
    let app = rast::apphost::App::for_tests_in_package(
        "browser",
        "pkg-browser",
        spec,
        server.state.config.data_dir.join("apps/browser"),
    );
    app.set_running_for_tests(4242);
    server.state.apps.insert_for_tests(app.clone());
    seed_hardware(server);
    grant_device(server, &app, "cpu").await;
    scripted_session_helper(server);
    // Starts here never depend on the test machine's free memory.
    server
        .state
        .sessions
        .set_memory_for_tests(Some(8 * 1024 * 1024 * 1024));
    if grant {
        rast::hardware::grants::allow_sessions(&server.state.db, "browser", "pkg-browser", None)
            .await
            .expect("grant");
    }
    app
}

fn session_request(user: i64, lease: &str) -> Value {
    json!({"kind": "browser", "userId": user, "leaseId": lease,
           "width": 1280, "height": 720, "scale": 1, "audio": true})
}

/// A started session of `user` through the host API.
async fn start_for(server: &TestServer, app: &HostApp, user: i64) -> (String, String) {
    let (status, lease) = lease_for(server, app, user).await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    let lease_id = lease["leaseId"].as_str().unwrap().to_string();
    let (status, session) = host_call(
        server,
        app,
        "POST",
        "/v1/sessions",
        Some(session_request(user, &lease_id)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    (session["sessionId"].as_str().unwrap().to_string(), lease_id)
}

#[tokio::test]
async fn host_api_13_sessions_need_the_manifest_and_the_grant() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.user_id("admin").await;
    let (agent, _mail) = two_server_apps(&server).await;
    let browser = sessions_app(&server, false).await;

    let (status, info) = host_call(&server, &browser, "GET", "/v1/info", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(info["hostApi"], 26);

    // An app that declares no sessions: granted false, 403 on the rest.
    let (status, list) = host_call(&server, &agent, "GET", "/v1/sessions", None).await;
    assert_eq!(
        (status, &list),
        (StatusCode::OK, &json!({"granted": false}))
    );
    for (method, uri) in [
        ("POST", "/v1/sessions"),
        ("GET", "/v1/sessions/s0123456789abcdef"),
        ("DELETE", "/v1/sessions/s0123456789abcdef"),
    ] {
        let body = (method == "POST").then(|| session_request(admin, "hl_x"));
        let (status, answer) = host_call(&server, &agent, method, uri, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {answer}");
        assert_eq!(answer["error"]["code"], "not_granted");
    }
    // Even with a stale grant row: the manifest decides first.
    rast::hardware::grants::allow_sessions(&server.state.db, "agent", "ai-agent", None)
        .await
        .unwrap();
    let (_, list) = host_call(&server, &agent, "GET", "/v1/sessions", None).await;
    assert_eq!(list, json!({"granted": false}));

    // An app that declares sessions, grant off, then on.
    let (_, list) = host_call(&server, &browser, "GET", "/v1/sessions", None).await;
    assert_eq!(list, json!({"granted": false}));
    let (status, lease) = lease_for(&server, &browser, admin).await;
    assert_eq!(status, StatusCode::OK, "{lease}");
    let (status, answer) = host_call(
        &server,
        &browser,
        "POST",
        "/v1/sessions",
        Some(session_request(admin, lease["leaseId"].as_str().unwrap())),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["error"]["code"], "not_granted");
    assert!(answer["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Control Panel"));

    rast::hardware::grants::allow_sessions(&server.state.db, "browser", "pkg-browser", None)
        .await
        .unwrap();
    let (status, list) = host_call(&server, &browser, "GET", "/v1/sessions", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["granted"], true, "{list}");
    assert_eq!(list["kinds"], json!(["browser"]));
    assert_eq!(list["limits"]["perAccount"], 1);
    assert_eq!(list["limits"]["perServer"], 4);
    assert_eq!(list["limits"]["running"], 0);
    assert_eq!(list["limits"]["maxWidth"], 3840);
    assert_eq!(list["requirements"]["ready"], true, "{list}");
    assert_eq!(list["requirements"]["browser"]["name"], "Google Chrome");
    assert_eq!(list["sessions"], json!([]));
    assert_eq!(list["ended"], json!([]));

    // Bad query parameters.
    for query in ["since=abc", "waitSecs=61", "waitSecs=x"] {
        let (status, answer) = host_call(
            &server,
            &browser,
            "GET",
            &format!("/v1/sessions?{query}"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {answer}");
    }
}

#[tokio::test]
async fn a_session_starts_is_read_and_stops_through_host_api_13() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.user_id("admin").await;
    let browser = sessions_app(&server, true).await;
    let (other, _) = two_server_apps(&server).await;

    let (id, lease_id) = start_for(&server, &browser, admin).await;
    assert_eq!(id.len(), 17);
    let (_, one) = host_call(
        &server,
        &browser,
        "GET",
        &format!("/v1/sessions/{id}"),
        None,
    )
    .await;
    assert_eq!(one["sessionId"], id.as_str());
    assert_eq!(one["kind"], "browser");
    assert_eq!(one["userId"], admin);
    assert_eq!(one["leaseId"], lease_id.as_str());
    assert_eq!(one["state"], "running");
    assert_eq!(
        (one["width"].clone(), one["height"].clone()),
        (json!(1280), json!(720))
    );
    assert_eq!(one["scale"], 1);
    assert_eq!(one["audio"], true);
    assert_eq!(one["encoder"]["api"], "software");
    assert_eq!(one["browser"]["name"], "Google Chrome");
    assert_eq!(one["peers"], json!({"browserUid": 976, "streamUid": 972}));
    assert_eq!(
        one["sockets"]["cdp"],
        format!("/run/rast-sessions/browser/{id}/cdp/cdp.sock")
    );
    assert_eq!(
        one["sockets"]["stream"],
        format!("/run/rast-sessions/browser/{id}/stream/stream.sock")
    );
    assert_eq!(
        one["folders"]["downloadsInBrowser"],
        "/run/session/downloads"
    );
    assert!(one["folders"]["uploads"]
        .as_str()
        .unwrap()
        .ends_with(&format!("apps/browser/sessions/{id}/uploads")));
    assert!(one["startedAt"].as_i64().unwrap() > 0);

    // The list carries it, and the start is in the activity log.
    let (_, list) = host_call(&server, &browser, "GET", "/v1/sessions", None).await;
    assert_eq!(list["sessions"][0], one);
    assert_eq!(list["limits"]["running"], 1);
    let starts = audit_rows(&server, "hardware.session.start").await;
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(
        (starts[0].0.as_str(), starts[0].1.as_str()),
        ("admin", "browser")
    );
    assert!(!starts[0].3.contains("http"), "{starts:?}");

    // One session per account, naming it; another app reads none.
    let (status, lease) = lease_for(&server, &browser, admin).await;
    assert_eq!(status, StatusCode::OK);
    let (status, again) = host_call(
        &server,
        &browser,
        "POST",
        "/v1/sessions",
        Some(session_request(admin, lease["leaseId"].as_str().unwrap())),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(again["error"]["code"], "session_exists");
    assert_eq!(again["error"]["sessionId"], id.as_str());
    let (status, none) =
        host_call(&server, &other, "GET", &format!("/v1/sessions/{id}"), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{none}");
    let (status, none) = host_call(
        &server,
        &browser,
        "GET",
        "/v1/sessions/s0000000000000000",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(none["error"]["code"], "unknown_session");

    // DELETE stops it, the lease ends with it, and the answers say why.
    let (status, ended) = host_call(
        &server,
        &browser,
        "DELETE",
        &format!("/v1/sessions/{id}"),
        None,
    )
    .await;
    assert_eq!((status, ended), (StatusCode::OK, json!({"ended": true})));
    let (_, ended) = host_call(
        &server,
        &browser,
        "DELETE",
        &format!("/v1/sessions/{id}"),
        None,
    )
    .await;
    assert_eq!(ended, json!({"ended": false, "reason": "stopped"}));
    let (status, _) = host_call(
        &server,
        &browser,
        "GET",
        &format!("/v1/sessions/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, none) = host_call(
        &server,
        &browser,
        "DELETE",
        "/v1/sessions/s0000000000000000",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{none}");
    let (_, list) = host_call(&server, &browser, "GET", "/v1/sessions", None).await;
    assert_eq!(list["sessions"], json!([]));
    assert_eq!(list["ended"][0]["sessionId"], id.as_str());
    assert_eq!(list["ended"][0]["reason"], "stopped");
    let (_, leases) = host_call(&server, &browser, "GET", "/v1/hardware/leases", None).await;
    assert!(
        leases["ended"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["leaseId"] == lease_id.as_str() && e["reason"] == "session-ended"),
        "{leases}"
    );
    let ends = audit_rows(&server, "hardware.session.end").await;
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].0, "admin");
    assert!(ends[0].3.starts_with("stopped after"), "{ends:?}");
}

#[tokio::test]
async fn a_start_is_refused_with_the_documented_codes() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server
        .create_user("second", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.user_id("admin").await;
    let second = server.user_id("second").await;
    let alice = server.user_id("alice").await;
    let browser = sessions_app(&server, true).await;
    let (status, lease) = lease_for(&server, &browser, admin).await;
    assert_eq!(status, StatusCode::OK);
    let lease_id = lease["leaseId"].as_str().unwrap().to_string();
    let post = |body: Value| host_call(&server, &browser, "POST", "/v1/sessions", Some(body));

    // unknown_user, no_access (a window for administrators only), inactive.
    let (status, answer) = post(session_request(9999, &lease_id)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["code"], "unknown_user");
    let (status, answer) = post(session_request(alice, &lease_id)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["error"]["code"], "no_access");
    sqlx::query("UPDATE users SET active = 0 WHERE id = ?")
        .bind(second)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, answer) = post(session_request(second, &lease_id)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{answer}");
    assert_eq!(answer["error"]["code"], "no_access");
    let failures = audit_rows(&server, "hardware.session.start").await;
    assert!(
        failures
            .iter()
            .all(|r| r.2 == "failure" && r.3 == "no_access"),
        "{failures:?}"
    );
    assert_eq!(failures.len(), 2, "one per account and code: {failures:?}");

    // unsupported_kind comes before the other fields.
    let (status, answer) = post(json!({"kind": "render", "oops": 1})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert_eq!(answer["error"]["code"], "unsupported_kind");

    // bad_request: an unknown or a missing field, a value out of range.
    let mut extra = session_request(admin, &lease_id);
    extra["more"] = json!(true);
    let mut no_audio = session_request(admin, &lease_id);
    no_audio.as_object_mut().unwrap().remove("audio");
    let mut odd = session_request(admin, &lease_id);
    odd["width"] = json!(1281);
    let mut scale = session_request(admin, &lease_id);
    scale["scale"] = json!(3);
    for body in [extra, no_audio, odd, scale, json!([])] {
        let (status, answer) = post(body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}: {answer}");
        assert_eq!(answer["error"]["code"], "bad_request", "{body}");
    }
    let (status, _) = host_call(&server, &browser, "POST", "/v1/sessions", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Leases: none, and one of another account.
    let (status, answer) = post(session_request(admin, "hl_nothing")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["code"], "unknown_lease");
    let other_user = server.user_id("second").await;
    sqlx::query("UPDATE users SET active = 1 WHERE id = ?")
        .bind(other_user)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, answer) = post(session_request(second, &lease_id)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "lease_mismatch");

    // A stopped server has no pid to bind sessions to.
    browser.set_running_for_tests(0);
    let (status, answer) = post(session_request(admin, &lease_id)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert_eq!(answer["error"]["code"], "unavailable");
}

#[tokio::test]
async fn sessions_wait_for_changes() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.user_id("admin").await;
    let browser = sessions_app(&server, true).await;
    let (id, _) = start_for(&server, &browser, admin).await;
    let (_, now) = host_call(&server, &browser, "GET", "/v1/sessions", None).await;
    let revision = now["revision"].as_u64().unwrap();

    // The same revision waits; a stop wakes it.
    let uri = format!("/v1/sessions?since={revision}&waitSecs=30");
    let started = std::time::Instant::now();
    let (waited, stopped) = tokio::join!(host_call(&server, &browser, "GET", &uri, None), async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        host_call(
            &server,
            &browser,
            "DELETE",
            &format!("/v1/sessions/{id}"),
            None,
        )
        .await
    });
    assert_eq!(stopped.0, StatusCode::OK);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert!(
        waited.1["revision"].as_u64().unwrap() > revision,
        "{}",
        waited.1
    );
    assert_eq!(waited.1["sessions"], json!([]));
    assert_eq!(waited.1["ended"][0]["reason"], "stopped");

    // No change: the wait runs out with the same revision.
    let revision = waited.1["revision"].as_u64().unwrap();
    let uri = format!("/v1/sessions?since={revision}&waitSecs=1");
    let began = std::time::Instant::now();
    let (_, same) = host_call(&server, &browser, "GET", &uri, None).await;
    assert!(began.elapsed() >= std::time::Duration::from_millis(900));
    assert_eq!(same["revision"], revision);
}

#[tokio::test]
async fn administrators_list_end_and_switch_browser_sessions() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server
        .create_user("boss", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.user_id("admin").await;
    let boss = server.login("boss", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;
    let (agent, _mail) = two_server_apps(&server).await;
    let browser = sessions_app(&server, false).await;

    // Other accounts and no sign-in: refused; changes need the CSRF token.
    for (method, uri) in [
        ("GET", "/api/hardware/sessions"),
        ("DELETE", "/api/hardware/sessions/s0123456789abcdef"),
        ("PUT", "/api/hardware/grants/browser/sessions"),
    ] {
        let body = (method == "PUT").then(|| json!({"allowed": true}));
        let (status, _, _) = server
            .request(method, uri, body.clone(), HeaderMap::new())
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {uri}");
        let (status, _, _) = server
            .request(method, uri, body.clone(), alice.headers_with_csrf())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
        if method != "GET" {
            let (status, _, _) = server.request(method, uri, body, boss.headers()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: no CSRF");
        }
    }

    // The switch: not declared (409), a bad body (400), unknown app (404).
    let put = |app: &str, body: Value| {
        let (server, boss, uri) = (
            &server,
            &boss,
            format!("/api/hardware/grants/{app}/sessions"),
        );
        async move { admin_call(server, boss, "PUT", &uri, Some(body)).await }
    };
    let (status, answer) = put("agent", json!({"allowed": true})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["error"]["code"], "not_declared");
    let (status, _) = put("browser", json!({"allowed": "yes"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, answer) = put("nothing", json!({"allowed": true})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["code"], "unknown_app");

    // The grants list: null, then false, then true.
    let (_, grants) = admin_call(&server, &boss, "GET", "/api/hardware/grants", None).await;
    let sessions_of = |grants: &Value, app: &str| {
        grants["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["appId"] == app)
            .map(|a| a["sessions"].clone())
    };
    assert_eq!(sessions_of(&grants, "agent"), Some(Value::Null), "{grants}");
    assert_eq!(sessions_of(&grants, "browser"), Some(json!(false)));
    let (status, answer) = put("browser", json!({"allowed": true})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer,
        json!({"appId": "browser", "key": "sessions", "allowed": true, "endedSessions": 0})
    );
    let _ = put("browser", json!({"allowed": true})).await;
    let (_, grants) = admin_call(&server, &boss, "GET", "/api/hardware/grants", None).await;
    assert_eq!(sessions_of(&grants, "browser"), Some(json!(true)));
    let _ = &agent;
    let granted = audit_rows(&server, "hardware.grant").await;
    assert_eq!(granted.len(), 1, "audited once: {granted:?}");
    assert_eq!(
        (
            granted[0].0.as_str(),
            granted[0].1.as_str(),
            granted[0].3.as_str()
        ),
        ("boss", "browser", "Browser sessions")
    );

    // A running session is listed, and an administrator's End names them.
    let (id, lease_id) = start_for(&server, &browser, admin).await;
    let (status, list) = admin_call(&server, &boss, "GET", "/api/hardware/sessions", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["limits"], json!({"perServer": 4, "running": 1}));
    assert_eq!(list["requirements"]["ready"], true, "{list}");
    assert!(list["revision"].as_u64().unwrap() >= 1);
    let row = &list["sessions"][0];
    assert_eq!(row["sessionId"], id.as_str());
    assert_eq!(row["app"]["id"], "browser");
    assert_eq!(row["user"]["id"], admin);
    assert_eq!(row["user"]["username"], "admin");
    assert_eq!(row["kind"], "browser");
    assert_eq!(row["browser"], "Google Chrome 158");
    assert_eq!(row["encoder"], "CPU (software)");
    assert_eq!(
        (row["width"].clone(), row["audio"].clone()),
        (json!(1280), json!(true))
    );
    let (status, answer) = admin_call(
        &server,
        &boss,
        "DELETE",
        &format!("/api/hardware/sessions/{id}"),
        None,
    )
    .await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"ended": true})));
    let (status, answer) = admin_call(
        &server,
        &boss,
        "DELETE",
        &format!("/api/hardware/sessions/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");
    assert_eq!(answer["error"]["code"], "unknown_session");
    let (_, theirs) = host_call(&server, &browser, "GET", "/v1/sessions", None).await;
    assert_eq!(theirs["ended"][0]["reason"], "ended-by-admin", "{theirs}");
    let ends = audit_rows(&server, "hardware.session.end").await;
    assert_eq!(ends.len(), 1, "{ends:?}");
    assert_eq!(ends[0].0, "boss", "the administrator is the actor");
    assert!(ends[0].3.starts_with("ended-by-admin"), "{ends:?}");

    // The administrator's End of the session's lease ends the session.
    let (id, lease_id_2) = start_for(&server, &browser, admin).await;
    assert_ne!(lease_id, lease_id_2);
    let (status, answer) = admin_call(
        &server,
        &boss,
        "DELETE",
        &format!("/api/hardware/leases/{lease_id_2}"),
        None,
    )
    .await;
    assert_eq!((status, answer), (StatusCode::OK, json!({"ended": true})));
    let (_, theirs) = host_call(&server, &browser, "GET", "/v1/sessions", None).await;
    assert_eq!(theirs["sessions"], json!([]), "{theirs}");
    assert_eq!(theirs["ended"][0]["sessionId"], id.as_str());
    assert_eq!(theirs["ended"][0]["reason"], "ended-by-admin");
    let ends = audit_rows(&server, "hardware.session.end").await;
    assert_eq!(ends.len(), 2, "{ends:?}");
    assert_eq!(ends[1].0, "boss");

    // Taking the switch back ends the app's sessions in the same request.
    let (id, _) = start_for(&server, &browser, admin).await;
    let (status, answer) = put("browser", json!({"allowed": false})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(
        answer,
        json!({"appId": "browser", "key": "sessions", "allowed": false, "endedSessions": 1})
    );
    let (_, one) = host_call(
        &server,
        &browser,
        "DELETE",
        &format!("/v1/sessions/{id}"),
        None,
    )
    .await;
    assert_eq!(one, json!({"ended": false, "reason": "revoked"}));
    let (_, list) = host_call(&server, &browser, "GET", "/v1/sessions", None).await;
    assert_eq!(list, json!({"granted": false}));
    let revoked = audit_rows(&server, "hardware.revoke").await;
    assert_eq!(revoked.len(), 1, "{revoked:?}");
    assert_eq!(
        (revoked[0].0.as_str(), revoked[0].3.as_str()),
        ("boss", "Browser sessions; 1 session ended")
    );
    let ends = audit_rows(&server, "hardware.session.end").await;
    assert_eq!(ends[2].0, "boss", "{ends:?}");
    assert!(ends[2].3.starts_with("revoked"), "{ends:?}");
    // Taking back what is not granted records nothing.
    let (status, answer) = put("browser", json!({"allowed": false})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["endedSessions"], 0);
    assert_eq!(audit_rows(&server, "hardware.revoke").await.len(), 1);
}

/// Host API 13's chunked upload into an account's files.
async fn put_chunk(
    server: &TestServer,
    app: HostApp,
    id: String,
    offset: u64,
    bytes: Vec<u8>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let length = bytes.len();
    host_raw(
        server,
        &app,
        "PUT",
        &format!("/v1/files/upload/chunk?uploadId={id}&offset={offset}"),
        bytes,
        Some(length),
    )
    .await
}

#[tokio::test]
async fn host_api_13_chunked_upload_follows_files_rules() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.user_id("alice").await;
    let (agent, mail) = two_server_apps(&server).await;
    let init = |app: &HostApp, body: Value| {
        let (server, app) = (&server, app.clone());
        async move { host_call(server, &app, "POST", "/v1/files/upload/init", Some(body)).await }
    };
    let chunk = |app: &HostApp, id: &str, offset: u64, bytes: &[u8]| {
        put_chunk(&server, app.clone(), id.to_string(), offset, bytes.to_vec())
    };
    let body_of = |bytes: &[u8]| serde_json::from_slice::<Value>(bytes).unwrap_or(Value::Null);

    // A name that is taken comes back changed.
    let (status, _) = host_call(
        &server,
        &agent,
        "PUT",
        &format!("/v1/files/bytes?userId={alice}&path=%2Freport.pdf"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, opened) = init(
        &agent,
        json!({"userId": alice, "dir": "/", "name": "report.pdf", "size": 10}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    assert_eq!(opened["name"], "report (1).pdf");
    let id = opened["uploadId"].as_str().unwrap().to_string();

    // The wrong offset, a chunk past the declared size, another app.
    let (status, _, answer) = chunk(&agent, &id, 3, b"abc").await;
    assert_eq!(status, StatusCode::CONFLICT, "{}", body_of(&answer));
    assert_eq!(body_of(&answer)["error"]["code"], "conflict");
    let (status, _, answer) = chunk(&agent, &id, 0, &[0u8; 11]).await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "{}",
        body_of(&answer)
    );
    let (status, _, _) = chunk(&mail, &id, 0, b"abcd").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another app's upload reads as none"
    );
    let (status, _, _) = host_raw(
        &server,
        &agent,
        "PUT",
        &format!("/v1/files/upload/chunk?uploadId={id}&offset=0"),
        Vec::new(),
        Some(9 * 1024 * 1024),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "chunks are at most 8 MiB"
    );

    // Chunks in order; complete too early is a conflict.
    let (status, _, answer) = chunk(&agent, &id, 0, b"abcd").await;
    assert_eq!(status, StatusCode::OK, "{}", body_of(&answer));
    assert_eq!(body_of(&answer), json!({"received": 4}));
    let (status, _, _) = host_raw(
        &server,
        &agent,
        "POST",
        &format!("/v1/files/upload/complete?uploadId={id}"),
        Vec::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, _, answer) = chunk(&agent, &id, 4, b"efghij").await;
    assert_eq!(body_of(&answer), json!({"received": 10}));
    let (status, _, answer) = host_raw(
        &server,
        &agent,
        "POST",
        &format!("/v1/files/upload/complete?uploadId={id}"),
        Vec::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{}", body_of(&answer));
    assert_eq!(body_of(&answer)["entry"]["path"], "/report (1).pdf");
    assert_eq!(body_of(&answer)["entry"]["size"], 10);
    let (status, _, bytes) = host_raw(
        &server,
        &agent,
        "POST",
        "/v1/files/bytes",
        json!({"userId": alice, "path": "/report (1).pdf"})
            .to_string()
            .into_bytes(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"abcdefghij");
    // Finishing twice, or writing after: the upload is gone.
    let (status, _, _) = host_raw(
        &server,
        &agent,
        "POST",
        &format!("/v1/files/upload/complete?uploadId={id}"),
        Vec::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = chunk(&agent, &id, 10, b"x").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Path rules: the destination and the name.
    for body in [
        json!({"userId": alice, "dir": "/../etc", "name": "a", "size": 1}),
        json!({"userId": alice, "dir": "/nothing/here", "name": "a", "size": 1}),
        json!({"userId": alice, "dir": "/", "name": "../a", "size": 1}),
        json!({"userId": alice, "dir": "/", "name": "a/b", "size": 1}),
        json!({"userId": alice, "dir": "/", "name": "", "size": 1}),
        json!({"userId": alice, "name": "a"}),
        json!({"userId": alice, "name": "a", "size": 1, "overwrite": true}),
    ] {
        let (status, answer) = init(&agent, body.clone()).await;
        assert!(
            status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
            "{body}: {status} {answer}"
        );
    }
    let (status, answer) = init(&agent, json!({"userId": 9999, "name": "a", "size": 1})).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{answer}");

    // The quota.
    sqlx::query("UPDATE users SET quota_bytes = 100 WHERE id = ?")
        .bind(alice)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, answer) = init(
        &agent,
        json!({"userId": alice, "name": "big.bin", "size": 1000}),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{answer}");

    // Abort releases the quota and the id; the query needs an id and an offset.
    let (status, opened) = init(
        &agent,
        json!({"userId": alice, "name": "gone.bin", "size": 90}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    let gone = opened["uploadId"].as_str().unwrap().to_string();
    let (status, answer) = init(
        &agent,
        json!({"userId": alice, "name": "wait.bin", "size": 90}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::PAYLOAD_TOO_LARGE,
        "the first holds the room: {answer}"
    );
    let (status, _, _) = host_raw(
        &server,
        &mail,
        "DELETE",
        &format!("/v1/files/upload?uploadId={gone}"),
        Vec::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, answer) = host_raw(
        &server,
        &agent,
        "DELETE",
        &format!("/v1/files/upload?uploadId={gone}"),
        Vec::new(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body_of(&answer), json!({"cancelled": true}));
    let (status, _, _) = chunk(&agent, &gone, 0, b"x").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, opened) = init(
        &agent,
        json!({"userId": alice, "name": "again.bin", "size": 90}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the room is back: {opened}");
    let (status, _, _) = host_raw(
        &server,
        &agent,
        "PUT",
        "/v1/files/upload/chunk?offset=0",
        Vec::new(),
        Some(0),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _, _) = host_raw(
        &server,
        &agent,
        "PUT",
        &format!("/v1/files/upload/chunk?uploadId={id}"),
        Vec::new(),
        Some(0),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Four open uploads per app; another app has its own.
    sqlx::query("UPDATE users SET quota_bytes = 0 WHERE id = ?")
        .bind(alice)
        .execute(&server.state.db)
        .await
        .unwrap();
    let mut opened = 1;
    let refused = loop {
        let (status, answer) = init(
            &agent,
            json!({"userId": alice, "name": format!("n{opened}"), "size": 1}),
        )
        .await;
        if status != StatusCode::OK {
            break (status, answer);
        }
        opened += 1;
        assert!(opened <= 4, "the fifth is refused");
    };
    assert_eq!(opened, 4);
    assert_eq!(refused.0, StatusCode::TOO_MANY_REQUESTS, "{}", refused.1);
    let (status, answer) = init(&mail, json!({"userId": alice, "name": "m", "size": 1})).await;
    assert_eq!(status, StatusCode::OK, "{answer}");
}

#[tokio::test]
async fn host_api_13_reads_byte_ranges_and_keeps_whole_files() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let alice = server.user_id("alice").await;
    let (agent, _mail) = two_server_apps(&server).await;
    let bytes: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
    let (status, _, _) = host_raw(
        &server,
        &agent,
        "PUT",
        &format!("/v1/files/bytes?userId={alice}&path=%2Fa.bin"),
        bytes.clone(),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (server_ref, agent_ref) = (&server, &agent);
    let read = move |body: Value| async move {
        host_raw(
            server_ref,
            agent_ref,
            "POST",
            "/v1/files/bytes",
            body.to_string().into_bytes(),
            None,
        )
        .await
    };
    let size_of = |headers: &HeaderMap| headers["x-rast-file-size"].to_str().unwrap().to_string();

    // Absent: the whole file, as before, with its size.
    let (status, headers, body) = read(json!({"userId": alice, "path": "/a.bin"})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes);
    assert_eq!(size_of(&headers), "1000");

    // In range.
    let (status, headers, body) =
        read(json!({"userId": alice, "path": "/a.bin", "offset": 10, "length": 20})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, bytes[10..30]);
    assert_eq!(size_of(&headers), "1000");
    // Offset alone reads to the end; length alone from the start.
    let (_, _, body) = read(json!({"userId": alice, "path": "/a.bin", "offset": 990})).await;
    assert_eq!(body, bytes[990..]);
    let (_, _, body) = read(json!({"userId": alice, "path": "/a.bin", "length": 5})).await;
    assert_eq!(body, bytes[..5]);
    // Length past the end is cut there; the end itself is empty.
    let (status, _, body) =
        read(json!({"userId": alice, "path": "/a.bin", "offset": 990, "length": 100})).await;
    assert_eq!((status, body), (StatusCode::OK, bytes[990..].to_vec()));
    let (status, headers, body) =
        read(json!({"userId": alice, "path": "/a.bin", "offset": 1000, "length": 10})).await;
    assert_eq!((status, body.len()), (StatusCode::OK, 0));
    assert_eq!(size_of(&headers), "1000");
    // Past the end: 416 in RAST's shape, with the size.
    let (status, headers, body) =
        read(json!({"userId": alice, "path": "/a.bin", "offset": 1001})).await;
    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
    let answer: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(answer["error"]["code"], "range_not_satisfiable");
    assert_eq!(size_of(&headers), "1000");
    // More than 64 MiB in one call.
    let (status, _, _) =
        read(json!({"userId": alice, "path": "/a.bin", "length": 64 * 1024 * 1024 + 1})).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    // A folder or a missing file: as before.
    let (status, _, _) = read(json!({"userId": alice, "path": "/missing", "offset": 0})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// Control Panel → Alerts: administrators only, checked settings, and a
/// test that really goes out by email (through Mail's SMTP service).
#[tokio::test]
async fn alerts_are_set_by_administrators_and_reach_email() {
    let server = TestServer::start().await;
    let admin = mail_setup(&server).await;
    let dana = server.login("dana", USER_PASSWORD).await;

    let (status, _, _) = server
        .request("GET", "/api/alerts", None, dana.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/alerts",
            Some(json!({})),
            dana.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The defaults: every rule on, nowhere to send yet.
    let (status, _, view) = server
        .request("GET", "/api/alerts", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["settings"]["enabled"], true);
    assert_eq!(view["settings"]["disk"]["percent"], 90);
    assert_eq!(view["settings"]["cpu"]["minutes"], 5);
    assert_eq!(view["settings"]["cooldownMinutes"], 60);
    assert_eq!(view["settings"]["email"]["enabled"], false);
    assert_eq!(view["active"], json!([]));
    assert_eq!(view["mail"]["domain"], "lufria.tech");
    assert_eq!(view["mail"]["from"], "admin@lufria.tech");
    assert_eq!(view["mail"]["sending"], false);

    // Settings are checked.
    let mut settings = view["settings"].clone();
    settings["disk"]["percent"] = json!(100);
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/alerts",
            Some(settings),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let mut settings = view["settings"].clone();
    settings["email"] = json!({"enabled": true, "to": []});
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/alerts",
            Some(settings),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Email to an outside address. A webhook from an older Control Panel
    // window is left out: chats and webhooks are RAST Pro's Channels.
    let (smtp_port, smtp) = fake_smtp().await;
    let (status, _, body) = server
        .request(
            "PUT",
            "/api/mail/admin/smtp",
            Some(json!({"host": "127.0.0.1", "port": smtp_port, "security": "none"})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut settings = view["settings"].clone();
    settings["disk"]["percent"] = json!(85);
    settings["email"] = json!({"enabled": true, "to": ["Ops <ops@example.test>"]});
    settings["webhook"] = json!({"enabled": true, "url": "http://127.0.0.1:9/hooks/secret-token"});
    let (status, _, saved) = server
        .request(
            "PUT",
            "/api/alerts",
            Some(settings.clone()),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    assert_eq!(saved["settings"]["disk"]["percent"], 85);
    assert_eq!(saved["settings"].get("webhook"), None, "{saved}");
    assert_eq!(saved["mail"]["sending"], true);
    let (_, _, reread) = server
        .request("GET", "/api/alerts", None, admin.headers())
        .await;
    assert_eq!(reread["settings"], saved["settings"]);

    let (status, _, report) = server
        .request(
            "POST",
            "/api/alerts/test",
            Some(settings.clone()),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["email"]["ok"], true, "{report}");
    assert_eq!(report.get("webhook"), None, "{report}");
    // Another test right away waits (each may email ten addresses), and
    // only administrators may test at all.
    let (status, _, _) = server
        .request(
            "POST",
            "/api/alerts/test",
            Some(settings.clone()),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let (status, _, _) = server
        .request(
            "POST",
            "/api/alerts/test",
            Some(settings),
            dana.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (commands, data) = tokio::time::timeout(std::time::Duration::from_secs(20), smtp)
        .await
        .expect("the alert reached the SMTP server")
        .unwrap();
    assert!(
        commands
            .iter()
            .any(|c| c.eq_ignore_ascii_case("MAIL FROM:<admin@lufria.tech>")),
        "{commands:?}"
    );
    assert!(
        commands
            .iter()
            .any(|c| c.eq_ignore_ascii_case("RCPT TO:<ops@example.test>")),
        "{commands:?}"
    );
    assert!(
        data.contains("Subject: [RAST] Test alert from RAST"),
        "{data}"
    );
    assert!(data.contains("TEST: Test alert from RAST"), "{data}");

    // The test notification went to the caller only.
    let notes = |user_id: i64| {
        let db = server.state.db.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT title FROM notifications WHERE user_id = ? ORDER BY created_at",
            )
            .bind(user_id)
            .fetch_all(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(
        notes(admin.user_id).await,
        vec!["Test alert from RAST".to_string()]
    );
    assert!(notes(dana.user_id).await.is_empty());

    // The last result shows in Control Panel, and the log keeps no address
    // or webhook URL.
    let (_, _, view) = server
        .request("GET", "/api/alerts", None, admin.headers())
        .await;
    assert_eq!(view["delivery"]["email"]["ok"], true);
    assert_eq!(view["delivery"].get("webhook"), None);
    let details: Vec<String> =
        sqlx::query_scalar("SELECT detail FROM audit_logs WHERE action LIKE 'alerts.%'")
            .fetch_all(&server.state.db)
            .await
            .unwrap();
    // Saved, the email (sent by RAST's alerts, not by the administrator) and the test.
    assert_eq!(details.len(), 3, "{details:?}");
    let sent_by_admin: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM audit_logs WHERE action = 'mail.send'")
            .fetch_one(&server.state.db)
            .await
            .unwrap();
    assert_eq!(sent_by_admin, 0);
    assert!(
        details
            .iter()
            .all(|d| !d.contains("secret-token") && !d.contains("ops@example.test")),
        "{details:?}"
    );
}

/// A real alert reaches every administrator in the app; with email off
/// nothing else is tried.
#[tokio::test]
async fn real_alerts_notify_every_administrator() {
    use rast::alerts::{deliver, Event, Kind, Settings};
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server
        .create_user("second", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("dana", USER_PASSWORD, Role::User).await;
    let event = Event {
        key: "disk:/srv".into(),
        kind: Kind::Firing,
        severity: "error",
        title: "Disk /srv is 96% full".into(),
        body: "4.0 GB free of 100 GB.".into(),
        app: "monitor",
    };
    let report = deliver::deliver(
        &server.state,
        &Settings::default(),
        &[event],
        deliver::Audience::Admins,
    )
    .await;
    assert!(report.email.is_none());
    for (name, expected) in [("admin", 1), ("second", 1), ("dana", 0)] {
        let id = server.user_id(name).await;
        let rows: Vec<(String, String, String)> =
            sqlx::query_as("SELECT title, kind, app_id FROM notifications WHERE user_id = ?")
                .bind(id)
                .fetch_all(&server.state.db)
                .await
                .unwrap();
        assert_eq!(rows.len(), expected, "{name}: {rows:?}");
        if expected == 1 {
            assert_eq!(
                rows[0],
                (
                    "Disk /srv is 96% full".into(),
                    "error".into(),
                    "monitor".into()
                )
            );
        }
    }
}

/// Email alerts need Mail: without a domain the test says so instead of
/// failing quietly.
#[tokio::test]
async fn alert_emails_explain_what_mail_still_needs() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let (_, _, view) = server
        .request("GET", "/api/alerts", None, admin.headers())
        .await;
    assert_eq!(view["mail"]["domain"], Value::Null);
    assert_eq!(view["mail"]["from"], Value::Null);
    let mut settings = view["settings"].clone();
    settings["email"] = json!({"enabled": true, "to": ["ops@example.test"]});
    let (status, _, report) = server
        .request(
            "POST",
            "/api/alerts/test",
            Some(settings),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{report}");
    assert_eq!(report["email"]["ok"], false);
    assert!(
        report["email"]["detail"]
            .as_str()
            .unwrap()
            .contains("Control Panel → Mail"),
        "{report}"
    );
}

#[tokio::test]
async fn app_catalog_is_listed_and_installs_are_checked() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let alice = server.login("alice", USER_PASSWORD).await;

    let (status, _, body) = server
        .request("GET", "/api/apps/catalog", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().expect("items");
    assert!(items.len() >= 10, "{body}");
    let nextcloud = items
        .iter()
        .find(|item| item["id"] == "nextcloud")
        .expect("nextcloud");
    assert!(nextcloud["compose"].as_str().unwrap().contains("services:"));
    assert!(nextcloud["images"].as_array().unwrap().len() >= 2);
    // Generated secrets are fields of kind `secret`, never values.
    let fields = nextcloud["fields"].as_array().unwrap();
    assert!(fields.iter().any(|f| f["kind"] == "secret"));
    assert!(fields.iter().all(|f| f.get("value").is_none()));

    // Catalog and installs are for administrators only.
    let (status, _, _) = server
        .request("GET", "/api/apps/catalog", None, alice.headers())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _, _) = server
        .request(
            "POST",
            "/api/apps/catalog/jellyfin/install",
            Some(json!({"values": {}})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, _, _) = server
        .request(
            "POST",
            "/api/apps/catalog/no-such-app/install",
            Some(json!({"values": {}})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Form errors come back as 400 before Docker is needed.
    for values in [
        json!({"HTTP_PORT": "99999"}),
        json!({"UNKNOWN": "x"}),
        json!({"TRUSTED_DOMAINS": "nas"}), // no admin password
    ] {
        let (status, _, body) = server
            .request(
                "POST",
                "/api/apps/catalog/nextcloud/install",
                Some(json!({"values": values})),
                admin.headers_with_csrf(),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{values}: {body}");
    }

    // A valid form gets as far as Docker, which is not running here.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/apps/catalog/jellyfin/install",
            Some(json!({"name": "Films", "values": {"HTTP_PORT": "8096"}})),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM apps")
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(count, 0, "nothing is created without Docker");
}

/// Installs and enables RAST Pro (`pro`, `rast-pro`) with the `engine` grant.
async fn engine_provider(server: &TestServer, admin: &Session) -> HostApp {
    let pro = asking_app(server, "pro", "rast-pro", &["engine"]);
    allow_app(server, admin, "pro", "engine", true).await;
    pro
}

/// Creates a folder-backed app via the engine, publishes its pages as live
/// release 1, and returns `(id, slug)`.
async fn engine_deploy_folder_pages(
    server: &TestServer,
    package: &HostApp,
    owner_id: i64,
    name: &str,
    folder: &str,
    public_dir: &str,
    visibility: &str,
) -> (String, String) {
    let (status, body) = host_call(
        server,
        package,
        "POST",
        "/v1/engine/apps",
        Some(json!({
            "name": name,
            "ownerId": owner_id,
            "folder": folder,
            "visibility": visibility,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let base = format!("/v1/engine/apps/{id}");
    let (status, body) =
        host_call(server, package, "POST", &format!("{base}/releases"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let number = body["release"]["number"].as_u64().unwrap();
    let release = format!("{base}/releases/{number}");
    let (status, body) = host_call(
        server,
        package,
        "POST",
        &format!("{release}/files"),
        Some(json!({"from": "folder"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let pages_input = if public_dir.is_empty() {
        json!({})
    } else {
        json!({"publicDir": public_dir})
    };
    let (status, body) = host_call(
        server,
        package,
        "POST",
        &format!("{release}/pages"),
        Some(pages_input),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let (status, body) = host_call(
        server,
        package,
        "POST",
        &format!("{base}/live"),
        Some(json!({"release": number})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let slug = body["app"]["slug"].as_str().unwrap().to_string();
    (id, slug)
}

/// An app package with a server whose manifest declares these permissions.
fn asking_app(server: &TestServer, id: &str, package: &str, asks: &[&str]) -> HostApp {
    let mut program = json!({
        "executable": "bin/run", "hostApi": 1,
        "apiPrefix": format!("/api/{id}"), "eventPrefix": format!("{id}."),
    });
    for permission in asks {
        program[*permission] = json!(true);
    }
    let spec: rast::packages::manifest::AppSpec = serde_json::from_value(json!({
        "id": id,
        "window": {"entry": "index.js", "sdk": 1},
        "server": program,
    }))
    .unwrap();
    let app = rast::apphost::App::for_tests_in_package(
        id,
        package,
        spec,
        server.state.config.data_dir.join(format!("apps/{id}")),
    );
    server.state.apps.insert_for_tests(app.clone());
    app
}

#[tokio::test]
async fn host_api_info_returns_server_id_and_webapps_routes_are_gone() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = asking_app(&server, "pro", "rast-pro", &["engine", "webApps"]);

    let (status, info) = host_call(&server, &pro, "GET", "/v1/info", None).await;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert_eq!(info["hostApi"], 26);
    let (status, system) = admin_call(&server, &admin, "GET", "/api/system/info", None).await;
    assert_eq!(status, StatusCode::OK, "{system}");
    let id = info["serverId"].as_str().expect("serverId").to_string();
    assert!(rast::server_id::is_valid(&id), "{id}");
    assert_eq!(system["serverId"], id.as_str());

    // Host API 14 and 15 (/v1/webapps/*) are gone now that Web Apps is gone.
    allow_app(&server, &admin, "pro", "webapps", true).await;
    let (status, _) = host_call(&server, &pro, "GET", "/v1/webapps", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

async fn host_send(
    server: &TestServer,
    app: &HostApp,
    method: &str,
    uri: &str,
    content_type: &str,
    bytes: Vec<u8>,
) -> (StatusCode, Value) {
    let host = rast::apphost::host_api::routes().with_state(server.state.clone());
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .extension(app.clone())
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(bytes))
        .expect("request");
    let response = host.oneshot(request).await.expect("response");
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null),
    )
}

/// A tar archive of these files, gzip-compressed with `gzip`. Paths are
/// written as they are, `..` and all, as a hostile archive would.
fn site_archive(files: &[(&str, &str)], gzip: bool) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (path, body) in files {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o644);
        header.set_size(body.len() as u64);
        let name = header.as_old_mut().name.as_mut();
        name.fill(0);
        name[..path.len()].copy_from_slice(path.as_bytes());
        header.set_cksum();
        builder.append(&header, body.as_bytes()).unwrap();
    }
    let plain = builder.into_inner().unwrap();
    if !gzip {
        return plain;
    }
    let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    std::io::Write::write_all(&mut packed, &plain).unwrap();
    packed.finish().unwrap()
}

/// Allows (or takes back) a permission of an app package in Control Panel.
async fn allow_app(server: &TestServer, admin: &Session, id: &str, key: &str, allowed: bool) {
    let (status, body) = admin_call(
        server,
        admin,
        "PUT",
        &format!("/api/hardware/grants/{id}/{key}"),
        Some(json!({ "allowed": allowed })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["allowed"], allowed, "{body}");
}

/// What a visitor gets at this address.
async fn visit(server: &TestServer, path: &str) -> (StatusCode, String) {
    let (status, _, page) = server.request("GET", path, None, HeaderMap::new()).await;
    (status, page.to_string())
}

/// A new release of `app` with these files, made by `package`; its number.
async fn engine_release(
    server: &TestServer,
    package: &HostApp,
    app: &str,
    files: &[(&str, &str)],
) -> u64 {
    let (status, body) = host_call(
        server,
        package,
        "POST",
        &format!("/v1/engine/apps/{app}/releases"),
        Some(json!({ "by": "admin" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["release"]["state"], "building", "{body}");
    assert_eq!(body["release"]["createdBy"], "admin", "{body}");
    let number = body["release"]["number"].as_u64().unwrap();
    let (status, body) = host_send(
        server,
        package,
        "PUT",
        &format!("/v1/engine/apps/{app}/releases/{number}/files"),
        "application/gzip",
        site_archive(files, true),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    number
}

#[tokio::test]
async fn host_api_16_runs_web_apps_for_an_allowed_package() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin_id = server.user_id("admin").await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = asking_app(&server, "pro", "rast-pro", &["engine", "webApps"]);
    let other = asking_app(&server, "other", "pkg-other", &["engine"]);
    let plain = asking_app(&server, "plain", "pkg-plain", &[]);

    // Until an administrator allows it, a package runs nothing.
    for app in [&pro, &other, &plain] {
        for (method, uri) in [
            ("GET", "/v1/engine/apps"),
            ("GET", "/v1/engine/adoptable"),
            ("POST", "/v1/engine/apps/any/stop"),
        ] {
            let (status, body) = host_call(&server, app, method, uri, None).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {body}");
            assert_eq!(body["error"]["code"], "not_granted", "{method} {uri}");
        }
    }
    let (_, grants) = admin_call(&server, &admin, "GET", "/api/hardware/grants", None).await;
    let engine = |grants: &Value, id: &str| -> Value {
        grants["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["appId"] == id)
            .map(|a| a["engine"].clone())
            .unwrap()
    };
    assert_eq!(engine(&grants, "pro"), false, "{grants}");
    assert_eq!(engine(&grants, "plain"), Value::Null, "{grants}");
    let (status, body) = admin_call(
        &server,
        &admin,
        "PUT",
        "/api/hardware/grants/plain/engine",
        Some(json!({"allowed": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "not_declared");
    // Web apps (host API 14) is another switch: it does not open the engine.
    allow_app(&server, &admin, "pro", "webapps", true).await;
    let (status, _) = host_call(&server, &pro, "GET", "/v1/engine/apps", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    allow_app(&server, &admin, "pro", "engine", true).await;
    allow_app(&server, &admin, "other", "engine", true).await;
    let (_, grants) = admin_call(&server, &admin, "GET", "/api/hardware/grants", None).await;
    assert_eq!(engine(&grants, "pro"), true, "{grants}");

    // A pre-existing Web Apps app on an upgraded server, with a variable
    // and a live release, waiting to be adopted.
    let site = server.state.storage.homes_root.join("admin/site");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "<p>by Web Apps</p>").unwrap();
    let admin_user = rast::auth::AuthUser {
        id: admin_id,
        username: "admin".into(),
        display_name: "admin".into(),
        role: Role::Admin,
        session_id: String::new(),
        quota_bytes: 0,
        must_change_password: false,
        visit: None,
    };
    let mut env = std::collections::BTreeMap::new();
    env.insert("TOKEN".into(), "s3cret-value".into());
    let project = rast::studio::create_project(
        &server.state,
        &admin_user,
        rast::studio::CreateProjectInput {
            name: "Site".into(),
            slug: None,
            folder: "/site".into(),
            git_url: None,
            git_branch: None,
            mode: Some("static".into()),
            build_command: None,
            command: None,
            public_dir: None,
            visibility: None,
            env,
            mysql: false,
            mysql_server: Default::default(),
            mysql_database: String::new(),
            bare: false,
        },
    )
    .await
    .unwrap();
    let id = project.id.clone();
    let (first, handle) = rast::studio::deploy::begin(&server.state, &admin_user, &project)
        .await
        .unwrap();
    let first = u64::from(first);
    handle.await.unwrap();
    assert!(visit(&server, "/app/site/").await.1.contains("by Web Apps"));

    // It is adoptable until the package takes it over.
    let engine_app = format!("/v1/engine/apps/{id}");
    let (status, body) = host_call(&server, &pro, "GET", &engine_app, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "not_yours");
    let (_, body) = host_call(&server, &pro, "GET", "/v1/engine/adoptable", None).await;
    assert_eq!(body["apps"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["apps"][0]["id"], id.as_str());
    assert!(!body.to_string().contains("s3cret"), "{body}");
    let adopt = format!("{engine_app}/adopt");
    let (status, adopted) =
        host_call(&server, &pro, "POST", &adopt, Some(json!({"by": admin_id}))).await;
    assert_eq!(status, StatusCode::OK, "{adopted}");
    assert_eq!(adopted["app"]["runBy"], "pro", "{adopted}");
    assert_eq!(adopted["settings"]["folder"], "/site", "{adopted}");
    assert_eq!(adopted["variables"]["TOKEN"], "s3cret-value", "{adopted}");
    // What people get is as it was.
    assert!(visit(&server, "/app/site/").await.1.contains("by Web Apps"));

    // And another package neither changes it nor takes it over.
    let (status, body) = host_call(
        &server,
        &other,
        "POST",
        &format!("{engine_app}/releases"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "not_yours");
    let (status, body) = host_call(&server, &other, "POST", &adopt, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "run_by_other");
    let (_, body) = host_call(&server, &other, "GET", "/v1/engine/adoptable", None).await;
    assert_eq!(body["apps"].as_array().unwrap().len(), 0, "{body}");

    // A release: its files, what it is, and live. Until then the address
    // gives the one before it.
    let second = engine_release(
        &server,
        &pro,
        &id,
        &[
            ("index.html", "<p>by the package</p>"),
            ("about.html", "us"),
        ],
    )
    .await;
    assert_eq!(second, first + 1);
    let release = format!("{engine_app}/releases/{second}");
    let (status, body) = host_send(
        &server,
        &pro,
        "PUT",
        &format!("{release}/files"),
        "application/x-tar",
        site_archive(&[("index.html", "again")], false),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "has_files");
    let live = format!("{engine_app}/live");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &live,
        Some(json!({"release": second})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "not_ready");
    let (status, body) = host_call(&server, &pro, "POST", &format!("{release}/pages"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["release"]["mode"], "static", "{body}");
    assert!(visit(&server, "/app/site/").await.1.contains("by Web Apps"));
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &live,
        Some(json!({"release": second})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["liveRelease"], second, "{body}");
    assert!(visit(&server, "/app/site/")
        .await
        .1
        .contains("by the package"));
    let (_, body) = host_call(&server, &pro, "GET", &release, None).await;
    assert_eq!(body["release"]["state"], "ready", "{body}");
    // Its log has the package's lines between RAST's own.
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{release}/log"),
        Some(json!({"text": "checked by the package"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, log) = host_text(&server, &pro, &format!("{release}/log")).await;
    assert_eq!(status, StatusCode::OK, "{log}");
    assert!(log.contains("checked by the package"), "{log}");
    assert!(log.contains(pro.name.as_str()), "{log}");

    // Back to the one before, and forward again.
    for (number, page) in [(first, "by Web Apps"), (second, "by the package")] {
        let (status, body) = host_call(
            &server,
            &pro,
            "POST",
            &live,
            Some(json!({"release": number})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(visit(&server, "/app/site/").await.1.contains(page));
    }
    // The live one is neither removed nor failed; another one is.
    for (method, rest, input) in [
        ("DELETE", "", None),
        ("POST", "/fail", Some(json!({"error": "no"}))),
        ("POST", "/stop", None),
    ] {
        let (status, body) =
            host_call(&server, &pro, method, &format!("{release}{rest}"), input).await;
        assert_eq!(status, StatusCode::CONFLICT, "{method} {rest}: {body}");
        assert_eq!(body["error"]["code"], "is_live", "{method} {rest}");
    }
    let older = format!("{engine_app}/releases/{first}");
    let (status, body) = host_call(&server, &pro, "DELETE", &older, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &live,
        Some(json!({"release": first})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "no_files");

    // Files that lead out are refused, and so is a release that failed.
    let (_, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{engine_app}/releases"),
        None,
    )
    .await;
    let third = body["release"]["number"].as_u64().unwrap();
    assert_eq!(body["release"]["createdBy"], pro.name.as_str(), "{body}");
    let broken = format!("{engine_app}/releases/{third}");
    let (status, body) = host_send(
        &server,
        &pro,
        "PUT",
        &format!("{broken}/files"),
        "application/x-tar",
        site_archive(&[("../outside.html", "out")], false),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "bad_archive");
    // A server needs Docker, which is off here: said, and the package
    // decides what that means for the release.
    let (status, body) = host_send(
        &server,
        &pro,
        "PUT",
        &format!("{broken}/files"),
        "application/x-tar",
        site_archive(&[("server.js", "1")], false),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{broken}/run"),
        Some(json!({"command": "node server.js", "env": {"A": "1"}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert!(!body["error"].as_str().unwrap().is_empty(), "{body}");
    assert_eq!(body["release"]["state"], "building", "{body}");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{broken}/fail"),
        Some(json!({"error": "it did not start"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["release"]["state"], "failed", "{body}");
    assert_eq!(body["release"]["error"], "it did not start", "{body}");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &live,
        Some(json!({"release": third})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "failed");
    assert!(visit(&server, "/app/site/")
        .await
        .1
        .contains("by the package"));
}

#[tokio::test]
async fn host_api_16_makes_apps_of_its_own_and_passes_them_on() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("maya", ADMIN_PASSWORD, Role::User).await;
    let admin_id = server.user_id("admin").await;
    let maya_id = server.user_id("maya").await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = asking_app(&server, "pro", "rast-pro", &["engine"]);
    let next = asking_app(&server, "next", "pkg-next", &["engine"]);
    for id in ["pro", "next"] {
        allow_app(&server, &admin, id, "engine", true).await;
    }
    // Something private in the owner's Home.
    let home = server.state.storage.homes_root.join("admin");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("index.html"), "private").unwrap();

    // Its owner is an active administrator.
    for owner in [maya_id, 999_999] {
        let (status, body) = host_call(
            &server,
            &pro,
            "POST",
            "/v1/engine/apps",
            Some(json!({"name": "Shop", "ownerId": owner})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "bad_owner");
    }
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Shop", "ownerId": admin_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["path"], "/app/shop/", "{body}");
    assert_eq!(body["app"]["runBy"], "pro", "{body}");
    assert_eq!(body["app"]["folder"], Value::Null, "{body}");
    assert_eq!(body["app"]["source"], "package", "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let app = format!("/v1/engine/apps/{id}");

    // Without a folder there is nothing to copy: not the owner's Home.
    let (_, body) = host_call(&server, &pro, "POST", &format!("{app}/releases"), None).await;
    let number = body["release"]["number"].as_u64().unwrap();
    let files = format!("{app}/releases/{number}/files");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &files,
        Some(json!({"from": "folder"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "no_folder");
    let (status, body) =
        host_call(&server, &pro, "POST", &files, Some(json!({"from": "git"}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "no_repository");
    let (status, body) = host_call(&server, &pro, "GET", &format!("{app}/folder"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // One that is gone since then is named: its owner moved it, maybe.
    std::fs::create_dir(home.join("shop")).unwrap();
    let folder = Some(json!({"folder": "/shop"}));
    let (status, body) = host_call(&server, &pro, "PATCH", &app, folder).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    std::fs::remove_dir(home.join("shop")).unwrap();
    let from = Some(json!({"from": "folder"}));
    let (_, body) = host_call(&server, &pro, "POST", &files, from).await;
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(
        body["error"],
        "the project's folder /shop is not in File Station"
    );
    let (status, page) = admin_call(
        &server,
        &admin,
        "GET",
        &format!("/api/studio/projects/{id}/preview/"),
        None,
    )
    .await;
    assert_ne!(status, StatusCode::OK, "{page}");
    assert!(!page.to_string().contains("private"), "{page}");

    // Its name and address are the package's; an address is one app's.
    let (status, body) = host_call(
        &server,
        &pro,
        "PATCH",
        &app,
        Some(json!({"name": "The shop", "slug": "the-shop"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["path"], "/app/the-shop/", "{body}");
    let (_, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Blog", "ownerId": admin_id})),
    )
    .await;
    let blog = body["app"]["id"].as_str().unwrap().to_string();
    let (status, body) = host_call(
        &server,
        &pro,
        "PATCH",
        &format!("/v1/engine/apps/{blog}"),
        Some(json!({"slug": "the-shop"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "slug_taken");

    // Live, with its files as the package sent them.
    let number = engine_release(&server, &pro, &id, &[("index.html", "<p>open</p>")]).await;
    let release = format!("{app}/releases/{number}");
    let (_, body) = host_call(&server, &pro, "POST", &format!("{release}/pages"), None).await;
    assert_eq!(body["ok"], true, "{body}");
    let live = format!("{app}/live");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &live,
        Some(json!({"release": number})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(visit(&server, "/app/the-shop/").await.1.contains("open"));
    let (status, body) = host_call(&server, &pro, "POST", &format!("{app}/stop"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        visit(&server, "/app/the-shop/").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &live,
        Some(json!({"release": number})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The permission taken back: the package has no more say, the app stays.
    allow_app(&server, &admin, "pro", "engine", false).await;
    let (status, body) = host_call(&server, &pro, "GET", &app, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "not_granted");
    assert!(visit(&server, "/app/the-shop/").await.1.contains("open"));
    // The package uninstalled: the one that comes next may adopt its apps.
    let (status, body) = host_call(&server, &next, "POST", &format!("{app}/adopt"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "run_by_other");
    server.state.apps.remove_for_tests("pro");
    let (_, body) = host_call(&server, &next, "GET", "/v1/engine/adoptable", None).await;
    assert_eq!(body["apps"].as_array().unwrap().len(), 2, "{body}");
    let (status, body) = host_call(&server, &next, "POST", &format!("{app}/adopt"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["runBy"], "next", "{body}");
    assert!(visit(&server, "/app/the-shop/").await.1.contains("open"));

    // And removes them.
    let (status, body) = host_call(&server, &next, "DELETE", &app, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        visit(&server, "/app/the-shop/").await.0,
        StatusCode::NOT_FOUND
    );
    let (status, body) = host_call(&server, &next, "GET", &app, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "unknown_app");
}

/// The releases that "run" in a [`fake_worker`]: their port, and the server
/// that answers there.
type Running = std::collections::BTreeMap<(String, u32), (u16, tokio::task::AbortHandle)>;

/// The background programs that "run" beside them: app, release and name, and
/// whether it stays up.
type Programs = std::collections::BTreeMap<(String, u32, String), bool>;

/// What "runs" beside an app whatever its release: app and name, and what it
/// was made with.
type Services = std::collections::BTreeMap<(String, String), Value>;

/// RAST's Docker worker as far as web apps go, without Docker: it notes what
/// it is asked, and a release that runs is a small web server in this
/// process. `serve TEXT` answers every path with TEXT, `own PORT TEXT` does so
/// once it is reached on that port, `exit` ends at once, `sleep MS` takes that
/// long, and any other command works when it is a build or runs in a release,
/// except `false`. A background program runs, but for `exit`: that one is
/// started again and again.
fn fake_worker(server: &TestServer) -> std::sync::Arc<std::sync::Mutex<Vec<Value>>> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
    let socket = rast::studio::containers::control_socket(&server.state.config.worker_socket);
    let listener = tokio::net::UnixListener::bind(&socket).expect("bind the worker");
    let asked = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let running = std::sync::Arc::new(std::sync::Mutex::new(Running::new()));
    let programs = std::sync::Arc::new(std::sync::Mutex::new(Programs::new()));
    let beside = std::sync::Arc::new(std::sync::Mutex::new(Services::new()));
    let notes = asked.clone();
    let data_dir = server.state.config.data_dir.clone();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (asked, running) = (notes.clone(), running.clone());
            let (programs, beside) = (programs.clone(), beside.clone());
            let data_dir = data_dir.clone();
            tokio::spawn(async move {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                let mut rest = tokio::io::BufReader::new(read);
                rest.read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let app = request["app"].as_str().unwrap_or_default().to_string();
                let release = request["release"].as_u64().map(|n| n as u32);
                let command = request["command"].as_str().unwrap_or_default().to_string();
                let stop = |keep: &dyn Fn(u32) -> bool| {
                    running.lock().unwrap().retain(|(of, number), (_, task)| {
                        let stays = *of != app || keep(*number);
                        if !stays {
                            task.abort();
                        }
                        stays
                    });
                    let mut programs = programs.lock().unwrap();
                    programs.retain(|(of, number, _), _| *of != app || keep(*number));
                };
                if let Some(ms) = command.strip_prefix("sleep ") {
                    let ms = ms.parse().unwrap();
                    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                }
                let name = request["name"].as_str().unwrap_or_default().to_string();
                let end = |app: &str, name: &str| {
                    let mut beside = beside.lock().unwrap();
                    beside.retain(|(of, one), _| of != app || !(name.is_empty() || one == name));
                };
                let mut answer = match request["do"].as_str().unwrap() {
                    "service" if request["service"]["image"] == "broken:1" => {
                        json!({"ready": false, "error": "it stopped right after it started", "said": ["FATAL:  no space"]})
                    }
                    "service" => {
                        let service = request["service"].clone();
                        let before = beside.lock().unwrap().insert((app, name), service.clone());
                        json!({ "made": before != Some(service) })
                    }
                    "services" => {
                        let beside = beside.lock().unwrap();
                        let of = beside
                            .iter()
                            .filter(|((of, _), _)| request["app"].is_null() || *of == app);
                        let all: Vec<Value> = of
                            .map(|((app, name), service)| json!({"app": app, "name": name, "image": service["image"], "running": true, "restarts": 0, "code": 0}))
                            .collect();
                        json!({ "services": all })
                    }
                    "end-services" => {
                        end(&app, &name);
                        json!({})
                    }
                    "run" if request["part"].is_string() => {
                        let part = request["part"].as_str().unwrap().to_string();
                        let stays = command != "exit";
                        let mut programs = programs.lock().unwrap();
                        programs.insert((app, release.unwrap(), part), stays);
                        json!({})
                    }
                    "programs" => {
                        let programs = programs.lock().unwrap();
                        let of = programs
                            .iter()
                            .filter(|((of, number, _), _)| *of == app && Some(*number) == release);
                        let all: Vec<Value> = of
                            .map(|((_, _, name), stays)| {
                                let (restarts, code) = if *stays { (0, 0) } else { (3, 1) };
                                json!({"name": name, "running": stays, "restarts": restarts, "code": code})
                            })
                            .collect();
                        json!({ "programs": all })
                    }
                    "run" => {
                        let web = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                        let port = web.local_addr().unwrap().port();
                        // `own PORT TEXT`: it answers only where it listens.
                        let (own, command) = match command.strip_prefix("own ") {
                            Some(rest) => {
                                let (own, text) = rest.split_once(' ').unwrap();
                                (own.parse::<u64>().ok(), format!("serve {text}"))
                            }
                            None => (None, command),
                        };
                        if own.is_some() && request["port"].as_u64() != own {
                            let task = tokio::spawn(async move {
                                while let Ok((visitor, _)) = web.accept().await {
                                    drop(visitor);
                                }
                            });
                            running
                                .lock()
                                .unwrap()
                                .insert((app, release.unwrap()), (port, task.abort_handle()));
                        } else if let Some(text) =
                            command.strip_prefix("serve ").map(str::to_string)
                        {
                            let task = tokio::spawn(async move {
                                while let Ok((mut visitor, _)) = web.accept().await {
                                    let mut asks = [0u8; 4096];
                                    let size = visitor.read(&mut asks).await.unwrap_or(0);
                                    // `echo`: the path it was asked; `/old` has moved.
                                    let asks = String::from_utf8_lossy(&asks[..size]);
                                    let path = asks.split(' ').nth(1).unwrap_or_default();
                                    let (status, text) = match (text.as_str(), path) {
                                        ("echo", "/old") => {
                                            ("302 Found\r\nlocation: /login", "moved".to_string())
                                        }
                                        ("echo", path) => ("200 OK", format!("asked for {path}")),
                                        _ => ("200 OK", text.clone()),
                                    };
                                    let page = format!(
                                        "HTTP/1.1 {status}\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                                        text.len()
                                    );
                                    let _ = visitor.write_all(page.as_bytes()).await;
                                }
                            });
                            running
                                .lock()
                                .unwrap()
                                .insert((app, release.unwrap()), (port, task.abort_handle()));
                        }
                        json!({ "port": port })
                    }
                    "list" => {
                        let running = running.lock().unwrap();
                        let containers: Vec<Value> = running
                            .iter()
                            .map(|((app, release), (port, _))| {
                                json!({"app": app, "release": release, "running": true, "port": port})
                            })
                            .chain(programs.lock().unwrap().iter().map(
                                |((app, release, part), stays)| {
                                    json!({"app": app, "release": release, "running": stays, "part": part})
                                },
                            ))
                            .collect();
                        json!({ "containers": containers })
                    }
                    "keep" => {
                        let also = request["also"].as_u64().map(|n| n as u32);
                        stop(&|number| Some(number) == release || Some(number) == also);
                        json!({})
                    }
                    "stop" if request["parts"] == true => {
                        let mut programs = programs.lock().unwrap();
                        programs.retain(|(of, number, _), _| {
                            *of != app || release.is_some_and(|one| one != *number)
                        });
                        json!({})
                    }
                    "stop" => {
                        if release.is_none() && request["except"].is_null() {
                            end(&app, "");
                        }
                        let except = request["except"].as_u64().map(|n| n as u32);
                        stop(&|number| match release {
                            Some(one) => number != one,
                            None => Some(number) == except,
                        });
                        json!({})
                    }
                    "build" | "image" => {
                        if request["do"] == "image" {
                            let said = rast::studio::containers::log_line("#1 FROM scratch\n");
                            let _ = write.write_all(said.as_bytes()).await;
                        }
                        let text = request["from"]["dockerfile"].as_str().unwrap_or_default();
                        if text.contains("RUN slowly") {
                            // Until RAST stops waiting for it.
                            asked.lock().unwrap().push(json!({"do": "building"}));
                            let gone = rest.read(&mut [0u8; 1]).await;
                            asked
                                .lock()
                                .unwrap()
                                .push(json!({"do": "stopped", "end": gone.ok()}));
                            return;
                        }
                        if request["from"]["output"] == "files" {
                            let pages = site_archive(&[("index.html", "built pages")], false);
                            for part in pages.chunks(1000) {
                                let line = rast::studio::containers::data_line(part);
                                let _ = write.write_all(line.as_bytes()).await;
                            }
                        }
                        let works = command != "false" && !text.contains("RUN false");
                        json!({"success": works, "error": "it ended with 1"})
                    }
                    "plan" => match request["root"].as_str() {
                        Some("empty") => {
                            json!({"success": false, "error": "no provider fits", "plan": null, "info": null, "said": "looked"})
                        }
                        _ => json!({
                            "success": true, "error": "", "said": "Detected Node",
                            "plan": {"steps": [], "deploy": {"startCommand": "node server.js"}},
                            "info": {"detectedProviders": ["node"]},
                        }),
                    },
                    "ports" => {
                        let own = asked.lock().unwrap().iter().rev().find_map(|one: &Value| {
                            (one["do"] == "run" && one["app"] == request["app"]).then(|| {
                                one["command"]
                                    .as_str()?
                                    .strip_prefix("own ")
                                    .map(str::to_string)
                            })?
                        });
                        let heard: Vec<Value> = own
                            .and_then(|rest| rest.split(' ').next()?.parse::<u64>().ok())
                            .map(|port| json!({"port": port, "everywhere": port != 3000}))
                            .into_iter()
                            .collect();
                        json!({"published": 8080, "ports": heard})
                    }
                    // A command with a file that it shares with RAST: it
                    // writes one, or says what is in it.
                    "exec" if command.starts_with("export RAST_FILE=/rast/") => {
                        let (first, command) = command.split_once('\n').unwrap();
                        let file = first.rsplit_once('/').unwrap().1;
                        let service = request["service"].as_str().unwrap();
                        let share =
                            data_dir.join(format!("webapps/{app}/services/{service}/share"));
                        let file = share.join(file);
                        match command {
                            "dump" => std::fs::write(&file, "a whole database").unwrap(),
                            "link" => std::os::unix::fs::symlink("/etc/passwd", &file).unwrap(),
                            _ => (),
                        }
                        let output = match command {
                            "restore" => std::fs::read_to_string(&file).unwrap(),
                            _ => String::new(),
                        };
                        json!({"success": command != "false", "output": output})
                    }
                    "exec" => {
                        json!({"success": command != "false", "output": format!("ran {command}\n")})
                    }
                    "logs" => match request["part"].as_str().or(request["service"].as_str()) {
                        Some(part) => json!({"lines": [format!("the last line of {part}")]}),
                        None => json!({"lines": ["its last line"]}),
                    },
                    "image-sizes" => json!({"bytes": 700}),
                    _ => json!({}),
                };
                answer["ok"] = json!(true);
                asked.lock().unwrap().push(request);
                let mut line = answer.to_string();
                line.push('\n');
                let _ = write.write_all(line.as_bytes()).await;
            });
        }
    });
    asked
}

#[tokio::test]
async fn host_api_17_says_what_rast_knows_of_an_app_as_it_runs() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin_id = server.user_id("admin").await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = asking_app(&server, "pro", "rast-pro", &["engine"]);
    let other = asking_app(&server, "other", "pkg-other", &["engine"]);
    for id in ["pro", "other"] {
        allow_app(&server, &admin, id, "engine", true).await;
    }
    let folder = server.state.storage.homes_root.join("admin/shop");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("index.html"), "<p>shop</p>").unwrap();
    std::fs::write(folder.join(".env"), "MAIL_HOST=smtp.example.com\n").unwrap();
    std::fs::write(folder.join("logo.svg"), "x".repeat(5000)).unwrap();
    let (_, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Shop", "ownerId": admin_id, "folder": "/shop"})),
    )
    .await;
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let app = format!("/v1/engine/apps/{id}");
    let get = |path: String| {
        let (server, pro) = (&server, &pro);
        async move { host_call(server, pro, "GET", &path, None).await }
    };

    // Nothing is live yet.
    let (status, body) = get(app.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["now"]["running"], Value::Null, "{body}");
    assert_eq!(body["now"]["database"], Value::Null, "{body}");
    assert_eq!(body["now"]["stagingUrl"], Value::Null, "{body}");
    assert_eq!(
        body["now"]["previewUrl"],
        format!("/api/studio/projects/{id}/preview/")
    );

    // Its folder's .env, and no variables of a database.
    let (status, body) = get(format!("{app}/env")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["given"], json!({}), "{body}");
    assert_eq!(body["files"]["from"], "folder", "{body}");
    assert_eq!(body["files"]["items"][0]["name"], ".env", "{body}");
    assert!(body.to_string().contains("smtp.example.com"), "{body}");

    let (_, body) = host_call(&server, &pro, "POST", &format!("{app}/releases"), None).await;
    let number = body["release"]["number"].as_u64().unwrap();
    let release = format!("{app}/releases/{number}");
    for (step, input) in [("files", json!({"from": "folder"})), ("pages", json!({}))] {
        let path = format!("{release}/{step}");
        let (status, body) = host_call(&server, &pro, "POST", &path, Some(input)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], true, "{body}");
    }
    let live = json!({"release": number});
    host_call(&server, &pro, "POST", &format!("{app}/live"), Some(live)).await;
    let (_, body) = get(app.clone()).await;
    assert_eq!(body["now"]["running"], true, "{body}");
    let (_, body) = get(format!("{app}/disk")).await;
    assert!(body["bytes"].as_u64().unwrap() > 5000, "{body}");
    // Nobody can tell RAST about its images here.
    assert_eq!(body["images"], Value::Null, "{body}");
    host_call(&server, &pro, "POST", &format!("{app}/stop"), None).await;
    let (_, body) = get(app.clone()).await;
    assert_eq!(body["now"]["running"], Value::Null, "{body}");

    // A record waits for a Cloudflare token, and is for its own domains.
    let record = |domain: &str| format!("{app}/domains/{domain}/record");
    let (status, body) = host_call(&server, &pro, "POST", &record("shop.example.com"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["error"]["code"], "unknown_domain");
    let domain = json!({"domain": "shop.example.com"});
    host_call(
        &server,
        &pro,
        "POST",
        &format!("{app}/domains"),
        Some(domain),
    )
    .await;
    let (status, body) = host_call(&server, &pro, "POST", &record("shop.example.com"), None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "no_token");

    // Another package hears none of it.
    for path in ["env", "disk"] {
        let uri = format!("{app}/{path}");
        let (status, body) = host_call(&server, &other, "GET", &uri, None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
        assert_eq!(body["error"]["code"], "not_yours", "{path}");
    }
}

/// A release of a new engine app with `files`, and the app's path.
async fn planned_app(server: &TestServer, pro: &HostApp, files: &[(&str, &str)]) -> (String, u64) {
    let owner = server.user_id("admin").await;
    let (status, body) = host_call(
        server,
        pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Shop", "ownerId": owner, "visibility": "public"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let number = engine_release(server, pro, &id, files).await;
    (id, number)
}

#[tokio::test]
async fn host_api_24_plans_a_project_and_builds_it_from_a_text() {
    let server = TestServer::start().await;
    let asked = fake_worker(&server);
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    let (_, info) = host_call(&server, &pro, "GET", "/v1/info", None).await;
    assert_eq!(info["hostApi"], 26);

    // What App Center brings to apps without an image of their own.
    for (id, kind, version) in [
        ("nodejs", "runtime", Some("22.24.0")),
        ("php", "runtime", None),
        ("notes", "app", Some("1.0.0")),
    ] {
        sqlx::query(
            "INSERT INTO packages (id, type, name, source, publisher_id, publisher_name,
                                   default_version, created_at, updated_at)
             VALUES (?, ?, ?, 'official', 'rast', 'RAST', ?, 1, 1)",
        )
        .bind(id)
        .bind(kind)
        .bind(id)
        .bind(version)
        .execute(&server.state.db)
        .await
        .unwrap();
    }
    let (status, body) = host_call(&server, &pro, "GET", "/v1/engine/runtimes", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"items": [{"id": "nodejs", "version": "22.24.0"}]})
    );

    let files: &[(&str, &str)] = &[("package.json", "{}"), ("web/package.json", "{}")];
    let (id, number) = planned_app(&server, &pro, files).await;
    let base = format!("/v1/engine/apps/{id}/releases/{number}");
    let ask = async |step: &str, input: Value| -> (StatusCode, Value) {
        host_call(
            &server,
            &pro,
            "POST",
            &format!("{base}/{step}"),
            Some(input),
        )
        .await
    };

    // What it is, and how it is built and started.
    let config = json!({"packages": {"node": "22"}});
    let looked = json!({"root": "web", "config": config, "versions": ["node@22.11.0"]});
    let (status, body) = ask("plan", looked).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["plan"]["deploy"]["startCommand"], "node server.js");
    assert_eq!(body["info"]["detectedProviders"][0], "node");
    assert_eq!(body["release"]["number"], number);
    let seen = asked.lock().unwrap().last().cloned().unwrap();
    assert_eq!(
        (&seen["do"], &seen["root"]),
        (&json!("plan"), &json!("web"))
    );
    let told: Value = serde_json::from_str(seen["config"].as_str().unwrap()).unwrap();
    assert_eq!(told, config);
    assert_eq!(seen["versions"], json!(["node@22.11.0"]));
    let (status, body) = ask("plan", json!({"root": "empty"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["ok"], &body["error"]),
        (&json!(false), &json!("no provider fits"))
    );
    assert_eq!(body["said"], "looked");

    // An image from a text, with its variables beside it.
    let text = "FROM node:22\nCOPY . /app\n";
    let (status, body) = ask(
        "image",
        json!({
            "dockerfile": text, "root": "web", "ignore": ["node_modules"],
            "env": {"API_KEY": "hunter2"},
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["release"]["image"], "dockerfile", "{body}");
    let seen = asked.lock().unwrap().last().cloned().unwrap();
    let from = &seen["from"];
    assert_eq!(
        (&from["dockerfile"], &from["root"]),
        (&json!(text), &json!("web"))
    );
    assert_eq!(from["ignore"], "node_modules\n");
    assert_eq!(from["variables"], json!({"API_KEY": "hunter2"}));
    let (_, log) = host_text(&server, &pro, &format!("{base}/log")).await;
    assert!(
        log.contains("#1 FROM scratch") && !log.contains("hunter2"),
        "{log}"
    );
    // Its tests, as a stage of the same text: the image stays as it was.
    let (_, body) = ask(
        "image",
        json!({"dockerfile": "FROM a\nRUN false\n", "target": "tests", "output": "nothing"}),
    )
    .await;
    assert_eq!(body["ok"], false, "{body}");
    assert!(body["error"].as_str().unwrap().contains("tests"), "{body}");
    let (_, body) = ask("image", json!({"dockerfile": "FROM a\nRUN false\n"})).await;
    assert_eq!(body["ok"], false, "{body}");

    // Pages come back as files, and RAST serves them.
    let (status, body) = ask("image", json!({"dockerfile": text, "output": "files"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["publicDir"], ".rast-pages", "{body}");
    let (_, body) = ask("pages", json!({"publicDir": ".rast-pages"})).await;
    assert_eq!(body["ok"], true, "{body}");
    let live = format!("/v1/engine/apps/{id}/live");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &live,
        Some(json!({"release": number})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let page = visit(&server, "/app/shop/").await.1;
    assert!(page.contains("built pages"), "{page}");
    // Built again, they are new ones.
    let (_, body) = ask("image", json!({"dockerfile": text, "output": "files"})).await;
    assert_eq!(body["ok"], true, "{body}");

    for (step, input, code) in [
        ("image", json!({"dockerfile": "RUN x"}), "bad_dockerfile"),
        (
            "image",
            json!({"dockerfile": text, "target": "--x"}),
            "bad_target",
        ),
        (
            "image",
            json!({"dockerfile": text, "root": "../x"}),
            "bad_root",
        ),
        (
            "image",
            json!({"dockerfile": text, "ignore": ["a\nb"]}),
            "bad_ignore",
        ),
        (
            "image",
            json!({"dockerfile": text, "env": {"PORT": "1"}}),
            "bad_env",
        ),
        ("plan", json!({"root": "a/../../x"}), "bad_root"),
        ("plan", json!({"config": "text"}), "bad_config"),
        ("plan", json!({"versions": ["--env@x"]}), "bad_versions"),
    ] {
        let (status, body) = ask(step, input.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{step} {input}: {body}");
        assert_eq!(body["error"]["code"], code, "{step} {input}");
    }
    // As before, without a text: the one in its files.
    for before in [None, Some(json!({}))] {
        let uri = format!("{base}/image");
        let (status, body) = host_call(&server, &pro, "POST", &uri, before).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["error"]["code"], "no_dockerfile");
    }
    // What was built counts on the disk.
    let disk = format!("/v1/engine/apps/{id}/disk");
    let (_, body) = host_call(&server, &pro, "GET", &disk, None).await;
    assert_eq!(body["images"], 700, "{body}");
}

#[tokio::test]
async fn host_api_24_stops_a_build() {
    let server = std::sync::Arc::new(TestServer::start().await);
    let asked = fake_worker(&server);
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = std::sync::Arc::new(engine_provider(&server, &admin).await);
    let (id, number) = planned_app(&server, &pro, &[("a.txt", "1")]).await;
    let base = format!("/v1/engine/apps/{id}/releases/{number}");
    let stop = async || {
        let uri = format!("{base}/cancel");
        host_call(&server, &pro, "POST", &uri, None).await
    };
    let (status, body) = stop().await;
    assert_eq!((status, &body["stopping"]), (StatusCode::OK, &json!(false)));
    let build = {
        let (server, pro, uri) = (server.clone(), pro.clone(), format!("{base}/image"));
        tokio::spawn(async move {
            let text = json!({"dockerfile": "FROM a\nRUN slowly\n"});
            host_call(&server, &pro, "POST", &uri, Some(text)).await
        })
    };
    let heard = async |what: &str| {
        for _ in 0..200 {
            let asked: Vec<Value> = asked.lock().unwrap().clone();
            if asked.iter().any(|one| one["do"] == what) {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        false
    };
    // Once the worker builds: before that it has nothing to stop.
    assert!(heard("building").await, "the worker never built");
    assert_eq!(stop().await.1["stopping"], true);
    let (status, body) = build.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["error"], "the build was stopped");
    // The worker hears it too, and stops the build itself.
    assert!(heard("stopped").await, "the worker still builds");
}

#[tokio::test]
async fn host_api_24_finds_the_port_an_app_listens_on() {
    let server = TestServer::start().await;
    let asked = fake_worker(&server);
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    let (id, number) = planned_app(&server, &pro, &[("main.rs", "1")]).await;
    let run = format!("/v1/engine/apps/{id}/releases/{number}/run");
    let input = json!({"command": "own 8000 from its own port"});
    let (status, body) = host_call(&server, &pro, "POST", &run, Some(input)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["port"], 8000, "{body}");
    // Told where it listens, it is reached there at once.
    let before = asked.lock().unwrap().len();
    let input = json!({"command": "own 8000 from its own port", "port": 8000});
    let (_, body) = host_call(&server, &pro, "POST", &run, Some(input)).await;
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["port"], 8000, "{body}");
    let since = asked.lock().unwrap()[before..].to_vec();
    assert!(since.iter().all(|one| one["do"] != "ports"), "{since:?}");
    let (_, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("/v1/engine/apps/{id}/live"),
        Some(json!({"release": number})),
    )
    .await;
    assert_eq!(body["app"]["liveRelease"], number, "{body}");
    let page = visit(&server, "/app/shop/").await.1;
    assert!(page.contains("from its own port"), "{page}");
}

#[tokio::test]
async fn host_api_25_runs_programs_beside_a_release() {
    let server = TestServer::start().await;
    let asked = fake_worker(&server);
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    let (id, one) = planned_app(&server, &pro, &[("server.js", "1")]).await;
    let app = format!("/v1/engine/apps/{id}");
    let ask = async |number: u64, step: &str, input: Value| -> (StatusCode, Value) {
        let uri = format!("{app}/releases/{number}/{step}");
        host_call(&server, &pro, "POST", &uri, Some(input)).await
    };
    let get = async |path: &str| -> Value {
        let uri = format!("{app}{path}");
        host_call(&server, &pro, "GET", &uri, None).await.1
    };
    let program = |name: &str, command: &str| json!({"name": name, "command": command});

    // They belong to a server that runs.
    let queue = json!({"items": [program("queue", "php artisan queue:work")]});
    let (status, body) = ask(one, "programs", queue.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "not_running");
    let run = json!({"command": "serve one", "image": "dockerfile"});
    let (_, body) = ask(one, "run", run).await;
    assert_eq!(body["ok"], true, "{body}");
    for (items, code) in [
        (json!([program("../x", "a")]), "bad_program"),
        (json!([program("a", "a"), program("a", "b")]), "bad_program"),
        (json!([program("a", " ")]), "bad_command"),
        (
            Value::from_iter((0..9).map(|n| program(&format!("p{n}"), "a"))),
            "too_many_programs",
        ),
    ] {
        let (status, body) = ask(one, "programs", json!({ "items": items })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], code, "{body}");
    }

    // One that ends at once says why, and takes the others with it.
    let both = json!({"items": [program("queue", "work"), program("mail", "exit")]});
    let (status, body) = ask(one, "programs", both).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        (&body["ok"], &body["program"]),
        (&json!(false), &json!("mail"))
    );
    let error = body["error"].as_str().unwrap();
    assert!(
        error.contains("`mail` stopped right after it started"),
        "{error}"
    );
    assert!(error.contains("the last line of mail"), "{error}");
    assert_eq!(
        get(&format!("/releases/{one}/programs")).await["items"],
        json!([])
    );

    // Those that stay up, with what the app itself is given.
    let input = json!({
        "items": [program("queue", "php artisan queue:work"), program("clock", "tick")],
        "env": {"API_KEY": "hunter2"},
    });
    let (status, body) = ask(one, "programs", input).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let started: Vec<Value> = asked.lock().unwrap().clone();
    let queue = started.iter().rfind(|one| one["part"] == "queue").unwrap();
    assert_eq!(queue["do"], "run", "{queue}");
    assert_eq!(queue["command"], "php artisan queue:work");
    assert_eq!(queue["env"]["API_KEY"], "hunter2");
    assert_eq!(queue["image"], "dockerfile");
    let (_, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{app}/live"),
        Some(json!({"release": one})),
    )
    .await;
    assert_eq!(body["app"]["liveRelease"], one, "{body}");
    let now = get("").await["now"].clone();
    assert_eq!(now["running"], true, "{now}");
    assert_eq!(
        now["programs"],
        json!([{"name": "clock", "running": true}, {"name": "queue", "running": true}])
    );
    let items = get(&format!("/releases/{one}/programs")).await["items"].clone();
    assert_eq!(
        items[0],
        json!({"name": "clock", "running": true, "restarts": 0, "code": 0})
    );
    let said = get(&format!("/releases/{one}/output?program=queue")).await;
    assert_eq!(said["lines"], json!(["the last line of queue"]));
    assert!(visit(&server, "/app/shop/").await.1.contains("one"));

    // Another release's take their place, and its server goes on.
    let two = engine_release(&server, &pro, &id, &[("server.js", "2")]).await;
    ask(two, "run", json!({"command": "serve two"})).await;
    let (_, body) = ask(
        two,
        "programs",
        json!({"items": [program("queue", "work")]}),
    )
    .await;
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(
        get(&format!("/releases/{one}/programs")).await["items"],
        json!([])
    );
    assert!(visit(&server, "/app/shop/").await.1.contains("one"));

    // A command at set times keeps nobody from deploying; another one does.
    for (apart, meanwhile) in [(true, StatusCode::OK), (false, StatusCode::CONFLICT)] {
        let input = json!({"command": "sleep 900", "apart": apart, "minutes": 60, "log": false});
        let (ran, live) = tokio::join!(ask(two, "exec", input), async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let path = format!("{app}/live");
            let input = json!({"release": two});
            host_call(&server, &pro, "POST", &path, Some(input)).await
        });
        assert_eq!(ran.1["ok"], true, "{}", ran.1);
        assert_eq!(live.0, meanwhile, "{}", live.1);
    }
    let told = asked.lock().unwrap().clone();
    let told = told.iter().rfind(|one| one["do"] == "exec").unwrap();
    assert_eq!(told["minutes"], 60, "{told}");

    // A stop ends all of it.
    host_call(&server, &pro, "POST", &format!("{app}/stop"), None).await;
    assert_eq!(
        get(&format!("/releases/{two}/programs")).await["items"],
        json!([])
    );
}

#[tokio::test]
async fn host_api_25_serves_pages_before_a_server() {
    let server = TestServer::start().await;
    let _asked = fake_worker(&server);
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    let files: &[(&str, &str)] = &[
        ("server.js", "1"),
        ("web/index.html", "the first page"),
        ("web/logo.txt", "a logo"),
        ("web/api/notes.txt", "never seen"),
    ];
    let (id, number) = planned_app(&server, &pro, files).await;
    let app = format!("/v1/engine/apps/{id}");
    let run = async |input: Value| -> (StatusCode, Value) {
        let uri = format!("{app}/releases/{number}/run");
        host_call(&server, &pro, "POST", &uri, Some(input)).await
    };
    let input = |pages: Value| json!({"command": "serve from the server", "pages": pages});
    for paths in [
        json!(["api"]),
        json!(["/"]),
        json!(["/a/../b"]),
        json!(["/a?b"]),
    ] {
        let (status, body) = run(input(json!({"dir": "web", "paths": paths}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "bad_paths", "{body}");
    }
    let (_, body) = run(input(json!({"dir": "nowhere"}))).await;
    assert_eq!(body["ok"], false, "{body}");
    let said = body["error"].as_str().unwrap();
    assert!(said.contains("no index.html in nowhere"), "{said}");

    let (status, body) = run(input(json!({"dir": "web", "paths": ["/api/"]}))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(
        body["release"]["serving"],
        json!({"pages": "web", "paths": ["/api"]})
    );
    let (_, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("{app}/live"),
        Some(json!({"release": number})),
    )
    .await;
    assert_eq!(body["app"]["liveRelease"], number, "{body}");

    let ask = async |method: &str, path: &str, accept: &'static str| -> String {
        let mut headers = HeaderMap::new();
        headers.insert("accept", accept.parse().unwrap());
        let uri = format!("/app/shop{path}");
        let (_, _, page) = server.request(method, &uri, None, headers).await;
        page.to_string()
    };
    let (page, data) = ("text/html,*/*;q=0.8", "application/json");
    // Its files, and its page for the addresses it draws itself.
    for (path, accept, want) in [
        ("/", page, "the first page"),
        ("/logo.txt", data, "a logo"),
        ("/orders/5", page, "the first page"),
        // What it has not is the server's: uploads, a script's questions.
        ("/orders/5", data, "from the server"),
        ("/uploads/a.png", "image/png", "from the server"),
        // So is its path, whatever the pages have there.
        ("/api", page, "from the server"),
        ("/api/notes.txt", data, "from the server"),
        ("/apis", page, "the first page"),
    ] {
        let got = ask("GET", path, accept).await;
        assert!(got.contains(want), "{path} {accept}: {got}");
    }
    let got = ask("POST", "/", data).await;
    assert!(got.contains("from the server"), "{got}");
}

/// Many a development server takes `/api` off before the app's server sees
/// it: that server knows its `/users` only.
#[tokio::test]
async fn host_api_25_takes_a_path_off_for_the_server() {
    let server = TestServer::start().await;
    let _asked = fake_worker(&server);
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    let files = &[("server.js", "1"), ("web/index.html", "the first page")];
    let (id, number) = planned_app(&server, &pro, files).await;
    let app = format!("/v1/engine/apps/{id}");
    let run = async |pages: Value| -> (StatusCode, Value) {
        let uri = format!("{app}/releases/{number}/run");
        let input = json!({"command": "serve echo", "pages": pages});
        host_call(&server, &pro, "POST", &uri, Some(input)).await
    };
    // What is taken off is one of the server's paths.
    let (status, body) = run(json!({"dir": "web", "paths": ["/api"], "without": ["/other"]})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "bad_paths", "{body}");

    let pages = json!({"dir": "web", "paths": ["/api", "/ws"], "without": ["/api/"]});
    let (status, body) = run(pages).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["release"]["serving"],
        json!({"pages": "web", "paths": ["/api", "/ws"], "without": ["/api"]})
    );
    let live = json!({"release": number});
    host_call(&server, &pro, "POST", &format!("{app}/live"), Some(live)).await;
    for (path, want) in [
        ("/api/users?page=2", "asked for /users?page=2"),
        ("/api", "asked for /"),
        ("/ws/now", "asked for /ws/now"),
        ("/uploads/a.png", "asked for /uploads/a.png"),
    ] {
        let (_, page) = visit(&server, &format!("/app/shop{path}")).await;
        assert!(page.contains(want), "{path}: {page}");
    }
    // A redirect of its own comes back with what was taken off.
    let uri = "/app/shop/api/old";
    let (status, headers, _) = server.request("GET", uri, None, HeaderMap::new()).await;
    assert_eq!(status, StatusCode::FOUND);
    assert_eq!(headers["location"], "/app/shop/api/login");
}

#[tokio::test]
async fn host_api_25_runs_an_app_in_the_background() {
    let server = TestServer::start().await;
    let _asked = fake_worker(&server);
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    let (id, number) = planned_app(&server, &pro, &[("bot.py", "1")]).await;
    let app = format!("/v1/engine/apps/{id}");
    let ask = async |step: &str, input: Value| -> (StatusCode, Value) {
        let uri = format!("{app}/releases/{number}/{step}");
        host_call(&server, &pro, "POST", &uri, Some(input)).await
    };
    for more in [json!({"health": "/up"}), json!({"pages": {"dir": "web"}})] {
        let mut input = json!({"command": "python bot.py", "background": true});
        input
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let (status, body) = ask("run", input).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], "bad_background", "{body}");
    }
    let ends = json!({"command": "exit", "background": true});
    let (_, body) = ask("run", ends).await;
    assert_eq!(body["ok"], false, "{body}");
    let said = body["error"].as_str().unwrap();
    assert!(said.contains("stopped right after it started"), "{said}");
    assert!(said.contains("its last line"), "{said}");

    // It answers nowhere, and that is right.
    let stays = json!({"command": "own 1 quiet", "background": true});
    let (status, body) = ask("run", stays).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["release"]["serving"], json!({"background": true}));
    let (_, body) = ask("check", json!({})).await;
    assert_eq!(
        body,
        json!({"running": true, "healthy": true, "status": null})
    );
    let live = json!({"release": number});
    host_call(&server, &pro, "POST", &format!("{app}/live"), Some(live)).await;
    let (status, page) = visit(&server, "/app/shop/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("works in the background"), "{page}");
}

#[tokio::test]
async fn host_api_16_starts_servers_next_to_the_live_one() {
    let server = TestServer::start().await;
    let asked = fake_worker(&server);
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin_id = server.user_id("admin").await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = asking_app(&server, "pro", "rast-pro", &["engine"]);
    allow_app(&server, &admin, "pro", "engine", true).await;
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Shop", "ownerId": admin_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let app = format!("/v1/engine/apps/{id}");
    let files: &[(&str, &str)] = &[("server.js", "1"), ("storage/first.txt", "kept")];
    let ask = async |number: u64, step: &str, input: Value| -> (StatusCode, Value) {
        let uri = format!("{app}/releases/{number}/{step}");
        host_call(&server, &pro, "POST", &uri, Some(input)).await
    };
    let go_live = async |input: Value| -> (StatusCode, Value) {
        host_call(&server, &pro, "POST", &format!("{app}/live"), Some(input)).await
    };
    let page = async || visit(&server, "/app/shop/").await.1;

    // Built, tested and started with what the package gives it.
    let one = engine_release(&server, &pro, &id, files).await;
    let (status, body) = ask(one, "build", json!({"command": "make", "env": {"A": "1"}})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    let (_, body) = ask(one, "build", json!({"command": "false", "tests": true})).await;
    assert_eq!(body["ok"], false, "{body}");
    assert!(body["error"].as_str().unwrap().contains("tests"), "{body}");
    for (input, code) in [
        (json!({"command": "make", "env": {"PORT": "1"}}), "bad_env"),
        (json!({"command": "make", "image": "alpine"}), "bad_image"),
        (json!({"command": " "}), "bad_command"),
    ] {
        let (status, body) = ask(one, "build", input).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], code);
    }
    let (status, body) = go_live(json!({"release": one})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "not_ready");
    let run = json!({"command": "serve one", "env": {"GREETING": "hi"}, "persist": ["storage"]});
    let (status, body) = ask(one, "run", run).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["release"]["mode"], "server", "{body}");
    let started = asked
        .lock()
        .unwrap()
        .iter()
        .find(|one| one["do"] == "run")
        .cloned()
        .unwrap();
    assert_eq!(started["env"], json!({"GREETING": "hi"}), "{started}");
    // What it keeps between releases is in the app's data folder.
    let data = server.state.config.data_dir.join(format!("webapps/{id}"));
    let kept = std::fs::read_to_string(data.join("data/storage/first.txt")).unwrap();
    assert_eq!(kept, "kept");
    let (_, body) = ask(one, "check", json!({})).await;
    assert_eq!(body["healthy"], true, "{body}");
    assert_eq!(visit(&server, "/app/shop/").await.0, StatusCode::NOT_FOUND);
    let (status, body) = go_live(json!({"release": one})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(page().await.contains("one"));

    // The next one starts next to it. A command runs in it, after a copy of
    // the data, and people get it once it is live.
    let two = engine_release(&server, &pro, &id, files).await;
    let (_, body) = ask(two, "run", json!({"command": "serve two"})).await;
    assert_eq!(body["ok"], true, "{body}");
    let migrate = json!({"command": "migrate", "snapshot": true});
    let (status, body) = ask(two, "exec", migrate).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["output"], "ran migrate", "{body}");
    assert!(data
        .join(format!("snapshots/{two}/storage/first.txt"))
        .is_file());
    let (_, body) = ask(two, "exec", json!({"command": "false"})).await;
    assert_eq!(body["ok"], false, "{body}");
    assert!(page().await.contains("one"));
    let (status, body) = go_live(json!({"release": two, "others": "keep"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(page().await.contains("two"));
    // The one before still runs: back at once, without starting it.
    let (_, body) = ask(one, "check", json!({})).await;
    assert_eq!(body["running"], true, "{body}");
    let (status, body) = go_live(json!({"release": one, "others": "keep"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(page().await.contains("one"));
    let (status, body) = go_live(json!({"release": two})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(page().await.contains("two"));
    let (status, body) = go_live(json!({"release": one})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "not_running");
    let (_, body) = host_call(
        &server,
        &pro,
        "GET",
        &format!("{app}/releases/{two}/output"),
        None,
    )
    .await;
    assert_eq!(body["lines"], json!(["its last line"]), "{body}");

    // A package that stops waiting leaves no build behind without its lock.
    let slow = ask(two, "exec", json!({"command": "sleep 600"}));
    let gave_up = tokio::time::timeout(std::time::Duration::from_millis(150), slow).await;
    assert!(gave_up.is_err(), "it answered at once");
    let (status, body) = ask(two, "exec", json!({"command": "next"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "busy");
    let mut after = Value::Null;
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let (status, body) = ask(two, "exec", json!({"command": "next"})).await;
        after = body;
        if status == StatusCode::OK {
            break;
        }
    }
    assert_eq!(after["output"], "ran next", "{after}");
    let (status, log) = host_text(&server, &pro, &format!("{app}/releases/{two}/log")).await;
    assert_eq!(status, StatusCode::OK, "{log}");
    assert!(log.contains("ran sleep 600"), "{log}");

    // One that ends at once does not work, and changes nothing for people.
    let three = engine_release(&server, &pro, &id, files).await;
    let (status, body) = ask(three, "run", json!({"command": "exit"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("stopped"),
        "{body}"
    );
    let (status, body) = go_live(json!({"release": three})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "not_running");
    // The same release started again, with another command, and staged: its
    // owner sees it, everyone else the live one.
    let (_, body) = ask(three, "run", json!({"command": "serve three"})).await;
    assert_eq!(body["ok"], true, "{body}");
    let (status, body) = ask(three, "stage", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["release"]["state"], "staged", "{body}");
    let (status, staged) = admin_call(
        &server,
        &admin,
        "GET",
        &format!("/api/studio/projects/{id}/staging/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{staged}");
    assert!(staged.to_string().contains("three"), "{staged}");
    assert!(page().await.contains("two"));
    // A server started again leaves the staged one running, and keeps in
    // /data what it kept before.
    let again = json!({"command": "serve two again", "persist": ["storage"]});
    let (_, body) = ask(two, "run", again.clone()).await;
    assert_eq!(body["ok"], true, "{body}");
    let (_, body) = ask(two, "run", again).await;
    assert_eq!(body["ok"], true, "{body}");
    let (status, body) = go_live(json!({"release": two})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = ask(three, "check", json!({})).await;
    assert_eq!(body["running"], true, "{body}");
    assert!(page().await.contains("two again"));
    let kept = std::fs::read_to_string(data.join("data/storage/first.txt")).unwrap();
    assert_eq!(kept, "kept");

    // At most four run at once.
    let mut last = three;
    for _ in 0..2 {
        last = engine_release(&server, &pro, &id, files).await;
        let (_, body) = ask(last, "run", json!({"command": "serve more"})).await;
        assert_eq!(body["ok"], true, "{body}");
    }
    let fifth = engine_release(&server, &pro, &id, files).await;
    let (status, body) = ask(fifth, "run", json!({"command": "serve five"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "too_many_running");
    let (status, body) = ask(last, "stop", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, body) = ask(fifth, "run", json!({"command": "serve five"})).await;
    assert_eq!(body["ok"], true, "{body}");

    // Stopping the app stops every running release.
    let (status, _) = host_call(&server, &pro, "POST", &format!("{app}/stop"), None).await;
    assert_eq!(status, StatusCode::OK);
    let left = rast::studio::containers::Client::new(&server.state.config.worker_socket)
        .list()
        .await
        .unwrap();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn host_api_16_deploys_only_apps_of_active_administrators() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server
        .create_user("second", ADMIN_PASSWORD, Role::Admin)
        .await;
    let second_id = server.user_id("second").await;
    rast::hardware::grants::allow_engine(&server.state.db, "pro", "rast-pro", None)
        .await
        .unwrap();
    let site = server.state.storage.homes_root.join("second/site");
    std::fs::create_dir_all(&site).unwrap();
    std::fs::write(site.join("index.html"), "<p>one</p>").unwrap();
    // A grant made for another package of the same app id opens nothing.
    let impostor = asking_app(&server, "pro", "not-rast-pro", &["engine"]);
    let (status, _) = host_call(&server, &impostor, "GET", "/v1/engine/apps", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let pro = asking_app(&server, "pro", "rast-pro", &["engine"]);

    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Theirs", "ownerId": second_id, "folder": "/site"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let app_id = body["app"]["id"].as_str().unwrap().to_string();
    let (_, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("/v1/engine/apps/{app_id}/releases"),
        None,
    )
    .await;
    let number = body["release"]["number"].as_u64().unwrap();

    // A folder that was removed: nothing to deploy, and the app is free again.
    std::fs::rename(&site, site.with_file_name("away")).unwrap();
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("/v1/engine/apps/{app_id}/releases/{number}/files"),
        Some(json!({"from": "folder"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(body["release"]["stage"], "copy", "{body}");
    let (status, body) = host_call(
        &server,
        &pro,
        "GET",
        &format!("/v1/engine/apps/{app_id}/folder"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "folder_gone");
    std::fs::rename(site.with_file_name("away"), &site).unwrap();
    assert!(!server.state.studio.is_busy(&app_id));

    // Its owner is demoted: its app is no one's to deploy.
    sqlx::query("UPDATE users SET role = 'user' WHERE id = ?")
        .bind(second_id)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, body) = host_call(
        &server,
        &pro,
        "GET",
        &format!("/v1/engine/apps/{app_id}/folder"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "owner_inactive");
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        &format!("/v1/engine/apps/{app_id}/releases/{number}/files"),
        Some(json!({"from": "folder"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "owner_inactive", "{body}");
}

#[tokio::test]
async fn host_api_16_leaves_server_folders_to_administrators() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin_id = server.user_id("admin").await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = asking_app(&server, "pro", "rast-pro", &["engine"]);
    allow_app(&server, &admin, "pro", "engine", true).await;

    // Root's folders are no folder a package names, also not to look.
    for folder in ["/server", "/server/etc", " /server/var/lib/rast/ "] {
        let (status, body) = host_call(
            &server,
            &pro,
            "POST",
            "/v1/engine/apps",
            Some(json!({"name": "Root", "ownerId": admin_id, "folder": folder})),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{folder}: {body}");
        assert_eq!(body["error"]["code"], "server_folder", "{body}");
    }
    let (status, body) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "Mine", "ownerId": admin_id, "slug": "mine"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let id = body["app"]["id"].as_str().unwrap().to_string();
    let app = format!("/v1/engine/apps/{id}");
    let (status, body) = host_call(
        &server,
        &pro,
        "PATCH",
        &app,
        Some(json!({"folder": "/server/etc"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "server_folder", "{body}");

    // One an administrator chose stays with the app the package adopted.
    sqlx::query("UPDATE sandbox_projects SET folder = '/server/srv/site' WHERE id = ?")
        .bind(&id)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, body) = host_call(
        &server,
        &pro,
        "PATCH",
        &app,
        Some(json!({"name": "Site", "folder": "/server/srv/site"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["app"]["name"], "Site", "{body}");
    assert_eq!(body["app"]["onServer"], true, "{body}");
    let (status, body) = host_call(
        &server,
        &pro,
        "PATCH",
        &app,
        Some(json!({"folder": "/server/srv/other"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let folder: String = sqlx::query_scalar("SELECT folder FROM sandbox_projects WHERE id = ?")
        .bind(&id)
        .fetch_one(&server.state.db)
        .await
        .unwrap();
    assert_eq!(folder, "/server/srv/site");
}

#[tokio::test]
async fn host_api_19_engine_catalog_lists_and_stages_templates() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let admin_id = server.user_id("admin").await;
    let pro = asking_app(&server, "pro", "rast-pro", &["engine"]);

    // Without the engine grant, catalog endpoints are refused.
    let (status, body) = host_call(&server, &pro, "GET", "/v1/engine/catalog", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["error"]["code"], "not_granted", "{body}");

    allow_app(&server, &admin, "pro", "engine", true).await;

    // Listing the catalog returns every curated template with Dockerfile preview.
    let (status, list) = host_call(&server, &pro, "GET", "/v1/engine/catalog", None).await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let items = list["templates"].as_array().expect("templates array");
    assert!(items.len() >= 13, "expected at least 13 templates");
    assert!(items.iter().any(|t| t["id"] == "9router"));
    assert!(items.iter().any(|t| t["id"] == "wordpress"));

    // Fetching one template by id works; unknown id returns 404.
    let (status, one) = host_call(&server, &pro, "GET", "/v1/engine/catalog/9router", None).await;
    assert_eq!(status, StatusCode::OK, "{one}");
    assert_eq!(one["template"]["id"], "9router");
    assert!(one["template"]["dockerfile"]
        .as_str()
        .unwrap()
        .contains("EXPOSE 20128"));
    let (status, missing) = host_call(&server, &pro, "GET", "/v1/engine/catalog/nope", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["error"]["code"], "unknown_template");

    // Create a bare engine app and release, then stage 9Router into it.
    let (status, created) = host_call(
        &server,
        &pro,
        "POST",
        "/v1/engine/apps",
        Some(json!({"name": "My 9Router", "ownerId": admin_id, "slug": "my-9router"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let app_id = created["app"]["id"].as_str().unwrap().to_string();

    let (status, rel) = host_call(
        &server,
        &pro,
        "POST",
        &format!("/v1/engine/apps/{app_id}/releases"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rel}");
    let rel_num = rel["release"]["number"].as_u64().unwrap();
    let stage_uri = format!("/v1/engine/apps/{app_id}/releases/{rel_num}/template");

    // Validation errors fail before writing any files to the release.
    let (status, err) = host_call(
        &server,
        &pro,
        "POST",
        &stage_uri,
        Some(json!({"template": "9router", "values": {}})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], "bad_values");

    let (status, err) = host_call(
        &server,
        &pro,
        "POST",
        &stage_uri,
        Some(json!({
            "template": "9router",
            "values": {"INITIAL_PASSWORD": "correct horse"},
            "baseUrl": "ftp://invalid.example.test"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{err}");
    assert_eq!(err["error"]["code"], "bad_base_url");

    // Valid staging unpacks Dockerfile and returns rendered env + secretKeys.
    let (status, staged) = host_call(
        &server,
        &pro,
        "POST",
        &stage_uri,
        Some(json!({
            "template": "9router",
            "values": {"INITIAL_PASSWORD": "correct horse"},
            "baseUrl": "https://router.example.test"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{staged}");
    assert_eq!(staged["ok"], true);
    assert_eq!(staged["image"], "dockerfile");
    assert_eq!(staged["database"], Value::Null);
    assert_eq!(staged["env"]["INITIAL_PASSWORD"], "correct horse");
    assert_eq!(staged["env"]["JWT_SECRET"].as_str().unwrap().len(), 32);
    let secrets: Vec<&str> = staged["secretKeys"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(secrets.contains(&"INITIAL_PASSWORD"));
    assert!(secrets.contains(&"JWT_SECRET"));

    let release_dir = rast::studio::containers::release_dir(
        &server.state.config.data_dir,
        &app_id,
        rel_num as u32,
    );
    assert!(release_dir.join("app/Dockerfile").is_file());
    let log = std::fs::read_to_string(release_dir.join("build.log")).unwrap();
    assert!(log.contains("template 9Router (9router)"), "{log}");

    // Staging a second time on the same release is refused (has_files).
    let (status, dup) = host_call(
        &server,
        &pro,
        "POST",
        &stage_uri,
        Some(json!({
            "template": "9router",
            "values": {"INITIAL_PASSWORD": "correct horse"}
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{dup}");
    assert_eq!(dup["error"]["code"], "has_files");

    // WordPress requests managed MySQL and unpacks helper files + executable entrypoint.
    let (status, rel2) = host_call(
        &server,
        &pro,
        "POST",
        &format!("/v1/engine/apps/{app_id}/releases"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rel2}");
    let rel2_num = rel2["release"]["number"].as_u64().unwrap();
    let (status, wp) = host_call(
        &server,
        &pro,
        "POST",
        &format!("/v1/engine/apps/{app_id}/releases/{rel2_num}/template"),
        Some(json!({"template": "wordpress", "baseUrl": "https://blog.example.test"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{wp}");
    assert_eq!(wp["database"], "mysql");
    assert_eq!(wp["env"]["WORDPRESS_DB_HOST"], "localhost:${DB_SOCKET}");
    assert_eq!(wp["env"]["WORDPRESS_DB_NAME"], "${DB_DATABASE}");
    let wp_dir = rast::studio::containers::release_dir(
        &server.state.config.data_dir,
        &app_id,
        rel2_num as u32,
    );
    assert!(wp_dir.join("app/Dockerfile").is_file());
    assert!(wp_dir.join("app/wp-config.php").is_file());
    assert!(wp_dir.join("app/entrypoint.sh").is_file());
}

// ---------------------------------------------------------------------------
// Share links follow File Station's app policy
// ---------------------------------------------------------------------------

/// Deny or give back File Station for one account (a direct app rule).
async fn set_files_rule(server: &TestServer, user_id: i64, rule: &str) {
    sqlx::query(
        "INSERT OR REPLACE INTO user_app_rules (user_id, app_id, rule, updated_at)
         VALUES (?, 'files', ?, 1)",
    )
    .bind(user_id)
    .bind(rule)
    .execute(&server.state.db)
    .await
    .expect("app rule");
    rast::access::bump_generation();
}

#[tokio::test]
async fn share_links_follow_file_station_policy() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let home = server.state.storage.home_dir("alice");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("report.pdf"), b"pdf").unwrap();
    let alice = server.login("alice", USER_PASSWORD).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;

    // With File Station, Alice shares a file and the link works.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/links",
            Some(json!({"path": "/report.pdf", "expiresInHours": 24})),
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let link_id = body["link"]["id"].as_str().unwrap().to_string();
    let token = body["link"]["url"]
        .as_str()
        .unwrap()
        .trim_start_matches("/s/")
        .to_string();
    let info = format!("/api/public/links/{token}");
    let download = format!("/api/public/links/{token}/download");
    let unlock = format!("/api/public/links/{token}/unlock");
    let (status, _, body) = server.request("GET", &info, None, HeaderMap::new()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _) = server
        .request_raw("GET", &download, Vec::new(), "text/plain", HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::OK);

    // File Station denied: the signed-in routes are closed to her...
    set_files_rule(&server, alice.user_id, "none").await;
    for (method, path, body) in [
        ("GET", "/api/links".to_string(), None),
        (
            "POST",
            "/api/links".to_string(),
            Some(json!({"path": "/report.pdf", "expiresInHours": 24})),
        ),
        (
            "PATCH",
            format!("/api/links/{link_id}"),
            Some(json!({"expiresInHours": 48})),
        ),
        ("DELETE", format!("/api/links/{link_id}"), None),
    ] {
        let (status, _, answer) = server
            .request(method, &path, body, alice.headers_with_csrf())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {answer}");
    }
    // ...and her existing link answers 404 everywhere, unlock included.
    let (status, _, body) = server.request("GET", &info, None, HeaderMap::new()).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, _) = server
        .request_raw("GET", &download, Vec::new(), "text/plain", HeaderMap::new())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let mut origin = HeaderMap::new();
    origin.insert(header::ORIGIN, "https://rast.test".parse().unwrap());
    let (status, _, body) = server
        .request("POST", &unlock, Some(json!({"password": "x"})), origin)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");

    // An administrator still sees and manages every link.
    let (status, _, body) = server
        .request("GET", "/api/links?all=true", None, admin.headers())
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["items"].as_array().map(Vec::len), Some(1), "{body}");

    // Given File Station back, the same link works again.
    set_files_rule(&server, alice.user_id, "inherit").await;
    let (status, _, body) = server.request("GET", &info, None, HeaderMap::new()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = server
        .request(
            "DELETE",
            &format!("/api/links/{link_id}"),
            None,
            alice.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
}

/// Control Panel → Share links: administrators decide who may share, and a
/// link pauses while its owner may not.
#[tokio::test]
async fn an_administrators_rules_decide_about_share_links() {
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let home = server.state.storage.home_dir("alice");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("report.pdf"), b"pdf").unwrap();
    std::fs::write(home.join("other.txt"), b"other").unwrap();
    let alice = server.login("alice", USER_PASSWORD).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let call = async |who: &Session, method: &str, path: &str, body: Option<Value>| {
        let (status, _, body) = server
            .request(method, path, body, who.headers_with_csrf())
            .await;
        (status, body)
    };
    let share = |path: &str| Some(json!({"path": path, "expiresInHours": 24}));

    let (status, made) = call(&alice, "POST", "/api/links", share("/report.pdf")).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let link_id = made["link"]["id"].as_str().unwrap().to_string();
    let page = |made: &Value| {
        let url = made["link"]["url"].as_str().unwrap();
        format!("/api/public/links/{}", url.trim_start_matches("/s/"))
    };
    let public = page(&made);
    let (_, made) = call(
        &alice,
        "POST",
        "/api/links",
        Some(json!({"path": "/other.txt", "expiresInHours": 24, "password": "Open-sesame-42"})),
    )
    .await;
    let locked = page(&made);
    let opens = async || {
        let (status, _, _) = server.request("GET", &public, None, HeaderMap::new()).await;
        status == StatusCode::OK
    };
    assert!(opens().await);

    // The rules are the administrators'.
    let rules = |who: &str| {
        Some(json!({"who": who, "onlyWritable": false, "passwordRequired": false, "maxHours": 48}))
    };
    for (method, body) in [("GET", None), ("PUT", rules("nobody"))] {
        let (status, body) = call(&alice, method, "/api/links/rules", body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method}: {body}");
    }
    for bad in [
        json!({"who": "friends", "onlyWritable": false, "passwordRequired": false, "maxHours": 48}),
        json!({"who": "everyone", "onlyWritable": false, "passwordRequired": false, "maxHours": 0}),
        json!({"who": "everyone"}),
    ] {
        let (status, body) = call(&admin, "PUT", "/api/links/rules", Some(bad)).await;
        assert!(status.is_client_error(), "{status}: {body}");
    }
    assert!(opens().await);

    let (status, body) = call(&admin, "PUT", "/api/links/rules", rules("admins")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["rules"]["who"], "admins");
    assert!(!opens().await, "her link pauses");
    // One with a password is gone as well, before anybody types it.
    let mut origin = HeaderMap::new();
    origin.insert(header::ORIGIN, "https://rast.test".parse().unwrap());
    let password = Some(json!({"password": "Open-sesame-42"}));
    for (method, path, body) in [
        ("GET", locked.clone(), None),
        ("GET", format!("{locked}/download"), None),
        ("POST", format!("{locked}/unlock"), password.clone()),
    ] {
        let (status, _, body) = server.request(method, &path, body, origin.clone()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {body}");
    }
    let (status, body) = call(&alice, "POST", "/api/links", share("/other.txt")).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let change = Some(json!({"expiresInHours": 1}));
    let (status, body) = call(
        &alice,
        "PATCH",
        &format!("/api/links/{link_id}"),
        change.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    // She sees why, and only her own.
    let (_, body) = call(&alice, "GET", "/api/links?check=true", None).await;
    assert_eq!(body["allowed"], false, "{body}");
    for item in body["items"].as_array().unwrap() {
        assert_eq!(item["state"], "paused", "{item}");
    }
    let (status, body) = call(&alice, "GET", "/api/links?all=true", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // Given back, the same link opens again, within the longest time.
    let (status, body) = call(&admin, "PUT", "/api/links/rules", rules("everyone")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(opens().await);
    let (_, _, body) = server.request("GET", &locked, None, HeaderMap::new()).await;
    assert_eq!(body, json!({"locked": true}));
    let unlock = format!("{locked}/unlock");
    let (status, _, body) = server.request("POST", &unlock, password, origin).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let long = Some(json!({"path": "/other.txt", "expiresInHours": 72}));
    let (status, body) = call(&alice, "POST", "/api/links", long).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = call(&alice, "PATCH", &format!("/api/links/{link_id}"), change).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let left = body["link"]["expiresAt"].as_i64().unwrap() - rast::db::now_ms();
    assert!((3_000_000..=3_600_000).contains(&left), "{left}");

    // An administrator finds it among everybody's, page by page.
    let (status, body) = call(&alice, "POST", "/api/links", share("/other.txt")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for (query, total, shown) in [
        ("", 3, 3),
        ("&q=REPORT", 1, 1),
        ("&q=alice", 3, 3),
        ("&q=bob", 0, 0),
        ("&page=2&perPage=1", 3, 1),
        ("&page=9&perPage=1", 3, 0),
    ] {
        let path = format!("/api/links?all=true&check=true{query}");
        let (status, body) = call(&admin, "GET", &path, None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["total"], total, "{query}: {body}");
        assert_eq!(
            body["items"].as_array().unwrap().len(),
            shown,
            "{query}: {body}"
        );
    }
    // Stopping somebody's link is hers and the administrators' to do;
    // changing it only hers.
    let path = format!("/api/links/{link_id}");
    let hours = Some(json!({"expiresInHours": 2}));
    let (status, body) = call(&admin, "PATCH", &path, hours).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    let (status, body) = call(&admin, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!opens().await);
}

/// File Station's answers to a name that is taken, and "Compress to zip".
#[tokio::test]
async fn copies_restores_and_zips_meet_names_that_are_taken() {
    let server = TestServer::start().await;
    server.create_user("alice", USER_PASSWORD, Role::User).await;
    let home = server.state.storage.home_dir("alice");
    std::fs::create_dir_all(home.join("dest")).unwrap();
    std::fs::write(home.join("a.txt"), b"new").unwrap();
    std::fs::write(home.join("dest/a.txt"), b"old").unwrap();
    let alice = server.login("alice", USER_PASSWORD).await;
    let post = async |path: &str, body: Value| {
        let (status, _, body) = server
            .request("POST", path, Some(body), alice.headers_with_csrf())
            .await;
        (status, body)
    };
    let run = async |path: &str, body: Value| {
        let (status, body) = post(path, body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        let job = wait_for_job(&server, &alice, body["jobId"].as_str().unwrap()).await;
        assert_eq!(job["status"], "done", "{path}: {job}");
        job["result"].clone()
    };
    let read = |name: &str| std::fs::read_to_string(home.join(name)).unwrap();

    // As before without an answer, and with one nobody knows.
    let copy = |mode: Option<&str>, dest: &str| {
        let mut body = json!({"paths": ["/a.txt"], "destDir": dest});
        if let Some(mode) = mode {
            body["onConflict"] = json!(mode);
        }
        body
    };
    let (status, body) = post("/api/files/copy", copy(None, "/dest")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, _) = post("/api/files/copy", copy(Some("overwrite"), "/dest")).await;
    assert!(status.is_client_error());
    // The root helper has no such thing.
    let server_folder =
        json!({"paths": ["/a.txt"], "destDir": "/server/tmp", "onConflict": "replace"});
    let (status, body) = post("/api/files/copy", server_folder).await;
    assert!(status.is_client_error(), "{status}: {body}");

    run("/api/files/copy", copy(Some("rename"), "/")).await;
    assert_eq!(read("a (2).txt"), "new");
    let result = run("/api/files/copy", copy(Some("replace"), "/dest")).await;
    assert_eq!(result["replaced"], 1, "{result}");
    assert_eq!(read("dest/a.txt"), "new");

    // What was replaced waits in the recycle bin.
    let (_, _, bin) = server
        .request("GET", "/api/files/trash", None, alice.headers())
        .await;
    assert_eq!(bin["items"][0]["originalPath"], "/dest/a.txt", "{bin}");
    let ids = json!([bin["items"][0]["id"]]);
    let restore = "/api/files/trash/restore";
    let (status, body) = post(restore, json!({"ids": ids})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) = post(restore, json!({"ids": ids, "onConflict": "replace"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = post(restore, json!({"ids": ids, "onConflict": "rename"})).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["restored"][0]["path"], "/dest/a (2).txt", "{body}");
    assert_eq!(read("dest/a (2).txt"), "old");

    let result = run("/api/files/compress", json!({"paths": ["/dest"]})).await;
    assert_eq!(result["path"], "/dest.zip", "{result}");
    assert_eq!(result["files"], 2, "{result}");
    let mut zip =
        zip::ZipArchive::new(std::fs::File::open(home.join("dest.zip")).unwrap()).unwrap();
    let mut text = String::new();
    std::io::Read::read_to_string(&mut zip.by_name("dest/a (2).txt").unwrap(), &mut text).unwrap();
    assert_eq!(text, "old");
    for paths in [
        json!([]),
        json!(["/"]),
        json!(["/nothing"]),
        json!(["/server/etc"]),
    ] {
        let (status, body) = post("/api/files/compress", json!({"paths": paths})).await;
        assert!(status.is_client_error(), "{paths} {status}: {body}");
    }
}

/// The guard of overload protection, played by the test: it reads its orders
/// and answers in its state file, as `rast overload guard` does.
struct PlayedGuard {
    dir: tempfile::TempDir,
    state: std::sync::Arc<std::sync::Mutex<rast::overload::types::State>>,
}

impl PlayedGuard {
    fn new(server: &TestServer) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        server.state.overload.play(dir.path());
        let guard = Self {
            dir,
            state: Default::default(),
        };
        guard.change(|state| state.format = 1);
        guard
    }

    fn change(&self, how: impl FnOnce(&mut rast::overload::types::State)) {
        let mut state = self.state.lock().unwrap();
        how(&mut state);
        let new = self.dir.path().join("state.new");
        std::fs::write(&new, serde_json::to_vec(&*state).unwrap()).unwrap();
        std::fs::rename(new, self.dir.path().join("state.json")).unwrap();
    }

    fn orders(&self) -> rast::overload::types::Orders {
        let bytes = std::fs::read(self.dir.path().join("orders.json")).unwrap();
        rast::overload::types::Orders::parse(&bytes).unwrap()
    }

    /// Something took too much a while ago, and is held.
    fn hold(&self, id: u64, path: &str, way: rast::overload::types::Way) {
        self.hold_at(id, path, way, db::now_ms() - 10_000);
    }

    fn hold_at(&self, id: u64, path: &str, way: rast::overload::types::Way, since: i64) {
        use rast::overload::types::{Culprit, Event, Hold, Kind, What};
        let hold = Hold {
            id,
            path: path.into(),
            kind: Kind::Memory,
            way,
            since,
            culprit: Some(Culprit {
                name: "node".into(),
                pid: 77,
                processes: 3,
            }),
            apart: way == rast::overload::types::Way::Paused,
            used: 24_000_000_000,
            limit: 25_000_000_000,
            ending: false,
        };
        self.change(|state| {
            state.holds.push(hold.clone());
            state.events.push(Event {
                seq: id,
                at: since,
                total: 33_000_000_000,
                ..Event::about(What::Began, hold)
            });
        });
    }

    /// Carries out one order, as soon as it comes.
    fn answer(&self, seq: u64) -> tokio::task::JoinHandle<()> {
        use rast::overload::types::{Event, Orders, State, What, Wish};
        let (dir, state) = (self.dir.path().to_path_buf(), self.state.clone());
        tokio::spawn(async move {
            for _ in 0..200 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                let Ok(bytes) = std::fs::read(dir.join("orders.json")) else {
                    continue;
                };
                let Some(order) = Orders::parse(&bytes)
                    .ok()
                    .and_then(|orders| orders.orders.into_iter().find(|o| o.seq == seq))
                else {
                    continue;
                };
                let write = |bytes: Vec<u8>| {
                    std::fs::write(dir.join("state.new"), bytes).unwrap();
                    std::fs::rename(dir.join("state.new"), dir.join("state.json")).unwrap();
                };
                if order.wish == Wish::End {
                    // A big program takes a while.
                    let bytes = {
                        let mut state = state.lock().unwrap();
                        state.done = seq;
                        let ending = state.holds.iter_mut().find(|h| h.id == order.hold);
                        ending.unwrap().ending = true;
                        serde_json::to_vec(&*state).unwrap()
                    };
                    write(bytes);
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
                let bytes = {
                    let mut state: std::sync::MutexGuard<'_, State> = state.lock().unwrap();
                    let at = state.holds.iter().position(|h| h.id == order.hold);
                    let hold = state.holds.remove(at.unwrap());
                    let what = match order.wish {
                        Wish::End => What::Ended,
                        Wish::Free => What::Freed,
                    };
                    state.done = seq;
                    state.events.push(Event {
                        seq: 100 + seq,
                        at: db::now_ms(),
                        ..Event::about(what, hold)
                    });
                    serde_json::to_vec(&*state).unwrap()
                };
                write(bytes);
                return;
            }
            panic!("order {seq} never came");
        })
    }
}

/// Control Panel → Overload protection: administrators see what is held,
/// are told once, and what they choose reaches the guard.
#[tokio::test]
async fn overload_protection_tells_administrators_and_does_what_they_choose() {
    use rast::overload::types::Way;
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    server.create_user("dana", USER_PASSWORD, Role::User).await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let dana = server.login("dana", USER_PASSWORD).await;
    let get = |path: &'static str| server.request("GET", path, None, admin.headers());

    for (method, path, body) in [
        ("GET", "/api/overload", None),
        ("GET", "/api/overload/programs", None),
        (
            "PUT",
            "/api/overload",
            Some(json!({"enabled": false, "never": []})),
        ),
        (
            "POST",
            "/api/overload/holds/1",
            Some(json!({"action": "end"})),
        ),
    ] {
        let (status, _, _) = server
            .request(method, path, body, dana.headers_with_csrf())
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }

    // On by default. A RAST that is not the server's own service leaves the
    // server alone.
    let (status, _, view) = get("/api/overload").await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["enabled"], true);
    assert_eq!(view["status"], "starting");
    assert_eq!(view["holds"], json!([]));

    let guard = PlayedGuard::new(&server);
    guard.hold(1, "system.slice/rast-terminal.service", Way::Paused);
    guard.hold(2, "system.slice/shop.service", Way::Ceiling);
    let (_, _, view) = get("/api/overload").await;
    assert_eq!(view["status"], "on", "{view}");
    let held = view["holds"].as_array().unwrap();
    assert_eq!(held.len(), 2);
    assert_eq!(held[0]["who"], "node in Terminal");
    assert_eq!(held[0]["way"], "paused");
    assert_eq!(
        (&held[0]["canEnd"], &held[0]["canRestart"]),
        (&json!(true), &json!(false)),
        "everybody's shells run in there"
    );
    assert_eq!(held[1]["who"], "shop");
    assert_eq!(
        (&held[1]["canEnd"], &held[1]["canRestart"]),
        (&json!(false), &json!(true))
    );
    assert_eq!(
        held[1]["program"],
        json!({"sort": "service", "name": "shop.service"})
    );

    // Told once each, with the way to the page; RAST Pro's channels hear it
    // too.
    let (_, _, _) = get("/api/overload").await;
    let (_, _, bell) = get("/api/notifications").await;
    let mut titles: Vec<&str> = bell["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["title"].as_str().unwrap())
        .collect();
    titles.sort_unstable();
    assert_eq!(
        titles,
        [
            "RAST limited the memory of shop",
            "RAST paused node in Terminal"
        ],
        "{bell}"
    );
    let note = &bell["items"][0];
    assert_eq!(note["appId"], "controlpanel", "{note}");
    assert!(note.to_string().contains("\"tab\":\"overload\""), "{note}");
    let logged = server.state.alerts.since(None);
    assert_eq!(logged.events.len(), 2);
    assert!(logged.events[0].key.starts_with("overload:held:Memory:"));
    let (_, _, theirs) = server
        .request("GET", "/api/notifications", None, dana.headers())
        .await;
    assert_eq!(theirs["items"], json!([]), "{theirs}");

    // The service itself is restarted, not ended.
    let act = |id: u64, action: &'static str| {
        server.request(
            "POST",
            match id {
                1 => "/api/overload/holds/1",
                2 => "/api/overload/holds/2",
                203 => "/api/overload/holds/203",
                _ => "/api/overload/holds/9",
            },
            Some(json!({ "action": action })),
            admin.headers_with_csrf(),
        )
    };
    let (status, _, body) = act(2, "end").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _, _) = act(9, "end").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = act(1, "explode").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    // End the one, let the other go on for an hour.
    let answered = guard.answer(1);
    let (status, _, view) = act(1, "end").await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["holds"][0]["ending"], true);
    answered.await.unwrap();
    let (_, _, view) = get("/api/overload").await;
    assert_eq!(view["holds"].as_array().unwrap().len(), 1);
    assert_eq!(view["recent"][0]["who"], "node in Terminal");
    assert_eq!(view["recent"][0]["over"]["what"], "ended");
    assert_eq!(view["recent"][0]["over"]["by"], "admin");
    let answered = guard.answer(2);
    let (status, _, view) = act(2, "free").await;
    assert_eq!(status, StatusCode::OK, "{view}");
    answered.await.unwrap();
    assert_eq!(view["holds"], json!([]));
    assert_eq!(view["free"][0]["label"], "shop");
    let free = &guard.orders().free[0];
    assert_eq!(free.0, "shop.service");
    let left = free.1 - db::now_ms();
    assert!((3_500_000..=3_600_000).contains(&left), "{left}");

    // The hour can be ended early.
    let again = json!({"enabled": true, "never": [], "free": []});
    let (status, _, view) = server
        .request(
            "PUT",
            "/api/overload",
            Some(again),
            admin.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["free"], json!([]));
    assert!(guard.orders().free.is_empty());
    guard.hold_at(203, "system.slice/shop.service", Way::Paused, db::now_ms());
    let answered = guard.answer(3);
    let (status, _, _) = act(203, "free").await;
    assert_eq!(status, StatusCode::OK);
    answered.await.unwrap();

    // It took the last of the memory after all: it is held again, that is
    // told again, and the hour is over.
    guard.hold_at(207, "system.slice/shop.service", Way::Paused, db::now_ms());
    let (_, _, view) = get("/api/overload").await;
    assert_eq!(view["free"], json!([]), "{view}");
    assert_eq!(view["holds"][0]["who"], "node in shop");
    let (_, _, bell) = get("/api/notifications").await;
    assert_eq!(bell["items"].as_array().unwrap().len(), 3, "{bell}");
    guard.change(|state| state.holds.clear());

    // Never limited: the names reach the guard.
    let never = json!([
        {"sort": "service", "name": "mysql.service"},
        {"sort": "service", "name": "mysql.service"},
        {"sort": "account", "name": "1000"},
    ]);
    let put = |body: Value| {
        server.request(
            "PUT",
            "/api/overload",
            Some(body),
            admin.headers_with_csrf(),
        )
    };
    let (status, _, view) = put(json!({"enabled": true, "never": never})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(view["never"].as_array().unwrap().len(), 2);
    assert_eq!(view["never"][0]["label"], "mysql");
    assert_eq!(guard.orders().never, ["mysql.service", "user-1000.slice"]);
    for name in ["../evil.service", "", "a/b"] {
        let never = json!([{"sort": "service", "name": name}]);
        let (status, _, _) = put(json!({"enabled": true, "never": never})).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name:?}");
    }
    let (_, _, running) = get("/api/overload/programs").await;
    assert!(running["items"].is_array(), "{running}");

    // Off: nothing is held, and the page says so.
    let (status, _, view) = put(json!({"enabled": false, "never": []})).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    assert_eq!(
        (&view["enabled"], &view["status"]),
        (&json!(false), &json!("off"))
    );

    // Everything is in the activity log.
    let (_, _, log) = get("/api/logs?perPage=100").await;
    let log = log.to_string();
    for action in [
        "overload.limit",
        "overload.end",
        "overload.free",
        "overload.update",
    ] {
        assert!(log.contains(action), "{action}");
    }
}

/// What the guard did before RAST restarted, or before the server did, is
/// neither told again nor left open.
#[tokio::test]
async fn overload_protection_carries_on_after_a_restart() {
    use rast::overload::types::Way;
    let server = TestServer::start().await;
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let guard = PlayedGuard::new(&server);
    guard.hold(1, "system.slice/shop.service", Way::Ceiling);
    let titles = |server: &TestServer, admin: &Session| {
        let (state, id) = (server.state.clone(), admin.user_id);
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT title FROM notifications WHERE user_id = ? ORDER BY id",
            )
            .bind(id)
            .fetch_all(&state.db)
            .await
            .unwrap()
        }
    };
    let view = |server: &TestServer| {
        let state = server.state.clone();
        async move { rast::overload::service::view(&state).await }
    };
    view(&server).await;
    assert_eq!(titles(&server, &admin).await.len(), 1);

    // RAST restarts: the same limit is still there.
    let mut again = server.state.clone();
    again.overload = Default::default();
    again.overload.play(guard.dir.path());
    let shown = rast::overload::service::view(&again).await;
    assert_eq!(shown["holds"].as_array().unwrap().len(), 1);
    assert_eq!(shown["recent"], json!([]));
    assert_eq!(titles(&server, &admin).await.len(), 1, "told once");

    // The guard is gone with its limit, and starts counting again.
    guard.change(|state| {
        state.holds.clear();
        state.events.clear();
    });
    let shown = rast::overload::service::view(&again).await;
    assert_eq!(shown["recent"][0]["over"]["what"], "gone", "{shown}");
    guard.hold(1, "system.slice/game.service", Way::Ceiling);
    let shown = rast::overload::service::view(&again).await;
    assert_eq!(shown["holds"][0]["who"], "game");
    // The same program again within the hour is no news.
    guard.hold(5, "system.slice/game.service", Way::Ceiling);
    rast::overload::service::view(&again).await;
    let told = titles(&server, &admin).await;
    assert_eq!(told.len(), 2, "{told:?}");

    // A full memory that several programs share.
    guard.change(|state| {
        state.events.push(rast::overload::types::Event {
            seq: 6,
            at: db::now_ms(),
            biggest: vec![
                ("system.slice/mysql.service".into(), 8_000_000_000),
                ("system.slice/shop.service".into(), 6_000_000_000),
            ],
            total: 16_000_000_000,
            ..rast::overload::types::Event::new(rast::overload::types::What::Crowded)
        });
    });
    let shown = rast::overload::service::view(&again).await;
    assert_eq!(shown["recent"][0]["crowded"], true, "{shown}");
    assert_eq!(shown["recent"][0]["biggest"][0][0], "mysql");
    let told = titles(&server, &admin).await;
    let full = "The server's memory is full".to_string();
    assert!(told.contains(&full), "{told:?}");
}

/// The cookies an answer sets, by name; an emptied one is gone.
fn cookies_set(headers: &HeaderMap) -> std::collections::BTreeMap<String, String> {
    headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok()?.split(';').next()?.split_once('='))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn with_cookie(cookie: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(header::COOKIE, cookie.parse().expect("cookie"));
    headers
}

/// The list of installed apps is one for the whole program: tests that change
/// it take turns.
static APP_LIST: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// An app lets people in while no page of the account is open: with the
/// account's consent (its password), for as long as the app says so.
#[tokio::test]
async fn an_app_brings_visitors_in_with_the_accounts_consent() {
    let _list = APP_LIST.lock().await;
    let server = TestServer::start().await;
    server
        .create_user("faraway", USER_PASSWORD, Role::User)
        .await;
    let mut host = server.login("faraway", USER_PASSWORD).await;
    let app = |package: &str| {
        let window = json!({"id": "remote", "window": {"entry": "index.js", "sdk": 1},
            "guests": {"entry": "guest/page.js", "webSocket": "/api/remote/guest"}});
        let spec = serde_json::from_value(window).unwrap();
        let folder = server.state.config.data_dir.join("apps/remote");
        rast::apphost::App::for_tests_in_package("remote", package, spec, folder)
    };
    // (One list for all tests of this program.)
    rast::access::set_package_apps(vec![rast::access::PackageApp {
        id: "remote".into(),
        name: "RAST Remote".into(),
        description: "Somebody on your desktop".into(),
        window_only: false,
    }]);
    let remote = app("rast-remote");
    server.state.apps.insert_for_tests(remote.clone());
    let ask = |method: &'static str, path: String, body: Value, by: std::sync::Arc<_>| {
        let routes = rast::apphost::host_api::routes().with_state(server.state.clone());
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .extension::<std::sync::Arc<rast::apphost::App>>(by)
            .body(Body::from(body.to_string()))
            .expect("request");
        async move {
            let answer = routes.oneshot(request).await.expect("answer");
            let status = answer.status();
            let bytes = answer.into_body().collect().await.unwrap().to_bytes();
            let body = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
            (status, body)
        }
    };
    let visits = format!("/v1/users/{}/visits", host.user_id);
    let budi = json!({"name": "Budi", "device": "Infinix", "full": true});
    let make = |by: &std::sync::Arc<rast::apphost::App>| {
        ask("POST", visits.clone(), budi.clone(), by.clone())
    };

    // Another package's app never does; this one does once the account said so with its password.
    let (status, body) = make(&app("some-package")).await;
    assert_eq!(body["error"]["code"], "not_granted", "{status} {body}");
    let (status, body) = make(&remote).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"]["code"], "consent_required", "{body}");
    let allowed = || ask("GET", visits.clone(), Value::Null, remote.clone());
    assert_eq!(allowed().await.1["allowed"], false);
    let (status, _) = allow_window(
        &server,
        &host,
        "remote",
        "visits",
        "Not-the-password-1!",
        "",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, body) = allow_window(&server, &host, "remote", "visits", USER_PASSWORD, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(allowed().await.1["allowed"], true);
    let (_, _, list) = server
        .request("GET", "/api/visits", None, host.headers())
        .await;
    assert_eq!(list["apps"], json!(["remote"]), "{list}");

    // The account signs out everywhere: the visit goes on.
    let enter = |ticket: Value| {
        let body = Some(json!({ "ticket": ticket }));
        server.request("POST", "/api/visit/enter", body, HeaderMap::new())
    };
    let me = |cookie: String| {
        let server = &server;
        async move {
            let headers = with_cookie(&cookie);
            server.request("GET", "/api/auth/me", None, headers).await
        }
    };
    let (status, made) = make(&remote).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let (status, headers, body) = enter(made["ticket"].clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let visitor = format!("rast_session={}", cookies_set(&headers)["rast_session"]);
    let out = server
        .request("POST", "/api/auth/logout", None, host.headers_with_csrf())
        .await;
    assert!(out.0.is_success());
    let (status, _, seen) = me(visitor.clone()).await;
    assert_eq!(
        (status, &seen["visit"]["name"]),
        (StatusCode::OK, &json!("Budi"))
    );

    // It hears which of its visits there are, and ends one at once.
    let keep = |ids: Value| {
        let body = json!({ "ids": ids });
        ask("POST", "/v1/visits/keep".into(), body, remote.clone())
    };
    let (_, there) = keep(json!([made["id"], "another"])).await;
    let is = json!([{"id": made["id"], "userId": host.user_id, "entered": true}]);
    assert_eq!(there["visits"], is);
    let one = format!("/v1/visits/{}", made["id"].as_str().unwrap());
    let end = || ask("DELETE", one.clone(), Value::Null, remote.clone());
    assert_eq!(end().await.1["ended"], true);
    assert_eq!(end().await.1["ended"], false);
    assert_eq!(me(visitor).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(keep(json!([])).await.1["visits"], json!([]));

    // Somebody by a link: only while an administrator allows links, and out once they are off.
    let by_link = json!({"name": "Dewi", "guest": true});
    let guest = || ask("POST", visits.clone(), by_link.clone(), remote.clone());
    assert_eq!(guest().await.1["error"]["code"], "guests_off");
    server
        .create_user("chief", ADMIN_PASSWORD, Role::Admin)
        .await;
    let chief = server.login("chief", ADMIN_PASSWORD).await;
    let links = |on: bool| {
        let (body, headers) = (Some(json!({ "allowed": on })), chief.headers_with_csrf());
        server.request("PUT", "/api/appguests/remote", body, headers)
    };
    assert_eq!(links(true).await.0, StatusCode::OK);
    let (_, made) = guest().await;
    let (_, headers, _) = enter(made["ticket"].clone()).await;
    let visitor = format!("rast_session={}", cookies_set(&headers)["rast_session"]);
    assert_eq!(me(visitor.clone()).await.0, StatusCode::OK);
    assert_eq!(links(false).await.0, StatusCode::OK);
    assert_eq!(me(visitor).await.0, StatusCode::UNAUTHORIZED);

    // With all the account has, on an administrator's desktop: it says so by
    // itself, and that lets people in too.
    let desk = format!("/v1/users/{}/visits", chief.user_id);
    let eko = json!({"name": "Eko", "same": true});
    let same = || ask("POST", desk.clone(), eko.clone(), remote.clone());
    let says = || ask("GET", desk.clone(), Value::Null, remote.clone());
    let back = |what: &str| {
        let path = format!("/api/auth/window-consents/remote/{what}");
        let headers = chief.headers_with_csrf();
        let server = &server;
        async move { server.request("DELETE", &path, None, headers).await.0 }
    };
    for (consent, refused) in [
        ("visits-same", "consent_required"),
        ("visits", "consent_required"),
        ("visits-same", "same_consent_required"),
    ] {
        if refused == "consent_required" {
            assert_eq!(back("visits").await, StatusCode::OK);
            assert_eq!(says().await.1, json!({"allowed": false, "same": false}));
        }
        assert_eq!(same().await.1["error"]["code"], refused);
        let (status, body) =
            allow_window(&server, &chief, "remote", consent, ADMIN_PASSWORD, "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert_eq!(says().await.1, json!({"allowed": true, "same": true}));
    // (No page makes such a visit by itself.)
    let (status, _, _) = server
        .request(
            "POST",
            "/api/visits",
            Some(eko.clone()),
            chief.headers_with_csrf(),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (_, made) = same().await;
    let (_, headers, _) = enter(made["ticket"].clone()).await;
    let visitor = format!("rast_session={}", cookies_set(&headers)["rast_session"]);
    let (status, _, seen) = me(visitor.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(seen["user"]["role"], "admin");
    assert_eq!(seen["visit"], json!({"name": "Eko", "same": true}));
    let does = |method: &'static str, path: &'static str, body: Option<Value>| {
        let mut headers = with_cookie(&visitor);
        let token = seen["csrfToken"].as_str().expect("token");
        headers.insert("x-csrf-token", token.parse().expect("header"));
        let server = &server;
        async move {
            let (status, _, body) = server.request(method, path, body, headers).await;
            (status, body)
        }
    };
    assert_eq!(does("GET", "/api/users", None).await.0, StatusCode::OK);
    let (own, _, _) = server
        .request("GET", "/api/terminal", None, chief.headers())
        .await;
    let (theirs, _) = does("GET", "/api/terminal", None).await;
    assert_eq!((own, theirs), (StatusCode::OK, StatusCode::OK));
    let group = Some(json!({"name": "by-eko"}));
    assert!(does("POST", "/api/groups", group).await.0.is_success());
    // Its window stands on their desktop, and is the account's.
    let (_, windows) = does("GET", "/api/appfiles", None).await;
    assert_eq!(windows["apps"][0]["stays"], true, "{windows}");
    let word = Some(json!({"currentPassword": ADMIN_PASSWORD, "newPassword": USER_PASSWORD}));
    for (method, path, body) in [
        ("POST", "/api/auth/password", word),
        ("DELETE", "/api/auth/sessions", None),
        ("DELETE", "/api/auth/window-consents/remote/visits", None),
        ("POST", "/api/visits", Some(json!({"name": "Fani"}))),
        (
            "PUT",
            "/api/appguests/remote",
            Some(json!({"allowed": true})),
        ),
        ("GET", "/api/remote/live", None),
    ] {
        let (status, body) = does(method, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}: {body}");
    }
    let logs = does("GET", "/api/logs?limit=20", None).await.1.to_string();
    assert!(
        logs.contains("Eko, with the same access as the account")
            || logs.contains("Eko (), with the same access as the account"),
        "{logs}"
    );
    // The consent counts at every request, also when it went while they came in.
    let (_, made) = same().await;
    let (_, headers, _) = enter(made["ticket"].clone()).await;
    let late = format!("rast_session={}", cookies_set(&headers)["rast_session"]);
    assert_eq!(me(late.clone()).await.0, StatusCode::OK);
    let forget = "DELETE FROM window_consents WHERE app_id = 'visits-same'";
    sqlx::query(forget).execute(&server.state.db).await.unwrap();
    assert_eq!(me(late).await.0, StatusCode::UNAUTHORIZED);
    // Taken back, whoever has it is out; others may come in as before.
    allow_window(&server, &chief, "remote", "visits-same", ADMIN_PASSWORD, "").await;
    assert_eq!(back("visits-same").await, StatusCode::OK);
    assert_eq!(me(visitor.clone()).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(says().await.1, json!({"allowed": true, "same": false}));

    // Taking the consent back signs out whoever came by it, and so does a new password.
    host = server.login("faraway", USER_PASSWORD).await;
    for by_password in [false, true] {
        assert_eq!(allowed().await.1["allowed"], true);
        let (_, made) = make(&remote).await;
        let (_, headers, _) = enter(made["ticket"].clone()).await;
        let visitor = format!("rast_session={}", cookies_set(&headers)["rast_session"]);
        assert_eq!(me(visitor.clone()).await.0, StatusCode::OK);
        let (method, path, body) = if by_password {
            let body = json!({"currentPassword": USER_PASSWORD, "newPassword": ADMIN_PASSWORD});
            ("POST", "/api/auth/password", Some(body))
        } else {
            ("DELETE", "/api/auth/window-consents/remote/visits", None)
        };
        let headers = host.headers_with_csrf();
        let (status, _, body) = server.request(method, path, body, headers).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(me(visitor).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(make(&remote).await.0, StatusCode::FORBIDDEN);
        if !by_password {
            let again = allow_window(&server, &host, "remote", "visits", USER_PASSWORD, "").await;
            assert_eq!(again.0, StatusCode::OK);
        }
    }
}

/// A visit: a ticket of the account signs another browser in to its desktop,
/// to what is open to visitors, until the account ends it; then the visitor's
/// own sign-in is back.
#[tokio::test]
async fn a_visitor_works_on_the_desktop_until_the_account_ends_it() {
    let server = TestServer::start().await;
    server
        .create_user("visited", ADMIN_PASSWORD, Role::Admin)
        .await;
    server
        .create_user("visiting", USER_PASSWORD, Role::User)
        .await;
    let host = server.login("visited", ADMIN_PASSWORD).await;
    let guest = server.login("visiting", USER_PASSWORD).await;

    let asked = json!({"name": "Budi\u{202e}", "device": "Mac (M2)"});
    let open = |headers| server.request("POST", "/api/visits", Some(asked.clone()), headers);
    let (status, _, _) = open(host.headers()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "needs the page's CSRF token");
    let (status, _, made) = open(host.headers_with_csrf()).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let enter = |ticket: Value, headers| {
        server.request(
            "POST",
            "/api/visit/enter",
            Some(json!({"ticket": ticket})),
            headers,
        )
    };

    // Another site's page gets nowhere, and does not use the ticket up.
    let mut elsewhere = guest.headers();
    elsewhere.insert("sec-fetch-site", "cross-site".parse().unwrap());
    let (status, _, _) = enter(made["ticket"].clone(), elsewhere).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, headers, body) = enter(made["ticket"].clone(), guest.headers()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["host"], "visited");
    let set = cookies_set(&headers);
    let own = guest.cookie.split_once('=').unwrap().1;
    assert_eq!(set["rast_session_home"], own, "the own sign-in is put away");
    assert_ne!(set["rast_session"], own);
    let (status, _, _) = enter(made["ticket"].clone(), guest.headers()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a ticket works once");

    // Signed in as the account, by the visitor's name.
    let visitor = format!("rast_session={}", set["rast_session"]);
    let at = &server;
    let get = |path: &'static str, cookie: String| async move {
        at.request("GET", path, None, with_cookie(&cookie)).await
    };
    let (status, _, me) = get("/api/auth/me", visitor.clone()).await;
    assert_eq!(status, StatusCode::OK, "{me}");
    assert_eq!(me["user"]["username"], "visited");
    assert_eq!(me["visit"]["name"], "Budi");
    let apps = &me["permissions"]["apps"];
    assert_eq!(apps["files"]["allowed"], true);
    assert_eq!(apps["controlpanel"]["allowed"], false);
    assert_eq!(apps["terminal"]["allowed"], false);
    assert_eq!(apps["terminal"]["closed"], true);
    assert_eq!(me["user"]["role"], "user", "nobody visits as administrator");
    let (status, _, you) = get("/api/visits", visitor.clone()).await;
    assert_eq!(
        (status, &you["you"]["host"]),
        (StatusCode::OK, &json!("visited"))
    );

    // It is the same desktop, and the account's settings stay closed.
    let mut writes = with_cookie(&visitor);
    writes.insert(
        "x-csrf-token",
        me["csrfToken"].as_str().unwrap().parse().unwrap(),
    );
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/mkdir",
            Some(json!({"path": "/from-a-visitor"})),
            writes.clone(),
        )
        .await;
    assert!(status.is_success(), "{status} {body}");
    for path in [
        "/api/users",
        "/api/auth/sessions",
        "/api/auth/2fa",
        "/api/settings",
        "/api/security/policy",
        "/api/terminal/sessions",
        "/api/links?all=true",
        "/api/logs/export",
        "/api/docker/containers",
        "/api/code/status",
        "/api/db/servers",
        "/api/some-package/x",
    ] {
        let (status, _, body) = get(path, visitor.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
    }
    let (status, _, body) = get("/api/files?path=/server/etc", visitor.clone()).await;
    assert!(
        matches!(status, StatusCode::FORBIDDEN | StatusCode::NOT_FOUND),
        "{status} {body}"
    );
    // Jobs of other accounts stay with those, and with administrators.
    sqlx::query(
        "INSERT INTO jobs (id, kind, status, created_at) VALUES ('others', 'backup', 'running', 1)",
    )
    .execute(&server.state.db)
    .await
    .expect("job");
    let (_, _, jobs) = get("/api/jobs", host.cookie.clone()).await;
    assert!(jobs.to_string().contains("others"), "{jobs}");
    let (_, _, jobs) = get("/api/jobs", visitor.clone()).await;
    assert!(!jobs.to_string().contains("others"), "{jobs}");
    let (status, _, _) = server
        .request("POST", "/api/jobs/others/cancel", None, writes.clone())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // Their own go by both names, and the account sees them too.
    let (status, _, body) = server
        .request(
            "POST",
            "/api/files/compress",
            Some(json!({"paths": ["/from-a-visitor"]})),
            writes.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for cookie in [&host.cookie, &visitor] {
        let (_, _, jobs) = get("/api/jobs", cookie.clone()).await;
        assert!(jobs.to_string().contains("(Budi visiting)"), "{jobs}");
    }
    let (status, _, _) = open(writes.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "a visitor lets nobody in");

    // Windows of closed apps are out of reach: the account's own page would
    // open and use them with its rights.
    let window = |key: &str, app: &str| json!({"key": key, "appId": app, "place": {"rect": null, "state": "normal", "minimized": false}});
    let change = |changes: Value, headers| {
        server.request(
            "POST",
            "/api/desktop/session/changes",
            Some(json!({"changes": changes})),
            headers,
        )
    };
    let (status, _, body) = change(
        json!({"windows": [window("w-cp", "controlpanel")]}),
        host.headers_with_csrf(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = change(
        json!({"windows": [window("w-fs", "files"), window("w-x", "terminal"), {"key": "w-cp", "params": {"tab": "users"}}],
               "closed": ["w-cp"], "order": ["w-fs"]}),
        writes.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let keys = |session: &Value| -> Vec<String> {
        let windows = session["session"]["windows"].as_array().unwrap().iter();
        windows
            .map(|window| window["key"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(keys(&body), ["w-fs"], "what a visitor sees");
    let (_, _, all) = get("/api/desktop/session", host.cookie.clone()).await;
    assert_eq!(keys(&all), ["w-cp", "w-fs"]);
    assert!(all["session"]["windows"][0]["params"].is_null());
    // Nor does the account's page open the server's own files for them.
    let mut shadow = window("w-no", "notepad");
    shadow["params"] = json!({"tabs": [{"path": "/server/etc/shadow"}]});
    let (status, _, body) = change(json!({"windows": [shadow]}), writes.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, _, all) = get("/api/desktop/session", host.cookie.clone()).await;
    assert_eq!(keys(&all), ["w-cp", "w-fs"]);
    let (_, _, seen) = get("/api/desktop/session", visitor.clone()).await;
    assert_eq!(keys(&seen), ["w-fs"]);
    let (status, _, _) = server
        .request(
            "PUT",
            "/api/desktop/session",
            Some(json!({"version": 1, "windows": []})),
            writes.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // The account sees who is there; a neighbour can neither keep nor end it.
    let (_, _, list) = get("/api/visits", host.cookie.clone()).await;
    assert_eq!(list["visits"][0]["name"], "Budi");
    assert_eq!(list["visits"][0]["entered"], true);
    let visit = format!("/api/visits/{}", made["id"].as_str().unwrap());
    let (status, _, _) = server
        .request("DELETE", &visit, None, guest.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let keep = format!("{visit}/keep");
    let (status, _, _) = server
        .request("POST", &keep, None, host.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Ended: at once, and the visitor's browser goes back to its own account.
    let (status, _, _) = server
        .request("DELETE", &visit, None, host.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _, _) = get("/api/auth/me", visitor.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let both = format!("{visitor}; rast_session_home={own}");
    // Let in again before going back: their own sign-in still waits.
    let (_, _, again) = open(host.headers_with_csrf()).await;
    let (status, headers, body) = enter(again["ticket"].clone(), with_cookie(&both)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        !cookies_set(&headers).contains_key("rast_session_home"),
        "{headers:?}"
    );
    let visitor = format!("rast_session={}", cookies_set(&headers)["rast_session"]);
    // It lasts longer than the longest visit.
    let left: i64 = sqlx::query_scalar(
        "SELECT MIN(s.expires_at) FROM sessions s JOIN users u ON u.id = s.user_id WHERE u.username = 'visiting'",
    )
    .fetch_one(&server.state.db)
    .await
    .expect("session");
    assert!(left - rast::db::now_ms() > 12 * 3_600_000, "{left}");
    let both = format!("{visitor}; rast_session_home={own}");
    let (status, headers, body) = server
        .request("POST", "/api/visit/leave", None, with_cookie(&both))
        .await;
    assert_eq!((status, &body["home"]), (StatusCode::OK, &json!(true)));
    let set = cookies_set(&headers);
    assert_eq!(
        (
            set["rast_session"].as_str(),
            set["rast_session_home"].as_str()
        ),
        (own, "")
    );

    // Activity Logs name both.
    let lines: Vec<(String, String)> = sqlx::query_as(
        "SELECT action, username || ' ' || detail FROM audit_logs WHERE action LIKE 'visit.%' OR username LIKE '%visiting)' ORDER BY id",
    )
    .fetch_all(&server.state.db)
    .await
    .expect("logs");
    assert!(
        lines
            .iter()
            .any(|(action, who)| action == "visit.enter" && who.contains("Budi (Mac (M2))")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|(_, who)| who.starts_with("visited (Budi visiting)")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|(action, _)| action == "visit.end"),
        "{lines:?}"
    );
}

/// A visit ends with the sign-in that made it, and somebody without an
/// account goes back to nothing.
#[tokio::test]
async fn a_visit_ends_with_the_sign_in_that_made_it() {
    let server = TestServer::start().await;
    server
        .create_user("leaving", USER_PASSWORD, Role::User)
        .await;
    let host = server.login("leaving", USER_PASSWORD).await;
    let (at, own) = (&server, &host);
    let enter = |full: bool| async move {
        let (server, host) = (at, own);
        let (_, _, made) = server
            .request(
                "POST",
                "/api/visits",
                Some(json!({"name": "Citra", "full": full})),
                host.headers_with_csrf(),
            )
            .await;
        let (status, headers, body) = server
            .request(
                "POST",
                "/api/visit/enter",
                Some(json!({"ticket": made["ticket"]})),
                HeaderMap::new(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        format!("rast_session={}", cookies_set(&headers)["rast_session"])
    };
    let visitor = enter(true).await;
    let (status, _, me) = server
        .request("GET", "/api/auth/me", None, with_cookie(&visitor))
        .await;
    assert_eq!(status, StatusCode::OK, "{me}");
    let (status, _, _) = server
        .request("GET", "/api/users", None, with_cookie(&visitor))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // RAST stops: visits end in its database too, and nobody else's sign-in.
    let ended = rast::auth::session::end_visits(&server.state.db).await;
    assert_eq!(ended.expect("visits"), 1);
    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, with_cookie(&visitor))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, host.headers())
        .await;
    assert_eq!(status, StatusCode::OK);
    let visitor = enter(true).await;

    // The host's own browser cannot visit itself.
    let (_, _, made) = server
        .request(
            "POST",
            "/api/visits",
            Some(json!({"name": "Me"})),
            host.headers_with_csrf(),
        )
        .await;
    let (status, _, _) = server
        .request(
            "POST",
            "/api/visit/enter",
            Some(json!({"ticket": made["ticket"]})),
            host.headers(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, _, _) = server
        .request("POST", "/api/auth/logout", None, host.headers_with_csrf())
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _, _) = server
        .request("GET", "/api/auth/me", None, with_cookie(&visitor))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, headers, body) = server
        .request("POST", "/api/visit/leave", None, with_cookie(&visitor))
        .await;
    assert_eq!(body["home"], false);
    assert_eq!(cookies_set(&headers)["rast_session"], "");
}

#[tokio::test]
async fn host_api_26_runs_a_database_beside_an_app() {
    use std::os::unix::fs::MetadataExt;
    let server = TestServer::start().await;
    let asked = fake_worker(&server);
    server
        .create_user("admin", ADMIN_PASSWORD, Role::Admin)
        .await;
    let admin = server.login("admin", ADMIN_PASSWORD).await;
    let pro = engine_provider(&server, &admin).await;
    let (id, _) = planned_app(&server, &pro, &[("server.js", "1")]).await;
    let app = format!("/v1/engine/apps/{id}");
    let ask = async |method: &str, path: &str, input: Option<Value>| -> (StatusCode, Value) {
        host_call(&server, &pro, method, &format!("{app}{path}"), input).await
    };
    let service = |image: &str| {
        json!({
            "image": image,
            "env": {"POSTGRES_PASSWORD": "hunter2"},
            "data": "/var/lib/postgresql",
            "ready": "pg_isready",
        })
    };

    for (name, input, code) in [
        ("Postgres", service("postgres:18"), "bad_service"),
        ("postgres", service("--privileged"), "bad_service"),
        (
            "postgres",
            json!({"image": "a", "data": "/a/../b"}),
            "bad_service",
        ),
        (
            "postgres",
            json!({"image": "a", "env": {"PATH": "/x"}}),
            "bad_env",
        ),
    ] {
        let (status, body) = ask("PUT", &format!("/services/{name}"), Some(input)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert_eq!(body["error"]["code"], code, "{body}");
    }

    let postgres = Some(service("postgres:18"));
    let (status, body) = ask("PUT", "/services/postgres", postgres.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body, json!({"ok": true, "made": true}));
    let told = asked.lock().unwrap().clone();
    let told = told.iter().rfind(|one| one["do"] == "service").unwrap();
    assert_eq!(told["service"]["env"]["POSTGRES_PASSWORD"], "hunter2");
    // Its folders are ready before its container is: nobody else reads them.
    let folder = server
        .state
        .config
        .data_dir
        .join(format!("webapps/{id}/services/postgres"));
    let mode = |path: &std::path::Path| std::fs::metadata(path).unwrap().mode() & 0o777;
    assert_eq!(mode(&folder.join("data")), 0o700);
    assert_eq!(mode(&folder.join("share")), 0o700);
    assert_eq!(mode(&folder), 0o750);
    std::fs::write(folder.join("data/base"), "1234").unwrap();
    let (_, body) = ask("PUT", "/services/postgres", postgres.clone()).await;
    assert_eq!(body, json!({"ok": true, "made": false}));

    // One that does not come up says why.
    let broken = Some(json!({"image": "broken:1"}));
    let (status, body) = ask("PUT", "/services/cache", broken).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], false);
    let error = body["error"].as_str().unwrap();
    assert!(error.contains("stopped right after"), "{error}");
    assert!(error.contains("FATAL:  no space"), "{error}");

    let (_, body) = ask("GET", "/services", None).await;
    assert_eq!(
        body["items"],
        json!([{"name": "postgres", "image": "postgres:18", "running": true, "restarts": 0, "code": 0, "bytes": 4}])
    );
    let (_, body) = ask("GET", "/services/postgres/output", None).await;
    assert_eq!(body["lines"], json!(["the last line of postgres"]));
    let run = Some(json!({"command": "psql -c 'select 1'"}));
    let (_, body) = ask("POST", "/services/postgres/exec", run).await;
    assert_eq!(
        (&body["ok"], &body["output"]),
        (&json!(true), &json!("ran psql -c 'select 1'"))
    );
    let told = asked.lock().unwrap().clone();
    let told = told.iter().rfind(|one| one["do"] == "exec").unwrap();
    assert_eq!(told["service"], "postgres", "{told}");

    // The deployment that waits for it says so.
    let number = engine_release(&server, &pro, &id, &[("server.js", "1")]).await;
    let mut waits = service("postgres:18");
    waits["release"] = json!(number);
    ask("PUT", "/services/postgres", Some(waits)).await;
    let (_, body) = ask("GET", &format!("/releases/{number}"), None).await;
    assert_eq!(body["release"]["stage"], "database", "{body}");

    // A copy of it goes into the account's files, and one comes from there.
    let admin_id = server.user_id("admin").await;
    let home = server.state.storage.homes_root.join("admin");
    std::fs::create_dir_all(home.join("Backups")).unwrap();
    let save = async |command: &str, dir: &str| -> (StatusCode, Value) {
        let input =
            json!({"userId": admin_id, "dir": dir, "name": "shop.dump", "command": command});
        ask("POST", "/services/postgres/save", Some(input)).await
    };
    let (status, body) = save("dump", "/Backups").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["entry"]["path"], "/Backups/shop.dump", "{body}");
    let text = std::fs::read_to_string(home.join("Backups/shop.dump")).unwrap();
    assert_eq!(text, "a whole database");
    // A second one leaves the first as it is.
    let (_, body) = save("dump", "/Backups").await;
    assert_eq!(body["entry"]["name"], "shop (1).dump", "{body}");
    for command in ["false", "nothing", "link"] {
        let (status, body) = save(command, "/Backups").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["ok"], false, "{command}: {body}");
    }
    assert!(!save("dump", "/Nowhere").await.0.is_success());
    let load = async |path: &str| -> (StatusCode, Value) {
        let input = json!({"userId": admin_id, "path": path, "command": "restore"});
        ask("POST", "/services/postgres/load", Some(input)).await
    };
    let (_, body) = load("/Backups/shop.dump").await;
    assert_eq!(
        (&body["ok"], &body["output"]),
        (&json!(true), &json!("a whole database"))
    );
    assert!(!load("/Backups/other.dump").await.0.is_success());
    // What both saw is gone from where they did.
    let share = std::fs::read_dir(folder.join("share")).unwrap();
    assert_eq!(share.count(), 0);

    // Save and load refuse when the app's owner is deactivated, even for another active admin.
    server
        .create_user("boss2", ADMIN_PASSWORD, Role::Admin)
        .await;
    let boss2_id = server.user_id("boss2").await;
    sqlx::query("UPDATE users SET active = 0 WHERE id = ?")
        .bind(admin_id)
        .execute(&server.state.db)
        .await
        .unwrap();
    let (status, body) = ask(
        "POST",
        "/services/postgres/save",
        Some(json!({"userId": boss2_id, "dir": "/", "name": "x.dump", "command": "dump"})),
    )
    .await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::CONFLICT, &json!("owner_inactive"))
    );
    let (status, body) = ask(
        "POST",
        "/services/postgres/load",
        Some(json!({"userId": boss2_id, "path": "/Backups/shop.dump", "command": "restore"})),
    )
    .await;
    assert_eq!(
        (status, &body["error"]["code"]),
        (StatusCode::CONFLICT, &json!("owner_inactive"))
    );
    sqlx::query("UPDATE users SET active = 1 WHERE id = ?")
        .bind(admin_id)
        .execute(&server.state.db)
        .await
        .unwrap();

    // When RAST starts again it goes on for an app that runs, and ends for
    // one that does not.
    let left = async || ask("GET", "/services", None).await.1["items"].clone();
    rast::studio::deploy::recover(&server.state).await;
    assert_eq!(left().await, json!([]));
    let number = engine_release(&server, &pro, &id, &[("server.js", "2")]).await;
    ask("PUT", "/services/postgres", postgres.clone()).await;
    let run = Some(json!({"command": "serve one", "image": "dockerfile"}));
    ask("POST", &format!("/releases/{number}/run"), run).await;
    ask("POST", "/live", Some(json!({"release": number}))).await;
    rast::studio::deploy::recover(&server.state).await;
    assert_eq!(left().await.as_array().unwrap().len(), 1);

    // A stop ends it with the app; what it kept stays.
    ask("POST", "/stop", None).await;
    assert_eq!(left().await, json!([]));
    assert!(folder.join("data/base").exists());

    // Ended, and its data only when that is said.
    ask("PUT", "/services/postgres", postgres.clone()).await;
    let (status, body) = ask("DELETE", "/services/postgres", None).await;
    assert_eq!((status, &body), (StatusCode::OK, &json!({"ok": true})));
    assert_eq!(left().await, json!([]));
    assert!(folder.join("data/base").exists());
    ask("DELETE", "/services/postgres?data=true", None).await;
    assert!(!folder.exists());

    // A stop ends a running service even when no release container runs.
    ask("PUT", "/services/postgres", postgres.clone()).await;
    let before_stop = asked.lock().unwrap().len();
    ask("POST", "/stop", None).await;
    assert!(
        asked.lock().unwrap()[before_stop..]
            .iter()
            .any(|one| one["do"] == "stop" && one["release"].is_null()),
        "stop must end services even with no release container running"
    );
    assert_eq!(left().await, json!([]));

    // It goes with its app, even when no release container runs.
    ask("PUT", "/services/postgres", postgres).await;
    let before_delete = asked.lock().unwrap().len();
    let (status, body) = ask("DELETE", "", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!folder.exists());
    let told = asked.lock().unwrap()[before_delete..].to_vec();
    let stop = told
        .iter()
        .rfind(|one| one["do"] == "stop")
        .expect("delete must stop running services even when no release container runs");
    assert!(stop["release"].is_null(), "{stop}");
}
