//! The Browser app: Google Chrome running on the server, one per account
//! (plus a private window), shown in a RAST window as a stream of pictures
//! and driven with the person's mouse and keyboard.
//!
//! - **Confinement** ([`launch`]): every Chrome runs in a transient systemd
//!   unit as a system user of its own for the account, its profile under
//!   `/var/lib/private/rast-browser/` (root only), RAST's folders and the
//!   server's secrets hidden, and no network but the public-only proxy
//!   ([`proxy`]) on 127.0.0.1: pages reach the public internet, never this
//!   server or its private networks.
//! - **Sessions** ([`Session`]): an actor task owns the tabs and talks to
//!   Chrome over DevTools ([`cdp`]); every open window of the account is a
//!   viewer of the same browser (pictures of the active tab, the tab list,
//!   page dialogs, file choosers and downloads).
//! - **Files**: downloads land in the account's Home → `Downloads` (File
//!   Station's quota and live updates); uploads are files the person picks
//!   in File Station, copied where only their Chrome reads them.
//! - **Limits**: [`MAX_BROWSERS`] on the server, [`MAX_TABS`] each, closed
//!   after [`IDLE`] without a window (a private one after [`PRIVATE_IDLE`]).
//! - Activity Logs record starts, stops, downloads and clearing, never the
//!   pages visited.

pub mod cdp;
pub mod launch;
pub mod proxy;

use std::{
    collections::{HashMap, VecDeque},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, Weak,
    },
    time::{Duration, Instant},
};

use axum::body::Bytes;
use base64::Engine as _;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    config::Config,
    events::EventBus,
    storage::{ops, safe_path::Access, Storage},
};

use cdp::Cdp;

/// Browsers running on the server at once.
pub const MAX_BROWSERS: usize = 4;
/// Tabs in one browser.
pub const MAX_TABS: usize = 10;
/// A browser without a window stops after this.
pub const IDLE: Duration = Duration::from_secs(30 * 60);
/// A private window's browser stops this soon after its window closes.
pub const PRIVATE_IDLE: Duration = Duration::from_secs(2 * 60);
/// Memory one browser may use.
const MEMORY: &str = "2G";
/// The longest one browser runs (it starts again when a window opens).
const LIFETIME_SECS: u64 = 12 * 3600;
/// The shortest time between two pictures (about 30 a second).
const FRAME_GAP: Duration = Duration::from_millis(33);
/// The largest DevTools message read.
const MAX_MESSAGE: usize = 64 * 1024 * 1024;
/// The most one file choice uploads.
const MAX_UPLOAD: u64 = 2 * 1024 * 1024 * 1024;
/// The largest download when the account has no quota.
const MAX_DOWNLOAD: u64 = 16 * 1024 * 1024 * 1024;
/// Downloads listed in the window.
const RECENT_DOWNLOADS: usize = 10;
/// The folder of the account's Home downloads go to.
pub const DOWNLOADS_FOLDER: &str = "/Downloads";

/// One browser: an account's own, or its private window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    pub user: i64,
    pub private: bool,
}

impl Key {
    /// `u5` (kept profile) or `p5` (private window).
    pub fn tag(&self) -> String {
        format!("{}{}", if self.private { "p" } else { "u" }, self.user)
    }
}

/// What a window asks for when it opens the browser.
#[derive(Debug, Clone, Default)]
pub struct StartOptions {
    pub width: u32,
    pub height: u32,
    pub language: Option<String>,
    pub timezone: Option<String>,
}

/// Viewport bounds (CSS pixels).
pub fn clamp_viewport(width: u32, height: u32) -> (u32, u32) {
    (width.clamp(240, 3840), height.clamp(160, 2400))
}

/// Addresses the address bar and RAST AI may open: web pages only.
pub fn allowed_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    url.len() <= 8192
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
        && (lower == "about:blank"
            || (lower.starts_with("https://") && lower.len() > 8)
            || (lower.starts_with("http://") && lower.len() > 7))
}

/// A file name for a download: one path component, readable, not hidden.
pub fn download_name(suggested: &str) -> String {
    let base = suggested.rsplit(['/', '\\']).next().unwrap_or("");
    let mut name: String = base
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .trim_start_matches('.')
        .to_string();
    while name.len() > 200 {
        name.pop();
    }
    if name.is_empty() {
        "download".into()
    } else {
        name
    }
}

/// `name (n).ext`.
fn numbered(name: &str, n: u32) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 10 => format!("{stem} ({n}).{ext}"),
        _ => format!("{name} ({n})"),
    }
}

// ------------------------------------------------------------------ manager

/// Every browser on the server (in [`crate::state::AppState`]).
#[derive(Clone)]
pub struct Browsers {
    inner: Arc<Inner>,
}

struct Inner {
    config: Arc<Config>,
    db: SqlitePool,
    storage: Arc<Storage>,
    events: EventBus,
    sessions: Mutex<HashMap<Key, Arc<Session>>>,
    starting: tokio::sync::Mutex<()>,
}

