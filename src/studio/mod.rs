//! Web Apps (Sandbox Studio before): an administrator's web projects,
//! deployed from a folder into containers and served at `/app/<slug>`, or
//! packaged as RAST apps.
//!
//! * [`plan`]: how a project is built and started;
//! * [`deploy`]: releases, the switch to a new one, rollback, start and stop;
//! * [`containers`]: what the Docker worker does for them;
//! * [`domains`]: domains of their own, and the listener that answers them;
//! * [`tunnel`]: the Cloudflare Tunnel on this server that leads there;
//! * [`found`]: what RAST sees in a folder, before it is an app too;
//! * [`dotenv`]: the `.env` files a project brings along;
//! * [`serve`]: the pages and the way to an app's server.

pub mod catalog;
pub mod cloudflare;
pub mod containers;
pub mod deploy;
pub mod domains;
pub mod dotenv;
pub mod fingerprint;
pub mod found;
pub mod git;
pub mod images;
pub mod mysql;
pub mod package;
pub mod plan;
pub mod project_file;
pub mod serve;
pub mod server_domains;
pub(crate) mod services;
pub mod tunnel;

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::{
    auth::AuthUser,
    db::now_ms,
    error::{AppError, AppResult},
    server_mysql::{usable_database, Place},
    state::AppState,
    storage::{Access, ResolvedPath},
};

pub use deploy::StudioManager;

/// Tell the project's owner and administrators that it changed (Web Apps
/// reloads its list and the open project).
pub fn changed(state: &AppState, project: &SandboxProject, reason: &str) {
    state.events.publish_user_and_admin(
        "studio.changed",
        project.owner_id,
        serde_json::json!({ "projectId": project.id, "reason": reason }),
    );
}

const MAX_PROJECTS_PER_USER: i64 = 50;
const RESERVED_SLUGS: &[&str] = &[
    "api", "assets", "app", "apps", "healthz", "login", "setup", "static", "favicon", "manifest",
    "robots", "ws",
];

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxProject {
    pub id: String,
    pub owner_id: i64,
    pub name: String,
    pub slug: String,
    pub folder: String,
    /// `auto`, `static` or `server`.
    pub mode: String,
    /// Empty: what RAST finds in the folder.
    pub build_command: String,
    pub command: String,
    pub public_dir: String,
    /// Run after the build; a release whose tests fail does not go live.
    pub test_command: String,
    /// Empty: any HTTP answer at `/` means the app works. Else this path
    /// has to answer 2xx or 3xx ([`deploy::healthy`]).
    pub health_path: String,
    /// Run in the new release after its check, before it goes live.
    pub before_live: String,
    /// Paths kept in `/data` between deploys, one per line.
    pub persist: String,
    /// Empty: the app comes from its folder.
    pub git_url: String,
    pub git_branch: String,
    /// `auto`: a deployment that passes its checks goes live; `manual`: it
    /// waits, staged, for Promote.
    pub promote: String,
    /// Its next deployment gets a MySQL database ([`mysql::wanted`]).
    pub mysql: bool,
    /// On whose server.
    pub mysql_server: Place,
    /// Its name; empty until RAST made one named after the app.
    pub mysql_database: String,
    pub visibility: String,
    pub deployed: bool,
    pub deployed_at: Option<i64>,
    pub live_release: Option<u32>,
    /// Deployed, but stopped by an administrator.
    pub stopped: bool,
    /// Its variables, encrypted ([`deploy::env_of`]).
    #[serde(skip)]
    pub env: String,
    pub package_id: Option<String>,
    /// The app package (its app id) that hands over the app's files on each
    /// deploy ([`deploy`]); empty: RAST copies or fetches them itself.
    pub files_from: String,
    /// On a preview: the web app it previews.
    pub preview_of: String,
    /// On a preview: the app package that made it, and may remove it.
    pub made_by: String,
    /// The app package (its app id) that runs the app through the app
    /// engine (host API 16, [`crate::apphost::host_engine`]); empty: Web
    /// Apps runs it.
    pub run_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectView {
    #[serde(flatten)]
    pub project: SandboxProject,
    /// `new`, `deploying`, `running`, `stopped`, `down` or `failed` (the
    /// first deploy did not work).
    pub status: &'static str,
    pub deploy_url: String,
    pub preview_url: String,
    /// What RAST finds in the folder now; absent for Server folders and
    /// repositories, which are looked at when they are deployed.
    pub detected: Option<Detected>,
    /// The folder cannot be used any more.
    pub folder_error: Option<String>,
    /// The newest deploy.
    pub latest: Option<deploy::Release>,
    /// The live one.
    pub live: Option<deploy::Release>,
    /// Names only: values are asked for on their own.
    pub env_names: Vec<String>,
    pub domains: Vec<domains::Domain>,
    /// The folder is a Server folder, outside every Home.
    pub on_server: bool,
    /// The deployment that waits for Promote.
    pub staged: Option<deploy::Release>,
    /// Its address: under the base domain, else RAST's own (owner only).
    pub staging_url: Option<String>,
    /// Its name under the base domain, once one is chosen.
    pub base: Option<domains::BaseName>,
    /// `https://<name>.<base domain>/`, when that opens it.
    pub base_url: Option<String>,
    /// Something was saved that the live deployment does not have.
    pub pending: bool,
    /// The database of the live deployment.
    pub database: Option<mysql::Shown>,
    /// The one its next deployment gets.
    pub next_database: Option<mysql::Shown>,
    /// The variable that has the live deployment show its errors to
    /// visitors, such as `APP_DEBUG`.
    pub shows_errors: Option<&'static str>,
    /// The name of the app package that hands over the files
    /// (`files_from`), while it is installed.
    pub files_from_name: Option<String>,
    /// The name of the app package that made this preview (`made_by`).
    pub made_by_name: Option<String>,
    /// The name of the app package that runs the app (`run_by`), while it is
    /// installed.
    pub run_by_name: Option<String>,
}

/// What a deploy would make of a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Detected {
    pub kind: String,
    pub mode: &'static str,
    pub build_command: String,
    pub command: String,
    pub public_dir: String,
}

