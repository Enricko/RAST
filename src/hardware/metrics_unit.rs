//! The program of `rast-gpu-metrics.service`: `rast hardware metrics
//! --interval=N` (`docs/BROWSER-DESIGN.md` §16.5).
//!
//! It opens the PMU counters first (they need `CAP_PERFMON` while
//! `perf_event_paranoid` is above 0), then drops every capability and
//! checks that none is left, and only then loads NVML and writes the first
//! sample. Open counters keep working; new ones are refused. Every
//! interval, on the monotonic clock, it reads the Intel counters and the
//! NVIDIA GPUs (through the sleep policy of §16.4), and replaces
//! `sample.json` atomically (`sample.json.tmp`, mode 0600, `rename`).
//!
//! A counter that fails to read (the device was unbound) ends the unit
//! with exit 75, so that systemd restarts it and the counters open again.
//! Errors are logged once per change, never per tick, and never with
//! values.

use std::{
    fs, io,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use super::{
    metrics::{
        discover, DeviceSet, Engines, GpuState, MetricsSample, SampleDevices, SampleGpu, Source,
        MAX_GPUS, MESSAGE_CAP, RUN_DIR, SAMPLE_FILE, SAMPLE_FORMAT, UNIT,
    },
    nvml::{NvmlApi, NvmlMetrics, RealNvml, Session, Wanted},
    pmu::{self, GpuCounters, PerfPmu, Pmu},
    readings::{self, Rtd3, RuntimeStatus},
    watch::{self, Observation, Watch, WatchState},
};

/// `EX_TEMPFAIL`: a counter was lost; systemd restarts the unit.
pub const EXIT_LOST: i32 = 75;

// ------------------------------------------------------ where it runs

/// The command runs only inside the metrics unit: the process's cgroup
/// names it. This guards only against running it by hand; it is not a
/// security boundary, since a process can start a unit of that name itself.
pub fn in_metrics_unit() -> bool {
    fs::read_to_string("/proc/self/cgroup")
        .map(|s| s.lines().any(metrics_unit_line))
        .unwrap_or(false)
}

/// Exactly `0::/system.slice/rast-gpu-metrics.service`.
fn metrics_unit_line(line: &str) -> bool {
    line == format!("0::/system.slice/{UNIT}.service")
}

// -------------------------------------------------------- capabilities

/// Gives up the privileges the unit started with.
pub trait Privileges {
    /// Clears every capability set; an error when any is left.
    fn drop_all(&mut self) -> Result<(), String>;
}

#[repr(C)]
struct CapHeader {
    version: u32,
    pid: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

/// `_LINUX_CAPABILITY_VERSION_3`.
const CAP_VERSION_3: u32 = 0x2008_0522;
const PR_CAP_AMBIENT: libc::c_int = 47;
const PR_CAP_AMBIENT_CLEAR_ALL: libc::c_ulong = 4;

/// The real thing: `capset` to nothing, the ambient set cleared, then the
/// capability lines of the one thread read back.
///
/// `capset` and the ambient clear change only the calling thread, so the
/// drop is valid only while the process has exactly one thread. It refuses
/// (and changes nothing) when `/proc/self/task` lists any other, and checks
/// again after the drop. `rast` handles `hardware metrics` before it
/// builds a runtime, so no thread exists until NVML loads.
pub struct LinuxPrivileges;

impl Privileges for LinuxPrivileges {
    fn drop_all(&mut self) -> Result<(), String> {
        drop_all_in(Path::new("/proc/self/task"))
    }
}

/// The only thread of the process, from a `/proc/<pid>/task` folder; an
/// error when there is not exactly one.
fn only_thread(task_dir: &Path) -> Result<String, String> {
    let mut ids = fs::read_dir(task_dir)
        .map_err(|_| "the threads of the process could not be listed".to_string())?
        .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "the threads of the process could not be listed".to_string())?;
    match (ids.pop(), ids.is_empty()) {
        (Some(id), true) => Ok(id),
        _ => Err("another thread exists, so the capabilities are not dropped".to_string()),
    }
}

fn drop_all_in(task_dir: &Path) -> Result<(), String> {
    only_thread(task_dir)?;
    let header = CapHeader {
        version: CAP_VERSION_3,
        pid: 0,
    };
    let data = [CapData {
        effective: 0,
        permitted: 0,
        inheritable: 0,
    }; 2];
    // SAFETY: a version 3 header and two data structs, as capset(2) reads.
    let rc = unsafe { libc::syscall(libc::SYS_capset, &header as *const CapHeader, data.as_ptr()) };
    if rc != 0 {
        return Err("the capability sets could not be cleared".to_string());
    }
    // The ambient set may already be empty (an unprivileged unit); an
    // error here is settled by the check below.
    // SAFETY: prctl with plain integers.
    unsafe {
        libc::prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_CLEAR_ALL, 0, 0, 0);
    }
    // Still one thread, and that thread holds nothing.
    let tid = only_thread(task_dir)?;
    let status = fs::read_to_string(task_dir.join(tid).join("status"))
        .map_err(|_| "the capability sets could not be read back".to_string())?;
    if caps_are_zero(&status) {
        Ok(())
    } else {
        Err("a capability is left after the drop".to_string())
    }
}

