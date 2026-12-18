//! The terminal helper: shells that outlive their browser tab. See
//! [`crate::terminal`] for the design.
//!
//! Each shell runs on its own pseudo terminal, owned by a task that keeps its
//! recent output and forwards it to at most one viewer at a time. What a
//! shell *is* comes from a [`Launcher`]: `rast terminal helper` (root, from
//! `rast-terminal.service`) starts login shells of its own account
//! ([`HostLauncher`]); the Docker worker starts shells in per-account
//! sandbox containers (`crate::worker::sandbox`).

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    ffi::{CStr, CString},
    os::{
        fd::{AsRawFd, OwnedFd},
        unix::{fs::PermissionsExt, process::ExitStatusExt},
    },
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::Duration,
};

use async_trait::async_trait;
use rand::RngCore;
use serde_json::{json, Value};
use tokio::{
    io::{unix::AsyncFd, AsyncWriteExt, BufReader},
    net::{unix::OwnedWriteHalf, UnixListener, UnixStream},
    process::{Child, Command},
    sync::{mpsc, oneshot},
    time::Instant,
};

use super::{
    socket_path, valid_env, valid_run_id, valid_session_id, AppAction, HardwareAction, Request,
    RunOutput, SessionAction, SessionInfo, DEFAULT_PEER_USER, DETACHED_IDLE, MAX_LINE,
    MAX_RUN_COMMAND, MAX_RUN_SECS, MAX_SESSIONS, RUN_OUTPUT, SCROLLBACK,
};
use crate::{
    docker::exec::{clamp_size, read_frame, read_line_capped, write_frame, Frame},
    hardware::{
        metrics::{Metrics, MetricsAnswer},
        probe::{Answer, Prober},
    },
    pty::{open_pty, read_fd, set_nonblocking, set_window_size, spawn_on_pty, write_fd},
};

/// Bytes read from a terminal at a time.
const READ_CHUNK: usize = 16 * 1024;
/// Keyboard bytes waiting for the shell; more is dropped (a huge paste).
const MAX_PENDING_INPUT: usize = 1024 * 1024;
/// After the shell exits, its last output is forwarded for at most this long.
const EXIT_DRAIN: Duration = Duration::from_millis(500);
/// After a hang-up, the shell gets this long to end before it is killed.
const HANGUP_GRACE: Duration = Duration::from_secs(3);
/// A viewer that does not take output for this long is detached.
const VIEWER_STALL: Duration = Duration::from_secs(10);
/// The first request line must arrive within this time.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const DEFAULT_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/snap/bin";

/// How shells are started: the helper's own account's login shell.
#[derive(Debug, Clone)]
pub struct ShellSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub user: String,
    pub home: PathBuf,
    pub path: String,
    pub lang: String,
}

impl ShellSpec {
    /// A login shell of the account this process runs as.
    pub fn for_current_user() -> Result<Self, String> {
        // SAFETY: geteuid never fails.
        let uid = unsafe { libc::geteuid() };
        let account = passwd_by_uid(uid).ok_or_else(|| format!("no passwd entry for uid {uid}"))?;
        let usable = |shell: &Path| {
            shell.is_absolute()
                && shell.exists()
                && !matches!(
                    shell.file_name().and_then(|n| n.to_str()),
                    Some("nologin" | "false")
                )
        };
        let program = [account.shell.clone(), "/bin/bash".into(), "/bin/sh".into()]
            .into_iter()
            .find(|shell| usable(shell))
            .ok_or("no usable shell (bash or sh) on this system")?;
        let lang = std::env::var("LANG")
            .ok()
            .filter(|lang| !lang.is_empty() && lang.chars().all(|c| c.is_ascii_graphic()))
            .unwrap_or_else(|| "C.UTF-8".into());
        Ok(Self {
            program,
            args: vec!["-l".into()],
            user: account.name,
            home: account.home,
            path: DEFAULT_PATH.into(),
            lang,
        })
    }

    fn command(&self, rast_user: &str) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(&self.args)
            .env_clear()
            .env("HOME", &self.home)
            .env("USER", &self.user)
            .env("LOGNAME", &self.user)
            .env("SHELL", &self.program)
            .env("PATH", &self.path)
            .env("LANG", &self.lang)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            // Who opened it, for prompts and scripts (audit is the server's).
            .env("RAST_USER", rast_user)
            .current_dir(if self.home.is_dir() {
                self.home.as_path()
            } else {
                Path::new("/")
            });
        command
    }
}

/// What the helper's shells are, and how they start.
#[async_trait]
pub trait Launcher: Send + Sync + 'static {
    /// Fields added to the `status` answer (`user`: who the shells run as).
    async fn status(&self) -> Value;
    /// Get ready to start shells for `owner` without waiting (sandboxes:
    /// build the image in the background). Answers like [`Self::status`].
    async fn prepare(&self, owner: i64, owner_name: &str) -> Result<Value, Refusal> {
        let _ = (owner, owner_name);
        Ok(self.status().await)
    }
    /// The command of a new shell for `owner`, run on the shell's terminal.
    async fn command(&self, owner: i64, owner_name: &str) -> Result<Command, Refusal>;
    /// The command that runs `script` once for `owner` in a login shell
    /// without a terminal (stdin empty), with `env` besides the shell's own
    /// variables, within `timeout` (the helper also stops it then; launchers
    /// whose processes the helper cannot stop by itself, such as containers,
    /// stop it inside too).
    async fn run_command(
        &self,
        owner: i64,
        owner_name: &str,
        script: &str,
        env: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> Result<Command, Refusal>;
    /// The memory and cores `owner`'s shells get from now on, sent with
    /// each shell and command; the root helper's shells have none.
    async fn set_limits(&self, owner: i64, limits: crate::resources::Limits) {
        let _ = (owner, limits);
    }
    /// Whether the shell's foreground program can be read from `/proc`
    /// (not for shells inside containers).
    fn shows_program(&self) -> bool {
        true
    }
    /// Whether it works on the server's own files ([`Request::Files`]): the
    /// root helper only, never the sandboxes' worker.
    fn serves_files(&self) -> bool {
        false
    }
    /// The hardware probe ([`Request::Hardware`]): the root helper only,
    /// never the sandboxes' worker. `skip` lists the devices (checked keys)
    /// whose test encodes are left out.
    async fn hardware(&self, skip: Vec<String>) -> Result<Arc<Answer>, Refusal> {
        let _ = skip;
        Err(Refusal::new(
            "unsupported",
            "hardware probes come from the root helper",
        ))
    }
    /// The GPU metrics unit's latest sample ([`Request::Hardware`] with
    /// `metrics`): the root helper only, never the sandboxes' worker.
    async fn gpu_metrics(&self, interval: u32) -> Result<MetricsAnswer, Refusal> {
        let _ = interval;
        Err(Refusal::new(
            "unsupported",
            "GPU metrics come from the root helper",
        ))
    }
    /// Unpacks NVIDIA's downloaded installer into RAST's library folder
    /// ([`Request::Hardware`] with `nvidia-libs`): the root helper only,
    /// never the sandboxes' worker.
    async fn nvidia_libs(
        &self,
        version: &str,
        arch: crate::hardware::makeself::Arch,
        sha256: &str,
        want: crate::hardware::makeself::Want,
    ) -> Result<Value, Refusal> {
        let _ = (version, arch, sha256, want);
        Err(Refusal::new(
            "unsupported",
            "NVIDIA libraries come from the root helper",
        ))
    }
    /// An app server's user, folders or unit ([`Request::App`]): the root
    /// helper only, never the sandboxes' worker.
    async fn app(&self, action: AppAction) -> Result<Value, Refusal> {
        let _ = action;
        Err(Refusal::new(
            "unsupported",
            "app servers come from the root helper",
        ))
    }
    /// Browser sessions ([`Request::Session`]): the root helper only, never
    /// the sandboxes' worker.
    async fn session(&self, action: SessionAction) -> Result<Value, Refusal> {
        let _ = action;
        Err(Refusal::new(
            "unsupported",
            "browser sessions come from the root helper",
        ))
    }
    /// `owner` lost access: their shells were ended, clean up after them.
    async fn forget(&self, owner: i64) {
        let _ = owner;
    }
}

/// Login shells of the helper's own account (root on a server).
pub struct HostLauncher(pub ShellSpec);

#[async_trait]
impl Launcher for HostLauncher {
    async fn status(&self) -> Value {
        let mut status = json!({
            "user": self.0.user,
            "files": super::FILES_VERSION,
            "hardware": super::HARDWARE_VERSION,
        });
        #[cfg(target_os = "linux")]
        {
            status["apps"] = json!(super::APPS_VERSION);
            // Not `sessions`: that key counts open shells.
            status["session"] = json!(super::SESSION_VERSION);
        }
        status
    }

    #[cfg(target_os = "linux")]
    async fn app(&self, action: AppAction) -> Result<Value, Refusal> {
        super::apps::serve_host(action).await
    }

    #[cfg(target_os = "linux")]
    async fn session(&self, action: SessionAction) -> Result<Value, Refusal> {
        super::sessions::serve_host(action).await
    }

    fn serves_files(&self) -> bool {
        true
    }

    async fn hardware(&self, skip: Vec<String>) -> Result<Arc<Answer>, Refusal> {
        probe_with(HOST_PROBER.clone(), skip).await
    }

    async fn gpu_metrics(&self, interval: u32) -> Result<MetricsAnswer, Refusal> {
        metrics_with(host_metrics()?, interval).await
    }

    async fn nvidia_libs(
        &self,
        version: &str,
        arch: crate::hardware::makeself::Arch,
        sha256: &str,
        want: crate::hardware::makeself::Want,
    ) -> Result<Value, Refusal> {
        let libs = host_nvidia_libs()?;
        let (version, sha256) = (version.to_string(), sha256.to_string());
        nvidia_libs_with(libs, version, arch, sha256, want).await
    }

    async fn command(&self, _owner: i64, owner_name: &str) -> Result<Command, Refusal> {
        Ok(self.0.command(owner_name))
    }

    async fn run_command(
        &self,
        _owner: i64,
        owner_name: &str,
        script: &str,
        env: &BTreeMap<String, String>,
        _timeout: Duration,
    ) -> Result<Command, Refusal> {
        let mut command = self.0.command(owner_name);
        command.arg("-c").arg(script);
        quiet_env(&mut command);
        command.envs(env);
        Ok(command)
    }
}

/// The root helper's prober: one for the process, so a probe that arrives
/// during another one gets that probe's answer.
static HOST_PROBER: LazyLock<Arc<Prober>> = LazyLock::new(|| Arc::new(Prober::system()));

/// Runs `prober` off the async threads (it waits for transient units).
async fn probe_with(prober: Arc<Prober>, skip: Vec<String>) -> Result<Arc<Answer>, Refusal> {
    tokio::task::spawn_blocking(move || prober.run_skipping(&skip))
        .await
        .map_err(|_| Refusal::new("failed", "the hardware probe stopped unexpectedly"))
}

/// The root helper's metrics side: loaded on the first request (RAST's
/// config for the folders) and kept until the helper restarts. It has its
/// own lock, so a probe that runs never holds a metrics request back.
static HOST_METRICS: std::sync::Mutex<Option<Arc<Metrics>>> = std::sync::Mutex::new(None);

fn host_metrics() -> Result<Arc<Metrics>, Refusal> {
    let mut slot = HOST_METRICS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(metrics) = &*slot {
        return Ok(metrics.clone());
    }
    let metrics = Arc::new(
        Metrics::system().map_err(|e| Refusal::new("unavailable", format!("GPU metrics: {e}")))?,
    );
    *slot = Some(metrics.clone());
    Ok(metrics)
}

/// Answers a metrics request off the async threads (it waits for
/// `systemctl`).
async fn metrics_with(metrics: Arc<Metrics>, interval: u32) -> Result<MetricsAnswer, Refusal> {
    tokio::task::spawn_blocking(move || metrics.request(interval))
        .await
        .map_err(|_| Refusal::new("failed", "the GPU metrics request stopped unexpectedly"))
}

/// The root helper's NVIDIA library side: loaded on the first request (RAST's
/// config for the data folder) and kept until the helper restarts.
static HOST_NVIDIA: std::sync::Mutex<Option<Arc<crate::hardware::nvidia_dir::NvidiaLibs>>> =
    std::sync::Mutex::new(None);

