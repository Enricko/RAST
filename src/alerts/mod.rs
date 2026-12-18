//! Server alerts: a message when a disk fills, CPU or memory stays high, or a
//! Docker container stops.
//!
//! An administrator sets the rules in Control Panel → Alerts ([`Settings`],
//! kept in the `settings` table under [`SETTINGS_KEY`], so no migration).
//! A background task ([`spawn`]) checks them every [`TICK`] against the
//! resource monitor's samples and `docker ps -a`; [`rules::Engine`] decides
//! which alerts start or end, and [`deliver`] tells administrators:
//!
//! * always: an in-app notification to every active administrator;
//! * when turned on: one email per check to the listed addresses, sent from
//!   an administrator's own address through RAST's Mail (so it needs a mail
//!   domain, and Mail's sending for addresses on other domains);
//! * when turned on: a JSON `POST` per alert to a webhook (Slack, Discord or
//!   anything that takes JSON).
//!
//! Each alert sends one message when it starts and one when it ends, and the
//! cooldown keeps an alert that comes and goes from sending again within
//! that time.

pub mod deliver;
pub mod rules;

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;

use crate::{
    db,
    error::{AppError, AppResult},
    events::EventScope,
    state::AppState,
};

pub use rules::{Active, Engine, Event, Kind, Memory, Observation};

/// Settings: the rules and where alerts go ([`Settings`], JSON).
pub const SETTINGS_KEY: &str = "alerts.settings";
/// Settings: the administrator whose address alert emails come from (the one
/// who last saved the alerts).
pub const SENDER_KEY: &str = "alerts.sender";
/// Settings: the rules' memory ([`Memory`], JSON), so a restart neither
/// repeats alerts nor forgets which containers were running.
pub const STATE_KEY: &str = "alerts.state";
/// The least time between two tests from Control Panel (each may email up
/// to [`MAX_RECIPIENTS`] addresses).
pub const TEST_INTERVAL: Duration = Duration::from_secs(10);
/// The realtime event Control Panel → Alerts follows (administrators only).
pub const EVENT: &str = "alerts.changed";

/// How often the rules are checked.
pub const TICK: Duration = Duration::from_secs(30);
/// No checks right after start: the first CPU sample means nothing yet, and
/// Docker may still be starting its containers.
pub const STARTUP_GRACE: Duration = Duration::from_secs(60);

pub const MAX_RECIPIENTS: usize = 10;
/// How many recent alert events the host API keeps for app packages
/// (`GET /v1/alerts`).
pub const MAX_LOGGED: usize = 200;
pub const MAX_IGNORED: usize = 100;
const MAX_URL: usize = 2048;

/// One "over N % for M minutes" rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Threshold {
    pub enabled: bool,
    /// Alert at this share in use, 10–99.
    pub percent: u8,
    /// …once it stayed there this long (0 = at once), 0–1440.
    pub minutes: u32,
}

