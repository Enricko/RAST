//! Live GPU readings that need no privilege and wake no GPU: the runtime
//! power state, AMD's load, video memory, temperature and power, Intel's
//! clock and NVIDIA's RTD3 mode (`docs/BROWSER-DESIGN.md` §16.3).
//!
//! Every reader takes a root path (`/` in production, a fixture in tests)
//! and a PCI address, and opens only the attribute files named in the plan.
//! A sleeping device (`power/runtime_status` is `suspended`) is never read:
//! on AMD, sysfs reads take a runtime-PM reference and would wake it.
//! hwmon folders are the device's own `hwmon/hwmon*/`, never
//! `/sys/class/hwmon` by number. Files are capped at 64 KiB and parsed as
//! integers; values are clamped to the bounds of the metrics sample.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use super::{
    detect::{link_name, numbered_entries, read_text, READ_CAP},
    gpu::is_pci_address,
};

/// Percentages are 0–100.
const MAX_PERCENT: i64 = 100;
/// Temperatures in whole degrees, as the sample allows.
const TEMPERATURE_RANGE: (i64, i64) = (-40, 150);
/// Power in watts.
const MAX_WATTS: f64 = 2000.0;
/// Memory sizes in bytes (2^50).
const MAX_BYTES: u64 = 1 << 50;
/// Clocks in MHz.
const MAX_MHZ: u64 = 10_000;

/// A device's runtime power state, from `power/runtime_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeStatus {
    Active,
    Suspended,
    /// `suspending`, `resuming`, `unsupported`, `error` or unknown text.
    Other,
}

/// What `power/` says about a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimePm {
    /// None when the file is missing.
    pub status: Option<RuntimeStatus>,
    /// `power/control` is `auto`: runtime PM is on.
    pub enabled: bool,
}

impl RuntimePm {
    pub fn suspended(&self) -> bool {
        self.status == Some(RuntimeStatus::Suspended)
    }
}

/// NVIDIA's `Runtime D3 status` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rtd3 {
    Disabled,
    Coarse,
    Fine,
}

/// One GPU's values; a field the device or driver does not offer is None.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GpuReading {
    pub pci_address: String,
    /// The device was suspended: nothing else was read.
    pub asleep: bool,
    pub load_percent: Option<f64>,
    /// AMD's `vcn_busy_percent` where the kernel has it.
    pub encoder_percent: Option<f64>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub temperature_c: Option<f64>,
    pub power_watts: Option<f64>,
    pub clock_mhz: Option<u32>,
    /// hwmon's `energy1_input` (µJ), for a power value from two readings.
    pub energy_uj: Option<u64>,
}

impl GpuReading {
    fn new(pci_address: &str) -> Self {
        Self {
            pci_address: pci_address.to_string(),
            ..Self::default()
        }
    }
}

fn device_dir(root: &Path, address: &str) -> Option<PathBuf> {
    is_pci_address(address).then(|| root.join("sys/bus/pci/devices").join(address))
}

fn text(path: &Path) -> Option<String> {
    read_text(path, READ_CAP).map(|s| s.trim().to_string())
}

fn integer(path: &Path) -> Option<i64> {
    text(path)?.parse().ok()
}

fn percent(path: &Path) -> Option<f64> {
    integer(path).map(|v| v.clamp(0, MAX_PERCENT) as f64)
}

fn bytes(path: &Path) -> Option<u64> {
    integer(path).map(|v| (v.max(0) as u64).min(MAX_BYTES))
}

/// The device's runtime power state. Wakes nothing.
pub fn runtime_pm(root: &Path, address: &str) -> RuntimePm {
    let Some(dir) = device_dir(root, address) else {
        return RuntimePm {
            status: None,
            enabled: false,
        };
    };
    let status = text(&dir.join("power/runtime_status")).map(|s| match s.as_str() {
        "active" => RuntimeStatus::Active,
        "suspended" => RuntimeStatus::Suspended,
        _ => RuntimeStatus::Other,
    });
    RuntimePm {
        status,
        enabled: text(&dir.join("power/control")).as_deref() == Some("auto"),
    }
}

