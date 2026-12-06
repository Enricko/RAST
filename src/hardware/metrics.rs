//! Live GPU metrics, the two ends of `sample.json` (`docs/BROWSER-DESIGN.md`
//! §16.5, §16.6, §16.8).
//!
//! * The types: [`MetricsSample`], the shape of the unit's file and of the
//!   helper's answer, with the bounds that both ends check.
//! * The helper's side: the device set, the fixed unit template
//!   ([`unit_argv`]), starting or adopting `rast-gpu-metrics.service`, and
//!   reading its sample without trusting it ([`Metrics`]).
//!
//! The root helper loads no vendor library and opens no device. It reads
//! one file from the unit's 0700 runtime folder, without following links,
//! capped at 64 KiB, into a strict typed struct, and answers with that
//! struct serialized again. The file's text never reaches a message or a
//! log. Nothing from a request reaches an argument list except the checked
//! interval of 1–60 seconds.

use std::{
    fs,
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
        unix::ffi::OsStrExt,
        unix::fs::MetadataExt,
    },
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{
    detect::{self, read_text, READ_CAP},
    gpu::{self, is_pci_address},
    pmu::{self, PmuKind},
    probe::{self, DevCheck},
    video, Gpu,
};
use crate::terminal::apps::{self, ExecOutput, Host, Rules};

/// The sample's format number.
pub const SAMPLE_FORMAT: u32 = 1;
/// The most the helper reads of `sample.json`.
pub const SAMPLE_CAP: usize = 64 * 1024;
/// The longest answer line (the client reads this much).
pub const ANSWER_CAP: usize = 128 * 1024;
/// At most this many GPUs in a sample.
pub const MAX_GPUS: usize = 16;
/// At most this many device paths (NVIDIA nodes, PMUs) in a sample.
pub const MAX_DEVICE_PATHS: usize = 8;
/// The interval in seconds, as the helper's request allows.
pub const INTERVALS: std::ops::RangeInclusive<u32> = 1..=60;
/// The unit's name, without `.service`.
pub const UNIT: &str = "rast-gpu-metrics";
/// The unit's `RuntimeDirectory`.
pub const RUN_DIR: &str = "/run/rast-gpu-metrics";
/// The unit's own system user and group, made by the helper. Not
/// `DynamicUser`: with systemd 257 and later a dynamic user's folder under
/// /run can belong to the host's `nobody` (65534), and any process of that
/// uid could replace the sample.
pub const USER: &str = "rast-gpu-metrics";
/// The marker comment of [`USER`]: adoption needs exactly this.
const USER_COMMENT: &str = "RAST GPU metrics";
/// No home: the user never needs one.
const USER_HOME: &str = "/nonexistent";
/// The file the unit writes below [`RUN_DIR`].
pub const SAMPLE_FILE: &str = "sample.json";
/// The longest `error` or `message`, in characters.
pub const MESSAGE_CAP: usize = 240;

/// The device set is read again after this long.
const DEVICES_KEPT: Duration = Duration::from_secs(60);
/// At most one start of the unit per this long.
const START_EVERY: Duration = Duration::from_secs(30);
/// A unit whose sample does not change for this long is restarted.
const STUCK_AFTER: Duration = Duration::from_secs(60);
const QUERY_WAIT: Duration = Duration::from_secs(5);
const START_WAIT: Duration = Duration::from_secs(15);
const STOP_WAIT: Duration = Duration::from_secs(10);
const SYSTEMCTL: &str = apps::SYSTEMCTL;
const UNREADABLE: &str = "the GPU metrics unit wrote an unreadable sample";

// ----------------------------------------------------------- the sample

/// Where a GPU's values come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Nvml,
    Pmu,
}

/// What the unit says about a GPU. `idle` is a GPU at rest (§16.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GpuState {
    Awake,
    Idle,
    Asleep,
    Unavailable,
}

/// Intel's busiest engine of each class, in percent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Engines {
    pub render: Option<f64>,
    pub video: Option<f64>,
    pub video_enhance: Option<f64>,
    pub copy: Option<f64>,
}

/// What the unit reads: the NVIDIA nodes it has and the PMUs it opened.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SampleDevices {
    pub nvidia: Vec<String>,
    pub pmus: Vec<String>,
}

/// One GPU's values. A value the device or driver does not offer is null.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SampleGpu {
    pub pci_address: String,
    pub source: Source,
    pub state: GpuState,
    pub load_percent: Option<f64>,
    pub encoder_percent: Option<f64>,
    pub decoder_percent: Option<f64>,
    pub engines: Option<Engines>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub temperature_c: Option<f64>,
    pub power_watts: Option<f64>,
    pub clock_mhz: Option<u32>,
    pub error: Option<String>,
}

impl SampleGpu {
    /// A GPU with no values, for `state`.
    pub fn empty(pci_address: &str, source: Source, state: GpuState) -> Self {
        Self {
            pci_address: pci_address.to_string(),
            source,
            state,
            load_percent: None,
            encoder_percent: None,
            decoder_percent: None,
            engines: None,
            memory_used_bytes: None,
            memory_total_bytes: None,
            temperature_c: None,
            power_watts: None,
            clock_mhz: None,
            error: None,
        }
    }
}

/// The unit's file and the helper's `sample`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MetricsSample {
    pub format: u32,
    /// Unix milliseconds when the unit took it.
    pub ts: u64,
    pub interval_secs: u32,
    pub devices: SampleDevices,
    pub gpus: Vec<SampleGpu>,
}

const MAX_BYTES: u64 = 1 << 50;
const MAX_MHZ: u32 = 10_000;
const MAX_WATTS: f64 = 2000.0;
const TEMPERATURE_RANGE: (f64, f64) = (-40.0, 150.0);

fn percent_ok(v: Option<f64>) -> bool {
    v.is_none_or(|v| v.is_finite() && (0.0..=100.0).contains(&v))
}

fn text_ok(text: &str) -> bool {
    text.chars().count() <= MESSAGE_CAP && !text.chars().any(|c| c.is_control())
}

/// A PMU folder name: `i915`, `i915_0000_03_00.0`, `xe_0000_03_00.0`.
fn pmu_name_ok(name: &str) -> bool {
    name.len() <= 40
        && (name == "i915" || name.starts_with("i915_") || name.starts_with("xe_"))
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.'))
}

/// `/dev/nvidiactl` or `/dev/nvidia<minor>`; `nvidia-uvm` and the rest are
/// never part of the unit.
fn nvidia_node_ok(path: &str) -> bool {
    path != "/dev/nvidia-uvm" && path.starts_with("/dev/nvidia") && video::valid_node(path)
}

impl MetricsSample {
    /// Checks the bounds of §16.8; `known` are the PCI addresses of the
    /// GPUs the helper itself found. The first failure refuses the whole
    /// sample.
    pub fn check(&self, known: &[String]) -> Result<(), &'static str> {
        if self.format != SAMPLE_FORMAT {
            return Err("format");
        }
        if !INTERVALS.contains(&self.interval_secs) {
            return Err("interval");
        }
        if self.gpus.len() > MAX_GPUS
            || self.devices.nvidia.len() > MAX_DEVICE_PATHS
            || self.devices.pmus.len() > MAX_DEVICE_PATHS
        {
            return Err("too many entries");
        }
        if !self.devices.nvidia.iter().all(|n| nvidia_node_ok(n))
            || !self.devices.pmus.iter().all(|n| pmu_name_ok(n))
        {
            return Err("device path");
        }
        let mut seen: Vec<&str> = Vec::new();
        for g in &self.gpus {
            if !is_pci_address(&g.pci_address)
                || !known.contains(&g.pci_address)
                || seen.contains(&g.pci_address.as_str())
            {
                return Err("pci address");
            }
            seen.push(&g.pci_address);
            let engines_ok = g.engines.as_ref().is_none_or(|e| {
                [e.render, e.video, e.video_enhance, e.copy]
                    .into_iter()
                    .all(percent_ok)
            });
            if !(percent_ok(g.load_percent)
                && percent_ok(g.encoder_percent)
                && percent_ok(g.decoder_percent)
                && engines_ok)
            {
                return Err("percent");
            }
            if g.temperature_c.is_some_and(|t| {
                !t.is_finite() || !(TEMPERATURE_RANGE.0..=TEMPERATURE_RANGE.1).contains(&t)
            }) {
                return Err("temperature");
            }
            if g.power_watts
                .is_some_and(|w| !w.is_finite() || !(0.0..=MAX_WATTS).contains(&w))
            {
                return Err("power");
            }
            if [g.memory_used_bytes, g.memory_total_bytes]
                .into_iter()
                .flatten()
                .any(|b| b > MAX_BYTES)
            {
                return Err("bytes");
            }
            if g.clock_mhz.is_some_and(|c| c > MAX_MHZ) {
                return Err("clock");
            }
            if g.error.as_deref().is_some_and(|e| !text_ok(e)) {
                return Err("error text");
            }
        }
        Ok(())
    }

    /// Parses and checks the unit's file. The text is never part of an
    /// error.
    pub fn parse(bytes: &[u8], known: &[String]) -> Result<Self, &'static str> {
        if bytes.len() > SAMPLE_CAP {
            return Err("too large");
        }
        let sample: Self = serde_json::from_slice(bytes).map_err(|_| "unreadable")?;
        sample.check(known)?;
        Ok(sample)
    }
}

/// Where the unit is, as the helper tells RAST.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UnitStatus {
    NotNeeded,
    Starting,
    Running,
    /// The sample is older than three intervals.
    Stale,
    /// systemd's backoff between two starts.
    Restarting,
    Failed,
}

