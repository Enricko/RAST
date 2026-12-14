//! Deploying a web app: copy its folder into a new release, build it, start
//! it next to the one people use, and switch over once it answers. A deploy
//! that fails leaves the live release as it is.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io,
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use serde_json::Value;
use sqlx::{Row, SqlitePool};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    time::Instant,
};

use super::{
    changed,
    containers::{self, Client, Listed, Request},
    get_project, load_owner, plan, resolve_project_dir, SandboxProject,
};
use crate::{
    auth::AuthUser,
    codeserver::Refused,
    db::now_ms,
    error::{AppError, AppResult},
    state::AppState,
    storage::{server as server_folders, transfer},
};

/// Releases kept behind the live one, for a rollback.
const KEPT_BEFORE: usize = 1;
/// Releases shown in the history.
const HISTORY: i64 = 30;
/// How long a new release gets to answer its first request.
const ANSWER_WITHIN: Duration = Duration::from_secs(90);
/// How long what runs is believed before Docker is asked again.
const FRESH: Duration = Duration::from_secs(5);
/// The most of a build's output that is shown.
const MAX_LOG: u64 = 256 * 1024;
/// The most files of one project.
const MAX_FILES: usize = 400_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub number: u32,
    /// `building`, `ready` or `failed`.
    pub state: String,
    pub kind: String,
    pub mode: String,
    pub command: String,
    pub public_dir: String,
    pub error: Option<String>,
    /// Its files are kept: it can be live again.
    pub files: bool,
    pub created_by: String,
    pub created_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Default)]
struct Running {
    asked: Option<Instant>,
    listed: Vec<Listed>,
}

/// What the web server knows of the running apps.
pub struct StudioManager {
    client: Client,
    running: Mutex<Running>,
    busy: Mutex<HashSet<String>>,
    /// What only this server answers a domain's check with.
    pub probe_answer: String,
    /// Whether the listener for domains runs.
    pub domains_listen: AtomicBool,
}

/// Held while a project is deployed, started or removed.
struct Busy {
    manager: Arc<StudioManager>,
    id: String,
}

impl Drop for Busy {
    fn drop(&mut self) {
        let mut busy = self.manager.busy.lock().unwrap_or_else(|e| e.into_inner());
        busy.remove(&self.id);
    }
}

impl StudioManager {
    pub fn new(worker_socket: &Path) -> Arc<Self> {
        Arc::new(Self {
            client: Client::new(worker_socket),
            running: Mutex::default(),
            busy: Mutex::default(),
            probe_answer: uuid::Uuid::new_v4().simple().to_string(),
            domains_listen: AtomicBool::new(false),
        })
    }

    pub fn is_busy(&self, id: &str) -> bool {
        let busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        busy.contains(id)
    }

    fn hold(self: &Arc<Self>, id: &str) -> AppResult<Busy> {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        if !busy.insert(id.to_string()) {
            return Err(AppError::conflict(
                "this app is being deployed or changed; wait until that is done",
            ));
        }
        Ok(Busy {
            manager: self.clone(),
            id: id.to_string(),
        })
    }

    /// The containers as Docker listed them at most `FRESH` ago (`now`: ask).
    async fn listed(&self, now: bool) -> Vec<Listed> {
        {
            let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
            if !now && running.asked.is_some_and(|at| at.elapsed() < FRESH) {
                return running.listed.clone();
            }
        }
        let answer = self.client.list().await;
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        running.asked = Some(Instant::now());
        match answer {
            Ok(listed) => running.listed = listed,
            // No Docker: nothing runs. A worker that is restarting: the apps
            // go on, so what was known stays.
            Err(refused) if refused.code == "off" && running.listed.is_empty() => {}
            Err(error) => tracing::debug!(%error, "cannot list the web apps"),
        }
        running.listed.clone()
    }

    fn forget(&self) {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        running.asked = None;
    }

    /// The port of the release when it runs.
    pub async fn port(&self, id: &str, release: u32) -> Option<u16> {
        let find = |listed: Vec<Listed>| {
            listed
                .into_iter()
                .find(|one| one.app == id && one.release == release && one.running)
                .and_then(|one| one.port)
        };
        find(self.listed(false).await)
    }

    /// The port after a connection to the known one failed: Docker gives a
    /// container another one when the server restarts.
    pub async fn port_again(&self, id: &str, release: u32) -> Option<u16> {
        self.forget();
        self.port(id, release).await
    }

