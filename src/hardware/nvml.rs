//! NVML through `dlopen("libnvidia-ml.so.1")` over `libc`: the library
//! wrapper both the probe's report (`inspect.rs`) and the live metrics use,
//! and the metrics session (`docs/BROWSER-DESIGN.md` §16.3 and §16.4).
//!
//! No vendor library is linked: RAST starts without it. A missing symbol
//! leaves its field null, and so does `NVML_ERROR_NOT_SUPPORTED`. This code
//! opens devices, so it runs only inside units (the probe's `nvml` unit and
//! the metrics unit), never in `rast.service` or the root helper. The GPU
//! UUID is never read.
//!
//! NVML's init, handle lookup and shutdown wake a sleeping NVIDIA GPU. The
//! `Session` therefore opens only when a GPU it is asked to read is
//! `active`, keeps NVML open (holding it open lets fine-grained RTD3
//! sleep), and closes it only for coarse-grained RTD3 while every GPU rests.

use std::{
    collections::HashMap,
    ffi::{c_char, c_int, c_void, CStr},
};

pub(crate) const NVML_LIBRARY: &CStr = c"libnvidia-ml.so.1";

pub(crate) const NVML_ERROR_NOT_SUPPORTED: c_int = 3;
pub(crate) const NVML_ERROR_GPU_IS_LOST: c_int = 15;
pub(crate) const NVML_ERROR_LIB_RM_VERSION_MISMATCH: c_int = 18;
const NVML_TEMPERATURE_GPU: c_int = 0;
const NVML_CLOCK_GRAPHICS: c_int = 0;
const NOT_INSTALLED: &str = "libnvidia-ml.so.1 is not installed";
const MISMATCH: &str = "driver/library version mismatch";
const LOST: &str = "the GPU fell off the bus";

pub(crate) type Device = *mut c_void;

/// `nvmlMemory_t`.
#[repr(C)]
#[derive(Default)]
pub(crate) struct NvmlMemory {
    pub total: u64,
    pub free: u64,
    pub used: u64,
}

/// `nvmlMemory_v2_t`: its `used` leaves out reserved memory, as nvidia-smi
/// shows.
#[repr(C)]
#[derive(Default)]
struct NvmlMemoryV2 {
    version: u32,
    total: u64,
    reserved: u64,
    free: u64,
    used: u64,
}

/// `nvmlTemperature_v1_t`.
#[repr(C)]
#[derive(Default)]
struct NvmlTemperatureV1 {
    version: u32,
    sensor_type: c_int,
    temperature: i32,
}

/// `nvmlUtilization_t`.
#[repr(C)]
#[derive(Default)]
struct NvmlUtilization {
    gpu: u32,
    memory: u32,
}

/// `NVML_STRUCT_VERSION`: `sizeof(struct) | version << 24`.
const fn struct_version(size: usize, version: u32) -> u32 {
    size as u32 | version << 24
}

const MEMORY_V2_VERSION: u32 = struct_version(std::mem::size_of::<NvmlMemoryV2>(), 2);
const TEMPERATURE_V1_VERSION: u32 = struct_version(std::mem::size_of::<NvmlTemperatureV1>(), 1);

// ------------------------------------------------------------- library

/// A library handle that closes on drop.
pub(crate) struct Library(*mut c_void);

impl Library {
    pub(crate) fn open(name: &CStr) -> Option<Self> {
        // SAFETY: `name` is a NUL-terminated string; dlopen has no other input.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        (!handle.is_null()).then(|| Self(handle))
    }

    pub(crate) fn symbol(&self, name: &CStr) -> Option<*mut c_void> {
        // SAFETY: the handle is open and `name` is NUL-terminated.
        let ptr = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        (!ptr.is_null()).then_some(ptr)
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: the handle came from dlopen and is closed once.
        unsafe { libc::dlclose(self.0) };
    }
}

/// Looks a symbol up as a function pointer of type `F`.
macro_rules! symbol {
    ($lib:expr, $name:literal, $ty:ty) => {
        $lib.symbol($name).map(|p| {
            // SAFETY: NVML documents this exact signature for the symbol.
            unsafe { std::mem::transmute::<*mut std::ffi::c_void, $ty>(p) }
        })
    };
}
pub(crate) use symbol;

// ----------------------------------------------------------------- API

/// Why a call gave no value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NvmlFault {
    /// The library has no such function.
    Missing,
    /// NVML's return code.
    Code(i32),
    /// The library could not be loaded or initialised.
    Library(String),
}

pub type Query<T> = Result<T, NvmlFault>;

/// A device handle the API gave out.
pub type DeviceId = usize;

/// Memory in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryInfo {
    pub total: u64,
    pub used: u64,
}

