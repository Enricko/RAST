//! What ties the session table to the rest of RAST (see
//! `docs/BROWSER-DESIGN.md` §18.2, §18.3 and §18.7): starting and stopping
//! sessions through the root helper, the status poll that notices units that
//! ended and why, the coupling with leases and grants, the activity-log
//! entries and the `hardware.sessions` event.
//!
//! Sessions live in RAST's memory, like leases. A session holds one
//! `video-encode` lease: ending the session ends the lease with the reason
//! `session-ended`, and every end of the lease (the app's own release, a grant
//! taken back, an administrator, a device that left, an account that lost the
//! app, a server that stopped) ends the session with the matching reason.
//! The coupling needs no call from the code that ends a lease: [`spawn`]'s
//! task compares each running session with the lease table whenever it
//! changes ([`Sessions::sync_leases`]).
//!
//! The idle stop (30 minutes after the last window left, §18.16 #8) is the
//! package's constant in phase 4, so nothing here ends a session for idling.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use serde_json::{json, Value};
use sqlx::SqlitePool;

use super::{
    chrome::{self, Scale},
    new_id, Conflict, EndReason, Ended, Release, Session, SharedTable, Snapshot, Started, State,
    Table, MAX_PER_ACCOUNT, MAX_PER_SERVER,
};
use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    error::AppError,
    events::{EventBus, EventScope},
    hardware::{
        grants,
        leases::{EndReason as LeaseEnd, Lease, SharedLeases},
        video::Api,
        Hardware,
    },
    terminal::{
        AccountId, AppId, EncoderApi, EncoderDevice, EncoderElement, Executable, Locale, PackageId,
        SessionAction, SessionEncoder, SessionId, SessionKind, SessionScale, TerminalClient,
        TerminalError, Timezone, UserStamp, VersionText, SESSION_VERSION,
    },
};

/// Published to administrators when a session starts or ends; at most one
/// per second.
pub const SESSIONS_EVENT: &str = "hardware.sessions";
/// The folder of an app's sessions on the runtime filesystem; the helper's
/// own constant (`terminal::sessions::RUN_DIR`).
pub const RUN_DIR: &str = "/run/rast-sessions";
/// A start needs this much `MemAvailable`: 3 GiB.
pub const MIN_AVAILABLE: u64 = 3 << 30;
/// What a busy answer tells the app to wait.
pub const RETRY_AFTER_SECS: u64 = 2;
/// The scales a session takes.
pub const SCALES: [f64; 4] = [1.0, 1.25, 1.5, 2.0];
/// The default locale.
pub const DEFAULT_LOCALE: &str = "en-US";
/// The least time between two `hardware.sessions` events.
const PUBLISH_EVERY: Duration = Duration::from_secs(1);
/// The helper is asked for its units' state this often while sessions run.
#[cfg(not(test))]
const POLL: Duration = Duration::from_secs(10);
#[cfg(test)]
const POLL: Duration = Duration::from_millis(50);
/// The helper's requirements are asked again after this long.
const REQUIREMENTS_TTL: Duration = Duration::from_secs(10);
/// A refusal is written to the activity log once per app, account and code
/// in this many milliseconds.
const REFUSAL_WINDOW_MS: i64 = 60_000;
/// The refusal memory keeps at most this many entries.
const REFUSALS_MAX: usize = 1024;
/// The reasons the browser program leaves for an `exited` end.
const EXIT_DETAILS: [&str; 5] = ["sandbox", "uplink", "display", "crashed", "profile-changed"];
/// The `exited` detail of a session whose rules for the host's addresses
/// were not applied (the list was unreadable, odd, or the update failed).
pub const DETAIL_ADDRESSES: &str = "addresses";
/// The `exited` detail of a session that used too much disk.
pub const DETAIL_DISK: &str = "disk";
/// The `exited` detail of sessions the helper could not be asked about for
/// [`HELPER_FAILS`] looks in a row: its disk and address checks are blind,
/// so the sessions end (fail closed).
pub const DETAIL_HELPER: &str = "helper";
/// Status calls that fail in a row, with sessions running, before they end.
const HELPER_FAILS: u32 = 3;
/// A session's downloads may take this much disk: 4 GiB (§18.3). The
/// package's own cap of the same size comes with gate B.
pub const MAX_DOWNLOADS_BYTES: u64 = 4 << 30;
/// An account's profile may take this much disk: 8 GiB.
pub const MAX_PROFILE_BYTES: u64 = crate::terminal::sessions::PROFILE_LIMIT;
/// The data file system's free space may not fall below this much: 2 GiB…
pub const MIN_FREE_BYTES: u64 = crate::terminal::sessions::FREE_FLOOR_BYTES;
/// …or this share of its size (2 %), whichever is larger.
pub const MIN_FREE_PERCENT: u64 = crate::terminal::sessions::FREE_FLOOR_PERCENT;
/// With no session, the helper is asked for its status at most this often
/// (to stop what RAST does not hold).
#[cfg(not(test))]
const IDLE_STATUS_EVERY: Duration = Duration::from_secs(60);
#[cfg(test)]
const IDLE_STATUS_EVERY: Duration = Duration::from_millis(400);

/// Why a request was refused: the status, the code and the body of §18.3.
#[derive(Debug, Clone, PartialEq)]
pub struct Refused {
    pub code: &'static str,
    pub status: StatusCode,
    pub message: String,
    /// `session_exists`: the session the account has.
    pub session_id: Option<String>,
    /// `busy`.
    pub retry_after_secs: Option<u64>,
    /// `not_ready`: the requirements as `GET /v1/sessions` lists them.
    pub requirements: Option<Box<Value>>,
    /// `start_failed`: the helper's code.
    pub detail: Option<String>,
}

impl Refused {
    fn new(code: &'static str, status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            code,
            status,
            message: message.into(),
            session_id: None,
            retry_after_secs: None,
            requirements: None,
            detail: None,
        }
    }

    fn bad(message: impl Into<String>) -> Self {
        Self::new("bad_request", StatusCode::BAD_REQUEST, message)
    }

    fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, StatusCode::CONFLICT, message)
    }

    fn unavailable(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, StatusCode::SERVICE_UNAVAILABLE, message)
    }

    fn internal(error: &AppError) -> Self {
        tracing::warn!(%error, "a session request failed");
        Self::new(
            "internal_error",
            StatusCode::INTERNAL_SERVER_ERROR,
            "RAST could not read its settings",
        )
    }

    /// `{"error": {"code", "message", …}}`.
    pub fn body(&self) -> Value {
        let mut error = json!({ "code": self.code, "message": self.message });
        if let Some(id) = &self.session_id {
            error["sessionId"] = json!(id);
        }
        if let Some(secs) = self.retry_after_secs {
            error["retryAfterSecs"] = json!(secs);
        }
        if let Some(requirements) = &self.requirements {
            error["requirements"] = (**requirements).clone();
        }
        if let Some(detail) = &self.detail {
            error["detail"] = json!(detail);
        }
        json!({ "error": error })
    }
}

/// The app that asks, as the route knows it.
#[derive(Debug, Clone)]
pub struct AppRef {
    pub app_id: String,
    pub package_id: String,
    /// The installed version the app's server runs.
    pub version: String,
    /// `app.server.sessions.stream`, relative to the version folder.
    pub stream: String,
    /// The pid of the app's server; `None` while it does not run.
    pub server_pid: Option<u32>,
}

/// `POST /v1/sessions`, after the route checked who asks (the account is
/// active and may open the app) and the shape of the body.
#[derive(Debug, Clone)]
pub struct StartRequest {
    pub app: AppRef,
    pub user_id: i64,
    pub lease_id: String,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub audio: bool,
    pub locale: Option<String>,
    pub timezone: Option<String>,
}

/// What the helper offers, as the status says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Helper {
    Ok,
    /// Running, but older than `session` 1.
    Old,
    Off,
}

impl Helper {
    pub fn as_str(self) -> &'static str {
        match self {
            Helper::Ok => "ok",
            Helper::Old => "old",
            Helper::Off => "off",
        }
    }
}

/// The requirements of a start: the helper, and what its status said.
#[derive(Debug, Clone, PartialEq)]
pub struct Requirements {
    pub helper: Helper,
    /// `ready` of §18.3: everything but sound is in place.
    pub ready: bool,
    /// The §18.3 `requirements` object.
    pub json: Value,
}

struct Cached {
    at: Instant,
    helper: Helper,
    /// The helper's own `requirements`, when it answered.
    status: Option<Value>,
}

fn missing(need: Option<&str>, message: &str) -> Value {
    let mut row = json!({ "state": "missing", "message": message });
    if let Some(need) = need {
        row["need"] = json!(need);
    }
    row
}

/// The §18.3 requirements from what the helper said (`status` is its
/// `requirements` object) and whether the probe found no GStreamer.
pub fn build_requirements(
    helper: Helper,
    status: Option<&Value>,
    media_missing: bool,
) -> Requirements {
    let unknown = || json!({ "state": "unknown" });
    let Some(status) = status.filter(|_| helper == Helper::Ok) else {
        return Requirements {
            helper,
            ready: false,
            json: json!({
                "ready": false,
                "helper": helper.as_str(),
                "browser": unknown(),
                "network": unknown(),
                "display": unknown(),
                "media": unknown(),
                "audio": unknown(),
                "users": unknown(),
            }),
        };
    };
    let state_ok = |key: &str| status[key]["state"] == "ok";
    let browser = if state_ok("browser") {
        json!({
            "state": "ok",
            "name": status["browser"]["name"],
            "version": status["browser"]["version"],
        })
    } else {
        missing(
            Some("chromium"),
            "An administrator installs Chromium or Google Chrome in Control Panel → Hardware",
        )
    };
    let network = if !state_ok("pasta") {
        missing(
            Some("pasta"),
            "An administrator installs pasta in Control Panel → Hardware",
        )
    } else if !state_ok("nft") {
        missing(
            Some("nftables"),
            "An administrator installs nftables in Control Panel → Hardware",
        )
    } else if !state_ok("ip") {
        missing(None, "An administrator installs iproute2 on the server")
    } else {
        json!({ "state": "ok" })
    };
    let display = if state_ok("xvfb") {
        json!({ "state": "ok" })
    } else {
        missing(
            Some("xvfb"),
            "An administrator installs Xvfb in Control Panel → Hardware",
        )
    };
    // `env` starts the stream program. A helper from before it reported
    // `env` has no such key: only a `missing` one counts.
    let media = if media_missing {
        missing(
            Some("gst-base"),
            "An administrator installs GStreamer in Control Panel → Hardware",
        )
    } else if status["env"]["state"] == "missing" {
        missing(
            None,
            "An administrator installs coreutils (env) on the server",
        )
    } else {
        json!({ "state": "ok" })
    };
    let audio = if state_ok("pulseaudio") {
        json!({ "state": "ok" })
    } else {
        missing(
            Some("pulseaudio"),
            "Sessions run without sound until an administrator installs PulseAudio in Control Panel → Hardware",
        )
    };
    // Not part of `ready`: too few free system user ids only stop a browser
    // user nobody has had yet (the helper refuses with `no_system_uids`).
    let users = if status["systemUids"]["state"] == "missing" {
        missing(
            None,
            "Too few system user ids are free for a new browser user: an administrator frees some on the server",
        )
    } else {
        json!({ "state": "ok" })
    };
    let ready = [&browser, &network, &display, &media]
        .into_iter()
        .all(|r| r["state"] == "ok");
    Requirements {
        helper,
        ready,
        json: json!({
            "ready": ready,
            "helper": "ok",
            "browser": browser,
            "network": network,
            "display": display,
            "media": media,
            "audio": audio,
            "users": users,
        }),
    }
}

/// `MemAvailable` of a `/proc/meminfo` text, in bytes.
pub fn mem_available(meminfo: &str) -> Option<u64> {
    let line = meminfo
        .lines()
        .find_map(|l| l.strip_prefix("MemAvailable:"))?;
    let kib: u64 = line.trim().strip_suffix("kB")?.trim().parse().ok()?;
    kib.checked_mul(1024)
}

/// "Google Chrome 158".
pub fn browser_text(name: &str, version: Option<&str>) -> String {
    match version
        .and_then(|v| v.split('.').next())
        .filter(|v| !v.is_empty())
    {
        Some(major) => format!("{name} {major}"),
        None => name.to_string(),
    }
}

/// `1`, `1.25`, `1.5`, `2`.
fn scale_json(scale: f64) -> Value {
    if scale.fract() == 0.0 {
        json!(scale as u32)
    } else {
        json!(scale)
    }
}

/// The reason a session takes from the lease's end.
fn from_lease(reason: LeaseEnd) -> EndReason {
    match reason {
        LeaseEnd::Revoked => EndReason::Revoked,
        LeaseEnd::EndedByAdmin => EndReason::EndedByAdmin,
        LeaseEnd::AccessLost => EndReason::AccessLost,
        LeaseEnd::DeviceGone => EndReason::DeviceGone,
        LeaseEnd::ServerStopped => EndReason::ServerStopped,
        // The app let the lease go, or the session's own end ended it.
        LeaseEnd::Released | LeaseEnd::SessionEnded => EndReason::Stopped,
    }
}

