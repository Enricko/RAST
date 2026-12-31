//! The web server's side of VS Code workspaces: starting the account's
//! workspace for its window, knowing when one is in use, and stopping those
//! that are idle or whose account lost the app.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::Value;
use tokio::time::Instant;

use super::{
    program::StopWhen, still_allowed, Client, Limits, Listed, Program, Refused, ShareMount, CODE,
    PHPMYADMIN,
};
use crate::{
    auth::{AuthUser, Role},
    error::{AppError, AppResult},
    state::AppState,
};

/// How often idle workspaces are looked for.
const REAP_EVERY: Duration = Duration::from_secs(60);

/// The app whose windows are VS Code's too: the `assistant` package's coding
/// agents work in the person's VS Code, and go on while its window is there.
pub const CHATS_APP: &str = "assistant";

/// Reasons to stop that the worker's list alone gives.
const UPDATED: &str = "the package was updated";
const ENDED: &str = "not running anymore";

#[derive(Debug, Clone, Copy)]
struct Use {
    /// The last request to the workspace.
    last: Instant,
    /// Open WebSockets (a window that is open keeps one).
    sockets: usize,
}

/// The starts RAST asked the worker for.
#[derive(Debug, Clone, Copy)]
struct Starts {
    /// Those it has not answered yet.
    under_way: usize,
    /// When it answered the last one.
    last: Instant,
}

/// What the web server knows of the accounts' workspaces.
pub struct Workspaces {
    program: &'static Program,
    client: Client,
    uses: Mutex<HashMap<i64, Use>>,
    starts: Mutex<HashMap<i64, Starts>>,
}

/// Keeps a workspace in use while a WebSocket to it is open.
pub struct SocketGuard {
    workspaces: Arc<Workspaces>,
    owner: i64,
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let mut uses = self.workspaces.lock();
        if let Some(entry) = uses.get_mut(&self.owner) {
            entry.sockets = entry.sockets.saturating_sub(1);
            entry.last = Instant::now();
        }
    }
}

/// Counts a start until the worker answered it.
struct StartGuard<'a> {
    workspaces: &'a Workspaces,
    owner: i64,
}

impl Drop for StartGuard<'_> {
    fn drop(&mut self) {
        if let Some(entry) = self.workspaces.starts().get_mut(&self.owner) {
            entry.under_way = entry.under_way.saturating_sub(1);
            entry.last = Instant::now();
        }
    }
}

impl Workspaces {
    pub fn new(program: &'static Program, worker_socket: &std::path::Path) -> Arc<Self> {
        Arc::new(Self {
            program,
            client: Client::new(program, worker_socket),
            uses: Mutex::new(HashMap::new()),
            starts: Mutex::new(HashMap::new()),
        })
    }