/// The NVML calls the metrics need. `RealNvml` is the dlopen'd library;
/// tests script a fake that records every call.
pub trait NvmlApi {
    fn init(&mut self) -> Query<()>;
    fn handle_by_bus_id(&mut self, bus_id: &str) -> Query<DeviceId>;
    /// `nvmlDeviceGetUtilizationRates().gpu`.
    fn utilization(&mut self, device: DeviceId) -> Query<u32>;
    fn encoder_utilization(&mut self, device: DeviceId) -> Query<u32>;
    fn decoder_utilization(&mut self, device: DeviceId) -> Query<u32>;
    fn memory_v2(&mut self, device: DeviceId) -> Query<MemoryInfo>;
    fn memory_v1(&mut self, device: DeviceId) -> Query<MemoryInfo>;
    /// `nvmlDeviceGetTemperature(…, NVML_TEMPERATURE_GPU)`, in °C.
    fn temperature(&mut self, device: DeviceId) -> Query<i32>;
    /// `nvmlDeviceGetTemperatureV`, in °C.
    fn temperature_v(&mut self, device: DeviceId) -> Query<i32>;
    /// `nvmlDeviceGetPowerUsage`, in mW.
    fn power_milliwatts(&mut self, device: DeviceId) -> Query<u32>;
    /// `nvmlDeviceGetClockInfo(…, NVML_CLOCK_GRAPHICS)`, in MHz.
    fn graphics_clock_mhz(&mut self, device: DeviceId) -> Query<u32>;
    fn encoder_sessions(&mut self, device: DeviceId) -> Query<u32>;
    fn shutdown(&mut self);
    /// The text of an NVML return code.
    fn describe(&self, code: i32) -> String;
}

// ---------------------------------------------------------------- real

type Init = unsafe extern "C" fn() -> c_int;
type Shutdown = unsafe extern "C" fn() -> c_int;
type ErrorString = unsafe extern "C" fn(c_int) -> *const c_char;
type HandleByBusId = unsafe extern "C" fn(*const c_char, *mut Device) -> c_int;
type GetUtilization = unsafe extern "C" fn(Device, *mut NvmlUtilization) -> c_int;
type GetCodecUtilization = unsafe extern "C" fn(Device, *mut u32, *mut u32) -> c_int;
type GetMemory = unsafe extern "C" fn(Device, *mut NvmlMemory) -> c_int;
type GetMemoryV2 = unsafe extern "C" fn(Device, *mut NvmlMemoryV2) -> c_int;
type GetTemperature = unsafe extern "C" fn(Device, c_int, *mut u32) -> c_int;
type GetTemperatureV = unsafe extern "C" fn(Device, *mut NvmlTemperatureV1) -> c_int;
type GetU32 = unsafe extern "C" fn(Device, *mut u32) -> c_int;
type GetClock = unsafe extern "C" fn(Device, c_int, *mut u32) -> c_int;
type GetStats = unsafe extern "C" fn(Device, *mut u32, *mut u32, *mut u32) -> c_int;

struct Symbols {
    init: Init,
    shutdown: Option<Shutdown>,
    error_string: Option<ErrorString>,
    handle_by_bus_id: Option<HandleByBusId>,
    utilization: Option<GetUtilization>,
    encoder_utilization: Option<GetCodecUtilization>,
    decoder_utilization: Option<GetCodecUtilization>,
    memory_v2: Option<GetMemoryV2>,
    memory_v1: Option<GetMemory>,
    temperature: Option<GetTemperature>,
    temperature_v: Option<GetTemperatureV>,
    power: Option<GetU32>,
    clock: Option<GetClock>,
    encoder_stats: Option<GetStats>,
}

struct Loaded {
    symbols: Symbols,
    // Keeps the function pointers valid; declared last, dropped last.
    _library: Library,
}

/// NVML as found in the system's library path.
pub struct RealNvml {
    library_name: &'static CStr,
    loaded: Option<Loaded>,
    devices: Vec<Device>,
}

impl RealNvml {
    pub fn new() -> Self {
        Self::with_library(NVML_LIBRARY)
    }

    /// With the library named (tests name a missing one).
    pub(crate) fn with_library(name: &'static CStr) -> Self {
        Self {
            library_name: name,
            loaded: None,
            devices: Vec::new(),
        }
    }

    fn symbols(&self) -> Query<&Symbols> {
        self.loaded
            .as_ref()
            .map(|l| &l.symbols)
            .ok_or_else(|| NvmlFault::Library("NVML is not open".to_string()))
    }

    fn device(&self, id: DeviceId) -> Query<Device> {
        self.devices
            .get(id)
            .copied()
            .ok_or(NvmlFault::Code(NVML_ERROR_GPU_IS_LOST))
    }
}

impl Default for RealNvml {
    fn default() -> Self {
        Self::new()
    }
}

fn check(code: c_int) -> Query<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(NvmlFault::Code(code))
    }
}