fn host_nvidia_libs() -> Result<Arc<crate::hardware::nvidia_dir::NvidiaLibs>, Refusal> {
    let mut slot = HOST_NVIDIA.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(libs) = &*slot {
        return Ok(libs.clone());
    }
    let libs = Arc::new(
        crate::hardware::nvidia_dir::NvidiaLibs::system()
            .map_err(|e| Refusal::new("unavailable", format!("NVIDIA libraries: {e}")))?,
    );
    *slot = Some(libs.clone());
    Ok(libs)
}

/// Runs an unpack off the async threads (it waits for a unit) and answers
/// `{ok, version, files, removed}`.
async fn nvidia_libs_with(
    libs: Arc<crate::hardware::nvidia_dir::NvidiaLibs>,
    version: String,
    arch: crate::hardware::makeself::Arch,
    sha256: String,
    want: crate::hardware::makeself::Want,
) -> Result<Value, Refusal> {
    let done = tokio::task::spawn_blocking(move || libs.serve(&version, arch, &sha256, want))
        .await
        .map_err(|_| Refusal::new("failed", "the NVIDIA unpack stopped unexpectedly"))?;
    match done {
        Ok(answer) => {
            let mut value = serde_json::to_value(&answer)
                .map_err(|_| Refusal::new("failed", "the NVIDIA answer could not be written"))?;
            value["ok"] = json!(true);
            Ok(value)
        }
        Err(failure) => Err(Refusal::new(failure.code, failure.message)),
    }
}

/// No colours, pagers or prompts in output nobody watches live.
pub fn quiet_env(command: &mut Command) {
    command
        .env("TERM", "dumb")
        .env("PAGER", "cat")
        .env("GIT_PAGER", "cat")
        .env("SYSTEMD_PAGER", "")
        .env("NO_COLOR", "1")
        .env("DEBIAN_FRONTEND", "noninteractive")
        .env_remove("COLORTERM");
}

/// Run a launcher's command to the end (or until `timeout`, then its whole
/// process group is killed) and keep up to [`RUN_OUTPUT`] of each stream.
pub async fn run_once(mut command: Command, timeout: Duration) -> RunOutput {
    use std::process::Stdio;
    use tokio::io::AsyncReadExt;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return RunOutput {
                stderr: format!("cannot start the shell: {error}"),
                ..RunOutput::default()
            }
        }
    };
    let pid = child.id();
    async fn keep(stream: Option<impl tokio::io::AsyncRead + Unpin>) -> (Vec<u8>, bool) {
        let mut kept = Vec::new();
        let mut truncated = false;
        let Some(mut stream) = stream else {
            return (kept, truncated);
        };
        let mut buffer = [0u8; 8192];
        loop {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = RUN_OUTPUT.saturating_sub(kept.len());
                    kept.extend_from_slice(&buffer[..n.min(room)]);
                    truncated |= n > room;
                }
            }
        }
        (kept, truncated)
    }
    let out = tokio::spawn(keep(child.stdout.take()));
    let err = tokio::spawn(keep(child.stderr.take()));
    let (status, timed_out) = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => (status.ok(), false),
        Err(_) => {
            if let Some(pid) = pid.and_then(|p| i32::try_from(p).ok()) {
                // SAFETY: signalling the process group this helper started.
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
            }
            let _ = child.kill().await;
            (None, true)
        }
    };
    // Programs that left the group may hold the pipes open: stop waiting.
    let collect = |task: tokio::task::JoinHandle<(Vec<u8>, bool)>| async move {
        match tokio::time::timeout(Duration::from_secs(2), task).await {
            Ok(Ok(kept)) => kept,
            _ => (Vec::new(), true),
        }
    };
    let (stdout, cut_out) = collect(out).await;
    let (stderr, cut_err) = collect(err).await;
    RunOutput {
        exit_code: status.and_then(|s| s.code()),
        stdout: clean_output(&stdout),
        stderr: clean_output(&stderr),
        truncated: cut_out || cut_err,
        timed_out,
        env_dropped: false,
    }
}

/// Text of a command's output: escape sequences and control characters
/// removed, a line redrawn with carriage returns kept as last drawn.
pub fn clean_output(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // CSI (`ESC [ … final`), OSC (`ESC ] … BEL/ST`) or a two-character escape.
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.peek() == Some(&'\\')) {
                            if c == '\u{1b}' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
            continue;
        }
        if c == '\n' || c == '\t' || c == '\r' || !c.is_control() {
            plain.push(c);
        }
    }
    plain
        .split('\n')
        .map(|line| {
            line.trim_end_matches('\r')
                .rsplit('\r')
                .next()
                .unwrap_or("")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// How many shells a helper keeps open.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// On the whole server.
    pub total: usize,
    /// Per account.
    pub per_owner: usize,
}

impl Limits {
    /// The root helper's limits.
    pub const HOST: Self = Self {
        total: MAX_SESSIONS,
        per_owner: MAX_SESSIONS,
    };
}

// ---------------------------------------------------------------------------
// Sessions

enum Cmd {
    Attach {
        viewer: Viewer,
        cols: u16,
        rows: u16,
        reply: oneshot::Sender<Vec<u8>>,
    },
    Input {
        viewer: u64,
        bytes: Vec<u8>,
    },
    Resize {
        viewer: u64,
        cols: u16,
        rows: u16,
    },
    Detach {
        viewer: u64,
    },
    Kill,
}

enum Out {
    Data(Vec<u8>),
    Exit(i32),
    Detached,
}

struct Viewer {
    id: u64,
    tx: mpsc::Sender<Out>,
}

struct SessionHandle {
    id: String,
    owner: i64,
    number: u32,
    created_at: i64,
    pid: u32,
    attached: AtomicBool,
    cmd: mpsc::Sender<Cmd>,
}

impl SessionHandle {
    fn info(&self) -> SessionInfo {
        SessionInfo {
            id: self.id.clone(),
            number: self.number,
            created_at: self.created_at,
            attached: self.attached.load(Ordering::Relaxed),
            program: foreground_program(self.pid).unwrap_or_default(),
        }
    }
}

/// Recent output, trimmed from the front.
struct Scrollback {
    bytes: VecDeque<u8>,
    limit: usize,
    trimmed: bool,
}

impl Scrollback {
    fn new(limit: usize) -> Self {
        Self {
            bytes: VecDeque::new(),
            limit,
            trimmed: false,
        }
    }

    fn push(&mut self, data: &[u8]) {
        self.bytes.extend(data);
        if self.bytes.len() > self.limit {
            let excess = self.bytes.len() - self.limit;
            self.bytes.drain(..excess);
            self.trimmed = true;
        }
    }

    /// What a new viewer is shown: once trimmed, from the first full line
    /// (never from the middle of a character or an escape sequence).
    fn snapshot(&mut self) -> Vec<u8> {
        let bytes = self.bytes.make_contiguous();
        let start = if self.trimmed {
            bytes.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1)
        } else {
            0
        };
        bytes[start..].to_vec()
    }
}

/// The shells of this helper.
pub struct Helper {
    launcher: Arc<dyn Launcher>,
    limits: Limits,
    sessions: Mutex<HashMap<String, Arc<SessionHandle>>>,
    viewers: AtomicU64,
    /// Commands started with a run id, by (account, id).
    runs: Mutex<HashMap<(i64, String), KeptRun>>,
}

/// Finished commands kept for [`Request::RunResult`]: at most this many …
const KEPT_RUNS: usize = 64;
/// … for at most this long after they end.
const KEEP_RUN: Duration = Duration::from_secs(3600);

/// A command started with a run id: its answer once it ends.
type KeptRun = tokio::sync::watch::Receiver<Option<(RunOutput, Instant)>>;

/// Why a request was refused: a stable `code` and a message for people.
#[derive(Debug)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

impl Refusal {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl Helper {
    pub fn new(launcher: Arc<dyn Launcher>, limits: Limits) -> Arc<Self> {
        Arc::new(Self {
            launcher,
            limits,
            sessions: Mutex::new(HashMap::new()),
            viewers: AtomicU64::new(1),
            runs: Mutex::new(HashMap::new()),
        })
    }

    fn kept_runs(&self) -> std::sync::MutexGuard<'_, HashMap<(i64, String), KeptRun>> {
        self.runs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Keep `run` under (`owner`, `id`); false when that id is taken. Old
    /// answers go first.
    fn keep_run(&self, owner: i64, id: &str, run: KeptRun) -> bool {
        let mut runs = self.kept_runs();
        runs.retain(|_, run| {
            run.borrow()
                .as_ref()
                .is_none_or(|(_, ended)| ended.elapsed() < KEEP_RUN)
        });
        let mut ended: Vec<((i64, String), Instant)> = runs
            .iter()
            .filter_map(|(key, run)| run.borrow().as_ref().map(|(_, at)| (key.clone(), *at)))
            .collect();
        if ended.len() >= KEPT_RUNS {
            ended.sort_by_key(|(_, at)| *at);
            for (key, _) in ended.iter().take(ended.len() + 1 - KEPT_RUNS) {
                runs.remove(key);
            }
        }
        let key = (owner, id.to_string());
        if runs.contains_key(&key) {
            return false;
        }
        runs.insert(key, run);
        true
    }

    fn kept_run(&self, owner: i64, id: &str) -> Option<KeptRun> {
        self.kept_runs().get(&(owner, id.to_string())).cloned()
    }