    pub fn program(&self) -> &'static Program {
        self.program
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Use>> {
        self.uses.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn starts(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Starts>> {
        self.starts.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn start_asked(&self, owner: i64) -> StartGuard<'_> {
        let mut starts = self.starts();
        let entry = starts.entry(owner).or_insert(Starts {
            under_way: 0,
            last: Instant::now(),
        });
        entry.under_way += 1;
        StartGuard {
            workspaces: self,
            owner,
        }
    }

    /// Whether a start that goes on, or ended since the list was made, has
    /// overtaken this reason to stop: the list names the container that start
    /// replaces, or one that was created and does not run yet (seconds, on a
    /// slow disk). The next look knows. What an account may no longer use
    /// stops all the same, however often it asks for a start.
    fn overtaken(&self, owner: i64, listed: Instant, why: &str) -> bool {
        matches!(why, UPDATED | ENDED)
            && self
                .starts()
                .get(&owner)
                .is_some_and(|start| start.under_way > 0 || start.last >= listed)
    }

    /// A request reached the account's workspace.
    pub fn touch(&self, owner: i64) {
        self.touch_at(owner, Instant::now());
    }

    fn touch_at(&self, owner: i64, now: Instant) {
        self.lock()
            .entry(owner)
            .and_modify(|entry| entry.last = now)
            .or_insert(Use {
                last: now,
                sockets: 0,
            });
    }

    /// A WebSocket to the account's workspace opened; it counts until the
    /// guard drops.
    pub fn socket_opened(self: &Arc<Self>, owner: i64) -> SocketGuard {
        let now = Instant::now();
        let mut uses = self.lock();
        let entry = uses.entry(owner).or_insert(Use {
            last: now,
            sockets: 0,
        });
        entry.sockets += 1;
        entry.last = now;
        drop(uses);
        SocketGuard {
            workspaces: self.clone(),
            owner,
        }
    }

    /// Whether the workspace has been unused for `idle` (no open WebSocket,
    /// no request) at `now`. An account seen for the first time starts its
    /// count then.
    fn idle_at(&self, owner: i64, idle: Duration, now: Instant) -> bool {
        let mut uses = self.lock();
        let entry = uses.entry(owner).or_insert(Use {
            last: now,
            sockets: 0,
        });
        entry.sockets == 0 && now.duration_since(entry.last) >= idle
    }

    /// Open WebSockets to the account's workspace.
    pub fn open_sockets(&self, owner: i64) -> usize {
        self.lock().get(&owner).map_or(0, |entry| entry.sockets)
    }

    fn forget(&self, owner: i64) {
        self.lock().remove(&owner);
    }

    /// Start (or find running) the account's workspace with the installed
    /// code-server package.
    pub async fn start(&self, state: &AppState, user: &AuthUser) -> Result<Value, Refused> {
        let Some(version) = installed_version(state, self.program) else {
            return Err(Refused {
                code: "missing".into(),
                message: not_installed(self.program),
            });
        };
        let _under_way = self.start_asked(user.id);
        let name = user.username.to_ascii_lowercase();
        // Only administrators' workspaces reach the network (Open VSX):
        // a container on Docker's bridge reaches the server's own services
        // and its private networks, which an administrator already can.
        let network = user.role == Role::Admin;
        let shares = if self.program.shares {
            share_mounts(state, user).await.map_err(|e| Refused {
                code: "unavailable".into(),
                message: format!("cannot read the shared folders: {e}"),
            })?
        } else {
            Vec::new()
        };
        let limits = self.limits_of(state, user.role).await;
        // The workspace mounts the folder of its command line.
        state.cli.listen(state, self.program, user.id);
        let started = self
            .client
            .start(user.id, &name, &version, network, shares, limits)
            .await?;
        self.touch(user.id);
        Ok(started)
    }

    /// The limits an account's workspace starts with: what administrators
    /// chose for its role in Control Panel → Settings → App resources (none
    /// by default).
    async fn limits_of(&self, state: &AppState, role: Role) -> Option<Limits> {
        if !self.program.adjustable {
            return None;
        }
        Some(crate::resources::for_role(&state.db, role).await)
    }

    /// Give every running workspace the limits its account has now. `None`
    /// when the worker does not say which run (no Docker, or restarting).
    pub async fn apply_limits(&self, state: &AppState) -> Option<Applied> {
        let mut applied = Applied::default();
        let listed = self.client.list().await.ok()?;
        for workspace in listed.into_iter().filter(|listed| listed.running) {
            let owner = workspace.owner;
            // An account that is gone or turned off: the workspace stops.
            let Ok(Some(user)) = account(state, owner).await else {
                continue;
            };
            let Some(limits) = self.limits_of(state, user.role).await else {
                continue;
            };
            match self.client.resize(owner, limits).await {
                Ok(true) => applied.now += 1,
                Ok(false) => applied.later += 1,
                Err(error) => {
                    applied.failed += 1;
                    let program = self.program.name;
                    tracing::warn!(user = owner, program, %error, "could not change a workspace's limits");
                }
            }
        }
        Some(applied)
    }

    pub async fn stop(&self, owner: i64) -> Result<(), Refused> {
        self.client.stop(owner).await?;
        self.forget(owner);
        Ok(())
    }
}

/// What [`Workspaces::apply_limits`] did with the running workspaces.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Applied {
    /// They use the new limits.
    pub now: usize,
    /// They keep the memory they have until they start again (it got less).
    pub later: usize,
    pub failed: usize,
}

/// The shared folders an account may use now, as File Station gives them:
/// written to only with write access (administrators have every one).
pub async fn share_mounts(state: &AppState, user: &AuthUser) -> AppResult<Vec<ShareMount>> {
    let rows: Vec<(String, String, String)> =
        sqlx::query_as("SELECT id, name, container_path FROM shares ORDER BY name COLLATE NOCASE")
            .fetch_all(&state.db)
            .await?;
    let mut shares = Vec::with_capacity(rows.len());
    for (id, name, container) in rows {
        let access = match crate::access::folder_access_by_id(&state.db, user, &id).await {
            Ok(access) => access,
            // Deleted meanwhile.
            Err(AppError::NotFound(_)) => continue,
            Err(error) => return Err(error),
        };
        if let Some(level) = access.level {
            shares.push(ShareMount {
                name,
                container,
                write: level.allows_write(),
            });
        }
    }
    Ok(shares)
}

/// The installed code-server package's version, when App Center has it.
pub fn installed_version(state: &AppState, program: &Program) -> Option<String> {
    state
        .apps
        .get(program.app_id)
        .filter(|app| app.package_id == program.package_id)
        .map(|app| app.version.clone())
}

pub fn not_installed(program: &Program) -> String {
    format!(
        "{} is not installed; install it from App Center",
        program.name
    )
}

/// The setting that keeps an account's VS Code running.
fn keep_key(owner: i64) -> String {
    format!("code.keep_running.{owner}")
}

/// Whether the account's workspace goes on without an open window: its
/// administrator turned that on. Asked each time, so an account that is no
/// longer an administrator's loses it at once.
pub async fn keeps_running(state: &AppState, owner: i64) -> AppResult<bool> {
    let on: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(keep_key(owner))
        .fetch_optional(&state.db)
        .await?;
    if on.as_deref() != Some("1") {
        return Ok(false);
    }
    Ok(crate::users::find_by_id(&state.db, owner)
        .await?
        .is_some_and(|record| record.active && record.role == Role::Admin))
}

/// Turn that on or off. Off counts the idle time from now.
pub async fn set_keeps_running(state: &AppState, owner: i64, on: bool) -> AppResult<()> {
    crate::db::set_setting(&state.db, &keep_key(owner), if on { "1" } else { "0" }).await?;
    if !on {
        state.code.touch(owner);
    }
    Ok(())
}

/// The setting that keeps an account's program switched on
/// ([`StopWhen::Manual`]): `mysql.on.<account>`.
fn on_key(program: &Program, owner: i64) -> String {
    format!("{}.on.{owner}", program.id)
}

/// Whether the account has the program switched on ([`StopWhen::Manual`]).
pub async fn switched_on(state: &AppState, program: &Program, owner: i64) -> AppResult<bool> {
    let on: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(on_key(program, owner))
        .fetch_optional(&state.db)
        .await?;
    Ok(on.as_deref() == Some("1"))
}

/// Switch it on or off: what is on starts again by itself
/// ([`start_switched_on`]); what is off stops at the next look.
pub async fn switch(state: &AppState, program: &Program, owner: i64, on: bool) -> AppResult<()> {
    crate::db::set_setting(
        &state.db,
        &on_key(program, owner),
        if on { "1" } else { "0" },
    )
    .await
}

/// The accounts that have the program switched on.
async fn switched_on_accounts(state: &AppState, program: &Program) -> AppResult<Vec<i64>> {
    let prefix = format!("{}.on.", program.id);
    let keys: Vec<String> =
        sqlx::query_scalar("SELECT key FROM settings WHERE substr(key, 1, ?) = ? AND value = '1'")
            .bind(i64::try_from(prefix.len()).unwrap_or(i64::MAX))
            .bind(&prefix)
            .fetch_all(&state.db)
            .await?;
    Ok(keys
        .iter()
        .filter_map(|key| key.strip_prefix(&prefix)?.parse().ok())
        .collect())
}

/// Start what accounts have switched on and is not running (the server
/// restarted, the package was updated or the program stopped): as the
/// account would, while it may still use the app.
async fn start_switched_on(state: &AppState, workspaces: &Workspaces, listed: &[Listed]) {
    let program = workspaces.program();
    if !state.apps.known() || installed_version(state, program).is_none() {
        return;
    }
    let Ok(owners) = switched_on_accounts(state, program).await else {
        return;
    };
    for owner in owners {
        if listed.iter().any(|workspace| workspace.owner == owner) {
            continue;
        }
        let Ok(Some(user)) = account(state, owner).await else {
            continue;
        };
        if !may_use(state, program, owner).await.unwrap_or(false) {
            continue;
        }
        if let Err(error) = crate::sandbox::ready_home(&state.db, &state.storage, &user).await {
            tracing::warn!(user = owner, program = program.name, %error, "cannot start a program that is switched on");
            continue;
        }
        match workspaces.start(state, &user).await {
            Ok(_) => tracing::info!(
                user = owner,
                program = program.name,
                "started a program that is switched on"
            ),
            // It is being set up or still starting, or Docker is off: the
            // next look.
            Err(refused) if refused.later() || refused.code == "off" => {}
            Err(refused) => {
                tracing::warn!(user = owner, program = program.name, error = %refused, "could not start a program that is switched on")
            }
        }
    }
}

/// Every minute, stop workspaces that are no longer used (VS Code: its
/// window was closed; a phone: idle; MySQL: switched off) and not kept
/// running, whose account may no longer use the app (deactivated, lost the
/// app), or when the package is gone; and start what accounts have switched
/// on ([`StopWhen::Manual`]).
pub fn spawn_reapers(state: &AppState) {
    for workspaces in [
        &state.code,
        &state.phones,
        &state.mysql,
        &state.phpmyadmin,
        &state.dbstudio,
        &state.editor,
    ] {
        spawn_reaper(state.clone(), workspaces.clone());
    }
}

fn spawn_reaper(state: AppState, workspaces: Arc<Workspaces>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(REAP_EVERY);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut limits_applied = false;
        loop {
            ticker.tick().await;
            look_after(&state, &workspaces, &mut limits_applied).await;
        }
    });
}

