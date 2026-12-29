//! Resource monitor: host CPU/memory/swap/uptime, disks, network throughput and
//! container stats. A single process-wide sampler runs on the maintenance timer
//! (`AppState`), so the cost does not grow with the number of open browser tabs.
//!
//! What only a person looks at (the processes, temperatures and containers) is
//! collected while someone does: a page that gets the live samples holds a
//! [`Viewer`], and [`Monitor::look`] says that a snapshot was asked for. With
//! nobody there a sample is the totals that the history and the alerts need;
//! reading every process and running `docker stats` around the clock was most
//! of what an idle RAST did.
//!
//! Collection is best-effort: sysinfo constructors return `Result` in 0.40, and
//! a missing `/proc`, permission error or failed Docker probe must never panic
//! or take the server down. When the host sampler cannot produce data the
//! snapshot reports `unavailable: true` plus a human-readable `reason`; partial
//! failures (e.g. disks unreadable) are surfaced in `components` while the rest
//! of the snapshot stays usable. What may take long to answer (temperature
//! sensors, disks) is read by threads of their own ([`patient`]).
//!
//! A bounded ring buffer ([`HISTORY_CAPACITY`] samples, roughly one hour at the
//! default 5 s interval) serves the live history. Every sample also feeds the
//! 1-minute, 15-minute and 1-hour averages that [`store`] saves in SQLite for
//! the 24-hour, 7-day and 30-day views. Downsampling to `points` happens at
//! read time.
//!
//! Besides the host totals, each snapshot carries per-core CPU load, the
//! memory breakdown, per-device disk I/O, per-interface network throughput,
//! temperatures and the busiest processes. Process details and interface
//! addresses are for administrators only (see [`redact_for`]).

use std::{
    collections::{HashMap, VecDeque},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex, MutexGuard,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub mod gpu;
mod patient;
pub mod procfs;
pub mod programs;
pub mod store;

use serde_json::{json, Value};
use sqlx::SqlitePool;
use sysinfo::{
    Components, CpuRefreshKind, Disks, MemoryRefreshKind, Networks, ProcessRefreshKind,
    ProcessesToUpdate, RefreshKind, System, UpdateKind, Users,
};

use crate::{config::Config, docker::DockerManager, error::AppResult};
use patient::Patient;
use store::{HistoryRow, Range, Rollups};

/// Number of samples kept in the ring buffer (~1 hour at 5 s).
pub const HISTORY_CAPACITY: usize = 720;
/// Default number of points returned by the history endpoint.
pub const DEFAULT_HISTORY_POINTS: usize = 120;
/// A sample is "fresh" while it is younger than this many intervals.
const FRESH_INTERVAL_MULTIPLIER: u32 = 3;
/// Maximum number of containers reported in one snapshot.
const CONTAINER_STATS_INTERVAL: Duration = Duration::from_secs(15);
const MAX_CONTAINERS: usize = 100;
/// Maximum disks reported in one snapshot.
const MAX_DISKS: usize = 64;
/// Most network interfaces, temperature sensors and CPU cores reported.
const MAX_INTERFACES: usize = 32;
const MAX_SENSORS: usize = 32;
const MAX_CORES: usize = 512;
/// Processes reported: the busiest by CPU and by memory, merged.
const TOP_PROCESSES: usize = 15;
/// Re-read the account list (process owners) this often.
const SLOW_REFRESH: Duration = Duration::from_secs(300);
/// Look for new temperature sensors this often.
const SENSORS_LISTED: Duration = Duration::from_secs(1800);
/// A sensor that took this long to answer is left alone for a while.
const SENSOR_SLOW: Duration = Duration::from_secs(1);
const SENSOR_REST: Duration = Duration::from_secs(600);
/// A temperature older than this is not shown.
const SENSORS_OLD: Duration = Duration::from_secs(120);
/// Disks that have not answered for this long are said to be late.
const DISKS_LATE: Duration = Duration::from_secs(60);
/// How long a request for a snapshot counts as someone looking.
const LOOKED_FOR: Duration = Duration::from_secs(60);
/// Free disk space while nobody looks: often enough for the alerts, which are
/// checked every half a minute.
const DISKS_ALONE: Duration = Duration::from_secs(25);
/// sysinfo needs some time between two looks at the processor's counters.
const APART: Duration = Duration::from_secs(1);
/// Most points one history answer carries.
pub const MAX_HISTORY_POINTS: usize = 1440;

/// One compact history sample (kept small: 720 of these are always resident).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SamplePoint {
    pub ts: i64,
    pub cpu_percent: f32,
    pub mem_used: u64,
    pub mem_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub rx_per_sec: u64,
    pub tx_per_sec: u64,
    pub rx_total: u64,
    pub tx_total: u64,
    pub load_one: f64,
    /// Read plus write rates summed over every listed block device.
    pub disk_read_per_sec: u64,
    pub disk_write_per_sec: u64,
    pub unavailable: bool,
}

/// Averages over the last stretch of samples ([`SampleHistory::average_since`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Average {
    pub cpu_percent: f64,
    pub mem_used: u64,
    /// The newest sample's total memory.
    pub mem_total: u64,
    pub samples: usize,
}

/// Bounded FIFO of samples.
#[derive(Debug)]
pub struct SampleHistory {
    capacity: usize,
    points: VecDeque<SamplePoint>,
}

impl SampleHistory {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            points: VecDeque::with_capacity(capacity.clamp(1, 4096)),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn push(&mut self, point: SamplePoint) {
        while self.points.len() >= self.capacity {
            self.points.pop_front();
        }
        self.points.push_back(point);
    }

    pub fn last(&self) -> Option<&SamplePoint> {
        self.points.back()
    }

    /// The last `count` points, oldest first.
    pub fn tail(&self, count: usize) -> Vec<&SamplePoint> {
        let count = count.clamp(1, self.capacity);
        let skip = self.points.len().saturating_sub(count);
        self.points.iter().skip(skip).collect()
    }

    /// Averages of the usable samples taken at or after `since_ts` (ms):
    /// what alerts compare with their thresholds, so one quiet sample does
    /// not hide a busy half-minute.
    pub fn average_since(&self, since_ts: i64) -> Option<Average> {
        let mut cpu = 0.0_f64;
        let mut mem: u128 = 0;
        let mut mem_total = 0_u64;
        let mut samples = 0_usize;
        for point in self
            .points
            .iter()
            .filter(|p| p.ts >= since_ts && !p.unavailable)
        {
            cpu += f64::from(point.cpu_percent);
            mem += u128::from(point.mem_used);
            mem_total = point.mem_total;
            samples += 1;
        }
        (samples > 0).then(|| Average {
            cpu_percent: cpu / samples as f64,
            mem_used: (mem / samples as u128) as u64,
            mem_total,
            samples,
        })
    }

    pub fn cpu_series(&self, points: usize) -> Vec<Value> {
        self.tail(points)
            .into_iter()
            .map(|p| json!({"ts": p.ts, "value": round2(p.cpu_percent as f64)}))
            .collect()
    }

    pub fn mem_series(&self, points: usize) -> Vec<Value> {
        self.tail(points)
            .into_iter()
            .map(|p| {
                json!({
                    "ts": p.ts,
                    "value": round2(percent(p.mem_used, p.mem_total)),
                    "usedBytes": p.mem_used,
                    "totalBytes": p.mem_total,
                    "swapUsedBytes": p.swap_used,
                    "swapTotalBytes": p.swap_total,
                })
            })
            .collect()
    }

    pub fn net_series(&self, points: usize) -> Vec<Value> {
        self.tail(points)
            .into_iter()
            .map(|p| {
                json!({
                    "ts": p.ts,
                    "value": p.rx_per_sec.saturating_add(p.tx_per_sec),
                    "rxBytesPerSec": p.rx_per_sec,
                    "txBytesPerSec": p.tx_per_sec,
                    "rxTotal": p.rx_total,
                    "txTotal": p.tx_total,
                })
            })
            .collect()
    }

    pub fn io_series(&self, points: usize) -> Vec<Value> {
        self.tail(points)
            .into_iter()
            .map(|p| store::point_json("io", &HistoryRow::from_point(p)))
            .collect()
    }

    /// The oldest kept sample's time, if any.
    pub fn first_ts(&self) -> Option<i64> {
        self.points.front().map(|p| p.ts)
    }

    /// Every kept sample at or after `since_ts` as history rows.
    pub fn rows_since(&self, since_ts: i64) -> Vec<HistoryRow> {
        self.points
            .iter()
            .filter(|p| p.ts >= since_ts && !p.unavailable)
            .map(HistoryRow::from_point)
            .collect()
    }
}

/// Mutable sampler state; guarded by a `std::sync::Mutex` because reads
/// (`latest`, `is_fresh`) are synchronous and locks are only held for
/// non-blocking bookkeeping.
struct Inner {
    system: Option<System>,
    networks: Option<Networks>,
    prev_net: Option<(u64, u64)>,
    prev_net_at: Option<Instant>,
    history: SampleHistory,
    latest: Option<Value>,
    last_sample_at: Option<Instant>,
    containers: Vec<Value>,
    containers_available: bool,
    containers_reason: Option<String>,
    last_containers_at: Option<Instant>,
    prev_disks: HashMap<String, procfs::DiskCounters>,
    prev_disks_at: Option<Instant>,
    disk_models: HashMap<String, String>,
    users: Option<Users>,
    users_at: Option<Instant>,
    sensors: Patient<Vec<Value>>,
    disks: Patient<DiskSpace>,
    rollups: Rollups,
    /// Finished buckets waiting for [`Monitor::save_history`].
    pending: Vec<HistoryRow>,
    os: Value,
    /// The processes, in a sampler of their own: their share of the processor
    /// is counted from their last look to this one, which may be long ago, and
    /// `system` looks at the processor in between.
    process_system: Option<System>,
    details: Details,
    /// When a snapshot was last asked for ([`Monitor::look`]).
    looked_at: Option<Instant>,
}

