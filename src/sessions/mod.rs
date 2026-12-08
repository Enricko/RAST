//! Browser sessions: the pieces of `docs/BROWSER-DESIGN.md` §18 that hold no
//! I/O of their own. The helper area, the browser program and the session
//! table build on them.
//!
//! This file holds the session table (the part with no I/O); [`service`]
//! ties it to the helper, the lease table, the grants and the activity log.

pub mod browser;
pub mod chrome;
pub mod netrules;
pub mod service;

use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use rand::RngCore;
use tokio::sync::watch;

use crate::{
    db::now_ms,
    hardware::leases::{ENDED_KEEP, ENDED_MAX, MAX_WAIT, MAX_WAITERS},
};

/// Sessions per account and app (§18.2).
pub const MAX_PER_ACCOUNT: usize = 1;
/// Sessions on the server (a constant until phase 5's setting).
pub const MAX_PER_SERVER: usize = 4;
/// Starts in progress at the same time.
pub const MAX_STARTS: usize = 2;

/// Why a session ended; the app reads it from `GET /v1/sessions` (§18.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// The app's own `DELETE`.
    Stopped,
    /// The `sessions` grant, or the grant of the lease's device, was taken
    /// back.
    Revoked,
    EndedByAdmin,
    /// The account was deactivated, deleted or lost the app.
    AccessLost,
    /// The lease's device left or became unavailable.
    DeviceGone,
    /// The app's server stopped or restarted.
    ServerStopped,
    /// The browser or stream unit ended by itself (the entry's `detail`).
    Exited,
    /// RAST stopped.
    RastStopped,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            EndReason::Stopped => "stopped",
            EndReason::Revoked => "revoked",
            EndReason::EndedByAdmin => "ended-by-admin",
            EndReason::AccessLost => "access-lost",
            EndReason::DeviceGone => "device-gone",
            EndReason::ServerStopped => "server-stopped",
            EndReason::Exited => "exited",
            EndReason::RastStopped => "rast-stopped",
        }
    }
}

/// Where a session is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Reserved: the helper is starting its units. Counts against the
    /// limits; no app sees it.
    Starting,
    Running,
}

/// One session.
#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    /// `s` and 16 lower-case hex characters.
    pub id: String,
    pub app_id: String,
    pub package_id: String,
    pub user_id: i64,
    pub lease_id: String,
    /// The pid of the app's server when the session started.
    pub server_pid: u32,
    pub state: State,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub audio: bool,
    pub locale: String,
    pub timezone: String,
    /// The lease's `api` (`nvenc`, `vaapi`, `software`) and element.
    pub encoder_api: String,
    pub encoder_element: String,
    /// The lease's device key (a PCI address or `cpu`).
    pub device_key: String,
    /// The label every account sees for the device.
    pub device_label: String,
    pub browser_name: String,
    pub browser_version: Option<String>,
    pub browser_uid: u32,
    pub stream_uid: u32,
    pub started_at: i64,
}

/// What the helper's start answered; makes a reserved session run.
#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    pub audio: bool,
    pub browser_name: String,
    pub browser_version: Option<String>,
    pub browser_uid: u32,
    pub stream_uid: u32,
}

/// A session that ended, as the app's list keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub session_id: String,
    pub user_id: i64,
    pub reason: EndReason,
    /// For `exited`: `sandbox`, `uplink`, `display` or `crashed`.
    pub detail: Option<String>,
    pub ended_at: i64,
}

/// Why a start found no room.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Conflict {
    /// The account has a session of this app (its id).
    Exists(String),
    /// 4 sessions run on the server.
    TooMany,
    /// Another session holds the lease.
    LeaseInUse,
    /// 2 starts are in progress.
    Busy,
}

/// The answer to an app's `DELETE`.
#[derive(Debug, Clone, PartialEq)]
pub enum Release {
    /// RAST ended it now.
    Ended(Box<Session>),
    /// It ended in the last ten minutes, with this reason.
    AlreadyEnded(EndReason),
    /// Another app's session reads the same as none.
    Unknown,
}

/// One app's view of its sessions.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub revision: u64,
    pub sessions: Vec<Session>,
    /// Newest first.
    pub ended: Vec<Ended>,
}

struct AppView {
    revision: u64,
    ended: VecDeque<Ended>,
    changes: watch::Sender<u64>,
    waiters: usize,
}