/// One look at the program's workspaces ([`spawn_reapers`]).
pub(super) async fn look_after(
    state: &AppState,
    workspaces: &Workspaces,
    limits_applied: &mut bool,
) {
    let looked = Instant::now();
    let Ok(listed) = workspaces.client().list().await else {
        return;
    };
    // Workspaces outlive RAST: after an update they get the limits this
    // version gives them. The worker restarts a moment after RAST, so the
    // first try may still meet the old one.
    if !*limits_applied {
        *limits_applied = workspaces
            .apply_limits(state)
            .await
            .is_some_and(|applied| applied.failed == 0);
    }
    let running: Vec<i64> = listed
        .iter()
        .filter(|workspace| workspace.running)
        .map(|workspace| workspace.owner)
        .collect();
    state.cli.keep(state, workspaces.program(), &running);
    for workspace in &listed {
        let owner = workspace.owner;
        let why = reason_to_stop(state, workspaces, workspace).await;
        let why = why.filter(|why| !workspaces.overtaken(owner, looked, why));
        if let Some(why) = why {
            let program = workspaces.program().name;
            tracing::info!(user = owner, why, program, "stopping a workspace");
            let _ = workspaces.stop(owner).await;
            state.cli.close(state, workspaces.program(), owner);
        }
    }
    if workspaces.program().stop == StopWhen::Manual {
        start_switched_on(state, workspaces, &listed).await;
    }
    if workspaces.program().id == PHPMYADMIN.id {
        state.doors.close_unused(state, &listed).await;
    }
}