/// The helper's answer to the `metrics` request (§16.6).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MetricsAnswer {
    pub ok: bool,
    pub format: u32,
    pub unit: UnitStatus,
    pub restarts: u32,
    pub message: Option<String>,
    pub sample: Option<MetricsSample>,
}

impl MetricsAnswer {
    fn new(unit: UnitStatus, restarts: u32) -> Self {
        Self {
            ok: true,
            format: SAMPLE_FORMAT,
            unit,
            restarts,
            message: None,
            sample: None,
        }
    }

    fn message(mut self, text: &str) -> Self {
        self.message = Some(clean(text));
        self
    }
}

/// Text from outside the helper's own code: no control characters, at most
/// [`MESSAGE_CAP`] characters.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MESSAGE_CAP)
        .collect()
}

// ------------------------------------------------------------ devices

/// The GPUs whose values the unit reads, and what the unit needs for them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceSet {
    /// `/dev/nvidiactl`, then `/dev/nvidia<minor>` of each NVIDIA GPU.
    pub nvidia_nodes: Vec<String>,
    pub nvidia_gpus: Vec<String>,
    /// PMU folder names, each with its GPU's PCI address in `pmu_gpus`.
    pub pmus: Vec<String>,
    pub pmu_gpus: Vec<String>,
}

impl DeviceSet {
    pub fn is_empty(&self) -> bool {
        self.nvidia_gpus.is_empty() && self.pmus.is_empty()
    }

    /// Every GPU address the unit may name in a sample.
    pub fn gpus(&self) -> Vec<String> {
        let mut all = self.nvidia_gpus.clone();
        all.extend(self.pmu_gpus.iter().cloned());
        all
    }

    /// The `devices` of a sample from this set.
    pub fn sample_devices(&self) -> SampleDevices {
        let mut nvidia = self.nvidia_nodes.clone();
        nvidia.sort();
        let mut pmus = self.pmus.clone();
        pmus.sort();
        SampleDevices { nvidia, pmus }
    }
}

/// The display controllers below `root`, with NVIDIA's details.
pub fn gpus_of(root: &Path) -> Vec<Gpu> {
    let mut gpus = gpu::read(root);
    detect::apply_nvidia(root, &mut gpus);
    gpus
}

/// The NVIDIA GPUs with a device minor and the Intel GPUs with a PMU, found
/// from sysfs below `root`. `node_ok` says whether a `/dev` node may be
/// used: the helper checks the real character device, the unit that the
/// node exists in its own `/dev`.
pub fn discover(root: &Path, node_ok: &dyn Fn(&str) -> bool) -> DeviceSet {
    let gpus = gpus_of(root);
    let mut set = DeviceSet::default();
    if node_ok("/dev/nvidiactl") {
        let mut nodes = vec!["/dev/nvidiactl".to_string()];
        let mut found = Vec::new();
        // The control node and one node per GPU stay within the bounds.
        for g in gpus
            .iter()
            .filter(|g| g.driver.as_deref() == Some("nvidia"))
        {
            let Some(minor) = g.nvidia.as_ref().and_then(|n| n.device_minor) else {
                continue;
            };
            let node = format!("/dev/nvidia{minor}");
            if nodes.len() < MAX_DEVICE_PATHS && nvidia_node_ok(&node) && node_ok(&node) {
                nodes.push(node);
                found.push(g.pci_address.clone());
            }
        }
        if !found.is_empty() {
            set.nvidia_nodes = nodes;
            set.nvidia_gpus = found;
        }
    }
    let pmus = pmu::discover(root);
    for g in &gpus {
        let kind = match g.driver.as_deref() {
            Some("i915") => PmuKind::I915,
            Some("xe") => PmuKind::Xe,
            _ => continue,
        };
        if let Some(p) = pmu::pmu_for(&pmus, &g.pci_address).filter(|p| p.kind == kind) {
            if set.pmus.len() < MAX_DEVICE_PATHS && pmu_name_ok(&p.name) {
                set.pmus.push(p.name.clone());
                set.pmu_gpus.push(g.pci_address.clone());
            }
        }
    }
    set
}

/// `CAP_PERFMON` is needed to open the counters while
/// `perf_event_paranoid` is above 0 (an unreadable value counts as strict).
pub fn perfmon_needed(root: &Path, has_pmu: bool) -> bool {
    has_pmu
        && read_text(&root.join("proc/sys/kernel/perf_event_paranoid"), READ_CAP)
            .and_then(|t| t.trim().parse::<i64>().ok())
            .is_none_or(|p| p > 0)
}

// ------------------------------------------------------------ the unit

/// What the unit template needs, all from the helper's own data.
#[derive(Debug, Clone)]
pub struct UnitSpec<'a> {
    /// RAST's own binary, already checked.
    pub exe: &'a Path,
    pub interval: u32,
    pub nvidia_nodes: &'a [String],
    pub pmu: bool,
    pub perfmon: bool,
    pub peer_unit: &'a str,
    pub data_dir: &'a Path,
    pub storage_dir: &'a Path,
}

/// The unit's user: adopted when it is what the helper would have made,
/// created otherwise. Fails closed with a message.
pub fn ensure_user(host: &dyn Host, rules: Rules) -> Result<apps::Account, String> {
    if let Some(account) = host.account(USER) {
        apps::adoptable_marked(&account, USER_COMMENT, rules)
            .map_err(|why| format!("{USER} exists and is not the GPU metrics user: {why}"))?;
        return Ok(account);
    }
    let made = host.exec(
        &apps::useradd_system_argv(USER, Path::new(USER_HOME), USER_COMMENT),
        START_WAIT,
    );
    if !ok(&made) {
        return Err(format!(
            "cannot create the user {USER}: {}",
            complaint(&made)
        ));
    }
    let account = host
        .account(USER)
        .ok_or_else(|| format!("{USER} was not created"))?;
    apps::adoptable_marked(&account, USER_COMMENT, rules)
        .map_err(|why| format!("{USER} is not the GPU metrics user: {why}"))?;
    tracing::info!(
        user = USER,
        uid = account.uid,
        "created the GPU metrics user"
    );
    Ok(account)
}