/// `CapInh`, `CapPrm`, `CapEff` and `CapAmb` of a `/proc/<pid>/status` are
/// all zero (the bounding set stays as the unit made it). A missing line
/// counts as not zero.
pub fn caps_are_zero(status: &str) -> bool {
    ["CapInh", "CapPrm", "CapEff", "CapAmb"].iter().all(|key| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(key).and_then(|v| v.strip_prefix(':')))
            .and_then(|v| u64::from_str_radix(v.trim(), 16).ok())
            == Some(0)
    })
}

// ----------------------------------------------------------- the loop

struct IntelGpu {
    pci: String,
    pmu: String,
    /// The open counters, or why they could not be opened.
    counters: Result<GpuCounters, String>,
    /// The first reading after opening has no interval to average over.
    primed: bool,
}

struct NvidiaGpu {
    pci: String,
    watch: Watch,
}

/// The unit's state: its GPUs, its counters and its NVML session.
pub struct Collector<A: NvmlApi> {
    root: std::path::PathBuf,
    interval: u32,
    devices: SampleDevices,
    intel: Vec<IntelGpu>,
    nvidia: Vec<NvidiaGpu>,
    session: Session<A>,
}

/// A counter could not be read: the device is gone, the unit restarts.
#[derive(Debug)]
pub struct Lost(pub String);

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn counter_error(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::PermissionDenied => "the GPU counters need CAP_PERFMON".to_string(),
        io::ErrorKind::NotFound => "the GPU offers no engine counters".to_string(),
        _ => "the GPU counters could not be opened".to_string(),
    }
}

/// Finds the GPUs, opens the PMU counters, drops every capability and then
/// returns the collector; NVML is not loaded until it samples. `Err` ends
/// the unit (the capabilities could not be dropped).
pub fn start<A: NvmlApi, P: Privileges>(
    root: &Path,
    interval: u32,
    pmu: &dyn Pmu,
    privileges: &mut P,
    nvml: A,
    now: Instant,
) -> Result<Collector<A>, String> {
    let set: DeviceSet = discover(root, &|node| {
        root.join(node.trim_start_matches('/')).exists()
    });
    let pmus = pmu::discover(root);
    let mut intel = Vec::new();
    for (name, pci) in set.pmus.iter().zip(&set.pmu_gpus) {
        let counters = match pmus.iter().find(|p| &p.name == name) {
            Some(device) => GpuCounters::open(pmu, device, now).map_err(|e| counter_error(&e)),
            None => Err("the GPU offers no engine counters".to_string()),
        };
        intel.push(IntelGpu {
            pci: pci.clone(),
            pmu: name.clone(),
            counters,
            primed: false,
        });
    }
    // Everything privileged is open: give it all up before NVML loads.
    privileges.drop_all()?;
    let nvidia = set
        .nvidia_gpus
        .iter()
        .map(|pci| NvidiaGpu {
            pci: pci.clone(),
            watch: Watch::new(),
        })
        .collect();
    Ok(Collector {
        root: root.to_path_buf(),
        interval,
        devices: SampleDevices {
            nvidia: {
                let mut nodes = set.nvidia_nodes.clone();
                nodes.sort();
                nodes
            },
            pmus: {
                let mut pmus = set.pmus.clone();
                pmus.sort();
                pmus
            },
        },
        intel,
        nvidia,
        session: Session::new(nvml),
    })
}

impl<A: NvmlApi> Collector<A> {
    /// Nothing to sample.
    pub fn is_empty(&self) -> bool {
        self.intel.is_empty() && self.nvidia.is_empty()
    }