impl Browsers {
    pub fn new(
        config: Arc<Config>,
        db: SqlitePool,
        storage: Arc<Storage>,
        events: EventBus,
    ) -> Self {
        let inner = Arc::new(Inner {
            config,
            db,
            storage,
            events,
            sessions: Mutex::new(HashMap::new()),
            starting: tokio::sync::Mutex::new(()),
        });
        if tokio::runtime::Handle::try_current().is_ok() {
            tokio::spawn(reap(Arc::downgrade(&inner)));
        }
        Self { inner }
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, HashMap<Key, Arc<Session>>> {
        self.inner
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// The running browser of `key`.
    pub fn get(&self, key: Key) -> Option<Arc<Session>> {
        self.sessions()
            .get(&key)
            .filter(|s| !s.is_stopped())
            .cloned()
    }

    /// Browsers running now.
    pub fn running(&self) -> usize {
        self.sessions().values().filter(|s| !s.is_stopped()).count()
    }

    /// Whether this server can run the Browser, and why not.
    pub fn available(&self) -> Result<(), String> {
        launch::find_chrome().map(|_| ()).ok_or_else(|| {
            "Google Chrome is not installed on this server. An administrator installs it with `sudo apt install google-chrome-stable` (or Chromium)."
                .to_string()
        })
    }

    /// The account's browser, started when it is not running.
    pub async fn open(
        &self,
        user: &AuthUser,
        private: bool,
        options: &StartOptions,
    ) -> Result<Arc<Session>, String> {
        let key = Key {
            user: user.id,
            private,
        };
        if let Some(session) = self.get(key) {
            return Ok(session);
        }
        let _starting = self.inner.starting.lock().await;
        if let Some(session) = self.get(key) {
            return Ok(session);
        }
        if self.running() >= MAX_BROWSERS {
            return Err(format!(
                "This server runs {MAX_BROWSERS} browsers at a time, and all of them are in use. One frees up when its owner closes it, or after {} minutes without a window.",
                IDLE.as_secs() / 60
            ));
        }
        self.available()?;
        let chrome = launch::find_chrome().unwrap_or_default().to_string();
        let proxy_port = proxy::port().await?;
        let dirs = Dirs::prepare(&self.inner.config.data_dir, key)
            .map_err(|e| format!("the browser's folder could not be made: {e}"))?;
        let language = options
            .language
            .clone()
            .filter(|l| valid_language(l))
            .unwrap_or_else(|| "en-US".into());
        let tag = key.tag();
        let launch = launch::Launch {
            chrome,
            unit: format!("rast-browser-{tag}-{:08x}", rand::random::<u32>()),
            system_user: format!("rast-browser-{tag}"),
            state_dir: (!private).then(|| format!("rast-browser/{tag}")),
            socket: dirs
                .root
                .join(format!("cdp-{:08x}.sock", rand::random::<u32>())),
            downloads: dirs.downloads.clone(),
            uploads: dirs.uploads.clone(),
            proxy_port,
            hidden: launch::hidden_paths(&self.inner.config),
            language: language.clone(),
            memory: MEMORY,
            lifetime_secs: LIFETIME_SECS,
        };
        let stream = launch::start(&launch, user.id, &user.username).await?;
        let (cdp, events) = Cdp::start(stream, MAX_MESSAGE);
        let version = cdp.call(None, "Browser.getVersion", json!({})).await?;
        let major = launch::major_version(version["product"].as_str().unwrap_or(""));
        let user_agent = launch::user_agent(&major);
        cdp.call(
            None,
            "Browser.setDownloadBehavior",
            json!({"behavior": "allowAndName", "downloadPath": launch::DOWNLOADS_IN_UNIT, "eventsEnabled": true}),
        )
        .await?;
        cdp.call(None, "Target.setDiscoverTargets", json!({"discover": true}))
            .await?;
        let (commands_tx, commands_rx) = mpsc::unbounded_channel();
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let (updates, _) = broadcast::channel(256);
        let (frames, _) = watch::channel(None);
        let active = Arc::new(Mutex::new(None));
        let session = Arc::new(Session {
            key,
            commands: commands_tx,
            input: input_tx,
            updates,
            frames,
            last: Mutex::new(Vec::new()),
            viewers: AtomicUsize::new(0),
            idle_since: Mutex::new(Instant::now()),
            stopped: AtomicBool::new(false),
            uploads: AtomicU64::new(0),
            dirs: dirs.clone(),
        });
        self.sessions().insert(key, session.clone());
        tokio::spawn(input_loop(cdp.clone(), active.clone(), input_rx));
        let restore = if private {
            Vec::new()
        } else {
            dirs.saved_tabs()
        };
        let actor = Actor {
            session: session.clone(),
            browsers: Arc::downgrade(&self.inner),
            cdp: cdp.clone(),
            user: user.clone(),
            tabs: Vec::new(),
            active: None,
            active_shared: active,
            viewport: clamp_viewport(options.width.max(1), options.height.max(1)),
            casting: None,
            last_ack: Instant::now(),
            activate_next: Vec::new(),
            dialog: None,
            chooser: None,
            downloads: HashMap::new(),
            recent: VecDeque::new(),
            restore,
            saved: Vec::new(),
            user_agent,
            major,
            language,
            timezone: options.timezone.clone().filter(|t| valid_timezone(t)),
        };
        tokio::spawn(actor.run(events, commands_rx));
        audit::record(
            &self.inner.db,
            AuditLog::new("browser.start")
                .actor(user)
                .object("browser", tag)
                .detail(if private { "private window" } else { "browser" })
                .success(),
        )
        .await;
        Ok(session)
    }

    /// Stop the account's browser (when running).
    pub fn stop(&self, key: Key, reason: &'static str) {
        if let Some(session) = self.get(key) {
            session.command(Command::Stop(reason));
        }
    }

    /// Stop the account's browser and remove its kept profile: sign-ins,
    /// cookies, history and cache.
    pub async fn clear(&self, user: &AuthUser) -> Result<(), String> {
        let key = Key {
            user: user.id,
            private: false,
        };
        if let Some(session) = self.get(key) {
            let (tx, rx) = oneshot::channel();
            session.command(Command::StopThen(tx));
            let _ = tokio::time::timeout(Duration::from_secs(10), rx).await;
        }
        let script = launch::clear_script(&key.tag())?;
        let output = crate::terminal::TerminalClient::default()
            .run(user.id, &user.username, &script, 60)
            .await
            .map_err(launch::helper_message)?;
        if output.exit_code != Some(0) {
            return Err("The browsing data could not be cleared.".into());
        }
        let dirs = Dirs::of(&self.inner.config.data_dir, key);
        let _ = std::fs::remove_file(dirs.root.join("tabs.json"));
        audit::record(
            &self.inner.db,
            AuditLog::new("browser.clear")
                .actor(user)
                .object("browser", key.tag())
                .success(),
        )
        .await;
        Ok(())
    }

    /// Copy files the person picked in File Station where only their
    /// browser reads them; their paths inside the browser.
    pub async fn stage_uploads(
        &self,
        session: &Session,
        user: &AuthUser,
        paths: &[String],
    ) -> Result<Vec<String>, String> {
        use crate::storage::safe_path;
        if paths.is_empty() || paths.len() > 32 {
            return Err("Pick 1 to 32 files.".into());
        }
        let n = session.uploads.fetch_add(1, Ordering::Relaxed) + 1;
        let folder = session.dirs.uploads.join(n.to_string());
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let _ = std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o755));
        let mut total = 0u64;
        let mut out = Vec::new();
        for path in paths {
            let resolved = ops::require_file(
                &self.inner.db,
                &self.inner.storage,
                user,
                path,
                Access::Read,
            )
            .await
            .map_err(|e| e.public_message())?;
            let name = resolved
                .physical
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or("not a file")?;
            if name.contains('/') || name.contains('\0') {
                return Err("not a file".into());
            }
            let checked = tokio::fs::symlink_metadata(&resolved.physical)
                .await
                .map_err(|e| e.to_string())?;
            total += checked.len();
            if total > MAX_UPLOAD {
                return Err("Files chosen at once are at most 2 GiB in all.".into());
            }
            let mut source = safe_path::open_read_no_follow_async(&resolved.physical)
                .await
                .map_err(|e| e.public_message())?;
            safe_path::verify_same_inode(
                &source.metadata().await.map_err(|e| e.to_string())?,
                &checked,
            )
            .map_err(|e| e.public_message())?;
            let target = folder.join(&name);
            let mut file = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(&target)
                .await
                .map_err(|e| e.to_string())?;
            tokio::io::copy(&mut source, &mut file)
                .await
                .map_err(|e| e.to_string())?;
            out.push(format!("{}/{n}/{name}", launch::UPLOADS_IN_UNIT));
        }
        Ok(out)
    }
}