    /// Accounts that have shells open.
    pub fn owners(&self) -> Vec<i64> {
        let mut owners: Vec<i64> = self.lock().values().map(|s| s.owner).collect();
        owners.sort_unstable();
        owners.dedup();
        owners
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<SessionHandle>>> {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn list(&self, owner: i64) -> Vec<SessionInfo> {
        let mut sessions: Vec<SessionInfo> = self
            .lock()
            .values()
            .filter(|s| s.owner == owner)
            .map(|s| s.info())
            .collect();
        sessions.sort_by_key(|s| (s.number, s.created_at));
        sessions
    }

    fn find(&self, owner: i64, id: &str) -> Option<Arc<SessionHandle>> {
        self.lock().get(id).filter(|s| s.owner == owner).cloned()
    }

    async fn kill(&self, owner: i64, id: &str) -> bool {
        let Some(session) = self.find(owner, id) else {
            return false;
        };
        let _ = session.cmd.send(Cmd::Kill).await;
        true
    }

    async fn kill_user(&self, owner: i64) -> usize {
        let sessions: Vec<_> = self
            .lock()
            .values()
            .filter(|s| s.owner == owner)
            .cloned()
            .collect();
        for session in &sessions {
            let _ = session.cmd.send(Cmd::Kill).await;
        }
        // Let the shells hang up before cleaning up after them.
        for _ in 0..40 {
            if !self.lock().values().any(|s| s.owner == owner) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.launcher.forget(owner).await;
        sessions.len()
    }

    /// Refuse a new shell for `owner` when a limit is reached.
    fn check_limits(&self, owner: i64) -> Result<(), Refusal> {
        let sessions = self.lock();
        if sessions.len() >= self.limits.total {
            return Err(Refusal::new(
                "busy",
                format!(
                    "{} terminals are already open on this server; close one first",
                    self.limits.total
                ),
            ));
        }
        if sessions.values().filter(|s| s.owner == owner).count() >= self.limits.per_owner {
            return Err(Refusal::new(
                "busy",
                format!(
                    "You already have {} terminals open; close one first",
                    self.limits.per_owner
                ),
            ));
        }
        Ok(())
    }

    async fn kill_all(&self) {
        let sessions: Vec<_> = self.lock().values().cloned().collect();
        for session in sessions {
            let _ = session.cmd.send(Cmd::Kill).await;
        }
    }

    /// Start a shell for `owner`.
    async fn spawn(
        self: &Arc<Self>,
        owner: i64,
        owner_name: &str,
        cols: u16,
        rows: u16,
    ) -> Result<Arc<SessionHandle>, Refusal> {
        self.check_limits(owner)?;
        let command = self.launcher.command(owner, owner_name).await?;
        self.check_limits(owner)?;
        let mut sessions = self.lock();
        let used: Vec<u32> = sessions
            .values()
            .filter(|s| s.owner == owner)
            .map(|s| s.number)
            .collect();
        let number = (1..).find(|n| !used.contains(n)).unwrap_or(1);
        let id = loop {
            let mut raw = [0u8; 8];
            rand::rng().fill_bytes(&mut raw);
            let id = hex::encode(raw);
            if !sessions.contains_key(&id) {
                break id;
            }
        };
        let unavailable = |what: &str, error: std::io::Error| {
            Refusal::new("unavailable", format!("cannot {what}: {error}"))
        };
        let (master, slave) =
            open_pty(cols, rows).map_err(|e| unavailable("open a terminal", e))?;
        let program = command
            .as_std()
            .get_program()
            .to_string_lossy()
            .into_owned();
        let child = spawn_on_pty(command, slave)
            .map_err(|e| unavailable(&format!("start {program}"), e))?;
        let pid = if self.launcher.shows_program() {
            child.id().unwrap_or(0)
        } else {
            0
        };
        set_nonblocking(master.as_raw_fd())
            .map_err(|e| unavailable("configure the terminal", e))?;
        // SAFETY: an OwnedFd stays open and keeps returning the same descriptor
        // until the AsyncFd that owns it is dropped.
        let master = unsafe { AsyncFd::register(master) }.map_err(|error| {
            let (_, error) = error.into_parts();
            unavailable("watch the terminal", error)
        })?;
        let (cmd, cmds) = mpsc::channel(64);
        let session = Arc::new(SessionHandle {
            id: id.clone(),
            owner,
            number,
            created_at: crate::db::now_ms(),
            pid,
            attached: AtomicBool::new(false),
            cmd,
        });
        sessions.insert(id.clone(), session.clone());
        drop(sessions);
        tracing::info!(session = %id, user = owner_name, "terminal opened");
        let helper = self.clone();
        let run = SessionRun {
            master,
            child,
            cmds,
            size: (cols, rows),
        };
        let handle = session.clone();
        tokio::spawn(async move {
            let end = run.run(&handle).await;
            helper.lock().remove(&handle.id);
            tracing::info!(session = %handle.id, ?end, "terminal closed");
        });
        Ok(session)
    }

    fn next_viewer(&self) -> u64 {
        self.viewers.fetch_add(1, Ordering::Relaxed)
    }
}

#[derive(Debug)]
enum End {
    Exited(i32),
    Killed,
    Idle,
    Failed,
}

struct SessionRun {
    master: AsyncFd<OwnedFd>,
    child: Child,
    cmds: mpsc::Receiver<Cmd>,
    size: (u16, u16),
}

impl SessionRun {
    async fn run(mut self, handle: &SessionHandle) -> End {
        let mut scrollback = Scrollback::new(SCROLLBACK);
        let mut viewer: Option<Viewer> = None;
        let mut pending: VecDeque<u8> = VecDeque::new();
        let mut buffer = vec![0u8; READ_CHUNK];
        let mut last_activity = Instant::now();
        let mut exit: Option<i32> = None;
        let mut drain_deadline: Option<Instant> = None;
        let mut terminal_open = true;
        let fd = self.master.as_raw_fd();

        let end = loop {
            if let (Some(code), false) = (exit, terminal_open) {
                break End::Exited(code);
            }
            // Only a shell nobody looks at ends for being idle.
            let deadline = drain_deadline.unwrap_or(if viewer.is_some() {
                Instant::now() + DETACHED_IDLE
            } else {
                last_activity + DETACHED_IDLE
            });
            tokio::select! {
                cmd = self.cmds.recv() => match cmd {
                    None | Some(Cmd::Kill) => break End::Killed,
                    Some(Cmd::Attach { viewer: next, cols, rows, reply }) => {
                        if let Some(old) = viewer.take() {
                            let _ = old.tx.try_send(Out::Detached);
                        }
                        let _ = reply.send(scrollback.snapshot());
                        let (cols, rows) = clamp_size(Some(cols), Some(rows));
                        if (cols, rows) == self.size {
                            // Same size: nudge full-screen programs to redraw.
                            let _ = set_window_size(fd, cols, rows.saturating_sub(1).max(2));
                        }
                        let _ = set_window_size(fd, cols, rows);
                        self.size = (cols, rows);
                        viewer = Some(next);
                        handle.attached.store(true, Ordering::Relaxed);
                        last_activity = Instant::now();
                    }
                    Some(Cmd::Input { viewer: id, bytes }) => {
                        if viewer.as_ref().is_some_and(|v| v.id == id)
                            && exit.is_none()
                            && pending.len() + bytes.len() <= MAX_PENDING_INPUT
                        {
                            pending.extend(bytes);
                        }
                    }
                    Some(Cmd::Resize { viewer: id, cols, rows }) => {
                        if viewer.as_ref().is_some_and(|v| v.id == id) {
                            let (cols, rows) = clamp_size(Some(cols), Some(rows));
                            if set_window_size(fd, cols, rows).is_ok() {
                                self.size = (cols, rows);
                            }
                        }
                    }
                    Some(Cmd::Detach { viewer: id }) => {
                        if viewer.as_ref().is_some_and(|v| v.id == id) {
                            viewer = None;
                            handle.attached.store(false, Ordering::Relaxed);
                            last_activity = Instant::now();
                        }
                    }
                },
                ready = self.master.writable(), if terminal_open && !pending.is_empty() => {
                    let Ok(mut guard) = ready else { break End::Failed };
                    let chunk: &[u8] = pending.make_contiguous();
                    match guard.try_io(|fd| write_fd(fd.as_raw_fd(), chunk)) {
                        Ok(Ok(written)) => {
                            pending.drain(..written);
                        }
                        Ok(Err(_)) => pending.clear(),
                        Err(_would_block) => {}
                    }
                }
                ready = self.master.readable(), if terminal_open => {
                    let Ok(mut guard) = ready else { break End::Failed };
                    match guard.try_io(|fd| read_fd(fd.as_raw_fd(), &mut buffer)) {
                        Ok(Ok(0)) | Ok(Err(_)) => terminal_open = false, // EIO: everyone left
                        Ok(Ok(read)) => {
                            let data = &buffer[..read];
                            scrollback.push(data);
                            last_activity = Instant::now();
                            if let Some(current) = &viewer {
                                let sent = tokio::time::timeout(
                                    VIEWER_STALL,
                                    current.tx.send(Out::Data(data.to_vec())),
                                )
                                .await;
                                if !matches!(sent, Ok(Ok(()))) {
                                    viewer = None;
                                    handle.attached.store(false, Ordering::Relaxed);
                                }
                            }
                        }
                        Err(_would_block) => {}
                    }
                }
                status = self.child.wait(), if exit.is_none() => {
                    exit = Some(match status {
                        Ok(status) => status
                            .code()
                            .unwrap_or_else(|| 128 + status.signal().unwrap_or(0)),
                        Err(_) => -1,
                    });
                    drain_deadline = Some(Instant::now() + EXIT_DRAIN);
                }
                _ = tokio::time::sleep_until(deadline) => {
                    match exit {
                        Some(code) => break End::Exited(code),
                        None if viewer.is_none() => break End::Idle,
                        None => {}
                    }
                }
            }
        };
        handle.attached.store(false, Ordering::Relaxed);
        if let Some(viewer) = viewer {
            let code = match end {
                End::Exited(code) => code,
                _ => -1,
            };
            let _ = tokio::time::timeout(VIEWER_STALL, viewer.tx.send(Out::Exit(code))).await;
        }
        // Hang up: the shell (and its foreground jobs) get SIGHUP, like a
        // closed SSH connection.
        drop(self.master);
        if exit.is_none()
            && tokio::time::timeout(HANGUP_GRACE, self.child.wait())
                .await
                .is_err()
        {
            let _ = self.child.start_kill();
            let _ = self.child.wait().await;
        }
        end
    }
}

/// The name of the program in the shell's foreground (`bash`, `htop`, …).
/// Linux only (`/proc`); `None` elsewhere.
fn foreground_program(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // Field 8 (tpgid) comes after the parenthesised command name.
    let after = &stat[stat.rfind(')')? + 1..];
    let tpgid: i64 = after.split_whitespace().nth(5)?.parse().ok()?;
    let target = if tpgid > 0 { tpgid as u32 } else { pid };
    let comm = std::fs::read_to_string(format!("/proc/{target}/comm")).ok()?;
    let name = comm.trim();
    (!name.is_empty()).then(|| name.chars().take(32).collect())
}

// ---------------------------------------------------------------------------
// Connections

pub(super) async fn respond(writer: &mut OwnedWriteHalf, value: Value) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(&value).unwrap_or_else(|_| b"{}".to_vec());
    line.push(b'\n');
    writer.write_all(&line).await?;
    writer.flush().await
}

pub(super) async fn refuse(writer: &mut OwnedWriteHalf, refusal: Refusal) {
    let _ = respond(
        writer,
        json!({"ok": false, "code": refusal.code, "message": refusal.message}),
    )
    .await;
}

/// Serve one connection from the web server.
pub async fn serve_connection(helper: Arc<Helper>, stream: UnixStream) {
    let (read, mut writer) = stream.into_split();
    let mut reader = BufReader::new(read);
    let line = match tokio::time::timeout(REQUEST_TIMEOUT, read_line_capped(&mut reader, MAX_LINE))
        .await
    {
        Ok(Ok(Some(line))) => line,
        _ => return,
    };
    let request: Request = match serde_json::from_slice(&line) {
        Ok(request) => request,
        Err(_) => {
            refuse(&mut writer, Refusal::new("invalid", "malformed request")).await;
            return;
        }
    };
    match request {
        Request::Files { user: _, action } => {
            if helper.launcher.serves_files() {
                super::files::serve(&mut writer, action).await;
            } else {
                refuse(
                    &mut writer,
                    Refusal::new("unsupported", "server files come from the root helper"),
                )
                .await;
            }
        }
        Request::Hardware {
            action: HardwareAction::Probe { skip },
        } => match helper.launcher.hardware(skip.keys().to_vec()).await {
            Ok(answer) => match serde_json::to_value(&*answer) {
                Ok(value) => {
                    let _ = respond(&mut writer, value).await;
                }
                Err(_) => {
                    refuse(
                        &mut writer,
                        Refusal::new("failed", "the hardware answer could not be written"),
                    )
                    .await
                }
            },
            Err(refusal) => refuse(&mut writer, refusal).await,
        },
        Request::Hardware {
            action: HardwareAction::Metrics { interval_secs },
        } => match helper.launcher.gpu_metrics(interval_secs.get()).await {
            Ok(answer) => match serde_json::to_value(&answer) {
                Ok(value) => {
                    let _ = respond(&mut writer, value).await;
                }
                Err(_) => {
                    refuse(
                        &mut writer,
                        Refusal::new("failed", "the GPU metrics answer could not be written"),
                    )
                    .await
                }
            },
            Err(refusal) => refuse(&mut writer, refusal).await,
        },
        Request::Hardware {
            action:
                HardwareAction::NvidiaLibs {
                    version,
                    arch,
                    sha256,
                    want,
                },
        } => match helper
            .launcher
            .nvidia_libs(version.as_str(), arch, sha256.as_str(), want.get())
            .await
        {
            Ok(answer) => {
                let _ = respond(&mut writer, answer).await;
            }
            Err(refusal) => refuse(&mut writer, refusal).await,
        },
        Request::App { action } => match helper.launcher.app(action).await {
            Ok(state) => {
                let mut answer = json!({"ok": true});
                merge(&mut answer, state);
                let _ = respond(&mut writer, answer).await;
            }
            Err(refusal) => refuse(&mut writer, refusal).await,
        },
        Request::Session { action } => match helper.launcher.session(action).await {
            Ok(state) => {
                let mut answer = json!({"ok": true});
                merge(&mut answer, state);
                let _ = respond(&mut writer, answer).await;
            }
            Err(refusal) => refuse(&mut writer, refusal).await,
        },
        Request::Status => {
            let open = helper.lock().len();
            let mut answer = json!({
                "ok": true,
                "version": crate::VERSION,
                "sessions": open,
                "max": helper.limits.total,
                "perUser": helper.limits.per_owner,
            });
            merge(&mut answer, helper.launcher.status().await);
            let _ = respond(&mut writer, answer).await;
        }
        Request::Owners => {
            let _ = respond(&mut writer, json!({"ok": true, "owners": helper.owners()})).await;
        }
        Request::Prepare { user, user_name } => {
            match helper.launcher.prepare(user, &clean_name(&user_name)).await {
                Ok(state) => {
                    let mut answer = json!({"ok": true});
                    merge(&mut answer, state);
                    let _ = respond(&mut writer, answer).await;
                }
                Err(refusal) => refuse(&mut writer, refusal).await,
            }
        }
        Request::List { user } => {
            let _ = respond(
                &mut writer,
                json!({"ok": true, "sessions": helper.list(user)}),
            )
            .await;
        }
        Request::Kill { user, session } => {
            if valid_session_id(&session) && helper.kill(user, &session).await {
                let _ = respond(&mut writer, json!({"ok": true})).await;
            } else {
                refuse(
                    &mut writer,
                    Refusal::new("not_found", "this terminal is not open"),
                )
                .await;
            }
        }
        Request::KillUser { user } => {
            let killed = helper.kill_user(user).await;
            let _ = respond(&mut writer, json!({"ok": true, "killed": killed})).await;
        }
        Request::Run {
            user,
            user_name,
            command,
            timeout_secs,
            run_id,
            env,
            limits,
        } => {
            helper.launcher.set_limits(user, limits).await;
            if !valid_env(&env) {
                refuse(
                    &mut writer,
                    Refusal::new(
                        "invalid",
                        "at most 32 environment variables, named with letters, digits and _",
                    ),
                )
                .await;
                return;
            }
            if command.trim().is_empty()
                || command.len() > MAX_RUN_COMMAND
                || command.contains('\0')
            {
                refuse(
                    &mut writer,
                    Refusal::new("invalid", "no command, or too long"),
                )
                .await;
                return;
            }
            if run_id.as_deref().is_some_and(|id| !valid_run_id(id)) {
                refuse(
                    &mut writer,
                    Refusal::new("invalid", "a run id is 1-64 letters, digits, - and _"),
                )
                .await;
                return;
            }
            if run_id
                .as_deref()
                .is_some_and(|id| helper.kept_run(user, id).is_some())
            {
                refuse(
                    &mut writer,
                    Refusal::new("run_exists", "a command with that run id already ran"),
                )
                .await;
                return;
            }
            let timeout = Duration::from_secs(u64::from(timeout_secs.clamp(1, MAX_RUN_SECS)));
            let name = clean_name(&user_name);
            match helper
                .launcher
                .run_command(user, &name, &command, &env, timeout)
                .await
            {
                Ok(launch) => {
                    let output = match run_id {
                        None => run_once(launch, timeout).await,
                        Some(id) => {
                            // It runs to its end in a task of its own, and
                            // its answer waits for RunResult if this
                            // connection is gone by then.
                            let (done, mut answer) = tokio::sync::watch::channel(None);
                            if !helper.keep_run(user, &id, answer.clone()) {
                                refuse(
                                    &mut writer,
                                    Refusal::new(
                                        "run_exists",
                                        "a command with that run id already ran",
                                    ),
                                )
                                .await;
                                return;
                            }
                            tokio::spawn(async move {
                                let output = run_once(launch, timeout).await;
                                let _ = done.send(Some((output, Instant::now())));
                            });
                            let kept = match answer.wait_for(Option::is_some).await {
                                Ok(kept) => kept.as_ref().map(|(output, _)| output.clone()),
                                Err(_) => None,
                            };
                            kept.unwrap_or_default()
                        }
                    };
                    let mut answer = serde_json::to_value(&output).unwrap_or_else(|_| json!({}));
                    merge(&mut answer, json!({"ok": true}));
                    let _ = respond(&mut writer, answer).await;
                }
                Err(refusal) => refuse(&mut writer, refusal).await,
            }
        }
        Request::RunResult {
            user,
            run_id,
            wait_secs,
        } => {
            let Some(mut run) = helper.kept_run(user, &run_id) else {
                refuse(
                    &mut writer,
                    Refusal::new(
                        "unknown_run",
                        "no command with that run id ran lately for this account",
                    ),
                )
                .await;
                return;
            };
            let wait = Duration::from_secs(u64::from(wait_secs.min(MAX_RUN_SECS)));
            let _ = tokio::time::timeout(wait, run.wait_for(Option::is_some)).await;
            let kept = run.borrow().as_ref().map(|(output, _)| output.clone());
            let answer = match kept {
                Some(output) => {
                    let mut answer = serde_json::to_value(&output).unwrap_or_else(|_| json!({}));
                    merge(&mut answer, json!({"ok": true, "state": "done"}));
                    answer
                }
                None => json!({"ok": true, "state": "running"}),
            };
            let _ = respond(&mut writer, answer).await;
        }
        Request::Open {
            user,
            user_name,
            cols,
            rows,
            limits,
        } => {
            helper.launcher.set_limits(user, limits).await;
            let name = clean_name(&user_name);
            let (cols, rows) = clamp_size(Some(cols), Some(rows));
            match helper.spawn(user, &name, cols, rows).await {
                Ok(session) => attach(helper, session, cols, rows, reader, writer).await,
                Err(refusal) => refuse(&mut writer, refusal).await,
            }
        }
        Request::Attach {
            user,
            session,
            cols,
            rows,
        } => {
            let found = valid_session_id(&session)
                .then(|| helper.find(user, &session))
                .flatten();
            match found {
                Some(session) => {
                    let (cols, rows) = clamp_size(Some(cols), Some(rows));
                    attach(helper, session, cols, rows, reader, writer).await;
                }
                None => {
                    refuse(
                        &mut writer,
                        Refusal::new("not_found", "this terminal is no longer open"),
                    )
                    .await;
                }
            }
        }
    }
}

/// An account name as it may appear in an environment variable.
fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(64)
        .collect()
}

/// Add `extra`'s fields to the object `answer`.
fn merge(answer: &mut Value, extra: Value) {
    if let (Some(answer), Value::Object(extra)) = (answer.as_object_mut(), extra) {
        for (key, value) in extra {
            answer.entry(key).or_insert(value);
        }
    }
}

/// Show `session` on this connection until it ends, is closed, or is taken
/// over by another window.
async fn attach(
    helper: Arc<Helper>,
    session: Arc<SessionHandle>,
    cols: u16,
    rows: u16,
    mut reader: BufReader<tokio::net::unix::OwnedReadHalf>,
    mut writer: OwnedWriteHalf,
) {
    let viewer = helper.next_viewer();
    let (tx, mut output) = mpsc::channel::<Out>(64);
    let (reply, scrollback) = oneshot::channel();
    let attached = session
        .cmd
        .send(Cmd::Attach {
            viewer: Viewer { id: viewer, tx },
            cols,
            rows,
            reply,
        })
        .await;
    let Ok(scrollback) = (match attached {
        Ok(()) => scrollback.await.map_err(|_| ()),
        Err(_) => Err(()),
    }) else {
        refuse(
            &mut writer,
            Refusal::new("not_found", "this terminal is no longer open"),
        )
        .await;
        return;
    };
    if respond(&mut writer, json!({"ok": true, "session": session.info()}))
        .await
        .is_err()
    {
        let _ = session.cmd.send(Cmd::Detach { viewer }).await;
        return;
    }
    if !scrollback.is_empty()
        && write_frame(&mut writer, &Frame::Data(scrollback))
            .await
            .is_err()
    {
        let _ = session.cmd.send(Cmd::Detach { viewer }).await;
        return;
    }

    // Frames from the web server, in their own task (not cancel safe).
    let cmd = session.cmd.clone();
    let input = tokio::spawn(async move {
        loop {
            match read_frame(&mut reader).await {
                Ok(Some(Frame::Data(bytes))) => {
                    if cmd.send(Cmd::Input { viewer, bytes }).await.is_err() {
                        break;
                    }
                }
                Ok(Some(Frame::Resize { cols, rows })) => {
                    if cmd.send(Cmd::Resize { viewer, cols, rows }).await.is_err() {
                        break;
                    }
                }
                Ok(Some(Frame::Close)) => {
                    let _ = cmd.send(Cmd::Kill).await;
                    break;
                }
                // The page went away (or sent nonsense): detach, keep the shell.
                _ => {
                    let _ = cmd.send(Cmd::Detach { viewer }).await;
                    break;
                }
            }
        }
    });
    while let Some(next) = output.recv().await {
        let (frame, last) = match next {
            Out::Data(bytes) => (Frame::Data(bytes), false),
            Out::Exit(code) => (Frame::Exit(code), true),
            Out::Detached => (Frame::Detached, true),
        };
        if write_frame(&mut writer, &frame).await.is_err() || last {
            break;
        }
    }
    input.abort();
    let _ = session.cmd.try_send(Cmd::Detach { viewer });
}

/// The unit RAST's own account must run in (`RAST_TERMINAL_PEER_UNIT`,
/// default `rast.service`): besides the uid, a peer is read from its cgroup.
/// It refuses other processes that run as RAST's account outside the unit: a
/// `sudo -u rast` shell, a cron job. An app server in same-user mode is a
/// child of RAST inside `rast.service` and passes; that mode is for
/// development only.
#[derive(Debug, Clone)]
pub struct PeerUnit {
    unit: String,
    /// Where `<pid>/cgroup` is read (`/proc`; a fixture in tests).
    proc_root: PathBuf,
}

/// Why a peer was not let in.
#[derive(Debug, PartialEq, Eq)]
pub enum PeerRefusal {
    /// It runs outside the unit.
    OtherUnit,
    /// It ended (or its pid was reused) while it was being looked at.
    Gone,
    /// Its cgroup could not be read.
    Unreadable,
}

impl PeerUnit {
    pub fn new(unit: impl Into<String>) -> Self {
        Self {
            unit: unit.into(),
            proc_root: PathBuf::from("/proc"),
        }
    }