impl Default for Threshold {
    fn default() -> Self {
        Self {
            enabled: true,
            percent: 90,
            minutes: 5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Containers {
    pub enabled: bool,
    /// How long a container may be down before it alerts (restarts and
    /// updates take a moment), 0–1440.
    pub minutes: u32,
    /// Container names that never alert.
    pub ignore: Vec<String>,
}

impl Default for Containers {
    fn default() -> Self {
        Self {
            enabled: true,
            minutes: 1,
            ignore: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Email {
    pub enabled: bool,
    /// `a@b.c` or `Name <a@b.c>`, up to [`MAX_RECIPIENTS`].
    pub to: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Webhook {
    pub enabled: bool,
    /// `http(s)://…`; a token in the address stays out of logs and audit.
    pub url: String,
}

/// Everything Control Panel → Alerts sets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// Every rule and every way of telling, at once.
    pub enabled: bool,
    pub cpu: Threshold,
    pub memory: Threshold,
    pub disk: Threshold,
    pub containers: Containers,
    /// After an alert was sent, the same alert is not sent again for this
    /// long (5–10080 minutes).
    pub cooldown_minutes: u32,
    /// Also say when an alert is over.
    pub notify_resolved: bool,
    pub email: Email,
    pub webhook: Webhook,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            cpu: Threshold::default(),
            memory: Threshold::default(),
            disk: Threshold {
                enabled: true,
                percent: 90,
                minutes: 0,
            },
            containers: Containers::default(),
            cooldown_minutes: 60,
            notify_resolved: true,
            email: Email::default(),
            webhook: Webhook::default(),
        }
    }
}

impl Settings {
    /// Check and tidy what an administrator sent.
    pub fn normalize(mut self) -> AppResult<Self> {
        for (name, rule, min_minutes) in [
            ("CPU", &mut self.cpu, 1),
            ("Memory", &mut self.memory, 1),
            ("Disk", &mut self.disk, 0),
        ] {
            if !(10..=99).contains(&rule.percent) {
                return Err(AppError::bad_request(format!(
                    "{name}: choose a percentage between 10 and 99"
                )));
            }
            if !(min_minutes..=1440).contains(&rule.minutes) {
                return Err(AppError::bad_request(format!(
                    "{name}: choose between {min_minutes} and 1440 minutes"
                )));
            }
        }
        if self.containers.minutes > 1440 {
            return Err(AppError::bad_request(
                "Containers: choose between 0 and 1440 minutes",
            ));
        }
        let mut ignore: Vec<String> = Vec::new();
        for name in &self.containers.ignore {
            let name = name.trim().trim_start_matches('/');
            if name.is_empty() || ignore.iter().any(|known| known == name) {
                continue;
            }
            if name.len() > 128
                || !name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
            {
                return Err(AppError::bad_request(format!(
                    "{name:?} is not a container name"
                )));
            }
            ignore.push(name.to_string());
        }
        if ignore.len() > MAX_IGNORED {
            return Err(AppError::bad_request(format!(
                "ignore {MAX_IGNORED} containers at most"
            )));
        }
        self.containers.ignore = ignore;
        if !(5..=10080).contains(&self.cooldown_minutes) {
            return Err(AppError::bad_request(
                "choose a cooldown between 5 minutes and 7 days (10080 minutes)",
            ));
        }

        let mut to: Vec<String> = Vec::new();
        for text in &self.email.to {
            let text = text.trim();
            if text.is_empty() {
                continue;
            }
            crate::mail::send::recipient(text)?;
            if !to.iter().any(|known| known.eq_ignore_ascii_case(text)) {
                to.push(text.to_string());
            }
        }
        if to.len() > MAX_RECIPIENTS {
            return Err(AppError::bad_request(format!(
                "send alerts to {MAX_RECIPIENTS} addresses at most"
            )));
        }
        if self.email.enabled && to.is_empty() {
            return Err(AppError::bad_request(
                "add an address for alert emails, or turn email off",
            ));
        }
        self.email.to = to;

        self.webhook.url = self.webhook.url.trim().to_string();
        if !self.webhook.url.is_empty() {
            check_webhook_url(&self.webhook.url)?;
        } else if self.webhook.enabled {
            return Err(AppError::bad_request(
                "enter the webhook's address, or turn the webhook off",
            ));
        }
        Ok(self)
    }

    /// A line for the activity log (no addresses or webhook URL: the URL
    /// often carries a token).
    pub fn summary(&self) -> String {
        if !self.enabled {
            return "alerts off".to_string();
        }
        let rule = |name: &str, on: bool| {
            if on {
                name.to_string()
            } else {
                format!("{name} off")
            }
        };
        format!(
            "{}, {}, {}, {}; email {}; webhook {}",
            rule("CPU", self.cpu.enabled),
            rule("memory", self.memory.enabled),
            rule("disks", self.disk.enabled),
            rule("containers", self.containers.enabled),
            if self.email.enabled {
                format!("on ({} address(es))", self.email.to.len())
            } else {
                "off".to_string()
            },
            if self.webhook.enabled { "on" } else { "off" },
        )
    }
}

/// `http://` or `https://`, a host, no spaces or user name.
fn check_webhook_url(url: &str) -> AppResult<()> {
    let bad = || AppError::bad_request("enter the webhook's whole address, starting with https://");
    if url.len() > MAX_URL || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad());
    }
    let uri: ureq::http::Uri = url.parse().map_err(|_| bad())?;
    match uri.scheme_str() {
        Some("https" | "http") => {}
        _ => return Err(bad()),
    }
    let authority = uri.authority().ok_or_else(bad)?;
    if authority.host().is_empty() || authority.as_str().contains('@') {
        return Err(bad());
    }
    Ok(())
}

/// The saved settings (the defaults until an administrator saves).
pub async fn load(pool: &SqlitePool) -> Settings {
    let Some(raw) = db::get_setting(pool, SETTINGS_KEY).await else {
        return Settings::default();
    };
    serde_json::from_str::<Settings>(&raw).unwrap_or_else(|error| {
        tracing::warn!(%error, "saved alert settings cannot be read; using the defaults");
        Settings::default()
    })
}

/// Save checked settings; `admin_id` becomes the sender of alert emails.
pub async fn save(state: &AppState, settings: &Settings, admin_id: i64) -> AppResult<()> {
    let raw = serde_json::to_string(settings).map_err(|e| AppError::internal(e.to_string()))?;
    db::set_setting(&state.db, SETTINGS_KEY, &raw).await?;
    db::set_setting(&state.db, SENDER_KEY, &admin_id.to_string()).await?;
    state.alerts.wake();
    changed(state);
    Ok(())
}

/// Tell open Control Panel windows that alerts changed.
pub fn changed(state: &AppState) {
    state
        .events
        .publish_scoped(EVENT, EventScope::Admin, json!({ "part": "alerts" }));
}

// ---------------------------------------------------------------------------
// Runtime
// ---------------------------------------------------------------------------

/// How a way of telling did the last time it was used.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub at: i64,
    pub ok: bool,
    pub detail: String,
}

/// An alert that started or ended, numbered for app packages that follow
/// them (`GET /v1/alerts`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Logged {
    pub seq: u64,
    pub key: String,
    pub kind: Kind,
    pub severity: &'static str,
    pub title: String,
    pub body: String,
    /// When it happened (ms).
    pub at: i64,
}

