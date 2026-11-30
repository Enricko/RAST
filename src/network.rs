//! Control Panel → Network: how this server is connected. It shows the
//! server's name, default gateways, DNS servers, proxy, network interfaces
//! and routes.
//!
//! Read-only. The network itself is set where the system keeps it (netplan,
//! NetworkManager). RAST reads `/sys/class/net`, resolv.conf and
//! `networkctl` itself. Addresses, routes and Wi-Fi come from `ip -j` and
//! `iw`, which need netlink. The packaged `rast.service` keeps RAST to
//! AF_INET, AF_INET6 and AF_UNIX, so there they run through the root helper
//! as one fixed read-only script ([`HELPER_SCRIPT`]). It lists the netplan
//! files by name and leaves their contents closed, because they can hold
//! Wi-Fi passwords.

use std::{
    collections::HashMap,
    path::Path,
    process::Stdio,
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use tokio::sync::Mutex;

use serde::Serialize;
use serde_json::Value;

/// How long one command may take.
const RUN_TIMEOUT: Duration = Duration::from_secs(5);

/// Looks younger than this are shared (several open pages poll together).
const FRESH_FOR: Duration = Duration::from_secs(2);

/// What runs through the root helper when RAST cannot use netlink itself.
/// Fixed text: it takes no input from requests.
pub const HELPER_SCRIPT: &str = "PATH=/usr/sbin:/usr/bin:/sbin:/bin
echo '@@addr'; ip -j addr show 2>/dev/null
echo; echo '@@route4'; ip -j route show table main 2>/dev/null
echo; echo '@@route6'; ip -j -6 route show table main 2>/dev/null
for d in /sys/class/net/*/wireless; do
  [ -e \"$d\" ] || continue
  n=${d%/wireless}; n=${n##*/}
  echo; echo \"@@iw $n\"; iw dev \"$n\" link 2>/dev/null
done
";