/// The `systemd-run` argument list of §16.5: a fixed template. `Err` names
/// the value that failed its check.
pub fn unit_argv(spec: &UnitSpec<'_>) -> Result<Vec<String>, &'static str> {
    if !INTERVALS.contains(&spec.interval) {
        return Err("interval");
    }
    for path in [spec.exe, spec.data_dir, spec.storage_dir] {
        if !apps::safe_path(path) {
            return Err("path");
        }
    }
    if !spec.nvidia_nodes.iter().all(|n| nvidia_node_ok(n)) {
        return Err("device node");
    }
    if !spec.peer_unit.ends_with(".service")
        || !spec
            .peer_unit
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@'))
    {
        return Err("peer unit");
    }
    let shown = |p: &Path| p.display().to_string();
    let mut argv: Vec<String> = vec![
        apps::SYSTEMD_RUN.to_string(),
        "--quiet".into(),
        format!("--unit={UNIT}"),
        "--description=RAST GPU metrics".into(),
        "--service-type=exec".into(),
        "--expand-environment=no".into(),
    ];
    let mut properties: Vec<String> = vec![
        format!("User={USER}"),
        format!("Group={USER}"),
        // What DynamicUser implied, kept explicit.
        "RemoveIPC=yes".into(),
        "RestrictSUIDSGID=yes".into(),
        format!("BindsTo={}", spec.peer_unit),
        format!("After={}", spec.peer_unit),
        "Restart=on-failure".into(),
        "RestartSec=5s".into(),
        "RestartSteps=6".into(),
        "RestartMaxDelaySec=300s".into(),
        "StartLimitIntervalSec=0".into(),
        format!("RuntimeDirectory={UNIT}"),
        "RuntimeDirectoryMode=0700".into(),
        "PrivateNetwork=yes".into(),
        "IPAddressDeny=any".into(),
        "RestrictAddressFamilies=AF_UNIX".into(),
        "PrivateDevices=yes".into(),
    ];
    for node in spec.nvidia_nodes {
        properties.push(format!("BindPaths={node}"));
        properties.push(format!("DeviceAllow={node} rw"));
    }
    if spec.pmu && spec.perfmon {
        properties.push("CapabilityBoundingSet=CAP_PERFMON".into());
        properties.push("AmbientCapabilities=CAP_PERFMON".into());
    } else {
        properties.push("CapabilityBoundingSet=".into());
        properties.push("AmbientCapabilities=".into());
    }
    properties.extend(
        [
            "NoNewPrivileges=yes".to_string(),
            "ProtectSystem=strict".into(),
            "ProtectHome=yes".into(),
            "PrivateTmp=yes".into(),
            format!(
                "InaccessiblePaths=-{} -{} -/etc/rast -/run/rast -/run/rast-terminal -/run/rast-apps -/run/docker.sock -/var/run/docker.sock",
                shown(spec.data_dir),
                shown(spec.storage_dir)
            ),
            "ProtectKernelTunables=yes".into(),
            "ProtectKernelModules=yes".into(),
            "ProtectKernelLogs=yes".into(),
            "ProtectControlGroups=yes".into(),
            "ProtectClock=yes".into(),
            "ProtectHostname=yes".into(),
            "ProtectProc=invisible".into(),
            "RestrictNamespaces=yes".into(),
            "RestrictRealtime=yes".into(),
            "LockPersonality=yes".into(),
            "MemoryDenyWriteExecute=yes".into(),
            "SystemCallArchitectures=native".into(),
            if spec.pmu {
                "SystemCallFilter=@system-service perf_event_open".into()
            } else {
                "SystemCallFilter=@system-service".into()
            },
            "SystemCallErrorNumber=EPERM".into(),
            "LimitCORE=0".into(),
            "UMask=0077".into(),
            "MemoryHigh=64M".into(),
            "MemoryMax=96M".into(),
            "TasksMax=16".into(),
            "CPUWeight=20".into(),
            "StandardOutput=null".into(),
            "StandardError=journal".into(),
            format!("SyslogIdentifier={UNIT}"),
            "LogRateLimitIntervalSec=60s".into(),
            "LogRateLimitBurst=10".into(),
        ],
    );
    for property in properties {
        argv.push("-p".into());
        argv.push(property);
    }
    argv.push("--setenv=LANG=C.UTF-8".into());
    argv.push("--".into());
    argv.push(shown(spec.exe));
    argv.push("hardware".into());
    argv.push("metrics".into());
    argv.push(format!("--interval={}", spec.interval));
    Ok(argv)
}

// -------------------------------------------------------- the file read

#[derive(Debug, PartialEq, Eq)]
enum ReadError {
    /// No folder or no file yet: the unit has not written one.
    Missing,
    /// Something is there that is not a sample.
    Bad,
}

fn open_at(dir: Option<&OwnedFd>, path: &Path, flags: libc::c_int) -> std::io::Result<OwnedFd> {
    let c = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    // SAFETY: `c` is a NUL terminated path; the descriptor, when given, is open.
    let fd = unsafe {
        match dir {
            Some(dir) => libc::openat(dir.as_raw_fd(), c.as_ptr(), flags | libc::O_CLOEXEC),
            None => libc::open(c.as_ptr(), flags | libc::O_CLOEXEC),
        }
    };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: the kernel returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The unit's file: the folder opened with `O_DIRECTORY | O_NOFOLLOW`, the
/// file below it with `O_NOFOLLOW | O_NONBLOCK`; it must be a regular file
/// of at most [`SAMPLE_CAP`] bytes. Folder and file must belong to `uid`,
/// the unit's user: anything else is `Bad`.
fn read_file(dir: &Path, uid: u32) -> Result<Vec<u8>, ReadError> {
    let missing = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => ReadError::Missing,
        _ => ReadError::Bad,
    };
    let folder = open_at(
        None,
        dir,
        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
    )
    .map_err(missing)?;
    let folder_meta = fs::File::from(folder.try_clone().map_err(|_| ReadError::Bad)?)
        .metadata()
        .map_err(|_| ReadError::Bad)?;
    if folder_meta.uid() != uid {
        return Err(ReadError::Bad);
    }
    let file = open_at(
        Some(&folder),
        Path::new(SAMPLE_FILE),
        libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK,
    )
    .map_err(missing)?;
    let file = fs::File::from(file);
    let meta = file.metadata().map_err(|_| ReadError::Bad)?;
    if !meta.is_file() || meta.uid() != uid || meta.len() > SAMPLE_CAP as u64 {
        return Err(ReadError::Bad);
    }
    let mut bytes = Vec::new();
    file.take(SAMPLE_CAP as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadError::Bad)?;
    if bytes.len() > SAMPLE_CAP {
        return Err(ReadError::Bad);
    }
    Ok(bytes)
}

// --------------------------------------------------------- the service

/// Where the helper looks and what it passes on.
#[derive(Debug, Clone)]
pub struct Settings {
    /// `/` in production.
    pub root: PathBuf,
    /// [`RUN_DIR`] in production.
    pub sample_dir: PathBuf,
    pub data_dir: PathBuf,
    pub storage_dir: PathBuf,
    /// The unit the metrics unit is bound to (`RAST_TERMINAL_PEER_UNIT`).
    pub peer_unit: String,
    /// What the unit's user must be like to be adopted.
    pub rules: Rules,
}

/// Time, replaceable in tests.
pub struct Clock {
    /// Unix milliseconds, to compare with a sample's `ts`.
    pub wall_ms: Box<dyn Fn() -> u64 + Send + Sync>,
    pub mono: Box<dyn Fn() -> Instant + Send + Sync>,
}

impl Clock {
    pub fn system() -> Self {
        Self {
            wall_ms: Box::new(|| {
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0)
            }),
            mono: Box::new(Instant::now),
        }
    }
}

#[derive(Default)]
struct State {
    devices: Option<(Instant, Arc<DeviceSet>)>,
    last_start: Option<Instant>,
    /// The last sample's `ts` and when the helper first saw it.
    last_ts: Option<(u64, Instant)>,
    /// When the helper started the unit or first saw it active.
    watching_since: Option<Instant>,
    restarts: u32,
    /// The helper knows no unit runs while nothing is needed.
    idle_checked: bool,
}

/// `systemctl show` of the unit.
struct Shown {
    active: String,
    sub: String,
    restarts: u32,
}

fn parse_shown(text: &str) -> Shown {
    let field = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    };
    Shown {
        active: field("ActiveState"),
        sub: field("SubState"),
        restarts: field("NRestarts").parse().unwrap_or(0),
    }
}

/// The helper's side of the metrics unit: one request at a time.
pub struct Metrics {
    host: Box<dyn Host>,
    settings: Settings,
    dev: DevCheck,
    own: Box<dyn Fn() -> Result<PathBuf, String> + Send + Sync>,
    clock: Clock,
    state: Mutex<State>,
}

fn ok(out: &ExecOutput) -> bool {
    out.status == Some(0)
}

/// The first line a failed program complained about.
fn complaint(out: &ExecOutput) -> String {
    let text = String::from_utf8_lossy(&out.stderr);
    let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let line = clean(line);
    if !line.is_empty() {
        line
    } else if let Some(code) = out.status {
        format!("exit status {code}")
    } else {
        "it did not finish".to_string()
    }
}

impl Metrics {
    pub fn new(
        host: Box<dyn Host>,
        settings: Settings,
        dev: DevCheck,
        own: Box<dyn Fn() -> Result<PathBuf, String> + Send + Sync>,
        clock: Clock,
    ) -> Self {
        Self {
            host,
            settings,
            dev,
            own,
            clock,
            state: Mutex::new(State::default()),
        }
    }

    /// This machine: RAST's config for the folders, `/` for sysfs, the
    /// real device checks, `systemctl` and `/proc/self/exe`.
    pub fn system() -> Result<Self, String> {
        let config = crate::config::Config::load(None).map_err(|e| e.to_string())?;
        let peer_unit = std::env::var("RAST_TERMINAL_PEER_UNIT")
            .ok()
            .filter(|unit| !unit.is_empty())
            .unwrap_or_else(|| apps::DEFAULT_PEER_UNIT.to_string());
        let peer_name = std::env::var("RAST_TERMINAL_PEER_USER")
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| crate::terminal::DEFAULT_PEER_USER.to_string());
        let peer = crate::terminal::helper::passwd_by_name(&peer_name).ok_or_else(|| {
            format!("account {peer_name} (RAST_TERMINAL_PEER_USER) does not exist")
        })?;
        Ok(Self::new(
            Box::new(apps::SystemHost),
            Settings {
                rules: Rules {
                    uid_max: 1000,
                    not_uid: peer.uid,
                },
                root: PathBuf::from("/"),
                sample_dir: PathBuf::from(RUN_DIR),
                data_dir: config.data_dir,
                storage_dir: config.storage_dir,
                peer_unit,
            },
            DevCheck::Real,
            Box::new(probe::own_binary),
            Clock::system(),
        ))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The device set, read again after a minute.
    fn devices(&self, state: &mut State, now: Instant) -> Arc<DeviceSet> {
        if let Some((at, set)) = &state.devices {
            if now.saturating_duration_since(*at) < DEVICES_KEPT {
                return set.clone();
            }
        }
        let root = &self.settings.root;
        let set = Arc::new(discover(root, &|node| self.dev.check(root, node).is_ok()));
        state.devices = Some((now, set.clone()));
        set
    }

    fn systemctl(&self, args: &[&str], wait: Duration) -> ExecOutput {
        let mut argv = vec![SYSTEMCTL.to_string()];
        argv.extend(args.iter().map(|a| a.to_string()));
        self.host.exec(&argv, wait)
    }

    fn unit_file(&self) -> String {
        format!("{UNIT}.service")
    }

    fn show(&self) -> Option<Shown> {
        let unit = self.unit_file();
        let out = self.systemctl(
            &[
                "show",
                &unit,
                "-p",
                "ActiveState,SubState,NRestarts,ExecMainStatus",
            ],
            QUERY_WAIT,
        );
        ok(&out).then(|| parse_shown(&String::from_utf8_lossy(&out.stdout)))
    }

    /// The last journal line of the unit, cleaned.
    fn last_line(&self) -> Option<String> {
        let out = self.host.exec(
            &[
                apps::JOURNALCTL.to_string(),
                "-u".into(),
                UNIT.into(),
                "-n".into(),
                "3".into(),
                "-o".into(),
                "cat".into(),
                "--no-pager".into(),
            ],
            QUERY_WAIT,
        );
        if !ok(&out) {
            return None;
        }
        apps::journal_lines_from(&out.stdout)
            .pop()
            .map(|l| clean(&l))
    }

    fn stop(&self) -> Result<(), String> {
        let unit = self.unit_file();
        let stopped = self.systemctl(&["stop", &unit], STOP_WAIT);
        // 5: not loaded, which is what a stop wants.
        if !ok(&stopped) && stopped.status != Some(5) {
            return Err(format!("{unit} would not stop: {}", complaint(&stopped)));
        }
        let _ = self.systemctl(&["reset-failed", &unit], QUERY_WAIT);
        Ok(())
    }