    /// One pass at `now` (monotonic) for the sample stamped `wall_ms`.
    pub fn tick(&mut self, now: Instant, wall_ms: u64) -> Result<MetricsSample, Lost> {
        let mut gpus = Vec::new();
        for g in &mut self.intel {
            gpus.push(Self::intel(&self.root, g, now)?);
        }
        gpus.extend(self.nvidia(now));
        gpus.truncate(MAX_GPUS);
        Ok(MetricsSample {
            format: SAMPLE_FORMAT,
            ts: wall_ms,
            interval_secs: self.interval,
            devices: self.devices.clone(),
            gpus,
        })
    }

    fn intel(root: &Path, gpu: &mut IntelGpu, now: Instant) -> Result<SampleGpu, Lost> {
        let mut out = SampleGpu::empty(&gpu.pci, Source::Pmu, GpuState::Awake);
        let counters = match &mut gpu.counters {
            Ok(counters) => counters,
            Err(message) => {
                out.state = GpuState::Unavailable;
                out.error = Some(message.clone());
                return Ok(out);
            }
        };
        // Reading the counters takes no runtime-PM reference, so it
        // happens every tick, and keeps the deltas right.
        let loads = if gpu.primed {
            Some(
                counters
                    .sample(now)
                    .map_err(|e| Lost(format!("{}: {}", gpu.pmu, counter_error(&e))))?,
            )
        } else {
            gpu.primed = true;
            None
        };
        if readings::runtime_pm(root, &gpu.pci).suspended() {
            out.state = GpuState::Asleep;
            return Ok(out);
        }
        if let Some(l) = loads {
            out.load_percent = l.gpu_percent().map(round1);
            out.encoder_percent = l.video.map(round1);
            out.engines = Some(Engines {
                render: l.render.map(round1),
                video: l.video.map(round1),
                video_enhance: l.video_enhance.map(round1),
                copy: l.copy.map(round1),
            });
        }
        Ok(out)
    }

    fn nvidia(&mut self, now: Instant) -> Vec<SampleGpu> {
        let root = self.root.clone();
        // What the policy says about each GPU this tick.
        struct Plan {
            index: usize,
            read: bool,
            state: WatchState,
            coarse: bool,
            active: bool,
        }
        let mut plans = Vec::new();
        for (index, g) in self.nvidia.iter_mut().enumerate() {
            let pm = readings::runtime_pm(&root, &g.pci);
            let rtd3 = readings::nvidia_rtd3(&root, &g.pci);
            let tick = g.watch.tick(now, Observation::from_power(pm, rtd3));
            plans.push(Plan {
                index,
                read: tick.read,
                state: tick.state,
                coarse: rtd3 == Some(Rtd3::Coarse),
                // No status file: nothing says it sleeps.
                active: pm.status == Some(RuntimeStatus::Active) || pm.status.is_none(),
            });
        }
        let wanted: Vec<Wanted> = plans
            .iter()
            .filter(|p| p.read)
            .map(|p| Wanted {
                pci_address: self.nvidia[p.index].pci.clone(),
                active: p.active,
            })
            .collect();
        let reading = if wanted.is_empty() {
            Ok(Vec::new())
        } else {
            self.session.sample(&wanted)
        };
        let mut out = Vec::new();
        let mut all_rest = true;
        let any_coarse = plans.iter().any(|p| p.coarse);
        for p in &plans {
            let pci = self.nvidia[p.index].pci.clone();
            let mut gpu = SampleGpu::empty(&pci, Source::Nvml, GpuState::Idle);
            match p.state {
                WatchState::Asleep => gpu.state = GpuState::Asleep,
                WatchState::Resting if !p.read => {}
                _ => {
                    all_rest = false;
                    if !p.read {
                        out.push(gpu);
                        continue;
                    }
                    match &reading {
                        Err(message) => {
                            gpu.state = GpuState::Unavailable;
                            gpu.error = Some(message.chars().take(MESSAGE_CAP).collect());
                        }
                        Ok(results) => match results.iter().find(|(addr, _)| *addr == pci) {
                            // Left out: not active while NVML was closed.
                            None => {}
                            Some((_, metrics)) => {
                                self.apply(&mut gpu, metrics, p.index, now);
                            }
                        },
                    }
                }
            }
            out.push(gpu);
        }
        if any_coarse && all_rest {
            // Coarse-grained RTD3: an open client may keep the GPU awake.
            self.session.rest(true);
        }
        out
    }

