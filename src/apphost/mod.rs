//! Package Center apps (`type: "app"` packages, see
//! [`crate::packages::manifest::AppSpec`]).
//!
//! For each installed app package (its default version) RAST:
//!
//! * has the app's server program run, restarting it when it stops (1 s, 2 s,
//!   4 s … at most 60 s apart). The program runs under a system user of its
//!   own, in a transient unit the root helper starts (`docs/PACKAGE-USERS.md`):
//!   RAST asks the helper to `prepare` the user and folders, then to `start`
//!   the unit, reads its state when the program ends (and now and then
//!   besides, [`exit`]) and asks `stop` when the app ends. Without a helper
//!   that serves `apps` the server stays stopped (`needs` in its status says
//!   why). `app_servers_same_user` (development only) runs it as a child of
//!   RAST instead, with a cleared environment;
//! * gives the program `RAST_APP_SOCKET` (where it serves HTTP),
//!   `RAST_HOST_SOCKET` (where RAST answers the host API, [`host_api`]),
//!   `RAST_APP_TOKEN` (the secret both sides send) and `RAST_APP_DATA` (its own
//!   data folder);
//! * forwards requests below the app's `apiPrefix` to it ([`proxy`]) once its
//!   own sign-in, CSRF and app access checks passed, saying who asks;
//! * serves the app's window files for the desktop to load ([`proxy::files`]).
//!
//! Everything an app keeps lives in `<data_dir>/apps/<app id>/`: `data/`, and
//! the socket folders `app/` (`app.sock`, the program listens) and `host/`
//! (`host.sock`, RAST listens). Each side checks the peer's user after
//! connecting. Apps without a server program get none of this. Installing,
//! updating, switching or removing the package restarts or stops the app (on
//! `package.changed`).

mod copies;
mod ending;
mod exit;
pub mod guests;
pub mod host_api;
pub mod host_engine;
pub mod host_hardware;
pub mod host_sessions;
pub mod host_webapps;
pub mod migrate;
pub mod pro;
pub mod proxy;
pub mod site;
pub mod ws;

use std::{
    collections::BTreeMap,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant},
};

use rand::RngCore;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::watch,
};

use crate::{
    config::Config,
    db::now_ms,
    events::EventScope,
    packages::{
        manifest::{AppServer, AppSpec, PackageIcon},
        store,
    },
    state::AppState,
    terminal::{AppAction, TerminalClient},
};

/// Published to administrators when an app server's status changes:
/// `{app, server}` (`server` as in [`ServerStatus`]).
pub const SERVER_EVENT: &str = "app.server";

/// [`ServerStatus::needs`] when the root helper is off.
pub const NEEDS_HELPER: &str = "helper";
/// [`ServerStatus::needs`] when the root helper is from before app servers.
pub const NEEDS_HELPER_RESTART: &str = "helper-restart";

/// How often the helper is asked for the state of an app's unit while it is
/// not running, or RAST is not told when it ends. Each time it runs
/// `systemctl`.
#[cfg(not(test))]
const POLL: Duration = Duration::from_secs(5);
#[cfg(test)]
const POLL: Duration = Duration::from_millis(40);
/// And while its process runs and the kernel tells of its end ([`exit`]).
#[cfg(not(test))]
const WATCHED_POLL: Duration = Duration::from_secs(120);
#[cfg(test)]
const WATCHED_POLL: Duration = Duration::from_secs(60);
/// systemd hears of an ended process in the same moment as RAST: how long it
/// gets to decide what comes next before it is asked.
const SETTLE: Duration = Duration::from_millis(250);
/// How often a missing or old helper is asked again.
#[cfg(not(test))]
const HELPER_RETRY: Duration = Duration::from_secs(30);
#[cfg(test)]
const HELPER_RETRY: Duration = Duration::from_millis(100);

/// What RAST knows of a running app's server.
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatus {
    /// `starting`, `running`, `restarting`, `stopped` or `none` (window only).
    pub state: String,
    pub pid: Option<u32>,
    pub restarts: u32,
    /// How the server last ended, with the last lines of its journal; or why
    /// it cannot run (see `needs`).
    pub last_error: Option<String>,
    pub since: i64,
    /// `helper` or `helper-restart` while the server stays stopped because
    /// the root helper is off or from before app servers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needs: Option<String>,
}

/// Whose process may sit on the other end of the app's sockets.
#[derive(Debug, Clone, Copy, Default)]
struct Trust {
    /// The package's user (RAST's own in same-user mode); `None` until known,
    /// and then every peer is refused.
    uid: Option<u32>,
    /// The root helper can open the app's socket for the `rast` group
    /// (`open-socket`): own-user mode.
    helper_opens_socket: bool,
}

/// An installed app package, as RAST runs it.
pub struct App {
    pub app_id: String,
    pub package_id: String,
    pub name: String,
    pub description: String,
    pub icon: Option<PackageIcon>,
    pub version: String,
    pub revision: u32,
    /// The installed version's folder.
    pub root: PathBuf,
    pub spec: AppSpec,
    /// `<data_dir>/apps/<app id>`.
    pub dir: PathBuf,
    pub token: String,
    stop: watch::Sender<bool>,
    status: Mutex<ServerStatus>,
    /// The root helper that runs the server (and opens its socket).
    helper: TerminalClient,
    trust: Mutex<Trust>,
    /// `open-socket` was asked for the current socket.
    socket_opened: AtomicBool,
    /// RAST is stopping: an app that outlives RAST is left running.
    rast_stopping: AtomicBool,
    /// The last request that waited for the server to start got no answer.
    waited_in_vain: AtomicBool,
    /// The WebSockets open through the pass-through (see [`ws`]).
    sockets: ws::Sockets,
    /// Those of people without an account (see [`guests`]).
    guest_sockets: ws::Sockets,
}

impl App {
    /// An installed app as the host API sees it, with no server started:
    /// for tests that call host API routes directly.
    #[doc(hidden)]
    pub fn for_tests(app_id: &str, spec: AppSpec, dir: PathBuf) -> Arc<App> {
        Self::for_tests_in_package(app_id, app_id, spec, dir)
    }

    /// [`Self::for_tests`] from the package `package_id` (RAST AI: app
    /// `agent`, package `ai-agent`).
    #[doc(hidden)]
    pub fn for_tests_in_package(
        app_id: &str,
        package_id: &str,
        spec: AppSpec,
        dir: PathBuf,
    ) -> Arc<App> {
        Arc::new(Self::blank(
            app_id,
            package_id,
            spec,
            dir,
            TerminalClient::new("/nonexistent/helper.sock"),
        ))
    }

    fn blank(
        app_id: &str,
        package_id: &str,
        spec: AppSpec,
        dir: PathBuf,
        helper: TerminalClient,
    ) -> App {
        let (stop, _) = watch::channel(false);
        App {
            dir,
            app_id: app_id.to_string(),
            package_id: package_id.to_string(),
            name: app_id.to_string(),
            description: String::new(),
            icon: None,
            version: "1.0.0".into(),
            revision: 1,
            root: PathBuf::new(),
            spec,
            token: new_token(),
            stop,
            status: Mutex::new(ServerStatus::default()),
            helper,
            trust: Mutex::new(Trust::default()),
            socket_opened: AtomicBool::new(false),
            rast_stopping: AtomicBool::new(false),
            waited_in_vain: AtomicBool::new(false),
            sockets: ws::Sockets::default(),
            guest_sockets: ws::Sockets::for_guests(),
        }
    }

