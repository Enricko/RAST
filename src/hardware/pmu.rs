//! Intel engine load from the i915 and xe PMUs (`docs/BROWSER-DESIGN.md`
//! §16.3): counting events on the GPU's own PMU through `perf_event_open`,
//! read as deltas. `intel_gpu_top` is not used.
//!
//! Discovery reads `sys/bus/event_source/devices/` under a root path. The
//! counters sit behind the `Pmu` trait, so tests run without perf; the real
//! `PerfPmu` goes through `libc::syscall`. Opening needs `CAP_PERFMON` when
//! `perf_event_paranoid` is above 0, so this runs only in the metrics unit,
//! which opens its counters first and then drops every capability.
//!
//! A counter that fails to read (`ENODEV`: the device was unbound) is an
//! error for the caller, which ends the unit so that systemd restarts it.

use std::{
    collections::HashMap,
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    path::Path,
    time::Instant,
};

use super::{
    detect::{read_text, READ_CAP},
    gpu::is_pci_address,
};

/// At most this many counters per GPU.
pub const MAX_COUNTERS: usize = 32;
/// xe engine instances tried per class (0 up to this, excluded).
const XE_INSTANCES: u64 = 8;
/// `sizeof(struct perf_event_attr)` of `PERF_ATTR_SIZE_VER0`.
pub const PERF_ATTR_SIZE_VER0: u32 = 64;
const PERF_FLAG_FD_CLOEXEC: libc::c_ulong = 1 << 3;
/// The integrated i915 GPU's PMU is plain `i915`, which sits here.
const INTEGRATED_GPU: &str = "0000:00:02.0";
const XE_EVENT_ACTIVE: &str = "engine-active-ticks";
const XE_EVENT_TOTAL: &str = "engine-total-ticks";

// ------------------------------------------------------------ discovery

/// Which driver a PMU belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmuKind {
    I915,
    Xe,
}

/// A bit range of `config`, from `format/<term>` (`config:0-20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bits {
    pub lo: u32,
    pub hi: u32,
}

/// One PMU found under `sys/bus/event_source/devices/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PmuDevice {
    /// The folder's name: `i915`, `i915_0000_03_00.0` or `xe_0000_03_00.0`.
    pub name: String,
    pub kind: PmuKind,
    pub pci_address: String,
    /// `type`, for `perf_event_attr.type`.
    pub type_: u32,
    /// The first CPU of `cpumask`.
    pub cpu: i32,
    pub formats: HashMap<String, Bits>,
    /// Event name → its `<term>=<value>` list.
    pub events: HashMap<String, Vec<(String, u64)>>,
}

/// The PCI address a PMU folder belongs to: `i915` is the integrated GPU;
/// `i915_<addr>` and `xe_<addr>` have `:` written as `_`.
fn pmu_identity(name: &str) -> Option<(PmuKind, String)> {
    if name == "i915" {
        return Some((PmuKind::I915, INTEGRATED_GPU.to_string()));
    }
    let (kind, rest) = if let Some(rest) = name.strip_prefix("i915_") {
        (PmuKind::I915, rest)
    } else {
        (PmuKind::Xe, name.strip_prefix("xe_")?)
    };
    let mut parts = rest.split('_');
    let (domain, bus, tail) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let address = format!("{domain}:{bus}:{tail}");
    is_pci_address(&address).then(|| (kind, address.to_ascii_lowercase()))
}

fn parse_number(text: &str) -> Option<u64> {
    let text = text.trim();
    match text.strip_prefix("0x") {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => text.parse().ok(),
    }
}

/// `config:0-20` or `config:63`. Terms of `config1` or `config2` are not
/// supported (attr version 0 has neither).
fn parse_bits(text: &str) -> Option<Bits> {
    let range = text.trim().strip_prefix("config:")?;
    let (lo, hi) = match range.split_once('-') {
        Some((lo, hi)) => (lo.parse().ok()?, hi.parse().ok()?),
        None => {
            let bit: u32 = range.parse().ok()?;
            (bit, bit)
        }
    };
    (lo <= hi && hi < 64).then_some(Bits { lo, hi })
}

