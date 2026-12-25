//! Control Panel → Security → Ports: every port in use on this server, the
//! program behind it, and who can reach it. An administrator picks who may
//! use a port ([`Access`]); RAST turns that into firewall rules
//! ([`super::reach`]), or into its own rules for ports Docker opens
//! ([`super::docker_ports`]), and every change can undo itself
//! ([`super::guard`]).
//!
//! Reading needs root (whose port it is, ufw's rules), so one fixed
//! read-only script ([`SCRIPT`]) runs through the root helper.

use std::{
    collections::{BTreeMap, HashMap},
    net::IpAddr,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use super::{
    docker_ports::{self, Closed},
    firewall::{parse_added_rule, run_root, section, sections, sh_quote, AddedRule},
    guard,
    reach::{self, is_private, is_tailscale, Access, Lan, Net, Step, Target},
};
use crate::{
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
    state::AppState,
};

/// Pages asking within this long share one answer.
const FRESH_FOR: Duration = Duration::from_secs(4);
const RUN_SECS: u32 = 20;
/// Linux picks ports from here on for programs that only send (UDP).
const PASSING: u16 = 32_768;

/// What root is asked. It only reads.
pub const SCRIPT: &str = r#"export LC_ALL=C
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
have() { command -v "$1" >/dev/null 2>&1; }
sec() { printf '\n@@%s\n' "$1"; }
sec tools
for t in ufw firewall-cmd iptables ss systemd-run flock docker; do
  if have "$t"; then echo "$t"; fi
done
if have ufw; then
  sec ufw
  ufw status verbose 2>&1 | head -n 5 | cut -c1-300
  sec ufw-added
  ufw show added 2>&1 | head -n 400 | cut -c1-400
fi
if have firewall-cmd; then
  sec firewalld
  firewall-cmd --state 2>&1 | head -n 1
fi
if have iptables; then
  sec input
  iptables -S INPUT 2>/dev/null | head -n 60 | cut -c1-200
fi
sec addr
ip -j addr show 2>/dev/null
sec route
ip -j route show default 2>/dev/null
sec route6
ip -j -6 route show default 2>/dev/null
sec devices
for d in /sys/class/net/*/device; do
  if [ -e "$d" ]; then d=${d%/device}; echo "${d##*/}"; fi
done
if have ss; then
  sec listen
  ss -Htulpn 2>/dev/null | head -n 400 | cut -c1-400
  sec units
  ss -Htulpn 2>/dev/null | grep -o 'pid=[0-9]*' | cut -c5- | sort -un | head -n 300 | while read -r p; do
    c=$(tail -n 1 "/proc/$p/cgroup" 2>/dev/null | cut -c1-300)
    if [ -n "$c" ]; then echo "$p $c"; fi
  done
fi
if have docker; then
  sec docker
  timeout 5 docker ps --no-trunc --format '{{.ID}} {{.Names}} {{.Ports}}' 2>/dev/null | head -n 200 | cut -c1-1000
fi
if [ -f /etc/rast/docker-ports.sh ]; then
  sec docker-ports
  grep '^# rast ' /etc/rast/docker-ports.sh | head -n 200 | cut -c1-300
fi
"#;

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// What decides who gets in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Firewall {
    /// ufw filters: RAST can change every port.
    Ufw,
    /// ufw is there, turned off.
    UfwOff,
    /// Another firewall filters; RAST shows ports and leaves it alone.
    Other,
    #[default]
    None,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortsReport {
    pub checked_at: i64,
    /// The root helper answered.
    pub helper: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub helper_error: Option<String>,
    pub firewall: Firewall,
    /// A mistake can undo itself here; without that nothing is changed.
    pub guard: bool,
    pub net: Net,
    pub ports: Vec<PortView>,
    #[serde(skip)]
    pub(super) rules: Vec<AddedRule>,
    #[serde(skip)]
    pub(super) by_default: bool,
    #[serde(skip)]
    pub(super) closed: Vec<Closed>,
}

/// A port somebody uses, or one the firewall has a rule for.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PortView {
    pub proto: String,
    pub port: u16,
    /// What people call it: "SSH", a container, a service.
    pub name: String,
    pub program: Option<String>,
    pub container: Option<String>,
    /// Something answers there now.
    pub listening: bool,
    /// Only this server can use it: the program listens on `localhost`.
    pub local: bool,
    /// A program's passing port for its own outgoing traffic.
    pub passing: bool,
    /// Docker hands it to a container, past ufw.
    pub docker: bool,
    /// Who reaches it now.
    pub access: Access,
    /// Who the rules would let in; differs from `access` when the program
    /// listens on some addresses only.
    pub allowed: Access,
    /// The one address it answers on, unless `localhost` reaches it too.
    #[serde(skip)]
    pub only_at: Option<IpAddr>,
    /// The program answers on Tailscale's address only.
    pub only_tailscale: bool,
    /// Particular addresses with a rule of their own.
    pub others: Vec<Other>,
    /// The firewall has a rule for this port alone.
    pub ruled: bool,
    /// `ssh`, `rast` or `web`: closing it can shut people out.
    pub care: Option<&'static str>,
    /// Why it cannot be changed here.
    pub fixed: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Other {
    pub from: String,
    pub comment: Option<String>,
}

/// Whether a port is a program's own business: answers to what it sent out,
/// or how Tailscale's devices find each other. Nobody opens or closes these.
fn is_passing(proto: &str, port: u16, program: Option<&str>) -> bool {
    let tailscale = program == Some("tailscaled");
    match proto {
        // DHCP's client side.
        "udp" => {
            tailscale
                || matches!(port, 68 | 546)
                || (port >= PASSING && known(proto, port).is_none())
        }
        _ => tailscale && port >= PASSING,
    }
}

