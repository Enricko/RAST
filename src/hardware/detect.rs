//! The in-process inventory: CPU, GPUs, accelerators, V4L2 nodes, disks,
//! NVIDIA versions, the userspace files that matter for codecs, the kernel
//! release and a fingerprint of all of it.
//!
//! Only the attribute files named in `docs/BROWSER-DESIGN.md` §15.3 are
//! opened, each capped at 64 KiB (`proc/cpuinfo` at 4 MiB). Serial numbers,
//! GPU UUIDs and `Serial` lines are never read out.

use std::{collections::BTreeSet, fs, io::Read, path::Path, time::UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    disks,
    distro::{self, OsInfo},
    gpu,
    nvidia_dir::{self, DataDir},
    Accelerator, Cpu, CpuFlags, Disk, Gpu, Memory, NvidiaInfo, NvidiaLibraries, UserspaceFile,
    V4l2Node, PROBE_FORMAT,
};

/// Cap for every sysfs/procfs attribute read.
pub(crate) const READ_CAP: u64 = 64 * 1024;
/// Cap for `proc/cpuinfo`, which grows with the thread count.
const CPUINFO_CAP: u64 = 4 * 1024 * 1024;

/// Multiarch directory names under `usr/lib`.
const MULTIARCH: [&str; 2] = ["x86_64-linux-gnu", "aarch64-linux-gnu"];
/// Directories searched for the NVIDIA library links.
pub(crate) const NVIDIA_LIB_DIRS: [&str; 4] = [
    "usr/lib/x86_64-linux-gnu",
    "usr/lib/aarch64-linux-gnu",
    "usr/lib64",
    "usr/lib",
];
/// GStreamer plugins that decide which test encodes can work.
const GST_PLUGINS: [&str; 7] = [
    "va",
    "nvcodec",
    "video4linux2",
    "x264",
    "openh264",
    "libav",
    "videoparsersbad",
];

/// Everything read without opening a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    pub kernel: Option<String>,
    pub cpu: Cpu,
    pub memory: Memory,
    pub gpus: Vec<Gpu>,
    pub accelerators: Vec<Accelerator>,
    pub v4l2: Vec<V4l2Node>,
    pub disks: Vec<Disk>,
    pub userspace: Vec<UserspaceFile>,
    /// The distribution (`/etc/os-release`), as the helper and RAST read it.
    /// Absent in answers of an older build.
    #[serde(default)]
    pub os: OsInfo,
    pub fingerprint: String,
}

impl Inventory {
    /// Reads the inventory below `root` (`/` in production). Missing files
    /// leave their part empty; nothing here fails.
    pub fn read(root: &Path, memory: Memory) -> Self {
        Self::read_with(root, memory, None)
    }

    /// [`Self::read`] that also looks for RAST's own NVIDIA library folder in
    /// `folder`'s data folder (not below `root`).
    pub fn read_with(root: &Path, memory: Memory, folder: Option<&DataDir>) -> Self {
        let kernel = read_text(&root.join("proc/sys/kernel/osrelease"), READ_CAP)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let mut gpus = gpu::read(root);
        apply_nvidia_with(root, &mut gpus, folder);
        let mut inventory = Inventory {
            kernel,
            cpu: read_cpu(root),
            memory,
            gpus,
            accelerators: read_accelerators(root),
            v4l2: read_v4l2(root),
            disks: disks::read(root),
            userspace: read_userspace(root),
            os: distro::read_os_release(root).info(),
            fingerprint: String::new(),
        };
        inventory.fingerprint = fingerprint(&inventory);
        inventory
    }
}

/// Reads at most `cap` bytes of a text file; `None` when it cannot be read.
pub(crate) fn read_text(path: &Path, cap: u64) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(cap).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// The last path component of a symlink's target, read as text.
pub(crate) fn link_name(path: &Path) -> Option<String> {
    let target = fs::read_link(path).ok()?;
    target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
}

/// A sysfs hex id such as `0x8086` as `8086`.
pub(crate) fn hex_id(text: &str) -> String {
    let t = text.trim().to_ascii_lowercase();
    t.strip_prefix("0x").unwrap_or(&t).to_string()
}

