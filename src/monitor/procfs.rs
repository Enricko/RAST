//! Linux-only readings the sampler takes straight from `/proc` and `/sys`:
//! per-device disk I/O (`/proc/diskstats`) and the memory breakdown
//! (`/proc/meminfo`). The parsers are pure so they can be tested with fixed
//! input; the readers return `None` when the files are missing (another OS,
//! a locked-down container), and the snapshot then leaves those parts out.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::Duration,
};

/// Bytes in one `/proc/diskstats` sector (always 512, whatever the device's
/// own sector size).
const SECTOR_BYTES: u64 = 512;
/// Most block devices reported in one snapshot.
pub const MAX_BLOCK_DEVICES: usize = 32;

/// Where a filesystem is mounted, by `/proc/self/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    /// `major:minor`: the same for every mount of one filesystem.
    pub device: String,
    /// The filesystem itself is read-only, for every program. RAST's service
    /// sees most mounts read-only through its own protection.
    pub read_only: bool,
}

/// Parse `/proc/self/mountinfo`: mounts by their folder. Where two lie over
/// each other the last one counts, as for the kernel.
pub fn parse_mounts(text: &str) -> HashMap<String, Mount> {
    text.lines()
        .filter_map(|line| {
            let (mount, filesystem) = line.split_once(" - ")?;
            let fields: Vec<&str> = mount.split(' ').collect();
            let options = filesystem.split(' ').nth(2)?;
            Some((
                unescape(fields.get(4)?),
                Mount {
                    device: fields.get(2)?.to_string(),
                    read_only: options.split(',').any(|option| option == "ro"),
                },
            ))
        })
        .collect()
}

/// The kernel writes a space, tab, newline and backslash as `\040`, ….
fn unescape(path: &str) -> String {
    let mut out = Vec::with_capacity(path.len());
    let bytes = path.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let code = (bytes[at] == b'\\')
            .then(|| path.get(at + 1..at + 4))
            .flatten()
            .and_then(|digits| u8::from_str_radix(digits, 8).ok());
        match code {
            Some(byte) => {
                out.push(byte);
                at += 4;
            }
            None => {
                out.push(bytes[at]);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The mounts as RAST sees them; empty where there is no `/proc`.
pub fn read_mounts() -> HashMap<String, Mount> {
    std::fs::read_to_string("/proc/self/mountinfo")
        .map(|text| parse_mounts(&text))
        .unwrap_or_default()
}

/// Cumulative counters of one whole block device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiskCounters {
    pub read_bytes: u64,
    pub write_bytes: u64,
    /// Milliseconds the device had I/O in flight (field 13).
    pub busy_ms: u64,
}

/// One device's rates between two readings.
#[derive(Debug, Clone, PartialEq)]
pub struct DiskIo {
    pub device: String,
    pub read_per_sec: u64,
    pub write_per_sec: u64,
    pub read_total: u64,
    pub write_total: u64,
    /// Share of the interval the device was busy, 0..=100.
    pub busy_percent: f64,
}

/// Should this block device be shown? Loop, RAM, zram, floppy and optical
/// devices are never user storage.
pub fn is_listed_device(name: &str) -> bool {
    const SKIP: &[&str] = &["loop", "ram", "zram", "fd", "sr", "nbd"];
    !name.is_empty() && !SKIP.iter().any(|prefix| name.starts_with(prefix))
}

/// Parse `/proc/diskstats`, keeping whole devices only: names found in
/// `whole_devices` (the entries of `/sys/block`), so partitions such as
/// `sda1` or `nvme0n1p2` do not count their I/O twice.
pub fn parse_diskstats(text: &str, whole_devices: &HashSet<String>) -> Vec<(String, DiskCounters)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // major minor name + at least 11 counters.
        if fields.len() < 14 {
            continue;
        }
        let name = fields[2];
        if !whole_devices.contains(name) || !is_listed_device(name) {
            continue;
        }
        let number = |index: usize| fields[index].parse::<u64>().unwrap_or(0);
        out.push((
            name.to_string(),
            DiskCounters {
                read_bytes: number(5).saturating_mul(SECTOR_BYTES),
                write_bytes: number(9).saturating_mul(SECTOR_BYTES),
                busy_ms: number(12),
            },
        ));
        if out.len() >= MAX_BLOCK_DEVICES {
            break;
        }
    }
    out
}

