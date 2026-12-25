//! Who reaches a port, and the firewall rules that change it. No commands
//! here: [`allowed`] reads ufw's rules the way ufw does (the first rule that
//! matches decides), and [`plan`] finds the few rules to delete and add so
//! that a port is open to exactly the chosen people. Every plan is played
//! through on a copy of the rules before anybody runs it.

use std::net::IpAddr;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};

use super::firewall::{app_profile, parse_added_rule, port_ranges, sh_quote, AddedRule};

/// Tailscale's own address range: where its devices come from.
const TAILSCALE_RANGE: &str = "100.64.0.0/10";

/// A private IPv4 network, or IPv6's equivalent.
pub fn is_private(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => (ip.segments()[0] & 0xfe00) == 0xfc00,
    }
}

pub fn is_tailscale(ip: IpAddr) -> bool {
    let range: IpNet = "100.64.0.0/10".parse().expect("a network");
    let range6: IpNet = "fd7a:115c:a1e0::/48".parse().expect("a network");
    range.contains(&ip) || range6.contains(&ip)
}

/// Who may use a port. `everyone` includes the other two.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Access {
    /// The networks this server is plugged into.
    pub network: bool,
    /// Devices of the owner's Tailscale network.
    pub tailscale: bool,
    /// Whoever can reach this server.
    pub everyone: bool,
}

impl Access {
    /// `everyone` means the other two as well.
    pub fn normal(self) -> Self {
        Self {
            network: self.network || self.everyone,
            tailscale: self.tailscale || self.everyone,
            everyone: self.everyone,
        }
    }
}

/// A network this server is plugged into.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Lan {
    pub interface: String,
    pub network: IpNet,
}

/// How the server is connected, as far as the rules care.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Net {
    pub lan: Vec<Lan>,
    /// Tailscale's interface, when it runs.
    pub tailscale: Option<String>,
    /// Interfaces the internet comes in on.
    pub uplinks: Vec<String>,
    /// The server has an internet address of its own: "everyone" is really
    /// everyone, without a router in between.
    pub public: bool,
    /// The server's own addresses.
    #[serde(skip)]
    pub addresses: Vec<IpAddr>,
}

/// Somebody who tries to connect.
#[derive(Debug, Clone, Copy)]
pub enum Visitor<'a> {
    /// An address on the internet.
    Anyone,
    Network(&'a Lan),
    Tailscale(&'a str),
    /// One address, arriving on this interface when that is known.
    Address(IpAddr, Option<&'a str>),
}

/// How a rule's ports relate to one port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Covers {
    No,
    /// Among others (a range, a list, every port).
    Among,
    /// This port alone.
    Alone,
}

fn covers(rule: &AddedRule, proto: &str, port: u16) -> Covers {
    let fits = |wanted: Option<&str>| {
        wanted.is_none_or(|p| p.eq_ignore_ascii_case("any") || p.eq_ignore_ascii_case(proto))
    };
    if let Some(app) = rule.app.as_deref() {
        return match app_profile(app) {
            Some((ranges, wanted)) if fits(wanted.as_deref()) => among(&ranges, port),
            _ => Covers::No,
        };
    }
    if !fits(rule.proto.as_deref()) {
        return Covers::No;
    }
    match rule.port.as_deref() {
        None => Covers::Among,
        Some(text) => port_ranges(text).map_or(Covers::No, |ranges| among(&ranges, port)),
    }
}

fn among(ranges: &[(u16, u16)], port: u16) -> Covers {
    if ranges == [(port, port)] {
        Covers::Alone
    } else if ranges.iter().any(|(lo, hi)| (*lo..=*hi).contains(&port)) {
        Covers::Among
    } else {
        Covers::No
    }
}

/// `any`, an address or a network.
enum Source {
    Any,
    Net(IpNet),
    /// Something else ("any port 53"): these rules are left alone.
    Special,
}

fn source(text: &str) -> Source {
    if text == "any" {
        return Source::Any;
    }
    match super::autoblock::parse_net(text) {
        Some(net) if net.prefix_len() == 0 => Source::Any,
        Some(net) => Source::Net(net),
        None => Source::Special,
    }
}

fn tailscale_range() -> IpNet {
    TAILSCALE_RANGE.parse().expect("a network")
}

fn matches(rule: &AddedRule, proto: &str, port: u16, who: Visitor<'_>, net: &Net) -> bool {
    if rule.route || rule.direction != "in" || covers(rule, proto, port) == Covers::No {
        return false;
    }
    if rule.to != "any" {
        let ours = match source(&rule.to) {
            Source::Any => true,
            Source::Net(to) => net.addresses.iter().any(|ip| to.contains(ip)),
            Source::Special => false,
        };
        if !ours {
            return false;
        }
    }
    if let Some(interface) = rule.interface.as_deref() {
        let here = match who {
            Visitor::Anyone => net.uplinks.iter().any(|name| name == interface),
            Visitor::Network(lan) => lan.interface == interface,
            Visitor::Tailscale(name) => name == interface,
            Visitor::Address(_, on) => on == Some(interface),
        };
        if !here {
            return false;
        }
    }
    match (source(&rule.from), who) {
        (Source::Any, _) => true,
        (Source::Special, _) | (Source::Net(_), Visitor::Anyone) => false,
        (Source::Net(from), Visitor::Network(lan)) => from.contains(&lan.network),
        (Source::Net(from), Visitor::Tailscale(_)) => from.contains(&tailscale_range()),
        (Source::Net(from), Visitor::Address(ip, _)) => from.contains(&ip),
    }
}

fn lets_in(rule: &AddedRule) -> bool {
    matches!(rule.action.as_str(), "allow" | "limit")
}

/// Whether the firewall lets `who` connect to the port.
pub fn allowed(
    rules: &[AddedRule],
    by_default: bool,
    proto: &str,
    port: u16,
    who: Visitor<'_>,
    net: &Net,
) -> bool {
    rules
        .iter()
        .find(|rule| matches(rule, proto, port, who, net))
        .map_or(by_default, lets_in)
}

/// Who the rules let in.
pub fn access(rules: &[AddedRule], by_default: bool, proto: &str, port: u16, net: &Net) -> Access {
    let ask = |who| allowed(rules, by_default, proto, port, who, net);
    Access {
        network: !net.lan.is_empty() && net.lan.iter().all(|lan| ask(Visitor::Network(lan))),
        tailscale: net
            .tailscale
            .as_deref()
            .is_some_and(|name| ask(Visitor::Tailscale(name))),
        everyone: ask(Visitor::Anyone),
    }
}

/// Whom a rule is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum About {
    Everyone,
    Network,
    Tailscale,
    /// Particular addresses: somebody wrote that rule on purpose.
    Others,
}