/// What a snapshot shows besides the totals, from its last collection.
#[derive(Debug, Clone, Default)]
struct Details {
    disks: Vec<Value>,
    disks_failure: Option<String>,
    disks_at: Option<Instant>,
    sensors: Vec<Value>,
    processes: Vec<Value>,
    process_count: usize,
    /// When the sensors and processes were read.
    at: Option<Instant>,
}

impl Inner {
    fn new(history: SampleHistory) -> Self {
        Self {
            system: None,
            networks: None,
            prev_net: None,
            prev_net_at: None,
            history,
            latest: None,
            last_sample_at: None,
            containers: Vec::new(),
            containers_available: false,
            containers_reason: None,
            last_containers_at: None,
            prev_disks: HashMap::new(),
            prev_disks_at: None,
            disk_models: HashMap::new(),
            users: None,
            users_at: None,
            sensors: {
                let mut sensors = Sensors::default();
                Patient::new("rast-sensors", move || sensors.read())
            },
            disks: Patient::new("rast-disks", read_disks),
            rollups: Rollups::default(),
            pending: Vec::new(),
            os: os_info(),
            process_system: None,
            details: Details::default(),
            looked_at: None,
        }
    }
}

/// Most finished buckets held when saving keeps failing (a day of minutes).
const MAX_PENDING_ROWS: usize = 1600;

/// Process-wide resource sampler.
pub struct Monitor {
    interval_secs: u64,
    docker: Option<Arc<DockerManager>>,
    /// The GPU panel's cache and history, filled by [`gpu::spawn`]'s task;
    /// `sample()` copies it and does no I/O.
    gpu: Arc<gpu::GpuSampler>,
    programs: programs::Programs,
    inner: Mutex<Inner>,
    /// Pages that get the live samples now ([`Viewer`]).
    viewers: Arc<AtomicUsize>,
    /// Someone came to look after a time of nobody: sample now.
    wake: tokio::sync::Notify,
}

/// Held for as long as a page gets the live samples.
#[derive(Debug)]
pub struct Viewer(Arc<AtomicUsize>);

impl Drop for Viewer {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Monitor {
    pub fn new(cfg: &Config) -> AppResult<Arc<Self>> {
        let docker = if cfg.docker_enabled {
            Some(DockerManager::new(cfg))
        } else {
            None
        };
        Ok(Arc::new(Self {
            interval_secs: cfg.monitor_interval_secs.max(1),
            docker,
            gpu: gpu::GpuSampler::new(),
            programs: programs::Programs::default(),
            inner: Mutex::new(Inner::new(SampleHistory::new(HISTORY_CAPACITY))),
            viewers: Arc::new(AtomicUsize::new(0)),
            wake: tokio::sync::Notify::new(),
        }))
    }

    pub fn interval_secs(&self) -> u64 {
        self.interval_secs
    }

    /// The GPU sampler's cache and history.
    pub fn gpu(&self) -> Arc<gpu::GpuSampler> {
        self.gpu.clone()
    }

    /// The last look at what each program uses.
    fn programs(&self) -> &programs::Programs {
        &self.programs
    }

    /// `metric=gpu` (§16.8): every GPU, or one with `device`. Administrators
    /// see the model, other accounts the vendor label.
    pub fn gpu_history(&self, device: Option<&str>, points: usize, admin: bool) -> Value {
        self.gpu.history(device, points, self.interval_secs, admin)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A poisoned monitor lock must never take the whole server down.
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// A page gets the live samples from now on, until the guard is dropped.
    pub fn view(&self) -> Viewer {
        self.viewers.fetch_add(1, Ordering::SeqCst);
        self.look();
        Viewer(self.viewers.clone())
    }

    /// Whether someone looks: a page gets the live samples, or a snapshot was
    /// asked for a moment ago.
    pub fn is_watched(&self) -> bool {
        self.viewers.load(Ordering::SeqCst) > 0
            || self
                .lock()
                .looked_at
                .is_some_and(|at| at.elapsed() < LOOKED_FOR)
    }

    /// Someone is about to read the latest snapshot. When nobody did for a
    /// while its processes, temperatures and disks are read now, and the
    /// sampler takes a whole sample (with the containers) right after.
    pub fn look(&self) {
        let mut inner = self.lock();
        inner.looked_at = Some(Instant::now());
        let old = Duration::from_secs(self.interval_secs) * FRESH_INTERVAL_MULTIPLIER;
        if inner.latest.is_none() || inner.details.at.is_some_and(|at| at.elapsed() < old) {
            return;
        }
        collect_disks(&mut inner);
        collect_details(&mut inner);
        let details = inner.details.clone();
        if let Some(latest) = inner.latest.as_mut() {
            details.put_in(latest);
        }
        drop(inner);
        self.wake.notify_one();
    }

    /// Resolves when a sample is wanted before its turn.
    pub async fn woken(&self) {
        self.wake.notified().await;
        let last = self.lock().last_sample_at;
        if let Some(rest) = last.and_then(|at| APART.checked_sub(at.elapsed())) {
            tokio::time::sleep(rest).await;
        }
    }

    /// True when the most recent sample is younger than 3 sampling intervals.
    pub fn is_fresh(&self) -> bool {
        let inner = self.lock();
        freshness(inner.last_sample_at, Instant::now(), self.interval_secs)
    }

    /// Latest snapshot, if the sampler has produced one.
    pub fn latest(&self) -> Option<Value> {
        self.lock().latest.clone()
    }

    /// Averages of the samples taken within `window` (`None` before the
    /// first usable sample).
    pub fn recent_average(&self, window: Duration) -> Option<Average> {
        let since = now_ms().saturating_sub(i64::try_from(window.as_millis()).unwrap_or(i64::MAX));
        self.lock().history.average_since(since)
    }

    /// Container samples from the latest snapshot (empty when Docker is
    /// disabled or the worker is unavailable).
    pub fn containers(&self) -> Value {
        let inner = self.lock();
        json!({
            "available": inner.containers_available,
            "reason": inner.containers_reason,
            "containers": inner.containers,
        })
    }

    /// Return the live history (the ring buffer) for one metric as a
    /// chart-friendly series.
    ///
    /// `metric` must be one of `cpu`, `mem`, `net`, `io` (`gpu` has its own
    /// [`Monitor::gpu_history`]); `points` is clamped to the
    /// ring buffer capacity.
    pub async fn history(&self, metric: &str, points: usize) -> Option<Value> {
        let points = points.clamp(1, HISTORY_CAPACITY);
        let inner = self.lock();
        let (series, retention) = match metric {
            "cpu" => (inner.history.cpu_series(points), inner.history.capacity()),
            "mem" => (inner.history.mem_series(points), inner.history.capacity()),
            "net" => (inner.history.net_series(points), inner.history.capacity()),
            "io" => (inner.history.io_series(points), inner.history.capacity()),
            _ => return None,
        };
        let available = !series.is_empty();
        Some(json!({
            "metric": metric,
            "range": "live",
            "intervalSecs": self.interval_secs,
            "retention": retention,
            "available": available,
            "points": series,
        }))
    }

    /// History over `range`: the ring buffer for `live`; the saved averages
    /// for longer ranges. The last hour joins the saved minutes (from before
    /// a restart) with the live samples, so it has no gap after a restart.
    pub async fn history_range(
        &self,
        db: &SqlitePool,
        metric: &str,
        range: Range,
        points: usize,
    ) -> AppResult<Option<Value>> {
        if !matches!(metric, "cpu" | "mem" | "net" | "io") {
            return Ok(None);
        }
        if range == Range::Live {
            return Ok(self.history(metric, points).await);
        }
        let points = points.clamp(1, MAX_HISTORY_POINTS);
        let now = now_ms();
        let since = now - range.span_secs() * 1000;
        let width = range.width_secs();
        let mut rows = store::load(db, width, since).await?;
        let mut bucket_secs = width;
        if range == Range::Hour {
            let live = {
                let inner = self.lock();
                let first = inner.history.first_ts().unwrap_or(i64::MAX);
                rows.retain(|row| row.ts + width * 1000 <= first);
                inner.history.rows_since(since)
            };
            if !live.is_empty() {
                bucket_secs = self.interval_secs as i64;
            }
            rows.extend(live);
        }
        let rows = store::downsample(&rows, points);
        let series: Vec<Value> = rows
            .iter()
            .map(|row| store::point_json(metric, row))
            .collect();
        Ok(Some(json!({
            "metric": metric,
            "range": range.as_str(),
            "intervalSecs": bucket_secs,
            "since": since,
            "available": !series.is_empty(),
            "points": series,
        })))
    }

    /// Write the finished history buckets; kept for the next try on failure.
    pub async fn save_history(&self, db: &SqlitePool) -> AppResult<()> {
        let rows = std::mem::take(&mut self.lock().pending);
        if let Err(error) = store::save(db, &rows).await {
            let mut inner = self.lock();
            let mut kept = rows;
            kept.append(&mut inner.pending);
            let overflow = kept.len().saturating_sub(MAX_PENDING_ROWS);
            kept.drain(..overflow);
            inner.pending = kept;
            return Err(error);
        }
        Ok(())
    }

    /// Sample the host once and update the ring buffer / latest snapshot: the
    /// whole of it while someone looks, or when there is none yet.
    ///
    /// Never panics: every subsystem failure is recorded in `components` and,
    /// when the host sampler itself is unusable, in `unavailable`/`reason`.
    pub async fn sample(&self) -> Value {
        let ts = now_ms();

        let watched = self.is_watched();

        // Phase 1: host metrics (synchronous, cheap). Keep the lock only while
        // mutating sampler state.
        let host = {
            let mut inner = self.lock();
            let first = inner.latest.is_none();
            collect_host(&mut inner, watched || first)
        };

        // Phase 2: container stats (may await the worker; never while holding
        // the lock). `docker stats` can take seconds while the daemon is busy, so
        // it is collected at most every CONTAINER_STATS_INTERVAL; other samples
        // reuse the last values instead of queueing more worker requests.
        let (containers, docker_ok, docker_reason) = {
            let due = {
                let inner = self.lock();
                inner
                    .last_containers_at
                    .is_none_or(|at| watched && at.elapsed() >= CONTAINER_STATS_INTERVAL)
            };
            if due {
                let result = self.collect_containers().await;
                self.lock().last_containers_at = Some(Instant::now());
                result
            } else {
                let inner = self.lock();
                (
                    inner.containers.clone(),
                    inner.containers_available,
                    inner.containers_reason.clone(),
                )
            }
        };

        // Phase 3: compose the snapshot and store it.
        let mut inner = self.lock();
        inner.containers = containers.clone();
        inner.containers_available = docker_ok;
        inner.containers_reason = docker_reason.clone();
        let mut snapshot = build_snapshot(
            &host,
            &containers,
            docker_ok,
            docker_reason,
            self.interval_secs,
            self.gpu.snapshot(),
        );
        if let Some(host_info) = snapshot.get_mut("host").and_then(Value::as_object_mut) {
            host_info.insert("os".to_string(), inner.os.clone());
        }
        inner.latest = Some(snapshot.clone());
        inner.last_sample_at = Some(Instant::now());
        let point = SamplePoint {
            ts,
            cpu_percent: host.cpu_percent,
            mem_used: host.mem_used,
            mem_total: host.mem_total,
            swap_used: host.swap_used,
            swap_total: host.swap_total,
            rx_per_sec: host.rx_per_sec,
            tx_per_sec: host.tx_per_sec,
            rx_total: host.rx_total,
            tx_total: host.tx_total,
            load_one: host.load_one.unwrap_or(0.0),
            disk_read_per_sec: host.disk_io.iter().map(|d| d.read_per_sec).sum(),
            disk_write_per_sec: host.disk_io.iter().map(|d| d.write_per_sec).sum(),
            unavailable: host.unavailable,
        };
        let finished = inner.rollups.add(&point);
        inner.pending.extend(finished);
        inner.history.push(point);
        snapshot
    }

    async fn collect_containers(&self) -> (Vec<Value>, bool, Option<String>) {
        let Some(docker) = &self.docker else {
            return (
                Vec::new(),
                false,
                Some("Docker integration is disabled".to_string()),
            );
        };
        match docker.container_stats().await {
            Ok(data) => {
                let items = data
                    .get("items")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let containers: Vec<Value> = items
                    .into_iter()
                    .take(MAX_CONTAINERS)
                    .map(|item| {
                        json!({
                            "id": item.get("id").cloned().unwrap_or(Value::Null),
                            "name": item.get("name").cloned().unwrap_or(Value::Null),
                            "cpuPercent": item.get("cpuPercent").cloned().unwrap_or(json!(0.0)),
                            "memoryBytes": item.get("memoryBytes").cloned().unwrap_or(json!(0)),
                            "memoryLimitBytes": item.get("memoryLimitBytes").cloned().unwrap_or(json!(0)),
                            "memoryPercent": item.get("memoryPercent").cloned().unwrap_or(json!(0.0)),
                            "pids": item.get("pids").cloned().unwrap_or(json!(0)),
                        })
                    })
                    .collect();
                (containers, true, None)
            }
            Err(error) => (Vec::new(), false, Some(error.to_string())),
        }
    }
}

/// Raw host metrics collected in one pass.
#[derive(Debug, Clone, Default)]
struct HostSample {
    unavailable: bool,
    reason: Option<String>,
    cpu_percent: f32,
    cpu_cores: usize,
    load_one: Option<f64>,
    load_five: Option<f64>,
    load_fifteen: Option<f64>,
    mem_used: u64,
    mem_total: u64,
    swap_used: u64,
    swap_total: u64,
    uptime_secs: Option<u64>,
    rx_per_sec: u64,
    tx_per_sec: u64,
    rx_total: u64,
    tx_total: u64,
    disks: Vec<Value>,
    failures: Vec<(String, String)>,
    cpu_model: String,
    cpu_mhz: u64,
    physical_cores: Option<usize>,
    per_core: Vec<f64>,
    mem_available: u64,
    mem_free: u64,
    meminfo: Option<procfs::MemInfo>,
    interfaces: Vec<Value>,
    disk_io: Vec<procfs::DiskIo>,
    /// What the disks call themselves, by device.
    disk_models: HashMap<String, String>,
    sensors: Vec<Value>,
    processes: Vec<Value>,
    process_count: usize,
}

fn collect_host(inner: &mut Inner, whole: bool) -> HostSample {
    let mut sample = HostSample::default();

    if inner.system.is_none() {
        match System::new_with_specifics(
            RefreshKind::nothing()
                .with_memory(MemoryRefreshKind::everything())
                .with_cpu(CpuRefreshKind::everything()),
        ) {
            Ok(system) => inner.system = Some(system),
            Err(error) => {
                sample.unavailable = true;
                sample.reason = Some(format!("cannot initialise host sampler: {error}"));
                sample.failures.push(("host".into(), error.to_string()));
                return sample;
            }
        }
    }
    if let Some(system) = inner.system.as_mut() {
        // CPU usage is a delta between refreshes; sysinfo requires a minimum
        // interval, which the monitor interval always satisfies.
        system.refresh_cpu_usage();
        system.refresh_memory_specifics(MemoryRefreshKind::everything());
        sample.cpu_percent = sanitize_percent(system.global_cpu_usage());
        sample.cpu_cores = system.cpus().len();
        if sample.cpu_cores == 0 {
            sample.cpu_cores = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1);
        }
        sample.mem_total = system.total_memory();
        sample.mem_used = system.used_memory();
        sample.swap_total = system.total_swap();
        sample.swap_used = system.used_swap();
        sample.mem_available = system.available_memory();
        sample.mem_free = system.free_memory();
        system.refresh_cpu_frequency();
        let cpus = system.cpus();
        sample.cpu_model = cpus
            .first()
            .map(|cpu| cpu.brand().trim().to_string())
            .unwrap_or_default();
        sample.cpu_mhz = cpus.iter().map(|cpu| cpu.frequency()).max().unwrap_or(0);
        sample.per_core = cpus
            .iter()
            .take(MAX_CORES)
            .map(|cpu| round1(f64::from(sanitize_percent(cpu.usage()))))
            .collect();
    }
    sample.physical_cores = System::physical_core_count().ok();
    sample.meminfo = procfs::read_meminfo();

