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

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Notify,
    time::Instant,
};

use super::{
    changed,
    containers::{self, Client, Listed, Program, Request},
    dotenv, get_project,
    images::{other_port, Listening},
    load_owner,
    mysql::Database,
    plan, project_file, resolve_project, resolve_project_dir, SandboxProject,
};
use crate::{
    auth::AuthUser,
    codeserver::Refused,
    db::now_ms,
    error::{AppError, AppResult},
    state::AppState,
    storage::{
        open_folder::{through_a_link, OpenFolder},
        server as server_folders, transfer,
    },
};

/// Releases kept behind the live one, for a rollback.
const KEPT_BEFORE: usize = 1;
/// Releases shown in the history.
const HISTORY: i64 = 30;
/// How long a new release gets to answer its first request.
const ANSWER_WITHIN: Duration = Duration::from_secs(90);
/// With a health check path: the answers in a row that make a release
/// healthy.
const HEALTHY_IN_A_ROW: u32 = 3;
/// How long a new release is watched once people get it; the one before
/// it keeps running meanwhile, for a quick way back.
const WATCH: Duration = Duration::from_secs(120);
const WATCH_STEP: Duration = Duration::from_secs(10);
/// Checks in a row that a watched release fails before RAST goes back.
const WATCH_MISSES: u32 = 3;
/// Copies of `/data` kept from before a release's `before_live` command.
const KEPT_SNAPSHOTS: usize = 2;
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
    /// `building`, `ready`, `staged` (passed its checks, waits for
    /// Promote) or `failed`.
    pub state: String,
    /// Where the deploy is, or where it stopped: `copy`, `build`, `test`,
    /// `start`, `check`, `watch` or `live`; empty for older releases.
    pub stage: String,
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
    /// The commit it was made from, for apps from Git.
    pub commit: String,
    /// What it runs in ([`plan::Plan::image`]).
    pub image: String,
    #[serde(skip_serializing_if = "Serving::is_usual")]
    pub serving: Serving,
    /// The database it was deployed with ([`super::mysql::find`]).
    #[serde(skip)]
    pub database_id: Option<i64>,
}

/// What a release with a server is besides the pages it answers with itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Serving {
    /// It works in the background: it has no pages, and only has to run.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub background: bool,
    /// The folder of its files with pages that go before the server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pages: Option<String>,
    /// What the server answers whatever those pages have: `/api`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Those of them that the server does not know of: `/api/users` is its
    /// `/users`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<String>,
}

impl Serving {
    fn is_usual(&self) -> bool {
        *self == Self::default()
    }

    /// As the database keeps it.
    pub fn kept(&self) -> String {
        match self.is_usual() {
            true => String::new(),
            false => serde_json::to_string(self).unwrap_or_default(),
        }
    }

    /// Whether `path` is the server's, whatever the pages have.
    pub fn is_the_servers(&self, path: &str) -> bool {
        self.paths.iter().any(|own| below(path, own).is_some())
    }

    /// `path` as the server knows it, and what was taken off its front.
    pub fn for_the_server<'a>(&'a self, path: &'a str) -> (&'a str, &'a str) {
        let fronts = self.without.iter().map(String::as_str);
        let fits = fronts.filter_map(|front| Some((below(path, front)?, front)));
        match fits.max_by_key(|(_, front)| front.len()) {
            Some(("", front)) => ("/", front),
            Some(found) => found,
            None => (path, ""),
        }
    }
}

/// What is left of a path behind `front`, when it is that or below it.
fn below<'a>(path: &'a str, front: &str) -> Option<&'a str> {
    let rest = path.strip_prefix(front)?;
    (rest.is_empty() || rest.starts_with('/')).then_some(rest)
}

#[derive(Default)]
struct Running {
    asked: Option<Instant>,
    listed: Vec<Listed>,
}

/// What an app package hands over to a release that waits for it
/// ([`SandboxProject::files_from`]).
#[derive(Debug)]
pub enum Handed {
    /// The files are in the release's folder ([`HANDOVER_FILE`]), at this
    /// commit.
    Files { commit: String },
    /// The package could not get them: what it says.
    Refused(String),
}

/// A release that waits for an app package's files.
struct Waiting {
    package: String,
    since: i64,
    /// The release's folder, where the files go: the deploy's own, never
    /// one a request names.
    folder: PathBuf,
    answer: Option<tokio::sync::oneshot::Sender<Handed>>,
}

/// What the web server knows of the running apps.
pub struct StudioManager {
    pub(crate) client: Client,
    running: Mutex<Running>,
    busy: Mutex<HashSet<String>>,
    /// Releases waiting for an app package's files, by app and number.
    handovers: Mutex<HashMap<(String, u32), Waiting>>,
    /// The builds that can be stopped, by app and number.
    stops: Mutex<HashMap<(String, u32), Arc<Notify>>>,
    /// What only this server answers a domain's check with.
    pub probe_answer: String,
    /// Whether the listener for domains runs.
    pub domains_listen: AtomicBool,
    /// The Cloudflare Tunnel on this server.
    pub tunnel: super::tunnel::Watch,
    pub zones: super::domains::Zones,
}

/// Held while a project is deployed, started or removed.
pub(crate) struct Busy {
    manager: Arc<StudioManager>,
    id: String,
}

impl Drop for Busy {
    fn drop(&mut self) {
        let mut busy = self.manager.busy.lock().unwrap_or_else(|e| e.into_inner());
        busy.remove(&self.id);
    }
}

/// A build that can be stopped for as long as this is kept.
pub(crate) struct Stoppable {
    manager: Arc<StudioManager>,
    key: (String, u32),
    asked: Arc<Notify>,
}

impl Stoppable {
    /// Until somebody asks to stop it ([`StudioManager::stop_build`]).
    pub(crate) async fn asked(&self) {
        self.asked.notified().await;
    }
}

impl Drop for Stoppable {
    fn drop(&mut self) {
        let mut stops = self.manager.stops.lock().unwrap_or_else(|e| e.into_inner());
        stops.remove(&self.key);
    }
}

impl StudioManager {
    /// The build of this release can be stopped from now on.
    pub(crate) fn stoppable(self: &Arc<Self>, id: &str, number: u32) -> Stoppable {
        let (key, asked) = ((id.to_string(), number), Arc::new(Notify::new()));
        let mut stops = self.stops.lock().unwrap_or_else(|e| e.into_inner());
        stops.insert(key.clone(), asked.clone());
        drop(stops);
        Stoppable {
            manager: self.clone(),
            key,
            asked,
        }
    }

    /// Stop this release's build; `false` when none runs that can be.
    pub(crate) fn stop_build(&self, id: &str, number: u32) -> bool {
        let stops = self.stops.lock().unwrap_or_else(|e| e.into_inner());
        let build = stops.get(&(id.to_string(), number));
        build.inspect(|build| build.notify_one()).is_some()
    }

    pub fn new(worker_socket: &Path, probe_answer: String) -> Arc<Self> {
        Arc::new(Self {
            client: Client::new(worker_socket),
            running: Mutex::default(),
            busy: Mutex::default(),
            handovers: Mutex::default(),
            stops: Mutex::default(),
            probe_answer,
            domains_listen: AtomicBool::new(false),
            tunnel: super::tunnel::Watch::default(),
            zones: super::domains::Zones::default(),
        })
    }

    /// Wait for the package's files for this release, in its `folder`.
    fn wait_for_files(
        &self,
        id: &str,
        number: u32,
        package: &str,
        folder: &Path,
    ) -> tokio::sync::oneshot::Receiver<Handed> {
        let (answer, receive) = tokio::sync::oneshot::channel();
        let mut waiting = self.handovers.lock().unwrap_or_else(|e| e.into_inner());
        waiting.insert(
            (id.to_string(), number),
            Waiting {
                package: package.to_string(),
                since: now_ms(),
                folder: folder.to_path_buf(),
                answer: Some(answer),
            },
        );
        receive
    }

    fn done_waiting(&self, id: &str, number: u32) {
        let mut waiting = self.handovers.lock().unwrap_or_else(|e| e.into_inner());
        waiting.remove(&(id.to_string(), number));
    }

    /// The releases that wait for this app package's files, oldest first:
    /// the app, the release's number and since when.
    pub fn waiting_for(&self, package: &str) -> Vec<(String, u32, i64)> {
        let waiting = self.handovers.lock().unwrap_or_else(|e| e.into_inner());
        let mut list: Vec<(String, u32, i64)> = waiting
            .iter()
            .filter(|(_, one)| one.package == package && one.answer.is_some())
            .map(|((id, number), one)| (id.clone(), *number, one.since))
            .collect();
        list.sort_by_key(|(_, number, since)| (*since, *number));
        list
    }

    /// The folder of this release, while it waits for this package's files.
    pub fn waits_for(&self, id: &str, number: u32, package: &str) -> Option<PathBuf> {
        let waiting = self.handovers.lock().unwrap_or_else(|e| e.into_inner());
        waiting
            .get(&(id.to_string(), number))
            .filter(|one| one.package == package && one.answer.is_some())
            .map(|one| one.folder.clone())
    }

    /// The way to answer a release that waits for this package's files;
    /// `None` once it no longer waits for them, or waits for another one's.
    /// Taken once: a second answer for the same release finds nothing.
    pub fn take_answer(
        &self,
        id: &str,
        number: u32,
        package: &str,
    ) -> Option<tokio::sync::oneshot::Sender<Handed>> {
        let mut waiting = self.handovers.lock().unwrap_or_else(|e| e.into_inner());
        match waiting.get_mut(&(id.to_string(), number)) {
            Some(one) if one.package == package => one.answer.take(),
            _ => None,
        }
    }

    pub fn is_busy(&self, id: &str) -> bool {
        let busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        busy.contains(id)
    }

