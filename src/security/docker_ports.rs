//! Closing ports that Docker opens. Docker sends visitors on to its
//! containers before ufw sees them, so ufw's rules say nothing about a
//! container's published port. RAST keeps a chain of its own in the `raw`
//! table, which comes before Docker's: it turns new connections to a closed
//! port away unless they come from somebody allowed.
//!
//! The chain is written by [`FILE`], a script only root can change. It holds
//! what was chosen as well (`# rast {…}` lines), and `rast-docker-ports.service`
//! runs it when the server starts, before Docker.

use serde::{Deserialize, Serialize};

use super::reach::{Access, Net};

/// The script; root's, in root's folder.
pub const FILE: &str = "/etc/rast/docker-ports.sh";
pub const UNIT: &str = "/etc/systemd/system/rast-docker-ports.service";
pub const CHAIN: &str = "RAST-PORTS";
/// Marks the lines that hold the choices.
const MARK: &str = "# rast ";

/// A container's port that not everybody may use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Closed {
    pub proto: String,
    pub port: u16,
    #[serde(default)]
    pub network: bool,
    #[serde(default)]
    pub tailscale: bool,
}

impl Closed {
    pub fn access(&self) -> Access {
        Access {
            network: self.network,
            tailscale: self.tailscale,
            everyone: false,
        }
    }
}

/// The choices in the script's text.
pub fn parse(text: &str) -> Vec<Closed> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix(MARK))
        .filter_map(|json| serde_json::from_str::<Closed>(json).ok())
        .filter(|c| matches!(c.proto.as_str(), "tcp" | "udp") && c.port > 0)
        .collect()
}

/// The list with one port changed.
pub fn with(list: &[Closed], proto: &str, port: u16, want: Access) -> Vec<Closed> {
    let want = want.normal();
    let mut out: Vec<Closed> = list
        .iter()
        .filter(|c| !(c.proto == proto && c.port == port))
        .cloned()
        .collect();
    if !want.everyone {
        out.push(Closed {
            proto: proto.into(),
            port,
            network: want.network,
            tailscale: want.tailscale,
        });
    }
    out.sort_by(|a, b| (a.port, &a.proto).cmp(&(b.port, &b.proto)));
    out
}

/// `iptables-restore` lines for one family.
fn rules(list: &[Closed], net: &Net, v6: bool) -> String {
    let mut out = format!("*raw\n:{CHAIN} - [0:0]\n");
    let mut add = |rule: String| {
        out.push_str(&format!("-A {CHAIN} {rule}\n"));
    };
    // Only connections to this server, and never its own containers.
    add("-m addrtype ! --dst-type LOCAL -j RETURN".into());
    add("-i lo -j RETURN".into());
    add("-i docker0 -j RETURN".into());
    let own = |name: &str| net.lan.iter().any(|lan| lan.interface.starts_with(name));
    if !own("br-") {
        add("-i br-+ -j RETURN".into());
    }
    for closed in list {
        let (proto, port) = (&closed.proto, closed.port);
        if closed.network {
            for lan in &net.lan {
                if lan.network.addr().is_ipv6() == v6 {
                    add(format!(
                        "-s {} -p {proto} --dport {port} -j RETURN",
                        lan.network
                    ));
                }
            }
        }
        if closed.tailscale {
            if let Some(name) = net.tailscale.as_deref() {
                add(format!("-i {name} -p {proto} --dport {port} -j RETURN"));
            }
        }
        // Like ufw: new connections; open ones run on.
        let new = if proto == "tcp" { " --syn" } else { "" };
        add(format!("-p {proto} --dport {port}{new} -j DROP"));
    }
    out.push_str("COMMIT\n");
    out
}

/// The whole script.
fn script(list: &[Closed], net: &Net) -> String {
    let marks: String = list
        .iter()
        .filter_map(|c| serde_json::to_string(c).ok())
        .map(|json| format!("{MARK}{json}\n"))
        .collect();
    format!(
        r#"#!/bin/sh
# Written by RAST (Control Panel, Security, Ports): who may use the ports
# Docker opens. `sh {FILE} clear` takes the rules away.
{marks}PATH=/usr/sbin:/usr/bin:/sbin:/bin
jump() {{
  "$1" -w 10 -t raw -C PREROUTING -j {CHAIN} 2>/dev/null || "$1" -w 10 -t raw -I PREROUTING -j {CHAIN}
}}
if [ "$1" = clear ]; then
  for t in iptables ip6tables; do
    command -v "$t" >/dev/null 2>&1 || continue
    "$t" -w 10 -t raw -D PREROUTING -j {CHAIN} 2>/dev/null
    "$t" -w 10 -t raw -F {CHAIN} 2>/dev/null
    "$t" -w 10 -t raw -X {CHAIN} 2>/dev/null
  done
  exit 0
fi
iptables-restore -w 10 --noflush <<'V4' && jump iptables || exit 1
{v4}V4
if command -v ip6tables-restore >/dev/null 2>&1 && [ -e /proc/net/if_inet6 ]; then
  ip6tables-restore -w 10 --noflush <<'V6' && jump ip6tables || exit 1
{v6}V6
fi
"#,
        v4 = rules(list, net, false),
        v6 = rules(list, net, true),
    )
}