/// The recent alert events. `epoch` changes when RAST starts again (the
/// numbers start over then).
#[derive(Debug)]
struct EventLog {
    epoch: i64,
    last: u64,
    items: VecDeque<Logged>,
}

impl Default for EventLog {
    fn default() -> Self {
        Self {
            epoch: db::now_ms(),
            last: 0,
            items: VecDeque::new(),
        }
    }
}

/// What `GET /v1/alerts` answers: the events after a number.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Since {
    pub epoch: i64,
    /// The newest event's number (0 before the first).
    pub seq: u64,
    pub events: Vec<Logged>,
}

#[derive(Debug, Default)]
struct Shared {
    engine: Mutex<Engine>,
    log: Mutex<EventLog>,
    last_email: Mutex<Option<Outcome>>,
    last_webhook: Mutex<Option<Outcome>>,
    /// The memory as last saved, to save only what changed.
    saved: Mutex<Option<String>>,
    last_test: Mutex<Option<Instant>>,
    wake: tokio::sync::Notify,
}

/// The alerts' state in [`AppState`]: the rules' memory and how the last
/// messages went. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct Runtime {
    shared: Arc<Shared>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Runtime {
    /// Check again now (settings changed).
    pub fn wake(&self) {
        self.shared.wake.notify_one();
    }

    pub fn active(&self) -> Vec<Active> {
        lock(&self.shared.engine).active()
    }

    /// Keep `events` (real alerts, not tests) for app packages that follow
    /// them.
    pub fn record(&self, events: &[Event], at: i64) {
        let mut log = lock(&self.shared.log);
        for event in events.iter().filter(|e| e.kind != Kind::Test) {
            log.last += 1;
            let item = Logged {
                seq: log.last,
                key: event.key.clone(),
                kind: event.kind,
                severity: event.severity,
                title: event.title.clone(),
                body: event.body.clone(),
                at,
            };
            log.items.push_back(item);
            while log.items.len() > MAX_LOGGED {
                log.items.pop_front();
            }
        }
    }

    /// The events numbered after `after` (all that are kept without it).
    pub fn since(&self, after: Option<u64>) -> Since {
        let log = lock(&self.shared.log);
        let after = after.unwrap_or(0);
        Since {
            epoch: log.epoch,
            seq: log.last,
            events: log
                .items
                .iter()
                .filter(|item| item.seq > after)
                .cloned()
                .collect(),
        }
    }

    pub fn evaluate(&self, settings: &Settings, obs: &Observation) -> Vec<Event> {
        lock(&self.shared.engine).evaluate(settings, obs)
    }

    /// Carry on from the memory an earlier run saved.
    pub async fn restore(&self, pool: &SqlitePool) {
        let Some(raw) = db::get_setting(pool, STATE_KEY).await else {
            return;
        };
        match serde_json::from_str::<Memory>(&raw) {
            Ok(memory) => {
                lock(&self.shared.engine).restore(memory);
                *lock(&self.shared.saved) = Some(raw);
            }
            Err(error) => {
                tracing::warn!(%error, "saved alert state cannot be read; starting afresh")
            }
        }
    }

    /// Save the memory when it changed since the last save.
    pub async fn save(&self, pool: &SqlitePool) {
        let memory = lock(&self.shared.engine).memory();
        let Ok(raw) = serde_json::to_string(&memory) else {
            return;
        };
        if lock(&self.shared.saved).as_deref() == Some(raw.as_str()) {
            return;
        }
        match db::set_setting(pool, STATE_KEY, &raw).await {
            Ok(()) => *lock(&self.shared.saved) = Some(raw),
            Err(error) => tracing::warn!(%error, "alert state not saved"),
        }
    }

    /// Whether a test may run now (one per [`TEST_INTERVAL`]); counts it.
    pub fn take_test(&self) -> bool {
        let mut last = lock(&self.shared.last_test);
        if last.is_some_and(|at| at.elapsed() < TEST_INTERVAL) {
            return false;
        }
        *last = Some(Instant::now());
        true
    }

    pub fn note_email(&self, outcome: Outcome) {
        *lock(&self.shared.last_email) = Some(outcome);
    }

    pub fn note_webhook(&self, outcome: Outcome) {
        *lock(&self.shared.last_webhook) = Some(outcome);
    }

    pub fn last_email(&self) -> Option<Outcome> {
        lock(&self.shared.last_email).clone()
    }

    pub fn last_webhook(&self) -> Option<Outcome> {
        lock(&self.shared.last_webhook).clone()
    }
}

