//! The lease table: video-encode leases that apps hold for one account's
//! work (see `docs/BROWSER-DESIGN.md` §17.5).
//!
//! The table lives in memory. A RAST restart restarts every package server,
//! so leases start fresh with them. Choosing a device and inserting the lease
//! happen under one mutex, so two requests never take the same last slot.
//! Per app the table keeps a revision, a list of the leases that ended in the
//! last ten minutes and a `tokio::sync::watch` that wakes the long-poll
//! `GET /v1/hardware/leases`.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::RngCore;
use tokio::sync::watch;

use super::{
    broker::{choose, Choice, DeviceView, Refusal, Request},
    video::{Api, Codec},
};
use crate::db::now_ms;

/// Leases one app holds at most.
pub const MAX_PER_APP: usize = 32;
/// Leases one app holds at most for one account.
pub const MAX_PER_ACCOUNT: usize = 2;
/// Requests per app that wait for a change; a further one answers at once.
pub const MAX_WAITERS: usize = 4;
/// How long an ended lease stays in the app's list.
pub const ENDED_KEEP: Duration = Duration::from_secs(10 * 60);
/// Entries the ended list keeps per app.
pub const ENDED_MAX: usize = 64;
/// The longest wait of one request.
pub const MAX_WAIT: Duration = Duration::from_secs(60);

/// What a lease is for. Only video encoding exists (`render` is reserved).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    VideoEncode,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::VideoEncode => "video-encode",
        }
    }
}

/// Why a lease ended; the app reads it from `GET /v1/hardware/leases`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    /// The app's own `DELETE`.
    Released,
    /// An administrator took the grant back.
    Revoked,
    EndedByAdmin,
    /// The account was deactivated, deleted or lost the app.
    AccessLost,
    /// The device left, became unavailable or confirms the codec no more.
    DeviceGone,
    /// The app's server stopped or restarted.
    ServerStopped,
    /// The browser session that held the lease ended (`docs/BROWSER-DESIGN.md`
    /// §18.2).
    SessionEnded,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            EndReason::Released => "released",
            EndReason::Revoked => "revoked",
            EndReason::EndedByAdmin => "ended-by-admin",
            EndReason::AccessLost => "access-lost",
            EndReason::DeviceGone => "device-gone",
            EndReason::ServerStopped => "server-stopped",
            EndReason::SessionEnded => "session-ended",
        }
    }
}

/// One lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    /// `hl_` and 22 base64url characters.
    pub id: String,
    pub app_id: String,
    pub package_id: String,
    /// The pid of the app's server when the lease started.
    pub server_pid: u32,
    pub user_id: i64,
    pub kind: Kind,
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub api: Api,
    pub element: String,
    /// The device's administrator key.
    pub device_key: String,
    /// The device's package-facing id.
    pub device_id: String,
    pub slots: u32,
    pub started_at: i64,
}

/// A lease that ended, as the app's list keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub lease_id: String,
    pub reason: EndReason,
    pub ended_at: i64,
}

/// The app asking for a lease.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Holder {
    pub app_id: String,
    pub package_id: String,
    pub server_pid: u32,
    pub user_id: i64,
}

/// Why a lease was not granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Denied {
    /// 32 leases for the app, or 2 for this account.
    TooMany,
    Refused(Refusal),
}

/// The answer to an app's `DELETE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Release {
    /// RAST ended it now.
    Ended(Lease),
    /// It ended in the last ten minutes, for this reason.
    AlreadyEnded(EndReason),
    /// Another app's lease reads the same as none.
    Unknown,
}

/// One app's view of its leases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub revision: u64,
    pub leases: Vec<Lease>,
    /// Newest first.
    pub ended: Vec<Ended>,
}

struct AppState {
    revision: u64,
    ended: VecDeque<(Ended, i64)>,
    changes: watch::Sender<u64>,
    waiters: usize,
}

impl AppState {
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
        self.ended.retain(|(_, at)| now - at < keep);
    }

    fn bump(&mut self) {
        self.revision += 1;
        self.changes.send_replace(self.revision);
    }
}