/// The app a container `rast-web-<app>-<release>` belongs to.
fn web_app_of(container: &str) -> Option<&str> {
    let (app, release) = container.strip_prefix("rast-web-")?.rsplit_once('-')?;
    (!app.is_empty() && release.bytes().all(|b| b.is_ascii_digit())).then_some(app)
}

/// Web apps by the names people gave them.
async fn name_web_apps(state: &AppState, report: &mut PortsReport) {
    for view in &mut report.ports {
        let Some(app) = view.container.as_deref().and_then(web_app_of) else {
            continue;
        };
        let name: Option<String> =
            sqlx::query_scalar("SELECT name FROM sandbox_projects WHERE id = ?")
                .bind(app)
                .fetch_optional(&state.db)
                .await
                .unwrap_or(None);
        if let Some(name) = name.filter(|name| !name.trim().is_empty()) {
            view.name = name;
        }
    }
}

/// Names of well-known ports.
fn known(proto: &str, port: u16) -> Option<&'static str> {
    Some(match (proto, port) {
        ("tcp", 21) => "FTP",
        ("tcp", 22) => "SSH",
        ("tcp", 25) => "Mail (SMTP)",
        (_, 53) => "DNS",
        ("udp", 67 | 68) => "DHCP",
        ("tcp", 80) => "Web",
        ("udp", 123) => "Time (NTP)",
        ("tcp", 139 | 445) => "Windows file sharing",
        ("tcp", 143 | 993) => "Mail (IMAP)",
        ("tcp" | "udp", 443) => "Web (HTTPS)",
        ("tcp", 465 | 587) => "Mail (sending)",
        ("tcp" | "udp", 631) => "Printing",
        ("tcp", 1433) => "SQL Server",
        ("udp", 1900) => "Device discovery",
        ("tcp", 2049) => "NFS",
        ("tcp", 3306) => "MySQL",
        ("tcp", 3389) => "Remote Desktop",
        ("tcp", 5432) => "PostgreSQL",
        ("udp", 5353) => "Device discovery (mDNS)",
        ("tcp", 5900) => "VNC",
        ("tcp", 6379) => "Redis",
        ("tcp", 8096) => "Jellyfin",
        ("tcp", 8123) => "Home Assistant",
        ("tcp", 9090) => "Cockpit",
        ("tcp", 25565) => "Minecraft",
        ("udp", 41641) => "Tailscale",
        ("udp", 51820) => "WireGuard",
        ("tcp", 27017) => "MongoDB",
        ("tcp", 32400) => "Plex",
        _ => return None,
    })
}

/// One line of `ss -Htulpn`.
#[derive(Debug, Clone, PartialEq)]
struct Socket {
    proto: String,
    /// `None`: every address.
    address: Option<IpAddr>,
    interface: Option<String>,
    port: u16,
    program: Option<String>,
    pid: Option<u32>,
}

fn parse_socket(line: &str) -> Option<Socket> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let proto = match *words.first()? {
        "tcp" => "tcp",
        "udp" => "udp",
        _ => return None,
    };
    let (host, port) = words.get(4)?.rsplit_once(':')?;
    let (host, interface) = match host.split_once('%') {
        Some((host, interface)) => (host, Some(interface.trim_end_matches(']').to_string())),
        None => (host, None),
    };
    let host = host.trim_matches(|c| c == '[' || c == ']');
    let address = match host {
        "*" => None,
        host => Some(host.parse::<IpAddr>().ok()?).filter(|ip| !ip.is_unspecified()),
    };
    let users = line.split_once("users:((").map(|(_, users)| users);
    Some(Socket {
        proto: proto.into(),
        address,
        interface,
        port: port.parse().ok()?,
        program: users
            .and_then(|u| u.strip_prefix('"'))
            .and_then(|u| u.split_once('"'))
            .map(|(name, _)| name.to_string()),
        pid: users
            .and_then(|u| u.split_once("pid="))
            .and_then(|(_, rest)| rest.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(|pid| pid.parse().ok()),
    })
}

/// A container and the ports it publishes: (proto, port, everywhere).
#[derive(Debug, Clone, Default, PartialEq)]
struct Container {
    id: String,
    name: String,
    ports: Vec<(String, u16, Option<IpAddr>)>,
}

/// `<id> <name> 0.0.0.0:8080->80/tcp, [::]:8080->80/tcp, 9000/tcp`.
fn parse_container(line: &str) -> Option<Container> {
    let mut words = line.trim().splitn(3, ' ');
    let (id, name) = (words.next()?.to_string(), words.next()?.to_string());
    let mut ports = Vec::new();
    for part in words.next().unwrap_or("").split(", ") {
        let Some((outside, inside)) = part.split_once("->") else {
            continue;
        };
        let proto = inside.rsplit_once('/').map_or("tcp", |(_, proto)| proto);
        let Some((host, range)) = outside.rsplit_once(':') else {
            continue;
        };
        let host = host
            .trim_matches(|c| c == '[' || c == ']')
            .parse::<IpAddr>()
            .ok()
            .filter(|ip| !ip.is_unspecified());
        let (first, last) = range.split_once('-').unwrap_or((range, range));
        if let (Ok(first), Ok(last)) = (first.parse::<u16>(), last.parse::<u16>()) {
            for port in first..=last.min(first.saturating_add(200)) {
                ports.push((proto.to_string(), port, host));
            }
        }
    }
    Some(Container { id, name, ports })
}