fn encoder_of(lease: &Lease) -> Option<(EncoderApi, EncoderElement)> {
    let api = match lease.api {
        Api::Nvenc => EncoderApi::Nvenc,
        Api::Vaapi => EncoderApi::Vaapi,
        Api::Software => EncoderApi::Software,
        Api::V4l2 => return None,
    };
    let element = match lease.element.as_str() {
        "nvh264enc" => EncoderElement::Nvh264enc,
        "vah264enc" => EncoderElement::Vah264enc,
        "x264enc" => EncoderElement::X264enc,
        "openh264enc" => EncoderElement::Openh264enc,
        _ => return None,
    };
    api.allows(element).then_some((api, element))
}

/// "12 min"; the lease service's text.
fn duration_text(millis: i64) -> String {
    crate::hardware::lease_service::duration_text(millis)
}

/// A reservation that goes when the start does not finish.
struct Reservation<'a> {
    table: &'a Table,
    id: String,
    armed: bool,
}

impl Reservation<'_> {
    fn keep(mut self) {
        self.armed = false;
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.table.abandon(&self.id);
        }
    }
}

/// The session service. Held in `AppState`; [`spawn`] starts its task.
pub struct Sessions {
    table: SharedTable,
    leases: SharedLeases,
    db: SqlitePool,
    events: EventBus,
    hardware: Arc<Hardware>,
    /// The helper to ask; the configured socket when `None`.
    client: Mutex<Option<TerminalClient>>,
    /// RAST's data folder (`<data_dir>/apps/<app>/sessions/<id>`).
    data_dir: PathBuf,
    /// `/`, or a fixture root: `proc/meminfo`, `etc/timezone`,
    /// `usr/share/zoneinfo`.
    root: PathBuf,
    refusals: Mutex<HashMap<(String, i64, &'static str), i64>>,
    requirements: Mutex<Option<Cached>>,
    /// Free memory a test states instead of `proc/meminfo`.
    memory_for_tests: Mutex<Option<u64>>,
    /// When the helper was last asked for its status with no session
    /// running.
    idle_status_at: Mutex<Option<Instant>>,
    /// Status calls that failed in a row while sessions ran.
    status_failures: AtomicU32,
}

impl Sessions {
    pub fn new(
        db: SqlitePool,
        events: EventBus,
        hardware: Arc<Hardware>,
        data_dir: PathBuf,
    ) -> Arc<Self> {
        Self::build(db, events, hardware, data_dir, PathBuf::from("/"), None)
    }

    /// A service that reads `root` instead of `/` and asks `client` (tests).
    pub fn build(
        db: SqlitePool,
        events: EventBus,
        hardware: Arc<Hardware>,
        data_dir: PathBuf,
        root: PathBuf,
        client: Option<TerminalClient>,
    ) -> Arc<Self> {
        let leases = hardware.leases().clone();
        let this = Arc::new(Self {
            table: Arc::new(Table::new()),
            leases,
            db,
            events,
            hardware: hardware.clone(),
            client: Mutex::new(client),
            data_dir,
            root,
            refusals: Mutex::new(HashMap::new()),
            requirements: Mutex::new(None),
            memory_for_tests: Mutex::new(None),
            idle_status_at: Mutex::new(None),
            status_failures: AtomicU32::new(0),
        });
        hardware.attach_sessions(&this);
        this
    }

    /// The session table.
    pub fn table(&self) -> &SharedTable {
        &self.table
    }

    fn client(&self) -> TerminalClient {
        self.client
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default()
    }