/// NVIDIA's RTD3 mode from `proc/driver/nvidia/gpus/<addr>/power`. None
/// when the file or the line is missing. Wakes nothing.
pub fn nvidia_rtd3(root: &Path, address: &str) -> Option<Rtd3> {
    if !is_pci_address(address) {
        return None;
    }
    let path = root
        .join("proc/driver/nvidia/gpus")
        .join(address)
        .join("power");
    let content = read_text(&path, READ_CAP)?;
    let value = content
        .lines()
        .find_map(|l| l.strip_prefix("Runtime D3 status:"))?
        .trim();
    if value.starts_with("Enabled (fine-grained)") {
        Some(Rtd3::Fine)
    } else if value.starts_with("Enabled") {
        Some(Rtd3::Coarse)
    } else {
        Some(Rtd3::Disabled)
    }
}

/// The device's own `hwmon/hwmon<N>` folders, in number order.
fn hwmon_dirs(device: &Path) -> Vec<PathBuf> {
    let base = device.join("hwmon");
    numbered_entries(&base, "hwmon")
        .into_iter()
        .map(|(_, name)| base.join(name))
        .collect()
}

/// A temperature in whole degrees from `temp<N>_input` (m°C): the one whose
/// `temp<N>_label` is `label`, else `fallback` (`temp1_input`) when asked.
fn hwmon_temperature(hwmon: &Path, label: &str, fallback_to_first: bool) -> Option<f64> {
    for n in 1..=16 {
        if text(&hwmon.join(format!("temp{n}_label"))).as_deref() == Some(label) {
            if let Some(v) = integer(&hwmon.join(format!("temp{n}_input"))) {
                return Some(milli_to_degrees(v));
            }
        }
    }
    if fallback_to_first {
        return integer(&hwmon.join("temp1_input")).map(milli_to_degrees);
    }
    None
}

fn milli_to_degrees(milli: i64) -> f64 {
    (milli as f64 / 1000.0).clamp(TEMPERATURE_RANGE.0 as f64, TEMPERATURE_RANGE.1 as f64)
}

fn micro_watts(value: i64) -> f64 {
    (value as f64 / 1_000_000.0).clamp(0.0, MAX_WATTS)
}

fn mhz(value: u64) -> u32 {
    value.min(MAX_MHZ) as u32
}

/// An AMD GPU's values. A suspended device gives `asleep` and nothing else:
/// the reads below would wake it.
pub fn read_amd(root: &Path, address: &str) -> GpuReading {
    let mut reading = GpuReading::new(address);
    let Some(dir) = device_dir(root, address) else {
        return reading;
    };
    if runtime_pm(root, address).suspended() {
        reading.asleep = true;
        return reading;
    }
    reading.load_percent = percent(&dir.join("gpu_busy_percent"));
    reading.encoder_percent = percent(&dir.join("vcn_busy_percent"));
    reading.memory_used_bytes = bytes(&dir.join("mem_info_vram_used"));
    reading.memory_total_bytes = bytes(&dir.join("mem_info_vram_total"));
    for hwmon in hwmon_dirs(&dir) {
        if reading.temperature_c.is_none() {
            reading.temperature_c = hwmon_temperature(&hwmon, "edge", true);
        }
        if reading.power_watts.is_none() {
            reading.power_watts = integer(&hwmon.join("power1_input"))
                .or_else(|| integer(&hwmon.join("power1_average")))
                .map(micro_watts);
        }
        if reading.clock_mhz.is_none() {
            reading.clock_mhz =
                integer(&hwmon.join("freq1_input")).map(|hz| mhz(hz.max(0) as u64 / 1_000_000));
        }
    }
    reading
}