/// Sorted names of the entries of `dir` that are `<prefix><digits>`, with
/// their number.
pub(crate) fn numbered_entries(dir: &Path, prefix: &str) -> Vec<(u32, String)> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(u32, String)> = read
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let digits = name.strip_prefix(prefix)?;
            if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            Some((digits.parse().ok()?, name))
        })
        .collect();
    out.sort();
    out
}

// ---------------------------------------------------------------- CPU

/// ARM `CPU part` values (implementer 0x41) with names.
const ARM_PARTS: [(&str, &str); 5] = [
    ("0xd03", "Cortex-A53"),
    ("0xd05", "Cortex-A55"),
    ("0xd08", "Cortex-A72"),
    ("0xd0b", "Cortex-A76"),
    ("0xd0c", "Neoverse-N1"),
];

pub(crate) fn read_cpu(root: &Path) -> Cpu {
    let text = read_text(&root.join("proc/cpuinfo"), CPUINFO_CAP).unwrap_or_default();
    parse_cpuinfo(&text)
}

fn parse_cpuinfo(text: &str) -> Cpu {
    let mut threads = 0u32;
    let mut model = None;
    let mut vendor = None;
    let mut flags: Option<String> = None;
    let mut features: Option<String> = None;
    let mut implementer = None;
    let mut part = None;
    let mut arm_arch = None;
    let mut physical: Option<String> = None;
    let mut sockets = BTreeSet::new();
    let mut cores = BTreeSet::new();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match key {
            "processor" => {
                threads += 1;
                physical = None;
            }
            "model name" if model.is_none() => model = Some(value.to_string()),
            "vendor_id" if vendor.is_none() => vendor = Some(value.to_string()),
            "physical id" => {
                sockets.insert(value.to_string());
                physical = Some(value.to_string());
            }
            "core id" => {
                cores.insert((physical.clone().unwrap_or_default(), value.to_string()));
            }
            "flags" if flags.is_none() => flags = Some(value.to_string()),
            "Features" if features.is_none() => features = Some(value.to_string()),
            "CPU implementer" if implementer.is_none() => implementer = Some(value.to_string()),
            "CPU part" if part.is_none() => part = Some(value.to_string()),
            "CPU architecture" if arm_arch.is_none() => arm_arch = Some(value.to_string()),
            // `Serial` and every other line are ignored.
            _ => {}
        }
    }

    let has_flag = |list: &Option<String>, flag: &str| {
        list.as_deref()
            .is_some_and(|l| l.split_whitespace().any(|f| f == flag))
    };
    let arm = features.is_some() || part.is_some();
    if arm {
        let implementer = implementer.unwrap_or_default();
        let part = part.unwrap_or_default();
        let name = if implementer == "0x41" {
            ARM_PARTS
                .iter()
                .find(|(p, _)| *p == part)
                .map(|(_, n)| format!("ARM {n}"))
        } else {
            None
        };
        Cpu {
            model: name.unwrap_or_else(|| format!("ARM {implementer}:{part}")),
            vendor: if implementer == "0x41" {
                "ARM".to_string()
            } else {
                implementer
            },
            architecture: if arm_arch.as_deref() == Some("8") {
                "aarch64"
            } else {
                "arm"
            }
            .to_string(),
            sockets: u32::from(threads > 0),
            cores: threads,
            threads,
            flags: CpuFlags {
                avx2: false,
                avx512: false,
                aes: has_flag(&features, "aes"),
            },
        }
    } else {
        Cpu {
            model: model.unwrap_or_default(),
            vendor: vendor.unwrap_or_default(),
            architecture: "x86_64".to_string(),
            sockets: if threads == 0 {
                0
            } else {
                sockets.len().max(1) as u32
            },
            cores: if cores.is_empty() {
                threads
            } else {
                cores.len() as u32
            },
            threads,
            flags: CpuFlags {
                avx2: has_flag(&flags, "avx2"),
                avx512: has_flag(&flags, "avx512f"),
                aes: has_flag(&flags, "aes"),
            },
        }
    }
}

// ------------------------------------------------------------- NVIDIA