/// `/system.slice/docker-<id>.scope` → the container; `…/nginx.service` →
/// the service.
fn owner(cgroup: &str, containers: &[Container]) -> (Option<String>, Option<String>) {
    let last = cgroup.rsplit('/').find(|part| !part.is_empty());
    let last = last.unwrap_or("");
    if let Some(id) = last
        .strip_prefix("docker-")
        .and_then(|rest| rest.strip_suffix(".scope"))
    {
        let name = containers
            .iter()
            .find(|c| c.id == id)
            .map(|c| c.name.clone());
        return (name.or_else(|| Some("a container".into())), None);
    }
    let service = cgroup
        .split('/')
        .rev()
        .find_map(|part| part.strip_suffix(".service"))
        .filter(|name| !name.starts_with("user@"))
        .map(|name| name.split('@').next().unwrap_or(name).to_string());
    (None, service)
}

/// Interfaces and default routes → how the server is connected.
fn parse_net(addr: &str, routes: &[&str], devices: &[String]) -> Net {
    let mut net = Net::default();
    for text in routes {
        for route in crate::network::parse_routes(text) {
            if let Some(name) = route
                .interface
                .filter(|name| super::firewall::valid_interface(name))
            {
                if !net.uplinks.contains(&name) {
                    net.uplinks.push(name);
                }
            }
        }
    }
    for link in crate::network::parse_links(addr) {
        if link.name == "lo" || !super::firewall::valid_interface(&link.name) {
            continue;
        }
        let real = devices.contains(&link.name) || net.uplinks.contains(&link.name);
        for address in &link.addresses {
            let Ok(ip) = address.address.parse::<IpAddr>() else {
                continue;
            };
            net.addresses.push(ip);
            if link.name.starts_with("tailscale") || is_tailscale(ip) {
                net.tailscale = Some(link.name.clone());
                continue;
            }
            if !real {
                continue;
            }
            if is_private(ip) {
                if ip.is_ipv4() && matches!(ip, IpAddr::V4(v4) if v4.is_link_local()) {
                    continue;
                }
                if let Ok(network) = IpNet::new(ip, address.prefix) {
                    let lan = Lan {
                        interface: link.name.clone(),
                        network: network.trunc(),
                    };
                    if !net.lan.contains(&lan) {
                        net.lan.push(lan);
                    }
                }
            } else if ip.is_ipv4() {
                net.public = true;
            }
        }
    }
    net
}

/// Whether a line of `iptables -S INPUT` is somebody's firewall. Tailscale,
/// fail2ban, Docker, libvirt and a firewall that is off leave rules there
/// too, and those close no port.
fn filters(line: &str) -> bool {
    const HELPERS: &[&str] = &["ts-", "f2b-", "ufw-", "DOCKER", "LIBVIRT_", "KUBE-"];
    let line = line.trim();
    if let Some(policy) = line.strip_prefix("-P INPUT ") {
        return policy != "ACCEPT";
    }
    let Some(rule) = line.strip_prefix("-A INPUT ") else {
        return false;
    };
    let target = rule
        .split_once("-j ")
        .and_then(|(_, rest)| rest.split_whitespace().next());
    target.is_some_and(|t| t != "ACCEPT" && !HELPERS.iter().any(|name| t.starts_with(name)))
}

