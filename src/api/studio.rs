//! What RAST keeps of its former Web Apps for the apps that app packages run
//! through the app engine (host API 16, [`crate::apphost::host_engine`]):
//! how domains reach this server (`/api/studio/domains`, the Cloudflare
//! token, the base domain), what a folder holds, the staging and preview
//! addresses of an app for administrators, and the deployed apps themselves
//! (`/app/{slug}`). Making, deploying and changing web apps is RAST Pro's
//! RAST Deploy. Every `/api/studio` route is for administrators.

use axum::{
    extract::{Path, Query, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{any, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::{self, session, AdminUser, AuthUser},
    codeserver::{workspaces::installed_version, MYSQL},
    error::{AppError, AppResult},
    server_mysql,
    state::AppState,
    studio::{self, domains, get_project_by_slug, mysql, owned_project, serve},
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/studio/folder", get(folder))
        .route(
            "/api/studio/domains",
            get(domain_setup).put(set_domain_setup),
        )
        .route("/api/studio/domains/names", get(domain_names))
        .route("/api/studio/cloudflare", axum::routing::put(set_cloudflare))
        .route("/api/studio/base-domain/check", post(check_base_domain))
        .route(
            "/api/studio/base-domain/cloudflare",
            post(base_domain_at_cloudflare),
        )
        .route(
            "/api/studio/base-domain",
            axum::routing::put(set_base_domain),
        )
        .route("/api/studio/projects/{id}/staging", any(staging_root))
        .route(
            "/api/studio/projects/{id}/staging/",
            any(staging_root_slash),
        )
        .route(
            "/api/studio/projects/{id}/staging/{*path}",
            any(staging_sub),
        )
        .route("/api/studio/projects/{id}/preview", any(preview_root))
        .route(
            "/api/studio/projects/{id}/preview/",
            any(preview_root_slash),
        )
        .route(
            "/api/studio/projects/{id}/preview/{*path}",
            any(preview_sub),
        )
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        // A repository's webhook: signed with the app's secret, no session.
        .route("/app/{slug}", any(deployed_redirect))
        .route("/app/{slug}/", any(deployed_root))
        .route("/app/{slug}/{*path}", any(deployed_sub))
}

#[derive(Debug, Deserialize)]
struct FolderQuery {
    folder: String,
}

/// What RAST finds in a folder that may become an app; nothing is made.
async fn folder(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Query(query): Query<FolderQuery>,
) -> AppResult<Json<studio::found::Found>> {
    Ok(Json(studio::look_at(&state, &user, &query.folder).await?))
}

fn listed(databases: Result<Vec<String>, String>) -> (Vec<String>, Option<String>) {
    match databases {
        Ok(names) => (names, None),
        Err(error) => (Vec::new(), Some(error)),
    }
}

/// The MySQL servers an app of `owner` may use, with the databases there:
/// the owner's own server, and the server's, as `asker` may see it.
pub(crate) async fn mysql_choices(state: &AppState, owner: &str, asker: &AuthUser) -> Value {
    let installed = installed_version(state, &MYSQL);
    let (own, own_error) = match &installed {
        Some(_) => listed(mysql::owners_databases(state, owner).await),
        None => (Vec::new(), None),
    };
    let service = state.packages.host_copy(MYSQL.package_id).0;
    let running = server_mysql::socket().is_some();
    let (shared, shared_error) = match running {
        true => listed(server_mysql::databases(&server_mysql::Who::from(asker)).await),
        false => (Vec::new(), None),
    };
    json!({
        "account": {
            "installed": installed.is_some(),
            "version": installed,
            "databases": own,
            "error": own_error,
        },
        "server": {
            "installed": service.is_some() || running,
            "name": service.as_ref().map(|one| one.name.clone()),
            "version": service.as_ref().and_then(|one| one.version.clone()),
            "running": running,
            "databases": shared,
            "error": shared_error,
        },
    })
}

/// How domains reach this server: where they have to lead, the tunnel RAST
/// finds here, the listener it hands them to, and the base domain.
async fn domain_setup(State(state): State<AppState>, _admin: AdminUser) -> Json<Value> {
    Json(domain_setup_json(&state).await)
}

async fn domain_setup_json(state: &AppState) -> Value {
    let listening = state
        .studio
        .domains_listen
        .load(std::sync::atomic::Ordering::Relaxed);
    // Looked for first: the way in follows from it.
    let tunnel = domains::tunnel(state).await;
    let base = domains::base_view(&state.db).await;
    json!({
        "target": domains::target(&state.db).await,
        "ways": domains::ways(&state.db).await,
        "chosen": domains::chosen(&state.db).await.is_some(),
        "tunnel": tunnel,
        "listen": state.config.apps_bind.map(|bind| bind.to_string()),
        "listening": listening,
        "baseDomain": base.as_ref().map(|base| &base.domain),
        "base": base,
        "cloudflare": studio::cloudflare::has_token(state).await,
    })
}

#[derive(Debug, Deserialize)]
struct NamesQuery {
    /// With names for this app.
    project: Option<String>,
}

/// The domains that can lead to this server with a record alone, and names
/// under them that are free for an app.
async fn domain_names(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Query(query): Query<NamesQuery>,
) -> AppResult<Json<Value>> {
    let project = match &query.project {
        Some(id) => Some(owned_project(&state.db, &user, id).await?),
        None => None,
    };
    let zones = domains::zones(&state).await;
    let names = match &project {
        Some(project) => domains::free_names(&state, project, &zones).await?,
        None => Vec::new(),
    };
    Ok(Json(json!({ "zones": zones, "names": names })))
}

#[derive(Debug, Deserialize)]
struct CloudflareInput {
    /// Empty: forget it.
    token: String,
}

/// The Cloudflare API token RAST makes DNS records with.
async fn set_cloudflare(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Json(input): Json<CloudflareInput>,
) -> AppResult<Json<Value>> {
    studio::cloudflare::set_token(&state, &input.token).await?;
    let detail = if input.token.trim().is_empty() {
        "forgotten"
    } else {
        "given"
    };
    record(&state, &user, "webapp.domain.cloudflare_token", "", detail);
    Ok(Json(domain_setup_json(&state).await))
}

/// Make `*.<base>` at Cloudflare.
async fn base_domain_at_cloudflare(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
) -> AppResult<Json<Value>> {
    let base = domains::base_domain(&state.db)
        .await
        .ok_or_else(|| AppError::bad_request("choose a base domain first"))?;
    let name = format!("*.{base}");
    let made = studio::cloudflare::make_record(&state, &name).await?;
    record(&state, &user, "webapp.domain.cloudflare", "", &name);
    domains::check_base_soon(&state);
    let mut setup = domain_setup_json(&state).await;
    setup["made"] = json!(made == studio::cloudflare::Made::Added);
    Ok(Json(setup))
}

/// Look where the names under the base domain lead now.
async fn check_base_domain(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<Value>> {
    domains::check_base(&state).await?;
    Ok(Json(domain_setup_json(&state).await))
}

#[derive(Debug, Deserialize)]
struct BaseDomainInput {
    /// Empty: none.
    domain: String,
}

async fn set_base_domain(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Json(input): Json<BaseDomainInput>,
) -> AppResult<Json<Value>> {
    let base = domains::set_base_domain(&state, &input.domain).await?;
    record(
        &state,
        &user,
        "webapp.domain.base",
        "",
        base.as_deref().unwrap_or("none"),
    );
    domains::setup_changed(&state);
    domains::check_base_soon(&state);
    Ok(Json(domain_setup_json(&state).await))
}

/// Configure how visitors reach this server: either a single legacy target
/// (`{"kind": "found" | "tunnel" | "address" | "hostname", "value": ...}`) or
/// multiple simultaneous ways (`{"ways": {"address": "203.0.113.9", "hostname": "", "tunnel": "..."}}`).
async fn set_domain_setup(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Json(input): Json<Value>,
) -> AppResult<Json<Value>> {
    if let Some(ways_obj) = input.get("ways").and_then(|v| v.as_object()) {
        let mut patch = domains::WaysPatch::default();
        if let Some(addr_val) = ways_obj.get("address") {
            let parsed = match addr_val.as_str().map(str::trim) {
                None | Some("") => None,
                Some(raw) => Some(raw.parse::<std::net::IpAddr>().map_err(|_| {
                    AppError::bad_request("write a valid IPv4 or IPv6 public address")
                })?),
            };
            patch.address = Some(parsed);
        }
        if let Some(host_val) = ways_obj.get("hostname") {
            let parsed = host_val
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            patch.hostname = Some(parsed);
        }
        if let Some(tunnel_val) = ways_obj.get("tunnel") {
            let parsed = tunnel_val
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "found")
                .map(str::to_string);
            patch.tunnel = Some(parsed);
        }
        let saved = domains::set_ways(&state.db, patch).await?;
        let text = serde_json::to_string(&saved).unwrap_or_default();
        record(&state, &user, "webapp.domain.target", "", &text);
        domains::setup_changed(&state);
        domains::check_base_soon(&state);
        return Ok(Json(domain_setup_json(&state).await));
    }
    let wanted = match input["kind"].as_str() {
        Some("found") => None,
        _ => Some(
            serde_json::from_value::<domains::Target>(input).map_err(|_| {
                AppError::bad_request(
                    "say how people reach this server: a tunnel's ID, an IP address or a host name",
                )
            })?,
        ),
    };
    let target = domains::set_target(&state.db, wanted).await?;
    let text = match &target {
        Some(target) => serde_json::to_string(target).unwrap_or_default(),
        None => "found".into(),
    };
    record(&state, &user, "webapp.domain.target", "", &text);
    domains::setup_changed(&state);
    domains::check_base_soon(&state);
    Ok(Json(domain_setup_json(&state).await))
}

// ---------------------------------------------------------------- Preview routes (auth)

async fn preview_root(Path(id): Path<String>) -> Redirect {
    Redirect::temporary(&format!("/api/studio/projects/{id}/preview/"))
}

async fn preview_root_slash(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let project = match owned_project(&state.db, &user, &id).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let base = format!("/api/studio/projects/{id}/preview/");
    let front = serve::Front::from(&state);
    serve::serve_project_request(&front, &project, "", request, &serve::Site::Path(base)).await
}

async fn preview_sub(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Path((id, path)): Path<(String, String)>,
    request: Request,
) -> Response {
    let project = match owned_project(&state.db, &user, &id).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let base = format!("/api/studio/projects/{id}/preview/");
    let front = serve::Front::from(&state);
    serve::serve_project_request(&front, &project, &path, request, &serve::Site::Path(base)).await
}

async fn staging_root(Path(id): Path<String>) -> Redirect {
    Redirect::temporary(&format!("/api/studio/projects/{id}/staging/"))
}

async fn staging_root_slash(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    staging(&state, &user, &id, "", request).await
}

async fn staging_sub(
    State(state): State<AppState>,
    AdminUser(user): AdminUser,
    Path((id, path)): Path<(String, String)>,
    request: Request,
) -> Response {
    staging(&state, &user, &id, &path, request).await
}

/// The staged deployment, for its owner at RAST's own address.
async fn staging(
    state: &AppState,
    user: &AuthUser,
    id: &str,
    path: &str,
    request: Request,
) -> Response {
    let project = match owned_project(&state.db, user, id).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let base = format!("/api/studio/projects/{id}/staging/");
    let front = serve::Front::from(state);
    serve::serve_staged_request(&front, &project, path, request, &serve::Site::Path(base)).await
}

// ---------------------------------------------------------------- Public /app/<slug> routes

async fn deployed_redirect(Path(slug): Path<String>) -> Redirect {
    Redirect::temporary(&format!("/app/{slug}/"))
}

async fn deployed_root(
    State(state): State<AppState>,
    Path(slug): Path<String>,
    request: Request,
) -> Response {
    handle_deployed(&state, &slug, "", request).await
}

async fn deployed_sub(
    State(state): State<AppState>,
    Path((slug, path)): Path<(String, String)>,
    request: Request,
) -> Response {
    handle_deployed(&state, &slug, &path, request).await
}

fn not_deployed() -> Response {
    serve::notice(
        StatusCode::NOT_FOUND,
        "404 — App not found",
        "No deployed app is published at this address.",
    )
}

async fn handle_deployed(
    state: &AppState,
    slug: &str,
    subpath: &str,
    request: Request,
) -> Response {
    let project = match get_project_by_slug(&state.db, slug).await {
        Ok(Some(p)) if p.deployed => p,
        Ok(_) => return not_deployed(),
        Err(e) => return e.into_response(),
    };
    // Served only while its owner is an active administrator (a demoted or
    // deactivated owner's projects are stopped and undeployed; this covers
    // rights lost any other way too).
    match studio::owner_may_run(&state.db, project.owner_id).await {
        Ok(true) => {}
        Ok(false) => return not_deployed(),
        Err(e) => return e.into_response(),
    }

    if !domains::address_access(&state.db, &project.id).await.path {
        return serve::notice(
            StatusCode::NOT_FOUND,
            "Nothing here yet",
            "This address is closed for this app.",
        );
    }

    if project.visibility != "public" {
        let session_user = current_session_user(state, request.headers()).await;
        match (project.visibility.as_str(), session_user) {
            ("auth", Some(_)) => {}
            ("private", Some((uid, is_admin))) if uid == project.owner_id || is_admin => {}
            (_, None) => {
                return (
                    StatusCode::UNAUTHORIZED,
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<!doctype html><meta charset=utf-8><title>Sign in required</title>\
                     <style>body{font:15px/1.6 system-ui;background:#0e1217;color:#e5ebf3;display:grid;place-items:center;min-height:100vh;margin:0}a{color:#58a6ff}</style>\
                     <div><h2>Sign in required</h2><p>This RAST app requires an authenticated account. <a href=\"/\">Sign in to RAST</a>.</p></div>",
                )
                    .into_response();
            }
            _ => {
                return (
                    StatusCode::FORBIDDEN,
                    "access restricted to the project owner",
                )
                    .into_response();
            }
        }
    }

    let base = format!("/app/{slug}/");
    let front = serve::Front::from(state);
    serve::serve_project_request(&front, &project, subpath, request, &serve::Site::Path(base)).await
}

async fn current_session_user(
    state: &AppState,
    headers: &axum::http::HeaderMap,
) -> Option<(i64, bool)> {
    let token = auth::cookie_value(headers, session::SESSION_COOKIE)?;
    let record = session::validate(&state.db, &token, state.config.session_ttl_hours)
        .await
        .ok()??;
    // An app window's session reaches its own app's routes only.
    if record.window.is_some() || record.visit.as_ref().is_some_and(|visit| !visit.same) {
        return None;
    }
    let row = sqlx::query("SELECT id, role, active FROM users WHERE id = ?")
        .bind(record.user_id)
        .fetch_optional(&state.db)
        .await
        .ok()??;
    use sqlx::Row;
    let active: i64 = row.get("active");
    if active == 0 {
        return None;
    }
    let id: i64 = row.get("id");
    let role: String = row.get("role");
    Some((id, role == "admin"))
}

/// Put a change to an app in Activity Logs.
fn record(state: &AppState, user: &AuthUser, action: &'static str, app: &str, detail: &str) {
    let entry = AuditLog::new(action)
        .actor(user)
        .object("webapp", app)
        .detail(detail)
        .success();
    let state = state.clone();
    tokio::spawn(async move {
        audit::record_with_events(&state.db, &state.events, entry).await;
    });
}
