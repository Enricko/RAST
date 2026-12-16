//! HTTP API for Web Apps (`/api/studio/*`) and deployed apps (`/app/{slug}`).

use axum::{
    extract::{Path, Query, Request, State},
    http::{header, StatusCode},
    response::{IntoResponse, Redirect, Response},
    routing::{any, get, post},
    Json, Router,
};
use std::{collections::BTreeMap, time::Duration};

use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::{self, session, AuthUser},
    codeserver::{workspaces::installed_version, MYSQL},
    db::now_ms,
    error::{AppError, AppResult},
    server_mysql::{self, Place},
    state::AppState,
    studio::{
        self, build_view, changeable_project, clean_command, clean_health_path, clean_rel_dir,
        clean_slug, create_project, deploy, domains, dotenv, get_project_by_slug, list_projects,
        mysql, owned_project, package, serve, validate_mode, validate_visibility,
        CreateProjectInput,
    },
    users,
};

/// A deploy that is done this fast (plain pages) is answered as done.
const DEPLOY_WAIT: Duration = Duration::from_secs(4);
/// The same for a domain's check.
const CHECK_WAIT: Duration = Duration::from_secs(5);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/studio/projects", get(list).post(create))
        .route("/api/studio/folder", get(folder))
        .route(
            "/api/studio/projects/{id}",
            get(get_one).patch(update).delete(remove),
        )
        .route("/api/studio/projects/{id}/start", post(start))
        .route("/api/studio/projects/{id}/stop", post(stop))
        .route("/api/studio/projects/{id}/take-back", post(take_back))
        .route("/api/studio/projects/{id}/logs", get(logs))
        .route("/api/studio/projects/{id}/deploy", post(deploy_now))
        .route("/api/studio/projects/{id}/undeploy", post(undeploy))
        .route("/api/studio/projects/{id}/env", get(env).put(set_env))
        .route("/api/studio/mysql", get(mysql_servers))
        .route(
            "/api/studio/domains",
            get(domain_setup).put(set_domain_setup),
        )
        .route("/api/studio/domains/names", get(domain_names))
        .route("/api/studio/projects/{id}/domains", post(add_domain))
        .route(
            "/api/studio/projects/{id}/domains/{domain}",
            axum::routing::delete(remove_domain),
        )
        .route(
            "/api/studio/projects/{id}/domains/{domain}/check",
            post(check_domain),
        )
        .route(
            "/api/studio/projects/{id}/domains/{domain}/cloudflare",
            post(domain_at_cloudflare),
        )
        .route("/api/studio/cloudflare", axum::routing::put(set_cloudflare))
        .route("/api/studio/base-domain/check", post(check_base_domain))
        .route(
            "/api/studio/base-domain/cloudflare",
            post(base_domain_at_cloudflare),
        )
        .route("/api/studio/projects/{id}/releases", get(releases))
        .route(
            "/api/studio/projects/{id}/releases/{number}/log",
            get(release_log),
        )
        .route(
            "/api/studio/projects/{id}/releases/{number}/activate",
            post(activate),
        )
        .route(
            "/api/studio/projects/{id}/releases/{number}/promote",
            post(promote),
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
        .route("/api/studio/projects/{id}/package", post(package_app))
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

async fn list(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let projects = list_projects(&state.db, &user).await?;
    let mut items = Vec::with_capacity(projects.len());
    for p in projects {
        items.push(build_view(&state, p).await?);
    }
    Ok(Json(json!({ "items": items })))
}

async fn create(
    State(state): State<AppState>,
    user: AuthUser,
    Json(input): Json<CreateProjectInput>,
) -> AppResult<Json<Value>> {
    let project = create_project(&state, &user, input).await?;
    studio::changed(&state, &project, "created");
    let view = build_view(&state, project).await?;
    Ok(Json(json!({ "project": view })))
}

#[derive(Debug, Deserialize)]
struct FolderQuery {
    folder: String,
}

/// What RAST finds in a folder that may become an app; nothing is made.
async fn folder(
    State(state): State<AppState>,
    user: AuthUser,
    Query(query): Query<FolderQuery>,
) -> AppResult<Json<studio::found::Found>> {
    Ok(Json(studio::look_at(&state, &user, &query.folder).await?))
}

async fn get_one(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    let view = build_view(&state, project).await?;
    Ok(Json(json!({ "project": view })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInput {
    name: Option<String>,
    slug: Option<String>,
    mode: Option<String>,
    build_command: Option<String>,
    command: Option<String>,
    public_dir: Option<String>,
    test_command: Option<String>,
    health_path: Option<String>,
    before_live: Option<String>,
    persist: Option<Vec<String>>,
    git_url: Option<String>,
    git_branch: Option<String>,
    /// Pages from before RAST Pro took this over send it: `true` is
    /// refused, as RAST Pro deploys an app when its folder changes.
    watch_folder: Option<bool>,
    /// `""`: RAST fetches the repository itself again, instead of waiting
    /// for the app package that hands over the files (one that is gone, say).
    /// Only a package hands them over: anything else is refused.
    files_from: Option<String>,
    promote: Option<String>,
    mysql: Option<bool>,
    mysql_server: Option<Place>,
    mysql_database: Option<String>,
    visibility: Option<String>,
}

async fn update(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(input): Json<UpdateInput>,
) -> AppResult<Json<Value>> {
    let mut project = changeable_project(&state, &user, &id).await?;
    if let Some(name) = input.name {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.len() > 80 {
            return Err(AppError::bad_request(
                "project name must be 1-80 characters",
            ));
        }
        project.name = trimmed.to_string();
    }
    if let Some(slug_raw) = input.slug {
        let slug = clean_slug(&slug_raw)?;
        if slug != project.slug {
            if get_project_by_slug(&state.db, &slug).await?.is_some() {
                return Err(AppError::conflict(format!(
                    "a project with slug '{slug}' already exists"
                )));
            }
            project.slug = slug;
        }
    }
    if let Some(mode) = input.mode {
        project.mode = validate_mode(&mode)?.into();
    }
    if let Some(command) = input.build_command {
        project.build_command = clean_command(&command)?;
    }
    if let Some(command) = input.command {
        project.command = clean_command(&command)?;
    }
    if let Some(public_dir) = input.public_dir {
        project.public_dir = clean_rel_dir(&public_dir)?;
    }
    if let Some(command) = input.test_command {
        project.test_command = clean_command(&command)?;
    }
    if let Some(path) = input.health_path {
        project.health_path = clean_health_path(&path)?;
    }
    if let Some(command) = input.before_live {
        project.before_live = clean_command(&command)?;
    }
    if let Some(paths) = input.persist {
        let paths: Vec<String> = paths.iter().map(|p| p.trim().to_string()).collect();
        project.persist = studio::project_file::clean_persist(&paths)
            .map_err(AppError::bad_request)?
            .join("\n");
    }
    let git_asked = input.git_url.is_some() || input.git_branch.is_some();
    if git_asked && !project.from_git() {
        return Err(AppError::bad_request(
            "this app comes from a folder; make a new app for a repository",
        ));
    }
    if let Some(url) = input.git_url {
        project.git_url = studio::git::clean_url(&url)?;
    }
    if let Some(branch) = input.git_branch {
        project.git_branch = studio::git::clean_branch(&branch)?;
    }
    if let Some(from) = input.files_from {
        if !from.is_empty() {
            return Err(AppError::bad_request(
                "an app package hands over an app's files when it is allowed to; here they can only stop",
            ));
        }
        project.files_from.clear();
    }
    if let Some(promote) = input.promote {
        if !matches!(promote.as_str(), "auto" | "manual") {
            return Err(AppError::bad_request("promote is auto or manual"));
        }
        project.promote = promote;
    }
    if input.watch_folder == Some(true) {
        return Err(AppError::bad_request(
            "RAST Pro deploys an app when its folder changes; in RAST, press Deploy",
        ));
    }
    if let Some(vis) = input.visibility {
        project.visibility = validate_visibility(&vis)?.into();
    }
    // The next deployment gets it; the live one goes on with what it has.
    if let Some(mysql) = input.mysql {
        project.mysql = mysql;
    }
    if let Some(place) = input.mysql_server {
        project.mysql_server = place;
    }
    if let Some(name) = input.mysql_database {
        project.mysql_database = studio::clean_database(&name)?;
    }
    project.updated_at = now_ms();
    sqlx::query(
        "UPDATE sandbox_projects
         SET name = ?, slug = ?, mode = ?, build_command = ?, command = ?, public_dir = ?,
             test_command = ?, health_path = ?, before_live = ?, persist = ?,
             git_url = ?, git_branch = ?, promote = ?,
             mysql = ?, mysql_server = ?, mysql_database = ?, visibility = ?,
             files_from = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(&project.name)
    .bind(&project.slug)
    .bind(&project.mode)
    .bind(&project.build_command)
    .bind(&project.command)
    .bind(&project.public_dir)
    .bind(&project.test_command)
    .bind(&project.health_path)
    .bind(&project.before_live)
    .bind(&project.persist)
    .bind(&project.git_url)
    .bind(&project.git_branch)
    .bind(&project.promote)
    .bind(project.mysql)
    .bind(project.mysql_server.as_str())
    .bind(&project.mysql_database)
    .bind(&project.visibility)
    .bind(&project.files_from)
    .bind(project.updated_at)
    .bind(&project.id)
    .execute(&state.db)
    .await?;

    studio::changed(&state, &project, "updated");
    let view = build_view(&state, project).await?;
    Ok(Json(json!({ "project": view })))
}

async fn remove(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    deploy::remove(&state, &project).await?;
    record(&state, &user, "webapp.delete", &project.name, "");
    Ok(Json(json!({ "deleted": true })))
}

/// Start the live release again after a stop.
async fn start(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    let number = project
        .live_release
        .filter(|_| project.deployed)
        .ok_or(AppError::Conflict("deploy this app first".into()))?;
    activated(&state, &user, project, number, "webapp.start").await
}

/// Make an earlier release live again.
async fn activate(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, number)): Path<(String, u32)>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    activated(&state, &user, project, number, "webapp.rollback").await
}

async fn activated(
    state: &AppState,
    user: &AuthUser,
    project: studio::SandboxProject,
    number: u32,
    action: &'static str,
) -> AppResult<Json<Value>> {
    deploy::activate(state, &project, number).await?;
    record(
        state,
        user,
        action,
        &project.name,
        &format!("release {number}"),
    );
    let project = owned_project(&state.db, user, &project.id).await?;
    let view = build_view(state, project).await?;
    Ok(Json(json!({ "project": view })))
}

/// Make the staged deployment live; it goes on in the background.
async fn promote(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, number)): Path<(String, u32)>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    deploy::promote(&state, &project, number).await?;
    record(
        &state,
        &user,
        "webapp.promote",
        &project.name,
        &format!("release {number}"),
    );
    let project = owned_project(&state.db, &user, &id).await?;
    let view = build_view(&state, project).await?;
    Ok(Json(json!({ "project": view })))
}

async fn stop(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    deploy::stop(&state, &project).await?;
    record(&state, &user, "webapp.stop", &project.name, "");
    let project = owned_project(&state.db, &user, &id).await?;
    let view = build_view(&state, project).await?;
    Ok(Json(json!({ "project": view })))
}

/// Web Apps runs the app again, instead of the app package that runs it.
async fn take_back(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    if project.in_web_apps() {
        return Err(AppError::conflict("Web Apps runs this app already"));
    }
    let from = state
        .apps
        .get(&project.run_by)
        .map_or_else(|| project.run_by.clone(), |app| app.name.clone());
    deploy::take_back(&state, &project).await?;
    record(
        &state,
        &user,
        "webapp.take_back",
        &project.name,
        &format!("Web Apps runs it again, instead of {from}"),
    );
    let project = owned_project(&state.db, &user, &id).await?;
    studio::changed(&state, &project, "taken_back");
    let view = build_view(&state, project).await?;
    Ok(Json(json!({ "project": view })))
}

/// What the live release's server printed last.
async fn logs(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    let lines = match project.live_release {
        Some(number) => state.studio.logs(&project.id, number, 500).await,
        None => Vec::new(),
    };
    Ok(Json(json!({ "lines": lines })))
}

async fn releases(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    let items = deploy::releases(&state.db, &project.id).await?;
    let disk = deploy::disk_used(&state, &project.id).await;
    Ok(Json(
        json!({ "items": items, "live": project.live_release, "diskBytes": disk }),
    ))
}

async fn release_log(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, number)): Path<(String, u32)>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    let text = deploy::build_log(&state, &project.id, number).await?;
    Ok(Json(json!({ "log": text })))
}