/// The script's answer as a report.
pub fn parse_report(stdout: &str, rast_port: u16, now: i64) -> PortsReport {
    let all = sections(stdout);
    let lines = |name: &str| section(&all, name).unwrap_or_default();
    let tools: Vec<&str> = lines("tools").iter().map(|line| line.trim()).collect();
    let mut report = PortsReport {
        checked_at: now,
        helper: true,
        guard: tools.contains(&"systemd-run") && tools.contains(&"flock"),
        ..PortsReport::default()
    };

    let ufw = lines("ufw");
    let ufw_on = ufw.iter().any(|line| line.trim() == "Status: active");
    let other = lines("firewalld")
        .first()
        .is_some_and(|line| line.trim() == "running")
        || lines("input").iter().any(|line| filters(line));
    report.firewall = if ufw_on {
        Firewall::Ufw
    } else if other {
        Firewall::Other
    } else if tools.contains(&"ufw") {
        Firewall::UfwOff
    } else {
        Firewall::None
    };
    report.by_default = match report.firewall {
        Firewall::Ufw => ufw.iter().any(|line| line.contains("allow (incoming)")),
        _ => true,
    };
    report.rules = lines("ufw-added")
        .iter()
        .filter_map(|line| line.trim().strip_prefix("ufw "))
        .filter_map(parse_added_rule)
        .collect();
    let route = lines("route").join("");
    let route6 = lines("route6").join("");
    report.net = parse_net(
        &lines("addr").join(""),
        &[&route, &route6],
        &lines("devices")
            .iter()
            .map(|line| line.trim().to_string())
            .collect::<Vec<_>>(),
    );
    report.closed = docker_ports::parse(&lines("docker-ports").join("\n"));

    let containers: Vec<Container> = lines("docker")
        .iter()
        .filter_map(|line| parse_container(line))
        .collect();
    let cgroups: HashMap<u32, &str> = lines("units")
        .iter()
        .filter_map(|line| {
            let (pid, cgroup) = line.trim().split_once(' ')?;
            Some((pid.parse().ok()?, cgroup))
        })
        .collect();

    // Everything that uses a port, one entry per protocol and number.
    #[derive(Default)]
    struct Found {
        everywhere: bool,
        loopback: bool,
        at: Option<IpAddr>,
        tailscale: bool,
        outside: bool,
        program: Option<String>,
        container: Option<String>,
        service: Option<String>,
        docker: bool,
    }
    let mut found: BTreeMap<(u16, String), Found> = BTreeMap::new();
    let net = report.net.clone();
    let place = |entry: &mut Found, address: Option<IpAddr>, interface: Option<&str>| {
        let ip = match address {
            None if interface.is_none() => return entry.everywhere = true,
            None => None,
            Some(ip) => Some(ip),
        };
        entry.loopback |= ip == Some(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
        entry.at = entry.at.or(ip);
        if interface == Some("lo") || ip.is_some_and(|ip| ip.is_loopback()) {
            return;
        }
        let over_tailscale = interface.is_some() && interface == net.tailscale.as_deref()
            || ip.is_some_and(is_tailscale);
        if over_tailscale {
            entry.tailscale = true;
        } else if ip
            .is_none_or(|ip| net.lan.iter().any(|lan| lan.network.contains(&ip)) || !is_private(ip))
        {
            entry.outside = true;
        }
        // What is left listens on a bridge for this server's containers.
    };
    for socket in lines("listen").iter().filter_map(|line| parse_socket(line)) {
        let entry = found
            .entry((socket.port, socket.proto.clone()))
            .or_default();
        place(entry, socket.address, socket.interface.as_deref());
        if socket.program.as_deref() == Some("docker-proxy") {
            entry.docker = true;
            continue;
        }
        if let Some(cgroup) = socket.pid.and_then(|pid| cgroups.get(&pid)) {
            let (container, service) = owner(cgroup, &containers);
            entry.container = entry.container.take().or(container);
            entry.service = entry.service.take().or(service);
        }
        entry.program = entry.program.take().or(socket.program);
    }
    for container in &containers {
        for (proto, port, address) in &container.ports {
            let entry = found.entry((*port, proto.clone())).or_default();
            entry.docker = true;
            entry.container = Some(container.name.clone());
            place(entry, *address, None);
        }
    }

    for ((port, proto), entry) in found {
        let outside = entry.everywhere || entry.outside;
        let on_tailscale = entry.everywhere || entry.tailscale;
        let closed = report
            .closed
            .iter()
            .find(|c| c.port == port && c.proto == proto);
        let allowed = if entry.docker {
            closed
                .map(Closed::access)
                .unwrap_or(Access {
                    everyone: true,
                    ..Access::default()
                })
                .normal()
        } else {
            reach::access(
                &report.rules_in_force(),
                report.by_default,
                &proto,
                port,
                &net,
            )
        };
        let local = !outside && !on_tailscale;
        let program = entry.program.clone();
        let service = entry.service.clone();
        let ssh = program.as_deref() == Some("sshd")
            || matches!(service.as_deref(), Some("ssh" | "sshd"))
            || (proto == "tcp" && port == 22);
        let care = if local {
            None
        } else if ssh && proto == "tcp" {
            Some("ssh")
        } else if proto == "tcp" && port == rast_port {
            Some("rast")
        } else if proto == "tcp" && matches!(port, 80 | 443) {
            Some("web")
        } else {
            None
        };
        let name = if ssh && proto == "tcp" {
            "SSH".to_string()
        } else if proto == "tcp" && port == rast_port {
            "RAST".to_string()
        } else if let Some(container) = entry.container.clone() {
            container
        } else if let Some(name) = known(&proto, port) {
            name.to_string()
        } else if program.as_deref() == Some("tailscaled") {
            // `tailscale serve`: a page here, handed to the owner's devices.
            "Tailscale Serve".to_string()
        } else {
            service
                .filter(|name| name != "docker")
                .or_else(|| program.clone())
                .unwrap_or_else(|| "Unknown program".into())
        };
        let others = if entry.docker {
            Vec::new()
        } else {
            reach::others(&report.rules, &proto, port, &net)
                .into_iter()
                .map(|rule| Other {
                    from: rule.from.clone(),
                    comment: rule.comment.clone(),
                })
                .collect()
        };
        report.ports.push(PortView {
            passing: !entry.docker && is_passing(&proto, port, program.as_deref()),
            access: Access {
                network: allowed.network && outside,
                tailscale: allowed.tailscale && on_tailscale,
                everyone: allowed.everyone && outside,
            },
            allowed,
            only_at: entry.at.filter(|_| !entry.everywhere && !entry.loopback),
            only_tailscale: on_tailscale && !outside,
            port,
            name,
            program,
            container: entry.container,
            listening: true,
            local,
            docker: entry.docker,
            others,
            ruled: !entry.docker && reach::ruled(&report.rules, &proto, port),
            care,
            fixed: None,
            proto,
        });
    }

    // Rules for a port nobody uses now.
    if report.firewall == Firewall::Ufw {
        for (proto, port, name) in idle_rules(&report) {
            let allowed = reach::access(&report.rules, report.by_default, &proto, port, &net);
            let others = reach::others(&report.rules, &proto, port, &net)
                .into_iter()
                .map(|rule| Other {
                    from: rule.from.clone(),
                    comment: rule.comment.clone(),
                })
                .collect();
            report.ports.push(PortView {
                proto,
                port,
                name,
                access: allowed,
                allowed,
                others,
                ruled: true,
                ..PortView::default()
            });
        }
    }
    for view in &mut report.ports {
        view.fixed = fixed(report.firewall, report.guard, view, &tools);
    }
    report
        .ports
        .sort_by(|a, b| (a.port, &a.proto).cmp(&(b.port, &b.proto)));
    report
}

/// Why a port cannot be changed here, if so.
fn fixed(firewall: Firewall, guard: bool, view: &PortView, tools: &[&str]) -> Option<String> {
    // Its rule can still go.
    if view.local && !view.ruled {
        return Some("Only programs on this server can use it.".into());
    }
    if !guard {
        return Some(
            "This server lacks systemd-run or flock, which RAST needs to undo a mistake.".into(),
        );
    }
    if view.docker && !view.local {
        return (!tools.contains(&"iptables"))
            .then(|| "Closing a container's port needs iptables.".into());
    }
    match firewall {
        Firewall::Ufw => None,
        Firewall::UfwOff => Some("The firewall is off, so every port is open.".into()),
        Firewall::Other => Some("Another firewall runs this server's ports.".into()),
        Firewall::None => Some("Install the firewall to open and close ports.".into()),
    }
}

/// Ports that have a rule of their own and no program: (proto, port, name).
fn idle_rules(report: &PortsReport) -> Vec<(String, u16, String)> {
    let mut out: Vec<(String, u16, String)> = Vec::new();
    for rule in &report.rules {
        if rule.route || rule.direction != "in" || rule.app.is_some() {
            continue;
        }
        let Some(port) = rule.port.as_deref().and_then(|p| p.parse::<u16>().ok()) else {
            continue;
        };
        let protos: &[&str] = match rule.proto.as_deref() {
            Some("tcp") => &["tcp"],
            Some("udp") => &["udp"],
            None | Some("any") => &["tcp", "udp"],
            _ => continue,
        };
        let used = report.ports.iter().any(|p| p.port == port);
        for proto in protos {
            let taken = if protos.len() == 2 {
                used
            } else {
                report
                    .ports
                    .iter()
                    .any(|p| p.port == port && p.proto == *proto)
            };
            if taken || out.iter().any(|(p, n, _)| p == proto && *n == port) {
                continue;
            }
            let name = rule
                .comment
                .clone()
                .or_else(|| known(proto, port).map(str::to_string))
                .unwrap_or_else(|| "Rule without a name".into());
            out.push((proto.to_string(), port, name));
        }
    }
    out
}

impl PortsReport {
    /// ufw's rules count only while it is on.
    fn rules_in_force(&self) -> Vec<AddedRule> {
        if self.firewall == Firewall::Ufw {
            self.rules.clone()
        } else {
            Vec::new()
        }
    }
}

// ---------------------------------------------------------------------------
// Reading
// ---------------------------------------------------------------------------

type Cached = Mutex<Option<(Instant, Arc<PortsReport>)>>;

fn cache() -> &'static Cached {
    static CACHE: OnceLock<Cached> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// The ports now (a look from the last [`FRESH_FOR`] is shared).
pub async fn report(state: &AppState, fresh: bool) -> Arc<PortsReport> {
    let mut slot = cache().lock().await;
    if !fresh {
        if let Some((at, report)) = slot.as_ref() {
            if at.elapsed() < FRESH_FOR {
                return report.clone();
            }
        }
    }
    let now = db::now_ms();
    let mut report = match run_root(SCRIPT, RUN_SECS).await {
        Ok(run) if !run.stdout.trim().is_empty() => {
            parse_report(&run.stdout, state.config.bind.port(), now)
        }
        Ok(run) => PortsReport {
            checked_at: now,
            helper_error: Some(run.stderr.trim().chars().take(400).collect()),
            ..PortsReport::default()
        },
        Err(error) => PortsReport {
            checked_at: now,
            helper_error: Some(error),
            ..PortsReport::default()
        },
    };
    name_web_apps(state, &mut report).await;
    let report = Arc::new(report);
    let changed = slot
        .as_ref()
        .is_some_and(|(_, old)| old.ports != report.ports || old.firewall != report.firewall);
    *slot = Some((Instant::now(), report.clone()));
    drop(slot);
    if changed {
        super::changed(state, "ports", json!({}));
    }
    report
}

/// The report as pages get it, with a change that waits for its answer.
pub fn report_json(report: &PortsReport) -> Value {
    let mut value = serde_json::to_value(report).unwrap_or(Value::Null);
    if let (Some(object), Value::Object(guard)) = (value.as_object_mut(), guard::view()) {
        object.extend(guard);
        object.insert(
            "installing".into(),
            json!(crate::packages::components::running_job("ufw")),
        );
    }
    value
}

// ---------------------------------------------------------------------------
// Changing
// ---------------------------------------------------------------------------

/// Who may use a port from now on.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccessBody {
    pub proto: String,
    pub port: u16,
    pub access: Access,
    /// The name its rules get.
    #[serde(default)]
    pub name: String,
    /// Take the rules for particular addresses away as well.
    #[serde(default)]
    pub drop_others: bool,
    /// Only say what would happen.
    #[serde(default)]
    pub preview: bool,
}