fn about(rule: &AddedRule, net: &Net) -> About {
    let on = rule.interface.as_deref();
    let tailscale = net.tailscale.as_deref();
    match source(&rule.from) {
        Source::Any if on.is_none() => About::Everyone,
        Source::Any if on == tailscale => About::Tailscale,
        Source::Any if net.uplinks.iter().any(|name| Some(name.as_str()) == on) => About::Everyone,
        Source::Any if net.lan.iter().any(|lan| Some(lan.interface.as_str()) == on) => {
            About::Network
        }
        Source::Net(from) if from.contains(&tailscale_range()) => About::Tailscale,
        Source::Net(from)
            if net.lan.iter().any(|lan| {
                from.contains(&lan.network) && on.is_none_or(|i| i == lan.interface)
            }) =>
        {
            About::Network
        }
        _ => About::Others,
    }
}

/// Rules that let particular addresses use this port, beside the three
/// choices.
pub fn others<'a>(rules: &'a [AddedRule], proto: &str, port: u16, net: &Net) -> Vec<&'a AddedRule> {
    rules
        .iter()
        .filter(|rule| {
            !rule.route
                && rule.direction == "in"
                && lets_in(rule)
                && covers(rule, proto, port) == Covers::Alone
                && about(rule, net) == About::Others
        })
        .collect()
}

/// Whether a rule is about this port alone.
pub fn ruled(rules: &[AddedRule], proto: &str, port: u16) -> bool {
    rules.iter().any(|rule| {
        !rule.route && rule.direction == "in" && covers(rule, proto, port) == Covers::Alone
    })
}

/// One change to ufw's rules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// A rule by its `ufw show added` line.
    Delete(String),
    /// Behind the rules there are.
    Append(Vec<String>),
    /// In front of them.
    Prepend(Vec<String>),
}

impl Step {
    /// The command, as somebody would type it.
    pub fn command(&self) -> String {
        match self {
            Self::Delete(spec) => format!("ufw delete {spec}"),
            Self::Append(words) => format!("ufw {}", typed(words)),
            Self::Prepend(words) => format!("ufw prepend {}", typed(words)),
        }
    }
}