async fn env(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    // What RAST adds for the live deployment's database is shown apart: kept
    // as the app's own, it would stay when the database changes.
    let live = match project.live_release {
        Some(number) => deploy::release(&state.db, &project.id, number).await?,
        None => None,
    };
    let database = mysql::find(&state.db, live.and_then(|one| one.database_id)).await?;
    let given = match &database {
        Some(database) => mysql::given(&state, database)?,
        None => BTreeMap::new(),
    };
    Ok(Json(json!({
        "env": deploy::own_env(&state, &project)?,
        "given": given,
        "files": dotenv::of_app(&state, &project).await?,
    })))
}

#[derive(Debug, Deserialize)]
struct ServersQuery {
    /// For this app, on its owner's server; else for the account's own.
    project: Option<String>,
}

/// The MySQL servers an app's database can be on, with what they have.
async fn mysql_servers(
    State(state): State<AppState>,
    user: AuthUser,
    Query(query): Query<ServersQuery>,
) -> AppResult<Json<Value>> {
    let owner = match &query.project {
        Some(id) => owned_project(&state.db, &user, id).await?.owner_id,
        None => user.id,
    };
    let owner = users::find_by_id(&state.db, owner)
        .await?
        .ok_or(AppError::NotFound("project owner not found"))?;
    Ok(Json(mysql_choices(&state, &owner.username, &user).await))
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

fn listed(databases: Result<Vec<String>, String>) -> (Vec<String>, Option<String>) {
    match databases {
        Ok(names) => (names, None),
        Err(error) => (Vec::new(), Some(error)),
    }
}

#[derive(Debug, Deserialize)]
struct EnvInput {
    env: BTreeMap<String, String>,
}

/// Replace the app's variables; they hold from its next deploy or start.
async fn set_env(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(input): Json<EnvInput>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    let sealed = studio::seal_env(&state, &input.env)?;
    sqlx::query("UPDATE sandbox_projects SET env = ?, updated_at = ? WHERE id = ?")
        .bind(sealed)
        .bind(now_ms())
        .bind(&project.id)
        .execute(&state.db)
        .await?;
    // The names, never the values.
    let names: Vec<&str> = input.env.keys().map(String::as_str).collect();
    record(
        &state,
        &user,
        "webapp.env",
        &project.name,
        &names.join(", "),
    );
    studio::changed(&state, &project, "updated");
    let project = owned_project(&state.db, &user, &id).await?;
    let view = build_view(&state, project).await?;
    Ok(Json(json!({ "project": view })))
}

/// How domains reach this server: where they have to lead, the tunnel RAST
/// finds here, the listener it hands them to, and the base domain.
async fn domain_setup(State(state): State<AppState>, _user: AuthUser) -> Json<Value> {
    let listening = state
        .studio
        .domains_listen
        .load(std::sync::atomic::Ordering::Relaxed);
    // Looked for first: the way in follows from it.
    let tunnel = domains::tunnel(&state).await;
    let base = domains::base_view(&state.db).await;
    Json(json!({
        "target": domains::target(&state.db).await,
        "chosen": domains::chosen(&state.db).await.is_some(),
        "tunnel": tunnel,
        "listen": state.config.apps_bind.map(|bind| bind.to_string()),
        "listening": listening,
        "baseDomain": base.as_ref().map(|base| &base.domain),
        "base": base,
        "cloudflare": studio::cloudflare::has_token(&state).await,
    }))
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
    user: AuthUser,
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
    user: AuthUser,
    Json(input): Json<CloudflareInput>,
) -> AppResult<Json<Value>> {
    studio::cloudflare::set_token(&state, &input.token).await?;
    let detail = if input.token.trim().is_empty() {
        "forgotten"
    } else {
        "given"
    };
    record(&state, &user, "webapp.domain.cloudflare_token", "", detail);
    Ok(domain_setup(State(state), user).await)
}

/// Make `*.<base>` at Cloudflare.
async fn base_domain_at_cloudflare(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Value>> {
    let base = domains::base_domain(&state.db)
        .await
        .ok_or_else(|| AppError::bad_request("choose a base domain first"))?;
    let name = format!("*.{base}");
    let made = studio::cloudflare::make_record(&state, &name).await?;
    record(&state, &user, "webapp.domain.cloudflare", "", &name);
    domains::check_base_soon(&state);
    let mut setup = domain_setup(State(state), user).await.0;
    setup["made"] = json!(made == studio::cloudflare::Made::Added);
    Ok(Json(setup))
}

/// Look where the names under the base domain lead now.
async fn check_base_domain(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Value>> {
    domains::check_base(&state).await?;
    Ok(domain_setup(State(state), user).await)
}

/// Make the app's domain's record at Cloudflare, then check it.
async fn domain_at_cloudflare(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, domain)): Path<(String, String)>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    if !domains::of_project(&state.db, &project.id)
        .await?
        .iter()
        .any(|d| d.domain == domain)
    {
        return Err(AppError::NotFound("this app has no such domain"));
    }
    let made = studio::cloudflare::make_record(&state, &domain).await?;
    record(
        &state,
        &user,
        "webapp.domain.cloudflare",
        &project.name,
        &domain,
    );
    domains::check_soon(&state, &project, &domain);
    let mut answer = checked(&state, project, &domain).await?.0;
    answer["made"] = json!(made == studio::cloudflare::Made::Added);
    Ok(Json(answer))
}

#[derive(Debug, Deserialize)]
struct BaseDomainInput {
    /// Empty: none.
    domain: String,
}

async fn set_base_domain(
    State(state): State<AppState>,
    user: AuthUser,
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
    Ok(domain_setup(State(state), user).await)
}

/// The way in: one that is named, or `{"kind": "found"}` for the tunnel RAST
/// finds on this server.
async fn set_domain_setup(
    State(state): State<AppState>,
    user: AuthUser,
    Json(input): Json<Value>,
) -> AppResult<Json<Value>> {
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
    Ok(domain_setup(State(state), user).await)
}

#[derive(Debug, Deserialize)]
struct DomainInput {
    domain: String,
    /// Make its record as well, when RAST has a Cloudflare token.
    #[serde(default)]
    record: bool,
}

async fn add_domain(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(input): Json<DomainInput>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    let domain = domains::add(&state, &project, &input.domain).await?;
    record(&state, &user, "webapp.domain.add", &project.name, &domain);
    let mut made = Value::Null;
    if input.record && studio::cloudflare::has_token(&state).await {
        // The domain is the app's either way; what went wrong is said.
        made = match studio::cloudflare::make_record(&state, &domain).await {
            Ok(made) => {
                record(
                    &state,
                    &user,
                    "webapp.domain.cloudflare",
                    &project.name,
                    &domain,
                );
                json!({ "made": made == studio::cloudflare::Made::Added })
            }
            Err(error) => json!({ "error": error.public_message() }),
        };
    }
    domains::check_soon(&state, &project, &domain);
    let mut answer = checked(&state, project, &domain).await?.0;
    answer["record"] = made;
    Ok(Json(answer))
}

async fn check_domain(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, domain)): Path<(String, String)>,
) -> AppResult<Json<Value>> {
    let project = owned_project(&state.db, &user, &id).await?;
    checked(&state, project, &domain).await
}