    /// Where the program listens (`app/` is the package's folder).
    pub fn app_socket(&self) -> PathBuf {
        self.dir.join("app").join("app.sock")
    }
    /// Where RAST answers the host API (`host/` is RAST's folder).
    pub fn host_socket(&self) -> PathBuf {
        self.dir.join("host").join("host.sock")
    }
    /// The user a peer on the app's sockets must be: the package's own user,
    /// or RAST's in same-user mode. `None` while unknown.
    pub fn peer_uid(&self) -> Option<u32> {
        self.trust.lock().unwrap_or_else(|e| e.into_inner()).uid
    }
    fn trust_peer(&self, uid: u32, helper_opens_socket: bool) {
        *self.trust.lock().unwrap_or_else(|e| e.into_inner()) = Trust {
            uid: Some(uid),
            helper_opens_socket,
        };
        self.socket_opened.store(false, Ordering::SeqCst);
    }
    #[cfg(test)]
    pub(crate) fn trust_test_peer(&self, uid: u32) {
        self.trust_peer(uid, false);
    }
    /// Tests: the app's server runs under `pid`.
    #[doc(hidden)]
    pub fn set_running_for_tests(&self, pid: u32) {
        let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
        status.state = "running".into();
        status.pid = Some(pid);
    }
    #[cfg(test)]
    fn set_state_for_tests(&self, state: &str) {
        self.status.lock().unwrap().state = state.into();
    }
    fn helper_opens_socket(&self) -> bool {
        self.trust
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .helper_opens_socket
    }
    pub fn data_dir(&self) -> PathBuf {
        self.dir.join("data")
    }
    pub fn status(&self) -> ServerStatus {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// The API path below which requests go to this app, if it has a server.
    pub fn api_prefix(&self) -> Option<&str> {
        self.spec.server.as_ref().map(|s| s.api_prefix.as_str())
    }
    /// Whether `path` is the app's API prefix or below it.
    pub fn serves(&self, path: &str) -> bool {
        self.api_prefix().is_some_and(|prefix| {
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }
    fn same_install(&self, other: &Installed) -> bool {
        self.package_id == other.package_id
            && self.version == other.version
            && self.revision == other.revision
            && self.root == other.root
    }
}

/// An installed app package version (from the package store).
struct Installed {
    package_id: String,
    name: String,
    description: String,
    icon: Option<PackageIcon>,
    version: String,
    revision: u32,
    root: PathBuf,
    spec: AppSpec,
}

/// The running apps, by app id.
#[derive(Clone, Default)]
pub struct AppHost {
    apps: Arc<RwLock<BTreeMap<String, Arc<App>>>>,
    sync: Arc<tokio::sync::Mutex<()>>,
    /// The root helper that runs app servers.
    helper: Arc<TerminalClient>,
    /// What the pass-through's sockets of all apps share.
    ws: Arc<ws::Shared>,
    /// The same for people without an account.
    guest_ws: ws::GuestShared,
    /// Whether the list of apps says what is installed (see [`AppHost::known`]).
    known: Arc<AtomicBool>,
    /// The apps' window files, compressed.
    copies: Arc<copies::Copies>,
}

impl AppHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// An `AppHost` that asks the helper on `socket`: for tests.
    #[doc(hidden)]
    pub fn with_helper(helper: TerminalClient) -> Self {
        Self {
            helper: Arc::new(helper),
            ..Self::default()
        }
    }

    pub fn list(&self) -> Vec<Arc<App>> {
        self.apps
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    /// Tests: drops an app, as a sync that no longer wants it does.
    #[doc(hidden)]
    pub fn remove_for_tests(&self, app_id: &str) {
        self.apps
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(app_id);
    }

    /// Run `app` as if installed (no server started): for tests.
    #[doc(hidden)]
    pub fn insert_for_tests(&self, app: Arc<App>) {
        self.known.store(true, Ordering::SeqCst);
        self.apps
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(app.app_id.clone(), app);
    }

    /// Whether an app that is not in the list is not installed. False until
    /// the installed packages were read after RAST started, and once it is
    /// shutting down: the list is empty then. Read the list first, then this.
    pub fn known(&self) -> bool {
        self.known.load(Ordering::SeqCst)
    }

    pub fn get(&self, app_id: &str) -> Option<Arc<App>> {
        self.apps
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(app_id)
            .cloned()
    }

    /// The app whose API `path` is under.
    pub fn for_path(&self, path: &str) -> Option<Arc<App>> {
        self.list().into_iter().find(|app| app.serves(path))
    }

    /// Start, restart or stop apps to match what is installed: the default
    /// version of every app package.
    pub async fn sync(&self, state: &AppState) {
        let _one_at_a_time = self.sync.lock().await;
        let installed = match installed_apps(state).await {
            Ok(list) => list,
            Err(error) => {
                tracing::warn!(%error, "cannot read installed app packages");
                return;
            }
        };
        let mut wanted: BTreeMap<String, Installed> = BTreeMap::new();
        for app in installed {
            // Two packages naming the same app: the first (by package id) runs.
            wanted.entry(app.spec.id.clone()).or_insert(app);
        }
        let mut stopping = Vec::new();
        let mut starting = Vec::new();
        {
            let mut apps = self.apps.write().unwrap_or_else(|e| e.into_inner());
            let current: Vec<String> = apps.keys().cloned().collect();
            for id in current {
                let keep = wanted.get(&id).is_some_and(|w| apps[&id].same_install(w));
                if !keep {
                    if let Some(old) = apps.remove(&id) {
                        stopping.push(old);
                    }
                }
            }
            for (id, install) in wanted {
                if apps.contains_key(&id) {
                    continue;
                }
                let mut app = App::blank(
                    &id,
                    &install.package_id,
                    install.spec,
                    state.config.data_dir.join("apps").join(&id),
                    (*self.helper).clone(),
                );
                app.name = install.name;
                app.description = install.description;
                app.icon = install.icon;
                app.version = install.version;
                app.revision = install.revision;
                app.root = install.root;
                app.status = Mutex::new(ServerStatus {
                    state: "starting".into(),
                    since: now_ms(),
                    ..Default::default()
                });
                let app = Arc::new(app);
                apps.insert(id, app.clone());
                starting.push(app);
            }
        }
        // Access rules, the desktop and pinning know the apps that are there now.
        crate::access::set_package_apps(
            self.list()
                .iter()
                .map(|app| crate::access::PackageApp {
                    id: app.app_id.clone(),
                    name: app.name.clone(),
                    description: app.description.clone(),
                    window_only: app.spec.server.is_none(),
                })
                .collect(),
        );
        self.known.store(true, Ordering::SeqCst);
        for app in stopping {
            tracing::info!(app = %app.app_id, version = %app.version, "stopping app");
            let _ = app.stop.send(true);
            // Wait for the old server to leave before the new one binds.
            let mut waited = 0;
            while app.status().state != "stopped" && waited < 150 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                waited += 1;
            }
        }
        for app in starting {
            tracing::info!(app = %app.app_id, version = %app.version, "starting app");
            tokio::spawn(supervise(state.clone(), app));
        }
        let (copies, cfg, apps) = (self.copies.clone(), state.config.clone(), self.list());
        tokio::task::spawn_blocking(move || copies.prepare(&cfg, &apps));
    }

    /// Start installed apps now and follow package changes.
    pub fn spawn(state: AppState) {
        tokio::spawn(async move {
            let mut events = state.events.subscribe();
            state.apps.sync(&state).await;
            loop {
                match events.recv().await {
                    Ok(event) if event.kind == "package.changed" => {
                        // Several changes in a row: one sync after they settle.
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        while events.try_recv().is_ok() {}
                        state.apps.sync(&state).await;
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        state.apps.sync(&state).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    /// Stop every app (RAST is shutting down). They stop side by side and
    /// share one time limit. Units of their own are systemd's to end (they
    /// are bound to `rast.service`), so RAST waits for them only briefly;
    /// children of RAST get the time [`terminate`] gives them.
    pub async fn stop_all(&self, cfg: &Config) {
        let limit = if cfg.app_servers_same_user {
            Duration::from_secs(12)
        } else {
            Duration::from_secs(3)
        };
        self.known.store(false, Ordering::SeqCst);
        let apps: Vec<Arc<App>> = {
            let mut map = self.apps.write().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *map).into_values().collect()
        };
        for app in &apps {
            app.rast_stopping.store(true, Ordering::SeqCst);
            let _ = app.stop.send(true);
        }
        let running = || -> Vec<&str> {
            let running = apps.iter().filter(|app| app.status().state != "stopped");
            running.map(|app| app.app_id.as_str()).collect()
        };
        let begun = Instant::now();
        while !running().is_empty() {
            if begun.elapsed() >= limit {
                tracing::warn!(apps = ?running(), "apps are still stopping; going on without them");
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// App packages come from the official catalog only. This preview build also
/// opens RAST Circuit Studio, RAST Code and RAST AI 2 from packages an operator
/// installed by hand (`local`, which App Center shows as custom apps), since
/// they have no signed release yet. RAST Pro still decides on the license of
/// the first.
/// Not for `main`.
fn opens_app(package: &store::PackageRow) -> bool {
    package.source == "official"
        || (package.source == "local"
            && [
                crate::circuit::APP_ID,
                crate::codeserver::EDITOR.package_id,
                crate::codeserver::workspaces::CHATS_APP,
            ]
            .contains(&package.id.as_str()))
}

async fn installed_apps(state: &AppState) -> crate::error::AppResult<Vec<Installed>> {
    let packages = store::packages(&state.db).await?;
    let versions = store::versions(&state.db, None).await?;
    let mut out = Vec::new();
    for package in packages {
        let Some(default) = package.default_version.as_deref() else {
            continue;
        };
        let Some(row) = versions
            .iter()
            .find(|v| v.package_id == package.id && v.version == default)
        else {
            continue;
        };
        let Some(spec) = row.manifest.app.clone() else {
            continue;
        };
        if !opens_app(&package) {
            continue;
        }
        out.push(Installed {
            package_id: package.id.clone(),
            name: row.manifest.name.clone(),
            description: row.manifest.description.clone(),
            icon: row
                .manifest
                .icon
                .clone()
                .or_else(|| state.packages.catalog_icon(&package.id)),
            version: row.version.clone(),
            revision: row.revision,
            root: PathBuf::from(&row.install_path),
            spec,
        });
    }
    Ok(out)
}

/// RAST's own user id.
fn own_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Same-user mode's folders: all RAST's own, 0700.
fn prepare_dir(dir: &Path) -> std::io::Result<()> {
    for sub in ["data", "app", "host"] {
        std::fs::create_dir_all(dir.join(sub))?;
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    for sub in ["data", "app", "host"] {
        std::fs::set_permissions(dir.join(sub), std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Change an app's status; a change that matters (all but its time) is
/// published as [`SERVER_EVENT`] so App Center follows it live.
fn change(state: &AppState, app: &App, change: impl FnOnce(&mut ServerStatus)) {
    let (before, after) = {
        let mut status = app.status.lock().unwrap_or_else(|e| e.into_inner());
        let before = status.clone();
        change(&mut status);
        (before, status.clone())
    };
    // The app's server stopped, or runs under another pid: leases of the
    // earlier one end (`docs/BROWSER-DESIGN.md` §17.5), and so do sessions
    // (§18.2).
    if before.pid != after.pid || before.state != after.state {
        let running = (after.state == "running").then(|| after.pid.unwrap_or(0));
        state.hardware.server_changed(&app.app_id, running);
        // Its browser sessions end with it (their units are bound to it).
        state.sessions.server_changed(&app.app_id, running);
    }
    let mut same = before;
    same.since = after.since;
    if same != after {
        state.events.publish_scoped(
            SERVER_EVENT,
            EventScope::Admin,
            json!({ "app": app.app_id, "server": after }),
        );
    }
}

/// Run one app until it is stopped: its host API and (when it has a server
/// program) the server.
async fn supervise(state: AppState, app: Arc<App>) {
    let Some(server) = app.spec.server.clone() else {
        // A window-only app: no server, no host socket, no user, no unit.
        let mut stop = app.stop.subscribe();
        change(&state, &app, |s| {
            s.state = "none".into();
            s.since = now_ms();
        });
        let _ = stop.wait_for(|stopped| *stopped).await;
        finish(&state, &app, None).await;
        return;
    };
    if state.config.app_servers_same_user {
        supervise_same_user(state, app, server).await;
    } else {
        supervise_own_user(state, app, server).await;
    }
}

/// Open the app's host API socket.
async fn open_host(
    state: &AppState,
    app: &Arc<App>,
) -> std::io::Result<tokio::task::JoinHandle<()>> {
    host_api::serve(state.clone(), app.clone(), app.stop.subscribe()).await
}

/// What the root helper offers.
enum HelperState {
    Ready,
    /// Not running or not answering.
    Off,
    /// Running, but from before app servers.
    Old,
}

impl HelperState {
    /// `(needs, notice)` while the helper cannot run app servers.
    fn notice(&self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Ready => None,
            Self::Off => Some((
                NEEDS_HELPER,
                "App servers need the root helper: run `sudo rast terminal enable`",
            )),
            Self::Old => Some((
                NEEDS_HELPER_RESTART,
                "The root helper is from before app servers: run `sudo systemctl restart rast-terminal.service`",
            )),
        }
    }
}

async fn helper_state(client: &TerminalClient) -> HelperState {
    match client.status().await {
        Ok(status)
            if status["apps"]
                .as_u64()
                .is_some_and(|v| v >= u64::from(crate::terminal::APPS_VERSION)) =>
        {
            HelperState::Ready
        }
        Ok(_) => HelperState::Old,
        Err(_) => HelperState::Off,
    }
}

/// How an app's unit shows in App Center: the helper's `active` and `sub`
/// states mapped to [`ServerStatus::state`].
fn unit_state(active: &str, sub: &str) -> &'static str {
    match (active, sub) {
        ("active", _) => "running",
        ("activating", "auto-restart") => "restarting",
        ("activating", _) | ("reloading", _) => "starting",
        // On its way to a stop or a restart by systemd.
        ("deactivating", _) => "restarting",
        // `inactive`, `failed`, and an app whose unit is not loaded.
        _ => "stopped",
    }
}

/// One app's unit, from the helper's `status` answer.
#[derive(Debug, PartialEq)]
struct UnitView {
    state: &'static str,
    pid: Option<u32>,
    restarts: u32,
    since: Option<i64>,
    /// The exit and the last journal lines, for a unit that does not run.
    last_error: Option<String>,
}

fn unit_view(listing: &Value, app_id: &str) -> UnitView {
    let Some(entry) = listing["apps"]
        .as_array()
        .and_then(|apps| apps.iter().find(|a| a["app"] == app_id))
    else {
        return UnitView {
            state: "stopped",
            pid: None,
            restarts: 0,
            since: None,
            last_error: None,
        };
    };
    let state = unit_state(
        entry["active"].as_str().unwrap_or(""),
        entry["sub"].as_str().unwrap_or(""),
    );
    let mut parts: Vec<String> = Vec::new();
    if state != "running" {
        parts.extend(entry["exit"].as_str().map(str::to_string));
        parts.extend(
            entry["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|l| l.as_str().map(str::to_string)),
        );
    }
    UnitView {
        state,
        pid: entry["pid"]
            .as_u64()
            .filter(|p| *p > 0)
            .and_then(|p| u32::try_from(p).ok()),
        restarts: entry["restarts"]
            .as_u64()
            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
        since: entry["since"].as_i64().filter(|s| *s > 0),
        last_error: (!parts.is_empty()).then(|| parts.join("\n")),
    }
}

/// The OAuth client variables of RAST's environment, as the helper takes
/// them: variables its rules refuse are left out (their names are logged).
fn client_env(vars: impl Iterator<Item = (String, String)>) -> crate::terminal::AppEnv {
    let mut kept = BTreeMap::new();
    for (name, value) in passed_on(vars) {
        if kept.len() >= crate::terminal::MAX_APP_ENV {
            tracing::warn!(%name, "too many OAuth client variables for an app; leaving this one out");
            continue;
        }
        let one = BTreeMap::from([(name.clone(), value.clone())]);
        if crate::terminal::AppEnv::new(one).is_ok() {
            kept.insert(name, value);
        } else {
            tracing::warn!(%name, "an OAuth client variable the root helper would refuse; leaving it out");
        }
    }
    crate::terminal::AppEnv::new(kept).unwrap_or_default()
}

/// The helper's `start` request for the app, from checked pieces.
fn start_action(
    app: &App,
    server: &AppServer,
    limits: crate::resources::Limits,
) -> Result<AppAction, String> {
    use crate::terminal as t;
    let bad = |what: &str, why: String| format!("cannot start {}: {what} {why}", app.app_id);
    Ok(AppAction::Start {
        app: t::AppId::new(app.app_id.clone()).map_err(|e| bad("app id", e))?,
        package: t::PackageId::new(app.package_id.clone()).map_err(|e| bad("package id", e))?,
        version: t::VersionText::new(app.version.clone()).map_err(|e| bad("version", e))?,
        executable: t::Executable::new(server.executable.clone())
            .map_err(|e| bad("executable", e))?,
        rast_version: t::VersionText::new(crate::VERSION).map_err(|e| bad("RAST version", e))?,
        host_api: t::HostApi::new(server.host_api).map_err(|e| bad("host API", e))?,
        token: t::Token::new(app.token.clone()).map_err(|e| bad("token", e))?,
        rust_log: std::env::var("RUST_LOG")
            .ok()
            .and_then(|filter| t::RustLog::new(filter).ok()),
        env: client_env(std::env::vars()),
        sessions: server.sessions.is_some(),
        limits,
        outlives_rast: server.outlives_rast,
    })
}

/// Get the user and folders ready through the helper, open the host API
/// socket (once) and have the helper start the unit. The unit's pid.
async fn begin(
    state: &AppState,
    app: &Arc<App>,
    server: &AppServer,
    host: &mut Option<tokio::task::JoinHandle<()>>,
) -> Result<Option<u32>, String> {
    let id = crate::terminal::AppId::new(app.app_id.clone())
        .map_err(|e| format!("cannot start {}: app id {e}", app.app_id))?;
    let prepared = app
        .helper
        .app(AppAction::Prepare { app: id })
        .await
        .map_err(|e| format!("cannot prepare the app's user and folders: {e}"))?;
    if prepared["dataDir"].as_str().map(Path::new) != Some(state.config.data_dir.as_path()) {
        return Err(
            "the root helper uses another data folder than RAST: restart rast-terminal.service after changing data_dir"
                .into(),
        );
    }
    let uid = prepared["uid"]
        .as_u64()
        .and_then(|uid| u32::try_from(uid).ok())
        .ok_or("the root helper did not say which user the app runs as")?;
    if let Some(skipped) = prepared["skipped"].as_array().filter(|s| !s.is_empty()) {
        tracing::warn!(app = %app.app_id, files = skipped.len(), "files left as they were while moving the app's data to its user");
    }
    app.trust_peer(uid, true);
    if host.as_ref().is_none_or(|task| task.is_finished()) {
        *host = Some(
            open_host(state, app)
                .await
                .map_err(|e| format!("cannot open the host API socket: {e}"))?,
        );
    }
    let limits = crate::resources::shared(&state.db).await;
    let action = start_action(app, server, limits)?;
    let started = match app.helper.app(action.clone()).await {
        // A helper older than `outlivesRast` cannot read the request: start
        // the app the way it knows (bound to RAST) until it is restarted.
        Err(crate::terminal::TerminalError::Refused { code, .. })
            if server.outlives_rast && code == "invalid" =>
        {
            tracing::warn!(
                app = %app.app_id,
                "the root helper is older than this RAST: the app stops with RAST until rast-terminal.service restarts"
            );
            let mut bound = action;
            if let AppAction::Start { outlives_rast, .. } = &mut bound {
                *outlives_rast = false;
            }
            app.helper.app(bound).await
        }
        other => other,
    }
    .map_err(|e| format!("cannot start the app's unit: {e}"))?;
    Ok(started["pid"]
        .as_u64()
        .filter(|pid| *pid > 0)
        .and_then(|pid| u32::try_from(pid).ok()))
}

/// Own-user mode (`docs/PACKAGE-USERS.md` §4.7): the root helper runs the
/// server in a unit of its own, and RAST follows its state.
async fn supervise_own_user(state: AppState, app: Arc<App>, server: AppServer) {
    let mut stop = app.stop.subscribe();
    let mut host = None;
    let mut asked = false;
    let mut failures: u32 = 0;
    'run: loop {
        if *stop.borrow() {
            break;
        }
        let helper = helper_state(&app.helper).await;
        if let Some((needs, notice)) = helper.notice() {
            change(&state, &app, |s| {
                s.state = "stopped".into();
                s.pid = None;
                s.needs = Some(needs.into());
                s.last_error = Some(notice.into());
                s.since = now_ms();
            });
            if wait_or_stop(&mut stop, HELPER_RETRY).await {
                break;
            }
            continue;
        }
        if state.events.is_shutting_down() {
            // See below: a unit starts again with the next RAST.
            let _ = stop.wait_for(|stopped| *stopped).await;
            break;
        }
        asked = true;
        let begun = tokio::select! {
            begun = begin(&state, &app, &server, &mut host) => begun,
            _ = stop.wait_for(|stopped| *stopped) => break,
        };
        let pid = match begun {
            Ok(pid) => pid,
            Err(detail) => {
                failures = failures.saturating_add(1);
                tracing::error!(app = %app.app_id, error = %detail, "cannot start the app");
                change(&state, &app, |s| {
                    s.state = "restarting".into();
                    s.pid = None;
                    s.needs = None;
                    s.last_error = Some(detail);
                    s.since = now_ms();
                });
                if wait_or_stop(&mut stop, backoff(failures)).await {
                    break;
                }
                continue;
            }
        };
        let started = Instant::now();
        change(&state, &app, |s| {
            s.state = "running".into();
            s.pid = pid;
            s.needs = None;
            s.last_error = None;
            s.since = now_ms();
        });
        // The unit's process, while it runs: systemd is asked when it ends.
        let mut process = pid.and_then(exit::Process::watch);
        loop {
            let pause = if process.is_some() {
                WATCHED_POLL
            } else {
                POLL
            };
            let ended = tokio::select! {
                stopped = wait_or_stop(&mut stop, pause) => {
                    if stopped {
                        break 'run;
                    }
                    false
                }
                () = exit::ended(process.as_ref()) => true,
            };
            if ended {
                process = None;
                if wait_or_stop(&mut stop, SETTLE).await {
                    break 'run;
                }
            }
            // A helper that does not answer (restarting): the last status
            // stays until it does; its units run on.
            let Ok(listing) = app.helper.app(AppAction::Status {}).await else {
                continue;
            };
            let view = unit_view(&listing, &app.app_id);
            if view.state != "running" {
                process = None;
            } else if process.is_none() || view.pid != app.status().pid {
                process = view.pid.and_then(exit::Process::watch);
            }
            change(&state, &app, |s| {
                s.state = view.state.into();
                s.pid = view.pid;
                s.restarts = view.restarts;
                if let Some(since) = view.since {
                    s.since = since;
                }
                if view.last_error.is_some() {
                    s.last_error = view.last_error.clone();
                } else if view.state == "running" {
                    s.last_error = None;
                }
            });
            if state.events.is_shutting_down() {
                // systemd ends the units with RAST. A start asked for now
                // would wait until RAST is gone, and RAST for it.
                continue;
            }
            if view.state == "stopped" && ending::soon().await {
                // systemd stops RAST's apps before RAST itself, and RAST
                // hears of it once all that is bound to it has stopped.
                continue;
            }
            if view.state == "stopped" {
                // Nobody restarts a unit that is gone or failed for good:
                // start it again, with the same backoff as ever.
                if started.elapsed() > Duration::from_secs(300) {
                    failures = 0;
                }
                failures = failures.saturating_add(1);
                tracing::warn!(app = %app.app_id, "the app's unit is not running; starting it again");
                change(&state, &app, |s| {
                    s.state = "restarting".into();
                    s.pid = None;
                    s.since = now_ms();
                });
                if wait_or_stop(&mut stop, backoff(failures)).await {
                    break 'run;
                }
                continue 'run;
            }
        }
    }
    // An app that outlives RAST runs on while RAST stops; RAST's next
    // start starts it again (with a new token).
    let leave = server.outlives_rast && app.rast_stopping.load(Ordering::SeqCst);
    if leave {
        tracing::info!(app = %app.app_id, "the app runs on while RAST stops");
    }
    if asked && !leave {
        if let Ok(id) = crate::terminal::AppId::new(app.app_id.clone()) {
            if let Err(error) = app.helper.app(AppAction::Stop { app: id }).await {
                tracing::warn!(app = %app.app_id, %error, "cannot stop the app's unit");
            }
        }
    }
    finish(&state, &app, host).await;
}

/// Same-user mode (development): the server is a child of RAST, with RAST's
/// user, a cleared environment and its output in RAST's log.
async fn supervise_same_user(state: AppState, app: Arc<App>, server: AppServer) {
    tracing::warn!(
        app = %app.app_id,
        "development only: package servers run as RAST's own user, without users of their own"
    );
    let mut stop = app.stop.subscribe();
    if let Err(error) = prepare_dir(&app.dir) {
        tracing::error!(app = %app.app_id, %error, "cannot prepare the app folder");
        change(&state, &app, |s| {
            s.state = "stopped".into();
            s.last_error = Some(format!("cannot prepare {}: {error}", app.dir.display()));
        });
        return;
    }
    app.trust_peer(own_uid(), false);
    let host = match open_host(&state, &app).await {
        Ok(task) => Some(task),
        Err(error) => {
            tracing::error!(app = %app.app_id, %error, "cannot open the host API socket");
            None
        }
    };
    let program = app.root.join(&server.executable);
    let mut failures: u32 = 0;
    loop {
        if *stop.borrow() {
            break;
        }
        let _ = std::fs::remove_file(app.app_socket());
        let mut command = Command::new(&program);
        command
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("HOME", app.data_dir())
            .env("LANG", "C.UTF-8")
            .env("TMPDIR", std::env::temp_dir())
            .env("RAST_VERSION", crate::VERSION)
            .env("RAST_HOST_API", server.host_api.to_string())
            .env("RAST_APP_ID", &app.app_id)
            .env("RAST_APP_VERSION", &app.version)
            .env("RAST_APP_DATA", app.data_dir())
            .env("RAST_APP_SOCKET", app.app_socket())
            .env("RAST_HOST_SOCKET", app.host_socket())
            .env("RAST_APP_TOKEN", &app.token)
            .envs(passed_on(std::env::vars()))
            .current_dir(app.data_dir())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Ok(filter) = std::env::var("RUST_LOG") {
            command.env("RUST_LOG", filter);
        }
        let started = Instant::now();
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                failures = failures.saturating_add(1);
                tracing::error!(app = %app.app_id, %error, "cannot start the app");
                change(&state, &app, |s| {
                    s.state = "restarting".into();
                    s.pid = None;
                    s.last_error = Some(format!("cannot start {}: {error}", program.display()));
                    s.since = now_ms();
                });
                if wait_or_stop(&mut stop, backoff(failures)).await {
                    break;
                }
                continue;
            }
        };
        let pid = child.id();
        change(&state, &app, |s| {
            s.state = "running".into();
            s.pid = pid;
            s.needs = None;
            s.since = now_ms();
        });
        for (stream, is_err) in [
            (
                child
                    .stdout
                    .take()
                    .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
                false,
            ),
            (
                child
                    .stderr
                    .take()
                    .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Send + Unpin>),
                true,
            ),
        ] {
            let Some(stream) = stream else { continue };
            let id = app.app_id.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(stream).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if is_err {
                        tracing::warn!(target: "rast::app", app = %id, "{line}");
                    } else {
                        tracing::info!(target: "rast::app", app = %id, "{line}");
                    }
                }
            });
        }
        let exit = tokio::select! {
            exit = child.wait() => Some(exit),
            _ = stop.wait_for(|stopped| *stopped) => None,
        };
        match exit {
            None => {
                terminate(&mut child).await;
                break;
            }
            Some(exit) => {
                let detail = match exit {
                    Ok(code) => format!("the app stopped ({code})"),
                    Err(error) => format!("the app stopped: {error}"),
                };
                if started.elapsed() > Duration::from_secs(300) {
                    failures = 0;
                }
                failures = failures.saturating_add(1);
                tracing::warn!(app = %app.app_id, "{detail}; starting it again");
                change(&state, &app, |s| {
                    s.state = "restarting".into();
                    s.pid = None;
                    s.restarts = s.restarts.saturating_add(1);
                    s.last_error = Some(detail);
                    s.since = now_ms();
                });
                if wait_or_stop(&mut stop, backoff(failures)).await {
                    break;
                }
            }
        }
    }
    finish(&state, &app, host).await;
}

async fn finish(state: &AppState, app: &App, host: Option<tokio::task::JoinHandle<()>>) {
    if let Some(task) = host {
        let _ = tokio::time::timeout(Duration::from_secs(5), task).await;
    }
    // RAST's own folders; the package's `app/` is the helper's to clean.
    let _ = std::fs::remove_file(app.app_socket());
    let _ = std::fs::remove_file(app.host_socket());
    change(state, app, |s| {
        s.state = "stopped".into();
        s.pid = None;
        s.since = now_ms();
    });
}

/// The settings in RAST's own environment an app package gets too: the
/// OAuth clients of its sign-ins, `RAST_<NAME>_CLIENT_ID` and
/// `RAST_<NAME>_CLIENT_SECRET` (RAST AI's Antigravity, Gemini CLI and iFlow
/// sign-ins, set in /etc/rast/rast.env). Nothing else of RAST's environment
/// (its config, catalog keys, GitHub token) reaches an app.
fn passed_on(vars: impl Iterator<Item = (String, String)>) -> Vec<(String, String)> {
    vars.filter(|(name, _)| {
        let stem = name.strip_prefix("RAST_").and_then(|rest| {
            rest.strip_suffix("_CLIENT_ID")
                .or_else(|| rest.strip_suffix("_CLIENT_SECRET"))
        });
        stem.is_some_and(|stem| {
            !stem.is_empty()
                && stem
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
    })
    .collect()
}

fn backoff(failures: u32) -> Duration {
    Duration::from_secs(1u64 << failures.saturating_sub(1).min(6)).min(Duration::from_secs(60))
}

/// Wait `delay`; true when the app was stopped meanwhile.
async fn wait_or_stop(stop: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    tokio::time::timeout(delay, stop.wait_for(|stopped| *stopped))
        .await
        .is_ok()
}

/// SIGTERM, then SIGKILL after 10 s.
async fn terminate(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        // SAFETY: plain kill(2) on the child we started and still own.
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
    if tokio::time::timeout(Duration::from_secs(10), child.wait())
        .await
        .is_err()
    {
        let _ = child.kill().await;
    }
}

/// A root helper on a temporary socket that answers `status` and the `app`
/// op like the real one, for the supervisor's and the proxy's tests.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;

    /// A process that cannot exist (Linux counts to 4194304), so nothing tells
    /// of its end and the supervisor asks as it does where that is so.
    pub const NO_PROCESS: u32 = 5_000_000;

    /// What the fake answers, and what it saw.
    pub struct Script {
        /// The status' `apps` (none: a helper from before app servers).
        pub apps_version: Option<u32>,
        /// The app's unit as `status` lists it; `start` makes it run, `stop`
        /// removes it.
        pub unit: Option<Value>,
        /// The process `start` says it started.
        pub pid: u32,
        /// The user `prepare` says the app runs as.
        pub uid: u32,
        /// RAST's data folder, as the helper's config names it.
        pub data_dir: PathBuf,
        /// `open-socket` makes this socket 0660.
        pub open_chmod: Option<PathBuf>,
        /// The `app` actions seen, in order.
        pub seen: Vec<Value>,
    }

    pub struct FakeHelper {
        pub socket: PathBuf,
        pub script: Arc<Mutex<Script>>,
        _dir: tempfile::TempDir,
    }

    pub fn running(app: &str, pid: u32) -> Value {
        json!({"app": app, "active": "active", "sub": "running", "pid": pid,
               "restarts": 0, "since": 1000, "exit": null, "lines": []})
    }

    impl FakeHelper {
        pub fn start(apps_version: Option<u32>, data_dir: &Path, uid: u32) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let socket = dir.path().join("h.sock");
            let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
            let script = Arc::new(Mutex::new(Script {
                apps_version,
                unit: None,
                pid: NO_PROCESS,
                uid,
                data_dir: data_dir.to_path_buf(),
                open_chmod: None,
                seen: Vec::new(),
            }));
            let shared = script.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    let script = shared.clone();
                    tokio::spawn(async move {
                        use tokio::io::AsyncWriteExt;
                        let (read, mut write) = stream.into_split();
                        let mut line = String::new();
                        if BufReader::new(read).read_line(&mut line).await.is_err() {
                            return;
                        }
                        let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                        let answer = answer(&script, &request);
                        let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
                    });
                }
            });
            Self {
                socket,
                script,
                _dir: dir,
            }
        }

        pub fn client(&self) -> TerminalClient {
            TerminalClient::new(&self.socket)
        }

        pub fn script(&self) -> std::sync::MutexGuard<'_, Script> {
            self.script.lock().unwrap_or_else(|e| e.into_inner())
        }

        /// The `do` of every `app` action seen so far.
        pub fn actions(&self) -> Vec<String> {
            self.script()
                .seen
                .iter()
                .map(|a| a["do"].as_str().unwrap_or("?").to_string())
                .collect()
        }

        /// [`Self::actions`] without the supervisor's `status` polls, which
        /// come every [`POLL`] and so land anywhere in a slow run.
        pub fn lifecycle(&self) -> Vec<String> {
            self.actions()
                .into_iter()
                .filter(|a| a != "status")
                .collect()
        }
    }

    fn answer(script: &Mutex<Script>, request: &Value) -> Value {
        let mut script = script.lock().unwrap_or_else(|e| e.into_inner());
        match request["op"].as_str() {
            Some("status") => {
                let mut status = json!({"ok": true, "user": "root", "sessions": 0, "max": 8});
                if let Some(version) = script.apps_version {
                    status["apps"] = json!(version);
                }
                status
            }
            Some("app") => {
                let action = request["action"].clone();
                script.seen.push(action.clone());
                let app = action["app"].as_str().unwrap_or("").to_string();
                match action["do"].as_str() {
                    Some("prepare") => {
                        let root = script.data_dir.join("apps").join(&app);
                        for sub in ["app", "host", "data"] {
                            let _ = std::fs::create_dir_all(root.join(sub));
                        }
                        json!({"ok": true, "user": format!("rast-app-{app}"),
                               "uid": script.uid, "gid": script.uid, "rastGid": 1,
                               "created": false, "migrated": false, "skipped": [],
                               "dataDir": script.data_dir})
                    }
                    Some("start") => {
                        let pid = script.pid;
                        script.unit = Some(running(&app, pid));
                        json!({"ok": true, "unit": format!("rast-app-{app}.service"), "pid": pid})
                    }
                    Some("stop") => {
                        script.unit = None;
                        json!({"ok": true, "was": "active"})
                    }
                    Some("status") => {
                        json!({"ok": true, "apps": script.unit.iter().collect::<Vec<_>>()})
                    }
                    Some("open-socket") => {
                        if let Some(path) = &script.open_chmod {
                            let _ = std::fs::set_permissions(
                                path,
                                std::fs::Permissions::from_mode(0o660),
                            );
                        }
                        json!({"ok": true, "changed": true})
                    }
                    _ => json!({"ok": false, "code": "invalid", "message": "unknown action"}),
                }
            }
            _ => json!({"ok": false, "code": "invalid", "message": "malformed request"}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::{running, FakeHelper, NO_PROCESS};
    use super::*;
    use crate::config::{Config, FileConfig};

    #[test]
    fn apps_get_only_the_oauth_clients_of_rasts_environment() {
        let vars = [
            ("RAST_ANTIGRAVITY_CLIENT_ID", "a"),
            ("RAST_ANTIGRAVITY_CLIENT_SECRET", "b"),
            ("RAST_GEMINI_CLI_CLIENT_SECRET", "c"),
            ("RAST_IFLOW_CLIENT_ID", "d"),
            ("RAST_CONFIG", "/etc/rast/rast.toml"),
            ("RAST_PACKAGES_GITHUB_TOKEN", "ghp"),
            ("RAST_PACKAGES_CATALOG_KEYS", "k"),
            ("RAST_CLIENT_ID", "x"),
            ("RAST__CLIENT_ID", "x"),
            ("RAST_lower_CLIENT_ID", "x"),
            ("GOOGLE_CLIENT_ID", "x"),
            ("RAST_ANTIGRAVITY_CLIENT_ID_OLD", "x"),
            ("HOME", "/var/lib/rast"),
        ]
        .map(|(n, v)| (n.to_string(), v.to_string()));
        let names: Vec<String> = passed_on(vars.into_iter())
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(
            names,
            [
                "RAST_ANTIGRAVITY_CLIENT_ID",
                "RAST_ANTIGRAVITY_CLIENT_SECRET",
                "RAST_GEMINI_CLI_CLIENT_SECRET",
                "RAST_IFLOW_CLIENT_ID"
            ]
        );
    }

    #[tokio::test]
    async fn only_the_preview_apps_open_from_a_package_installed_by_hand() {
        let rig = Rig::new(true).await;
        for (id, source) in [
            ("circuit-studio", "local"),
            ("rast-code", "local"),
            ("assistant", "local"),
            ("custom-circuit-studio", "local"),
            ("from-github", "github"),
            ("signed", "official"),
        ] {
            let mut manifest = crate::packages::manifest::tests::sample_app();
            manifest["id"] = id.into();
            manifest["app"]["id"] = id.into();
            manifest["app"].as_object_mut().unwrap().remove("server");
            let manifest = serde_json::from_value(manifest).unwrap();
            store::record_install(
                &rig.state.db,
                store::NewVersion {
                    manifest: &manifest,
                    source,
                    source_repo: None,
                    target: "any",
                    artifact_url: "https://example.test/a.tar.gz",
                    artifact_sha256: "00",
                    release_tag: None,
                    install_path: "/nonexistent",
                    size_bytes: 1,
                    check_output: "",
                    installed_by: "admin",
                    installed_at: None,
                },
            )
            .await
            .unwrap();
            store::set_default(&rig.state.db, id, Some("1.0.0"))
                .await
                .unwrap();
        }
        let mut open: Vec<String> = installed_apps(&rig.state)
            .await
            .unwrap()
            .into_iter()
            .map(|app| app.package_id)
            .collect();
        open.sort();
        assert_eq!(open, ["assistant", "circuit-studio", "rast-code", "signed"]);
    }

    #[test]
    fn restarts_slow_down_to_a_minute() {
        let waits: Vec<u64> = (1..=9).map(|n| backoff(n).as_secs()).collect();
        assert_eq!(waits, vec![1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }

    fn me() -> u32 {
        own_uid()
    }

    fn spec(server: bool) -> AppSpec {
        let mut spec = json!({"id": "probe", "window": {"entry": "index.js", "sdk": 1}});
        if server {
            spec["server"] = json!({"executable": "bin/probe", "hostApi": 11,
                "apiPrefix": "/api/probe", "eventPrefix": "probe."});
        }
        serde_json::from_value(spec).unwrap()
    }

    struct Rig {
        state: AppState,
        dir: tempfile::TempDir,
    }

    impl Rig {
        async fn new(same_user: bool) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let config = Config::from_parts(
                None,
                FileConfig {
                    data_dir: Some(dir.path().join("data")),
                    storage_dir: Some(dir.path().join("storage")),
                    monitor_interval_secs: Some(300),
                    app_servers_same_user: Some(same_user),
                    ..Default::default()
                },
                |_| None,
            )
            .expect("config");
            let state = AppState::new(config).await.expect("state");
            Self { state, dir }
        }

        fn data_dir(&self) -> PathBuf {
            self.state.config.data_dir.clone()
        }

        /// The app `probe` (a package `probe-pkg`), asking `helper`; its
        /// program is `bin/probe` of the version folder `pkg/`.
        fn app(&self, server: bool, helper: TerminalClient) -> Arc<App> {
            let mut app = App::blank(
                "probe",
                "probe-pkg",
                spec(server),
                self.data_dir().join("apps").join("probe"),
                helper,
            );
            app.root = self.dir.path().join("pkg");
            Arc::new(app)
        }

        fn run(&self, app: &Arc<App>) -> tokio::task::JoinHandle<()> {
            tokio::spawn(supervise(self.state.clone(), app.clone()))
        }
    }

    /// Wait (up to 10 s) until `done` holds.
    async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..200 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never happened: {what}");
    }

    async fn stopped(app: &App, task: tokio::task::JoinHandle<()>) {
        let _ = app.stop.send(true);
        tokio::time::timeout(Duration::from_secs(15), task)
            .await
            .expect("the supervisor ends")
            .expect("no panic");
        assert_eq!(app.status().state, "stopped");
    }

    #[tokio::test]
    async fn own_user_mode_goes_through_the_helper() {
        let rig = Rig::new(false).await;
        let helper = FakeHelper::start(Some(1), &rig.data_dir(), me());
        let app = rig.app(true, helper.client());
        let mut events = rig.state.events.subscribe();
        let task = rig.run(&app);

        eventually("running", || app.status().state == "running").await;
        assert_eq!(app.status().pid, Some(NO_PROCESS));
        assert_eq!(helper.lifecycle(), ["prepare", "start"], "in this order");
        {
            let script = helper.script();
            let start = &script.seen[1];
            assert_eq!(start["app"], "probe");
            assert_eq!(start["package"], "probe-pkg");
            assert_eq!(start["executable"], "bin/probe");
            assert_eq!(start["hostApi"], 11);
            assert_eq!(start["token"], app.token.as_str());
        }
        // The package's user is the one both sockets expect, and the host
        // socket is RAST's, there before the program starts.
        assert_eq!(app.peer_uid(), Some(me()));
        assert!(app.helper_opens_socket());
        assert!(app.host_socket().exists());
        // A change of status reaches administrators as `app.server`.
        let mut saw_running = false;
        while let Ok(event) = events.try_recv() {
            if event.kind == SERVER_EVENT {
                assert_eq!(event.scope, EventScope::Admin);
                assert_eq!(event.data["app"], "probe");
                saw_running |= event.data["server"]["state"] == "running";
            }
        }
        assert!(saw_running);

        stopped(&app, task).await;
        assert_eq!(helper.lifecycle(), ["prepare", "start", "stop"]);
        assert!(!app.host_socket().exists());
    }

    #[tokio::test]
    async fn no_helper_means_no_app_servers() {
        let rig = Rig::new(false).await;
        let marker = rig.dir.path().join("ran");
        write_program(&rig, &marker);
        // No helper on this socket.
        let app = rig.app(true, TerminalClient::new(rig.dir.path().join("none.sock")));
        let task = rig.run(&app);

        eventually("the notice", || app.status().needs.is_some()).await;
        let status = app.status();
        assert_eq!(status.state, "stopped");
        assert_eq!(status.needs.as_deref(), Some(NEEDS_HELPER));
        assert!(status
            .last_error
            .as_deref()
            .unwrap()
            .contains("sudo rast terminal enable"));
        // Nothing runs as RAST's own user instead, and nothing was made.
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(!marker.exists(), "no child process");
        assert!(!app.dir.exists());
        assert_eq!(app.status().state, "stopped");
        stopped(&app, task).await;
    }

    #[tokio::test]
    async fn old_helper_asks_for_a_restart() {
        let rig = Rig::new(false).await;
        let helper = FakeHelper::start(None, &rig.data_dir(), me());
        let app = rig.app(true, helper.client());
        let task = rig.run(&app);

        eventually("the notice", || app.status().needs.is_some()).await;
        let status = app.status();
        assert_eq!(status.state, "stopped");
        assert_eq!(status.needs.as_deref(), Some(NEEDS_HELPER_RESTART));
        assert!(status
            .last_error
            .as_deref()
            .unwrap()
            .contains("restart rast-terminal.service"));
        assert!(
            helper.actions().is_empty(),
            "no app request to an old helper"
        );

        // The helper restarts: RAST asks again and starts the server.
        helper.script().apps_version = Some(crate::terminal::APPS_VERSION);
        eventually("running", || app.status().state == "running").await;
        let status = app.status();
        assert_eq!(status.needs, None);
        assert_eq!(status.last_error, None);
        stopped(&app, task).await;
    }

    /// A program that leaves a marker and waits.
    fn write_program(rig: &Rig, marker: &Path) {
        let bin = rig.dir.path().join("pkg/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let program = bin.join("probe");
        std::fs::write(
            &program,
            format!("#!/bin/sh\ntouch '{}'\nexec sleep 60\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn same_user_mode_needs_the_setting() {
        // With the setting, the server is RAST's child, helper or not.
        let rig = Rig::new(true).await;
        let marker = rig.dir.path().join("ran");
        write_program(&rig, &marker);
        let app = rig.app(true, TerminalClient::new(rig.dir.path().join("none.sock")));
        let task = rig.run(&app);

        eventually("running", || {
            app.status().state == "running" && marker.exists()
        })
        .await;
        assert_eq!(app.status().needs, None);
        assert_eq!(app.peer_uid(), Some(me()), "RAST's own user");
        assert!(!app.helper_opens_socket());
        for sub in ["", "data", "app", "host"] {
            let mode = std::fs::metadata(app.dir.join(sub))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700, "{sub:?}");
        }
        assert!(app.host_socket().exists());
        stopped(&app, task).await;

        // Without it (no_helper_means_no_app_servers) the same program stays
        // stopped: the setting is the only way to run it as RAST's user.
        assert!(!Rig::new(false).await.state.config.app_servers_same_user);
    }

    #[tokio::test]
    async fn a_stopping_rast_starts_no_unit_again() {
        let rig = Rig::new(false).await;
        let helper = FakeHelper::start(Some(1), &rig.data_dir(), me());
        let app = rig.app(true, helper.client());
        let task = rig.run(&app);
        eventually("running", || app.status().state == "running").await;

        // systemd stops the units first, then RAST.
        rig.state.events.begin_shutdown();
        helper.script().unit = None;
        tokio::time::sleep(POLL * 10 + backoff(1)).await;
        assert_eq!(helper.lifecycle(), ["prepare", "start"]);
        assert_eq!(app.status().state, "stopped");
        assert!(!task.is_finished(), "it waits to be stopped");
        stopped(&app, task).await;
    }

    #[tokio::test]
    async fn apps_that_do_not_stop_share_one_time_limit() {
        let rig = Rig::new(false).await;
        let helper = FakeHelper::start(Some(1), &rig.data_dir(), me());
        for id in ["one", "two", "three"] {
            let app = rig.app(true, helper.client());
            change(&rig.state, &app, |s| s.state = "running".into());
            let mut apps = rig.state.apps.apps.write().unwrap();
            apps.insert(id.into(), app);
        }
        let begun = Instant::now();
        rig.state.apps.stop_all(&rig.state.config).await;
        let took = begun.elapsed();
        assert!(took >= Duration::from_secs(3), "{took:?}");
        assert!(took < Duration::from_secs(6), "{took:?}");
        // Nothing to wait for: at once.
        let begun = Instant::now();
        rig.state.apps.stop_all(&rig.state.config).await;
        assert!(begun.elapsed() < Duration::from_secs(1));
    }

    /// A server that runs is left alone: systemd is asked when its process
    /// ends, not every few seconds.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_running_server_is_not_asked_about_until_it_ends() {
        let sleeper = || {
            std::process::Command::new("sleep")
                .arg("60")
                .spawn()
                .unwrap()
        };
        let mut first = sleeper();
        let mut second = sleeper();
        let rig = Rig::new(false).await;
        let helper = FakeHelper::start(Some(1), &rig.data_dir(), me());
        helper.script().pid = first.id();
        let app = rig.app(true, helper.client());
        let task = rig.run(&app);
        eventually("running", || app.status().state == "running").await;
        let asked = || helper.actions().iter().filter(|a| *a == "status").count();
        tokio::time::sleep(POLL * 12).await;
        assert_eq!(asked(), 0, "nothing happened, so nothing was asked");

        // It crashes and systemd starts it again: RAST hears of it at once.
        helper.script().unit = Some(running("probe", second.id()));
        first.kill().unwrap();
        first.wait().unwrap();
        eventually("the new process", || app.status().pid == Some(second.id())).await;
        assert_eq!(app.status().state, "running");
        let settled = asked();
        tokio::time::sleep(POLL * 12).await;
        assert_eq!(asked(), settled, "the new process is watched too");

        // The unit is gone for good: RAST starts it again.
        helper.script().unit = None;
        second.kill().unwrap();
        second.wait().unwrap();
        eventually("started again", || {
            helper.actions().iter().filter(|a| *a == "start").count() == 2
        })
        .await;
        stopped(&app, task).await;
    }

    #[tokio::test]
    async fn status_follows_the_helper() {
        let rig = Rig::new(false).await;
        let helper = FakeHelper::start(Some(1), &rig.data_dir(), me());
        let app = rig.app(true, helper.client());
        let mut events = rig.state.events.subscribe();
        let task = rig.run(&app);
        eventually("running", || app.status().state == "running").await;

        // systemd restarts it after a crash.
        helper.script().unit = Some(json!({
            "app": "probe", "active": "activating", "sub": "auto-restart", "pid": 0,
            "restarts": 3, "since": 123456, "exit": "exit status 1",
            "lines": ["probe: cannot read its config"],
        }));
        eventually("restarting", || app.status().state == "restarting").await;
        let status = app.status();
        assert_eq!(
            (status.pid, status.restarts, status.since),
            (None, 3, 123456)
        );
        let error = status.last_error.unwrap();
        assert!(error.contains("exit status 1") && error.contains("cannot read its config"));

        // It runs again: the pid and the state follow, the last error clears.
        helper.script().unit = Some(running("probe", NO_PROCESS + 1));
        eventually("running again", || {
            let s = app.status();
            s.state == "running" && s.pid == Some(NO_PROCESS + 1)
        })
        .await;
        assert_eq!(app.status().last_error, None);
        assert_eq!(helper.actions().iter().filter(|a| *a == "start").count(), 1);

        // Every change was published.
        let mut states = Vec::new();
        while let Ok(event) = events.try_recv() {
            if event.kind == SERVER_EVENT {
                states.push(event.data["server"]["state"].as_str().unwrap().to_string());
            }
        }
        assert_eq!(states, ["running", "restarting", "running"]);

        // A unit that is gone is started again, after the backoff.
        helper.script().unit = None;
        eventually("started again", || {
            helper.actions().iter().filter(|a| *a == "start").count() == 2
        })
        .await;
        eventually("running", || {
            let s = app.status();
            s.state == "running" && s.pid == Some(NO_PROCESS)
        })
        .await;
        stopped(&app, task).await;
    }

    /// A lease belongs to one server process: a restart (another pid) or a
    /// stop ends it, and the app reads `server-stopped`.
    #[tokio::test]
    async fn a_restarted_server_ends_its_leases() {
        use crate::hardware::{
            broker::{DeviceKind, DeviceView, Encoder, Request},
            leases::{EndReason, Holder},
            video::{Api, Codec},
        };
        let rig = Rig::new(false).await;
        let helper = FakeHelper::start(Some(1), &rig.data_dir(), me());
        let app = rig.app(true, helper.client());
        let task = rig.run(&app);
        eventually("running", || app.status().state == "running").await;
        let pid = app.status().pid.expect("pid");

        let leases = rig.state.hardware.leases().clone();
        let holder = Holder {
            app_id: app.app_id.clone(),
            package_id: app.package_id.clone(),
            server_pid: pid,
            user_id: 1,
        };
        let request = Request {
            codec: Codec::H264,
            width: 1280,
            height: 720,
            fps: 30,
            software: true,
        };
        let cpu = |used: &std::collections::BTreeMap<String, u32>| {
            vec![DeviceView {
                key: "cpu".into(),
                id: "cpu".into(),
                kind: DeviceKind::Cpu,
                vendor: None,
                label: "CPU".into(),
                granted: true,
                available: true,
                state: None,
                encode: vec![Encoder {
                    api: Api::Software,
                    codec: Codec::H264,
                    element: "x264enc".into(),
                }],
                slots: 2,
                used: used.get("cpu").copied().unwrap_or(0),
                encoder_percent: None,
                sample_age: None,
            }]
        };
        let lease = leases
            .acquire(&holder, &request, Duration::from_secs(10), cpu)
            .expect("lease");

        // Other status changes of the same process keep it.
        helper.script().unit = Some(json!({
            "app": "probe", "active": "active", "sub": "running", "pid": pid,
            "restarts": 1, "since": 5,
        }));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(leases.count_for_app(&app.app_id), 1);

        // systemd starts it again under another pid.
        helper.script().unit = Some(running("probe", NO_PROCESS + 1));
        eventually("the lease ended", || leases.count_for_app(&app.app_id) == 0).await;
        let snapshot = leases.snapshot(&app.app_id);
        assert_eq!(snapshot.ended[0].lease_id, lease.id);
        assert_eq!(snapshot.ended[0].reason, EndReason::ServerStopped);
        stopped(&app, task).await;
    }

    /// A session belongs to one server process too: a restart (another pid)
    /// or a stop ends it, and the app reads `server-stopped`.
    #[tokio::test]
    async fn a_restarted_server_ends_its_sessions() {
        use crate::{
            hardware::{
                broker::{DeviceKind, DeviceView, Encoder, Request},
                leases::Holder,
                video::{Api, Codec},
            },
            sessions::EndReason,
        };
        let rig = Rig::new(false).await;
        let helper = FakeHelper::start(Some(1), &rig.data_dir(), me());
        let app = rig.app(true, helper.client());
        let task = rig.run(&app);
        eventually("running", || app.status().state == "running").await;
        let pid = app.status().pid.expect("pid");

        let holder = Holder {
            app_id: app.app_id.clone(),
            package_id: app.package_id.clone(),
            server_pid: pid,
            user_id: 1,
        };
        let request = Request {
            codec: Codec::H264,
            width: 1280,
            height: 720,
            fps: 30,
            software: true,
        };
        let cpu = |used: &std::collections::BTreeMap<String, u32>| {
            vec![DeviceView {
                key: "cpu".into(),
                id: "cpu".into(),
                kind: DeviceKind::Cpu,
                vendor: None,
                label: "CPU".into(),
                granted: true,
                available: true,
                state: None,
                encode: vec![Encoder {
                    api: Api::Software,
                    codec: Codec::H264,
                    element: "x264enc".into(),
                }],
                slots: 2,
                used: used.get("cpu").copied().unwrap_or(0),
                encoder_percent: None,
                sample_age: None,
            }]
        };
        let lease = rig
            .state
            .hardware
            .leases()
            .acquire(&holder, &request, Duration::from_secs(10), cpu)
            .expect("lease");
        let sessions = rig.state.sessions.clone();
        let session = sessions.seed_for_tests(&lease, &app.package_id);

        // Other status changes of the same process keep it.
        helper.script().unit = Some(json!({
            "app": "probe", "active": "active", "sub": "running", "pid": pid,
            "restarts": 1, "since": 5,
        }));
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(sessions.table().get(&session.id).is_some());

        // systemd starts it again under another pid.
        helper.script().unit = Some(running("probe", NO_PROCESS + 1));
        eventually("the session ended", || {
            sessions.table().get(&session.id).is_none()
        })
        .await;
        let snapshot = sessions.table().snapshot(&app.app_id);
        assert_eq!(snapshot.ended[0].session_id, session.id);
        assert_eq!(snapshot.ended[0].reason, EndReason::ServerStopped);
        stopped(&app, task).await;
    }

    #[tokio::test]
    async fn window_only_apps_get_no_host_socket() {
        let rig = Rig::new(false).await;
        let helper = FakeHelper::start(Some(1), &rig.data_dir(), me());
        let app = rig.app(false, helper.client());
        let task = rig.run(&app);

        eventually("window only", || app.status().state == "none").await;
        assert!(!app.host_socket().exists());
        assert!(!app.dir.exists(), "no folder, no user, no unit");
        assert!(helper.actions().is_empty());
        stopped(&app, task).await;
        assert!(!app.dir.exists());
    }

    #[test]
    fn unit_states_map_to_app_center_states() {
        for (active, sub, state) in [
            ("activating", "start", "starting"),
            ("active", "running", "running"),
            ("activating", "auto-restart", "restarting"),
            ("deactivating", "stop-sigterm", "restarting"),
            ("inactive", "dead", "stopped"),
            ("failed", "failed", "stopped"),
        ] {
            assert_eq!(unit_state(active, sub), state, "{active}/{sub}");
        }
        // Not loaded: no entry.
        assert_eq!(unit_view(&json!({"apps": []}), "probe").state, "stopped");
        let view = unit_view(
            &json!({"apps": [{"app": "probe", "active": "failed", "sub": "failed", "pid": 0,
                "restarts": 2, "since": 0, "exit": "signal KILL", "lines": ["a", "b"]}]}),
            "probe",
        );
        assert_eq!(
            (view.state, view.pid, view.restarts, view.since),
            ("stopped", None, 2, None)
        );
        assert_eq!(view.last_error.as_deref(), Some("signal KILL\na\nb"));
    }
}