impl NvmlApi for RealNvml {
    fn init(&mut self) -> Query<()> {
        if self.loaded.is_none() {
            let Some(lib) = Library::open(self.library_name) else {
                return Err(NvmlFault::Library(NOT_INSTALLED.to_string()));
            };
            let Some(init) = symbol!(lib, c"nvmlInit_v2", Init) else {
                return Err(NvmlFault::Library(
                    "libnvidia-ml.so.1 has no nvmlInit_v2".to_string(),
                ));
            };
            let symbols = Symbols {
                init,
                shutdown: symbol!(lib, c"nvmlShutdown", Shutdown),
                error_string: symbol!(lib, c"nvmlErrorString", ErrorString),
                handle_by_bus_id: symbol!(lib, c"nvmlDeviceGetHandleByPciBusId_v2", HandleByBusId),
                utilization: symbol!(lib, c"nvmlDeviceGetUtilizationRates", GetUtilization),
                encoder_utilization: symbol!(
                    lib,
                    c"nvmlDeviceGetEncoderUtilization",
                    GetCodecUtilization
                ),
                decoder_utilization: symbol!(
                    lib,
                    c"nvmlDeviceGetDecoderUtilization",
                    GetCodecUtilization
                ),
                memory_v2: symbol!(lib, c"nvmlDeviceGetMemoryInfo_v2", GetMemoryV2),
                memory_v1: symbol!(lib, c"nvmlDeviceGetMemoryInfo", GetMemory),
                temperature: symbol!(lib, c"nvmlDeviceGetTemperature", GetTemperature),
                temperature_v: symbol!(lib, c"nvmlDeviceGetTemperatureV", GetTemperatureV),
                power: symbol!(lib, c"nvmlDeviceGetPowerUsage", GetU32),
                clock: symbol!(lib, c"nvmlDeviceGetClockInfo", GetClock),
                encoder_stats: symbol!(lib, c"nvmlDeviceGetEncoderStats", GetStats),
            };
            self.loaded = Some(Loaded {
                symbols,
                _library: lib,
            });
        }
        let init = self.symbols()?.init;
        // SAFETY: nvmlInit_v2 takes no arguments.
        check(unsafe { init() })
    }

    fn handle_by_bus_id(&mut self, bus_id: &str) -> Query<DeviceId> {
        let f = self.symbols()?.handle_by_bus_id.ok_or(NvmlFault::Missing)?;
        let id = std::ffi::CString::new(bus_id)
            .map_err(|_| NvmlFault::Library("a bus id with a NUL".to_string()))?;
        let mut device: Device = std::ptr::null_mut();
        // SAFETY: `id` is NUL-terminated; `device` is a live out pointer.
        check(unsafe { f(id.as_ptr(), &mut device) })?;
        if device.is_null() {
            return Err(NvmlFault::Code(NVML_ERROR_GPU_IS_LOST));
        }
        self.devices.push(device);
        Ok(self.devices.len() - 1)
    }

    fn utilization(&mut self, device: DeviceId) -> Query<u32> {
        let f = self.symbols()?.utilization.ok_or(NvmlFault::Missing)?;
        let mut out = NvmlUtilization::default();
        // SAFETY: the handle came from NVML; `out` is the struct it fills.
        check(unsafe { f(self.device(device)?, &mut out) })?;
        Ok(out.gpu)
    }

    fn encoder_utilization(&mut self, device: DeviceId) -> Query<u32> {
        let f = self
            .symbols()?
            .encoder_utilization
            .ok_or(NvmlFault::Missing)?;
        let (mut value, mut period) = (0u32, 0u32);
        // SAFETY: as above, with two out values.
        check(unsafe { f(self.device(device)?, &mut value, &mut period) })?;
        Ok(value)
    }

    fn decoder_utilization(&mut self, device: DeviceId) -> Query<u32> {
        let f = self
            .symbols()?
            .decoder_utilization
            .ok_or(NvmlFault::Missing)?;
        let (mut value, mut period) = (0u32, 0u32);
        // SAFETY: as above.
        check(unsafe { f(self.device(device)?, &mut value, &mut period) })?;
        Ok(value)
    }

    fn memory_v2(&mut self, device: DeviceId) -> Query<MemoryInfo> {
        let f = self.symbols()?.memory_v2.ok_or(NvmlFault::Missing)?;
        let mut out = NvmlMemoryV2 {
            version: MEMORY_V2_VERSION,
            ..NvmlMemoryV2::default()
        };
        // SAFETY: `out` carries its size and version, as NVML requires.
        check(unsafe { f(self.device(device)?, &mut out) })?;
        Ok(MemoryInfo {
            total: out.total,
            used: out.used,
        })
    }

    fn memory_v1(&mut self, device: DeviceId) -> Query<MemoryInfo> {
        let f = self.symbols()?.memory_v1.ok_or(NvmlFault::Missing)?;
        let mut out = NvmlMemory::default();
        // SAFETY: as above.
        check(unsafe { f(self.device(device)?, &mut out) })?;
        Ok(MemoryInfo {
            total: out.total,
            used: out.used,
        })
    }

    fn temperature(&mut self, device: DeviceId) -> Query<i32> {
        let f = self.symbols()?.temperature.ok_or(NvmlFault::Missing)?;
        let mut out = 0u32;
        // SAFETY: as above.
        check(unsafe { f(self.device(device)?, NVML_TEMPERATURE_GPU, &mut out) })?;
        Ok(out.min(i32::MAX as u32) as i32)
    }

