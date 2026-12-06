//! NVML and V4L2 capability queries. This code opens devices and loads a
//! vendor library, so it runs only inside the probe's transient units
//! (`rast hardware nvml`, `rast hardware v4l2 videoN…`), never in the root
//! helper or `rast.service` (`docs/BROWSER-DESIGN.md` §15.6).
//!
//! NVML is loaded with `dlopen("libnvidia-ml.so.1")` through `libc`: no
//! extra crate. A missing symbol leaves its field null. The GPU UUID is
//! never read.

use std::{
    ffi::{c_char, c_int, c_void, CStr},
    fs, io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

use serde::{Deserialize, Serialize};

use super::V4l2Node;

/// The shape of both answers; raised when they change.
pub const INSPECT_FORMAT: u32 = 1;
const NVML_LIBRARY: &CStr = c"libnvidia-ml.so.1";

// --------------------------------------------------------------- NVML

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncoderCapacity {
    pub h264: Option<u32>,
    pub hevc: Option<u32>,
    pub av1: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NvmlGpu {
    pub pci_address: Option<String>,
    pub name: Option<String>,
    pub memory_total_bytes: Option<u64>,
    pub encoder_sessions: Option<u32>,
    pub encoder_capacity: EncoderCapacity,
}

/// What `rast hardware nvml` prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NvmlReport {
    pub format: u32,
    pub driver_version: Option<String>,
    pub nvml_version: Option<String>,
    pub cuda_version: Option<String>,
    pub gpus: Vec<NvmlGpu>,
    pub error: Option<String>,
}

impl NvmlReport {
    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            format: INSPECT_FORMAT,
            driver_version: None,
            nvml_version: None,
            cuda_version: None,
            gpus: Vec::new(),
            error: Some(error.into()),
        }
    }
}

/// `00000000:01:00.0` as `0000:01:00.0` (NVML pads the domain to 8 digits).
pub fn normalise_bus_id(bus_id: &str) -> String {
    let bus_id = bus_id.trim().to_ascii_lowercase();
    match bus_id.split_once(':') {
        Some((domain, rest)) if domain.len() > 4 => {
            format!("{}:{rest}", &domain[domain.len() - 4..])
        }
        _ => bus_id,
    }
}

/// `13020` as `13.2`.
fn cuda_text(version: c_int) -> String {
    format!("{}.{}", version / 1000, (version % 1000) / 10)
}

const NVML_ERROR_LIB_RM_VERSION_MISMATCH: c_int = 18;
const NVML_ENCODER_QUERY_H264: c_int = 0;
const NVML_ENCODER_QUERY_HEVC: c_int = 1;
const NVML_ENCODER_QUERY_AV1: c_int = 2;

type Device = *mut c_void;

#[repr(C)]
struct NvmlPciInfo {
    bus_id_legacy: [c_char; 16],
    domain: u32,
    bus: u32,
    device: u32,
    pci_device_id: u32,
    pci_sub_system_id: u32,
    bus_id: [c_char; 32],
}

#[repr(C)]
#[derive(Default)]
struct NvmlMemory {
    total: u64,
    free: u64,
    used: u64,
}

/// A library handle that closes on drop.
struct Library(*mut c_void);

impl Library {
    fn open(name: &CStr) -> Option<Self> {
        // SAFETY: `name` is a NUL-terminated string; dlopen has no other input.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        (!handle.is_null()).then(|| Self(handle))
    }

    fn symbol(&self, name: &CStr) -> Option<*mut c_void> {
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
            unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
        })
    };
}