/// Normalize and validate a URL slug for `/app/<slug>`.
pub fn clean_slug(input: &str) -> AppResult<String> {
    let mut out = String::new();
    let mut dash = false;
    for ch in input.trim().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if (ch == '-' || ch == '_' || ch == ' ' || ch == '.') && !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() < 2 || out.len() > 48 {
        return Err(AppError::bad_request(
            "project slug must be 2-48 lowercase letters, digits or hyphens",
        ));
    }
    if RESERVED_SLUGS.contains(&out.as_str()) {
        return Err(AppError::bad_request(format!(
            "slug '{out}' is reserved by RAST"
        )));
    }
    Ok(out)
}

pub fn validate_mode(mode: &str) -> AppResult<&'static str> {
    match mode.trim() {
        "" | "auto" => Ok("auto"),
        "static" => Ok("static"),
        "server" => Ok("server"),
        _ => Err(AppError::bad_request(
            "mode must be auto, static, or server",
        )),
    }
}

pub fn validate_visibility(v: &str) -> AppResult<&'static str> {
    match v.trim() {
        "" | "public" => Ok("public"),
        "auth" => Ok("auth"),
        "private" => Ok("private"),
        _ => Err(AppError::bad_request(
            "visibility must be public, auth, or private",
        )),
    }
}

pub fn clean_rel_dir(raw: &str) -> AppResult<String> {
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    for seg in trimmed.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.contains('\\') || seg.contains('\0') {
            return Err(AppError::bad_request("invalid public directory path"));
        }
    }
    Ok(trimmed.to_string())
}

/// The path an app's health is asked at: empty, or `/` and printable
/// characters without spaces, as a request line takes it.
pub fn clean_health_path(raw: &str) -> AppResult<String> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(String::new());
    }
    let printable = text.bytes().all(|b| b.is_ascii_graphic());
    if !text.starts_with('/') || text.starts_with("//") || !printable || text.len() > 256 {
        return Err(AppError::bad_request(
            "the health check path starts with / and has no spaces, for example /health",
        ));
    }
    Ok(text.to_string())
}