/// `config=0x2000` or `event=0x02,umask=0x1`.
fn parse_event(text: &str) -> Option<Vec<(String, u64)>> {
    let mut terms = Vec::new();
    for term in text.trim().split(',') {
        let (name, value) = term.split_once('=')?;
        terms.push((name.trim().to_string(), parse_number(value)?));
    }
    (!terms.is_empty()).then_some(terms)
}

/// The first CPU of a mask such as `0`, `0-3` or `2,4`.
fn first_cpu(mask: &str) -> Option<i32> {
    let first = mask.trim().split([',', '-']).next()?;
    first.trim().parse().ok()
}

fn files_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// The i915 and xe PMUs below `root`, sorted by name.
pub fn discover(root: &Path) -> Vec<PmuDevice> {
    let base = root.join("sys/bus/event_source/devices");
    let mut found = Vec::new();
    for name in files_in(&base) {
        let Some((kind, pci_address)) = pmu_identity(&name) else {
            continue;
        };
        let dir = base.join(&name);
        let Some(type_) =
            read_text(&dir.join("type"), READ_CAP).and_then(|t| t.trim().parse().ok())
        else {
            continue;
        };
        let cpu = read_text(&dir.join("cpumask"), READ_CAP)
            .and_then(|m| first_cpu(&m))
            .unwrap_or(0);
        let mut formats = HashMap::new();
        for term in files_in(&dir.join("format")) {
            let bits =
                read_text(&dir.join("format").join(&term), READ_CAP).and_then(|t| parse_bits(&t));
            if let Some(bits) = bits {
                formats.insert(term, bits);
            }
        }
        let mut events = HashMap::new();
        for event in files_in(&dir.join("events")) {
            if event.contains('.') {
                continue; // `rcs0-busy.unit` and `.scale` files
            }
            let terms =
                read_text(&dir.join("events").join(&event), READ_CAP).and_then(|t| parse_event(&t));
            if let Some(terms) = terms {
                events.insert(event, terms);
            }
        }
        found.push(PmuDevice {
            name,
            kind,
            pci_address,
            type_,
            cpu,
            formats,
            events,
        });
    }
    found
}

/// The PMU of the GPU at `pci_address`.
pub fn pmu_for<'a>(devices: &'a [PmuDevice], pci_address: &str) -> Option<&'a PmuDevice> {
    devices.iter().find(|d| d.pci_address == pci_address)
}

impl PmuDevice {
    /// The `config` of an event, built from the format's bit ranges as
    /// `perf` does, with extra terms (xe's `gt`, `engine_class`,
    /// `engine_instance`). A bare `config` term is the whole value. None
    /// when the event is unknown, a term has no format or a value does not
    /// fit its bits.
    pub fn config(&self, event: &str, extra: &[(&str, u64)]) -> Option<u64> {
        let mut config = 0u64;
        let own = self.events.get(event)?;
        let extra = extra.iter().map(|(n, v)| (n.to_string(), *v));
        for (term, value) in own.iter().cloned().chain(extra) {
            if term == "config" {
                config |= value;
                continue;
            }
            let bits = self.formats.get(&term)?;
            let width = bits.hi - bits.lo + 1;
            if width < 64 && value >> width != 0 {
                return None;
            }
            config |= value << bits.lo;
        }
        Some(config)
    }
}

// ------------------------------------------------------------- counters

/// A counter that reads a running total.
pub trait Counter {
    fn read(&mut self) -> io::Result<u64>;
}

/// Opens counting events. `PerfPmu` is the real one.
pub trait Pmu {
    fn open(&self, type_: u32, config: u64, cpu: i32) -> io::Result<Box<dyn Counter>>;
}