    pub async fn logs(&self, id: &str, release: u32, lines: u32) -> Vec<String> {
        let request = Request::Logs {
            app: id.to_string(),
            release,
            lines,
        };
        match self.client.call(&request).await {
            Ok(value) => serde_json::from_value(value["lines"].clone()).unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    /// Stop the app's containers; its files stay.
    pub async fn stop(&self, id: &str) -> Result<(), Refused> {
        let known = self.listed(true).await.iter().any(|one| one.app == id);
        let result = if known {
            let request = Request::Stop {
                app: id.to_string(),
                release: None,
            };
            self.client.call(&request).await.map(|_| ())
        } else {
            Ok(())
        };
        self.forget();
        result
    }
}

fn refused(error: Refused) -> AppError {
    match error.code.as_str() {
        "invalid" => AppError::bad_request(error.message),
        _ => AppError::conflict(error.message),
    }
}

// ---------------------------------------------------------------- releases

fn row_to_release(row: &sqlx::sqlite::SqliteRow) -> Release {
    Release {
        number: row.get::<i64, _>("number") as u32,
        state: row.get("state"),
        kind: row.get("kind"),
        mode: row.get("mode"),
        command: row.get("command"),
        public_dir: row.get("public_dir"),
        error: row.get("error"),
        files: row.get::<i64, _>("files") != 0,
        created_by: row.get("created_by"),
        created_at: row.get("created_at"),
        finished_at: row.get("finished_at"),
    }
}

pub async fn releases(pool: &SqlitePool, id: &str) -> AppResult<Vec<Release>> {
    let rows = sqlx::query(
        "SELECT * FROM web_app_releases WHERE project_id = ? ORDER BY number DESC LIMIT ?",
    )
    .bind(id)
    .bind(HISTORY)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(row_to_release).collect())
}

pub async fn release(pool: &SqlitePool, id: &str, number: u32) -> AppResult<Option<Release>> {
    let row = sqlx::query("SELECT * FROM web_app_releases WHERE project_id = ? AND number = ?")
        .bind(id)
        .bind(number)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(row_to_release))
}

pub fn env_of(state: &AppState, project: &SandboxProject) -> AppResult<BTreeMap<String, String>> {
    if project.env.is_empty() {
        return Ok(BTreeMap::new());
    }
    let text = state
        .secrets
        .decrypt_string(&project.env)
        .map_err(|_| AppError::internal("cannot read the app's variables"))?;
    serde_json::from_str(&text).map_err(|e| AppError::internal(e.to_string()))
}

/// A release's build output so far. The folder is named by what the database
/// has, not by what was asked for.
pub async fn build_log(state: &AppState, id: &str, number: u32) -> AppResult<String> {
    let release = release(&state.db, id, number)
        .await?
        .ok_or(AppError::NotFound("this app has no such release"))?;
    let path =
        containers::release_dir(&state.config.data_dir, id, release.number).join("build.log");
    Ok(
        tokio::task::spawn_blocking(move || read_tail(&path).unwrap_or_default())
            .await
            .unwrap_or_default(),
    )
}

fn read_tail(path: &Path) -> io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    // The build could have put a link in the log's place.
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Ok(String::new());
    }
    file.seek(SeekFrom::Start(meta.len().saturating_sub(MAX_LOG)))?;
    let mut bytes = Vec::new();
    file.take(MAX_LOG).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

// ---------------------------------------------------------------- deploy

/// Start a deploy; it goes on by itself. The answer is the new release's
/// number and the task that ends with the deploy.
pub async fn begin(
    state: &AppState,
    user: &AuthUser,
    project: &SandboxProject,
) -> AppResult<(u32, tokio::task::JoinHandle<()>)> {
    let busy = state.studio.hold(&project.id)?;
    // Its folder is there (a missing one is said at once, not in a log).
    if server_folders::server_path(&project.folder).is_none() {
        resolve_project_dir(state, project).await?;
    }
    let number: i64 = sqlx::query_scalar(
        "INSERT INTO web_app_releases (project_id, number, state, created_by, created_at)
         SELECT ?1, COALESCE(MAX(number), 0) + 1, 'building', ?2, ?3
         FROM web_app_releases WHERE project_id = ?1
         RETURNING number",
    )
    .bind(&project.id)
    .bind(&user.username)
    .bind(now_ms())
    .fetch_one(&state.db)
    .await?;
    let number = u32::try_from(number).map_err(|_| AppError::internal("too many releases"))?;
    changed(state, project, "deploying");
    let (state, project) = (state.clone(), project.clone());
    let task = tokio::spawn(async move {
        let result = deploy(&state, &project, number).await;
        if let Err(error) = &result {
            tracing::warn!(project = %project.id, release = number, %error, "a web app's deploy failed");
            fail(&state, &project, number, error).await;
        }
        prune(&state, &project.id).await;
        // Windows that hear of it find the app ready for the next deploy.
        drop(busy);
        changed(
            &state,
            &project,
            if result.is_ok() { "deployed" } else { "failed" },
        );
    });
    Ok((number, task))
}