/// Start checking the rules (once, from `AppState::new`).
pub fn spawn(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = tokio::time::sleep(STARTUP_GRACE) => {}
            _ = state.events.shutdown_signal() => return,
        }
        state.alerts.restore(&state.db).await;
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = ticker.tick() => {}
                _ = state.alerts.shared.wake.notified() => {}
                _ = state.events.shutdown_signal() => return,
            }
            check(&state).await;
        }
    });
}

/// One check: look at the server, run the rules, tell about what changed.
pub async fn check(state: &AppState) -> Vec<Event> {
    let settings = load(&state.db).await;
    let obs = if settings.enabled {
        observe(state, &settings).await
    } else {
        Observation {
            now: db::now_ms(),
            ..Default::default()
        }
    };
    let before = state.alerts.active().len();
    let events = state.alerts.evaluate(&settings, &obs);
    state.alerts.record(&events, obs.now);
    if !events.is_empty() {
        deliver::deliver(state, &settings, &events, deliver::Audience::Admins).await;
    }
    if !events.is_empty() || before != state.alerts.active().len() {
        changed(state);
    }
    state.alerts.save(&state.db).await;
    events
}

/// What the rules look at: the monitor's samples since the last check and,
/// when the container rule is on, `docker ps -a`.
async fn observe(state: &AppState, settings: &Settings) -> Observation {
    let now = db::now_ms();
    let mut obs = Observation {
        now,
        ..Default::default()
    };
    if state.monitor.is_fresh() {
        let window = TICK.max(Duration::from_secs(state.monitor.interval_secs()));
        if let Some(average) = state.monitor.recent_average(window) {
            obs.cpu_percent = Some(average.cpu_percent);
            obs.memory = Some((average.mem_used, average.mem_total));
        }
        if let Some(snapshot) = state.monitor.latest() {
            obs.disks = Some(disks_from_snapshot(&snapshot));
        }
    }
    if settings.containers.enabled && state.docker.enabled {
        match state.docker.all_containers().await {
            Ok(list) => {
                obs.containers = Some(containers_from_ps(&list));
                obs.docker_down = Some(false);
            }
            // Its own alert after the container rule's minutes; the error
            // text is not logged (it may name sockets and paths).
            Err(_) => obs.docker_down = Some(true),
        }
    }
    obs
}