/// Rates between the previous reading and this one. A device seen for the
/// first time (or whose counters went back, after a reset) reports 0.
pub fn disk_rates(
    previous: &HashMap<String, DiskCounters>,
    current: &[(String, DiskCounters)],
    elapsed: Duration,
) -> Vec<DiskIo> {
    let millis = elapsed.as_millis() as u64;
    current
        .iter()
        .map(|(device, now)| {
            let before = previous.get(device);
            let rate = |was: Option<u64>, is: u64| match was {
                Some(was) => super::rate_per_sec(was, is, elapsed),
                None => 0,
            };
            let busy_percent = match before {
                Some(before) if millis > 0 && now.busy_ms >= before.busy_ms => {
                    ((now.busy_ms - before.busy_ms) as f64 / millis as f64 * 100.0).min(100.0)
                }
                _ => 0.0,
            };
            DiskIo {
                device: device.clone(),
                read_per_sec: rate(before.map(|b| b.read_bytes), now.read_bytes),
                write_per_sec: rate(before.map(|b| b.write_bytes), now.write_bytes),
                read_total: now.read_bytes,
                write_total: now.write_bytes,
                busy_percent: (busy_percent * 10.0).round() / 10.0,
            }
        })
        .collect()
}

/// Read `/proc/diskstats` and `/sys/block`.
pub fn read_diskstats() -> Option<Vec<(String, DiskCounters)>> {
    let text = std::fs::read_to_string("/proc/diskstats").ok()?;
    let whole: HashSet<String> = std::fs::read_dir("/sys/block")
        .ok()?
        .filter_map(|entry| entry.ok())
        // A volume or RAID passes its work on to disks that count it too.
        .filter(|entry| !is_stacked(&entry.path()))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    Some(parse_diskstats(&text, &whole))
}

/// Whether the block device in this folder of `/sys` lies on others.
pub fn is_stacked(device: &Path) -> bool {
    std::fs::read_dir(device.join("slaves")).is_ok_and(|mut below| below.next().is_some())
}

/// What a disk calls itself: `Samsung SSD 980 1TB`; empty when it does not.
pub fn disk_model(device: &str) -> String {
    std::fs::read_to_string(format!("/sys/block/{device}/device/model"))
        .map(|model| model.split_whitespace().collect::<Vec<_>>().join(" "))
        .unwrap_or_default()
}

/// The parts of `/proc/meminfo` the Memory view shows, in bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemInfo {
    pub buffers: u64,
    /// Page cache plus reclaimable kernel slab.
    pub cached: u64,
    /// tmpfs and shared memory (part of the cache figure above).
    pub shared: u64,
    pub dirty: u64,
}

/// Parse `/proc/meminfo` (values in kB).
pub fn parse_meminfo(text: &str) -> Option<MemInfo> {
    let mut values: HashMap<&str, u64> = HashMap::new();
    for line in text.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(number) = rest.split_whitespace().next() else {
            continue;
        };
        if let Ok(kb) = number.parse::<u64>() {
            values.insert(key.trim(), kb.saturating_mul(1024));
        }
    }
    if !values.contains_key("MemTotal") {
        return None;
    }
    let get = |key: &str| values.get(key).copied().unwrap_or(0);
    Some(MemInfo {
        buffers: get("Buffers"),
        cached: get("Cached").saturating_add(get("SReclaimable")),
        shared: get("Shmem"),
        dirty: get("Dirty"),
    })
}

