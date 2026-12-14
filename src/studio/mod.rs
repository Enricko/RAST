//! Web Apps (Sandbox Studio before): an administrator's web projects,
//! deployed from a folder into containers and served at `/app/<slug>`, or
//! packaged as RAST apps.
//!
//! * [`plan`]: how a project is built and started;
//! * [`deploy`]: releases, the switch to a new one, rollback, start and stop;
//! * [`containers`]: what the Docker worker does for them;
//! * [`domains`]: domains of their own, and the listener that answers them;
//! * [`serve`]: the pages and the way to an app's server.

pub mod cloudflare;
pub mod containers;
pub mod deploy;
pub mod domains;
pub mod git;
pub mod hooks;
pub mod mysql;
pub mod package;
pub mod plan;
pub mod previews;
pub mod project_file;
pub mod serve;

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};

use crate::{
    auth::AuthUser,
    db::now_ms,
    error::{AppError, AppResult},
    state::AppState,
    storage::Access,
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

#[derive(Debug, Clone, Serialize)]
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
    /// The deploy key's private half, encrypted.
    #[serde(skip)]
    pub git_key: String,
    /// What the repository's settings take as its deploy key.
    pub git_public_key: String,
    /// How often RAST looks for a new commit and deploys it; 0: never.
    pub poll_minutes: i64,
    /// What the repository's webhook signs its calls with, encrypted.
    #[serde(skip)]
    pub hook_secret: String,
    /// An app from a folder is deployed by itself when the folder changed.
    pub watch_folder: bool,
    /// `auto`: a deployment that passes its checks goes live; `manual`: it
    /// waits, staged, for Promote.
    pub promote: String,
    /// It has a MySQL database on its owner's server ([`mysql`]).
    pub mysql: bool,
    /// Its name, once it was made.
    pub mysql_database: String,
    /// The password of the app's MySQL user, encrypted.
    #[serde(skip)]
    pub mysql_password: String,
    /// An app from Git deploys each pull request of its branch as a preview.
    pub previews: bool,
    /// On a preview: the app it previews (empty otherwise), and the pull
    /// request's number.
    pub preview_of: String,
    pub preview_number: i64,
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
    /// For an app from Git: what its repository's webhook is set up with.
    pub hook_secret: Option<String>,
    /// The folder is a Server folder, outside every Home.
    pub on_server: bool,
    /// The deployment that waits for Promote.
    pub staged: Option<deploy::Release>,
    /// Its address: under the base domain, else RAST's own (owner only).
    pub staging_url: Option<String>,
    /// `https://<name>.<base domain>/`, once a base domain is chosen.
    pub base_url: Option<String>,
    /// The app's MySQL user, when it has a database.
    pub mysql_user: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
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
}