/// Check the domain now; the answer is the app as it is after that. A check
/// that takes long goes on by itself (`studio.changed` tells what it found).
async fn checked(
    state: &AppState,
    project: studio::SandboxProject,
    domain: &str,
) -> AppResult<Json<Value>> {
    let check = {
        let (state, project, domain) = (state.clone(), project.clone(), domain.to_string());
        tokio::spawn(async move { domains::check(&state, &project, &domain).await })
    };
    if let Ok(done) = tokio::time::timeout(CHECK_WAIT, check).await {
        done.map_err(|_| AppError::internal("the domain's check stopped"))??;
    }
    let view = build_view(state, project).await?;
    Ok(Json(json!({ "project": view })))
}

async fn remove_domain(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, domain)): Path<(String, String)>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    domains::remove(&state, &project, &domain).await?;
    record(
        &state,
        &user,
        "webapp.domain.remove",
        &project.name,
        &domain,
    );
    let view = build_view(&state, project).await?;
    Ok(Json(json!({ "project": view })))
}

/// Deploy the project's folder as it is now. Plain pages are live when this
/// answers; a build goes on (`studio.changed` tells when it is done).
async fn deploy_now(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    let (number, task) = deploy::begin(&state, &user, &project).await?;
    record(
        &state,
        &user,
        "webapp.deploy",
        &project.name,
        &format!("release {number}"),
    );
    let _ = tokio::time::timeout(DEPLOY_WAIT, task).await;
    let project = owned_project(&state.db, &user, &id).await?;
    let view = build_view(&state, project).await?;
    Ok(Json(json!({ "project": view, "release": number })))
}

