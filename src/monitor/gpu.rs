//! The GPU panel's sampler (`docs/BROWSER-DESIGN.md` §16.7): its own task
//! and cache, so `Monitor::sample()` copies the cache and does no I/O.
//!
//! Each tick the task
//!
//! 1. takes the inventory and picks the panel's GPUs (PCI display
//!    controllers driven by `nvidia`, `amdgpu`, `i915` or `xe`);
//! 2. reads what needs no privilege from sysfs, in `spawn_blocking` with a
//!    2 s limit per GPU: every GPU's runtime power state, AMD's values
//!    (through the sleep policy of §16.4, since its reads can wake the
//!    GPU), Intel's clock;
//! 3. asks the root helper for the metrics unit's sample when a usable
//!    NVIDIA GPU or an Intel GPU with a PMU is present;
//! 4. merges by PCI address (the unit's values win for NVML and PMU
//!    fields, sysfs fills the rest), stores the result and one history
//!    point per GPU.
//!
//! Without the unit, `needs` says why (`helper`, `helper-restart`,
//! `unit`); AMD keeps every value, Intel its clock, NVIDIA its
//! `asleep`/`awake` state and its video memory total.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tokio::task::JoinHandle;

use crate::{
    hardware::{
        detect::Inventory,
        metrics::{
            Engines, GpuState as UnitGpuState, MetricsAnswer, MetricsSample, SampleGpu, UnitStatus,
        },
        pmu,
        readings::{self, GpuReading, Rtd3, RuntimePm},
        watch::{self, Observation, Watch, WatchState},
        Gpu,
    },
    terminal::{MetricsInterval, TerminalClient, TerminalError, HARDWARE_METRICS_SINCE},
};

/// Points kept per GPU (1 h at 5 s).
pub const HISTORY_CAPACITY: usize = 720;
/// GPUs in the panel and in the history.
pub const MAX_GPUS: usize = 16;
/// The helper's `status` is asked at most this often.
const STATUS_EVERY: Duration = Duration::from_secs(30);
/// A sysfs read that takes longer makes its GPU unavailable.
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const LABEL_CAP: usize = 40;
/// The integrated GPU of Intel CPUs.
const INTEGRATED_GPU: &str = "0000:00:02.0";

const HELPER_OFF: &str = "turn on the root helper: `sudo rast terminal enable`";
const HELPER_OLD: &str =
    "restart rast-terminal.service to read NVIDIA and Intel load; open root shells end";
const STUCK: &str = "the driver did not answer";

// ------------------------------------------------------------- the view

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vendor {
    Nvidia,
    Amd,
    Intel,
}

impl Vendor {
    pub fn as_str(self) -> &'static str {
        match self {
            Vendor::Nvidia => "nvidia",
            Vendor::Amd => "amd",
            Vendor::Intel => "intel",
        }
    }

    /// The vendor's name as people write it.
    fn name(self) -> &'static str {
        match self {
            Vendor::Nvidia => "NVIDIA",
            Vendor::Amd => "AMD",
            Vendor::Intel => "Intel",
        }
    }

    fn of_driver(driver: Option<&str>) -> Option<Self> {
        match driver? {
            "nvidia" => Some(Vendor::Nvidia),
            "amdgpu" => Some(Vendor::Amd),
            "i915" | "xe" => Some(Vendor::Intel),
            _ => None,
        }
    }
}

/// What a GPU is doing, as the panel says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Awake,
    /// At rest (§16.4): not read, shown as idle.
    Idle,
    Asleep,
    /// A version mismatch, a lost GPU or a driver that did not answer.
    Unavailable,
    /// No reading yet.
    Waiting,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Awake => "awake",
            State::Idle => "idle",
            State::Asleep => "asleep",
            State::Unavailable => "unavailable",
            State::Waiting => "waiting",
        }
    }

    fn from_unit(state: UnitGpuState) -> Self {
        match state {
            UnitGpuState::Awake => State::Awake,
            UnitGpuState::Idle => State::Idle,
            UnitGpuState::Asleep => State::Asleep,
            UnitGpuState::Unavailable => State::Unavailable,
        }
    }
}

/// Why values are missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    /// The root helper is off.
    Helper,
    /// The helper predates GPU metrics.
    HelperRestart,
    /// The metrics unit has no sample.
    Unit,
}

impl Needs {
    pub fn as_str(self) -> &'static str {
        match self {
            Needs::Helper => "helper",
            Needs::HelperRestart => "helper-restart",
            Needs::Unit => "unit",
        }
    }
}

/// One GPU of the panel, with everything the snapshot shows.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuView {
    pub id: String,
    pub pci_address: String,
    pub vendor: Vendor,
    pub label: String,
    pub state: State,
    /// `nvml`, `pmu`, `sysfs` or none.
    pub source: Option<&'static str>,
    pub load_percent: Option<f64>,
    pub encoder_percent: Option<f64>,
    pub decoder_percent: Option<f64>,
    pub engines: Option<Engines>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub memory_shared: bool,
    pub temperature_c: Option<f64>,
    pub power_watts: Option<f64>,
    pub clock_mhz: Option<u32>,
    pub needs: Option<Needs>,
    pub message: Option<String>,
}

impl GpuView {
    pub fn new(id: String, pci_address: &str, vendor: Vendor, label: String) -> Self {
        Self {
            id,
            pci_address: pci_address.to_string(),
            vendor,
            label,
            state: State::Waiting,
            source: None,
            load_percent: None,
            encoder_percent: None,
            decoder_percent: None,
            engines: None,
            memory_used_bytes: None,
            memory_total_bytes: None,
            memory_shared: vendor == Vendor::Intel && pci_address == INTEGRATED_GPU,
            temperature_c: None,
            power_watts: None,
            clock_mhz: None,
            needs: None,
            message: None,
        }
    }

    /// The snapshot's entry (§16.8), as an administrator sees it.
    pub fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "pciAddress": self.pci_address,
            "vendor": self.vendor.as_str(),
            "label": self.label,
            "state": self.state.as_str(),
            "source": self.source,
            "loadPercent": self.load_percent,
            "encoderPercent": self.encoder_percent,
            "decoderPercent": self.decoder_percent,
            "engines": self.engines,
            "memoryUsedBytes": self.memory_used_bytes,
            "memoryTotalBytes": self.memory_total_bytes,
            "memoryShared": self.memory_shared,
            "temperatureC": self.temperature_c,
            "powerWatts": self.power_watts,
            "clockMhz": self.clock_mhz,
            "needs": self.needs.map(Needs::as_str),
            "message": self.message,
        })
    }
}

// --------------------------------------------------------------- labels

/// The model, shortened: the text in brackets of a `pci.ids` name, its first
/// alternative before `/`, the vendor's name dropped, at most 40
/// characters, else "<Vendor> GPU".
pub fn short_label(name: Option<&str>, vendor: Vendor) -> String {
    let fallback = format!("{} GPU", vendor.name());
    let Some(name) = name.map(str::trim).filter(|n| !n.is_empty()) else {
        return fallback;
    };
    let mut text = name;
    if let (Some(open), Some(close)) = (name.find('['), name.rfind(']')) {
        if open < close {
            text = name[open + 1..close].trim();
        }
    }
    let text = text.split('/').next().unwrap_or(text).trim();
    // "NVIDIA GeForce GTX 1660 Ti" is "GeForce GTX 1660 Ti"; "Intel
    // Graphics" keeps its vendor, as "Graphics" says nothing.
    let rest = text
        .strip_prefix(vendor.name())
        .map(str::trim_start)
        .filter(|rest| rest.contains(' ') || rest.bytes().any(|b| b.is_ascii_digit()));
    let label = rest.unwrap_or(text).trim();
    if label.is_empty()
        || label.chars().count() > LABEL_CAP
        || label.chars().any(|c| c.is_control())
    {
        return fallback;
    }
    label.to_string()
}