/// Root commands that take everything RAST wrote away again.
pub fn remove() -> String {
    format!(
        "if [ -f {FILE} ]; then sh {FILE} clear; rm -f {FILE}; fi\n\
         if [ -f {UNIT} ]; then systemctl disable --quiet rast-docker-ports.service 2>/dev/null; rm -f {UNIT}; systemctl daemon-reload; fi\n\
         true"
    )
}

/// The change as root commands: write the script and its unit, and run it.
/// An empty list takes everything away again.
pub fn apply(list: &[Closed], net: &Net) -> String {
    if list.is_empty() {
        return remove();
    }
    format!(
        r#"command -v iptables-restore >/dev/null 2>&1 || {{ echo 'iptables is not installed'; exit 4; }}
mkdir -p /etc/rast || exit 4
cat > {FILE}.new <<'RAST_PORTS'
{script}RAST_PORTS
chown root:root {FILE}.new && chmod 0755 {FILE}.new && mv -f {FILE}.new {FILE} || exit 4
cat > {UNIT} <<'RAST_UNIT'
[Unit]
Description=RAST: who may use the ports Docker opens
Documentation=https://runrast.com/apps/#control-panel
DefaultDependencies=no
After=local-fs.target
Before=network-pre.target docker.service
Wants=network-pre.target
ConditionPathExists={FILE}

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh {FILE}

[Install]
WantedBy=multi-user.target
RAST_UNIT
chmod 0644 {UNIT}
systemctl daemon-reload
systemctl enable --quiet rast-docker-ports.service 2>&1 || exit 4
sh {FILE} 2>&1"#,
        script = script(list, net),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::reach::Lan;

    fn net() -> Net {
        Net {
            lan: vec![
                Lan {
                    interface: "wlo1".into(),
                    network: "192.168.1.0/24".parse().unwrap(),
                },
                Lan {
                    interface: "wlo1".into(),
                    network: "fd12:3456::/64".parse().unwrap(),
                },
            ],
            tailscale: Some("tailscale0".into()),
            ..Net::default()
        }
    }

    #[test]
    fn choices_survive_the_script() {
        let none = Access::default();
        let network = Access {
            network: true,
            ..none
        };
        let list = with(&with(&[], "tcp", 8080, none), "udp", 53, network);
        assert_eq!(parse(&script(&list, &net())), list);
        // Open to everyone again: nothing to keep.
        let everyone = Access {
            everyone: true,
            ..none
        };
        assert_eq!(
            with(&with(&list, "tcp", 8080, everyone), "udp", 53, everyone),
            []
        );
        assert!(
            parse("# rast {\"proto\":\"tcp; reboot\",\"port\":80}\n# rast nonsense").is_empty()
        );
    }

    #[test]
    fn the_allowed_come_before_the_drop() {
        let list = with(
            &[],
            "tcp",
            8080,
            Access {
                network: true,
                tailscale: true,
                everyone: false,
            },
        );
        let v4 = rules(&list, &net(), false);
        let at = |text: &str| v4.find(text).unwrap_or_else(|| panic!("{text}\n{v4}"));
        let drop = at("-p tcp --dport 8080 --syn -j DROP");
        assert!(at("-s 192.168.1.0/24 -p tcp --dport 8080 -j RETURN") < drop);
        assert!(at("-i tailscale0 -p tcp --dport 8080 -j RETURN") < drop);
        assert!(at("-i br-+ -j RETURN") < drop);
        assert!(!v4.contains("fd12"));
        assert!(rules(&list, &net(), true).contains("-s fd12:3456::/64"));
    }

    #[test]
    fn a_network_on_a_bridge_is_not_taken_for_docker() {
        let mut net = net();
        net.lan[0].interface = "br-lan".into();
        assert!(!rules(&[], &net, false).contains("br-+"));
    }

    #[test]
    fn scripts_are_valid_shell() {
        let list = with(&[], "tcp", 8080, Access::default());
        for text in [
            script(&list, &net()),
            apply(&list, &net()),
            apply(&[], &net()),
        ] {
            let out = std::process::Command::new("sh")
                .args(["-n", "-c", &text])
                .output()
                .unwrap();
            assert!(out.status.success(), "{text}");
        }
    }
}