    if whole {
        collect_details(inner);
    }
    let disks_due = |at: Instant| at.elapsed() >= DISKS_ALONE;
    if whole || inner.details.disks_at.is_none_or(disks_due) {
        collect_disks(inner);
    }
    let details = inner.details.clone();
    sample.sensors = details.sensors;
    sample.processes = details.processes;
    sample.process_count = details.process_count;
    sample.disks = details.disks;
    if let Some(failure) = details.disks_failure {
        sample.failures.push(("disks".into(), failure));
    }

    match System::load_average() {
        Ok(load) => {
            sample.load_one = Some(round2(load.one));
            sample.load_five = Some(round2(load.five));
            sample.load_fifteen = Some(round2(load.fifteen));
        }
        Err(error) => {
            sample
                .failures
                .push(("load".into(), format!("load average unavailable: {error}")));
        }
    }

    match System::uptime() {
        Ok(secs) => sample.uptime_secs = Some(secs),
        Err(error) => sample
            .failures
            .push(("uptime".into(), format!("uptime unavailable: {error}"))),
    }

    // Network throughput from cumulative counters. The first sample has no
    // previous baseline, so the rate is reported as 0.
    if inner.networks.is_none() {
        match Networks::new_with_refreshed_list() {
            Ok(networks) => inner.networks = Some(networks),
            Err(error) => sample.failures.push((
                "network".into(),
                format!("cannot read network interfaces: {error}"),
            )),
        }
    }
    if let Some(networks) = inner.networks.as_mut() {
        networks.refresh(true);
        let now = Instant::now();
        let elapsed = inner
            .prev_net_at
            .map(|previous| now.saturating_duration_since(previous))
            .unwrap_or(Duration::ZERO);
        let mut rx: u64 = 0;
        let mut tx: u64 = 0;
        let mut entries: Vec<(String, &sysinfo::NetworkData)> = networks
            .iter()
            .map(|(name, data)| (name.to_string_lossy().into_owned(), data))
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        for (name, data) in entries {
            let name = name.as_str();
            rx = rx.saturating_add(data.total_received());
            tx = tx.saturating_add(data.total_transmitted());
            if !is_listed_interface(name) || sample.interfaces.len() >= MAX_INTERFACES {
                continue;
            }
            // `received()` is what arrived since the previous refresh.
            let per_sec = |bytes: u64| rate_per_sec(0, bytes, elapsed);
            let addresses: Vec<String> = data
                .ip_networks()
                .iter()
                .map(|ip| format!("{}/{}", ip.addr, ip.prefix))
                .collect();
            sample.interfaces.push(json!({
                "name": name,
                "rxBytesPerSec": if inner.prev_net.is_some() { per_sec(data.received()) } else { 0 },
                "txBytesPerSec": if inner.prev_net.is_some() { per_sec(data.transmitted()) } else { 0 },
                "rxTotal": data.total_received(),
                "txTotal": data.total_transmitted(),
                "rxErrors": data.total_errors_on_received(),
                "txErrors": data.total_errors_on_transmitted(),
                "addresses": addresses,
            }));
        }
        sample.rx_total = rx;
        sample.tx_total = tx;
        if let Some((prev_rx, prev_tx)) = inner.prev_net {
            sample.rx_per_sec = rate_per_sec(prev_rx, rx, elapsed);
            sample.tx_per_sec = rate_per_sec(prev_tx, tx, elapsed);
        }
        inner.prev_net = Some((rx, tx));
        inner.prev_net_at = Some(now);
    }

    // Per-device disk I/O from the kernel's cumulative counters.
    if let Some(counters) = procfs::read_diskstats() {
        let now = Instant::now();
        let elapsed = inner
            .prev_disks_at
            .map(|previous| now.saturating_duration_since(previous))
            .unwrap_or(Duration::ZERO);
        sample.disk_io = procfs::disk_rates(&inner.prev_disks, &counters, elapsed);
        for (device, _) in &counters {
            if !inner.disk_models.contains_key(device) {
                let model = procfs::disk_model(device);
                inner.disk_models.insert(device.clone(), model);
            }
        }
        sample.disk_models.clone_from(&inner.disk_models);
        inner.prev_disks = counters.into_iter().collect();
        inner.prev_disks_at = Some(now);
    }