fn typed(words: &[String]) -> String {
    words
        .iter()
        .map(|word| {
            if word.contains(|c: char| !(c.is_ascii_alphanumeric() || "./:,-_@".contains(c))) {
                sh_quote(word)
            } else {
                word.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The port a plan is about, and the name its rules get.
#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    pub proto: &'a str,
    pub port: u16,
    pub label: &'a str,
}

impl Target<'_> {
    fn words(&self, action: &str, on: Option<&str>, from: &str) -> Vec<String> {
        let mut words = vec![action.to_string(), "in".into()];
        if let Some(interface) = on {
            words.extend(["on".into(), interface.to_string()]);
        }
        words.extend(["from".into(), from.to_string(), "to".into(), "any".into()]);
        words.extend(["port".into(), self.port.to_string()]);
        words.extend(["proto".into(), self.proto.to_string()]);
        if !self.label.is_empty() {
            words.extend(["comment".into(), self.label.to_string()]);
        }
        words
    }
}

/// The rules while a plan is made: what [`Step`]s would leave behind.
struct Draft {
    rules: Vec<AddedRule>,
    steps: Vec<Step>,
}

impl Draft {
    fn rule(words: &[String]) -> Result<AddedRule, String> {
        parse_added_rule(&typed(words)).ok_or_else(|| "this rule cannot be written".to_string())
    }

    fn delete(&mut self, at: usize) -> AddedRule {
        let rule = self.rules.remove(at);
        self.steps.push(Step::Delete(rule.spec.clone()));
        rule
    }

    /// Adds a rule where it takes effect: behind the others when that is
    /// enough, in front of them when an earlier rule decides otherwise.
    fn add(
        &mut self,
        words: Vec<String>,
        works: impl Fn(&[AddedRule]) -> bool,
    ) -> Result<(), String> {
        let rule = Self::rule(&words)?;
        let mut behind = self.rules.clone();
        behind.push(rule.clone());
        if works(&behind) {
            self.rules = behind;
            self.steps.push(Step::Append(words));
        } else {
            self.rules.insert(0, rule);
            self.steps.push(Step::Prepend(words));
        }
        Ok(())
    }
}

/// The steps that open the port to exactly `want`. Rules for particular
/// addresses stay unless `drop_others`. Nothing to do gives no steps.
pub fn plan(
    rules: &[AddedRule],
    by_default: bool,
    net: &Net,
    target: Target<'_>,
    want: Access,
    drop_others: bool,
) -> Result<Vec<Step>, String> {
    let (proto, port) = (target.proto, target.port);
    let mut want = want.normal();
    want.network &= !net.lan.is_empty();
    want.tailscale &= net.tailscale.is_some();
    let kept: Vec<AddedRule> = if drop_others {
        Vec::new()
    } else {
        others(rules, proto, port, net)
            .into_iter()
            .cloned()
            .collect()
    };
    let leftovers = drop_others && !others(rules, proto, port, net).is_empty();
    if access(rules, by_default, proto, port, net) == want && !leftovers {
        return Ok(Vec::new());
    }

    let mut draft = Draft {
        rules: rules.to_vec(),
        steps: Vec::new(),
    };
    // This port's own rules make room for the new ones.
    let mut slow_down = false;
    let mut at = 0;
    while at < draft.rules.len() {
        let rule = &draft.rules[at];
        let own = !rule.route
            && rule.direction == "in"
            && rule.to == "any"
            && covers(rule, proto, port) == Covers::Alone
            && (drop_others || about(rule, net) != About::Others)
            && !matches!(source(&rule.from), Source::Special);
        if !own {
            at += 1;
            continue;
        }
        let rule = draft.delete(at);
        slow_down |= rule.action == "limit";
        // A rule for TCP and UDP together: the other half stays.
        if rule.app.is_none()
            && rule
                .proto
                .as_deref()
                .is_none_or(|p| p.eq_ignore_ascii_case("any"))
        {
            let half = Target {
                proto: if proto == "tcp" { "udp" } else { "tcp" },
                port,
                label: rule.comment.as_deref().unwrap_or(""),
            };
            let words = half.words(&rule.action, rule.interface.as_deref(), &rule.from);
            draft.rules.insert(at, Draft::rule(&words)?);
            draft.steps.push(Step::Append(words));
            at += 1;
        }
    }

    let allow = if slow_down { "limit" } else { "allow" };
    let asks = |who: Visitor<'_>, wanted: bool, rules: &[AddedRule]| {
        allowed(rules, by_default, proto, port, who, net) == wanted
    };
    if !asks(Visitor::Anyone, want.everyone, &draft.rules) {
        let action = if want.everyone { allow } else { "deny" };
        draft.add(target.words(action, None, "any"), |rules| {
            asks(Visitor::Anyone, want.everyone, rules)
        })?;
    }
    for lan in &net.lan {
        if !asks(Visitor::Network(lan), want.network, &draft.rules) {
            let action = if want.network { allow } else { "deny" };
            draft.add(
                target.words(action, None, &lan.network.to_string()),
                |rules| asks(Visitor::Network(lan), want.network, rules),
            )?;
        }
    }
    if let Some(name) = net.tailscale.as_deref() {
        if !asks(Visitor::Tailscale(name), want.tailscale, &draft.rules) {
            let action = if want.tailscale { allow } else { "deny" };
            draft.add(target.words(action, Some(name), "any"), |rules| {
                asks(Visitor::Tailscale(name), want.tailscale, rules)
            })?;
        }
    }
    // A new "deny" in front must not cut off the addresses that stay.
    for rule in &kept {
        let Source::Net(from) = source(&rule.from) else {
            continue;
        };
        let who = Visitor::Address(from.network(), rule.interface.as_deref());
        if !allowed(&draft.rules, by_default, proto, port, who, net) {
            if let Some(at) = draft.rules.iter().position(|r| r.spec == rule.spec) {
                draft.delete(at);
            }
            let again = Target {
                label: rule.comment.as_deref().unwrap_or(""),
                ..target
            };
            let words = again.words(
                &rule.action,
                rule.interface.as_deref(),
                &shortest(&rule.from),
            );
            draft.add(words, |rules| {
                allowed(rules, by_default, proto, port, who, net)
            })?;
        }
    }

    if access(&draft.rules, by_default, proto, port, net) != want {
        return Err(
            "This port's rules are special, so RAST leaves them to you: change them under Firewall rules."
                .into(),
        );
    }
    Ok(draft.steps)
}

/// The rules once the steps ran.
pub fn after(rules: &[AddedRule], steps: &[Step]) -> Vec<AddedRule> {
    let mut now = rules.to_vec();
    for step in steps {
        match step {
            Step::Delete(spec) => {
                if let Some(at) = now.iter().position(|rule| &rule.spec == spec) {
                    now.remove(at);
                }
            }
            Step::Append(words) => now.extend(Draft::rule(words)),
            Step::Prepend(words) => {
                if let Ok(rule) = Draft::rule(words) {
                    now.insert(0, rule);
                }
            }
        }
    }
    now
}

/// `192.168.1.7/32` as ufw writes it.
fn shortest(from: &str) -> String {
    match super::autoblock::parse_net(from) {
        Some(net) if net.prefix_len() == net.max_prefix_len() => net.addr().to_string(),
        Some(net) => net.to_string(),
        None => from.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(lines: &[&str]) -> Vec<AddedRule> {
        lines
            .iter()
            .map(|line| parse_added_rule(line).unwrap_or_else(|| panic!("{line}")))
            .collect()
    }

    fn home() -> Net {
        Net {
            lan: vec![Lan {
                interface: "wlo1".into(),
                network: "192.168.1.0/24".parse().unwrap(),
            }],
            tailscale: Some("tailscale0".into()),
            uplinks: vec!["wlo1".into()],
            public: false,
            addresses: vec![
                "192.168.1.6".parse().unwrap(),
                "100.106.80.24".parse().unwrap(),
            ],
        }
    }

    /// The rules of a real home server.
    fn server() -> Vec<AddedRule> {
        rules(&[
            "allow 22/tcp comment 'SSH (key-only)'",
            "allow in on tailscale0 comment 'Tailscale mesh'",
            "allow from 192.168.1.0/24 to any port 8090 proto tcp comment 'monitor (LAN)'",
            "allow from 172.16.0.0/12 to any port 8090 proto tcp comment 'monitor (docker)'",
        ])
    }

    const NOBODY: Access = Access {
        network: false,
        tailscale: false,
        everyone: false,
    };
    const NETWORK: Access = Access {
        network: true,
        ..NOBODY
    };
    const TAILSCALE: Access = Access {
        tailscale: true,
        ..NOBODY
    };
    const BOTH: Access = Access {
        network: true,
        tailscale: true,
        everyone: false,
    };
    const EVERYONE: Access = Access {
        network: true,
        tailscale: true,
        everyone: true,
    };
    const ALL: [Access; 5] = [NOBODY, NETWORK, TAILSCALE, BOTH, EVERYONE];

    fn port(port: u16) -> Target<'static> {
        Target {
            proto: "tcp",
            port,
            label: "Test",
        }
    }

    /// Runs the steps the way ufw does.
    fn run(rules: &[AddedRule], steps: &[Step]) -> Vec<AddedRule> {
        let mut now = rules.to_vec();
        for step in steps {
            match step {
                Step::Delete(spec) => {
                    let at = now
                        .iter()
                        .position(|r| &r.spec == spec)
                        .unwrap_or_else(|| panic!("{spec} is not there"));
                    now.remove(at);
                }
                Step::Append(words) => now.push(Draft::rule(words).unwrap()),
                Step::Prepend(words) => now.insert(0, Draft::rule(words).unwrap()),
            }
        }
        now
    }

    #[test]
    fn reads_who_gets_in() {
        let (rules, net) = (server(), home());
        assert_eq!(access(&rules, false, "tcp", 22, &net), EVERYONE);
        assert_eq!(access(&rules, false, "udp", 22, &net), TAILSCALE);
        assert_eq!(access(&rules, false, "tcp", 8090, &net), BOTH);
        assert_eq!(access(&rules, false, "tcp", 631, &net), TAILSCALE);
        assert_eq!(access(&[], false, "tcp", 22, &net), NOBODY);
        assert_eq!(access(&[], true, "tcp", 22, &net), EVERYONE);
        let named: Vec<_> = others(&rules, "tcp", 8090, &net)
            .iter()
            .map(|r| r.from.clone())
            .collect();
        assert_eq!(named, ["172.16.0.0/12"]);
    }

    #[test]
    fn the_first_rule_that_matches_decides() {
        let net = home();
        let closed = rules(&["deny 80/tcp", "allow 80/tcp"]);
        assert_eq!(access(&closed, false, "tcp", 80, &net), NOBODY);
        let except = rules(&["deny from 192.168.1.0/24 to any port 80", "allow 80"]);
        assert_eq!(
            access(&except, false, "tcp", 80, &net),
            Access {
                network: false,
                ..EVERYONE
            }
        );
        // Outgoing and routed rules say nothing about who comes in.
        let out = rules(&["allow out 80", "route allow 80"]);
        assert_eq!(access(&out, false, "tcp", 80, &net), NOBODY);
    }

    #[test]
    fn opens_with_one_rule_and_closes_again() {
        let net = home();
        let steps = plan(&server(), false, &net, port(25565), BOTH, false).unwrap();
        // Tailscale is let in by its own rule already.
        assert_eq!(
            steps.iter().map(Step::command).collect::<Vec<_>>(),
            ["ufw allow in from 192.168.1.0/24 to any port 25565 proto tcp comment Test"]
        );
        let open = run(&server(), &steps);
        let steps = plan(&open, false, &net, port(25565), TAILSCALE, false).unwrap();
        assert_eq!(run(&open, &steps), server());
    }

    #[test]
    fn closing_for_tailscale_needs_a_rule_in_front() {
        let net = home();
        let steps = plan(&server(), false, &net, port(8090), NETWORK, false).unwrap();
        assert!(
            steps.iter().any(|s| s.command()
                == "ufw prepend deny in on tailscale0 from any to any port 8090 proto tcp comment Test"),
            "{steps:?}"
        );
        let after = run(&server(), &steps);
        assert_eq!(access(&after, false, "tcp", 8090, &net), NETWORK);
        // Only this port: the rest of Tailscale stays open.
        assert_eq!(access(&after, false, "tcp", 9000, &net), TAILSCALE);
    }

    #[test]
    fn rules_for_particular_addresses_stay_unless_asked() {
        let net = home();
        let docker = Visitor::Address("172.17.0.2".parse().unwrap(), Some("docker0"));
        for want in ALL {
            let steps = plan(&server(), false, &net, port(8090), want, false).unwrap();
            let after = run(&server(), &steps);
            assert!(
                allowed(&after, false, "tcp", 8090, docker, &net),
                "{want:?}"
            );
        }
        let steps = plan(&server(), false, &net, port(8090), NOBODY, true).unwrap();
        let after = run(&server(), &steps);
        assert!(!allowed(&after, false, "tcp", 8090, docker, &net));
        // Also when who gets in stays the same.
        let steps = plan(&server(), false, &net, port(8090), BOTH, true).unwrap();
        assert!(!steps.is_empty());
        assert!(!allowed(
            &run(&server(), &steps),
            false,
            "tcp",
            8090,
            docker,
            &net
        ));
    }

    #[test]
    fn a_slowed_down_port_stays_slowed_down() {
        let net = home();
        let limited = rules(&["limit 22/tcp comment 'SSH'"]);
        let steps = plan(&limited, false, &net, port(22), NETWORK, false).unwrap();
        assert!(
            steps[1].command().starts_with("ufw limit in from 192.168"),
            "{steps:?}"
        );
    }

    #[test]
    fn a_rule_for_tcp_and_udp_keeps_its_other_half() {
        let net = home();
        let both = rules(&["allow 53 comment 'DNS'"]);
        let steps = plan(&both, false, &net, port(53), NOBODY, false).unwrap();
        let after = run(&both, &steps);
        assert_eq!(access(&after, false, "tcp", 53, &net), NOBODY);
        assert_eq!(access(&after, false, "udp", 53, &net), EVERYONE);
        assert_eq!(after[0].comment.as_deref(), Some("DNS"));
    }

    #[test]
    fn nothing_to_do_changes_nothing() {
        let net = home();
        assert_eq!(
            plan(&server(), false, &net, port(22), EVERYONE, false).unwrap(),
            []
        );
        assert_eq!(
            plan(&server(), false, &net, port(8090), BOTH, false).unwrap(),
            []
        );
        assert_eq!(
            plan(&server(), false, &net, port(22), EVERYONE, true).unwrap(),
            []
        );
    }

    /// Every kind of rule list × every choice: the plan gives exactly what
    /// was asked, other ports stay as they are, and asking again is quiet.
    #[test]
    fn every_plan_does_what_it_says_and_nothing_else() {
        let nets = [
            home(),
            // A rented server: an internet address, no network, no Tailscale.
            Net {
                uplinks: vec!["eth0".into()],
                public: true,
                ..Net::default()
            },
            // Two networks.
            Net {
                lan: vec![
                    Lan {
                        interface: "eno2".into(),
                        network: "10.0.0.0/24".parse().unwrap(),
                    },
                    Lan {
                        interface: "wlo1".into(),
                        network: "192.168.1.0/24".parse().unwrap(),
                    },
                ],
                ..home()
            },
        ];
        let lists: [&[&str]; 12] = [
            &[],
            &["allow 80/tcp"],
            &["allow 80"],
            &["deny 80/tcp", "allow 80/tcp"],
            &["allow 'Nginx Full'"],
            &["allow 80,443/tcp", "deny in on tailscale0"],
            &["allow 1:1000/tcp"],
            &["deny 1:1000/tcp", "allow from 192.168.1.0/24"],
            &["allow in on tailscale0", "allow from 192.168.1.0/24"],
            &[
                "allow from 192.168.1.44 to any port 80 proto tcp",
                "deny 80",
            ],
            &[
                "allow from 192.168.0.0/16 to any port 80",
                "allow in on wlo1",
            ],
            &[
                "reject from 192.168.1.0/24",
                "limit 80/tcp comment 'web page'",
            ],
        ];
        let mut seen = 0;
        for net in &nets {
            for list in lists {
                for by_default in [false, true] {
                    for want in ALL {
                        for drop_others in [false, true] {
                            let before = rules(list);
                            let what = format!("{list:?} {by_default} {want:?} {drop_others}");
                            let steps = plan(&before, by_default, net, port(80), want, drop_others)
                                .unwrap_or_else(|e| panic!("{what}: {e}"));
                            let after = run(&before, &steps);
                            let mut expect = want.normal();
                            expect.network &= !net.lan.is_empty();
                            expect.tailscale &= net.tailscale.is_some();
                            assert_eq!(
                                access(&after, by_default, "tcp", 80, net),
                                expect,
                                "{what}: {steps:?}"
                            );
                            for (proto, other) in
                                [("udp", 80), ("tcp", 443), ("tcp", 22), ("tcp", 81)]
                            {
                                assert_eq!(
                                    access(&after, by_default, proto, other, net),
                                    access(&before, by_default, proto, other, net),
                                    "{what} changed {proto}/{other}: {steps:?}"
                                );
                            }
                            assert_eq!(
                                plan(&after, by_default, net, port(80), want, drop_others).unwrap(),
                                [],
                                "{what}: twice"
                            );
                            seen += 1;
                        }
                    }
                }
            }
        }
        assert_eq!(seen, 3 * 12 * 2 * 5 * 2);
    }
}