#[derive(Default)]
struct Inner {
    leases: BTreeMap<String, Lease>,
    apps: HashMap<String, AppState>,
    /// Counts every change in the table, for the administrators' page.
    revision: u64,
}

/// The table.
pub struct Leases {
    inner: Mutex<Inner>,
    all_changes: watch::Sender<u64>,
    clock: Box<dyn Fn() -> i64 + Send + Sync>,
}

impl Default for Leases {
    fn default() -> Self {
        Self::new()
    }
}

/// Counts one waiting request of an app; dropping it frees the place.
struct WaitGuard<'a> {
    leases: &'a Leases,
    app_id: String,
}

impl Drop for WaitGuard<'_> {
    fn drop(&mut self) {
        if let Some(app) = self.leases.lock().apps.get_mut(&self.app_id) {
            app.waiters = app.waiters.saturating_sub(1);
        }
    }
}

fn new_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    format!("hl_{}", URL_SAFE_NO_PAD.encode(bytes))
}

impl Leases {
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

    /// Leases a device: checks the limits, lets the broker choose among the
    /// views (built from the slots the table holds now) and inserts the
    /// lease, all under the table's one lock. `views` must not block.
    pub fn acquire(
        &self,
        holder: &Holder,
        request: &Request,
        max_sample_age: Duration,
        views: impl FnOnce(&BTreeMap<String, u32>) -> Vec<DeviceView>,
    ) -> Result<Lease, Denied> {
        let now = self.now();
        let mut inner = self.lock();
        let (mine, for_user) = inner
            .leases
            .values()
            .filter(|l| l.app_id == holder.app_id)
            .fold((0, 0), |(all, user), l| {
                (all + 1, user + usize::from(l.user_id == holder.user_id))
            });
        if mine >= MAX_PER_APP || for_user >= MAX_PER_ACCOUNT {
            return Err(Denied::TooMany);
        }
        let used = used_slots(&inner.leases);
        let devices = views(&used);
        let Choice {
            device_key,
            device_id,
            api,
            codec,
            element,
            slots,
        } = choose(request, &devices, max_sample_age).map_err(Denied::Refused)?;
        let lease = Lease {
            id: new_id(),
            app_id: holder.app_id.clone(),
            package_id: holder.package_id.clone(),
            server_pid: holder.server_pid,
            user_id: holder.user_id,
            kind: Kind::VideoEncode,
            codec,
            width: request.width,
            height: request.height,
            fps: request.fps,
            api,
            element,
            device_key,
            device_id,
            slots,
            started_at: now,
        };
        inner.leases.insert(lease.id.clone(), lease.clone());
        let app = inner
            .apps
            .entry(holder.app_id.clone())
            .or_insert_with(AppState::new);
        app.prune(now);
        app.bump();
        self.changed(&mut inner);
        Ok(lease)
    }

    fn changed(&self, inner: &mut Inner) {
        inner.revision += 1;
        self.all_changes.send_replace(inner.revision);
    }

    /// Slots the leases hold per device key.
    pub fn used(&self) -> BTreeMap<String, u32> {
        used_slots(&self.lock().leases)
    }

    /// Every lease, oldest id first.
    pub fn all(&self) -> Vec<Lease> {
        self.lock().leases.values().cloned().collect()
    }

    pub fn get(&self, id: &str) -> Option<Lease> {
        self.lock().leases.get(id).cloned()
    }

    /// How many leases an app holds.
    pub fn count_for_app(&self, app_id: &str) -> usize {
        self.lock()
            .leases
            .values()
            .filter(|l| l.app_id == app_id)
            .count()
    }