fn library_version(root: &Path, name: &str) -> Option<String> {
    let file = format!("lib{name}.so.1");
    for dir in NVIDIA_LIB_DIRS {
        let Ok(target) = fs::read_link(root.join(dir).join(&file)) else {
            continue;
        };
        let target = target.file_name()?.to_string_lossy().into_owned();
        let (_, version) = target.rsplit_once(".so.")?;
        let clean =
            version.contains('.') && version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
        return clean.then(|| version.to_string());
    }
    None
}

pub(crate) fn nvidia_libraries(root: &Path) -> NvidiaLibraries {
    NvidiaLibraries {
        nvidia_ml: library_version(root, "nvidia-ml"),
        cuda: library_version(root, "cuda"),
        nvidia_encode: library_version(root, "nvidia-encode"),
        nvcuvid: library_version(root, "nvcuvid"),
    }
}

/// Fills `nvidia` for GPUs on the `nvidia` driver: versions, the device
/// minor and the model name; marks a version mismatch.
pub(crate) fn apply_nvidia(root: &Path, gpus: &mut [Gpu]) {
    apply_nvidia_with(root, gpus, None);
}

pub(crate) fn apply_nvidia_with(root: &Path, gpus: &mut [Gpu], folder: Option<&DataDir>) {
    let module = read_text(&root.join("sys/module/nvidia/version"), READ_CAP)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let libraries = nvidia_libraries(root);
    let rast_folder = module
        .as_deref()
        .zip(folder)
        .and_then(|(version, dd)| nvidia_dir::rast_folder(dd, version));
    for gpu in gpus
        .iter_mut()
        .filter(|g| g.driver.as_deref() == Some("nvidia"))
    {
        let mut minor = None;
        let info = root
            .join("proc/driver/nvidia/gpus")
            .join(&gpu.pci_address)
            .join("information");
        if let Some(text) = read_text(&info, READ_CAP) {
            for line in text.lines() {
                let Some((key, value)) = line.split_once(':') else {
                    continue;
                };
                match key.trim() {
                    "Model" if !value.trim().is_empty() => {
                        gpu.name = Some(value.trim().to_string())
                    }
                    "Device Minor" => minor = value.trim().parse().ok(),
                    // Every other line, the GPU UUID included, is left alone.
                    _ => {}
                }
            }
        }
        let mismatch = module
            .as_deref()
            .is_some_and(|m| libraries.versions().iter().any(|v| *v != m));
        if mismatch {
            gpu.available = false;
            gpu.problem = Some(format!(
                "Restart the server: driver {} is loaded, its libraries are {}",
                module.as_deref().unwrap_or_default(),
                libraries.versions().join(", ")
            ));
        }
        gpu.nvidia = Some(NvidiaInfo {
            kernel_module: module.clone(),
            libraries: libraries.clone(),
            mismatch,
            device_minor: minor,
            nvml: None,
            rast_folder: rast_folder.clone(),
        });
    }
}

// ------------------------------------------------- accelerators, V4L2

pub(crate) fn read_accelerators(root: &Path) -> Vec<Accelerator> {
    let base = root.join("sys/class/accel");
    numbered_entries(&base, "accel")
        .into_iter()
        .map(|(_, name)| {
            let dir = base.join(&name);
            let attr = |file: &str| {
                read_text(&dir.join("device").join(file), READ_CAP)
                    .map(|s| hex_id(&s))
                    .filter(|s| !s.is_empty())
            };
            let vendor_id = attr("vendor");
            let device_id = attr("device");
            let pci_address = link_name(&dir.join("device")).filter(|a| gpu::is_pci_address(a));
            let vendor = vendor_id.as_deref().map(|v| {
                let ids = gpu::PciIds::read(root, &[(v.to_string(), device_id.clone())]);
                gpu::vendor_label(v, &ids)
            });
            Accelerator {
                node: format!("/dev/accel/{name}"),
                pci_address,
                vendor_id,
                device_id,
                vendor,
                driver: link_name(&dir.join("device/driver")),
            }
        })
        .collect()
}