/// The labels other accounts see: "NVIDIA GPU", numbered when a vendor
/// repeats ("NVIDIA GPU 2"). `gpus` are `(id, vendor)` in panel order.
pub fn public_labels(gpus: &[(String, String)]) -> HashMap<String, String> {
    let name = |vendor: &str| match vendor {
        "nvidia" => "NVIDIA GPU",
        "amd" => "AMD GPU",
        "intel" => "Intel GPU",
        _ => "GPU",
    };
    let mut totals: HashMap<&str, usize> = HashMap::new();
    for (_, vendor) in gpus {
        *totals.entry(vendor.as_str()).or_default() += 1;
    }
    let mut seen: HashMap<&str, usize> = HashMap::new();
    let mut out = HashMap::new();
    for (id, vendor) in gpus {
        let n = seen.entry(vendor.as_str()).or_default();
        *n += 1;
        let label = if totals[vendor.as_str()] > 1 {
            format!("{} {n}", name(vendor))
        } else {
            name(vendor).to_string()
        };
        out.insert(id.clone(), label);
    }
    out
}

/// What other accounts see of a snapshot's `gpus` and `gpu` component: vendor
/// labels, no PCI address, no `needs` or `message`, and the component's
/// detail reduced to its category.
pub fn redact_snapshot(snapshot: &mut serde_json::Map<String, Value>) {
    if let Some(gpus) = snapshot.get_mut("gpus").and_then(Value::as_array_mut) {
        let order: Vec<(String, String)> = gpus
            .iter()
            .map(|g| {
                (
                    g["id"].as_str().unwrap_or_default().to_string(),
                    g["vendor"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        let labels = public_labels(&order);
        for gpu in gpus.iter_mut() {
            let Some(gpu) = gpu.as_object_mut() else {
                continue;
            };
            let id = gpu.get("id").and_then(Value::as_str).unwrap_or_default();
            let label = labels.get(id).cloned().unwrap_or_else(|| "GPU".into());
            gpu.insert("label".into(), Value::String(label));
            gpu.remove("pciAddress");
            gpu.insert("needs".into(), Value::Null);
            gpu.insert("message".into(), Value::Null);
        }
    }
    if let Some(components) = snapshot.get_mut("components").and_then(Value::as_array_mut) {
        for component in components.iter_mut().filter_map(Value::as_object_mut) {
            if component.get("id").and_then(Value::as_str) != Some("gpu") {
                continue;
            }
            let detail = match component.get("status").and_then(Value::as_str) {
                Some("ok") => "available",
                Some("warning") => "partial",
                _ => "unavailable",
            };
            component.insert("detail".into(), Value::String(detail.into()));
        }
    }
}

// -------------------------------------------------------------- history

/// One history point; 64 bytes or so.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuPoint {
    pub ts: i64,
    pub state: State,
    pub load: Option<f64>,
    pub encoder: Option<f64>,
    pub memory_used: Option<u64>,
    pub temperature: Option<f64>,
    pub power: Option<f64>,
}

impl GpuPoint {
    fn of(view: &GpuView, ts: i64) -> Self {
        Self {
            ts,
            state: view.state,
            load: view.load_percent,
            encoder: view.encoder_percent,
            memory_used: view.memory_used_bytes,
            temperature: view.temperature_c,
            power: view.power_watts,
        }
    }

    fn to_json(&self) -> Value {
        // Charts get a number: idle, asleep and unknown plot 0.
        json!({
            "ts": self.ts,
            "value": self.load.unwrap_or(0.0),
            "state": self.state.as_str(),
            "loadPercent": self.load,
            "encoderPercent": self.encoder,
            "memoryUsedBytes": self.memory_used,
            "temperatureC": self.temperature,
            "powerWatts": self.power,
        })
    }
}

/// A ring of [`HISTORY_CAPACITY`] points per GPU, for at most
/// [`MAX_GPUS`] GPUs.
#[derive(Debug, Default)]
pub struct GpuHistory {
    rings: HashMap<String, VecDeque<GpuPoint>>,
}

impl GpuHistory {
    /// One point per GPU; a GPU that is not in `views` loses its ring.
    pub fn push(&mut self, views: &[GpuView], ts: i64) {
        let present: HashSet<&str> = views.iter().map(|v| v.pci_address.as_str()).collect();
        self.rings.retain(|pci, _| present.contains(pci.as_str()));
        for view in views.iter().take(MAX_GPUS) {
            let ring = self.rings.entry(view.pci_address.clone()).or_default();
            while ring.len() >= HISTORY_CAPACITY {
                ring.pop_front();
            }
            ring.push_back(GpuPoint::of(view, ts));
        }
    }

    pub fn len(&self, pci_address: &str) -> usize {
        self.rings.get(pci_address).map_or(0, VecDeque::len)
    }

    pub fn is_empty(&self) -> bool {
        self.rings.is_empty()
    }

    fn tail(&self, pci_address: &str, points: usize) -> Vec<Value> {
        let Some(ring) = self.rings.get(pci_address) else {
            return Vec::new();
        };
        let skip = ring.len().saturating_sub(points);
        ring.iter().skip(skip).map(GpuPoint::to_json).collect()
    }
}

// ---------------------------------------------------------------- cache

#[derive(Default)]
struct Cache {
    gpus: Vec<GpuView>,
    /// When `store` last ran.
    stored: Option<Instant>,
    history: GpuHistory,
}

/// What `Monitor` holds: the latest views and the history. Filled by
/// [`spawn`]'s task; tests that build an `AppState` start no task, so their
/// snapshots carry `gpus: []`.
#[derive(Default)]
pub struct GpuSampler {
    cache: Mutex<Cache>,
}

impl GpuSampler {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Replaces the views and adds one point per GPU.
    pub fn store(&self, views: Vec<GpuView>, ts: i64) {
        let mut cache = self.lock();
        cache.history.push(&views, ts);
        cache.gpus = views;
        cache.stored = Some(Instant::now());
    }

    /// How long ago the views were stored; `None` before the first store.
    pub fn age(&self) -> Option<Duration> {
        self.lock().stored.map(|at| at.elapsed())
    }

    pub fn gpus(&self) -> Vec<GpuView> {
        self.lock().gpus.clone()
    }

    /// The snapshot's `gpus` (always an array) and the `gpu` component when
    /// the panel has GPUs: `ok` with "2 GPUs", or `warning` with the
    /// `needs` message. A copy of the cache; no I/O.
    pub fn snapshot(&self) -> (Value, Option<Value>) {
        let cache = self.lock();
        let gpus: Vec<Value> = cache.gpus.iter().map(GpuView::to_json).collect();
        let component = if cache.gpus.is_empty() {
            None
        } else {
            let needing = cache.gpus.iter().find(|g| g.needs.is_some());
            let (status, detail) = match needing {
                Some(g) => (
                    "warning",
                    g.message
                        .clone()
                        .unwrap_or_else(|| "needs the helper".into()),
                ),
                None if cache.gpus.iter().all(|g| g.state == State::Unavailable) => {
                    ("warning", "no reading".to_string())
                }
                None => (
                    "ok",
                    match cache.gpus.len() {
                        1 => "1 GPU".to_string(),
                        n => format!("{n} GPUs"),
                    },
                ),
            };
            Some(json!({
                "id": "gpu",
                "name": "GPU metrics",
                "status": status,
                "detail": detail,
            }))
        };
        (Value::Array(gpus), component)
    }

    /// `GET /api/monitor/history?metric=gpu` (§16.8): every GPU, or one with
    /// `device`. `admin` keeps the model; other accounts get the vendor
    /// labels of §16.9.
    pub fn history(
        &self,
        device: Option<&str>,
        points: usize,
        interval_secs: u64,
        admin: bool,
    ) -> Value {
        let points = points.clamp(1, HISTORY_CAPACITY);
        let cache = self.lock();
        let order: Vec<(String, String)> = cache
            .gpus
            .iter()
            .map(|g| (g.id.clone(), g.vendor.as_str().to_string()))
            .collect();
        let labels = public_labels(&order);
        let label_of = |g: &GpuView| {
            if admin {
                g.label.clone()
            } else {
                labels.get(&g.id).cloned().unwrap_or_else(|| "GPU".into())
            }
        };
        let mut body = json!({
            "metric": "gpu",
            "intervalSecs": interval_secs,
            "retention": HISTORY_CAPACITY,
        });
        match device {
            Some(id) => {
                body["device"] = json!(id);
                match cache.gpus.iter().find(|g| g.id == id) {
                    Some(g) => {
                        let series = cache.history.tail(&g.pci_address, points);
                        body["available"] = json!(!series.is_empty());
                        body["vendor"] = json!(g.vendor.as_str());
                        body["label"] = json!(label_of(g));
                        body["points"] = Value::Array(series);
                    }
                    None => {
                        body["available"] = json!(false);
                        body["points"] = json!([]);
                    }
                }
            }
            None => {
                let devices: Vec<Value> = cache
                    .gpus
                    .iter()
                    .map(|g| {
                        json!({
                            "id": g.id,
                            "vendor": g.vendor.as_str(),
                            "label": label_of(g),
                            "points": cache.history.tail(&g.pci_address, points),
                        })
                    })
                    .collect();
                body["available"] = json!(!devices.is_empty());
                body["devices"] = Value::Array(devices);
            }
        }
        body
    }
}

// ---------------------------------------------------------------- task

/// Reads one GPU's sysfs values; the real one is [`read_sysfs`].
pub type Reader = Arc<dyn Fn(&Path, &str, Vendor) -> GpuReading + Send + Sync>;

/// One GPU's runtime power state and, for NVIDIA, the driver's RTD3 line;
/// the real one is [`read_power`].
pub type PowerReader = Arc<dyn Fn(&Path, &str, Vendor) -> PowerState + Send + Sync>;

/// A GPU's runtime power state and RTD3 line.
pub type PowerState = (RuntimePm, Option<Rtd3>);

/// Reads that wake nothing: `runtime_status` and the NVIDIA driver's
/// `power` file.
pub fn read_power(root: &Path, address: &str, vendor: Vendor) -> PowerState {
    (
        readings::runtime_pm(root, address),
        (vendor == Vendor::Nvidia)
            .then(|| readings::nvidia_rtd3(root, address))
            .flatten(),
    )
}

/// AMD's values (its reads can wake the GPU) or Intel's clock and energy.
pub fn read_sysfs(root: &Path, address: &str, vendor: Vendor) -> GpuReading {
    match vendor {
        Vendor::Amd => readings::read_amd(root, address),
        Vendor::Intel => readings::read_intel(root, address),
        Vendor::Nvidia => GpuReading {
            pci_address: address.to_string(),
            ..GpuReading::default()
        },
    }
}

/// What the helper said last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Level {
    Unknown,
    Off,
    Old,
    Down,
    Ready,
}

struct HelperState {
    level: Level,
    checked: Option<Instant>,
}

/// The helper's side of one tick.
struct Outcome {
    needs: Option<(Needs, String)>,
    sample: Option<MetricsSample>,
}

/// The task's state: the helper, the sleep policy of each GPU, stuck reads
/// and the last values that are kept across ticks.
pub struct GpuTask {
    root: PathBuf,
    client: TerminalClient,
    /// Seconds between the unit's samples (1–60).
    interval: u32,
    reader: Reader,
    power_reader: PowerReader,
    read_timeout: Duration,
    /// The power-state read of an earlier tick that has not returned.
    power_pending: Option<JoinHandle<HashMap<String, PowerState>>>,
    helper: HelperState,
    watches: HashMap<String, Watch>,
    pending: HashMap<String, JoinHandle<GpuReading>>,
    energy: HashMap<String, (u64, Instant)>,
    /// The video memory total of a GPU read in this run.
    totals: HashMap<String, u64>,
    pmus: Option<(String, HashSet<String>)>,
}

/// The panel's GPUs, in PCI address order.
pub(crate) struct Candidate<'a> {
    pub(crate) gpu: &'a Gpu,
    pub(crate) vendor: Vendor,
    pub(crate) id: String,
}

/// The panel's GPUs with their `gpuN` ids; the hardware broker names devices
/// the same way.
pub(crate) fn candidates(inventory: &Inventory) -> Vec<Candidate<'_>> {
    inventory
        .gpus
        .iter()
        .filter(|g| g.class.starts_with("0x03"))
        .filter_map(|gpu| Some((gpu, Vendor::of_driver(gpu.driver.as_deref())?)))
        .take(MAX_GPUS)
        .enumerate()
        .map(|(n, (gpu, vendor))| Candidate {
            gpu,
            vendor,
            id: format!("gpu{n}"),
        })
        .collect()
}