async fn undeploy(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let mut project = changeable_project(&state, &user, &id).await?;
    if state.studio.is_busy(&project.id) {
        return Err(AppError::Conflict(
            "this app is being deployed; wait until that is done".into(),
        ));
    }
    let now = now_ms();
    if let Err(error) = state.studio.stop(&project.id).await {
        return Err(AppError::Conflict(error.message));
    }
    record(&state, &user, "webapp.undeploy", &project.name, "");
    project.deployed = false;
    project.updated_at = now;
    sqlx::query("UPDATE sandbox_projects SET deployed = 0, updated_at = ? WHERE id = ?")
        .bind(now)
        .bind(&project.id)
        .execute(&state.db)
        .await?;
    // The next deployment, or going back to this one, gives it back.
    mysql::leave_all(&state, &project).await;
    studio::changed(&state, &project, "undeployed");
    let view = build_view(&state, project).await?;
    Ok(Json(json!({ "project": view })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PackageInput {
    version: Option<String>,
}

async fn package_app(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    body: Option<Json<PackageInput>>,
) -> AppResult<Json<Value>> {
    let project = changeable_project(&state, &user, &id).await?;
    let ver = body.and_then(|Json(b)| b.version);
    let result = package::package_as_rast_app(&state, &user, &project, ver.as_deref()).await?;
    let _ = crate::notifications::create(
        &state.db,
        &state.events,
        user.id,
        crate::notifications::NewNotification::new(
            "studio",
            "Web Apps",
            "success",
            format!("Packaged {} as RAST app", project.name),
        )
        .action("studio", None),
    )
    .await;
    let refreshed = owned_project(&state.db, &user, &id).await?;
    studio::changed(&state, &refreshed, "packaged");
    let view = build_view(&state, refreshed).await?;
    Ok(Json(json!({ "package": result, "project": view })))
}

// ---------------------------------------------------------------- Preview routes (auth)

async fn preview_root(Path(id): Path<String>) -> Redirect {
    Redirect::temporary(&format!("/api/studio/projects/{id}/preview/"))
}

async fn preview_root_slash(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    let project = match owned_project(&state.db, &user, &id).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let base = format!("/api/studio/projects/{id}/preview/");
    serve::serve_project_request(&state, &project, "", request, &serve::Site::Path(base)).await
}

async fn preview_sub(
    State(state): State<AppState>,
    user: AuthUser,
    Path((id, path)): Path<(String, String)>,
    request: Request,
) -> Response {
    let project = match owned_project(&state.db, &user, &id).await {
        Ok(p) => p,
        Err(e) => return e.into_response(),
    };
    let base = format!("/api/studio/projects/{id}/preview/");
    serve::serve_project_request(&state, &project, &path, request, &serve::Site::Path(base)).await
}

async fn staging_root(Path(id): Path<String>) -> Redirect {
    Redirect::temporary(&format!("/api/studio/projects/{id}/staging/"))
}

async fn staging_root_slash(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    request: Request,
) -> Response {
    staging(&state, &user, &id, "", request).await
}

async fn staging_sub(
    State(state): State<AppState>,
    user: AuthUser,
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
    serve::serve_staged_request(state, &project, path, request, &serve::Site::Path(base)).await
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
    serve::serve_project_request(state, &project, subpath, request, &serve::Site::Path(base)).await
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
    if record.window.is_some() {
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
