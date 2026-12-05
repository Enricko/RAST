//! Whole disks from `sys/block`: NVMe, SSD or HDD, with the transport read
//! from the link's text. Serial numbers are never read.

use std::{fs, path::Path};

use super::{
    detect::{read_text, READ_CAP},
    Disk, DiskKind, DiskTransport,
};

/// Names that are not physical disks.
const SKIPPED_PREFIXES: [&str; 10] = [
    "loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd", "zd", "mtdblock",
];

fn skipped(name: &str) -> bool {
    SKIPPED_PREFIXES.iter().any(|p| name.starts_with(p))
        // eMMC boot and replay-protected partitions are not disks of their own.
        || (name.starts_with("mmcblk") && (name.contains("boot") || name.ends_with("rpmb")))
}

fn transport(link: &str) -> DiskTransport {
    if link.contains("/usb") {
        DiskTransport::Usb
    } else if link.contains("/ata") {
        DiskTransport::Sata
    } else if link.contains("/nvme") {
        DiskTransport::Nvme
    } else if link.contains("/mmc") {
        DiskTransport::Mmc
    } else if link.contains("/virtio") {
        DiskTransport::Virtio
    } else {
        DiskTransport::Other
    }
}

/// Whole disks below `root`, sorted by name.
pub fn read(root: &Path) -> Vec<Disk> {
    let base = root.join("sys/block");
    let Ok(entries) = fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !skipped(n))
        .collect();
    names.sort();

    let mut disks = Vec::new();
    for name in names {
        let dir = base.join(&name);
        let attr = |file: &str| read_text(&dir.join(file), READ_CAP).map(|s| s.trim().to_string());
        let sectors: u64 = attr("size").and_then(|s| s.parse().ok()).unwrap_or(0);
        if sectors == 0 {
            continue;
        }
        let link = fs::read_link(&dir)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let kind = if name.starts_with("nvme") {
            DiskKind::Nvme
        } else if attr("queue/rotational").as_deref() == Some("1") {
            DiskKind::Hdd
        } else {
            DiskKind::Ssd
        };
        let model = attr("device/model")
            .or_else(|| attr("device/name"))
            .filter(|m| !m.is_empty());
        disks.push(Disk {
            name,
            kind,
            transport: transport(&link),
            model,
            size_bytes: sectors.saturating_mul(512),
            removable: attr("removable").as_deref() == Some("1"),
        });
    }
    disks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::tests::fixture_root;

    fn summary(case: &str) -> Vec<(String, DiskKind, DiskTransport)> {
        read(&fixture_root(case))
            .into_iter()
            .map(|d| (d.name, d.kind, d.transport))
            .collect()
    }

    #[test]
    fn kinds_and_transports_from_each_fixture() {
        use DiskKind::*;
        use DiskTransport as T;
        let row = |n: &str, k, t| (n.to_string(), k, t);
        // loop0 and md0 are skipped.
        assert_eq!(
            summary("no-gpu"),
            [
                row("sda", Hdd, T::Sata),
                row("sdb", Hdd, T::Sata),
                row("sdc", Ssd, T::Sata)
            ]
        );
        assert_eq!(summary("intel-igpu"), [row("nvme0n1", Nvme, T::Nvme)]);
        // A USB SSD: the kernel says rotational 0, so ssd over usb.
        assert_eq!(
            summary("amd"),
            [row("nvme0n1", Nvme, T::Nvme), row("sda", Ssd, T::Usb)]
        );
        // dm-0 and loop0 are skipped.
        assert_eq!(
            summary("nvidia"),
            [row("nvme0n1", Nvme, T::Nvme), row("sda", Hdd, T::Sata)]
        );
        assert_eq!(summary("rpi-v4l2"), [row("mmcblk0", Ssd, T::Mmc)]);

        let nv = read(&fixture_root("nvidia"));
        assert_eq!(
            nv[0].model.as_deref(),
            Some("WDC PC SN520 SDAPNUW-256G-1002")
        );
        assert_eq!(nv[0].size_bytes, 256_060_514_304);
        assert_eq!(nv[1].model.as_deref(), Some("ST1000LX015-1U71"));
        assert_eq!(nv[1].size_bytes, 1_000_204_886_016);
        assert!(!nv[1].removable);
        // MMC models come from device/name.
        assert_eq!(
            read(&fixture_root("rpi-v4l2"))[0].model.as_deref(),
            Some("SD64G")
        );
    }

    #[test]
    fn skipped_names() {
        for n in [
            "loop0",
            "ram1",
            "zram0",
            "dm-3",
            "md0",
            "sr0",
            "fd0",
            "nbd0",
            "zd0",
            "mtdblock0",
            "mmcblk0boot1",
            "mmcblk0rpmb",
        ] {
            assert!(skipped(n), "{n}");
        }
        for n in ["sda", "nvme0n1", "mmcblk0", "vda"] {
            assert!(!skipped(n), "{n}");
        }
    }
}