/// An Intel GPU's sysfs values: the clock (i915 `drm/card<N>/gt_act_freq_mhz`,
/// xe `tile0/gt0/freq0/act_freq`) and, on discrete cards, hwmon's `pkg`
/// temperature and `energy1_input`. Integrated GPUs have no temperature
/// or power here. `rc6_residency_ms` is never read: i915 takes a runtime-PM
/// reference for it. A suspended device gives `asleep`.
pub fn read_intel(root: &Path, address: &str) -> GpuReading {
    let mut reading = GpuReading::new(address);
    let Some(dir) = device_dir(root, address) else {
        return reading;
    };
    if runtime_pm(root, address).suspended() {
        reading.asleep = true;
        return reading;
    }
    let clock = match link_name(&dir.join("driver")).as_deref() {
        Some("xe") => integer(&dir.join("tile0/gt0/freq0/act_freq")),
        Some("i915") => {
            let drm = dir.join("drm");
            numbered_entries(&drm, "card")
                .into_iter()
                .find_map(|(_, card)| integer(&drm.join(card).join("gt_act_freq_mhz")))
        }
        _ => None,
    };
    reading.clock_mhz = clock.map(|v| mhz(v.max(0) as u64));
    for hwmon in hwmon_dirs(&dir) {
        if reading.temperature_c.is_none() {
            reading.temperature_c = hwmon_temperature(&hwmon, "pkg", false);
        }
        if reading.energy_uj.is_none() {
            reading.energy_uj = integer(&hwmon.join("energy1_input")).map(|v| v.max(0) as u64);
        }
    }
    reading
}