/// Disks from a monitor snapshot, without read-only ones (an ISO or a
/// squashfs is always "full").
pub fn disks_from_snapshot(snapshot: &Value) -> Vec<rules::Disk> {
    snapshot
        .get("disks")
        .and_then(Value::as_array)
        .map(|disks| {
            disks
                .iter()
                .filter(|d| !d.get("readOnly").and_then(Value::as_bool).unwrap_or(false))
                .filter_map(|d| {
                    Some(rules::Disk {
                        mount: d.get("mount")?.as_str()?.to_string(),
                        used: d.get("usedBytes")?.as_u64()?,
                        total: d.get("totalBytes")?.as_u64()?,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Containers from the worker's `ps-all` answer (`{"items": [...]}`).
pub fn containers_from_ps(list: &Value) -> Vec<rules::Container> {
    list.get("items")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let name = item.get("name")?.as_str()?.trim_start_matches('/');
                    if name.is_empty() {
                        return None;
                    }
                    let text = |key: &str| {
                        item.get(key)
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    };
                    Some(rules::Container {
                        name: name.to_string(),
                        state: text("state"),
                        status: text("status"),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_watch_everything_and_send_nowhere_yet() {
        let s = Settings::default();
        assert!(s.enabled);
        assert_eq!((s.cpu.percent, s.cpu.minutes), (90, 5));
        assert_eq!((s.memory.percent, s.memory.minutes), (90, 5));
        assert_eq!((s.disk.percent, s.disk.minutes), (90, 0));
        assert_eq!(s.containers.minutes, 1);
        assert_eq!(s.cooldown_minutes, 60);
        assert!(!s.email.enabled && !s.webhook.enabled);
        assert_eq!(s.clone().normalize().unwrap(), s);
    }

    #[test]
    fn partial_json_keeps_the_other_defaults() {
        let s: Settings = serde_json::from_str(r#"{"disk": {"percent": 80}}"#).unwrap();
        assert_eq!(s.disk.percent, 80);
        assert!(s.cpu.enabled);
        assert_eq!(s.cooldown_minutes, 60);
    }

    #[test]
    fn normalize_checks_ranges_addresses_and_urls() {
        let mut s = Settings::default();
        s.cpu.percent = 100;
        assert!(s.normalize().is_err());

        let mut s = Settings::default();
        s.memory.minutes = 0;
        assert!(
            s.normalize().is_err(),
            "CPU and memory need a minute at least"
        );

        let s = Settings {
            cooldown_minutes: 1,
            ..Settings::default()
        };
        assert!(s.normalize().is_err());

        let mut s = Settings::default();
        s.email.enabled = true;
        assert!(s.clone().normalize().is_err(), "email on needs an address");
        s.email.to = vec![
            " ops@example.test ".into(),
            "OPS@example.test".into(),
            "".into(),
        ];
        let s = s.normalize().unwrap();
        assert_eq!(s.email.to, vec!["ops@example.test"]);

        let mut s = Settings::default();
        s.email.to = vec!["not an address".into()];
        assert!(s.normalize().is_err());

        let mut s = Settings::default();
        s.email.to = (0..11).map(|i| format!("a{i}@example.test")).collect();
        assert!(s.normalize().is_err());

        for url in [
            "ftp://example.test/hook",
            "example.test/hook",
            "https://user:pw@example.test/hook",
            "https://exa mple.test/",
            "https:///nohost",
        ] {
            let mut s = Settings::default();
            s.webhook.url = url.into();
            assert!(s.normalize().is_err(), "{url}");
        }
        let mut s = Settings::default();
        s.webhook.enabled = true;
        assert!(
            s.clone().normalize().is_err(),
            "webhook on needs an address"
        );
        s.webhook.url = " https://hooks.example.test/services/T0/B0/x ".into();
        assert_eq!(
            s.normalize().unwrap().webhook.url,
            "https://hooks.example.test/services/T0/B0/x"
        );
        let mut s = Settings::default();
        s.webhook.url = "http://192.0.2.10:8080/alert".into();
        assert!(s.normalize().is_ok(), "a webhook on the local network");
    }

    #[test]
    fn normalize_tidies_the_ignore_list() {
        let mut s = Settings::default();
        s.containers.ignore = vec!["/batch".into(), "batch".into(), " web-1 ".into(), "".into()];
        assert_eq!(
            s.normalize().unwrap().containers.ignore,
            vec!["batch", "web-1"]
        );
        let mut s = Settings::default();
        s.containers.ignore = vec!["bad name".into()];
        assert!(s.normalize().is_err());
    }

    #[test]
    fn the_summary_leaves_addresses_and_urls_out() {
        let mut s = Settings::default();
        s.email.enabled = true;
        s.email.to = vec!["ops@example.test".into()];
        s.webhook.enabled = true;
        s.webhook.url = "https://hooks.example.test/secret-token".into();
        let summary = s.summary();
        assert_eq!(
            summary,
            "CPU, memory, disks, containers; email on (1 address(es)); webhook on"
        );
        assert!(!summary.contains("example.test"));
    }

    #[test]
    fn events_are_numbered_for_app_packages() {
        let runtime = Runtime::default();
        let start = runtime.since(None);
        assert_eq!((start.seq, start.events.len()), (0, 0));
        let event = |key: &str, kind: Kind| Event {
            key: key.into(),
            kind,
            severity: "error",
            title: format!("{key} title"),
            body: "body".into(),
            app: "monitor",
        };
        runtime.record(
            &[
                event("disk:/", Kind::Firing),
                event("test", Kind::Test),
                event("cpu", Kind::Firing),
            ],
            1_000,
        );
        let all = runtime.since(None);
        assert_eq!(all.seq, 2, "tests are not kept");
        assert_eq!(all.events[0].key, "disk:/");
        assert_eq!(all.events[1].seq, 2);
        assert_eq!(all.epoch, start.epoch);
        let after = runtime.since(Some(1));
        assert_eq!(after.events.len(), 1);
        assert_eq!(after.events[0].key, "cpu");
        assert!(runtime.since(Some(2)).events.is_empty());

        for n in 0..(MAX_LOGGED + 10) {
            runtime.record(&[event(&format!("c{n}"), Kind::Resolved)], 2_000);
        }
        let kept = runtime.since(None);
        assert_eq!(kept.events.len(), MAX_LOGGED);
        assert_eq!(kept.seq, (MAX_LOGGED + 12) as u64);
        assert_eq!(kept.events.last().unwrap().seq, kept.seq);
    }

    #[test]
    fn snapshots_and_docker_lists_become_observations() {
        let snapshot = json!({"disks": [
            {"mount": "/", "usedBytes": 50, "totalBytes": 100, "readOnly": false},
            {"mount": "/media/cd", "usedBytes": 100, "totalBytes": 100, "readOnly": true},
            {"mount": "/broken"}
        ]});
        let disks = disks_from_snapshot(&snapshot);
        assert_eq!(disks.len(), 1);
        assert_eq!(disks[0].mount, "/");
        assert!(disks_from_snapshot(&json!({"disks": null})).is_empty());

        let ps = json!({"items": [
            {"name": "web", "state": "running", "status": "Up 2 hours"},
            {"name": "", "state": "exited"},
            {"state": "exited"}
        ]});
        let containers = containers_from_ps(&ps);
        assert_eq!(containers.len(), 1);
        assert_eq!(containers[0].status, "Up 2 hours");
    }
}
