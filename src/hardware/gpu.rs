//! PCI display controllers with their card and render nodes, driver and
//! names. The card and render node come from the device's own `drm/` folder,
//! never from numbering: on one server `card0` is the NVIDIA card while
//! `renderD128` belongs to the Intel GPU.

use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
};

use super::{
    detect::{hex_id, link_name, numbered_entries, read_text, READ_CAP},
    Gpu,
};

/// Cap for the scan of `pci.ids` (the real file is about 1.5 MiB).
const PCI_IDS_CAP: u64 = 8 * 1024 * 1024;

/// `0000:01:00.0`.
pub(crate) fn is_pci_address(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 12
        && b[4] == b':'
        && b[7] == b':'
        && b[10] == b'.'
        && b.iter()
            .enumerate()
            .all(|(i, c)| matches!(i, 4 | 7 | 10) || c.is_ascii_hexdigit())
}

/// Vendor and device names found in `pci.ids` for the ids asked about.
#[derive(Debug, Default)]
pub(crate) struct PciIds {
    vendors: HashMap<String, String>,
    devices: HashMap<(String, String), String>,
}

impl PciIds {
    /// Looks up `(vendor id, optional device id)` pairs in
    /// `usr/share/misc/pci.ids` or `usr/share/hwdata/pci.ids` below `root`.
    /// Names are for display only; a missing file gives an empty result.
    pub(crate) fn read(root: &Path, wanted: &[(String, Option<String>)]) -> Self {
        let mut ids = PciIds::default();
        let file = ["usr/share/misc/pci.ids", "usr/share/hwdata/pci.ids"]
            .iter()
            .find_map(|p| fs::File::open(root.join(p)).ok());
        let Some(file) = file else {
            return ids;
        };
        let mut current: Option<String> = None;
        for line in BufReader::new(file.take(PCI_IDS_CAP)).split(b'\n') {
            let Ok(raw) = line else { break };
            let line = String::from_utf8_lossy(&raw);
            if line.starts_with("C ") {
                break; // the class section follows the vendors
            }
            if line.starts_with('#') || line.trim().is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("\t\t") {
                let _ = rest; // subsystems are not used
                continue;
            }
            if let Some(rest) = line.strip_prefix('\t') {
                let Some(vendor) = &current else { continue };
                let Some((id, name)) = rest.split_once("  ") else {
                    continue;
                };
                let id = id.trim().to_ascii_lowercase();
                if wanted
                    .iter()
                    .any(|(v, d)| v == vendor && d.as_deref() == Some(id.as_str()))
                {
                    ids.devices
                        .insert((vendor.clone(), id), name.trim().to_string());
                }
                continue;
            }
            current = None;
            if let Some((id, name)) = line.split_once("  ") {
                let id = id.trim().to_ascii_lowercase();
                if wanted.iter().any(|(v, _)| *v == id) {
                    ids.vendors.insert(id.clone(), name.trim().to_string());
                    current = Some(id);
                }
            }
        }
        ids
    }

    pub(crate) fn device(&self, vendor: &str, device: &str) -> Option<String> {
        self.devices
            .get(&(vendor.to_string(), device.to_string()))
            .cloned()
    }
}

/// A short vendor name: a few well-known ones, else the name in `pci.ids`,
/// else the id.
pub(crate) fn vendor_label(vendor_id: &str, ids: &PciIds) -> String {
    match vendor_id {
        "8086" => "Intel".to_string(),
        "10de" => "NVIDIA".to_string(),
        "1002" => "AMD".to_string(),
        "1a03" => "ASPEED".to_string(),
        other => ids
            .vendors
            .get(other)
            .cloned()
            .unwrap_or_else(|| format!("0x{other}")),
    }
}