impl GpuTask {
    pub fn new(root: PathBuf, client: TerminalClient, interval: u32) -> Self {
        Self {
            root,
            client,
            interval: interval.clamp(1, 60),
            reader: Arc::new(read_sysfs),
            power_reader: Arc::new(read_power),
            power_pending: None,
            read_timeout: READ_TIMEOUT,
            helper: HelperState {
                level: Level::Unknown,
                checked: None,
            },
            watches: HashMap::new(),
            pending: HashMap::new(),
            energy: HashMap::new(),
            totals: HashMap::new(),
            pmus: None,
        }
    }

    /// With another reader and limit (tests).
    #[cfg(test)]
    fn with_reader(mut self, reader: Reader, limit: Duration) -> Self {
        self.reader = reader;
        self.read_timeout = limit;
        self
    }

    /// With another power-state reader and limit (tests).
    #[cfg(test)]
    fn with_power_reader(mut self, reader: PowerReader, limit: Duration) -> Self {
        self.power_reader = reader;
        self.read_timeout = limit;
        self
    }

    /// The power state of each wanted GPU, read off the async threads
    /// within the limit. A read that does not return in time is kept and
    /// not started again until it has: meanwhile the answer is empty (every
    /// GPU's state unknown).
    async fn read_power_states(
        &mut self,
        wanted: Vec<(String, Vendor)>,
    ) -> HashMap<String, PowerState> {
        if let Some(handle) = &self.power_pending {
            if !handle.is_finished() {
                return HashMap::new();
            }
            let handle = self.power_pending.take().expect("present");
            return handle.await.unwrap_or_default();
        }
        let (root, reader) = (self.root.clone(), self.power_reader.clone());
        let mut handle = tokio::task::spawn_blocking(move || {
            // Keyed by address: a late answer may meet a changed GPU list.
            wanted
                .into_iter()
                .map(|(address, vendor)| {
                    let state = reader(&root, &address, vendor);
                    (address, state)
                })
                .collect::<HashMap<_, _>>()
        });
        match tokio::time::timeout(self.read_timeout, &mut handle).await {
            Ok(done) => done.unwrap_or_default(),
            Err(_) => {
                self.power_pending = Some(handle);
                HashMap::new()
            }
        }
    }

    /// The Intel GPUs with a PMU, read again when the inventory changes.
    fn intel_pmus(&mut self, inventory: &Inventory) -> &HashSet<String> {
        let stale = self
            .pmus
            .as_ref()
            .is_none_or(|(fingerprint, _)| *fingerprint != inventory.fingerprint);
        if stale {
            let devices = pmu::discover(&self.root);
            let found = inventory
                .gpus
                .iter()
                .filter(|g| matches!(g.driver.as_deref(), Some("i915" | "xe")))
                .filter(|g| pmu::pmu_for(&devices, &g.pci_address).is_some())
                .map(|g| g.pci_address.clone())
                .collect();
            self.pmus = Some((inventory.fingerprint.clone(), found));
        }
        &self.pmus.as_ref().expect("just set").1
    }