    /// The number of the table's changes, and a receiver that wakes on each
    /// (the administrators' events).
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.all_changes.subscribe()
    }

    pub fn revision(&self) -> u64 {
        self.lock().revision
    }

    /// Ends every lease `matches` selects and returns them. Each app's
    /// revision moves once.
    fn end_where(&self, reason: EndReason, matches: impl Fn(&Lease) -> bool) -> Vec<Lease> {
        let now = self.now();
        let mut inner = self.lock();
        let ids: Vec<String> = inner
            .leases
            .values()
            .filter(|l| matches(l))
            .map(|l| l.id.clone())
            .collect();
        let mut ended = Vec::new();
        for id in ids {
            if let Some(lease) = inner.leases.remove(&id) {
                ended.push(lease);
            }
        }
        let mut touched: Vec<&str> = ended.iter().map(|l| l.app_id.as_str()).collect();
        touched.dedup();
        for lease in &ended {
            let app = inner
                .apps
                .entry(lease.app_id.clone())
                .or_insert_with(AppState::new);
            app.ended.push_front((
                Ended {
                    lease_id: lease.id.clone(),
                    reason,
                    ended_at: now,
                },
                now,
            ));
        }
        let mut apps: Vec<String> = ended.iter().map(|l| l.app_id.clone()).collect();
        apps.sort();
        apps.dedup();
        for app_id in apps {
            if let Some(app) = inner.apps.get_mut(&app_id) {
                app.ended.truncate(ENDED_MAX);
                app.prune(now);
                app.bump();
            }
        }
        if !ended.is_empty() {
            self.changed(&mut inner);
        }
        ended
    }

    /// The app's own `DELETE`.
    pub fn release(&self, app_id: &str, lease_id: &str) -> Release {
        let held = self
            .lock()
            .leases
            .get(lease_id)
            .is_some_and(|l| l.app_id == app_id);
        if held {
            let mut ended = self.end_where(EndReason::Released, |l| {
                l.id == lease_id && l.app_id == app_id
            });
            if let Some(lease) = ended.pop() {
                return Release::Ended(lease);
            }
        }
        let now = self.now();
        let mut inner = self.lock();
        if let Some(app) = inner.apps.get_mut(app_id) {
            app.prune(now);
            if let Some((entry, _)) = app.ended.iter().find(|(e, _)| e.lease_id == lease_id) {
                return Release::AlreadyEnded(entry.reason);
            }
        }
        Release::Unknown
    }

    /// Why an app's lease ended, when it ended in the last ten minutes (the
    /// session table reads it to give its own end the same cause).
    pub fn ended_reason(&self, app_id: &str, lease_id: &str) -> Option<EndReason> {
        let now = self.now();
        let mut inner = self.lock();
        let app = inner.apps.get_mut(app_id)?;
        app.prune(now);
        app.ended
            .iter()
            .find(|(e, _)| e.lease_id == lease_id)
            .map(|(e, _)| e.reason)
    }

    /// Ends one lease by id (an administrator's `End`).
    pub fn end_lease(&self, lease_id: &str, reason: EndReason) -> Option<Lease> {
        self.end_where(reason, |l| l.id == lease_id).pop()
    }

    /// Ends an app's leases on one device (a grant taken back).
    pub fn end_app_device(&self, app_id: &str, device_key: &str, reason: EndReason) -> Vec<Lease> {
        self.end_where(reason, |l| l.app_id == app_id && l.device_key == device_key)
    }

    /// Ends every lease of an app (an uninstalled package, a removed app).
    pub fn end_app(&self, app_id: &str, reason: EndReason) -> Vec<Lease> {
        self.end_where(reason, |l| l.app_id == app_id)
    }

    /// Ends every lease on a device (it left or became unavailable).
    pub fn end_device(&self, device_key: &str, reason: EndReason) -> Vec<Lease> {
        self.end_where(reason, |l| l.device_key == device_key)
    }

    /// Ends the leases of an app on devices `keep` does not accept, for the
    /// sweep after an inventory read: a device that left, an unavailable one,
    /// or one that confirms the lease's codec no more.
    pub fn end_unserved(&self, reason: EndReason, keep: impl Fn(&Lease) -> bool) -> Vec<Lease> {
        self.end_where(reason, |l| !keep(l))
    }

    /// Ends one account's leases, for one app or for every app.
    pub fn end_user(&self, user_id: i64, app_id: Option<&str>, reason: EndReason) -> Vec<Lease> {
        self.end_where(reason, |l| {
            l.user_id == user_id && app_id.is_none_or(|a| l.app_id == a)
        })
    }

    /// Ends an app's leases that belong to another server process than
    /// `current_pid`, or all of them when the server is not running.
    pub fn end_server_changed(&self, app_id: &str, current_pid: Option<u32>) -> Vec<Lease> {
        self.end_where(EndReason::ServerStopped, |l| {
            l.app_id == app_id && Some(l.server_pid) != current_pid
        })
    }

    /// The accounts that hold leases of an app (for the access sweep).
    pub fn users_of(&self, app_id: &str) -> Vec<i64> {
        let mut users: Vec<i64> = self
            .lock()
            .leases
            .values()
            .filter(|l| l.app_id == app_id)
            .map(|l| l.user_id)
            .collect();
        users.sort_unstable();
        users.dedup();
        users
    }

    /// The app ids that hold leases.
    pub fn apps(&self) -> Vec<String> {
        let mut apps: Vec<String> = self
            .lock()
            .leases
            .values()
            .map(|l| l.app_id.clone())
            .collect();
        apps.sort();
        apps.dedup();
        apps
    }

    /// The app's leases, the ones that ended recently and the revision.
    pub fn snapshot(&self, app_id: &str) -> Snapshot {
        let now = self.now();
        let mut inner = self.lock();
        let leases: Vec<Lease> = inner
            .leases
            .values()
            .filter(|l| l.app_id == app_id)
            .cloned()
            .collect();
        match inner.apps.get_mut(app_id) {
            Some(app) => {
                app.prune(now);
                Snapshot {
                    revision: app.revision,
                    leases,
                    ended: app.ended.iter().map(|(e, _)| e.clone()).collect(),
                }
            }
            None => Snapshot {
                revision: 0,
                leases,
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
                .or_insert_with(AppState::new);
            if app.revision != since || app.waiters >= MAX_WAITERS {
                drop(inner);
                return self.snapshot(app_id);
            }
            app.waiters += 1;
            (
                app.changes.subscribe(),
                WaitGuard {
                    leases: self,
                    app_id: app_id.to_string(),
                },
            )
        };
        let _ = tokio::time::timeout(wait, rx.wait_for(|revision| *revision != since)).await;
        self.snapshot(app_id)
    }
}