    /// The unit named by `RAST_TERMINAL_PEER_UNIT`: `rast.service` when it is
    /// not set, none when it is empty (tests and development), an error for a
    /// name that is not a unit name.
    pub fn from_env() -> Result<Option<Self>, String> {
        match std::env::var("RAST_TERMINAL_PEER_UNIT") {
            Err(_) if cfg!(target_os = "linux") => Ok(Some(Self::new("rast.service"))),
            Err(_) => Ok(None),
            Ok(unit) if unit.is_empty() => Ok(None),
            Ok(unit) => {
                let valid = unit.len() <= 100
                    && unit.len() > 1
                    && !unit.contains('/')
                    && unit.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@' | b':')
                    });
                if valid {
                    Ok(Some(Self::new(unit)))
                } else {
                    Err(format!(
                        "RAST_TERMINAL_PEER_UNIT ({unit:?}) is not a unit name"
                    ))
                }
            }
        }
    }

    /// Whether the connected process (`pid` from `SO_PEERCRED`) runs in the
    /// unit. The pid is checked against the peer's pidfd (`SO_PEERPIDFD`,
    /// Linux 6.5): a process that ended while its cgroup was read, and a pid
    /// that was reused, are refused. Kernels without the option fall back to
    /// the process' start time.
    #[cfg(target_os = "linux")]
    pub fn allows(&self, stream: &UnixStream, pid: Option<i32>) -> Result<(), PeerRefusal> {
        let pidfd = peer_pidfd(stream.as_raw_fd());
        let pid = match &pidfd {
            Some(fd) => pidfd_pid(fd.as_raw_fd()).ok_or(PeerRefusal::Gone)?,
            None => pid.filter(|pid| *pid > 0).ok_or(PeerRefusal::Unreadable)?,
        };
        let started = || {
            std::fs::read_to_string(self.proc_root.join(pid.to_string()).join("stat"))
                .ok()
                .and_then(|stat| {
                    // Field 22 (starttime) comes after the parenthesised name.
                    let after = &stat[stat.rfind(')')? + 1..];
                    after.split_whitespace().nth(19).map(str::to_string)
                })
        };
        let before = if pidfd.is_none() { started() } else { None };
        let cgroup = std::fs::read_to_string(self.proc_root.join(pid.to_string()).join("cgroup"))
            .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                PeerRefusal::Gone
            } else {
                PeerRefusal::Unreadable
            }
        })?;
        match &pidfd {
            // Still the same process now: the cgroup was its own.
            Some(fd) => {
                if pidfd_pid(fd.as_raw_fd()) != Some(pid) {
                    return Err(PeerRefusal::Gone);
                }
            }
            None => {
                if before.is_none() || started() != before {
                    return Err(PeerRefusal::Gone);
                }
            }
        }
        if cgroup_in_unit(&cgroup, &self.unit) {
            Ok(())
        } else {
            Err(PeerRefusal::OtherUnit)
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub fn allows(&self, _stream: &UnixStream, _pid: Option<i32>) -> Result<(), PeerRefusal> {
        Err(PeerRefusal::Unreadable)
    }
}

/// `SO_PEERPIDFD`.
#[cfg(target_os = "linux")]
const SO_PEERPIDFD: libc::c_int = 77;

