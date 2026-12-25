//! RAST Circuit Studio is a window package. Core authenticates the account, reads
//! its workspaces and bridges the display; only the worker runs simulators.

mod compile;
mod files;
mod studio;

use std::{
    collections::HashMap,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use axum::{
    extract::{
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
        DefaultBodyLimit, State,
    },
    http::{header, HeaderMap, Uri},
    response::Response,
    routing::{get, post},
    Json, Router,
};
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    sync::{broadcast::error::RecvError, Mutex, OwnedMutexGuard, Semaphore},
    time::{interval, timeout, MissedTickBehavior},
};

use crate::{
    apphost::{pro, proxy::may_open, App},
    auth::{csrf, totp, AuthUser, PeerAddr},
    codeserver::workspaces::account,
    db,
    error::{AppError, AppResult},
    state::AppState,
};

pub(crate) const APP_ID: &str = "circuit-studio";
const MAX_PROJECT: usize = 16 * 1024 * 1024;
const CONTROL_LIMIT: u64 = 8192;
const HANDSHAKE: Duration = Duration::from_secs(10);
const STALL: Duration = Duration::from_secs(15);
const KEY: &str = "circuit.workspace.";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/circuit-studio/v1/status", get(status))
        .route("/api/circuit-studio/v1/start", post(start))
        .route("/api/circuit-studio/v1/save", post(save))
        .route("/api/circuit-studio/v1/stop", post(stop))
        .route("/api/circuit-studio/v1/restart", post(restart))
        .route("/api/circuit-studio/v1/display", get(display))
        .route(
            "/api/circuit-studio/v1/studio/prepare",
            post(studio::prepare),
        )
        .route(
            "/api/circuit-studio/v1/source/open",
            post(compile::open_source),
        )
        .layer(DefaultBodyLimit::max(16 * 1024))
        // Even a single ASCII byte can occupy six bytes in JSON (\uXXXX).
        .route(
            "/api/circuit-studio/v1/source/save",
            post(compile::save_source)
                .layer(DefaultBodyLimit::max(6 * files::MAX_CIRCUIT + 16 * 1024)),
        )
        .route(
            "/api/circuit-studio/v1/studio/run",
            post(studio::run).layer(DefaultBodyLimit::max(6 * files::MAX_CIRCUIT + 16 * 1024)),
        )
        .route(
            "/api/circuit-studio/v1/compile-run",
            post(compile::compile_run)
                .layer(DefaultBodyLimit::max(6 * files::MAX_SOURCE + 16 * 1024)),
        )
}

pub(crate) struct Accounts {
    locks: Mutex<HashMap<i64, Arc<Mutex<()>>>>,
    grace: Mutex<HashMap<i64, Instant>>,
    builds: compile::Builds,
}
impl Default for Accounts {
    fn default() -> Self {
        Self {
            locks: Mutex::new(HashMap::new()),
            grace: Mutex::new(HashMap::new()),
            builds: compile::Builds::default(),
        }
    }
}

