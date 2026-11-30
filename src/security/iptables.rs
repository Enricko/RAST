//! iptables as Control Panel → Security → iptables lists it. The rules of
//! `iptables -S` (and `-t nat -S`) are grouped by chain, each rule split into
//! what it matches (protocol, addresses, interfaces, ports, state, comment)
//! and where it sends the packet. Read-only: ufw, Docker and fail2ban write
//! these rules, and Firewall → Firewall Rules changes ufw's.

use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Chain {
    pub name: String,
    /// `ACCEPT` / `DROP` for the built-in chains.
    pub policy: Option<String>,
    pub builtin: bool,
    /// Who made it: `ufw`, `docker`, `fail2ban`, `tailscale`, `kubernetes`,
    /// `libvirt`, or none.
    pub owner: Option<&'static str>,
    pub rules: Vec<Rule>,
    /// Rules elsewhere that jump here.
    pub references: usize,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    /// The rule as `iptables -S` prints it, without `-A CHAIN`.
    pub spec: String,
    /// `ACCEPT`, `DROP`, `REJECT`, `LOG`, `RETURN`, `DNAT`, a chain…
    pub target: Option<String>,
    /// The target is another chain (`-j` to a user chain, or `-g`).
    pub jump: bool,
    pub protocol: Option<String>,
    pub source: Option<String>,
    pub destination: Option<String>,
    pub in_interface: Option<String>,
    pub out_interface: Option<String>,
    /// `--dport` / `--dports` (destination) ports.
    pub ports: Option<String>,
    pub source_ports: Option<String>,
    /// Connection states (`RELATED,ESTABLISHED`).
    pub states: Option<String>,
    pub comment: Option<String>,
    /// What else it says (`--to-destination 172.17.0.2:80`, `--limit 3/min`).
    pub extra: Vec<String>,
}

/// Built-in chains of the filter and nat tables.
const BUILTIN: [&str; 5] = ["INPUT", "FORWARD", "OUTPUT", "PREROUTING", "POSTROUTING"];

/// Words of a rule, with `"…"` quoting as iptables prints it.
pub fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quoted => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            '"' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(current);
    }
    out
}

fn owner_of(chain: &str) -> Option<&'static str> {
    let lower = chain.to_ascii_lowercase();
    if lower.starts_with("ufw-") || lower.starts_with("ufw6-") {
        Some("ufw")
    } else if lower.starts_with("docker") {
        Some("docker")
    } else if lower.starts_with("f2b-") {
        Some("fail2ban")
    } else if lower.starts_with("ts-") {
        Some("tailscale")
    } else if lower.starts_with("kube-") || lower.starts_with("cali-") {
        Some("kubernetes")
    } else if lower.starts_with("libvirt") {
        Some("libvirt")
    } else {
        None
    }
}