async fn fail(state: &AppState, project: &SandboxProject, number: u32, error: &str) {
    let request = Request::Stop {
        app: project.id.clone(),
        release: Some(number),
    };
    let _ = state.studio.client.call(&request).await;
    state.studio.forget();
    let _ = sqlx::query(
        "UPDATE web_app_releases SET state = 'failed', error = ?, finished_at = ?
         WHERE project_id = ? AND number = ?",
    )
    .bind(error)
    .bind(now_ms())
    .bind(&project.id)
    .bind(number)
    .execute(&state.db)
    .await;
}

async fn deploy(state: &AppState, project: &SandboxProject, number: u32) -> Result<(), String> {
    let text = |error: AppError| error.to_string();
    let base = containers::app_dir(&state.config.data_dir, &project.id);
    let folder = containers::release_dir(&state.config.data_dir, &project.id, number);
    let app = folder.join("app");
    let make = || -> io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        for dir in [&folder, &base.join("data"), &base.join("cache")] {
            // The Docker worker (RAST's group) looks at them, no one else.
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o750)
                .create(dir)?;
        }
        Ok(())
    };
    make().map_err(|e| format!("cannot make the release's folder: {e}"))?;
    copy_project(state, project, &app).await?;

    let looked = app.clone();
    let mut plan = tokio::task::spawn_blocking(move || plan::detect(&looked))
        .await
        .map_err(|e| e.to_string())?;
    if !project.build_command.is_empty() {
        plan.build = project.build_command.clone();
    }
    if !project.command.is_empty() {
        plan.command = project.command.clone();
    }
    if !project.public_dir.is_empty() {
        plan.public_dir = project.public_dir.clone();
    }
    match project.mode.as_str() {
        "static" => plan.command.clear(),
        "server" if plan.command.is_empty() => {
            return Err(
                "RAST does not know how to start this app: set a start command in Settings".into(),
            )
        }
        _ => {}
    }
    let env = env_of(state, project).map_err(text)?;
    let limits = crate::resources::for_role(&state.db, crate::auth::Role::Admin).await;
    save_plan(state, project, number, &plan)
        .await
        .map_err(text)?;
    changed(state, project, "building");

    if !plan.build.is_empty() {
        let request = Request::Build {
            app: project.id.clone(),
            release: number,
            command: plan.build.clone(),
            env: env.clone(),
            limits,
        };
        let built = state
            .studio
            .client
            .call(&request)
            .await
            .map_err(|refused| refused.message)?;
        if built["success"] != Value::Bool(true) {
            let why = built["error"].as_str().unwrap_or_default().trim();
            let log = build_log(state, &project.id, number)
                .await
                .unwrap_or_default();
            return Err(if let Some(missing) = missing_tool(&log) {
                missing
            } else if why.is_empty() {
                "the build failed; its log says why".into()
            } else {
                format!("the build failed: {why}")
            });
        }
    }

    if plan.is_server() {
        let request = Request::Run {
            app: project.id.clone(),
            release: number,
            command: plan.command.clone(),
            env,
            limits,
        };
        start_and_check(state, &project.id, number, &request).await?;
    } else {
        let looked = app.clone();
        let chosen = plan.public_dir.clone();
        let public = tokio::task::spawn_blocking(move || public_dir(&looked, &chosen))
            .await
            .map_err(|e| e.to_string())??;
        plan.public_dir = public;
        save_plan(state, project, number, &plan)
            .await
            .map_err(text)?;
    }
    go_live(state, &project.id, number, plan.is_server()).await
}

