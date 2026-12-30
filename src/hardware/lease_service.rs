//! What ties the lease table to the rest of RAST (see
//! `docs/BROWSER-DESIGN.md` §17.5 to §17.8): device views from the inventory,
//! the probe, the GPU sampler's cache, the grants and the slot settings;
//! leasing and releasing with their activity-log entries; the ends that RAST
//! notices itself (a server that stopped or restarted, an account that lost
//! the app, a device that left, an uninstalled package, a clean shutdown);
//! and the broker task that publishes `hardware.leases`.
//!
//! The broker reads the sampler's cache and never opens a device: a lease
//! alone keeps no GPU awake (§17.8).

use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::Duration,
};

use serde_json::json;

use super::{
    broker::{device_views, DeviceKind, DeviceView, Refusal, Request, ViewInputs},
    detect::Inventory,
    grants,
    inspect::merge_v4l2,
    leases::{Denied, EndReason, Holder, Lease, Release},
    video::{Codec, VideoResult},
    Hardware,
};
use crate::{
    audit::{self, AuditLog},
    auth::{AuthUser, Role},
    error::AppError,
    events::{EventBus, EventScope},
    monitor::gpu::{public_labels, GpuSampler, GpuView},
    state::AppState,
};

/// Published to administrators when a lease starts or ends or slots change;
/// at most one per second.
pub const LEASES_EVENT: &str = "hardware.leases";
/// Published to administrators when a grant changes or a package with
/// grants is uninstalled.
pub const GRANTS_EVENT: &str = "hardware.grants";
/// A refusal is written to the activity log once per app, account and code
/// in this many milliseconds.
const REFUSAL_WINDOW_MS: i64 = 60_000;
/// The refusal memory keeps at most this many entries, and at most
/// [`REFUSALS_PER_APP`] of one app; only stale entries (a minute old) go.
const REFUSALS_MAX: usize = 1024;
const REFUSALS_PER_APP: usize = 64;
/// The least time between two `hardware.leases` events.
const PUBLISH_EVERY: Duration = Duration::from_secs(1);
/// Leases are checked against their device this often.
const DEVICE_SWEEP: Duration = Duration::from_secs(10);
/// Leases are checked against their account's access this often.
const ACCESS_SWEEP: Duration = Duration::from_secs(60);
/// The reason a clean RAST stop writes for the leases it ends.
pub const RAST_STOPPED: &str = "rast-stopped";

/// What the broker reads from the GPU sampler.
pub struct Sampling {
    pub sampler: Arc<GpuSampler>,
    pub interval: Duration,
}

/// The refusals the activity log holds this minute: app, account and code
/// to the time of the entry.
pub type Refusals = HashMap<(String, i64, &'static str), i64>;

/// Why a lease was not made.
#[derive(Debug)]
pub enum LeaseError {
    /// RAST has no probe result yet.
    Pending,
    /// The app holds 32 leases, or 2 for this account.
    TooMany,
    Refused(Refusal),
    Internal(AppError),
}

/// What the broker sees of the inventory, the probe and the sampler.
struct Sources {
    /// With the helper's V4L2 answer merged in.
    inventory: Inventory,
    video: Vec<VideoResult>,
    /// The probe has an answer (a failed or missing one leaves leases as
    /// they are).
    answered: bool,
    gpus: Vec<GpuView>,
    sample_age: Option<Duration>,
}

impl Sources {
    fn views(
        &self,
        granted: &[String],
        slots: &BTreeMap<String, u32>,
        used: &BTreeMap<String, u32>,
    ) -> Vec<DeviceView> {
        device_views(
            &self.inventory,
            &ViewInputs {
                video: &self.video,
                gpus: &self.gpus,
                sample_age: self.sample_age,
                granted,
                slots,
                used,
            },
        )
    }
}

/// A device as the administrator's page shows it.
#[derive(Debug, Clone)]
pub struct AdminDevice {
    pub view: DeviceView,
    /// The model, or `CPU · 6 cores`.
    pub label: String,
    /// Why the device encodes nothing (the probe's hint or error).
    pub message: Option<String>,
    pub default_slots: u32,
    /// How many apps may use it.
    pub apps: usize,
}

/// The probe's hint (or error) for a device that confirmed no encode.
fn device_message(sources: &Sources, view: &DeviceView) -> Option<String> {
    use super::video::{Api, Direction};
    let mut rows = sources.video.iter().filter(|r| {
        r.direction == Direction::Encode
            && match view.kind {
                DeviceKind::Gpu => r.pci_address.as_deref() == Some(view.key.as_str()),
                DeviceKind::V4l2 => {
                    r.api == Api::V4l2 && r.device.rsplit('/').next() == Some(view.key.as_str())
                }
                DeviceKind::Cpu => r.api == Api::Software && r.device == "cpu",
            }
    });
    rows.find_map(|r| r.hint.clone().or_else(|| r.error.clone()))
        .or_else(|| {
            (!view.available)
                .then(|| "This device has no usable render node or driver.".to_string())
        })
}

fn codec_name(codec: Codec) -> &'static str {
    match codec {
        Codec::H264 => "H.264",
        Codec::Hevc => "HEVC",
        Codec::Av1 => "AV1",
    }
}

/// "45 s", "12 min", "3 h 5 min".
pub(crate) fn duration_text(millis: i64) -> String {
    let secs = (millis / 1000).max(0);
    if secs < 60 {
        format!("{secs} s")
    } else if secs < 3600 {
        format!("{} min", secs / 60)
    } else {
        format!("{} h {} min", secs / 3600, secs % 3600 / 60)
    }
}

impl Hardware {
    /// The lease table.
    pub fn leases(&self) -> &super::leases::SharedLeases {
        &self.leases
    }

    /// Lets uninstalls and grant changes reach the browser sessions (set
    /// once at start; a second call changes nothing).
    pub fn attach_sessions(&self, sessions: &Arc<crate::sessions::service::Sessions>) {
        let _ = self.sessions.set(Arc::downgrade(sessions));
    }

    /// Lets the install report see which apps declare browser sessions (set
    /// once at start; a second call changes nothing).
    pub fn attach_apps(&self, apps: &crate::apphost::AppHost) {
        let _ = self.apps.set(apps.clone());
    }

    /// Tests: the session needs the report treats as missing, in place of
    /// the session service's requirements.
    #[doc(hidden)]
    pub fn set_session_needs_for_tests(&self, needs: Vec<super::needs::NeedId>) {
        *self
            .session_needs_for_tests
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(needs);
    }

    /// Whether an installed app declares `app.server.sessions`.
    fn declares_sessions(&self) -> bool {
        self.apps.get().is_some_and(|apps| {
            apps.list().iter().any(|app| {
                app.spec
                    .server
                    .as_ref()
                    .is_some_and(|server| server.sessions.is_some())
            })
        })
    }