/// A name that fits in a firewall rule.
fn label(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control() && !matches!(c, '\'' | '"' | '\\'))
        .take(60)
        .collect::<String>()
        .trim()
        .to_string()
}

/// "this network and Tailscale", for the question and the activity log.
fn people(access: Access) -> &'static str {
    let access = access.normal();
    match (access.everyone, access.network, access.tailscale) {
        (true, _, _) => "everyone",
        (_, true, true) => "your network and Tailscale",
        (_, true, false) => "your network",
        (_, false, true) => "Tailscale",
        _ => "nobody but this server",
    }
}

/// The steps as root commands.
fn commands(steps: &[Step]) -> Result<String, String> {
    let mut out = String::new();
    for step in steps {
        let quoted = |words: &[String]| {
            words
                .iter()
                .map(|word| sh_quote(word))
                .collect::<Vec<_>>()
                .join(" ")
        };
        out.push_str(&match step {
            Step::Delete(spec) => super::firewall::delete_command(spec)?,
            Step::Append(words) => format!("ufw {} 2>&1", quoted(words)),
            Step::Prepend(words) => format!("ufw prepend {} 2>&1", quoted(words)),
        });
        out.push_str(" || exit 7\n");
    }
    Ok(out)
}

/// What a change does and what to think of first.
#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Preview {
    /// The commands, for those who want to see them.
    commands: Vec<String>,
    /// The administrator seems to come in this way.
    you: bool,
}

/// The interface an address comes in on.
fn arrives_on(net: &Net, address: IpAddr) -> Option<&str> {
    if is_tailscale(address) {
        return net.tailscale.as_deref();
    }
    net.lan
        .iter()
        .find(|lan| lan.network.contains(&address))
        .map(|lan| lan.interface.as_str())
        .or(net.uplinks.first().map(String::as_str))
}