pub fn read_meminfo() -> Option<MemInfo> {
    parse_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DISKSTATS: &str = "\
   7       0 loop0 10 0 80 0 0 0 0 0 0 0 0 0 0 0 0 0 0
   8       0 sda 100 0 2048 10 50 0 4096 20 0 300 30 0 0 0 0 0 0
   8       1 sda1 90 0 2000 9 49 0 4000 19 0 290 28 0 0 0 0 0 0
 259       0 nvme0n1 5 0 8 1 7 0 16 2 0 40 3 0 0 0 0
 253       0 dm-0 1 0 2 0 1 0 2
short line
";

    fn whole() -> HashSet<String> {
        ["loop0", "sda", "nvme0n1", "dm-0"]
            .into_iter()
            .map(String::from)
            .collect()
    }

    #[test]
    fn mounts_tell_the_disk_and_whether_it_can_be_written() {
        // As RAST's service sees them: all but its own folders are read-only
        // for it, whatever the disks are.
        let mounts = parse_mounts(
            "\
1693 1483 259:3 / / ro,nosuid,noatime shared:964 master:1 - ext4 /dev/nvme0n1p3 rw
1503 1693 259:3 /var/lib/rast /var/lib/rast rw,nosuid shared:1055 - ext4 /dev/nvme0n1p3 rw
1749 1693 252:1 / /srv/drive ro,nosuid - ext4 /dev/mapper/vg-drive rw,errors=remount-ro
1750 1693 11:0 / /media/My\\040Disc\\134a rw - iso9660 /dev/sr0 ro,nojoliet
a line that is no mount
",
        );
        let of = |mount: &str| {
            let found = mounts.get(mount).unwrap_or_else(|| panic!("{mount}"));
            (found.device.as_str(), found.read_only)
        };
        assert_eq!(of("/"), ("259:3", false));
        assert_eq!(of("/var/lib/rast"), ("259:3", false));
        assert_eq!(of("/srv/drive"), ("252:1", false));
        assert_eq!(of("/media/My Disc\\a"), ("11:0", true));
        assert_eq!(mounts.len(), 4);
    }

    #[test]
    fn a_volume_lies_on_other_disks() {
        let dir = tempfile::tempdir().unwrap();
        for folder in ["dm-0/slaves/sda3", "sda/slaves", "odd"] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        assert!(is_stacked(&dir.path().join("dm-0")));
        assert!(!is_stacked(&dir.path().join("sda")));
        assert!(!is_stacked(&dir.path().join("odd")));
    }

    #[test]
    fn diskstats_keep_whole_listed_devices() {
        let parsed = parse_diskstats(DISKSTATS, &whole());
        let names: Vec<&str> = parsed.iter().map(|(n, _)| n.as_str()).collect();
        // loop0 is never storage, sda1 is a partition, dm-0's line is short.
        assert_eq!(names, vec!["sda", "nvme0n1"]);
        assert_eq!(
            parsed[0].1,
            DiskCounters {
                read_bytes: 2048 * 512,
                write_bytes: 4096 * 512,
                busy_ms: 300,
            }
        );
        assert!(!is_listed_device("zram0"));
        assert!(!is_listed_device("sr0"));
        assert!(is_listed_device("md0"));
    }

    #[test]
    fn disk_rates_need_a_previous_reading() {
        let before: HashMap<String, DiskCounters> = [(
            "sda".to_string(),
            DiskCounters {
                read_bytes: 1000,
                write_bytes: 5000,
                busy_ms: 100,
            },
        )]
        .into_iter()
        .collect();
        let now = vec![
            (
                "sda".to_string(),
                DiskCounters {
                    read_bytes: 3000,
                    write_bytes: 4000, // counter went back: 0
                    busy_ms: 600,
                },
            ),
            ("sdb".to_string(), DiskCounters::default()),
        ];
        let rates = disk_rates(&before, &now, Duration::from_secs(2));
        assert_eq!(rates[0].read_per_sec, 1000);
        assert_eq!(rates[0].write_per_sec, 0);
        assert_eq!(rates[0].busy_percent, 25.0);
        assert_eq!(rates[0].read_total, 3000);
        assert_eq!(rates[1].read_per_sec, 0, "first reading");
        assert_eq!(rates[1].busy_percent, 0.0);
        // A busy counter that grew past the interval is capped.
        let busy = vec![(
            "sda".to_string(),
            DiskCounters {
                busy_ms: 10_000,
                ..Default::default()
            },
        )];
        assert_eq!(
            disk_rates(&before, &busy, Duration::from_secs(1))[0].busy_percent,
            100.0
        );
    }

    #[test]
    fn meminfo_breakdown() {
        let text = "MemTotal:       16000000 kB\nMemFree:  1000 kB\nBuffers:    200 kB\nCached:  3000 kB\nSReclaimable: 500 kB\nShmem: 100 kB\nDirty: 4 kB\nbogus\n";
        let info = parse_meminfo(text).unwrap();
        assert_eq!(info.buffers, 200 * 1024);
        assert_eq!(info.cached, 3500 * 1024);
        assert_eq!(info.shared, 100 * 1024);
        assert_eq!(info.dirty, 4 * 1024);
        assert_eq!(parse_meminfo("Buffers: 1 kB\n"), None, "no MemTotal");
    }
}