/// One `-A` rule's words after the chain name.
pub fn parse_rule(args: &[String]) -> Rule {
    let mut rule = Rule {
        spec: args
            .iter()
            .map(|word| {
                if word.is_empty() || word.contains(char::is_whitespace) {
                    format!("\"{word}\"")
                } else {
                    word.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" "),
        ..Rule::default()
    };
    let mut negate = false;
    let mut i = 0;
    while i < args.len() {
        let option = args[i].as_str();
        if option == "!" {
            negate = true;
            i += 1;
            continue;
        }
        // An option's value: the next word, unless that is another option.
        let value = args
            .get(i + 1)
            .filter(|next| !next.starts_with('-') || next.parse::<i64>().is_ok())
            .cloned();
        let shown = value.as_ref().map(|v| {
            if negate {
                format!("not {v}")
            } else {
                v.clone()
            }
        });
        let mut used_value = value.is_some();
        match option {
            "-p" | "--protocol" => rule.protocol = shown,
            "-s" | "--source" => rule.source = shown,
            "-d" | "--destination" => rule.destination = shown,
            "-i" | "--in-interface" => rule.in_interface = shown,
            "-o" | "--out-interface" => rule.out_interface = shown,
            "--dport" | "--dports" | "--destination-port" | "--destination-ports" => {
                rule.ports = shown.map(|p| p.replace(':', "–"));
            }
            "--sport" | "--sports" | "--source-port" | "--source-ports" => {
                rule.source_ports = shown.map(|p| p.replace(':', "–"));
            }
            "--ctstate" | "--state" => rule.states = shown,
            "--comment" => {
                rule.comment = value.map(|c| c.trim_matches('\'').to_string());
            }
            "-j" | "--jump" | "-g" | "--goto" => {
                rule.jump = option.starts_with("-g") || option == "--goto";
                rule.target = value;
            }
            // A match module's name: what follows tells.
            "-m" | "--match" => {}
            _ => {
                if option.starts_with('-') {
                    let name = option.trim_start_matches('-');
                    rule.extra.push(match &shown {
                        Some(v) => format!("{name} {v}"),
                        None => {
                            used_value = false;
                            if negate {
                                format!("not {name}")
                            } else {
                                name.to_string()
                            }
                        }
                    });
                } else {
                    used_value = false;
                    rule.extra.push(option.to_string());
                }
            }
        }
        negate = false;
        i += if used_value { 2 } else { 1 };
    }
    rule
}

/// `iptables -S` lines → chains, built-in ones first, in the order printed.
pub fn parse_chains(lines: &[String]) -> Vec<Chain> {
    let mut chains: Vec<Chain> = Vec::new();
    let index = |chains: &mut Vec<Chain>, name: &str| -> usize {
        if let Some(i) = chains.iter().position(|c| c.name == name) {
            return i;
        }
        chains.push(Chain {
            name: name.to_string(),
            builtin: BUILTIN.contains(&name),
            owner: owner_of(name),
            ..Chain::default()
        });
        chains.len() - 1
    };
    for line in lines {
        let parts = words(line);
        let Some((command, rest)) = parts.split_first() else {
            continue;
        };
        let Some(name) = rest.first() else {
            continue;
        };
        match command.as_str() {
            "-P" => {
                let i = index(&mut chains, name);
                chains[i].policy = rest.get(1).cloned();
                chains[i].builtin = true;
            }
            "-N" => {
                index(&mut chains, name);
            }
            "-A" => {
                let i = index(&mut chains, name);
                chains[i].rules.push(parse_rule(&rest[1..]));
            }
            _ => {}
        }
    }
    let targets: Vec<String> = chains
        .iter()
        .flat_map(|c| c.rules.iter().filter_map(|r| r.target.clone()))
        .collect();
    for chain in &mut chains {
        chain.references = targets.iter().filter(|t| **t == chain.name).count();
    }
    let names: Vec<String> = chains.iter().map(|c| c.name.clone()).collect();
    for chain in &mut chains {
        for rule in &mut chain.rules {
            if let Some(target) = &rule.target {
                if names.contains(target) {
                    rule.jump = true;
                }
            }
        }
    }
    chains.sort_by_key(|c| !c.builtin);
    chains
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_string).collect()
    }

    #[test]
    fn splits_quoted_words() {
        assert_eq!(
            words(
                r#"-A ufw-user-input -s 192.168.1.0/24 -p tcp -m comment --comment "'monitor (LAN)'" -j ACCEPT"#
            ),
            vec![
                "-A",
                "ufw-user-input",
                "-s",
                "192.168.1.0/24",
                "-p",
                "tcp",
                "-m",
                "comment",
                "--comment",
                "'monitor (LAN)'",
                "-j",
                "ACCEPT"
            ]
        );
        assert_eq!(
            words(r#"--log-prefix "[UFW BLOCK] " -j LOG"#),
            vec!["--log-prefix", "[UFW BLOCK] ", "-j", "LOG"]
        );
    }

    #[test]
    fn reads_chains_and_rules() {
        let chains = parse_chains(&lines(
            r#"-P INPUT DROP
-P FORWARD DROP
-P OUTPUT ACCEPT
-N DOCKER
-N ufw-user-input
-N f2b-sshd
-A INPUT -j ufw-before-logging-input
-A INPUT -p tcp -m multiport --dports 22 -j f2b-sshd
-A FORWARD -o docker0 -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
-A DOCKER -d 172.17.0.2/32 ! -i docker0 -o docker0 -p tcp -m tcp --dport 80 -j ACCEPT
-A ufw-user-input -s 192.168.1.0/24 -p tcp -m tcp --dport 8090 -m comment --comment "'monitor (LAN)'" -j ACCEPT
-A ufw-user-input -p tcp -m tcp --dport 8000:8100 -j ACCEPT
-A ufw-user-input -m limit --limit 3/min --limit-burst 10 -j LOG --log-prefix "[UFW BLOCK] "
-A f2b-sshd -s 203.0.113.9/32 -j REJECT --reject-with icmp-port-unreachable
-A f2b-sshd -j RETURN"#,
        ));
        let names: Vec<&str> = chains.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "INPUT",
                "FORWARD",
                "OUTPUT",
                "DOCKER",
                "ufw-user-input",
                "f2b-sshd"
            ]
        );
        let input = &chains[0];
        assert_eq!(input.policy.as_deref(), Some("DROP"));
        assert!(input.builtin);
        assert_eq!(input.rules[1].ports.as_deref(), Some("22"));
        assert_eq!(input.rules[1].target.as_deref(), Some("f2b-sshd"));
        assert!(input.rules[1].jump);
        assert_eq!(
            chains[1].rules[0].states.as_deref(),
            Some("RELATED,ESTABLISHED")
        );

        let docker = &chains[3];
        assert_eq!(docker.owner, Some("docker"));
        assert_eq!(docker.rules[0].in_interface.as_deref(), Some("not docker0"));
        assert_eq!(
            docker.rules[0].destination.as_deref(),
            Some("172.17.0.2/32")
        );
        assert_eq!(docker.rules[0].ports.as_deref(), Some("80"));

        let ufw = &chains[4];
        assert_eq!(ufw.owner, Some("ufw"));
        assert_eq!(ufw.rules[0].comment.as_deref(), Some("monitor (LAN)"));
        assert_eq!(ufw.rules[0].source.as_deref(), Some("192.168.1.0/24"));
        assert_eq!(ufw.rules[1].ports.as_deref(), Some("8000–8100"));
        assert_eq!(ufw.rules[2].target.as_deref(), Some("LOG"));
        assert!(ufw.rules[2].extra.contains(&"limit 3/min".to_string()));
        assert!(ufw.rules[2]
            .extra
            .contains(&"log-prefix [UFW BLOCK] ".to_string()));
        assert!(ufw.rules[2].spec.contains("\"[UFW BLOCK] \""));

        let f2b = &chains[5];
        assert_eq!(f2b.owner, Some("fail2ban"));
        assert_eq!(f2b.references, 1);
        assert_eq!(f2b.rules[0].target.as_deref(), Some("REJECT"));
        assert!(!f2b.rules[0].jump);
        assert!(f2b.rules[0]
            .extra
            .contains(&"reject-with icmp-port-unreachable".to_string()));
    }

    #[test]
    fn reads_nat_rules() {
        let chains = parse_chains(&lines(
            "-P PREROUTING ACCEPT\n-N DOCKER\n-A PREROUTING -m addrtype --dst-type LOCAL -j DOCKER\n-A DOCKER ! -i docker0 -p tcp -m tcp --dport 8080 -j DNAT --to-destination 172.17.0.2:80",
        ));
        assert_eq!(chains[0].name, "PREROUTING");
        let dnat = &chains[1].rules[0];
        assert_eq!(dnat.target.as_deref(), Some("DNAT"));
        assert!(dnat
            .extra
            .contains(&"to-destination 172.17.0.2:80".to_string()));
        assert_eq!(chains[0].rules[0].extra, vec!["dst-type LOCAL".to_string()]);
    }
}