/// Whether the rules now would turn `peer` away from RAST. A proxy or
/// tunnel on this server always gets through.
pub async fn shut_out(state: &AppState, peer: Option<IpAddr>) -> bool {
    let Some(peer) = peer.filter(|ip| !ip.is_loopback()) else {
        return false;
    };
    let report = report(state, true).await;
    let net = &report.net;
    report.firewall == Firewall::Ufw
        && !net.addresses.contains(&peer)
        && !reach::allowed(
            &report.rules,
            report.by_default,
            "tcp",
            state.config.bind.port(),
            reach::Visitor::Address(peer, arrives_on(net, peer)),
            net,
        )
}

/// Whether `client` reaches RAST by a port this change closes for them.
fn cuts_off(report: &PortsReport, after: &[AddedRule], body: &AccessBody, client: IpAddr) -> bool {
    if client.is_loopback() || body.proto != "tcp" {
        return false;
    }
    let view = report
        .ports
        .iter()
        .find(|p| p.port == body.port && p.proto == body.proto);
    if !view.is_some_and(|v| matches!(v.care, Some("rast" | "web"))) {
        return false;
    }
    let net = &report.net;
    let on = arrives_on(net, client);
    let ask = |rules: &[AddedRule]| {
        reach::allowed(
            rules,
            report.by_default,
            &body.proto,
            body.port,
            reach::Visitor::Address(client, on),
            net,
        )
    };
    ask(&report.rules) && !ask(after)
}