/// `struct perf_event_attr` up to `PERF_ATTR_SIZE_VER0`.
#[repr(C)]
#[derive(Default)]
pub struct PerfEventAttr {
    pub type_: u32,
    pub size: u32,
    pub config: u64,
    pub sample_period: u64,
    pub sample_type: u64,
    pub read_format: u64,
    /// The bit field: `disabled` is bit 0, so 0 counts from the start.
    pub flags: u64,
    pub wakeup_events: u32,
    pub bp_type: u32,
    pub config1: u64,
}

/// `perf_event_open` through `libc::syscall`, no crate.
pub struct PerfPmu;

struct PerfCounter(OwnedFd);

impl Pmu for PerfPmu {
    fn open(&self, type_: u32, config: u64, cpu: i32) -> io::Result<Box<dyn Counter>> {
        let attr = PerfEventAttr {
            type_,
            size: PERF_ATTR_SIZE_VER0,
            config,
            ..PerfEventAttr::default()
        };
        // SAFETY: `attr` is a live perf_event_attr of the size it declares;
        // the other arguments are plain integers (pid -1, group -1).
        let fd = unsafe {
            libc::syscall(
                libc::SYS_perf_event_open,
                &attr as *const PerfEventAttr,
                -1 as libc::pid_t,
                cpu as libc::c_int,
                -1 as libc::c_int,
                PERF_FLAG_FD_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the kernel returned a new descriptor that nothing else owns.
        Ok(Box::new(PerfCounter(unsafe {
            OwnedFd::from_raw_fd(fd as libc::c_int)
        })))
    }
}

impl Counter for PerfCounter {
    fn read(&mut self) -> io::Result<u64> {
        let mut value = 0u64;
        // SAFETY: reads at most 8 bytes into `value`.
        let n = unsafe {
            libc::read(
                self.0.as_raw_fd(),
                &mut value as *mut u64 as *mut libc::c_void,
                8,
            )
        };
        match n {
            8 => Ok(value),
            n if n < 0 => Err(io::Error::last_os_error()),
            _ => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "short read from a perf counter",
            )),
        }
    }
}

// -------------------------------------------------------------- engines

/// An engine class, with xe's class numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EngineClass {
    Render,
    Copy,
    Video,
    VideoEnhance,
    Compute,
}

const CLASSES: [EngineClass; 5] = [
    EngineClass::Render,
    EngineClass::Copy,
    EngineClass::Video,
    EngineClass::VideoEnhance,
    EngineClass::Compute,
];

impl EngineClass {
    /// xe's `engine_class`.
    fn xe_class(self) -> u64 {
        match self {
            Self::Render => 0,
            Self::Copy => 1,
            Self::Video => 2,
            Self::VideoEnhance => 3,
            Self::Compute => 4,
        }
    }

    /// The i915 event name prefix: `rcs0-busy` is `rcs` and 0.
    fn i915_prefix(self) -> &'static str {
        match self {
            Self::Render => "rcs",
            Self::Copy => "bcs",
            Self::Video => "vcs",
            Self::VideoEnhance => "vecs",
            Self::Compute => "ccs",
        }
    }
}

/// The busiest engine of each class, in percent.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EngineLoads {
    pub render: Option<f64>,
    pub compute: Option<f64>,
    pub video: Option<f64>,
    pub video_enhance: Option<f64>,
    pub copy: Option<f64>,
}