    sample
}

/// The processes and temperatures, for whoever looks.
fn collect_details(inner: &mut Inner) {
    // The account list changes rarely: re-read it every few minutes.
    if inner.users_at.is_none_or(|at| at.elapsed() >= SLOW_REFRESH) {
        inner.users_at = Some(Instant::now());
        inner.users = Users::new_with_refreshed_list().ok();
    }
    inner.details.sensors = match inner.sensors.read() {
        Some((sensors, age)) if age < SENSORS_OLD => sensors,
        _ => Vec::new(),
    };

    if inner.process_system.is_none() {
        let kind = RefreshKind::nothing().with_cpu(CpuRefreshKind::nothing().with_usage());
        inner.process_system = System::new_with_specifics(kind).ok();
    }
    if let Some(system) = inner.process_system.as_mut() {
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_user(UpdateKind::OnlyIfNotSet),
        );
        let cores = system.cpus().len().max(1);
        // The service sees only RAST's own processes. Those alone would look
        // like all there is: `programs` shows what runs instead.
        let sees_all = system.process(sysinfo::Pid::from_u32(1)).is_some();
        inner.details.process_count = if sees_all {
            system.processes().len()
        } else {
            0
        };
        inner.details.processes = if sees_all {
            top_processes(system, inner.users.as_ref(), cores)
        } else {
            Vec::new()
        };
    }
    inner.details.at = Some(Instant::now());
}

/// Each disk's space, or why it is not known.
type DiskSpace = Result<Vec<Value>, String>;

/// Each disk's space.
fn collect_disks(inner: &mut Inner) {
    let details = &mut inner.details;
    details.disks_failure = None;
    match inner.disks.read() {
        Some((Ok(disks), age)) => {
            details.disks = disks;
            if age >= DISKS_LATE {
                details.disks_failure = Some(format!(
                    "a disk has not answered for {} minutes; the space shown is from before",
                    age.as_secs() / 60
                ));
            }
        }
        Some((Err(error), _)) => {
            details.disks = Vec::new();
            details.disks_failure = Some(error);
        }
        None => details.disks_failure = Some("the disks have not answered yet".into()),
    }
    details.disks_at = Some(Instant::now());
}

fn read_disks() -> DiskSpace {
    let disks =
        Disks::new_with_refreshed_list().map_err(|error| format!("cannot read disks: {error}"))?;
    let mounts = procfs::read_mounts();
    let mut found = Vec::new();
    for disk in &disks {
        let mount = disk.mount_point().display().to_string();
        let filesystem = disk.file_system().to_string_lossy().into_owned();
        // Hide overlay/tmpfs/container-runtime internals for every
        // account (host runtime layout, not user storage).
        if is_hidden_disk(&mount, &filesystem) {
            continue;
        }
        let total = disk.total_space();
        let available = disk.available_space();
        let known = mounts.get(&mount);
        found.push((
            known.map(|m| m.device.clone()),
            json!({
                "mount": mount,
                "filesystem": filesystem,
                "name": disk.name().to_string_lossy(),
                "totalBytes": total,
                "availableBytes": available,
                "usedBytes": total.saturating_sub(available),
                "removable": disk.is_removable(),
                "readOnly": known.map_or(disk.is_read_only(), |m| m.read_only),
            }),
        ));
    }
    Ok(each_disk_once(found))
}

/// A filesystem mounted at several folders is one disk, shown at the folder
/// nearest to the root.
fn each_disk_once(found: Vec<(Option<String>, Value)>) -> Vec<Value> {
    let depth = |disk: &Value| {
        let mount = disk["mount"].as_str().unwrap_or_default();
        (
            mount.split('/').filter(|part| !part.is_empty()).count(),
            mount.len(),
        )
    };
    let mut disks: Vec<(Option<String>, Value)> = Vec::new();
    for (device, disk) in found {
        let same = disks
            .iter_mut()
            .find(|(known, _)| device.is_some() && *known == device);
        match same {
            Some((_, kept)) if depth(&disk) < depth(kept) => *kept = disk,
            Some(_) => {}
            None => disks.push((device, disk)),
        }
    }
    disks.truncate(MAX_DISKS);
    disks.into_iter().map(|(_, disk)| disk).collect()
}

impl Details {
    /// Put these in a snapshot made earlier, in place of its own.
    fn put_in(self, snapshot: &mut Value) {
        if snapshot["unavailable"] != false {
            return;
        }
        snapshot["disks"] = Value::Array(self.disks);
        snapshot["temperatures"] = Value::Array(self.sensors);
        snapshot["processes"] = Value::Array(self.processes);
        snapshot["host"]["processCount"] = json!(self.process_count);
    }
}

/// Interfaces worth listing: not the loopback, not the one-per-container
/// `veth` pairs.
pub fn is_listed_interface(name: &str) -> bool {
    name != "lo" && !name.starts_with("veth")
}

/// The temperature sensors, read one by one: one that takes long is left out
/// for a while, so that the others stay current.
#[derive(Default)]
struct Sensors {
    list: Option<Components>,
    listed_at: Option<Instant>,
    slow: HashMap<String, Instant>,
}

impl Sensors {
    fn read(&mut self) -> Vec<Value> {
        self.slow.retain(|_, at| at.elapsed() < SENSOR_REST);
        let due = |at: Instant| at.elapsed() >= SENSORS_LISTED;
        match self.list.as_mut() {
            Some(list) if !self.listed_at.is_none_or(due) => {
                for sensor in list {
                    if self.slow.contains_key(sensor.label()) {
                        continue;
                    }
                    let start = Instant::now();
                    sensor.refresh();
                    if start.elapsed() >= SENSOR_SLOW {
                        self.slow.insert(sensor.label().to_string(), Instant::now());
                    }
                }
            }
            _ => {
                self.list = Components::new_with_refreshed_list().ok();
                self.listed_at = Some(Instant::now());
            }
        }
        self.list
            .as_ref()
            .map(|list| sensor_list(list, |label| !self.slow.contains_key(label)))
            .unwrap_or_default()
    }
}

/// The temperature sensors that report a reading, warmest first.
fn sensor_list(sensors: &Components, current: impl Fn(&str) -> bool) -> Vec<Value> {
    let mut list: Vec<(String, f32, Option<f32>)> = sensors
        .iter()
        .filter(|sensor| current(sensor.label()))
        .filter_map(|sensor| {
            let celsius = sensor
                .temperature()
                .filter(|t| t.is_finite() && *t > -50.0)?;
            let critical = sensor.critical().filter(|t| t.is_finite() && *t > 0.0);
            Some((sensor.label().to_string(), celsius, critical))
        })
        .collect();
    list.sort_by(|a, b| b.1.total_cmp(&a.1));
    list.into_iter()
        .take(MAX_SENSORS)
        .map(|(label, celsius, critical)| {
            json!({
                "label": label,
                "celsius": round1(f64::from(celsius)),
                "criticalCelsius": critical.map(|c| round1(f64::from(c))),
            })
        })
        .collect()
}

/// One process for the snapshot (CPU as a share of the whole machine).
#[derive(Debug, Clone, PartialEq)]
pub struct ProcessRow {
    pub pid: u32,
    pub name: String,
    pub user: Option<String>,
    pub cpu_percent: f64,
    pub memory_bytes: u64,
}

/// The [`TOP_PROCESSES`] busiest by CPU and the [`TOP_PROCESSES`] largest by
/// memory, merged and sorted by CPU.
pub fn pick_top_processes(mut rows: Vec<ProcessRow>, count: usize) -> Vec<ProcessRow> {
    rows.sort_by(|a, b| {
        b.cpu_percent
            .total_cmp(&a.cpu_percent)
            .then(a.pid.cmp(&b.pid))
    });
    let mut chosen: Vec<ProcessRow> = rows.iter().take(count).cloned().collect();
    let mut by_memory: Vec<&ProcessRow> = rows.iter().collect();
    by_memory.sort_by(|a, b| b.memory_bytes.cmp(&a.memory_bytes).then(a.pid.cmp(&b.pid)));
    for row in by_memory.into_iter().take(count) {
        if !chosen.iter().any(|c| c.pid == row.pid) {
            chosen.push(row.clone());
        }
    }
    chosen.sort_by(|a, b| {
        b.cpu_percent
            .total_cmp(&a.cpu_percent)
            .then(b.memory_bytes.cmp(&a.memory_bytes))
    });
    chosen
}

fn top_processes(system: &System, users: Option<&Users>, cores: usize) -> Vec<Value> {
    let cores = cores.max(1) as f64;
    let rows: Vec<ProcessRow> = system
        .processes()
        .iter()
        // Threads are listed as processes on Linux; count each process once.
        .filter(|(_, process)| process.thread_kind().is_none())
        .map(|(pid, process)| ProcessRow {
            pid: pid.as_u32(),
            name: process.name().to_string_lossy().into_owned(),
            user: process
                .user_id()
                .and_then(|uid| users.and_then(|u| u.get_user_by_id(uid)))
                .map(|user| user.name().to_string()),
            cpu_percent: round1(f64::from(sanitize_percent(
                (f64::from(process.cpu_usage()) / cores) as f32,
            ))),
            memory_bytes: process.memory(),
        })
        .collect();
    pick_top_processes(rows, TOP_PROCESSES)
        .into_iter()
        .map(|row| {
            json!({
                "pid": row.pid,
                "name": row.name,
                "user": row.user,
                "cpuPercent": row.cpu_percent,
                "memoryBytes": row.memory_bytes,
            })
        })
        .collect()
}

/// Operating system, kernel and architecture, read once.
fn os_info() -> Value {
    json!({
        "name": System::long_os_version().ok(),
        "kernel": System::kernel_version().ok(),
        "arch": System::cpu_arch(),
    })
}