impl AppView {
    fn new() -> Self {
        Self {
            revision: 0,
            ended: VecDeque::new(),
            changes: watch::channel(0).0,
            waiters: 0,
        }
    }

    fn prune(&mut self, now: i64) {
        let keep = ENDED_KEEP.as_millis() as i64;
        self.ended.retain(|e| now - e.ended_at < keep);
    }

    fn bump(&mut self) {
        self.revision += 1;
        self.changes.send_replace(self.revision);
    }
}

#[derive(Default)]
struct Inner {
    sessions: HashMap<String, Session>,
    apps: HashMap<String, AppView>,
    /// Counts every change that an administrator's page shows.
    revision: u64,
}

/// The table: sessions in memory only, like leases (§18.2). Choosing a place
/// and inserting the reservation happen under one mutex, so two requests
/// never take the last one.
pub struct Table {
    inner: Mutex<Inner>,
    all_changes: watch::Sender<u64>,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for Table {
    fn default() -> Self {
        Self::new()
    }
}

/// Counts one waiting request of an app; dropping it frees the place.
struct WaitGuard<'a> {
    table: &'a Table,
    app_id: String,
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        if let Some(app) = self.table.lock().apps.get_mut(&self.app_id) {
            app.waiters = app.waiters.saturating_sub(1);
        }
    }
}

/// A new session id: `s` and 16 lower-case hex characters. Only a handle.
pub fn new_id() -> String {
    let mut bytes = [0u8; 8];
    rand::rng().fill_bytes(&mut bytes);
    format!("s{}", hex::encode(bytes))
}

impl Table {
    pub fn new() -> Self {
        Self::with_clock(now_ms)
    }

    /// A table that reads time from `clock` (Unix milliseconds).
    pub fn with_clock(clock: impl Fn() -> i64 + Send + Sync + 'static) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            all_changes: watch::channel(0).0,
            clock: Box::new(clock),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn changed(&self, inner: &mut Inner) {
        inner.revision += 1;
        self.all_changes.send_replace(inner.revision);
    }

    /// Takes a place for `draft` (its state becomes `Starting`): one session
    /// per account and app, the server's cap, a lease held by no other
    /// session, and at most [`MAX_STARTS`] starts at once. A reservation is
    /// invisible to apps; [`Table::activate`] shows it, [`Table::abandon`]
    /// drops it.
    pub fn reserve(&self, mut draft: Session) -> Result<Session, Conflict> {
        let mut inner = self.lock();
        if let Some(own) = inner
            .sessions
            .values()
            .find(|s| s.app_id == draft.app_id && s.user_id == draft.user_id)
        {
            return Err(Conflict::Exists(own.id.clone()));
        }
        if inner
            .sessions
            .values()
            .any(|s| s.lease_id == draft.lease_id)
        {
            return Err(Conflict::LeaseInUse);
        }
        if inner.sessions.len() >= MAX_PER_SERVER {
            return Err(Conflict::TooMany);
        }
        let starting = inner
            .sessions
            .values()
            .filter(|s| s.state == State::Starting)
            .count();
        if starting >= MAX_STARTS {
            return Err(Conflict::Busy);
        }
        draft.state = State::Starting;
        inner.sessions.insert(draft.id.clone(), draft.clone());
        Ok(draft)
    }

    /// Drops a reservation whose start failed. Nothing is recorded: no app
    /// ever saw the session.
    pub fn abandon(&self, id: &str) {
        let mut inner = self.lock();
        if inner
            .sessions
            .get(id)
            .is_some_and(|s| s.state == State::Starting)
        {
            inner.sessions.remove(id);
        }
    }

    /// Makes a reservation run with what the helper answered. `None` when
    /// the reservation is gone.
    pub fn activate(&self, id: &str, started: Started) -> Option<Session> {
        let now = self.now();
        let mut inner = self.lock();
        let session = inner
            .sessions
            .get_mut(id)
            .filter(|s| s.state == State::Starting)?;
        session.state = State::Running;
        session.audio = started.audio;
        session.browser_name = started.browser_name;
        session.browser_version = started.browser_version;
        session.browser_uid = started.browser_uid;
        session.stream_uid = started.stream_uid;
        session.started_at = now;
        let session = session.clone();
        let app = inner
            .apps
            .entry(session.app_id.clone())
            .or_insert_with(AppView::new);
        app.prune(now);
        app.bump();
        self.changed(&mut inner);
        Some(session)
    }

    /// A running session, or `None` (a reservation is not one).
    pub fn get(&self, id: &str) -> Option<Session> {
        self.lock()
            .sessions
            .get(id)
            .filter(|s| s.state == State::Running)
            .cloned()
    }

    /// Every running session, oldest id first.
    pub fn running(&self) -> Vec<Session> {
        let mut all: Vec<Session> = self
            .lock()
            .sessions
            .values()
            .filter(|s| s.state == State::Running)
            .cloned()
            .collect();
        all.sort_by(|a, b| a.id.cmp(&b.id));
        all
    }

    /// Sessions that run or start (what the limits count).
    pub fn held(&self) -> usize {
        self.lock().sessions.len()
    }

    /// Ids of the sessions that are being started.
    pub fn starting(&self) -> Vec<String> {
        self.lock()
            .sessions
            .values()
            .filter(|s| s.state == State::Starting)
            .map(|s| s.id.clone())
            .collect()
    }

    /// Whether the table holds the id in any state.
    pub fn knows(&self, id: &str) -> bool {
        self.lock().sessions.contains_key(id)
    }

    /// The number of changes, and a receiver that wakes on each (the
    /// administrators' events).
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.all_changes.subscribe()
    }

    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    /// Ends every running session `matches` selects; each app's revision
    /// moves once. Reservations stay: the start that holds one checks its
    /// lease and grant again when it is done.
    fn end_where(
        &self,
        reason: EndReason,
        detail: Option<&str>,
        matches: impl Fn(&Session) -> bool,
    ) -> Vec<Session> {
        self.end_with(|s| matches(s).then(|| (reason, detail.map(str::to_string))))
            .into_iter()
            .map(|(s, _)| s)
            .collect()
    }