    /// The session needs that are missing, while an installed app declares
    /// `app.server.sessions` (none otherwise): the `need` of each row of the
    /// session service's requirements that says `missing`.
    pub(crate) async fn session_needs(&self) -> Vec<super::needs::NeedId> {
        if !self.declares_sessions() {
            return Vec::new();
        }
        if let Some(needs) = self
            .session_needs_for_tests
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return needs;
        }
        match self.sessions() {
            Some(sessions) => {
                super::needs::missing_session_needs(&sessions.requirements(false).await.json)
            }
            None => Vec::new(),
        }
    }

    fn sessions(&self) -> Option<Arc<crate::sessions::service::Sessions>> {
        self.sessions.get().and_then(std::sync::Weak::upgrade)
    }

    /// True when the probe answered and found no GStreamer: a session's
    /// stream program needs it. An unanswered probe says nothing.
    pub fn gstreamer_missing(&self) -> bool {
        let shared = self.lock();
        shared
            .probe
            .answer
            .as_ref()
            .is_some_and(|a| a.tools.gstreamer.is_none())
    }

    /// Gives the broker the GPU sampler's cache and its interval (set once
    /// at start; a second call changes nothing).
    pub fn attach_sampler(&self, sampler: Arc<GpuSampler>, interval_secs: u64) {
        let _ = self.sampling.set(Sampling {
            sampler,
            interval: Duration::from_secs(interval_secs.max(1)),
        });
    }

    /// A reading of the sampler older than this counts for nothing: two of
    /// its intervals.
    fn max_sample_age(&self) -> Duration {
        self.sampling
            .get()
            .map(|s| s.interval * 2)
            .unwrap_or(Duration::from_secs(120))
    }

    /// The probe's state (`waiting`, `done`, …) and when the last scan
    /// ended.
    pub fn probe_summary(&self) -> (String, Option<i64>) {
        let shared = self.lock();
        (shared.probe.state.clone(), shared.scanned_at)
    }

    /// True until RAST has a probe result: the first start, or new drivers.
    fn pending(&self) -> bool {
        let shared = self.lock();
        shared.probe.answer.is_none() && shared.probe.state == "waiting"
    }

    /// What is known now; nothing is read from disk.
    fn known_sources(&self) -> Option<Sources> {
        let (inventory, answer) = {
            let shared = self.lock();
            (shared.inventory.clone()?, shared.probe.answer.clone())
        };
        let mut inventory = (*inventory).clone();
        if let Some(answer) = &answer {
            merge_v4l2(&mut inventory.v4l2, &answer.v4l2);
        }
        let (gpus, sample_age) = match self.sampling.get() {
            Some(s) => (s.sampler.gpus(), s.sampler.age()),
            None => (Vec::new(), None),
        };
        Some(Sources {
            inventory,
            video: answer.as_ref().map(|a| a.video.clone()).unwrap_or_default(),
            answered: answer.is_some(),
            gpus,
            sample_age,
        })
    }

    /// The same, reading the inventory first when it is missing.
    async fn sources(&self) -> Sources {
        let _ = self.inventory().await;
        self.known_sources().unwrap_or_else(|| Sources {
            inventory: Inventory::read(std::path::Path::new("/nonexistent"), Default::default()),
            video: Vec::new(),
            answered: false,
            gpus: Vec::new(),
            sample_age: None,
        })
    }

    /// The devices granted to the app, as the app sees them: vendor-level
    /// labels, with the slots no lease holds.
    pub async fn granted_devices(
        &self,
        app_id: &str,
        package_id: &str,
    ) -> Result<Vec<DeviceView>, AppError> {
        let granted = grants::devices_for(&self.db, app_id, package_id).await?;
        if granted.is_empty() {
            return Ok(Vec::new());
        }
        let slots = grants::slot_settings(&self.db).await;
        let sources = self.sources().await;
        let mut views = sources.views(&granted, &slots, &self.leases.used());
        let order: Vec<(String, String)> = views
            .iter()
            .filter(|v| v.kind == DeviceKind::Gpu)
            .map(|v| (v.id.clone(), v.vendor.clone().unwrap_or_default()))
            .collect();
        let labels = public_labels(&order);
        for view in &mut views {
            if let Some(label) = labels.get(&view.id) {
                view.label = label.clone();
            }
        }
        views.retain(|v| v.granted);
        Ok(views)
    }

    /// The label every account sees for a device: the vendor ("Intel GPU",
    /// numbered when a vendor repeats), `CPU` for the CPU, or a generic
    /// name for a device that is not known.
    pub async fn public_device_label(&self, key: &str) -> String {
        let sources = self.sources().await;
        let views = sources.views(&[], &BTreeMap::new(), &BTreeMap::new());
        let order: Vec<(String, String)> = views
            .iter()
            .filter(|v| v.kind == DeviceKind::Gpu)
            .map(|v| (v.id.clone(), v.vendor.clone().unwrap_or_default()))
            .collect();
        let labels = public_labels(&order);
        match views.iter().find(|v| v.key == key) {
            Some(view) if view.kind == DeviceKind::Gpu => labels
                .get(&view.id)
                .cloned()
                .unwrap_or_else(|| "GPU".to_string()),
            Some(view) if view.kind == DeviceKind::Cpu => "CPU".to_string(),
            _ => "Video device".to_string(),
        }
    }

    /// The name administrators know a device by (the model of a GPU), or
    /// the key itself when the device is not known.
    pub async fn device_label(&self, key: &str) -> String {
        let sources = self.sources().await;
        sources
            .views(&[], &BTreeMap::new(), &BTreeMap::new())
            .into_iter()
            .find(|v| v.key == key)
            .map(|v| v.label)
            .unwrap_or_else(|| key.to_string())
    }

    /// Every device as administrators see it: the model name (`CPU · 6
    /// cores` for the CPU), what it confirmed, why it encodes nothing, its
    /// slots with the default, and how many apps may use it.
    pub async fn admin_devices(&self) -> Vec<AdminDevice> {
        let sources = self.sources().await;
        let slots = grants::slot_settings(&self.db).await;
        let rows = grants::list(&self.db).await.unwrap_or_default();
        let cores = sources.inventory.cpu.cores.max(1);
        sources
            .views(&[], &slots, &self.leases.used())
            .into_iter()
            .map(|view| {
                let apps = rows.iter().filter(|g| g.device == view.key).count();
                let message = if view.encode.is_empty() {
                    device_message(&sources, &view)
                } else {
                    None
                };
                let label = if view.kind == DeviceKind::Cpu {
                    format!("CPU · {cores} core{}", if cores == 1 { "" } else { "s" })
                } else {
                    view.label.clone()
                };
                AdminDevice {
                    default_slots: super::broker::effective_slots(None, view.kind, cores),
                    label,
                    message,
                    apps,
                    view,
                }
            })
            .collect()
    }

    /// An audit entry for an account: its id and name (an account that is
    /// gone keeps the id out).
    pub(crate) async fn account_log(&self, action: &str, user_id: i64) -> AuditLog {
        let name: Option<String> = sqlx::query_scalar("SELECT username FROM users WHERE id = ?")
            .bind(user_id)
            .fetch_optional(&self.db)
            .await
            .ok()
            .flatten();
        let mut log = AuditLog::new(action);
        if let Some(name) = name {
            log.user_id = Some(user_id);
            log.username = name;
        }
        log
    }

    /// Leases a device for the app: the broker chooses under the table's
    /// lock, and the start is written to the activity log.
    pub async fn lease(&self, holder: &Holder, request: &Request) -> Result<Lease, LeaseError> {
        let granted = grants::devices_for(&self.db, &holder.app_id, &holder.package_id)
            .await
            .map_err(LeaseError::Internal)?;
        if granted.is_empty() {
            return Err(LeaseError::Refused(Refusal::NotGranted));
        }
        super::broker::check_request(request).map_err(LeaseError::Refused)?;
        if self.pending() {
            return Err(LeaseError::Pending);
        }
        let slots = grants::slot_settings(&self.db).await;
        let sources = self.sources().await;
        let lease = self
            .leases
            .acquire(holder, request, self.max_sample_age(), |used| {
                sources.views(&granted, &slots, used)
            })
            .map_err(|denied| match denied {
                Denied::TooMany => LeaseError::TooMany,
                Denied::Refused(refusal) => LeaseError::Refused(refusal),
            })?;
        // An administrator may have taken the grant back since the first
        // read: the lease then ends with it, as if it never started.
        let still = grants::devices_for(&self.db, &holder.app_id, &holder.package_id)
            .await
            .map(|now| now.contains(&lease.device_key));
        if !matches!(still, Ok(true)) {
            self.leases.end_lease(&lease.id, EndReason::Revoked);
            return Err(match still {
                Err(e) => LeaseError::Internal(e),
                _ => LeaseError::Refused(Refusal::NotGranted),
            });
        }
        // The entry is filed under the account, which reads its own entries:
        // the label is the one every account sees.
        let label = self.public_device_label(&lease.device_key).await;
        let log = self
            .account_log("hardware.lease.start", lease.user_id)
            .await
            .object("app", lease.app_id.clone())
            .detail(format!(
                "{} {}×{} at {} fps on {} ({})",
                codec_name(lease.codec),
                lease.width,
                lease.height,
                lease.fps,
                label,
                lease.api.as_str()
            ));
        audit::record_with_events(&self.db, &self.events, log).await;
        Ok(lease)
    }

    /// Writes a refused request to the activity log as a failure with its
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
            // Room for the new entry: stale entries go. An app at its own
            // share with every entry fresh (or a full memory) logs nothing
            // more this minute, so one app cannot crowd out the others and
            // each key is still logged once a minute.
            if seen.len() >= REFUSALS_PER_APP {
                seen.retain(|_, at| now - *at < REFUSAL_WINDOW_MS);
            }
            if seen.len() >= REFUSALS_MAX
                || seen.keys().filter(|k| k.0 == app_id).count() >= REFUSALS_PER_APP
            {
                return;
            }
            seen.insert(key, now);
        }
        let log = self
            .account_log("hardware.lease.start", user_id)
            .await
            .object("app", app_id.to_string())
            .failure()
            .detail(code);
        audit::record_with_events(&self.db, &self.events, log).await;
    }

    /// The app's own `DELETE`; an ended lease is written to the activity
    /// log.
    pub async fn release(&self, app_id: &str, lease_id: &str) -> Release {
        let release = self.leases.release(app_id, lease_id);
        if let Release::Ended(lease) = &release {
            self.ended(
                std::slice::from_ref(lease),
                EndReason::Released.as_str(),
                None,
            )
            .await;
        }
        release
    }

    /// Writes `hardware.lease.end` for each lease: the account is the
    /// actor, the administrator for `revoked` and `ended-by-admin`.
    pub async fn ended(&self, leases: &[Lease], reason: &str, actor: Option<&AuthUser>) {
        let now = crate::db::now_ms();
        for lease in leases {
            let mut log = match actor {
                Some(admin) => AuditLog::new("hardware.lease.end").actor(admin),
                None => self.account_log("hardware.lease.end", lease.user_id).await,
            };
            log = log.object("app", lease.app_id.clone()).detail(format!(
                "{reason} after {}",
                duration_text(now - lease.started_at)
            ));
            audit::record_with_events(&self.db, &self.events, log).await;
        }
    }

    /// The app's server stopped or runs under another pid: its leases end.
    /// Called from the supervisor's status update.
    pub fn server_changed(self: &Arc<Self>, app_id: &str, current_pid: Option<u32>) {
        let ended = self.leases.end_server_changed(app_id, current_pid);
        if ended.is_empty() {
            return;
        }
        let this = self.clone();
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        handle.spawn(async move {
            this.ended(&ended, EndReason::ServerStopped.as_str(), None)
                .await;
        });
    }

    /// A package with no version left: the grants made for it go, and each
    /// of its apps (those of the removed manifest and any app id its grants
    /// name, from earlier versions) is revoked as by [`Self::revoke_app`].
    pub async fn revoke_package(&self, package_id: &str, app_ids: &[String], actor: &AuthUser) {
        let mut ids: Vec<String> = app_ids.to_vec();
        match grants::apps_of_package(&self.db, package_id).await {
            Ok(named) => ids.extend(named),
            Err(error) => {
                tracing::warn!(%error, package = package_id, "cannot read hardware grants")
            }
        }
        match grants::sessions_apps_of_package(&self.db, package_id).await {
            Ok(named) => ids.extend(named),
            Err(error) => {
                tracing::warn!(%error, package = package_id, "cannot read sessions grants")
            }
        }
        match grants::webapps_apps_of_package(&self.db, package_id).await {
            Ok(named) => ids.extend(named),
            Err(error) => {
                tracing::warn!(%error, package = package_id, "cannot read web apps grants")
            }
        }
        match grants::engine_apps_of_package(&self.db, package_id).await {
            Ok(named) => ids.extend(named),
            Err(error) => {
                tracing::warn!(%error, package = package_id, "cannot read app engine grants")
            }
        }
        ids.sort();
        ids.dedup();
        for app_id in &ids {
            self.revoke_app(app_id, actor).await;
        }
        if let Err(error) = grants::remove_package(&self.db, package_id).await {
            tracing::warn!(%error, package = package_id, "cannot remove hardware grants");
        }
        if let Err(error) = grants::remove_sessions_of_package(&self.db, package_id).await {
            tracing::warn!(%error, package = package_id, "cannot remove sessions grants");
        }
        if let Err(error) = grants::remove_webapps_of_package(&self.db, package_id).await {
            tracing::warn!(%error, package = package_id, "cannot remove web apps grants");
        }
        if let Err(error) = grants::remove_engine_of_package(&self.db, package_id).await {
            tracing::warn!(%error, package = package_id, "cannot remove app engine grants");
        }
    }

    /// An uninstalled package's app: its grants go, its leases and sessions
    /// end (`revoked`), and `hardware.revoke` goes to the activity log under
    /// whoever uninstalled it. Does nothing when the app had none of them.
    pub async fn revoke_app(&self, app_id: &str, actor: &AuthUser) {
        let devices = match grants::remove_app(&self.db, app_id).await {
            Ok(devices) => devices,
            Err(error) => {
                tracing::warn!(%error, app = app_id, "cannot remove hardware grants");
                Vec::new()
            }
        };
        let sessions_grant = grants::take_back_sessions(&self.db, app_id)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, app = app_id, "cannot remove the sessions grant");
                false
            });
        let webapps_grant = grants::take_back_webapps(&self.db, app_id)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, app = app_id, "cannot remove the web apps grant");
                false
            });
        // The apps it ran keep running: the package that comes next may
        // adopt them, and Web Apps may take them back.
        let engine_grant = grants::take_back_engine(&self.db, app_id)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%error, app = app_id, "cannot remove the app engine grant");
                false
            });
        // The leases first, so the sessions' own end does not give them
        // another reason.
        let ended = self.leases.end_app(app_id, EndReason::Revoked);
        let ended_sessions = match self.sessions() {
            Some(sessions) => {
                sessions
                    .end_app(app_id, crate::sessions::EndReason::Revoked, Some(actor))
                    .await
            }
            None => 0,
        };
        if devices.is_empty()
            && ended.is_empty()
            && !sessions_grant
            && !webapps_grant
            && !engine_grant
            && ended_sessions == 0
        {
            return;
        }
        let mut names = Vec::new();
        if sessions_grant {
            names.push("Browser sessions".to_string());
        }
        if webapps_grant {
            names.push("Web apps".to_string());
        }
        if engine_grant {
            names.push("Run web apps".to_string());
        }
        for key in &devices {
            names.push(self.device_label(key).await);
        }
        let mut detail = names.join(", ");
        let mut counts = Vec::new();
        if !ended.is_empty() {
            counts.push(format!(
                "{} lease{} ended",
                ended.len(),
                if ended.len() == 1 { "" } else { "s" }
            ));
        }
        if ended_sessions > 0 {
            counts.push(format!(
                "{ended_sessions} session{} ended",
                if ended_sessions == 1 { "" } else { "s" }
            ));
        }
        if !counts.is_empty() {
            if !detail.is_empty() {
                detail.push_str("; ");
            }
            detail.push_str(&counts.join("; "));
        }
        let log = AuditLog::new("hardware.revoke")
            .actor(actor)
            .object("app", app_id.to_string())
            .detail(detail);
        audit::record_with_events(&self.db, &self.events, log).await;
        self.ended(&ended, EndReason::Revoked.as_str(), Some(actor))
            .await;
        self.publish_grants(app_id);
    }

    /// A clean RAST stop: every open lease ends, and the activity log says
    /// `rast-stopped`.
    pub async fn shutdown(&self) {
        let ended = self
            .leases
            .end_unserved(EndReason::ServerStopped, |_| false);
        self.ended(&ended, RAST_STOPPED, None).await;
    }

    /// Ends the leases whose device left the inventory, became unavailable
    /// (a driver mismatch, or the sampler's `unavailable`) or confirms the
    /// codec no more. A probe without an answer (helper off, a failed scan)
    /// leaves leases as they are.
    pub async fn sweep_devices(&self) {
        if self.leases.all().is_empty() {
            return;
        }
        let Some(sources) = self.known_sources() else {
            return;
        };
        if !sources.answered {
            return;
        }
        let views = sources.views(&[], &BTreeMap::new(), &BTreeMap::new());
        let ended = self.leases.end_unserved(EndReason::DeviceGone, |lease| {
            views.iter().any(|v| {
                v.key == lease.device_key
                    && v.available
                    && v.state != Some(crate::monitor::gpu::State::Unavailable)
                    && v.encode
                        .iter()
                        .any(|e| e.api == lease.api && e.codec == lease.codec)
            })
        });
        self.ended(&ended, EndReason::DeviceGone.as_str(), None)
            .await;
    }

    /// Tells open pages of administrators that the leases changed.
    pub fn publish_leases(&self) {
        publish_leases(&self.events, &self.leases);
    }

    /// Tells open pages of administrators that an app's grants changed.
    pub fn publish_grants(&self, app_id: &str) {
        self.events
            .publish_scoped(GRANTS_EVENT, EventScope::Admin, json!({ "appId": app_id }));
    }

    /// Fills the inventory and the probe as a scan would: for tests of
    /// code that needs devices.
    #[doc(hidden)]
    pub fn seed_for_tests(&self, inventory: Inventory, answer: super::probe::Answer) {
        let mut shared = self.lock();
        shared.inventory = Some(Arc::new(inventory));
        shared.probe = super::ProbeView {
            state: answer.state.clone(),
            message: answer.message.clone(),
            from_cache: false,
            answer: Some(Arc::new(answer)),
        };
        shared.scanned_at = Some(crate::db::now_ms());
    }

    /// Takes the stored probe as the current one when its fingerprint fits
    /// the inventory, so leases are served from the first second of a start
    /// with a cached probe.
    pub async fn adopt_cached_probe(&self) {
        let Some(inventory) = self.lock().inventory.clone() else {
            return;
        };
        let Some(stored) = self.stored().await else {
            return;
        };
        if stored.fingerprint != inventory.fingerprint || stored.probe.format != super::PROBE_FORMAT
        {
            return;
        }
        let mut shared = self.lock();
        if shared.probe.answer.is_none() && !shared.scanning {
            shared.probe = super::ProbeView {
                state: stored.probe.state.clone(),
                message: stored.probe.message.clone(),
                from_cache: true,
                answer: Some(Arc::new(stored.probe.clone())),
            };
        }
    }
}