/// Stop browsers left without a window.
async fn reap(inner: Weak<Inner>) {
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    loop {
        tick.tick().await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        let idle: Vec<Arc<Session>> = inner
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .filter(|s| s.viewers.load(Ordering::Relaxed) == 0)
            .filter(|s| {
                let limit = if s.key.private { PRIVATE_IDLE } else { IDLE };
                s.idle_since
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .elapsed()
                    >= limit
            })
            .cloned()
            .collect();
        for session in idle {
            session.command(Command::Stop("idle"));
        }
    }
}

// ---------------------------------------------------------------- folders

/// The account's folder under `<data_dir>/browser`: `downloads` (Chrome
/// writes, RAST moves files out), `uploads` (RAST writes, Chrome reads) and
/// `tabs.json` (the tabs to open again).
#[derive(Debug, Clone)]
struct Dirs {
    root: PathBuf,
    downloads: PathBuf,
    uploads: PathBuf,
}

impl Dirs {
    fn of(data_dir: &Path, key: Key) -> Self {
        let root = data_dir.join("browser").join(key.tag());
        Self {
            downloads: root.join("downloads"),
            uploads: root.join("uploads"),
            root,
        }
    }

    fn prepare(data_dir: &Path, key: Key) -> std::io::Result<Self> {
        let dirs = Self::of(data_dir, key);
        let base = data_dir.join("browser");
        std::fs::create_dir_all(&base)?;
        std::fs::set_permissions(&base, std::fs::Permissions::from_mode(0o700))?;
        std::fs::create_dir_all(&dirs.root)?;
        std::fs::set_permissions(&dirs.root, std::fs::Permissions::from_mode(0o755))?;
        dirs.empty();
        std::fs::create_dir_all(&dirs.downloads)?;
        std::fs::create_dir_all(&dirs.uploads)?;
        // Chrome's own system user writes downloads (not listing them:
        // they are named by id) and reads uploads.
        std::fs::set_permissions(&dirs.downloads, std::fs::Permissions::from_mode(0o733))?;
        std::fs::set_permissions(&dirs.uploads, std::fs::Permissions::from_mode(0o755))?;
        Ok(dirs)
    }

    /// Remove what a browser left.
    fn empty(&self) {
        for dir in [&self.downloads, &self.uploads] {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    match entry.file_type() {
                        Ok(t) if t.is_dir() => {
                            let _ = std::fs::remove_dir_all(&path);
                        }
                        _ => {
                            let _ = std::fs::remove_file(&path);
                        }
                    }
                }
            }
        }
        if let Ok(entries) = std::fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().ends_with(".sock") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }

    fn saved_tabs(&self) -> Vec<String> {
        std::fs::read(self.root.join("tabs.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Vec<String>>(&bytes).ok())
            .unwrap_or_default()
            .into_iter()
            .filter(|url| allowed_url(url) && url != "about:blank")
            .take(MAX_TABS)
            .collect()
    }

    fn save_tabs(&self, urls: &[String]) {
        let path = self.root.join("tabs.json");
        let temp = self.root.join("tabs.json.tmp");
        let Ok(bytes) = serde_json::to_vec(urls) else {
            return;
        };
        let written = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)
            .and_then(|mut f| std::io::Write::write_all(&mut f, &bytes));
        if written.is_ok() {
            let _ = std::fs::rename(&temp, &path);
        }
    }
}

fn valid_language(language: &str) -> bool {
    (2..=20).contains(&language.len())
        && language
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn valid_timezone(zone: &str) -> bool {
    (1..=64).contains(&zone.len())
        && zone
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))
}

// ---------------------------------------------------------------- session

/// What a window (or RAST AI) asks the browser to do.
pub enum Command {
    /// Windows came or went.
    Viewers,
    Resize {
        width: u32,
        height: u32,
    },
    Navigate(String),
    Back,
    Forward,
    Reload,
    StopLoading,
    NewTab(Option<String>),
    CloseTab(String),
    SwitchTab(String),
    Dialog {
        accept: bool,
        text: Option<String>,
    },
    /// Paths inside the browser for the open file chooser.
    Files(Vec<String>),
    CancelFiles,
    /// The text selected in the active tab.
    Copy(oneshot::Sender<String>),
    Stop(&'static str),
    StopThen(oneshot::Sender<()>),
    /// A download was moved to File Station (or not).
    Saved {
        id: String,
        result: Result<String, String>,
    },
}

/// Mouse and keyboard, sent to the active tab in order.
pub enum Input {
    Mouse(Value),
    Key(Value),
    Text(String),
}

/// A running browser.
pub struct Session {
    pub key: Key,
    commands: mpsc::UnboundedSender<Command>,
    input: mpsc::UnboundedSender<Input>,
    updates: broadcast::Sender<Arc<str>>,
    frames: watch::Sender<Option<Bytes>>,
    /// The latest message of each kind, for windows that open later.
    last: Mutex<Vec<(&'static str, Arc<str>)>>,
    viewers: AtomicUsize,
    idle_since: Mutex<Instant>,
    stopped: AtomicBool,
    uploads: AtomicU64,
    dirs: Dirs,
}

/// One window watching a browser (counted while it lives).
pub struct Viewer {
    pub session: Arc<Session>,
    pub updates: broadcast::Receiver<Arc<str>>,
    pub frames: watch::Receiver<Option<Bytes>>,
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.session.viewers.fetch_sub(1, Ordering::Relaxed);
        *self
            .session
            .idle_since
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Instant::now();
        self.session.command(Command::Viewers);
    }
}

impl Session {
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    pub fn command(&self, command: Command) {
        let _ = self.commands.send(command);
    }

    pub fn input(&self, input: Input) {
        let _ = self.input.send(input);
    }

    /// Watch the browser from one more window.
    pub fn join(self: &Arc<Self>) -> Viewer {
        let viewer = Viewer {
            session: self.clone(),
            updates: self.updates.subscribe(),
            frames: self.frames.subscribe(),
        };
        self.viewers.fetch_add(1, Ordering::Relaxed);
        self.command(Command::Viewers);
        viewer
    }

    /// The latest message of each kind.
    pub fn snapshot(&self) -> Vec<Arc<str>> {
        self.last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .map(|(_, text)| text.clone())
            .collect()
    }

    fn publish(&self, kind: &'static str, value: Value) {
        let text: Arc<str> = value.to_string().into();
        {
            let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
            match last.iter_mut().find(|(k, _)| *k == kind) {
                Some(slot) => slot.1 = text.clone(),
                None => last.push((kind, text.clone())),
            }
        }
        let _ = self.updates.send(text);
    }