/// Watts from two `energy1_input` readings (µJ) taken `elapsed` apart.
/// None when the time is zero or the counter went backwards.
pub fn watts_from_energy(previous_uj: u64, now_uj: u64, elapsed: Duration) -> Option<f64> {
    let seconds = elapsed.as_secs_f64();
    if seconds <= 0.0 || now_uj < previous_uj {
        return None;
    }
    Some(((now_uj - previous_uj) as f64 / 1_000_000.0 / seconds).clamp(0.0, MAX_WATTS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::tests::{copy_root, fixture_root};

    const AMD: &str = "0000:03:00.0";
    const AMD_IGPU: &str = "0000:12:00.0";
    const NVIDIA: &str = "0000:01:00.0";

    fn dev(root: &Path, address: &str) -> PathBuf {
        root.join("sys/bus/pci/devices").join(address)
    }

    #[test]
    fn amd_values_from_the_fixture() {
        let r = read_amd(&fixture_root("amd"), AMD);
        assert!(!r.asleep);
        assert_eq!(r.load_percent, Some(37.0));
        assert_eq!(r.encoder_percent, Some(12.0));
        assert_eq!(r.memory_used_bytes, Some(3 << 30));
        assert_eq!(r.memory_total_bytes, Some(8 << 30));
        assert_eq!(r.temperature_c, Some(54.0), "edge, not junction");
        assert_eq!(r.power_watts, Some(48.0));
        assert_eq!(r.clock_mhz, Some(2400));
    }

    #[test]
    fn amd_igpu_reads_power_average_without_vcn() {
        let r = read_amd(&fixture_root("amd"), AMD_IGPU);
        assert_eq!(r.load_percent, Some(3.0));
        assert_eq!(r.encoder_percent, None);
        assert_eq!(r.memory_total_bytes, Some(512 << 20));
        assert_eq!(r.power_watts, Some(12.0));
        assert_eq!(r.temperature_c, None);
        assert_eq!(r.clock_mhz, None);
    }

    #[test]
    fn intel_clock_from_i915_and_xe() {
        let igpu = read_intel(&fixture_root("intel-igpu"), "0000:00:02.0");
        assert_eq!(igpu.clock_mhz, Some(1100));
        assert_eq!(igpu.temperature_c, None, "integrated: no sensor");
        assert_eq!(igpu.energy_uj, None);
        let hybrid = read_intel(&fixture_root("nvidia"), "0000:00:02.0");
        assert_eq!(hybrid.clock_mhz, Some(350), "card1, not numbered card0");
        let xe = read_intel(&fixture_root("intel-xe"), "0000:03:00.0");
        assert_eq!(xe.clock_mhz, Some(300));
        assert_eq!(xe.temperature_c, Some(45.0), "pkg, not vram");
        assert_eq!(xe.energy_uj, Some(123_456_789));
        assert_eq!(xe.load_percent, None);
    }

    #[test]
    fn hwmon_is_the_devices_own() {
        // The fixture's /sys/class/hwmon holds a k10temp at 70 C that no
        // GPU may borrow.
        let root = fixture_root("amd");
        assert!(root.join("sys/class/hwmon/hwmon2/temp1_input").is_file());
        assert_eq!(read_amd(&root, AMD).temperature_c, Some(54.0));
        assert_eq!(read_amd(&root, AMD_IGPU).temperature_c, None);
        let dir = dev(&root, AMD);
        let found = hwmon_dirs(&dir);
        assert_eq!(found.len(), 1);
        assert!(found[0].ends_with("hwmon/hwmon2"));
        // hwmon10 sorts after hwmon2 by number.
        let (_tmp, copy) = copy_root("amd");
        let extra = dev(&copy, AMD).join("hwmon/hwmon10");
        std::fs::create_dir_all(&extra).unwrap();
        let names: Vec<_> = hwmon_dirs(&dev(&copy, AMD))
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["hwmon2", "hwmon10"]);
    }

    #[test]
    fn power_from_energy_deltas() {
        let s = Duration::from_secs(5);
        assert_eq!(watts_from_energy(1_000_000, 51_000_000, s), Some(10.0));
        assert_eq!(watts_from_energy(5, 5, s), Some(0.0));
        assert_eq!(watts_from_energy(10, 5, s), None, "a counter that wrapped");
        assert_eq!(watts_from_energy(1, 2, Duration::ZERO), None);
        assert_eq!(
            watts_from_energy(0, u64::MAX, s),
            Some(MAX_WATTS),
            "clamped"
        );
    }

    #[test]
    fn nvidia_rtd3_mode_from_proc() {
        let root = fixture_root("nvidia");
        assert_eq!(nvidia_rtd3(&root, NVIDIA), Some(Rtd3::Fine));
        assert_eq!(nvidia_rtd3(&root, "0000:09:00.0"), None);
        assert_eq!(nvidia_rtd3(&root, "../x"), None);
        let (_tmp, copy) = copy_root("nvidia");
        let path = copy.join("proc/driver/nvidia/gpus/0000:01:00.0/power");
        for (line, want) in [
            ("Enabled (coarse-grained)", Rtd3::Coarse),
            ("Enabled", Rtd3::Coarse),
            ("Disabled", Rtd3::Disabled),
            ("Not Supported", Rtd3::Disabled),
        ] {
            std::fs::write(&path, format!("Runtime D3 status:  {line}\n")).unwrap();
            assert_eq!(nvidia_rtd3(&copy, NVIDIA), Some(want), "{line}");
        }
        std::fs::write(&path, "Video Memory: Off\n").unwrap();
        assert_eq!(nvidia_rtd3(&copy, NVIDIA), None);
    }

    #[test]
    fn runtime_pm_from_sysfs() {
        let root = fixture_root("nvidia");
        let pm = runtime_pm(&root, NVIDIA);
        assert_eq!(pm.status, Some(RuntimeStatus::Suspended));
        assert!(pm.enabled && pm.suspended());
        let igpu = runtime_pm(&root, "0000:00:02.0");
        assert_eq!(igpu.status, Some(RuntimeStatus::Active));
        assert!(!igpu.suspended());
        let none = runtime_pm(&root, "0000:00:17.0");
        assert_eq!((none.status, none.enabled), (None, false));
        assert_eq!(runtime_pm(&root, "nope").status, None);
        assert!(!runtime_pm(&fixture_root("intel-igpu"), "0000:00:02.0").enabled);
    }

    #[test]
    fn sleeping_devices_are_not_read() {
        let (_tmp, root) = copy_root("amd");
        let dir = dev(&root, AMD);
        std::fs::write(dir.join("power/runtime_status"), "suspended\n").unwrap();
        // Values that would show if the reader opened the files.
        let r = read_amd(&root, AMD);
        assert!(r.asleep);
        assert_eq!(
            GpuReading {
                asleep: true,
                ..GpuReading::new(AMD)
            },
            r
        );
        // The same for Intel.
        let (_tmp, root) = copy_root("intel-xe");
        let dir = dev(&root, "0000:03:00.0");
        std::fs::write(dir.join("power/runtime_status"), "suspended\n").unwrap();
        let r = read_intel(&root, "0000:03:00.0");
        assert!(r.asleep && r.clock_mhz.is_none() && r.energy_uj.is_none());
        // `suspending` is not asleep: the device is still reachable.
        std::fs::write(dir.join("power/runtime_status"), "suspending\n").unwrap();
        assert!(!read_intel(&root, "0000:03:00.0").asleep);
    }

    #[test]
    fn missing_files_leave_fields_null() {
        let (_tmp, root) = copy_root("amd");
        let dir = dev(&root, AMD);
        for f in [
            "gpu_busy_percent",
            "vcn_busy_percent",
            "mem_info_vram_used",
            "mem_info_vram_total",
        ] {
            std::fs::remove_file(dir.join(f)).unwrap();
        }
        std::fs::remove_dir_all(dir.join("hwmon")).unwrap();
        let r = read_amd(&root, AMD);
        assert_eq!(r, GpuReading::new(AMD));
        // A device that is not there, or not a PCI address.
        assert_eq!(
            read_amd(&root, "0000:99:00.0"),
            GpuReading::new("0000:99:00.0")
        );
        assert_eq!(read_amd(&root, "../../etc"), GpuReading::new("../../etc"));
        // No GPU at all.
        let none = fixture_root("no-gpu");
        assert_eq!(read_intel(&none, "0000:00:02.0").clock_mhz, None);
        // Text that is not a number.
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("gpu_busy_percent"), "n/a\n").unwrap();
        assert_eq!(read_amd(&root, AMD).load_percent, None);
        // An unknown driver reads no clock.
        let (_tmp, root) = copy_root("intel-igpu");
        let d = dev(&root, "0000:00:02.0");
        std::fs::remove_file(d.join("driver")).unwrap();
        assert_eq!(read_intel(&root, "0000:00:02.0").clock_mhz, None);
    }

    #[test]
    fn values_are_clamped() {
        let (_tmp, root) = copy_root("amd");
        let dir = dev(&root, AMD);
        let hwmon = dir.join("hwmon/hwmon2");
        std::fs::write(dir.join("gpu_busy_percent"), "250\n").unwrap();
        std::fs::write(dir.join("vcn_busy_percent"), "-4\n").unwrap();
        std::fs::write(dir.join("mem_info_vram_total"), "99999999999999999\n").unwrap();
        std::fs::write(hwmon.join("temp1_input"), "900000\n").unwrap();
        std::fs::write(hwmon.join("power1_input"), "9000000000000\n").unwrap();
        std::fs::write(hwmon.join("freq1_input"), "99000000000000\n").unwrap();
        let r = read_amd(&root, AMD);
        assert_eq!(r.load_percent, Some(100.0));
        assert_eq!(r.encoder_percent, Some(0.0));
        assert_eq!(r.memory_total_bytes, Some(MAX_BYTES));
        assert_eq!(r.temperature_c, Some(150.0));
        assert_eq!(r.power_watts, Some(MAX_WATTS));
        assert_eq!(r.clock_mhz, Some(MAX_MHZ as u32));
        std::fs::write(hwmon.join("temp1_input"), "-90000\n").unwrap();
        assert_eq!(read_amd(&root, AMD).temperature_c, Some(-40.0));
    }
}