fn text_from(buf: &[c_char]) -> Option<String> {
    let bytes: Vec<u8> = buf
        .iter()
        .take_while(|c| **c != 0)
        .map(|c| *c as u8)
        .collect();
    let text = String::from_utf8_lossy(&bytes).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// Reads NVML's answer through `libnvidia-ml.so.1`.
pub fn nvml_report() -> NvmlReport {
    nvml_report_from(NVML_LIBRARY)
}

/// As `nvml_report`, with the library name given (tests name a missing one).
pub(crate) fn nvml_report_from(library: &CStr) -> NvmlReport {
    let Some(lib) = Library::open(library) else {
        return NvmlReport::failed("libnvidia-ml.so.1 is not installed");
    };
    type Init = unsafe extern "C" fn() -> c_int;
    type Shutdown = unsafe extern "C" fn() -> c_int;
    type ErrorString = unsafe extern "C" fn(c_int) -> *const c_char;
    type GetText = unsafe extern "C" fn(*mut c_char, u32) -> c_int;
    type GetCuda = unsafe extern "C" fn(*mut c_int) -> c_int;
    type GetCount = unsafe extern "C" fn(*mut u32) -> c_int;
    type GetHandle = unsafe extern "C" fn(u32, *mut Device) -> c_int;
    type GetPci = unsafe extern "C" fn(Device, *mut NvmlPciInfo) -> c_int;
    type GetName = unsafe extern "C" fn(Device, *mut c_char, u32) -> c_int;
    type GetMemory = unsafe extern "C" fn(Device, *mut NvmlMemory) -> c_int;
    type GetCapacity = unsafe extern "C" fn(Device, c_int, *mut u32) -> c_int;
    type GetStats = unsafe extern "C" fn(Device, *mut u32, *mut u32, *mut u32) -> c_int;

    let Some(init) = symbol!(lib, c"nvmlInit_v2", Init) else {
        return NvmlReport::failed("libnvidia-ml.so.1 has no nvmlInit_v2");
    };
    let shutdown = symbol!(lib, c"nvmlShutdown", Shutdown);
    let error_string = symbol!(lib, c"nvmlErrorString", ErrorString);
    let describe = |code: c_int| -> String {
        if code == NVML_ERROR_LIB_RM_VERSION_MISMATCH {
            return "driver/library version mismatch".to_string();
        }
        if let Some(f) = error_string {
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
    };

    // SAFETY: every call below follows NVML's C signatures, with buffers
    // at least as large as the lengths passed.
    let code = unsafe { init() };
    if code != 0 {
        return NvmlReport::failed(describe(code));
    }

    let mut report = NvmlReport {
        format: INSPECT_FORMAT,
        driver_version: None,
        nvml_version: None,
        cuda_version: None,
        gpus: Vec::new(),
        error: None,
    };
    let text = |f: Option<GetText>| -> Option<String> {
        let f = f?;
        let mut buf = [0 as c_char; 96];
        (unsafe { f(buf.as_mut_ptr(), buf.len() as u32) } == 0)
            .then(|| text_from(&buf))
            .flatten()
    };
    report.driver_version = text(symbol!(lib, c"nvmlSystemGetDriverVersion", GetText));
    report.nvml_version = text(symbol!(lib, c"nvmlSystemGetNVMLVersion", GetText));
    if let Some(f) = symbol!(lib, c"nvmlSystemGetCudaDriverVersion_v2", GetCuda) {
        let mut version: c_int = 0;
        if unsafe { f(&mut version) } == 0 && version > 0 {
            report.cuda_version = Some(cuda_text(version));
        }
    }

    let count_fn = symbol!(lib, c"nvmlDeviceGetCount_v2", GetCount);
    let handle_fn = symbol!(lib, c"nvmlDeviceGetHandleByIndex_v2", GetHandle);
    let pci_fn = symbol!(lib, c"nvmlDeviceGetPciInfo_v3", GetPci);
    let name_fn = symbol!(lib, c"nvmlDeviceGetName", GetName);
    let memory_fn = symbol!(lib, c"nvmlDeviceGetMemoryInfo", GetMemory);
    let capacity_fn = symbol!(lib, c"nvmlDeviceGetEncoderCapacity", GetCapacity);
    let stats_fn = symbol!(lib, c"nvmlDeviceGetEncoderStats", GetStats);

    if let (Some(count_fn), Some(handle_fn)) = (count_fn, handle_fn) {
        let mut count = 0u32;
        let code = unsafe { count_fn(&mut count) };
        if code != 0 {
            report.error = Some(describe(code));
        }
        for index in 0..count.min(16) {
            let mut device: Device = std::ptr::null_mut();
            if unsafe { handle_fn(index, &mut device) } != 0 || device.is_null() {
                continue;
            }
            let mut gpu = NvmlGpu::default();
            if let Some(f) = pci_fn {
                // SAFETY: an all-zero NvmlPciInfo is valid plain data.
                let mut pci: NvmlPciInfo = unsafe { std::mem::zeroed() };
                if unsafe { f(device, &mut pci) } == 0 {
                    gpu.pci_address = text_from(&pci.bus_id).map(|s| normalise_bus_id(&s));
                }
            }
            if let Some(f) = name_fn {
                let mut buf = [0 as c_char; 96];
                if unsafe { f(device, buf.as_mut_ptr(), buf.len() as u32) } == 0 {
                    gpu.name = text_from(&buf);
                }
            }
            if let Some(f) = memory_fn {
                let mut memory = NvmlMemory::default();
                if unsafe { f(device, &mut memory) } == 0 {
                    gpu.memory_total_bytes = Some(memory.total);
                }
            }
            if let Some(f) = capacity_fn {
                let query = |kind: c_int| -> Option<u32> {
                    let mut value = 0u32;
                    (unsafe { f(device, kind, &mut value) } == 0).then_some(value)
                };
                gpu.encoder_capacity = EncoderCapacity {
                    h264: query(NVML_ENCODER_QUERY_H264),
                    hevc: query(NVML_ENCODER_QUERY_HEVC),
                    av1: query(NVML_ENCODER_QUERY_AV1),
                };
            }
            if let Some(f) = stats_fn {
                let (mut sessions, mut fps, mut latency) = (0u32, 0u32, 0u32);
                if unsafe { f(device, &mut sessions, &mut fps, &mut latency) } == 0 {
                    gpu.encoder_sessions = Some(sessions);
                }
            }
            report.gpus.push(gpu);
        }
    }
    if let Some(f) = shutdown {
        unsafe { f() };
    }
    report
}

// --------------------------------------------------------------- V4L2

const fn ioc(dir: u32, kind: u8, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((kind as u32) << 8) | nr
}
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

#[repr(C)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

#[repr(C)]
struct V4l2FmtDesc {
    index: u32,
    kind: u32,
    flags: u32,
    description: [u8; 32],
    pixelformat: u32,
    mbus_code: u32,
    reserved: [u32; 3],
}

/// `VIDIOC_QUERYCAP`: `_IOR('V', 0, struct v4l2_capability)`.
pub const VIDIOC_QUERYCAP: u32 = ioc(IOC_READ, b'V', 0, std::mem::size_of::<V4l2Capability>());
/// `VIDIOC_ENUM_FMT`: `_IOWR('V', 2, struct v4l2_fmtdesc)`.
pub const VIDIOC_ENUM_FMT: u32 = ioc(
    IOC_READ | IOC_WRITE,
    b'V',
    2,
    std::mem::size_of::<V4l2FmtDesc>(),
);

const CAP_DEVICE_CAPS: u32 = 0x8000_0000;
const CAP_VIDEO_M2M_MPLANE: u32 = 0x4000;
const CAP_VIDEO_M2M: u32 = 0x8000;
const BUF_CAPTURE: u32 = 1;
const BUF_OUTPUT: u32 = 2;
const BUF_CAPTURE_MPLANE: u32 = 9;
const BUF_OUTPUT_MPLANE: u32 = 10;
/// Formats are listed up to this index.
const MAX_FORMATS: u32 = 64;
/// Compressed formats worth reporting; the raw ones of the other queue are
/// left out.
const COMPRESSED: [&str; 10] = [
    "H264", "HEVC", "AV1F", "VP80", "VP90", "MPG2", "MPG4", "H263", "JPEG", "MJPG",
];

/// A fourcc as text: `0x34363248` is `H264`.
pub fn fourcc_text(fourcc: u32) -> String {
    fourcc
        .to_le_bytes()
        .iter()
        .map(|b| {
            if b.is_ascii_graphic() {
                *b as char
            } else {
                '?'
            }
        })
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct V4l2Info {
    pub node: String,
    pub card: Option<String>,
    pub driver: Option<String>,
    pub m2m: bool,
    pub encodes: Vec<String>,
    pub decodes: Vec<String>,
}

/// What `rast hardware v4l2` prints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct V4l2Answer {
    pub format: u32,
    pub nodes: Vec<V4l2Info>,
}

/// Fills the inventory's nodes with the unit's answer.
pub fn merge_v4l2(nodes: &mut [V4l2Node], info: &[V4l2Info]) {
    for item in info {
        if let Some(node) = nodes.iter_mut().find(|n| n.node == item.node) {
            node.m2m = Some(item.m2m);
            node.encodes = Some(item.encodes.clone());
            node.decodes = Some(item.decodes.clone());
        }
    }
}

/// `video` plus 1 to 3 digits.
pub fn valid_video_name(name: &str) -> bool {
    name.strip_prefix("video")
        .is_some_and(|d| (1..=3).contains(&d.len()) && d.bytes().all(|b| b.is_ascii_digit()))
}

fn cstr_text(bytes: &[u8]) -> Option<String> {
    let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
    let text = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
    (!text.is_empty()).then_some(text)
}

fn ioctl<T>(fd: &OwnedFd, request: u32, arg: &mut T) -> io::Result<()> {
    // SAFETY: `arg` points to a live value of the type the request expects.
    let code = unsafe { libc::ioctl(fd.as_raw_fd(), request as _, arg as *mut T) };
    if code < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn open_node(path: &str) -> io::Result<OwnedFd> {
    let c =
        std::ffi::CString::new(path).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    // SAFETY: `c` is NUL-terminated; the descriptor is owned right away.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDWR | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn formats(fd: &OwnedFd, kind: u32) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for index in 0..MAX_FORMATS {
        // SAFETY: an all-zero v4l2_fmtdesc is valid plain data.
        let mut desc: V4l2FmtDesc = unsafe { std::mem::zeroed() };
        desc.index = index;
        desc.kind = kind;
        if ioctl(fd, VIDIOC_ENUM_FMT, &mut desc).is_err() {
            break; // EINVAL ends the list
        }
        let text = fourcc_text(desc.pixelformat);
        if COMPRESSED.contains(&text.as_str()) && !out.contains(&text) {
            out.push(text);
        }
    }
    out
}

/// Asks one node for its capabilities and compressed formats.
pub fn inspect_node(name: &str) -> io::Result<V4l2Info> {
    if !valid_video_name(name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a video node name",
        ));
    }
    let node = format!("/dev/{name}");
    let fd = open_node(&node)?;
    // SAFETY: an all-zero v4l2_capability is valid plain data.
    let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
    ioctl(&fd, VIDIOC_QUERYCAP, &mut cap)?;
    let caps = if cap.capabilities & CAP_DEVICE_CAPS != 0 {
        cap.device_caps
    } else {
        cap.capabilities
    };
    let mplane = caps & CAP_VIDEO_M2M_MPLANE != 0;
    let m2m = mplane || caps & CAP_VIDEO_M2M != 0;
    let (capture, output) = if mplane {
        (BUF_CAPTURE_MPLANE, BUF_OUTPUT_MPLANE)
    } else {
        (BUF_CAPTURE, BUF_OUTPUT)
    };
    let (encodes, decodes) = if m2m {
        (formats(&fd, capture), formats(&fd, output))
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(V4l2Info {
        node,
        card: cstr_text(&cap.card),
        driver: cstr_text(&cap.driver),
        m2m,
        encodes,
        decodes,
    })
}

/// The answer for the named nodes; a node that cannot be opened is left out.
pub fn v4l2_report(names: &[String]) -> V4l2Answer {
    V4l2Answer {
        format: INSPECT_FORMAT,
        nodes: names
            .iter()
            .take(32)
            .filter_map(|n| inspect_node(n).ok())
            .collect(),
    }
}

// ------------------------------------------------------- the commands

/// The commands run only inside a probe unit: the process's cgroup names
/// one. Anything else is refused.
///
/// This guards only against misuse (running the command by hand); it is not
/// a security boundary, since a process can start a unit of that name
/// itself.
pub fn in_probe_unit() -> bool {
    fs::read_to_string("/proc/self/cgroup")
        .map(|s| s.lines().any(probe_unit_line))
        .unwrap_or(false)
}

/// Exactly `0::/system.slice/rast-hwprobe-<scan>-<nn>.service`.
fn probe_unit_line(line: &str) -> bool {
    line.strip_prefix("0::/system.slice/")
        .and_then(|rest| rest.strip_suffix(".service"))
        .is_some_and(super::video::valid_unit_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_probe_unit_cgroup_line_matches() {
        let good = "0::/system.slice/rast-hwprobe-69322e1a1b2c0102-03.service";
        assert!(probe_unit_line(good));
        for bad in [
            "0::/user.slice/user-1000.slice/user@1000.service/app.slice/rast-hwprobe-1-01.service",
            "0::/user.slice/user-1000.slice/user@1000.service",
            "0::/system.slice/rast-hwprobe-1-01.service/extra",
            "0::/system.slice/x/rast-hwprobe-1-01.service",
            "1::/system.slice/rast-hwprobe-1-01.service",
            "0::/system.slice/rast-hwprobe-1-1.service",
            "0::/system.slice/rast-hwprobe--01.service",
            "0::/system.slice/rast-hwprobe-1-01.scope",
            "0::/rast-hwprobe-1-01.service",
            "",
        ] {
            assert!(!probe_unit_line(bad), "{bad}");
        }
    }

    #[test]
    fn missing_nvml_reads_as_not_installed() {
        let report = nvml_report_from(c"libnvidia-ml-not-here.so.9");
        assert_eq!(
            report.error.as_deref(),
            Some("libnvidia-ml.so.1 is not installed")
        );
        assert!(report.gpus.is_empty() && report.driver_version.is_none());
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["format"], 1);
        assert!(json["driverVersion"].is_null());
    }

    #[test]
    fn bus_ids_are_normalised() {
        assert_eq!(normalise_bus_id("00000000:01:00.0"), "0000:01:00.0");
        assert_eq!(normalise_bus_id("0000:01:00.0"), "0000:01:00.0");
        assert_eq!(normalise_bus_id("00000000:AF:00.1\n"), "0000:af:00.1");
        assert_eq!(normalise_bus_id("odd"), "odd");
        assert_eq!(cuda_text(13020), "13.2");
        assert_eq!(cuda_text(12040), "12.4");
    }

    #[test]
    fn v4l2_ioctl_numbers_and_fourccs() {
        assert_eq!(std::mem::size_of::<V4l2Capability>(), 104);
        assert_eq!(std::mem::size_of::<V4l2FmtDesc>(), 64);
        assert_eq!(VIDIOC_QUERYCAP, 0x8068_5600);
        assert_eq!(VIDIOC_ENUM_FMT, 0xc040_5602);
        assert_eq!(fourcc_text(u32::from_le_bytes(*b"H264")), "H264");
        assert_eq!(fourcc_text(u32::from_le_bytes(*b"HEVC")), "HEVC");
        assert_eq!(fourcc_text(0x3231_5559), "YU12");
        assert_eq!(fourcc_text(0), "????");
        assert!(valid_video_name("video11"));
        for bad in [
            "video",
            "video1234",
            "video1a",
            "/dev/video1",
            "../video1",
            "vid1",
        ] {
            assert!(!valid_video_name(bad), "{bad}");
        }
        assert!(inspect_node("../etc").is_err());

        let mut nodes = vec![
            V4l2Node {
                node: "/dev/video11".into(),
                ..V4l2Node::default()
            },
            V4l2Node {
                node: "/dev/video0".into(),
                camera: true,
                ..V4l2Node::default()
            },
        ];
        merge_v4l2(
            &mut nodes,
            &[V4l2Info {
                node: "/dev/video11".into(),
                card: None,
                driver: None,
                m2m: true,
                encodes: vec!["H264".into()],
                decodes: vec![],
            }],
        );
        assert_eq!(nodes[0].m2m, Some(true));
        assert_eq!(nodes[0].encodes.as_deref(), Some(&["H264".to_string()][..]));
        assert_eq!(nodes[1].m2m, None);
    }

    #[test]
    fn the_commands_refuse_outside_a_unit() {
        // Test runs are not in a rast-hwprobe unit.
        assert!(!in_probe_unit());
    }

    /// By hand: `cargo test --lib hardware -- --ignored nvml_on_this_server`
    /// on a server with an NVIDIA GPU.
    #[test]
    #[ignore = "needs an NVIDIA GPU and its driver"]
    fn nvml_on_this_server() {
        let report = nvml_report();
        assert_eq!(report.error, None, "{report:?}");
        let module = fs::read_to_string("/sys/module/nvidia/version").unwrap();
        assert_eq!(report.driver_version.as_deref(), Some(module.trim()));
        assert!(report.nvml_version.is_some());
        assert!(report.cuda_version.is_some());
        let gpu = &report.gpus[0];
        assert!(gpu.name.as_deref().is_some_and(|n| n.contains("NVIDIA")));
        assert!(gpu.memory_total_bytes.unwrap() > 1 << 30);
        assert!(gpu
            .pci_address
            .as_deref()
            .is_some_and(crate::hardware::gpu::is_pci_address));
        assert!(gpu.encoder_sessions.is_some());
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    }
}