    fn temperature_v(&mut self, device: DeviceId) -> Query<i32> {
        let f = self.symbols()?.temperature_v.ok_or(NvmlFault::Missing)?;
        let mut out = NvmlTemperatureV1 {
            version: TEMPERATURE_V1_VERSION,
            sensor_type: NVML_TEMPERATURE_GPU,
            temperature: 0,
        };
        // SAFETY: `out` carries its size and version.
        check(unsafe { f(self.device(device)?, &mut out) })?;
        Ok(out.temperature)
    }

    fn power_milliwatts(&mut self, device: DeviceId) -> Query<u32> {
        let f = self.symbols()?.power.ok_or(NvmlFault::Missing)?;
        let mut out = 0u32;
        // SAFETY: as above.
        check(unsafe { f(self.device(device)?, &mut out) })?;
        Ok(out)
    }

    fn graphics_clock_mhz(&mut self, device: DeviceId) -> Query<u32> {
        let f = self.symbols()?.clock.ok_or(NvmlFault::Missing)?;
        let mut out = 0u32;
        // SAFETY: as above.
        check(unsafe { f(self.device(device)?, NVML_CLOCK_GRAPHICS, &mut out) })?;
        Ok(out)
    }

    fn encoder_sessions(&mut self, device: DeviceId) -> Query<u32> {
        let f = self.symbols()?.encoder_stats.ok_or(NvmlFault::Missing)?;
        let (mut sessions, mut fps, mut latency) = (0u32, 0u32, 0u32);
        // SAFETY: as above, with three out values.
        check(unsafe { f(self.device(device)?, &mut sessions, &mut fps, &mut latency) })?;
        Ok(sessions)
    }

    fn shutdown(&mut self) {
        if let Some(loaded) = &self.loaded {
            if let Some(f) = loaded.symbols.shutdown {
                // SAFETY: nvmlShutdown takes no arguments.
                unsafe { f() };
            }
        }
        // Handles die with the session; the library stays mapped.
        self.devices.clear();
    }

    fn describe(&self, code: i32) -> String {
        if code == NVML_ERROR_LIB_RM_VERSION_MISMATCH {
            return MISMATCH.to_string();
        }
        if let Some(f) = self.loaded.as_ref().and_then(|l| l.symbols.error_string) {
            // SAFETY: nvmlErrorString returns a static NUL-terminated string.
            let ptr = unsafe { f(code) };
            if !ptr.is_null() {
                let text = unsafe { CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .into_owned();
                if !text.is_empty() {
                    return text;
                }
            }
        }
        format!("NVML error {code}")
    }
}

// ------------------------------------------------------------- session

/// One NVIDIA GPU's reading. A field the driver lacks, or reports as not
/// supported, is None.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NvmlMetrics {
    pub load_percent: Option<f64>,
    pub encoder_percent: Option<f64>,
    pub decoder_percent: Option<f64>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub temperature_c: Option<f64>,
    pub power_watts: Option<f64>,
    pub clock_mhz: Option<u32>,
    pub encoder_sessions: Option<u32>,
    /// `NVML_ERROR_GPU_IS_LOST`: "the GPU fell off the bus".
    pub unavailable: Option<String>,
    /// The first message of any other failing call.
    pub error: Option<String>,
}

/// A GPU the policy wants read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub pci_address: String,
    /// `power/runtime_status` is `active` right now.
    pub active: bool,
}

/// NVML kept open for as long as the unit runs.
pub struct Session<A: NvmlApi> {
    api: A,
    open: bool,
    handles: HashMap<String, DeviceId>,
}

fn percent(value: u32) -> f64 {
    f64::from(value.min(100))
}