impl Accounts {
    pub(crate) async fn lock(&self, owner: i64) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().await;
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            locks.entry(owner).or_default().clone()
        };
        lock.lock_owned().await
    }
    async fn transient_grace(&self, owner: i64) -> bool {
        const GRACE: Duration = Duration::from_secs(60);
        let mut grace = self.grace.lock().await;
        let now = Instant::now();
        match grace.entry(owner) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(now);
                true
            }
            std::collections::hash_map::Entry::Occupied(entry) => {
                if now.duration_since(*entry.get()) < GRACE {
                    true
                } else {
                    entry.remove();
                    false
                }
            }
        }
    }
    async fn clear_grace(&self, owner: i64) {
        self.grace.lock().await.remove(&owner);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Board {
    Classic,
    C3,
    /// The ESP32-P4 board with a 7-inch screen: only the circuit editor has it.
    P4,
}
impl Board {
    fn from_model(model: &str) -> Option<Self> {
        match model {
            "classic" => Some(Self::Classic),
            "c3" => Some(Self::C3),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    board: Board,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Save {
    generation: String,
    path: String,
    revision: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Active {
    generation: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum PendingOpen {
    AwaitingStart,
    Discard,
}

/// Persist the last project, never simulator liveness or the workspace bytes.
/// A Core restart must not lose the worker owner/version needed for revocation.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Project {
    // Without a saved workspace there is no safe way to replay a compiled Start.
    #[serde(default)]
    compiled: bool,
    /// Runs in the circuit editor, not in PICSimLab.
    #[serde(default)]
    studio: bool,
    #[serde(default)]
    generation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_open: Option<PendingOpen>,
    version: String,
    #[serde(default)]
    package_revision: u32,
    board: Board,
    path: Option<String>,
    revision: Option<String>,
}

impl Project {
    fn matches(&self, app: &App) -> bool {
        self.version == app.version && self.package_revision == app.revision
    }

    async fn read(state: &AppState, owner: i64) -> AppResult<Option<Self>> {
        let raw: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
            .bind(format!("{KEY}{owner}"))
            .fetch_optional(&state.db)
            .await?;
        raw.map(|raw| {
            serde_json::from_str(&raw)
                .map_err(|_| AppError::internal("invalid RAST Circuit Studio project metadata"))
        })
        .transpose()
    }

    async fn check_open(
        &mut self,
        state: &AppState,
        user: &AuthUser,
        app: &Arc<App>,
        running: bool,
    ) -> AppResult<()> {
        let check = async {
            recheck(state, user, app).await?;
            let path = self.path.as_deref().ok_or_else(changed)?;
            let revision = self.revision.as_deref().ok_or_else(changed)?;
            files::check_revision(state, user, path, revision).await
        };
        if let Err(error) = check.await {
            // A rejected generation must never become eligible for recovery,
            // even if Stop fails and the file later changes back.
            self.pending_open = Some(PendingOpen::Discard);
            self.record(state, user.id).await?;
            let _ = self.discard_open(state, user.id).await;
            return Err(error);
        }
        // A lost Start reply can rule out a changed snapshot, but cannot
        // confirm one: boot may still be in progress when the file is read.
        if running {
            self.pending_open = None;
            self.record(state, user.id).await?;
        }
        Ok(())
    }

    async fn discard_open(&self, state: &AppState, owner: i64) -> AppResult<()> {
        let worker = Worker::new(state, owner, &self.version, Some(self));
        if worker.generation.is_none() {
            return Err(changed());
        }
        worker.call(Op::Stop, &[]).await?;
        Self::forget(state, owner).await
    }

    async fn forget(state: &AppState, owner: i64) -> AppResult<()> {
        sqlx::query("DELETE FROM settings WHERE key = ?")
            .bind(format!("{KEY}{owner}"))
            .execute(&state.db)
            .await?;
        Ok(())
    }

    async fn record(&self, state: &AppState, owner: i64) -> AppResult<()> {
        let json =
            serde_json::to_string(self).map_err(|_| AppError::internal("cannot encode project"))?;
        db::set_setting(&state.db, &format!("{KEY}{owner}"), &json).await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum RunState {
    Stopped,
    Running,
    // Synthesized only for a failed status probe, never accepted from the wire.
    #[serde(skip_deserializing)]
    Failed,
}

#[derive(Serialize)]
struct Status {
    compiled: bool,
    studio: bool,
    generation: Option<String>,
    state: RunState,
    board: Option<Board>,
    path: Option<String>,
    revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn report(state: RunState, project: Option<Project>) -> Json<Status> {
    let project = project.filter(|p| p.pending_open.is_none());
    Json(Status {
        compiled: project.as_ref().is_some_and(|p| p.compiled),
        studio: project.as_ref().is_some_and(|p| p.studio),
        generation: project
            .as_ref()
            .filter(|_| state == RunState::Running)
            .map(|p| p.generation.clone()),
        state,
        board: project.as_ref().map(|p| p.board),
        path: project.as_ref().and_then(|p| p.path.clone()),
        revision: project.and_then(|p| p.revision),
        error: None,
    })
}

fn installed(state: &AppState) -> Option<Arc<App>> {
    state
        .apps
        .get(APP_ID)
        .filter(|app| app.package_id == APP_ID && app.spec.server.is_none())
}

/// Repeat the session and policy checks after waiting for the account lock,
/// before committing worker output and during long-lived WebSockets.
async fn authorize(state: &AppState, user: &AuthUser) -> AppResult<Arc<App>> {
    let active: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM sessions WHERE id = ? AND user_id = ? AND revoked_at IS NULL AND expires_at > ? AND window_app IS NULL",
    ).bind(&user.session_id).bind(user.id).bind(db::now_ms()).fetch_optional(&state.db).await?;
    if active.is_none() {
        return Err(AppError::Unauthorized("session ended"));
    }
    let current = account(state, user.id)
        .await?
        .ok_or(AppError::Unauthorized("account disabled"))?;
    let app =
        installed(state).ok_or(AppError::Forbidden("RAST Circuit Studio is not installed"))?;
    if current.username != user.username
        || current.role != user.role
        || current.must_change_password
        || current.quota_bytes != user.quota_bytes
        || totp::enrollment_pending(&state.db, current.role, current.id).await?
        || !may_open(state, &current, &app).await?
    {
        return Err(AppError::Forbidden("RAST Circuit Studio access removed"));
    }
    pro::require(state, &pro::CIRCUIT_STUDIO).await?;
    if !installed(state).is_some_and(|now| Arc::ptr_eq(&now, &app)) {
        return Err(AppError::Forbidden("RAST Circuit Studio changed"));
    }
    Ok(app)
}

async fn recheck(state: &AppState, user: &AuthUser, app: &Arc<App>) -> AppResult<()> {
    if !Arc::ptr_eq(&authorize(state, user).await?, app) {
        return Err(AppError::Forbidden("RAST Circuit Studio changed"));
    }
    Ok(())
}

// Worker transport. A control line may share a read with the first bytes of
// a workspace or the RFB greeting. Keep the same BufReader for both phases.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Op {
    Compile,
    Start,
    Stop,
    Status,
    Save,
    Display,
    Touch,
    Prepare,
}

#[derive(Serialize)]
struct Request<'a> {
    generation: Option<&'a str>,
    op: Op,
    owner: i64,
    version: &'a str,
    board: Board,
    size: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    studio: bool,
}

#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    compile_error: bool,
    /// What a build of a circuit project found, by file and line.
    mistakes: Option<serde_json::Value>,
    // Success requires an explicit generation, even when stopped (null).
    // Error replies may omit it entirely.
    #[serde(default, deserialize_with = "generation_field")]
    generation: Option<Option<String>>,
    #[serde(default)]
    conflict: bool,
    ok: bool,
    state: Option<RunState>,
    size: Option<usize>,
    error: Option<String>,
}

fn generation_field<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(input).map(Some)
}

struct Answer {
    generation: Option<String>,
    state: RunState,
    bytes: Vec<u8>,
    mistakes: Option<serde_json::Value>,
    io: BufReader<UnixStream>,
}

fn unavailable(_: std::io::Error) -> AppError {
    AppError::unavailable("RAST Circuit Studio worker is unavailable")
}

async fn exchange(stream: UnixStream, request: Request<'_>, bytes: &[u8]) -> AppResult<Answer> {
    let mut io = BufReader::new(stream);
    let mut line =
        serde_json::to_vec(&request).map_err(|_| AppError::internal("invalid worker request"))?;
    line.push(b'\n');
    io.write_all(&line).await.map_err(unavailable)?;
    io.write_all(bytes).await.map_err(unavailable)?;
    line.clear();
    (&mut io)
        .take(if request.op == Op::Compile {
            64 * 1024
        } else {
            CONTROL_LIMIT
        })
        .read_until(b'\n', &mut line)
        .await
        .map_err(unavailable)?;
    let invalid = || AppError::unavailable("invalid RAST Circuit Studio worker response");
    if line.last() != Some(&b'\n') {
        return Err(invalid());
    }
    let reply: Reply = serde_json::from_slice(&line).map_err(|_| invalid())?;
    if !reply.ok {
        if request.op == Op::Compile {
            // Only explicit compiler diagnostics may leave the worker. Never
            // forward arbitrary worker errors to the 5xx log or the client.
            if reply.compile_error && !reply.conflict {
                if let Some(mistakes) = reply.mistakes.filter(|_| request.studio) {
                    return Ok(Answer {
                        generation: None,
                        state: RunState::Stopped,
                        bytes: Vec::new(),
                        mistakes: Some(mistakes),
                        io,
                    });
                }
                if let Some(message) = reply.error.filter(|e| !e.trim().is_empty()) {
                    return Err(AppError::bad_request(message));
                }
            }
            return Err(AppError::unavailable(
                "RAST Circuit Studio compiler is unavailable",
            ));
        }
        if reply.conflict {
            return Err(changed());
        }
        return Err(AppError::unavailable(reply.error.unwrap_or_else(|| {
            "RAST Circuit Studio worker refused the request".into()
        })));
    }
    let state = reply.state.ok_or_else(invalid)?;
    let size = reply.size.ok_or_else(invalid)?;
    if request.op == Op::Compile
        && (state != RunState::Stopped
            || reply.compile_error
            || reply.conflict
            || reply.error.is_some())
    {
        return Err(invalid());
    }
    let generation = reply.generation.ok_or_else(invalid)?;
    match (state, generation.as_deref()) {
        (RunState::Stopped, None) => (),
        (RunState::Running, Some(id)) if valid_generation(id) => {
            if !matches!(request.op, Op::Status | Op::Prepare) && request.generation != Some(id) {
                return Err(changed());
            }
        }
        _ => return Err(invalid()),
    }
    if size > MAX_PROJECT || matches!(request.op, Op::Save | Op::Compile) != (size > 0) {
        return Err(invalid());
    }
    match request.op {
        Op::Status | Op::Compile | Op::Prepare => (),
        Op::Stop if state != RunState::Stopped => return Err(invalid()),
        Op::Stop => (),
        _ if state != RunState::Running => {
            return Err(AppError::conflict("simulator is not running"))
        }
        _ => (),
    }
    let mut data = vec![0; size];
    io.read_exact(&mut data).await.map_err(unavailable)?;
    Ok(Answer {
        generation,
        state,
        bytes: data,
        mistakes: None,
        io,
    })
}

pub(crate) fn valid_generation(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn editor() -> AppError {
    AppError::conflict("This simulation belongs to the circuit editor")
}

fn changed() -> AppError {
    AppError::conflict("The simulator session has changed")
}

struct Worker<'a> {
    generation: Option<String>,
    socket: &'a Path,
    owner: i64,
    version: &'a str,
    board: Board,
    studio: bool,
}

impl<'a> Worker<'a> {
    fn new(state: &'a AppState, owner: i64, version: &'a str, project: Option<&Project>) -> Self {
        Self {
            socket: &state.config.worker_socket,
            owner,
            version,
            board: project.map_or(Board::Classic, |p| p.board),
            studio: project.is_some_and(|p| p.studio),
            generation: project
                .map(|p| p.generation.clone())
                .filter(|g| valid_generation(g)),
        }
    }

    async fn call(&self, op: Op, bytes: &[u8]) -> AppResult<Answer> {
        if bytes.len() > MAX_PROJECT {
            return Err(AppError::PayloadTooLarge("workspace exceeds 16 MiB"));
        }
        let deadline = match op {
            Op::Compile => Duration::from_secs(160), // 150s worker budget plus transport
            Op::Start | Op::Prepare => Duration::from_secs(180),
            // A question waits for what the worker is doing. A busy disk makes each container take seconds.
            _ => Duration::from_secs(45),
        };
        timeout(deadline, async {
            let io = UnixStream::connect(self.socket.with_file_name("circuit.sock"))
                .await
                .map_err(unavailable)?;
            let request = Request {
                generation: self.generation.as_deref(),
                op,
                owner: self.owner,
                version: self.version,
                board: self.board,
                size: bytes.len(),
                studio: self.studio,
            };
            exchange(io, request, bytes).await
        })
        .await
        .map_err(|_| AppError::unavailable("RAST Circuit Studio worker timed out"))?
    }
}

enum Command {
    Status,
    Start(Start),
    Save(Save),
    Stop(Active),
    Restart(Active),
}

fn probe_error(
    command: &Command,
    project: Option<Project>,
    error: AppError,
) -> AppResult<Json<Status>> {
    if matches!(command, Command::Status) && matches!(error, AppError::Unavailable(_)) {
        let mut status = report(RunState::Failed, project);
        status.0.error = Some(error.public_message());
        return Ok(status);
    }
    Err(error)
}

async fn status(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Status>> {
    execute(state, user, Command::Status).await
}
async fn start(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<Start>,
) -> AppResult<Json<Status>> {
    execute(state, user, Command::Start(req)).await
}
async fn save(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<Save>,
) -> AppResult<Json<Status>> {
    execute(state, user, Command::Save(req)).await
}
async fn stop(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<Active>,
) -> AppResult<Json<Status>> {
    execute(state, user, Command::Stop(req)).await
}
async fn restart(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<Active>,
) -> AppResult<Json<Status>> {
    execute(state, user, Command::Restart(req)).await
}

async fn execute(state: AppState, user: AuthUser, command: Command) -> AppResult<Json<Status>> {
    let guard = state.circuit.lock(user.id).await;
    // A tab closing must not release the lock halfway through a worker call.
    tokio::spawn(async move {
        let _guard = guard;
        let app = authorize(&state, &user).await?;
        let mut project = Project::read(&state, user.id).await?;
        if let Some(pending) = project
            .as_ref()
            .filter(|p| p.pending_open == Some(PendingOpen::Discard))
        {
            if let Err(error) = pending.discard_open(&state, user.id).await {
                return probe_error(&command, None, error);
            }
            project = None;
        }
        let worker = Worker::new(&state, user.id, &app.version, project.as_ref());
        let expected = match &command {
            Command::Stop(active) | Command::Restart(active) => Some(&active.generation),
            Command::Save(save) => Some(&save.generation),
            _ => None,
        };
        if let Some(id) = expected {
            if worker.generation.as_ref() != Some(id)
                || !project.as_ref().is_some_and(|p| p.matches(&app))
            {
                return Err(changed());
            }
        }
        let current = match worker.call(Op::Status, &[]).await {
            Ok(answer) => {
                if answer.state == RunState::Running && answer.generation != worker.generation {
                    return Err(changed());
                }
                answer.state
            }
            Err(error) => return probe_error(&command, project, error),
        };
        let running = current == RunState::Running;
        if expected.is_some() && !running {
            return Err(changed());
        }
        if running && project.as_ref().is_none_or(|p| !p.matches(&app)) {
            return Err(AppError::conflict(
                "simulator version changed; stop it first",
            ));
        }
        if let Some(pending) = project
            .as_mut()
            .filter(|p| p.pending_open == Some(PendingOpen::AwaitingStart))
        {
            if running {
                // Status has confirmed both the generation and package above.
                pending.check_open(&state, &user, &app, true).await?;
            } else {
                Project::forget(&state, user.id).await?;
                project = None;
            }
        }
        match command {
            Command::Status => Ok(report(current, project)),
            Command::Start(req) => {
                if running {
                    return Err(AppError::conflict(
                        "stop the active workspace before starting another",
                    ));
                }
                launch(&state, &user, &app, req, None).await
            }
            Command::Restart(_) => {
                let previous = project
                    .as_ref()
                    .ok_or_else(|| AppError::conflict("start a workspace first"))?;
                if previous.studio {
                    return Err(editor());
                }
                if previous.compiled {
                    return Err(AppError::conflict(
                        "Compile again or save the workspace before restarting",
                    ));
                }
                let req = Start {
                    board: previous.board,
                    path: previous.path.clone(),
                };
                launch(&state, &user, &app, req, Some(&worker)).await
            }
            Command::Save(req) => {
                let mut project =
                    project.ok_or_else(|| AppError::conflict("no active workspace"))?;
                if project.studio {
                    return Err(editor());
                }
                let answer = worker.call(Op::Save, &[]).await?;
                recheck(&state, &user, &app).await?;
                let revision = files::save(
                    &state,
                    &user,
                    &req.path,
                    req.revision.as_deref(),
                    answer.bytes,
                )
                .await?;
                project.compiled = false;
                project.path = Some(req.path);
                project.revision = Some(revision);
                project.record(&state, user.id).await?;
                Ok(report(answer.state, Some(project)))
            }
            Command::Stop(_) => {
                let stopped = worker.call(Op::Stop, &[]).await?;
                Ok(report(stopped.state, project))
            }
        }
    })
    .await?
}

async fn launch(
    state: &AppState,
    user: &AuthUser,
    app: &Arc<App>,
    req: Start,
    previous: Option<&Worker<'_>>,
) -> AppResult<Json<Status>> {
    // Validate before stopping: a file may have moved or become unreadable.
    let (bytes, board, revision) = match &req.path {
        Some(path) => {
            let (bytes, board, revision) = files::load(state, user, path).await?;
            let board = Board::from_model(&board)
                .ok_or_else(|| AppError::bad_request("unsupported workspace board"))?;
            (bytes, board, Some(revision))
        }
        None => (Vec::new(), req.board, None),
    };
    boot(
        state,
        user,
        app,
        previous,
        Workspace {
            bytes,
            board,
            path: req.path,
            revision,
            studio: false,
        },
    )
    .await
}

struct Workspace {
    /// A PICSimLab workspace, or for the circuit editor its diagram and flash.
    bytes: Vec<u8>,
    studio: bool,
    board: Board,
    path: Option<String>,
    revision: Option<String>,
}

async fn boot(
    state: &AppState,
    user: &AuthUser,
    app: &Arc<App>,
    previous: Option<&Worker<'_>>,
    workspace: Workspace,
) -> AppResult<Json<Status>> {
    let Workspace {
        bytes,
        studio,
        board,
        path,
        revision,
    } = workspace;
    recheck(state, user, app).await?;
    if let Some(previous) = previous {
        previous.call(Op::Stop, &[]).await?;
        recheck(state, user, app).await?;
    }
    let mut project = Project {
        compiled: !studio && path.is_none() && !bytes.is_empty(),
        studio,
        pending_open: path.is_some().then_some(PendingOpen::AwaitingStart),
        generation: uuid::Uuid::new_v4().simple().to_string(),
        version: app.version.clone(),
        package_revision: app.revision,
        board,
        path,
        revision,
    };
    // Write intent before contacting the worker, so even a crash between
    // starting and receiving its reply leaves an owner for the reaper.
    project.record(state, user.id).await?;
    let worker = Worker::new(state, user.id, &app.version, Some(&project));
    let answer = worker.call(Op::Start, &bytes).await;
    if project.pending_open.is_some() {
        // exchange accepts a successful Start only for this running generation.
        project.check_open(state, user, app, answer.is_ok()).await?;
    } else if answer.is_ok() {
        if let Err(error) = recheck(state, user, app).await {
            let _ = worker.call(Op::Stop, &[]).await;
            return Err(error);
        }
    }
    Ok(report(answer?.state, Some(project)))
}

/// The public scheme matters too: the same host over HTTP and HTTPS is not
/// the same origin. Never accept a forwarded scheme from an untrusted peer.
fn same_origin(cfg: &crate::config::Config, peer: PeerAddr, headers: &HeaderMap) -> bool {
    if headers.get_all(header::ORIGIN).iter().count() != 1
        || headers
            .get("sec-fetch-site")
            .is_some_and(|s| s.as_bytes() != b"same-origin")
        || !crate::api::terminal::same_origin(headers, cfg)
    {
        return false;
    }
    let Some(origin) = headers.get(header::ORIGIN).and_then(|s| s.to_str().ok()) else {
        return false;
    };
    if let Some(public) = cfg
        .public_url
        .as_deref()
        .and_then(crate::auth::middleware::origin_of)
    {
        return origin.eq_ignore_ascii_case(&public);
    }
    let trusted = cfg.trust_forwarded_headers
        && cfg
            .trusted_proxies
            .iter()
            .any(|net| net.contains(&peer.0.ip()));
    let https = cfg.secure_cookies
        || (trusted
            && headers
                .get("x-forwarded-proto")
                .is_some_and(|s| s.as_bytes() == b"https"));
    let scheme = if https { "https" } else { "http" };
    headers
        .get(header::HOST)
        .and_then(|s| s.to_str().ok())
        .is_some_and(|host| origin.eq_ignore_ascii_case(&format!("{scheme}://{host}")))
}

// Limit pending upgrades independently of the worker's simulator limit.
static DISPLAYS: Semaphore = Semaphore::const_new(32);
async fn display(
    State(state): State<AppState>,
    user: AuthUser,
    peer: PeerAddr,
    uri: Uri,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> AppResult<Response> {
    if uri.query().is_some() || !same_origin(&state.config, peer, &headers) {
        return Err(AppError::Forbidden("open the display from the RAST page"));
    }
    let app = authorize(&state, &user).await?;
    let permit = DISPLAYS
        .try_acquire()
        .map_err(|_| AppError::TooManyRequests {
            retry_after_secs: 10,
            message: "too many displays",
        })?;
    Ok(upgrade
        .max_frame_size(1024 * 1024)
        .max_message_size(1024 * 1024)
        .on_upgrade(move |socket| async move {
            let _permit = permit;
            open_display(socket, state, user, app).await;
        }))
}

fn hello(text: &str) -> Option<(String, String)> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Hello {
        #[serde(rename = "type")]
        kind: String,
        csrf: String,
        generation: String,
    }
    if text.len() > 1024 {
        return None;
    }
    let msg: Hello = serde_json::from_str(text).ok()?;
    (msg.kind == "rast.start" && valid_generation(&msg.generation))
        .then_some((msg.csrf, msg.generation))
}

fn close(code: u16, reason: &'static str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }))
}

fn denied(error: AppError) -> Message {
    match error {
        AppError::Unauthorized(_) => close(4401, "session ended"),
        AppError::Conflict(_) => close(4409, "simulator changed"),
        AppError::Forbidden(_) => close(4403, "access removed"),
        _ => close(1011, "display unavailable"),
    }
}

async fn open_display(mut socket: WebSocket, state: AppState, user: AuthUser, app: Arc<App>) {
    let first = timeout(HANDSHAKE, socket.recv()).await;
    let token = match first {
        Ok(Some(Ok(Message::Text(text)))) => hello(&text),
        _ => None,
    };
    let Some((_, generation)) =
        token.filter(|(t, _)| csrf::verify_token(t, &state.secrets, &user.session_id))
    else {
        let _ = timeout(
            HANDSHAKE,
            socket.send(close(4403, "invalid display handshake")),
        )
        .await;
        return;
    };
    let mut events = state.events.subscribe();
    let attach = async {
        let _guard = state.circuit.lock(user.id).await;
        recheck(&state, &user, &app).await?;
        let project = Project::read(&state, user.id)
            .await?
            .filter(|p| p.pending_open.is_none() && p.matches(&app) && p.generation == generation)
            .ok_or_else(|| AppError::conflict("start the simulator first"))?;
        let worker = Worker::new(&state, user.id, &app.version, Some(&project));
        let answer = worker.call(Op::Display, &[]).await?;
        recheck(&state, &user, &app).await?;
        Ok::<_, AppError>((worker, answer.io))
    };
    let (worker, io) = match timeout(HANDSHAKE, attach).await {
        Ok(Ok(pair)) => pair,
        other => {
            let error = other
                .ok()
                .and_then(Result::err)
                .unwrap_or_else(|| AppError::unavailable("display timed out"));
            let _ = timeout(HANDSHAKE, socket.send(denied(error))).await;
            return;
        }
    };
    if !matches!(
        timeout(
            STALL,
            socket.send(Message::Text(r#"{"type":"rast.ready"}"#.into()))
        )
        .await,
        Ok(Ok(()))
    ) {
        return;
    }

    // Neither a stalled browser nor a stalled worker blocks revalidation.
    // Each pump holds at most one message; a full socket supplies backpressure.
    let (mut sink, mut input) = socket.split();
    let (mut reader, mut writer) = tokio::io::split(io);
    let mut shutdown = Box::pin(state.events.shutdown_signal());
    let reason = {
        let incoming = async {
            loop {
                match timeout(Duration::from_secs(90), input.next()).await {
                    Ok(Some(Ok(Message::Binary(bytes)))) => {
                        if !matches!(timeout(STALL, writer.write_all(&bytes)).await, Ok(Ok(()))) {
                            return close(1011, "display unavailable");
                        }
                    }
                    Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => (),
                    Ok(Some(Ok(Message::Text(_)))) => return close(1003, "binary messages only"),
                    _ => return close(1000, "disconnected"),
                }
            }
        };
        let outgoing = async {
            let mut buf = vec![0; 64 * 1024];
            let mut ping = interval(Duration::from_secs(30));
            ping.set_missed_tick_behavior(MissedTickBehavior::Skip);
            ping.tick().await;
            loop {
                let message = tokio::select! {
                    _ = ping.tick() => Message::Ping(Default::default()),
                    bytes = reader.read(&mut buf) => match bytes {
                        Ok(0) | Err(_) => return close(1001, "display closed"),
                        Ok(n) => Message::Binary(buf[..n].to_vec().into()),
                    },
                };
                if !matches!(timeout(STALL, sink.send(message)).await, Ok(Ok(()))) {
                    return close(1008, "display stalled");
                }
            }
        };
        let watch = async {
            let mut checks = interval(Duration::from_secs(10));
            checks.set_missed_tick_behavior(MissedTickBehavior::Skip);
            checks.tick().await;
            let mut touched = Instant::now();
            loop {
                tokio::select! {
                    _ = checks.tick() => (),
                    event = events.recv() => match event {
                        Ok(e) if !matches!(e.kind.as_str(), "session.changed" | "user.changed" | "access.changed" | "package.changed" | "settings.changed") => continue,
                        Err(RecvError::Closed) => return close(1001, "server stopping"),
                        _ => (),
                    },
                }
                if let Err(error) = recheck(&state, &user, &app).await {
                    return denied(error);
                }
                if touched.elapsed() >= Duration::from_secs(25) {
                    if let Err(error) = worker.call(Op::Touch, &[]).await {
                        return denied(error);
                    }
                    touched = Instant::now();
                }
            }
        };
        tokio::select! {
            reason = incoming => reason,
            reason = outgoing => reason,
            reason = watch => reason,
            _ = &mut shutdown => close(1001, "server stopping"),
        }
    };
    drop((reader, writer));
    let _ = timeout(Duration::from_secs(2), sink.send(reason)).await;
}

/// The worker owns idle expiry and the lab cap. Core only revokes access.
/// Re-read the current project while holding its owner's lock: a start or a
/// save may have finished since the scan began. Retry failed stops next pass.
async fn sweep(state: &AppState, owner: i64) -> AppResult<()> {
    let _guard = state.circuit.lock(owner).await;
    let Some(project) = Project::read(state, owner).await? else {
        return Ok(());
    };
    let app = installed(state);
    if !state.apps.known() {
        return Ok(());
    }
    if project.pending_open == Some(PendingOpen::Discard) {
        return project.discard_open(state, owner).await;
    }
    if let Some(app) =
        app.filter(|app| project.matches(app) && valid_generation(&project.generation))
    {
        if let Some(user) = account(state, owner).await? {
            if !user.must_change_password
                && may_open(state, &user, &app).await?
                && !totp::enrollment_pending(&state.db, user.role, owner).await?
            {
                match pro::require(state, &pro::CIRCUIT_STUDIO).await {
                    Ok(()) => {
                        state.circuit.clear_grace(owner).await;
                        return Ok(());
                    }
                    Err(AppError::Unavailable(_))
                        if state.apps.get("pro").is_some()
                            && state.circuit.transient_grace(owner).await =>
                    {
                        return Ok(())
                    }
                    Err(_) => (),
                }
            }
        }
    }
    // The installed list is cleared at shutdown, not just on uninstall.
    if !state.apps.known() {
        return Ok(());
    }
    let mut worker = Worker::new(state, owner, &project.version, Some(&project));
    // Resolve pre-generation records without ever issuing an unscoped stop.
    if worker.generation.is_none() {
        worker.generation = worker.call(Op::Status, &[]).await?.generation;
    }
    if worker.generation.is_some() {
        worker.call(Op::Stop, &[]).await?;
    }
    Project::forget(state, owner).await
}

pub(crate) fn spawn_reaper(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let mut ticks = interval(Duration::from_secs(15));
        ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut shutdown = Box::pin(state.events.shutdown_signal());
        loop {
            tokio::select! {
                _ = ticks.tick() => (),
                _ = &mut shutdown => break,
            }
            if !state.apps.known() {
                continue;
            }
            let Ok(keys) = sqlx::query_scalar::<_, String>(
                "SELECT key FROM settings WHERE key GLOB 'circuit.workspace.*'",
            )
            .fetch_all(&state.db)
            .await
            else {
                continue;
            };
            let owners = keys
                .into_iter()
                .filter_map(|key| key.strip_prefix(KEY)?.parse::<i64>().ok());
            futures::stream::iter(owners).for_each_concurrent(8, |owner| {
                let state = &state;
                async move {
                    if let Err(error) = sweep(state, owner).await {
                        tracing::warn!(owner, %error, "RAST Circuit Studio access check failed; retrying");
                    }
                }
            }).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use serde_json::json;
    use tokio::net::UnixListener;

    #[test]
    fn display_requires_the_exact_origin_and_a_strict_hello() {
        let cfg = crate::config::Config::from_parts(None, Default::default(), |_| None).unwrap();
        let peer = PeerAddr("127.0.0.1:80".parse().unwrap());
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "desktop.test:8720".parse().unwrap());
        assert!(!same_origin(&cfg, peer, &headers));
        for bad in [
            "null",
            "https://desktop.test:8720",
            "http://other.test:8720",
            "http://desktop.test:8720/path",
        ] {
            headers.insert(header::ORIGIN, bad.parse().unwrap());
            assert!(!same_origin(&cfg, peer, &headers));
        }
        headers.insert(header::ORIGIN, "http://desktop.test:8720".parse().unwrap());
        assert!(same_origin(&cfg, peer, &headers));
        headers.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(!same_origin(&cfg, peer, &headers));
        assert_eq!(
            hello(
                r#"{"type":"rast.start","csrf":"token","generation":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#
            ),
            Some(("token".into(), "a".repeat(32)))
        );
        assert!(hello(r#"{"type":"rast.start","csrf":"token","owner":1}"#).is_none());
        assert!(hello(r#"{"type":"rast.ready","csrf":"token"}"#).is_none());
        assert!(serde_json::from_value::<Start>(json!({"board":"c3", "owner": 1})).is_err());
        assert!(serde_json::from_value::<Start>(json!({"board":"other"})).is_err());
    }

    #[tokio::test]
    async fn locking_is_local_to_one_account() {
        let accounts = Accounts::default();
        let first = accounts.lock(1).await;
        let _second = accounts.lock(2).await;
        assert!(accounts.locks.lock().await[&1].try_lock().is_err());
        drop(first);
        assert!(accounts.locks.lock().await[&1].try_lock().is_ok());
    }

    async fn with_reply(op: Op, reply: &[u8]) -> AppResult<Answer> {
        let (socket, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(reply).await.unwrap();
        peer.shutdown().await.unwrap();
        let req = Request {
            generation: (op != Op::Compile).then_some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            op,
            owner: 7,
            version: "1.2.3",
            board: Board::C3,
            size: 0,
            studio: false,
        };
        exchange(socket, req, &[]).await
    }

    #[tokio::test]
    async fn preserves_bytes_after_control_line_and_checks_lengths() {
        let mut answer = with_reply(
            Op::Display,
            b"{\"ok\":true,\"state\":\"running\",\"generation\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"size\":0}\nRFB 003.008\n",
        )
        .await
        .unwrap();
        let mut banner = [0; 12];
        answer.io.read_exact(&mut banner).await.unwrap();
        assert_eq!(&banner, b"RFB 003.008\n");
        let save = with_reply(
            Op::Save,
            b"{\"ok\":true,\"state\":\"running\",\"generation\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"size\":4}\nPK\x03\x04",
        )
        .await
        .unwrap();
        assert_eq!(save.bytes, b"PK\x03\x04");
        for op in [Op::Display, Op::Save, Op::Start, Op::Touch] {
            assert!(matches!(with_reply(op, b"{\"ok\":true,\"state\":\"running\",\"generation\":\"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\",\"size\":0}\n").await, Err(AppError::Conflict(_))));
        }
        for invalid in [
            "{\"ok\":false,\"error\":\"not running\"}\n",
            "{\"ok\":true,\"state\":\"running\",\"generation\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"size\":16777217}\n",
            "{\"ok\":true,\"state\":\"running\",\"generation\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"size\":2}\nx",
            "{\"ok\":true,\"state\":\"running\",\"generation\":\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\",\"size\":1}",
        ] {
            assert!(with_reply(Op::Save, invalid.as_bytes()).await.is_err());
        }
    }

    #[tokio::test]
    async fn compile_wire_requires_stopped_output_and_surfaces_only_compile_errors() {
        let ok = with_reply(
            Op::Compile,
            b"{\"ok\":true,\"state\":\"stopped\",\"generation\":null,\"size\":4}\nPK\x03\x04",
        )
        .await
        .unwrap();
        assert_eq!(ok.state, RunState::Stopped);
        assert_eq!(ok.bytes, b"PK\x03\x04");
        let error = with_reply(
            Op::Compile,
            br#"{"ok":false,"compile_error":true,"error":"compiler: failed"}
"#,
        )
        .await;
        assert!(
            matches!(error, Err(AppError::BadRequest(message)) if message == "compiler: failed")
        );
        let unavailable = with_reply(
            Op::Compile,
            br#"{"ok":false,"error":"private worker detail"}
"#,
        )
        .await;
        assert!(
            matches!(unavailable, Err(AppError::Unavailable(message)) if message.contains("compiler"))
        );
        for bad in [
            &br#"{"ok":true,"state":"running","generation":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","size":1}
X"#[..],
            &br#"{"ok":true,"state":"stopped","generation":null,"size":0}
"#[..],
            &br#"{"ok":true,"state":"stopped","size":1}
X"#[..],
        ] {
            assert!(with_reply(Op::Compile, bad).await.is_err());
        }
    }

    #[tokio::test]
    async fn core_routes_use_the_authenticated_owner_and_stop_on_uninstall() {
        use crate::api::apps::access_test_support::TestServer;
        let dir = tempfile::tempdir().unwrap();
        let listener = UnixListener::bind(dir.path().join("circuit.sock")).unwrap();
        let server = TestServer::start_with_docker(&dir.path().join("worker.sock")).await;
        let password = &format!("Pw-{}!a", uuid::Uuid::new_v4());
        let owner = server
            .create_user("circuittest", password, crate::auth::Role::Admin)
            .await;
        let session = server.login("circuittest", password).await;
        let url = "/api/circuit-studio/v1/start";
        let status = "/api/circuit-studio/v1/status";
        assert_eq!(server.get_anon(status).await.0, StatusCode::UNAUTHORIZED);
        assert_eq!(server.get(status, &session).await.0, StatusCode::FORBIDDEN);
        let spec =
            serde_json::from_value(json!({"id": APP_ID, "window": {"sdk":1,"entry":"app.js"}}))
                .unwrap();
        server
            .state
            .apps
            .insert_for_tests(App::for_tests(APP_ID, spec, dir.path().to_owned()));
        let body = Some(json!({"board":"c3"}));
        assert_eq!(
            server
                .request("POST", url, body.clone(), session.headers())
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            server.get(status, &session).await.0,
            StatusCode::SERVICE_UNAVAILABLE
        );
        let pro = pro::tests::fixture(&server.state, false);
        for (op, data) in [
            ("source/open", json!({"path":"/x.cpp"})),
            ("source/save", json!({"path":"/x.cpp", "source":"test"})),
            ("compile-run", json!({"source":"test","board":"classic"})),
            ("studio/run", json!({"files":{},"diagram":{},"board":"c3"})),
            ("studio/prepare", json!({})),
            ("start", json!({"board":"classic"})),
            ("save", json!({"path":"/lab.pzw", "generation":"stale"})),
            ("restart", json!({"generation":"stale"})),
            ("stop", json!({"generation":"stale"})),
        ] {
            let (code, _, result) = server
                .request(
                    "POST",
                    &format!("/api/circuit-studio/v1/{op}"),
                    Some(data),
                    session.headers_with_csrf(),
                )
                .await;
            assert_eq!(code, StatusCode::FORBIDDEN);
            assert_eq!(
                result["error"]["message"],
                "RAST Circuit Studio requires an active RAST Pro license."
            );
        }
        assert_eq!(server.get(status, &session).await.0, StatusCode::FORBIDDEN);
        assert!(Project::read(&server.state, owner).await.unwrap().is_none());
        pro.send(true).unwrap();
        // Only the Unix peers are fixtures; auth, router, app host and DB are real.
        let broker = tokio::spawn(async move {
            let mut generation = None;
            for (op, board, state) in [
                ("status", "classic", "stopped"),
                ("start", "c3", "running"),
                ("status", "c3", "running"),
                ("stop", "c3", "stopped"),
                ("stop", "c3", "stopped"),
                ("stop", "c3", "stopped"),
                ("stop", "c3", "stopped"),
            ] {
                let (io, _) = listener.accept().await.unwrap();
                let mut io = BufReader::new(io);
                let mut line = String::new();
                io.read_line(&mut line).await.unwrap();
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                if op == "start" {
                    let id = request["generation"].as_str().unwrap();
                    assert!(valid_generation(id));
                    generation = Some(id.to_owned());
                }
                assert_eq!(
                    request,
                    json!({"op":op,"owner":owner,"version":"1.0.0","board":board,"size":0,"generation":generation})
                );
                let reply = json!({"ok":true,"state":state,"size":0,"generation":(state=="running").then_some(&generation)});
                io.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            }
        });
        let (code, _, result) = server
            .request("POST", url, body.clone(), session.headers_with_csrf())
            .await;
        assert_eq!(code, StatusCode::OK, "{result}");
        assert_eq!(
            result,
            json!({"state":"running","compiled":false,"studio":false,"board":"c3","path":null,"revision":null,"generation":result["generation"]})
        );
        assert_eq!(
            server
                .request("POST", url, body, session.headers_with_csrf())
                .await
                .0,
            StatusCode::CONFLICT
        );
        let state = &server.state;
        sweep(state, owner).await.unwrap();
        let project = Project::read(state, owner).await.unwrap().unwrap();
        pro.send(false).unwrap();
        sweep(state, owner).await.unwrap();
        assert!(Project::read(state, owner).await.unwrap().is_none());
        project.record(state, owner).await.unwrap();
        pro.send(true).unwrap();
        let app = installed(state).unwrap();
        let mut updated = App::for_tests(APP_ID, app.spec.clone(), dir.path().to_owned());
        Arc::get_mut(&mut updated).unwrap().version = "2.0.0".into();
        state.apps.insert_for_tests(updated);
        sweep(state, owner).await.unwrap();
        assert!(Project::read(state, owner).await.unwrap().is_none());
        state.apps.insert_for_tests(app);
        state.apps.remove_for_tests("pro");
        project.record(state, owner).await.unwrap();
        sweep(state, owner).await.unwrap();
        assert!(Project::read(state, owner).await.unwrap().is_none());
        project.record(state, owner).await.unwrap();
        server.state.apps.remove_for_tests(APP_ID);
        sweep(&server.state, owner).await.unwrap();
        assert!(Project::read(&server.state, owner).await.unwrap().is_none());
        timeout(HANDSHAKE, broker).await.unwrap().unwrap();
    }
}