/// Proxy variables shown under General → Proxy.
const PROXY_VARS: [&str; 4] = ["http_proxy", "https_proxy", "all_proxy", "no_proxy"];

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct NetworkView {
    pub checked_at: i64,
    pub hostname: String,
    pub search_domains: Vec<String>,
    pub gateways: Vec<Gateway>,
    pub dns: Vec<DnsServer>,
    /// The file the DNS servers come from.
    pub dns_source: Option<String>,
    pub proxy: Vec<ProxySetting>,
    /// What sets the network up: "netplan", "NetworkManager", "systemd-networkd".
    pub manager: Option<String>,
    /// Names of the files in /etc/netplan.
    pub config_files: Vec<String>,
    pub interfaces: Vec<Interface>,
    pub routes: Vec<Route>,
    pub routes6: Vec<Route>,
    /// Commands that gave nothing (`ip` missing, a timeout…).
    pub problems: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Gateway {
    pub family: &'static str,
    pub address: String,
    pub interface: Option<String>,
    pub metric: Option<i64>,
    pub protocol: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DnsServer {
    pub address: String,
    /// The interface that brought it (from networkctl).
    pub interface: Option<String>,
    /// "DHCPv4", "static", … (from networkctl).
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProxySetting {
    pub name: String,
    pub value: String,
    /// "RAST" (its own environment) or "/etc/environment".
    pub from: String,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Interface {
    pub name: String,
    /// "ethernet" | "wifi" | "vpn" | "bridge" | "bond" | "vlan" | "docker" |
    /// "container" | "virtual" | "loopback".
    pub kind: String,
    /// "connected" | "disconnected" (no cable, no Wi-Fi network) | "off".
    pub state: String,
    pub operstate: String,
    pub mac: Option<String>,
    pub mtu: Option<i64>,
    pub speed_mbps: Option<i64>,
    pub addresses: Vec<Address>,
    /// An address came from DHCP (or IPv6 autoconfiguration).
    pub dhcp: bool,
    /// The bridge it is part of.
    pub master: Option<String>,
    pub alt_names: Vec<String>,
    pub driver: Option<String>,
    pub vendor: Option<String>,
    pub model: Option<String>,
    /// The systemd-networkd file that sets it up (netplan writes these).
    pub network_file: Option<String>,
    pub wifi: Option<Wifi>,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Address {
    pub family: &'static str,
    pub address: String,
    pub prefix: u8,
    pub dynamic: bool,
    pub scope: String,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Wifi {
    pub ssid: Option<String>,
    pub signal_dbm: Option<i64>,
    pub frequency_mhz: Option<f64>,
    pub rx_bitrate: Option<String>,
    pub tx_bitrate: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    pub destination: String,
    pub gateway: Option<String>,
    pub interface: Option<String>,
    pub protocol: Option<String>,
    pub scope: Option<String>,
    pub metric: Option<i64>,
    pub source: Option<String>,
    pub link_down: bool,
    /// "unreachable", "blackhole", … for routes that are not plain unicast.
    pub kind: Option<String>,
}

/// Everything `networkctl status --json=short` adds for one link.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkExtra {
    pub kind: Option<String>,
    pub driver: Option<String>,
    pub vendor: Option<String>,
    pub model: Option<String>,
    pub ssid: Option<String>,
    pub network_file: Option<String>,
    pub alt_names: Vec<String>,
    /// (address, source)
    pub dns: Vec<(String, Option<String>)>,
}

/// A link from `ip -d -j addr`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RawLink {
    pub name: String,
    pub flags: Vec<String>,
    pub operstate: String,
    pub link_type: String,
    pub info_kind: Option<String>,
    pub mac: Option<String>,
    pub mtu: Option<i64>,
    pub master: Option<String>,
    pub alt_names: Vec<String>,
    pub addresses: Vec<Address>,
}

// ---- Reading ------------------------------------------------------------------

/// What `ip` and `iw` said.
#[derive(Debug, Default)]
struct NetlinkRead {
    addr: Option<String>,
    route4: Option<String>,
    route6: Option<String>,
    /// Wi-Fi interface → `iw dev X link`.
    iw: HashMap<String, String>,
}

/// Look at the network (a look from the last [`FRESH_FOR`] is shared).
pub async fn view() -> NetworkView {
    static CACHE: OnceLock<Mutex<Option<(Instant, NetworkView)>>> = OnceLock::new();
    let mut slot = CACHE.get_or_init(|| Mutex::new(None)).lock().await;
    if let Some((at, view)) = slot.as_ref() {
        if at.elapsed() < FRESH_FOR {
            return view.clone();
        }
    }
    let view = look().await;
    *slot = Some((Instant::now(), view.clone()));
    view
}

async fn look() -> NetworkView {
    let networkctl = program("networkctl");
    let (netlink, networkctl) = tokio::join!(
        read_netlink(),
        run(&networkctl, &["status", "--json=short", "--no-pager"]),
    );
    let (netlink, mut problems) = netlink;
    let links = netlink.addr.as_deref().map(parse_links).unwrap_or_default();
    if netlink.addr.is_some() && links.is_empty() {
        problems.push("The interface list could not be read.".to_string());
    }
    let routes = netlink
        .route4
        .as_deref()
        .map(parse_routes)
        .unwrap_or_default();
    let routes6 = netlink
        .route6
        .as_deref()
        .map(parse_routes)
        .unwrap_or_default();
    let extras = networkctl
        .as_deref()
        .map(parse_networkctl)
        .unwrap_or_default();
    let wifi = netlink
        .iw
        .iter()
        .map(|(name, text)| (name.clone(), parse_iw_link(text).unwrap_or_default()))
        .collect();
    tokio::task::spawn_blocking(move || assemble(links, routes, routes6, extras, wifi, problems))
        .await
        .unwrap_or_default()
}

/// `ip` and `iw` here when netlink is open to RAST, else through the root
/// helper.
async fn read_netlink() -> (NetlinkRead, Vec<String>) {
    let ip = program("ip");
    let (addr, route4, route6) = tokio::join!(
        run(&ip, &["-j", "addr", "show"]),
        run(&ip, &["-j", "route", "show", "table", "main"]),
        run(&ip, &["-j", "-6", "route", "show", "table", "main"]),
    );
    if addr.is_some() {
        let iw = program("iw");
        let mut read = NetlinkRead {
            addr,
            route4,
            route6,
            iw: HashMap::new(),
        };
        for name in wifi_names() {
            if let Some(text) = run(&iw, &["dev", &name, "link"]).await {
                read.iw.insert(name, text);
            }
        }
        return (read, Vec::new());
    }
    match crate::security::firewall::run_root(HELPER_SCRIPT, 15).await {
        Ok(run) => {
            let mut read = NetlinkRead::default();
            for (name, body) in split_sections(&run.stdout) {
                let body = Some(body).filter(|b| !b.trim().is_empty());
                match name.split_once(' ') {
                    Some(("iw", iface)) => {
                        if let Some(body) = body {
                            read.iw.insert(iface.to_string(), body);
                        }
                    }
                    _ => match name.as_str() {
                        "addr" => read.addr = body,
                        "route4" => read.route4 = body,
                        "route6" => read.route6 = body,
                        _ => {}
                    },
                }
            }
            let mut problems = Vec::new();
            if read.addr.is_none() {
                problems.push("`ip -j addr` gave no answer (is iproute2 installed?)".to_string());
            } else if run.truncated {
                problems.push("The list is too long to show in full.".to_string());
            }
            (read, problems)
        }
        Err(error) => {
            let message = if error.contains("rast terminal enable") {
                "Addresses, routes and Wi-Fi come from the root helper. Turn it on with `sudo rast terminal enable`.".to_string()
            } else {
                format!("The root helper could not read addresses and routes: {error}")
            };
            (NetlinkRead::default(), vec![message])
        }
    }
}

/// Wi-Fi interfaces (those with /sys/class/net/X/wireless).
fn wifi_names() -> Vec<String> {
    std::fs::read_dir("/sys/class/net")
        .map(|dir| {
            dir.filter_map(Result::ok)
                .filter(|entry| entry.path().join("wireless").exists())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// `@@name` lines start sections of the helper's answer.
pub fn split_sections(text: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("@@") {
            sections.push((name.trim().to_string(), String::new()));
        } else if let Some((_, body)) = sections.last_mut() {
            body.push_str(line);
            body.push('\n');
        }
    }
    sections
}

/// Put the pieces together with what the files say (sysfs, resolv.conf,
/// /etc/environment, /etc/netplan).
fn assemble(
    links: Vec<RawLink>,
    routes: Vec<Route>,
    routes6: Vec<Route>,
    extras: HashMap<String, LinkExtra>,
    mut wifi: HashMap<String, Wifi>,
    problems: Vec<String>,
) -> NetworkView {
    let sys = Path::new("/sys/class/net");
    let read = |name: &str, file: &str| std::fs::read_to_string(sys.join(name).join(file)).ok();
    let mut interfaces: Vec<Interface> = links
        .into_iter()
        .map(|link| {
            let extra = extras.get(&link.name).cloned().unwrap_or_default();
            let dir = sys.join(&link.name);
            let marks = SysMarks {
                device: dir.join("device").exists(),
                wireless: dir.join("wireless").exists() || wifi.contains_key(&link.name),
                bridge: dir.join("bridge").exists(),
                tun: dir.join("tun_flags").exists(),
                bonding: dir.join("bonding").exists(),
            };
            let kind = kind_of(&link, &extra, &marks);
            let speed = if kind == "ethernet" {
                read(&link.name, "speed")
                    .and_then(|s| s.trim().parse::<i64>().ok())
                    .filter(|speed| *speed > 0)
            } else {
                None
            };
            let counter = |file: &str| {
                read(&link.name, &format!("statistics/{file}"))
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .unwrap_or(0)
            };
            let mut alt_names = link.alt_names.clone();
            for name in extra.alt_names {
                if !alt_names.contains(&name) {
                    alt_names.push(name);
                }
            }
            Interface {
                state: state_of(&link.flags).to_string(),
                dhcp: link.addresses.iter().any(|a| a.dynamic),
                rx_bytes: counter("rx_bytes"),
                tx_bytes: counter("tx_bytes"),
                speed_mbps: speed,
                wifi: wifi.remove(&link.name).map(|mut w| {
                    if w.ssid.is_none() {
                        w.ssid = extra.ssid.clone();
                    }
                    w
                }),
                driver: extra.driver.filter(|d| !d.is_empty()),
                vendor: extra.vendor,
                model: extra.model,
                network_file: extra.network_file,
                operstate: link.operstate.to_lowercase(),
                kind: kind.to_string(),
                name: link.name,
                mac: link.mac,
                mtu: link.mtu,
                master: link.master,
                alt_names,
                addresses: link.addresses,
            }
        })
        .collect();
    interfaces.sort_by(|a, b| {
        kind_rank(&a.kind)
            .cmp(&kind_rank(&b.kind))
            .then_with(|| a.name.cmp(&b.name))
    });

    // DNS: the servers systemd-resolved asks (not its 127.0.0.53 stub).
    let (dns_source, resolv) = ["/run/systemd/resolve/resolv.conf", "/etc/resolv.conf"]
        .iter()
        .find_map(|path| {
            std::fs::read_to_string(path)
                .ok()
                .map(|text| (Some((*path).to_string()), text))
        })
        .unwrap_or((None, String::new()));
    let (nameservers, search_domains) = parse_resolv(&resolv);
    let mut via: HashMap<String, (String, Option<String>)> = HashMap::new();
    for (name, extra) in &extras {
        for (address, source) in &extra.dns {
            via.entry(address.clone())
                .or_insert_with(|| (name.clone(), source.clone()));
        }
    }
    let dns = nameservers
        .into_iter()
        .map(|address| {
            let (interface, source) = via
                .get(&address)
                .map(|(i, s)| (Some(i.clone()), s.clone()))
                .unwrap_or((None, None));
            DnsServer {
                address,
                interface,
                source,
            }
        })
        .collect();

    let mut proxy = Vec::new();
    for name in PROXY_VARS {
        for key in [name.to_string(), name.to_uppercase()] {
            if let Ok(value) = std::env::var(&key) {
                if !value.trim().is_empty() && !proxy.iter().any(|p: &ProxySetting| p.name == key) {
                    proxy.push(ProxySetting {
                        name: key.clone(),
                        value: redact_url(value.trim()),
                        from: "RAST".into(),
                    });
                }
            }
        }
    }
    if let Ok(text) = std::fs::read_to_string("/etc/environment") {
        for (name, value) in parse_environment(&text) {
            if PROXY_VARS.contains(&name.to_lowercase().as_str()) {
                proxy.push(ProxySetting {
                    name,
                    value: redact_url(&value),
                    from: "/etc/environment".into(),
                });
            }
        }
    }

    let mut config_files: Vec<String> = std::fs::read_dir("/etc/netplan")
        .map(|dir| {
            dir.filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(".yaml") || name.ends_with(".yml"))
                .collect()
        })
        .unwrap_or_default();
    config_files.sort();
    let netplan_files = extras.values().any(|e| {
        e.network_file
            .as_deref()
            .is_some_and(|f| f.contains("netplan"))
    });
    let manager = if !config_files.is_empty() || netplan_files {
        Some("netplan".to_string())
    } else if Path::new("/run/NetworkManager").exists() {
        Some("NetworkManager".to_string())
    } else if !extras.is_empty() {
        Some("systemd-networkd".to_string())
    } else {
        None
    };

    let gateways = routes
        .iter()
        .map(|r| ("ipv4", r))
        .chain(routes6.iter().map(|r| ("ipv6", r)))
        .filter(|(_, r)| r.destination == "default" && r.gateway.is_some())
        .map(|(family, r)| Gateway {
            family,
            address: r.gateway.clone().unwrap_or_default(),
            interface: r.interface.clone(),
            metric: r.metric,
            protocol: r.protocol.clone(),
        })
        .collect();

    NetworkView {
        checked_at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0),
        hostname: std::fs::read_to_string("/proc/sys/kernel/hostname")
            .map(|s| s.trim().to_string())
            .unwrap_or_default(),
        search_domains,
        gateways,
        dns,
        dns_source,
        proxy,
        manager,
        config_files,
        interfaces,
        routes,
        routes6,
        problems,
    }
}

/// `name` from the usual places, so it works with a short PATH.
fn program(name: &str) -> String {
    ["/usr/sbin", "/usr/bin", "/sbin", "/bin"]
        .iter()
        .map(|dir| format!("{dir}/{name}"))
        .find(|path| Path::new(path).exists())
        .unwrap_or_else(|| name.to_string())
}

async fn run(program: &str, args: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(RUN_TIMEOUT, command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

// ---- Parsing ------------------------------------------------------------------

fn str_of(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// `ip -d -j addr show`.
pub fn parse_links(text: &str) -> Vec<RawLink> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let name = str_of(item, "ifname")?;
            let flags = item
                .get("flags")
                .and_then(Value::as_array)
                .map(|flags| {
                    flags
                        .iter()
                        .filter_map(|f| f.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let addresses = item
                .get("addr_info")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|a| {
                            let family = match a.get("family").and_then(Value::as_str)? {
                                "inet" => "ipv4",
                                "inet6" => "ipv6",
                                _ => return None,
                            };
                            Some(Address {
                                family,
                                address: str_of(a, "local")?,
                                prefix: a.get("prefixlen").and_then(Value::as_u64).unwrap_or(0)
                                    as u8,
                                dynamic: a.get("dynamic").and_then(Value::as_bool).unwrap_or(false),
                                scope: str_of(a, "scope").unwrap_or_else(|| "global".into()),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let link_type = str_of(item, "link_type").unwrap_or_default();
            let mac = str_of(item, "address")
                .filter(|mac| link_type == "ether" && mac != "00:00:00:00:00:00");
            Some(RawLink {
                name,
                flags,
                operstate: str_of(item, "operstate").unwrap_or_else(|| "UNKNOWN".into()),
                info_kind: item
                    .get("linkinfo")
                    .and_then(|info| str_of(info, "info_kind")),
                mac,
                mtu: item.get("mtu").and_then(Value::as_i64),
                master: str_of(item, "master"),
                alt_names: item
                    .get("altnames")
                    .and_then(Value::as_array)
                    .map(|names| {
                        names
                            .iter()
                            .filter_map(|n| n.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
                link_type,
                addresses,
            })
        })
        .collect()
}

/// `ip -j route` (either family).
pub fn parse_routes(text: &str) -> Vec<Route> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let destination = str_of(item, "dst")?;
            let flags: Vec<&str> = item
                .get("flags")
                .and_then(Value::as_array)
                .map(|flags| flags.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            Some(Route {
                destination,
                gateway: str_of(item, "gateway"),
                interface: str_of(item, "dev"),
                protocol: str_of(item, "protocol"),
                scope: str_of(item, "scope"),
                metric: item.get("metric").and_then(Value::as_i64),
                source: str_of(item, "prefsrc"),
                link_down: flags.contains(&"linkdown"),
                kind: str_of(item, "type").filter(|kind| kind != "unicast"),
            })
        })
        .collect()
}

/// An address networkctl prints as a list of bytes.
fn address_from_bytes(family: i64, bytes: &[Value]) -> Option<String> {
    let bytes: Vec<u8> = bytes
        .iter()
        .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
        .collect::<Option<_>>()?;
    match (family, bytes.len()) {
        (2, 4) => Some(std::net::Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]).to_string()),
        (10, 16) => {
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&bytes);
            Some(std::net::Ipv6Addr::from(octets).to_string())
        }
        _ => None,
    }
}

/// `networkctl status --json=short`.
pub fn parse_networkctl(text: &str) -> HashMap<String, LinkExtra> {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return HashMap::new();
    };
    let Some(items) = value.get("Interfaces").and_then(Value::as_array) else {
        return HashMap::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let name = str_of(item, "Name")?;
            let dns = item
                .get("DNS")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|entry| {
                            let family = entry.get("Family").and_then(Value::as_i64)?;
                            let bytes = entry.get("Address").and_then(Value::as_array)?;
                            Some((
                                address_from_bytes(family, bytes)?,
                                str_of(entry, "ConfigSource"),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some((
                name,
                LinkExtra {
                    kind: str_of(item, "Type"),
                    driver: str_of(item, "Driver"),
                    vendor: str_of(item, "Vendor"),
                    model: str_of(item, "Model"),
                    ssid: str_of(item, "SSID"),
                    network_file: str_of(item, "NetworkFile"),
                    alt_names: item
                        .get("AlternativeNames")
                        .and_then(Value::as_array)
                        .map(|names| {
                            names
                                .iter()
                                .filter_map(|n| n.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default(),
                    dns,
                },
            ))
        })
        .collect()
}

/// `iw dev X link`: the Wi-Fi network, signal and speeds.
pub fn parse_iw_link(text: &str) -> Option<Wifi> {
    if text.trim_start().starts_with("Not connected") {
        return Some(Wifi::default());
    }
    let mut wifi = Wifi::default();
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("SSID:") {
            wifi.ssid = Some(rest.trim().to_string()).filter(|s| !s.is_empty());
        } else if let Some(rest) = line.strip_prefix("signal:") {
            wifi.signal_dbm = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse::<f64>().ok())
                .map(|n| n.round() as i64);
        } else if let Some(rest) = line.strip_prefix("freq:") {
            wifi.frequency_mhz = rest.trim().parse::<f64>().ok();
        } else if let Some(rest) = line.strip_prefix("rx bitrate:") {
            wifi.rx_bitrate = bitrate(rest);
        } else if let Some(rest) = line.strip_prefix("tx bitrate:") {
            wifi.tx_bitrate = bitrate(rest);
        }
    }
    Some(wifi)
}

/// "144.4 MBit/s MCS 15 short GI" → "144.4 Mbit/s".
fn bitrate(text: &str) -> Option<String> {
    let mut words = text.split_whitespace();
    let number = words.next()?;
    let unit = words.next().unwrap_or("MBit/s").replace("MBit", "Mbit");
    Some(format!("{number} {unit}"))
}

/// Name servers and search domains from a resolv.conf.
pub fn parse_resolv(text: &str) -> (Vec<String>, Vec<String>) {
    let mut servers = Vec::new();
    let mut search = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let mut words = line.split_whitespace();
        match words.next() {
            Some("nameserver") => {
                if let Some(address) = words.next() {
                    if !servers.iter().any(|s| s == address) {
                        servers.push(address.to_string());
                    }
                }
            }
            Some("search" | "domain") => {
                for domain in words {
                    if domain != "." && !search.iter().any(|s| s == domain) {
                        search.push(domain.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    (servers, search)
}

/// `NAME=value` lines (quotes and `export` allowed).
pub fn parse_environment(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (name, value) = line.split_once('=')?;
            let value = value.trim().trim_matches(|c| c == '"' || c == '\'');
            (!value.is_empty()).then(|| (name.trim().to_string(), value.to_string()))
        })
        .collect()
}

/// Hide a password in `scheme://user:password@host`.
pub fn redact_url(value: &str) -> String {
    let Some(scheme_end) = value.find("://") else {
        return value.to_string();
    };
    let rest = &value[scheme_end + 3..];
    let host_end = rest.find('/').unwrap_or(rest.len());
    match rest[..host_end].rfind('@') {
        Some(at) => {
            let user = rest[..at].split(':').next().unwrap_or("");
            format!("{}{user}:•••{}", &value[..scheme_end + 3], &rest[at..])
        }
        None => value.to_string(),
    }
}

/// What /sys/class/net/X shows about a link.
#[derive(Debug, Clone, Copy, Default)]
struct SysMarks {
    device: bool,
    wireless: bool,
    bridge: bool,
    tun: bool,
    bonding: bool,
}

fn kind_of(link: &RawLink, extra: &LinkExtra, marks: &SysMarks) -> &'static str {
    if link.link_type == "loopback" {
        return "loopback";
    }
    // `ip -d` names the kind; without it, sysfs and networkctl tell.
    let info_kind = link.info_kind.as_deref().or_else(|| {
        let driver = extra.driver.as_deref();
        let kind = extra.kind.as_deref();
        if marks.bridge || kind == Some("bridge") {
            Some("bridge")
        } else if marks.tun
            || matches!(driver, Some("tun" | "wireguard"))
            || kind == Some("wireguard")
        {
            Some("tun")
        } else if driver == Some("veth") || (link.name.starts_with("veth") && !marks.device) {
            Some("veth")
        } else if marks.bonding || kind == Some("bond") {
            Some("bond")
        } else if kind == Some("vlan") || driver == Some("802.1Q VLAN Support") {
            Some("vlan")
        } else {
            None
        }
    });
    match info_kind {
        Some("veth") => return "container",
        Some("bridge") => {
            return if link.name == "docker0" || link.name.starts_with("br-") {
                "docker"
            } else {
                "bridge"
            }
        }
        Some("tun" | "wireguard" | "tap") => return "vpn",
        Some("bond") => return "bond",
        Some("vlan") => return "vlan",
        _ => {}
    }
    if marks.wireless || extra.kind.as_deref() == Some("wlan") {
        "wifi"
    } else if marks.device && link.link_type == "ether" {
        "ethernet"
    } else if link.link_type == "none" {
        "vpn"
    } else {
        "virtual"
    }
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "ethernet" => 0,
        "wifi" => 1,
        "bond" | "vlan" => 2,
        "vpn" => 3,
        "bridge" => 4,
        "virtual" => 5,
        "docker" => 6,
        "container" => 7,
        _ => 8,
    }
}

/// "off" when turned off, "connected" with a carrier, else "disconnected".
fn state_of(flags: &[String]) -> &'static str {
    let has = |flag: &str| flags.iter().any(|f| f == flag);
    if !has("UP") {
        "off"
    } else if has("LOWER_UP") {
        "connected"
    } else {
        "disconnected"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINKS: &str = r#"[
      {"ifindex":1,"ifname":"lo","flags":["LOOPBACK","UP","LOWER_UP"],"mtu":65536,"operstate":"UNKNOWN","link_type":"loopback","address":"00:00:00:00:00:00","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8,"scope":"host"}]},
      {"ifindex":2,"ifname":"eno2","flags":["NO-CARRIER","BROADCAST","MULTICAST","UP"],"mtu":1500,"operstate":"DOWN","link_type":"ether","address":"9c:2d:cd:11:22:33","altnames":["enp3s0"],"addr_info":[]},
      {"ifindex":3,"ifname":"wlo1","flags":["BROADCAST","MULTICAST","UP","LOWER_UP"],"mtu":1500,"operstate":"UP","link_type":"ether","address":"50:e0:85:2e:8e:b1","addr_info":[{"family":"inet","local":"192.168.1.6","prefixlen":24,"scope":"global","dynamic":true},{"family":"inet6","local":"fe80::52e0:85ff:fe2e:8eb1","prefixlen":64,"scope":"link"}]},
      {"ifindex":4,"ifname":"tailscale0","flags":["POINTOPOINT","MULTICAST","NOARP","UP","LOWER_UP"],"mtu":1280,"operstate":"UNKNOWN","link_type":"none","linkinfo":{"info_kind":"tun"},"addr_info":[{"family":"inet","local":"100.88.1.2","prefixlen":32,"scope":"global"}]},
      {"ifindex":5,"ifname":"docker0","flags":["NO-CARRIER","BROADCAST","MULTICAST","UP"],"mtu":1500,"operstate":"DOWN","link_type":"ether","address":"62:d4:a2:d1:c1:7f","linkinfo":{"info_kind":"bridge"},"addr_info":[{"family":"inet","local":"172.17.0.1","prefixlen":16,"scope":"global"}]},
      {"ifindex":9,"ifname":"veth131603c","flags":["BROADCAST","MULTICAST","UP","LOWER_UP"],"mtu":1500,"master":"br-13f4eeefd784","operstate":"UP","link_type":"ether","address":"ae:01:02:03:04:05","linkinfo":{"info_kind":"veth"},"addr_info":[]}
    ]"#;

    #[test]
    fn reads_links() {
        let links = parse_links(LINKS);
        assert_eq!(links.len(), 6);
        let wlo1 = &links[2];
        assert_eq!(wlo1.name, "wlo1");
        assert_eq!(wlo1.addresses.len(), 2);
        assert!(wlo1.addresses[0].dynamic);
        assert_eq!(wlo1.addresses[0].prefix, 24);
        assert_eq!(wlo1.addresses[1].family, "ipv6");
        assert_eq!(links[0].mac, None);
        assert_eq!(links[1].alt_names, vec!["enp3s0".to_string()]);
        assert_eq!(links[5].master.as_deref(), Some("br-13f4eeefd784"));

        let extra = LinkExtra::default();
        let none = SysMarks::default();
        let device = SysMarks {
            device: true,
            ..SysMarks::default()
        };
        let wireless = SysMarks {
            device: true,
            wireless: true,
            ..SysMarks::default()
        };
        assert_eq!(kind_of(&links[0], &extra, &none), "loopback");
        assert_eq!(kind_of(&links[1], &extra, &device), "ethernet");
        assert_eq!(kind_of(&links[2], &extra, &wireless), "wifi");
        assert_eq!(kind_of(&links[3], &extra, &none), "vpn");
        assert_eq!(kind_of(&links[4], &extra, &none), "docker");
        assert_eq!(kind_of(&links[5], &extra, &none), "container");

        // Without `ip -d` (through the root helper): sysfs and networkctl.
        let mut plain: Vec<RawLink> = links.clone();
        for link in &mut plain {
            link.info_kind = None;
        }
        let bridge = SysMarks {
            bridge: true,
            ..SysMarks::default()
        };
        let tun = SysMarks {
            tun: true,
            ..SysMarks::default()
        };
        assert_eq!(kind_of(&plain[3], &extra, &tun), "vpn");
        assert_eq!(kind_of(&plain[4], &extra, &bridge), "docker");
        assert_eq!(kind_of(&plain[5], &extra, &none), "container");
        let veth = LinkExtra {
            driver: Some("veth".into()),
            ..LinkExtra::default()
        };
        let mut renamed = plain[5].clone();
        renamed.name = "eth9".into();
        assert_eq!(kind_of(&renamed, &veth, &none), "container");
        assert_eq!(kind_of(&renamed, &extra, &none), "virtual");

        assert_eq!(state_of(&links[1].flags), "disconnected");
        assert_eq!(state_of(&links[2].flags), "connected");
        assert_eq!(state_of(&["BROADCAST".to_string()]), "off");
    }

    #[test]
    fn reads_routes() {
        let routes = parse_routes(
            r#"[{"dst":"default","gateway":"192.168.1.1","dev":"wlo1","protocol":"dhcp","prefsrc":"192.168.1.6","metric":600,"flags":[]},
                {"dst":"172.17.0.0/16","dev":"docker0","protocol":"kernel","scope":"link","prefsrc":"172.17.0.1","flags":["linkdown"]},
                {"type":"unreachable","dst":"10.9.0.0/16","flags":[]}]"#,
        );
        assert_eq!(routes.len(), 3);
        assert_eq!(routes[0].gateway.as_deref(), Some("192.168.1.1"));
        assert_eq!(routes[0].metric, Some(600));
        assert!(routes[1].link_down);
        assert_eq!(routes[2].kind.as_deref(), Some("unreachable"));
        assert!(parse_routes("not json").is_empty());
    }

    #[test]
    fn reads_networkctl() {
        let extras = parse_networkctl(
            r#"{"Interfaces":[{"Name":"wlo1","Type":"wlan","Driver":"iwlwifi","Vendor":"Intel Corporation","Model":"Wireless-AC 9560","SSID":"Home","NetworkFile":"/run/systemd/network/10-netplan-wlo1.network","AlternativeNames":["wlp0s20f3"],
                "DNS":[{"Family":2,"Address":[182,8,64,13],"ConfigSource":"DHCPv4"},{"Family":10,"Address":[32,1,72,96,72,96,0,0,0,0,0,0,0,0,136,136],"ConfigSource":"static"}]}]}"#,
        );
        let wlo1 = &extras["wlo1"];
        assert_eq!(wlo1.kind.as_deref(), Some("wlan"));
        assert_eq!(wlo1.ssid.as_deref(), Some("Home"));
        assert_eq!(
            wlo1.dns,
            vec![
                ("182.8.64.13".to_string(), Some("DHCPv4".to_string())),
                (
                    "2001:4860:4860::8888".to_string(),
                    Some("static".to_string())
                ),
            ]
        );
        assert_eq!(wlo1.alt_names, vec!["wlp0s20f3".to_string()]);
    }

    #[test]
    fn reads_wifi() {
        let wifi = parse_iw_link(
            "Connected to bc:bd:84:54:69:61 (on wlo1)\n\tSSID: Home\n\tfreq: 5805.0\n\tsignal: -61 dBm\n\trx bitrate: 130.0 MBit/s MCS 15\n\ttx bitrate: 144.4 MBit/s MCS 15 short GI\n",
        )
        .unwrap();
        assert_eq!(wifi.ssid.as_deref(), Some("Home"));
        assert_eq!(wifi.signal_dbm, Some(-61));
        assert_eq!(wifi.frequency_mhz, Some(5805.0));
        assert_eq!(wifi.tx_bitrate.as_deref(), Some("144.4 Mbit/s"));
        assert_eq!(parse_iw_link("Not connected.\n"), Some(Wifi::default()));
    }

    #[test]
    fn reads_resolv_and_environment() {
        let (servers, search) = parse_resolv(
            "# comment\nnameserver 182.8.64.13\nnameserver 182.8.64.11\nnameserver 182.8.64.13\nsearch tail5b89b2.ts.net .\n",
        );
        assert_eq!(servers, vec!["182.8.64.13", "182.8.64.11"]);
        assert_eq!(search, vec!["tail5b89b2.ts.net"]);
        let env = parse_environment(
            "PATH=\"/usr/bin\"\nexport https_proxy='http://proxy:3128'\n# x\nEMPTY=\n",
        );
        assert_eq!(
            env,
            vec![
                ("PATH".to_string(), "/usr/bin".to_string()),
                ("https_proxy".to_string(), "http://proxy:3128".to_string()),
            ]
        );
    }

    #[test]
    fn reads_the_helper_answer() {
        let sections = split_sections(
            "@@addr\n[{\"ifname\":\"lo\"}]\n\n@@route4\n[]\n\n@@route6\n\n@@iw wlo1\nConnected to x\n\tSSID: Home\n",
        );
        let names: Vec<&str> = sections.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec!["addr", "route4", "route6", "iw wlo1"]);
        assert_eq!(sections[0].1.trim(), "[{\"ifname\":\"lo\"}]");
        assert!(sections[2].1.trim().is_empty());
        assert!(sections[3].1.contains("SSID: Home"));
        // The script takes no input and only reads.
        for word in ["ip -j addr show", "ip -j route show table main", "iw dev"] {
            assert!(HELPER_SCRIPT.contains(word));
        }
        for word in [" add ", " del", " set ", "netplan", ">"] {
            assert!(
                !HELPER_SCRIPT.replace("2>/dev/null", "").contains(word),
                "{word}"
            );
        }
    }

    #[test]
    fn hides_proxy_passwords() {
        assert_eq!(
            redact_url("http://bob:secret@proxy.lan:3128/"),
            "http://bob:•••@proxy.lan:3128/"
        );
        assert_eq!(redact_url("http://proxy.lan:3128"), "http://proxy.lan:3128");
        assert_eq!(redact_url("localhost,127.0.0.1"), "localhost,127.0.0.1");
    }

    #[tokio::test]
    #[ignore = "runs the helper script (as root: directly)"]
    async fn helper_script_answers() {
        let run = crate::security::firewall::run_root(HELPER_SCRIPT, 15)
            .await
            .unwrap();
        let sections = split_sections(&run.stdout);
        let get = |name: &str| {
            sections
                .iter()
                .find(|(n, _)| n == name)
                .map(|(_, b)| b.clone())
                .unwrap_or_default()
        };
        let links = parse_links(&get("addr"));
        let routes = parse_routes(&get("route4"));
        println!(
            "{} links, {} routes, {} bytes, sections {:?}",
            links.len(),
            routes.len(),
            run.stdout.len(),
            sections.iter().map(|(n, _)| n).collect::<Vec<_>>()
        );
        assert!(!links.is_empty());
        assert!(!routes.is_empty());
    }

    #[tokio::test]
    #[ignore = "reads this machine's network"]
    async fn looks_at_this_machine() {
        let view = view().await;
        println!("{}", serde_json::to_string_pretty(&view).unwrap());
        assert!(!view.interfaces.is_empty());
    }
}