pub(crate) fn read_v4l2(root: &Path) -> Vec<V4l2Node> {
    let base = root.join("sys/class/video4linux");
    numbered_entries(&base, "video")
        .into_iter()
        .map(|(_, name)| {
            let dir = base.join(&name);
            let driver = link_name(&dir.join("device/driver"));
            V4l2Node {
                node: format!("/dev/{name}"),
                name: read_text(&dir.join("name"), READ_CAP)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                camera: driver.as_deref() == Some("uvcvideo"),
                driver,
                m2m: None,
                encodes: None,
                decodes: None,
            }
        })
        .collect()
}

// ---------------------------------------------------------- userspace

fn push_file(root: &Path, rel: String, out: &mut Vec<UserspaceFile>) {
    let Ok(meta) = fs::metadata(root.join(&rel)) else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    out.push(UserspaceFile {
        path: format!("/{rel}"),
        size: meta.len(),
        mtime_secs,
    });
}

pub(crate) fn read_userspace(root: &Path) -> Vec<UserspaceFile> {
    let mut out = Vec::new();
    push_file(root, "usr/bin/gst-launch-1.0".to_string(), &mut out);
    let mut plugin_dirs: Vec<String> = MULTIARCH
        .iter()
        .map(|m| format!("usr/lib/{m}/gstreamer-1.0"))
        .collect();
    // Fedora, the RHEL family and openSUSE use `lib64`; Arch has no multiarch folder.
    plugin_dirs.push("usr/lib64/gstreamer-1.0".to_string());
    plugin_dirs.push("usr/lib/gstreamer-1.0".to_string());
    for dir in plugin_dirs {
        for plugin in GST_PLUGINS {
            push_file(root, format!("{dir}/libgst{plugin}.so"), &mut out);
        }
    }
    // VA drivers: Debian's multiarch folders, Arch's `usr/lib/dri`, `usr/lib64/dri`
    // (Fedora, the RHEL family, openSUSE) and RPM Fusion's `dri-nonfree` and
    // `dri-freeworld`.
    let mut dri_dirs: Vec<String> = MULTIARCH
        .iter()
        .map(|m| format!("usr/lib/{m}/dri"))
        .collect();
    dri_dirs.extend(
        [
            "usr/lib/dri",
            "usr/lib64/dri",
            "usr/lib64/dri-nonfree",
            "usr/lib64/dri-freeworld",
        ]
        .map(str::to_string),
    );
    for dir in dri_dirs {
        let Ok(read) = fs::read_dir(root.join(&dir)) else {
            continue;
        };
        for entry in read.filter_map(|e| e.ok()) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with("_drv_video.so") {
                push_file(root, format!("{dir}/{name}"), &mut out);
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

// -------------------------------------------------------- fingerprint

/// SHA-256 (hex) over the probe format, the kernel release, each GPU's
/// address, ids, driver and render node, the V4L2 nodes and drivers, the
/// NVIDIA versions and each userspace file's name, size and mtime.
fn fingerprint(inventory: &Inventory) -> String {
    let mut lines: Vec<String> = vec![
        format!("format {PROBE_FORMAT}"),
        format!("kernel {}", inventory.kernel.as_deref().unwrap_or("")),
    ];
    for g in &inventory.gpus {
        lines.push(format!(
            "gpu {} {} {} {} {} {}",
            g.pci_address,
            g.vendor_id,
            g.device_id,
            g.driver.as_deref().unwrap_or(""),
            g.render_node.as_deref().unwrap_or(""),
            g.available
        ));
        if let Some(n) = &g.nvidia {
            lines.push(format!(
                "nvidia {} {} {} {} {}",
                n.kernel_module.as_deref().unwrap_or(""),
                n.libraries.nvidia_ml.as_deref().unwrap_or(""),
                n.libraries.cuda.as_deref().unwrap_or(""),
                n.libraries.nvidia_encode.as_deref().unwrap_or(""),
                n.libraries.nvcuvid.as_deref().unwrap_or("")
            ));
            // RAST's own library folder: a new one starts a new probe.
            if let Some(f) = &n.rast_folder {
                lines.push(format!(
                    "rastfolder {} {} {} {}",
                    f.version, f.encode, f.decode, f.cuda
                ));
            }
        }
    }
    for v in &inventory.v4l2 {
        lines.push(format!(
            "v4l2 {} {}",
            v.node,
            v.driver.as_deref().unwrap_or("")
        ));
    }
    for f in &inventory.userspace {
        lines.push(format!("file {} {} {}", f.path, f.size, f.mtime_secs));
    }
    let mut hasher = Sha256::new();
    for line in lines {
        hasher.update(line.as_bytes());
        hasher.update(b"\n");
    }
    hex::encode(hasher.finalize())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::hardware::tests::{copy_root, fixture_root, CASES};

    fn inventory(root: &Path) -> Inventory {
        Inventory::read(root, Memory::default())
    }

    #[test]
    fn cpu_from_each_fixture() {
        let expect = [
            (
                "no-gpu",
                "Intel(R) Xeon(R) E-2236 CPU @ 3.40GHz",
                "GenuineIntel",
                "x86_64",
                1,
                6,
                12,
                (true, false, true),
            ),
            (
                "intel-igpu",
                "Intel(R) Core(TM) Ultra 7 155H",
                "GenuineIntel",
                "x86_64",
                1,
                16,
                22,
                (true, false, true),
            ),
            (
                "amd",
                "AMD Ryzen 9 7950X 16-Core Processor",
                "AuthenticAMD",
                "x86_64",
                1,
                16,
                32,
                (true, true, true),
            ),
            (
                "nvidia",
                "Intel(R) Core(TM) i7-9750H CPU @ 2.60GHz",
                "GenuineIntel",
                "x86_64",
                1,
                6,
                12,
                (true, false, true),
            ),
            (
                "rpi-v4l2",
                "ARM Cortex-A72",
                "ARM",
                "aarch64",
                1,
                4,
                4,
                (false, false, false),
            ),
        ];
        for (case, model, vendor, arch, sockets, cores, threads, (avx2, avx512, aes)) in expect {
            let cpu = read_cpu(&fixture_root(case));
            assert_eq!(cpu.model, model, "{case}");
            assert_eq!(cpu.vendor, vendor, "{case}");
            assert_eq!(cpu.architecture, arch, "{case}");
            assert_eq!(
                (cpu.sockets, cpu.cores, cpu.threads),
                (sockets, cores, threads),
                "{case}"
            );
            assert_eq!(cpu.flags, CpuFlags { avx2, avx512, aes }, "{case}");
        }
    }

    #[test]
    fn unknown_arm_parts_show_implementer_and_part() {
        let cpu = parse_cpuinfo(
            "processor\t: 0\nFeatures\t: fp aes\nCPU implementer\t: 0x41\nCPU part\t: 0xd99\nSerial\t\t: 00000000deadbeef\n",
        );
        assert_eq!(cpu.model, "ARM 0x41:0xd99");
        assert!(cpu.flags.aes);
    }

    #[test]
    fn memory_input_is_passed_through() {
        let memory = Memory {
            total_bytes: 8,
            swap_total_bytes: 2,
        };
        let inv = Inventory::read(&fixture_root("no-gpu"), memory);
        assert_eq!(inv.memory, memory);
        let json = serde_json::to_value(&inv).unwrap();
        assert_eq!(json["memory"]["totalBytes"], 8);
        assert_eq!(json["memory"]["swapTotalBytes"], 2);
    }

    #[test]
    fn nvidia_versions_and_mismatch() {
        let inv = inventory(&fixture_root("nvidia"));
        let gpu = inv
            .gpus
            .iter()
            .find(|g| g.pci_address == "0000:01:00.0")
            .unwrap();
        let n = gpu.nvidia.as_ref().expect("nvidia info");
        assert_eq!(n.kernel_module.as_deref(), Some("595.112.07"));
        assert_eq!(n.libraries.nvidia_ml.as_deref(), Some("595.112.07"));
        assert_eq!(n.libraries.cuda.as_deref(), Some("595.112.07"));
        assert_eq!(n.libraries.nvidia_encode, None);
        assert_eq!(n.libraries.nvcuvid, None);
        assert!(!n.mismatch);
        assert_eq!(n.device_minor, Some(0));
        assert!(gpu.available && gpu.problem.is_none());
        assert_eq!(gpu.name.as_deref(), Some("NVIDIA GeForce GTX 1660 Ti"));
        // The Intel GPU carries no NVIDIA block.
        assert!(inv.gpus[0].nvidia.is_none());

        // A module older than the installed libraries: restart needed.
        let (_dir, root) = copy_root("nvidia");
        std::fs::write(root.join("sys/module/nvidia/version"), "595.99.02\n").unwrap();
        let inv = inventory(&root);
        let gpu = inv
            .gpus
            .iter()
            .find(|g| g.pci_address == "0000:01:00.0")
            .unwrap();
        assert!(gpu.nvidia.as_ref().unwrap().mismatch);
        assert!(!gpu.available);
        let problem = gpu.problem.as_deref().unwrap();
        assert!(
            problem.contains("595.99.02") && problem.contains("595.112.07"),
            "{problem}"
        );
        assert!(problem.contains("Restart the server"));
        assert!(inv.gpus[0].available, "the Intel GPU is unaffected");
        // The report never carries the GPU UUID.
        let json = serde_json::to_string(&inv).unwrap();
        assert!(!json.contains("GPU-b337"));

        // A copy with libnvidia-encode.so.1 added reports its version.
        let (_dir, root) = copy_root("nvidia");
        std::os::unix::fs::symlink(
            "libnvidia-encode.so.595.112.07",
            root.join("usr/lib/x86_64-linux-gnu/libnvidia-encode.so.1"),
        )
        .unwrap();
        let inv = inventory(&root);
        let n = inv.gpus[1].nvidia.as_ref().unwrap();
        assert_eq!(n.libraries.nvidia_encode.as_deref(), Some("595.112.07"));
        assert!(!n.mismatch);
    }

    #[test]
    fn the_rast_folder_counts_only_at_the_module_version() {
        use crate::hardware::nvidia_dir::{
            tests::{data, plant},
            RastFolder,
        };
        let (_dir, root) = copy_root("nvidia");
        let data_dir = tempfile::tempdir().unwrap();
        let dd = data(data_dir.path());
        let nvidia = |inv: &Inventory| inv.gpus[1].nvidia.clone().unwrap();
        let without = Inventory::read_with(&root, Memory::default(), Some(&dd));
        assert_eq!(nvidia(&without).rast_folder, None);
        assert!(!nvidia(&without).has_encode());

        // A folder of another version is not counted; the module's is.
        plant(&dd, "595.99.02");
        let other = Inventory::read_with(&root, Memory::default(), Some(&dd));
        assert_eq!(nvidia(&other).rast_folder, None);
        assert_eq!(other.fingerprint, without.fingerprint);
        plant(&dd, "595.112.07");
        let with = Inventory::read_with(&root, Memory::default(), Some(&dd));
        let n = nvidia(&with);
        assert_eq!(
            n.rast_folder,
            Some(RastFolder {
                version: "595.112.07".into(),
                encode: true,
                decode: true,
                cuda: false
            })
        );
        // The system's libraries stay as they are: no mismatch, no change.
        assert!(!n.mismatch && with.gpus[1].available);
        assert_eq!(n.libraries.nvidia_encode, None);
        assert!(n.has_encode() && n.has_decode());
        // A new folder starts a new probe.
        assert_ne!(with.fingerprint, without.fingerprint);
        // The folder's JSON says so, and an older stored inventory without
        // the key still reads.
        let json = serde_json::to_value(&with).unwrap();
        assert_eq!(json["gpus"][1]["nvidia"]["rastFolder"]["encode"], true);
        let mut stripped = json.clone();
        stripped["gpus"][1]["nvidia"]
            .as_object_mut()
            .unwrap()
            .remove("rastFolder");
        let old: Inventory = serde_json::from_value(stripped).unwrap();
        assert_eq!(nvidia(&old).rast_folder, None);

        // A folder that fails its walk (another owner) is not counted.
        let mut other_owner = dd.clone();
        other_owner.owner += 1;
        let denied = Inventory::read_with(&root, Memory::default(), Some(&other_owner));
        assert_eq!(nvidia(&denied).rast_folder, None);
        // After a driver update the module differs: the old folder is unused.
        std::fs::write(root.join("sys/module/nvidia/version"), "595.200.1\n").unwrap();
        let updated = Inventory::read_with(&root, Memory::default(), Some(&dd));
        assert_eq!(nvidia(&updated).rast_folder, None);
        // `read` looks nowhere else.
        assert_eq!(nvidia(&inventory(&root)).rast_folder, None);
    }

    #[test]
    fn accelerators_from_sysfs() {
        let inv = inventory(&fixture_root("intel-igpu"));
        assert_eq!(inv.accelerators.len(), 1);
        let a = &inv.accelerators[0];
        assert_eq!(a.node, "/dev/accel/accel0");
        assert_eq!(a.pci_address.as_deref(), Some("0000:00:0b.0"));
        assert_eq!(a.vendor_id.as_deref(), Some("8086"));
        assert_eq!(a.device_id.as_deref(), Some("7d1d"));
        assert_eq!(a.vendor.as_deref(), Some("Intel"));
        assert_eq!(a.driver.as_deref(), Some("intel_vpu"));
        for case in ["no-gpu", "amd", "nvidia", "rpi-v4l2"] {
            assert!(
                inventory(&fixture_root(case)).accelerators.is_empty(),
                "{case}"
            );
        }
    }

    #[test]
    fn v4l2_nodes_mark_cameras() {
        let inv = inventory(&fixture_root("rpi-v4l2"));
        let nodes: Vec<&str> = inv.v4l2.iter().map(|n| n.node.as_str()).collect();
        assert_eq!(
            nodes,
            [
                "/dev/video0",
                "/dev/video10",
                "/dev/video11",
                "/dev/video12",
                "/dev/video18",
                "/dev/video31"
            ]
        );
        let cam = &inv.v4l2[0];
        assert!(cam.camera);
        assert_eq!(cam.driver.as_deref(), Some("uvcvideo"));
        let enc = &inv.v4l2[2];
        assert!(!enc.camera);
        assert_eq!(enc.name.as_deref(), Some("bcm2835-codec-encode"));
        assert_eq!(enc.driver.as_deref(), Some("bcm2835-codec"));
        assert_eq!(enc.m2m, None);
        assert_eq!(inv.v4l2.iter().filter(|n| n.camera).count(), 1);
        assert!(inventory(&fixture_root("nvidia")).v4l2.is_empty());
    }

    #[test]
    fn inventory_reads_every_fixture() {
        for case in CASES {
            let inv = inventory(&fixture_root(case));
            assert!(inv.kernel.is_some(), "{case}");
            assert_eq!(inv.fingerprint.len(), 64, "{case}");
            assert!(inv.cpu.threads > 0, "{case}");
            assert!(!inv.disks.is_empty(), "{case}");
            let gst = inv
                .userspace
                .iter()
                .any(|f| f.path == "/usr/bin/gst-launch-1.0");
            assert!(gst, "{case}: gst-launch");
            // Serialises with camelCase names.
            let json = serde_json::to_value(&inv).unwrap();
            assert!(json["cpu"]["threads"].is_number());
            assert!(json["gpus"].is_array() && json["userspace"].is_array());
        }
        let paths = |case: &str| -> Vec<String> {
            inventory(&fixture_root(case))
                .userspace
                .into_iter()
                .map(|f| f.path)
                .collect()
        };
        let nvidia = paths("nvidia");
        for want in [
            "/usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstnvcodec.so",
            "/usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstva.so",
            "/usr/lib/x86_64-linux-gnu/dri/iHD_drv_video.so",
            "/usr/lib/x86_64-linux-gnu/dri/i965_drv_video.so",
        ] {
            assert!(nvidia.iter().any(|p| p == want), "missing {want}");
        }
        assert!(paths("rpi-v4l2")
            .iter()
            .any(|p| p == "/usr/lib/aarch64-linux-gnu/gstreamer-1.0/libgstvideo4linux2.so"));
        assert_eq!(inventory(&fixture_root("no-gpu")).gpus.len(), 1);
        assert!(inventory(&fixture_root("rpi-v4l2")).gpus.is_empty());
        assert_eq!(inventory(&fixture_root("amd")).gpus.len(), 2);
    }

    #[test]
    fn arch_and_fedora_folders_are_read() {
        let paths = |case: &str| -> Vec<String> {
            inventory(&fixture_root(case))
                .userspace
                .into_iter()
                .map(|f| f.path)
                .collect()
        };
        // Fedora: `lib64`, the distribution's drivers and RPM Fusion's.
        let fedora = paths("fedora-amd");
        for want in [
            "/usr/lib64/gstreamer-1.0/libgstva.so",
            "/usr/lib64/gstreamer-1.0/libgstvideoparsersbad.so",
            "/usr/lib64/dri/radeonsi_drv_video.so",
            "/usr/lib64/dri-freeworld/radeonsi_drv_video.so",
        ] {
            assert!(fedora.iter().any(|p| p == want), "missing {want}");
        }
        // Arch: no multiarch folder.
        let arch = paths("arch-intel");
        for want in [
            "/usr/lib/gstreamer-1.0/libgstva.so",
            "/usr/lib/gstreamer-1.0/libgstx264.so",
            "/usr/lib/dri/iHD_drv_video.so",
        ] {
            assert!(arch.iter().any(|p| p == want), "missing {want}");
        }
        // The distribution is part of the inventory.
        let os = inventory(&fixture_root("fedora-amd")).os;
        assert_eq!(os.id.as_deref(), Some("fedora"));
        assert_eq!(os.platform_id.as_deref(), Some("platform:f44"));
        assert!(os.id_like.is_empty());
        assert_eq!(
            inventory(&fixture_root("arch-intel")).os.id.as_deref(),
            Some("arch")
        );
        assert_eq!(inventory(&fixture_root("nvidia")).os, OsInfo::default());
        let json = serde_json::to_value(inventory(&fixture_root("fedora-amd"))).unwrap();
        assert_eq!(json["os"]["platformId"], "platform:f44");
        // An answer of an older build has no `os`, and RPM Fusion's folders
        // join the fingerprint like the others.
        let mut old = json.clone();
        old.as_object_mut().unwrap().remove("os");
        let old: Inventory = serde_json::from_value(old).unwrap();
        assert_eq!(old.os, OsInfo::default());
        let (_dir, root) = copy_root("fedora-amd");
        let before = inventory(&root).fingerprint;
        std::fs::remove_dir_all(root.join("usr/lib64/dri-freeworld")).unwrap();
        assert_ne!(before, inventory(&root).fingerprint);
    }

    #[test]
    fn fingerprint_follows_drivers_and_userspace() {
        let a = inventory(&fixture_root("nvidia")).fingerprint;
        assert_eq!(a, inventory(&fixture_root("nvidia")).fingerprint, "stable");
        assert_ne!(a, inventory(&fixture_root("intel-igpu")).fingerprint);

        let (_dir, root) = copy_root("nvidia");
        assert_eq!(
            a,
            inventory(&root).fingerprint,
            "a copy has the same fingerprint"
        );

        // A new driver version.
        std::fs::write(root.join("sys/module/nvidia/version"), "595.99.02\n").unwrap();
        let b = inventory(&root).fingerprint;
        assert_ne!(a, b);

        // A new kernel.
        std::fs::write(root.join("proc/sys/kernel/osrelease"), "7.0.1-1-generic\n").unwrap();
        let c = inventory(&root).fingerprint;
        assert_ne!(b, c);

        // A driver link that changes.
        let driver = root.join("sys/devices/pci0000:00/0000:00:02.0/driver");
        std::fs::remove_file(&driver).unwrap();
        std::os::unix::fs::symlink("../../../bus/pci/drivers/xe", &driver).unwrap();
        let d = inventory(&root).fingerprint;
        assert_ne!(c, d);

        // A new userspace file.
        std::fs::write(
            root.join("usr/lib/x86_64-linux-gnu/gstreamer-1.0/libgstlibav.so"),
            "",
        )
        .unwrap();
        let e = inventory(&root).fingerprint;
        assert_ne!(d, e);

        // A changed file size.
        std::fs::write(root.join("usr/bin/gst-launch-1.0"), "x").unwrap();
        assert_ne!(e, inventory(&root).fingerprint);
    }
}