    /// One pass. `probe_total` is the video memory the probe's NVML answer
    /// gave for a GPU, for a sleeping NVIDIA GPU that this run never read.
    pub async fn tick(
        &mut self,
        inventory: &Inventory,
        probe_total: &(dyn Fn(&str) -> Option<u64> + Sync),
        now: Instant,
    ) -> Vec<GpuView> {
        let panel = candidates(inventory);
        let present: HashSet<&str> = panel.iter().map(|c| c.gpu.pci_address.as_str()).collect();
        self.watches.retain(|pci, _| present.contains(pci.as_str()));
        self.energy.retain(|pci, _| present.contains(pci.as_str()));
        self.totals.retain(|pci, _| present.contains(pci.as_str()));
        self.pending.retain(|pci, _| present.contains(pci.as_str()));
        if panel.is_empty() {
            return Vec::new();
        }
        let pmu_gpus = self.intel_pmus(inventory).clone();

        // The power state of every GPU: reads that wake nothing.
        let power: HashMap<String, PowerState> = {
            let wanted: Vec<(String, Vendor)> = panel
                .iter()
                .map(|c| (c.gpu.pci_address.clone(), c.vendor))
                .collect();
            self.read_power_states(wanted).await
        };
        let unknown = RuntimePm {
            status: None,
            enabled: false,
        };

        // The helper, when a GPU needs the unit.
        let wants_unit = panel.iter().any(|c| match c.vendor {
            Vendor::Nvidia => !c.gpu.nvidia.as_ref().is_some_and(|n| n.mismatch),
            Vendor::Intel => pmu_gpus.contains(&c.gpu.pci_address),
            Vendor::Amd => false,
        });
        let known: Vec<String> = panel.iter().map(|c| c.gpu.pci_address.clone()).collect();
        let outcome = if wants_unit {
            self.ask_helper(&known, now).await
        } else {
            Outcome {
                needs: None,
                sample: None,
            }
        };

        let mut views = Vec::new();
        for c in panel.iter() {
            let address = c.gpu.pci_address.as_str();
            let (pm, rtd3) = power.get(address).copied().unwrap_or((unknown, None));
            let _ = rtd3;
            let label = short_label(c.gpu.name.as_deref(), c.vendor);
            let mut view = GpuView::new(c.id.clone(), address, c.vendor, label);
            match c.vendor {
                Vendor::Nvidia => self.nvidia(&mut view, c.gpu, pm, &outcome, probe_total),
                Vendor::Amd => self.amd(&mut view, pm, now).await,
                Vendor::Intel => {
                    self.intel(&mut view, pm, pmu_gpus.contains(address), &outcome, now)
                        .await
                }
            }
            views.push(view);
        }
        views
    }

    // ------------------------------------------------------- the helper

    /// `status` at most every 30 s, then `metrics`.
    async fn ask_helper(&mut self, known: &[String], now: Instant) -> Outcome {
        let down = |text: &str| Outcome {
            needs: Some((Needs::Unit, text.to_string())),
            sample: None,
        };
        let needs = |kind: Needs, text: &str| Outcome {
            needs: Some((kind, text.to_string())),
            sample: None,
        };
        let recheck = self
            .helper
            .checked
            .is_none_or(|at| now.saturating_duration_since(at) >= STATUS_EVERY);
        if self.helper.level == Level::Unknown || (self.helper.level != Level::Ready && recheck) {
            self.helper.checked = Some(now);
            self.helper.level = match self.client.status().await {
                Err(TerminalError::Off) => Level::Off,
                Err(_) => Level::Down,
                Ok(status) => {
                    let serves = status["hardware"]
                        .as_u64()
                        .is_some_and(|v| v >= u64::from(HARDWARE_METRICS_SINCE));
                    if serves {
                        Level::Ready
                    } else {
                        Level::Old
                    }
                }
            };
        }
        match self.helper.level {
            Level::Off => return needs(Needs::Helper, HELPER_OFF),
            Level::Old => return needs(Needs::HelperRestart, HELPER_OLD),
            Level::Down | Level::Unknown => return down("the root helper did not answer"),
            Level::Ready => {}
        }
        let interval = MetricsInterval::new(self.interval).expect("clamped to 1-60");
        match self.client.gpu_metrics(interval).await {
            Ok(answer) => self.interpret(answer, known),
            Err(TerminalError::Off) => {
                self.helper.level = Level::Off;
                needs(Needs::Helper, HELPER_OFF)
            }
            Err(TerminalError::Refused { code, message }) => {
                if code == "unsupported" {
                    self.helper.level = Level::Old;
                    needs(Needs::HelperRestart, HELPER_OLD)
                } else {
                    down(&message)
                }
            }
            Err(TerminalError::Io(_)) => {
                // Asked again next tick.
                self.helper.level = Level::Unknown;
                self.helper.checked = None;
                down("the root helper did not answer")
            }
        }
    }

    /// The helper's answer: a sample that passes the bounds again and is not
    /// older than three intervals, or the reason there is none.
    fn interpret(&self, answer: MetricsAnswer, known: &[String]) -> Outcome {
        let say = |fallback: &str| {
            Some((
                Needs::Unit,
                answer
                    .message
                    .clone()
                    .unwrap_or_else(|| fallback.to_string()),
            ))
        };
        if let (UnitStatus::Running, Some(sample)) = (answer.unit, &answer.sample) {
            let wall = crate::monitor::now_ms().max(0) as u64;
            let window = u64::from(self.interval) * 3000;
            if sample.check(known).is_err() {
                return Outcome {
                    needs: say("the GPU metrics unit wrote an unreadable sample"),
                    sample: None,
                };
            }
            if wall.saturating_sub(sample.ts) > window {
                return Outcome {
                    needs: say("the GPU metrics are out of date"),
                    sample: None,
                };
            }
            return Outcome {
                needs: None,
                sample: answer.sample,
            };
        }
        let fallback = match answer.unit {
            UnitStatus::NotNeeded => "the GPU metrics unit has no GPU to read",
            UnitStatus::Starting => "the GPU metrics unit is starting",
            UnitStatus::Running | UnitStatus::Stale => "the GPU metrics unit has no recent sample",
            UnitStatus::Restarting => "the GPU metrics unit is restarting",
            UnitStatus::Failed => "the GPU metrics unit failed",
        };
        Outcome {
            needs: say(fallback),
            sample: None,
        }
    }

    // ------------------------------------------------------- the vendors

    fn nvidia(
        &mut self,
        view: &mut GpuView,
        gpu: &Gpu,
        pm: RuntimePm,
        outcome: &Outcome,
        probe_total: &(dyn Fn(&str) -> Option<u64> + Sync),
    ) {
        let address = gpu.pci_address.as_str();
        if gpu.nvidia.as_ref().is_some_and(|n| n.mismatch) {
            view.state = State::Unavailable;
            view.message = gpu.problem.clone();
            return;
        }
        let entry = outcome
            .sample
            .as_ref()
            .and_then(|s| s.gpus.iter().find(|g| g.pci_address == address));
        match &outcome.needs {
            Some((needs, message)) if outcome.sample.is_none() => {
                view.needs = Some(*needs);
                view.message = Some(message.clone());
            }
            _ => {}
        }
        if pm.suspended() {
            // Asleep: the unit's file is older than this read of sysfs, and
            // nothing else is known.
            view.state = State::Asleep;
        } else if let Some(entry) = entry {
            apply_unit(view, entry, true);
        } else {
            view.state = if view.needs.is_some() {
                State::Awake
            } else {
                State::Waiting
            };
        }
        if let Some(total) = view.memory_total_bytes {
            self.totals.insert(address.to_string(), total);
        } else if let Some(total) = self
            .totals
            .get(address)
            .copied()
            .or_else(|| probe_total(address))
        {
            view.memory_total_bytes = Some(total);
        }
    }

    async fn amd(&mut self, view: &mut GpuView, pm: RuntimePm, now: Instant) {
        let address = view.pci_address.clone();
        let tick = self
            .watches
            .entry(address.clone())
            .or_default()
            .tick(now, Observation::from_power(pm, None));
        if tick.state == WatchState::Asleep {
            view.state = State::Asleep;
            return;
        }
        if !tick.read {
            view.state = State::Idle;
            return;
        }
        let Some(reading) = self.read(&address, Vendor::Amd).await else {
            view.state = State::Unavailable;
            view.message = Some(STUCK.to_string());
            return;
        };
        if reading.asleep {
            view.state = State::Asleep;
            return;
        }
        view.source = Some("sysfs");
        view.load_percent = reading.load_percent;
        view.encoder_percent = reading.encoder_percent;
        view.memory_used_bytes = reading.memory_used_bytes;
        view.memory_total_bytes = reading.memory_total_bytes;
        view.temperature_c = reading.temperature_c;
        view.power_watts = reading.power_watts;
        view.clock_mhz = reading.clock_mhz;
        let watch = self.watches.entry(address).or_default();
        watch.record(
            now,
            watch::is_idle(reading.load_percent, reading.encoder_percent),
        );
        view.state = if watch.state() == WatchState::Resting {
            State::Idle
        } else {
            State::Awake
        };
    }