    /// Fills `gpu` from one NVML reading and tells the policy about it.
    fn apply(&mut self, gpu: &mut SampleGpu, m: &NvmlMetrics, index: usize, now: Instant) {
        if let Some(lost) = &m.unavailable {
            gpu.state = GpuState::Unavailable;
            gpu.error = Some(lost.chars().take(MESSAGE_CAP).collect());
            return;
        }
        gpu.load_percent = m.load_percent;
        gpu.encoder_percent = m.encoder_percent;
        gpu.decoder_percent = m.decoder_percent;
        gpu.memory_used_bytes = m.memory_used_bytes.map(|b| b.min(1 << 50));
        gpu.memory_total_bytes = m.memory_total_bytes.map(|b| b.min(1 << 50));
        gpu.temperature_c = m.temperature_c.map(|t| t.clamp(-40.0, 150.0));
        gpu.power_watts = m.power_watts.map(|w| w.clamp(0.0, 2000.0));
        gpu.clock_mhz = m.clock_mhz.map(|c| c.min(10_000));
        gpu.error = m.error.as_ref().map(|e| {
            e.chars()
                .filter(|c| !c.is_control())
                .take(MESSAGE_CAP)
                .collect()
        });
        let video = match (m.encoder_percent, m.decoder_percent) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        };
        let watch = &mut self.nvidia[index].watch;
        watch.record(now, watch::is_idle(m.load_percent, video));
        gpu.state = if watch.state() == WatchState::Resting {
            GpuState::Idle
        } else {
            GpuState::Awake
        };
    }
}

// ------------------------------------------------------ the sample file

/// Writes `sample.json.tmp` (0600) in `dir` and renames it over
/// `sample.json`, so a reader sees the old file or the new one.
pub fn write_sample(dir: &Path, sample: &MetricsSample) -> io::Result<()> {
    let bytes = serde_json::to_vec(sample).map_err(io::Error::other)?;
    let tmp = dir.join(format!("{SAMPLE_FILE}.tmp"));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    let written = file.write_all(&bytes).and_then(|_| file.flush());
    drop(file);
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, dir.join(SAMPLE_FILE)).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Logs a message once per change.
#[derive(Default)]
struct Once(Option<String>);

impl Once {
    fn say(&mut self, message: Option<String>) {
        if self.0 != message {
            if let Some(m) = &message {
                eprintln!("{m}");
            }
            self.0 = message;
        }
    }
}