    fn notice(&self, text: &str) {
        let _ = self
            .updates
            .send(json!({"type": "notice", "text": text}).to_string().into());
    }
}

/// Send input to the active tab in order; mouse moves in a row become the
/// last of them.
async fn input_loop(
    cdp: Arc<Cdp>,
    active: Arc<Mutex<Option<String>>>,
    mut rx: mpsc::UnboundedReceiver<Input>,
) {
    let mut queue: VecDeque<Input> = VecDeque::new();
    loop {
        if queue.is_empty() {
            match rx.recv().await {
                Some(input) => queue.push_back(input),
                None => return,
            }
        }
        while let Ok(more) = rx.try_recv() {
            queue.push_back(more);
        }
        let Some(input) = queue.pop_front() else {
            continue;
        };
        let is_move = |i: &Input| matches!(i, Input::Mouse(p) if p["type"] == "mouseMoved");
        if is_move(&input) && queue.front().is_some_and(is_move) {
            continue;
        }
        let Some(target) = active.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
            continue;
        };
        let sent = match input {
            Input::Mouse(params) => {
                cdp.post(Some(&target), "Input.dispatchMouseEvent", params)
                    .await
            }
            Input::Key(params) => {
                cdp.post(Some(&target), "Input.dispatchKeyEvent", params)
                    .await
            }
            Input::Text(text) => {
                cdp.post(Some(&target), "Input.insertText", json!({"text": text}))
                    .await
            }
        };
        if sent.is_err() {
            return;
        }
    }
}

// ------------------------------------------------------------------ actor

struct Tab {
    target: String,
    session: String,
    url: String,
    title: String,
    loading: bool,
    back: bool,
    forward: bool,
    crashed: bool,
}

struct Download {
    name: String,
    received: u64,
    total: u64,
    reported: Instant,
    checked: Instant,
}

struct Actor {
    session: Arc<Session>,
    browsers: Weak<Inner>,
    cdp: Arc<Cdp>,
    user: AuthUser,
    tabs: Vec<Tab>,
    /// The active tab's target id.
    active: Option<String>,
    /// The active tab's DevTools session, for [`input_loop`].
    active_shared: Arc<Mutex<Option<String>>>,
    viewport: (u32, u32),
    /// The DevTools session sending pictures.
    casting: Option<String>,
    last_ack: Instant,
    activate_next: Vec<String>,
    /// The open page dialog: its tab's session.
    dialog: Option<String>,
    /// The open file chooser: its tab's session and input element.
    chooser: Option<(String, i64)>,
    downloads: HashMap<String, Download>,
    recent: VecDeque<Value>,
    restore: Vec<String>,
    saved: Vec<String>,
    user_agent: String,
    major: String,
    language: String,
    timezone: Option<String>,
}