/// Is this mount an overlay/tmpfs/container-runtime internal that must never be
/// shown in the resource monitor, regardless of the requesting account?
///
/// These entries expose host runtime layout (Docker/containerd/k8s storage,
/// snap mounts, virtual filesystems) and are not user storage; they are also
/// I/O-noisy and mostly read-only.
pub fn is_hidden_disk(mount: &str, filesystem: &str) -> bool {
    let filesystem = filesystem.trim().to_ascii_lowercase();
    if matches!(
        filesystem.as_str(),
        "overlay"
            | "overlayfs"
            | "squashfs"
            | "tmpfs"
            | "devtmpfs"
            | "ramfs"
            | "fuse.snapfuse"
            | "fuse.lxcfs"
            | "nsfs"
            | "proc"
            | "sysfs"
            | "cgroup"
            | "cgroup2"
            | "fusectl"
            | "mqueue"
            | "debugfs"
            | "tracefs"
            | "securityfs"
            | "pstore"
            | "configfs"
            | "bpf"
            | "autofs"
            | "binfmt_misc"
    ) {
        return true;
    }
    let mount = mount.trim();
    const HIDDEN_PREFIXES: &[&str] = &[
        "/var/lib/docker",
        "/var/lib/containers",
        "/var/lib/containerd",
        "/var/lib/buildkit",
        "/var/lib/kubelet",
        "/var/lib/lxcfs",
        "/run",
        "/snap",
        "/var/snap",
        "/proc",
        "/sys",
        "/dev",
    ];
    HIDDEN_PREFIXES.iter().any(|prefix| {
        mount == *prefix
            || (mount.len() > prefix.len()
                && mount.starts_with(prefix)
                && mount.as_bytes()[prefix.len()] == b'/')
    })
}

/// What an account may see of a monitor snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorView {
    /// Administrators see the GPUs' PCI address, model and what the helper
    /// needs (`docs/BROWSER-DESIGN.md` §16.9).
    pub admin: bool,
    /// Administrators and accounts allowed to use Applications see the
    /// container inventory.
    pub containers: bool,
}

/// Remove what an account may not see from a monitor snapshot: the container
/// inventory (for accounts that are neither administrators nor allowed to
/// use Applications) and the GPUs' identity (for everyone but
/// administrators: vendor labels, no PCI address, no `needs` or `message`).
///
/// The process-wide sampler publishes one shared snapshot; the SSE handler and
/// the REST handlers call this per authenticated user so only authorized
/// accounts see host-wide container names/ids. Disks are filtered at sampling
/// time for everyone (see [`is_hidden_disk`]).
pub fn redact_for(view: &MonitorView, snapshot: &Value) -> Value {
    if view.admin && view.containers {
        return snapshot.clone();
    }
    let Some(object) = snapshot.as_object() else {
        return snapshot.clone();
    };
    let mut out = object.clone();
    if !view.admin {
        gpu::redact_snapshot(&mut out);
        redact_host_details(&mut out);
    }
    if view.containers {
        return Value::Object(out);
    }
    out.insert("containers".to_string(), Value::Array(Vec::new()));
    out.insert("containersRestricted".to_string(), Value::Bool(true));
    // The docker component detail can contain worker socket paths / daemon
    // errors; keep only the availability category for restricted accounts.
    if let Some(components) = out.get_mut("components").and_then(Value::as_array_mut) {
        for component in components.iter_mut() {
            let Some(component) = component.as_object_mut() else {
                continue;
            };
            if component.get("id").and_then(Value::as_str) != Some("docker") {
                continue;
            }
            let status = component
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            component.insert(
                "detail".to_string(),
                Value::String(match status.as_str() {
                    "ok" => "available".to_string(),
                    _ => "unavailable".to_string(),
                }),
            );
        }
    }
    Value::Object(out)
}

/// For accounts other than administrators: no process list (names, owners)
/// and no interface addresses. Counts and rates stay.
fn redact_host_details(out: &mut serde_json::Map<String, Value>) {
    if out.contains_key("processes") {
        out.insert("processes".to_string(), Value::Array(Vec::new()));
        out.insert("processesRestricted".to_string(), Value::Bool(true));
    }
    if let Some(interfaces) = out
        .get_mut("network")
        .and_then(|network| network.get_mut("interfaces"))
        .and_then(Value::as_array_mut)
    {
        for interface in interfaces.iter_mut() {
            if let Some(interface) = interface.as_object_mut() {
                interface.remove("addresses");
            }
        }
    }
}

fn build_snapshot(
    host: &HostSample,
    containers: &[Value],
    docker_ok: bool,
    docker_reason: Option<String>,
    interval_secs: u64,
    (gpus, gpu_component): (Value, Option<Value>),
) -> Value {
    let ts = now_ms();
    let mut snapshot = build_host_snapshot(
        host,
        containers,
        docker_ok,
        docker_reason,
        interval_secs,
        ts,
    );
    // `gpus` is always an array; the `gpu` component only with GPUs.
    snapshot["gpus"] = gpus;
    if let (Some(component), Some(components)) = (
        gpu_component,
        snapshot.get_mut("components").and_then(Value::as_array_mut),
    ) {
        components.push(component);
    }
    snapshot
}

fn build_host_snapshot(
    host: &HostSample,
    containers: &[Value],
    docker_ok: bool,
    docker_reason: Option<String>,
    interval_secs: u64,
    ts: i64,
) -> Value {
    if host.unavailable {
        return json!({
            "ts": ts,
            "intervalSecs": interval_secs,
            "unavailable": true,
            "reason": host.reason.clone().unwrap_or_else(|| "sampling failed".into()),
            "host": Value::Null,
            "disks": [],
            "network": Value::Null,
            "containers": [],
            "components": component_health(host, false, docker_ok, docker_reason),
        });
    }
    json!({
        "ts": ts,
        "intervalSecs": interval_secs,
        "unavailable": false,
        "reason": Value::Null,
        "host": {
            "cpuPercent": round2(host.cpu_percent as f64),
            "cpuCores": host.cpu_cores,
            "loadAvg": [
                host.load_one.unwrap_or(0.0),
                host.load_five.unwrap_or(0.0),
                host.load_fifteen.unwrap_or(0.0)
            ],
            "memoryUsed": host.mem_used,
            "memoryTotal": host.mem_total,
            "swapUsed": host.swap_used,
            "swapTotal": host.swap_total,
            "uptimeSecs": host.uptime_secs.unwrap_or(0),
            "cpuModel": host.cpu_model,
            "cpuMhz": host.cpu_mhz,
            "physicalCores": host.physical_cores,
            "cpuPerCore": host.per_core,
            "memory": memory_breakdown(host),
            "processCount": host.process_count,
        },
        "disks": host.disks,
        "diskIo": host.disk_io.iter().map(|d| json!({
            "device": d.device,
            "model": host.disk_models.get(&d.device),
            "readBytesPerSec": d.read_per_sec,
            "writeBytesPerSec": d.write_per_sec,
            "readTotal": d.read_total,
            "writeTotal": d.write_total,
            "busyPercent": d.busy_percent,
        })).collect::<Vec<_>>(),
        "network": {
            "rxBytesPerSec": host.rx_per_sec,
            "txBytesPerSec": host.tx_per_sec,
            "rxTotal": host.rx_total,
            "txTotal": host.tx_total,
            "interfaces": host.interfaces,
        },
        "temperatures": host.sensors,
        "processes": host.processes,
        "containers": containers,
        "components": component_health(host, true, docker_ok, docker_reason),
    })
}

fn component_health(
    host: &HostSample,
    host_ok: bool,
    docker_ok: bool,
    docker_reason: Option<String>,
) -> Vec<Value> {
    let failure = |id: &str| {
        host.failures
            .iter()
            .find(|(component, _)| component == id)
            .map(|(_, detail)| detail.clone())
    };
    let mut components = vec![
        json!({
            "id": "host",
            "name": "Host sampler",
            "status": if host_ok { "ok" } else { "error" },
            "detail": if host_ok { "sampling".to_string() } else { host.reason.clone().unwrap_or_else(|| "failed".into()) },
        }),
        json!({
            "id": "cpu",
            "name": "CPU",
            "status": if host_ok { "ok" } else { "error" },
            "detail": format!("{} core(s)", host.cpu_cores),
        }),
        json!({
            "id": "memory",
            "name": "Memory",
            "status": if host_ok && host.mem_total > 0 { "ok" } else if host_ok { "warning" } else { "error" },
            "detail": if host.mem_total > 0 { format!("{} / {} MiB", host.mem_used / 1_048_576, host.mem_total / 1_048_576) } else { "no memory information".into() },
        }),
        json!({
            "id": "load",
            "name": "Load average",
            "status": if failure("load").is_none() { "ok" } else { "warning" },
            "detail": failure("load").unwrap_or_else(|| "available".into()),
        }),
        json!({
            "id": "uptime",
            "name": "Uptime",
            "status": if failure("uptime").is_none() { "ok" } else { "warning" },
            "detail": failure("uptime").unwrap_or_else(|| "available".into()),
        }),
        json!({
            "id": "disks",
            "name": "Disks",
            "status": if failure("disks").is_none() { "ok" } else { "warning" },
            "detail": failure("disks").unwrap_or_else(|| format!("{} filesystem(s)", host.disks.len())),
        }),
        json!({
            "id": "network",
            "name": "Network",
            "status": if failure("network").is_none() { "ok" } else { "warning" },
            "detail": failure("network").unwrap_or_else(|| "available".into()),
        }),
    ];
    let (docker_status, docker_detail) = if docker_ok {
        ("ok".to_string(), "docker worker reachable".to_string())
    } else {
        (
            "disabled".to_string(),
            docker_reason.unwrap_or_else(|| "Docker integration is disabled".into()),
        )
    };
    components.push(json!({
        "id": "docker",
        "name": "Docker",
        "status": docker_status,
        "detail": docker_detail,
    }));
    components
}