/// Why a workspace stops now, if it does. Someone's work may go on in it, so
/// anything that cannot be told (RAST is starting or shutting down, the
/// database does not answer) leaves it until the next look.
pub(super) async fn reason_to_stop(
    state: &AppState,
    workspaces: &Workspaces,
    workspace: &Listed,
) -> Option<&'static str> {
    let owner = workspace.owner;
    let program = workspaces.program();
    let installed = installed_version(state, program);
    if !state.apps.known() {
        return None;
    }
    if installed.is_none() {
        return Some("the package was removed");
    }
    if workspace.version != installed {
        return unless_busy(state, workspaces, workspace, UPDATED).await;
    }
    if !may_use(state, program, owner).await.ok()? {
        return Some("no access anymore");
    }
    if lost_a_share(state, workspace).await? {
        return Some("lost access to a shared folder");
    }
    if !workspace.running {
        return Some(ENDED);
    }
    let why = unused(state, workspaces, owner, Instant::now()).await?;
    unless_busy(state, workspaces, workspace, why).await
}

/// `why`, unless the program has work to finish ([`Program::busy_path`]) for
/// an account that may still use it: the next look asks again.
async fn unless_busy(
    state: &AppState,
    workspaces: &Workspaces,
    workspace: &Listed,
    why: &'static str,
) -> Option<&'static str> {
    let program = workspaces.program();
    if program.busy_path.is_none() || !workspace.running {
        return Some(why);
    }
    let Some(user) = account(state, workspace.owner).await.ok()? else {
        return Some(why);
    };
    if !super::proxy::busy(state, program, &user).await {
        return Some(why);
    }
    // An account that lost the app has no say.
    (!may_use(state, program, user.id).await.ok()?).then_some(why)
}