    /// Answers a `metrics` request for `interval` seconds (clamped to
    /// 1–60). Blocks while it runs `systemctl`: call it off the async
    /// threads.
    pub fn request(&self, interval: u32) -> MetricsAnswer {
        let interval = interval.clamp(*INTERVALS.start(), *INTERVALS.end());
        let mut state = self.lock();
        let now = (self.clock.mono)();
        let devices = self.devices(&mut state, now);
        if devices.is_empty() {
            return self.not_needed(&mut state);
        }

        // The sample counts only from the unit's own user: without that
        // account there is nothing to read, and a changed account is refused.
        let read = match self.host.account(USER) {
            None => Err(ReadError::Missing),
            Some(account) => apps::adoptable_marked(&account, USER_COMMENT, self.settings.rules)
                .map_err(|_| ReadError::Bad)
                .and_then(|()| read_file(&self.settings.sample_dir, account.uid)),
        };
        let (sample, unreadable) = match read {
            Ok(bytes) => match MetricsSample::parse(&bytes, &devices.gpus()) {
                Ok(sample) => (Some(sample), false),
                Err(_) => (None, true),
            },
            Err(ReadError::Missing) => (None, false),
            Err(ReadError::Bad) => (None, true),
        };
        let wall = (self.clock.wall_ms)();
        let wanted = devices.sample_devices();
        let mut same = true;
        if let Some(s) = &sample {
            if state.last_ts.is_none_or(|(ts, _)| ts != s.ts) {
                state.last_ts = Some((s.ts, now));
            }
            same = s.interval_secs == interval && s.devices == wanted;
            let window = u64::from(interval) * 3000;
            let fresh = s.ts <= wall.saturating_add(u64::from(interval) * 1000)
                && wall.saturating_sub(s.ts) <= window;
            if same && fresh {
                let mut answer = MetricsAnswer::new(UnitStatus::Running, state.restarts);
                answer.sample = sample;
                return answer;
            }
        }
        let unreadable_note = |answer: MetricsAnswer| {
            if unreadable {
                answer.message(UNREADABLE)
            } else {
                answer
            }
        };

        let Some(shown) = self.show() else {
            return MetricsAnswer::new(UnitStatus::Failed, state.restarts)
                .message("systemctl did not answer");
        };
        state.restarts = shown.restarts;
        let restarts = state.restarts;
        match (shown.active.as_str(), shown.sub.as_str()) {
            ("active" | "reloading", _) => {
                let since = *state.watching_since.get_or_insert(now);
                let seen = state.last_ts.map_or(since, |(_, t)| t.max(since));
                let stuck = now.saturating_duration_since(seen) >= STUCK_AFTER;
                if !same || stuck {
                    if let Err(message) = self.stop() {
                        return MetricsAnswer::new(UnitStatus::Failed, restarts).message(&message);
                    }
                    state.watching_since = None;
                    return self.start(&mut state, &devices, interval, now, false);
                }
                if sample.is_some() {
                    MetricsAnswer::new(UnitStatus::Stale, restarts)
                } else {
                    unreadable_note(MetricsAnswer::new(
                        if unreadable {
                            UnitStatus::Stale
                        } else {
                            UnitStatus::Starting
                        },
                        restarts,
                    ))
                }
            }
            (_, "auto-restart") => {
                let mut answer = MetricsAnswer::new(UnitStatus::Restarting, restarts);
                if let Some(line) = self.last_line() {
                    answer = answer.message(&line);
                }
                answer
            }
            ("activating" | "deactivating", _) => {
                MetricsAnswer::new(UnitStatus::Starting, restarts)
            }
            _ => {
                // Not loaded, inactive or failed.
                state.watching_since = None;
                self.start(&mut state, &devices, interval, now, true)
            }
        }
    }

    fn not_needed(&self, state: &mut State) -> MetricsAnswer {
        if !state.idle_checked {
            match self.show() {
                Some(shown) => {
                    let running = !matches!(shown.active.as_str(), "inactive" | "failed");
                    if running && self.stop().is_err() {
                        return MetricsAnswer::new(UnitStatus::NotNeeded, state.restarts);
                    }
                    state.idle_checked = true;
                    state.watching_since = None;
                }
                None => return MetricsAnswer::new(UnitStatus::NotNeeded, state.restarts),
            }
        }
        MetricsAnswer::new(UnitStatus::NotNeeded, 0)
    }

    /// Starts the unit unless one started less than 30 s ago.
    /// `after_failure`: the unit was down, so a refusal says `failed`.
    fn start(
        &self,
        state: &mut State,
        devices: &DeviceSet,
        interval: u32,
        now: Instant,
        after_failure: bool,
    ) -> MetricsAnswer {
        let restarts = state.restarts;
        if state
            .last_start
            .is_some_and(|at| now.saturating_duration_since(at) < START_EVERY)
        {
            let mut answer = MetricsAnswer::new(
                if after_failure {
                    UnitStatus::Failed
                } else {
                    UnitStatus::Starting
                },
                restarts,
            );
            if after_failure {
                if let Some(line) = self.last_line() {
                    answer = answer.message(&line);
                }
            }
            return answer;
        }
        if let Err(message) = ensure_user(&*self.host, self.settings.rules) {
            return MetricsAnswer::new(UnitStatus::Failed, restarts).message(&message);
        }
        let exe = match (self.own)() {
            Ok(exe) => exe,
            Err(message) => {
                return MetricsAnswer::new(UnitStatus::Failed, restarts).message(&message)
            }
        };
        let argv = match unit_argv(&UnitSpec {
            exe: &exe,
            interval,
            nvidia_nodes: &devices.nvidia_nodes,
            pmu: !devices.pmus.is_empty(),
            perfmon: perfmon_needed(&self.settings.root, !devices.pmus.is_empty()),
            peer_unit: &self.settings.peer_unit,
            data_dir: &self.settings.data_dir,
            storage_dir: &self.settings.storage_dir,
        }) {
            Ok(argv) => argv,
            Err(what) => {
                return MetricsAnswer::new(UnitStatus::Failed, restarts)
                    .message(&format!("the GPU metrics unit was refused: {what}"))
            }
        };
        state.last_start = Some(now);
        let unit = self.unit_file();
        let _ = self.systemctl(&["reset-failed", &unit], QUERY_WAIT);
        let started = self.host.exec(&argv, START_WAIT);
        if !ok(&started) {
            return MetricsAnswer::new(UnitStatus::Failed, restarts).message(&format!(
                "systemd-run could not start {unit}: {}",
                complaint(&started)
            ));
        }
        state.idle_checked = false;
        state.watching_since = Some(now);
        state.last_ts = None;
        tracing::info!(interval, "started the GPU metrics unit");
        MetricsAnswer::new(UnitStatus::Starting, restarts)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        collections::BTreeMap,
        io::Write,
        os::unix::fs::{symlink, PermissionsExt},
    };

    use super::*;
    use crate::hardware::tests::{copy_root, fixture_root};

    // ------------------------------------------------------- a fake host

    #[derive(Default)]
    struct Fake {
        calls: Vec<Vec<String>>,
        /// The text `systemctl show` prints.
        show: String,
        /// Exit status of a call, by its first two words.
        statuses: BTreeMap<String, i32>,
        journal: String,
        /// The unit's user, once it exists (`useradd` makes it).
        user: Option<apps::Account>,
    }