impl<A: NvmlApi> Session<A> {
    pub fn new(api: A) -> Self {
        Self {
            api,
            open: false,
            handles: HashMap::new(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn api(&self) -> &A {
        &self.api
    }

    /// Reads the wanted GPUs. NVML opens the first time one of them is
    /// `active`, so opening never wakes a sleeping GPU; GPUs that are not
    /// `active` are left out while it is closed. `Err` carries the message
    /// every NVIDIA GPU gets when NVML cannot be used (not installed, or a
    /// version mismatch).
    pub fn sample(&mut self, wanted: &[Wanted]) -> Result<Vec<(String, NvmlMetrics)>, String> {
        if !self.open {
            if !wanted.iter().any(|w| w.active) {
                return Ok(Vec::new());
            }
            match self.api.init() {
                Ok(()) => self.open = true,
                Err(NvmlFault::Library(message)) => return Err(message),
                Err(NvmlFault::Code(code)) => return Err(self.api.describe(code)),
                Err(NvmlFault::Missing) => return Err(NOT_INSTALLED.to_string()),
            }
        }
        let mut out = Vec::new();
        for w in wanted {
            // The lookup of a handle wakes a GPU too; only active ones.
            if !self.handles.contains_key(&w.pci_address) && !w.active {
                continue;
            }
            out.push((w.pci_address.clone(), self.read(&w.pci_address)));
        }
        Ok(out)
    }

    /// With coarse-grained RTD3 an open client may keep the GPU awake, so
    /// the caller shuts NVML down once every NVIDIA GPU rests or sleeps.
    /// Fine-grained RTD3 keeps the session open.
    pub fn rest(&mut self, coarse_grained: bool) {
        if coarse_grained && self.open {
            self.close();
        }
    }

    /// Shuts NVML down (this wakes a sleeping GPU once).
    pub fn close(&mut self) {
        if self.open {
            self.api.shutdown();
            self.open = false;
            self.handles.clear();
        }
    }

    fn read(&mut self, pci: &str) -> NvmlMetrics {
        let mut metrics = NvmlMetrics::default();
        let device = match self.handles.get(pci) {
            Some(id) => *id,
            None => match self.api.handle_by_bus_id(pci) {
                Ok(id) => {
                    self.handles.insert(pci.to_string(), id);
                    id
                }
                Err(fault) => {
                    let mut f = Faults::default();
                    f.note(&self.api, fault);
                    return f.finish(metrics);
                }
            },
        };
        let mut faults = Faults::default();
        let api = &mut self.api;
        metrics.load_percent = faults.take(api, |a| a.utilization(device)).map(percent);
        if !faults.lost {
            metrics.encoder_percent = faults
                .take(api, |a| a.encoder_utilization(device))
                .map(percent);
        }
        if !faults.lost {
            metrics.decoder_percent = faults
                .take(api, |a| a.decoder_utilization(device))
                .map(percent);
        }
        if !faults.lost {
            // The v2 struct leaves reserved memory out of `used`, as
            // nvidia-smi shows; the plain one answers where v2 does not.
            let memory = match api.memory_v2(device) {
                Ok(m) => Some(m),
                Err(NvmlFault::Code(NVML_ERROR_GPU_IS_LOST)) => {
                    faults.lost = true;
                    None
                }
                Err(_) => faults.take(api, |a| a.memory_v1(device)),
            };
            if let Some(m) = memory {
                metrics.memory_used_bytes = Some(m.used);
                metrics.memory_total_bytes = Some(m.total);
            }
        }
        if !faults.lost {
            let temperature = match api.temperature(device) {
                Ok(t) => Some(t),
                Err(NvmlFault::Missing) => faults.take(api, |a| a.temperature_v(device)),
                Err(fault) => {
                    faults.note(api, fault);
                    None
                }
            };
            metrics.temperature_c = temperature.map(f64::from);
        }
        if !faults.lost {
            metrics.power_watts = faults
                .take(api, |a| a.power_milliwatts(device))
                .map(|mw| f64::from(mw) / 1000.0);
        }
        if !faults.lost {
            metrics.clock_mhz = faults.take(api, |a| a.graphics_clock_mhz(device));
        }
        if !faults.lost {
            metrics.encoder_sessions = faults.take(api, |a| a.encoder_sessions(device));
        }
        if faults.lost {
            self.handles.remove(pci);
        }
        faults.finish(metrics)
    }
}

/// What the failing calls of one GPU add up to.
#[derive(Default)]
struct Faults {
    lost: bool,
    error: Option<String>,
}

impl Faults {
    fn note<A: NvmlApi>(&mut self, api: &A, fault: NvmlFault) {
        match fault {
            // Left null without a message.
            NvmlFault::Missing | NvmlFault::Code(NVML_ERROR_NOT_SUPPORTED) => {}
            NvmlFault::Code(NVML_ERROR_GPU_IS_LOST) => self.lost = true,
            NvmlFault::Code(code) => {
                self.error.get_or_insert_with(|| api.describe(code));
            }
            NvmlFault::Library(message) => {
                self.error.get_or_insert(message);
            }
        }
    }

    fn take<A: NvmlApi, T>(
        &mut self,
        api: &mut A,
        call: impl FnOnce(&mut A) -> Query<T>,
    ) -> Option<T> {
        match call(api) {
            Ok(value) => Some(value),
            Err(fault) => {
                self.note(api, fault);
                None
            }
        }
    }

    fn finish(self, mut metrics: NvmlMetrics) -> NvmlMetrics {
        if self.lost {
            return NvmlMetrics {
                unavailable: Some(LOST.to_string()),
                ..NvmlMetrics::default()
            };
        }
        metrics.error = self.error;
        metrics
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use super::*;

    /// What a scripted GPU answers.
    #[derive(Clone)]
    struct Script {
        utilization: Query<u32>,
        encoder: Query<u32>,
        decoder: Query<u32>,
        memory_v2: Query<MemoryInfo>,
        memory_v1: Query<MemoryInfo>,
        temperature: Query<i32>,
        temperature_v: Query<i32>,
        power: Query<u32>,
        clock: Query<u32>,
        sessions: Query<u32>,
    }

    impl Script {
        fn full() -> Self {
            Self {
                utilization: Ok(9),
                encoder: Ok(6),
                decoder: Ok(0),
                memory_v2: Ok(MemoryInfo {
                    total: 6 << 30,
                    used: 210 << 20,
                }),
                memory_v1: Ok(MemoryInfo {
                    total: 6 << 30,
                    used: 230 << 20,
                }),
                temperature: Ok(52),
                temperature_v: Ok(51),
                power: Ok(21_400),
                clock: Ok(1455),
                sessions: Ok(2),
            }
        }
    }

    /// A fake that answers per bus id and records every call.
    struct FakeNvml {
        gpus: HashMap<String, Script>,
        order: Vec<String>,
        calls: Rc<RefCell<Vec<String>>>,
        init: Query<()>,
    }

    impl FakeNvml {
        fn new(gpus: &[(&str, Script)]) -> (Self, Rc<RefCell<Vec<String>>>) {
            let calls = Rc::new(RefCell::new(Vec::new()));
            let fake = Self {
                gpus: gpus
                    .iter()
                    .map(|(a, s)| (a.to_string(), s.clone()))
                    .collect(),
                order: Vec::new(),
                calls: calls.clone(),
                init: Ok(()),
            };
            (fake, calls)
        }

        fn script(&self, device: DeviceId) -> &Script {
            &self.gpus[&self.order[device]]
        }

        fn log(&self, call: &str, device: DeviceId) {
            self.calls
                .borrow_mut()
                .push(format!("{call} {}", self.order[device]));
        }
    }

    macro_rules! scripted {
        ($name:ident, $field:ident, $ty:ty) => {
            fn $name(&mut self, device: DeviceId) -> Query<$ty> {
                self.log(stringify!($name), device);
                self.script(device).$field.clone()
            }
        };
    }

    impl NvmlApi for FakeNvml {
        fn init(&mut self) -> Query<()> {
            self.calls.borrow_mut().push("init".into());
            self.init.clone()
        }
        fn handle_by_bus_id(&mut self, bus_id: &str) -> Query<DeviceId> {
            self.calls.borrow_mut().push(format!("handle {bus_id}"));
            if !self.gpus.contains_key(bus_id) {
                return Err(NvmlFault::Code(2));
            }
            self.order.push(bus_id.to_string());
            Ok(self.order.len() - 1)
        }
        scripted!(utilization, utilization, u32);
        scripted!(encoder_utilization, encoder, u32);
        scripted!(decoder_utilization, decoder, u32);
        scripted!(memory_v2, memory_v2, MemoryInfo);
        scripted!(memory_v1, memory_v1, MemoryInfo);
        scripted!(temperature, temperature, i32);
        scripted!(temperature_v, temperature_v, i32);
        scripted!(power_milliwatts, power, u32);
        scripted!(graphics_clock_mhz, clock, u32);
        scripted!(encoder_sessions, sessions, u32);
        fn shutdown(&mut self) {
            self.calls.borrow_mut().push("shutdown".into());
        }
        fn describe(&self, code: i32) -> String {
            match code {
                NVML_ERROR_LIB_RM_VERSION_MISMATCH => MISMATCH.to_string(),
                2 => "Invalid Argument".to_string(),
                9 => "Driver Not Loaded".to_string(),
                code => format!("NVML error {code}"),
            }
        }
    }

    const GPU: &str = "0000:01:00.0";

    fn active(address: &str) -> Wanted {
        Wanted {
            pci_address: address.to_string(),
            active: true,
        }
    }

    fn one(session: &mut Session<FakeNvml>) -> NvmlMetrics {
        let mut out = session.sample(&[active(GPU)]).expect("open");
        assert_eq!(out.len(), 1);
        out.remove(0).1
    }

    #[test]
    fn fake_nvml_fills_every_field() {
        let (fake, calls) = FakeNvml::new(&[(GPU, Script::full())]);
        let mut session = Session::new(fake);
        let m = one(&mut session);
        assert_eq!(m.load_percent, Some(9.0));
        assert_eq!(m.encoder_percent, Some(6.0));
        assert_eq!(m.decoder_percent, Some(0.0));
        assert_eq!(m.memory_used_bytes, Some(210 << 20));
        assert_eq!(m.memory_total_bytes, Some(6 << 30));
        assert_eq!(m.temperature_c, Some(52.0));
        assert_eq!(m.power_watts, Some(21.4));
        assert_eq!(m.clock_mhz, Some(1455));
        assert_eq!(m.encoder_sessions, Some(2));
        assert_eq!((m.unavailable, m.error), (None, None));
        // A second read reuses the handle and the open library.
        one(&mut session);
        let log = calls.borrow();
        assert_eq!(log.iter().filter(|c| c.as_str() == "init").count(), 1);
        assert_eq!(log.iter().filter(|c| c.starts_with("handle")).count(), 1);
        assert!(!log.iter().any(|c| c == "shutdown"));
        assert!(session.is_open());
    }

    #[test]
    fn missing_symbols_leave_fields_null() {
        let mut script = Script::full();
        script.decoder = Err(NvmlFault::Missing);
        script.power = Err(NvmlFault::Missing);
        script.memory_v2 = Err(NvmlFault::Missing);
        script.memory_v1 = Err(NvmlFault::Missing);
        script.temperature = Err(NvmlFault::Missing);
        script.temperature_v = Err(NvmlFault::Missing);
        let (fake, _) = FakeNvml::new(&[(GPU, script)]);
        let m = one(&mut Session::new(fake));
        assert_eq!(m.decoder_percent, None);
        assert_eq!(m.power_watts, None);
        assert_eq!((m.memory_used_bytes, m.memory_total_bytes), (None, None));
        assert_eq!(m.temperature_c, None);
        assert_eq!(m.load_percent, Some(9.0), "the rest still reads");
        assert_eq!(m.error, None, "a missing symbol is not an error");
    }

    #[test]
    fn not_supported_is_quiet() {
        let mut script = Script::full();
        script.power = Err(NvmlFault::Code(NVML_ERROR_NOT_SUPPORTED));
        script.encoder = Err(NvmlFault::Code(NVML_ERROR_NOT_SUPPORTED));
        let (fake, _) = FakeNvml::new(&[(GPU, script.clone())]);
        let m = one(&mut Session::new(fake));
        assert_eq!((m.power_watts, m.encoder_percent), (None, None));
        assert_eq!((m.unavailable.as_deref(), m.error.as_deref()), (None, None));
        assert_eq!(m.clock_mhz, Some(1455));

        // Any other code leaves the field null and keeps the first message.
        script.clock = Err(NvmlFault::Code(2));
        script.sessions = Err(NvmlFault::Code(9));
        let (fake, _) = FakeNvml::new(&[(GPU, script)]);
        let m = one(&mut Session::new(fake));
        assert_eq!(m.clock_mhz, None);
        assert_eq!(m.error.as_deref(), Some("Invalid Argument"));
        assert_eq!(m.unavailable, None);
        assert_eq!(m.load_percent, Some(9.0));
    }

    #[test]
    fn a_lost_gpu_is_unavailable() {
        let mut script = Script::full();
        script.encoder = Err(NvmlFault::Code(NVML_ERROR_GPU_IS_LOST));
        let (fake, calls) = FakeNvml::new(&[(GPU, script)]);
        let mut session = Session::new(fake);
        let m = one(&mut session);
        assert_eq!(m.unavailable.as_deref(), Some("the GPU fell off the bus"));
        assert_eq!(m.load_percent, None, "nothing else is trusted");
        assert!(
            !calls.borrow().iter().any(|c| c.starts_with("decoder")),
            "no more calls to a lost GPU"
        );
        // The handle is looked up again next time.
        one(&mut session);
        let handles = calls
            .borrow()
            .iter()
            .filter(|c| c.starts_with("handle"))
            .count();
        assert_eq!(handles, 2);

        // Version mismatch at init: every GPU is unavailable with the
        // wording of phase 1, and NVML stays closed.
        let (mut fake, _) = FakeNvml::new(&[(GPU, Script::full())]);
        fake.init = Err(NvmlFault::Code(NVML_ERROR_LIB_RM_VERSION_MISMATCH));
        let mut session = Session::new(fake);
        let err = session.sample(&[active(GPU)]).unwrap_err();
        assert_eq!(err, "driver/library version mismatch");
        assert!(!session.is_open());
        // A missing library.
        let (mut fake, _) = FakeNvml::new(&[(GPU, Script::full())]);
        fake.init = Err(NvmlFault::Library(NOT_INSTALLED.to_string()));
        let err = Session::new(fake).sample(&[active(GPU)]).unwrap_err();
        assert_eq!(err, "libnvidia-ml.so.1 is not installed");
        // A handle that NVML refuses is an error for that GPU only.
        let (fake, _) = FakeNvml::new(&[(GPU, Script::full())]);
        let mut session = Session::new(fake);
        let out = session.sample(&[active("0000:09:00.0")]).unwrap();
        assert_eq!(out[0].1.error.as_deref(), Some("Invalid Argument"));
    }

    #[test]
    fn memory_v2_before_v1() {
        let (fake, calls) = FakeNvml::new(&[(GPU, Script::full())]);
        let m = one(&mut Session::new(fake));
        assert_eq!(m.memory_used_bytes, Some(210 << 20), "v2's used");
        assert!(!calls.borrow().iter().any(|c| c.starts_with("memory_v1")));
        // Without v2 (an older driver), v1 answers.
        let mut script = Script::full();
        script.memory_v2 = Err(NvmlFault::Missing);
        let (fake, calls) = FakeNvml::new(&[(GPU, script.clone())]);
        let m = one(&mut Session::new(fake));
        assert_eq!(m.memory_used_bytes, Some(230 << 20));
        assert!(calls.borrow().iter().any(|c| c.starts_with("memory_v1")));
        // So does a v2 call that the driver refuses.
        script.memory_v2 = Err(NvmlFault::Code(25));
        let (fake, _) = FakeNvml::new(&[(GPU, script)]);
        assert_eq!(
            one(&mut Session::new(fake)).memory_used_bytes,
            Some(230 << 20)
        );
        // The temperature falls back to the V call the same way.
        let mut script = Script::full();
        script.temperature = Err(NvmlFault::Missing);
        let (fake, _) = FakeNvml::new(&[(GPU, script)]);
        assert_eq!(one(&mut Session::new(fake)).temperature_c, Some(51.0));
    }

    #[test]
    fn struct_versions_and_sizes() {
        assert_eq!(std::mem::size_of::<NvmlMemoryV2>(), 40);
        assert_eq!(std::mem::size_of::<NvmlTemperatureV1>(), 12);
        assert_eq!(std::mem::size_of::<NvmlUtilization>(), 8);
        assert_eq!(MEMORY_V2_VERSION, 40 | 2 << 24);
        assert_eq!(MEMORY_V2_VERSION, 0x0200_0028);
        assert_eq!(TEMPERATURE_V1_VERSION, 12 | 1 << 24);
        assert_eq!(TEMPERATURE_V1_VERSION, 0x0100_000c);
        assert_eq!(std::mem::offset_of!(NvmlMemoryV2, used), 32);
        assert_eq!(std::mem::offset_of!(NvmlTemperatureV1, temperature), 8);
    }

    #[test]
    fn the_session_opens_only_for_an_awake_gpu() {
        let (fake, calls) = FakeNvml::new(&[(GPU, Script::full())]);
        let mut session = Session::new(fake);
        let asleep = Wanted {
            pci_address: GPU.into(),
            active: false,
        };
        // Asleep, or nothing wanted: no init, no handle, no query.
        assert!(session
            .sample(std::slice::from_ref(&asleep))
            .unwrap()
            .is_empty());
        assert!(session.sample(&[]).unwrap().is_empty());
        assert!(calls.borrow().is_empty(), "{:?}", calls.borrow());
        assert!(!session.is_open());
        // Awake: it opens and reads.
        assert_eq!(session.sample(&[active(GPU)]).unwrap().len(), 1);
        assert!(session.is_open());
        // A GPU without a handle is not looked up while it sleeps.
        let (fake, calls) =
            FakeNvml::new(&[(GPU, Script::full()), ("0000:02:00.0", Script::full())]);
        let mut session = Session::new(fake);
        let other = Wanted {
            pci_address: "0000:02:00.0".into(),
            active: false,
        };
        let out = session.sample(&[active(GPU), other.clone()]).unwrap();
        assert_eq!(out.len(), 1);
        assert!(!calls.borrow().iter().any(|c| c.contains("0000:02")));
    }

    #[test]
    fn coarse_rtd3_closes_the_session_while_all_rest() {
        let (fake, calls) = FakeNvml::new(&[(GPU, Script::full())]);
        let mut session = Session::new(fake);
        one(&mut session);
        // Fine-grained: stays open.
        session.rest(false);
        assert!(session.is_open());
        // Coarse-grained: shut down, and open again when a GPU is active.
        session.rest(true);
        assert!(!session.is_open());
        assert_eq!(
            calls.borrow().iter().filter(|c| *c == "shutdown").count(),
            1
        );
        session.rest(true);
        assert_eq!(
            calls.borrow().iter().filter(|c| *c == "shutdown").count(),
            1
        );
        one(&mut session);
        assert!(session.is_open());
        let log = calls.borrow();
        assert_eq!(log.iter().filter(|c| *c == "init").count(), 2);
        assert_eq!(log.iter().filter(|c| c.starts_with("handle")).count(), 2);
    }

    #[test]
    fn a_missing_library_is_reported() {
        let mut nvml = RealNvml::with_library(c"libnvidia-ml-not-here.so.9");
        assert_eq!(
            nvml.init(),
            Err(NvmlFault::Library(NOT_INSTALLED.to_string()))
        );
        let mut session = Session::new(nvml);
        let err = session.sample(&[active(GPU)]).unwrap_err();
        assert_eq!(err, NOT_INSTALLED);
        assert!(!session.is_open());
    }

    /// As root, on a server with an NVIDIA GPU. NVML's init wakes a sleeping
    /// GPU once; it only reads.
    /// `cargo test --lib hardware::nvml -- --ignored nvml_metrics_on_this_server`
    #[test]
    #[ignore = "needs root, an NVIDIA GPU and its driver; wakes the GPU once"]
    fn nvml_metrics_on_this_server() {
        let gpus = crate::hardware::gpu::read(std::path::Path::new("/"));
        let gpu = gpus
            .iter()
            .find(|g| g.driver.as_deref() == Some("nvidia"))
            .expect("an NVIDIA GPU");
        let mut session = Session::new(RealNvml::new());
        let out = session
            .sample(&[active(&gpu.pci_address)])
            .expect("NVML opens");
        let (address, m) = &out[0];
        println!("{address}: {m:#?}");
        assert_eq!(address, &gpu.pci_address);
        assert_eq!((m.unavailable.as_deref(), m.error.as_deref()), (None, None));
        assert!(m.memory_total_bytes.unwrap() > 1 << 30);
        assert!(m.memory_used_bytes.unwrap() <= m.memory_total_bytes.unwrap());
        assert!((-40.0..=150.0).contains(&m.temperature_c.unwrap()));
        assert!((0.0..=100.0).contains(&m.load_percent.unwrap()));
        assert!(m.encoder_percent.is_some() && m.decoder_percent.is_some());
        session.close();
        assert!(!session.is_open());
    }
}