/// How memory is split: what programs use, what the kernel uses as cache
/// (it gives it back when programs need it) and what is free. The three add
/// up to the total. `buffers`, `cached`, `shared` and `dirty` come from
/// `/proc/meminfo` where it can be read (`null` elsewhere).
fn memory_breakdown(host: &HostSample) -> Value {
    let total = host.mem_total;
    let used = host.mem_used.min(total);
    let free = host.mem_free.min(total.saturating_sub(used));
    let cache = total.saturating_sub(used).saturating_sub(free);
    let info = host.meminfo;
    json!({
        "used": used,
        "cache": cache,
        "free": free,
        "available": host.mem_available,
        "buffers": info.map(|i| i.buffers),
        "cached": info.map(|i| i.cached),
        "shared": info.map(|i| i.shared),
        "dirty": info.map(|i| i.dirty),
    })
}

/// Clamp a CPU/percent value into `0.0..=100.0` (sysinfo can briefly exceed
/// 100 on virtualised hosts). Non-finite values are saturated: NaN/negative
/// values become 0, positive infinity becomes 100, so the public snapshot can
/// never report an out-of-range percentage.
pub fn sanitize_percent(value: f32) -> f32 {
    if value.is_nan() || value < 0.0 {
        0.0
    } else if value == f32::INFINITY {
        100.0
    } else {
        value.min(100.0)
    }
}

/// Used/total as a 0..=100 percentage; 0 when the total is unknown.
pub fn percent(used: u64, total: u64) -> f64 {
    if total == 0 {
        return 0.0;
    }
    round2((used as f64 / total as f64) * 100.0)
}

/// Bytes-per-second rate between two cumulative counters, resilient against
/// counter resets and zero/negative elapsed time.
pub fn rate_per_sec(previous: u64, current: u64, elapsed: Duration) -> u64 {
    let millis = elapsed.as_millis() as u64;
    if millis == 0 || current <= previous {
        return 0;
    }
    let delta = current - previous;
    // bytes * 1000 / millis, saturating.
    delta.saturating_mul(1000) / millis
}