/// The `card<N>` and `renderD<N>` of a device, from its own `drm/` folder
/// (each node's `dev` must say major 226).
fn drm_nodes(device_dir: &Path) -> (Option<String>, Option<String>) {
    let drm = device_dir.join("drm");
    let usable = |name: &str| {
        read_text(&drm.join(name).join("dev"), READ_CAP).is_some_and(|d| {
            d.trim()
                .split_once(':')
                .is_some_and(|(major, _)| major == "226")
        })
    };
    let card = numbered_entries(&drm, "card")
        .into_iter()
        .map(|(_, n)| n)
        .find(|n| usable(n));
    let render = numbered_entries(&drm, "renderD")
        .into_iter()
        .map(|(_, n)| n)
        .find(|n| usable(n))
        .map(|n| format!("/dev/dri/{n}"));
    (card, render)
}

/// Display controllers (PCI class 0x03xxxx) below `root`, in address order.
/// Names come from `pci.ids` when present. NVIDIA details are added by
/// `detect::apply_nvidia`.
pub fn read(root: &Path) -> Vec<Gpu> {
    let base = root.join("sys/bus/pci/devices");
    let Ok(entries) = fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut addresses: Vec<String> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| is_pci_address(n))
        .collect();
    addresses.sort();

    let mut gpus = Vec::new();
    for address in addresses {
        let dir = base.join(&address);
        let attr = |file: &str| read_text(&dir.join(file), READ_CAP).map(|s| s.trim().to_string());
        let Some(class) = attr("class").map(|c| c.to_ascii_lowercase()) else {
            continue;
        };
        if !class.starts_with("0x03") {
            continue;
        }
        let vendor_id = attr("vendor").map(|v| hex_id(&v)).unwrap_or_default();
        let device_id = attr("device").map(|v| hex_id(&v)).unwrap_or_default();
        let subsystem = match (attr("subsystem_vendor"), attr("subsystem_device")) {
            (Some(v), Some(d)) => Some(format!("{}:{}", hex_id(&v), hex_id(&d))),
            _ => None,
        };
        let (card, render_node) = drm_nodes(&dir);
        let (available, problem) = if render_node.is_some() {
            (true, None)
        } else {
            (false, Some("display only".to_string()))
        };
        gpus.push(Gpu {
            pci_address: address.clone(),
            class,
            vendor_id,
            device_id,
            subsystem,
            vendor: String::new(),
            name: None,
            driver: link_name(&dir.join("driver")),
            boot_vga: attr("boot_vga").as_deref() == Some("1"),
            card,
            render_node,
            available,
            problem,
            nvidia: None,
        });
    }

    let wanted: Vec<(String, Option<String>)> = gpus
        .iter()
        .map(|g| (g.vendor_id.clone(), Some(g.device_id.clone())))
        .collect();
    let ids = PciIds::read(root, &wanted);
    for g in &mut gpus {
        g.vendor = vendor_label(&g.vendor_id, &ids);
        g.name = ids.device(&g.vendor_id, &g.device_id);
    }
    gpus
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::tests::{copy_root, fixture_root};

    #[test]
    fn display_controllers_from_each_fixture() {
        let addrs = |case: &str| -> Vec<(String, String, String, Option<String>)> {
            read(&fixture_root(case))
                .into_iter()
                .map(|g| (g.pci_address, g.vendor_id, g.device_id, g.driver))
                .collect()
        };
        let t = |a: &str, v: &str, d: &str, drv: &str| {
            (
                a.to_string(),
                v.to_string(),
                d.to_string(),
                Some(drv.to_string()),
            )
        };
        assert_eq!(addrs("no-gpu"), [t("0000:03:00.0", "1a03", "2000", "ast")]);
        assert_eq!(
            addrs("intel-igpu"),
            [t("0000:00:02.0", "8086", "7d55", "i915")]
        );
        assert_eq!(
            addrs("amd"),
            [
                t("0000:03:00.0", "1002", "7480", "amdgpu"),
                t("0000:12:00.0", "1002", "164e", "amdgpu")
            ]
        );
        assert_eq!(
            addrs("nvidia"),
            [
                t("0000:00:02.0", "8086", "3e9b", "i915"),
                t("0000:01:00.0", "10de", "2191", "nvidia")
            ]
        );
        assert!(addrs("rpi-v4l2").is_empty());

        // The BMC VGA has no render node: listed, display only.
        let bmc = &read(&fixture_root("no-gpu"))[0];
        assert!(!bmc.available);
        assert_eq!(bmc.problem.as_deref(), Some("display only"));
        assert_eq!(bmc.card.as_deref(), Some("card0"));
        assert_eq!(bmc.render_node, None);
        assert_eq!(bmc.vendor, "ASPEED");

        let nv = &read(&fixture_root("nvidia"))[1];
        assert_eq!(nv.class, "0x030000");
        assert_eq!(nv.subsystem.as_deref(), Some("1043:110f"));
        assert_eq!(nv.vendor, "NVIDIA");
        assert!(!nv.boot_vga);
        assert!(read(&fixture_root("nvidia"))[0].boot_vga);
        assert!(read(&fixture_root("nvidia"))[0].available);
    }

    #[test]
    fn cards_and_render_nodes_pair_by_pci_address() {
        let pairs = |case: &str| -> Vec<(String, Option<String>, Option<String>)> {
            read(&fixture_root(case))
                .into_iter()
                .map(|g| (g.pci_address, g.card, g.render_node))
                .collect()
        };
        let s = |x: &str| Some(x.to_string());
        // card0 is the NVIDIA card, card1 the Intel GPU; renderD128 is Intel.
        assert_eq!(
            pairs("nvidia"),
            [
                (
                    "0000:00:02.0".to_string(),
                    s("card1"),
                    s("/dev/dri/renderD128")
                ),
                (
                    "0000:01:00.0".to_string(),
                    s("card0"),
                    s("/dev/dri/renderD129")
                ),
            ]
        );
        assert_eq!(
            pairs("amd"),
            [
                (
                    "0000:03:00.0".to_string(),
                    s("card0"),
                    s("/dev/dri/renderD128")
                ),
                (
                    "0000:12:00.0".to_string(),
                    s("card1"),
                    s("/dev/dri/renderD129")
                ),
            ]
        );
        assert_eq!(
            pairs("intel-igpu"),
            [(
                "0000:00:02.0".to_string(),
                s("card0"),
                s("/dev/dri/renderD128")
            )]
        );
    }

    #[test]
    fn names_from_pci_ids_when_present() {
        let gpus = read(&fixture_root("nvidia"));
        assert_eq!(
            gpus[0].name.as_deref(),
            Some("CoffeeLake-H GT2 [UHD Graphics 630]")
        );
        assert_eq!(gpus[0].vendor, "Intel");
        // The NVIDIA name comes from /proc/driver/nvidia once applied.
        assert_eq!(
            gpus[1].name.as_deref(),
            Some("TU116M [GeForce GTX 1660 Ti Mobile]")
        );
        let amd = read(&fixture_root("amd"));
        assert!(amd[0].name.as_deref().unwrap().starts_with("Navi 33"));
        assert_eq!(amd[1].name.as_deref(), Some("Raphael"));

        // Without pci.ids the names are absent and the vendor falls back.
        let (_dir, root) = copy_root("nvidia");
        std::fs::remove_file(root.join("usr/share/misc/pci.ids")).unwrap();
        let gpus = read(&root);
        assert_eq!(gpus[0].name, None);
        assert_eq!(gpus[0].vendor, "Intel");

        let (_dir, root) = copy_root("rpi-v4l2");
        assert!(read(&root).is_empty());
    }

    #[test]
    fn pci_addresses_are_checked() {
        assert!(is_pci_address("0000:01:00.0"));
        assert!(!is_pci_address("../etc/passwd"));
        assert!(!is_pci_address("0000:01:00.0/x"));
    }
}