/// A command of the project: one script, no NUL, not endless.
pub fn clean_command(raw: &str) -> AppResult<String> {
    let text = raw.trim();
    if text.len() > containers::MAX_COMMAND || text.contains('\0') {
        return Err(AppError::bad_request("this command cannot be used"));
    }
    Ok(text.to_string())
}

impl SandboxProject {
    /// The paths set in Settings to keep between deploys.
    pub fn persist_paths(&self) -> Vec<String> {
        self.persist
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// Whether the app comes from a Git repository, not a folder.
    pub fn from_git(&self) -> bool {
        !self.git_url.is_empty()
    }

    /// Whether an app package hands over the app's files.
    pub fn handed_over(&self) -> bool {
        self.from_git() && !self.files_from.is_empty()
    }

    /// Whether Web Apps runs the app, not an app package through the app
    /// engine.
    pub fn in_web_apps(&self) -> bool {
        self.run_by.is_empty()
    }

    /// Neither a folder nor a repository: an app package made it through the
    /// app engine and sends its files.
    pub fn bare(&self) -> bool {
        self.folder.is_empty() && !self.from_git()
    }
}

pub(crate) fn row_to_project(row: &sqlx::sqlite::SqliteRow) -> SandboxProject {
    SandboxProject {
        id: row.get("id"),
        owner_id: row.get("owner_id"),
        name: row.get("name"),
        slug: row.get("slug"),
        folder: row.get("folder"),
        mode: row.get("mode"),
        build_command: row.get("build_command"),
        command: row.get("command"),
        public_dir: row.get("public_dir"),
        test_command: row.get("test_command"),
        health_path: row.get("health_path"),
        before_live: row.get("before_live"),
        persist: row.get("persist"),
        git_url: row.get("git_url"),
        git_branch: row.get("git_branch"),
        promote: row.get("promote"),
        mysql: row.get::<i64, _>("mysql") != 0,
        mysql_server: crate::server_mysql::Place::read(row.get("mysql_server")),
        mysql_database: row.get("mysql_database"),
        visibility: row.get("visibility"),
        deployed: row.get::<i64, _>("deployed") != 0,
        deployed_at: row.get("deployed_at"),
        live_release: row
            .get::<Option<i64>, _>("live_release")
            .and_then(|n| u32::try_from(n).ok()),
        stopped: row.get::<i64, _>("stopped") != 0,
        env: row.get("env"),
        package_id: row.get("package_id"),
        files_from: row.get("files_from"),
        preview_of: row.get("preview_of"),
        made_by: row.get("made_by"),
        run_by: row.get("run_by"),
        created_at: row.get("created_at"),
        updated_at: row.get("updated_at"),
    }
}

pub async fn list_projects(pool: &SqlitePool, user: &AuthUser) -> AppResult<Vec<SandboxProject>> {
    let rows = if user.is_admin() {
        sqlx::query("SELECT * FROM sandbox_projects ORDER BY updated_at DESC")
            .fetch_all(pool)
            .await?
    } else {
        sqlx::query("SELECT * FROM sandbox_projects WHERE owner_id = ? ORDER BY updated_at DESC")
            .bind(user.id)
            .fetch_all(pool)
            .await?
    };
    Ok(rows.iter().map(row_to_project).collect())
}

async fn list_projects_owned_by(
    pool: &SqlitePool,
    owner_id: i64,
) -> AppResult<Vec<SandboxProject>> {
    let rows = sqlx::query("SELECT * FROM sandbox_projects WHERE owner_id = ?")
        .bind(owner_id)
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(row_to_project).collect())
}

pub async fn get_project(pool: &SqlitePool, id: &str) -> AppResult<Option<SandboxProject>> {
    let row = sqlx::query("SELECT * FROM sandbox_projects WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(row_to_project))
}

pub async fn get_project_by_slug(
    pool: &SqlitePool,
    slug: &str,
) -> AppResult<Option<SandboxProject>> {
    let row = sqlx::query("SELECT * FROM sandbox_projects WHERE slug = ?")
        .bind(slug)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(row_to_project))
}