/// A pidfd of the process on the other end of the socket, as it was when it
/// connected; none on kernels before 6.5.
#[cfg(target_os = "linux")]
fn peer_pidfd(socket: std::os::fd::RawFd) -> Option<OwnedFd> {
    use std::os::fd::FromRawFd;
    let mut fd: libc::c_int = -1;
    let mut len = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: getsockopt writes one int into `fd`.
    let rc = unsafe {
        libc::getsockopt(
            socket,
            libc::SOL_SOCKET,
            SO_PEERPIDFD,
            (&mut fd as *mut libc::c_int).cast(),
            &mut len,
        )
    };
    // SAFETY: on success the kernel made a new descriptor for us.
    (rc == 0 && fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The pid a pidfd stands for (`Pid:` of its fdinfo); none once the process
/// ended.
#[cfg(target_os = "linux")]
fn pidfd_pid(fd: std::os::fd::RawFd) -> Option<i32> {
    let info = std::fs::read_to_string(format!("/proc/self/fdinfo/{fd}")).ok()?;
    let pid: i32 = info
        .lines()
        .find_map(|line| line.strip_prefix("Pid:"))?
        .trim()
        .parse()
        .ok()?;
    (pid > 0).then_some(pid)
}

/// Whether the contents of a `/proc/<pid>/cgroup` put the process in `unit`
/// (or below it): the cgroup v2 line (`0::/system.slice/rast.service`) names
/// the unit after nothing but slices. A `rast.service` somewhere else (a
/// user's own manager) does not count.
pub fn cgroup_in_unit(cgroup: &str, unit: &str) -> bool {
    let Some(path) = cgroup.lines().find_map(|line| line.strip_prefix("0::")) else {
        return false;
    };
    for part in path.split('/').filter(|part| !part.is_empty()) {
        if part == unit {
            return true;
        }
        if !part.ends_with(".slice") {
            return false;
        }
    }
    false
}

/// Accept connections from `allowed` uids (and root) until `shutdown`.
pub async fn serve(
    helper: Arc<Helper>,
    listener: UnixListener,
    allowed_uid: u32,
    shutdown: impl std::future::Future<Output = ()>,
) {
    serve_checked(helper, listener, allowed_uid, None, shutdown).await
}

/// [`serve`], and a peer with `allowed_uid` also has to run in `peer_unit`'s
/// cgroup (root does not).
pub async fn serve_checked(
    helper: Arc<Helper>,
    listener: UnixListener,
    allowed_uid: u32,
    peer_unit: Option<PeerUnit>,
    shutdown: impl std::future::Future<Output = ()>,
) {
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                match stream.peer_cred() {
                    Ok(cred) if cred.uid() == 0 => {
                        tokio::spawn(serve_connection(helper.clone(), stream));
                    }
                    Ok(cred) if cred.uid() == allowed_uid => {
                        match peer_unit.as_ref().map_or(Ok(()), |unit| unit.allows(&stream, cred.pid())) {
                            Ok(()) => {
                                tokio::spawn(serve_connection(helper.clone(), stream));
                            }
                            Err(why) => tracing::warn!(
                                pid = ?cred.pid(),
                                ?why,
                                "refused a terminal connection from outside the RAST service"
                            ),
                        }
                    }
                    Ok(cred) => {
                        tracing::warn!(uid = cred.uid(), "refused a terminal connection from another account");
                    }
                    Err(error) => tracing::warn!(error = %error, "cannot read the peer of a terminal connection"),
                }
            }
            _ = &mut shutdown => break,
        }
    }
    helper.kill_all().await;
    // Give the sessions a moment to hang up their shells.
    tokio::time::sleep(Duration::from_millis(300)).await;
}

/// `rast terminal helper`: run the helper (as root, from rast-terminal.service).
pub async fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let socket = socket_path();
    let peer_name = std::env::var("RAST_TERMINAL_PEER_USER")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| DEFAULT_PEER_USER.into());
    let peer = passwd_by_name(&peer_name)
        .ok_or_else(|| format!("account {peer_name} (RAST_TERMINAL_PEER_USER) does not exist"))?;
    let shell = ShellSpec::for_current_user()?;
    let peer_unit = PeerUnit::from_env()?;
    // SAFETY: geteuid never fails.
    let root = unsafe { libc::geteuid() } == 0;

    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
        if root {
            std::os::unix::fs::chown(dir, Some(0), Some(peer.gid))?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750))?;
        }
    }
    if let Ok(meta) = std::fs::symlink_metadata(&socket) {
        use std::os::unix::fs::FileTypeExt;
        if !meta.file_type().is_socket() {
            return Err(format!("{} exists and is not a socket", socket.display()).into());
        }
        std::fs::remove_file(&socket)?;
    }
    let listener = UnixListener::bind(&socket)?;
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o660))?;
    if root {
        std::os::unix::fs::chown(&socket, Some(0), Some(peer.gid))?;
    }
    tracing::info!(
        socket = %socket.display(),
        shell = %shell.program.display(),
        user = %shell.user,
        peer = %peer_name,
        peer_unit = peer_unit.as_ref().map_or("any", |unit| unit.unit.as_str()),
        "terminal helper listening"
    );

    // No browser session of an earlier helper can be managed any more.
    #[cfg(target_os = "linux")]
    if root {
        super::sessions::sweep_host().await;
    }

    let shutdown = async {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("SIGTERM handler");
        tokio::select! {
            _ = term.recv() => {},
            _ = tokio::signal::ctrl_c() => {},
        }
    };
    serve_checked(
        Helper::new(Arc::new(HostLauncher(shell)), Limits::HOST),
        listener,
        peer.uid,
        peer_unit,
        shutdown,
    )
    .await;
    let _ = std::fs::remove_file(&socket);
    Ok(ExitCode::SUCCESS)
}

// ---------------------------------------------------------------------------
// Accounts

#[derive(Debug, Clone)]
pub struct Passwd {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
    pub shell: PathBuf,
}

fn passwd_from(entry: &libc::passwd) -> Passwd {
    // SAFETY: getpw*_r filled these with NUL terminated strings in `buffer`.
    let text = |ptr: *const libc::c_char| {
        if ptr.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        }
    };
    Passwd {
        name: text(entry.pw_name),
        uid: entry.pw_uid,
        gid: entry.pw_gid,
        home: PathBuf::from(text(entry.pw_dir)),
        shell: PathBuf::from(text(entry.pw_shell)),
    }
}