fn publish_leases(events: &EventBus, leases: &super::leases::Leases) {
    events.publish_scoped(
        LEASES_EVENT,
        EventScope::Admin,
        json!({ "revision": leases.revision(), "used": leases.used() }),
    );
}

/// Ends the leases of accounts that no longer may open their app: the
/// account is gone or turned off, or the app is closed to it.
pub async fn sweep_access(state: &AppState) {
    let leases = state.hardware.leases();
    for app_id in leases.apps() {
        // An app RAST no longer has (uninstalled or replaced by a sync that
        // dropped it): its server is gone, and so are its leases.
        let Some(app) = state.apps.get(&app_id) else {
            let ended = leases.end_app(&app_id, EndReason::ServerStopped);
            state
                .hardware
                .ended(&ended, EndReason::ServerStopped.as_str(), None)
                .await;
            continue;
        };
        for user_id in leases.users_of(&app_id) {
            if account_may_open(state, user_id, &app).await {
                continue;
            }
            let ended = leases.end_user(user_id, Some(&app_id), EndReason::AccessLost);
            state
                .hardware
                .ended(&ended, EndReason::AccessLost.as_str(), None)
                .await;
        }
    }
}

/// False when the account is gone, turned off or may not open the app (the
/// rule every route that acts for an account uses: `proxy::may_open`, so an
/// admin-only window is closed to the others). A database error counts as
/// "may", so a hiccup ends nothing.
async fn account_may_open(state: &AppState, user_id: i64, app: &crate::apphost::App) -> bool {
    let row = sqlx::query_as::<_, (String, String, String, i64, i64)>(
        "SELECT username, display_name, role, active, quota_bytes FROM users WHERE id = ?",
    )
    .bind(user_id)
    .fetch_optional(&state.db)
    .await;
    let (username, display_name, role, active, quota_bytes) = match row {
        Ok(Some(row)) => row,
        Ok(None) => return false,
        Err(_) => return true,
    };
    if active == 0 {
        return false;
    }
    let user = AuthUser {
        id: user_id,
        username,
        display_name,
        role: Role::parse(&role).unwrap_or(Role::User),
        session_id: String::new(),
        quota_bytes,
        must_change_password: false,
        visit: None,
    };
    crate::apphost::proxy::may_open(state, &user, app)
        .await
        .unwrap_or(true)
}