/// The refusal for an app that an app package runs: Web Apps shows it, and
/// changes it once it is taken back.
pub(crate) fn run_elsewhere(state: &AppState, by: &str) -> AppError {
    let name = state
        .apps
        .get(by)
        .map_or_else(|| "An app package".to_string(), |app| app.name.clone());
    AppError::conflict(format!(
        "{name} runs this app: change it there, or take it back first"
    ))
}

/// An app of the account (or any, for an administrator) that Web Apps runs,
/// to change it: one that an app package runs is refused.
pub async fn changeable_project(
    state: &AppState,
    user: &AuthUser,
    id: &str,
) -> AppResult<SandboxProject> {
    let project = owned_project(&state.db, user, id).await?;
    if !project.in_web_apps() {
        return Err(run_elsewhere(state, &project.run_by));
    }
    Ok(project)
}

pub async fn owned_project(
    pool: &SqlitePool,
    user: &AuthUser,
    id: &str,
) -> AppResult<SandboxProject> {
    let p = get_project(pool, id)
        .await?
        .ok_or(AppError::NotFound("project not found"))?;
    if p.owner_id != user.id && !user.is_admin() {
        return Err(AppError::Forbidden("you do not own this project"));
    }
    Ok(p)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProjectInput {
    pub name: String,
    pub slug: Option<String>,
    #[serde(default)]
    pub folder: String,
    /// A repository instead of a folder.
    #[serde(default)]
    pub git_url: Option<String>,
    #[serde(default)]
    pub git_branch: Option<String>,
    pub mode: Option<String>,
    pub build_command: Option<String>,
    pub command: Option<String>,
    pub public_dir: Option<String>,
    pub visibility: Option<String>,
    /// Its variables.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Its database, as in Settings.
    #[serde(default)]
    pub mysql: bool,
    #[serde(default)]
    pub mysql_server: Place,
    #[serde(default)]
    pub mysql_database: String,
    /// It may have neither a folder nor a repository (app engine only).
    #[serde(skip)]
    pub bare: bool,
}

/// An app's variables as RAST keeps them.
pub fn seal_env(state: &AppState, env: &BTreeMap<String, String>) -> AppResult<String> {
    containers::check_env(env).map_err(AppError::bad_request)?;
    let text = serde_json::to_string(env).map_err(|e| AppError::internal(e.to_string()))?;
    state
        .secrets
        .encrypt_str(&text)
        .map_err(|_| AppError::internal("cannot keep the app's variables"))
}

/// The name of an app's database; empty: RAST names it after the app.
pub fn clean_database(raw: &str) -> AppResult<String> {
    let name = raw.trim();
    if !name.is_empty() && !usable_database(name) {
        return Err(AppError::bad_request(
            "a database's name has up to 64 letters, digits, _ and -, and is none of MySQL's own",
        ));
    }
    Ok(name.to_string())
}

pub async fn create_project(
    state: &AppState,
    user: &AuthUser,
    input: CreateProjectInput,
) -> AppResult<SandboxProject> {
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sandbox_projects WHERE owner_id = ?")
        .bind(user.id)
        .fetch_one(&state.db)
        .await?;
    if count >= MAX_PROJECTS_PER_USER {
        return Err(AppError::bad_request(
            "maximum number of sandbox projects reached",
        ));
    }
    let name = input.name.trim();
    if name.is_empty() || name.len() > 80 {
        return Err(AppError::bad_request(
            "project name must be 1-80 characters",
        ));
    }
    let slug = clean_slug(
        input
            .slug
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(name),
    )?;
    if get_project_by_slug(&state.db, &slug).await?.is_some() {
        return Err(AppError::conflict(format!(
            "a project with slug '{slug}' already exists"
        )));
    }
    // Its name under the base domain may be an app package's address.
    if let Some(base) = domains::base_domain(&state.db).await {
        let name = format!("{slug}.{base}");
        if let Some(app) = crate::apphost::site::owner(&state.db, &name).await? {
            return Err(AppError::conflict(format!(
                "{name} belongs to {app}; choose another slug"
            )));
        }
    }
    // From a repository, or from a folder.
    let (folder, git_url, git_branch) = match input.git_url.as_deref().map(str::trim) {
        Some(url) if !url.is_empty() => {
            let branch = git::clean_branch(input.git_branch.as_deref().unwrap_or("main"))?;
            (String::new(), git::clean_url(url)?, branch)
        }
        // Never the folder that an empty path names: that is all of Home.
        _ if input.bare && input.folder.trim().is_empty() => Default::default(),
        _ => (
            project_folder(state, user, input.folder.trim()).await?,
            String::new(),
            String::new(),
        ),
    };
    let mode = validate_mode(input.mode.as_deref().unwrap_or("auto"))?;
    let visibility = validate_visibility(input.visibility.as_deref().unwrap_or("public"))?;
    let build_command = clean_command(input.build_command.as_deref().unwrap_or(""))?;
    let command = clean_command(input.command.as_deref().unwrap_or(""))?;
    let public_dir = clean_rel_dir(input.public_dir.as_deref().unwrap_or(""))?;
    let database = clean_database(&input.mysql_database)?;
    let env = match input.env.is_empty() {
        true => String::new(),
        false => seal_env(state, &input.env)?,
    };

    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    sqlx::query(
        "INSERT INTO sandbox_projects (id, owner_id, name, slug, folder, mode, build_command, command, public_dir, visibility, git_url, git_branch, env, mysql, mysql_server, mysql_database, deployed, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
    )
    .bind(&id)
    .bind(user.id)
    .bind(name)
    .bind(&slug)
    .bind(&folder)
    .bind(mode)
    .bind(&build_command)
    .bind(&command)
    .bind(&public_dir)
    .bind(visibility)
    .bind(&git_url)
    .bind(&git_branch)
    .bind(env)
    .bind(input.mysql)
    .bind(input.mysql_server.as_str())
    .bind(database)
    .bind(now)
    .bind(now)
    .execute(&state.db)
    .await?;

    get_project(&state.db, &id)
        .await?
        .ok_or_else(|| AppError::internal("failed to load created project"))
}

/// The project's folder as RAST keeps it: in Home, a shared folder or (for
/// accounts that have them) Server folders.
pub(crate) async fn project_folder(
    state: &AppState,
    user: &AuthUser,
    folder: &str,
) -> AppResult<String> {
    if let Some(server) = crate::storage::server::target(&state.db, user, folder).await? {
        if server == "/" {
            return Err(AppError::bad_request(
                "choose the project's own folder, not the whole server",
            ));
        }
        let entry = crate::storage::server::stat(user, &server).await?;
        if entry.kind != "dir" {
            return Err(AppError::bad_request("project folder must be a directory"));
        }
        return Ok(crate::storage::server::logical(&server));
    }
    let resolved = state
        .storage
        .resolve(&state.db, user, folder, Access::Read)
        .await?;
    if !resolved.physical.is_dir() {
        return Err(AppError::bad_request("project folder must be a directory"));
    }
    Ok(resolved.logical.as_string())
}

/// What RAST finds in a folder `user` may make an app of.
pub async fn look_at(state: &AppState, user: &AuthUser, folder: &str) -> AppResult<found::Found> {
    let folder = project_folder(state, user, folder.trim()).await?;
    // Only the root helper reads Server folders; a deploy copies them first.
    if let Some(server) = crate::storage::server::server_path(&folder) {
        let env = dotenv::on_server(user, &server).await?;
        return Ok(found::Found {
            folder,
            ready: true,
            mysql: found::mysql_wanted(&env),
            env,
            ..Default::default()
        });
    }
    let dir = state
        .storage
        .resolve(&state.db, user, &folder, Access::Read)
        .await?
        .physical;
    tokio::task::spawn_blocking(move || found::look(&dir, folder))
        .await
        .map_err(|e| AppError::internal(e.to_string()))
}

/// Where a project's folder in Home or a shared folder is.
pub async fn resolve_project_dir(state: &AppState, project: &SandboxProject) -> AppResult<PathBuf> {
    Ok(resolve_project(state, project).await?.physical)
}

/// A project's folder in Home or a shared folder.
pub async fn resolve_project(
    state: &AppState,
    project: &SandboxProject,
) -> AppResult<ResolvedPath> {
    if project.from_git() {
        return Err(AppError::bad_request(
            "this app comes from a Git repository, not a folder",
        ));
    }
    if project.bare() {
        return Err(AppError::bad_request(
            "this app has no folder: an app package sent its files",
        ));
    }
    let owner = load_owner(&state.db, project.owner_id).await?;
    let resolved = state
        .storage
        .resolve(&state.db, &owner, &project.folder, Access::Read)
        .await?;
    if !resolved.physical.is_dir() {
        return Err(AppError::NotFound("project folder no longer exists"));
    }
    Ok(resolved)
}

/// Whether a project of this owner may run, deploy and be served: Web Apps
/// is for active administrators only (see `access::app_admin_only`).
pub async fn owner_may_run(pool: &SqlitePool, owner_id: i64) -> AppResult<bool> {
    let found: Option<i64> =
        sqlx::query_scalar("SELECT 1 FROM users WHERE id = ? AND active = 1 AND role = 'admin'")
            .bind(owner_id)
            .fetch_optional(pool)
            .await?;
    Ok(found.is_some())
}

/// Stop and undeploy every project of an account that is no longer an
/// active administrator (demoted or deactivated).
pub async fn end_projects_of(state: &AppState, owner_id: i64) {
    let projects = match list_projects_owned_by(&state.db, owner_id).await {
        Ok(projects) => projects,
        Err(e) => {
            tracing::warn!(owner_id, error = %e, "cannot list the Studio projects to end");
            return;
        }
    };
    for mut project in projects {
        if let Err(error) = state.studio.stop(&project.id).await {
            tracing::warn!(project = %project.id, %error, "cannot stop a web app");
        }
        if project.deployed {
            let now = crate::db::now_ms();
            if let Err(e) =
                sqlx::query("UPDATE sandbox_projects SET deployed = 0, updated_at = ? WHERE id = ?")
                    .bind(now)
                    .bind(&project.id)
                    .execute(&state.db)
                    .await
            {
                tracing::warn!(project = %project.id, error = %e, "cannot undeploy a Studio project");
                continue;
            }
            project.deployed = false;
            project.updated_at = now;
            changed(state, &project, "undeployed");
        }
        mysql::leave_all(state, &project).await;
    }
}

pub(crate) async fn load_owner(pool: &SqlitePool, user_id: i64) -> AppResult<AuthUser> {
    let row = sqlx::query(
        "SELECT id, username, display_name, role, active, quota_bytes, must_change_password FROM users WHERE id = ?",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound("project owner not found"))?;
    let role_str: String = row.get("role");
    let role = crate::auth::Role::parse(&role_str).unwrap_or(crate::auth::Role::User);
    if role != crate::auth::Role::Admin || row.get::<i64, _>("active") == 0 {
        return Err(AppError::Forbidden(
            "the project's owner is no longer an active administrator",
        ));
    }
    Ok(AuthUser {
        id: row.get("id"),
        username: row.get("username"),
        display_name: row.get("display_name"),
        role,
        quota_bytes: row.get("quota_bytes"),
        must_change_password: row.get::<i64, _>("must_change_password") != 0,
        session_id: String::new(),
        visit: None,
    })
}

pub async fn build_view(state: &AppState, project: SandboxProject) -> AppResult<ProjectView> {
    let on_server = crate::storage::server::server_path(&project.folder).is_some();
    let (detected, folder_error) = if on_server || project.from_git() || project.bare() {
        (None, None)
    } else {
        match resolve_project_dir(state, &project).await {
            Ok(dir) => {
                let pages = project.mode == "static";
                let detected = tokio::task::spawn_blocking(move || found::detected(&dir, pages))
                    .await
                    .map_err(|e| AppError::internal(e.to_string()))?;
                (Some(detected), None)
            }
            Err(error) => (None, Some(error.public_message())),
        }
    };
    let latest = deploy::releases(&state.db, &project.id)
        .await?
        .into_iter()
        .next();
    let live = match project.live_release {
        Some(number) => deploy::release(&state.db, &project.id, number).await?,
        None => None,
    };
    let staged = deploy::staged(&state.db, &project.id).await?;
    let base = domains::base_name(state, &project.slug).await;
    let opens = base.as_ref().filter(|base| base.opens());
    let base_url = opens.map(|base| format!("https://{}/", base.domain));
    let staging_url = staged.as_ref().map(|_| {
        opens
            .and_then(domains::BaseName::staging_url)
            .unwrap_or_else(|| format!("/api/studio/projects/{}/staging/", project.id))
    });
    // Also while the release before it is being ended: the next deploy can
    // start after that.
    let deploying = state.studio.is_busy(&project.id)
        || latest.as_ref().is_some_and(|one| one.state == "building");
    let status = if deploying {
        "deploying"
    } else if !project.deployed {
        match &latest {
            Some(one) if one.state == "failed" => "failed",
            _ => "new",
        }
    } else if project.stopped {
        "stopped"
    } else {
        match &live {
            Some(one) if one.mode == "server" => {
                match state.studio.port(&project.id, one.number).await {
                    Some(_) => "running",
                    None => "down",
                }
            }
            Some(_) => "running",
            None => "down",
        }
    };
    let pending = match &live {
        Some(one) if project.deployed => deploy::pending(state, &project, one.number),
        _ => false,
    };
    let env = deploy::own_env(state, &project).unwrap_or_default();
    let env_names = env.keys().cloned().collect();
    let shows_errors = match &live {
        Some(one) if project.deployed && one.mode == "server" => {
            let app = containers::release_dir(&state.config.data_dir, &project.id, one.number)
                .join("app");
            tokio::task::spawn_blocking(move || found::shows_errors(&env, &app))
                .await
                .unwrap_or_default()
        }
        _ => None,
    };
    let database = mysql::find(
        &state.db,
        live.as_ref()
            .filter(|_| project.deployed)
            .and_then(|one| one.database_id),
    )
    .await?;
    let next_database = mysql::wanted(&project).map(|(server, name)| mysql::Shown {
        server,
        name,
        user: None,
    });
    let package_name = |id: &str| {
        (!id.is_empty())
            .then(|| state.apps.get(id))
            .flatten()
            .map(|app| app.name.clone())
    };
    let files_from_name = package_name(&project.files_from);
    let made_by_name = package_name(&project.made_by);
    let run_by_name = package_name(&project.run_by);
    Ok(ProjectView {
        status,
        deploy_url: format!("/app/{}/", project.slug),
        preview_url: format!("/api/studio/projects/{}/preview/", project.id),
        detected,
        folder_error,
        latest,
        live,
        env_names,
        domains: domains::of_project(&state.db, &project.id).await?,
        on_server,
        staged,
        staging_url,
        base,
        base_url,
        pending,
        database: database.as_ref().map(mysql::Shown::from),
        next_database,
        shows_errors,
        files_from_name,
        made_by_name,
        run_by_name,
        project,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_health_check_path_is_a_path() {
        assert_eq!(clean_health_path("  ").unwrap(), "");
        assert_eq!(clean_health_path(" /health ").unwrap(), "/health");
        assert_eq!(clean_health_path("/up?db=1").unwrap(), "/up?db=1");
        for bad in [
            "health",
            "/a b",
            "//other.example.test",
            "/x\r\nHost: y",
            "/é",
        ] {
            assert!(clean_health_path(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn clean_slug_validates_and_normalizes() {
        assert_eq!(clean_slug("My Profile Site").unwrap(), "my-profile-site");
        assert_eq!(clean_slug("portfolio_2026").unwrap(), "portfolio-2026");
        assert!(clean_slug("api").is_err());
        assert!(clean_slug("a").is_err());
    }
}