/// `rast hardware metrics --interval=N`; the process's exit code.
pub fn run(interval: u32) -> i32 {
    let root = Path::new("/");
    let dir = Path::new(RUN_DIR);
    let began = Instant::now();
    let mut collector = match start(
        root,
        interval,
        &PerfPmu,
        &mut LinuxPrivileges,
        RealNvml::new(),
        began,
    ) {
        Ok(collector) => collector,
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    if collector.is_empty() {
        eprintln!("there is no GPU to sample here");
        return 0;
    }
    let step = Duration::from_secs(u64::from(interval));
    let mut once = Once::default();
    let mut round = 0u32;
    loop {
        let now = Instant::now();
        match collector.tick(now, wall_ms()) {
            Ok(sample) => {
                let result = write_sample(dir, &sample);
                // The kind of failure, never the sample.
                once.say(result.err().map(|e| format!("sample.json: {:?}", e.kind())));
            }
            Err(Lost(message)) => {
                eprintln!("{message}");
                return EXIT_LOST;
            }
        }
        round = round.wrapping_add(1);
        let next = began + step * round;
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
        } else {
            // Behind (a suspended machine): start over from now.
            round = 0;
            std::thread::sleep(step);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, os::unix::fs::PermissionsExt, rc::Rc};

    use super::*;
    use crate::hardware::{
        nvml::{DeviceId, MemoryInfo, NvmlFault, Query},
        pmu::Counter,
        tests::copy_root,
    };

    type Log = Rc<RefCell<Vec<String>>>;

    struct FakeCounter {
        values: Vec<u64>,
        next: usize,
        fail_from: Option<usize>,
    }

    impl Counter for FakeCounter {
        fn read(&mut self) -> io::Result<u64> {
            if self.fail_from.is_some_and(|f| self.next >= f) {
                return Err(io::Error::from_raw_os_error(libc::ENODEV));
            }
            let v = self.values[self.next.min(self.values.len() - 1)];
            self.next += 1;
            Ok(v)
        }
    }

    /// Every open succeeds; counters count `step` per read; `fail_from` is
    /// the read number at which they report ENODEV.
    struct FakePmu {
        log: Log,
        step: u64,
        fail_from: Option<usize>,
        deny: bool,
    }

    impl Pmu for FakePmu {
        fn open(&self, _type: u32, config: u64, _cpu: i32) -> io::Result<Box<dyn Counter>> {
            self.log.borrow_mut().push(format!("open {config:#x}"));
            if self.deny {
                return Err(io::Error::from_raw_os_error(libc::EPERM));
            }
            Ok(Box::new(FakeCounter {
                values: (0..100).map(|i| i * self.step).collect(),
                next: 0,
                fail_from: self.fail_from,
            }))
        }
    }

    struct FakePrivileges {
        log: Log,
        fail: bool,
    }

    impl Privileges for FakePrivileges {
        fn drop_all(&mut self) -> Result<(), String> {
            self.log.borrow_mut().push("drop".into());
            if self.fail {
                Err("a capability is left after the drop".into())
            } else {
                Ok(())
            }
        }
    }

    /// An NVML that logs `init` and the handle lookups, and answers 4 %.
    struct FakeNvml {
        log: Log,
        load: u32,
    }

    impl NvmlApi for FakeNvml {
        fn init(&mut self) -> Query<()> {
            self.log.borrow_mut().push("nvml init".into());
            Ok(())
        }
        fn handle_by_bus_id(&mut self, bus_id: &str) -> Query<DeviceId> {
            self.log.borrow_mut().push(format!("handle {bus_id}"));
            Ok(0)
        }
        fn utilization(&mut self, _: DeviceId) -> Query<u32> {
            Ok(self.load)
        }
        fn encoder_utilization(&mut self, _: DeviceId) -> Query<u32> {
            Ok(0)
        }
        fn decoder_utilization(&mut self, _: DeviceId) -> Query<u32> {
            Ok(0)
        }
        fn memory_v2(&mut self, _: DeviceId) -> Query<MemoryInfo> {
            Ok(MemoryInfo {
                total: 6 << 30,
                used: 1 << 30,
            })
        }
        fn memory_v1(&mut self, _: DeviceId) -> Query<MemoryInfo> {
            Err(NvmlFault::Missing)
        }
        fn temperature(&mut self, _: DeviceId) -> Query<i32> {
            Ok(47)
        }
        fn temperature_v(&mut self, _: DeviceId) -> Query<i32> {
            Err(NvmlFault::Missing)
        }
        fn power_milliwatts(&mut self, _: DeviceId) -> Query<u32> {
            Ok(17_370)
        }
        fn graphics_clock_mhz(&mut self, _: DeviceId) -> Query<u32> {
            Ok(1455)
        }
        fn encoder_sessions(&mut self, _: DeviceId) -> Query<u32> {
            Ok(0)
        }
        fn shutdown(&mut self) {
            self.log.borrow_mut().push("nvml shutdown".into());
        }
        fn describe(&self, code: i32) -> String {
            format!("NVML error {code}")
        }
    }

    fn after(base: Instant, secs: u64) -> Instant {
        base + Duration::from_secs(secs)
    }

    /// A root whose NVIDIA GPU reads `status` and whose nodes exist.
    fn nvidia_root(status: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let (dir, root) = copy_root("nvidia");
        let power = root.join("sys/bus/pci/devices/0000:01:00.0/power");
        fs::create_dir_all(&power).ok();
        fs::write(power.join("runtime_status"), format!("{status}\n")).unwrap();
        fs::write(power.join("control"), "auto\n").unwrap();
        (dir, root)
    }

    fn set_status(root: &Path, status: &str) {
        fs::write(
            root.join("sys/bus/pci/devices/0000:01:00.0/power/runtime_status"),
            format!("{status}\n"),
        )
        .unwrap();
    }

    #[test]
    fn the_sample_is_written_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let sample = |ts| MetricsSample {
            format: SAMPLE_FORMAT,
            ts,
            interval_secs: 5,
            devices: SampleDevices::default(),
            gpus: vec![SampleGpu::empty(
                "0000:01:00.0",
                Source::Nvml,
                GpuState::Asleep,
            )],
        };
        write_sample(dir.path(), &sample(1)).unwrap();
        let path = dir.path().join(SAMPLE_FILE);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let read =
            |p: &Path| -> MetricsSample { serde_json::from_slice(&fs::read(p).unwrap()).unwrap() };
        assert_eq!(read(&path).ts, 1);
        // The second write replaces the file whole and leaves no temp file.
        write_sample(dir.path(), &sample(2)).unwrap();
        assert_eq!(read(&path).ts, 2);
        let names: Vec<String> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [SAMPLE_FILE]);
        // A reader holding the old file keeps a whole sample: rename swaps
        // the inode instead of writing into it.
        let old = fs::File::open(&path).unwrap();
        write_sample(dir.path(), &sample(3)).unwrap();
        let held: MetricsSample = serde_json::from_reader(old).unwrap();
        assert_eq!(held.ts, 2);
        // A stale temp file with another mode does not leak its mode.
        fs::write(dir.path().join("sample.json.tmp"), b"junk").unwrap();
        fs::set_permissions(
            dir.path().join("sample.json.tmp"),
            fs::Permissions::from_mode(0o666),
        )
        .unwrap();
        write_sample(dir.path(), &sample(4)).unwrap();
        assert_eq!(read(&path).ts, 4);
        // A missing folder is an error, not a panic.
        assert!(write_sample(&dir.path().join("gone"), &sample(5)).is_err());
    }

    #[test]
    fn capabilities_are_dropped_before_nvml_loads() {
        let (_dir, root) = nvidia_root("active");
        let log: Log = Rc::default();
        let base = Instant::now();
        let mut collector = start(
            &root,
            5,
            &FakePmu {
                log: log.clone(),
                step: 1_000_000,
                fail_from: None,
                deny: false,
            },
            &mut FakePrivileges {
                log: log.clone(),
                fail: false,
            },
            FakeNvml {
                log: log.clone(),
                load: 4,
            },
            base,
        )
        .unwrap();
        // The PMU is open and the capabilities are gone; NVML is untouched.
        {
            let log = log.borrow();
            let drop_at = log.iter().position(|l| l == "drop").unwrap();
            assert!(log[..drop_at].iter().any(|l| l.starts_with("open ")));
            assert!(log[drop_at + 1..].iter().all(|l| !l.starts_with("open ")));
            assert!(!log.iter().any(|l| l.starts_with("nvml")), "{log:?}");
        }
        let sample = collector.tick(base, BASE).unwrap();
        {
            let log = log.borrow();
            let drop_at = log.iter().position(|l| l == "drop").unwrap();
            let init_at = log.iter().position(|l| l == "nvml init").unwrap();
            assert!(drop_at < init_at, "{log:?}");
        }
        let nvidia = sample
            .gpus
            .iter()
            .find(|g| g.pci_address == "0000:01:00.0")
            .unwrap();
        assert_eq!(nvidia.source, Source::Nvml);
        assert_eq!(nvidia.state, GpuState::Awake);
        assert_eq!(nvidia.load_percent, Some(4.0));
        assert_eq!(nvidia.memory_total_bytes, Some(6 << 30));
        assert_eq!(nvidia.temperature_c, Some(47.0));
        assert_eq!(nvidia.power_watts, Some(17.37));
        assert_eq!(nvidia.clock_mhz, Some(1455));
        // The sample passes the bounds the helper checks.
        sample
            .check(&["0000:01:00.0".to_string(), "0000:00:02.0".to_string()])
            .unwrap();

        // A drop that fails ends the unit before any sample.
        let log2: Log = Rc::default();
        let failed = start(
            &root,
            5,
            &FakePmu {
                log: log2.clone(),
                step: 1,
                fail_from: None,
                deny: false,
            },
            &mut FakePrivileges {
                log: log2.clone(),
                fail: true,
            },
            FakeNvml {
                log: log2.clone(),
                load: 4,
            },
            base,
        );
        assert!(failed.is_err());
        assert!(!log2.borrow().iter().any(|l| l.starts_with("nvml")));
    }

    const BASE: u64 = 1_796_529_600_000;

    #[test]
    fn intel_loads_come_from_counter_deltas() {
        let (_dir, root) = copy_root("intel-igpu");
        let log: Log = Rc::default();
        let base = Instant::now();
        // 1 s of busy time per 5 s read: 20 %.
        let mut c = start(
            &root,
            5,
            &FakePmu {
                log: log.clone(),
                step: 1_000_000_000,
                fail_from: None,
                deny: false,
            },
            &mut FakePrivileges {
                log: log.clone(),
                fail: false,
            },
            FakeNvml {
                log: log.clone(),
                load: 0,
            },
            base,
        )
        .unwrap();
        assert!(!c.is_empty());
        let first = c.tick(base, BASE).unwrap();
        assert_eq!(first.gpus[0].state, GpuState::Awake);
        assert_eq!(first.gpus[0].load_percent, None, "no interval yet");
        let second = c.tick(after(base, 5), BASE + 5000).unwrap();
        let gpu = &second.gpus[0];
        assert_eq!(gpu.source, Source::Pmu);
        assert_eq!(gpu.load_percent, Some(20.0));
        assert_eq!(gpu.encoder_percent, Some(20.0));
        let engines = gpu.engines.as_ref().unwrap();
        assert_eq!(engines.video_enhance, Some(20.0));
        assert!(second.devices.nvidia.is_empty());
        assert_eq!(second.devices.pmus, ["i915"]);
        assert_eq!(second.ts, BASE + 5000);
        // Without CAP_PERFMON the GPU says so and the unit goes on.
        let mut c = start(
            &root,
            5,
            &FakePmu {
                log: log.clone(),
                step: 1,
                fail_from: None,
                deny: true,
            },
            &mut FakePrivileges {
                log: log.clone(),
                fail: false,
            },
            FakeNvml { log, load: 0 },
            base,
        )
        .unwrap();
        let s = c.tick(base, BASE).unwrap();
        assert_eq!(s.gpus[0].state, GpuState::Unavailable);
        assert_eq!(
            s.gpus[0].error.as_deref(),
            Some("the GPU counters need CAP_PERFMON")
        );
    }

    #[test]
    fn a_lost_counter_exits_for_a_restart() {
        let (_dir, root) = copy_root("intel-igpu");
        let log: Log = Rc::default();
        let base = Instant::now();
        let mut c = start(
            &root,
            5,
            // The read at open works, then ENODEV.
            &FakePmu {
                log: log.clone(),
                step: 1,
                fail_from: Some(1),
                deny: false,
            },
            &mut FakePrivileges {
                log: log.clone(),
                fail: false,
            },
            FakeNvml { log, load: 0 },
            base,
        )
        .unwrap();
        assert!(c.tick(base, BASE).is_ok());
        let lost = c
            .tick(after(base, 5), BASE + 5000)
            .expect_err("a counter that reads ENODEV ends the run");
        assert!(lost.0.starts_with("i915:"), "{}", lost.0);
        assert_eq!(EXIT_LOST, 75);
    }

    #[test]
    fn a_sleeping_nvidia_gpu_is_not_asked() {
        let (_dir, root) = nvidia_root("suspended");
        let log: Log = Rc::default();
        let base = Instant::now();
        let mut c = start(
            &root,
            5,
            &FakePmu {
                log: log.clone(),
                step: 1,
                fail_from: None,
                deny: false,
            },
            &mut FakePrivileges {
                log: log.clone(),
                fail: false,
            },
            FakeNvml {
                log: log.clone(),
                load: 0,
            },
            base,
        )
        .unwrap();
        let sample = c.tick(base, BASE).unwrap();
        let gpu = sample
            .gpus
            .iter()
            .find(|g| g.pci_address == "0000:01:00.0")
            .unwrap();
        assert_eq!(gpu.state, GpuState::Asleep);
        assert_eq!(gpu.load_percent, None);
        assert!(
            !log.borrow()
                .iter()
                .any(|l| l.starts_with("nvml") || l.starts_with("handle")),
            "NVML was not touched: {:?}",
            log.borrow()
        );

        // Woken by someone else: read at once. Two idle reads, then a rest
        // that shows `idle` and does not ask NVML.
        set_status(&root, "active");
        let s = c.tick(after(base, 5), BASE + 5000).unwrap();
        assert_eq!(s.gpus[1].state, GpuState::Awake);
        let s = c.tick(after(base, 10), BASE + 10_000).unwrap();
        assert_eq!(
            s.gpus[1].state,
            GpuState::Idle,
            "two idle reads start a rest"
        );
        assert_eq!(
            s.gpus[1].load_percent,
            Some(0.0),
            "this tick's reading is kept"
        );
        let handles = log
            .borrow()
            .iter()
            .filter(|l| l.starts_with("handle"))
            .count();
        let s = c.tick(after(base, 15), BASE + 15_000).unwrap();
        assert_eq!(s.gpus[1].state, GpuState::Idle);
        assert_eq!(s.gpus[1].load_percent, None, "resting: not read");
        let s = c.tick(after(base, 20), BASE + 20_000).unwrap();
        assert_eq!(s.gpus[1].load_percent, None);
        assert_eq!(
            log.borrow()
                .iter()
                .filter(|l| l.starts_with("handle"))
                .count(),
            handles
        );
        // Asleep again.
        set_status(&root, "suspended");
        let s = c.tick(after(base, 25), BASE + 25_000).unwrap();
        assert_eq!(s.gpus[1].state, GpuState::Asleep);
    }

    #[test]
    fn nvml_missing_makes_every_nvidia_gpu_unavailable() {
        let (_dir, root) = nvidia_root("active");
        let base = Instant::now();
        let mut c = start(
            &root,
            5,
            &FakePmu {
                log: Rc::default(),
                step: 1,
                fail_from: None,
                deny: false,
            },
            &mut FakePrivileges {
                log: Rc::default(),
                fail: false,
            },
            crate::hardware::nvml::RealNvml::with_library(c"libnvidia-ml-not-here.so.9"),
            base,
        )
        .unwrap();
        let s = c.tick(base, BASE).unwrap();
        let gpu = &s.gpus[1];
        assert_eq!(gpu.state, GpuState::Unavailable);
        assert_eq!(
            gpu.error.as_deref(),
            Some("libnvidia-ml.so.1 is not installed")
        );
    }

    #[test]
    fn only_inside_the_metrics_unit() {
        assert!(metrics_unit_line(
            "0::/system.slice/rast-gpu-metrics.service"
        ));
        for bad in [
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/rast-gpu-metrics.service",
            "0::/system.slice/rast-gpu-metrics.service/extra",
            "0::/system.slice/x/rast-gpu-metrics.service",
            "0::/system.slice/rast-gpu-metrics-livetest-1.service",
            "0::/system.slice/rast-gpu-metrics.scope",
            "0::/system.slice/rast-hwprobe-1-01.service",
            "1::/system.slice/rast-gpu-metrics.service",
            "0::/rast-gpu-metrics.service",
            "",
        ] {
            assert!(!metrics_unit_line(bad), "{bad}");
        }
        // This test process is not in it.
        assert!(!in_metrics_unit());
    }

    #[test]
    fn the_capability_check_reads_every_set() {
        let zero = "Name:\tx\nCapInh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapBnd:\t0000000000800000\nCapAmb:\t0000000000000000\n";
        assert!(caps_are_zero(zero), "the bounding set is not checked");
        for (set, value) in [
            ("CapEff", "0000000000800000"),
            ("CapPrm", "0000000000800000"),
            ("CapInh", "0000000000000001"),
            ("CapAmb", "0000000000800000"),
        ] {
            let text = zero
                .lines()
                .map(|l| {
                    if l.starts_with(set) {
                        format!("{set}:\t{value}")
                    } else {
                        l.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            assert!(!caps_are_zero(&text), "{set}");
        }
        assert!(!caps_are_zero("Name:\tx\n"), "missing lines are not zero");
        assert!(!caps_are_zero("CapEff:\tzz\n"));
    }

    fn task_fixture(name: &str, tids: &[&str], caps: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rast-task-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for tid in tids {
            fs::create_dir_all(dir.join(tid)).unwrap();
            fs::write(dir.join(tid).join("status"), caps).unwrap();
        }
        dir
    }

    const ZERO_CAPS: &str = "CapInh:\t0000000000000000\nCapPrm:\t0000000000000000\nCapEff:\t0000000000000000\nCapAmb:\t0000000000000000\n";

    #[test]
    fn drop_works_for_one_thread_with_nothing_left() {
        // A process that holds nothing: capset to nothing changes nothing.
        let own = fs::read_to_string("/proc/self/status").unwrap();
        if !caps_are_zero(&own) {
            return;
        }
        let dir = task_fixture("one", &["4242"], ZERO_CAPS);
        assert!(drop_all_in(&dir).is_ok());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn drop_fails_when_the_thread_keeps_a_capability() {
        let own = fs::read_to_string("/proc/self/status").unwrap();
        if !caps_are_zero(&own) {
            return;
        }
        let left = ZERO_CAPS.replace("CapEff:\t0000000000000000", "CapEff:\t0000000000800000");
        let dir = task_fixture("left", &["4242"], &left);
        assert!(drop_all_in(&dir).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn drop_refuses_a_second_thread() {
        let (stop, wait) = std::sync::mpsc::channel::<()>();
        let (up, alive) = std::sync::mpsc::channel::<()>();
        let second = std::thread::spawn(move || {
            up.send(()).unwrap();
            let _ = wait.recv();
        });
        alive.recv().unwrap();
        // The real task folder lists this thread and the other one.
        let error = LinuxPrivileges.drop_all().unwrap_err();
        assert!(error.contains("another thread"), "{error}");
        // A fixture with two threads is refused the same way.
        let dir = task_fixture("two", &["1", "2"], ZERO_CAPS);
        assert!(drop_all_in(&dir).is_err());
        let _ = fs::remove_dir_all(dir);
        stop.send(()).unwrap();
        second.join().unwrap();
    }

    #[test]
    fn once_logs_changes_only() {
        let mut once = Once::default();
        once.say(Some("a".into()));
        assert_eq!(once.0.as_deref(), Some("a"));
        once.say(None);
        assert_eq!(once.0, None);
    }
}
