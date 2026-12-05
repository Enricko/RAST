//! Hardware detection: the CPU, memory, GPUs, accelerators, V4L2 devices and
//! disks of the server, read from `/sys` and `/proc` (see
//! `docs/BROWSER-DESIGN.md` §15).
//!
//! Every reader takes a root path: `/` in production,
//! `tests/fixtures/hardware/<case>/root` in tests. Memory is the one input
//! without a root path: sysinfo reads `/proc/meminfo` itself, so tests pass
//! the numbers in. Serial numbers and GPU UUIDs are never read out.

use serde::{Deserialize, Serialize};
use sysinfo::{MemoryRefreshKind, RefreshKind, System};

pub mod detect;
pub mod disks;
pub mod gpu;
pub mod inspect;
pub mod probe;
pub mod video;

/// Raised when the probe's logic changes, so stored probes are not reused.
pub const PROBE_FORMAT: u32 = 1;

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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    pub(crate) const CASES: [&str; 5] = ["no-gpu", "intel-igpu", "amd", "nvidia", "rpi-v4l2"];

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
    }
}