impl Actor {
    async fn run(
        mut self,
        mut events: mpsc::UnboundedReceiver<Value>,
        mut commands: mpsc::UnboundedReceiver<Command>,
    ) {
        let mut reason: &'static str = "stopped";
        let mut after: Option<oneshot::Sender<()>> = None;
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(event) => self.on_event(event).await,
                    None => { reason = "Chrome stopped"; break; }
                },
                command = commands.recv() => match command {
                    Some(Command::Stop(why)) => { reason = why; break; }
                    Some(Command::StopThen(tx)) => { reason = "cleared"; after = Some(tx); break; }
                    Some(command) => self.on_command(command).await,
                    None => break,
                },
            }
        }
        self.finish(reason).await;
        if let Some(tx) = after {
            let _ = tx.send(());
        }
    }

    async fn finish(&mut self, reason: &'static str) {
        self.session.stopped.store(true, Ordering::Relaxed);
        self.cdp.close().await;
        let text = match reason {
            "idle" => "The browser closed after a while without a window. Your tabs open again when you start it.",
            "closed" => "The browser is closed.",
            "cleared" => "Your browsing data is cleared.",
            "Chrome stopped" => "Chrome stopped. Start it again to go on.",
            _ => "The browser stopped.",
        };
        self.session.publish(
            "state",
            json!({"type": "stopped", "reason": reason, "text": text}),
        );
        if let Some(inner) = self.browsers.upgrade() {
            {
                let mut sessions = inner.sessions.lock().unwrap_or_else(|e| e.into_inner());
                if sessions
                    .get(&self.session.key)
                    .is_some_and(|s| Arc::ptr_eq(s, &self.session))
                {
                    sessions.remove(&self.session.key);
                }
            }
            // Downloads still being moved finish first.
            tokio::time::sleep(Duration::from_millis(200)).await;
            if self.downloads.is_empty() {
                self.session.dirs.empty();
            }
            audit::record(
                &inner.db,
                AuditLog::new("browser.stop")
                    .actor(&self.user)
                    .object("browser", self.session.key.tag())
                    .detail(reason)
                    .success(),
            )
            .await;
        }
    }

    fn tab(&self, target: &str) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.target == target)
    }

    fn tab_mut_by_session(&mut self, session: &str) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.session == session)
    }

    fn active_session(&self) -> Option<String> {
        self.active
            .as_deref()
            .and_then(|a| self.tab(a))
            .map(|t| t.session.clone())
    }

    fn publish_tabs(&mut self) {
        let tabs: Vec<Value> = self
            .tabs
            .iter()
            .map(|t| {
                json!({
                    "id": t.target,
                    "url": t.url,
                    "title": t.title,
                    "loading": t.loading,
                    "back": t.back,
                    "forward": t.forward,
                    "crashed": t.crashed,
                })
            })
            .collect();
        self.session.publish(
            "tabs",
            json!({
                "type": "tabs",
                "private": self.session.key.private,
                "active": self.active,
                "viewport": {"width": self.viewport.0, "height": self.viewport.1},
                "tabs": tabs,
                "max": MAX_TABS,
            }),
        );
        if !self.session.key.private {
            let urls: Vec<String> = self
                .tabs
                .iter()
                .map(|t| t.url.clone())
                .filter(|u| allowed_url(u) && u != "about:blank")
                .collect();
            if urls != self.saved && self.restore.is_empty() {
                self.session.dirs.save_tabs(&urls);
                self.saved = urls;
            }
        }
    }

    fn publish_downloads(&mut self) {
        let items: Vec<Value> = self.recent.iter().cloned().collect();
        self.session
            .publish("downloads", json!({"type": "downloads", "items": items}));
    }

    fn set_download(&mut self, id: &str, value: Value) {
        match self.recent.iter_mut().find(|d| d["id"] == id) {
            Some(slot) => *slot = value,
            None => {
                self.recent.push_front(value);
                self.recent.truncate(RECENT_DOWNLOADS);
            }
        }
        self.publish_downloads();
    }

    async fn on_event(&mut self, event: Value) {
        let method = event["method"].as_str().unwrap_or("");
        let params = &event["params"];
        let from = event["sessionId"].as_str().map(str::to_string);
        match method {
            "Target.targetCreated" if params["targetInfo"]["type"] == "page" => {
                self.attach(&params["targetInfo"]).await;
            }
            "Target.targetInfoChanged" if params["targetInfo"]["type"] == "page" => {
                let info = &params["targetInfo"];
                let id = info["targetId"].as_str().unwrap_or("");
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.target == id) {
                    tab.url = info["url"].as_str().unwrap_or("").to_string();
                    tab.title = info["title"].as_str().unwrap_or("").to_string();
                    self.publish_tabs();
                }
            }
            "Target.targetDestroyed" => {
                let id = params["targetId"].as_str().unwrap_or("").to_string();
                self.remove_tab(&id).await;
            }
            "Target.detachedFromTarget" => {
                if let Some(id) = params["targetId"].as_str() {
                    let id = id.to_string();
                    self.remove_tab(&id).await;
                }
            }
            "Target.targetCrashed" => {
                let id = params["targetId"].as_str().unwrap_or("");
                if let Some(tab) = self.tabs.iter_mut().find(|t| t.target == id) {
                    tab.crashed = true;
                    tab.loading = false;
                    self.publish_tabs();
                }
            }
            "Page.frameStartedLoading" | "Page.frameStoppedLoading" => {
                let loading = method == "Page.frameStartedLoading";
                let frame = params["frameId"].as_str().unwrap_or("").to_string();
                let Some(session) = from else { return };
                let main = match self.tab_mut_by_session(&session) {
                    Some(tab) if tab.target == frame => {
                        tab.loading = loading;
                        if loading {
                            tab.crashed = false;
                        }
                        true
                    }
                    _ => false,
                };
                if main {
                    self.refresh_history(&session).await;
                    self.publish_tabs();
                }
            }
            "Page.frameNavigated" if params["frame"]["parentId"].is_null() => {
                if let Some(session) = from {
                    self.refresh_history(&session).await;
                    self.publish_tabs();
                }
            }
            "Page.navigatedWithinDocument" => {
                if let Some(session) = from {
                    self.refresh_history(&session).await;
                    self.publish_tabs();
                }
            }
            "Page.screencastFrame" => {
                let ack = params["sessionId"].clone();
                let Some(session) = from else { return };
                if Some(&session) == self.casting.as_ref() {
                    if let Some(data) = params["data"].as_str() {
                        if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data) {
                            self.session.frames.send_replace(Some(Bytes::from(bytes)));
                        }
                    }
                }
                let now = Instant::now();
                let next = (self.last_ack + FRAME_GAP).max(now);
                self.last_ack = next;
                let wait = next - now;
                let cdp = self.cdp.clone();
                tokio::spawn(async move {
                    if !wait.is_zero() {
                        tokio::time::sleep(wait).await;
                    }
                    let _ = cdp
                        .post(
                            Some(&session),
                            "Page.screencastFrameAck",
                            json!({"sessionId": ack}),
                        )
                        .await;
                });
            }
            "Page.javascriptDialogOpening" => {
                let Some(session) = from else { return };
                if let Some(target) = self
                    .tabs
                    .iter()
                    .find(|t| t.session == session)
                    .map(|t| t.target.clone())
                {
                    self.activate(&target).await;
                }
                self.dialog = Some(session);
                self.session.publish(
                    "dialog",
                    json!({
                        "type": "dialog",
                        "open": true,
                        "kind": params["type"],
                        "message": params["message"].as_str().unwrap_or("").chars().take(4000).collect::<String>(),
                        "defaultPrompt": params["defaultPrompt"],
                        "url": params["url"],
                    }),
                );
            }
            "Page.javascriptDialogClosed" => {
                if self.dialog.is_some() && self.dialog == from {
                    self.dialog = None;
                    self.session
                        .publish("dialog", json!({"type": "dialog", "open": false}));
                }
            }
            "Page.fileChooserOpened" => {
                let (Some(session), Some(node)) = (from, params["backendNodeId"].as_i64()) else {
                    return;
                };
                self.chooser = Some((session, node));
                self.session.publish(
                    "chooser",
                    json!({"type": "chooser", "open": true, "multiple": params["mode"] == "selectMultiple"}),
                );
            }
            "Browser.downloadWillBegin" => {
                let id = params["guid"].as_str().unwrap_or("").to_string();
                if !valid_guid(&id) {
                    return;
                }
                let name = download_name(params["suggestedFilename"].as_str().unwrap_or(""));
                let now = Instant::now();
                self.downloads.insert(
                    id.clone(),
                    Download {
                        name: name.clone(),
                        received: 0,
                        total: 0,
                        reported: now,
                        checked: now - Duration::from_secs(5),
                    },
                );
                self.set_download(
                    &id,
                    json!({"id": id, "name": name, "state": "progress", "received": 0, "total": 0}),
                );
            }
            "Browser.downloadProgress" => {
                let id = params["guid"].as_str().unwrap_or("").to_string();
                let state = params["state"].as_str().unwrap_or("");
                let received = params["receivedBytes"].as_f64().unwrap_or(0.0).max(0.0) as u64;
                let total = params["totalBytes"].as_f64().unwrap_or(0.0).max(0.0) as u64;
                match state {
                    "completed" => {
                        let Some(download) = self.downloads.get(&id) else {
                            return;
                        };
                        let name = download.name.clone();
                        self.set_download(&id, json!({"id": id, "name": name, "state": "saving", "received": received, "total": received}));
                        self.move_download(id, name);
                    }
                    "canceled" => {
                        if let Some(download) = self.downloads.remove(&id) {
                            let name = download.name;
                            let current = self.recent.iter().find(|d| d["id"] == id).cloned();
                            if current.as_ref().is_some_and(|d| d["state"] == "failed") {
                                return;
                            }
                            self.set_download(
                                &id,
                                json!({"id": id, "name": name, "state": "canceled"}),
                            );
                        }
                    }
                    _ => self.download_progress(&id, received, total).await,
                }
            }
            _ => {}
        }
    }

    async fn download_progress(&mut self, id: &str, received: u64, total: u64) {
        let Some(download) = self.downloads.get_mut(id) else {
            return;
        };
        download.received = received;
        download.total = total;
        let check = download.checked.elapsed() >= Duration::from_secs(1);
        let report = download.reported.elapsed() >= Duration::from_millis(500);
        if check {
            download.checked = Instant::now();
        }
        if report {
            download.reported = Instant::now();
        }
        let name = download.name.clone();
        if check {
            let room = match self.browsers.upgrade() {
                Some(inner) => match crate::storage::quota::info(&inner.db, self.user.id).await {
                    Ok(info) if info.is_unlimited() => MAX_DOWNLOAD,
                    Ok(info) => (info.free_bytes().max(0) as u64).min(MAX_DOWNLOAD),
                    Err(_) => MAX_DOWNLOAD,
                },
                None => MAX_DOWNLOAD,
            };
            if received.max(total) > room {
                let _ = self
                    .cdp
                    .call(None, "Browser.cancelDownload", json!({"guid": id}))
                    .await;
                self.downloads.remove(id);
                self.set_download(
                    id,
                    json!({"id": id, "name": name, "state": "failed", "message": "There is not enough room in your Home folder for this download."}),
                );
                return;
            }
        }
        if report {
            self.set_download(id, json!({"id": id, "name": name, "state": "progress", "received": received, "total": total}));
        }
    }

    /// Move a finished download into the account's Home → Downloads.
    fn move_download(&self, id: String, name: String) {
        let Some(inner) = self.browsers.upgrade() else {
            return;
        };
        let session = self.session.clone();
        let user = self.user.clone();
        let file = self.session.dirs.downloads.join(&id);
        tokio::spawn(async move {
            let result = save_download(&inner, &user, &file, &name).await;
            let _ = std::fs::remove_file(&file);
            session.command(Command::Saved { id, result });
        });
    }

    async fn refresh_history(&mut self, session: &str) {
        let Ok(history) = self
            .cdp
            .call(Some(session), "Page.getNavigationHistory", json!({}))
            .await
        else {
            return;
        };
        let index = history["currentIndex"].as_i64().unwrap_or(0);
        let count = history["entries"].as_array().map_or(0, |e| e.len() as i64);
        // Chrome does not always tell a title change: the page's entry does.
        let current = usize::try_from(index)
            .ok()
            .and_then(|i| history["entries"].get(i))
            .cloned()
            .unwrap_or(Value::Null);
        if let Some(tab) = self.tab_mut_by_session(session) {
            tab.back = index > 0;
            tab.forward = index + 1 < count;
            if let Some(title) = current["title"].as_str().filter(|t| !t.is_empty()) {
                tab.title = title.to_string();
            }
            if let Some(url) = current["url"].as_str().filter(|u| !u.is_empty()) {
                tab.url = url.to_string();
            }
        }
    }

    async fn attach(&mut self, info: &Value) {
        let Some(target) = info["targetId"].as_str().map(str::to_string) else {
            return;
        };
        if self.tab(&target).is_some() {
            return;
        }
        if self.tabs.len() >= MAX_TABS {
            let _ = self
                .cdp
                .call(None, "Target.closeTarget", json!({"targetId": target}))
                .await;
            self.session.notice(&format!(
                "The Browser keeps up to {MAX_TABS} tabs. Close one to open another."
            ));
            return;
        }
        let Ok(attached) = self
            .cdp
            .call(
                None,
                "Target.attachToTarget",
                json!({"targetId": target, "flatten": true}),
            )
            .await
        else {
            return;
        };
        let Some(session) = attached["sessionId"].as_str().map(str::to_string) else {
            return;
        };
        let s = Some(session.as_str());
        let _ = self.cdp.call(s, "Page.enable", json!({})).await;
        let _ = self
            .cdp
            .call(
                s,
                "Page.setInterceptFileChooserDialog",
                json!({"enabled": true}),
            )
            .await;
        let _ = self
            .cdp
            .call(
                s,
                "Emulation.setFocusEmulationEnabled",
                json!({"enabled": true}),
            )
            .await;
        let brands = json!([
            {"brand": "Google Chrome", "version": self.major},
            {"brand": "Chromium", "version": self.major},
            {"brand": "Not_A Brand", "version": "24"},
        ]);
        let _ = self
            .cdp
            .call(
                s,
                "Emulation.setUserAgentOverride",
                json!({
                    "userAgent": self.user_agent,
                    "acceptLanguage": self.language,
                    "platform": "Linux x86_64",
                    "userAgentMetadata": {
                        "brands": brands,
                        "fullVersion": format!("{}.0.0.0", self.major),
                        "platform": "Linux",
                        "platformVersion": "",
                        "architecture": "x86",
                        "model": "",
                        "mobile": false,
                    },
                }),
            )
            .await;
        if let Some(zone) = &self.timezone {
            let _ = self
                .cdp
                .call(
                    s,
                    "Emulation.setTimezoneOverride",
                    json!({"timezoneId": zone}),
                )
                .await;
        }
        self.size_tab(&session).await;
        let url = info["url"].as_str().unwrap_or("").to_string();
        self.tabs.push(Tab {
            target: target.clone(),
            session: session.clone(),
            url: url.clone(),
            title: info["title"].as_str().unwrap_or("").to_string(),
            loading: false,
            back: false,
            forward: false,
            crashed: false,
        });
        let requested = self
            .activate_next
            .iter()
            .position(|t| *t == target)
            .map(|i| self.activate_next.remove(i))
            .is_some();
        if self.active.is_none() || requested || info["openerId"].is_string() {
            self.activate(&target).await;
        }
        // Tabs from before: the first tab opens the first of them.
        if !self.restore.is_empty()
            && self.tabs.len() == 1
            && (url.is_empty() || url == "about:blank")
        {
            let restore = std::mem::take(&mut self.restore);
            let cdp = self.cdp.clone();
            let first = session.clone();
            tokio::spawn(async move {
                for url in restore.iter().skip(1) {
                    let _ = cdp
                        .call(
                            None,
                            "Target.createTarget",
                            json!({"url": url, "background": true}),
                        )
                        .await;
                }
                let _ = cdp
                    .call(Some(&first), "Page.navigate", json!({"url": restore[0]}))
                    .await;
            });
        }
        self.publish_tabs();
    }

    async fn size_tab(&self, session: &str) {
        let _ = self
            .cdp
            .call(
                Some(session),
                "Emulation.setDeviceMetricsOverride",
                json!({"width": self.viewport.0, "height": self.viewport.1, "deviceScaleFactor": 1, "mobile": false}),
            )
            .await;
    }

    async fn activate(&mut self, target: &str) {
        let Some(session) = self.tab(target).map(|t| t.session.clone()) else {
            return;
        };
        if self.active.as_deref() == Some(target)
            && self.casting.as_deref() == Some(session.as_str())
        {
            return;
        }
        self.stop_cast().await;
        self.active = Some(target.to_string());
        *self.active_shared.lock().unwrap_or_else(|e| e.into_inner()) = Some(session.clone());
        let _ = self
            .cdp
            .call(None, "Target.activateTarget", json!({"targetId": target}))
            .await;
        self.size_tab(&session).await;
        self.start_cast().await;
        self.publish_tabs();
    }

    async fn start_cast(&mut self) {
        if self.session.viewers.load(Ordering::Relaxed) == 0 {
            return;
        }
        let Some(session) = self.active_session() else {
            return;
        };
        let started = self
            .cdp
            .call(
                Some(&session),
                "Page.startScreencast",
                json!({"format": "jpeg", "quality": 75, "maxWidth": self.viewport.0, "maxHeight": self.viewport.1, "everyNthFrame": 1}),
            )
            .await;
        if started.is_ok() {
            self.casting = Some(session);
        }
    }

    async fn stop_cast(&mut self) {
        if let Some(session) = self.casting.take() {
            let _ = self
                .cdp
                .call(Some(&session), "Page.stopScreencast", json!({}))
                .await;
        }
    }

    async fn remove_tab(&mut self, target: &str) {
        let Some(index) = self.tabs.iter().position(|t| t.target == target) else {
            return;
        };
        let tab = self.tabs.remove(index);
        if self.casting.as_deref() == Some(tab.session.as_str()) {
            self.casting = None;
        }
        if self.dialog.as_deref() == Some(tab.session.as_str()) {
            self.dialog = None;
            self.session
                .publish("dialog", json!({"type": "dialog", "open": false}));
        }
        if self
            .chooser
            .as_ref()
            .is_some_and(|(s, _)| *s == tab.session)
        {
            self.chooser = None;
            self.session
                .publish("chooser", json!({"type": "chooser", "open": false}));
        }
        if self.active.as_deref() == Some(target) {
            self.active = None;
            *self.active_shared.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let next = self
                .tabs
                .get(index.min(self.tabs.len().saturating_sub(1)))
                .map(|t| t.target.clone());
            match next {
                Some(next) => self.activate(&next).await,
                None => self.new_tab(None).await,
            }
        }
        self.publish_tabs();
    }

    async fn new_tab(&mut self, url: Option<String>) {
        if self.tabs.len() >= MAX_TABS {
            self.session.notice(&format!(
                "The Browser keeps up to {MAX_TABS} tabs. Close one to open another."
            ));
            return;
        }
        let url = url
            .filter(|u| allowed_url(u))
            .unwrap_or_else(|| "about:blank".into());
        if let Ok(created) = self
            .cdp
            .call(None, "Target.createTarget", json!({"url": url}))
            .await
        {
            if let Some(target) = created["targetId"].as_str() {
                if self.tab(target).is_some() {
                    let target = target.to_string();
                    self.activate(&target).await;
                } else {
                    self.activate_next.push(target.to_string());
                }
            }
        }
    }

    async fn on_command(&mut self, command: Command) {
        match command {
            Command::Viewers => {
                let watching = self.session.viewers.load(Ordering::Relaxed) > 0;
                if watching && self.casting.is_none() {
                    self.start_cast().await;
                } else if !watching {
                    self.stop_cast().await;
                }
            }
            Command::Resize { width, height } => {
                let size = clamp_viewport(width, height);
                if size != self.viewport {
                    self.viewport = size;
                    if let Some(session) = self.active_session() {
                        self.size_tab(&session).await;
                        self.stop_cast().await;
                        self.start_cast().await;
                    }
                    self.publish_tabs();
                }
            }
            Command::Navigate(url) => {
                if !allowed_url(&url) {
                    self.session
                        .notice("The Browser opens web addresses (http and https).");
                    return;
                }
                match self.active_session() {
                    Some(session) => self.spawn_call(session, "Page.navigate", json!({"url": url})),
                    None => self.new_tab(Some(url)).await,
                }
            }
            Command::Back => self.go(-1),
            Command::Forward => self.go(1),
            Command::Reload => {
                let Some(active) = self.active.clone() else {
                    return;
                };
                let crashed = self
                    .tab(&active)
                    .filter(|t| t.crashed)
                    .map(|t| t.url.clone());
                match crashed {
                    Some(url) => {
                        let _ = self
                            .cdp
                            .call(None, "Target.closeTarget", json!({"targetId": active}))
                            .await;
                        self.new_tab(Some(url)).await;
                    }
                    None => {
                        if let Some(session) = self.active_session() {
                            self.spawn_call(session, "Page.reload", json!({}));
                        }
                    }
                }
            }
            Command::StopLoading => {
                if let Some(session) = self.active_session() {
                    self.spawn_call(session, "Page.stopLoading", json!({}));
                }
            }
            Command::NewTab(url) => self.new_tab(url).await,
            Command::CloseTab(id) => {
                if self.tab(&id).is_none() {
                    return;
                }
                if self.tabs.len() == 1 {
                    self.new_tab(None).await;
                }
                let _ = self
                    .cdp
                    .call(None, "Target.closeTarget", json!({"targetId": id}))
                    .await;
            }
            Command::SwitchTab(id) => self.activate(&id).await,
            Command::Dialog { accept, text } => {
                let Some(session) = self.dialog.take() else {
                    return;
                };
                let mut params = json!({"accept": accept});
                if let Some(text) = text {
                    params["promptText"] = json!(text.chars().take(4000).collect::<String>());
                }
                let _ = self
                    .cdp
                    .call(Some(&session), "Page.handleJavaScriptDialog", params)
                    .await;
                self.session
                    .publish("dialog", json!({"type": "dialog", "open": false}));
            }
            Command::Files(paths) => {
                let Some((session, node)) = self.chooser.take() else {
                    return;
                };
                let _ = self
                    .cdp
                    .call(
                        Some(&session),
                        "DOM.setFileInputFiles",
                        json!({"files": paths, "backendNodeId": node}),
                    )
                    .await;
                self.session
                    .publish("chooser", json!({"type": "chooser", "open": false}));
            }
            Command::CancelFiles => {
                if self.chooser.take().is_some() {
                    self.session
                        .publish("chooser", json!({"type": "chooser", "open": false}));
                }
            }
            Command::Copy(reply) => {
                let Some(session) = self.active_session() else {
                    return;
                };
                let cdp = self.cdp.clone();
                tokio::spawn(async move {
                    let text = cdp
                        .call(
                            Some(&session),
                            "Runtime.evaluate",
                            json!({"expression": SELECTION, "returnByValue": true}),
                        )
                        .await
                        .ok()
                        .and_then(|r| {
                            r["result"]["value"]
                                .as_str()
                                .map(|s| s.chars().take(1_000_000).collect::<String>())
                        })
                        .unwrap_or_default();
                    let _ = reply.send(text);
                });
            }
            Command::Saved { id, result } => {
                let Some(download) = self.downloads.remove(&id) else {
                    return;
                };
                let value = match result {
                    Ok(path) => {
                        json!({"id": id, "name": download.name, "state": "done", "path": path, "total": download.received.max(download.total)})
                    }
                    Err(message) => {
                        json!({"id": id, "name": download.name, "state": "failed", "message": message})
                    }
                };
                self.set_download(&id, value);
            }
            Command::Stop(_) | Command::StopThen(_) => {}
        }
    }

    /// One step back (-1) or forward (1) in the active tab's history.
    fn go(&self, step: i64) {
        let Some(session) = self.active_session() else {
            return;
        };
        let cdp = self.cdp.clone();
        tokio::spawn(async move {
            let Ok(history) = cdp
                .call(Some(&session), "Page.getNavigationHistory", json!({}))
                .await
            else {
                return;
            };
            let index = history["currentIndex"].as_i64().unwrap_or(0) + step;
            if let Some(entry) = history["entries"]
                .as_array()
                .and_then(|e| e.get(usize::try_from(index).ok()?))
            {
                let _ = cdp
                    .call(
                        Some(&session),
                        "Page.navigateToHistoryEntry",
                        json!({"entryId": entry["id"]}),
                    )
                    .await;
            }
        });
    }

    fn spawn_call(&self, session: String, method: &'static str, params: Value) {
        let cdp = self.cdp.clone();
        let notice = self.session.clone();
        tokio::spawn(async move {
            if let Ok(answer) = cdp.call(Some(&session), method, params).await {
                if let Some(error) = answer["errorText"].as_str() {
                    if error != "net::ERR_ABORTED" {
                        notice.notice(&format!("This page could not open ({error})."));
                    }
                }
            }
        });
    }
}