    /// Ends the running sessions `reason_of` names a reason (and detail)
    /// for, each with its own; returns them with the reason.
    pub fn end_with(
        &self,
        reason_of: impl Fn(&Session) -> Option<(EndReason, Option<String>)>,
    ) -> Vec<(Session, EndReason)> {
        let now = self.now();
        let mut inner = self.lock();
        let mut picked: Vec<(Session, EndReason, Option<String>)> = inner
            .sessions
            .values()
            .filter(|s| s.state == State::Running)
            .filter_map(|s| reason_of(s).map(|(r, d)| (s.clone(), r, d)))
            .collect();
        picked.sort_by(|a, b| a.0.id.cmp(&b.0.id));
        for (session, reason, detail) in &picked {
            inner.sessions.remove(&session.id);
            inner
                .apps
                .entry(session.app_id.clone())
                .or_insert_with(AppView::new)
                .ended
                .push_front(Ended {
                    session_id: session.id.clone(),
                    user_id: session.user_id,
                    reason: *reason,
                    detail: detail.clone(),
                    ended_at: now,
                });
        }
        let mut apps: Vec<String> = picked.iter().map(|(s, ..)| s.app_id.clone()).collect();
        apps.sort();
        apps.dedup();
        for app_id in apps {
            if let Some(app) = inner.apps.get_mut(&app_id) {
                app.ended.truncate(ENDED_MAX);
                app.prune(now);
                app.bump();
            }
        }
        if !picked.is_empty() {
            self.changed(&mut inner);
        }
        picked.into_iter().map(|(s, r, _)| (s, r)).collect()
    }

    /// The app's own `DELETE`.
    pub fn release(&self, app_id: &str, session_id: &str) -> Release {
        let mut ended = self.end_where(EndReason::Stopped, None, |s| {
            s.id == session_id && s.app_id == app_id
        });
        if let Some(session) = ended.pop() {
            return Release::Ended(Box::new(session));
        }
        let now = self.now();
        let mut inner = self.lock();
        if let Some(app) = inner.apps.get_mut(app_id) {
            app.prune(now);
            if let Some(entry) = app.ended.iter().find(|e| e.session_id == session_id) {
                return Release::AlreadyEnded(entry.reason);
            }
        }
        Release::Unknown
    }

    /// Ends one session by id.
    pub fn end_session(
        &self,
        session_id: &str,
        reason: EndReason,
        detail: Option<&str>,
    ) -> Option<Session> {
        self.end_where(reason, detail, |s| s.id == session_id).pop()
    }

    /// Ends every session of an app.
    pub fn end_app(&self, app_id: &str, reason: EndReason) -> Vec<Session> {
        self.end_where(reason, None, |s| s.app_id == app_id)
    }