    async fn intel(
        &mut self,
        view: &mut GpuView,
        pm: RuntimePm,
        has_pmu: bool,
        outcome: &Outcome,
        now: Instant,
    ) {
        let address = view.pci_address.clone();
        if has_pmu {
            if let Some((needs, message)) = &outcome.needs {
                view.needs = Some(*needs);
                view.message = Some(message.clone());
            }
        }
        match self.read(&address, Vendor::Intel).await {
            None => {
                view.state = State::Unavailable;
                view.message = Some(STUCK.to_string());
                return;
            }
            Some(reading) => {
                if reading.asleep || pm.suspended() {
                    view.state = State::Asleep;
                    return;
                }
                view.source = Some("sysfs");
                view.clock_mhz = reading.clock_mhz;
                view.temperature_c = reading.temperature_c;
                if let Some(energy) = reading.energy_uj {
                    if let Some((before, at)) = self.energy.get(&address) {
                        view.power_watts = readings::watts_from_energy(
                            *before,
                            energy,
                            now.saturating_duration_since(*at),
                        );
                    }
                    self.energy.insert(address.clone(), (energy, now));
                }
            }
        }
        view.state = State::Awake;
        let entry = outcome
            .sample
            .as_ref()
            .and_then(|s| s.gpus.iter().find(|g| g.pci_address == address));
        if let Some(entry) = entry {
            apply_unit(view, entry, false);
        }
    }

    /// One sysfs read off the async threads, within the limit. None: the
    /// read is stuck (or was), so the GPU is skipped until it returns.
    async fn read(&mut self, address: &str, vendor: Vendor) -> Option<GpuReading> {
        if let Some(handle) = self.pending.get(address) {
            if !handle.is_finished() {
                return None;
            }
            let handle = self.pending.remove(address).expect("present");
            return handle.await.ok();
        }
        let (root, reader, name) = (self.root.clone(), self.reader.clone(), address.to_string());
        let mut handle = tokio::task::spawn_blocking(move || reader(&root, &name, vendor));
        match tokio::time::timeout(self.read_timeout, &mut handle).await {
            Ok(done) => done.ok(),
            Err(_) => {
                self.pending.insert(address.to_string(), handle);
                None
            }
        }
    }
}

/// The unit's values win: NVML's and the PMU's fields. `full` is an NVIDIA
/// entry (every field); an Intel entry brings load and engines only.
fn apply_unit(view: &mut GpuView, entry: &SampleGpu, full: bool) {
    use crate::hardware::metrics::Source;
    view.source = Some(match entry.source {
        Source::Nvml => "nvml",
        Source::Pmu => "pmu",
    });
    view.load_percent = entry.load_percent;
    view.encoder_percent = entry.encoder_percent;
    view.decoder_percent = entry.decoder_percent;
    view.engines = entry.engines.clone();
    if full {
        view.memory_used_bytes = entry.memory_used_bytes;
        view.memory_total_bytes = entry.memory_total_bytes;
        view.temperature_c = entry.temperature_c;
        view.power_watts = entry.power_watts;
        view.clock_mhz = entry.clock_mhz;
    }
    match entry.state {
        UnitGpuState::Unavailable if !full => {
            // Counters that could not be opened: the GPU itself is fine.
            view.needs = Some(Needs::Unit);
            view.message = entry.error.clone();
            view.source = Some("sysfs");
        }
        state => {
            view.state = State::from_unit(state);
            if entry.error.is_some() {
                view.message = entry.error.clone();
            }
        }
    }
}