fn row_to_project(row: &sqlx::sqlite::SqliteRow) -> SandboxProject {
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
        git_key: row.get("git_key"),
        git_public_key: row.get("git_public_key"),
        poll_minutes: row.get("poll_minutes"),
        hook_secret: row.get("hook_secret"),
        watch_folder: row.get::<i64, _>("watch_folder") != 0,
        promote: row.get("promote"),
        mysql: row.get::<i64, _>("mysql") != 0,
        mysql_database: row.get("mysql_database"),
        mysql_password: row.get("mysql_password"),
        previews: row.get::<i64, _>("previews") != 0,
        preview_of: row.get("preview_of"),
        preview_number: row.get("preview_number"),
        visibility: row.get("visibility"),
        deployed: row.get::<i64, _>("deployed") != 0,
        deployed_at: row.get("deployed_at"),
        live_release: row
            .get::<Option<i64>, _>("live_release")
            .and_then(|n| u32::try_from(n).ok()),
        stopped: row.get::<i64, _>("stopped") != 0,
        env: row.get("env"),
        package_id: row.get("package_id"),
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
    // From a repository, or from a folder.
    let (folder, git_url, git_branch, git_key, git_public_key) =
        match input.git_url.as_deref().map(str::trim) {
            Some(url) if !url.is_empty() => {
                let url = git::clean_url(url)?;
                let branch = git::clean_branch(input.git_branch.as_deref().unwrap_or("main"))?;
                let (private, public) = git::new_key(&format!("rast-{slug}"))?;
                let private = state
                    .secrets
                    .encrypt_str(&private)
                    .map_err(|_| AppError::internal("cannot keep the deploy key"))?;
                (String::new(), url, branch, private, public)
            }
            _ => (
                project_folder(state, user, input.folder.trim()).await?,
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ),
        };
    let hook_secret = match git_url.is_empty() {
        true => String::new(),
        false => state
            .secrets
            .encrypt_str(&hooks::new_secret())
            .map_err(|_| AppError::internal("cannot keep the webhook secret"))?,
    };
    let mode = validate_mode(input.mode.as_deref().unwrap_or("auto"))?;
    let visibility = validate_visibility(input.visibility.as_deref().unwrap_or("public"))?;
    let build_command = clean_command(input.build_command.as_deref().unwrap_or(""))?;
    let command = clean_command(input.command.as_deref().unwrap_or(""))?;
    let public_dir = clean_rel_dir(input.public_dir.as_deref().unwrap_or(""))?;

    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    sqlx::query(
        "INSERT INTO sandbox_projects (id, owner_id, name, slug, folder, mode, build_command, command, public_dir, visibility, git_url, git_branch, git_key, git_public_key, hook_secret, deployed, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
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
    .bind(&git_key)
    .bind(&git_public_key)
    .bind(&hook_secret)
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
async fn project_folder(state: &AppState, user: &AuthUser, folder: &str) -> AppResult<String> {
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

/// A project's folder in Home or a shared folder.
pub async fn resolve_project_dir(state: &AppState, project: &SandboxProject) -> AppResult<PathBuf> {
    if project.from_git() {
        return Err(AppError::bad_request(
            "this app comes from a Git repository, not a folder",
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
    Ok(resolved.physical)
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
    }
}

async fn load_owner(pool: &SqlitePool, user_id: i64) -> AppResult<AuthUser> {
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
    })
}

pub async fn build_view(state: &AppState, project: SandboxProject) -> AppResult<ProjectView> {
    let on_server = crate::storage::server::server_path(&project.folder).is_some();
    let (detected, folder_error) = if on_server || project.from_git() {
        (None, None)
    } else {
        match resolve_project_dir(state, &project).await {
            Ok(dir) => {
                let pages = project.mode == "static";
                let plan = tokio::task::spawn_blocking(move || {
                    // As a deploy would: without the Dockerfile when rast.toml
                    // or Settings leave it out.
                    let left_out = project_file::read(&dir)
                        .ok()
                        .flatten()
                        .and_then(|file| file.dockerfile)
                        == Some(false);
                    plan::detect_with(&dir, !pages && !left_out)
                })
                .await
                .map_err(|e| AppError::internal(e.to_string()))?;
                let mode = if plan.is_server() { "server" } else { "static" };
                let detected = Detected {
                    kind: plan.kind,
                    mode,
                    build_command: plan.build,
                    command: plan.command,
                    public_dir: plan.public_dir,
                };
                (Some(detected), None)
            }
            Err(error) => (None, Some(error.to_string())),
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
    let base = domains::base_domain(&state.db)
        .await
        .map(|base| domains::base_urls(&base, &project.slug));
    let staging_url = staged.as_ref().map(|_| match &base {
        Some((_, staging)) => staging.clone(),
        None => format!("/api/studio/projects/{}/staging/", project.id),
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
    let env_names = deploy::env_of(state, &project)
        .map(|env| env.into_keys().collect())
        .unwrap_or_default();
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
        hook_secret: match project.hook_secret.as_str() {
            "" => None,
            kept => state.secrets.decrypt_string(kept).ok(),
        },
        on_server,
        staged,
        staging_url,
        base_url: base.map(|(live, _)| live),
        mysql_user: project.mysql.then(|| mysql::user_name(&project.id)),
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