/// A sample is fresh while it is younger than `3 * interval_secs`.
pub fn freshness(last_sample: Option<Instant>, now: Instant, interval_secs: u64) -> bool {
    let Some(last) = last_sample else {
        return false;
    };
    let threshold = Duration::from_secs(
        interval_secs
            .max(1)
            .saturating_mul(FRESH_INTERVAL_MULTIPLIER as u64),
    );
    now.saturating_duration_since(last) < threshold
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FileConfig;

    fn point(ts: i64) -> SamplePoint {
        SamplePoint {
            ts,
            cpu_percent: ts as f32,
            mem_used: ts as u64 * 10,
            mem_total: 1000,
            swap_used: 0,
            swap_total: 0,
            rx_per_sec: ts as u64,
            tx_per_sec: ts as u64 * 2,
            rx_total: 1,
            tx_total: 2,
            load_one: 0.5,
            disk_read_per_sec: ts as u64 * 3,
            disk_write_per_sec: ts as u64 * 4,
            unavailable: false,
        }
    }

    fn test_monitor(points: &[SamplePoint]) -> Monitor {
        let mut history = SampleHistory::new(4);
        for p in points {
            history.push(p.clone());
        }
        Monitor {
            interval_secs: 5,
            docker: None,
            gpu: gpu::GpuSampler::new(),
            programs: programs::Programs::default(),
            inner: Mutex::new(Inner::new(history)),
            viewers: Arc::new(AtomicUsize::new(0)),
            wake: tokio::sync::Notify::new(),
        }
    }

    #[test]
    fn ring_buffer_is_bounded_and_keeps_the_newest() {
        let mut history = SampleHistory::new(3);
        for ts in 1..=5 {
            history.push(point(ts));
        }
        assert_eq!(history.len(), 3);
        assert_eq!(history.capacity(), 3);
        let tail = history.tail(10);
        assert_eq!(tail.len(), 3);
        assert_eq!(tail.iter().map(|p| p.ts).collect::<Vec<_>>(), vec![3, 4, 5]);
        assert_eq!(history.last().unwrap().ts, 5);
        assert_eq!(history.tail(2).len(), 2);
        // Capacity zero is promoted to one rather than panicking.
        let mut single = SampleHistory::new(0);
        single.push(point(1));
        single.push(point(2));
        assert_eq!(single.len(), 1);
        assert_eq!(single.last().unwrap().ts, 2);
    }

    #[test]
    fn averages_cover_the_window_and_skip_unusable_samples() {
        let mut history = SampleHistory::new(10);
        assert_eq!(history.average_since(0), None);
        for ts in 1..=4 {
            history.push(point(ts * 10));
        }
        let mut broken = point(50);
        broken.unavailable = true;
        history.push(broken);
        // ts 30 and 40: CPU 30 and 40, memory 300 and 400.
        let average = history.average_since(30).unwrap();
        assert_eq!(average.samples, 2);
        assert_eq!(average.cpu_percent, 35.0);
        assert_eq!(average.mem_used, 350);
        assert_eq!(average.mem_total, 1000);
        assert_eq!(history.average_since(41), None);
    }

    #[test]
    fn percent_and_rate_math() {
        assert_eq!(percent(0, 0), 0.0);
        assert_eq!(percent(50, 100), 50.0);
        assert_eq!(percent(1, 3), 33.33);
        assert_eq!(rate_per_sec(0, 0, Duration::from_secs(1)), 0);
        assert_eq!(rate_per_sec(100, 1100, Duration::from_secs(1)), 1000);
        assert_eq!(rate_per_sec(100, 1100, Duration::from_millis(500)), 2000);
        assert_eq!(
            rate_per_sec(100, 50, Duration::from_secs(1)),
            0,
            "counter reset"
        );
        assert_eq!(rate_per_sec(0, 100, Duration::ZERO), 0, "no elapsed time");
        // Saturating: huge deltas do not overflow.
        let huge = rate_per_sec(0, u64::MAX, Duration::from_millis(1));
        assert!(huge > 0);
    }

    #[test]
    fn cpu_percent_is_clamped() {
        assert_eq!(sanitize_percent(-1.0), 0.0);
        assert_eq!(sanitize_percent(f32::NAN), 0.0);
        assert_eq!(sanitize_percent(f32::NEG_INFINITY), 0.0);
        assert_eq!(sanitize_percent(f32::INFINITY), 100.0);
        assert_eq!(sanitize_percent(150.0), 100.0);
        assert_eq!(sanitize_percent(100.0), 100.0);
        assert_eq!(sanitize_percent(42.5), 42.5);
    }

    #[test]
    fn freshness_window() {
        let now = Instant::now();
        assert!(!freshness(None, now, 5));
        assert!(freshness(Some(now), now, 5));
        let old = now - Duration::from_secs(16);
        assert!(!freshness(Some(old), now, 5), "3x interval exceeded");
        let recent = now - Duration::from_secs(10);
        assert!(freshness(Some(recent), now, 5));
    }

    #[tokio::test]
    async fn history_series_are_shaped_and_bounded() {
        let monitor = test_monitor(&[point(1), point(2), point(3)]);
        let cpu = monitor.history("cpu", 2).await.unwrap();
        assert_eq!(cpu["metric"], "cpu");
        assert_eq!(cpu["points"].as_array().unwrap().len(), 2);
        assert_eq!(cpu["points"][1]["value"], 3.0);
        assert_eq!(cpu["available"], true);

        let mem = monitor.history("mem", 120).await.unwrap();
        assert_eq!(mem["points"].as_array().unwrap().len(), 3);
        assert_eq!(mem["points"][2]["usedBytes"], 30);

        let net = monitor.history("net", 3).await.unwrap();
        assert_eq!(net["points"][2]["rxBytesPerSec"], 3);
        assert_eq!(net["points"][2]["value"], 9);

        let io = monitor.history("io", 3).await.unwrap();
        assert_eq!(io["points"][2]["readBytesPerSec"], 9);
        assert_eq!(io["points"][2]["value"], 21);

        assert!(monitor.history("bogus", 10).await.is_none());
        assert!(monitor.latest().is_none());
        assert!(!monitor.is_fresh());
    }

    #[tokio::test]
    async fn long_ranges_read_the_saved_history() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::connect(&dir.path().join("t.db"), 1)
            .await
            .unwrap();
        let now = now_ms();
        // Saved minutes from before a restart, then live samples.
        let minute = |ago_min: i64, cpu: f64| HistoryRow {
            resolution: 60,
            ts: (now - ago_min * 60_000) - (now - ago_min * 60_000).rem_euclid(60_000),
            samples: 12,
            cpu_avg: cpu,
            cpu_max: cpu + 10.0,
            ..Default::default()
        };
        store::save(&db, &[minute(50, 10.0), minute(40, 20.0), minute(2, 99.0)])
            .await
            .unwrap();
        let live = |ago_ms: i64| {
            let mut p = point(1);
            p.ts = now - ago_ms;
            p.cpu_percent = 50.0;
            p
        };
        let monitor = test_monitor(&[live(150_000), live(100_000), live(50_000)]);

        let day = monitor
            .history_range(&db, "cpu", Range::Day, 100)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(day["range"], "24h");
        assert_eq!(day["intervalSecs"], 60);
        assert_eq!(day["points"].as_array().unwrap().len(), 3);
        assert_eq!(day["points"][0]["max"], 20.0);

        // The hour: saved minutes before the first live sample, then live.
        let hour = monitor
            .history_range(&db, "cpu", Range::Hour, 100)
            .await
            .unwrap()
            .unwrap();
        let values: Vec<f64> = hour["points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["value"].as_f64().unwrap())
            .collect();
        assert_eq!(values, vec![10.0, 20.0, 50.0, 50.0, 50.0]);
        assert_eq!(hour["intervalSecs"], 5);

        // Downsampled to the points asked for; unknown metrics: None.
        let two = monitor
            .history_range(&db, "cpu", Range::Hour, 2)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(two["points"].as_array().unwrap().len(), 2);
        let empty = monitor
            .history_range(&db, "mem", Range::Month, 10)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(empty["available"], false);
        assert!(monitor
            .history_range(&db, "gpu", Range::Day, 10)
            .await
            .unwrap()
            .is_none());
        let live_range = monitor
            .history_range(&db, "cpu", Range::Live, 10)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(live_range["range"], "live");
    }

    #[tokio::test]
    async fn finished_buckets_are_saved_and_kept_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::db::connect(&dir.path().join("t.db"), 1)
            .await
            .unwrap();
        let monitor = test_monitor(&[]);
        {
            let mut inner = monitor.lock();
            for ts in [0, 30_000, 60_000] {
                let finished = inner.rollups.add(&point(ts));
                inner.pending.extend(finished);
            }
            assert_eq!(inner.pending.len(), 1, "one minute closed");
        }
        monitor.save_history(&db).await.unwrap();
        assert!(monitor.lock().pending.is_empty());
        assert_eq!(store::load(&db, 60, 0).await.unwrap().len(), 1);

        // A closed database: the rows wait for the next try.
        monitor.lock().pending.push(HistoryRow {
            resolution: 60,
            ts: 120_000,
            ..Default::default()
        });
        db.close().await;
        assert!(monitor.save_history(&db).await.is_err());
        assert_eq!(monitor.lock().pending.len(), 1);
    }

    #[test]
    fn top_processes_merge_cpu_and_memory() {
        let row = |pid: u32, cpu: f64, mem: u64| ProcessRow {
            pid,
            name: format!("p{pid}"),
            user: None,
            cpu_percent: cpu,
            memory_bytes: mem,
        };
        let rows = vec![
            row(1, 50.0, 10),
            row(2, 0.0, 9_000),
            row(3, 20.0, 20),
            row(4, 0.1, 5),
            row(5, 0.0, 8_000),
        ];
        let top = pick_top_processes(rows, 2);
        let pids: Vec<u32> = top.iter().map(|r| r.pid).collect();
        // Busiest two by CPU, then the two largest by memory, sorted by CPU.
        assert_eq!(pids, vec![1, 3, 2, 5]);
        assert!(pick_top_processes(Vec::new(), 5).is_empty());
    }

    #[test]
    fn listed_interfaces_skip_loopback_and_veth() {
        assert!(!is_listed_interface("lo"));
        assert!(!is_listed_interface("veth1a2b3c"));
        assert!(is_listed_interface("eth0"));
        assert!(is_listed_interface("docker0"));
        assert!(is_listed_interface("wlp3s0"));
    }

    #[test]
    fn memory_breakdown_adds_up_to_the_total() {
        let host = HostSample {
            mem_total: 1000,
            mem_used: 400,
            mem_free: 100,
            mem_available: 600,
            meminfo: Some(procfs::MemInfo {
                buffers: 50,
                cached: 300,
                shared: 20,
                dirty: 1,
            }),
            ..Default::default()
        };
        let memory = memory_breakdown(&host);
        assert_eq!(memory["used"], 400);
        assert_eq!(memory["cache"], 500);
        assert_eq!(memory["free"], 100);
        assert_eq!(memory["buffers"], 50);
        // Odd readings (free larger than what is left) never overflow.
        let odd = HostSample {
            mem_total: 100,
            mem_used: 90,
            mem_free: 50,
            ..Default::default()
        };
        let memory = memory_breakdown(&odd);
        assert_eq!(memory["free"], 10);
        assert_eq!(memory["cache"], 0);
        assert_eq!(memory["buffers"], Value::Null);
    }

    fn test_config() -> Config {
        let mut cfg = Config::from_parts(None, FileConfig::default(), |_| None).unwrap();
        cfg.data_dir = std::env::temp_dir().join("rast-monitor-test");
        cfg.storage_dir = cfg.data_dir.join("storage");
        cfg.docker_enabled = false;
        cfg.monitor_interval_secs = 5;
        cfg
    }

    #[tokio::test]
    async fn sample_produces_a_snapshot_and_updates_history() {
        let monitor = Monitor::new(&test_config()).unwrap();
        assert!(monitor.latest().is_none());
        assert!(!monitor.is_fresh());
        let snapshot = monitor.sample().await;
        assert_eq!(snapshot["unavailable"], false);
        assert!(snapshot["host"]["cpuCores"].as_u64().unwrap() >= 1);
        assert!(snapshot["host"]["memoryTotal"].as_u64().unwrap() > 0);
        assert!(snapshot["disks"].is_array());
        assert!(snapshot["network"]["rxTotal"].as_u64().is_some());
        assert!(snapshot["network"]["interfaces"].is_array());
        assert!(snapshot["diskIo"].is_array());
        assert!(snapshot["temperatures"].is_array());
        assert!(snapshot["processes"].is_array());
        assert!(!snapshot["host"]["cpuPerCore"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(snapshot["host"]["memory"]["used"].as_u64().is_some());
        assert!(snapshot["host"]["os"].is_object());
        assert!(snapshot["components"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "docker"));
        assert!(snapshot["containers"].as_array().unwrap().is_empty());
        assert!(monitor.is_fresh());
        assert!(monitor.latest().is_some());

        // Second sample fills the network delta path without panicking.
        tokio::time::sleep(Duration::from_millis(30)).await;
        let second = monitor.sample().await;
        assert_eq!(second["unavailable"], false);
        let history = monitor.history("cpu", 10).await.unwrap();
        assert_eq!(history["points"].as_array().unwrap().len(), 2);
        // Containers unavailable without Docker: empty, with a reason.
        let containers = monitor.containers();
        assert_eq!(containers["available"], false);
        assert!(containers["containers"].as_array().unwrap().is_empty());
    }

    /// Nobody looks: a sample is the totals, and what only a page shows stays
    /// as it was. Someone comes: it is read before they see it.
    #[tokio::test]
    async fn processes_are_read_while_someone_looks() {
        let monitor = Monitor::new(&test_config()).unwrap();
        let read_at = |monitor: &Monitor| monitor.lock().details.at.unwrap();
        // The first sample is whole: there is something to show from the start.
        let first = monitor.sample().await;
        assert!(!first["processes"].as_array().unwrap().is_empty());
        assert!(first["host"]["processCount"].as_u64().unwrap() > 0);
        assert!(!monitor.is_watched());

        let before = read_at(&monitor);
        let alone = monitor.sample().await;
        assert_eq!(read_at(&monitor), before, "no process was read for nobody");
        assert_eq!(alone["processes"], first["processes"]);
        assert!(alone["host"]["memoryUsed"].as_u64().unwrap() > 0);
        assert!(monitor.history("cpu", 10).await.unwrap()["points"][1]["ts"].is_i64());

        // A page opens: whole samples for as long as it stays.
        let page = monitor.view();
        assert!(monitor.is_watched());
        monitor.sample().await;
        let seen = read_at(&monitor);
        assert!(seen > before);
        drop(page);
        // It counts as looking for a little while longer, then no more.
        assert!(monitor.is_watched());
        let past = Instant::now().checked_sub(LOOKED_FOR).unwrap();
        monitor.lock().looked_at = Some(past);
        assert!(!monitor.is_watched());
        monitor.sample().await;
        assert_eq!(read_at(&monitor), seen);
    }

    #[tokio::test]
    async fn an_old_snapshot_is_made_new_before_it_is_shown() {
        let monitor = Monitor::new(&test_config()).unwrap();
        monitor.sample().await;
        // Fresh enough: nothing is read again, and nobody is woken.
        monitor.look();
        let soon = Duration::from_millis(50);
        assert!(tokio::time::timeout(soon, monitor.woken()).await.is_err());

        // Nobody looked for a while; the processes shown then are long gone.
        let old = Instant::now()
            .checked_sub(Duration::from_secs(3600))
            .unwrap();
        {
            let mut inner = monitor.lock();
            inner.details.at = Some(old);
            let latest = inner.latest.as_mut().unwrap();
            latest["processes"] = json!([{"pid": 1, "name": "gone"}]);
            latest["host"]["processCount"] = json!(1);
        }
        monitor.look();
        let shown = monitor.latest().unwrap();
        assert!(shown["host"]["processCount"].as_u64().unwrap() >= 1);
        assert_ne!(shown["processes"][0]["name"], "gone");
        assert!(shown["temperatures"].is_array() && shown["disks"].is_array());
        // And a whole sample follows, a moment after the last one.
        tokio::time::timeout(APART * 5, monitor.woken())
            .await
            .expect("the sampler is woken");
        assert!(monitor.lock().last_sample_at.unwrap().elapsed() >= APART);
    }

    #[test]
    fn details_leave_an_unavailable_snapshot_as_it_is() {
        let mut snapshot = json!({"unavailable": true, "host": null, "disks": []});
        let before = snapshot.clone();
        Details::default().put_in(&mut snapshot);
        assert_eq!(snapshot, before);
    }

    #[test]
    fn snapshot_failure_is_reported_without_panicking() {
        let unreachable = HostSample {
            unavailable: true,
            reason: Some("cannot read /proc".into()),
            ..HostSample::default()
        };
        let snapshot = build_snapshot(
            &unreachable,
            &[],
            false,
            Some("disabled".into()),
            5,
            (json!([]), None),
        );
        assert_eq!(snapshot["gpus"], json!([]), "gpus is always an array");
        assert_eq!(snapshot["unavailable"], true);
        assert_eq!(snapshot["reason"], "cannot read /proc");
        assert!(snapshot["host"].is_null());
        assert_eq!(snapshot["disks"].as_array().unwrap().len(), 0);
        let components = snapshot["components"].as_array().unwrap();
        assert!(components
            .iter()
            .any(|c| c["id"] == "host" && c["status"] == "error"));
    }

    #[test]
    fn a_disk_is_listed_once_at_its_shortest_folder() {
        let disk = |device: &str, mount: &str| {
            let device = (!device.is_empty()).then(|| device.to_string());
            (device, json!({ "mount": mount }))
        };
        let listed = each_disk_once(vec![
            disk("259:3", "/var/lib/rast"),
            disk("252:0", "/srv/rast/shared/team"),
            disk("259:3", "/"),
            disk("259:3", "/srv/rast"),
            disk("252:0", "/mnt/hdd"),
            disk("", "/odd"),
            disk("", "/even"),
        ]);
        let mounts: Vec<&str> = listed.iter().filter_map(|d| d["mount"].as_str()).collect();
        assert_eq!(mounts, ["/", "/mnt/hdd", "/odd", "/even"]);
    }

    #[test]
    fn hidden_disks_cover_runtime_and_virtual_filesystems() {
        for (mount, filesystem) in [
            ("", "overlay"),
            ("", "overlayfs"),
            ("", "squashfs"),
            ("/run", "tmpfs"),
            ("/var/lib/docker/overlay2/abc/merged", "ext4"),
            ("/var/lib/docker", "ext4"),
            ("/run/containerd", "ext4"),
            ("/snap/core/1234", "squashfs"),
            ("/var/snap/lxd/common", "squashfs"),
            ("/proc", "proc"),
            ("/sys/fs/cgroup", "cgroup2"),
            ("/dev", "devtmpfs"),
        ] {
            assert!(
                is_hidden_disk(mount, filesystem),
                "should be hidden: {mount:?} {filesystem:?}"
            );
        }
        for (mount, filesystem) in [
            ("/", "ext4"),
            ("/srv/rast", "xfs"),
            ("/home", "btrfs"),
            ("/var/lib/rast", "ext4"),
            ("/mnt/backup", "zfs"),
        ] {
            assert!(
                !is_hidden_disk(mount, filesystem),
                "should be visible: {mount:?} {filesystem:?}"
            );
        }
    }

    fn view(admin: bool, containers: bool) -> MonitorView {
        MonitorView { admin, containers }
    }

    #[test]
    fn redact_for_hides_container_inventory_for_restricted_accounts() {
        let snapshot = json!({
            "ts": 1,
            "containers": [
                {"id": "0123456789ab", "name": "other-project-db-1"},
            ],
            "components": [
                {"id": "docker", "name": "Docker", "status": "disabled",
                 "detail": "socket /run/rast/worker.sock is missing"},
            ],
            "host": {"cpuCores": 4},
            "processes": [{"pid": 1, "name": "secret-tool", "user": "root"}],
            "network": {"interfaces": [{"name": "eth0", "rxBytesPerSec": 5,
                                        "addresses": ["192.0.2.10/24"]}]},
        });
        let restricted = redact_for(&view(false, false), &snapshot);
        assert_eq!(restricted["processes"], json!([]));
        assert_eq!(restricted["processesRestricted"], json!(true));
        assert!(restricted["network"]["interfaces"][0]
            .get("addresses")
            .is_none());
        assert_eq!(restricted["network"]["interfaces"][0]["rxBytesPerSec"], 5);
        // Applications access shows containers, not processes.
        let apps_only = redact_for(&view(false, true), &snapshot);
        assert_eq!(apps_only["processes"], json!([]));
        assert_eq!(restricted["containers"], json!([]));
        assert_eq!(restricted["containersRestricted"], json!(true));
        assert_eq!(
            restricted["components"][0]["detail"], "unavailable",
            "worker socket paths must not leak to restricted accounts"
        );
        assert_eq!(restricted["host"]["cpuCores"], 4, "host metrics stay");

        let admin = redact_for(&view(true, true), &snapshot);
        assert_eq!(admin["processes"][0]["name"], "secret-tool");
        assert_eq!(
            admin["network"]["interfaces"][0]["addresses"][0],
            "192.0.2.10/24"
        );
        assert_eq!(admin["containers"][0]["name"], "other-project-db-1");
        assert!(admin.get("containersRestricted").is_none());
        assert!(admin["components"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("/run/rast"));

        // An account that may use Applications sees containers, not GPUs'
        // identity; a snapshot without `gpus` is left as it is.
        let apps = redact_for(&view(false, true), &snapshot);
        assert_eq!(apps["containers"][0]["name"], "other-project-db-1");
        assert!(apps.get("gpus").is_none());

        // Degenerate inputs never panic.
        assert_eq!(redact_for(&view(false, false), &json!(null)), json!(null));
        assert_eq!(redact_for(&view(true, true), &json!("text")), json!("text"));
        assert_eq!(
            redact_for(&view(false, true), &json!("text")),
            json!("text")
        );
    }

    fn gpu_view(id: &str, pci: &str, vendor: gpu::Vendor, label: &str) -> gpu::GpuView {
        let mut v = gpu::GpuView::new(id.into(), pci, vendor, label.into());
        v.state = gpu::State::Awake;
        v.load_percent = Some(9.0);
        v.memory_used_bytes = Some(1 << 20);
        v.memory_total_bytes = Some(6 << 30);
        v.temperature_c = Some(52.0);
        v.needs = Some(gpu::Needs::HelperRestart);
        v.message = Some("restart rast-terminal.service to read NVIDIA and Intel load".into());
        v
    }

    #[test]
    fn the_snapshot_carries_gpus_from_the_cache() {
        let monitor = test_monitor(&[]);
        let (gpus, component) = monitor.gpu().snapshot();
        assert_eq!(gpus, json!([]));
        assert!(component.is_none());
        monitor.gpu().store(
            vec![
                gpu_view(
                    "gpu0",
                    "0000:00:02.0",
                    gpu::Vendor::Intel,
                    "UHD Graphics 630",
                ),
                gpu_view(
                    "gpu1",
                    "0000:01:00.0",
                    gpu::Vendor::Nvidia,
                    "GeForce GTX 1660 Ti",
                ),
            ],
            1,
        );
        let sample = HostSample::default();
        let snapshot = build_snapshot(&sample, &[], false, None, 5, monitor.gpu().snapshot());
        assert_eq!(snapshot["gpus"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot["gpus"][1]["label"], "GeForce GTX 1660 Ti");
        assert_eq!(snapshot["gpus"][1]["pciAddress"], "0000:01:00.0");
        assert_eq!(snapshot["gpus"][1]["loadPercent"], 9.0);
        assert_eq!(snapshot["gpus"][0]["needs"], "helper-restart");
    }

    #[test]
    fn the_gpu_component_only_with_gpus() {
        let components = |gpus: (Value, Option<Value>)| {
            build_snapshot(&HostSample::default(), &[], false, None, 5, gpus)["components"]
                .as_array()
                .unwrap()
                .clone()
        };
        let without = components((json!([]), None));
        assert!(!without.iter().any(|c| c["id"] == "gpu"));
        let sampler = gpu::GpuSampler::new();
        let mut ok = gpu_view("gpu0", "0000:03:00.0", gpu::Vendor::Amd, "Radeon RX 7600");
        ok.needs = None;
        ok.message = None;
        sampler.store(vec![ok.clone(), ok], 1);
        let with = components(sampler.snapshot());
        let gpu = with.iter().find(|c| c["id"] == "gpu").unwrap();
        assert_eq!(gpu["name"], "GPU metrics");
        assert_eq!(gpu["status"], "ok");
        assert_eq!(gpu["detail"], "2 GPUs");
        assert_eq!(with.last().unwrap()["id"], "gpu", "after the others");

        sampler.store(
            vec![gpu_view("gpu0", "0000:01:00.0", gpu::Vendor::Nvidia, "x")],
            2,
        );
        let warn = components(sampler.snapshot());
        let gpu = warn.iter().find(|c| c["id"] == "gpu").unwrap();
        assert_eq!(gpu["status"], "warning");
        assert!(gpu["detail"]
            .as_str()
            .unwrap()
            .contains("restart rast-terminal"));
    }

    #[test]
    fn redact_for_hides_gpu_identity_from_non_admins() {
        let sampler = gpu::GpuSampler::new();
        sampler.store(
            vec![
                gpu_view(
                    "gpu0",
                    "0000:00:02.0",
                    gpu::Vendor::Intel,
                    "UHD Graphics 630",
                ),
                gpu_view(
                    "gpu1",
                    "0000:01:00.0",
                    gpu::Vendor::Nvidia,
                    "GeForce GTX 1660 Ti",
                ),
                gpu_view(
                    "gpu2",
                    "0000:02:00.0",
                    gpu::Vendor::Nvidia,
                    "GeForce RTX 4090",
                ),
            ],
            1,
        );
        let snapshot = build_snapshot(
            &HostSample::default(),
            &[],
            false,
            None,
            5,
            sampler.snapshot(),
        );
        let admin = redact_for(&view(true, true), &snapshot);
        assert_eq!(admin, snapshot, "administrators see everything");

        let other = redact_for(&view(false, true), &snapshot);
        let gpus = other["gpus"].as_array().unwrap();
        assert_eq!(gpus.len(), 3);
        assert_eq!(gpus[0]["label"], "Intel GPU");
        assert_eq!(
            gpus[1]["label"], "NVIDIA GPU 1",
            "numbered when a vendor repeats"
        );
        assert_eq!(gpus[2]["label"], "NVIDIA GPU 2");
        for g in gpus {
            assert!(g.get("pciAddress").is_none(), "{g}");
            assert!(g["needs"].is_null() && g["message"].is_null(), "{g}");
            // Values stay.
            assert_eq!(g["loadPercent"], 9.0);
            assert_eq!(g["memoryTotalBytes"], 6u64 << 30);
            assert_eq!(g["state"], "awake");
            assert!(g["id"].as_str().unwrap().starts_with("gpu"));
            assert!(g["vendor"].is_string());
        }
        let text = other.to_string();
        for secret in ["0000:01:00.0", "GeForce", "UHD", "rast-terminal"] {
            assert!(!text.contains(secret), "{secret} leaked: {text}");
        }
        let component = other["components"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == "gpu")
            .unwrap();
        assert_eq!(component["detail"], "partial", "a warning reads as partial");

        // With containers hidden too, GPU redaction still applies.
        let both = redact_for(&view(false, false), &snapshot);
        assert_eq!(both["containersRestricted"], json!(true));
        assert_eq!(both["gpus"][0]["label"], "Intel GPU");
        assert!(both["gpus"][0].get("pciAddress").is_none());
    }
}
