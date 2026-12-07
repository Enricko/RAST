//! Hardware detection: the CPU, memory, GPUs, accelerators, V4L2 devices and
//! disks of the server, read from `/sys` and `/proc` (see
//! `docs/BROWSER-DESIGN.md` §15).
//!
//! Every reader takes a root path: `/` in production,
//! `tests/fixtures/hardware/<case>/root` in tests. Memory is the one input
//! without a root path: sysinfo reads `/proc/meminfo` itself, so tests pass
//! the numbers in. Serial numbers and GPU UUIDs are never read out.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::SqlitePool;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};

use crate::{
    events::{EventBus, EventScope},
    terminal::{
        SkipList, TerminalClient, TerminalError, HARDWARE_PROBE_SINCE, HARDWARE_PROBE_SKIP_SINCE,
        MAX_PROBE_SKIP,
    },
};

use self::{detect::Inventory, inspect::merge_v4l2, probe::Answer};

pub mod broker;
pub mod detect;
pub mod disks;
pub mod distro;
pub mod gpu;
pub mod grants;
pub mod inspect;
pub mod install;
pub mod lease_service;
pub mod leases;
pub mod makeself;
pub mod metrics;
pub mod metrics_unit;
pub mod needs;
pub mod nvidia_dir;
pub mod nvidia_download;
pub mod nvml;
pub mod pmu;
pub mod probe;
pub mod readings;
pub mod video;
pub mod watch;

/// Raised when the probe's logic changes, so stored probes are not reused.
pub const PROBE_FORMAT: u32 = 1;
/// The `settings` row that keeps the last probe and its fingerprint.
pub const SETTING_KEY: &str = "hardware.probe";
/// The event that tells open pages to read `GET /api/hardware` again.
pub const EVENT: &str = "hardware.changed";
/// Test encodes start this long after RAST starts.
pub const START_DELAY: Duration = Duration::from_secs(20);

const HELPER_OFF: &str = "turn on the root helper: `sudo rast terminal enable`";
const HELPER_OLD: &str =
    "restart rast-terminal.service to confirm video codecs; open root shells end";

/// Total memory and swap, in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Memory {
    pub total_bytes: u64,
    pub swap_total_bytes: u64,
}

impl Memory {
    /// Reads the numbers through sysinfo.
    pub fn system() -> Self {
        match System::new_with_specifics(
            RefreshKind::nothing().with_memory(MemoryRefreshKind::everything()),
        ) {
            Ok(system) => Self {
                total_bytes: system.total_memory(),
                swap_total_bytes: system.total_swap(),
            },
            Err(_) => Self::default(),
        }
    }
}

/// Instruction-set flags the video work cares about.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuFlags {
    pub avx2: bool,
    pub avx512: bool,
    pub aes: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cpu {
    pub model: String,
    pub vendor: String,
    pub architecture: String,
    pub sockets: u32,
    pub cores: u32,
    pub threads: u32,
    pub flags: CpuFlags,
}

/// Versions of the NVIDIA userspace libraries (the suffix of each link).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NvidiaLibraries {
    #[serde(rename = "nvidia-ml")]
    pub nvidia_ml: Option<String>,
    pub cuda: Option<String>,
    #[serde(rename = "nvidia-encode")]
    pub nvidia_encode: Option<String>,
    pub nvcuvid: Option<String>,
}