/// What to install when a command the app needs is not there.
fn missing_tool(log: &str) -> Option<String> {
    let tool = log.lines().rev().take(20).find_map(|line| {
        line.strip_suffix(": command not found")?
            .rsplit([' ', ':'])
            .next()
    })?;
    let name = match tool {
        "cargo" | "rustc" => "Rust",
        "node" | "npm" | "npx" | "corepack" => "Node.js",
        "php" => "PHP",
        "go" => "Go",
        "python3" | "pip3" => "Python",
        _ => return None,
    };
    Some(format!(
        "this app needs {name}: install it in App Center, then deploy again"
    ))
}

async fn save_plan(
    state: &AppState,
    project: &SandboxProject,
    number: u32,
    plan: &plan::Plan,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE web_app_releases SET kind = ?, mode = ?, command = ?, public_dir = ?
         WHERE project_id = ? AND number = ?",
    )
    .bind(&plan.kind)
    .bind(if plan.is_server() { "server" } else { "static" })
    .bind(&plan.command)
    .bind(&plan.public_dir)
    .bind(&project.id)
    .bind(number)
    .execute(&state.db)
    .await?;
    Ok(())
}

/// The folder with a release's pages: the chosen one, or where the build put
/// them.
fn public_dir(app: &Path, chosen: &str) -> Result<String, String> {
    let dir = match chosen {
        "" if app.join("index.html").is_file() && !app.join("package.json").is_file() => "",
        "" => plan::built_dir(app)
            .or_else(|| app.join("index.html").is_file().then_some(""))
            .ok_or("RAST found neither a server to start nor an index.html; set a start command, or the folder with the pages, in Settings")?,
        chosen => chosen,
    };
    let inside = |path: PathBuf| {
        let app = std::fs::canonicalize(app).ok()?;
        std::fs::canonicalize(path)
            .ok()
            .filter(|real| real.starts_with(&app))
    };
    match inside(app.join(dir).join("index.html")) {
        Some(page) if page.is_file() => Ok(dir.to_string()),
        _ => Err(format!(
            "there is no index.html in {}",
            if dir.is_empty() { "the project" } else { dir }
        )),
    }
}