    /// Ends the sessions of an app that run on a lease of `device_key`.
    pub fn end_app_device(
        &self,
        app_id: &str,
        device_key: &str,
        reason: EndReason,
    ) -> Vec<Session> {
        self.end_where(reason, None, |s| {
            s.app_id == app_id && s.device_key == device_key
        })
    }

    /// Ends one account's sessions, for one app or for every app.
    pub fn end_user(&self, user_id: i64, app_id: Option<&str>, reason: EndReason) -> Vec<Session> {
        self.end_where(reason, None, |s| {
            s.user_id == user_id && app_id.is_none_or(|a| s.app_id == a)
        })
    }

    /// Ends an app's sessions that belong to another server process than
    /// `current_pid`, or all of them when the server is not running.
    pub fn end_server_changed(&self, app_id: &str, current_pid: Option<u32>) -> Vec<Session> {
        self.end_where(EndReason::ServerStopped, None, |s| {
            s.app_id == app_id && Some(s.server_pid) != current_pid
        })
    }

    /// The app ids that hold sessions.
    pub fn apps(&self) -> Vec<String> {
        let mut apps: Vec<String> = self
            .lock()
            .sessions
            .values()
            .map(|s| s.app_id.clone())
            .collect();
        apps.sort();
        apps.dedup();
        apps
    }

    /// The app's sessions, the ones that ended recently and the revision.
    pub fn snapshot(&self, app_id: &str) -> Snapshot {
        let now = self.now();
        let mut inner = self.lock();
        let mut sessions: Vec<Session> = inner
            .sessions
            .values()
            .filter(|s| s.app_id == app_id && s.state == State::Running)
            .cloned()
            .collect();
        sessions.sort_by(|a, b| a.id.cmp(&b.id));
        match inner.apps.get_mut(app_id) {
            Some(app) => {
                app.prune(now);
                Snapshot {
                    revision: app.revision,
                    sessions,
                    ended: app.ended.iter().cloned().collect(),
                }
            }
            None => Snapshot {
                revision: 0,
                sessions,
                ended: Vec::new(),
            },
        }
    }

    /// The app's snapshot. When `since` equals the revision, waits up to
    /// `wait` (at most [`MAX_WAIT`]) for a change. At most [`MAX_WAITERS`]
    /// requests per app wait; a further one answers at once.
    pub async fn changes(&self, app_id: &str, since: Option<u64>, wait: Duration) -> Snapshot {
        let wait = wait.min(MAX_WAIT);
        let Some(since) = since.filter(|_| !wait.is_zero()) else {
            return self.snapshot(app_id);
        };
        let (mut rx, _guard) = {
            let mut inner = self.lock();
            let app = inner
                .apps
                .entry(app_id.to_string())
                .or_insert_with(AppView::new);
            if app.revision != since || app.waiters >= MAX_WAITERS {
                drop(inner);
                return self.snapshot(app_id);
            }
            app.waiters += 1;
            (
                app.changes.subscribe(),
                WaitGuard {
                    table: self,
                    app_id: app_id.to_string(),
                },
            )
        };
        let _ = tokio::time::timeout(wait, rx.wait_for(|revision| *revision != since)).await;
        self.snapshot(app_id)
    }
}