/// Why a workspace the account may still use stops now, if it does: no one
/// uses it anymore (VS Code: its window was closed; a phone: idle), and its
/// administrator does not keep it running. `None` when that cannot be told.
pub(super) async fn unused(
    state: &AppState,
    workspaces: &Workspaces,
    owner: i64,
    now: Instant,
) -> Option<&'static str> {
    let program = workspaces.program();
    if program.id == CODE.id && keeps_running(state, owner).await.ok()? {
        return None;
    }
    match program.stop {
        StopWhen::Idle(idle) => workspaces.idle_at(owner, idle, now).then_some("idle"),
        StopWhen::Manual => {
            (!switched_on(state, program, owner).await.ok()?).then_some("switched off")
        }
        StopWhen::WindowClosed(grace) => {
            let mut open = window_open(state, owner, program.app_id).await.ok()?;
            // RAST AI 2 shows its chats in the person's VS Code.
            if program.id == CODE.id && !open {
                open = window_open(state, owner, CHATS_APP).await.ok()?;
            }
            if open {
                // The time without a window counts from the last look that
                // saw one.
                workspaces.touch_at(owner, now);
                return None;
            }
            workspaces
                .idle_at(owner, grace, now)
                .then_some("its window was closed")
        }
    }
}

/// Whether the account's desktop session has a window of the app, open or
/// minimized: it stays there while the account is signed out or no browser
/// shows the desktop, until the window is closed.
pub(super) async fn window_open(state: &AppState, owner: i64, app_id: &str) -> AppResult<bool> {
    let open: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM desktop_sessions, json_each(desktop_sessions.state, '$.windows') AS w
                        WHERE desktop_sessions.user_id = ? AND json_extract(w.value, '$.appId') = ?)",
    )
    .bind(owner)
    .bind(app_id)
    .fetch_one(&state.db)
    .await?;
    Ok(open)
}

/// Whether the workspace has a shared folder mounted that its account lost,
/// or may only read now: its files are not the account's to change anymore.
/// `None` when that cannot be told.
pub(super) async fn lost_a_share(state: &AppState, workspace: &Listed) -> Option<bool> {
    if workspace.shares.is_empty() {
        return Some(false);
    }
    let Some(user) = account(state, workspace.owner).await.ok()? else {
        return Some(true);
    };
    let allowed = share_mounts(state, &user).await.ok()?;
    Some(!still_allowed(&workspace.shares, &allowed))
}