/// The broker's task, in `rast serve`: ends leases whose account lost the
/// app (at once on `access.changed` and `user.changed`, and every minute),
/// checks devices every few seconds, and publishes `hardware.leases` at most
/// once a second.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let hardware = state.hardware.clone();
        let mut events = state.events.subscribe();
        let mut changes = hardware.leases().subscribe();
        let mut access_tick = tokio::time::interval(ACCESS_SWEEP);
        let mut device_tick = tokio::time::interval(DEVICE_SWEEP);
        access_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        device_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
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
                event = events.recv() => match event {
                    Ok(event) if matches!(event.kind.as_str(), "access.changed" | "user.changed") => {
                        sweep_access(&state).await;
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        sweep_access(&state).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                },
                _ = access_tick.tick() => sweep_access(&state).await,
                _ = device_tick.tick() => hardware.sweep_devices().await,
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
                    hardware.publish_leases();
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        events::EventBus,
        hardware::{leases::Holder, probe::Answer, tests::fixture_root, Memory},
        monitor::gpu::{GpuView, State, Vendor},
    };

    struct Rig {
        hardware: Arc<Hardware>,
        events: EventBus,
        address: String,
        _dir: tempfile::TempDir,
    }

    fn answer(rows: serde_json::Value) -> Answer {
        serde_json::from_value(json!({
            "ok": true, "format": super::super::PROBE_FORMAT, "state": "done", "message": null,
            "startedAt": 1000, "finishedAt": 2000, "tools": {"gstreamer": "1.28.2"},
            "nvml": null, "v4l2": [], "video": rows, "units": 3, "skipped": 0
        }))
        .expect("answer")
    }

    fn row(
        device: &str,
        address: Option<&str>,
        api: &str,
        codec: &str,
        element: &str,
    ) -> serde_json::Value {
        json!({
            "device": device, "pciAddress": address, "api": api, "codec": codec,
            "direction": "encode", "element": element, "confirmed": true,
            "failure": null, "error": null, "hint": null, "ms": 600, "bytes": 1000
        })
    }

    async fn rig(case: &str) -> Rig {
        rig_with(case, None).await
    }

    async fn rig_with(case: &str, client: Option<crate::terminal::TerminalClient>) -> Rig {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::db::connect(&dir.path().join("rast.db"), 1)
            .await
            .expect("database");
        for id in 1..=3i64 {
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
        let events = EventBus::new();
        let hardware = Arc::new(Hardware::build(
            db,
            events.clone(),
            fixture_root(case),
            Some(Memory {
                total_bytes: 8 << 30,
                swap_total_bytes: 0,
            }),
            client,
        ));
        let inventory = Inventory::read(
            &fixture_root(case),
            Memory {
                total_bytes: 8 << 30,
                swap_total_bytes: 0,
            },
        );
        let address = inventory
            .gpus
            .first()
            .map(|g| g.pci_address.clone())
            .unwrap_or_default();
        let rows = json!([
            row(
                "/dev/dri/renderD128",
                Some(&address),
                "vaapi",
                "h264",
                "vah264enc"
            ),
            row("cpu", None, "software", "h264", "x264enc"),
        ]);
        hardware.seed_for_tests(inventory, answer(rows));
        Rig {
            hardware,
            events,
            address,
            _dir: dir,
        }
    }

    fn holder(app: &str, user: i64, pid: u32) -> Holder {
        Holder {
            app_id: app.into(),
            package_id: format!("pkg-{app}"),
            server_pid: pid,
            user_id: user,
        }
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

    async fn allow(rig: &Rig, app: &str, key: &str) {
        grants::allow(&rig.hardware.db, app, &format!("pkg-{app}"), key, None)
            .await
            .expect("grant");
    }

    async fn audit_actions(rig: &Rig) -> Vec<(String, String, String)> {
        sqlx::query_as(
            "SELECT action, result, detail FROM audit_logs WHERE action LIKE 'hardware.%' ORDER BY id",
        )
        .fetch_all(&rig.hardware.db)
        .await
        .expect("audit")
    }

    #[tokio::test]
    async fn device_views_from_the_intel_fixture() {
        let rig = rig("intel-igpu").await;
        allow(&rig, "browser", &rig.address).await;
        let views = rig
            .hardware
            .granted_devices("browser", "pkg-browser")
            .await
            .expect("views");
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].id, "gpu0");
        assert_eq!(views[0].label, "Intel GPU", "vendor level for apps");
        assert_eq!(views[0].encode.len(), 1);
        assert_eq!(views[0].slots, 4);
        // The administrators' label is the model's.
        assert_ne!(rig.hardware.device_label(&rig.address).await, "Intel GPU");
        // Another app's grant is not this app's.
        assert!(rig
            .hardware
            .granted_devices("other", "pkg-other")
            .await
            .unwrap()
            .is_empty());
        // The CPU needs a grant too.
        allow(&rig, "browser", "cpu").await;
        let views = rig
            .hardware
            .granted_devices("browser", "pkg-browser")
            .await
            .unwrap();
        assert_eq!(views.len(), 2);
    }

    #[tokio::test]
    async fn the_sampler_state_reaches_the_broker() {
        let rig = rig("intel-igpu").await;
        let sampler = GpuSampler::new();
        rig.hardware.attach_sampler(sampler.clone(), 5);
        allow(&rig, "browser", &rig.address).await;
        let mut view = GpuView::new("gpu0".into(), &rig.address, Vendor::Intel, "GPU".into());
        view.state = State::Unavailable;
        sampler.store(vec![view.clone()], 1);
        let lease = rig
            .hardware
            .lease(&holder("browser", 1, 10), &request())
            .await;
        assert!(
            matches!(lease, Err(LeaseError::Refused(Refusal::NoEncoder))),
            "an unavailable GPU is no candidate: {lease:?}"
        );
        // A busy encoder reads as full.
        view.state = State::Awake;
        view.encoder_percent = Some(95.0);
        sampler.store(vec![view.clone()], 2);
        let lease = rig
            .hardware
            .lease(&holder("browser", 1, 10), &request())
            .await;
        assert!(
            matches!(lease, Err(LeaseError::Refused(Refusal::Full))),
            "{lease:?}"
        );
        view.encoder_percent = Some(5.0);
        sampler.store(vec![view], 3);
        let lease = rig
            .hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("lease");
        assert_eq!(lease.device_id, "gpu0");
    }

    #[tokio::test]
    async fn a_lease_is_audited_and_refusals_once_a_minute() {
        let rig = rig("intel-igpu").await;
        let none = rig
            .hardware
            .lease(&holder("browser", 1, 10), &request())
            .await;
        assert!(matches!(
            none,
            Err(LeaseError::Refused(Refusal::NotGranted))
        ));
        for _ in 0..3 {
            rig.hardware
                .audit_refusal("browser", 1, "not_granted")
                .await;
        }
        rig.hardware.audit_refusal("browser", 1, "full").await;
        allow(&rig, "browser", &rig.address).await;
        let lease = rig
            .hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("lease");
        rig.hardware.release("browser", &lease.id).await;
        let log = audit_actions(&rig).await;
        let actions: Vec<(&str, &str)> = log
            .iter()
            .map(|(a, r, _)| (a.as_str(), r.as_str()))
            .collect();
        assert_eq!(
            actions,
            [
                ("hardware.lease.start", "failure"),
                ("hardware.lease.start", "failure"),
                ("hardware.lease.start", "success"),
                ("hardware.lease.end", "success"),
            ]
        );
        assert_eq!(log[0].2, "not_granted");
        assert!(
            log[2].2.contains("H.264 1920×1080 at 60 fps on "),
            "{}",
            log[2].2
        );
        assert!(log[2].2.ends_with("on Intel GPU (vaapi)"), "{}", log[2].2);
        // The administrators' name (the model) stays out of an entry that
        // the account reads.
        let model = rig.hardware.device_label(&rig.address).await;
        assert_ne!(model, "Intel GPU");
        assert!(!log[2].2.contains(&model), "{}", log[2].2);
        assert!(log[3].2.starts_with("released after "), "{}", log[3].2);
    }

    #[tokio::test]
    async fn one_app_cannot_fill_the_refusal_memory() {
        let rig = rig("intel-igpu").await;
        // `mail` refuses once; `browser` refuses from many accounts.
        rig.hardware.audit_refusal("mail", 1, "not_granted").await;
        for user in 0..(REFUSALS_MAX as i64 + 50) {
            rig.hardware
                .audit_refusal("browser", 1000 + user, "not_granted")
                .await;
        }
        {
            let seen = rig.hardware.refusals.lock().unwrap();
            assert_eq!(seen.len(), REFUSALS_PER_APP + 1);
            assert!(seen.contains_key(&("mail".to_string(), 1, "not_granted")));
        }
        // The memory still holds `mail`'s entry: a repeat stays out of the log.
        rig.hardware.audit_refusal("mail", 1, "not_granted").await;
        let mail: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE action = 'hardware.lease.start' AND object_id = 'mail'",
        )
        .fetch_one(&rig.hardware.db)
        .await
        .unwrap();
        assert_eq!(mail, 1);
        // The flood logged its share and no more; another app still logs.
        let browser: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM audit_logs WHERE action = 'hardware.lease.start' AND object_id = 'browser'",
        )
        .fetch_one(&rig.hardware.db)
        .await
        .unwrap();
        assert_eq!(browser, REFUSALS_PER_APP as i64);
        rig.hardware.audit_refusal("files", 1, "full").await;
        assert!(rig.hardware.refusals.lock().unwrap().contains_key(&(
            "files".to_string(),
            1,
            "full"
        )));
        // A stale entry makes room for a new one.
        {
            let mut seen = rig.hardware.refusals.lock().unwrap();
            let key = ("browser".to_string(), 1000, "not_granted");
            *seen.get_mut(&key).unwrap() -= REFUSAL_WINDOW_MS + 1;
        }
        rig.hardware.audit_refusal("browser", 5000, "full").await;
        let seen = rig.hardware.refusals.lock().unwrap();
        assert!(seen.contains_key(&("browser".to_string(), 5000, "full")));
        assert!(!seen.contains_key(&("browser".to_string(), 1000, "not_granted")));
    }

    #[tokio::test]
    async fn a_stopped_or_restarted_server_ends_its_leases() {
        let rig = rig("intel-igpu").await;
        allow(&rig, "browser", &rig.address).await;
        let lease = rig
            .hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("lease");
        // The same pid keeps it; another pid or none ends it.
        rig.hardware.server_changed("browser", Some(10));
        assert_eq!(rig.hardware.leases().count_for_app("browser"), 1);
        rig.hardware.server_changed("browser", Some(11));
        assert_eq!(rig.hardware.leases().count_for_app("browser"), 0);
        let snapshot = rig.hardware.leases().snapshot("browser");
        assert_eq!(snapshot.ended[0].lease_id, lease.id);
        assert_eq!(snapshot.ended[0].reason, EndReason::ServerStopped);
        for _ in 0..50 {
            if audit_actions(&rig)
                .await
                .iter()
                .any(|(a, _, _)| a == "hardware.lease.end")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(audit_actions(&rig)
            .await
            .iter()
            .any(|(a, _, d)| a == "hardware.lease.end" && d.starts_with("server-stopped after")));
    }

    #[tokio::test]
    async fn an_uninstall_revokes_grants_and_leases() {
        let rig = rig("intel-igpu").await;
        allow(&rig, "browser", &rig.address).await;
        allow(&rig, "browser", "cpu").await;
        rig.hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("lease");
        let mut events = rig.events.subscribe();
        let admin = AuthUser {
            id: 2,
            username: "person2".into(),
            display_name: String::new(),
            role: Role::Admin,
            session_id: String::new(),
            quota_bytes: 0,
            must_change_password: false,
            visit: None,
        };
        rig.hardware.revoke_app("browser", &admin).await;
        assert!(
            grants::devices_for(&rig.hardware.db, "browser", "pkg-browser")
                .await
                .unwrap()
                .is_empty()
        );
        let snapshot = rig.hardware.leases().snapshot("browser");
        assert!(snapshot.leases.is_empty());
        assert_eq!(snapshot.ended[0].reason, EndReason::Revoked);
        let log = audit_actions(&rig).await;
        let revoke = log
            .iter()
            .find(|(a, _, _)| a == "hardware.revoke")
            .expect("revoke");
        assert!(revoke.2.ends_with("; 1 lease ended"), "{}", revoke.2);
        let end = log
            .iter()
            .find(|(a, _, _)| a == "hardware.lease.end")
            .expect("end");
        assert!(end.2.starts_with("revoked after "), "{}", end.2);
        let mut kinds = Vec::new();
        while let Ok(event) = events.try_recv() {
            kinds.push((event.kind.clone(), event.data.clone()));
        }
        assert!(kinds.contains(&(GRANTS_EVENT.to_string(), json!({"appId": "browser"}))));
        // Nothing to revoke: nothing recorded.
        let before = audit_actions(&rig).await.len();
        rig.hardware.revoke_app("browser", &admin).await;
        assert_eq!(audit_actions(&rig).await.len(), before);
    }

    #[tokio::test]
    async fn a_gone_device_ends_its_leases() {
        let rig = rig("intel-igpu").await;
        allow(&rig, "browser", &rig.address).await;
        allow(&rig, "browser", "cpu").await;
        let gpu = rig
            .hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("lease");
        assert_eq!(gpu.device_id, "gpu0");
        // Nothing changed: nothing ends.
        rig.hardware.sweep_devices().await;
        assert_eq!(rig.hardware.leases().count_for_app("browser"), 1);
        // The GPU left the inventory (a machine without it).
        let inventory = Inventory::read(&fixture_root("no-gpu"), Memory::default());
        let video = answer(json!([row("cpu", None, "software", "h264", "x264enc")]));
        rig.hardware.seed_for_tests(inventory, video);
        rig.hardware.sweep_devices().await;
        let snapshot = rig.hardware.leases().snapshot("browser");
        assert!(snapshot.leases.is_empty());
        assert_eq!(snapshot.ended[0].reason, EndReason::DeviceGone);
    }

    #[tokio::test]
    async fn a_probe_without_an_answer_leaves_leases_alone() {
        let rig = rig("intel-igpu").await;
        allow(&rig, "browser", &rig.address).await;
        rig.hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("lease");
        rig.hardware.lock().probe = crate::hardware::ProbeView::without_answer("failed", "x");
        rig.hardware.sweep_devices().await;
        assert_eq!(rig.hardware.leases().count_for_app("browser"), 1);
    }

    #[tokio::test]
    async fn the_first_probe_answers_pending_and_a_cached_one_serves_at_once() {
        let rig = rig("intel-igpu").await;
        allow(&rig, "browser", &rig.address).await;
        rig.hardware.lock().probe = crate::hardware::ProbeView::waiting();
        let pending = rig
            .hardware
            .lease(&holder("browser", 1, 10), &request())
            .await;
        assert!(matches!(pending, Err(LeaseError::Pending)), "{pending:?}");
        // A stored probe with the inventory's fingerprint is adopted.
        let fingerprint = rig
            .hardware
            .lock()
            .inventory
            .clone()
            .unwrap()
            .fingerprint
            .clone();
        rig.hardware
            .store(crate::hardware::Stored {
                fingerprint,
                probe: answer(json!([row(
                    "/dev/dri/renderD128",
                    Some(&rig.address),
                    "vaapi",
                    "h264",
                    "vah264enc"
                )])),
                partial: false,
            })
            .await;
        rig.hardware.adopt_cached_probe().await;
        rig.hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("served from the cached probe");
    }

    /// The helper's answer for a probe of the Intel fixture: its GPU (a row
    /// that differs from the seeded one) and the CPU.
    fn helper_rows(address: &str) -> serde_json::Value {
        let mut gpu = row(
            "/dev/dri/renderD128",
            Some(address),
            "vaapi",
            "h264",
            "vah264lpenc",
        );
        gpu["ms"] = json!(111);
        let mut cpu = row("cpu", None, "software", "h264", "x264enc");
        cpu["ms"] = json!(222);
        json!([gpu, cpu])
    }

    async fn leased_gpu(rig: &Rig) {
        allow(rig, "browser", &rig.address).await;
        rig.hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("lease");
    }

    async fn wait_for_scan(hardware: &Hardware) {
        for _ in 0..200 {
            if !hardware.lock().scanning {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the scan did not end");
    }

    #[tokio::test]
    async fn rescan_skips_leased_devices() {
        use crate::hardware::{tests::FakeHelper, Rescan};
        let address = Inventory::read(&fixture_root("intel-igpu"), Memory::default()).gpus[0]
            .pci_address
            .clone();
        let helper = FakeHelper::start_with(
            Some(crate::terminal::HARDWARE_VERSION),
            true,
            json!({
                "ok": true, "format": super::super::PROBE_FORMAT, "state": "done",
                "message": null, "startedAt": 1000, "finishedAt": 2000,
                "tools": {"gstreamer": "1.28.2"}, "nvml": null, "v4l2": [],
                "video": helper_rows(&address), "units": 3, "skipped": 0
            }),
        );
        let rig = rig_with("intel-igpu", Some(helper.client())).await;
        leased_gpu(&rig).await;
        let lease = rig.hardware.leases().all()[0].clone();

        let started = rig.hardware.rescan().await;
        assert_eq!(
            started,
            Ok(Rescan::Started {
                skipped: vec![address.clone()]
            })
        );
        // While the probe runs, the report names the devices it leaves out.
        for _ in 0..100 {
            if helper.probes() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let report = rig.hardware.report().await;
        assert_eq!(report["scanning"], true);
        assert_eq!(report["probe"]["skipping"], json!([address]));
        helper.hold.as_ref().unwrap().notify_one();
        wait_for_scan(&rig.hardware).await;

        // The helper heard the list.
        assert_eq!(
            helper.actions.lock().unwrap().clone(),
            vec![json!({"do": "probe", "skip": [address]})]
        );
        let report = rig.hardware.report().await;
        assert_eq!(report["probe"]["state"], "done");
        assert_eq!(report["probe"]["skipping"], json!([]));
        assert_eq!(report["probe"]["kept"], 1);
        assert_eq!(report["probe"]["tests"], 2);
        let video = report["video"].as_array().unwrap();
        let gpu = video.iter().find(|v| v["api"] == "vaapi").unwrap();
        // The earlier row, not the helper's: marked kept.
        assert_eq!(gpu["kept"], true);
        assert_eq!(gpu["element"], "vah264enc");
        assert_eq!(gpu["ms"], 600);
        // The other devices are the new results, with no `kept` field.
        let cpu = video.iter().find(|v| v["api"] == "software").unwrap();
        assert_eq!(cpu["ms"], 222);
        assert!(cpu.get("kept").is_none(), "{cpu}");
        // The lease stays; the sweep that follows the scan keeps it.
        assert_eq!(rig.hardware.leases().all(), vec![lease]);

        // The stored probe is partial; a stored one that fits is adopted for
        // leases but the next start's unforced scan probes in full.
        let stored = rig.hardware.stored().await.unwrap();
        assert!(stored.partial);
        assert_eq!(stored.probe.video.iter().filter(|v| v.kept).count(), 1);
        assert!(rig.hardware.leases().all().len() == 1);

        // A second Rescan keeps the kept row again, from the probe it holds.
        helper.hold.as_ref().unwrap().notify_one();
        let _ = rig.hardware.rescan().await;
        for _ in 0..100 {
            if helper.probes() == 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        helper.hold.as_ref().unwrap().notify_one();
        wait_for_scan(&rig.hardware).await;
        let report = rig.hardware.report().await;
        assert_eq!(report["probe"]["kept"], 1);
        assert_eq!(rig.hardware.leases().all().len(), 1);
    }

    #[tokio::test]
    async fn a_cpu_lease_alone_skips_nothing() {
        use crate::hardware::{tests::FakeHelper, Rescan};
        // Even a helper that takes no skip list is asked as before.
        let helper = FakeHelper::start(Some(crate::terminal::HARDWARE_PROBE_SINCE), false);
        let rig = rig_with("intel-igpu", Some(helper.client())).await;
        allow(&rig, "browser", "cpu").await;
        // The GPU is not granted, so the lease lands on the CPU.
        let lease = rig
            .hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("lease");
        assert_eq!(lease.device_key, "cpu");
        assert_eq!(
            rig.hardware.rescan().await,
            Ok(Rescan::Started { skipped: vec![] })
        );
        wait_for_scan(&rig.hardware).await;
        assert_eq!(
            helper.actions.lock().unwrap().clone(),
            vec![json!({"do": "probe"})]
        );
        assert_eq!(rig.hardware.report().await["probe"]["kept"], 0);
    }

    #[tokio::test]
    async fn rescan_with_leases_and_an_old_helper_is_refused() {
        use crate::hardware::{tests::FakeHelper, InUse};
        for version in [
            crate::terminal::HARDWARE_PROBE_SINCE,
            crate::terminal::HARDWARE_METRICS_SINCE,
        ] {
            const {
                assert!(
                    crate::terminal::HARDWARE_METRICS_SINCE
                        < crate::terminal::HARDWARE_PROBE_SKIP_SINCE
                )
            };
            let helper = FakeHelper::start(Some(version), false);
            let rig = rig_with("intel-igpu", Some(helper.client())).await;
            leased_gpu(&rig).await;
            let refused = rig.hardware.rescan().await;
            assert_eq!(
                refused,
                Err(InUse {
                    message: "1 encoder is in use. Restart rast-terminal.service to rescan \
                              around it, or end it first"
                        .into()
                })
            );
            // Nothing started, nothing was sent, the lease stays.
            assert!(!rig.hardware.lock().scanning);
            assert_eq!(helper.probes(), 0);
            assert_eq!(rig.hardware.leases().all().len(), 1);
            assert_eq!(rig.hardware.report().await["probe"]["state"], "done");

            // A start scan with the same leases keeps the earlier results
            // and sends no probe either.
            assert!(rig.hardware.scan(true).await);
            assert_eq!(helper.probes(), 0);
            let report = rig.hardware.report().await;
            assert_eq!(report["probe"]["state"], "done");
            assert_eq!(report["video"].as_array().unwrap().len(), 2);
            assert_eq!(rig.hardware.leases().all().len(), 1);

            // With the lease ended, Rescan is as before: no skip field.
            let lease = rig.hardware.leases().all()[0].clone();
            rig.hardware
                .leases()
                .end_lease(&lease.id, EndReason::EndedByAdmin);
            assert!(rig.hardware.rescan().await.is_ok());
            wait_for_scan(&rig.hardware).await;
            assert_eq!(
                helper.actions.lock().unwrap().clone(),
                vec![json!({"do": "probe"})]
            );
        }
    }

    #[tokio::test]
    async fn a_partial_probe_runs_fully_at_the_next_start() {
        use crate::hardware::{tests::FakeHelper, Stored};
        let helper = FakeHelper::start(Some(crate::terminal::HARDWARE_VERSION), false);
        let rig = rig_with("intel-igpu", Some(helper.client())).await;
        let fingerprint = rig
            .hardware
            .lock()
            .inventory
            .clone()
            .unwrap()
            .fingerprint
            .clone();
        let mut partial = answer(json!([row(
            "/dev/dri/renderD128",
            Some(&rig.address),
            "vaapi",
            "h264",
            "vah264enc"
        )]));
        partial.video[0].kept = true;
        rig.hardware
            .store(Stored {
                fingerprint,
                probe: partial,
                partial: true,
            })
            .await;
        rig.hardware.lock().probe = crate::hardware::ProbeView::waiting();
        // The start adopts it, so leases are served at once ...
        rig.hardware.adopt_cached_probe().await;
        assert!(!rig.hardware.pending());
        // ... and the unforced scan still asks the helper.
        assert!(rig.hardware.scan(false).await);
        assert_eq!(helper.probes(), 1);
        assert!(!rig.hardware.stored().await.unwrap().partial);
        assert_eq!(rig.hardware.report().await["probe"]["kept"], 0);
    }

    #[test]
    fn stored_probes_without_the_flag_are_full() {
        let raw = json!({
            "fingerprint": "f",
            "probe": answer(json!([])),
        });
        let stored: crate::hardware::Stored = serde_json::from_value(raw).unwrap();
        assert!(!stored.partial);
    }

    #[tokio::test]
    async fn a_clean_stop_writes_rast_stopped() {
        let rig = rig("intel-igpu").await;
        allow(&rig, "browser", &rig.address).await;
        rig.hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("lease");
        rig.hardware.shutdown().await;
        assert!(rig.hardware.leases().all().is_empty());
        let log = audit_actions(&rig).await;
        assert!(log
            .iter()
            .any(|(a, _, d)| a == "hardware.lease.end" && d.starts_with("rast-stopped after ")));
    }

    #[tokio::test]
    async fn the_leases_event_carries_the_revision_and_use() {
        let rig = rig("intel-igpu").await;
        let mut events = rig.events.subscribe();
        allow(&rig, "browser", &rig.address).await;
        rig.hardware
            .lease(&holder("browser", 1, 10), &request())
            .await
            .expect("lease");
        rig.hardware.publish_leases();
        let mut found = None;
        while let Ok(event) = events.try_recv() {
            if event.kind == LEASES_EVENT {
                found = Some(event);
            }
        }
        let event = found.expect("hardware.leases");
        assert_eq!(event.scope, EventScope::Admin);
        assert_eq!(event.data["revision"], 1);
        assert_eq!(event.data["used"][&rig.address], 1);
    }
}