/// Starts the GPU task in `rast serve` (tests that build an `AppState`
/// start none). Every `monitor_interval_secs` it takes the inventory,
/// reads, asks the helper and stores the views and one history point each.
pub fn spawn(state: crate::state::AppState) {
    let sampler = state.monitor.gpu();
    let hardware = state.hardware.clone();
    let period = state.monitor.interval_secs().max(1);
    tokio::spawn(async move {
        let mut task = GpuTask::new(
            PathBuf::from("/"),
            TerminalClient::default(),
            u32::try_from(period).unwrap_or(60),
        );
        let mut ticker = tokio::time::interval(Duration::from_secs(period));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let inventory = hardware.inventory().await;
            let views = task
                .tick(
                    &inventory,
                    &|pci| hardware.nvml_memory_total(pci),
                    Instant::now(),
                )
                .await;
            sampler.store(views, crate::monitor::now_ms());
        }
    });
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::hardware::{
        metrics::{SampleDevices, Source, SAMPLE_FORMAT},
        tests::{copy_root, fixture_root},
        Memory,
    };

    fn inventory(root: &Path) -> Inventory {
        Inventory::read(root, Memory::default())
    }

    fn off() -> TerminalClient {
        TerminalClient::new("/nonexistent/helper.sock")
    }

    fn no_total(_: &str) -> Option<u64> {
        None
    }

    async fn once(root: &Path, client: TerminalClient) -> Vec<GpuView> {
        GpuTask::new(root.to_path_buf(), client, 5)
            .tick(&inventory(root), &no_total, Instant::now())
            .await
    }

    // --------------------------------------------------- a fake helper

    /// A helper on a temporary socket that answers `status` with `hardware`
    /// and `metrics` with a scripted answer; counts the metrics requests.
    struct FakeHelper {
        socket: PathBuf,
        statuses: Arc<AtomicUsize>,
        metrics: Arc<AtomicUsize>,
        answer: Arc<Mutex<Value>>,
        _dir: tempfile::TempDir,
    }

    impl FakeHelper {
        fn start(hardware: Option<u32>, answer: Value) -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let socket = dir.path().join("h.sock");
            let listener = tokio::net::UnixListener::bind(&socket).expect("bind");
            let statuses = Arc::new(AtomicUsize::new(0));
            let metrics = Arc::new(AtomicUsize::new(0));
            let answer = Arc::new(Mutex::new(answer));
            let (s, m, a) = (statuses.clone(), metrics.clone(), answer.clone());
            tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    let (s, m, a) = (s.clone(), m.clone(), a.clone());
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
                        let reply = match request["op"].as_str() {
                            Some("status") => {
                                s.fetch_add(1, Ordering::SeqCst);
                                let mut status =
                                    json!({"ok": true, "user": "root", "sessions": 0, "max": 8});
                                if let Some(v) = hardware {
                                    status["hardware"] = json!(v);
                                }
                                status
                            }
                            Some("hardware") if request["action"]["do"] == "metrics" => {
                                m.fetch_add(1, Ordering::SeqCst);
                                a.lock().unwrap().clone()
                            }
                            _ => json!({"ok": false, "code": "invalid", "message": "malformed"}),
                        };
                        let _ = write.write_all(format!("{reply}\n").as_bytes()).await;
                    });
                }
            });
            Self {
                socket,
                statuses,
                metrics,
                answer,
                _dir: dir,
            }
        }

        fn client(&self) -> TerminalClient {
            TerminalClient::new(&self.socket)
        }

        fn metrics(&self) -> usize {
            self.metrics.load(Ordering::SeqCst)
        }
    }

    fn running(sample: &MetricsSample) -> Value {
        json!({
            "ok": true, "format": 1, "unit": "running", "restarts": 0,
            "message": null, "sample": sample,
        })
    }

    /// The nvidia fixture's unit sample: NVML values for the NVIDIA GPU, a
    /// PMU load for the Intel GPU.
    fn unit_sample(ts: u64) -> MetricsSample {
        let mut nvidia = SampleGpu::empty("0000:01:00.0", Source::Nvml, UnitGpuState::Awake);
        nvidia.load_percent = Some(9.0);
        nvidia.encoder_percent = Some(6.0);
        nvidia.decoder_percent = Some(0.0);
        nvidia.memory_used_bytes = Some(220_200_960);
        nvidia.memory_total_bytes = Some(6_442_450_944);
        nvidia.temperature_c = Some(52.0);
        nvidia.power_watts = Some(21.4);
        nvidia.clock_mhz = Some(1455);
        let mut intel = SampleGpu::empty("0000:00:02.0", Source::Pmu, UnitGpuState::Awake);
        intel.load_percent = Some(4.1);
        intel.encoder_percent = Some(0.0);
        intel.engines = Some(Engines {
            render: Some(4.1),
            video: Some(0.0),
            video_enhance: Some(0.0),
            copy: Some(0.0),
        });
        MetricsSample {
            format: SAMPLE_FORMAT,
            ts,
            interval_secs: 5,
            devices: SampleDevices {
                nvidia: vec!["/dev/nvidia0".into(), "/dev/nvidiactl".into()],
                pmus: vec!["i915".into()],
            },
            gpus: vec![intel, nvidia],
        }
    }

    fn set_status(root: &Path, address: &str, status: &str) {
        fs_write(
            &root
                .join("sys/bus/pci/devices")
                .join(address)
                .join("power/runtime_status"),
            status,
        );
    }

    fn fs_write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("{text}\n")).unwrap();
    }

    // --------------------------------------------------------- tests

    #[tokio::test]
    async fn no_gpu_fixtures_give_an_empty_list() {
        for case in ["no-gpu", "rpi-v4l2"] {
            let views = once(&fixture_root(case), off()).await;
            assert!(views.is_empty(), "{case}");
        }
        let sampler = GpuSampler::new();
        sampler.store(Vec::new(), 1);
        let (gpus, component) = sampler.snapshot();
        assert_eq!(gpus, json!([]));
        assert!(component.is_none(), "no GPU, no component");
    }

    #[tokio::test]
    async fn display_only_and_virtual_gpus_are_left_out() {
        // The BMC's VGA (ast) is a display controller, not a panel GPU.
        assert!(once(&fixture_root("no-gpu"), off()).await.is_empty());
        for driver in ["nouveau", "radeon", "virtio_gpu", "qxl", "bochs"] {
            let (_dir, root) = copy_root("intel-igpu");
            let link = root.join("sys/bus/pci/devices/0000:00:02.0/driver");
            std::fs::remove_file(&link).unwrap();
            std::os::unix::fs::symlink(format!("../../../bus/pci/drivers/{driver}"), &link)
                .unwrap();
            assert!(once(&root, off()).await.is_empty(), "{driver}");
        }
        // i915 stays; amdgpu, nvidia and xe are the others that count.
        assert_eq!(once(&fixture_root("intel-igpu"), off()).await.len(), 1);
        assert_eq!(once(&fixture_root("intel-xe"), off()).await.len(), 1);
        assert_eq!(once(&fixture_root("amd"), off()).await.len(), 2);
        let nvidia = once(&fixture_root("nvidia"), off()).await;
        assert_eq!(
            nvidia.iter().map(|g| g.id.as_str()).collect::<Vec<_>>(),
            ["gpu0", "gpu1"],
            "ids follow PCI address order"
        );
        assert_eq!(nvidia[0].pci_address, "0000:00:02.0");
        assert_eq!(nvidia[1].pci_address, "0000:01:00.0");
    }

    #[test]
    fn labels_are_short_model_names() {
        let label = |name: &str, v| short_label(Some(name), v);
        assert_eq!(
            label("CoffeeLake-H GT2 [UHD Graphics 630]", Vendor::Intel),
            "UHD Graphics 630"
        );
        assert_eq!(
            label("NVIDIA GeForce GTX 1660 Ti", Vendor::Nvidia),
            "GeForce GTX 1660 Ti"
        );
        assert_eq!(
            label("Navi 33 [Radeon RX 7600/7600 XT/7600M XT]", Vendor::Amd),
            "Radeon RX 7600"
        );
        assert_eq!(
            label("TU116M [GeForce GTX 1660 Ti Mobile]", Vendor::Nvidia),
            "GeForce GTX 1660 Ti Mobile"
        );
        assert_eq!(
            label("Meteor Lake-P [Intel Graphics]", Vendor::Intel),
            "Intel Graphics"
        );
        assert_eq!(
            label("Battlemage G21 [Arc B580]", Vendor::Intel),
            "Arc B580"
        );
        // Too long, empty or missing: the vendor's name.
        assert_eq!(
            label(&format!("Something [{}]", "X".repeat(60)), Vendor::Amd),
            "AMD GPU"
        );
        assert_eq!(label("   ", Vendor::Nvidia), "NVIDIA GPU");
        assert_eq!(short_label(None, Vendor::Intel), "Intel GPU");
        assert_eq!(label("[]", Vendor::Intel), "Intel GPU");
        // What other accounts see.
        let order = |v: &[(&str, &str)]| -> Vec<(String, String)> {
            v.iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect()
        };
        let labels = public_labels(&order(&[("gpu0", "intel"), ("gpu1", "nvidia")]));
        assert_eq!(labels["gpu0"], "Intel GPU");
        assert_eq!(labels["gpu1"], "NVIDIA GPU");
        let labels = public_labels(&order(&[
            ("gpu0", "nvidia"),
            ("gpu1", "amd"),
            ("gpu2", "nvidia"),
        ]));
        assert_eq!(labels["gpu0"], "NVIDIA GPU 1");
        assert_eq!(labels["gpu2"], "NVIDIA GPU 2");
        assert_eq!(labels["gpu1"], "AMD GPU");
    }

    #[tokio::test]
    async fn helper_off_keeps_sysfs_values() {
        // AMD needs neither the helper nor the unit.
        let views = once(&fixture_root("amd"), off()).await;
        let amd = &views[0];
        assert_eq!(amd.vendor, Vendor::Amd);
        assert_eq!(amd.state, State::Awake);
        assert_eq!(amd.source, Some("sysfs"));
        assert_eq!(amd.load_percent, Some(37.0));
        assert_eq!(amd.encoder_percent, Some(12.0));
        assert_eq!(amd.memory_used_bytes, Some(3 << 30));
        assert_eq!(amd.memory_total_bytes, Some(8 << 30));
        assert_eq!(amd.temperature_c, Some(54.0));
        assert_eq!(amd.power_watts, Some(48.0));
        assert_eq!(amd.clock_mhz, Some(2400));
        assert!(amd.needs.is_none() && amd.message.is_none());
        assert!(!amd.memory_shared);

        // Intel keeps its clock and says what it needs.
        let views = once(&fixture_root("intel-igpu"), off()).await;
        let intel = &views[0];
        assert_eq!(intel.state, State::Awake);
        assert_eq!(intel.clock_mhz, Some(1100));
        assert_eq!(intel.load_percent, None);
        assert_eq!(intel.needs, Some(Needs::Helper));
        assert!(intel
            .message
            .as_deref()
            .unwrap()
            .contains("sudo rast terminal enable"));
        assert!(intel.memory_shared);
        assert!(!intel.label.is_empty());

        // NVIDIA sleeps: its state and the probe's video memory total.
        let views = GpuTask::new(fixture_root("nvidia"), off(), 5)
            .tick(
                &inventory(&fixture_root("nvidia")),
                &|pci| (pci == "0000:01:00.0").then_some(6_442_450_944),
                Instant::now(),
            )
            .await;
        let nvidia = &views[1];
        assert_eq!(nvidia.state, State::Asleep);
        assert_eq!(nvidia.memory_total_bytes, Some(6_442_450_944));
        assert_eq!(nvidia.needs, Some(Needs::Helper));
        assert_eq!(nvidia.load_percent, None);
        assert_eq!(nvidia.source, None);
    }

    #[tokio::test]
    async fn an_old_helper_asks_for_a_restart() {
        let helper = FakeHelper::start(
            Some(1),
            json!({"ok": false, "code": "invalid", "message": "x"}),
        );
        let views = once(&fixture_root("intel-igpu"), helper.client()).await;
        let intel = &views[0];
        assert_eq!(intel.needs, Some(Needs::HelperRestart));
        assert_eq!(
            intel.message.as_deref(),
            Some(
                "restart rast-terminal.service to read NVIDIA and Intel load; open root shells end"
            )
        );
        assert_eq!(intel.source, Some("sysfs"));
        assert_eq!(intel.clock_mhz, Some(1100));
        assert_eq!(
            helper.metrics(),
            0,
            "an old helper is never asked for metrics"
        );

        assert_eq!(helper.statuses.load(Ordering::SeqCst), 1);

        // `status` is asked at most every 30 s.
        let helper = FakeHelper::start(
            Some(1),
            json!({"ok": false, "code": "invalid", "message": "x"}),
        );
        let root = fixture_root("intel-igpu");
        let inv = inventory(&root);
        let mut task = GpuTask::new(root, helper.client(), 5);
        let base = Instant::now();
        for secs in [0, 5, 10] {
            task.tick(&inv, &no_total, base + Duration::from_secs(secs))
                .await;
        }
        assert_eq!(helper.statuses.load(Ordering::SeqCst), 1);
        task.tick(&inv, &no_total, base + Duration::from_secs(31))
            .await;
        assert_eq!(helper.statuses.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn unit_values_win_by_pci_address() {
        let (_dir, root) = copy_root("nvidia");
        set_status(&root, "0000:01:00.0", "active");
        let sample = unit_sample(crate::monitor::now_ms() as u64);
        let helper = FakeHelper::start(Some(2), running(&sample));
        let views = once(&root, helper.client()).await;
        assert_eq!(helper.metrics(), 1);

        let intel = &views[0];
        assert_eq!(intel.id, "gpu0");
        assert_eq!(intel.source, Some("pmu"));
        assert_eq!(intel.state, State::Awake);
        assert_eq!(intel.load_percent, Some(4.1));
        assert_eq!(intel.encoder_percent, Some(0.0));
        assert_eq!(intel.engines.as_ref().unwrap().render, Some(4.1));
        assert_eq!(intel.clock_mhz, Some(350), "the clock comes from sysfs");
        assert!(intel.needs.is_none() && intel.message.is_none());

        let nvidia = &views[1];
        assert_eq!(nvidia.source, Some("nvml"));
        assert_eq!(nvidia.state, State::Awake);
        assert_eq!(nvidia.load_percent, Some(9.0));
        assert_eq!(nvidia.encoder_percent, Some(6.0));
        assert_eq!(nvidia.decoder_percent, Some(0.0));
        assert_eq!(nvidia.memory_used_bytes, Some(220_200_960));
        assert_eq!(nvidia.memory_total_bytes, Some(6_442_450_944));
        assert_eq!(nvidia.temperature_c, Some(52.0));
        assert_eq!(nvidia.power_watts, Some(21.4));
        assert_eq!(nvidia.clock_mhz, Some(1455));
        assert!(!nvidia.memory_shared);

        // The snapshot's shape of §16.8.
        let json = nvidia.to_json();
        assert_eq!(json["id"], "gpu1");
        assert_eq!(json["vendor"], "nvidia");
        assert_eq!(json["pciAddress"], "0000:01:00.0");
        assert_eq!(json["state"], "awake");
        assert!(json["needs"].is_null() && json["message"].is_null());
        assert_eq!(json["memoryShared"], false);
        assert_eq!(json["engines"], Value::Null);
        assert_eq!(intel.to_json()["engines"]["videoEnhance"], 0.0);

        // A sample the bounds refuse is dropped, with the reason.
        let mut bad = unit_sample(crate::monitor::now_ms() as u64);
        bad.gpus[1].load_percent = Some(500.0);
        *helper.answer.lock().unwrap() = running(&bad);
        let views = once(&root, helper.client()).await;
        assert_eq!(views[1].load_percent, None);
        assert_eq!(views[1].needs, Some(Needs::Unit));
        assert!(views[1].message.as_deref().unwrap().contains("unreadable"));
        // A unit that is not running says why.
        *helper.answer.lock().unwrap() = json!({
            "ok": true, "format": 1, "unit": "failed", "restarts": 6,
            "message": "perf_event_open: Operation not permitted", "sample": null,
        });
        let views = once(&root, helper.client()).await;
        assert_eq!(views[1].needs, Some(Needs::Unit));
        assert_eq!(
            views[1].message.as_deref(),
            Some("perf_event_open: Operation not permitted")
        );
        assert_eq!(views[0].clock_mhz, Some(350), "Intel keeps its clock");
    }

    #[tokio::test]
    async fn stale_unit_answers_are_dropped() {
        let (_dir, root) = copy_root("nvidia");
        set_status(&root, "0000:01:00.0", "active");
        // Older than three intervals (15 s).
        let old = unit_sample(crate::monitor::now_ms() as u64 - 16_000);
        let helper = FakeHelper::start(Some(2), running(&old));
        let views = once(&root, helper.client()).await;
        assert_eq!(helper.metrics(), 1);
        for v in &views {
            assert_eq!(v.needs, Some(Needs::Unit), "{}", v.id);
            assert_eq!(v.load_percent, None);
            assert_eq!(
                v.message.as_deref(),
                Some("the GPU metrics are out of date")
            );
        }
        assert_eq!(
            views[1].state,
            State::Awake,
            "sysfs still says it is active"
        );
        assert_eq!(views[0].clock_mhz, Some(350));
        // Fourteen seconds old is still fine.
        *helper.answer.lock().unwrap() =
            running(&unit_sample(crate::monitor::now_ms() as u64 - 14_000));
        let views = once(&root, helper.client()).await;
        assert_eq!(views[1].load_percent, Some(9.0));
    }

    #[tokio::test]
    async fn a_stuck_read_marks_one_gpu_unavailable() {
        let root = fixture_root("amd");
        let inv = inventory(&root);
        let calls = Arc::new(AtomicUsize::new(0));
        let hang = Arc::new(AtomicUsize::new(1));
        let (c, h) = (calls.clone(), hang.clone());
        let reader: Reader = Arc::new(move |root, address, vendor| {
            c.fetch_add(1, Ordering::SeqCst);
            if address == "0000:12:00.0" && h.load(Ordering::SeqCst) == 1 {
                std::thread::sleep(Duration::from_millis(400));
            }
            read_sysfs(root, address, vendor)
        });
        let mut task = GpuTask::new(root, off(), 5).with_reader(reader, Duration::from_millis(80));
        let base = Instant::now();
        let views = task.tick(&inv, &no_total, base).await;
        assert_eq!(views[0].state, State::Awake, "the other GPU is read");
        assert_eq!(views[0].load_percent, Some(37.0));
        assert_eq!(views[1].state, State::Unavailable);
        assert_eq!(
            views[1].message.as_deref(),
            Some("the driver did not answer")
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Still stuck: no second read starts for it.
        let views = task
            .tick(&inv, &no_total, base + Duration::from_secs(5))
            .await;
        assert_eq!(views[1].state, State::Unavailable);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "only the healthy GPU was read again"
        );

        // The stuck read returns: its values count again.
        hang.store(0, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let views = task
            .tick(&inv, &no_total, base + Duration::from_secs(10))
            .await;
        assert_eq!(views[1].load_percent, Some(3.0));
        assert_ne!(views[1].state, State::Unavailable);
    }

    #[tokio::test]
    async fn a_sleeping_nvidia_gpu_keeps_its_vram_total() {
        let (_dir, root) = copy_root("nvidia");
        set_status(&root, "0000:01:00.0", "active");
        let helper = FakeHelper::start(
            Some(2),
            running(&unit_sample(crate::monitor::now_ms() as u64)),
        );
        let inv = inventory(&root);
        let mut task = GpuTask::new(root.clone(), helper.client(), 5);
        let base = Instant::now();
        let views = task.tick(&inv, &no_total, base).await;
        assert_eq!(views[1].memory_total_bytes, Some(6_442_450_944));

        // It sleeps: the last reading of this run stays, nothing else.
        set_status(&root, "0000:01:00.0", "suspended");
        let views = task
            .tick(&inv, &no_total, base + Duration::from_secs(5))
            .await;
        let nvidia = &views[1];
        assert_eq!(nvidia.state, State::Asleep);
        assert_eq!(nvidia.memory_total_bytes, Some(6_442_450_944));
        assert_eq!(nvidia.load_percent, None);
        assert_eq!(nvidia.temperature_c, None);
        assert_eq!(nvidia.power_watts, None);
        assert_eq!(nvidia.memory_used_bytes, None);

        // A run that never read it uses the probe's total.
        let mut fresh = GpuTask::new(root, off(), 5);
        let views = fresh
            .tick(
                &inv,
                &|pci| (pci == "0000:01:00.0").then_some(1 << 30),
                base,
            )
            .await;
        assert_eq!(views[1].state, State::Asleep);
        assert_eq!(views[1].memory_total_bytes, Some(1 << 30));
    }

    #[tokio::test]
    async fn amd_rests_after_two_idle_reads_and_is_not_read_while_asleep() {
        let (_dir, root) = copy_root("amd");
        let address = "0000:12:00.0";
        let reads = Arc::new(AtomicUsize::new(0));
        let r = reads.clone();
        let reader: Reader = Arc::new(move |root, address, vendor| {
            if address == "0000:12:00.0" {
                r.fetch_add(1, Ordering::SeqCst);
            }
            read_sysfs(root, address, vendor)
        });
        // The iGPU's load is 3 %: busy. Make it idle.
        fs_write(
            &root
                .join("sys/bus/pci/devices")
                .join(address)
                .join("gpu_busy_percent"),
            "0",
        );
        let inv = inventory(&root);
        let mut task = GpuTask::new(root.clone(), off(), 5).with_reader(reader, READ_TIMEOUT);
        let base = Instant::now();
        let at = |s: u64| base + Duration::from_secs(s);
        assert_eq!(
            task.tick(&inv, &no_total, at(0)).await[1].state,
            State::Awake
        );
        assert_eq!(
            task.tick(&inv, &no_total, at(5)).await[1].state,
            State::Idle
        );
        let before = reads.load(Ordering::SeqCst);
        assert_eq!(
            task.tick(&inv, &no_total, at(10)).await[1].state,
            State::Idle
        );
        assert_eq!(reads.load(Ordering::SeqCst), before, "resting: not read");
        set_status(&root, address, "suspended");
        let views = task.tick(&inv, &no_total, at(15)).await;
        assert_eq!(views[1].state, State::Asleep);
        assert_eq!(reads.load(Ordering::SeqCst), before, "asleep: never read");
    }

    #[tokio::test]
    async fn a_power_state_read_that_never_returns_is_given_up_on() {
        let (_dir, root) = copy_root("nvidia");
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let gate = Arc::new(std::sync::Mutex::new(gate));
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let g = gate.clone();
        let reader: PowerReader = Arc::new(move |root, address, vendor| {
            c.fetch_add(1, Ordering::SeqCst);
            // Blocks until released (or the sender is gone).
            let _ = g.lock().unwrap().recv();
            read_power(root, address, vendor)
        });
        let inv = inventory(&root);
        let mut task =
            GpuTask::new(root, off(), 5).with_power_reader(reader, Duration::from_millis(80));
        let base = Instant::now();
        // The tick returns within the limit, every GPU's state unknown.
        let began = Instant::now();
        let views = task.tick(&inv, &no_total, base).await;
        assert!(began.elapsed() < Duration::from_secs(2), "bounded wait");
        assert!(!views.is_empty());
        // The stuck read is kept, not started again, and ticks stay quick.
        let before = calls.load(Ordering::SeqCst);
        let began = Instant::now();
        task.tick(&inv, &no_total, base + Duration::from_secs(5))
            .await;
        assert!(began.elapsed() < Duration::from_secs(2));
        assert_eq!(calls.load(Ordering::SeqCst), before, "one read at a time");
        // Once it returns, its answer is taken and reading goes on.
        drop(release);
        tokio::time::sleep(Duration::from_millis(200)).await;
        task.tick(&inv, &no_total, base + Duration::from_secs(10))
            .await;
        task.tick(&inv, &no_total, base + Duration::from_secs(15))
            .await;
        assert!(calls.load(Ordering::SeqCst) > before);
    }

    #[test]
    fn history_is_bounded_per_gpu() {
        let view = |pci: &str, load: f64| {
            let mut v = GpuView::new("gpu0".into(), pci, Vendor::Amd, "Radeon".into());
            v.state = State::Awake;
            v.load_percent = Some(load);
            v
        };
        let mut history = GpuHistory::default();
        for i in 0..(HISTORY_CAPACITY + 50) {
            history.push(
                &[
                    view("0000:03:00.0", (i % 100) as f64),
                    view("0000:12:00.0", 1.0),
                ],
                i as i64,
            );
        }
        assert_eq!(history.len("0000:03:00.0"), HISTORY_CAPACITY);
        assert_eq!(history.len("0000:12:00.0"), HISTORY_CAPACITY);
        let tail = history.tail("0000:03:00.0", 3);
        assert_eq!(tail.len(), 3);
        assert_eq!(tail[2]["ts"], (HISTORY_CAPACITY + 49) as i64);
        // At most 16 GPUs.
        let mut many = GpuHistory::default();
        let views: Vec<GpuView> = (0..20)
            .map(|i| view(&format!("0000:{i:02x}:00.0"), 1.0))
            .collect();
        many.push(&views, 1);
        assert_eq!(many.rings.len(), MAX_GPUS);
        // A point is small.
        assert!(std::mem::size_of::<GpuPoint>() <= 96);
    }

    #[test]
    fn gone_gpus_lose_their_history() {
        let view = |pci: &str| {
            let mut v = GpuView::new("gpu0".into(), pci, Vendor::Intel, "x".into());
            v.state = State::Awake;
            v
        };
        let mut history = GpuHistory::default();
        history.push(&[view("0000:00:02.0"), view("0000:01:00.0")], 1);
        history.push(&[view("0000:00:02.0"), view("0000:01:00.0")], 2);
        assert_eq!(history.len("0000:01:00.0"), 2);
        history.push(&[view("0000:00:02.0")], 3);
        assert_eq!(history.len("0000:01:00.0"), 0, "the GPU left");
        assert_eq!(history.len("0000:00:02.0"), 3);
        history.push(&[], 4);
        assert!(history.is_empty());
        // It comes back with an empty ring.
        history.push(&[view("0000:01:00.0")], 5);
        assert_eq!(history.len("0000:01:00.0"), 1);
    }

    #[tokio::test]
    async fn the_sampler_answers_snapshot_and_history() {
        let (_dir, root) = copy_root("nvidia");
        set_status(&root, "0000:01:00.0", "active");
        let helper = FakeHelper::start(
            Some(2),
            running(&unit_sample(crate::monitor::now_ms() as u64)),
        );
        let views = once(&root, helper.client()).await;
        let sampler = GpuSampler::new();
        sampler.store(views.clone(), 1000);
        sampler.store(views, 6000);
        let (gpus, component) = sampler.snapshot();
        assert_eq!(gpus.as_array().unwrap().len(), 2);
        let component = component.unwrap();
        assert_eq!(component["id"], "gpu");
        assert_eq!(component["status"], "ok");
        assert_eq!(component["detail"], "2 GPUs");

        let all = sampler.history(None, 60, 5, true);
        assert_eq!(all["metric"], "gpu");
        assert_eq!(all["available"], true);
        assert_eq!(all["retention"], HISTORY_CAPACITY);
        assert_eq!(all["devices"][1]["id"], "gpu1");
        assert_eq!(all["devices"][1]["points"].as_array().unwrap().len(), 2);
        assert_eq!(all["devices"][1]["points"][1]["value"], 9.0);
        let one = sampler.history(Some("gpu1"), 1, 5, false);
        assert_eq!(one["device"], "gpu1");
        assert_eq!(
            one["label"], "NVIDIA GPU",
            "other accounts get the vendor label"
        );
        assert_eq!(one["points"].as_array().unwrap().len(), 1);
        assert_eq!(one["points"][0]["state"], "awake");
        let admin = sampler.history(Some("gpu1"), 1, 5, true);
        assert_eq!(admin["label"], "GeForce GTX 1660 Ti");
        let none = sampler.history(Some("gpu9"), 5, 5, true);
        assert_eq!(none["available"], false);
        assert_eq!(none["points"], json!([]));

        // The warning component carries the needs text.
        let mut needing = GpuView::new("gpu0".into(), "0000:00:02.0", Vendor::Intel, "x".into());
        needing.needs = Some(Needs::Helper);
        needing.message = Some("turn on the root helper".into());
        sampler.store(vec![needing], 7000);
        let component = sampler.snapshot().1.unwrap();
        assert_eq!(component["status"], "warning");
        assert_eq!(component["detail"], "turn on the root helper");
    }

    #[tokio::test]
    #[ignore = "reads this server's sysfs: Intel clock; NVIDIA stays asleep"]
    async fn live_gpu_readings_on_this_server() {
        let root = PathBuf::from("/");
        let before =
            std::fs::read_to_string("/sys/bus/pci/devices/0000:01:00.0/power/runtime_status")
                .unwrap_or_default();
        let inv = inventory(&root);
        let mut task = GpuTask::new(root, off(), 5);
        let views = task.tick(&inv, &no_total, Instant::now()).await;
        for v in &views {
            println!(
                "{} {} {:?} {:?} clock {:?}",
                v.id, v.label, v.state, v.source, v.clock_mhz
            );
        }
        assert!(!views.is_empty());
        let after =
            std::fs::read_to_string("/sys/bus/pci/devices/0000:01:00.0/power/runtime_status")
                .unwrap_or_default();
        assert_eq!(before, after, "reading woke nothing");
    }
}