/// Stop an account's workspace at once (deactivated, deleted, lost access).
/// Best effort: nothing to do without Docker.
pub async fn stop_for(state: &AppState, owner: i64) {
    state.doors.close(state, owner).await;
    for workspaces in [
        &state.code,
        &state.phones,
        &state.mysql,
        &state.phpmyadmin,
        &state.dbstudio,
        &state.editor,
    ] {
        state.cli.close(state, workspaces.program(), owner);
        match workspaces.stop(owner).await {
            Ok(()) => {}
            Err(refused) if refused.code == "off" => {}
            Err(refused) => {
                let program = workspaces.program().name;
                tracing::warn!(user = owner, program, error = %refused, "could not stop the account's workspace")
            }
        }
    }
}

/// Whether an account may use the program now (active, granted the app); an
/// error when that cannot be told.
pub(crate) async fn may_use(state: &AppState, program: &Program, user_id: i64) -> AppResult<bool> {
    let Some(user) = account(state, user_id).await? else {
        return Ok(false);
    };
    Ok(crate::access::app_access(&state.db, &user, program.app_id)
        .await?
        .allowed)
}

/// The account as a signed-in one, while it is active.
pub(crate) async fn account(state: &AppState, user_id: i64) -> AppResult<Option<AuthUser>> {
    let Some(record) = crate::users::find_by_id(&state.db, user_id).await? else {
        return Ok(None);
    };
    if !record.active {
        return Ok(None);
    }
    Ok(Some(AuthUser {
        id: record.id,
        username: record.username,
        display_name: record.display_name,
        role: record.role,
        session_id: String::new(),
        quota_bytes: record.quota_bytes,
        must_change_password: record.must_change_password,
        visit: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::super::IDLE_STOP;
    use super::*;

    #[test]
    fn open_windows_keep_a_workspace_in_use() {
        let workspaces = Workspaces::new(&CODE, std::path::Path::new("/nonexistent/worker.sock"));
        let start = Instant::now();
        let later = |times: u32| start + IDLE_STOP * times + Duration::from_secs(1);
        // First seen now: not idle yet; idle once IDLE_STOP has passed.
        assert!(!workspaces.idle_at(1, IDLE_STOP, start));
        assert!(workspaces.idle_at(1, IDLE_STOP, later(1)));

        workspaces.touch(1);
        assert!(!workspaces.idle_at(1, IDLE_STOP, Instant::now()));
        let socket = workspaces.socket_opened(1);
        assert!(
            !workspaces.idle_at(1, IDLE_STOP, later(3)),
            "an open window keeps it"
        );
        drop(socket);
        assert!(!workspaces.idle_at(1, IDLE_STOP, Instant::now()));
        assert!(workspaces.idle_at(1, IDLE_STOP, later(2)));
        workspaces.forget(1);
        assert!(!workspaces.idle_at(1, IDLE_STOP, Instant::now()));
    }

    #[test]
    fn a_start_overtakes_what_an_older_list_says() {
        let workspaces = Workspaces::new(&CODE, std::path::Path::new("/nonexistent/worker.sock"));
        let looked = Instant::now();
        assert!(!workspaces.overtaken(1, looked, ENDED));
        let (one, other) = (workspaces.start_asked(1), workspaces.start_asked(1));
        assert!(workspaces.overtaken(1, Instant::now(), ENDED));
        assert!(workspaces.overtaken(1, Instant::now(), UPDATED));
        assert!(!workspaces.overtaken(2, looked, ENDED), "another account");
        for lost in ["no access anymore", "lost access to a shared folder"] {
            assert!(!workspaces.overtaken(1, looked, lost), "{lost}");
        }
        drop(one);
        assert!(workspaces.overtaken(1, Instant::now(), ENDED), "one left");
        drop(other);
        assert!(workspaces.overtaken(1, looked, ENDED));
        let later = Instant::now() + Duration::from_millis(1);
        assert!(!workspaces.overtaken(1, later, ENDED), "a newer list");
    }

    #[tokio::test]
    async fn without_docker_starting_says_so() {
        let workspaces = Workspaces::new(&CODE, std::path::Path::new("/nonexistent/worker.sock"));
        let refused = workspaces
            .client()
            .start(1, "alice", "4.96.4", false, Vec::new(), None)
            .await
            .unwrap_err();
        assert_eq!(refused.code, "off");
    }
}