/// Start a release's container and wait for its first answer. The live one
/// goes on meanwhile.
async fn start_and_check(
    state: &AppState,
    id: &str,
    number: u32,
    request: &Request,
) -> Result<(), String> {
    let studio = &state.studio;
    let started = studio
        .client
        .call(request)
        .await
        .map_err(|refused| refused.message)?;
    studio.forget();
    let port = started["port"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok());
    let since = Instant::now();
    let why = loop {
        if let Some(port) = port {
            if answers(port).await {
                return Ok(());
            }
        }
        let runs = studio
            .client
            .list()
            .await
            .map_err(|refused| refused.message)?
            .iter()
            .any(|one| one.app == id && one.release == number && one.running);
        if !runs {
            break "the app stopped right after it started".to_string();
        }
        if since.elapsed() > ANSWER_WITHIN {
            break format!(
                "the app did not answer within {} seconds; it must listen on 0.0.0.0 and port $PORT ({})",
                ANSWER_WITHIN.as_secs(),
                containers::APP_PORT
            );
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let last = studio.logs(id, number, 15).await.join("\n");
    Err(if last.trim().is_empty() {
        why
    } else {
        format!("{why}. It printed:\n{last}")
    })
}

/// Whether something speaks HTTP on the port (any answer counts: a sign-in
/// page or a 404 is an app that works).
async fn answers(port: u16) -> bool {
    let ask = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        stream
            .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\nUser-Agent: RAST\r\nConnection: close\r\n\r\n")
            .await
            .ok()?;
        let mut start = [0u8; 5];
        stream.read_exact(&mut start).await.ok()?;
        (&start == b"HTTP/").then_some(())
    };
    tokio::time::timeout(Duration::from_secs(10), ask)
        .await
        .ok()
        .flatten()
        .is_some()
}

/// The release is what people get from now on; the one before it stops.
async fn go_live(state: &AppState, id: &str, number: u32, server: bool) -> Result<(), String> {
    // Deleted, or its owner lost the right to run it, while it was built.
    let current = get_project(&state.db, id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the app was deleted meanwhile")?;
    load_owner(&state.db, current.owner_id)
        .await
        .map_err(|e| e.to_string())?;
    let now = now_ms();
    let switch = async {
        let mut tx = state.db.begin().await?;
        sqlx::query(
            "UPDATE web_app_releases SET state = 'ready', error = NULL,
                    finished_at = COALESCE(finished_at, ?)
             WHERE project_id = ? AND number = ?",
        )
        .bind(now)
        .bind(id)
        .bind(number)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE sandbox_projects SET live_release = ?, deployed = 1, stopped = 0,
                    deployed_at = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(number)
        .bind(now)
        .bind(now)
        .bind(id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    };
    switch.await.map_err(|e: sqlx::Error| e.to_string())?;
    state.studio.forget();
    let settled = if server {
        let request = Request::Keep {
            app: id.to_string(),
            release: number,
        };
        state.studio.client.call(&request).await.map(|_| ())
    } else {
        state.studio.stop(id).await
    };
    state.studio.forget();
    if let Err(error) = settled {
        // People get the new release; only the old one's container is left.
        tracing::warn!(project = id, release = number, %error, "could not settle a web app's containers");
    }
    Ok(())
}

/// Forget the files of releases that cannot be needed again: all but the
/// live one, the one before it, and the last that failed (its build log).
async fn prune(state: &AppState, id: &str) {
    let (Ok(Some(project)), Ok(all)) = (
        get_project(&state.db, id).await,
        releases(&state.db, id).await,
    ) else {
        return;
    };
    let live = project.live_release;
    let before: HashSet<u32> = all
        .iter()
        .filter(|one| one.state == "ready" && one.files && Some(one.number) != live)
        .take(KEPT_BEFORE)
        .map(|one| one.number)
        .collect();
    let newest = all.first().map(|one| one.number);
    for one in &all {
        let keep = Some(one.number) == live
            || before.contains(&one.number)
            || one.state == "building"
            || !one.files;
        if keep {
            continue;
        }
        let folder = containers::release_dir(&state.config.data_dir, id, one.number);
        // The newest failure keeps its log, not its files.
        let gone = if Some(one.number) == newest {
            folder.join("app")
        } else {
            folder
        };
        if let Err(error) = remove_tree(gone).await {
            tracing::warn!(project = id, release = one.number, %error, "cannot remove an old release");
            continue;
        }
        if Some(one.number) != newest {
            let _ = sqlx::query(
                "UPDATE web_app_releases SET files = 0 WHERE project_id = ? AND number = ?",
            )
            .bind(id)
            .bind(one.number)
            .execute(&state.db)
            .await;
        }
    }
}

async fn remove_tree(path: PathBuf) -> io::Result<()> {
    tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    })
    .await
    .unwrap_or_else(|e| Err(io::Error::other(e)))
}

// ---------------------------------------------------------------- start, stop

/// Make a kept release live (again): a rollback, or a start after a stop.
pub async fn activate(state: &AppState, project: &SandboxProject, number: u32) -> AppResult<()> {
    let busy = state.studio.hold(&project.id)?;
    let release = release(&state.db, &project.id, number)
        .await?
        .ok_or(AppError::NotFound("this app has no such release"))?;
    if release.state != "ready" || !release.files {
        return Err(AppError::conflict(
            "this release's files are no longer kept; deploy the project again",
        ));
    }
    let server = release.mode == "server";
    if server && state.studio.port_again(&project.id, number).await.is_none() {
        let request = Request::Run {
            app: project.id.clone(),
            release: number,
            command: release.command,
            env: env_of(state, project)?,
            limits: crate::resources::for_role(&state.db, crate::auth::Role::Admin).await,
        };
        if let Err(why) = start_and_check(state, &project.id, number, &request).await {
            let request = Request::Stop {
                app: project.id.clone(),
                release: Some(number),
            };
            let _ = state.studio.client.call(&request).await;
            state.studio.forget();
            return Err(AppError::conflict(why));
        }
    }
    go_live(state, &project.id, number, server)
        .await
        .map_err(AppError::conflict)?;
    drop(busy);
    changed(state, project, "started");
    Ok(())
}

/// Stop the deployed app; `/app/<name>` says so until it is started again.
pub async fn stop(state: &AppState, project: &SandboxProject) -> AppResult<()> {
    let busy = state.studio.hold(&project.id)?;
    sqlx::query("UPDATE sandbox_projects SET stopped = 1, updated_at = ? WHERE id = ?")
        .bind(now_ms())
        .bind(&project.id)
        .execute(&state.db)
        .await?;
    let stopped = state.studio.stop(&project.id).await;
    drop(busy);
    changed(state, project, "stopped");
    stopped.map_err(refused)
}

/// Remove the project: its containers, its releases and its data folder. The
/// project folder itself stays.
pub async fn remove(state: &AppState, project: &SandboxProject) -> AppResult<()> {
    let _busy = state.studio.hold(&project.id)?;
    state.studio.stop(&project.id).await.map_err(refused)?;
    sqlx::query("DELETE FROM sandbox_projects WHERE id = ?")
        .bind(&project.id)
        .execute(&state.db)
        .await?;
    let folder = containers::app_dir(&state.config.data_dir, &project.id);
    if let Err(error) = remove_tree(folder).await {
        tracing::warn!(project = %project.id, %error, "cannot remove a deleted web app's files");
    }
    changed(state, project, "deleted");
    Ok(())
}

/// After RAST starts: deploys it was in the middle of are over.
pub async fn recover(state: &AppState) {
    let ended = sqlx::query(
        "UPDATE web_app_releases SET state = 'failed', finished_at = ?,
                error = 'RAST restarted during this deploy; deploy again'
         WHERE state = 'building'",
    )
    .bind(now_ms())
    .execute(&state.db)
    .await;
    if let Err(error) = ended {
        tracing::warn!(%error, "cannot end interrupted deploys");
    }
    let live: HashMap<String, Option<i64>> = match sqlx::query_as::<_, (String, Option<i64>)>(
        "SELECT id, CASE WHEN deployed = 1 AND stopped = 0 THEN live_release END
         FROM sandbox_projects",
    )
    .fetch_all(&state.db)
    .await
    {
        Ok(rows) => rows.into_iter().collect(),
        Err(_) => return,
    };
    for one in state.studio.listed(true).await {
        let wanted = live.get(&one.app).copied().flatten();
        if wanted != Some(i64::from(one.release)) && !state.studio.is_busy(&one.app) {
            let request = Request::Stop {
                app: one.app.clone(),
                release: Some(one.release),
            };
            let _ = state.studio.client.call(&request).await;
        }
    }
    state.studio.forget();
}

// ---------------------------------------------------------------- copying

async fn copy_project(state: &AppState, project: &SandboxProject, to: &Path) -> Result<(), String> {
    let owner = load_owner(&state.db, project.owner_id)
        .await
        .map_err(|e| e.to_string())?;
    if let Some(from) = server_folders::server_path(&project.folder) {
        if !server_folders::allowed(&state.db, &owner)
            .await
            .map_err(|e| e.to_string())?
        {
            return Err("the project's owner may not use Server folders".into());
        }
        // Root's folders: the root helper hands RAST a copy of its own.
        server_folders::copy_for_rast(&owner, &from, to)
            .await
            .map_err(|e| e.to_string())?;
        let to = to.to_path_buf();
        return tokio::task::spawn_blocking(move || drop_rebuilt(&to))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("cannot prepare the copy: {e}"));
    }
    let from = resolve_project_dir(state, project)
        .await
        .map_err(|e| e.to_string())?;
    let to = to.to_path_buf();
    tokio::task::spawn_blocking(move || copy_tree(&from, &to))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("cannot copy the project: {e}"))
}