impl EngineLoads {
    /// The GPU's load: the busiest render or compute engine.
    pub fn gpu_percent(&self) -> Option<f64> {
        match (self.render, self.compute) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    fn slot(&mut self, class: EngineClass) -> &mut Option<f64> {
        match class {
            EngineClass::Render => &mut self.render,
            EngineClass::Compute => &mut self.compute,
            EngineClass::Video => &mut self.video,
            EngineClass::VideoEnhance => &mut self.video_enhance,
            EngineClass::Copy => &mut self.copy,
        }
    }
}

enum Source {
    /// i915: a counter of busy nanoseconds.
    BusyNs(Box<dyn Counter>),
    /// xe: active and total ticks.
    Ticks {
        active: Box<dyn Counter>,
        total: Box<dyn Counter>,
    },
}

struct Engine {
    class: EngineClass,
    source: Source,
    last: (u64, u64),
}

impl Engine {
    fn read(&mut self) -> io::Result<(u64, u64)> {
        match &mut self.source {
            Source::BusyNs(c) => Ok((c.read()?, 0)),
            Source::Ticks { active, total } => Ok((active.read()?, total.read()?)),
        }
    }
}

/// One GPU's open counters.
pub struct GpuCounters {
    engines: Vec<Engine>,
    at: Instant,
}

fn percent(part: f64, whole: f64) -> f64 {
    if whole <= 0.0 || !part.is_finite() {
        return 0.0;
    }
    (part / whole * 100.0).clamp(0.0, 100.0)
}

impl GpuCounters {
    /// Opens the counters the kernel offers for `device` and takes the
    /// first reading at `now`. An error when nothing could be opened, with
    /// the first refusal (`EPERM` says `CAP_PERFMON` is missing).
    pub fn open(pmu: &dyn Pmu, device: &PmuDevice, now: Instant) -> io::Result<Self> {
        let mut engines = Vec::new();
        let mut first_error: Option<io::Error> = None;
        let note = |e: io::Error, slot: &mut Option<io::Error>| {
            if slot.is_none() {
                *slot = Some(e);
            }
        };
        let mut opened = 0usize;
        match device.kind {
            PmuKind::I915 => {
                for class in CLASSES {
                    for instance in 0..XE_INSTANCES {
                        let event = format!("{}{instance}-busy", class.i915_prefix());
                        let Some(config) = device.config(&event, &[]) else {
                            continue;
                        };
                        if opened >= MAX_COUNTERS {
                            break;
                        }
                        match pmu.open(device.type_, config, device.cpu) {
                            Ok(counter) => {
                                opened += 1;
                                engines.push(Engine {
                                    class,
                                    source: Source::BusyNs(counter),
                                    last: (0, 0),
                                });
                            }
                            Err(e) => note(e, &mut first_error),
                        }
                    }
                }
            }
            PmuKind::Xe => {
                for class in CLASSES {
                    for instance in 0..XE_INSTANCES {
                        if opened + 2 > MAX_COUNTERS {
                            break;
                        }
                        let extra = [
                            ("gt", 0),
                            ("engine_class", class.xe_class()),
                            ("engine_instance", instance),
                        ];
                        let (Some(active), Some(total)) = (
                            device.config(XE_EVENT_ACTIVE, &extra),
                            device.config(XE_EVENT_TOTAL, &extra),
                        ) else {
                            continue;
                        };
                        let pair = pmu
                            .open(device.type_, active, device.cpu)
                            .and_then(|a| Ok((a, pmu.open(device.type_, total, device.cpu)?)));
                        match pair {
                            Ok((active, total)) => {
                                opened += 2;
                                engines.push(Engine {
                                    class,
                                    source: Source::Ticks { active, total },
                                    last: (0, 0),
                                });
                            }
                            // An engine this GPU does not have.
                            Err(e) => note(e, &mut first_error),
                        }
                    }
                }
            }
        }
        if engines.is_empty() {
            return Err(first_error.unwrap_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "the PMU offers no engine counters")
            }));
        }
        let mut counters = Self { engines, at: now };
        for engine in &mut counters.engines {
            engine.last = engine.read()?;
        }
        Ok(counters)
    }

    /// How many engines were opened, per class.
    pub fn engine_count(&self, class: EngineClass) -> usize {
        self.engines.iter().filter(|e| e.class == class).count()
    }

    /// Busy percent per class since the previous reading, averaged over the
    /// whole interval. A counter that went backwards reads 0 for it. An
    /// error ends the run (the device may have been unbound).
    pub fn sample(&mut self, now: Instant) -> io::Result<EngineLoads> {
        let elapsed_ns = now.saturating_duration_since(self.at).as_nanos() as f64;
        self.at = now;
        let mut loads = EngineLoads::default();
        for engine in &mut self.engines {
            let current = engine.read()?;
            let (before, now_value) = (engine.last, current);
            engine.last = current;
            let busy = match engine.source {
                Source::BusyNs(_) => {
                    if now_value.0 < before.0 {
                        0.0
                    } else {
                        percent((now_value.0 - before.0) as f64, elapsed_ns)
                    }
                }
                Source::Ticks { .. } => {
                    if now_value.0 < before.0 || now_value.1 < before.1 {
                        0.0
                    } else {
                        percent(
                            (now_value.0 - before.0) as f64,
                            (now_value.1 - before.1) as f64,
                        )
                    }
                }
            };
            let slot = loads.slot(engine.class);
            *slot = Some(slot.map_or(busy, |v| v.max(busy)));
        }
        Ok(loads)
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc, time::Duration};

    use super::*;
    use crate::hardware::tests::{copy_root, fixture_root};

    /// A scripted PMU: each `(type, config)` has a list of readings; opens
    /// of anything else are refused like an absent engine.
    #[derive(Default)]
    struct FakePmu {
        script: HashMap<(u32, u64), Vec<u64>>,
        opened: RefCell<Vec<(u32, u64, i32)>>,
        deny_all: Option<io::ErrorKind>,
    }

    struct FakeCounter {
        values: Vec<u64>,
        next: usize,
        fail_at: Option<usize>,
    }

    impl Counter for FakeCounter {
        fn read(&mut self) -> io::Result<u64> {
            if self.fail_at == Some(self.next) {
                return Err(io::Error::from_raw_os_error(libc::ENODEV));
            }
            let value = self.values[self.next.min(self.values.len() - 1)];
            self.next += 1;
            Ok(value)
        }
    }

    impl Pmu for FakePmu {
        fn open(&self, type_: u32, config: u64, cpu: i32) -> io::Result<Box<dyn Counter>> {
            self.opened.borrow_mut().push((type_, config, cpu));
            if let Some(kind) = self.deny_all {
                return Err(io::Error::from(kind));
            }
            match self.script.get(&(type_, config)) {
                Some(values) => Ok(Box::new(FakeCounter {
                    values: values.clone(),
                    next: 0,
                    fail_at: None,
                })),
                None => Err(io::Error::from_raw_os_error(libc::ENOENT)),
            }
        }
    }

    fn device(case: &str, address: &str) -> PmuDevice {
        let devices = discover(&fixture_root(case));
        pmu_for(&devices, address).expect("pmu").clone()
    }

    fn after(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    const SECOND: u64 = 1_000_000_000;

    #[test]
    fn events_build_configs_from_format_bits() {
        let xe = device("intel-xe", "0000:03:00.0");
        assert_eq!(xe.formats["event"], Bits { lo: 0, hi: 11 });
        assert_eq!(xe.formats["engine_class"], Bits { lo: 20, hi: 27 });
        let config = |event, class, instance, gt| {
            xe.config(
                event,
                &[
                    ("gt", gt),
                    ("engine_class", class),
                    ("engine_instance", instance),
                ],
            )
        };
        assert_eq!(config(XE_EVENT_ACTIVE, 0, 0, 0), Some(0x02));
        assert_eq!(config(XE_EVENT_TOTAL, 0, 0, 0), Some(0x03));
        assert_eq!(
            config(XE_EVENT_ACTIVE, 4, 1, 0),
            Some(0x02 | 1 << 12 | 4 << 20)
        );
        assert_eq!(
            config(XE_EVENT_ACTIVE, 2, 0, 1),
            Some(0x02 | 2 << 20 | 1 << 60)
        );
        assert_eq!(
            config(XE_EVENT_ACTIVE, 0x100, 0, 0),
            None,
            "too wide for 8 bits"
        );
        assert_eq!(
            config(XE_EVENT_ACTIVE, 0, 0, 16),
            None,
            "too wide for 4 bits"
        );
        assert_eq!(config("engine-unknown", 0, 0, 0), None);
        assert_eq!(xe.config(XE_EVENT_ACTIVE, &[("nope", 1)]), None);

        // i915 writes the whole config.
        let i915 = device("intel-igpu", "0000:00:02.0");
        assert_eq!(i915.formats["i915_eventid"], Bits { lo: 0, hi: 20 });
        assert_eq!(i915.config("rcs0-busy", &[]), Some(0));
        assert_eq!(i915.config("vcs0-busy", &[]), Some(0x2000));
        assert_eq!(i915.config("vcs1-busy", &[]), Some(0x2010));
        assert_eq!(i915.config("ccs0-busy", &[]), Some(0x4000));

        assert_eq!(parse_bits("config:0-20"), Some(Bits { lo: 0, hi: 20 }));
        assert_eq!(parse_bits("config:63"), Some(Bits { lo: 63, hi: 63 }));
        assert_eq!(parse_bits("config1:0-7"), None);
        assert_eq!(parse_bits("config:9-2"), None);
        assert_eq!(parse_bits("config:0-64"), None);
        assert_eq!(first_cpu("0"), Some(0));
        assert_eq!(first_cpu("2-5"), Some(2));
        assert_eq!(first_cpu("3,7"), Some(3));
        assert_eq!(first_cpu("\n"), None);
    }

    #[test]
    fn i915_and_xe_pmus_map_to_their_gpus() {
        let nvidia = discover(&fixture_root("nvidia"));
        assert_eq!(nvidia.len(), 1);
        let i915 = &nvidia[0];
        assert_eq!((i915.name.as_str(), i915.kind), ("i915", PmuKind::I915));
        assert_eq!((i915.type_, i915.cpu), (20, 0));
        assert_eq!(i915.pci_address, "0000:00:02.0");
        assert!(i915.events.contains_key("rcs0-busy"));
        assert!(!i915.events.keys().any(|k| k.contains('.')));
        assert!(pmu_for(&nvidia, "0000:01:00.0").is_none());

        let xe = discover(&fixture_root("intel-xe"));
        assert_eq!(xe.len(), 1);
        assert_eq!((xe[0].kind, xe[0].type_), (PmuKind::Xe, 21));
        assert_eq!(xe[0].pci_address, "0000:03:00.0");
        assert!(pmu_for(&xe, "0000:03:00.0").is_some());

        assert!(discover(&fixture_root("no-gpu")).is_empty());
        assert!(discover(&fixture_root("amd")).is_empty());

        // A discrete i915 GPU: `i915_<addr>`; look-alikes are left out.
        let (_tmp, root) = copy_root("intel-igpu");
        let devices = root.join("sys/bus/event_source/devices");
        let mk = |name: &str| {
            let dir = devices.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("type"), "30\n").unwrap();
        };
        mk("i915_0000_03_00.0");
        mk("i915_xyz");
        mk("xe_0000_03_00.0_extra");
        mk("uncore_imc_0");
        let found = discover(&root);
        let names: Vec<_> = found.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["i915", "i915_0000_03_00.0"]);
        assert_eq!(found[1].pci_address, "0000:03:00.0");
        assert_eq!(found[1].cpu, 0, "no cpumask: the first CPU");
    }

    /// Scripts `n` readings of `value_at(i)` for a config.
    fn script(fake: &mut FakePmu, type_: u32, config: u64, values: &[u64]) {
        fake.script.insert((type_, config), values.to_vec());
    }

    #[test]
    fn busy_percent_from_counter_deltas() {
        let device = device("intel-igpu", "0000:00:02.0");
        let mut fake = FakePmu::default();
        // Baseline, then one second later.
        script(&mut fake, 20, 0x0, &[100, 100 + SECOND / 2]); // rcs0: 50 %
        script(&mut fake, 20, 0x4000, &[0, SECOND / 4]); // ccs0: 25 %
        script(&mut fake, 20, 0x2000, &[0, SECOND / 10]); // vcs0: 10 %
        script(&mut fake, 20, 0x2010, &[0, SECOND * 3 / 10]); // vcs1: 30 %
        script(&mut fake, 20, 0x3000, &[0, 0]); // vecs0: 0 %
        script(&mut fake, 20, 0x1000, &[0, 3 * SECOND]); // bcs0: over 100 %
        let base = Instant::now();
        let mut counters = GpuCounters::open(&fake, &device, base).expect("open");
        assert_eq!(counters.engine_count(EngineClass::Video), 2);
        let loads = counters.sample(after(base, 1000)).expect("sample");
        assert_eq!(loads.render, Some(50.0));
        assert_eq!(loads.compute, Some(25.0));
        assert_eq!(loads.gpu_percent(), Some(50.0));
        assert_eq!(loads.video, Some(30.0), "the busiest video engine");
        assert_eq!(loads.video_enhance, Some(0.0));
        assert_eq!(loads.copy, Some(100.0), "clamped");
        assert!(fake.opened.borrow().iter().all(|o| o.0 == 20 && o.2 == 0));
        assert_eq!(
            EngineLoads::default().gpu_percent(),
            None,
            "no render or compute engine"
        );
    }

    #[test]
    fn xe_busy_from_active_and_total_ticks() {
        let device = device("intel-xe", "0000:03:00.0");
        let mut fake = FakePmu::default();
        let cfg = |event, class, instance| {
            device
                .config(
                    event,
                    &[
                        ("gt", 0),
                        ("engine_class", class),
                        ("engine_instance", instance),
                    ],
                )
                .unwrap()
        };
        // Render: 600 of 1200 ticks; video: 12 of 1200.
        script(&mut fake, 21, cfg(XE_EVENT_ACTIVE, 0, 0), &[1000, 1600]);
        script(&mut fake, 21, cfg(XE_EVENT_TOTAL, 0, 0), &[5000, 6200]);
        script(&mut fake, 21, cfg(XE_EVENT_ACTIVE, 2, 0), &[0, 12]);
        script(&mut fake, 21, cfg(XE_EVENT_TOTAL, 2, 0), &[0, 1200]);
        let base = Instant::now();
        let mut counters = GpuCounters::open(&fake, &device, base).expect("open");
        // Ticks, not time, make the percentage: the interval is irrelevant.
        let loads = counters.sample(after(base, 7)).expect("sample");
        assert_eq!(loads.render, Some(50.0));
        assert_eq!(loads.video, Some(1.0));
        assert_eq!(loads.compute, None);
        assert_eq!(loads.copy, None);
    }

    #[test]
    fn missing_instances_are_skipped() {
        let device = device("intel-xe", "0000:03:00.0");
        let mut fake = FakePmu::default();
        for (class, instance) in [(0, 0), (2, 0), (2, 1)] {
            for event in [XE_EVENT_ACTIVE, XE_EVENT_TOTAL] {
                let config = device
                    .config(
                        event,
                        &[
                            ("gt", 0),
                            ("engine_class", class),
                            ("engine_instance", instance),
                        ],
                    )
                    .unwrap();
                script(&mut fake, 21, config, &[1]);
            }
        }
        let counters = GpuCounters::open(&fake, &device, Instant::now()).expect("open");
        assert_eq!(counters.engine_count(EngineClass::Render), 1);
        assert_eq!(counters.engine_count(EngineClass::Video), 2);
        assert_eq!(counters.engine_count(EngineClass::Compute), 0);

        // Nothing opens: the first refusal comes back.
        let none = FakePmu::default();
        let err = GpuCounters::open(&none, &device, Instant::now())
            .err()
            .expect("error");
        assert_eq!(err.raw_os_error(), Some(libc::ENOENT));
        // Without CAP_PERFMON every open is refused.
        let denied = FakePmu {
            deny_all: Some(io::ErrorKind::PermissionDenied),
            ..FakePmu::default()
        };
        let err = GpuCounters::open(&denied, &device, Instant::now())
            .err()
            .expect("error");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn a_counter_going_backwards_reads_zero() {
        let device = device("intel-igpu", "0000:00:02.0");
        let mut fake = FakePmu::default();
        script(
            &mut fake,
            20,
            0x0,
            &[5 * SECOND, SECOND, SECOND + SECOND / 5],
        );
        let base = Instant::now();
        let mut counters = GpuCounters::open(&fake, &device, base).expect("open");
        let first = counters.sample(after(base, 1000)).unwrap();
        assert_eq!(first.render, Some(0.0), "went backwards");
        let second = counters.sample(after(base, 2000)).unwrap();
        assert_eq!(second.render, Some(20.0), "counting again");
        // No time passed: no division by zero.
        let third = counters.sample(after(base, 2000)).unwrap();
        assert_eq!(third.render, Some(0.0));
    }

    #[test]
    fn a_failing_read_is_an_error() {
        let device = device("intel-igpu", "0000:00:02.0");
        struct Failing;
        impl Pmu for Failing {
            fn open(&self, _: u32, _: u64, _: i32) -> io::Result<Box<dyn Counter>> {
                Ok(Box::new(FakeCounter {
                    values: vec![0],
                    next: 0,
                    fail_at: Some(1),
                }))
            }
        }
        let base = Instant::now();
        let mut counters = GpuCounters::open(&Failing, &device, base).expect("open");
        let err = counters.sample(after(base, 1000)).expect_err("error");
        assert_eq!(err.raw_os_error(), Some(libc::ENODEV));
    }

    #[test]
    fn at_most_32_counters_per_gpu() {
        let device = device("intel-igpu", "0000:00:02.0");
        struct Any(Rc<RefCell<usize>>);
        impl Pmu for Any {
            fn open(&self, _: u32, _: u64, _: i32) -> io::Result<Box<dyn Counter>> {
                *self.0.borrow_mut() += 1;
                Ok(Box::new(FakeCounter {
                    values: vec![0],
                    next: 0,
                    fail_at: None,
                }))
            }
        }
        let count = Rc::new(RefCell::new(0));
        GpuCounters::open(&Any(count.clone()), &device, Instant::now()).expect("open");
        assert!(*count.borrow() <= MAX_COUNTERS);
        assert_eq!(*count.borrow(), 6, "the fixture's six engines");
    }

    #[test]
    fn perf_attr_is_ver0() {
        assert_eq!(
            std::mem::size_of::<PerfEventAttr>(),
            PERF_ATTR_SIZE_VER0 as usize
        );
        assert_eq!(std::mem::offset_of!(PerfEventAttr, config), 8);
        assert_eq!(std::mem::offset_of!(PerfEventAttr, read_format), 32);
        assert_eq!(std::mem::offset_of!(PerfEventAttr, flags), 40);
        assert_eq!(std::mem::offset_of!(PerfEventAttr, config1), 56);
    }

    /// As root, on a server with an i915 GPU: opens the real counters.
    /// `cargo test --lib hardware::pmu -- --ignored i915_pmu_on_this_server`
    #[test]
    #[ignore = "needs root (CAP_PERFMON) and an i915 GPU"]
    fn i915_pmu_on_this_server() {
        let devices = discover(Path::new("/"));
        let device = devices
            .iter()
            .find(|d| d.kind == PmuKind::I915)
            .expect("an i915 PMU");
        let mut counters = GpuCounters::open(&PerfPmu, device, Instant::now()).expect("open");
        assert!(counters.engine_count(EngineClass::Render) >= 1);
        std::thread::sleep(Duration::from_secs(1));
        let loads = counters.sample(Instant::now()).expect("sample");
        for value in [loads.render, loads.video, loads.video_enhance, loads.copy]
            .into_iter()
            .flatten()
        {
            assert!((0.0..=100.0).contains(&value), "{value}");
        }
        assert!(loads.render.is_some());
        println!("{} (type {}): {loads:?}", device.name, device.type_);
    }
}
