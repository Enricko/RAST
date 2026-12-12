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

use super::{Client, Listed, Program, Refused, CODE};
use crate::{
    auth::{AuthUser, Role},
    error::AppResult,
    state::AppState,
};

/// How often idle workspaces are looked for.
const REAP_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
struct Use {
    /// The last request to the workspace.
    last: Instant,
    /// Open WebSockets (a window that is open keeps one).
    sockets: usize,
}

/// What the web server knows of the accounts' workspaces.
pub struct Workspaces {
    program: &'static Program,
    client: Client,
    uses: Mutex<HashMap<i64, Use>>,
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

impl Workspaces {
    pub fn new(program: &'static Program, worker_socket: &std::path::Path) -> Arc<Self> {
        Arc::new(Self {
            program,
            client: Client::new(program, worker_socket),
            uses: Mutex::new(HashMap::new()),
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

    /// A request reached the account's workspace.
    pub fn touch(&self, owner: i64) {
        let now = Instant::now();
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
    /// no request). An account seen for the first time starts its count now.
    fn idle(&self, owner: i64, idle: Duration) -> bool {
        self.idle_at(owner, idle, Instant::now())
    }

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
        let name = user.username.to_ascii_lowercase();
        // Only administrators' workspaces reach the network (Open VSX):
        // a container on Docker's bridge reaches the server's own services
        // and its private networks, which an administrator already can.
        let network = user.role == Role::Admin;
        let started = self.client.start(user.id, &name, &version, network).await?;
        self.touch(user.id);
        Ok(started)
    }

    pub async fn stop(&self, owner: i64) -> Result<(), Refused> {
        self.client.stop(owner).await?;
        self.forget(owner);
        Ok(())
    }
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

/// Every minute, stop workspaces that are idle (and not kept running),
/// whose account may no longer use VS Code (deactivated, lost the app), or when the package is gone.
pub fn spawn_reapers(state: &AppState) {
    for workspaces in [&state.code, &state.phones] {
        spawn_reaper(state.clone(), workspaces.clone());
    }
}

fn spawn_reaper(state: AppState, workspaces: Arc<Workspaces>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(REAP_EVERY);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let Ok(listed) = workspaces.client().list().await else {
                continue;
            };
            for workspace in listed {
                let owner = workspace.owner;
                let why = reason_to_stop(&state, &workspaces, &workspace).await;
                if let Some(why) = why {
                    let program = workspaces.program().name;
                    tracing::info!(user = owner, why, program, "stopping a workspace");
                    let _ = workspaces.stop(owner).await;
                }
            }
        }
    });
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
        return Some("the package was updated");
    }
    if !may_use(state, program, owner).await.ok()? {
        return Some("no access anymore");
    }
    if !workspace.running {
        return Some("not running anymore");
    }
    let kept = program.id == CODE.id && keeps_running(state, owner).await.ok()?;
    if workspaces.idle(owner, program.idle_stop) && !kept {
        return Some("idle");
    }
    None
}

/// Stop an account's workspace at once (deactivated, deleted, lost access).
/// Best effort: nothing to do without Docker.
pub async fn stop_for(state: &AppState, owner: i64) {
    for workspaces in [&state.code, &state.phones] {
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

/// Whether an account may use the program now (active, granted the app); no when
/// that cannot be told.
pub async fn allowed(state: &AppState, program: &Program, user_id: i64) -> bool {
    may_use(state, program, user_id).await.unwrap_or(false)
}

async fn may_use(state: &AppState, program: &Program, user_id: i64) -> AppResult<bool> {
    let Some(record) = crate::users::find_by_id(&state.db, user_id).await? else {
        return Ok(false);
    };
    if !record.active {
        return Ok(false);
    }
    let user = AuthUser {
        id: record.id,
        username: record.username,
        display_name: record.display_name,
        role: record.role,
        session_id: String::new(),
        quota_bytes: record.quota_bytes,
        must_change_password: record.must_change_password,
    };
    Ok(crate::access::app_access(&state.db, &user, program.app_id)
        .await?
        .allowed)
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

    #[tokio::test]
    async fn without_docker_starting_says_so() {
        let workspaces = Workspaces::new(&CODE, std::path::Path::new("/nonexistent/worker.sock"));
        let refused = workspaces
            .client()
            .start(1, "alice", "4.96.4", false)
            .await
            .unwrap_err();
        assert_eq!(refused.code, "off");
    }
}