/// Folders a deploy makes anew, or that are not part of the app.
fn left_behind(root: &Path, relative: &Path) -> bool {
    let name = relative.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let top = relative.components().count() == 1;
    match name {
        ".git" | "__pycache__" => true,
        "node_modules" => top && root.join("package.json").is_file(),
        ".venv" | "venv" => top,
        "vendor" => top && root.join("composer.json").is_file(),
        _ => false,
    }
}

fn drop_rebuilt(root: &Path) -> io::Result<()> {
    let mut gone = Vec::new();
    let mut walk = walkdir::WalkDir::new(root).min_depth(1).into_iter();
    while let Some(entry) = walk.next() {
        let entry = entry?;
        let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
        if entry.file_type().is_dir() && left_behind(root, relative) {
            gone.push(entry.path().to_path_buf());
            walk.skip_current_dir();
        }
    }
    gone.iter().try_for_each(std::fs::remove_dir_all)
}

/// Copy a project: files and folders, and links that stay inside it.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::create_dir(to)?;
    let mut count = 0usize;
    let mut walk = walkdir::WalkDir::new(from)
        .min_depth(1)
        .follow_links(false)
        .into_iter();
    while let Some(entry) = walk.next() {
        let entry = entry?;
        let relative = entry
            .path()
            .strip_prefix(from)
            .map_err(io::Error::other)?
            .to_path_buf();
        let kind = entry.file_type();
        if kind.is_dir() && left_behind(from, &relative) {
            walk.skip_current_dir();
            continue;
        }
        count += 1;
        if count > MAX_FILES {
            return Err(io::Error::other(format!(
                "it has more than {MAX_FILES} files"
            )));
        }
        let target = to.join(&relative);
        if kind.is_dir() {
            std::fs::create_dir(&target)?;
        } else if kind.is_symlink() {
            let link = std::fs::read_link(entry.path())?;
            if stays_inside(&relative, &link) {
                std::os::unix::fs::symlink(link, &target)?;
            }
        } else if kind.is_file() {
            copy_file(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Whether a relative link at `at` leads to a place in the same tree.
fn stays_inside(at: &Path, link: &Path) -> bool {
    let mut depth = at.components().count() as i64 - 1;
    for part in link.components() {
        match part {
            Component::Normal(_) => depth += 1,
            Component::CurDir => {}
            Component::ParentDir => depth -= 1,
            _ => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

/// Copy one file without following a link put in its place meanwhile.
fn copy_file(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut source = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(from)?;
    let meta = source.metadata()?;
    if !meta.is_file() {
        return Ok(());
    }
    let mode = if meta.permissions().mode() & 0o100 != 0 {
        0o750
    } else {
        0o640
    };
    let mut target = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(to)?;
    io::copy(&mut source, &mut target)?;
    Ok(())
}

/// The bytes an app's releases and data use.
pub async fn disk_used(state: &AppState, id: &str) -> u64 {
    let folder = containers::app_dir(&state.config.data_dir, id);
    transfer::tree_size(&folder).await.unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_keeps_the_project_and_nothing_from_outside() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("site");
        for sub in [".git", "node_modules/x", "src/node_modules", "src/deep"] {
            std::fs::create_dir_all(from.join(sub)).unwrap();
        }
        std::fs::write(from.join("package.json"), "{}").unwrap();
        std::fs::write(from.join(".env"), "A=1").unwrap();
        std::fs::write(from.join("src/deep/a.js"), "a").unwrap();
        std::fs::write(dir.path().join("secret"), "s").unwrap();
        let link = |target: &str, name: &str| {
            std::os::unix::fs::symlink(target, from.join(name)).unwrap();
        };
        link("src/deep/a.js", "inside");
        link("../secret", "outside");
        link("/etc/passwd", "absolute");
        link("../../secret", "src/up");

        let to = dir.path().join("copy");
        copy_tree(&from, &to).unwrap();
        assert!(to.join("package.json").is_file() && to.join(".env").is_file());
        assert_eq!(std::fs::read_to_string(to.join("inside")).unwrap(), "a");
        for gone in [".git", "node_modules", "outside", "absolute", "src/up"] {
            assert!(
                std::fs::symlink_metadata(to.join(gone)).is_err(),
                "{gone} was copied"
            );
        }
        assert!(to.join("src/node_modules").is_dir());
    }

    #[test]
    fn the_pages_are_found_inside_the_release_only() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("app");
        std::fs::create_dir_all(app.join("dist")).unwrap();
        assert!(public_dir(&app, "").is_err());
        std::fs::write(app.join("dist/index.html"), "built").unwrap();
        std::fs::write(app.join("package.json"), "{}").unwrap();
        std::fs::write(app.join("index.html"), "source").unwrap();
        assert_eq!(public_dir(&app, "").unwrap(), "dist");
        assert!(public_dir(&app, "www").is_err());
        std::fs::write(dir.path().join("index.html"), "outside").unwrap();
        std::os::unix::fs::symlink(dir.path(), app.join("www")).unwrap();
        assert!(public_dir(&app, "www").is_err());
    }

    #[test]
    fn a_missing_language_is_named() {
        let said = missing_tool("> build\n/bin/bash: line 3: cargo: command not found\n");
        assert!(said.unwrap().contains("Rust"));
        assert!(missing_tool("bash: frobnicate: command not found").is_none());
        assert!(missing_tool("error: expected item").is_none());
    }
}