    /// Makes later helper requests go to `client` (tests that start a whole
    /// server and answer as the root helper).
    #[doc(hidden)]
    pub fn set_client_for_tests(&self, client: TerminalClient) {
        *self.client.lock().unwrap_or_else(|e| e.into_inner()) = Some(client);
        *self.requirements.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// States the free memory a start sees (tests that run on machines of any
    /// size); `None` reads `proc/meminfo` again.
    #[doc(hidden)]
    pub fn set_memory_for_tests(&self, bytes: Option<u64>) {
        *self
            .memory_for_tests
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(bytes).flatten();
    }

    /// Puts a running session in the table without the helper (tests of code
    /// that reacts to sessions).
    #[doc(hidden)]
    pub fn seed_for_tests(&self, lease: &Lease, package_id: &str) -> Session {
        let draft = Session {
            id: new_id(),
            app_id: lease.app_id.clone(),
            package_id: package_id.to_string(),
            user_id: lease.user_id,
            lease_id: lease.id.clone(),
            server_pid: lease.server_pid,
            state: State::Starting,
            width: lease.width,
            height: lease.height,
            scale: 1.0,
            audio: false,
            locale: DEFAULT_LOCALE.to_string(),
            timezone: "UTC".to_string(),
            encoder_api: lease.api.as_str().to_string(),
            encoder_element: lease.element.clone(),
            device_key: lease.device_key.clone(),
            device_label: "CPU".to_string(),
            browser_name: String::new(),
            browser_version: None,
            browser_uid: 0,
            stream_uid: 0,
            started_at: crate::db::now_ms(),
        };
        let reserved = self.table.reserve(draft).expect("a place");
        self.table
            .activate(
                &reserved.id,
                Started {
                    audio: false,
                    browser_name: "Chromium".to_string(),
                    browser_version: None,
                    browser_uid: 976,
                    stream_uid: 972,
                },
            )
            .expect("running")
    }

    // ------------------------------------------------------ requirements

    /// The helper's level and its requirements. Cached for 10 s; a start asks
    /// again (`fresh`).
    pub async fn requirements(&self, fresh: bool) -> Requirements {
        let cached = {
            let cache = self.requirements.lock().unwrap_or_else(|e| e.into_inner());
            cache
                .as_ref()
                .filter(|c| !fresh && c.at.elapsed() < REQUIREMENTS_TTL)
                .map(|c| (c.helper, c.status.clone()))
        };
        let (helper, status) = match cached {
            Some(found) => found,
            None => self.ask_helper().await,
        };
        build_requirements(helper, status.as_ref(), self.hardware.gstreamer_missing())
    }

    /// Drops the cached helper answer: the next [`Self::requirements`] asks
    /// again (after an install on Control Panel → Hardware).
    pub fn forget_requirements(&self) {
        *self.requirements.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    async fn ask_helper(&self) -> (Helper, Option<Value>) {
        let client = self.client();
        let helper = match client.status().await {
            Err(_) => Helper::Off,
            Ok(status)
                if status["session"]
                    .as_u64()
                    .is_some_and(|v| v >= u64::from(SESSION_VERSION)) =>
            {
                Helper::Ok
            }
            Ok(_) => Helper::Old,
        };
        let mut status = None;
        let mut helper = helper;
        if helper == Helper::Ok {
            match client.browser_session(SessionAction::Status {}).await {
                Ok(answer) => status = Some(answer["requirements"].clone()),
                Err(_) => helper = Helper::Off,
            }
        }
        self.remember(helper, status.clone());
        (helper, status)
    }

    fn remember(&self, helper: Helper, status: Option<Value>) {
        *self.requirements.lock().unwrap_or_else(|e| e.into_inner()) = Some(Cached {
            at: Instant::now(),
            helper,
            status,
        });
    }

    fn available_memory(&self) -> Option<u64> {
        if let Some(bytes) = *self
            .memory_for_tests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            return Some(bytes);
        }
        let text = std::fs::read_to_string(self.root.join("proc/meminfo")).ok()?;
        mem_available(&text)
    }

    /// The server's time zone name: `etc/timezone`, or the folder the
    /// `etc/localtime` link points into; `UTC` when neither says.
    fn server_timezone(&self) -> String {
        let known = |name: &str| {
            Timezone::new(name).is_ok() && self.root.join("usr/share/zoneinfo").join(name).is_file()
        };
        if let Ok(text) = std::fs::read_to_string(self.root.join("etc/timezone")) {
            let name = text.trim();
            if known(name) {
                return name.to_string();
            }
        }
        if let Ok(target) = std::fs::read_link(self.root.join("etc/localtime")) {
            let text = target.to_string_lossy().to_string();
            if let Some((_, name)) = text.split_once("zoneinfo/") {
                if known(name) {
                    return name.to_string();
                }
            }
        }
        "UTC".to_string()
    }

    // ------------------------------------------------------------- start

    /// `POST /v1/sessions`: checks the grant, the lease and the limits, asks
    /// the helper to start the units, and writes the start to the activity
    /// log. A refusal leaves nothing behind and is logged once a minute per
    /// app, account and code.
    pub async fn start(&self, request: StartRequest) -> Result<Session, Refused> {
        match self.start_inner(&request).await {
            Ok(session) => Ok(session),
            Err(refused) => {
                self.audit_refusal(&request.app.app_id, request.user_id, refused.code)
                    .await;
                Err(refused)
            }
        }
    }

    async fn start_inner(&self, request: &StartRequest) -> Result<Session, Refused> {
        let app = &request.app;
        // The body's fields.
        if !request.width.is_multiple_of(2)
            || !(chrome::MIN_WIDTH..=chrome::MAX_WIDTH).contains(&request.width)
        {
            return Err(Refused::bad("width is an even number from 320 to 3840"));
        }
        if !request.height.is_multiple_of(2)
            || !(chrome::MIN_HEIGHT..=chrome::MAX_HEIGHT).contains(&request.height)
        {
            return Err(Refused::bad("height is an even number from 240 to 2160"));
        }
        let scale = Scale::from_f64(request.scale)
            .ok_or_else(|| Refused::bad("scale is 1, 1.25, 1.5 or 2"))?;
        let locale = request
            .locale
            .clone()
            .unwrap_or_else(|| DEFAULT_LOCALE.to_string());
        if !chrome::valid_locale(&locale) {
            return Err(Refused::bad("locale is like en or en-US"));
        }
        let timezone = match &request.timezone {
            Some(name) => {
                let found = Timezone::new(name.as_str()).is_ok()
                    && self.root.join("usr/share/zoneinfo").join(name).is_file();
                if !found {
                    return Err(Refused::bad("timezone is not a name this server knows"));
                }
                name.clone()
            }
            None => self.server_timezone(),
        };
        // The grant.
        match grants::sessions_allowed(&self.db, &app.app_id, &app.package_id).await {
            Ok(true) => {}
            Ok(false) => {
                return Err(Refused::new(
                    "not_granted",
                    StatusCode::FORBIDDEN,
                    "an administrator allows browser sessions in Control Panel → Hardware",
                ))
            }
            Err(error) => return Err(Refused::internal(&error)),
        }
        let server_pid = app
            .server_pid
            .filter(|pid| *pid > 0)
            .ok_or_else(|| Refused::unavailable("unavailable", "the app's server is starting"))?;
        // The lease.
        let lease = self
            .leases
            .get(&request.lease_id)
            .filter(|l| l.app_id == app.app_id)
            .ok_or_else(|| {
                Refused::new(
                    "unknown_lease",
                    StatusCode::NOT_FOUND,
                    "this app holds no running lease with that id",
                )
            })?;
        if lease.user_id != request.user_id
            || lease.server_pid != server_pid
            || lease.width < request.width
            || lease.height < request.height
        {
            return Err(Refused::conflict(
                "lease_mismatch",
                "the lease belongs to another account or server process, or is smaller than the session",
            ));
        }
        let Some((encoder_api, encoder_element)) = encoder_of(&lease) else {
            return Err(Refused::conflict(
                "lease_unsupported",
                "sessions cannot use this lease's encoder yet",
            ));
        };
        let Ok(account) = u32::try_from(lease.user_id) else {
            return Err(Refused::bad("userId is out of range"));
        };
        // The account's creation stamp: it ties the browser user and the
        // profile to this account and not to an earlier one with the same id.
        let stamp: Option<i64> = sqlx::query_scalar("SELECT created_at FROM users WHERE id = ?")
            .bind(lease.user_id)
            .fetch_optional(&self.db)
            .await
            .map_err(|e| Refused::internal(&AppError::from(e)))?;
        let Some(stamp) = stamp.and_then(|s| u64::try_from(s).ok()) else {
            return Err(Refused::bad("userId is not an account of this server"));
        };
        let device_label = self.hardware.public_device_label(&lease.device_key).await;
        // The place.
        let id = new_id();
        let draft = Session {
            id: id.clone(),
            app_id: app.app_id.clone(),
            package_id: app.package_id.clone(),
            user_id: lease.user_id,
            lease_id: lease.id.clone(),
            server_pid,
            state: State::Starting,
            width: request.width,
            height: request.height,
            scale: scale.as_f64(),
            audio: request.audio,
            locale: locale.clone(),
            timezone: timezone.clone(),
            encoder_api: lease.api.as_str().to_string(),
            encoder_element: lease.element.clone(),
            device_key: lease.device_key.clone(),
            device_label,
            browser_name: String::new(),
            browser_version: None,
            browser_uid: 0,
            stream_uid: 0,
            started_at: crate::db::now_ms(),
        };
        if let Err(conflict) = self.table.reserve(draft) {
            return Err(match conflict {
                Conflict::Exists(id) => {
                    let mut r = Refused::conflict(
                        "session_exists",
                        "this account already has a session of this app",
                    );
                    r.session_id = Some(id);
                    r
                }
                Conflict::TooMany => Refused::conflict(
                    "too_many_sessions",
                    format!("{MAX_PER_SERVER} sessions run on this server"),
                ),
                Conflict::LeaseInUse => {
                    Refused::conflict("lease_in_use", "another session holds this lease")
                }
                Conflict::Busy => {
                    let mut r = Refused::unavailable(
                        "busy",
                        "other sessions are starting; try again in a moment",
                    );
                    r.retry_after_secs = Some(RETRY_AFTER_SECS);
                    r
                }
            });
        }
        let reservation = Reservation {
            table: &self.table,
            id: id.clone(),
            armed: true,
        };
        // The helper, its requirements and the memory.
        let requirements = self.requirements(true).await;
        match requirements.helper {
            Helper::Off => {
                return Err(Refused::unavailable(
                    "helper_off",
                    "the terminal helper is not running",
                ))
            }
            Helper::Old => {
                return Err(Refused::unavailable(
                    "helper_old",
                    "restart rast-terminal.service to start browser sessions",
                ))
            }
            Helper::Ok => {}
        }
        if !requirements.ready {
            let mut r = Refused::unavailable("not_ready", "this server lacks what a session needs");
            r.requirements = Some(Box::new(requirements.json));
            return Err(r);
        }
        if self
            .available_memory()
            .is_some_and(|available| available < MIN_AVAILABLE)
        {
            return Err(Refused::unavailable(
                "low_memory",
                "this server has too little free memory for another browser",
            ));
        }
        // The units.
        let bad = |_: String| {
            let mut r = Refused::unavailable("start_failed", "RAST could not form the request");
            r.detail = Some("bad_request".into());
            r
        };
        let action = SessionAction::Start {
            app: AppId::new(app.app_id.as_str()).map_err(bad)?,
            package: PackageId::new(app.package_id.as_str()).map_err(bad)?,
            version: VersionText::new(app.version.as_str()).map_err(bad)?,
            session: SessionId::new(id.as_str()).map_err(bad)?,
            user: AccountId::new(account).map_err(bad)?,
            user_stamp: UserStamp::new(stamp).map_err(bad)?,
            kind: SessionKind::Browser,
            width: request.width,
            height: request.height,
            scale: SessionScale::try_from(scale.as_f64()).map_err(bad)?,
            audio: request.audio,
            locale: Locale::new(locale.as_str()).map_err(bad)?,
            timezone: Timezone::new(timezone.as_str()).map_err(bad)?,
            stream: Executable::new(app.stream.as_str()).map_err(bad)?,
            encoder: SessionEncoder {
                device: EncoderDevice::new(lease.device_key.as_str()).map_err(bad)?,
                api: encoder_api,
                element: encoder_element,
            },
            limits: crate::resources::for_account(&self.db, i64::from(account)).await,
        };
        let answer = match self.client().browser_session(action).await {
            Ok(answer) => answer,
            Err(error) => {
                // A refusal is the helper's answer: it made nothing. An
                // error on the way (no answer in time, a closed connection)
                // may have left units, a namespace or folders behind: stop
                // them by name (the reservation goes with this return).
                if matches!(error, TerminalError::Io(_)) {
                    self.stop_units(&app.app_id, &id).await;
                }
                return Err(helper_refusal(error));
            }
        };
        let started = read_started(&answer, request.audio);
        let Some(started) = started else {
            // The helper started something RAST cannot describe: undo it.
            self.stop_units(&app.app_id, &id).await;
            let mut r =
                Refused::unavailable("start_failed", "the helper's answer was not understood");
            r.detail = Some("bad_answer".into());
            return Err(r);
        };
        let Some(session) = self.table.activate(&id, started) else {
            self.stop_units(&app.app_id, &id).await;
            return Err(Refused::unavailable(
                "unavailable",
                "the session was dropped while it started",
            ));
        };
        reservation.keep();
        // The lease or the grant may have gone while the units started.
        self.sync_leases().await;
        let granted = grants::sessions_allowed(&self.db, &app.app_id, &app.package_id)
            .await
            .unwrap_or(true);
        if !granted {
            if let Some(ended) = self.table.end_session(&id, EndReason::Revoked, None) {
                self.finish(&ended, EndReason::Revoked, None, None).await;
            }
        }
        if self.table.get(&id).is_none() {
            return Err(Refused::unavailable(
                "unavailable",
                "the lease or the grant ended while the session started",
            ));
        }
        let log = self
            .hardware
            .account_log("hardware.session.start", session.user_id)
            .await
            .object("app", session.app_id.clone())
            .detail(format!(
                "{} · {}×{} · {} ({}) · sound {}",
                browser_text(&session.browser_name, session.browser_version.as_deref()),
                session.width,
                session.height,
                session.device_label,
                session.encoder_api,
                if session.audio { "on" } else { "off" }
            ));
        audit::record_with_events(&self.db, &self.events, log).await;
        Ok(session)
    }

    // -------------------------------------------------------------- stop

    /// The app's own `DELETE`: the session ends (its units stop, its lease
    /// ends with it) and the end is written to the activity log.
    pub async fn stop(&self, app_id: &str, session_id: &str) -> Release {
        let release = self.table.release(app_id, session_id);
        if let Release::Ended(session) = &release {
            self.finish(session, EndReason::Stopped, None, None).await;
        }
        release
    }

    /// An administrator's End, or any end with a known actor.
    pub async fn end_session(
        &self,
        session_id: &str,
        reason: EndReason,
        actor: Option<&AuthUser>,
    ) -> Option<Session> {
        let session = self.table.end_session(session_id, reason, None)?;
        self.finish(&session, reason, None, actor).await;
        Some(session)
    }

    /// Ends every session of an app (a grant taken back, an uninstalled
    /// package); the number ended.
    pub async fn end_app(
        &self,
        app_id: &str,
        reason: EndReason,
        actor: Option<&AuthUser>,
    ) -> usize {
        let ended = self.table.end_app(app_id, reason);
        for session in &ended {
            self.finish(session, reason, None, actor).await;
        }
        ended.len()
    }

    /// Ends the sessions of an account, for one app or for every app (an
    /// account that was deleted or deactivated).
    pub async fn end_user(&self, user_id: i64, app_id: Option<&str>, reason: EndReason) -> usize {
        let ended = self.table.end_user(user_id, app_id, reason);
        for session in &ended {
            self.finish(session, reason, None, None).await;
        }
        ended.len()
    }

    /// The app's server stopped or runs under another pid: its sessions end
    /// (the units are bound to the server's unit and stop with it; the
    /// helper removes the rest). Called from the supervisor's status update.
    pub fn server_changed(self: &Arc<Self>, app_id: &str, current_pid: Option<u32>) {
        let ended = self.table.end_server_changed(app_id, current_pid);
        if ended.is_empty() {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let this = self.clone();
        handle.spawn(async move {
            for session in &ended {
                this.finish(session, EndReason::ServerStopped, None, None)
                    .await;
            }
        });
    }

    /// A clean RAST stop: every session ends and the activity log says
    /// `rast-stopped`. The leases are the lease service's to end.
    pub async fn shutdown(&self) {
        let ended = self
            .table
            .end_with(|_| Some((EndReason::RastStopped, None)));
        for (session, _) in &ended {
            self.finish(session, EndReason::RastStopped, None, None)
                .await;
        }
    }

    /// Ends the sessions whose lease is gone, with the reason the lease
    /// ended for. Runs whenever the lease table changes.
    pub async fn sync_leases(&self) {
        let ended = self.table.end_with(|s| {
            if self.leases.get(&s.lease_id).is_some() {
                return None;
            }
            let reason = self
                .leases
                .ended_reason(&s.app_id, &s.lease_id)
                .map(from_lease)
                .unwrap_or(EndReason::Stopped);
            Some((reason, None))
        });
        for (session, reason) in &ended {
            self.finish(session, *reason, None, None).await;
        }
    }

    /// Ends the sessions that hold one of these leases, which an
    /// administrator just ended by taking a device grant back: the sessions
    /// end `revoked` and the activity log names the administrator, not the
    /// account. The number ended.
    pub async fn end_for_leases(
        &self,
        leases: &[Lease],
        reason: EndReason,
        actor: Option<&AuthUser>,
    ) -> usize {
        let ended = self.table.end_with(|s| {
            leases
                .iter()
                .any(|l| l.id == s.lease_id)
                .then_some((reason, None))
        });
        for (session, reason) in &ended {
            self.finish(session, *reason, None, actor).await;
        }
        ended.len()
    }

    /// Looks at the helper's units: a session whose unit ended by itself
    /// ends with `exited` and the browser program's reason, a session whose
    /// network rules were not applied or that takes too much disk ends with
    /// `exited` and `addresses` or `disk`, and a session the helper holds but
    /// RAST does not (left by an earlier RAST, or by a start that timed out
    /// here) is stopped. Runs on every tick; with no session of RAST's the
    /// helper is asked at most every [`IDLE_STATUS_EVERY`].
    pub async fn poll(&self) {
        let running = self.table.running();
        {
            let mut asked = self
                .idle_status_at
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if running.is_empty() && asked.is_some_and(|at| at.elapsed() < IDLE_STATUS_EVERY) {
                return;
            }
            *asked = Some(Instant::now());
        }
        let client = self.client();
        let status = match client.browser_session(SessionAction::Status {}).await {
            Ok(status) => {
                self.status_failures.store(0, Ordering::SeqCst);
                status
            }
            Err(error) => {
                if running.is_empty() {
                    return;
                }
                let failed = self.status_failures.fetch_add(1, Ordering::SeqCst) + 1;
                tracing::warn!(%error, failed, "the helper did not answer a status call");
                if failed >= HELPER_FAILS {
                    // Its checks of disk and addresses cannot be read:
                    // the sessions end, and the activity log (which reaches
                    // the administrators) says why.
                    self.status_failures.store(0, Ordering::SeqCst);
                    for session in &running {
                        if let Some(ended) = self.table.end_session(
                            &session.id,
                            EndReason::Exited,
                            Some(DETAIL_HELPER),
                        ) {
                            self.finish(&ended, EndReason::Exited, Some(DETAIL_HELPER), None)
                                .await;
                        }
                    }
                }
                return;
            }
        };
        self.remember(Helper::Ok, Some(status["requirements"].clone()));
        let entries: HashMap<&str, &Value> = status["sessions"]
            .as_array()
            .map(|all| {
                all.iter()
                    .filter_map(|e| e["session"].as_str().map(|id| (id, e)))
                    .collect()
            })
            .unwrap_or_default();
        let disk_low = disk_is_low(&status["disk"]);
        let mut ended_now: Vec<&str> = Vec::new();
        for session in &running {
            let detail = match entries.get(session.id.as_str()) {
                // The helper lost it: the units are gone.
                None => Some("crashed".to_string()),
                Some(entry) if entry["state"] == "starting" => None,
                Some(entry) => {
                    exit_detail(entry).or_else(|| guard_detail(entry, disk_low).map(str::to_string))
                }
            };
            let Some(detail) = detail else { continue };
            ended_now.push(&session.id);
            if let Some(ended) =
                self.table
                    .end_session(&session.id, EndReason::Exited, Some(&detail))
            {
                self.finish(&ended, EndReason::Exited, Some(&detail), None)
                    .await;
            }
        }
        // Units no helper record holds: stopped by name, as orphans are.
        for unit in status["unrecorded"].as_array().into_iter().flatten() {
            let (Some(session), Some(app)) = (unit["session"].as_str(), unit["app"].as_str())
            else {
                continue;
            };
            if self.table.knows(session) || entries.contains_key(session) {
                continue;
            }
            tracing::info!(session, "stopping units no session record holds");
            self.stop_units(app, session).await;
        }
        for (id, entry) in &entries {
            if entry["state"] != "running" || ended_now.contains(id) || self.table.knows(id) {
                continue;
            }
            if let Some(app) = entry["app"].as_str() {
                tracing::info!(session = id, "stopping a session RAST does not hold");
                self.stop_units(app, id).await;
            }
        }
    }

    /// Everything after a session left the table: the helper stops its
    /// units, its lease ends (`session-ended`, unless RAST itself stops),
    /// and the end goes to the activity log and to the administrators.
    async fn finish(
        &self,
        session: &Session,
        reason: EndReason,
        detail: Option<&str>,
        actor: Option<&AuthUser>,
    ) {
        self.stop_units(&session.app_id, &session.id).await;
        if reason != EndReason::RastStopped {
            if let Some(lease) = self
                .leases
                .end_lease(&session.lease_id, LeaseEnd::SessionEnded)
            {
                self.hardware
                    .ended(
                        std::slice::from_ref(&lease),
                        LeaseEnd::SessionEnded.as_str(),
                        None,
                    )
                    .await;
            }
        }
        let text = match (reason, detail) {
            (EndReason::Exited, Some(detail)) => format!("exited ({detail})"),
            (EndReason::Exited, None) => "exited".to_string(),
            (reason, _) => format!(
                "{} after {}",
                reason.as_str(),
                duration_text(crate::db::now_ms() - session.started_at)
            ),
        };
        let admin = matches!(reason, EndReason::Revoked | EndReason::EndedByAdmin);
        let log = match actor.filter(|_| admin) {
            Some(admin) => AuditLog::new("hardware.session.end").actor(admin),
            None => {
                self.hardware
                    .account_log("hardware.session.end", session.user_id)
                    .await
            }
        }
        .object("app", session.app_id.clone())
        .detail(text);
        audit::record_with_events(&self.db, &self.events, log).await;
    }

    /// Asks the helper to stop a session's units. An error is logged: the
    /// units are bound to the app's server and the helper sweeps at its start.
    async fn stop_units(&self, app: &str, session: &str) {
        let (Ok(app), Ok(session)) = (AppId::new(app), SessionId::new(session)) else {
            return;
        };
        match self
            .client()
            .browser_session(SessionAction::Stop { app, session })
            .await
        {
            Ok(_) | Err(TerminalError::Off) => {}
            Err(error) => tracing::warn!(%error, "the helper could not stop a session"),
        }
    }

    // ------------------------------------------------------------ audit

    /// Writes a refused start to the activity log as a failure with its
    /// code, at most once a minute per app, account and code.
    pub async fn audit_refusal(&self, app_id: &str, user_id: i64, code: &'static str) {
        let now = crate::db::now_ms();
        {
            let mut seen = self.refusals.lock().unwrap_or_else(|e| e.into_inner());
            let key = (app_id.to_string(), user_id, code);
            if seen
                .get(&key)
                .is_some_and(|at| now - *at < REFUSAL_WINDOW_MS)
            {
                return;
            }
            if seen.len() >= REFUSALS_MAX {
                seen.retain(|_, at| now - *at < REFUSAL_WINDOW_MS);
            }
            if seen.len() >= REFUSALS_MAX {
                return;
            }
            seen.insert(key, now);
        }
        let log = self
            .hardware
            .account_log("hardware.session.start", user_id)
            .await
            .object("app", app_id.to_string())
            .failure()
            .detail(code);
        audit::record_with_events(&self.db, &self.events, log).await;
    }

    // ----------------------------------------------------------- answers

    /// One session as `POST /v1/sessions` and `GET /v1/sessions/{id}` answer.
    pub fn session_json(&self, session: &Session) -> Value {
        let run = format!("{RUN_DIR}/{}/{}", session.app_id, session.id);
        let disk = self
            .data_dir
            .join("apps")
            .join(&session.app_id)
            .join("sessions")
            .join(&session.id);
        json!({
            "sessionId": session.id,
            "kind": "browser",
            "userId": session.user_id,
            "leaseId": session.lease_id,
            "state": "running",
            "width": session.width,
            "height": session.height,
            "scale": scale_json(session.scale),
            "audio": session.audio,
            "encoder": { "api": session.encoder_api, "element": session.encoder_element },
            "browser": { "name": session.browser_name, "version": session.browser_version },
            "peers": { "browserUid": session.browser_uid, "streamUid": session.stream_uid },
            "sockets": {
                "cdp": format!("{run}/cdp/cdp.sock"),
                "stream": format!("{run}/stream/stream.sock"),
            },
            "folders": {
                "downloads": disk.join("downloads").to_string_lossy(),
                "uploads": disk.join("uploads").to_string_lossy(),
                "downloadsInBrowser": "/run/session/downloads",
                "uploadsInBrowser": "/run/session/uploads",
            },
            "startedAt": session.started_at,
        })
    }

    /// A session that ended, as `GET /v1/sessions` lists it.
    pub fn ended_json(ended: &Ended) -> Value {
        let mut entry = json!({
            "sessionId": ended.session_id,
            "userId": ended.user_id,
            "reason": ended.reason.as_str(),
            "endedAt": ended.ended_at,
        });
        if let Some(detail) = &ended.detail {
            entry["detail"] = json!(detail);
        }
        entry
    }

    /// The limits of §18.3.
    pub fn limits_json(&self) -> Value {
        json!({
            "perAccount": MAX_PER_ACCOUNT,
            "perServer": MAX_PER_SERVER,
            "running": self.table.running().len(),
            "maxWidth": chrome::MAX_WIDTH,
            "maxHeight": chrome::MAX_HEIGHT,
            "scales": SCALES.iter().map(|s| scale_json(*s)).collect::<Vec<_>>(),
        })
    }

    /// `GET /v1/sessions`: what the app may start, its sessions and those
    /// that ended. Without the grant only `granted: false`. When `since`
    /// equals the revision the answer waits up to `wait` for a change.
    pub async fn overview(
        &self,
        app_id: &str,
        package_id: &str,
        since: Option<u64>,
        wait: Duration,
    ) -> Result<Value, AppError> {
        if !grants::sessions_allowed(&self.db, app_id, package_id).await? {
            return Ok(json!({ "granted": false }));
        }
        let Snapshot {
            revision,
            sessions,
            ended,
        } = self.table.changes(app_id, since, wait).await;
        let requirements = self.requirements(false).await;
        Ok(json!({
            "granted": true,
            "kinds": ["browser"],
            "limits": self.limits_json(),
            "requirements": requirements.json,
            "revision": revision,
            "sessions": sessions.iter().map(|s| self.session_json(s)).collect::<Vec<_>>(),
            "ended": ended.iter().map(Self::ended_json).collect::<Vec<_>>(),
        }))
    }

    /// Tells open pages of administrators that the sessions changed.
    pub fn publish_sessions(&self) {
        self.events.publish_scoped(
            SESSIONS_EVENT,
            EventScope::Admin,
            json!({ "revision": self.table.revision(), "running": self.table.running().len() }),
        );
    }
}

/// The helper's refusal as the answer to the app.
fn helper_refusal(error: TerminalError) -> Refused {
    match error {
        TerminalError::Off => {
            Refused::unavailable("helper_off", "the terminal helper is not running")
        }
        TerminalError::Refused { code, .. } if code == "unsupported" => Refused::unavailable(
            "helper_old",
            "restart rast-terminal.service to start browser sessions",
        ),
        TerminalError::Refused { code, .. } => {
            let mut r = Refused::unavailable("start_failed", "the session could not start");
            r.detail = Some(code);
            r
        }
        TerminalError::Io(_) => {
            let mut r = Refused::unavailable("start_failed", "the session could not start");
            r.detail = Some("io_error".into());
            r
        }
    }
}

/// What the helper's start answer says; `None` when a uid is missing.
fn read_started(answer: &Value, asked_audio: bool) -> Option<Started> {
    let uid = |key: &str| answer[key].as_u64().and_then(|v| u32::try_from(v).ok());
    Some(Started {
        audio: answer["audio"].as_bool().unwrap_or(asked_audio) && asked_audio,
        browser_name: answer["browser"]["name"].as_str()?.to_string(),
        browser_version: answer["browser"]["version"].as_str().map(str::to_string),
        browser_uid: uid("browserUid")?,
        stream_uid: uid("streamUid")?,
    })
}

/// `Some(detail)` when one of a session's units ended by itself: the browser
/// program's reason when it is one RAST knows, else `uplink` for the net
/// unit and `crashed` for the others.
fn exit_detail(entry: &Value) -> Option<String> {
    let alive = |role: &str| entry[role] == "active";
    if alive("net") && alive("browser") && alive("stream") {
        return None;
    }
    if let Some(reason) = entry["endReason"]
        .as_str()
        .filter(|r| EXIT_DETAILS.contains(r))
    {
        return Some(reason.to_string());
    }
    Some(if alive("net") { "crashed" } else { "uplink" }.to_string())
}

/// Whether the data file system has less free space than it may:
/// [`MIN_FREE_BYTES`] or [`MIN_FREE_PERCENT`] of its size, whichever is
/// larger. An answer without the numbers says nothing.
pub fn disk_is_low(disk: &Value) -> bool {
    let (Some(free), Some(total)) = (disk["freeBytes"].as_u64(), disk["totalBytes"].as_u64())
    else {
        return false;
    };
    crate::terminal::sessions::free_space_low(free, total)
}

/// Why a running session must end though its units run: the rules for the
/// host's addresses are not applied (anything but `true` counts: fail
/// closed), or it holds too much disk. `disk_low` is the file system's own.
fn guard_detail(entry: &Value, disk_low: bool) -> Option<&'static str> {
    if entry["addressesApplied"] != true {
        return Some(DETAIL_ADDRESSES);
    }
    let over = |key: &str, limit: u64| entry[key].as_u64().is_some_and(|bytes| bytes > limit);
    if disk_low
        || over("downloadsBytes", MAX_DOWNLOADS_BYTES)
        || over("profileBytes", MAX_PROFILE_BYTES)
        // A tree too big to measure is too big.
        || entry["usageTruncated"] == true
    {
        return Some(DETAIL_DISK);
    }
    None
}

/// The service's task, in `rast serve`: ends sessions whose lease ended,
/// looks at the helper's units every 10 s (every minute with no session),
/// and publishes `hardware.sessions` at most once a second.
pub fn spawn(sessions: Arc<Sessions>) {
    tokio::spawn(async move {
        let mut leases = sessions.leases.subscribe();
        let mut changes = sessions.table.subscribe();
        let mut tick = tokio::time::interval(POLL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last = tokio::time::Instant::now() - PUBLISH_EVERY;
        let mut due: Option<tokio::time::Instant> = None;
        loop {
            let wait = async {
                match due {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                changed = leases.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    sessions.sync_leases().await;
                }
                _ = tick.tick() => {
                    sessions.sync_leases().await;
                    // The first look also stops what an earlier RAST left
                    // behind; later ones are the idle check.
                    sessions.poll().await;
                }
                changed = changes.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let now = tokio::time::Instant::now();
                    if due.is_none() {
                        due = Some((last + PUBLISH_EVERY).max(now));
                    }
                }
                () = wait => {
                    due = None;
                    last = tokio::time::Instant::now();
                    sessions.publish_sessions();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc};

    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt},
        net::UnixListener,
        sync::Notify,
    };

    use super::*;
    use crate::{
        auth::Role,
        hardware::{
            broker::{DeviceKind, DeviceView, Encoder, Request},
            leases::Holder,
            video::Codec,
        },
        sessions::tests::{draft, started},
    };

    const APP: &str = "browser";
    const STREAM: &str = "bin/rast-browser-stream";

    /// The root helper, as far as sessions go: answers `status` and the
    /// `session` area from a script and keeps what it was asked.
    struct Script {
        level: Option<u64>,
        requirements: Value,
        entries: Vec<Value>,
        refuse: Option<&'static str>,
        asked: Vec<Value>,
        hold: Option<Arc<Notify>>,
        /// The data file system, as the helper's status reports it.
        disk: Value,
        /// A start is answered with a closed connection (the helper is gone
        /// or too slow): its units may exist.
        drop_start: bool,
        /// How many status calls the helper has answered.
        statuses: usize,
        /// Loaded units no helper record holds, as its status lists them.
        unrecorded: Value,
    }

    struct FakeHelper {
        socket: PathBuf,
        script: Arc<Mutex<Script>>,
        _dir: tempfile::TempDir,
    }

    fn good_requirements() -> Value {
        json!({
            "ready": true,
            "browser": {"state": "ok", "name": "Google Chrome", "version": "158.0.8127.36"},
            "pasta": {"state": "ok"},
            "xvfb": {"state": "ok"},
            "nft": {"state": "ok", "version": "1.1.6"},
            "ip": {"state": "ok"},
            "env": {"state": "ok"},
            "pulseaudio": {"state": "ok"},
        })
    }

    impl FakeHelper {
        fn start(level: Option<u64>) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let socket = dir.path().join("h.sock");
            let listener = UnixListener::bind(&socket).expect("bind");
            let script = Arc::new(Mutex::new(Script {
                level,
                requirements: good_requirements(),
                entries: Vec::new(),
                refuse: None,
                asked: Vec::new(),
                hold: None,
                disk: json!({"freeBytes": 500u64 << 30, "totalBytes": 1000u64 << 30}),
                drop_start: false,
                statuses: 0,
                unrecorded: json!([]),
            }));
            let shared = script.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    let script = shared.clone();
                    tokio::spawn(async move {
                        let (read, mut write) = stream.into_split();
                        let mut line = String::new();
                        if tokio::io::BufReader::new(read)
                            .read_line(&mut line)
                            .await
                            .is_err()
                        {
                            return;
                        }
                        let request: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
                        let answer = answer(&script, &request).await;
                        if answer.is_null() {
                            return; // closed without an answer
                        }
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

        fn client(&self) -> TerminalClient {
            TerminalClient::new(&self.socket)
        }

        fn script(&self) -> std::sync::MutexGuard<'_, Script> {
            self.script.lock().unwrap()
        }

        /// The `do` of each session request so far, with the session id.
        fn asked(&self, action: &str) -> Vec<Value> {
            self.script()
                .asked
                .iter()
                .filter(|a| a["do"] == action)
                .cloned()
                .collect()
        }
    }

    async fn answer(script: &Mutex<Script>, request: &Value) -> Value {
        match request["op"].as_str() {
            Some("status") => {
                let level = script.lock().unwrap().level;
                let mut status = json!({"ok": true, "user": "root", "sessions": 0, "max": 8});
                if let Some(level) = level {
                    status["session"] = json!(level);
                }
                status
            }
            Some("session") => {
                let action = request["action"].clone();
                let hold = {
                    let mut s = script.lock().unwrap();
                    s.asked.push(action.clone());
                    s.hold.clone().filter(|_| action["do"] == "start")
                };
                if let Some(hold) = hold {
                    hold.notified().await;
                }
                let mut s = script.lock().unwrap();
                match action["do"].as_str() {
                    Some("start") => {
                        if s.drop_start {
                            return Value::Null;
                        }
                        if let Some(code) = s.refuse {
                            return json!({"ok": false, "code": code, "message": "refused"});
                        }
                        s.entries.push(json!({
                            "session": action["session"], "app": action["app"],
                            "user": action["user"], "state": "running",
                            "net": "active", "browser": "active", "stream": "active",
                            "endReason": null, "addressesApplied": true,
                        }));
                        json!({"ok": true, "started": true, "browserUid": 976, "streamUid": 972,
                            "audio": action["audio"],
                            "browser": {"name": "Google Chrome", "version": "158.0.8127.36"}})
                    }
                    Some("stop") => {
                        s.entries.retain(|e| e["session"] != action["session"]);
                        json!({"ok": true, "stopped": true})
                    }
                    Some("status") => {
                        s.statuses += 1;
                        json!({
                            "ok": true, "sessions": s.entries, "disk": s.disk, "unrecorded": s.unrecorded,
                            "ready": s.requirements["ready"], "requirements": s.requirements,
                        })
                    }
                    _ => json!({"ok": false, "code": "invalid", "message": "malformed"}),
                }
            }
            _ => json!({"ok": false, "code": "invalid", "message": "malformed request"}),
        }
    }

    struct Rig {
        sessions: Arc<Sessions>,
        hardware: Arc<Hardware>,
        events: EventBus,
        helper: FakeHelper,
        dir: tempfile::TempDir,
    }

    async fn rig() -> Rig {
        rig_with(Some(1)).await
    }

    async fn rig_with(level: Option<u64>) -> Rig {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::db::connect(&dir.path().join("rast.db"), 1)
            .await
            .expect("database");
        for id in 1..=6i64 {
            sqlx::query(
                "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
                 VALUES (?, ?, 'x', 'user', 0, 0)",
            )
            .bind(id)
            .bind(format!("person{id}"))
            .execute(&db)
            .await
            .expect("user");
        }
        let root = dir.path().join("root");
        for (path, text) in [
            (
                "proc/meminfo",
                "MemTotal: 16000000 kB\nMemAvailable: 8000000 kB\n",
            ),
            ("usr/share/zoneinfo/UTC", "x"),
            ("usr/share/zoneinfo/Europe/Berlin", "x"),
            ("etc/timezone", "Europe/Berlin\n"),
        ] {
            let file = root.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
        let events = EventBus::new();
        let hardware = Hardware::new(db.clone(), events.clone());
        let helper = FakeHelper::start(level);
        let sessions = Sessions::build(
            db,
            events.clone(),
            hardware.clone(),
            dir.path().join("data"),
            root,
            Some(helper.client()),
        );
        grants::allow_sessions(&sessions.db, APP, "pkg-browser", None)
            .await
            .expect("grant");
        Rig {
            sessions,
            hardware,
            events,
            helper,
            dir,
        }
    }

    fn cpu(used: &BTreeMap<String, u32>) -> Vec<DeviceView> {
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
            slots: 8,
            used: used.get("cpu").copied().unwrap_or(0),
            encoder_percent: None,
            sample_age: None,
        }]
    }

    fn lease_of(rig: &Rig, app: &str, user: i64, pid: u32, width: u32, height: u32) -> Lease {
        let holder = Holder {
            app_id: app.into(),
            package_id: format!("pkg-{app}"),
            server_pid: pid,
            user_id: user,
        };
        let request = Request {
            codec: Codec::H264,
            width,
            height,
            fps: 30,
            software: true,
        };
        rig.hardware
            .leases()
            .acquire(&holder, &request, Duration::from_secs(10), cpu)
            .expect("lease")
    }

    fn lease(rig: &Rig, user: i64) -> Lease {
        lease_of(rig, APP, user, 10, 1920, 1080)
    }

    fn request(user: i64, lease: &Lease) -> StartRequest {
        StartRequest {
            app: AppRef {
                app_id: APP.into(),
                package_id: "pkg-browser".into(),
                version: "0.1.0".into(),
                stream: STREAM.into(),
                server_pid: Some(10),
            },
            user_id: user,
            lease_id: lease.id.clone(),
            width: 1920,
            height: 1080,
            scale: 1.0,
            audio: true,
            locale: None,
            timezone: None,
        }
    }

    async fn started_for(rig: &Rig, user: i64) -> (Session, Lease) {
        let lease = lease(rig, user);
        let session = rig
            .sessions
            .start(request(user, &lease))
            .await
            .expect("start");
        (session, lease)
    }

    async fn audit(rig: &Rig) -> Vec<(String, String, String, String)> {
        sqlx::query_as(
            "SELECT action, result, detail, username FROM audit_logs
             WHERE action LIKE 'hardware.%' ORDER BY id",
        )
        .fetch_all(&rig.sessions.db)
        .await
        .expect("audit")
    }

    fn admin() -> AuthUser {
        AuthUser {
            id: 1,
            username: "boss".into(),
            display_name: "Boss".into(),
            role: Role::Admin,
            session_id: String::new(),
            quota_bytes: 0,
            must_change_password: false,
            visit: None,
        }
    }

    async fn refused(rig: &Rig, request: StartRequest) -> Refused {
        rig.sessions.start(request).await.expect_err("refused")
    }

    #[tokio::test]
    async fn a_start_answers_the_shape_asks_the_helper_and_is_audited() {
        let rig = rig().await;
        let lease = lease(&rig, 1);
        let mut asked = request(1, &lease);
        asked.timezone = Some("Europe/Berlin".into());
        asked.locale = Some("de-DE".into());
        let session = rig.sessions.start(asked).await.expect("start");
        assert!(session.id.starts_with('s') && session.id.len() == 17);

        let json = rig.sessions.session_json(&session);
        assert_eq!(json["sessionId"], session.id.as_str());
        assert_eq!(json["kind"], "browser");
        assert_eq!(json["userId"], 1);
        assert_eq!(json["leaseId"], lease.id.as_str());
        assert_eq!(json["state"], "running");
        assert_eq!(json["width"], 1920);
        assert_eq!(json["scale"], 1);
        assert_eq!(json["audio"], true);
        assert_eq!(
            json["encoder"],
            json!({"api": "software", "element": "x264enc"})
        );
        assert_eq!(
            json["browser"],
            json!({"name": "Google Chrome", "version": "158.0.8127.36"})
        );
        assert_eq!(json["peers"], json!({"browserUid": 976, "streamUid": 972}));
        assert_eq!(
            json["sockets"]["cdp"],
            format!("/run/rast-sessions/browser/{}/cdp/cdp.sock", session.id)
        );
        assert_eq!(
            json["sockets"]["stream"],
            format!(
                "/run/rast-sessions/browser/{}/stream/stream.sock",
                session.id
            )
        );
        let disk = rig
            .dir
            .path()
            .join("data/apps/browser/sessions")
            .join(&session.id);
        assert_eq!(
            json["folders"]["downloads"],
            disk.join("downloads").to_str().unwrap()
        );
        assert_eq!(
            json["folders"]["uploads"],
            disk.join("uploads").to_str().unwrap()
        );
        assert_eq!(
            json["folders"]["downloadsInBrowser"],
            "/run/session/downloads"
        );
        assert_eq!(json["folders"]["uploadsInBrowser"], "/run/session/uploads");
        assert!(json["startedAt"].as_i64().unwrap() > 0);

        // What the helper was sent: checked values only, from the lease and
        // the app, and the server's own default for what the app left out.
        let start = &rig.helper.asked("start")[0];
        assert_eq!(start["app"], "browser");
        assert_eq!(start["package"], "pkg-browser");
        assert_eq!(start["version"], "0.1.0");
        assert_eq!(start["session"], session.id.as_str());
        assert_eq!(start["user"], 1);
        assert_eq!(start["kind"], "browser");
        assert_eq!(start["width"], 1920);
        assert_eq!(start["scale"], 1.0);
        assert_eq!(start["locale"], "de-DE");
        assert_eq!(start["timezone"], "Europe/Berlin");
        assert_eq!(start["stream"], STREAM);
        assert_eq!(
            start["encoder"],
            json!({"device": "cpu", "api": "software", "element": "x264enc"})
        );

        // The activity log: the account's start, no URL, the public label.
        let log = audit(&rig).await;
        let start_entry = log
            .iter()
            .find(|r| r.0 == "hardware.session.start")
            .unwrap();
        assert_eq!(start_entry.1, "success");
        assert_eq!(
            start_entry.2,
            "Google Chrome 158 · 1920×1080 · CPU (software) · sound on"
        );
        assert_eq!(start_entry.3, "person1");
        // The lease is still held, by the session.
        assert!(rig.hardware.leases().get(&lease.id).is_some());
        assert_eq!(rig.sessions.table().running().len(), 1);

        // Defaults: the server's zone and en-US.
        rig.sessions.stop(APP, &session.id).await;
        let again = lease_of(&rig, APP, 1, 10, 1920, 1080);
        rig.sessions.start(request(1, &again)).await.expect("start");
        let start = &rig.helper.asked("start")[1];
        assert_eq!(start["locale"], "en-US");
        assert_eq!(start["timezone"], "Europe/Berlin");
        assert_eq!(rig.sessions.limits_json()["running"], 1);
    }

    #[tokio::test]
    async fn sound_off_or_missing_is_what_the_session_answers() {
        let rig = rig().await;
        let lease = lease(&rig, 1);
        let mut asked = request(1, &lease);
        asked.audio = false;
        let session = rig.sessions.start(asked).await.expect("start");
        assert!(!session.audio);
        let log = audit(&rig).await;
        assert!(log[0].2.ends_with("sound off"), "{}", log[0].2);
    }

    #[tokio::test]
    async fn fields_out_of_range_are_bad_requests() {
        let rig = rig().await;
        let lease = lease(&rig, 1);
        for change in [
            (|r: &mut StartRequest| r.width = 1921) as fn(&mut StartRequest),
            |r| r.width = 318,
            |r| r.width = 3842,
            |r| r.height = 238,
            |r| r.height = 2162,
            |r| r.scale = 1.1,
            |r| r.locale = Some("EN".into()),
            |r| r.timezone = Some("Mars/Base".into()),
            |r| r.timezone = Some("../etc/passwd".into()),
        ] {
            let mut asked = request(1, &lease);
            change(&mut asked);
            let r = refused(&rig, asked).await;
            assert_eq!((r.code, r.status.as_u16()), ("bad_request", 400), "{r:?}");
        }
        assert!(rig.helper.script().asked.is_empty());
        assert_eq!(rig.sessions.table().held(), 0);
    }

    #[tokio::test]
    async fn without_the_grant_nothing_starts() {
        let rig = rig().await;
        grants::take_back_sessions(&rig.sessions.db, APP)
            .await
            .unwrap();
        let lease = lease(&rig, 1);
        for _ in 0..3 {
            let r = refused(&rig, request(1, &lease)).await;
            assert_eq!((r.code, r.status.as_u16()), ("not_granted", 403));
        }
        // A grant made for another package does not count.
        grants::allow_sessions(&rig.sessions.db, APP, "other-package", None)
            .await
            .unwrap();
        assert_eq!(refused(&rig, request(1, &lease)).await.code, "not_granted");
        assert!(rig.helper.script().asked.is_empty());
        // The refusal is in the log once a minute.
        let log = audit(&rig).await;
        assert_eq!(log.len(), 1, "{log:?}");
        assert_eq!(
            (log[0].0.as_str(), log[0].1.as_str(), log[0].2.as_str()),
            ("hardware.session.start", "failure", "not_granted")
        );
        // The overview says so without a wait.
        let overview = rig
            .sessions
            .overview(APP, "pkg-browser", Some(0), Duration::from_secs(30))
            .await
            .unwrap();
        assert_eq!(overview, json!({"granted": false}));
    }

    #[tokio::test]
    async fn the_lease_must_be_this_apps_this_accounts_and_this_servers() {
        let rig = rig().await;
        // No such lease, and another app's lease reads the same.
        let mut asked = request(1, &lease(&rig, 1));
        asked.lease_id = "hl_nope".into();
        let r = refused(&rig, asked).await;
        assert_eq!((r.code, r.status.as_u16()), ("unknown_lease", 404));
        let other_app = lease_of(&rig, "other", 1, 10, 1920, 1080);
        let r = refused(&rig, request(1, &other_app)).await;
        assert_eq!((r.code, r.status.as_u16()), ("unknown_lease", 404));
        // Another account's lease.
        let theirs = lease(&rig, 2);
        let r = refused(&rig, request(1, &theirs)).await;
        assert_eq!((r.code, r.status.as_u16()), ("lease_mismatch", 409));
        // Another server process.
        let old_server = lease_of(&rig, APP, 3, 9, 1920, 1080);
        let r = refused(&rig, request(3, &old_server)).await;
        assert_eq!(r.code, "lease_mismatch");
        // Smaller than the session.
        let small = lease_of(&rig, APP, 4, 10, 1280, 720);
        let r = refused(&rig, request(4, &small)).await;
        assert_eq!(r.code, "lease_mismatch");
        let mut fits = request(4, &small);
        fits.width = 1280;
        fits.height = 720;
        rig.sessions
            .start(fits)
            .await
            .expect("a session of the lease's size");
        // The server's process must run.
        let lease5 = lease(&rig, 5);
        let mut asked = request(5, &lease5);
        asked.app.server_pid = None;
        let r = refused(&rig, asked).await;
        assert_eq!((r.code, r.status.as_u16()), ("unavailable", 503));
        // A lease that ended is unknown.
        rig.hardware
            .leases()
            .end_lease(&lease5.id, LeaseEnd::Released);
        assert_eq!(
            refused(&rig, request(5, &lease5)).await.code,
            "unknown_lease"
        );
        assert_eq!(rig.sessions.table().held(), 1, "refusals took no place");
    }

    #[tokio::test]
    async fn a_lease_of_an_unsupported_encoder_is_refused() {
        let rig = rig().await;
        let lease = lease(&rig, 1);
        // A lease whose element no session program takes.
        let odd = |element: &str, api: Api| {
            let mut l = lease.clone();
            l.element = element.into();
            l.api = api;
            encoder_of(&l)
        };
        assert!(odd("x264enc", Api::Software).is_some());
        assert!(odd("openh264enc", Api::Software).is_some());
        assert!(odd("nvh264enc", Api::Nvenc).is_some());
        assert!(odd("vah264enc", Api::Vaapi).is_some());
        assert!(
            odd("v4l2h264enc", Api::V4l2).is_none(),
            "V4L2 waits for stable keys"
        );
        assert!(
            odd("x264enc", Api::Nvenc).is_none(),
            "the element must fit the API"
        );
        assert!(odd("anything", Api::Software).is_none());
    }

    #[tokio::test]
    async fn one_session_per_account_four_per_server_and_two_starts_at_once() {
        let rig = rig().await;
        let (first, _) = started_for(&rig, 1).await;
        // The account's own second session; the answer names the first.
        let second = lease(&rig, 1);
        let r = refused(&rig, request(1, &second)).await;
        assert_eq!((r.code, r.status.as_u16()), ("session_exists", 409));
        assert_eq!(r.session_id.as_deref(), Some(first.id.as_str()));
        assert_eq!(r.body()["error"]["sessionId"], first.id.as_str());
        for user in 2..=4 {
            started_for(&rig, user).await;
        }
        let fifth = lease(&rig, 5);
        let r = refused(&rig, request(5, &fifth)).await;
        assert_eq!((r.code, r.status.as_u16()), ("too_many_sessions", 409));
        // The lease of a running session is no one else's.
        let held = rig.sessions.table().running()[0].lease_id.clone();
        let mut taken = request(6, &fifth);
        taken.lease_id = held;
        assert_eq!(refused(&rig, taken).await.code, "lease_mismatch");
        assert_eq!(rig.sessions.table().running().len(), 4);

        // Two starts at once: a third is told to wait.
        let rig = Arc::new(rig_with(Some(1)).await);
        let gate = Arc::new(Notify::new());
        rig.helper.script().hold = Some(gate.clone());
        let mut tasks = Vec::new();
        for user in 1..=2 {
            let (rig, lease) = (rig.clone(), lease(&rig, user));
            tasks.push(tokio::spawn(async move {
                rig.sessions.start(request(user, &lease)).await
            }));
        }
        for _ in 0..100 {
            if rig.helper.asked("start").len() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(rig.helper.asked("start").len(), 2);
        let third = lease(&rig, 3);
        let r = refused(&rig, request(3, &third)).await;
        assert_eq!((r.code, r.status.as_u16()), ("busy", 503));
        assert_eq!(r.retry_after_secs, Some(RETRY_AFTER_SECS));
        assert_eq!(r.body()["error"]["retryAfterSecs"], 2);
        gate.notify_waiters();
        for task in tasks {
            task.await.unwrap().expect("started");
        }
        rig.helper.script().hold = None;
        rig.sessions
            .start(request(3, &third))
            .await
            .expect("room again");
    }

    #[tokio::test]
    async fn a_helper_that_is_off_or_too_old_is_named() {
        let old = rig_with(None).await;
        let lease_old = lease(&old, 1);
        let r = refused(&old, request(1, &lease_old)).await;
        assert_eq!((r.code, r.status.as_u16()), ("helper_old", 503));
        assert!(old.helper.asked("start").is_empty());
        assert_eq!(old.sessions.table().held(), 0, "the place went back");
        // The helper before `session` 1 reports `sessions` (shells) only.
        let overview = old.sessions.requirements(true).await;
        assert_eq!(overview.helper, Helper::Old);
        assert_eq!(overview.json["helper"], "old");
        assert!(!overview.ready);

        let off = rig().await;
        off.sessions
            .set_client_for_tests(TerminalClient::new("/nonexistent/helper.sock"));
        let lease_off = lease(&off, 1);
        let r = refused(&off, request(1, &lease_off)).await;
        assert_eq!((r.code, r.status.as_u16()), ("helper_off", 503));
        assert_eq!(off.sessions.requirements(true).await.json["helper"], "off");
        // The helper's own refusal of an old build maps the same way.
        assert_eq!(
            helper_refusal(TerminalError::Refused {
                code: "unsupported".into(),
                message: String::new()
            })
            .code,
            "helper_old"
        );
    }

    #[tokio::test]
    async fn an_install_drops_the_cached_requirements() {
        let rig = rig().await;
        {
            rig.helper.script().requirements["pasta"] = json!({"state": "missing"});
        }
        let first = rig.sessions.requirements(false).await;
        assert_eq!(first.json["network"]["state"], "missing");
        // The package arrives; the 10 s answer still says missing.
        {
            rig.helper.script().requirements["pasta"] = json!({"state": "ok"});
        }
        let cached = rig.sessions.requirements(false).await;
        assert_eq!(cached.json["network"]["state"], "missing");
        // After the install the next read asks the helper again.
        rig.sessions.forget_requirements();
        let fresh = rig.sessions.requirements(false).await;
        assert_eq!(fresh.json["network"], json!({"state": "ok"}));
    }

    #[tokio::test]
    async fn a_missing_requirement_refuses_with_the_list() {
        let rig = rig().await;
        {
            let mut script = rig.helper.script();
            script.requirements["pasta"] = json!({"state": "missing", "code": "no_pasta"});
            script.requirements["pulseaudio"] = json!({"state": "missing"});
        }
        let lease = lease(&rig, 1);
        let r = refused(&rig, request(1, &lease)).await;
        assert_eq!((r.code, r.status.as_u16()), ("not_ready", 503));
        let list = r.requirements.clone().expect("the list");
        assert_eq!(list["ready"], false);
        assert_eq!(list["network"]["state"], "missing");
        assert_eq!(list["network"]["need"], "pasta");
        assert_eq!(list["browser"]["state"], "ok");
        assert_eq!(list["audio"]["state"], "missing");
        assert!(r.body()["error"]["requirements"]["network"]["message"]
            .as_str()
            .unwrap()
            .contains("pasta"));
        // Without sound only, a session starts.
        {
            let mut script = rig.helper.script();
            script.requirements["pasta"] = json!({"state": "ok"});
        }
        rig.sessions
            .start(request(1, &lease))
            .await
            .expect("starts without sound");
    }

    #[tokio::test]
    async fn too_little_memory_refuses_and_unreadable_memory_does_not() {
        let rig = rig().await;
        let meminfo = rig.dir.path().join("root/proc/meminfo");
        std::fs::write(&meminfo, "MemAvailable: 3145727 kB\n").unwrap(); // 1 KiB short
        let lease = lease(&rig, 1);
        let r = refused(&rig, request(1, &lease)).await;
        assert_eq!((r.code, r.status.as_u16()), ("low_memory", 503));
        assert!(rig.helper.asked("start").is_empty());
        std::fs::write(&meminfo, "MemAvailable: 3145728 kB\n").unwrap();
        rig.sessions
            .start(request(1, &lease))
            .await
            .expect("exactly 3 GiB");
        assert_eq!(
            mem_available("MemTotal: 1 kB\nMemAvailable:   2048 kB\n"),
            Some(2 << 20)
        );
        assert_eq!(mem_available("MemTotal: 1 kB\n"), None);
        assert_eq!(mem_available("MemAvailable: lots\n"), None);
    }

    #[tokio::test]
    async fn a_helper_refusal_leaves_nothing_and_the_app_may_try_again() {
        let rig = rig().await;
        let lease = lease(&rig, 1);
        rig.helper.script().refuse = Some("no_pasta");
        let r = refused(&rig, request(1, &lease)).await;
        assert_eq!((r.code, r.status.as_u16()), ("start_failed", 503));
        assert_eq!(r.detail.as_deref(), Some("no_pasta"));
        assert_eq!(r.body()["error"]["detail"], "no_pasta");
        assert_eq!(rig.sessions.table().held(), 0);
        assert!(
            rig.hardware.leases().get(&lease.id).is_some(),
            "the lease stays the app's"
        );
        rig.helper.script().refuse = None;
        rig.sessions
            .start(request(1, &lease))
            .await
            .expect("second try");
    }

    #[tokio::test]
    async fn the_apps_delete_stops_the_units_and_ends_the_lease() {
        let rig = rig().await;
        let (session, lease) = started_for(&rig, 1).await;
        let release = rig.sessions.stop(APP, &session.id).await;
        assert!(matches!(release, Release::Ended(ref s) if s.id == session.id));
        assert_eq!(rig.helper.asked("stop")[0]["session"], session.id.as_str());
        assert_eq!(rig.helper.asked("stop")[0]["app"], "browser");
        // The lease ended with the new reason.
        assert!(rig.hardware.leases().get(&lease.id).is_none());
        let snapshot = rig.hardware.leases().snapshot(APP);
        assert_eq!(snapshot.ended[0].lease_id, lease.id);
        assert_eq!(snapshot.ended[0].reason, LeaseEnd::SessionEnded);
        assert_eq!(snapshot.ended[0].reason.as_str(), "session-ended");
        // A second DELETE reads the reason; another app's id is unknown.
        assert_eq!(
            rig.sessions.stop(APP, &session.id).await,
            Release::AlreadyEnded(EndReason::Stopped)
        );
        assert_eq!(
            rig.sessions.stop("other", &session.id).await,
            Release::Unknown
        );
        let log = audit(&rig).await;
        let actions: Vec<&str> = log.iter().map(|r| r.0.as_str()).collect();
        assert_eq!(
            actions,
            [
                "hardware.session.start",
                "hardware.lease.end",
                "hardware.session.end"
            ]
        );
        let end = log.iter().find(|r| r.0 == "hardware.session.end").unwrap();
        assert!(end.2.starts_with("stopped after "), "{}", end.2);
        assert_eq!(end.3, "person1", "the account is the actor");
        let lease_end = log.iter().find(|r| r.0 == "hardware.lease.end").unwrap();
        assert!(
            lease_end.2.starts_with("session-ended after "),
            "{}",
            lease_end.2
        );
    }

    #[tokio::test]
    async fn the_lease_ending_ends_the_session_with_the_matching_reason() {
        for (lease_reason, session_reason) in [
            (LeaseEnd::Released, EndReason::Stopped),
            (LeaseEnd::Revoked, EndReason::Revoked),
            (LeaseEnd::EndedByAdmin, EndReason::EndedByAdmin),
            (LeaseEnd::AccessLost, EndReason::AccessLost),
            (LeaseEnd::DeviceGone, EndReason::DeviceGone),
            (LeaseEnd::ServerStopped, EndReason::ServerStopped),
        ] {
            let rig = rig().await;
            let (session, lease) = started_for(&rig, 1).await;
            rig.hardware.leases().end_lease(&lease.id, lease_reason);
            rig.sessions.sync_leases().await;
            assert!(
                rig.sessions.table().get(&session.id).is_none(),
                "{lease_reason:?}"
            );
            let snapshot = rig.sessions.table().snapshot(APP);
            assert_eq!(snapshot.ended[0].reason, session_reason, "{lease_reason:?}");
            assert_eq!(snapshot.ended[0].session_id, session.id);
            // The units were told to stop; the lease keeps its own reason.
            assert_eq!(rig.helper.asked("stop").len(), 1, "{lease_reason:?}");
            assert_eq!(
                rig.hardware.leases().snapshot(APP).ended[0].reason,
                lease_reason
            );
            // The same session again is already gone.
            rig.sessions.sync_leases().await;
            assert_eq!(rig.helper.asked("stop").len(), 1);
            let ends = audit(&rig)
                .await
                .into_iter()
                .filter(|r| r.0 == "hardware.session.end")
                .count();
            assert_eq!(ends, 1);
        }
    }

    #[tokio::test]
    async fn the_task_follows_the_lease_table_and_publishes_to_administrators() {
        let rig = rig().await;
        let mut events = rig.events.subscribe();
        spawn(rig.sessions.clone());
        let (session, lease) = started_for(&rig, 1).await;
        let kind = async {
            loop {
                let event = events.recv().await.expect("event");
                if event.kind == SESSIONS_EVENT {
                    return event;
                }
            }
        };
        let event = tokio::time::timeout(Duration::from_secs(3), kind)
            .await
            .expect("a session event");
        assert_eq!(event.data["running"], 1);
        assert!(event.data["revision"].as_u64().unwrap() >= 1);
        // An administrator ends the lease: the session goes without a call.
        rig.hardware
            .leases()
            .end_lease(&lease.id, LeaseEnd::EndedByAdmin);
        for _ in 0..100 {
            if rig.sessions.table().get(&session.id).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(rig.sessions.table().get(&session.id).is_none());
        assert_eq!(
            rig.sessions.table().snapshot(APP).ended[0].reason,
            EndReason::EndedByAdmin
        );
    }

    #[tokio::test]
    async fn taking_the_grant_back_ends_the_apps_sessions_and_leases() {
        let rig = rig().await;
        let (one, lease_one) = started_for(&rig, 1).await;
        let (two, _) = started_for(&rig, 2).await;
        let (other, _) = {
            // Another app's session stays.
            let l = lease_of(&rig, "other", 3, 10, 1920, 1080);
            let mut asked = request(3, &l);
            asked.app.app_id = "other".into();
            asked.app.package_id = "pkg-other".into();
            grants::allow_sessions(&rig.sessions.db, "other", "pkg-other", None)
                .await
                .unwrap();
            (rig.sessions.start(asked).await.expect("other"), l)
        };
        grants::take_back_sessions(&rig.sessions.db, APP)
            .await
            .unwrap();
        let ended = rig
            .sessions
            .end_app(APP, EndReason::Revoked, Some(&admin()))
            .await;
        assert_eq!(ended, 2);
        assert!(rig.sessions.table().get(&one.id).is_none());
        assert!(rig.sessions.table().get(&two.id).is_none());
        assert!(rig.sessions.table().get(&other.id).is_some());
        assert!(rig.hardware.leases().get(&lease_one.id).is_none());
        let snapshot = rig.sessions.table().snapshot(APP);
        assert!(snapshot
            .ended
            .iter()
            .all(|e| e.reason == EndReason::Revoked));
        assert_eq!(rig.helper.asked("stop").len(), 2);
        // The administrator is the actor of a revoked end.
        let log = audit(&rig).await;
        let ends: Vec<_> = log
            .iter()
            .filter(|r| r.0 == "hardware.session.end")
            .collect();
        assert_eq!(ends.len(), 2);
        assert!(ends
            .iter()
            .all(|r| r.3 == "boss" && r.2.starts_with("revoked after ")));
        // Starting again is refused.
        let l = lease(&rig, 1);
        assert_eq!(refused(&rig, request(1, &l)).await.code, "not_granted");
    }

    #[tokio::test]
    async fn an_uninstalled_package_ends_its_sessions_and_logs_the_revoke() {
        let rig = rig().await;
        let (session, lease) = started_for(&rig, 1).await;
        rig.hardware
            .revoke_package("pkg-browser", &[APP.to_string()], &admin())
            .await;
        assert!(rig.sessions.table().get(&session.id).is_none());
        assert!(rig.hardware.leases().get(&lease.id).is_none());
        // The lease ended as revoked, not as the session's.
        assert_eq!(
            rig.hardware.leases().snapshot(APP).ended[0].reason,
            LeaseEnd::Revoked
        );
        assert_eq!(
            rig.sessions.table().snapshot(APP).ended[0].reason,
            EndReason::Revoked
        );
        assert!(
            !grants::sessions_allowed(&rig.sessions.db, APP, "pkg-browser")
                .await
                .unwrap()
        );
        let log = audit(&rig).await;
        let revoke = log
            .iter()
            .find(|r| r.0 == "hardware.revoke")
            .expect("revoke");
        assert_eq!(revoke.2, "Browser sessions; 1 lease ended; 1 session ended");
        assert_eq!(revoke.3, "boss");
    }

    #[tokio::test]
    async fn a_stopped_or_restarted_server_ends_its_sessions() {
        let rig = rig().await;
        let (one, _) = started_for(&rig, 1).await;
        // The same process keeps it.
        rig.sessions.server_changed(APP, Some(10));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(rig.sessions.table().get(&one.id).is_some());
        // Another pid: the session ends and its units are stopped.
        rig.sessions.server_changed(APP, Some(11));
        for _ in 0..100 {
            if !rig.helper.asked("stop").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(rig.sessions.table().get(&one.id).is_none());
        assert_eq!(
            rig.sessions.table().snapshot(APP).ended[0].reason,
            EndReason::ServerStopped
        );
        assert_eq!(rig.helper.asked("stop").len(), 1);
        // A stopped server ends the next one too.
        let (two, _) = started_for(&rig, 1).await;
        rig.sessions.server_changed(APP, None);
        for _ in 0..100 {
            if rig.sessions.table().get(&two.id).is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(rig.sessions.table().get(&two.id).is_none());
    }

    #[tokio::test]
    async fn an_account_that_lost_the_app_loses_its_sessions() {
        let rig = rig().await;
        let (one, _) = started_for(&rig, 1).await;
        let (two, _) = started_for(&rig, 2).await;
        assert_eq!(
            rig.sessions.end_user(1, None, EndReason::AccessLost).await,
            1
        );
        assert!(rig.sessions.table().get(&one.id).is_none());
        assert!(rig.sessions.table().get(&two.id).is_some());
        // The administrator's End.
        let ended = rig
            .sessions
            .end_session(&two.id, EndReason::EndedByAdmin, Some(&admin()))
            .await
            .expect("ended");
        assert_eq!(ended.id, two.id);
        assert!(rig
            .sessions
            .end_session(&two.id, EndReason::EndedByAdmin, None)
            .await
            .is_none());
        let log = audit(&rig).await;
        let last = log.iter().rfind(|r| r.0 == "hardware.session.end").unwrap();
        assert_eq!(
            (last.2.starts_with("ended-by-admin after "), last.3.as_str()),
            (true, "boss")
        );
    }

    #[tokio::test]
    async fn a_unit_that_ended_by_itself_ends_the_session_with_its_reason() {
        let rig = rig().await;
        let (session, lease) = started_for(&rig, 1).await;
        // All units alive: nothing happens.
        rig.sessions.poll().await;
        assert!(rig.sessions.table().get(&session.id).is_some());
        // The browser program left `sandbox`.
        {
            let mut script = rig.helper.script();
            script.entries[0]["browser"] = json!("failed");
            script.entries[0]["endReason"] = json!("sandbox");
        }
        rig.sessions.poll().await;
        assert!(rig.sessions.table().get(&session.id).is_none());
        let ended = &rig.sessions.table().snapshot(APP).ended[0];
        assert_eq!(
            (ended.reason, ended.detail.as_deref()),
            (EndReason::Exited, Some("sandbox"))
        );
        assert_eq!(
            RigJson::ended(ended),
            json!({"sessionId": session.id, "userId": 1, "reason": "exited",
                   "detail": "sandbox", "endedAt": ended.ended_at})
        );
        // The lease ended with the session's end, and the units were stopped.
        assert!(rig.hardware.leases().get(&lease.id).is_none());
        assert_eq!(
            rig.hardware.leases().snapshot(APP).ended[0].reason,
            LeaseEnd::SessionEnded
        );
        assert_eq!(rig.helper.asked("stop").len(), 1);
        let log = audit(&rig).await;
        let end = log.iter().find(|r| r.0 == "hardware.session.end").unwrap();
        assert_eq!(end.2, "exited (sandbox)");
    }

    #[tokio::test]
    async fn an_io_error_on_start_stops_the_units_by_name_a_refusal_does_not() {
        let rig = rig().await;
        let lease = lease(&rig, 1);
        rig.helper.script().drop_start = true;
        let r = refused(&rig, request(1, &lease)).await;
        assert_eq!(
            (r.code, r.detail.as_deref()),
            ("start_failed", Some("io_error"))
        );
        let starts = rig.helper.asked("start");
        let stops = rig.helper.asked("stop");
        assert_eq!(starts.len(), 1);
        assert_eq!(stops.len(), 1, "{stops:?}");
        assert_eq!(stops[0]["session"], starts[0]["session"]);
        assert_eq!(rig.sessions.table().held(), 0);
        // A definite refusal made nothing: no stop.
        rig.helper.script().drop_start = false;
        rig.helper.script().refuse = Some("no_pasta");
        let _ = refused(&rig, request(1, &lease)).await;
        assert_eq!(rig.helper.asked("stop").len(), 1);
    }

    #[tokio::test]
    async fn the_idle_poll_asks_the_helper_rarely_and_stops_what_rast_does_not_hold() {
        let rig = rig().await;
        rig.helper
            .script()
            .entries
            .push(json!({"session": "s00000000000000cc", "app": "browser",
            "user": 9, "state": "running", "net": "active", "browser": "active", "stream": "active",
            "addressesApplied": true}));
        // The table is empty: the first tick asks and stops the orphan.
        rig.sessions.poll().await;
        assert_eq!(rig.helper.script().statuses, 1);
        assert_eq!(rig.helper.asked("stop").len(), 1);
        // Ticks within the idle period do not ask again.
        rig.sessions.poll().await;
        rig.sessions.poll().await;
        assert_eq!(rig.helper.script().statuses, 1);
        // With a session running, every tick asks.
        let (_session, _) = started_for(&rig, 1).await;
        let before = rig.helper.script().statuses;
        rig.sessions.poll().await;
        rig.sessions.poll().await;
        assert_eq!(rig.helper.script().statuses, before + 2);
        // After the idle period an empty table asks again.
        let idle = self::rig().await;
        idle.sessions.poll().await;
        tokio::time::sleep(IDLE_STATUS_EVERY + Duration::from_millis(100)).await;
        idle.sessions.poll().await;
        assert_eq!(idle.helper.script().statuses, 2);
    }

    #[tokio::test]
    async fn rules_that_are_not_applied_end_the_session_with_addresses() {
        for value in [json!(false), Value::Null, json!("yes")] {
            let rig = rig().await;
            let (session, _) = started_for(&rig, 1).await;
            rig.helper.script().entries[0]["addressesApplied"] = value;
            rig.sessions.poll().await;
            assert!(rig.sessions.table().get(&session.id).is_none());
            let ended = &rig.sessions.table().snapshot(APP).ended[0];
            assert_eq!(
                (ended.reason, ended.detail.as_deref()),
                (EndReason::Exited, Some("addresses"))
            );
        }
        // An entry without the field (an older helper) ends too: fail closed.
        let rig = rig().await;
        let (session, _) = started_for(&rig, 1).await;
        rig.helper.script().entries[0]
            .as_object_mut()
            .unwrap()
            .remove("addressesApplied");
        rig.sessions.poll().await;
        assert!(rig.sessions.table().get(&session.id).is_none());
    }

    #[tokio::test]
    async fn too_much_disk_ends_the_session_with_disk() {
        let gib = 1u64 << 30;
        type Patch = Box<dyn Fn(&mut Script)>;
        let cases: Vec<(&str, Patch)> = vec![
            (
                "downloads",
                Box::new(move |s| s.entries[0]["downloadsBytes"] = json!(4 * gib + 1)),
            ),
            (
                "profile",
                Box::new(move |s| s.entries[0]["profileBytes"] = json!(8 * gib + 1)),
            ),
            (
                "truncated",
                Box::new(|s| s.entries[0]["usageTruncated"] = json!(true)),
            ),
            (
                "free 2 GiB",
                Box::new(move |s| {
                    s.disk = json!({"freeBytes": 2 * gib - 1, "totalBytes": 1000 * gib})
                }),
            ),
            (
                "free 2 %",
                Box::new(move |s| {
                    s.disk = json!({"freeBytes": 19 * gib, "totalBytes": 1000 * gib})
                }),
            ),
        ];
        for (what, patch) in cases {
            let rig = rig().await;
            let (session, _) = started_for(&rig, 1).await;
            patch(&mut rig.helper.script());
            rig.sessions.poll().await;
            assert!(rig.sessions.table().get(&session.id).is_none(), "{what}");
            let ended = &rig.sessions.table().snapshot(APP).ended[0];
            assert_eq!(
                (ended.reason, ended.detail.as_deref()),
                (EndReason::Exited, Some("disk")),
                "{what}"
            );
        }
        // Exactly at the limits is fine, and so is a status without numbers.
        let rig = rig().await;
        let (session, _) = started_for(&rig, 1).await;
        {
            let mut s = rig.helper.script();
            s.entries[0]["downloadsBytes"] = json!(4 * gib);
            s.entries[0]["profileBytes"] = json!(8 * gib);
            s.disk = json!({"freeBytes": 20 * gib, "totalBytes": 1000 * gib});
        }
        rig.sessions.poll().await;
        assert!(rig.sessions.table().get(&session.id).is_some());
        assert!(!disk_is_low(&json!({})));
        assert!(!disk_is_low(&json!({"freeBytes": 1})));
        // Small file systems: the 2 GiB floor decides.
        assert!(disk_is_low(
            &json!({"freeBytes": 2 * gib - 1, "totalBytes": 50 * gib})
        ));
        assert!(!disk_is_low(
            &json!({"freeBytes": 2 * gib, "totalBytes": 50 * gib})
        ));
    }

    #[tokio::test]
    async fn sessions_end_when_the_helper_stays_silent_three_looks_in_a_row() {
        let rig = rig().await;
        let (session, _) = started_for(&rig, 1).await;
        let working = rig.helper.client();
        let dead = || TerminalClient::new("/nonexistent/helper.sock");
        // Two failed looks, then an answer: the count starts again.
        rig.sessions.set_client_for_tests(dead());
        rig.sessions.poll().await;
        rig.sessions.poll().await;
        assert!(rig.sessions.table().get(&session.id).is_some());
        rig.sessions
            .set_client_for_tests(TerminalClient::new(&rig.helper.socket));
        rig.sessions.poll().await;
        rig.sessions.set_client_for_tests(dead());
        rig.sessions.poll().await;
        rig.sessions.poll().await;
        assert!(rig.sessions.table().get(&session.id).is_some());
        // The third in a row ends it: its disk and address checks are blind.
        rig.sessions.poll().await;
        assert!(rig.sessions.table().get(&session.id).is_none());
        let ended = &rig.sessions.table().snapshot(APP).ended[0];
        assert_eq!(
            (ended.reason, ended.detail.as_deref()),
            (EndReason::Exited, Some("helper"))
        );
        // The administrators' activity log says so.
        let log = audit(&rig).await;
        let end = log.iter().rfind(|r| r.0 == "hardware.session.end").unwrap();
        assert_eq!(end.2, "exited (helper)");
        // With no session running, failed looks end nothing and count nothing.
        rig.sessions.poll().await;
        rig.sessions.poll().await;
        rig.sessions.poll().await;
        drop(working);
    }

    #[tokio::test]
    async fn units_without_a_record_are_stopped_by_name() {
        let rig = rig().await;
        let (session, _) = started_for(&rig, 1).await;
        rig.helper.script().unrecorded = json!([
            {"session": "s00000000000000dd", "app": "browser", "units": ["net", "browser"]},
            // Ours is never stopped, whatever the list says.
            {"session": session.id, "app": "browser", "units": ["net"]},
            // An entry that is no use is passed over.
            {"session": 5},
        ]);
        rig.sessions.poll().await;
        let stops = rig.helper.asked("stop");
        assert_eq!(stops.len(), 1, "{stops:?}");
        assert_eq!(stops[0]["session"], "s00000000000000dd");
        assert_eq!(stops[0]["app"], "browser");
        assert!(rig.sessions.table().get(&session.id).is_some());
    }

    #[tokio::test]
    async fn the_start_carries_the_accounts_stamp() {
        let rig = rig().await;
        sqlx::query("UPDATE users SET created_at = 1780000000123 WHERE id = 2")
            .execute(&rig.sessions.db)
            .await
            .unwrap();
        let _ = started_for(&rig, 2).await;
        assert_eq!(rig.helper.asked("start")[0]["userStamp"], 1780000000123u64);
    }

    #[tokio::test]
    async fn a_device_revoke_names_the_administrator_as_actor() {
        let rig = rig().await;
        let (session, lease) = started_for(&rig, 1).await;
        let n = rig
            .sessions
            .end_for_leases(
                std::slice::from_ref(&lease),
                EndReason::Revoked,
                Some(&admin()),
            )
            .await;
        assert_eq!(n, 1);
        assert!(rig.sessions.table().get(&session.id).is_none());
        let log = audit(&rig).await;
        let end = log.iter().rfind(|r| r.0 == "hardware.session.end").unwrap();
        assert_eq!(
            (end.2.starts_with("revoked"), end.3.as_str()),
            (true, "boss")
        );
        // A lease with no session ends none.
        assert_eq!(
            rig.sessions
                .end_for_leases(&[lease], EndReason::Revoked, Some(&admin()))
                .await,
            0
        );
    }

    #[tokio::test]
    async fn too_few_system_uids_show_as_a_requirement_that_does_not_block_ready() {
        let mut status = good_requirements();
        status["systemUids"] = json!({"state": "missing", "code": "no_system_uids"});
        let req = build_requirements(Helper::Ok, Some(&status), false);
        assert_eq!(req.json["users"]["state"], "missing");
        assert!(req.ready);
        status["systemUids"] = json!({"state": "ok"});
        let req = build_requirements(Helper::Ok, Some(&status), false);
        assert_eq!(req.json["users"]["state"], "ok");
    }

    #[tokio::test]
    async fn exit_details_come_from_the_program_or_the_unit_that_died() {
        let alive = |net: &str, browser: &str, stream: &str, reason: Value| json!({"net": net, "browser": browser, "stream": stream, "endReason": reason});
        assert_eq!(
            exit_detail(&alive("active", "active", "active", Value::Null)),
            None
        );
        assert_eq!(
            exit_detail(&alive("active", "failed", "active", json!("display"))).as_deref(),
            Some("display")
        );
        assert_eq!(
            exit_detail(&alive("failed", "active", "active", Value::Null)).as_deref(),
            Some("uplink")
        );
        assert_eq!(
            exit_detail(&alive("active", "inactive", "active", Value::Null)).as_deref(),
            Some("crashed")
        );
        assert_eq!(
            exit_detail(&alive("active", "active", "failed", Value::Null)).as_deref(),
            Some("crashed")
        );
        // The mounted profile was not the folder the helper checked.
        assert_eq!(
            exit_detail(&alive(
                "active",
                "failed",
                "active",
                json!("profile-changed")
            ))
            .as_deref(),
            Some("profile-changed")
        );
        // A reason RAST does not know is not passed on.
        assert_eq!(
            exit_detail(&alive("active", "failed", "active", json!("secret-page"))).as_deref(),
            Some("crashed")
        );
    }

    #[tokio::test]
    async fn a_session_the_helper_lost_ends_and_one_it_holds_alone_is_stopped() {
        let rig = rig().await;
        let (session, _) = started_for(&rig, 1).await;
        {
            let mut script = rig.helper.script();
            // An orphan an earlier RAST left, and one that is still starting.
            script.entries.push(json!({"session": "s00000000000000aa", "app": "browser",
                "user": 9, "state": "running", "net": "inactive", "browser": "inactive", "stream": "inactive"}));
            script
                .entries
                .push(json!({"session": "s00000000000000bb", "app": "browser",
                "user": 9, "state": "starting"}));
        }
        rig.sessions.poll().await;
        assert!(
            rig.sessions.table().get(&session.id).is_some(),
            "ours is fine"
        );
        let stops = rig.helper.asked("stop");
        assert_eq!(stops.len(), 1, "{stops:?}");
        assert_eq!(stops[0]["session"], "s00000000000000aa");
        // The helper forgot ours (it restarted and swept).
        rig.helper.script().entries.clear();
        rig.sessions.poll().await;
        assert!(rig.sessions.table().get(&session.id).is_none());
        let ended = &rig.sessions.table().snapshot(APP).ended[0];
        assert_eq!(
            (ended.reason, ended.detail.as_deref()),
            (EndReason::Exited, Some("crashed"))
        );
        // A helper that does not answer changes nothing.
        let (second, _) = started_for(&rig, 1).await;
        rig.sessions
            .set_client_for_tests(TerminalClient::new("/nonexistent/helper.sock"));
        rig.sessions.poll().await;
        assert!(rig.sessions.table().get(&second.id).is_some());
    }

    #[tokio::test]
    async fn the_overview_waits_for_a_change_and_lists_what_ended() {
        let rig = rig().await;
        let first = rig
            .sessions
            .overview(APP, "pkg-browser", None, Duration::ZERO)
            .await
            .unwrap();
        assert_eq!(first["granted"], true);
        assert_eq!(first["kinds"], json!(["browser"]));
        assert_eq!(first["limits"]["perAccount"], 1);
        assert_eq!(first["limits"]["perServer"], 4);
        assert_eq!(first["limits"]["running"], 0);
        assert_eq!(first["limits"]["maxWidth"], 3840);
        assert_eq!(first["limits"]["maxHeight"], 2160);
        assert_eq!(first["limits"]["scales"], json!([1, 1.25, 1.5, 2]));
        assert_eq!(first["requirements"]["ready"], true);
        assert_eq!(first["requirements"]["helper"], "ok");
        assert_eq!(
            first["requirements"]["browser"],
            json!({"state": "ok", "name": "Google Chrome", "version": "158.0.8127.36"})
        );
        assert_eq!(first["requirements"]["network"], json!({"state": "ok"}));
        assert_eq!(first["requirements"]["audio"], json!({"state": "ok"}));
        assert_eq!(first["sessions"], json!([]));
        assert_eq!(first["ended"], json!([]));
        let revision = first["revision"].as_u64().unwrap();

        // The poll waits; a start wakes it with the session in the list.
        let waiting = {
            let sessions = rig.sessions.clone();
            tokio::spawn(async move {
                sessions
                    .overview(APP, "pkg-browser", Some(revision), Duration::from_secs(30))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!waiting.is_finished());
        let (session, _) = started_for(&rig, 1).await;
        let woke = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("woke")
            .unwrap()
            .unwrap();
        assert_eq!(woke["revision"].as_u64().unwrap(), revision + 1);
        assert_eq!(woke["sessions"][0]["sessionId"], session.id.as_str());
        assert_eq!(woke["limits"]["running"], 1);

        // An end wakes it again, with the reason.
        let revision = woke["revision"].as_u64().unwrap();
        let waiting = {
            let sessions = rig.sessions.clone();
            tokio::spawn(async move {
                sessions
                    .overview(APP, "pkg-browser", Some(revision), Duration::from_secs(30))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        rig.sessions
            .end_session(&session.id, EndReason::EndedByAdmin, None)
            .await;
        let woke = tokio::time::timeout(Duration::from_secs(2), waiting)
            .await
            .expect("woke")
            .unwrap()
            .unwrap();
        assert_eq!(woke["sessions"], json!([]));
        assert_eq!(woke["ended"][0]["sessionId"], session.id.as_str());
        assert_eq!(woke["ended"][0]["reason"], "ended-by-admin");
        assert_eq!(woke["ended"][0]["userId"], 1);
        assert!(woke["ended"][0].get("detail").is_none());
    }

    #[tokio::test]
    async fn a_clean_stop_ends_the_sessions_and_leaves_the_leases_to_the_lease_service() {
        let rig = rig().await;
        let (session, lease) = started_for(&rig, 1).await;
        rig.sessions.shutdown().await;
        assert!(rig.sessions.table().get(&session.id).is_none());
        assert_eq!(rig.helper.asked("stop").len(), 1);
        assert!(rig.hardware.leases().get(&lease.id).is_some());
        let log = audit(&rig).await;
        let end = log.iter().find(|r| r.0 == "hardware.session.end").unwrap();
        assert!(end.2.starts_with("rast-stopped after "), "{}", end.2);
        rig.hardware.shutdown().await;
        assert!(rig.hardware.leases().get(&lease.id).is_none());
    }

    #[test]
    fn the_requirements_read_as_people_do() {
        let ok = build_requirements(Helper::Ok, Some(&good_requirements()), false);
        assert!(ok.ready);
        assert_eq!(ok.json["audio"]["state"], "ok");
        // Sound is the one thing a session can do without.
        let mut quiet = good_requirements();
        quiet["pulseaudio"] = json!({"state": "missing"});
        let r = build_requirements(Helper::Ok, Some(&quiet), false);
        assert!(r.ready);
        assert_eq!(r.json["audio"]["need"], "pulseaudio");
        // Each of the others is a need with a sentence.
        for (key, area, need) in [
            ("browser", "browser", Some("chromium")),
            ("pasta", "network", Some("pasta")),
            ("nft", "network", Some("nftables")),
            ("ip", "network", None),
            ("xvfb", "display", Some("xvfb")),
            ("env", "media", None),
        ] {
            let mut status = good_requirements();
            status[key] = json!({"state": "missing"});
            let r = build_requirements(Helper::Ok, Some(&status), false);
            assert!(!r.ready, "{key}");
            assert_eq!(r.json["ready"], false);
            assert_eq!(r.json[area]["state"], "missing", "{key}");
            assert_eq!(
                r.json[area].get("need").and_then(Value::as_str),
                need,
                "{key}"
            );
            assert!(r.json[area]["message"]
                .as_str()
                .unwrap()
                .starts_with("An administrator"));
        }
        // A helper from before it reported `env` is not missing it.
        let mut older = good_requirements();
        older.as_object_mut().unwrap().remove("env");
        assert!(build_requirements(Helper::Ok, Some(&older), false).ready);
        let r = build_requirements(Helper::Ok, Some(&good_requirements()), true);
        assert!(!r.ready);
        assert_eq!(r.json["media"]["need"], "gst-base");
        // Without a usable helper nothing else is known.
        for helper in [Helper::Old, Helper::Off] {
            let r = build_requirements(helper, None, false);
            assert!(!r.ready);
            assert_eq!(r.json["helper"], helper.as_str());
            assert_eq!(r.json["browser"]["state"], "unknown");
        }
    }

    #[tokio::test]
    async fn the_server_zone_comes_from_etc_timezone_or_localtime() {
        let rig = rig().await;
        assert_eq!(rig.sessions.server_timezone(), "Europe/Berlin");
        let root = rig.dir.path().join("root");
        std::fs::remove_file(root.join("etc/timezone")).unwrap();
        assert_eq!(rig.sessions.server_timezone(), "UTC", "nothing says");
        std::os::unix::fs::symlink(
            "../usr/share/zoneinfo/Europe/Berlin",
            root.join("etc/localtime"),
        )
        .unwrap();
        assert_eq!(rig.sessions.server_timezone(), "Europe/Berlin");
        // A name that is no file of the zone database is not taken.
        std::fs::write(root.join("etc/timezone"), "Nowhere/Land\n").unwrap();
        assert_eq!(rig.sessions.server_timezone(), "Europe/Berlin");
    }

    /// The table's draft helper builds sessions that the helper tests need
    /// not: this keeps its use of the shared fixtures in one place.
    struct RigJson;

    impl RigJson {
        fn ended(ended: &Ended) -> Value {
            Sessions::ended_json(ended)
        }
    }

    #[test]
    fn the_shared_fixtures_agree_with_the_table() {
        let d = draft(APP, 1, "l");
        assert_eq!(d.app_id, APP);
        assert_eq!(started().browser_uid, 976);
    }
}