pub fn passwd_by_uid(uid: u32) -> Option<Passwd> {
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: valid pointers to an entry, a buffer of the given size and a result slot.
    let rc = unsafe {
        libc::getpwuid_r(
            uid,
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    (rc == 0 && !result.is_null()).then(|| passwd_from(&entry))
}

pub fn passwd_by_name(name: &str) -> Option<Passwd> {
    let name = CString::new(name).ok()?;
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: as above, with a NUL terminated name.
    let rc = unsafe {
        libc::getpwnam_r(
            name.as_ptr(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    (rc == 0 && !result.is_null()).then(|| passwd_from(&entry))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::{TerminalClient, TerminalError};

    #[test]
    fn scrollback_keeps_the_tail_from_a_line_start() {
        let mut scrollback = Scrollback::new(10);
        scrollback.push(b"abc\n");
        assert_eq!(scrollback.snapshot(), b"abc\n");
        // 12 bytes > 10: "ab" goes, and the partial line "c" is not shown.
        scrollback.push(b"defghij\n");
        assert_eq!(scrollback.snapshot(), b"defghij\n");
    }

    // Reads /proc: on other systems tabs show only the shell number.
    #[cfg(target_os = "linux")]
    #[test]
    fn foreground_program_of_this_process() {
        // Not in a terminal here, so it falls back to the process itself.
        let name = foreground_program(std::process::id()).unwrap_or_default();
        assert!(!name.is_empty());
        assert_eq!(foreground_program(0), None);
    }

    fn test_shell() -> ShellSpec {
        let mut shell = ShellSpec::for_current_user().expect("current account");
        shell.program = PathBuf::from("/bin/sh");
        shell.args = Vec::new();
        shell
    }

    #[test]
    fn command_output_is_plain_text() {
        let raw = b"\x1b[1;32mok\x1b[0m done\r\nprogress 10%\rprogress 100%\n\x1b]0;title\x07tab\there\x00";
        assert_eq!(clean_output(raw), "ok done\nprogress 100%\ntab\there");
    }

    #[tokio::test]
    async fn commands_run_once_with_their_output_and_time_limit() {
        let dir = std::env::temp_dir().join(format!("rast-term-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("h.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        // SAFETY: getuid never fails.
        let uid = unsafe { libc::getuid() };
        let (stop, stopped) = oneshot::channel::<()>();
        let helper = Helper::new(
            Arc::new(HostLauncher(test_shell())),
            Limits {
                total: 8,
                per_owner: 3,
            },
        );
        let server = tokio::spawn(serve(helper.clone(), listener, uid, async {
            let _ = stopped.await;
        }));
        let client = TerminalClient::new(&socket);
        let out = client
            .run(
                1,
                "alice",
                "echo hello; echo oops >&2; printf 'TERM=%s' \"$TERM\"; exit 3",
                10,
            )
            .await
            .unwrap();
        assert_eq!(out.exit_code, Some(3));
        assert_eq!(out.stdout, "hello\nTERM=dumb");
        assert_eq!(out.stderr, "oops\n");
        assert!(!out.timed_out && !out.truncated);
        // stdin is empty: `cat` ends at once.
        assert_eq!(
            client
                .run(1, "alice", "cat; echo end", 10)
                .await
                .unwrap()
                .stdout,
            "end\n"
        );
        let started = Instant::now();
        let out = client
            .run(1, "alice", "echo before; sleep 30; echo after", 1)
            .await
            .unwrap();
        assert!(out.timed_out);
        assert_eq!(out.exit_code, None);
        assert_eq!(out.stdout, "before\n");
        assert!(started.elapsed() < Duration::from_secs(10));
        let big = client
            .run(1, "alice", "head -c 200000 /dev/zero | tr '\\0' a", 10)
            .await
            .unwrap();
        assert!(big.truncated);
        assert_eq!(big.stdout.len(), RUN_OUTPUT);
        assert!(matches!(
            client.run(1, "alice", "   ", 10).await,
            Err(TerminalError::Refused { .. })
        ));
        assert!(helper.list(1).is_empty(), "no shell is left open");
        let _ = stop.send(());
        let _ = server.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn runs_take_environment_variables_kept_out_of_their_text() {
        let dir = std::env::temp_dir().join(format!("rast-term-env-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("h.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        // SAFETY: getuid never fails.
        let uid = unsafe { libc::getuid() };
        let (stop, stopped) = oneshot::channel::<()>();
        let helper = Helper::new(
            Arc::new(HostLauncher(test_shell())),
            Limits {
                total: 8,
                per_owner: 3,
            },
        );
        let server = tokio::spawn(serve(helper.clone(), listener, uid, async {
            let _ = stopped.await;
        }));
        let client = TerminalClient::new(&socket);
        let env = BTreeMap::from([
            ("GH_TOKEN".to_string(), "gho_secret".to_string()),
            ("GIT_AUTHOR_NAME".to_string(), "Octo Cat".to_string()),
        ]);
        let out = client
            .run_with(
                1,
                "alice",
                // The shell's own command line: /proc on Linux, ps elsewhere (macOS).
                "printf '%s|%s|' \"$GH_TOKEN\" \"$GIT_AUTHOR_NAME\"; { tr '\\0' ' ' < /proc/$$/cmdline || ps -o args= -p $$; } 2>/dev/null",
                10,
                Some("env-1"),
                &env,
            )
            .await
            .unwrap();
        assert_eq!(out.exit_code, Some(0), "{out:?}");
        assert!(out.stdout.starts_with("gho_secret|Octo Cat|"), "{out:?}");
        assert!(
            !out.stdout[21..].contains("gho_secret"),
            "not in its text: {out:?}"
        );
        assert!(!out.env_dropped);
        for bad in [
            BTreeMap::from([("1ST".to_string(), String::new())]),
            BTreeMap::from([("A-B".to_string(), String::new())]),
            BTreeMap::from([("A".to_string(), "x\0y".to_string())]),
            (0..33).map(|i| (format!("V{i}"), String::new())).collect(),
            BTreeMap::from([("BIG".to_string(), "x".repeat(20_000))]),
        ] {
            assert!(matches!(
                client.run_with(1, "alice", "true", 10, None, &bad).await,
                Err(TerminalError::Refused { code, .. }) if code == "invalid"
            ));
        }
        let _ = stop.send(());
        let _ = server.await;

        // A helper from before reads no request with `env`: asked again
        // without it, the answer says so.
        let old = dir.join("old.sock");
        let _ = std::fs::remove_file(&old);
        let listener = UnixListener::bind(&old).unwrap();
        let asked = Arc::new(Mutex::new(Vec::<Value>::new()));
        let seen = asked.clone();
        let stand_in = tokio::spawn(async move {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
            for _ in 0..2 {
                let (stream, _) = listener.accept().await.unwrap();
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                BufReader::new(read).read_line(&mut line).await.unwrap();
                let request: Value = serde_json::from_str(&line).unwrap();
                let answer = if request.get("env").is_some() {
                    json!({"ok": false, "code": "invalid", "message": "malformed request"})
                } else {
                    json!({"ok": true, "exitCode": 0, "stdout": "ran\n", "stderr": "", "truncated": false, "timedOut": false})
                };
                seen.lock().unwrap().push(request);
                write
                    .write_all(format!("{answer}\n").as_bytes())
                    .await
                    .unwrap();
            }
        });
        let out = TerminalClient::new(&old)
            .run_with(1, "alice", "echo ran", 10, Some("env-2"), &env)
            .await
            .unwrap();
        stand_in.await.unwrap();
        assert_eq!(out.stdout, "ran\n");
        assert!(out.env_dropped);
        let asked = asked.lock().unwrap();
        assert_eq!(asked[1]["runId"], "env-2", "the run id stays");
        assert_eq!(asked[1].get("env"), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn kept_runs_end_and_answer_after_their_asker_went_away() {
        let dir = std::env::temp_dir().join(format!("rast-term-kept-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("h.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        // SAFETY: getuid never fails.
        let uid = unsafe { libc::getuid() };
        let (stop, stopped) = oneshot::channel::<()>();
        let helper = Helper::new(
            Arc::new(HostLauncher(test_shell())),
            Limits {
                total: 8,
                per_owner: 3,
            },
        );
        let server = tokio::spawn(serve(helper.clone(), listener, uid, async {
            let _ = stopped.await;
        }));
        let client = TerminalClient::new(&socket);
        let marker = dir.join("ran");
        let command = format!("sleep 1; echo done; touch {}", marker.display());
        // The one who asked goes away (RAST restarting) while it runs.
        let asking = {
            let client = client.clone();
            let command = command.clone();
            tokio::spawn(
                async move { client.run_kept(1, "alice", &command, 10, Some("r-1")).await },
            )
        };
        tokio::time::sleep(Duration::from_millis(300)).await;
        asking.abort();
        assert_eq!(client.run_result(1, "r-1", 0).await.unwrap(), None);
        let out = client
            .run_result(1, "r-1", 10)
            .await
            .unwrap()
            .expect("it ended");
        assert_eq!((out.exit_code, out.stdout.as_str()), (Some(0), "done\n"));
        assert!(marker.exists(), "the command ran to its end");
        // Kept: asked again, the same answer; the id runs nothing twice.
        assert_eq!(client.run_result(1, "r-1", 0).await.unwrap(), Some(out));
        assert!(matches!(
            client.run_kept(1, "alice", "echo again", 10, Some("r-1")).await,
            Err(TerminalError::Refused { code, .. }) if code == "run_exists"
        ));
        // Another account's id, or one that never ran.
        for (user, id) in [(2, "r-1"), (1, "r-2")] {
            assert!(matches!(
                client.run_result(user, id, 0).await,
                Err(TerminalError::Refused { code, .. }) if code == "unknown_run"
            ));
        }
        // With an id, an ordinary run answers as before.
        let out = client
            .run_kept(1, "alice", "echo kept", 10, Some("r-3"))
            .await
            .unwrap();
        assert_eq!(out.stdout, "kept\n");
        let _ = stop.send(());
        let _ = server.await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn older_helpers_read_runs_without_an_id() {
        let line = serde_json::to_value(Request::Run {
            user: 1,
            user_name: "alice".into(),
            command: "ls".into(),
            timeout_secs: 5,
            run_id: None,
            env: BTreeMap::new(),
            limits: crate::resources::Limits::NONE,
        })
        .unwrap();
        assert_eq!(
            line,
            json!({"op": "run", "user": 1, "userName": "alice", "command": "ls", "timeoutSecs": 5})
        );
        assert!(valid_run_id("call_A-9") && !valid_run_id("") && !valid_run_id("a b"));
        assert!(!valid_run_id(&"x".repeat(65)));
    }

    async fn read_until(session: &mut crate::terminal::HostSession, needle: &str) -> String {
        let mut seen = String::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !seen.contains(needle) {
            let frame = tokio::time::timeout_at(deadline, read_frame(&mut session.reader))
                .await
                .expect("output in time")
                .expect("frame");
            match frame {
                Some(Frame::Data(bytes)) => seen.push_str(&String::from_utf8_lossy(&bytes)),
                other => panic!("unexpected {other:?} while waiting for {needle:?}; saw {seen:?}"),
            }
        }
        seen
    }

    #[tokio::test]
    async fn shells_survive_their_viewer_and_belong_to_their_owner() {
        let dir = std::env::temp_dir().join(format!("rast-term-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("h.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        // SAFETY: getuid never fails.
        let uid = unsafe { libc::getuid() };
        let (stop, stopped) = oneshot::channel::<()>();
        let helper = Helper::new(
            Arc::new(HostLauncher(test_shell())),
            Limits {
                total: 8,
                per_owner: 3,
            },
        );
        let server = tokio::spawn(serve(helper.clone(), listener, uid, async {
            let _ = stopped.await;
        }));
        let client = TerminalClient::new(&socket);

        let status = client.status().await.unwrap();
        assert_eq!(status["sessions"], 0);

        // Open, type, see the output.
        let mut first = client.open(1, "admin", 80, 24).await.unwrap();
        assert_eq!(first.info.number, 1);
        let id = first.info.id.clone();
        write_frame(
            &mut first.writer,
            &Frame::Data(b"echo mark-$((40+2))\n".to_vec()),
        )
        .await
        .unwrap();
        read_until(&mut first, "mark-42").await;

        // Close the page: the shell keeps running, detached.
        drop(first);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let listed = client.list(1).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].attached);
        // Another account sees nothing and cannot attach or end it.
        assert!(client.list(2).await.unwrap().is_empty());
        assert!(matches!(
            client.attach(2, &id, 80, 24).await,
            Err(TerminalError::Refused { .. })
        ));
        assert!(client.kill(2, &id).await.is_err());

        // Attach again: the earlier output comes first.
        let mut second = client.attach(1, &id, 100, 30).await.unwrap();
        read_until(&mut second, "mark-42").await;
        // A third window takes it over; the second is told so.
        let mut third = client.attach(1, &id, 100, 30).await.unwrap();
        let frame = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match read_frame(&mut second.reader).await.unwrap() {
                    Some(Frame::Data(_)) => continue,
                    other => break other,
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(frame, Some(Frame::Detached));

        // `exit` ends the shell and the viewer gets its status.
        write_frame(&mut third.writer, &Frame::Data(b"exit 3\n".to_vec()))
            .await
            .unwrap();
        let code = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match read_frame(&mut third.reader).await.unwrap() {
                    Some(Frame::Data(_)) => continue,
                    other => break other,
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(code, Some(Frame::Exit(3)));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(client.list(1).await.unwrap().is_empty());

        // Ending every shell of an account.
        let a = client.open(1, "admin", 80, 24).await.unwrap();
        let b = client.open(1, "admin", 80, 24).await.unwrap();
        assert_eq!((a.info.number, b.info.number), (1, 2));
        assert_eq!(helper.owners(), vec![1]);
        // The per-account limit (3 here).
        let c = client.open(1, "admin", 80, 24).await.unwrap();
        assert!(matches!(
            client.open(1, "admin", 80, 24).await,
            Err(TerminalError::Refused { code, .. }) if code == "busy"
        ));
        drop((a, b, c));
        assert_eq!(client.kill_user(1).await.unwrap(), 3);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(client.list(1).await.unwrap().is_empty());

        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A launcher that serves the probe with a prober on the fixture root
    /// whose units all fail, so nothing runs on this machine.
    struct HardwareLauncher(Arc<Prober>);

    #[async_trait]
    impl Launcher for HardwareLauncher {
        async fn status(&self) -> Value {
            json!({"user": "test", "hardware": crate::terminal::HARDWARE_VERSION})
        }
        async fn command(&self, _: i64, _: &str) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn run_command(
            &self,
            _: i64,
            _: &str,
            _: &str,
            _: &BTreeMap<String, String>,
            _: Duration,
        ) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn hardware(&self, skip: Vec<String>) -> Result<Arc<Answer>, Refusal> {
            probe_with(self.0.clone(), skip).await
        }
    }

    /// A launcher that leaves everything at the defaults, like the Docker
    /// worker's sandbox launcher.
    struct SandboxLike;

    #[async_trait]
    impl Launcher for SandboxLike {
        async fn status(&self) -> Value {
            json!({"user": "sandbox"})
        }
        async fn command(&self, _: i64, _: &str) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn run_command(
            &self,
            _: i64,
            _: &str,
            _: &str,
            _: &BTreeMap<String, String>,
            _: Duration,
        ) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
    }

    struct FailingUnits;

    impl crate::hardware::probe::Runner for FailingUnits {
        fn run(&self, _: &crate::hardware::video::Unit) -> crate::hardware::video::UnitOutput {
            crate::hardware::video::UnitOutput {
                exit: Some(1),
                ..Default::default()
            }
        }
    }

    async fn serve_launcher(
        name: &str,
        launcher: Arc<dyn Launcher>,
    ) -> (PathBuf, oneshot::Sender<()>, tokio::task::JoinHandle<()>) {
        let dir = std::env::temp_dir().join(format!("rast-term-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let socket = dir.join("h.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        // SAFETY: getuid never fails.
        let uid = unsafe { libc::getuid() };
        let (stop, stopped) = oneshot::channel::<()>();
        let helper = Helper::new(
            launcher,
            Limits {
                total: 8,
                per_owner: 3,
            },
        );
        let server = tokio::spawn(serve(helper, listener, uid, async {
            let _ = stopped.await;
        }));
        (socket, stop, server)
    }

    #[tokio::test]
    async fn hardware_probe_over_the_socket() {
        let root = crate::hardware::tests::fixture_root("no-gpu");
        let prober = Prober::new(
            root.clone(),
            Box::new(FailingUnits),
            crate::hardware::probe::DevCheck::Fixture(root),
            Ok(PathBuf::from("/usr/local/bin/rast")),
        );
        let (socket, stop, server) =
            serve_launcher("hw", Arc::new(HardwareLauncher(Arc::new(prober)))).await;
        let client = TerminalClient::new(&socket);
        let status = client.status().await.unwrap();
        assert_eq!(status["hardware"], crate::terminal::HARDWARE_VERSION);
        let answer = client.hardware_probe().await.unwrap();
        assert!(answer.ok);
        assert_eq!(answer.format, crate::hardware::PROBE_FORMAT);
        // The tool's version unit failed, so no test ran.
        assert_eq!(answer.state, "failed");
        assert_eq!(answer.units, 1);
        assert!(answer.video.is_empty());

        // A request with anything but the fixed action is malformed.
        let bad = TerminalClient::new(&socket);
        let value = raw_request(
            bad.socket(),
            r#"{"op":"hardware","action":{"do":"probe","path":"/etc"}}"#,
        )
        .await;
        assert_eq!(value["ok"], false);
        assert_eq!(value["code"], "invalid");

        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    /// Serves the probe (held until released) and the metrics side on a
    /// fixture: the two never wait for each other.
    struct BothLauncher {
        gate: Arc<tokio::sync::Notify>,
        metrics: Arc<Metrics>,
        probes: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl Launcher for BothLauncher {
        async fn status(&self) -> Value {
            json!({"user": "test", "hardware": crate::terminal::HARDWARE_VERSION})
        }
        async fn command(&self, _: i64, _: &str) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn run_command(
            &self,
            _: i64,
            _: &str,
            _: &str,
            _: &BTreeMap<String, String>,
            _: Duration,
        ) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn hardware(&self, _: Vec<String>) -> Result<Arc<Answer>, Refusal> {
            self.probes.fetch_add(1, Ordering::SeqCst);
            self.gate.notified().await;
            Err(Refusal::new("failed", "released"))
        }
        async fn gpu_metrics(&self, interval: u32) -> Result<MetricsAnswer, Refusal> {
            metrics_with(self.metrics.clone(), interval).await
        }
    }

    /// A `Metrics` on the nvidia fixture whose run folder holds a fresh
    /// sample, so no `systemctl` runs.
    fn fixture_metrics() -> (tempfile::TempDir, Arc<Metrics>) {
        use crate::hardware::metrics::{
            Clock, GpuState, MetricsSample, SampleGpu, Settings, Source, RUN_DIR, SAMPLE_FILE,
            SAMPLE_FORMAT,
        };
        let (dir, root) = crate::hardware::tests::copy_root("nvidia");
        let run = dir.path().join("run");
        std::fs::create_dir(&run).unwrap();
        let metrics = Metrics::new(
            Box::new(crate::hardware::metrics::tests::FakeHost::default()),
            Settings {
                root: root.clone(),
                sample_dir: run.clone(),
                data_dir: PathBuf::from("/var/lib/rast"),
                storage_dir: PathBuf::from("/srv/rast"),
                peer_unit: "rast.service".into(),
                rules: crate::hardware::metrics::tests::test_rules(),
            },
            crate::hardware::probe::DevCheck::Fixture(root.clone()),
            Box::new(|| Ok(PathBuf::from("/usr/local/bin/rast"))),
            Clock::system(),
        );
        let _ = RUN_DIR;
        let devices = crate::hardware::metrics::discover(&root, &|_| true).sample_devices();
        let ts = (Clock::system().wall_ms)();
        let sample = MetricsSample {
            format: SAMPLE_FORMAT,
            ts,
            interval_secs: 5,
            devices,
            gpus: vec![SampleGpu::empty(
                "0000:01:00.0",
                Source::Nvml,
                GpuState::Asleep,
            )],
        };
        std::fs::write(run.join(SAMPLE_FILE), serde_json::to_vec(&sample).unwrap()).unwrap();
        (dir, Arc::new(metrics))
    }

    #[tokio::test]
    async fn gpu_metrics_over_the_socket() {
        use crate::hardware::metrics::{GpuState, UnitStatus};
        let (_dir, metrics) = fixture_metrics();
        let launcher = BothLauncher {
            gate: Arc::new(tokio::sync::Notify::new()),
            metrics,
            probes: Arc::default(),
        };
        let (socket, stop, server) = serve_launcher("hw-metrics", Arc::new(launcher)).await;
        let client = TerminalClient::new(&socket);
        let interval = crate::terminal::MetricsInterval::new(5).unwrap();
        let answer = client.gpu_metrics(interval).await.unwrap();
        assert!(answer.ok);
        assert_eq!(answer.unit, UnitStatus::Running);
        let sample = answer.sample.expect("a fresh sample");
        assert_eq!(sample.gpus[0].pci_address, "0000:01:00.0");
        assert_eq!(sample.gpus[0].state, GpuState::Asleep);

        // The wire form of §16.6, and strict requests.
        let value = raw_request(
            &socket,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5}}"#,
        )
        .await;
        assert_eq!(value["ok"], true);
        assert_eq!(value["format"], 1);
        assert_eq!(value["unit"], "running");
        assert!(value["message"].is_null());
        assert_eq!(value["sample"]["intervalSecs"], 5);
        for bad in [
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":0}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":61}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":"5"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5,"unit":"sshd"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5,"device":"/dev/nvidia0"}}"#,
        ] {
            let value = raw_request(&socket, bad).await;
            assert_eq!(value["ok"], false, "{bad}");
            assert_eq!(value["code"], "invalid", "{bad}");
        }
        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[tokio::test]
    async fn a_probe_does_not_block_metrics() {
        let (_dir, metrics) = fixture_metrics();
        let gate = Arc::new(tokio::sync::Notify::new());
        let probes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let launcher = BothLauncher {
            gate: gate.clone(),
            metrics,
            probes: probes.clone(),
        };
        let (socket, stop, server) = serve_launcher("hw-both", Arc::new(launcher)).await;
        // A probe is running and waits.
        let waiting = {
            let client = TerminalClient::new(&socket);
            tokio::spawn(async move { client.hardware_probe().await })
        };
        for _ in 0..100 {
            if probes.load(Ordering::SeqCst) == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        let client = TerminalClient::new(&socket);
        let answer = tokio::time::timeout(
            Duration::from_secs(5),
            client.gpu_metrics(crate::terminal::MetricsInterval::new(5).unwrap()),
        )
        .await
        .expect("metrics did not wait for the probe")
        .unwrap();
        assert!(answer.sample.is_some());
        gate.notify_waiters();
        let _ = waiting.await;
        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[tokio::test]
    async fn sandbox_helpers_refuse_gpu_metrics() {
        let (socket, stop, server) = serve_launcher("hw-metrics-sb", Arc::new(SandboxLike)).await;
        let client = TerminalClient::new(&socket);
        assert!(matches!(
            client
                .gpu_metrics(crate::terminal::MetricsInterval::new(5).unwrap())
                .await,
            Err(TerminalError::Refused { code, .. }) if code == "unsupported"
        ));
        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    async fn raw_request(socket: &Path, line: &str) -> Value {
        use tokio::io::AsyncWriteExt;
        let stream = UnixStream::connect(socket).await.unwrap();
        let (read, mut write) = stream.into_split();
        write.write_all(line.as_bytes()).await.unwrap();
        write.write_all(b"\n").await.unwrap();
        let mut reader = BufReader::new(read);
        let answer = read_line_capped(&mut reader, MAX_LINE)
            .await
            .unwrap()
            .unwrap();
        serde_json::from_slice(&answer).unwrap()
    }

    /// A launcher that serves `nvidia-libs` with the helper's own code on a
    /// fixture data folder, unpacking in this process.
    struct LibsLauncher(Arc<crate::hardware::nvidia_dir::NvidiaLibs>);

    #[async_trait]
    impl Launcher for LibsLauncher {
        async fn status(&self) -> Value {
            json!({"user": "test", "hardware": crate::terminal::HARDWARE_VERSION})
        }
        async fn command(&self, _: i64, _: &str) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn run_command(
            &self,
            _: i64,
            _: &str,
            _: &str,
            _: &BTreeMap<String, String>,
            _: Duration,
        ) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn nvidia_libs(
            &self,
            version: &str,
            arch: crate::hardware::makeself::Arch,
            sha256: &str,
            want: crate::hardware::makeself::Want,
        ) -> Result<Value, Refusal> {
            nvidia_libs_with(
                self.0.clone(),
                version.to_string(),
                arch,
                sha256.to_string(),
                want,
            )
            .await
        }
    }

    #[tokio::test]
    async fn nvidia_libs_over_the_socket() {
        use crate::hardware::{
            makeself::{tests::V, Arch, Want},
            nvidia_dir::tests::{InProcess, Rig},
        };
        let rig = Rig::new();
        let libs = Arc::new(rig.libs(Box::new(InProcess)));
        let (socket, stop, server) = serve_launcher("nv", Arc::new(LibsLauncher(libs))).await;
        let client = TerminalClient::new(&socket);
        let status = client.status().await.unwrap();
        assert!(
            status["hardware"].as_u64().unwrap()
                >= u64::from(crate::terminal::HARDWARE_NVIDIA_SINCE)
        );

        // A checksum that differs, an architecture without a download, a
        // version that is not the module's: refused, nothing written.
        let wrong = "0".repeat(64);
        for (version, arch, sha, code) in [
            (V, Arch::X86_64, wrong.as_str(), "checksum"),
            (V, Arch::Aarch64, rig.sha256.as_str(), "not_found"),
            ("999.1.3", Arch::X86_64, rig.sha256.as_str(), "unavailable"),
        ] {
            let error = client
                .nvidia_libs(version, arch, sha, Want { cuda: true })
                .await
                .unwrap_err();
            assert!(
                matches!(&error, TerminalError::Refused { code: c, .. } if c == code),
                "{code}: {error:?}"
            );
        }
        assert!(!rig.data().path.join("hardware").exists());

        let answer = client
            .nvidia_libs(V, Arch::X86_64, &rig.sha256, Want { cuda: true })
            .await
            .unwrap();
        assert_eq!(answer.version, V);
        assert_eq!(answer.files.len(), 4);
        assert!(answer.removed.is_empty());
        assert!(rig.folder(V).join("libnvidia-encode.so.1").exists());

        // A request with another field, or any value that is not checked, is
        // malformed before it reaches the folder.
        for line in [
            format!(
                r#"{{"op":"hardware","action":{{"do":"nvidia-libs","version":"{V}","arch":"x86_64","sha256":"{}","want":["encode","decode"],"path":"/etc"}}}}"#,
                rig.sha256
            ),
            format!(
                r#"{{"op":"hardware","action":{{"do":"nvidia-libs","version":"../{V}","arch":"x86_64","sha256":"{}","want":["encode","decode"]}}}}"#,
                rig.sha256
            ),
        ] {
            let value = raw_request(client.socket(), &line).await;
            assert_eq!(value["ok"], false, "{line}");
            assert_eq!(value["code"], "invalid");
        }

        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[tokio::test]
    async fn sandbox_helpers_refuse_hardware() {
        let (socket, stop, server) = serve_launcher("hw-sandbox", Arc::new(SandboxLike)).await;
        let client = TerminalClient::new(&socket);
        let status = client.status().await.unwrap();
        assert!(status.get("hardware").is_none());
        assert!(matches!(
            client.hardware_probe().await,
            Err(TerminalError::Refused { code, .. }) if code == "unsupported"
        ));
        // NVIDIA's libraries come from the root helper only.
        assert!(matches!(
            client
                .nvidia_libs(
                    "595.112.07",
                    crate::hardware::makeself::Arch::X86_64,
                    &"a".repeat(64),
                    crate::hardware::makeself::Want::default()
                )
                .await,
            Err(TerminalError::Refused { code, .. }) if code == "unsupported"
        ));
        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());

        // The root helper's launcher says it serves the probe.
        let host = HostLauncher(test_shell());
        assert_eq!(
            host.status().await["hardware"],
            crate::terminal::HARDWARE_VERSION
        );
    }

    /// A launcher whose app side is `Apps` on a fixture (fake accounts and
    /// programs); it counts the `status` requests it served.
    #[cfg(target_os = "linux")]
    struct AppsLauncher {
        apps: Arc<crate::terminal::apps::Apps>,
        statuses: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[cfg(target_os = "linux")]
    #[async_trait]
    impl Launcher for AppsLauncher {
        async fn status(&self) -> Value {
            self.statuses.fetch_add(1, Ordering::SeqCst);
            json!({"user": "test", "apps": crate::terminal::APPS_VERSION})
        }
        async fn command(&self, _: i64, _: &str) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn run_command(
            &self,
            _: i64,
            _: &str,
            _: &str,
            _: &BTreeMap<String, String>,
            _: Duration,
        ) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn app(&self, action: AppAction) -> Result<Value, Refusal> {
            crate::terminal::apps::serve_with(self.apps.clone(), action).await
        }
    }

    /// A launcher whose session side is `Sessions` on a fixture (fake
    /// accounts and programs).
    #[cfg(target_os = "linux")]
    struct SessionsLauncher {
        sessions: Arc<crate::terminal::sessions::Sessions>,
    }

    #[cfg(target_os = "linux")]
    #[async_trait]
    impl Launcher for SessionsLauncher {
        async fn status(&self) -> Value {
            json!({"user": "test", "session": crate::terminal::SESSION_VERSION})
        }
        async fn command(&self, _: i64, _: &str) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn run_command(
            &self,
            _: i64,
            _: &str,
            _: &str,
            _: &BTreeMap<String, String>,
            _: Duration,
        ) -> Result<Command, Refusal> {
            Err(Refusal::new("unsupported", "no shells"))
        }
        async fn session(&self, action: SessionAction) -> Result<Value, Refusal> {
            crate::terminal::sessions::serve_with(self.sessions.clone(), action).await
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn session_ops_over_the_socket() {
        use crate::terminal::{sessions::tests::fixture, AppId, SessionId};
        let fx = fixture();
        let sessions = Arc::new(fx.sessions);
        let (socket, stop, server) = serve_launcher(
            "sessions",
            Arc::new(SessionsLauncher {
                sessions: sessions.clone(),
            }),
        )
        .await;
        let client = TerminalClient::new(&socket);
        // The area's version is `session`; `sessions` still counts shells.
        let status = client.status().await.unwrap();
        assert_eq!(status["session"], crate::terminal::SESSION_VERSION);
        assert_eq!(status["sessions"], 0);

        let line = |extra: &str| {
            format!(
                r#"{{"op":"session","action":{{"do":"start","app":"browser","package":"rast-browser","version":"0.1.0","session":"s3f9a0c41d2b7e655","user":7,"userStamp":1780000000000,"kind":"browser",{extra}"audio":true,"locale":"en-US","timezone":"Europe/Berlin","stream":"bin/rast-browser-stream","encoder":{{"device":"cpu","api":"software","element":"x264enc"}}}}}}"#
            )
        };
        // A value out of range is the helper's own `bad_request`; one that
        // is no checked type does not parse.
        let odd = raw_request(
            client.socket(),
            &line(r#""width":1921,"height":1080,"scale":1,"#),
        )
        .await;
        assert_eq!(odd["ok"], false);
        assert_eq!(odd["code"], "bad_request");
        let value = raw_request(
            client.socket(),
            &line(r#""width":1920,"height":1080,"scale":7,"#),
        )
        .await;
        assert_eq!(value["code"], "invalid");
        let started = raw_request(
            client.socket(),
            &line(r#""width":1920,"height":1080,"scale":1,"#),
        )
        .await;
        assert_eq!(started["ok"], true, "{started}");
        assert_eq!(started["started"], true);
        assert_eq!(started["browser"]["name"], "Google Chrome");

        let listed = client
            .browser_session(SessionAction::Status {})
            .await
            .unwrap();
        assert_eq!(listed["sessions"][0]["state"], "running");
        assert_eq!(listed["ready"], true);
        // Stop takes it away again.
        let again = client
            .browser_session(SessionAction::Stop {
                app: AppId::new("browser").unwrap(),
                session: SessionId::new("s3f9a0c41d2b7e655").unwrap(),
            })
            .await
            .unwrap();
        assert_eq!(again["stopped"], true);
        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());

        // The sandboxes' worker and older launchers refuse the whole area.
        let (socket, stop, server) = serve_launcher("nosessions", Arc::new(SandboxLike)).await;
        let client = TerminalClient::new(&socket);
        assert!(matches!(
            client.browser_session(SessionAction::Status {}).await,
            Err(TerminalError::Refused { code, .. }) if code == "unsupported"
        ));
        assert!(client.status().await.unwrap().get("session").is_none());
        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
        // The root helper's launcher reports the version.
        let host = HostLauncher(test_shell());
        assert_eq!(
            host.status().await["session"],
            crate::terminal::SESSION_VERSION
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn app_ops_over_the_socket() {
        use crate::terminal::{
            apps::tests::{apps_in, Root},
            AppEnv, AppId, Executable, HostApi, PackageId, Token, VersionText,
        };
        let root = Root::new("socket");
        let (apps, host) = apps_in(&root);
        let program = root.path("data/packages/runtimes/ai-agent/1.20.0/bin");
        std::fs::create_dir_all(&program).unwrap();
        std::fs::write(program.join("rast-ai-agent"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(
            program.join("rast-ai-agent"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let statuses = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (socket, stop, server) = serve_launcher(
            "apps",
            Arc::new(AppsLauncher {
                apps: Arc::new(apps),
                statuses,
            }),
        )
        .await;
        let client = TerminalClient::new(&socket);
        assert_eq!(
            client.status().await.unwrap()["apps"],
            crate::terminal::APPS_VERSION
        );
        let id = AppId::new("agent").unwrap();
        let prepared = client
            .app(AppAction::Prepare { app: id.clone() })
            .await
            .unwrap();
        assert_eq!(prepared["ok"], true);
        assert_eq!(prepared["user"], "rast-app-agent");
        assert_eq!(prepared["created"], true);
        let token = Token::new("cd".repeat(32)).unwrap();
        let started = client
            .app(AppAction::Start {
                app: id.clone(),
                package: PackageId::new("ai-agent").unwrap(),
                version: VersionText::new("1.20.0").unwrap(),
                executable: Executable::new("bin/rast-ai-agent").unwrap(),
                rast_version: VersionText::new("0.12.0").unwrap(),
                host_api: HostApi::new(11).unwrap(),
                token: token.clone(),
                rust_log: None,
                env: AppEnv::default(),
                sessions: false,
                limits: crate::resources::Limits::NONE,
                outlives_rast: false,
            })
            .await
            .unwrap();
        assert_eq!(started["unit"], "rast-app-agent.service");
        // The fake systemd-run ran with the fixed program and no secret.
        let run = host
            .calls()
            .into_iter()
            .find(|c| c[0] == crate::terminal::apps::SYSTEMD_RUN)
            .expect("systemd-run was asked");
        assert!(!run.join(" ").contains(token.as_str()));
        let listed = client.app(AppAction::Status {}).await.unwrap();
        assert_eq!(listed["apps"], json!([]));
        let stopped = client.app(AppAction::Stop { app: id }).await.unwrap();
        assert_eq!(stopped["ok"], true);

        // Refusals keep their codes; requests with extras do not parse.
        let value = raw_request(
            client.socket(),
            r#"{"op":"app","action":{"do":"open-socket","app":"agent"}}"#,
        )
        .await;
        assert_eq!(value["ok"], false);
        assert_eq!(value["code"], "not_found", "no socket yet");
        for bad in [
            r#"{"op":"app","action":{"do":"prepare","app":"agent","user":"root"}}"#,
            r#"{"op":"app","action":{"do":"stop","app":"../etc"}}"#,
            r#"{"op":"app","action":{"do":"status","unit":"ssh.service"}}"#,
        ] {
            let value = raw_request(client.socket(), bad).await;
            assert_eq!(value["ok"], false, "{bad}");
            assert_eq!(value["code"], "invalid", "{bad}");
        }
        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());
    }

    #[tokio::test]
    async fn sandbox_helpers_refuse_apps() {
        let (socket, stop, server) = serve_launcher("apps-sandbox", Arc::new(SandboxLike)).await;
        let client = TerminalClient::new(&socket);
        assert!(client.status().await.unwrap().get("apps").is_none());
        for action in [
            AppAction::Status {},
            AppAction::Prepare {
                app: crate::terminal::AppId::new("agent").unwrap(),
            },
        ] {
            assert!(matches!(
                client.app(action).await,
                Err(TerminalError::Refused { code, .. }) if code == "unsupported"
            ));
        }
        let _ = stop.send(());
        server.await.unwrap();
        let _ = std::fs::remove_dir_all(socket.parent().unwrap());

        // The root helper's launcher says it serves apps (where it can).
        let host = HostLauncher(test_shell());
        #[cfg(target_os = "linux")]
        assert_eq!(host.status().await["apps"], crate::terminal::APPS_VERSION);
        #[cfg(not(target_os = "linux"))]
        assert!(host.status().await.get("apps").is_none());
    }

    #[test]
    fn cgroups_name_the_unit_after_nothing_but_slices() {
        let line = |path: &str| format!("0::{path}\n");
        for yes in [
            "/system.slice/rast.service",
            "/system.slice/rast.service/",
            "/system.slice/rast.service/sub/group",
            "/rast.service",
            "/system.slice/system-rast.slice/rast.service",
        ] {
            assert!(cgroup_in_unit(&line(yes), "rast.service"), "{yes}");
        }
        for no in [
            "/",
            "",
            "/system.slice/rast-terminal.service",
            "/system.slice/not-rast.service",
            "/system.slice/rast.service.d",
            "/system.slice/rast.servic",
            "/system.slice/ssh.service/rast.service",
            "/user.slice/user-980.slice/user@980.service/app.slice/rast.service",
            "/user.slice/user-1000.slice/session-3.scope",
            "/system.slice/rast-app-agent.service",
        ] {
            assert!(!cgroup_in_unit(&line(no), "rast.service"), "{no}");
        }
        // Only the unified hierarchy's line counts; a v1 listing does not.
        assert!(!cgroup_in_unit(
            "12:cpu:/system.slice/rast.service\n1:name=systemd:/system.slice/rast.service\n",
            "rast.service"
        ));
        assert!(cgroup_in_unit(
            "1:name=systemd:/other\n0::/system.slice/rast.service\n",
            "rast.service"
        ));
        assert!(!cgroup_in_unit("", "rast.service"));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn peers_outside_rasts_unit_are_refused() {
        // A fixture /proc: `<pid>/cgroup` of this test process.
        let dir = std::env::temp_dir().join(format!("rast-term-cg-{}", std::process::id()));
        let me = std::process::id();
        let cgroup = dir.join(me.to_string()).join("cgroup");
        std::fs::create_dir_all(cgroup.parent().unwrap()).unwrap();
        let socket = dir.join("h.sock");
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        // SAFETY: getuid never fails.
        let uid = unsafe { libc::getuid() };
        let statuses = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let helper = Helper::new(
            Arc::new(AppsLauncher {
                apps: Arc::new(
                    crate::terminal::apps::tests::apps_in(
                        &crate::terminal::apps::tests::Root::new("peer"),
                    )
                    .0,
                ),
                statuses: statuses.clone(),
            }),
            Limits {
                total: 8,
                per_owner: 3,
            },
        );
        let check = PeerUnit {
            unit: "rast.service".into(),
            proc_root: dir.clone(),
        };
        let (stop, stopped) = oneshot::channel::<()>();
        let server = tokio::spawn(serve_checked(helper, listener, uid, Some(check), async {
            let _ = stopped.await;
        }));
        let client = TerminalClient::new(&socket);
        let served = || statuses.load(Ordering::SeqCst);

        // In the unit: served.
        std::fs::write(&cgroup, "0::/system.slice/rast.service\n").unwrap();
        client.status().await.unwrap();
        assert_eq!(served(), 1);
        // Below the unit's cgroup too.
        std::fs::write(&cgroup, "0::/system.slice/rast.service/x\n").unwrap();
        client.status().await.unwrap();
        assert_eq!(served(), 2);

        // Same uid, another cgroup: a shell, a cron job, another service.
        for other in [
            "0::/user.slice/user-1000.slice/session-3.scope\n",
            "0::/system.slice/rast-app-agent.service\n",
            "0::/user.slice/user-980.slice/user@980.service/app.slice/rast.service\n",
            "1:name=systemd:/system.slice/rast.service\n",
            "",
        ] {
            std::fs::write(&cgroup, other).unwrap();
            assert!(
                matches!(client.status().await, Err(TerminalError::Io(_))),
                "{other:?}"
            );
        }
        // No cgroup to read: refused.
        std::fs::remove_file(&cgroup).unwrap();
        assert!(client.status().await.is_err());
        assert_eq!(served(), 2, "nothing else was served");

        // The real /proc: this test process is not in rast.service.
        std::fs::create_dir_all(cgroup.parent().unwrap()).unwrap();
        let real = PeerUnit::new("rast.service");
        assert!(real.proc_root == std::path::Path::new("/proc"));
        let (a, b) = UnixStream::pair().unwrap();
        assert_eq!(
            real.allows(&a, Some(me as i32)),
            Err(PeerRefusal::OtherUnit),
            "a socket pair's peer is this process"
        );
        drop(b);

        // A peer that ended before it was looked at is refused, whatever
        // its pid's cgroup file says (here: a fixture that says it is in
        // the unit).
        if std::path::Path::new("/usr/bin/python3").exists() {
            let _ = stop.send(());
            server.await.unwrap();
            let _ = std::fs::remove_file(&socket);
            let listener = UnixListener::bind(&socket).unwrap();
            let mut child = std::process::Command::new("/usr/bin/python3")
                .arg("-I")
                .arg("-c")
                .arg(
                    "import socket,sys\ns=socket.socket(socket.AF_UNIX)\ns.connect(sys.argv[1])\ns.send(b'{\"op\":\"status\"}\\n')",
                )
                .arg(&socket)
                .stdin(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let gone = child.id();
            child.wait().unwrap();
            let fixture = dir.join(gone.to_string());
            std::fs::create_dir_all(&fixture).unwrap();
            std::fs::write(fixture.join("cgroup"), "0::/system.slice/rast.service\n").unwrap();
            // Not the same pid as ours, so it is a different user's check:
            // the python process ran as this uid.
            let before = served();
            let helper = Helper::new(
                Arc::new(AppsLauncher {
                    apps: Arc::new(
                        crate::terminal::apps::tests::apps_in(
                            &crate::terminal::apps::tests::Root::new("peer2"),
                        )
                        .0,
                    ),
                    statuses: statuses.clone(),
                }),
                Limits {
                    total: 8,
                    per_owner: 3,
                },
            );
            let (stop2, stopped2) = oneshot::channel::<()>();
            let server = tokio::spawn(serve_checked(
                helper,
                listener,
                uid,
                Some(PeerUnit {
                    unit: "rast.service".into(),
                    proc_root: dir.clone(),
                }),
                async {
                    let _ = stopped2.await;
                },
            ));
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(served(), before, "a peer that ended is refused");
            let _ = stop2.send(());
            server.await.unwrap();
        } else {
            let _ = stop.send(());
            server.await.unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_absent_helper_reads_as_off() {
        let client = TerminalClient::new("/nonexistent/rast-terminal.sock");
        assert!(matches!(client.status().await, Err(TerminalError::Off)));
    }
}