/// The table shared by the service and the routes.
pub type SharedTable = Arc<Table>;

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;

    pub(super) fn draft(app: &str, user: i64, lease: &str) -> Session {
        Session {
            id: new_id(),
            app_id: app.into(),
            package_id: format!("pkg-{app}"),
            user_id: user,
            lease_id: lease.into(),
            server_pid: 10,
            state: State::Starting,
            width: 1920,
            height: 1080,
            scale: 1.0,
            audio: true,
            locale: "en-US".into(),
            timezone: "UTC".into(),
            encoder_api: "software".into(),
            encoder_element: "x264enc".into(),
            device_key: "cpu".into(),
            device_label: "CPU".into(),
            browser_name: String::new(),
            browser_version: None,
            browser_uid: 0,
            stream_uid: 0,
            started_at: 0,
        }
    }

    pub(super) fn started() -> Started {
        Started {
            audio: true,
            browser_name: "Google Chrome".into(),
            browser_version: Some("158.0.8127.36".into()),
            browser_uid: 976,
            stream_uid: 972,
        }
    }

    fn run(table: &Table, app: &str, user: i64, lease: &str) -> Session {
        let reserved = table.reserve(draft(app, user, lease)).expect("place");
        table.activate(&reserved.id, started()).expect("activate")
    }

    #[test]
    fn ids_are_s_and_sixteen_hex_characters() {
        for _ in 0..50 {
            let id = new_id();
            assert_eq!(id.len(), 17, "{id}");
            assert!(id.starts_with('s'));
            assert!(id[1..]
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
            assert!(crate::terminal::SessionId::new(id).is_ok());
        }
    }

    #[test]
    fn limits_hold_per_account_per_server_and_per_lease() {
        let table = Table::new();
        let first = run(&table, "browser", 1, "l1");
        // One session per account and app; the answer names it.
        assert_eq!(
            table.reserve(draft("browser", 1, "l9")),
            Err(Conflict::Exists(first.id.clone()))
        );
        // Another app's session of the same account is another place.
        run(&table, "other", 1, "l2");
        // A lease serves one session.
        assert_eq!(
            table.reserve(draft("browser", 2, "l1")),
            Err(Conflict::LeaseInUse)
        );
        run(&table, "browser", 2, "l3");
        run(&table, "browser", 3, "l4");
        assert_eq!(table.held(), MAX_PER_SERVER);
        assert_eq!(
            table.reserve(draft("browser", 4, "l5")),
            Err(Conflict::TooMany)
        );
        // Ending one makes room.
        table.end_session(&first.id, EndReason::Stopped, None);
        assert!(table.reserve(draft("browser", 4, "l5")).is_ok());
    }

    #[test]
    fn two_starts_at_once_and_a_reservation_that_goes() {
        let table = Table::new();
        let a = table.reserve(draft("browser", 1, "l1")).unwrap();
        let b = table.reserve(draft("browser", 2, "l2")).unwrap();
        assert_eq!(
            table.reserve(draft("browser", 3, "l3")),
            Err(Conflict::Busy)
        );
        // A reservation counts against the limits but is no session.
        assert!(table.get(&a.id).is_none());
        assert!(table.running().is_empty());
        assert_eq!(table.held(), 2);
        assert!(table.snapshot("browser").sessions.is_empty());
        assert_eq!(table.revision(), 0, "nothing an app or page sees yet");
        table.abandon(&a.id);
        assert!(table.reserve(draft("browser", 3, "l3")).is_ok());
        // Abandoning a running session does nothing.
        let live = table.activate(&b.id, started()).unwrap();
        table.abandon(&live.id);
        assert!(table.get(&live.id).is_some());
    }

    #[test]
    fn ending_keeps_reservations_and_records_the_reason() {
        let table = Table::new();
        let live = run(&table, "browser", 1, "l1");
        let pending = table.reserve(draft("browser", 2, "l2")).unwrap();
        let ended = table.end_app("browser", EndReason::Revoked);
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0].id, live.id);
        assert!(table.knows(&pending.id), "the start checks again when done");
        let snapshot = table.snapshot("browser");
        assert_eq!(snapshot.ended.len(), 1);
        assert_eq!(snapshot.ended[0].reason, EndReason::Revoked);
        assert_eq!(snapshot.ended[0].session_id, live.id);
        assert_eq!(snapshot.ended[0].user_id, 1);
        // `exited` keeps its detail.
        let second = run(&table, "browser", 3, "l3");
        table.end_session(&second.id, EndReason::Exited, Some("sandbox"));
        let snapshot = table.snapshot("browser");
        assert_eq!(snapshot.ended[0].detail.as_deref(), Some("sandbox"));
        assert_eq!(snapshot.ended[0].reason.as_str(), "exited");
    }

    #[test]
    fn release_tells_ended_from_unknown_and_hides_other_apps() {
        let table = Table::new();
        let live = run(&table, "browser", 1, "l1");
        assert_eq!(table.release("other", &live.id), Release::Unknown);
        assert!(matches!(table.release("browser", &live.id), Release::Ended(s) if s.id == live.id));
        assert_eq!(
            table.release("browser", &live.id),
            Release::AlreadyEnded(EndReason::Stopped)
        );
        assert_eq!(table.release("other", &live.id), Release::Unknown);
        assert_eq!(
            table.release("browser", "s0000000000000000"),
            Release::Unknown
        );
        // Another reason reads back as it was.
        let again = run(&table, "browser", 1, "l2");
        table.end_server_changed("browser", None);
        assert_eq!(
            table.release("browser", &again.id),
            Release::AlreadyEnded(EndReason::ServerStopped)
        );
    }

    #[test]
    fn the_ended_list_keeps_ten_minutes_newest_first() {
        let now = Arc::new(AtomicI64::new(1_000));
        let clock = now.clone();
        let table = Table::with_clock(move || clock.load(Ordering::SeqCst));
        let a = run(&table, "browser", 1, "l1");
        table.end_session(&a.id, EndReason::Stopped, None);
        now.store(2_000, Ordering::SeqCst);
        let b = run(&table, "browser", 1, "l2");
        table.end_session(&b.id, EndReason::AccessLost, None);
        let ended = table.snapshot("browser").ended;
        assert_eq!(ended.len(), 2);
        assert_eq!(ended[0].session_id, b.id);
        now.store(1_000 + 10 * 60 * 1000 + 1, Ordering::SeqCst);
        let ended = table.snapshot("browser").ended;
        assert_eq!(ended.len(), 1, "the first one aged out");
        assert_eq!(ended[0].session_id, b.id);
    }

    #[test]
    fn ends_by_account_server_pid_and_device() {
        let table = Table::new();
        run(&table, "browser", 1, "l1");
        let mut other = draft("browser", 2, "l2");
        other.server_pid = 11;
        other.device_key = "0000:01:00.0".into();
        let other = table.reserve(other).unwrap();
        table.activate(&other.id, started()).unwrap();
        run(&table, "agent", 1, "l3");
        // Another pid or a stopped server.
        assert_eq!(table.end_server_changed("browser", Some(11)).len(), 1);
        assert_eq!(
            table
                .end_app_device("browser", "cpu", EndReason::Revoked)
                .len(),
            0
        );
        assert_eq!(
            table
                .end_app_device("browser", "0000:01:00.0", EndReason::Revoked)
                .len(),
            1
        );
        // One account, one app or all.
        run(&table, "browser", 1, "l4");
        assert_eq!(
            table
                .end_user(1, Some("agent"), EndReason::AccessLost)
                .len(),
            1
        );
        assert_eq!(table.end_user(1, None, EndReason::AccessLost).len(), 1);
        assert!(table.running().is_empty());
    }

    #[tokio::test]
    async fn waiters_wake_on_a_change_and_time_out_without() {
        let table = Arc::new(Table::new());
        let first = run(&table, "browser", 1, "l1");
        let revision = table.snapshot("browser").revision;
        assert_eq!(revision, 1);
        // Without `since`, or with another one, the answer is at once.
        let at_once = tokio::time::timeout(
            Duration::from_millis(200),
            table.changes("browser", Some(0), Duration::from_secs(30)),
        )
        .await
        .expect("answers at once");
        assert_eq!(at_once.revision, revision);
        // No change: the wait ends at its limit with the same revision.
        let waited = table
            .changes("browser", Some(revision), Duration::from_millis(60))
            .await;
        assert_eq!(waited.revision, revision);
        // A change wakes it, and only the app's own.
        let waiting = {
            let table = table.clone();
            tokio::spawn(async move {
                table
                    .changes("browser", Some(revision), Duration::from_secs(30))
                    .await
            })
        };
        let elsewhere = {
            let table = table.clone();
            tokio::spawn(async move {
                table
                    .changes("agent", Some(0), Duration::from_millis(150))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        table.end_session(&first.id, EndReason::EndedByAdmin, None);
        let woke = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("woke")
            .unwrap();
        assert_eq!(woke.revision, revision + 1);
        assert!(woke.sessions.is_empty());
        assert_eq!(woke.ended[0].reason, EndReason::EndedByAdmin);
        assert_eq!(elsewhere.await.unwrap().revision, 0);
    }

    #[tokio::test]
    async fn only_four_requests_wait_per_app() {
        let table = Arc::new(Table::new());
        run(&table, "browser", 1, "l1");
        let revision = table.snapshot("browser").revision;
        let mut waiting = Vec::new();
        for _ in 0..MAX_WAITERS {
            let table = table.clone();
            waiting.push(tokio::spawn(async move {
                table
                    .changes("browser", Some(revision), Duration::from_millis(400))
                    .await
            }));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let started = std::time::Instant::now();
        let fifth = table
            .changes("browser", Some(revision), Duration::from_secs(30))
            .await;
        assert!(
            started.elapsed() < Duration::from_millis(300),
            "answered at once"
        );
        assert_eq!(fifth.revision, revision);
        for task in waiting {
            task.await.unwrap();
        }
    }
}