/// The table shared by `Hardware` and the routes.
pub type SharedLeases = Arc<Leases>;

fn used_slots(leases: &BTreeMap<String, Lease>) -> BTreeMap<String, u32> {
    let mut used: BTreeMap<String, u32> = BTreeMap::new();
    for lease in leases.values() {
        let slot = used.entry(lease.device_key.clone()).or_insert(0);
        *slot = slot.saturating_add(lease.slots);
    }
    used
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;
    use crate::hardware::broker::{DeviceKind, Encoder};
    use crate::monitor::gpu::State;

    const AGE: Duration = Duration::from_secs(10);

    fn views(used: &BTreeMap<String, u32>) -> Vec<DeviceView> {
        let device = |key: &str, id: &str, kind, api, element: &str, slots| DeviceView {
            key: key.to_string(),
            id: id.to_string(),
            kind,
            vendor: None,
            label: id.to_string(),
            granted: true,
            available: true,
            state: (kind == DeviceKind::Gpu).then_some(State::Awake),
            encode: vec![Encoder {
                api,
                codec: Codec::H264,
                element: element.to_string(),
            }],
            slots,
            used: used.get(key).copied().unwrap_or(0),
            encoder_percent: None,
            sample_age: None,
        };
        vec![
            device(
                "0000:00:02.0",
                "gpu0",
                DeviceKind::Gpu,
                Api::Vaapi,
                "vah264enc",
                4,
            ),
            device("cpu", "cpu", DeviceKind::Cpu, Api::Software, "x264enc", 1),
        ]
    }

    fn request() -> Request {
        Request {
            codec: Codec::H264,
            width: 1920,
            height: 1080,
            fps: 60,
            software: true,
        }
    }

    fn holder(app: &str, user: i64) -> Holder {
        Holder {
            app_id: app.to_string(),
            package_id: format!("pkg-{app}"),
            server_pid: 100,
            user_id: user,
        }
    }

    fn take(table: &Leases, app: &str, user: i64) -> Result<Lease, Denied> {
        table.acquire(&holder(app, user), &request(), AGE, views)
    }

    #[test]
    fn ids_are_opaque_and_short() {
        let table = Leases::new();
        let lease = take(&table, "browser", 1).unwrap();
        assert!(lease.id.starts_with("hl_"));
        assert_eq!(lease.id.len(), 25);
        assert!(lease.id.len() <= 64);
        assert!(lease.id[3..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
        let other = take(&table, "browser", 2).unwrap();
        assert_ne!(lease.id, other.id);
        assert_eq!(lease.kind.as_str(), "video-encode");
    }

    #[test]
    fn two_apps_lease_at_once() {
        let table = Arc::new(Leases::new());
        // Each thread holds the table's lock while choosing, so the last
        // slots are never taken twice: 4 slots on the GPU, 1 on the CPU.
        let mut handles = Vec::new();
        for n in 0..8 {
            let table = table.clone();
            handles.push(std::thread::spawn(move || {
                let app = if n % 2 == 0 { "agent" } else { "browser" };
                take(&table, app, n)
            }));
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        let granted: Vec<&Lease> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert_eq!(granted.len(), 5, "{results:?}");
        let on = |key: &str| granted.iter().filter(|l| l.device_key == key).count();
        assert_eq!(on("0000:00:02.0"), 4);
        assert_eq!(on("cpu"), 1);
        assert!(results
            .iter()
            .filter_map(|r| r.as_ref().err())
            .all(|e| *e == Denied::Refused(Refusal::Full)));
        // Each app sees its own leases only.
        let mine = table.snapshot("agent").leases;
        assert!(mine.iter().all(|l| l.app_id == "agent"));
        assert_eq!(
            mine.len() + table.snapshot("browser").leases.len(),
            granted.len()
        );
        assert_eq!(table.used().values().sum::<u32>(), 5);
    }

    #[test]
    fn limits_per_app_and_account() {
        let table = Leases::new();
        let wide = |_: &BTreeMap<String, u32>| {
            let mut v = views(&BTreeMap::new());
            v[0].slots = 32;
            v
        };
        let get = |app: &str, user: i64| table.acquire(&holder(app, user), &request(), AGE, wide);
        // 2 per account.
        get("browser", 1).unwrap();
        get("browser", 1).unwrap();
        assert_eq!(get("browser", 1), Err(Denied::TooMany));
        // The same account may hold 2 in another app.
        get("agent", 1).unwrap();
        // 32 per app.
        for user in 2..17 {
            get("browser", user).unwrap();
            get("browser", user).unwrap();
        }
        assert_eq!(table.count_for_app("browser"), 32);
        assert_eq!(get("browser", 500), Err(Denied::TooMany));
        // Another app is not held back by it.
        assert!(get("agent", 2).is_ok());
    }

    #[test]
    fn release_frees_room() {
        let table = Leases::new();
        let mut leases = Vec::new();
        for user in 0..4 {
            leases.push(take(&table, "browser", user).unwrap());
        }
        // The fifth goes to the CPU, the sixth is refused.
        assert_eq!(take(&table, "browser", 4).unwrap().device_key, "cpu");
        assert_eq!(
            take(&table, "browser", 5),
            Err(Denied::Refused(Refusal::Full))
        );
        let first = leases.remove(0);
        // Another app's DELETE finds nothing.
        assert_eq!(table.release("agent", &first.id), Release::Unknown);
        assert_eq!(table.get(&first.id).as_ref(), Some(&first));
        assert_eq!(
            table.release("browser", &first.id),
            Release::Ended(first.clone())
        );
        // A second DELETE reads the reason.
        assert_eq!(
            table.release("browser", &first.id),
            Release::AlreadyEnded(EndReason::Released)
        );
        assert_eq!(table.release("browser", "hl_missing"), Release::Unknown);
        assert_eq!(table.used().get("0000:00:02.0"), Some(&3));
        let again = take(&table, "browser", 5).unwrap();
        assert_eq!(again.device_key, "0000:00:02.0");
    }

    #[test]
    fn revoking_ends_that_device_only() {
        let table = Leases::new();
        let on_gpu = take(&table, "browser", 1).unwrap();
        take(&table, "browser", 2).unwrap();
        take(&table, "agent", 3).unwrap();
        let on_cpu = table
            .acquire(&holder("browser", 4), &request(), AGE, |used| {
                let mut v = views(used);
                v[0].granted = false;
                v
            })
            .unwrap();
        assert_eq!(on_cpu.device_key, "cpu");
        let ended = table.end_app_device("browser", "cpu", EndReason::Revoked);
        assert_eq!(ended, vec![on_cpu.clone()]);
        // Its GPU leases and the other app's lease stay.
        assert_eq!(table.snapshot("browser").leases.len(), 2);
        assert!(table.get(&on_gpu.id).is_some());
        assert_eq!(table.snapshot("agent").leases.len(), 1);
        let snapshot = table.snapshot("browser");
        assert_eq!(snapshot.ended.len(), 1);
        assert_eq!(snapshot.ended[0].lease_id, on_cpu.id);
        assert_eq!(snapshot.ended[0].reason, EndReason::Revoked);
        // The other helpers.
        assert_eq!(
            table
                .end_device("0000:00:02.0", EndReason::DeviceGone)
                .len(),
            3
        );
        assert_eq!(table.all().len(), 0);
        assert_eq!(
            table.snapshot("agent").ended[0].reason,
            EndReason::DeviceGone
        );
    }

    #[test]
    fn accounts_and_admins_end_leases() {
        let table = Leases::new();
        let a = take(&table, "browser", 1).unwrap();
        let b = take(&table, "agent", 1).unwrap();
        let c = take(&table, "browser", 2).unwrap();
        assert_eq!(
            table.apps(),
            vec!["agent".to_string(), "browser".to_string()]
        );
        assert_eq!(table.users_of("browser"), vec![1, 2]);
        // One account in one app.
        let ended = table.end_user(1, Some("browser"), EndReason::AccessLost);
        assert_eq!(ended, vec![a]);
        assert!(table.get(&b.id).is_some());
        // One account everywhere.
        assert_eq!(table.end_user(1, None, EndReason::AccessLost), vec![b]);
        // An administrator's End.
        assert_eq!(
            table.end_lease(&c.id, EndReason::EndedByAdmin),
            Some(c.clone())
        );
        assert_eq!(table.end_lease(&c.id, EndReason::EndedByAdmin), None);
        assert_eq!(
            table.snapshot("browser").ended[0].reason,
            EndReason::EndedByAdmin
        );
        // The sweep ends what a device no longer serves.
        let d = take(&table, "browser", 3).unwrap();
        let swept = table.end_unserved(EndReason::DeviceGone, |l| l.device_key != "0000:00:02.0");
        assert_eq!(swept, vec![d]);
    }

    #[test]
    fn a_stopped_server_ends_its_leases() {
        let table = Leases::new();
        let old = take(&table, "browser", 1).unwrap();
        let mut restarted = holder("browser", 2);
        restarted.server_pid = 200;
        let new = table.acquire(&restarted, &request(), AGE, views).unwrap();
        let other = take(&table, "agent", 3).unwrap();
        // The same pid ends nothing.
        assert!(table.end_server_changed("browser", Some(100)).len() == 1);
        assert!(table.get(&old.id).is_some());
        assert!(table.get(&new.id).is_none());
        // The server stopped.
        let ended = table.end_server_changed("browser", None);
        assert_eq!(ended, vec![old.clone()]);
        assert_eq!(table.get(&other.id).as_ref(), Some(&other));
        let reasons: Vec<EndReason> = table
            .snapshot("browser")
            .ended
            .iter()
            .map(|e| e.reason)
            .collect();
        assert_eq!(reasons, vec![EndReason::ServerStopped; 2]);
        assert_eq!(table.end_app("agent", EndReason::ServerStopped).len(), 1);
    }

    #[test]
    fn ended_leases_are_kept_ten_minutes() {
        let clock = Arc::new(AtomicI64::new(1_000_000));
        let table = {
            let clock = clock.clone();
            Leases::with_clock(move || clock.load(Ordering::SeqCst))
        };
        let lease = take(&table, "browser", 1).unwrap();
        assert_eq!(lease.started_at, 1_000_000);
        clock.store(1_060_000, Ordering::SeqCst);
        table.release("browser", &lease.id);
        let snapshot = table.snapshot("browser");
        assert_eq!(snapshot.ended[0].ended_at, 1_060_000);
        // Nine minutes later it is still listed; at ten it is gone.
        clock.store(1_060_000 + 9 * 60_000, Ordering::SeqCst);
        assert_eq!(table.snapshot("browser").ended.len(), 1);
        assert_eq!(
            table.release("browser", &lease.id),
            Release::AlreadyEnded(EndReason::Released)
        );
        clock.store(1_060_000 + 10 * 60_000, Ordering::SeqCst);
        assert!(table.snapshot("browser").ended.is_empty());
        assert_eq!(table.release("browser", &lease.id), Release::Unknown);
    }

    #[test]
    fn the_ended_list_holds_64_newest_first() {
        let clock = Arc::new(AtomicI64::new(5_000));
        let table = {
            let clock = clock.clone();
            Leases::with_clock(move || clock.load(Ordering::SeqCst))
        };
        let mut ids = Vec::new();
        for n in 0..70 {
            clock.store(5_000 + n, Ordering::SeqCst);
            let lease = take(&table, "browser", 1).unwrap();
            ids.push(lease.id.clone());
            table.release("browser", &lease.id);
        }
        let ended = table.snapshot("browser").ended;
        assert_eq!(ended.len(), ENDED_MAX);
        assert_eq!(ended[0].lease_id, ids[69]);
        assert_eq!(ended[63].lease_id, ids[6]);
    }

    #[tokio::test]
    async fn a_change_wakes_a_waiter() {
        let table = Arc::new(Leases::new());
        let start = table.snapshot("browser");
        assert_eq!(start.revision, 0);
        // A different revision answers at once.
        let lease = take(&table, "browser", 1).unwrap();
        let now = table
            .changes("browser", Some(0), Duration::from_secs(30))
            .await;
        assert_eq!(now.revision, 1);
        assert_eq!(now.leases, vec![lease.clone()]);
        // With the current revision the request waits for a change.
        let waiter = {
            let table = table.clone();
            tokio::spawn(async move {
                table
                    .changes("browser", Some(1), Duration::from_secs(30))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());
        table.release("browser", &lease.id);
        let woken = tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(woken.revision, 2);
        assert_eq!(woken.ended[0].reason, EndReason::Released);
        // Another app's change leaves the waiter asleep until its wait ends.
        let quiet = table.changes("browser", Some(2), Duration::from_millis(100));
        take(&table, "agent", 9).unwrap();
        let answer = quiet.await;
        assert_eq!(answer.revision, 2);
        // `since` unset or `waitSecs` 0 answer at once.
        assert_eq!(table.changes("browser", None, MAX_WAIT).await.revision, 2);
        assert_eq!(
            table
                .changes("browser", Some(2), Duration::ZERO)
                .await
                .revision,
            2
        );
        // The table's own revision moves with every change.
        let mut all = table.subscribe();
        let before = table.revision();
        take(&table, "agent", 10).unwrap();
        all.changed().await.unwrap();
        assert_eq!(*all.borrow(), before + 1);
    }

    #[tokio::test]
    async fn waiters_are_bounded() {
        let table = Arc::new(Leases::new());
        let mut waiting = Vec::new();
        for _ in 0..MAX_WAITERS {
            let table = table.clone();
            waiting.push(tokio::spawn(async move {
                table
                    .changes("browser", Some(0), Duration::from_secs(30))
                    .await
            }));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(waiting.iter().all(|w| !w.is_finished()));
        // A fifth answers at once.
        let fifth = tokio::time::timeout(
            Duration::from_secs(2),
            table.changes("browser", Some(0), Duration::from_secs(30)),
        )
        .await
        .expect("the fifth request answers at once");
        assert_eq!(fifth.revision, 0);
        // A change releases all four, and the places are free again.
        take(&table, "browser", 1).unwrap();
        for w in waiting {
            let answer = tokio::time::timeout(Duration::from_secs(5), w)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(answer.revision, 1);
        }
        let again = table.clone();
        let sleeper = tokio::spawn(async move {
            again
                .changes("browser", Some(1), Duration::from_secs(30))
                .await
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!sleeper.is_finished());
        sleeper.abort();
    }
}