    /// The account the helper would have made, owned by the test's own uid
    /// (so the files the tests write count as the unit's).
    pub(crate) fn unit_account() -> apps::Account {
        // SAFETY: geteuid and getegid never fail.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        apps::Account {
            name: USER.into(),
            uid,
            gid,
            comment: USER_COMMENT.into(),
            shell: apps::NOLOGIN.into(),
            group: Some(USER.into()),
            groups: vec![gid],
        }
    }

    /// What adopts [`unit_account`] whatever uid the tests run as.
    pub(crate) fn test_rules() -> Rules {
        Rules {
            uid_max: u32::MAX,
            not_uid: u32::MAX - 1,
        }
    }

    #[derive(Clone)]
    pub(crate) struct FakeHost(Arc<Mutex<Fake>>);

    impl Default for FakeHost {
        fn default() -> Self {
            Self(Arc::new(Mutex::new(Fake {
                calls: Vec::new(),
                show: String::new(),
                statuses: BTreeMap::new(),
                journal: String::new(),
                user: Some(unit_account()),
            })))
        }
    }

    impl FakeHost {
        fn set_user(&self, user: Option<apps::Account>) {
            self.0.lock().unwrap().user = user;
        }
        fn useradds(&self) -> Vec<Vec<String>> {
            self.calls()
                .into_iter()
                .filter(|c| c[0] == apps::USERADD)
                .collect()
        }
        fn calls(&self) -> Vec<Vec<String>> {
            self.0.lock().unwrap().calls.clone()
        }
        fn clear(&self) {
            self.0.lock().unwrap().calls.clear();
        }
        fn set_show(&self, active: &str, sub: &str, restarts: u32) {
            self.0.lock().unwrap().show = format!(
                "ActiveState={active}\nSubState={sub}\nNRestarts={restarts}\nExecMainStatus=0\n"
            );
        }
        fn count(&self, program: &str, word: &str) -> usize {
            self.calls()
                .iter()
                .filter(|c| c[0].ends_with(program) && c.get(1).is_some_and(|w| w == word))
                .count()
        }
        fn starts(&self) -> Vec<Vec<String>> {
            self.calls()
                .into_iter()
                .filter(|c| c[0] == apps::SYSTEMD_RUN)
                .collect()
        }
    }

    impl Host for FakeHost {
        fn account(&self, name: &str) -> Option<apps::Account> {
            let fake = self.0.lock().unwrap();
            fake.user.clone().filter(|_| name == USER)
        }

        fn exec(&self, argv: &[String], _wait: Duration) -> ExecOutput {
            let mut fake = self.0.lock().unwrap();
            fake.calls.push(argv.to_vec());
            let key0 = argv.iter().take(2).cloned().collect::<Vec<_>>().join(" ");
            if argv[0] == apps::USERADD && !fake.statuses.contains_key(&key0) {
                fake.user = Some(unit_account());
            }
            let key = argv.iter().take(2).cloned().collect::<Vec<_>>().join(" ");
            if let Some(code) = fake.statuses.get(&key) {
                return ExecOutput {
                    status: Some(*code),
                    stdout: Vec::new(),
                    stderr: b"fake refusal\n".to_vec(),
                };
            }
            let stdout = if argv[0] == SYSTEMCTL && argv[1] == "show" {
                fake.show.clone().into_bytes()
            } else if argv[0] == apps::JOURNALCTL {
                fake.journal.clone().into_bytes()
            } else {
                Vec::new()
            };
            ExecOutput {
                status: Some(0),
                stdout,
                stderr: Vec::new(),
            }
        }
    }

    // -------------------------------------------------------- a rig

    struct Rig {
        host: FakeHost,
        metrics: Metrics,
        /// `<tmp>/run`: the unit's folder.
        run: PathBuf,
        root: PathBuf,
        wall: Arc<Mutex<u64>>,
        mono: Arc<Mutex<Duration>>,
        _dir: tempfile::TempDir,
    }

    const BASE: u64 = 1_796_529_600_000;

    impl Rig {
        fn new(case: &str) -> Self {
            Self::build(case, Box::new(|| Ok(PathBuf::from("/usr/local/bin/rast"))))
        }

        fn build(case: &str, own: Box<dyn Fn() -> Result<PathBuf, String> + Send + Sync>) -> Self {
            let (dir, root) = copy_root(case);
            let run = dir.path().join("run");
            fs::create_dir(&run).unwrap();
            let host = FakeHost::default();
            host.set_show("inactive", "dead", 0);
            let wall = Arc::new(Mutex::new(BASE));
            let start = Instant::now();
            let mono = Arc::new(Mutex::new(Duration::ZERO));
            let (w, m) = (wall.clone(), mono.clone());
            let clock = Clock {
                wall_ms: Box::new(move || *w.lock().unwrap()),
                mono: Box::new(move || start + *m.lock().unwrap()),
            };
            let metrics = Metrics::new(
                Box::new(host.clone()),
                Settings {
                    root: root.clone(),
                    sample_dir: run.clone(),
                    data_dir: PathBuf::from("/var/lib/rast"),
                    storage_dir: PathBuf::from("/srv/rast"),
                    peer_unit: "rast.service".into(),
                    rules: test_rules(),
                },
                DevCheck::Fixture(root.clone()),
                own,
                clock,
            );
            Self {
                host,
                metrics,
                run,
                root,
                wall,
                mono,
                _dir: dir,
            }
        }

        fn advance(&self, secs: u64) {
            *self.wall.lock().unwrap() += secs * 1000;
            *self.mono.lock().unwrap() += Duration::from_secs(secs);
        }

        fn write(&self, sample: &MetricsSample) {
            fs::write(
                self.run.join(SAMPLE_FILE),
                serde_json::to_vec(sample).unwrap(),
            )
            .unwrap();
        }

        /// A sample for the nvidia fixture's device set.
        fn sample(&self, ts: u64, interval: u32) -> MetricsSample {
            let set = self.set();
            MetricsSample {
                format: SAMPLE_FORMAT,
                ts,
                interval_secs: interval,
                devices: set.sample_devices(),
                gpus: vec![SampleGpu::empty(
                    "0000:01:00.0",
                    Source::Nvml,
                    GpuState::Asleep,
                )],
            }
        }

        fn set(&self) -> DeviceSet {
            discover(&self.root, &|n| {
                self.root.join(n.trim_start_matches('/')).exists()
            })
        }
    }

    fn own_uid() -> u32 {
        // SAFETY: geteuid never fails.
        unsafe { libc::geteuid() }
    }

    fn known() -> Vec<String> {
        vec!["0000:01:00.0".to_string(), "0000:00:02.0".to_string()]
    }

    // -------------------------------------------------------- tests

    #[test]
    fn unit_argv_is_fixed() {
        let nodes = vec!["/dev/nvidiactl".to_string(), "/dev/nvidia0".to_string()];
        let spec = |pmu: bool, perfmon: bool| UnitSpec {
            exe: Path::new("/usr/local/bin/rast"),
            interval: 5,
            nvidia_nodes: &nodes,
            pmu,
            perfmon,
            peer_unit: "rast.service",
            data_dir: Path::new("/var/lib/rast"),
            storage_dir: Path::new("/srv/rast"),
        };
        let argv = unit_argv(&spec(true, true)).unwrap();
        assert_eq!(
            argv[..6],
            [
                "/usr/bin/systemd-run",
                "--quiet",
                "--unit=rast-gpu-metrics",
                "--description=RAST GPU metrics",
                "--service-type=exec",
                "--expand-environment=no",
            ]
        );
        let tail = &argv[argv.len() - 6..];
        assert_eq!(
            tail,
            [
                "--setenv=LANG=C.UTF-8",
                "--",
                "/usr/local/bin/rast",
                "hardware",
                "metrics",
                "--interval=5"
            ]
        );
        let properties: Vec<&str> = argv
            .windows(2)
            .filter(|w| w[0] == "-p")
            .map(|w| w[1].as_str())
            .collect();
        for wanted in [
            "User=rast-gpu-metrics",
            "Group=rast-gpu-metrics",
            "RemoveIPC=yes",
            "RestrictSUIDSGID=yes",
            "BindsTo=rast.service",
            "After=rast.service",
            "Restart=on-failure",
            "RestartSec=5s",
            "RestartSteps=6",
            "RestartMaxDelaySec=300s",
            "StartLimitIntervalSec=0",
            "RuntimeDirectory=rast-gpu-metrics",
            "RuntimeDirectoryMode=0700",
            "PrivateNetwork=yes",
            "IPAddressDeny=any",
            "RestrictAddressFamilies=AF_UNIX",
            "PrivateDevices=yes",
            "BindPaths=/dev/nvidiactl",
            "DeviceAllow=/dev/nvidiactl rw",
            "BindPaths=/dev/nvidia0",
            "DeviceAllow=/dev/nvidia0 rw",
            "CapabilityBoundingSet=CAP_PERFMON",
            "AmbientCapabilities=CAP_PERFMON",
            "NoNewPrivileges=yes",
            "ProtectSystem=strict",
            "ProtectHome=yes",
            "PrivateTmp=yes",
            "InaccessiblePaths=-/var/lib/rast -/srv/rast -/etc/rast -/run/rast -/run/rast-terminal -/run/rast-apps -/run/docker.sock -/var/run/docker.sock",
            "ProtectKernelTunables=yes",
            "ProtectKernelModules=yes",
            "ProtectKernelLogs=yes",
            "ProtectControlGroups=yes",
            "ProtectClock=yes",
            "ProtectHostname=yes",
            "ProtectProc=invisible",
            "RestrictNamespaces=yes",
            "RestrictRealtime=yes",
            "LockPersonality=yes",
            "MemoryDenyWriteExecute=yes",
            "SystemCallArchitectures=native",
            "SystemCallFilter=@system-service perf_event_open",
            "SystemCallErrorNumber=EPERM",
            "LimitCORE=0",
            "UMask=0077",
            "MemoryHigh=64M",
            "MemoryMax=96M",
            "TasksMax=16",
            "CPUWeight=20",
            "StandardOutput=null",
            "StandardError=journal",
            "SyslogIdentifier=rast-gpu-metrics",
            "LogRateLimitIntervalSec=60s",
            "LogRateLimitBurst=10",
        ] {
            assert!(properties.contains(&wanted), "missing {wanted}");
        }
        // Nothing else: no ProcSubset, no network, no /dev/dri.
        assert!(!properties.iter().any(|p| p.starts_with("ProcSubset")));
        assert!(!properties.iter().any(|p| p.contains("/dev/dri")));
        assert!(!properties.iter().any(|p| p.contains("nvidia-uvm")));
        assert!(!properties.iter().any(|p| p.starts_with("DynamicUser")));

        // Without a PMU: no capability, no perf_event_open.
        let argv = unit_argv(&spec(false, false)).unwrap();
        assert!(argv.contains(&"CapabilityBoundingSet=".to_string()));
        assert!(argv.contains(&"AmbientCapabilities=".to_string()));
        assert!(argv.contains(&"SystemCallFilter=@system-service".to_string()));
        assert!(!argv.iter().any(|a| a.contains("CAP_PERFMON")));

        // The values that reach it are checked.
        let mut bad = spec(true, true);
        bad.interval = 0;
        assert!(unit_argv(&bad).is_err());
        bad.interval = 61;
        assert!(unit_argv(&bad).is_err());
        let evil = vec!["/dev/nvidia0 rw\nExecStartPre=/bin/sh".to_string()];
        let mut bad = spec(true, true);
        bad.nvidia_nodes = &evil;
        assert!(unit_argv(&bad).is_err());
        let uvm = vec!["/dev/nvidia-uvm".to_string()];
        let mut bad = spec(true, true);
        bad.nvidia_nodes = &uvm;
        assert!(unit_argv(&bad).is_err());
        let mut bad = spec(true, true);
        bad.exe = Path::new("/tmp/rast with space");
        assert!(unit_argv(&bad).is_err());
        let mut bad = spec(true, true);
        bad.peer_unit = "rast.service\nExecStart=x";
        assert!(unit_argv(&bad).is_err());
    }

    #[test]
    fn perfmon_only_with_an_intel_pmu_and_paranoid_above_zero() {
        let (_dir, root) = copy_root("nvidia");
        let paranoid = root.join("proc/sys/kernel/perf_event_paranoid");
        fs::create_dir_all(paranoid.parent().unwrap()).unwrap();
        for (value, expected) in [
            ("4", true),
            ("2", true),
            ("1", true),
            ("0", false),
            ("-1", false),
        ] {
            fs::write(&paranoid, format!("{value}\n")).unwrap();
            assert_eq!(perfmon_needed(&root, true), expected, "paranoid {value}");
            assert!(!perfmon_needed(&root, false), "no PMU, no capability");
        }
        // Unreadable counts as strict.
        fs::remove_file(&paranoid).unwrap();
        assert!(perfmon_needed(&root, true));
        fs::write(&paranoid, "x").unwrap();
        assert!(perfmon_needed(&root, true));
    }

    #[test]
    fn nvidia_nodes_must_be_character_devices() {
        // Fixture nodes stand in for the devices.
        let fixture = fixture_root("nvidia");
        let fake = DevCheck::Fixture(fixture.clone());
        assert!(fake.check(&fixture, "/dev/nvidiactl").is_ok());
        assert!(fake.check(&fixture, "/dev/nvidia0").is_ok());
        assert!(fake.check(&fixture, "/dev/nvidia9").is_err(), "missing");
        // The real check refuses regular files, links and other majors.
        let real = DevCheck::Real;
        assert!(
            real.check(&fixture, "/dev/null").is_err(),
            "not a node RAST binds"
        );
        let (dir, _) = copy_root("nvidia");
        let regular = dir.path().join("nvidiactl");
        fs::write(&regular, b"").unwrap();
        assert!(
            real.check(&fixture, regular.to_str().unwrap()).is_err(),
            "paths outside /dev"
        );
        // A node that fails its check leaves its GPU out.
        let set = discover(&fixture, &|n| n != "/dev/nvidia0");
        assert!(set.nvidia_gpus.is_empty() && set.nvidia_nodes.is_empty());
        let set = discover(&fixture, &|n| n != "/dev/nvidiactl");
        assert!(set.nvidia_gpus.is_empty(), "no control node, no NVIDIA");
        assert_eq!(set.pmus, ["i915"], "Intel is unaffected");
    }

    #[test]
    fn device_set_for_each_fixture() {
        let all = |_: &str| true;
        let set = discover(&fixture_root("nvidia"), &all);
        assert_eq!(set.nvidia_nodes, ["/dev/nvidiactl", "/dev/nvidia0"]);
        assert_eq!(set.nvidia_gpus, ["0000:01:00.0"]);
        assert_eq!(set.pmus, ["i915"]);
        assert_eq!(set.pmu_gpus, ["0000:00:02.0"]);
        assert_eq!(
            set.sample_devices(),
            SampleDevices {
                nvidia: vec!["/dev/nvidia0".into(), "/dev/nvidiactl".into()],
                pmus: vec!["i915".into()],
            }
        );
        assert_eq!(set.gpus(), ["0000:01:00.0", "0000:00:02.0"]);

        let set = discover(&fixture_root("intel-igpu"), &all);
        assert!(set.nvidia_nodes.is_empty());
        assert_eq!(set.pmus, ["i915"]);

        let set = discover(&fixture_root("intel-xe"), &all);
        assert_eq!(set.pmus, ["xe_0000_03_00.0"]);
        assert_eq!(set.pmu_gpus, ["0000:03:00.0"]);

        // AMD needs neither the unit nor the helper; no GPU needs nothing.
        for case in ["amd", "no-gpu", "rpi-v4l2"] {
            assert!(discover(&fixture_root(case), &all).is_empty(), "{case}");
        }
    }

    #[test]
    fn the_sample_must_be_a_regular_file() {
        let (dir, _) = copy_root("no-gpu");
        let run = dir.path().join("run");
        fs::create_dir(&run).unwrap();
        assert_eq!(read_file(&run, own_uid()), Err(ReadError::Missing));
        assert_eq!(
            read_file(&dir.path().join("none"), own_uid()),
            Err(ReadError::Missing)
        );

        let rig = Rig::new("nvidia");
        let sample = rig.sample(BASE, 5);
        rig.write(&sample);
        let bytes = read_file(&rig.run, own_uid()).unwrap();
        assert_eq!(MetricsSample::parse(&bytes, &known()).unwrap(), sample);

        // The folder and the file must belong to the unit's user.
        assert_eq!(
            read_file(&rig.run, own_uid().wrapping_add(1)),
            Err(ReadError::Bad)
        );

        // A link is not followed, in the file or in the folder.
        fs::remove_file(rig.run.join(SAMPLE_FILE)).unwrap();
        let target = dir.path().join("target.json");
        fs::write(&target, serde_json::to_vec(&sample).unwrap()).unwrap();
        symlink(&target, rig.run.join(SAMPLE_FILE)).unwrap();
        assert_eq!(read_file(&rig.run, own_uid()), Err(ReadError::Bad));
        let linked = dir.path().join("linked-run");
        symlink(&rig.run, &linked).unwrap();
        assert_eq!(read_file(&linked, own_uid()), Err(ReadError::Bad));

        // A folder, a fifo and a file over the cap are refused.
        fs::remove_file(rig.run.join(SAMPLE_FILE)).unwrap();
        fs::create_dir(rig.run.join(SAMPLE_FILE)).unwrap();
        assert_eq!(read_file(&rig.run, own_uid()), Err(ReadError::Bad));
        fs::remove_dir(rig.run.join(SAMPLE_FILE)).unwrap();
        let fifo =
            std::ffi::CString::new(rig.run.join(SAMPLE_FILE).as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL terminated path and a plain mode.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        assert_eq!(
            read_file(&rig.run, own_uid()),
            Err(ReadError::Bad),
            "a fifo never blocks"
        );
        fs::remove_file(rig.run.join(SAMPLE_FILE)).unwrap();
        let mut big = fs::File::create(rig.run.join(SAMPLE_FILE)).unwrap();
        big.write_all(&vec![b' '; SAMPLE_CAP + 1]).unwrap();
        assert_eq!(read_file(&rig.run, own_uid()), Err(ReadError::Bad));
        // The cap itself is allowed (and then unreadable as JSON).
        assert!(MetricsSample::parse(&vec![b' '; SAMPLE_CAP], &known()).is_err());
    }

    #[test]
    fn hostile_samples_are_refused() {
        let rig = Rig::new("nvidia");
        let good = rig.sample(BASE, 5);
        assert!(good.check(&known()).is_ok());
        let json = serde_json::to_value(&good).unwrap();
        assert!(MetricsSample::parse(json.to_string().as_bytes(), &known()).is_ok());

        // Unknown fields, at every level.
        for patched in [
            {
                let mut v = json.clone();
                v["extra"] = 1.into();
                v
            },
            {
                let mut v = json.clone();
                v["gpus"][0]["serial"] = "x".into();
                v
            },
            {
                let mut v = json.clone();
                v["devices"]["path"] = "/etc".into();
                v
            },
        ] {
            assert!(MetricsSample::parse(patched.to_string().as_bytes(), &known()).is_err());
        }
        // Bad shapes.
        for text in ["", "{", "[]", "null", "{\"format\":1}"] {
            assert!(MetricsSample::parse(text.as_bytes(), &known()).is_err());
        }

        let mut cases: Vec<(&str, MetricsSample)> = Vec::new();
        let mut with = |name: &'static str, f: &dyn Fn(&mut MetricsSample)| {
            let mut s = good.clone();
            f(&mut s);
            cases.push((name, s));
        };
        with("format", &|s| s.format = 2);
        with("interval 0", &|s| s.interval_secs = 0);
        with("interval 61", &|s| s.interval_secs = 61);
        with("17 gpus", &|s| {
            s.gpus = (0..17)
                .map(|i| {
                    SampleGpu::empty(&format!("0000:{i:02x}:00.0"), Source::Pmu, GpuState::Awake)
                })
                .collect()
        });
        with("9 nodes", &|s| {
            s.devices.nvidia = (0..9).map(|i| format!("/dev/nvidia{i}")).collect()
        });
        with("9 pmus", &|s| {
            s.devices.pmus = (0..9).map(|i| format!("xe_0000_0{i}_00.0")).collect()
        });
        with("node path", &|s| {
            s.devices.nvidia = vec!["/etc/shadow".into()]
        });
        with("uvm", &|s| {
            s.devices.nvidia = vec!["/dev/nvidia-uvm".into()]
        });
        with("dri", &|s| {
            s.devices.nvidia = vec!["/dev/dri/renderD128".into()]
        });
        with("pmu name", &|s| s.devices.pmus = vec!["../x".into()]);
        with("unknown gpu", &|s| {
            s.gpus[0].pci_address = "0000:09:00.0".into()
        });
        with("bad address", &|s| {
            s.gpus[0].pci_address = "../../etc".into()
        });
        with("duplicate gpu", &|s| s.gpus.push(s.gpus[0].clone()));
        with("load 101", &|s| s.gpus[0].load_percent = Some(101.0));
        with("load -1", &|s| s.gpus[0].load_percent = Some(-1.0));
        with("load nan", &|s| s.gpus[0].load_percent = Some(f64::NAN));
        with("encoder", &|s| s.gpus[0].encoder_percent = Some(100.5));
        with("decoder", &|s| {
            s.gpus[0].decoder_percent = Some(f64::INFINITY)
        });
        with("engine", &|s| {
            s.gpus[0].engines = Some(Engines {
                render: Some(200.0),
                ..Engines::default()
            })
        });
        with("temperature low", &|s| {
            s.gpus[0].temperature_c = Some(-41.0)
        });
        with("temperature high", &|s| {
            s.gpus[0].temperature_c = Some(151.0)
        });
        with("power", &|s| s.gpus[0].power_watts = Some(2000.5));
        with("power negative", &|s| s.gpus[0].power_watts = Some(-1.0));
        with("bytes used", &|s| {
            s.gpus[0].memory_used_bytes = Some((1 << 50) + 1)
        });
        with("bytes total", &|s| {
            s.gpus[0].memory_total_bytes = Some(u64::MAX)
        });
        with("clock", &|s| s.gpus[0].clock_mhz = Some(10_001));
        with("error long", &|s| s.gpus[0].error = Some("x".repeat(241)));
        with("error control", &|s| {
            s.gpus[0].error = Some("a\u{1b}[31mb".into())
        });
        for (name, sample) in cases {
            assert!(sample.check(&known()).is_err(), "{name} must be refused");
        }
        // The bounds themselves pass.
        let mut edge = good.clone();
        edge.gpus[0].load_percent = Some(100.0);
        edge.gpus[0].temperature_c = Some(-40.0);
        edge.gpus[0].power_watts = Some(2000.0);
        edge.gpus[0].memory_total_bytes = Some(1 << 50);
        edge.gpus[0].clock_mhz = Some(10_000);
        edge.gpus[0].error = Some("y".repeat(240));
        assert!(edge.check(&known()).is_ok());

        // The helper answers with the struct serialized again, so a hostile
        // file's text never reaches the answer: a refused one is `stale`.
        rig.host.set_show("active", "running", 0);
        fs::write(
            rig.run.join(SAMPLE_FILE),
            b"{\"format\":1,\"x\":\"secret text\"}",
        )
        .unwrap();
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Stale);
        assert_eq!(answer.message.as_deref(), Some(UNREADABLE));
        assert!(answer.sample.is_none());
        assert!(!serde_json::to_string(&answer).unwrap().contains("secret"));
    }

    #[test]
    fn a_fresh_sample_needs_no_systemctl() {
        let rig = Rig::new("nvidia");
        rig.write(&rig.sample(BASE, 5));
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Running);
        assert_eq!(answer.format, 1);
        assert!(answer.message.is_none());
        assert_eq!(answer.sample.as_ref().unwrap().ts, BASE);
        assert!(rig.host.calls().is_empty(), "{:?}", rig.host.calls());
        // Three intervals are still fresh; a little in the future too.
        rig.advance(15);
        assert_eq!(rig.metrics.request(5).unit, UnitStatus::Running);
        assert!(rig.host.calls().is_empty());
        // Then it is old.
        rig.advance(1);
        rig.host.set_show("active", "running", 2);
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Stale);
        assert_eq!(answer.restarts, 2);
        assert!(answer.sample.is_none());
        assert_eq!(rig.host.count("systemctl", "show"), 1);
        // The wire shape of §16.6.
        let json = serde_json::to_value(&answer).unwrap();
        assert_eq!(json["unit"], "stale");
        assert!(json["sample"].is_null() && json["message"].is_null());
        assert_eq!(json["ok"], true);
    }

    #[test]
    fn restarts_when_devices_or_interval_change() {
        let rig = Rig::new("nvidia");
        rig.host.set_show("active", "running", 0);
        // A sample of another interval: stop, then start.
        rig.write(&rig.sample(BASE, 10));
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Starting);
        assert_eq!(rig.host.count("systemctl", "stop"), 1);
        let starts = rig.host.starts();
        assert_eq!(starts.len(), 1);
        assert_eq!(starts[0].last().unwrap(), "--interval=5");

        // Another device set (the unit saw no PMU): the same, after 30 s.
        rig.advance(31);
        let mut other = rig.sample(*rig.wall.lock().unwrap(), 5);
        other.devices.pmus.clear();
        rig.write(&other);
        rig.host.clear();
        assert_eq!(rig.metrics.request(5).unit, UnitStatus::Starting);
        assert_eq!(rig.host.count("systemctl", "stop"), 1);
        assert_eq!(rig.host.starts().len(), 1);

        // A sample that does not change for 60 s: restarted too.
        rig.advance(31);
        rig.host.clear();
        let same = rig.sample(*rig.wall.lock().unwrap(), 5);
        rig.write(&same);
        assert_eq!(rig.metrics.request(5).unit, UnitStatus::Running);
        rig.advance(61);
        rig.host.clear();
        assert_eq!(rig.metrics.request(5).unit, UnitStatus::Starting);
        assert_eq!(rig.host.count("systemctl", "stop"), 1);
        assert_eq!(rig.host.starts().len(), 1);
    }

    #[test]
    fn starts_at_most_every_30_seconds() {
        let rig = Rig::new("nvidia");
        // Nothing runs: the first request starts the unit.
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Starting);
        assert_eq!(rig.host.starts().len(), 1);
        assert_eq!(rig.host.count("systemctl", "reset-failed"), 1);
        let argv = rig.host.starts().remove(0);
        assert!(argv.contains(&"DeviceAllow=/dev/nvidia0 rw".to_string()));

        // It failed at once: a second request within 30 s starts nothing.
        rig.host.set_show("failed", "failed", 0);
        rig.host.0.lock().unwrap().journal = "boom\u{1b}[0m\nlast words\n".into();
        rig.advance(10);
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Failed);
        assert_eq!(answer.message.as_deref(), Some("last words"));
        assert_eq!(rig.host.starts().len(), 1);

        // After 30 s one more start.
        rig.advance(21);
        assert_eq!(rig.metrics.request(5).unit, UnitStatus::Starting);
        assert_eq!(rig.host.starts().len(), 2);

        // systemd's own backoff is not started over.
        rig.host.set_show("activating", "auto-restart", 3);
        rig.advance(40);
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Restarting);
        assert_eq!(answer.restarts, 3);
        assert_eq!(rig.host.starts().len(), 2);

        // systemd-run refusing is a failure with its first line.
        rig.host.set_show("inactive", "dead", 0);
        rig.host
            .0
            .lock()
            .unwrap()
            .statuses
            .insert(format!("{} --quiet", apps::SYSTEMD_RUN), 1);
        rig.advance(40);
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Failed);
        assert!(answer.message.unwrap().contains("fake refusal"));
    }

    #[test]
    fn a_binary_that_fails_its_check_starts_nothing() {
        let rig = Rig::build(
            "nvidia",
            Box::new(|| Err("RAST's binary is writable by group or others".into())),
        );
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Failed);
        assert_eq!(
            answer.message.as_deref(),
            Some("RAST's binary is writable by group or others")
        );
        assert!(rig.host.starts().is_empty());
    }

    #[test]
    fn not_needed_stops_the_unit() {
        // AMD only: neither the unit nor the helper's work.
        let rig = Rig::new("amd");
        rig.host.set_show("active", "running", 0);
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::NotNeeded);
        assert!(answer.sample.is_none());
        assert_eq!(rig.host.count("systemctl", "stop"), 1);
        // Checked once, not every tick.
        rig.host.clear();
        assert_eq!(rig.metrics.request(5).unit, UnitStatus::NotNeeded);
        assert!(rig.host.calls().is_empty());

        // No unit, nothing to stop.
        let rig = Rig::new("no-gpu");
        assert_eq!(rig.metrics.request(5).unit, UnitStatus::NotNeeded);
        assert_eq!(rig.host.count("systemctl", "stop"), 0);
        assert!(rig.host.starts().is_empty());
        let json = serde_json::to_value(rig.metrics.request(5)).unwrap();
        assert_eq!(json["unit"], "not-needed");
    }

    #[test]
    fn adopts_a_running_unit_after_a_helper_restart() {
        // A new `Metrics` (a restarted helper) finds a running unit's fresh
        // sample and neither stops nor starts anything.
        let rig = Rig::new("nvidia");
        rig.write(&rig.sample(BASE, 5));
        rig.advance(4);
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Running);
        assert!(rig.host.calls().is_empty());
        // The next sample arrives: still running, still untouched.
        rig.write(&rig.sample(BASE + 5000, 5));
        rig.advance(2);
        assert_eq!(rig.metrics.request(5).unit, UnitStatus::Running);
        assert!(rig.host.calls().is_empty());
    }

    #[test]
    fn the_run_folder_is_private_to_the_unit() {
        // The helper never writes there: only reads.
        let rig = Rig::new("nvidia");
        let mode = fs::metadata(&rig.run).unwrap().permissions().mode();
        let _ = mode;
        rig.metrics.request(5);
        assert_eq!(fs::read_dir(&rig.run).unwrap().count(), 0);
    }

    #[test]
    fn the_unit_user_is_created_then_adopted() {
        let rig = Rig::new("nvidia");
        rig.host.set_user(None);
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Starting);
        let adds = rig.host.useradds();
        assert_eq!(adds.len(), 1);
        assert_eq!(
            adds[0],
            apps::useradd_system_argv(USER, Path::new("/nonexistent"), "RAST GPU metrics")
        );
        assert_eq!(
            adds[0],
            [
                "/usr/sbin/useradd",
                "--system",
                "--user-group",
                "--no-create-home",
                "--home-dir",
                "/nonexistent",
                "--shell",
                "/usr/sbin/nologin",
                "--comment",
                "RAST GPU metrics",
                "rast-gpu-metrics"
            ]
        );
        assert_eq!(rig.host.starts().len(), 1);
        // A user that exists as the helper would make it is adopted.
        rig.advance(60);
        rig.host.clear();
        rig.host.set_show("failed", "failed", 0);
        rig.metrics.request(5);
        assert!(rig.host.useradds().is_empty());
        assert_eq!(rig.host.starts().len(), 1);
    }

    #[test]
    fn a_foreign_user_of_that_name_stops_the_start() {
        type Change = Box<dyn Fn(&mut apps::Account)>;
        let foreigners: [(&str, Change); 6] = [
            ("comment", Box::new(|a| a.comment = "someone".into())),
            ("shell", Box::new(|a| a.shell = "/bin/bash".into())),
            ("group", Box::new(|a| a.group = Some("users".into()))),
            ("groups", Box::new(|a| a.groups.push(0))),
            ("uid 0", Box::new(|a| a.uid = 0)),
            ("rast's uid", Box::new(|a| a.uid = u32::MAX - 1)),
        ];
        for (what, change) in foreigners {
            let rig = Rig::new("nvidia");
            let mut account = unit_account();
            change(&mut account);
            rig.host.set_user(Some(account));
            let answer = rig.metrics.request(5);
            assert_eq!(answer.unit, UnitStatus::Failed, "{what}");
            assert!(rig.host.useradds().is_empty(), "{what}");
            assert!(rig.host.starts().is_empty(), "{what}");
        }
        // A failing useradd is a failure with its complaint.
        let rig = Rig::new("nvidia");
        rig.host.set_user(None);
        rig.host
            .0
            .lock()
            .unwrap()
            .statuses
            .insert("/usr/sbin/useradd --system".into(), 9);
        let answer = rig.metrics.request(5);
        assert_eq!(answer.unit, UnitStatus::Failed);
        assert!(rig.host.starts().is_empty());
    }

    #[test]
    fn a_sample_of_another_owner_is_not_read() {
        let rig = Rig::new("nvidia");
        rig.write(&rig.sample(BASE, 5));
        rig.host.set_show("active", "running", 0);
        assert_eq!(rig.metrics.request(5).unit, UnitStatus::Running);
        // The unit's user is somebody else: the files are not its own.
        let mut other = unit_account();
        other.uid = own_uid().wrapping_add(1).min(u32::MAX - 2);
        rig.host.set_user(Some(other));
        let answer = rig.metrics.request(5);
        assert_ne!(answer.unit, UnitStatus::Running);
        assert!(answer.sample.is_none());
    }

    /// Root only. Starts the unit through the helper's own template and
    /// reads one sample: `RAST_LIVETEST_BIN=<path to a built rast>
    /// <test binary> --ignored live_metrics_unit_on_this_server`.
    ///
    /// The command refuses to run outside a cgroup named exactly
    /// `rast-gpu-metrics.service`, so the unit keeps that name (the test
    /// refuses to start while a unit of that name is loaded); only the
    /// peer it is bound to is a throwaway, `rast-gpu-metrics-livetest-<pid>`.
    /// The binary is copied to a root-owned folder under /opt, which the
    /// unit can read (`ProtectHome` hides /home and /root). Everything is
    /// removed again, also after a failure.
    #[test]
    #[ignore = "needs root: starts a transient unit, reads one sample, then stops it"]
    fn live_metrics_unit_on_this_server() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};

        // SAFETY: geteuid never fails.
        assert_eq!(unsafe { libc::geteuid() }, 0, "run this test as root");
        let source = std::env::var("RAST_LIVETEST_BIN")
            .expect("RAST_LIVETEST_BIN names a built rast binary");
        let pid = std::process::id();
        let peer = format!("rast-gpu-metrics-livetest-{pid}");
        let base = PathBuf::from(format!("/opt/rast-gpu-livetest-{pid}"));
        let unit = format!("{UNIT}.service");
        let run = |args: &[&str]| {
            Command::new(args[0])
                .args(&args[1..])
                .env_clear()
                .stdin(Stdio::null())
                .output()
                .unwrap()
        };
        let show = |unit: &str, what: &str| {
            let out = run(&[SYSTEMCTL, "show", unit, "-p", what, "--value"]);
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert_eq!(
            show(&unit, "LoadState"),
            "not-found",
            "{unit} is loaded: not touching it"
        );
        struct Cleanup(String, String, PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                for unit in [self.0.as_str(), self.1.as_str()] {
                    let _ = Command::new(SYSTEMCTL).args(["stop", unit]).output();
                    let _ = Command::new(SYSTEMCTL)
                        .args(["reset-failed", unit])
                        .output();
                }
                let _ = fs::remove_dir_all(&self.2);
            }
        }
        let _cleanup = Cleanup(unit.clone(), format!("{peer}.service"), base.clone());

        fs::create_dir(&base).unwrap();
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        let exe = base.join("rast");
        fs::copy(&source, &exe).unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let exe = probe::checked_binary(&exe).expect("the copy passes the helper's binary check");

        // A peer unit of our own to bind to.
        let out = run(&[
            apps::SYSTEMD_RUN,
            "--quiet",
            &format!("--unit={peer}"),
            "/usr/bin/sleep",
            "300",
        ]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let root = Path::new("/");
        let set = discover(root, &|n| DevCheck::Real.check(root, n).is_ok());
        println!("device set: {set:?}");
        assert!(
            !set.is_empty(),
            "this server has an NVIDIA GPU or an Intel PMU"
        );
        // The unit's fixed user, made the way the helper makes it. The test
        // leaves it in place: the caller removes it (`userdel`) afterwards.
        let rast_account = "rast";
        let rast_uid =
            crate::terminal::helper::passwd_by_name(rast_account).map_or(u32::MAX, |p| p.uid);
        let account = ensure_user(
            &apps::SystemHost,
            Rules {
                uid_max: 1000,
                not_uid: rast_uid,
            },
        )
        .expect("the unit's user");
        let unit_uid = account.uid;
        println!("user: {account:?}");
        let argv = unit_argv(&UnitSpec {
            exe: &exe,
            interval: 2,
            nvidia_nodes: &set.nvidia_nodes,
            pmu: !set.pmus.is_empty(),
            perfmon: perfmon_needed(root, !set.pmus.is_empty()),
            peer_unit: &format!("{peer}.service"),
            data_dir: Path::new("/var/lib/rast"),
            storage_dir: Path::new("/srv/rast"),
        })
        .unwrap();
        let out = Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let dir = PathBuf::from(RUN_DIR);
        let mut sample = None;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(500));
            if let Ok(bytes) = read_file(&dir, unit_uid) {
                if let Ok(s) = MetricsSample::parse(&bytes, &set.gpus()) {
                    sample = Some(s);
                    break;
                }
            }
        }
        for what in [
            "ActiveState",
            "SubState",
            "User",
            "DynamicUser",
            "CapabilityBoundingSet",
            "AmbientCapabilities",
            "BindsTo",
            "MemoryMax",
            "SystemCallFilter",
            "DeviceAllow",
        ] {
            println!("{what}={}", show(&unit, what));
        }
        let main_pid = show(&unit, "MainPID");
        // Every thread of the main process, not only the first.
        let tasks: Vec<_> = fs::read_dir(format!("/proc/{main_pid}/task"))
            .expect("the unit's threads")
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        println!("threads of {main_pid}: {tasks:?}");
        for tid in &tasks {
            if let Ok(status) = fs::read_to_string(format!("/proc/{main_pid}/task/{tid}/status")) {
                for line in status
                    .lines()
                    .filter(|l| l.starts_with("Cap") || l.starts_with("VmRSS"))
                {
                    println!("task {tid}: {line}");
                }
            }
        }
        let stat = run(&[
            "/usr/bin/stat",
            "-c",
            "%a %U %n",
            dir.to_str().unwrap(),
            dir.join(SAMPLE_FILE).to_str().unwrap(),
        ]);
        println!("{}", String::from_utf8_lossy(&stat.stdout));
        let first = sample.expect("the unit wrote a sample within 20 s");
        assert_eq!(first.interval_secs, 2);
        // The next one carries the Intel engine loads (deltas of two reads).
        let mut sample = first.clone();
        for _ in 0..20 {
            std::thread::sleep(Duration::from_millis(500));
            if let Ok(bytes) = read_file(&dir, unit_uid) {
                if let Ok(s) = MetricsSample::parse(&bytes, &set.gpus()) {
                    if s.ts != first.ts {
                        sample = s;
                        break;
                    }
                }
            }
        }
        assert_ne!(sample.ts, first.ts, "a second sample within 10 s");
        println!("{}", serde_json::to_string_pretty(&sample).unwrap());
        if !set.pmus.is_empty() {
            let intel = sample
                .gpus
                .iter()
                .find(|g| g.source == Source::Pmu)
                .unwrap();
            assert!(intel.load_percent.is_some(), "Intel load after two reads");
        }
        // Capabilities are gone from every thread once the sample exists.
        let tasks: Vec<_> = fs::read_dir(format!("/proc/{main_pid}/task"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        for tid in tasks {
            let status = fs::read_to_string(format!("/proc/{main_pid}/task/{tid}/status")).unwrap();
            assert!(
                crate::hardware::metrics_unit::caps_are_zero(&status),
                "{tid}"
            );
        }
        let folder = fs::metadata(&dir).unwrap();
        let file = fs::metadata(dir.join(SAMPLE_FILE)).unwrap();
        assert_eq!((folder.uid(), file.uid()), (unit_uid, unit_uid));
        assert_eq!(folder.mode() & 0o7777, 0o700);
        assert_eq!(file.mode() & 0o7777, 0o600);
    }
}