/// POST /api/security/ports/access.
pub async fn set_access(
    state: &AppState,
    user: &AuthUser,
    client: IpAddr,
    body: AccessBody,
) -> AppResult<Value> {
    if !matches!(body.proto.as_str(), "tcp" | "udp") || body.port == 0 {
        return Err(AppError::bad_request(
            "a port is a number from 1 to 65535, for TCP or UDP",
        ));
    }
    let report = report(state, true).await;
    if !report.helper {
        return Err(AppError::unavailable(
            report
                .helper_error
                .clone()
                .unwrap_or_else(|| "the root helper did not answer".into()),
        ));
    }
    let view = report
        .ports
        .iter()
        .find(|p| p.port == body.port && p.proto == body.proto);
    let refused = match view {
        Some(view) if !view.local => view.fixed.clone(),
        // A rule for a program that is not there yet.
        _ => fixed(
            report.firewall,
            report.guard,
            &PortView::default(),
            &["iptables"],
        ),
    };
    if let Some(why) = refused {
        return Err(AppError::conflict(why));
    }
    let name = match label(&body.name) {
        name if !name.is_empty() => name,
        _ => view.map(|v| label(&v.name)).unwrap_or_default(),
    };
    let want = body.access.normal();
    let docker = view.is_some_and(|v| v.docker && !v.local);
    let (script, preview) = if docker {
        let list = docker_ports::with(&report.closed, &body.proto, body.port, want);
        let preview = Preview {
            commands: vec![if want.everyone {
                format!("Docker's port {} is open again", body.port)
            } else {
                format!("iptables -t raw: {} for port {}", people(want), body.port)
            }],
            you: false,
        };
        (docker_ports::apply(&list, &report.net), preview)
    } else {
        let steps = reach::plan(
            &report.rules,
            report.by_default,
            &report.net,
            Target {
                proto: &body.proto,
                port: body.port,
                label: &name,
            },
            want,
            body.drop_others,
        )
        .map_err(AppError::conflict)?;
        if steps.is_empty() && !body.preview {
            return Ok(report_json(&report));
        }
        let after = reach::after(&report.rules, &steps);
        let preview = Preview {
            commands: steps.iter().map(Step::command).collect(),
            you: cuts_off(&report, &after, &body, client),
        };
        (commands(&steps).map_err(AppError::conflict)?, preview)
    };
    if body.preview {
        return Ok(json!({ "preview": preview }));
    }
    let title = if name.is_empty() {
        format!("port {}", body.port)
    } else {
        format!("{name} (port {})", body.port)
    };
    guard::change(
        state,
        user,
        &client.to_string(),
        "security.ports.access",
        format!("{title}: open to {}", people(want)),
        &script,
    )
    .await?;
    let now = self::report(state, true).await;
    super::firewall::report(state, true).await;
    super::changed(state, "firewall", json!({}));
    // The rules say it; the server's own look has to agree.
    let got = now
        .ports
        .iter()
        .find(|p| p.port == body.port && p.proto == body.proto)
        .map(|p| p.allowed)
        .unwrap_or_else(|| {
            reach::access(&now.rules, now.by_default, &body.proto, body.port, &now.net)
        });
    let mut expect = want;
    if !docker {
        expect.network &= !now.net.lan.is_empty();
        expect.tailscale &= now.net.tailscale.is_some();
    }
    if got != expect {
        guard::undo(state, user, &client.to_string()).await?;
        self::report(state, true).await;
        return Err(AppError::unavailable(
            "The firewall took the change in another way than asked, so RAST undid it.",
        ));
    }
    Ok(report_json(&now))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADDR: &str = r#"[{"ifname":"lo","addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8}]},{"ifname":"wlo1","link_type":"ether","addr_info":[{"family":"inet","local":"192.168.1.6","prefixlen":24}]},{"ifname":"tailscale0","addr_info":[{"family":"inet","local":"100.106.80.24","prefixlen":32}]},{"ifname":"docker0","addr_info":[{"family":"inet","local":"172.17.0.1","prefixlen":16}]}]"#;
    const ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn sample(status: &str) -> String {
        format!(
            "\n@@tools\nufw\niptables\nss\nsystemd-run\nflock\ndocker\n\
\n@@ufw\nStatus: {status}\nLogging: on (low)\nDefault: deny (incoming), allow (outgoing), deny (routed)\n\
\n@@ufw-added\nAdded user rules (see 'ufw status' for running firewall):\n\
ufw allow 22/tcp comment 'SSH (key-only)'\n\
ufw allow in on tailscale0 comment 'Tailscale mesh'\n\
ufw allow from 192.168.1.0/24 to any port 8090 proto tcp comment 'monitor (LAN)'\n\
ufw allow from 172.16.0.0/12 to any port 8090 proto tcp comment 'monitor (docker)'\n\
ufw allow from 192.168.1.0/24 to any port 25565 proto tcp comment 'minecraft (LAN)'\n\
\n@@addr\n{ADDR}\n\
\n@@route\n[{{\"dst\":\"default\",\"gateway\":\"192.168.1.1\",\"dev\":\"wlo1\"}}]\n\
\n@@devices\nwlo1\neno2\n\
\n@@listen\n\
tcp LISTEN 0 4096 0.0.0.0:22 0.0.0.0:* users:((\"systemd\",pid=1,fd=118))\n\
tcp LISTEN 0 4096 [::]:22 [::]:* users:((\"systemd\",pid=1,fd=119))\n\
tcp LISTEN 0 4096 0.0.0.0:631 0.0.0.0:* users:((\"cupsd\",pid=74,fd=8))\n\
tcp LISTEN 0 2048 0.0.0.0:8090 0.0.0.0:* users:((\"python3\",pid=77,fd=9))\n\
tcp LISTEN 0 511 100.106.80.24:3080 0.0.0.0:* users:((\"node\",pid=76,fd=26))\n\
tcp LISTEN 0 4096 100.106.80.24%tailscale0:8082 0.0.0.0:* users:((\"tailscaled\",pid=66,fd=25))\n\
tcp LISTEN 0 4096 0.0.0.0:9000 0.0.0.0:* users:((\"docker-proxy\",pid=94,fd=7))\n\
tcp LISTEN 0 4096 127.0.0.1:5432 0.0.0.0:* users:((\"postgres\",pid=95,fd=7))\n\
tcp LISTEN 0 4096 172.17.0.1:8788 0.0.0.0:* users:((\"node\",pid=96,fd=7))\n\
tcp LISTEN 0 4096 *:7000 *:* users:((\"server\",pid=97,fd=7))\n\
udp UNCONN 0 0 *:48543 *:* users:((\"cloudflared\",pid=70,fd=7))\n\
\n@@units\n1 0::/init.scope\n74 0::/system.slice/cups.service\n77 0::/system.slice/monitor.service\n76 0::/user.slice/user-1000.slice/user@1000.service/app.slice/notes.service\n97 0::/system.slice/docker-{ID}.scope\n\
\n@@docker\n{ID} game 0.0.0.0:9000->80/tcp, [::]:9000->80/tcp, 5000/tcp\nffff web 127.0.0.1:32768->8080/tcp\n"
        )
    }

    fn at(report: &PortsReport, proto: &str, port: u16) -> PortView {
        report
            .ports
            .iter()
            .find(|p| p.port == port && p.proto == proto)
            .cloned()
            .unwrap_or_else(|| panic!("{proto}/{port}: {:#?}", report.ports))
    }

    fn who(view: &PortView) -> (bool, bool, bool) {
        (
            view.access.network,
            view.access.tailscale,
            view.access.everyone,
        )
    }

    #[test]
    fn reads_every_port_with_its_name_and_visitors() {
        let report = parse_report(&sample("active"), 8721, 1);
        assert_eq!(report.firewall, Firewall::Ufw);
        assert!(report.guard && !report.net.public);
        assert_eq!(report.net.tailscale.as_deref(), Some("tailscale0"));
        assert_eq!(report.net.lan.len(), 1);

        let ssh = at(&report, "tcp", 22);
        assert_eq!((ssh.name.as_str(), ssh.care), ("SSH", Some("ssh")));
        assert_eq!(who(&ssh), (true, true, true));
        let monitor = at(&report, "tcp", 8090);
        assert_eq!(monitor.name, "monitor");
        assert_eq!(who(&monitor), (true, true, false));
        assert_eq!(monitor.others[0].from, "172.16.0.0/12");
        // Printing listens everywhere; ufw lets only Tailscale through.
        assert_eq!(who(&at(&report, "tcp", 631)), (false, true, false));
        // Bound to Tailscale's address.
        let notes = at(&report, "tcp", 3080);
        assert_eq!(notes.only_at, Some("100.106.80.24".parse().unwrap()));
        assert_eq!(at(&report, "tcp", 5432).only_at, None);
        assert_eq!(monitor.only_at, None);
        assert_eq!(notes.name, "notes");
        assert!(notes.only_tailscale);
        assert_eq!(who(&notes), (false, true, false));
        assert!(at(&report, "tcp", 8082).only_tailscale);
        // Docker's port is open whatever ufw says.
        let game = at(&report, "tcp", 9000);
        assert!(game.docker && game.fixed.is_none());
        assert_eq!(game.name, "game");
        assert_eq!(who(&game), (true, true, true));
        // A container on the host's network counts as a program.
        let host = at(&report, "tcp", 7000);
        assert_eq!((host.name.as_str(), host.docker), ("game", false));
        for local in [5432, 8788, 32768] {
            let view = at(&report, "tcp", local);
            assert!(view.local && view.fixed.is_some(), "{view:?}");
        }
        assert!(at(&report, "udp", 48543).passing);
        // A rule nobody uses now.
        let idle = at(&report, "tcp", 25565);
        assert!(!idle.listening);
        assert_eq!(idle.name, "minecraft (LAN)");
        assert_eq!(who(&idle), (true, true, false));
    }

    #[test]
    fn without_a_firewall_every_port_is_open() {
        let report = parse_report(&sample("inactive"), 8721, 1);
        assert_eq!(report.firewall, Firewall::UfwOff);
        let monitor = at(&report, "tcp", 8090);
        assert_eq!(who(&monitor), (true, true, true));
        assert!(monitor.fixed.unwrap().contains("off"));
        // Containers have rules of their own.
        assert!(at(&report, "tcp", 9000).fixed.is_none());
    }

    #[test]
    fn helpers_of_other_programs_are_no_firewall() {
        for line in [
            "-P INPUT ACCEPT",
            "-A INPUT -j ts-input",
            "-A INPUT -p tcp -m multiport --dports 22 -j f2b-sshd",
            "-A INPUT -j ufw-before-input",
            "-A INPUT -i lo -j ACCEPT",
        ] {
            assert!(!filters(line), "{line}");
        }
        for line in [
            "-P INPUT DROP",
            "-A INPUT -p tcp -m tcp --dport 3306 -j DROP",
            "-A INPUT -j my-firewall",
        ] {
            assert!(filters(line), "{line}");
        }
    }

    #[test]
    fn closed_docker_ports_are_read_back() {
        let text = format!(
            "{}\n@@docker-ports\n# rast {{\"proto\":\"tcp\",\"port\":9000,\"network\":true,\"tailscale\":false}}\n",
            sample("active")
        );
        let report = parse_report(&text, 8721, 1);
        assert_eq!(who(&at(&report, "tcp", 9000)), (true, false, false));
    }

    #[test]
    fn passing_ports_and_web_apps_are_told_apart() {
        assert!(is_passing("udp", 48543, Some("cloudflared")));
        assert!(is_passing("udp", 41641, Some("tailscaled")));
        assert!(is_passing("tcp", 48094, Some("tailscaled")));
        assert!(is_passing("udp", 68, Some("systemd-network")));
        assert!(!is_passing("tcp", 8082, Some("tailscaled")));
        assert!(!is_passing("tcp", 48094, Some("server")));
        assert!(!is_passing("udp", 51820, None));
        assert_eq!(web_app_of("rast-web-ab-12-cd-7"), Some("ab-12-cd"));
        assert_eq!(web_app_of("rast-web-ab-x"), None);
        assert_eq!(web_app_of("game"), None);
    }

    #[test]
    fn a_rented_server_has_an_address_of_its_own() {
        let addr = r#"[{"ifname":"eth0","link_type":"ether","addr_info":[{"family":"inet","local":"203.0.113.7","prefixlen":24}]}]"#;
        let net = parse_net(
            addr,
            &[r#"[{"dst":"default","gateway":"203.0.113.1","dev":"eth0"}]"#],
            &[],
        );
        assert!(net.public && net.lan.is_empty());
        assert_eq!(net.uplinks, ["eth0"]);
    }

    #[test]
    fn closing_the_way_in_is_noticed() {
        let report = parse_report(&sample("active"), 8090, 1);
        let body = AccessBody {
            proto: "tcp".into(),
            port: 8090,
            ..AccessBody::default()
        };
        let steps = reach::plan(
            &report.rules,
            false,
            &report.net,
            Target {
                proto: "tcp",
                port: 8090,
                label: "RAST",
            },
            Access::default(),
            false,
        )
        .unwrap();
        let after = reach::after(&report.rules, &steps);
        let cut = |ip: &str| cuts_off(&report, &after, &body, ip.parse().unwrap());
        assert!(cut("192.168.1.20"));
        assert!(cut("100.101.102.103"));
        // Through a proxy or tunnel on this server nothing changes.
        assert!(!cut("127.0.0.1"));
        assert!(!cut("203.0.113.9"));
    }

    /// Reads this server's ports and prints what closing each would run; it
    /// runs none of that.
    #[tokio::test]
    #[ignore = "runs the real read-only script; needs root"]
    async fn the_script_runs_here() {
        let run = run_root(SCRIPT, RUN_SECS).await.unwrap();
        let report = parse_report(&run.stdout, 8721, 1);
        println!(
            "{:?} guard={} {:?}",
            report.firewall, report.guard, report.net
        );
        for view in &report.ports {
            let target = Target {
                proto: &view.proto,
                port: view.port,
                label: &view.name,
            };
            let nobody = Access::default();
            let steps = reach::plan(&report.rules, false, &report.net, target, nobody, true);
            println!(
                "{}/{} {} | {:?} | local={} passing={} docker={} care={:?} others={:?} fixed={:?}\n    close: {:?}",
                view.proto,
                view.port,
                view.name,
                who(view),
                view.local,
                view.passing,
                view.docker,
                view.care,
                view.others,
                view.fixed,
                steps.map(|s| s.iter().map(Step::command).collect::<Vec<_>>())
            );
        }
        assert!(report.helper && !report.ports.is_empty());
    }

    #[test]
    fn commands_stop_at_the_first_error() {
        let report = parse_report(&sample("active"), 8721, 1);
        let steps = reach::plan(
            &report.rules,
            false,
            &report.net,
            Target {
                proto: "tcp",
                port: 22,
                label: "SSH",
            },
            Access {
                network: true,
                ..Access::default()
            },
            false,
        )
        .unwrap();
        let script = commands(&steps).unwrap();
        assert_eq!(script.matches("|| exit 7").count(), steps.len());
        assert!(
            script.contains("ufw --force delete 'allow' '22/tcp'"),
            "{script}"
        );
        let ok = std::process::Command::new("sh")
            .args(["-n", "-c", &script])
            .status()
            .unwrap();
        assert!(ok.success(), "{script}");
        assert_eq!(label("it's \"mine\"\\\n"), "its mine");
    }
}