impl NvidiaLibraries {
    /// The versions that are present, without repeats.
    pub fn versions(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for v in [
            &self.nvidia_ml,
            &self.cuda,
            &self.nvidia_encode,
            &self.nvcuvid,
        ]
        .into_iter()
        .flatten()
        {
            if !out.contains(&v.as_str()) {
                out.push(v);
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NvidiaInfo {
    pub kernel_module: Option<String>,
    pub libraries: NvidiaLibraries,
    /// The loaded module's version differs from a present library's.
    pub mismatch: bool,
    pub device_minor: Option<u32>,
    /// Filled by the probe's NVML answer; the inventory leaves it empty.
    pub nvml: Option<serde_json::Value>,
    /// RAST's own copy of the video libraries (`<data_dir>/hardware/nvidia`),
    /// counted only when its version is the loaded module's and its walk
    /// passes (`docs/BROWSER-DESIGN.md` §17.18.7). The system's own libraries
    /// win when both exist; the mismatch check ignores it.
    #[serde(default)]
    pub rast_folder: Option<nvidia_dir::RastFolder>,
}

impl NvidiaInfo {
    /// `libnvidia-encode.so.1` is there: the system's or RAST's folder's.
    pub fn has_encode(&self) -> bool {
        self.libraries.nvidia_encode.is_some()
            || self.rast_folder.as_ref().is_some_and(|f| f.encode)
    }

    /// `libnvcuvid.so.1` is there: the system's or RAST's folder's.
    pub fn has_decode(&self) -> bool {
        self.libraries.nvcuvid.is_some() || self.rast_folder.as_ref().is_some_and(|f| f.decode)
    }

    /// Every library RAST's folder could add is in the system already (its
    /// folder is then not needed).
    pub fn system_complete(&self) -> bool {
        let module = self.kernel_module.as_deref();
        let at_module = |v: &Option<String>| v.is_some() && v.as_deref() == module;
        at_module(&self.libraries.nvidia_encode)
            && at_module(&self.libraries.nvcuvid)
            && at_module(&self.libraries.cuda)
    }
}

/// A PCI display controller.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Gpu {
    pub pci_address: String,
    pub class: String,
    pub vendor_id: String,
    pub device_id: String,
    pub subsystem: Option<String>,
    pub vendor: String,
    pub name: Option<String>,
    pub driver: Option<String>,
    pub boot_vga: bool,
    pub card: Option<String>,
    pub render_node: Option<String>,
    pub available: bool,
    pub problem: Option<String>,
    pub nvidia: Option<NvidiaInfo>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Accelerator {
    pub node: String,
    pub pci_address: Option<String>,
    pub vendor_id: Option<String>,
    pub device_id: Option<String>,
    pub vendor: Option<String>,
    pub driver: Option<String>,
}

/// A `/dev/videoN` node. `m2m`, `encodes` and `decodes` stay `None` until
/// the helper has looked.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct V4l2Node {
    pub node: String,
    pub name: Option<String>,
    pub driver: Option<String>,
    /// Driven by `uvcvideo`: listed, never opened.
    pub camera: bool,
    pub m2m: Option<bool>,
    pub encodes: Option<Vec<String>>,
    pub decodes: Option<Vec<String>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiskKind {
    Nvme,
    Ssd,
    Hdd,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiskTransport {
    Usb,
    Sata,
    Nvme,
    Mmc,
    Virtio,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Disk {
    pub name: String,
    pub kind: DiskKind,
    pub transport: DiskTransport,
    pub model: Option<String>,
    pub size_bytes: u64,
    pub removable: bool,
}

/// A userspace file that decides which codecs can work (name, size and
/// mtime feed the fingerprint).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserspaceFile {
    pub path: String,
    pub size: u64,
    pub mtime_secs: i64,
}

// ------------------------------------------------------------ service

/// What a scan learned from the helper (or from the cache).
#[derive(Debug, Clone)]
struct ProbeView {
    /// `waiting`, `done`, `helper-off`, `helper-old`, `no-tool`, `failed`.
    state: String,
    message: Option<String>,
    from_cache: bool,
    answer: Option<Arc<Answer>>,
}

impl ProbeView {
    fn waiting() -> Self {
        Self {
            state: "waiting".into(),
            message: None,
            from_cache: false,
            answer: None,
        }
    }

    fn without_answer(state: &str, message: &str) -> Self {
        Self {
            state: state.into(),
            message: Some(message.into()),
            from_cache: false,
            answer: None,
        }
    }
}

/// What `settings` keeps under [`SETTING_KEY`].
#[derive(Debug, Serialize, Deserialize)]
struct Stored {
    fingerprint: String,
    probe: Answer,
    /// A Rescan left devices in use out and `probe.video` holds their
    /// earlier rows (`kept: true`). Such a probe serves leases after a
    /// start, but the unforced scan of that start does not reuse it: it
    /// probes every device, as no lease exists yet. Absent in rows written
    /// before a Rescan could skip devices.
    #[serde(default)]
    partial: bool,
}

/// A Rescan that cannot leave the devices in use alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InUse {
    /// What the administrator reads (the 409's message).
    pub message: String,
}

/// What a Rescan did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rescan {
    /// A scan was running: the report follows it.
    Joined,
    /// An install is running: its own scan follows when it ends.
    AfterInstall,
    /// A scan started, leaving out these devices (keys of leased devices:
    /// PCI addresses and V4L2 node names), which keep their earlier results.
    Started { skipped: Vec<String> },
}

/// When the distribution was read, below which root, and what it said.
type DistroCache = (
    std::time::Instant,
    PathBuf,
    Arc<(distro::System, distro::Repositories)>,
);

struct Shared {
    inventory: Option<Arc<Inventory>>,
    probe: ProbeView,
    scanning: bool,
    scanned_at: Option<i64>,
    /// The devices the running scan leaves out (they have leases).
    skipping: Vec<String>,
    /// The last stored probe, so a scan reads the database once.
    cache: Option<Arc<Stored>>,
    /// The Install button's package that is being installed.
    installing: Option<install::Running>,
}

/// The server's hardware: the inventory read from `/sys` and `/proc`, and the
/// test encodes the root helper confirmed (`docs/BROWSER-DESIGN.md` §15.7).
/// Held in `AppState`; [`spawn`] starts it in `rast serve`.
pub struct Hardware {
    db: SqlitePool,
    events: EventBus,
    root: PathBuf,
    memory: Option<Memory>,
    /// The helper to ask; the configured socket when `None`.
    client: Mutex<Option<TerminalClient>>,
    /// RAST's data folder, where the NVIDIA libraries RAST downloaded live
    /// (see [`nvidia_dir`]); `None` in tests that do not need it.
    folder: Mutex<Option<nvidia_dir::DataDir>>,
    /// Where NVIDIA's installers come from; NVIDIA's own host when `None`.
    /// Only tests set it ([`Hardware::set_download_base_for_tests`]).
    download_base: Mutex<Option<String>>,
    shared: Mutex<Shared>,
    /// The video-encode leases apps hold (see [`lease_service`]).
    leases: leases::SharedLeases,
    /// The GPU sampler the broker reads; set once at start.
    sampling: std::sync::OnceLock<lease_service::Sampling>,
    /// The browser sessions that hold leases (see [`crate::sessions`]); set
    /// once at start. Weak: the service holds this one.
    sessions: std::sync::OnceLock<std::sync::Weak<crate::sessions::service::Sessions>>,
    /// The installed apps, to see whether one declares browser sessions
    /// (set once at start).
    apps: std::sync::OnceLock<crate::apphost::AppHost>,
    /// Tests: the session needs the report treats as missing, in place of
    /// the session service's requirements.
    session_needs_for_tests: Mutex<Option<Vec<needs::NeedId>>>,
    /// Refusals already in the activity log this minute.
    refusals: Mutex<lease_service::Refusals>,
    /// A fixture root that later inventory reads use instead of `root`
    /// (tests that start a whole server; see [`Hardware::read_root_for_tests`]).
    test_root: std::sync::OnceLock<PathBuf>,
    /// The distribution and its repositories, read at most every 10 s.
    distro: Mutex<Option<DistroCache>>,
    /// Finds the package that owns the loaded NVIDIA driver's files.
    owner: Mutex<Arc<dyn distro::OwnerLookup>>,
    /// The owners found, per inventory fingerprint and driver version.
    owners: Mutex<std::collections::BTreeMap<(String, String), Option<needs::DriverOwner>>>,
}

impl Hardware {
    pub fn new(db: SqlitePool, events: EventBus) -> Arc<Self> {
        Arc::new(Self::build(db, events, PathBuf::from("/"), None, None))
    }

    fn build(
        db: SqlitePool,
        events: EventBus,
        root: PathBuf,
        memory: Option<Memory>,
        client: Option<TerminalClient>,
    ) -> Self {
        let root_is_system = root == std::path::Path::new("/");
        Self {
            db,
            events,
            root,
            memory,
            client: Mutex::new(client),
            folder: Mutex::new(None),
            download_base: Mutex::new(None),
            shared: Mutex::new(Shared {
                inventory: None,
                probe: ProbeView::waiting(),
                scanning: false,
                scanned_at: None,
                skipping: Vec::new(),
                cache: None,
                installing: None,
            }),
            leases: Arc::new(leases::Leases::new()),
            sampling: std::sync::OnceLock::new(),
            sessions: std::sync::OnceLock::new(),
            apps: std::sync::OnceLock::new(),
            session_needs_for_tests: Mutex::new(None),
            refusals: Mutex::default(),
            test_root: std::sync::OnceLock::new(),
            distro: Mutex::new(None),
            // A fixture root has no installed packages to ask about.
            owner: Mutex::new(if root_is_system {
                Arc::new(distro::SystemOwner)
            } else {
                Arc::new(distro::NoOwner)
            }),
            owners: Mutex::new(std::collections::BTreeMap::new()),
        }
    }

    /// Makes later inventory reads (a Rescan) read this fixture root, so a
    /// test's devices stay whatever the machine running it has.
    #[doc(hidden)]
    pub fn read_root_for_tests(&self, root: PathBuf) {
        let _ = self.test_root.set(root);
    }

    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn client(&self) -> TerminalClient {
        self.client
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default()
    }

    /// Tells the report where RAST's data folder is, so detection finds the
    /// NVIDIA libraries RAST keeps there (owned by root).
    pub fn set_data_dir(&self, path: PathBuf) {
        *self.folder.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(nvidia_dir::DataDir::production(path));
    }

    fn library_folder(&self) -> Option<nvidia_dir::DataDir> {
        self.folder
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Like [`Hardware::set_data_dir`] with the owner the folders must have
    /// (a test's own account instead of root).
    #[doc(hidden)]
    pub fn set_library_folder_for_tests(&self, folder: nvidia_dir::DataDir) {
        *self.folder.lock().unwrap_or_else(|e| e.into_inner()) = Some(folder);
    }

    /// Makes later helper requests go to `client` (tests that start a whole
    /// server and answer as the root helper).
    #[doc(hidden)]
    pub fn set_client_for_tests(&self, client: TerminalClient) {
        *self.client.lock().unwrap_or_else(|e| e.into_inner()) = Some(client);
    }

    /// Makes NVIDIA's downloads come from `base` (a local test server, plain
    /// HTTP allowed) instead of `https://download.nvidia.com/XFree86`.
    /// Production never calls it, and no configuration reaches it.
    #[doc(hidden)]
    pub fn set_download_base_for_tests(&self, base: impl Into<String>) {
        *self.download_base.lock().unwrap_or_else(|e| e.into_inner()) = Some(base.into());
    }

    fn download_base(&self) -> Option<String> {
        self.download_base
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn publish(&self, scanning: bool) {
        self.events
            .publish_scoped(EVENT, EventScope::Admin, json!({ "scanning": scanning }));
    }

    /// Reads the inventory (milliseconds, off the async threads).
    async fn read_inventory(&self) -> Arc<Inventory> {
        let root = self
            .test_root
            .get()
            .cloned()
            .unwrap_or_else(|| self.root.clone());
        let memory = self.memory;
        let folder = self.library_folder();
        let read = tokio::task::spawn_blocking(move || {
            Inventory::read_with(
                &root,
                memory.unwrap_or_else(Memory::system),
                folder.as_ref(),
            )
        })
        .await;
        let inventory = Arc::new(read.unwrap_or_else(|_| {
            Inventory::read(std::path::Path::new("/nonexistent"), Memory::default())
        }));
        self.lock().inventory = Some(inventory.clone());
        // Leases on a device that left end at once.
        self.sweep_devices().await;
        inventory
    }

    /// Marks a scan as running; `false` when one already runs or an install
    /// holds the claim (`after_install`: the install's own Rescan, which
    /// reads what the install left, may start).
    fn begin(&self, after_install: bool) -> bool {
        {
            let mut shared = self.lock();
            if shared.scanning || (shared.installing.is_some() && !after_install) {
                return false;
            }
            shared.scanning = true;
        }
        self.publish(true);
        true
    }

    /// Reads the inventory now; the first read at start.
    pub async fn refresh_inventory(&self) {
        self.read_inventory().await;
    }

    /// The devices a probe leaves alone, and how many leases they hold:
    /// the devices of the current leases, without the CPU (its tests always
    /// run), sorted, at most [`MAX_PROBE_SKIP`].
    fn leased_devices(&self) -> (Vec<String>, usize) {
        let leases = self.leases.all();
        let mut keys: Vec<String> = leases
            .iter()
            .map(|l| l.device_key.clone())
            .filter(|k| k != grants::CPU_KEY && grants::valid_device_key(k))
            .collect();
        keys.sort();
        keys.dedup();
        keys.truncate(MAX_PROBE_SKIP);
        let held = leases
            .iter()
            .filter(|l| keys.contains(&l.device_key))
            .count();
        (keys, held)
    }

    /// The hardware version the helper's `status` reports, when it answers.
    async fn helper_version(&self) -> Option<u64> {
        let status = self.client().status().await.ok()?;
        Some(status["hardware"].as_u64().unwrap_or(0))
    }

    /// A scan, unless one runs: read the inventory, reuse the stored probe
    /// with the same fingerprint (unless `force`), else ask the helper.
    /// Devices with leases are left out of the helper's tests. Returns
    /// whether this call ran the scan.
    pub async fn scan(&self, force: bool) -> bool {
        if !self.begin(false) {
            return false;
        }
        let (skip, _) = self.leased_devices();
        self.run_scan(force, skip).await;
        true
    }

    /// A forced scan in the background, unless one runs. The report that
    /// follows says `scanning: true` either way. Devices with leases keep
    /// their earlier results (`kept`): the helper leaves their test encodes
    /// out. A helper older than [`HARDWARE_PROBE_SKIP_SINCE`] cannot, so
    /// with such leases the Rescan is refused (nothing starts).
    pub async fn rescan(self: &Arc<Self>) -> Result<Rescan, InUse> {
        self.rescan_with(false).await
    }

    /// The Rescan an install job asks for after it ended well: it starts
    /// while the job still holds its claim.
    pub(crate) async fn rescan_after_install(self: &Arc<Self>) -> Result<Rescan, InUse> {
        self.rescan_with(true).await
    }

    async fn rescan_with(self: &Arc<Self>, after_install: bool) -> Result<Rescan, InUse> {
        let (skip, held) = self.leased_devices();
        if !skip.is_empty() && self.helper_lacks_skip().await {
            return Err(InUse {
                message: in_use_message(held),
            });
        }
        if !after_install && self.lock().installing.is_some() {
            return Ok(Rescan::AfterInstall);
        }
        if !self.begin(after_install) {
            return Ok(Rescan::Joined);
        }
        let this = self.clone();
        let skipped = skip.clone();
        tokio::spawn(async move { this.run_scan(true, skip).await });
        Ok(Rescan::Started { skipped })
    }

    /// True when the helper answers and runs probes but not with a skip list.
    async fn helper_lacks_skip(&self) -> bool {
        self.helper_version().await.is_some_and(|version| {
            version >= u64::from(HARDWARE_PROBE_SINCE)
                && version < u64::from(HARDWARE_PROBE_SKIP_SINCE)
        })
    }

    async fn run_scan(&self, force: bool, skip: Vec<String>) {
        let began = std::time::Instant::now();
        let inventory = self.read_inventory().await;
        let probe = self.probe(&inventory, force, &skip).await;
        let state = probe.state.clone();
        let from_cache = probe.from_cache;
        {
            let mut shared = self.lock();
            shared.probe = probe;
            shared.scanned_at = Some(crate::db::now_ms());
            shared.scanning = false;
            shared.skipping.clear();
        }
        // A device that confirms its codec no more ends its leases.
        self.sweep_devices().await;
        tracing::info!(
            state = %state,
            from_cache,
            force,
            devices_in_use = skip.len(),
            ms = began.elapsed().as_millis() as u64,
            "hardware scan finished"
        );
        self.publish(false);
    }

    async fn probe(&self, inventory: &Inventory, force: bool, skip: &[String]) -> ProbeView {
        if !force {
            if let Some(stored) = self.stored().await {
                if stored.fingerprint == inventory.fingerprint
                    && stored.probe.format == PROBE_FORMAT
                    && !stored.partial
                {
                    return ProbeView {
                        state: stored.probe.state.clone(),
                        message: stored.probe.message.clone(),
                        from_cache: true,
                        answer: Some(Arc::new(stored.probe.clone())),
                    };
                }
            }
        }
        let client = self.client();
        match client.status().await {
            Err(TerminalError::Off) => return ProbeView::without_answer("helper-off", HELPER_OFF),
            Err(_) => return ProbeView::without_answer("failed", "the root helper did not answer"),
            Ok(status) => {
                let version = status["hardware"].as_u64().unwrap_or(0);
                if version < u64::from(HARDWARE_PROBE_SINCE) {
                    return ProbeView::without_answer("helper-old", HELPER_OLD);
                }
                if !skip.is_empty() && version < u64::from(HARDWARE_PROBE_SKIP_SINCE) {
                    // This helper would test the devices in use, and RAST
                    // sends it no skip list: the earlier results stay.
                    let held = self.leased_devices().1;
                    let current = self.lock().probe.clone();
                    return if current.answer.is_some() {
                        current
                    } else {
                        ProbeView::without_answer("failed", &in_use_message(held))
                    };
                }
            }
        }
        let Ok(list) = SkipList::new(skip.to_vec()) else {
            return ProbeView::without_answer("failed", "the devices in use could not be named");
        };
        let earlier = if skip.is_empty() {
            Vec::new()
        } else {
            self.earlier_rows(inventory).await
        };
        if !skip.is_empty() {
            self.lock().skipping = skip.to_vec();
            // Open pages read `probe.skipping` again.
            self.publish(true);
        }
        match client.hardware_probe_skipping(list).await {
            Ok(mut answer) => {
                // The devices in use keep what an earlier probe found.
                video::keep_earlier(&mut answer.video, &earlier, skip);
                // Only a finished probe is kept: a failed one is tried again.
                if matches!(answer.state.as_str(), "done" | "no-tool") {
                    self.store(Stored {
                        fingerprint: inventory.fingerprint.clone(),
                        probe: answer.clone(),
                        partial: !skip.is_empty(),
                    })
                    .await;
                }
                ProbeView {
                    state: match answer.state.as_str() {
                        "done" | "no-tool" => answer.state.clone(),
                        _ => "failed".into(),
                    },
                    message: answer.message.clone(),
                    from_cache: false,
                    answer: Some(Arc::new(answer)),
                }
            }
            Err(TerminalError::Off) => ProbeView::without_answer("helper-off", HELPER_OFF),
            Err(TerminalError::Refused { message, .. }) => {
                ProbeView::without_answer("failed", &message)
            }
            Err(TerminalError::Io(_)) => {
                ProbeView::without_answer("failed", "the root helper did not answer the probe")
            }
        }
    }

    /// The results a Rescan keeps for devices in use: the current probe's
    /// rows, else the stored probe's when its fingerprint fits.
    async fn earlier_rows(&self, inventory: &Inventory) -> Vec<video::VideoResult> {
        if let Some(answer) = self.lock().probe.answer.clone() {
            return answer.video.clone();
        }
        match self.stored().await {
            Some(stored)
                if stored.fingerprint == inventory.fingerprint
                    && stored.probe.format == PROBE_FORMAT =>
            {
                stored.probe.video.clone()
            }
            _ => Vec::new(),
        }
    }

    /// The stored probe: memory first, then the `settings` row.
    async fn stored(&self) -> Option<Arc<Stored>> {
        if let Some(cache) = self.lock().cache.clone() {
            return Some(cache);
        }
        let raw = crate::db::get_setting(&self.db, SETTING_KEY).await?;
        let stored: Arc<Stored> = Arc::new(serde_json::from_str(&raw).ok()?);
        self.lock().cache = Some(stored.clone());
        Some(stored)
    }

    async fn store(&self, stored: Stored) {
        match serde_json::to_string(&stored) {
            Ok(raw) => {
                if crate::db::set_setting(&self.db, SETTING_KEY, &raw)
                    .await
                    .is_err()
                {
                    tracing::warn!("could not keep the hardware probe");
                }
            }
            Err(_) => tracing::warn!("could not write the hardware probe"),
        }
        self.lock().cache = Some(Arc::new(stored));
    }

    /// The inventory, read when it is missing (the GPU sampler's source,
    /// `docs/BROWSER-DESIGN.md` §16.7).
    pub async fn inventory(&self) -> Arc<Inventory> {
        let known = self.lock().inventory.clone();
        match known {
            Some(inventory) => inventory,
            None => self.read_inventory().await,
        }
    }

    /// The video memory NVML told the last probe for the GPU at
    /// `pci_address`: what a sleeping GPU shows as its total.
    pub fn nvml_memory_total(&self, pci_address: &str) -> Option<u64> {
        let probe = self.lock().probe.answer.clone()?;
        probe
            .nvml
            .as_ref()?
            .gpus
            .iter()
            .find(|g| g.pci_address.as_deref() == Some(pci_address))
            .and_then(|g| g.memory_total_bytes)
    }

    /// The report of §15.8. Never waits for a scan; before the first
    /// inventory read ends it reads the inventory itself.
    pub async fn report(&self) -> Value {
        let known = self.lock().inventory.clone();
        let inventory = match known {
            Some(inventory) => inventory,
            None => self.read_inventory().await,
        };
        let rows = self
            .lock()
            .probe
            .answer
            .clone()
            .map(|answer| answer.video.clone())
            .unwrap_or_default();
        let ctx = self.install_context(&inventory, &rows).await;
        let shared = self.lock();
        build_report(
            &inventory,
            &shared.probe,
            shared.scanning,
            shared.scanned_at,
            &shared.skipping,
            shared.installing.as_ref(),
            &ctx,
        )
    }
}

/// Reads the inventory at once and runs an unforced scan [`START_DELAY`]
/// later, in the background (`rast serve` only: tests that build an
/// `AppState` start no probe).
pub fn spawn(state: crate::state::AppState) {
    lease_service::spawn(state.clone());
    let hardware = state.hardware.clone();
    let data_dir = state.config.data_dir.clone();
    tokio::spawn(async move {
        // Installers and old partial downloads a restart left behind.
        let _ =
            tokio::task::spawn_blocking(move || nvidia_download::clean_leftovers(&data_dir)).await;
        hardware.refresh_inventory().await;
        // A stored probe that fits serves leases from the first second.
        hardware.adopt_cached_probe().await;
        tokio::time::sleep(START_DELAY).await;
        hardware.scan(false).await;
    });
}

/// The 409's message of a Rescan around `held` leases an older helper cannot
/// leave alone.
fn in_use_message(held: usize) -> String {
    let (count, them) = if held == 1 {
        ("1 encoder is".to_string(), "it")
    } else {
        (format!("{held} encoders are"), "them")
    };
    format!(
        "{count} in use. Restart rast-terminal.service to rescan around {them}, or end {them} first"
    )
}

/// NVML's answer for the GPU at `pci_address`, in the report's shape.
fn nvml_json(answer: &Answer, pci_address: &str) -> Option<Value> {
    let report = answer.nvml.as_ref()?;
    let gpu = report
        .gpus
        .iter()
        .find(|g| g.pci_address.as_deref() == Some(pci_address));
    Some(json!({
        "name": gpu.and_then(|g| g.name.clone()),
        "driverVersion": report.driver_version,
        "cudaVersion": report.cuda_version,
        "memoryTotalBytes": gpu.and_then(|g| g.memory_total_bytes),
        "encoderSessions": gpu.and_then(|g| g.encoder_sessions),
        "encoderCapacity": gpu.map(|g| json!(g.encoder_capacity)),
        "error": if gpu.is_none() && report.error.is_none() {
            Some("NVML does not list this card".to_string())
        } else {
            report.error.clone()
        },
    }))
}

fn build_report(
    inventory: &Inventory,
    probe: &ProbeView,
    scanning: bool,
    scanned_at: Option<i64>,
    skipping: &[String],
    installing: Option<&install::Running>,
    ctx: &install::Context,
) -> Value {
    let mut gpus = inventory.gpus.clone();
    let mut v4l2 = inventory.v4l2.clone();
    let mut video = Value::Array(Vec::new());
    let mut summary = video::Summary::default();
    let mut install_rows = Value::Array(Vec::new());
    let mut details = json!({
        "tools": {"gstreamer": null},
        "tests": 0, "confirmed": 0, "kept": 0, "units": 0, "skipped": 0,
        "startedAt": null, "finishedAt": null,
    });
    if let Some(answer) = &probe.answer {
        for gpu in &mut gpus {
            if let Some(nvidia) = gpu.nvidia.as_mut() {
                nvidia.nvml = nvml_json(answer, &gpu.pci_address);
            }
        }
        merge_v4l2(&mut v4l2, &answer.v4l2);
        summary = video::summary(&answer.video);
        video = install::rows_json(&answer.video, ctx);
        install_rows = install::report(&answer.video, probe.state == "no-tool", ctx, installing);
        details = json!({
            "tools": answer.tools,
            "tests": answer.video.len(),
            "confirmed": answer.video.iter().filter(|v| v.confirmed).count(),
            "kept": answer.video.iter().filter(|v| v.kept).count(),
            "units": answer.units,
            "skipped": answer.skipped,
            "startedAt": answer.started_at,
            "finishedAt": answer.finished_at,
        });
    }
    details["state"] = json!(probe.state);
    details["message"] = json!(probe.message);
    details["fromCache"] = json!(probe.from_cache);
    details["skipping"] = json!(skipping);
    json!({
        "scannedAt": scanned_at,
        "scanning": scanning,
        "system": ctx.system.to_json(),
        "cpu": inventory.cpu,
        "memory": inventory.memory,
        "gpus": gpus,
        "accelerators": inventory.accelerators,
        "v4l2": v4l2,
        "disks": inventory.disks,
        "video": video,
        "summary": summary,
        "install": install_rows,
        "probe": details,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::{Path, PathBuf};

    pub(crate) const CASES: [&str; 6] = [
        "no-gpu",
        "intel-igpu",
        "intel-xe",
        "amd",
        "nvidia",
        "rpi-v4l2",
    ];

    pub(crate) fn case_dir(case: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/hardware")
            .join(case)
    }

    pub(crate) fn fixture_root(case: &str) -> PathBuf {
        case_dir(case).join("root")
    }

    /// Copies a fixture root, links included, into a temporary folder.
    pub(crate) fn copy_root(case: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("root");
        let status = std::process::Command::new("cp")
            .arg("-a")
            .arg(fixture_root(case))
            .arg(&dest)
            .status()
            .expect("cp");
        assert!(status.success());
        (dir, dest)
    }

    fn is_symlink(path: &Path) -> bool {
        std::fs::symlink_metadata(path)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A helper on a temporary socket that answers `status` and `hardware`
    /// like the real one: `version` is the status' `hardware` (none for an
    /// older helper); `hold` keeps the probe's answer until notified.
    pub(crate) struct FakeHelper {
        socket: PathBuf,
        probes: Arc<AtomicUsize>,
        /// The `action` of every hardware request, as the helper read it.
        pub(crate) actions: Arc<std::sync::Mutex<Vec<Value>>>,
        pub(crate) hold: Option<Arc<tokio::sync::Notify>>,
        _dir: tempfile::TempDir,
    }

    impl FakeHelper {
        pub(crate) fn start(version: Option<u32>, hold: bool) -> Self {
            Self::start_with(version, hold, fake_answer())
        }

        /// Like [`Self::start`] with `answer` for a probe; its `video` rows
        /// of a device in the request's `skip` list are left out, as the
        /// real helper leaves their tests out.
        pub(crate) fn start_with(version: Option<u32>, hold: bool, answer: Value) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let socket = dir.path().join("h.sock");
            let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
            let probes = Arc::new(AtomicUsize::new(0));
            let hold = hold.then(|| Arc::new(tokio::sync::Notify::new()));
            let (count, gate) = (probes.clone(), hold.clone());
            let actions = Arc::new(std::sync::Mutex::new(Vec::new()));
            let seen = actions.clone();
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    let (count, gate) = (count.clone(), gate.clone());
                    let (seen, answer) = (seen.clone(), answer.clone());
                    tokio::spawn(async move {
                        use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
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
                        let answer = match request["op"].as_str() {
                            Some("status") => {
                                let mut status =
                                    json!({"ok": true, "user": "root", "sessions": 0, "max": 8});
                                if let Some(v) = version {
                                    status["hardware"] = json!(v);
                                }
                                status
                            }
                            Some("hardware") => {
                                count.fetch_add(1, Ordering::SeqCst);
                                seen.lock().unwrap().push(request["action"].clone());
                                if let Some(gate) = gate {
                                    gate.notified().await;
                                }
                                let skip: Vec<String> = request["action"]["skip"]
                                    .as_array()
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(|k| k.as_str().map(str::to_string))
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                let mut answer = answer;
                                if let Some(rows) = answer["video"].as_array_mut() {
                                    rows.retain(|row| {
                                        let device = row["device"].as_str().unwrap_or_default();
                                        !skip.iter().any(|key| {
                                            row["pciAddress"].as_str() == Some(key.as_str())
                                                || device.strip_prefix("/dev/")
                                                    == Some(key.as_str())
                                        })
                                    });
                                }
                                answer
                            }
                            _ => {
                                json!({"ok": false, "code": "invalid", "message": "malformed request"})
                            }
                        };
                        let _ = write.write_all(format!("{answer}\n").as_bytes()).await;
                    });
                }
            });
            Self {
                socket,
                probes,
                actions,
                hold,
                _dir: dir,
            }
        }

        pub(crate) fn client(&self) -> TerminalClient {
            TerminalClient::new(&self.socket)
        }

        pub(crate) fn probes(&self) -> usize {
            self.probes.load(Ordering::SeqCst)
        }
    }

    fn fake_answer() -> Value {
        json!({
            "ok": true, "format": PROBE_FORMAT, "state": "done", "message": null,
            "startedAt": 1000, "finishedAt": 2000,
            "tools": {"gstreamer": "1.28.2"},
            "nvml": null, "v4l2": [],
            "video": [{
                "device": "cpu", "pciAddress": null, "api": "software", "codec": "h264",
                "direction": "encode", "element": "x264enc", "confirmed": true,
                "failure": null, "error": null, "hint": null, "ms": 600, "bytes": 321561
            }],
            "units": 3, "skipped": 0
        })
    }

    struct Rig {
        hardware: Arc<Hardware>,
        events: EventBus,
        _dir: tempfile::TempDir,
    }

    async fn rig(case: &str, client: Option<TerminalClient>) -> Rig {
        let dir = tempfile::tempdir().expect("tempdir");
        let db = crate::db::connect(&dir.path().join("rast.db"), 1)
            .await
            .expect("database");
        let events = EventBus::new();
        let hardware = Arc::new(Hardware::build(
            db,
            events.clone(),
            fixture_root(case),
            Some(Memory {
                total_bytes: 8 << 30,
                swap_total_bytes: 0,
            }),
            Some(client.unwrap_or_else(|| TerminalClient::new("/nonexistent/helper.sock"))),
        ));
        Rig {
            hardware,
            events,
            _dir: dir,
        }
    }

    #[tokio::test]
    async fn helper_off_reports_the_inventory() {
        let rig = rig("nvidia", None).await;
        let mut events = rig.events.subscribe();

        // Before any scan: the inventory, probe waiting.
        let report = rig.hardware.report().await;
        assert_eq!(report["probe"]["state"], "waiting");
        assert_eq!(report["scanning"], false);
        assert_eq!(report["gpus"].as_array().unwrap().len(), 2);

        assert!(rig.hardware.scan(false).await);
        let report = rig.hardware.report().await;
        assert_eq!(report["probe"]["state"], "helper-off");
        assert!(report["probe"]["message"]
            .as_str()
            .unwrap()
            .contains("sudo rast terminal enable"));
        assert_eq!(report["video"], json!([]));
        assert_eq!(report["summary"]["h264Encoders"], json!([]));
        assert_eq!(report["cpu"]["architecture"], "x86_64");
        assert_eq!(report["memory"]["totalBytes"], 8u64 << 30);
        assert!(report["scannedAt"].is_i64());
        assert_eq!(report["gpus"][1]["nvidia"]["nvml"], Value::Null);

        // Pages hear that a scan started and ended, for administrators only.
        let first = events.recv().await.unwrap();
        let second = events.recv().await.unwrap();
        for (event, scanning) in [(first, true), (second, false)] {
            assert_eq!(event.kind, EVENT);
            assert_eq!(event.scope, EventScope::Admin);
            assert_eq!(event.data, json!({ "scanning": scanning }));
        }
    }

    #[tokio::test]
    async fn old_helper_asks_for_a_restart() {
        let helper = FakeHelper::start(None, false);
        let rig = rig("intel-igpu", Some(helper.client())).await;
        rig.hardware.scan(false).await;
        let report = rig.hardware.report().await;
        assert_eq!(report["probe"]["state"], "helper-old");
        assert!(report["probe"]["message"]
            .as_str()
            .unwrap()
            .contains("restart rast-terminal.service"));
        assert_eq!(helper.probes(), 0, "an old helper is never asked to probe");
        assert_eq!(report["gpus"].as_array().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_phase_one_helper_still_probes() {
        // A helper from before GPU metrics says `hardware: 1`: the probe
        // asks for version 1 and confirms codecs as before.
        let helper = FakeHelper::start(Some(HARDWARE_PROBE_SINCE), false);
        const { assert!(HARDWARE_PROBE_SINCE < crate::terminal::HARDWARE_METRICS_SINCE) };
        let rig = rig("intel-igpu", Some(helper.client())).await;
        rig.hardware.scan(false).await;
        let report = rig.hardware.report().await;
        assert_eq!(report["probe"]["state"], "done");
        assert_eq!(helper.probes(), 1);
    }

    #[tokio::test]
    async fn probe_is_cached_by_fingerprint() {
        let helper = FakeHelper::start(Some(crate::terminal::HARDWARE_VERSION), false);
        let rig = rig("intel-igpu", Some(helper.client())).await;
        rig.hardware.scan(false).await;
        assert_eq!(helper.probes(), 1);
        let report = rig.hardware.report().await;
        assert_eq!(report["probe"]["state"], "done");
        assert_eq!(report["probe"]["fromCache"], false);
        assert_eq!(report["probe"]["tests"], 1);
        assert_eq!(report["probe"]["confirmed"], 1);
        assert_eq!(report["probe"]["tools"]["gstreamer"], "1.28.2");
        assert_eq!(report["summary"]["h264Encoders"][0]["element"], "x264enc");

        // The row is in `settings`; the same fingerprint reuses it.
        let raw = crate::db::get_setting(&rig.hardware.db, SETTING_KEY)
            .await
            .expect("stored");
        let fingerprint = rig
            .hardware
            .lock()
            .inventory
            .clone()
            .unwrap()
            .fingerprint
            .clone();
        assert!(raw.contains(&fingerprint), "the fingerprint is stored");
        rig.hardware.scan(false).await;
        assert_eq!(helper.probes(), 1, "same fingerprint: no new probe");
        assert_eq!(rig.hardware.report().await["probe"]["fromCache"], true);

        // A new process reads the row from the database.
        let again = Arc::new(Hardware::build(
            rig.hardware.db.clone(),
            EventBus::new(),
            fixture_root("intel-igpu"),
            None,
            Some(helper.client()),
        ));
        again.scan(false).await;
        assert_eq!(helper.probes(), 1);
        assert_eq!(again.report().await["probe"]["fromCache"], true);

        // Other drivers: another fingerprint, a new probe.
        let other = Arc::new(Hardware::build(
            rig.hardware.db.clone(),
            EventBus::new(),
            fixture_root("amd"),
            None,
            Some(helper.client()),
        ));
        other.scan(false).await;
        assert_eq!(helper.probes(), 2);
        assert_eq!(other.report().await["probe"]["fromCache"], false);
    }

    #[tokio::test]
    async fn rescan_ignores_the_cache() {
        let helper = FakeHelper::start(Some(crate::terminal::HARDWARE_VERSION), false);
        let rig = rig("no-gpu", Some(helper.client())).await;
        rig.hardware.scan(false).await;
        rig.hardware.scan(false).await;
        assert_eq!(helper.probes(), 1);
        assert!(rig.hardware.scan(true).await);
        assert_eq!(helper.probes(), 2);
        assert_eq!(rig.hardware.report().await["probe"]["fromCache"], false);
    }

    #[tokio::test]
    async fn no_scan_starts_while_an_install_holds_its_claim() {
        let helper = FakeHelper::start(Some(crate::terminal::HARDWARE_VERSION), false);
        let rig = rig("no-gpu", Some(helper.client())).await;
        rig.hardware.lock().installing = Some(install::Running {
            package: "p".to_string(),
            job_id: String::new(),
        });
        assert!(!rig.hardware.scan(true).await);
        assert_eq!(rig.hardware.rescan().await, Ok(Rescan::AfterInstall));
        assert_eq!(helper.probes(), 0);
        assert_eq!(rig.hardware.report().await["scanning"], false);
        // The install's own Rescan starts.
        assert_eq!(
            rig.hardware.rescan_after_install().await,
            Ok(Rescan::Started { skipped: vec![] })
        );
        for _ in 0..200 {
            if rig.hardware.report().await["scanning"] == false {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(helper.probes(), 1);
        // Once the claim ends, scans start as before.
        rig.hardware.lock().installing = None;
        assert!(rig.hardware.scan(true).await);
    }

    #[tokio::test]
    async fn one_scan_at_a_time() {
        let helper = FakeHelper::start(Some(crate::terminal::HARDWARE_VERSION), true);
        let rig = rig("no-gpu", Some(helper.client())).await;
        assert_eq!(
            rig.hardware.rescan().await,
            Ok(Rescan::Started { skipped: vec![] }),
            "the first Rescan starts a scan"
        );
        assert_eq!(
            rig.hardware.rescan().await,
            Ok(Rescan::Joined),
            "a second one joins it"
        );
        assert!(!rig.hardware.scan(false).await, "so does a start scan");
        assert_eq!(rig.hardware.report().await["scanning"], true);
        for _ in 0..100 {
            if helper.probes() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(helper.probes(), 1);
        helper.hold.as_ref().unwrap().notify_one();
        for _ in 0..200 {
            if rig.hardware.report().await["scanning"] == false {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let report = rig.hardware.report().await;
        assert_eq!(report["scanning"], false);
        assert_eq!(report["probe"]["state"], "done");
        assert_eq!(helper.probes(), 1, "one probe for all the requests");
    }

    #[test]
    fn fixtures_have_the_files_the_readers_need() {
        for case in CASES {
            let root = fixture_root(case);
            for file in [
                "proc/cpuinfo",
                "proc/sys/kernel/osrelease",
                "usr/bin/gst-launch-1.0",
            ] {
                assert!(root.join(file).is_file(), "{case}: missing {file}");
            }
            let probe = std::fs::read_to_string(case_dir(case).join("probe.json"))
                .unwrap_or_else(|e| panic!("{case}: probe.json: {e}"));
            let probe: serde_json::Value = serde_json::from_str(&probe).expect("probe.json parses");
            assert!(
                probe.get("units").is_some_and(|u| u.is_object()),
                "{case}: units"
            );

            // Every PCI device is a link to a folder with its attributes.
            let devices = root.join("sys/bus/pci/devices");
            for entry in std::fs::read_dir(&devices).expect("pci devices") {
                let path = entry.expect("entry").path();
                assert!(is_symlink(&path), "{case}: {path:?} is not a symlink");
                for attr in ["class", "vendor", "device"] {
                    assert!(path.join(attr).is_file(), "{case}: {path:?} lacks {attr}");
                }
                if std::fs::read_to_string(path.join("class"))
                    .unwrap()
                    .starts_with("0x03")
                {
                    assert!(path.join("drm").is_dir(), "{case}: {path:?} lacks drm/");
                    assert!(is_symlink(&path.join("driver")), "{case}: driver link");
                }
            }

            // Disks are links to folders with their attributes.
            for entry in std::fs::read_dir(root.join("sys/block")).expect("sys/block") {
                let path = entry.expect("entry").path();
                assert!(is_symlink(&path), "{case}: {path:?} is not a symlink");
                for attr in ["size", "removable", "queue/rotational"] {
                    assert!(path.join(attr).is_file(), "{case}: {path:?} lacks {attr}");
                }
            }

            // Device nodes stand in as empty regular files.
            let dev = root.join("dev");
            assert!(dev.is_dir(), "{case}: dev/");
        }

        let nvidia = fixture_root("nvidia");
        assert!(nvidia.join("sys/module/nvidia/version").is_file());
        assert!(nvidia
            .join("proc/driver/nvidia/gpus/0000:01:00.0/information")
            .is_file());
        for lib in ["libnvidia-ml.so.1", "libcuda.so.1"] {
            assert!(is_symlink(
                &nvidia.join("usr/lib/x86_64-linux-gnu").join(lib)
            ));
        }
        assert!(!nvidia
            .join("usr/lib/x86_64-linux-gnu/libnvidia-encode.so.1")
            .exists());

        let pi = fixture_root("rpi-v4l2");
        for n in [0, 10, 11, 12, 18, 31] {
            let node = pi.join(format!("sys/class/video4linux/video{n}"));
            assert!(node.join("name").is_file() && node.join("dev").is_file());
            assert!(node.join("device").is_dir(), "video{n}: device link");
            assert!(is_symlink(&node.join("device")));
            assert!(pi.join(format!("dev/video{n}")).is_file());
        }
        assert!(is_symlink(
            &pi.join("sys/class/video4linux/video0/device/driver")
        ));

        let intel = fixture_root("intel-igpu");
        let accel = intel.join("sys/class/accel/accel0");
        assert!(accel.join("dev").is_file() && is_symlink(&accel.join("device")));

        // The live readers' files (phase 2).
        let pci = |case: &str, address: &str| {
            fixture_root(case).join("sys/bus/pci/devices").join(address)
        };
        for (case, address, status) in [
            ("nvidia", "0000:01:00.0", "suspended"),
            ("nvidia", "0000:00:02.0", "active"),
            ("amd", "0000:03:00.0", "active"),
            ("amd", "0000:12:00.0", "active"),
            ("intel-igpu", "0000:00:02.0", "active"),
            ("intel-xe", "0000:03:00.0", "active"),
        ] {
            let dir = pci(case, address);
            let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
            assert_eq!(
                read("power/runtime_status").trim(),
                status,
                "{case} {address}"
            );
            assert!(!read("power/control").trim().is_empty(), "{case} {address}");
        }
        assert!(nvidia
            .join("proc/driver/nvidia/gpus/0000:01:00.0/power")
            .is_file());
        assert!(pci("nvidia", "0000:00:02.0")
            .join("drm/card1/gt_act_freq_mhz")
            .is_file());
        for case in ["nvidia", "intel-igpu"] {
            let pmu = fixture_root(case).join("sys/bus/event_source/devices/i915");
            for f in [
                "type",
                "cpumask",
                "format/i915_eventid",
                "events/rcs0-busy",
                "events/vcs0-busy",
                "events/vecs0-busy",
                "events/bcs0-busy",
            ] {
                assert!(pmu.join(f).is_file(), "{case}: i915 PMU lacks {f}");
            }
        }
        for f in ["ccs0-busy", "vcs1-busy"] {
            assert!(fixture_root("intel-igpu")
                .join("sys/bus/event_source/devices/i915/events")
                .join(f)
                .is_file());
        }
        assert!(pci("intel-igpu", "0000:00:02.0")
            .join("drm/card0/gt_act_freq_mhz")
            .is_file());
        for f in [
            "gpu_busy_percent",
            "mem_info_vram_used",
            "mem_info_vram_total",
        ] {
            for address in ["0000:03:00.0", "0000:12:00.0"] {
                assert!(pci("amd", address).join(f).is_file(), "amd {address}: {f}");
            }
        }
        let amd = pci("amd", "0000:03:00.0");
        for f in [
            "hwmon/hwmon2/name",
            "vcn_busy_percent",
            "hwmon/hwmon2/temp1_input",
            "hwmon/hwmon2/temp1_label",
            "hwmon/hwmon2/temp2_label",
            "hwmon/hwmon2/power1_input",
            "hwmon/hwmon2/freq1_input",
        ] {
            assert!(amd.join(f).is_file(), "amd: {f}");
        }
        let igpu = pci("amd", "0000:12:00.0");
        assert!(igpu.join("hwmon/hwmon3/power1_average").is_file());
        assert!(!igpu.join("vcn_busy_percent").exists());

        // The new Intel Arc (xe) case.
        let xe = fixture_root("intel-xe");
        let gpu = xe.join("sys/bus/pci/devices/0000:03:00.0");
        assert!(is_symlink(&gpu) && is_symlink(&gpu.join("driver")));
        assert!(gpu.join("drm/card0/dev").is_file() && gpu.join("drm/renderD128/dev").is_file());
        assert!(gpu.join("tile0/gt0/freq0/act_freq").is_file());
        for f in ["energy1_input", "temp2_input", "temp2_label"] {
            assert!(gpu.join("hwmon/hwmon3").join(f).is_file(), "xe: {f}");
        }
        let pmu = xe.join("sys/bus/event_source/devices/xe_0000_03_00.0");
        for f in [
            "type",
            "cpumask",
            "format/event",
            "format/gt",
            "format/engine_class",
            "format/engine_instance",
            "events/engine-active-ticks",
            "events/engine-total-ticks",
        ] {
            assert!(pmu.join(f).is_file(), "xe PMU: {f}");
        }
        assert!(xe.join("dev/dri/renderD128").is_file());
    }
}