/// The text the person selected in the page (or in its focused field).
const SELECTION: &str = "(() => { const a = document.activeElement; if (a && (a.tagName === 'TEXTAREA' || a.tagName === 'INPUT') && typeof a.selectionStart === 'number') return a.value.substring(a.selectionStart, a.selectionEnd); return String(getSelection() || ''); })()";

fn valid_guid(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

/// A free name in the account's Downloads folder (made when missing).
async fn free_download_name(inner: &Inner, user: &AuthUser, name: &str) -> Result<String, String> {
    if ops::stat(&inner.db, &inner.storage, user, DOWNLOADS_FOLDER)
        .await
        .is_err()
    {
        let entry = ops::mkdir(&inner.db, &inner.storage, user, DOWNLOADS_FOLDER)
            .await
            .map_err(|e| e.public_message())?;
        crate::realtime::publish_commit(
            &inner.events,
            &inner.db,
            user,
            "mkdir",
            std::slice::from_ref(&entry.path),
            Some(&entry),
            false,
        )
        .await;
    }
    for n in 0..1000u32 {
        let candidate = if n == 0 {
            name.to_string()
        } else {
            numbered(name, n)
        };
        if ops::stat(
            &inner.db,
            &inner.storage,
            user,
            &format!("{DOWNLOADS_FOLDER}/{candidate}"),
        )
        .await
        .is_err()
        {
            return Ok(candidate);
        }
    }
    Err("Your Downloads folder has too many files of this name.".into())
}

/// Copy the finished download Chrome wrote (named by its id, owned by
/// Chrome's own user) into the account's Downloads.
async fn save_download(
    inner: &Inner,
    user: &AuthUser,
    file: &Path,
    name: &str,
) -> Result<String, String> {
    use tokio::io::AsyncWriteExt;
    let path = file.to_path_buf();
    let opened = tokio::task::spawn_blocking(move || {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)?;
        let meta = file.metadata()?;
        // Chrome's file only: no link to something of RAST's.
        // SAFETY: geteuid has no preconditions.
        let own = unsafe { libc::geteuid() };
        if !meta.is_file() || meta.nlink() != 1 || meta.uid() == own {
            return Err(std::io::Error::other("not a download"));
        }
        Ok((file, meta.len()))
    })
    .await
    .map_err(|e| e.to_string())?;
    let (file, size) = opened.map_err(|_| "The download could not be read.".to_string())?;
    let name = free_download_name(inner, user, name).await?;
    let mut plan = ops::plan_upload(
        &inner.db,
        &inner.storage,
        user,
        DOWNLOADS_FOLDER,
        &name,
        false,
        size,
    )
    .await
    .map_err(|e| e.public_message())?;
    let mut source = tokio::fs::File::from_std(file);
    let copied = match tokio::io::copy(&mut source, &mut plan.file).await {
        Ok(n) => n,
        Err(error) => {
            ops::abort_upload(&inner.db, user, plan).await;
            return Err(format!("The download could not be saved: {error}"));
        }
    };
    if copied != size || plan.file.flush().await.is_err() {
        ops::abort_upload(&inner.db, user, plan).await;
        return Err("The download could not be saved.".into());
    }
    let entry = ops::commit_upload(&inner.db, &inner.storage, user, plan, size)
        .await
        .map_err(|e| e.public_message())?;
    crate::realtime::publish_commit(
        &inner.events,
        &inner.db,
        user,
        "upload",
        std::slice::from_ref(&entry.path),
        Some(&entry),
        true,
    )
    .await;
    audit::record(
        &inner.db,
        AuditLog::new("browser.download")
            .actor(user)
            .object("file", entry.path.clone())
            .path(entry.path.clone())
            .success(),
    )
    .await;
    Ok(entry.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_addresses_open() {
        assert!(allowed_url("https://example.com/a?b=c"));
        assert!(allowed_url("http://example.com"));
        assert!(allowed_url("about:blank"));
        for refused in [
            "file:///etc/passwd",
            "chrome://settings",
            "javascript:alert(1)",
            "view-source:https://example.com",
            "data:text/html,hi",
            "https://",
            "https://exa mple.com",
            "https://example.com/\n",
        ] {
            assert!(!allowed_url(refused), "{refused}");
        }
    }

    #[test]
    fn download_names_are_one_plain_file_name() {
        assert_eq!(download_name("report.pdf"), "report.pdf");
        assert_eq!(download_name("../../etc/passwd"), "passwd");
        assert_eq!(download_name("a\\b\\c.txt"), "c.txt");
        assert_eq!(download_name(".bashrc"), "bashrc");
        assert_eq!(download_name(""), "download");
        assert_eq!(download_name("..."), "download");
        assert_eq!(download_name("x\u{7}y.zip"), "xy.zip");
        assert!(download_name(&"a".repeat(500)).len() <= 200);
        assert_eq!(numbered("report.pdf", 2), "report (2).pdf");
        assert_eq!(numbered("archive", 1), "archive (1)");
    }

    #[test]
    fn sizes_and_settings_are_bounded() {
        assert_eq!(clamp_viewport(10, 10), (240, 160));
        assert_eq!(clamp_viewport(9000, 9000), (3840, 2400));
        assert!(valid_language("id-ID") && !valid_language("en US") && !valid_language("x"));
        assert!(valid_timezone("Asia/Jakarta") && !valid_timezone("Asia/Jakarta; rm"));
        assert!(valid_guid("a63cceff-e0ef-45b0-b3e5-e25a15b8b9b7") && !valid_guid("../x"));
        assert_eq!(
            Key {
                user: 5,
                private: false
            }
            .tag(),
            "u5"
        );
        assert_eq!(
            Key {
                user: 5,
                private: true
            }
            .tag(),
            "p5"
        );
    }

    #[test]
    fn folders_let_chrome_write_downloads_and_read_uploads_only() {
        let base =
            std::env::temp_dir().join(format!("rast-browser-test-{}", rand::random::<u32>()));
        let dirs = Dirs::prepare(
            &base,
            Key {
                user: 3,
                private: false,
            },
        )
        .expect("dirs");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&base.join("browser")), 0o700);
        assert_eq!(mode(&dirs.downloads), 0o733);
        assert_eq!(mode(&dirs.uploads), 0o755);
        dirs.save_tabs(&["https://example.com/".into(), "file:///etc/passwd".into()]);
        assert_eq!(dirs.saved_tabs(), vec!["https://example.com/".to_string()]);
        std::fs::write(dirs.downloads.join("left"), b"x").unwrap();
        dirs.empty();
        assert!(std::fs::read_dir(&dirs.downloads).unwrap().next().is_none());
        let _ = std::fs::remove_dir_all(&base);
    }
}