    pub(crate) fn hold(self: &Arc<Self>, id: &str) -> AppResult<Busy> {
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

    pub(crate) fn forget(&self) {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        running.asked = None;
    }

    /// The port of the release when it runs.
    pub async fn port(&self, id: &str, release: u32) -> Option<u16> {
        let find = |listed: Vec<Listed>| {
            listed
                .into_iter()
                .find(|one| {
                    one.app == id && one.release == release && one.part.is_empty() && one.running
                })
                .and_then(|one| one.port)
        };
        find(self.listed(false).await)
    }

    /// The releases of the app whose containers run now.
    pub(crate) async fn running_releases(&self, id: &str) -> Vec<u32> {
        self.listed(true)
            .await
            .into_iter()
            .filter(|one| one.app == id && one.part.is_empty() && one.running)
            .map(|one| one.release)
            .collect()
    }

    /// The background programs of a release, by their names, and whether
    /// each runs.
    pub(crate) async fn programs(&self, id: &str, release: u32) -> Vec<(String, bool)> {
        let of = |one: &Listed| one.app == id && one.release == release && !one.part.is_empty();
        let listed = self.listed(false).await.into_iter().filter(of);
        let mut programs: Vec<_> = listed.map(|one| (one.part, one.running)).collect();
        programs.sort();
        programs
    }

    /// The port after a connection to the known one failed: Docker gives a
    /// container another one when the server restarts.
    pub async fn port_again(&self, id: &str, release: u32) -> Option<u16> {
        self.forget();
        self.port(id, release).await
    }

    pub async fn logs(&self, id: &str, release: u32, lines: u32) -> Vec<String> {
        self.logs_of(id, release, "", lines).await
    }

    /// What a background program of the release printed last.
    pub(crate) async fn logs_of(
        &self,
        id: &str,
        release: u32,
        part: &str,
        lines: u32,
    ) -> Vec<String> {
        let request = Request::Logs {
            app: id.to_string(),
            release,
            lines,
            part: part.to_string(),
            service: String::new(),
        };
        match self.client.call(&request).await {
            Ok(value) => serde_json::from_value(value["lines"].clone()).unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    /// A shell in the release's running container, as the app runs there.
    pub async fn terminal(
        &self,
        id: &str,
        release: u32,
        image: &str,
        (cols, rows): (u16, u16),
    ) -> Result<crate::docker::TerminalSession, Refused> {
        let request = Request::Terminal {
            app: id.to_string(),
            release,
            image: image.to_string(),
            service: String::new(),
            cols,
            rows,
        };
        self.client.terminal(request).await
    }

    /// A shell in what runs beside the app under this name.
    pub async fn terminal_beside(
        &self,
        id: &str,
        service: &str,
        (cols, rows): (u16, u16),
    ) -> Result<crate::docker::TerminalSession, Refused> {
        let request = Request::Terminal {
            app: id.to_string(),
            release: 0,
            image: String::new(),
            service: service.to_string(),
            cols,
            rows,
        };
        self.client.terminal(request).await
    }

    /// Stop the app's containers; its files stay.
    pub async fn stop(&self, id: &str) -> Result<(), Refused> {
        let mut known = self.listed(true).await.iter().any(|one| one.app == id);
        if !known {
            let ask = Request::Services {
                app: Some(id.to_string()),
            };
            if let Ok(answer) = self.client.call(&ask).await {
                known = answer["services"]
                    .as_array()
                    .is_some_and(|list| !list.is_empty());
            }
        }
        let result = if known {
            let request = Request::Stop {
                app: id.to_string(),
                release: None,
                except: None,
                parts: false,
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
        stage: row.get("stage"),
        kind: row.get("kind"),
        mode: row.get("mode"),
        command: row.get("command"),
        public_dir: row.get("public_dir"),
        error: row.get("error"),
        files: row.get::<i64, _>("files") != 0,
        created_by: row.get("created_by"),
        created_at: row.get("created_at"),
        finished_at: row.get("finished_at"),
        commit: row.get("git_commit"),
        image: row.get("image"),
        serving: serde_json::from_str(&row.get::<String, _>("serving")).unwrap_or_default(),
        database_id: row.get("database_id"),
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

/// The app's Variables, as people set them.
pub fn own_env(state: &AppState, project: &SandboxProject) -> AppResult<BTreeMap<String, String>> {
    if project.env.is_empty() {
        return Ok(BTreeMap::new());
    }
    let text = state
        .secrets
        .decrypt_string(&project.env)
        .map_err(|_| AppError::internal("cannot read the app's variables"))?;
    serde_json::from_str(&text).map_err(|e| AppError::internal(e.to_string()))
}

/// Everything deployment `number` with this database is given. Its own
/// Variables go before what RAST adds.
async fn env_of(
    state: &AppState,
    project: &SandboxProject,
    number: u32,
    database: Option<&Database>,
) -> AppResult<BTreeMap<String, String>> {
    let mut env = own_env(state, project)?;
    let given = match database {
        Some(database) => super::mysql::given(state, database)?,
        None => BTreeMap::new(),
    };
    if env.values().any(|value| value.contains("${")) {
        let app = containers::release_dir(&state.config.data_dir, &project.id, number).join("app");
        let file = tokio::task::spawn_blocking(move || project_file::text_of(&app, dotenv::MAIN))
            .await
            .map_err(io::Error::other)?;
        // One that cannot be read has nothing to fill in.
        env = dotenv::filled(&env, &given, &file.ok().flatten().unwrap_or_default());
    }
    for (name, value) in given {
        env.entry(name).or_insert(value);
    }
    Ok(env)
}

const USED: &str = "used.json";

/// What a release was made with, as marks that only tell whether it is still
/// the same: people see when something they saved is not live yet.
#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Used {
    variables: String,
    settings: String,
}

impl Used {
    fn of(state: &AppState, project: &SandboxProject) -> AppResult<Self> {
        let mark = |what: &str, value: Value| {
            let text = value.to_string();
            state.secrets.hmac_hex(what, text.as_bytes())
        };
        Ok(Self {
            variables: mark("webapp-variables", json!(own_env(state, project)?)),
            settings: mark(
                "webapp-settings",
                json!([
                    project.folder,
                    project.git_url,
                    project.git_branch,
                    project.mode,
                    project.build_command,
                    project.command,
                    project.public_dir,
                    project.persist,
                    super::mysql::wanted(project),
                ]),
            ),
        })
    }

    fn read(folder: &Path) -> Option<Self> {
        let text = project_file::text_of(folder, USED).ok().flatten()?;
        serde_json::from_str(&text).ok()
    }

    fn keep(&self, folder: &Path) -> io::Result<()> {
        use std::io::Write;
        // A build could have put a link in its place.
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(folder.join(USED))?
            .write_all(&serde_json::to_vec(self)?)
    }
}

/// Whether something was saved that the release does not have: Variables, or
/// settings that a deployment uses.
pub fn pending(state: &AppState, project: &SandboxProject, number: u32) -> bool {
    let folder = containers::release_dir(&state.config.data_dir, &project.id, number);
    match (Used::read(&folder), Used::of(state, project)) {
        (Some(then), Ok(now)) => then != now,
        _ => false,
    }
}

/// The release was started again, with the Variables there are now.
fn started_again(state: &AppState, project: &SandboxProject, number: u32) {
    let folder = containers::release_dir(&state.config.data_dir, &project.id, number);
    let (Some(then), Ok(now)) = (Used::read(&folder), Used::of(state, project)) else {
        return;
    };
    let used = Used {
        variables: now.variables,
        ..then
    };
    if let Err(error) = used.keep(&folder) {
        tracing::warn!(project = %project.id, release = number, %error, "cannot note what a release was started with");
    }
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

/// The app's staged deployment: the newest that passed its checks and
/// waits for Promote, newer than the live one.
pub async fn staged(pool: &SqlitePool, id: &str) -> AppResult<Option<Release>> {
    let row = sqlx::query(
        "SELECT r.* FROM web_app_releases r JOIN sandbox_projects p ON p.id = r.project_id
         WHERE r.project_id = ? AND r.state = 'staged' AND r.files = 1
           AND r.number > COALESCE(p.live_release, 0)
         ORDER BY r.number DESC LIMIT 1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    Ok(row.as_ref().map(row_to_release))
}

/// The staged deployment's number, when it is a server that runs.
pub(crate) async fn staged_server(state: &AppState, id: &str) -> Option<u32> {
    staged(&state.db, id)
        .await
        .ok()
        .flatten()
        .filter(|one| one.mode == "server")
        .map(|one| one.number)
}

/// Settings first, then rast.toml.
fn pick(set: &str, written: &Option<String>) -> String {
    if !set.is_empty() {
        set.to_string()
    } else {
        written.clone().unwrap_or_default()
    }
}

/// Start a deploy; it goes on by itself. The answer is the new release's
/// number and the task that ends with the deploy.
pub async fn begin(
    state: &AppState,
    user: &AuthUser,
    project: &SandboxProject,
) -> AppResult<(u32, tokio::task::JoinHandle<()>)> {
    begin_by(state, &user.username, project).await
}

/// [`begin`], with the name the release shows as the one who deployed it:
/// an app package's name when it asked through the host API.
pub async fn begin_by(
    state: &AppState,
    by: &str,
    project: &SandboxProject,
) -> AppResult<(u32, tokio::task::JoinHandle<()>)> {
    let busy = state.studio.hold(&project.id)?;
    in_web_apps(state, project).await?;
    // Its folder is there (a missing one is said at once, not in a log).
    if !project.from_git() && server_folders::server_path(&project.folder).is_none() {
        resolve_project_dir(state, project).await?;
    }
    let number: i64 = sqlx::query_scalar(
        "INSERT INTO web_app_releases (project_id, number, state, stage, created_by, created_at)
         SELECT ?1, COALESCE(MAX(number), 0) + 1, 'building', 'copy', ?2, ?3
         FROM web_app_releases WHERE project_id = ?1
         RETURNING number",
    )
    .bind(&project.id)
    .bind(by)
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
            let stage = release(&state.db, &project.id, number)
                .await
                .ok()
                .flatten()
                .map(|one| one.stage)
                .unwrap_or_default();
            notify(
                &state,
                &project,
                "error",
                format!("{} was not deployed", project.name),
                format!(
                    "Deployment #{number} stopped at {}: {}",
                    stage_name(&stage),
                    first_line(error)
                ),
            )
            .await;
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
        except: None,
        parts: false,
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

/// Where the release's deploy is now.
pub(crate) async fn set_stage(state: &AppState, id: &str, number: u32, stage: &str) {
    let set =
        sqlx::query("UPDATE web_app_releases SET stage = ? WHERE project_id = ? AND number = ?")
            .bind(stage)
            .bind(id)
            .bind(number)
            .execute(&state.db)
            .await;
    if let Err(error) = set {
        tracing::warn!(project = id, release = number, %error, "cannot note a deploy's stage");
    }
}

/// A stage as a notification says it.
fn stage_name(stage: &str) -> &'static str {
    match stage {
        "copy" => "copying the project",
        "build" => "the build",
        "test" => "the tests",
        "start" | "check" => "the check that the app answers",
        "before" => "the command before it goes live",
        "database" => "making the database",
        "promote" => "the promotion",
        "watch" => "the first minutes live",
        _ => "the deploy",
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default().trim()
}

/// Tell the project's owner in RAST's notifications.
async fn notify(
    state: &AppState,
    project: &SandboxProject,
    kind: &str,
    title: String,
    body: String,
) {
    let note = crate::notifications::NewNotification::new("studio", "Web Apps", kind, title)
        .body(body)
        .action("studio", None);
    let _ = crate::notifications::create(&state.db, &state.events, project.owner_id, note).await;
}

async fn deploy(state: &AppState, project: &SandboxProject, number: u32) -> Result<(), String> {
    let text = |error: AppError| error.public_message();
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
    Used::of(state, project)
        .map_err(text)?
        .keep(&folder)
        .map_err(|e| format!("cannot note what the release is made with: {e}"))?;
    copy_project(state, project, &app).await?;

    let (looked, kept) = (app.clone(), base.join("data"));
    let pages = project.mode == "static";
    let (mut plan, file, usual) = tokio::task::spawn_blocking(move || {
        let file = project_file::read(&looked)?.unwrap_or_default();
        // Pages, or `dockerfile = false`: the Dockerfile is not what runs.
        let dockerfile = !pages && file.dockerfile != Some(false);
        Ok::<_, String>((
            plan::detect_with(&looked, dockerfile),
            file,
            project_file::usual_persist(&looked, &kept),
        ))
    })
    .await
    .map_err(|e| e.to_string())??;
    // Settings, then rast.toml, then what RAST found.
    if let Some(build) = &file.build {
        plan.build = build.clone();
    }
    if let Some(start) = &file.start {
        plan.command = start.clone();
    }
    if let Some(public) = &file.public_dir {
        plan.public_dir = public.clone();
    }
    let tests = pick(&project.test_command, &file.test);
    let health = pick(&project.health_path, &file.health);
    let before_live = pick(&project.before_live, &file.before_live);
    let manual = project.promote == "manual";
    let persist = if !project.persist.is_empty() {
        project.persist_paths()
    } else {
        file.persist.clone().unwrap_or(usual)
    };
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
        "server" if plan.command.is_empty() && plan.image != plan::DOCKERFILE => {
            return Err(
                "RAST does not know how to start this app: set a start command in Settings or in rast.toml".into(),
            )
        }
        _ => {}
    }
    if !before_live.is_empty() && !plan.is_server() {
        return Err(
            "a command before it goes live needs an app with a server; this one is pages".into(),
        );
    }
    let database = match super::mysql::wanted(project) {
        Some(_) if !plan.is_server() => {
            return Err("a MySQL database needs an app with a server; this one is pages".into())
        }
        Some((place, name)) => {
            set_stage(state, &project.id, number, "database").await;
            changed(state, project, "database");
            let ready = super::mysql::prepare(state, project, place, &name).await?;
            keep_database(state, project, number, &ready)
                .await
                .map_err(text)?;
            Some(ready)
        }
        None => None,
    };
    let env = env_of(state, project, number, database.as_ref())
        .await
        .map_err(text)?;
    let limits = crate::resources::for_role(&state.db, crate::auth::Role::Admin).await;
    save_plan(state, project, number, &plan)
        .await
        .map_err(text)?;
    set_stage(state, &project.id, number, "build").await;
    changed(state, project, "building");

    let own_image = plan.image == plan::DOCKERFILE;
    if own_image {
        // The Dockerfile builds it; a build command has nothing to build in.
        let files = app.clone();
        tokio::task::spawn_blocking(move || open_to_image(&files))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("cannot prepare the project's files: {e}"))?;
        ready_log(&folder).map_err(|e| format!("cannot ready the build log: {e}"))?;
        let built = state
            .studio
            .client
            .image(&project.id, number, &folder)
            .await
            .map_err(|refused| refused.message)?;
        if built["success"] != Value::Bool(true) {
            return Err("the Dockerfile did not build; its log says why".into());
        }
        if !plan.build.is_empty() {
            note(
                &folder,
                "RAST: the Dockerfile builds this app, so its build command was not run",
            );
        }
    } else if !plan.build.is_empty() {
        ready_log(&folder).map_err(|e| format!("cannot ready the build log: {e}"))?;
        let request = Request::Build {
            app: project.id.clone(),
            release: number,
            command: plan.build.clone(),
            env: env.clone(),
            limits,
            tests: false,
            image: plan.image.clone(),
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

    if !tests.is_empty() {
        set_stage(state, &project.id, number, "test").await;
        changed(state, project, "testing");
        ready_log(&folder).map_err(|e| format!("cannot ready the build log: {e}"))?;
        let request = Request::Build {
            app: project.id.clone(),
            release: number,
            command: tests.clone(),
            env: env.clone(),
            limits,
            tests: true,
            image: plan.image.clone(),
        };
        let tested = state
            .studio
            .client
            .call(&request)
            .await
            .map_err(|refused| refused.message)?;
        if tested["success"] != Value::Bool(true) {
            let why = tested["error"].as_str().unwrap_or_default().trim();
            return Err(if why.is_empty() {
                "the tests failed; the build log shows which".into()
            } else {
                format!("the tests failed: {why}")
            });
        }
    }

    // What people get now: it stays up while the new one is watched.
    let before = project
        .live_release
        .filter(|_| project.deployed && !project.stopped);
    if plan.is_server() {
        if own_image && !persist.is_empty() {
            note(
                &folder,
                &format!("RAST: an app from a Dockerfile keeps its files in $DATA_DIR ({}), so these were not linked there: {}", containers::DATA_MOUNT, persist.join(", ")),
            );
        } else if !persist.is_empty() {
            let (release, data) = (app.clone(), base.join("data"));
            let kept = persist.clone();
            tokio::task::spawn_blocking(move || keep_in_data(&release, &data, &kept))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("cannot keep the paths in /data: {e}"))?;
            note(
                &folder,
                &format!(
                    "RAST: kept in /data between deploys: {}",
                    persist.join(", ")
                ),
            );
        }
        let request = Request::Run {
            app: project.id.clone(),
            release: number,
            command: plan.command.clone(),
            env,
            limits,
            image: plan.image.clone(),
            database: database.as_ref().map(|one| one.place),
            port: None,
            part: String::new(),
        };
        set_stage(state, &project.id, number, "start").await;
        let _ = start_and_check(state, &project.id, number, &request, &health).await?;
        if manual {
            return stage(state, project, number).await;
        }
        if !before_live.is_empty() {
            set_stage(state, &project.id, number, "before").await;
            changed(state, project, "before-live");
            run_before_live(state, &project.id, number, &before_live, &plan.image).await?;
        }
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
        if manual {
            return stage(state, project, number).await;
        }
    }
    if !plan.is_server() {
        return go_live(state, &project.id, number, Live::Now).await;
    }
    go_live(state, &project.id, number, Live::Watched).await?;
    let (state, project) = (state.clone(), project.clone());
    tokio::spawn(async move { watch(&state, &project, number, before, &health).await });
    Ok(())
}

/// It passed its checks and waits for Promote at the staging address; the
/// live one goes on. A server keeps running for its staging address.
async fn stage(state: &AppState, project: &SandboxProject, number: u32) -> Result<(), String> {
    // The one staged before it will not be promoted any more.
    if let Ok(all) = releases(&state.db, &project.id).await {
        for older in all
            .iter()
            .filter(|one| one.state == "staged" && one.number < number)
        {
            let request = Request::Stop {
                app: project.id.clone(),
                release: Some(older.number),
                except: None,
                parts: false,
            };
            let _ = state.studio.client.call(&request).await;
        }
        state.studio.forget();
    }
    sqlx::query(
        "UPDATE web_app_releases SET state = 'staged', stage = 'staged', error = NULL,
                finished_at = ?
         WHERE project_id = ? AND number = ?",
    )
    .bind(now_ms())
    .bind(&project.id)
    .bind(number)
    .execute(&state.db)
    .await
    .map_err(|e| e.to_string())?;
    changed(state, project, "staged");
    notify(
        state,
        project,
        "info",
        format!("{} is ready to promote", project.name),
        format!("Deployment #{number} passed its checks. Look at it at its staging address, then press Promote to make it live."),
    )
    .await;
    Ok(())
}

/// Make the staged deployment live: the command before it goes live runs
/// now, then it goes live and a server is watched, as an automatic deploy
/// is.
pub async fn promote(state: &AppState, project: &SandboxProject, number: u32) -> AppResult<()> {
    let busy = state.studio.hold(&project.id)?;
    in_web_apps(state, project).await?;
    let staged = staged(&state.db, &project.id)
        .await?
        .filter(|one| one.number == number)
        .ok_or_else(|| {
            AppError::conflict("only the deployment that waits for Promote can be promoted")
        })?;
    let app = containers::release_dir(&state.config.data_dir, &project.id, number).join("app");
    let file = tokio::task::spawn_blocking(move || project_file::read(&app))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?
        .map_err(AppError::conflict)?
        .unwrap_or_default();
    let health = pick(&project.health_path, &file.health);
    let before_live = pick(&project.before_live, &file.before_live);
    let server = staged.mode == "server";
    if server && state.studio.port_again(&project.id, number).await.is_none() {
        // RAST or the server restarted since it was staged.
        let database = super::mysql::ready_again(state, project, staged.database_id)
            .await
            .map_err(AppError::conflict)?;
        let request = Request::Run {
            app: project.id.clone(),
            release: number,
            command: staged.command.clone(),
            env: env_of(state, project, number, database.as_ref()).await?,
            limits: crate::resources::for_role(&state.db, crate::auth::Role::Admin).await,
            image: staged.image.clone(),
            database: database.as_ref().map(|one| one.place),
            port: None,
            part: String::new(),
        };
        if let Err(why) = start_and_check(state, &project.id, number, &request, &health).await {
            let request = Request::Stop {
                app: project.id.clone(),
                release: Some(number),
                except: None,
                parts: false,
            };
            let _ = state.studio.client.call(&request).await;
            state.studio.forget();
            return Err(AppError::conflict(why));
        }
        started_again(state, project, number);
    }
    set_stage(state, &project.id, number, "promote").await;
    changed(state, project, "promoting");
    let before = project
        .live_release
        .filter(|_| project.deployed && !project.stopped);
    let (state, project) = (state.clone(), project.clone());
    tokio::spawn(async move {
        let result = async {
            if !server {
                return go_live(&state, &project.id, number, Live::Now).await;
            }
            if !before_live.is_empty() {
                set_stage(&state, &project.id, number, "before").await;
                run_before_live(&state, &project.id, number, &before_live, &staged.image).await?;
            }
            go_live(&state, &project.id, number, Live::Watched).await
        }
        .await;
        match &result {
            Ok(()) if server => {
                let (state, project, health) = (state.clone(), project.clone(), health.clone());
                tokio::spawn(async move { watch(&state, &project, number, before, &health).await });
            }
            Ok(()) => {}
            Err(error) => {
                tracing::warn!(project = %project.id, release = number, %error, "a web app's promotion failed");
                fail(&state, &project, number, error).await;
                notify(
                    &state,
                    &project,
                    "error",
                    format!("{} was not promoted", project.name),
                    format!("Deployment #{number}: {}", first_line(error)),
                )
                .await;
            }
        }
        prune(&state, &project.id).await;
        drop(busy);
        changed(
            &state,
            &project,
            if result.is_ok() { "deployed" } else { "failed" },
        );
    });
    Ok(())
}

/// Ready the release's build log before a build, its tests or its image:
/// the one file of the release's folder they get, at `/release/build.log`.
/// RAST makes it, and adds what Docker says of an image's build
/// ([`super::containers::Client::image`]). What is in it stays, and a link or anything else in its
/// place goes first.
pub(crate) fn ready_log(folder: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = folder.join("build.log");
    let open = || {
        std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o660)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
    };
    let log = match open() {
        Ok(log) if log.metadata()?.is_file() => log,
        _ => {
            let _ = std::fs::remove_file(&path);
            open()?
        }
    };
    if !log.metadata()?.is_file() {
        return Err(io::Error::other("the build log is not a file"));
    }
    log.set_permissions(std::fs::Permissions::from_mode(0o660))
}

/// Add a line of RAST's own to the release's build log.
pub(crate) fn note(folder: &Path, line: &str) {
    let log = folder.join("build.log");
    let file = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(log);
    if let Ok(mut file) = file {
        use std::io::Write;
        let _ = writeln!(file, "\n{line}");
    }
}

/// Keep `paths` of a release in the app's data folder, and link to them
/// from the release (`/data/<path>` in its container). The first deploy
/// moves what the project has there; later ones drop their own copy for
/// what the app kept.
///
/// The live release runs meanwhile and may change its `/data`: the folders
/// above each path are opened, and only what is in them is moved or made.
pub(crate) fn keep_in_data(app: &Path, data: &Path, paths: &[String]) -> io::Result<()> {
    std::fs::create_dir_all(data)?;
    let (app, data) = (OpenFolder::open(app)?, OpenFolder::open(data)?);
    for path in paths {
        let (Some(above), Some(name)) = (Path::new(path).parent(), Path::new(path).file_name())
        else {
            return Err(io::Error::other(format!("{path} cannot be kept")));
        };
        // What the project or the app put there is never followed out.
        let open = |root: &OpenFolder| {
            root.make_down(above).map_err(|error| {
                if through_a_link(&error) {
                    io::Error::other(format!("{path} leads through a link"))
                } else {
                    error
                }
            })
        };
        let (release, kept_in) = (open(&app)?, open(&data)?);
        let (in_release, in_data) = (release.at(name), kept_in.at(name));
        let link = Path::new(containers::DATA_MOUNT).join(path);
        if std::fs::read_link(&in_release).is_ok_and(|to| to == link) {
            // From an earlier start of this release: nothing to move.
            std::fs::remove_file(&in_release)?;
        }
        let have = std::fs::symlink_metadata(&in_release).ok();
        let kept = std::fs::symlink_metadata(&in_data).is_ok();
        match have {
            Some(_) if !kept => std::fs::rename(&in_release, &in_data)?,
            Some(meta) if meta.is_dir() => std::fs::remove_dir_all(&in_release)?,
            Some(_) => std::fs::remove_file(&in_release)?,
            // Not there yet. A folder is made now: an app cannot make one
            // through a link that leads nowhere. A file is the app's to make.
            None if !kept && Path::new(path).extension().is_none() => {
                std::fs::create_dir(&in_data)?
            }
            None => {}
        }
        std::os::unix::fs::symlink(link, &in_release)?;
    }
    Ok(())
}

/// Run the release's `before_live` command in its container (database
/// migrations, for example), after a copy of `/data` is kept.
async fn run_before_live(
    state: &AppState,
    id: &str,
    number: u32,
    command: &str,
    image: &str,
) -> Result<(), String> {
    let base = containers::app_dir(&state.config.data_dir, id);
    let folder = containers::release_dir(&state.config.data_dir, id, number);
    let (data, snapshots) = (base.join("data"), base.join("snapshots"));
    let copied = tokio::task::spawn_blocking(move || snapshot(&data, &snapshots, number))
        .await
        .map_err(|e| e.to_string())?;
    copied.map_err(|e| format!("cannot keep a copy of /data before the command: {e}"))?;
    note(
        &folder,
        &format!("== RAST: before it goes live ==\n$ {command}"),
    );
    let request = Request::Exec {
        app: id.to_string(),
        release: number,
        command: command.to_string(),
        image: image.to_string(),
        minutes: None,
        service: String::new(),
    };
    let ran = state
        .studio
        .client
        .call(&request)
        .await
        .map_err(|refused| refused.message)?;
    note(
        &folder,
        ran["output"].as_str().unwrap_or_default().trim_end(),
    );
    if ran["success"] != Value::Bool(true) {
        return Err(format!(
            "the command before it goes live failed; a copy of /data from before it is kept as snapshot {number}"
        ));
    }
    Ok(())
}

/// Copy the data folder to `snapshots/<number>`; only the newest few stay.
pub(crate) fn snapshot(data: &Path, snapshots: &Path, number: u32) -> io::Result<()> {
    std::fs::create_dir_all(snapshots)?;
    let to = snapshots.join(number.to_string());
    if std::fs::symlink_metadata(&to).is_ok() {
        std::fs::remove_dir_all(&to)?;
    }
    copy_tree(data, &to)?;
    let mut kept: Vec<u32> = std::fs::read_dir(snapshots)?
        .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse().ok())
        .collect();
    kept.sort_unstable_by(|a, b| b.cmp(a));
    for old in kept.into_iter().skip(KEPT_SNAPSHOTS) {
        std::fs::remove_dir_all(snapshots.join(old.to_string()))?;
    }
    Ok(())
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

/// The release has this database; and an app that had no name for its own
/// yet keeps this one, also when its address changes.
pub(crate) async fn keep_database(
    state: &AppState,
    project: &SandboxProject,
    number: u32,
    database: &Database,
) -> AppResult<()> {
    sqlx::query("UPDATE web_app_releases SET database_id = ? WHERE project_id = ? AND number = ?")
        .bind(database.id)
        .bind(&project.id)
        .bind(number)
        .execute(&state.db)
        .await?;
    sqlx::query(
        "UPDATE sandbox_projects SET mysql_database = ? WHERE id = ? AND mysql_database = ''",
    )
    .bind(&database.name)
    .bind(&project.id)
    .execute(&state.db)
    .await?;
    Ok(())
}

async fn save_plan(
    state: &AppState,
    project: &SandboxProject,
    number: u32,
    plan: &plan::Plan,
) -> AppResult<()> {
    sqlx::query(
        "UPDATE web_app_releases SET kind = ?, mode = ?, command = ?, public_dir = ?, image = ?
         WHERE project_id = ? AND number = ?",
    )
    .bind(&plan.kind)
    .bind(if plan.is_server() { "server" } else { "static" })
    .bind(&plan.command)
    .bind(&plan.public_dir)
    .bind(&plan.image)
    .bind(&project.id)
    .bind(number)
    .execute(&state.db)
    .await?;
    Ok(())
}

/// The folder with a release's pages: the chosen one, or where the build put
/// them.
pub(crate) fn public_dir(app: &Path, chosen: &str) -> Result<String, String> {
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

/// When an app that stays silent is first looked at for another port, and how
/// often after that.
const LOOK_FIRST: Duration = Duration::from_secs(6);
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// How often the same port is seen before it is taken: an app may open one
/// for itself (its metrics, its debugger) before the one for its visitors.
const SEEN_BEFORE_TAKEN: u32 = 3;
/// How often an app is seen to listen inside its container only before it is
/// told so.
const SEEN_INSIDE: u32 = 6;

/// What an app that does not answer listens on, over a few looks.
#[derive(Default)]
struct PortSearch {
    found: Option<u16>,
    times: u32,
    /// It listens, but only inside its container.
    inside: Option<u16>,
    times_inside: u32,
}

impl PortSearch {
    /// The port to use instead of `asked`, once it is sure.
    fn look(&mut self, heard: &[Listening], asked: u16) -> Option<u16> {
        let found = other_port(heard, asked);
        self.times = match found.is_some() && found == self.found {
            true => self.times + 1,
            false => 1,
        };
        self.found = found;
        self.inside = match heard {
            [first, ..] if heard.iter().all(|one| !one.everywhere) => Some(first.port),
            _ => None,
        };
        self.times_inside = match self.inside {
            Some(_) => self.times_inside + 1,
            None => 0,
        };
        found.filter(|_| self.times >= SEEN_BEFORE_TAKEN)
    }

    /// The port of an app that nobody outside its container will reach.
    fn stays_inside(&self) -> Option<u16> {
        self.inside.filter(|_| self.times_inside >= SEEN_INSIDE)
    }
}

/// Start a release's container; the port on this server that reaches it.
async fn start_container(state: &AppState, request: &Request) -> Result<Option<u16>, String> {
    let started = state
        .studio
        .client
        .call(request)
        .await
        .map_err(|refused| refused.message)?;
    state.studio.forget();
    Ok(started["port"]
        .as_u64()
        .and_then(|port| u16::try_from(port).ok()))
}

/// Start a release's container and wait for its first answer. The live one
/// goes on meanwhile. An app that stays silent on the port it was given but
/// listens on another one is started again and reached there: the answer is
/// that port, for the next start.
pub(crate) async fn start_and_check(
    state: &AppState,
    id: &str,
    number: u32,
    request: &Request,
    health_path: &str,
) -> Result<Option<u16>, String> {
    let studio = &state.studio;
    let mut request = request.clone();
    let mut port = start_container(state, &request).await?;
    set_stage(state, id, number, "check").await;
    let needed = if health_path.is_empty() {
        1
    } else {
        HEALTHY_IN_A_ROW
    };
    let mut since = Instant::now();
    let mut in_a_row = 0;
    let mut last_answer = None;
    let (mut search, mut next_look, mut moved) = (PortSearch::default(), LOOK_FIRST, false);
    let why = loop {
        if let Some(port) = port {
            match healthy(port, health_path).await {
                Health::Good => {
                    in_a_row += 1;
                    if in_a_row >= needed {
                        return Ok(match request {
                            Request::Run { port, .. } => port,
                            _ => None,
                        });
                    }
                }
                Health::Bad(status) => {
                    in_a_row = 0;
                    last_answer = Some(status);
                }
                Health::Silent => in_a_row = 0,
            }
        }
        let runs = studio
            .client
            .list()
            .await
            .map_err(|refused| refused.message)?
            .iter()
            .any(|one| {
                one.app == id && one.release == number && one.part.is_empty() && one.running
            });
        if !runs {
            break "the app stopped right after it started".to_string();
        }
        let silent = in_a_row == 0 && last_answer.is_none();
        if silent && !moved && since.elapsed() >= next_look {
            next_look = since.elapsed() + LOOK_EVERY;
            if let Some(own) = listens_on(state, id, number, &mut search).await {
                note(
                    &containers::release_dir(&state.config.data_dir, id, number),
                    &format!("RAST: the app listens on port {own}, so it is reached there"),
                );
                let stop = Request::Stop {
                    app: id.to_string(),
                    release: Some(number),
                    except: None,
                    parts: false,
                };
                let _ = studio.client.call(&stop).await;
                if let Request::Run { port, .. } = &mut request {
                    *port = Some(own);
                }
                port = start_container(state, &request).await?;
                (since, moved) = (Instant::now(), true);
                continue;
            }
        }
        let inside = silent && search.stays_inside().is_some();
        if inside || since.elapsed() > ANSWER_WITHIN {
            break match (last_answer, search.inside) {
                (Some(status), _) => format!(
                    "{health_path} answered {status} instead of 2xx or 3xx within {} seconds",
                    ANSWER_WITHIN.as_secs()
                ),
                (None, Some(own)) => format!(
                    "the app listens only inside its container (127.0.0.1:{own}); it must listen on 0.0.0.0"
                ),
                (None, None) => format!(
                    "the app did not answer within {} seconds; it must listen on 0.0.0.0 and port $PORT ({})",
                    ANSWER_WITHIN.as_secs(),
                    containers::APP_PORT
                ),
            };
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let last = last_words(&studio.logs(id, number, LAST_LINES).await);
    Err(with_last_words(why, &last))
}

/// How long a release without pages has to keep running until it counts as
/// started.
const BACKGROUND_SETTLES: Duration = Duration::from_secs(10);

/// Start a release's container that works in the background: it is well when
/// it keeps running.
pub(crate) async fn start_and_stay(
    state: &AppState,
    id: &str,
    number: u32,
    request: &Request,
) -> Result<(), String> {
    start_container(state, request).await?;
    set_stage(state, id, number, "check").await;
    let since = Instant::now();
    loop {
        if !state.studio.running_releases(id).await.contains(&number) {
            let last = last_words(&state.studio.logs(id, number, LAST_LINES).await);
            let why = "the app stopped right after it started".to_string();
            return Err(with_last_words(why, &last));
        }
        if since.elapsed() >= BACKGROUND_SETTLES {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

/// How long a background program has to keep running until it counts as
/// started.
const PROGRAMS_SETTLE: Duration = Duration::from_secs(5);

/// Docker's word on the background programs of a release, by name.
pub(crate) async fn programs(
    state: &AppState,
    id: &str,
    number: u32,
) -> Result<Vec<Program>, String> {
    let asked = Request::Programs {
        app: id.to_string(),
        release: number,
    };
    let answer = state.studio.client.call(&asked).await;
    let answer = answer.map_err(|refused| refused.message)?;
    let mut programs: Vec<Program> =
        serde_json::from_value(answer["programs"].clone()).unwrap_or_default();
    programs.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(programs)
}

/// End the background programs of the app, or of one release of it; its
/// servers go on.
async fn end_programs(state: &AppState, id: &str, release: Option<u32>) -> Result<(), String> {
    let stop = Request::Stop {
        app: id.to_string(),
        release,
        except: None,
        parts: true,
    };
    let ended = state.studio.client.call(&stop).await;
    state.studio.forget();
    ended.map(|_| ()).map_err(|refused| refused.message)
}

/// Start these background programs of a release in the place of all the app
/// has, as two releases' would take the same work with different code, and
/// wait whether they keep running. When one does not, none of them stays: its
/// name, and why.
pub(crate) async fn start_programs(
    state: &AppState,
    id: &str,
    number: u32,
    programs: &[(&str, Request)],
) -> Result<(), (String, String)> {
    let all = |why: String| (String::new(), why);
    end_programs(state, id, None).await.map_err(all)?;
    if programs.is_empty() {
        return Ok(());
    }
    let started = async {
        for (name, request) in programs {
            let started = start_container(state, request).await;
            started.map_err(|why| ((*name).to_string(), why))?;
        }
        let since = Instant::now();
        loop {
            let now = self::programs(state, id, number).await.map_err(all)?;
            let stays = |name: &str| {
                now.iter()
                    .any(|one| one.name == name && one.running && one.restarts == 0)
            };
            if let Some((name, _)) = programs.iter().find(|(name, _)| !stays(name)) {
                let why = format!("the background program `{name}` stopped right after it started");
                let last = state.studio.logs_of(id, number, name, LAST_LINES).await;
                let last = last_words(said_once(&last));
                return Err(((*name).to_string(), with_last_words(why, &last)));
            }
            if since.elapsed() >= PROGRAMS_SETTLE {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    .await;
    if started.is_err() {
        let _ = end_programs(state, id, Some(number)).await;
    }
    started
}

/// What a program printed, when Docker started it again meanwhile and it
/// said the same each time.
fn said_once(lines: &[String]) -> &[String] {
    let again = |size: &usize| {
        lines.len().is_multiple_of(*size) && lines.chunks(*size).all(|part| part == &lines[..*size])
    };
    let size = (1..=lines.len()).find(again);
    &lines[..size.unwrap_or(0)]
}

/// Why a program is not up, with what it printed last.
pub(super) fn with_last_words(why: String, last: &str) -> String {
    match last.trim().is_empty() {
        true => why,
        false => format!("{why}. It printed:\n{last}"),
    }
}

/// The port a silent app listens on instead of its own, once it is sure.
async fn listens_on(
    state: &AppState,
    id: &str,
    number: u32,
    search: &mut PortSearch,
) -> Option<u16> {
    let asked = Request::Ports {
        app: id.to_string(),
        release: number,
    };
    let answer = state.studio.client.call(&asked).await.ok()?;
    let heard: Vec<Listening> = serde_json::from_value(answer["ports"].clone()).ok()?;
    let published = answer["published"].as_u64()?;
    search.look(&heard, u16::try_from(published).ok()?)
}

/// How much of a program's output is read for what it said last, and how
/// many lines of that are told.
const LAST_LINES: u32 = 400;
const TOLD_LINES: usize = 15;

/// What a program said before it ended: its last lines without what
/// Node.js says of its own code, which would push the error out of them.
/// When they still begin in the middle of a stack, the error's own lines go
/// first.
pub(super) fn last_words(lines: &[String]) -> String {
    // Node.js's and Java's `at …`, Ruby's `from …`, PHP's `#4 …`, Elixir's
    // `(app 1.0.0) lib/…`.
    let frame = |line: &str| {
        let text = line.trim_start();
        let inside = line.len() > text.len();
        let numbered = text
            .strip_prefix('#')
            .and_then(|rest| rest.split_once(' '))
            .is_some_and(|(at, _)| !at.is_empty() && at.bytes().all(|b| b.is_ascii_digit()));
        numbered
            || inside
                && (text.starts_with("at ")
                    || text.starts_with("from ")
                    || text.starts_with('(') && text.contains(".ex:"))
    };
    // "node:internal/modules/cjs/loader:1433", "  throw err;", "  ^" and an
    // empty line stand before the error.
    let mut own_code = false;
    let lines: Vec<&str> = lines
        .iter()
        .map(|line| line.trim_end())
        .filter(|line| {
            own_code = (own_code && !line.is_empty()) || line.starts_with("node:internal/");
            !own_code && !(frame(line) && line.contains("node:internal/") && !line.ends_with('{'))
        })
        .skip_while(|line| line.is_empty())
        .collect();
    let from = lines.len().saturating_sub(TOLD_LINES);
    let mut told: Vec<&str> = lines[from..]
        .iter()
        .skip_while(|line| line.is_empty())
        .copied()
        .collect();
    if told.first().is_some_and(|first| frame(first)) {
        let own = |line: &&&str| !line.trim().is_empty() && !frame(line);
        let before = &lines[..from];
        let above = before.iter().rev().take_while(|line| frame(line)).count();
        let mut head: Vec<&str> = before[..before.len() - above]
            .iter()
            .rev()
            .take_while(own)
            .take(4)
            .copied()
            .collect();
        if !head.is_empty() {
            head.reverse();
            head.push("    …");
            told.splice(..head.len().min(told.len()), head);
        }
    }
    told.join("\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Health {
    Good,
    /// It answered with this status, which the health check does not take.
    Bad(u16),
    /// No HTTP answer.
    Silent,
}

/// Ask the app on its port. Without a health check path any answer at `/`
/// counts (a sign-in page or a 404 is an app that works); with one, the
/// path has to answer 2xx or 3xx.
pub(crate) async fn healthy(port: u16, health_path: &str) -> Health {
    let path = if health_path.is_empty() {
        "/"
    } else {
        health_path
    };
    let ask = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nUser-Agent: RAST\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut start = [0u8; 12];
        stream.read_exact(&mut start).await.ok()?;
        status_of(&start)
    };
    match tokio::time::timeout(Duration::from_secs(10), ask).await {
        Ok(Some(status)) => judge(status, health_path),
        _ => Health::Silent,
    }
}

/// `HTTP/1.1 204` → 204.
fn status_of(start: &[u8]) -> Option<u16> {
    let text = std::str::from_utf8(start).ok()?;
    let rest = text.strip_prefix("HTTP/")?;
    let (_, code) = rest.split_once(' ')?;
    code.get(..3)?.parse().ok()
}

fn judge(status: u16, health_path: &str) -> Health {
    if health_path.is_empty() || (200..400).contains(&status) {
        Health::Good
    } else {
        Health::Bad(status)
    }
}

/// Watch a release that just went live, with the one before it still
/// running; go back to that one when the new one stops answering.
async fn watch(
    state: &AppState,
    project: &SandboxProject,
    number: u32,
    before: Option<u32>,
    health: &str,
) {
    let since = Instant::now();
    let mut misses = 0;
    loop {
        tokio::time::sleep(WATCH_STEP).await;
        // Another release went live, or it was stopped or deleted: the one
        // who did that settled the containers.
        let Ok(Some(now)) = get_project(&state.db, &project.id).await else {
            return;
        };
        if now.live_release != Some(number) || now.stopped {
            return;
        }
        // A deploy or a rollback is under way: look again after it.
        if state.studio.is_busy(&project.id) {
            continue;
        }
        if since.elapsed() >= WATCH {
            settle(state, &project.id, number, true).await;
            set_stage(state, &project.id, number, "live").await;
            changed(state, project, "deployed");
            return;
        }
        let good = match state.studio.port_again(&project.id, number).await {
            Some(port) => healthy(port, health).await == Health::Good,
            None => false,
        };
        misses = if good { 0 } else { misses + 1 };
        if misses >= WATCH_MISSES {
            went_bad(state, &now, number, before).await;
            return;
        }
    }
}

/// A watched release stopped answering: the one before it goes back.
async fn went_bad(state: &AppState, project: &SandboxProject, number: u32, before: Option<u32>) {
    let error = format!(
        "stopped answering within {} minutes of going live",
        WATCH.as_secs() / 60
    );
    tracing::warn!(project = %project.id, release = number, "a web app's new release stopped answering");
    let back = match before {
        Some(earlier) => activate(state, project, earlier).await.map(|()| earlier),
        None => Err(AppError::conflict("no deployment before it")),
    };
    match back {
        Ok(earlier) => {
            let _ = sqlx::query(
                "UPDATE web_app_releases SET state = 'failed', error = ?
                 WHERE project_id = ? AND number = ?",
            )
            .bind(format!("{error}; #{earlier} is live again"))
            .bind(&project.id)
            .bind(number)
            .execute(&state.db)
            .await;
            changed(state, project, "rolled-back");
            notify(
                state,
                project,
                "error",
                format!("{} went back to deployment #{earlier}", project.name),
                format!("Deployment #{number} {error}, so RAST made #{earlier} live again."),
            )
            .await;
        }
        Err(why) => {
            // Nothing to go back to: it stays, and its owner hears of it.
            settle(state, &project.id, number, true).await;
            set_stage(state, &project.id, number, "live").await;
            changed(state, project, "deployed");
            notify(
                state,
                project,
                "warning",
                format!("{} is not answering", project.name),
                format!("Deployment #{number} {error}, and RAST could not go back: {why}"),
            )
            .await;
        }
    }
}

/// How a release goes live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Live {
    /// Pages, or a release made live again: the others stop now.
    Now,
    /// A server made live again (rollback, start): the others stop now.
    Server,
    /// A new server: the release before it keeps running while it is
    /// watched ([`watch`]).
    Watched,
}

/// The release is what people get from now on; the one before it stops,
/// or keeps running while the new one is watched.
pub(crate) async fn go_live(
    state: &AppState,
    id: &str,
    number: u32,
    how: Live,
) -> Result<(), String> {
    // Deleted, or its owner lost the right to run it, while it was built.
    let current = get_project(&state.db, id)
        .await
        .map_err(|e| e.public_message())?
        .ok_or("the app was deleted meanwhile")?;
    load_owner(&state.db, current.owner_id)
        .await
        .map_err(|e| e.public_message())?;
    let now = now_ms();
    let switch = async {
        let mut tx = state.db.begin().await?;
        sqlx::query(
            "UPDATE web_app_releases SET state = 'ready', error = NULL, stage = ?,
                    finished_at = COALESCE(finished_at, ?)
             WHERE project_id = ? AND number = ?",
        )
        .bind(if how == Live::Watched {
            "watch"
        } else {
            "live"
        })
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
    match how {
        Live::Now => settle(state, id, number, false).await,
        Live::Server => settle(state, id, number, true).await,
        Live::Watched => {}
    }
    Ok(())
}

/// Keep the live release's container (a server) and stop the app's others,
/// or stop them all (pages).
async fn settle(state: &AppState, id: &str, number: u32, server: bool) {
    // A staged server goes on, for its staging address.
    let also = staged_server(state, id).await.filter(|one| *one != number);
    let settled = if server {
        let request = Request::Keep {
            app: id.to_string(),
            release: number,
            also,
        };
        state.studio.client.call(&request).await.map(|_| ())
    } else if let Some(staged) = also {
        let request = Request::Stop {
            app: id.to_string(),
            release: None,
            except: Some(staged),
            parts: false,
        };
        state.studio.client.call(&request).await.map(|_| ())
    } else {
        state.studio.stop(id).await
    };
    state.studio.forget();
    if let Err(error) = settled {
        // People get the new release; only the old one's container is left.
        tracing::warn!(project = id, release = number, %error, "could not settle a web app's containers");
        return;
    }
    super::mysql::settle(state, id).await;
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
    let staged = staged(&state.db, id)
        .await
        .ok()
        .flatten()
        .map(|one| one.number);
    for one in &all {
        let keep = Some(one.number) == live
            || Some(one.number) == staged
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
        if one.image == plan::DOCKERFILE {
            drop_images(state, id, Some(one.number)).await;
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

/// Remove the images a release's Dockerfile made, or all of the app's.
pub(crate) async fn drop_images(state: &AppState, id: &str, release: Option<u32>) {
    let request = Request::DropImages {
        app: id.to_string(),
        release,
    };
    if let Err(error) = state.studio.client.call(&request).await {
        tracing::warn!(project = id, ?release, %error, "cannot remove a web app's images");
    }
}

pub(crate) async fn remove_tree(path: PathBuf) -> io::Result<()> {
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
    in_web_apps(state, project).await?;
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
        let database = super::mysql::ready_again(state, project, release.database_id)
            .await
            .map_err(AppError::conflict)?;
        let request = Request::Run {
            app: project.id.clone(),
            release: number,
            command: release.command,
            env: env_of(state, project, number, database.as_ref()).await?,
            limits: crate::resources::for_role(&state.db, crate::auth::Role::Admin).await,
            image: release.image.clone(),
            database: database.as_ref().map(|one| one.place),
            port: None,
            part: String::new(),
        };
        if let Err(why) =
            start_and_check(state, &project.id, number, &request, &project.health_path).await
        {
            let request = Request::Stop {
                app: project.id.clone(),
                release: Some(number),
                except: None,
                parts: false,
            };
            let _ = state.studio.client.call(&request).await;
            state.studio.forget();
            return Err(AppError::conflict(why));
        }
        started_again(state, project, number);
    }
    let how = if server { Live::Server } else { Live::Now };
    go_live(state, &project.id, number, how)
        .await
        .map_err(AppError::conflict)?;
    drop(busy);
    changed(state, project, "started");
    Ok(())
}

/// Who runs the app now: an app package's id (through the app engine), empty
/// when Web Apps does, or nothing when there is no such app any more.
pub(crate) async fn runs_it(pool: &SqlitePool, id: &str) -> AppResult<Option<String>> {
    Ok(
        sqlx::query_scalar("SELECT run_by FROM sandbox_projects WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await?,
    )
}

/// Web Apps deploys and starts only the apps it runs. Asked while the app is
/// held: a package may have adopted it since it was looked up.
async fn in_web_apps(state: &AppState, project: &SandboxProject) -> AppResult<()> {
    match runs_it(&state.db, &project.id).await? {
        Some(by) if by.is_empty() => Ok(()),
        Some(by) => Err(super::run_elsewhere(state, &by)),
        None => Err(AppError::NotFound("project not found")),
    }
}

/// Whoever ran the app when it was looked up still runs it. Asked while the
/// app is held: a package may have adopted it, or Web Apps taken it back.
async fn same_hands(state: &AppState, project: &SandboxProject) -> AppResult<()> {
    match runs_it(&state.db, &project.id).await? {
        Some(by) if by == project.run_by => Ok(()),
        Some(_) => Err(AppError::conflict(
            "the app changed hands meanwhile; look at it again",
        )),
        None => Err(AppError::NotFound("project not found")),
    }
}

/// Releases nobody goes on with, as the app changes hands: they failed, for
/// this reason, and what runs of them stops. The live one and the one that
/// waits for Promote stay. The caller holds the app.
pub(crate) async fn end_unfinished(state: &AppState, project: &SandboxProject, why: &str) {
    let ended = sqlx::query(
        "UPDATE web_app_releases SET state = 'failed', error = ?, finished_at = ?
         WHERE project_id = ? AND state = 'building'",
    )
    .bind(why)
    .bind(now_ms())
    .bind(&project.id)
    .execute(&state.db)
    .await;
    if let Err(error) = ended {
        tracing::warn!(project = %project.id, %error, "cannot end a web app's unfinished releases");
    }
    let live = project
        .live_release
        .filter(|_| project.deployed && !project.stopped);
    let staged = staged_server(state, &project.id).await;
    for number in state.studio.running_releases(&project.id).await {
        if Some(number) == live || Some(number) == staged {
            continue;
        }
        let request = Request::Stop {
            app: project.id.clone(),
            release: Some(number),
            except: None,
            parts: false,
        };
        if let Err(error) = state.studio.client.call(&request).await {
            tracing::warn!(project = %project.id, release = number, %error, "cannot stop a web app's release");
        }
    }
    state.studio.forget();
}

/// Web Apps runs the app again, instead of the app package that runs it
/// through the app engine. What people get stays as it is; the settings and
/// variables are those Web Apps kept.
pub async fn take_back(state: &AppState, project: &SandboxProject) -> AppResult<()> {
    let busy = state.studio.hold(&project.id)?;
    let taken = sqlx::query(
        "UPDATE sandbox_projects SET run_by = '', updated_at = ? WHERE id = ? AND run_by = ?",
    )
    .bind(now_ms())
    .bind(&project.id)
    .bind(&project.run_by)
    .execute(&state.db)
    .await?;
    if taken.rows_affected() == 0 {
        return Err(AppError::conflict(
            "the app changed meanwhile; look at it again",
        ));
    }
    end_unfinished(
        state,
        project,
        "Web Apps took the app back before this was done",
    )
    .await;
    drop(busy);
    Ok(())
}

/// Stop the deployed app; `/app/<name>` says so until it is started again.
pub async fn stop(state: &AppState, project: &SandboxProject) -> AppResult<()> {
    let busy = state.studio.hold(&project.id)?;
    same_hands(state, project).await?;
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
    // Its previews go with it, first.
    let previews = sqlx::query("SELECT * FROM sandbox_projects WHERE preview_of = ?")
        .bind(&project.id)
        .fetch_all(&state.db)
        .await?;
    for row in &previews {
        remove_one(state, &super::row_to_project(row)).await?;
    }
    remove_one(state, project).await
}

async fn remove_one(state: &AppState, project: &SandboxProject) -> AppResult<()> {
    let _busy = state.studio.hold(&project.id)?;
    same_hands(state, project).await?;
    state.studio.stop(&project.id).await.map_err(refused)?;
    super::mysql::leave_all(state, project).await;
    sqlx::query("DELETE FROM sandbox_projects WHERE id = ?")
        .bind(&project.id)
        .execute(&state.db)
        .await?;
    let folder = containers::app_dir(&state.config.data_dir, &project.id);
    if let Err(error) = remove_tree(folder).await {
        tracing::warn!(project = %project.id, %error, "cannot remove a deleted web app's files");
    }
    drop_images(state, &project.id, None).await;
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
    // Watched when RAST stopped: what people get now stays.
    let _ = sqlx::query("UPDATE web_app_releases SET stage = 'live' WHERE stage = 'watch'")
        .execute(&state.db)
        .await;
    for one in state.studio.listed(true).await {
        let wanted = live.get(&one.app).copied().flatten();
        if state.studio.is_busy(&one.app) {
            continue;
        }
        let request = if wanted == Some(i64::from(one.release)) {
            if !one.part.is_empty() {
                continue; // It comes back with the server by itself.
            }
            // It may not have been told to come back with the server yet.
            Request::Keep {
                app: one.app.clone(),
                release: one.release,
                also: staged_server(state, &one.app).await,
            }
        } else if staged_server(state, &one.app).await == Some(one.release) {
            // Staged: it answers at its staging address until Promote.
            continue;
        } else {
            Request::Stop {
                app: one.app.clone(),
                release: Some(one.release),
                except: None,
                parts: false,
            }
        };
        let _ = state.studio.client.call(&request).await;
    }
    state.studio.forget();
    // Also for an app that only has a release waiting for Promote.
    let staged: HashSet<String> = sqlx::query_scalar(
        "SELECT DISTINCT r.project_id FROM web_app_releases r
         JOIN sandbox_projects p ON p.id = r.project_id
         WHERE r.state = 'staged' AND r.files = 1 AND p.stopped = 0
           AND r.number > COALESCE(p.live_release, 0)",
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default()
    .into_iter()
    .collect();
    let runs = |app: &str| live.get(app).is_some_and(Option::is_some) || staged.contains(app);
    super::services::recover(state, runs).await;
}

// ---------------------------------------------------------------- copying

pub(crate) async fn copy_project(
    state: &AppState,
    project: &SandboxProject,
    to: &Path,
) -> Result<(), String> {
    if project.handed_over() {
        return handed_over(state, project, to).await;
    }
    if project.from_git() {
        return fetch_project(state, project, to).await;
    }
    let owner = load_owner(&state.db, project.owner_id)
        .await
        .map_err(|e| e.public_message())?;
    if let Some(from) = server_folders::server_path(&project.folder) {
        if !server_folders::allowed(&state.db, &owner)
            .await
            .map_err(|e| e.public_message())?
        {
            return Err("the project's owner may not use Server folders".into());
        }
        // Root's folders: the root helper hands RAST a copy of its own.
        server_folders::copy_for_rast(&owner, &from, to)
            .await
            .map_err(|e| no_folder(&e, project))?;
        let to = to.to_path_buf();
        return tokio::task::spawn_blocking(move || drop_rebuilt(&to))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("cannot prepare the copy: {e}"));
    }
    let from = resolve_project(state, project)
        .await
        .map_err(|e| no_folder(&e, project))?;
    let to = to.to_path_buf();
    tokio::task::spawn_blocking(move || copy_folder(&from.open_folder()?, &to))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("cannot copy the project: {e}"))
}

/// Why a project's folder cannot be copied. One that is not there is named:
/// its owner moved it, maybe.
fn no_folder(error: &AppError, project: &SandboxProject) -> String {
    match error {
        AppError::NotFound(_) => format!(
            "the project's folder {} is not in File Station",
            project.folder
        ),
        error => error.public_message(),
    }
}

fn git_error(answer: &Value, branch: &str) -> String {
    let said = answer["error"].as_str().unwrap_or_default();
    if said.contains("Authentication failed")
        || said.to_lowercase().contains("repository not found")
        || said.contains("could not read Username")
    {
        "RAST cannot read the repository: check its address, and that it is public".into()
    } else if said.contains("couldn't find remote ref") || said.is_empty() {
        format!("the repository has no branch {branch}")
    } else {
        format!(
            "Git could not fetch it: {}",
            said.lines().last().unwrap_or(said)
        )
    }
}

/// Fetch the app's branch into the release, through a container: its files
/// as a project folder's are copied.
async fn fetch_project(
    state: &AppState,
    project: &SandboxProject,
    to: &Path,
) -> Result<(), String> {
    let folder = to
        .parent()
        .ok_or("the release has no folder")?
        .to_path_buf();
    let number: u32 = folder
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.parse().ok())
        .ok_or("the release has no number")?;
    // The worker looks at the release's folders before it runs anything.
    std::fs::create_dir_all(to).map_err(|e| format!("cannot make the release's folder: {e}"))?;
    let request = Request::Git {
        app: project.id.clone(),
        release: number,
        url: project.git_url.clone(),
        branch: project.git_branch.clone(),
    };
    let answer = state
        .studio
        .client
        .call(&request)
        .await
        .map_err(|refused| refused.message)?;
    if answer["success"] != Value::Bool(true) {
        let log = build_log(state, &project.id, number)
            .await
            .unwrap_or_default();
        let said = log
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or_default();
        return Err(git_error(&json!({ "error": said }), &project.git_branch));
    }
    let (source, to) = (folder.join("source"), to.to_path_buf());
    let commit_file = folder.join("source.commit");
    let commit = tokio::task::spawn_blocking(move || -> io::Result<String> {
        let commit = std::fs::read_to_string(&commit_file)?.trim().to_string();
        std::fs::remove_dir(&to)?;
        let copied = copy_tree(&source, &to);
        std::fs::remove_dir_all(&source)?;
        copied?;
        Ok(commit)
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("cannot copy the repository's files: {e}"))?;
    if !super::git::is_commit(&commit) {
        return Err("Git did not say which commit it fetched".into());
    }
    sqlx::query("UPDATE web_app_releases SET git_commit = ? WHERE project_id = ? AND number = ?")
        .bind(&commit)
        .bind(&project.id)
        .bind(number)
        .execute(&state.db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// How long a deploy waits for an app package to hand over the files.
pub const HANDOVER_WAIT: Duration = Duration::from_secs(10 * 60);
/// The most the files a package hands over may hold, unpacked.
const HANDOVER_MAX_BYTES: u64 = 4 << 30;
/// Where the files a package handed over wait in the release's folder.
pub const HANDOVER_FILE: &str = "handover.tar";

/// The release's folder for the app's files at `to`, and its number.
fn release_of(to: &Path) -> Result<(PathBuf, u32), String> {
    let folder = to
        .parent()
        .ok_or("the release has no folder")?
        .to_path_buf();
    let number: u32 = folder
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.parse().ok())
        .ok_or("the release has no number")?;
    Ok((folder, number))
}

/// The files an app package hands over ([`SandboxProject::files_from`]),
/// for a repository RAST cannot read by itself: the release waits for them
/// (`GET /v1/webapps/waiting` in host API 15), unpacks them as a fetched
/// repository's are copied, and keeps the commit the package says they are.
async fn handed_over(state: &AppState, project: &SandboxProject, to: &Path) -> Result<(), String> {
    let (folder, number) = release_of(to)?;
    let package = state.apps.get(&project.files_from);
    let name = package
        .as_ref()
        .map_or_else(|| project.files_from.clone(), |app| app.name.clone());
    let allowed = match &package {
        Some(app) => {
            crate::api::hardware::declares_webapps(app)
                && crate::hardware::grants::webapps_allowed(&state.db, &app.app_id, &app.package_id)
                    .await
                    .unwrap_or(false)
        }
        None => false,
    };
    if !allowed {
        return Err(format!(
            "{name} hands over this app's files, and it is not installed or not allowed web apps: \
             allow it again, or let RAST fetch the repository itself in the app's Settings"
        ));
    }
    note(
        &folder,
        &format!(
            "== RAST: source ==\nwaiting for {name} to hand over {} ({})",
            project.git_url, project.git_branch
        ),
    );
    let answer = state
        .studio
        .wait_for_files(&project.id, number, &project.files_from, &folder);
    let answer = tokio::time::timeout(HANDOVER_WAIT, answer).await;
    state.studio.done_waiting(&project.id, number);
    let tar = folder.join(HANDOVER_FILE);
    let commit = match answer {
        Ok(Ok(Handed::Files { commit })) => commit,
        Ok(Ok(Handed::Refused(said))) => {
            let _ = std::fs::remove_file(&tar);
            return Err(format!("{name} could not hand over the files: {said}"));
        }
        Ok(Err(_)) => {
            let _ = std::fs::remove_file(&tar);
            return Err(format!("{name} stopped handing over the files"));
        }
        Err(_) => {
            let _ = std::fs::remove_file(&tar);
            return Err(format!(
                "{name} did not hand over the files within {} minutes",
                HANDOVER_WAIT.as_secs() / 60
            ));
        }
    };
    let (source, into) = (folder.join("source"), to.to_path_buf());
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        let _ = std::fs::remove_dir_all(&source);
        let unpacked = unpack_handover(&tar, &source);
        let _ = std::fs::remove_file(&tar);
        let copied = unpacked.and_then(|()| copy_tree(&source, &into));
        let _ = std::fs::remove_dir_all(&source);
        copied
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| format!("cannot unpack the files {name} handed over: {e}"))?;
    sqlx::query("UPDATE web_app_releases SET git_commit = ? WHERE project_id = ? AND number = ?")
        .bind(&commit)
        .bind(&project.id)
        .bind(number)
        .execute(&state.db)
        .await
        .map_err(|e| e.to_string())?;
    note(
        &folder,
        &format!("{} at {commit}, handed over by {name}", project.git_branch),
    );
    Ok(())
}

/// Unpack a tar archive (gzip-compressed or not) that an app package handed
/// over into `into`, which it makes. Folders and files come first, so
/// nothing being unpacked can lead elsewhere; then the links that stay
/// inside, where every folder above them is a real one. Paths that lead
/// out are refused; devices, pipes and hard links are left out.
pub(crate) fn unpack_handover(tar: &Path, into: &Path) -> io::Result<()> {
    use std::io::{Read, Seek};
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(tar)?;
    let mut magic = [0u8; 2];
    let gzip = file.read(&mut magic)? == 2 && magic == [0x1f, 0x8b];
    file.rewind()?;
    let reader: Box<dyn Read> = if gzip {
        Box::new(flate2::read::GzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let mut archive = tar::Archive::new(reader);
    std::fs::create_dir(into)?;
    let (mut count, mut bytes) = (0usize, 0u64);
    let mut links = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let plain = path
            .components()
            .all(|part| matches!(part, Component::Normal(_) | Component::CurDir));
        if !plain {
            return Err(io::Error::other(format!(
                "it holds a path outside the app: {}",
                path.display()
            )));
        }
        let relative: PathBuf = path
            .components()
            .filter(|part| matches!(part, Component::Normal(_)))
            .collect();
        if relative.as_os_str().is_empty() {
            continue;
        }
        count += 1;
        if count > MAX_FILES {
            return Err(io::Error::other(format!(
                "it has more than {MAX_FILES} files"
            )));
        }
        let target = into.join(&relative);
        let kind = entry.header().entry_type();
        match kind {
            tar::EntryType::Directory => std::fs::create_dir_all(&target)?,
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                bytes = bytes.saturating_add(entry.size());
                if bytes > HANDOVER_MAX_BYTES {
                    return Err(io::Error::other("it holds more than 4 GiB"));
                }
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let executable = entry.header().mode().is_ok_and(|mode| mode & 0o100 != 0);
                let mut out = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .mode(if executable { 0o750 } else { 0o640 })
                    .open(&target)?;
                io::copy(&mut entry, &mut out)?;
            }
            tar::EntryType::Symlink => {
                if let Some(link) = entry.link_name()? {
                    links.push((relative, link.into_owned()));
                }
            }
            _ => {}
        }
    }
    for (at, link) in links {
        if !stays_inside(&at, &link) || !real_folders_above(into, &at) {
            continue;
        }
        // A path that is a file or a folder already keeps it.
        let _ = std::os::unix::fs::symlink(&link, into.join(&at));
    }
    Ok(())
}

/// Whether every folder above `at` in `root` is there and a real folder,
/// not a link.
fn real_folders_above(root: &Path, at: &Path) -> bool {
    let mut path = root.to_path_buf();
    let parents: Vec<_> = at
        .parent()
        .map(|p| p.components().collect())
        .unwrap_or_default();
    for part in parents {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_dir() => {}
            _ => return false,
        }
    }
    true
}

/// Folders a deploy makes anew, or that are not part of the app.
pub(crate) fn left_behind(root: &Path, relative: &Path) -> bool {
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

/// Let everyone in the image read the project's files. `COPY` makes them
/// root's there and keeps their modes, and the app runs as another user; on
/// this server the release's own folder still keeps others out.
pub(crate) fn open_to_image(app: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for entry in walkdir::WalkDir::new(app).follow_links(false) {
        let entry = entry?;
        let kind = entry.file_type();
        if !kind.is_dir() && !kind.is_file() {
            continue;
        }
        let mode = entry.metadata()?.permissions().mode();
        let open = if kind.is_dir() || mode & 0o100 != 0 {
            0o755
        } else {
            0o644
        };
        std::fs::set_permissions(entry.path(), std::fs::Permissions::from_mode(open))?;
    }
    Ok(())
}

/// Copy a project: files and folders, and links that stay inside it.
pub(crate) fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    copy_folder(&OpenFolder::open(from)?, to)
}

/// The same from an open folder. Others may change what is in it meanwhile:
/// each folder is opened from `from` down, so nothing outside it is read.
fn copy_folder(from: &OpenFolder, to: &Path) -> io::Result<()> {
    std::fs::create_dir(to)?;
    let mut count = 0usize;
    let mut folders = vec![PathBuf::new()];
    while let Some(above) = folders.pop() {
        let folder = from
            .down(&above)
            .map_err(|e| changed_meanwhile(&above, e))?;
        for entry in std::fs::read_dir(folder.path())? {
            let entry = entry?;
            let name = entry.file_name();
            let relative = above.join(&name);
            let kind = entry
                .file_type()
                .map_err(|e| changed_meanwhile(&relative, e))?;
            if kind.is_dir() && left_behind(&from.path(), &relative) {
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
                folders.push(relative);
            } else if kind.is_symlink() {
                let link = std::fs::read_link(folder.at(&name))
                    .map_err(|e| changed_meanwhile(&relative, e))?;
                if stays_inside(&relative, &link) {
                    std::os::unix::fs::symlink(link, &target)?;
                }
            } else if kind.is_file() {
                copy_file(&folder.at(&name), &target)
                    .map_err(|e| changed_meanwhile(&relative, e))?;
            }
        }
    }
    Ok(())
}

/// Why something could not be copied that was in the folder a moment ago: it
/// is gone, or something else now (`InvalidInput`: a link that is none).
fn changed_meanwhile(relative: &Path, error: io::Error) -> io::Error {
    use io::ErrorKind::{InvalidInput, NotFound};
    if matches!(error.kind(), NotFound | InvalidInput) || through_a_link(&error) {
        io::Error::other(format!(
            "{} changed while it was copied; try again",
            relative.display()
        ))
    } else {
        error
    }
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
    use crate::storage::open_folder::tests::Swapping;

    /// A tar archive with these entries: (path, kind, contents or link).
    fn archive(entries: &[(&str, tar::EntryType, &str)]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, kind, body) in entries {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(*kind);
            header.set_mode(if path.ends_with(".sh") { 0o755 } else { 0o644 });
            // Paths written as they are, `..` and all, as a hostile archive would.
            let name = header.as_old_mut().name.as_mut();
            name.fill(0);
            name[..path.len()].copy_from_slice(path.as_bytes());
            match kind {
                tar::EntryType::Symlink => {
                    header.set_link_name(body).unwrap();
                    header.set_size(0);
                    header.set_cksum();
                    builder.append(&header, io::empty()).unwrap();
                }
                tar::EntryType::Regular => {
                    header.set_size(body.len() as u64);
                    header.set_cksum();
                    builder.append(&header, body.as_bytes()).unwrap();
                }
                _ => {
                    header.set_size(0);
                    header.set_cksum();
                    builder.append(&header, io::empty()).unwrap();
                }
            }
        }
        builder.into_inner().unwrap()
    }

    #[test]
    fn a_path_is_taken_off_as_the_longest_front_says() {
        let serving = Serving {
            without: vec!["/api".into(), "/api/v2".into()],
            ..Serving::default()
        };
        for (path, known, front) in [
            ("/api/users", "/users", "/api"),
            ("/api/v2/users", "/users", "/api/v2"),
            ("/api", "/", "/api"),
            ("/api/", "/", "/api"),
            ("/apis", "/apis", ""),
            ("/", "/", ""),
        ] {
            assert_eq!(serving.for_the_server(path), (known, front), "{path}");
        }
    }

    #[test]
    fn a_program_that_was_started_again_is_heard_once() {
        let lines = |text: &str| -> Vec<String> { text.split(' ').map(str::to_string).collect() };
        assert_eq!(said_once(&lines("a b a b a b")), lines("a b"));
        assert_eq!(said_once(&lines("a b a c")), lines("a b a c"));
        assert_eq!(said_once(&lines("a a")), lines("a"));
        assert!(said_once(&[]).is_empty());
    }

    #[test]
    fn what_a_program_said_last_begins_with_its_error() {
        let lines = |text: &str| -> Vec<String> { text.lines().map(String::from).collect() };
        // As Node.js 22 prints it: 21 lines, the package's name in the fifth.
        let node = lines(
            "> node server.js\n\nnode:internal/modules/cjs/loader:1433\n  throw err;\n  ^\n\n\
             Error: Cannot find module 'nodemailer'\nRequire stack:\n- /app/server.js\n\
             \u{20}   at Function._resolveFilename (node:internal/modules/cjs/loader:1430:15)\n\
             \u{20}   at defaultResolveImpl (node:internal/modules/cjs/loader:1040:19)\n\
             \u{20}   at resolveForCJSWithHooks (node:internal/modules/cjs/loader:1045:22)\n\
             \u{20}   at Function._load (node:internal/modules/cjs/loader:1216:25)\n\
             \u{20}   at wrapModuleLoad (node:internal/modules/cjs/loader:254:19)\n\
             \u{20}   at Module.require (node:internal/modules/cjs/loader:1527:12)\n\
             \u{20}   at require (node:internal/modules/helpers:147:16)\n\
             \u{20}   at Object.<anonymous> (/app/server.js:1:1)\n\
             \u{20}   at Module._compile (node:internal/modules/cjs/loader:1781:14)\n\
             \u{20}   at Object..js (node:internal/modules/cjs/loader:1913:10) {\n\
             \u{20} code: 'MODULE_NOT_FOUND',\n  requireStack: [ '/app/server.js' ]\n}\n\nNode.js v22.21.1",
        );
        let said = last_words(&node);
        assert!(
            said.contains("Error: Cannot find module 'nodemailer'"),
            "{said}"
        );
        assert!(
            said.contains("at Object.<anonymous> (/app/server.js:1:1)"),
            "{said}"
        );
        assert!(!said.contains("_resolveFilename"), "{said}");
        assert!(!said.contains("throw err;"), "{said}");
        assert!(said.lines().count() <= TOLD_LINES);

        // A stack longer than what is told: the error first, then its end.
        let mut java = lines("Starting\n\nException in thread \"main\" java.lang.IllegalStateException: no DataSource");
        java.extend((1..40).map(|n| format!("\tat com.shop.Step{n}.run(Step.java:{n})")));
        let said = last_words(&java);
        assert!(said.starts_with("Exception in thread"), "{said}");
        assert!(said.ends_with("Step39.run(Step.java:39)"), "{said}");
        assert_eq!(said.lines().count(), TOLD_LINES);

        // Ruby's, PHP's and Elixir's stacks are longer still.
        for (error, frame) in [
            (
                "/app/lib/db.rb:9:in 'open': no such table: jobs (SQLite3::SQLException)",
                "\tfrom /app/lib/a.rb:7:in 'run'",
            ),
            (
                "PHP Fatal error:  Uncaught Exception: no such table: jobs in /app/a.php:3",
                "#7 /app/a.php(3): run()",
            ),
            (
                "** (RuntimeError) no such table: jobs",
                "    (app 0.1.0) lib/app.ex:7: App.run/1",
            ),
        ] {
            let mut stack = lines(&format!("Starting\n\n{error}"));
            stack.extend(std::iter::repeat_n(frame.to_string(), 120));
            let said = last_words(&stack);
            assert!(said.starts_with(error), "{said}");
            assert_eq!(said.lines().count(), TOLD_LINES);
        }

        // Short or plain output stays as it is.
        assert_eq!(last_words(&lines("one\ntwo")), "one\ntwo");
        assert_eq!(last_words(&[]), "");
        let plain: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
        assert_eq!(last_words(&plain).lines().next(), Some("line 16"));
    }

    #[test]
    fn handed_over_files_unpack_inside_only() {
        use std::os::unix::fs::PermissionsExt;
        use tar::EntryType::{Block, Directory, Regular, Symlink};
        let dir = tempfile::tempdir().unwrap();
        let tar = dir.path().join("handover.tar");
        std::fs::write(
            &tar,
            archive(&[
                ("./", Directory, ""),
                ("./index.html", Regular, "<p>one</p>"),
                ("./bin/run.sh", Regular, "#!/bin/sh"),
                ("./docs/a/b.txt", Regular, "deep"),
                ("./latest", Symlink, "docs/a"),
                ("./out", Symlink, "../../etc"),
                ("./abs", Symlink, "/etc/passwd"),
                ("./dev", Block, ""),
            ]),
        )
        .unwrap();
        let into = dir.path().join("source");
        unpack_handover(&tar, &into).unwrap();
        assert_eq!(
            std::fs::read_to_string(into.join("index.html")).unwrap(),
            "<p>one</p>"
        );
        assert_eq!(
            std::fs::read_to_string(into.join("docs/a/b.txt")).unwrap(),
            "deep"
        );
        let mode = std::fs::metadata(into.join("bin/run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o750);
        let mode = std::fs::metadata(into.join("index.html"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o640);
        // A link inside stays; links outside and the device are left out.
        assert_eq!(
            std::fs::read_link(into.join("latest")).unwrap(),
            Path::new("docs/a")
        );
        for gone in ["out", "abs", "dev"] {
            assert!(
                std::fs::symlink_metadata(into.join(gone)).is_err(),
                "{gone}"
            );
        }

        // The same, compressed.
        let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        io::Write::write_all(
            &mut packed,
            &archive(&[("site/index.html", Regular, "two")]),
        )
        .unwrap();
        std::fs::write(&tar, packed.finish().unwrap()).unwrap();
        let into = dir.path().join("source2");
        unpack_handover(&tar, &into).unwrap();
        assert_eq!(
            std::fs::read_to_string(into.join("site/index.html")).unwrap(),
            "two"
        );

        // A path that leads out is refused, and nothing lands there.
        for (bad, kind) in [("../escaped.txt", Regular), ("/tmp/rast-abs.txt", Regular)] {
            std::fs::write(&tar, archive(&[("ok.txt", Regular, "x"), (bad, kind, "x")])).unwrap();
            let into = dir.path().join("source3");
            let _ = std::fs::remove_dir_all(&into);
            let error = unpack_handover(&tar, &into).unwrap_err();
            assert!(error.to_string().contains("outside the app"), "{error}");
        }
        assert!(!dir.path().join("escaped.txt").exists());

        // A link under a linked folder could lead anywhere: left out.
        std::fs::write(
            &tar,
            archive(&[
                ("d", Symlink, "."),
                ("d/e", Symlink, ".."),
                ("f.txt", Regular, "x"),
            ]),
        )
        .unwrap();
        let into = dir.path().join("source4");
        unpack_handover(&tar, &into).unwrap();
        assert_eq!(std::fs::read_link(into.join("d")).unwrap(), Path::new("."));
        assert!(std::fs::symlink_metadata(into.join("e")).is_err());
        assert!(std::fs::read_to_string(into.join("f.txt")).is_ok());
    }

    #[test]
    fn kept_paths_live_in_data_and_survive_a_deploy() {
        let dir = tempfile::tempdir().unwrap();
        let (first, data) = (dir.path().join("1"), dir.path().join("data"));
        std::fs::create_dir_all(first.join("storage/logs")).unwrap();
        std::fs::write(first.join("storage/logs/a.log"), "one").unwrap();
        std::fs::write(first.join("db.sqlite3"), "rows").unwrap();
        let paths = ["storage".to_string(), "db.sqlite3".to_string()];
        keep_in_data(&first, &data, &paths).unwrap();
        assert_eq!(
            std::fs::read_to_string(data.join("db.sqlite3")).unwrap(),
            "rows"
        );
        assert_eq!(
            std::fs::read_link(first.join("storage")).unwrap(),
            Path::new("/data/storage")
        );
        // The next release brings an empty database: the kept one stays.
        let second = dir.path().join("2");
        std::fs::create_dir_all(&second).unwrap();
        std::fs::write(second.join("db.sqlite3"), "").unwrap();
        keep_in_data(&second, &data, &paths).unwrap();
        assert_eq!(
            std::fs::read_to_string(data.join("db.sqlite3")).unwrap(),
            "rows"
        );
        assert_eq!(
            std::fs::read_link(second.join("db.sqlite3")).unwrap(),
            Path::new("/data/db.sqlite3")
        );
        assert!(std::fs::read_link(second.join("storage")).is_ok());
    }

    #[test]
    fn a_kept_folder_is_there_before_the_app_needs_it() {
        let dir = tempfile::tempdir().unwrap();
        let (app, data) = (dir.path().join("app"), dir.path().join("data"));
        std::fs::create_dir_all(&app).unwrap();
        let paths = ["var/uploads".to_string(), "app.db".to_string()];
        keep_in_data(&app, &data, &paths).unwrap();
        assert!(data.join("var/uploads").is_dir());
        // The app makes its own file; an empty one could be taken for data.
        assert!(!data.join("app.db").exists());
        assert!(std::fs::read_link(app.join("app.db")).is_ok());
    }

    #[test]
    fn a_port_is_taken_once_it_was_seen_a_few_times() {
        let at = |port, everywhere| Listening { port, everywhere };
        let mut search = PortSearch::default();
        // Its metrics come first, its pages later: both open, none is taken.
        assert_eq!(search.look(&[at(9090, true)], 8080), None);
        assert_eq!(search.look(&[at(9090, true)], 8080), None);
        let both = [at(3000, true), at(9090, true)];
        assert_eq!(search.look(&both, 8080), None);
        for _ in 1..SEEN_BEFORE_TAKEN {
            assert_eq!(search.look(&[at(3000, true)], 8080), None);
        }
        assert_eq!(search.look(&[at(3000, true)], 8080), Some(3000));
        // Inside only: nothing to take, something to say.
        for _ in 1..SEEN_INSIDE {
            assert_eq!(search.look(&[at(3000, false)], 8080), None);
            assert_eq!((search.inside, search.stays_inside()), (Some(3000), None));
        }
        // It may open its real one a moment later; half a minute is enough.
        assert_eq!(search.look(&[at(3000, false)], 8080), None);
        assert_eq!(search.stays_inside(), Some(3000));
        assert_eq!(search.look(&[], 8080), None);
        assert_eq!((search.inside, search.stays_inside()), (None, None));
    }

    #[test]
    fn an_images_files_can_be_read_by_its_user() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (from, to) = (dir.path().join("from"), dir.path().join("to"));
        std::fs::create_dir_all(from.join("bin")).unwrap();
        std::fs::write(from.join("s.js"), "x").unwrap();
        std::fs::write(from.join("bin/run"), "x").unwrap();
        let run = std::fs::Permissions::from_mode(0o700);
        std::fs::set_permissions(from.join("bin/run"), run).unwrap();
        let outside = dir.path().join("outside");
        std::fs::write(&outside, "x").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
        copy_tree(&from, &to).unwrap();
        std::os::unix::fs::symlink(&outside, to.join("link")).unwrap();
        open_to_image(&to).unwrap();
        let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(to.join("s.js")), 0o644);
        assert_eq!(mode(to.join("bin")), 0o755);
        assert_eq!(mode(to.join("bin/run")), 0o755);
        assert_eq!(mode(outside), 0o600);
    }

    #[test]
    fn a_kept_path_is_never_followed_through_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let (app, data, away) = (
            dir.path().join("app"),
            dir.path().join("data"),
            dir.path().join("away"),
        );
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&away).unwrap();
        std::os::unix::fs::symlink(&away, app.join("storage")).unwrap();
        let paths = ["storage/app".to_string()];
        assert!(keep_in_data(&app, &data, &paths).is_err());
        std::fs::remove_file(app.join("storage")).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::os::unix::fs::symlink(&away, data.join("storage")).unwrap();
        assert!(keep_in_data(&app, &data, &paths).is_err());
        assert_eq!(std::fs::read_dir(&away).unwrap().count(), 0);
        // Nor through a release's folder that is itself a link.
        std::fs::remove_file(data.join("storage")).unwrap();
        std::fs::remove_dir_all(&app).unwrap();
        std::os::unix::fs::symlink(&away, &app).unwrap();
        assert!(keep_in_data(&app, &data, &["storage".to_string()]).is_err());
        assert_eq!(std::fs::read_dir(&away).unwrap().count(), 0);
    }

    /// A folder with a folder `x` in it that someone keeps swapping for a link
    /// to `away`, and `away` itself.
    fn swapped(dir: &Path) -> (PathBuf, PathBuf, Swapping) {
        let (folder, away) = (dir.join("folder"), dir.join("away"));
        std::fs::create_dir_all(folder.join("x")).unwrap();
        std::fs::create_dir_all(&away).unwrap();
        std::os::unix::fs::symlink(&away, folder.join("y")).unwrap();
        let swapping = Swapping::start(&folder.join("x"), &folder.join("y"));
        (folder, away, swapping)
    }

    #[test]
    fn what_is_kept_stays_in_data_while_the_app_swaps_its_folders() {
        let dir = tempfile::tempdir().unwrap();
        let (data, away, swapping) = swapped(dir.path());
        for number in 0..500 {
            let app = dir.path().join(number.to_string());
            std::fs::create_dir_all(app.join("x")).unwrap();
            // Every other one is not in the project: RAST makes the folder.
            if number % 2 == 0 {
                std::fs::write(app.join(format!("x/{number}")), "").unwrap();
            }
            if let Err(error) = keep_in_data(&app, &data, &[format!("x/{number}")]) {
                assert_eq!(
                    error.to_string(),
                    format!("x/{number} leads through a link")
                );
            }
        }
        drop(swapping);
        assert_eq!(std::fs::read_dir(&away).unwrap().count(), 0);
    }

    #[test]
    fn a_copy_reads_nothing_outside_while_its_folders_are_swapped() {
        let dir = tempfile::tempdir().unwrap();
        let (from, away, _swapping) = swapped(dir.path());
        std::fs::write(away.join("secret"), "").unwrap();
        for number in 0..500 {
            let to = dir.path().join(number.to_string());
            if let Err(error) = copy_tree(&from, &to) {
                assert!(error.to_string().contains("changed while"), "{error}");
            }
            for name in ["x/secret", "y/secret"] {
                assert!(std::fs::symlink_metadata(to.join(name)).is_err());
            }
        }
    }

    #[test]
    fn the_build_log_is_readied_as_a_file_of_rasts() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("release");
        std::fs::create_dir_all(&folder).unwrap();
        let log = folder.join("build.log");
        ready_log(&folder).unwrap();
        let meta = std::fs::symlink_metadata(&log).unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.permissions().mode() & 0o777, 0o660);
        // What RAST noted stays for the build.
        note(&folder, "RAST: a line");
        ready_log(&folder).unwrap();
        assert!(std::fs::read_to_string(&log).unwrap().contains("a line"));
        // A link in its place goes; what it led to is untouched.
        let away = dir.path().join("away");
        std::fs::write(&away, "not the log").unwrap();
        std::fs::remove_file(&log).unwrap();
        std::os::unix::fs::symlink(&away, &log).unwrap();
        ready_log(&folder).unwrap();
        assert!(!std::fs::symlink_metadata(&log)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(std::fs::read_to_string(&away).unwrap(), "not the log");
        // So does a pipe, which would keep a reader waiting.
        std::fs::remove_file(&log).unwrap();
        let pipe = std::ffi::CString::new(log.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a NUL terminated path.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o644) }, 0);
        ready_log(&folder).unwrap();
        assert!(std::fs::symlink_metadata(&log).unwrap().is_file());
    }

    #[test]
    fn only_the_newest_snapshots_stay() {
        let dir = tempfile::tempdir().unwrap();
        let (data, snapshots) = (dir.path().join("data"), dir.path().join("snapshots"));
        std::fs::create_dir_all(&data).unwrap();
        for number in 1..=4 {
            std::fs::write(data.join("db"), number.to_string()).unwrap();
            snapshot(&data, &snapshots, number).unwrap();
        }
        let mut kept: Vec<String> = std::fs::read_dir(&snapshots)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        kept.sort();
        assert_eq!(kept, ["3", "4"]);
        assert_eq!(
            std::fs::read_to_string(snapshots.join("3/db")).unwrap(),
            "3"
        );
    }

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
    fn a_health_check_takes_2xx_and_3xx_only() {
        assert_eq!(status_of(b"HTTP/1.1 204 "), Some(204));
        assert_eq!(status_of(b"HTTP/1.0 302 F"), Some(302));
        assert_eq!(status_of(b"SSH-2.0-OpenS"), None);
        assert_eq!(status_of(b"HTTP/1.1 2x0 "), None);
        // Without a path, any answer means the app works, as before.
        assert_eq!(judge(404, ""), Health::Good);
        assert_eq!(judge(500, ""), Health::Good);
        assert_eq!(judge(200, "/health"), Health::Good);
        assert_eq!(judge(301, "/health"), Health::Good);
        assert_eq!(judge(404, "/health"), Health::Bad(404));
        assert_eq!(judge(503, "/health"), Health::Bad(503));
    }

    #[tokio::test]
    async fn a_health_check_asks_the_path() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let mut asked = vec![0u8; 1024];
                let read = stream.read(&mut asked).await.unwrap_or(0);
                let line = String::from_utf8_lossy(&asked[..read]).to_string();
                let answer = if line.starts_with("GET /health ") {
                    "HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n"
                } else {
                    "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n"
                };
                let _ = stream.write_all(answer.as_bytes()).await;
            }
        });
        assert_eq!(healthy(port, "/health").await, Health::Good);
        assert_eq!(healthy(port, "/missing").await, Health::Bad(404));
        assert_eq!(healthy(port, "").await, Health::Good);
    }

    #[test]
    fn a_missing_language_is_named() {
        let said = missing_tool("> build\n/bin/bash: line 3: cargo: command not found\n");
        assert!(said.unwrap().contains("Rust"));
        assert!(missing_tool("bash: frobnicate: command not found").is_none());
        assert!(missing_tool("error: expected item").is_none());
    }
}
