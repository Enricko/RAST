//! Firewall, fail2ban, blocked traffic, SSH sign-in failures and open ports.
//!
//! Everything here needs root, so it comes from the root helper
//! (`rast-terminal.service`) running one fixed, read-only script
//! ([`SCRIPT`]). The script prints sections (`@@name` lines) that the parsers
//! below turn into a [`FirewallReport`]. Counting the kernel and SSH logs
//! happens in the script, so the answer stays small on busy servers.
//!
//! What it changes: a fail2ban unban ([`unban`]) and ufw's rules, which
//! return by themselves when nobody answers ([`super::guard`]).

use std::{
    collections::BTreeMap,
    net::IpAddr,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
    notifications::{self, NewNotification},
    state::AppState,
    terminal::{TerminalClient, TerminalError},
};

/// How often the background watcher looks (and tells administrators when
/// the firewall or fail2ban stops).
pub const WATCH_EVERY: Duration = Duration::from_secs(5 * 60);
/// The first look after RAST starts.
const FIRST_WATCH: Duration = Duration::from_secs(90);
/// Pages asking within this long share one answer.
const FRESH_FOR: Duration = Duration::from_secs(10);
/// Longest the script may take.
const RUN_SECS: u32 = 45;
/// What the watcher saw last (so a restart does not repeat a notification).
const WATCH_KEY: &str = "security.firewall.watch";
/// Rows kept per list in the answer.
const TOP: usize = 10;

/// The script the root helper runs. Read-only: it only asks ufw, firewalld,
/// fail2ban, iptables/nft, `ss` and the journal how things are.
pub const SCRIPT: &str = r#"export LC_ALL=C
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
have() { command -v "$1" >/dev/null 2>&1; }
sec() { printf '\n@@%s\n' "$1"; }
sec tools
for t in ufw firewall-cmd nft iptables ip6tables fail2ban-client ss journalctl; do
  if have "$t"; then echo "$t"; fi
done
if have ufw; then
  sec ufw
  ufw status verbose 2>&1 | head -n 250 | cut -c1-300
  sec ufw-added
  ufw show added 2>&1 | head -n 250 | cut -c1-400
fi
if have firewall-cmd; then
  sec firewalld
  firewall-cmd --state 2>&1 | head -n 1
  if firewall-cmd --state >/dev/null 2>&1; then
    echo "@zone $(firewall-cmd --get-default-zone 2>/dev/null | head -n 1)"
    sec firewalld-zone
    firewall-cmd --list-all 2>/dev/null | head -n 80 | cut -c1-300
  fi
fi
if have fail2ban-client; then
  sec fail2ban
  if fail2ban-client ping >/dev/null 2>&1; then echo running; else echo stopped; fi
  echo "@enabled $(systemctl is-enabled fail2ban 2>/dev/null | head -n 1)"
  jails=$(fail2ban-client status 2>/dev/null | sed -n 's/.*Jail list:[[:space:]]*//p' | tr ',' ' ')
  n=0
  for j in $jails; do
    n=$((n + 1))
    if [ "$n" -gt 40 ]; then break; fi
    sec "jail $j"
    fail2ban-client status "$j" 2>/dev/null | head -n 20 | cut -c1-6000
    echo "@bantime $(fail2ban-client get "$j" bantime 2>/dev/null | head -n 1)"
    echo "@findtime $(fail2ban-client get "$j" findtime 2>/dev/null | head -n 1)"
    echo "@maxretry $(fail2ban-client get "$j" maxretry 2>/dev/null | head -n 1)"
    echo "@ignoreip $(fail2ban-client get "$j" ignoreip 2>/dev/null | sed -n 's/^[|`]- //p' | head -n 60 | tr '\n' ' ')"
  done
  if [ -f /etc/fail2ban/jail.d/rast.local ]; then
    sec fail2ban-rast
    head -n 40 /etc/fail2ban/jail.d/rast.local | cut -c1-2000
  fi
fi
if have journalctl; then
  T=$(mktemp 2>/dev/null) || T=""
  if [ -n "$T" ]; then
    journalctl -k --since "-24h" -o short-unix --no-pager -q 2>/dev/null \
      | grep -E 'IN=[^ ]* OUT=' | grep -iE 'block|drop|reject|deny' > "$T"
    sec blocked
    echo "@total $(wc -l < "$T")"
    sec blocked-hours
    awk '{ print int($1 / 3600) }' "$T" | uniq -c | tail -n 30
    sec blocked-sources
    grep -o 'SRC=[^ ]*' "$T" | cut -c5- | sort | uniq -c | sort -rn | head -n 10
    sec blocked-ports
    sed -n 's/.*PROTO=\([A-Za-z0-9]*\).* DPT=\([0-9]*\).*/\2\/\1/p' "$T" | sort | uniq -c | sort -rn | head -n 10
    sec blocked-recent
    tail -n 20 "$T" | cut -c1-500
    journalctl --since "-24h" -o short-unix --no-pager -q _COMM=sshd _COMM=sshd-session _COMM=sshd-auth 2>/dev/null \
      | grep -E 'Invalid user|Failed (password|publickey|keyboard)|authentication failure|Connection closed by authenticating user|maximum authentication attempts' > "$T"
    sec ssh
    echo "@total $(wc -l < "$T")"
    sec ssh-sources
    awk 'match($0, /[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+/) { print substr($0, RSTART, RLENGTH) }' "$T" | sort | uniq -c | sort -rn | head -n 10
    rm -f "$T"
  fi
fi
if have ss; then
  sec listen
  ss -Htulpn 2>/dev/null | head -n 300 | cut -c1-300
fi
if have iptables; then
  sec iptables
  iptables -S 2>/dev/null | head -n 300 | cut -c1-300
  sec iptables-nat
  iptables -t nat -S 2>/dev/null | head -n 150 | cut -c1-300
fi
if have ip6tables; then
  sec ip6tables
  ip6tables -S 2>/dev/null | head -n 150 | cut -c1-300
fi
if ! have iptables && have nft; then
  sec nft
  nft list ruleset 2>/dev/null | head -n 300 | cut -c1-300
fi
"#;

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// What Control Panel → Security shows.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FirewallReport {
    pub checked_at: i64,
    /// The root helper answered: everything below comes from it.
    pub helper: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub helper_error: Option<String>,
    /// The firewall in charge: `ufw`, `firewalld`, `iptables` or `nftables`.
    pub backend: Option<String>,
    /// Incoming traffic is filtered.
    pub active: bool,
    pub ufw: Option<Ufw>,
    pub firewalld: Option<Firewalld>,
    pub iptables: Option<Iptables>,
    pub ip6tables: Option<Iptables>,
    /// `nft list ruleset` when there is no iptables command.
    pub nftables: Option<String>,
    pub fail2ban: Fail2ban,
    /// Packets the firewall logged as blocked in the last 24 hours.
    pub blocked: Option<Blocked>,
    /// Failed SSH sign-ins in the last 24 hours.
    pub ssh: Option<SshFailures>,
    /// Services listening beyond this machine.
    pub ports: Vec<Listener>,
    /// Services listening on this machine only (loopback).
    pub local_ports: usize,
    /// The answer was longer than the helper keeps.
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Ufw {
    pub active: bool,
    pub logging: Option<String>,
    pub incoming: Option<String>,
    pub outgoing: Option<String>,
    pub routed: Option<String>,
    pub rules: Vec<UfwRule>,
    /// The rules as added (`ufw show added`): listed whether or not ufw is
    /// on, one per rule for IPv4 and IPv6 together; what Edit Rules changes.
    pub added: Vec<AddedRule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One line of `ufw show added`, e.g. `allow from 10.0.0.0/8 to any port 22 proto tcp`.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AddedRule {
    /// The line without its leading `ufw `: what deleting it names.
    pub spec: String,
    /// `allow`, `deny`, `reject` or `limit`.
    pub action: String,
    /// `in` or `out`.
    pub direction: String,
    /// A routed (forwarded) rule.
    pub route: bool,
    pub interface: Option<String>,
    /// `any` or an address/network.
    pub from: String,
    pub to: String,
    pub port: Option<String>,
    pub proto: Option<String>,
    /// An application profile (`OpenSSH`, `Nginx Full`).
    pub app: Option<String>,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct UfwRule {
    pub to: String,
    pub action: String,
    pub from: String,
    pub comment: Option<String>,
    pub v6: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Firewalld {
    pub running: bool,
    pub zone: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Iptables {
    /// Built-in chain → policy (`INPUT` → `DROP`).
    pub policies: BTreeMap<String, String>,
    pub rules: usize,
    pub chains: usize,
    pub raw: String,
    /// The filter table, chain by chain (Security → iptables).
    pub filter: Vec<super::iptables::Chain>,
    /// The nat table (port forwarding, Docker's published ports).
    pub nat: Vec<super::iptables::Chain>,
    pub nat_raw: String,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Fail2ban {
    pub installed: bool,
    pub running: bool,
    /// Starts with the server (`systemctl is-enabled`).
    pub enabled: Option<bool>,
    pub jails: Vec<Jail>,
    /// What Security → fail2ban → Settings shows.
    pub settings: super::fail2ban::Settings,
    /// The settings come from RAST's own file.
    pub managed: bool,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Jail {
    pub name: String,
    pub currently_failed: u64,
    pub total_failed: u64,
    pub currently_banned: u64,
    pub total_banned: u64,
    pub banned: Vec<String>,
    /// Banned addresses left out of `banned` (very long lists).
    pub banned_more: u64,
    /// Seconds (`-1` = for good).
    pub bantime: Option<i64>,
    pub findtime: Option<i64>,
    pub maxretry: Option<i64>,
    /// Addresses and networks this jail never bans.
    pub ignoreip: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Blocked {
    pub total: u64,
    /// The last 24 hours, oldest first.
    pub hours: Vec<HourCount>,
    pub sources: Vec<Count>,
    pub ports: Vec<Count>,
    pub recent: Vec<BlockedPacket>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HourCount {
    /// Start of the hour (ms).
    pub ts: i64,
    pub count: u64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Count {
    pub value: String,
    pub count: u64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BlockedPacket {
    pub ts: i64,
    pub label: String,
    pub iface: Option<String>,
    pub src: Option<String>,
    pub proto: Option<String>,
    pub port: Option<u16>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SshFailures {
    pub total: u64,
    pub sources: Vec<Count>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Listener {
    pub proto: String,
    pub port: u16,
    /// `0.0.0.0` / `::` / `*` for every address, or the addresses it uses.
    pub addresses: Vec<String>,
    pub process: Option<String>,
    /// `open` (anyone may connect), `limited` (some sources or interfaces)
    /// or `blocked`; `None` when the firewall's rules are not read here.
    pub exposure: Option<String>,
    pub exposure_detail: Option<String>,
}

// ---------------------------------------------------------------------------
// Collecting
// ---------------------------------------------------------------------------

/// A command's answer from the root helper (or from `sh` when RAST itself
/// runs as root).
#[derive(Debug, Clone, Default)]
pub struct RootRun {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

/// Why a script did not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootError {
    /// The root helper is off.
    Off,
    Failed(String),
}

/// Run `script` as root, for the pages about the firewall.
pub async fn run_root(script: &str, timeout_secs: u32) -> Result<RootRun, String> {
    run_as_root(script, timeout_secs)
        .await
        .map_err(|error| match error {
            RootError::Off => {
                "Firewall details come from the root helper. Turn it on with `sudo rast terminal enable`."
                    .to_string()
            }
            RootError::Failed(why) => why,
        })
}

/// Run `script` as root.
pub async fn run_as_root(script: &str, timeout_secs: u32) -> Result<RootRun, RootError> {
    // SAFETY: geteuid has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        let run = tokio::time::timeout(
            Duration::from_secs(u64::from(timeout_secs)),
            tokio::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| RootError::Failed("the check took too long".into()))?
        .map_err(|e| RootError::Failed(format!("cannot run sh: {e}")))?;
        return Ok(RootRun {
            exit_code: run.status.code(),
            stdout: String::from_utf8_lossy(&run.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&run.stderr).into_owned(),
            truncated: false,
        });
    }
    let client = TerminalClient::new(crate::terminal::socket_path());
    match client.run(0, "security", script, timeout_secs).await {
        Ok(run) => Ok(RootRun {
            exit_code: run.exit_code,
            stdout: run.stdout,
            stderr: run.stderr,
            truncated: run.truncated,
        }),
        Err(TerminalError::Off) => Err(RootError::Off),
        Err(error) => Err(RootError::Failed(error.to_string())),
    }
}

/// The last report and when it was made.
type Cached = Mutex<Option<(Instant, Arc<FirewallReport>)>>;

fn cache() -> &'static Cached {
    static CACHE: OnceLock<Cached> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(None))
}

/// The current report: a recent one (younger than [`FRESH_FOR`]) unless
/// `fresh`. One collection runs at a time; others wait for its answer. Open
/// pages hear `security.changed` when the firewall's state changed.
pub async fn report(state: &AppState, fresh: bool) -> Arc<FirewallReport> {
    let mut slot = cache().lock().await;
    if !fresh {
        if let Some((at, report)) = slot.as_ref() {
            if at.elapsed() < FRESH_FOR {
                return report.clone();
            }
        }
    }
    let report = Arc::new(collect().await);
    let changed = slot
        .as_ref()
        .is_some_and(|(_, old)| signature(old) != signature(&report));
    *slot = Some((Instant::now(), report.clone()));
    drop(slot);
    if changed {
        super::changed(state, "firewall", json!({}));
    }
    report
}

/// A report as the API answers it: with the server components (fail2ban,
/// ufw) being installed right now, so every open page shows the install.
pub fn report_json(report: &FirewallReport) -> Value {
    let mut value = serde_json::to_value(report).unwrap_or(Value::Null);
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "installing".into(),
            json!({
                "fail2ban": crate::packages::components::running_job("fail2ban"),
                "ufw": crate::packages::components::running_job("ufw"),
            }),
        );
    }
    value
}

impl FirewallReport {
    /// fail2ban runs and watches SSH's sign-ins.
    pub(super) fn fail2ban_guards_ssh(&self) -> bool {
        self.fail2ban.running
            && self
                .fail2ban
                .jails
                .iter()
                .any(|j| j.name.starts_with("ssh"))
    }
}

/// The parts of a report whose change open pages should hear about at once
/// (not the packet counters: pages poll those while open).
fn signature(report: &FirewallReport) -> String {
    let jails: Vec<String> = report
        .fail2ban
        .jails
        .iter()
        .map(|jail| format!("{}={}", jail.name, jail.currently_banned))
        .collect();
    format!(
        "{}|{}|{:?}|{}|{}|{}|{:?}|{:?}|{}|{}|{}",
        report.helper,
        report.active,
        report.backend,
        report.ufw.as_ref().map(|ufw| ufw.rules.len()).unwrap_or(0),
        report.fail2ban.installed,
        report.fail2ban.running,
        report.fail2ban.enabled,
        report.fail2ban.settings,
        jails.join(","),
        report.ports.len(),
        report
            .iptables
            .as_ref()
            .map(|ipt| ipt.rules + ipt.nat.iter().map(|c| c.rules.len()).sum::<usize>())
            .unwrap_or(0),
    )
}

/// Run the script and read its answer.
pub async fn collect() -> FirewallReport {
    let now = db::now_ms();
    match run_root(SCRIPT, RUN_SECS).await {
        Ok(run) => {
            let mut report = parse_report(&run.stdout, now);
            report.truncated = run.truncated;
            if run.stdout.trim().is_empty() {
                report.helper = false;
                report.helper_error = Some(if run.stderr.trim().is_empty() {
                    format!(
                        "the check ended without an answer (exit {:?})",
                        run.exit_code
                    )
                } else {
                    run.stderr.trim().chars().take(400).collect()
                });
            }
            report
        }
        Err(error) => FirewallReport {
            checked_at: now,
            helper: false,
            helper_error: Some(error),
            ..FirewallReport::default()
        },
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// `@@name` sections, in order; empty lines dropped.
pub(super) fn sections(stdout: &str) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for line in stdout.lines() {
        if let Some(name) = line.strip_prefix("@@") {
            out.push((name.trim().to_string(), Vec::new()));
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        if let Some((_, lines)) = out.last_mut() {
            lines.push(line.to_string());
        }
    }
    out
}

pub(super) fn section<'a>(all: &'a [(String, Vec<String>)], name: &str) -> Option<&'a [String]> {
    all.iter()
        .find(|(key, _)| key == name)
        .map(|(_, lines)| lines.as_slice())
}

/// `@key value` → value.
fn tagged<'a>(lines: &'a [String], key: &str) -> Option<&'a str> {
    let prefix = format!("@{key} ");
    lines.iter().find_map(|line| {
        line.strip_prefix(&prefix)
            .or_else(|| (line == &format!("@{key}")).then_some(""))
            .map(str::trim)
    })
}

/// Turn the script's output into a report (`now` in ms).
pub fn parse_report(stdout: &str, now: i64) -> FirewallReport {
    let all = sections(stdout);
    let tools: Vec<&str> = section(&all, "tools")
        .unwrap_or_default()
        .iter()
        .map(|line| line.trim())
        .collect();
    let mut report = FirewallReport {
        checked_at: now,
        helper: true,
        ..FirewallReport::default()
    };

    report.ufw = section(&all, "ufw").map(parse_ufw);
    if let (Some(ufw), Some(lines)) = (report.ufw.as_mut(), section(&all, "ufw-added")) {
        ufw.added = lines
            .iter()
            .filter_map(|line| line.trim().strip_prefix("ufw "))
            .filter_map(parse_added_rule)
            .collect();
    }
    report.firewalld = section(&all, "firewalld").map(|lines| {
        let running = lines.first().is_some_and(|line| line.trim() == "running");
        Firewalld {
            running,
            zone: tagged(lines, "zone")
                .filter(|zone| !zone.is_empty())
                .map(str::to_string),
            detail: section(&all, "firewalld-zone")
                .unwrap_or_default()
                .join("\n"),
        }
    });
    report.iptables = section(&all, "iptables").map(|lines| {
        let mut ipt = parse_iptables(lines);
        if let Some(nat) = section(&all, "iptables-nat") {
            ipt.nat = super::iptables::parse_chains(nat);
            ipt.nat_raw = nat.join("\n");
        }
        ipt
    });
    report.ip6tables = section(&all, "ip6tables").map(parse_iptables);
    report.nftables = section(&all, "nft").map(|lines| lines.join("\n"));

    report.fail2ban.installed = tools.contains(&"fail2ban-client");
    if let Some(lines) = section(&all, "fail2ban") {
        report.fail2ban.installed = true;
        report.fail2ban.running = lines.first().is_some_and(|line| line.trim() == "running");
        report.fail2ban.enabled = match tagged(lines, "enabled") {
            Some("enabled" | "enabled-runtime" | "static" | "alias") => Some(true),
            Some("disabled" | "masked" | "masked-runtime") => Some(false),
            _ => None,
        };
    }
    for (name, lines) in &all {
        if let Some(jail) = name.strip_prefix("jail ") {
            report.fail2ban.jails.push(parse_jail(jail.trim(), lines));
        }
    }
    let own = section(&all, "fail2ban-rast")
        .map(|lines| lines.join("\n"))
        .and_then(|text| super::fail2ban::parse_file(&text));
    report.fail2ban.managed = own.is_some();
    report.fail2ban.settings = match own {
        // While fail2ban runs, whether SSH is watched is what it does now.
        Some(mut settings) => {
            if report.fail2ban.running {
                settings.ssh = report.fail2ban.jails.iter().any(|j| j.name == "sshd");
            }
            settings
        }
        None => {
            let sshd = report.fail2ban.jails.iter().find(|j| j.name == "sshd");
            let ignore = sshd.map(|j| j.ignoreip.clone()).unwrap_or_default();
            super::fail2ban::from_jail(sshd, &ignore, report.fail2ban.running)
        }
    };

    if let Some(lines) = section(&all, "blocked") {
        report.blocked = Some(Blocked {
            total: tagged(lines, "total")
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
            hours: hours(section(&all, "blocked-hours").unwrap_or_default(), now),
            sources: counts(section(&all, "blocked-sources").unwrap_or_default()),
            ports: counts(section(&all, "blocked-ports").unwrap_or_default())
                .into_iter()
                .map(|count| Count {
                    value: count.value.to_ascii_lowercase(),
                    count: count.count,
                })
                .collect(),
            recent: section(&all, "blocked-recent")
                .unwrap_or_default()
                .iter()
                .rev()
                .filter_map(|line| parse_packet(line))
                .collect(),
        });
    }
    if let Some(lines) = section(&all, "ssh") {
        report.ssh = Some(SshFailures {
            total: tagged(lines, "total")
                .and_then(|n| n.parse().ok())
                .unwrap_or(0),
            sources: counts(section(&all, "ssh-sources").unwrap_or_default()),
        });
    }

    // Which firewall is in charge?
    let ufw_on = report.ufw.as_ref().is_some_and(|ufw| ufw.active);
    let firewalld_on = report.firewalld.as_ref().is_some_and(|fw| fw.running);
    let iptables_on = report.iptables.as_ref().is_some_and(|ipt| {
        let policy = ipt.policies.get("INPUT").map(String::as_str);
        matches!(policy, Some("DROP") | Some("REJECT"))
            || ipt.raw.lines().any(|line| line.starts_with("-A INPUT "))
    });
    let nft_on = report
        .nftables
        .as_deref()
        .is_some_and(|rules| rules.contains("hook input"));
    (report.backend, report.active) = if ufw_on {
        (Some("ufw".into()), true)
    } else if firewalld_on {
        (Some("firewalld".into()), true)
    } else if iptables_on {
        (Some("iptables".into()), true)
    } else if nft_on {
        (Some("nftables".into()), true)
    } else if report.ufw.is_some() {
        (Some("ufw".into()), false)
    } else if report.firewalld.is_some() {
        (Some("firewalld".into()), false)
    } else {
        (None, false)
    };

    let (mut ports, local) = parse_listeners(section(&all, "listen").unwrap_or_default());
    for port in &mut ports {
        let docker = port.process.as_deref() == Some("docker-proxy");
        let (exposure, detail) = if docker && report.active {
            (
                Some("open"),
                Some(
                    "Published by Docker: Docker's own rules let it past the firewall".to_string(),
                ),
            )
        } else if !report.active {
            (
                Some("open"),
                Some("No firewall is filtering incoming traffic".to_string()),
            )
        } else if let (true, Some(ufw)) = (ufw_on, report.ufw.as_ref()) {
            let (exposure, detail) = ufw_exposure(ufw, &port.proto, port.port);
            (Some(exposure), Some(detail))
        } else {
            (None, None)
        };
        port.exposure = exposure.map(str::to_string);
        port.exposure_detail = detail;
    }
    report.ports = ports;
    report.local_ports = local;
    report
}

fn parse_ufw(lines: &[String]) -> Ufw {
    let mut ufw = Ufw::default();
    let mut in_rules = false;
    for line in lines {
        let text = line.trim_end();
        if let Some(value) = text.strip_prefix("Status:") {
            ufw.active = value.trim() == "active";
        } else if let Some(value) = text.strip_prefix("Logging:") {
            ufw.logging = Some(value.trim().to_string());
        } else if let Some(value) = text.strip_prefix("Default:") {
            for part in value.split(',') {
                let Some((policy, direction)) = part.trim().split_once(' ') else {
                    continue;
                };
                let policy = Some(policy.trim().to_string());
                match direction.trim().trim_matches(|c| c == '(' || c == ')') {
                    "incoming" => ufw.incoming = policy,
                    "outgoing" => ufw.outgoing = policy,
                    "routed" => ufw.routed = policy,
                    _ => {}
                }
            }
        } else if text.starts_with("ERROR") {
            ufw.error = Some(text.to_string());
        } else if text.starts_with("--") {
            in_rules = true;
        } else if in_rules {
            if let Some(rule) = parse_ufw_rule(text) {
                ufw.rules.push(rule);
            }
        }
    }
    ufw
}

/// Split a ufw command line into words; `'quoted text'` stays one word.
fn ufw_words(spec: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut started = false;
    for c in spec.chars() {
        match c {
            '\'' => {
                quoted = !quoted;
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    words.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            c => {
                word.push(c);
                started = true;
            }
        }
    }
    if quoted {
        return None;
    }
    if started {
        words.push(word);
    }
    Some(words)
}

const RULE_ACTIONS: &[&str] = &["allow", "deny", "reject", "limit"];

/// `allow in on tailscale0`, `limit 22/tcp comment 'ssh'`,
/// `allow from 192.168.1.0/24 to any port 8090 proto tcp` → rule.
pub(super) fn parse_added_rule(spec: &str) -> Option<AddedRule> {
    let spec = spec.trim();
    let words = ufw_words(spec)?;
    let mut rule = AddedRule {
        spec: spec.to_string(),
        direction: "in".into(),
        from: "any".into(),
        to: "any".into(),
        ..AddedRule::default()
    };
    let mut i = 0;
    let word = |i: usize| words.get(i).map(String::as_str);
    if word(i) == Some("route") {
        rule.route = true;
        i += 1;
    }
    let action = word(i)?;
    if !RULE_ACTIONS.contains(&action) {
        return None;
    }
    rule.action = action.to_string();
    i += 1;
    if let Some(direction @ ("in" | "out")) = word(i) {
        rule.direction = direction.to_string();
        i += 1;
    }
    if word(i) == Some("on") {
        rule.interface = Some(word(i + 1)?.to_string());
        i += 2;
    }
    if let Some("log" | "log-all") = word(i) {
        i += 1;
    }
    // The short form: one port[/proto] or application profile.
    if let Some(target) = word(i) {
        if !matches!(target, "from" | "to" | "proto" | "comment" | "port" | "app") {
            if target.starts_with(|c: char| c.is_ascii_digit()) {
                match target.split_once('/') {
                    Some((port, proto)) => {
                        rule.port = Some(port.to_string());
                        rule.proto = Some(proto.to_string());
                    }
                    None => rule.port = Some(target.to_string()),
                }
            } else {
                rule.app = Some(target.to_string());
            }
            i += 1;
        }
    }
    let mut side = "";
    while let Some(key) = word(i) {
        let value = word(i + 1);
        match key {
            "from" | "to" => {
                side = key;
                let value = value?.to_string();
                if key == "from" {
                    rule.from = value;
                } else {
                    rule.to = value;
                }
            }
            "port" if side == "to" || side.is_empty() => rule.port = Some(value?.to_string()),
            "port" => rule.from = format!("{} port {}", rule.from, value?),
            "app" if side == "to" || side.is_empty() => rule.app = Some(value?.to_string()),
            "app" => rule.from = format!("{} ({})", rule.from, value?),
            "proto" => rule.proto = Some(value?.to_string()),
            "comment" => rule.comment = Some(value?.to_string()),
            _ => return None,
        }
        i += 2;
    }
    Some(rule)
}

const UFW_ACTIONS: &[&str] = &["ALLOW", "DENY", "REJECT", "LIMIT"];

/// `22/tcp   ALLOW IN   Anywhere   # SSH` → rule. Columns are padded with
/// spaces but long values (`Anywhere (v6) on tailscale0`) leave only one, so
/// the action word is what splits the line.
fn parse_ufw_rule(line: &str) -> Option<UfwRule> {
    let bytes = line.as_bytes();
    let mut best: Option<(usize, &str)> = None;
    for action in UFW_ACTIONS {
        let mut from = 0;
        while let Some(found) = line[from..].find(action) {
            let at = from + found;
            let end = at + action.len();
            let before = at > 0 && bytes[at - 1] == b' ';
            let after = end == line.len() || bytes[end] == b' ';
            if before && after {
                if best.is_none_or(|(known, _)| at < known) {
                    best = Some((at, action));
                }
                break;
            }
            from = end;
        }
    }
    let (at, word) = best?;
    let to = line[..at].trim().to_string();
    let mut rest = line[at + word.len()..].trim_start();
    let mut action = word.to_string();
    for direction in ["IN", "OUT", "FWD"] {
        if let Some(after) = rest.strip_prefix(direction) {
            if after.is_empty() || after.starts_with(' ') {
                action = format!("{word} {direction}");
                rest = after.trim_start();
                break;
            }
        }
    }
    let (from, comment) = match rest.split_once('#') {
        Some((from, comment)) => (
            from.trim().to_string(),
            Some(comment.trim().to_string()).filter(|c| !c.is_empty()),
        ),
        None => (rest.trim().to_string(), None),
    };
    if to.is_empty() || from.is_empty() {
        return None;
    }
    Some(UfwRule {
        v6: to.contains("(v6)") || from.contains("(v6)"),
        to,
        action,
        from,
        comment,
    })
}

/// The ports a ufw rule's "To" covers.
#[derive(Debug, Clone, PartialEq)]
struct PortSpec {
    /// `None` = every port.
    ranges: Option<Vec<(u16, u16)>>,
    proto: Option<String>,
    iface: Option<String>,
}

impl PortSpec {
    fn covers(&self, proto: &str, port: u16) -> bool {
        if self
            .proto
            .as_deref()
            .is_some_and(|wanted| !wanted.eq_ignore_ascii_case(proto))
        {
            return false;
        }
        match &self.ranges {
            None => true,
            Some(ranges) => ranges.iter().any(|(lo, hi)| (*lo..=*hi).contains(&port)),
        }
    }
}

/// `80,443`, `8000:8100` → ranges.
pub(super) fn port_ranges(text: &str) -> Option<Vec<(u16, u16)>> {
    let mut ranges = Vec::new();
    for part in text.split(',') {
        let range = match part.split_once(':') {
            Some((lo, hi)) => (lo.trim().parse().ok()?, hi.trim().parse().ok()?),
            None => {
                let port = part.trim().parse().ok()?;
                (port, port)
            }
        };
        ranges.push(range);
    }
    (!ranges.is_empty()).then_some(ranges)
}

/// Port ranges and protocol.
pub(super) type Ports = (Vec<(u16, u16)>, Option<String>);

/// Well-known ufw application profiles.
pub(super) fn app_profile(name: &str) -> Option<Ports> {
    let tcp = Some("tcp".to_string());
    let (ranges, proto) = match name {
        "OpenSSH" => (vec![(22, 22)], tcp),
        "Nginx Full" | "Apache Full" | "WWW Full" => (vec![(80, 80), (443, 443)], tcp),
        "Nginx HTTP" | "Apache" | "WWW" => (vec![(80, 80)], tcp),
        "Nginx HTTPS" | "Apache Secure" | "WWW Secure" => (vec![(443, 443)], tcp),
        "Postfix" | "SMTP" => (vec![(25, 25)], tcp),
        _ => return None,
    };
    Some((ranges, proto))
}

fn parse_to(to: &str) -> Option<PortSpec> {
    let to = to.replace("(v6)", "");
    let (spec, iface) = match to.split_once(" on ") {
        Some((spec, iface)) => (spec.trim().to_string(), Some(iface.trim().to_string())),
        None => (to.trim().to_string(), None),
    };
    if let Some((ranges, proto)) = app_profile(&spec) {
        return Some(PortSpec {
            ranges: Some(ranges),
            proto,
            iface,
        });
    }
    let token = spec.split_whitespace().last()?;
    let (ports, proto) = match token.split_once('/') {
        Some((ports, proto)) => (ports, Some(proto.to_ascii_lowercase())),
        None => (token, None),
    };
    if let Some(ranges) = port_ranges(ports) {
        return Some(PortSpec {
            ranges: Some(ranges),
            proto,
            iface,
        });
    }
    // `Anywhere` or an address (`192.168.1.6`, `10.0.0.0/8`): every port.
    if token == "Anywhere" || ports.parse::<IpAddr>().is_ok() {
        return Some(PortSpec {
            ranges: None,
            proto: None,
            iface,
        });
    }
    None
}

/// Who may reach `port` through ufw: (`open` | `limited` | `blocked`, why).
/// Rule order is not followed (a DENY above an ALLOW): this is a guide.
fn ufw_exposure(ufw: &Ufw, proto: &str, port: u16) -> (&'static str, String) {
    let mut anyone = false;
    let mut rate_limited = false;
    let mut sources: Vec<String> = Vec::new();
    let mut ifaces: Vec<String> = Vec::new();
    for rule in &ufw.rules {
        let allows = rule.action.starts_with("ALLOW") || rule.action.starts_with("LIMIT");
        let inbound = !rule.action.ends_with("OUT") && !rule.action.ends_with("FWD");
        if !allows || !inbound {
            continue;
        }
        let Some(spec) = parse_to(&rule.to) else {
            continue;
        };
        if !spec.covers(proto, port) {
            continue;
        }
        let from = rule.from.replace("(v6)", "").trim().to_string();
        let from_anyone = from == "Anywhere";
        if from_anyone && spec.iface.is_none() {
            anyone = true;
            rate_limited |= rule.action.starts_with("LIMIT");
            continue;
        }
        let (list, who) = match (&spec.iface, from_anyone) {
            (Some(iface), true) => (&mut ifaces, iface.clone()),
            (Some(iface), false) => (&mut ifaces, format!("{iface} from {from}")),
            (None, _) => (&mut sources, from),
        };
        if !list.contains(&who) {
            list.push(who);
        }
    }
    if anyone {
        let detail = if rate_limited {
            "Allowed from anywhere (rate-limited)"
        } else {
            "Allowed from anywhere"
        };
        return ("open", detail.to_string());
    }
    if !sources.is_empty() || !ifaces.is_empty() {
        let mut parts = Vec::new();
        if !sources.is_empty() {
            parts.push(format!("from {}", sources.join(", ")));
        }
        if !ifaces.is_empty() {
            parts.push(format!("over {}", ifaces.join(", ")));
        }
        return ("limited", format!("Only {}", parts.join(" or ")));
    }
    match ufw.incoming.as_deref() {
        Some("allow") => ("open", "Incoming traffic is allowed by default".to_string()),
        _ => (
            "blocked",
            "Blocked by the firewall's default policy".to_string(),
        ),
    }
}

fn parse_iptables(lines: &[String]) -> Iptables {
    let mut out = Iptables {
        raw: lines.join("\n"),
        filter: super::iptables::parse_chains(lines),
        ..Iptables::default()
    };
    for line in lines {
        let mut words = line.split_whitespace();
        match words.next() {
            Some("-P") => {
                if let (Some(chain), Some(policy)) = (words.next(), words.next()) {
                    out.policies.insert(chain.to_string(), policy.to_string());
                }
            }
            Some("-N") => out.chains += 1,
            Some("-A") => out.rules += 1,
            _ => {}
        }
    }
    out
}

fn parse_jail(name: &str, lines: &[String]) -> Jail {
    let mut jail = Jail {
        name: name.to_string(),
        bantime: tagged(lines, "bantime").and_then(|v| v.parse().ok()),
        findtime: tagged(lines, "findtime").and_then(|v| v.parse().ok()),
        maxretry: tagged(lines, "maxretry").and_then(|v| v.parse().ok()),
        ignoreip: tagged(lines, "ignoreip")
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_string)
            .collect(),
        ..Jail::default()
    };
    for line in lines {
        let text = line
            .trim_start_matches(|c: char| c == '|' || c == '`' || c == '-' || c.is_whitespace());
        let Some((key, value)) = text.split_once(':') else {
            continue;
        };
        let number = || value.trim().parse::<u64>().unwrap_or(0);
        match key.trim() {
            "Currently failed" => jail.currently_failed = number(),
            "Total failed" => jail.total_failed = number(),
            "Currently banned" => jail.currently_banned = number(),
            "Total banned" => jail.total_banned = number(),
            "Banned IP list" => {
                let mut banned: Vec<String> =
                    value.split_whitespace().map(str::to_string).collect();
                // The script cuts long lines: the last address may be partial.
                if line.len() >= 5990 {
                    banned.pop();
                }
                banned.retain(|ip| ip.parse::<IpAddr>().is_ok());
                jail.banned = banned;
            }
            _ => {}
        }
    }
    jail.banned_more = jail
        .currently_banned
        .saturating_sub(jail.banned.len() as u64);
    jail
}

/// `uniq -c` lines (`  14 1.2.3.4`) → counts.
fn counts(lines: &[String]) -> Vec<Count> {
    lines
        .iter()
        .filter_map(|line| {
            let (count, value) = line.trim().split_once(' ')?;
            Some(Count {
                value: value.trim().to_string(),
                count: count.parse().ok()?,
            })
        })
        .filter(|count| !count.value.is_empty())
        .take(TOP)
        .collect()
}

/// `uniq -c` of hour numbers → the 24 hours up to `now`, oldest first.
fn hours(lines: &[String], now: i64) -> Vec<HourCount> {
    let mut by_hour: BTreeMap<i64, u64> = BTreeMap::new();
    for count in counts_all(lines) {
        if let Ok(hour) = count.value.parse::<i64>() {
            *by_hour.entry(hour).or_default() += count.count;
        }
    }
    let current = now.div_euclid(3_600_000);
    (current - 23..=current)
        .map(|hour| HourCount {
            ts: hour * 3_600_000,
            count: by_hour.get(&hour).copied().unwrap_or(0),
        })
        .collect()
}

fn counts_all(lines: &[String]) -> Vec<Count> {
    lines
        .iter()
        .filter_map(|line| {
            let (count, value) = line.trim().split_once(' ')?;
            Some(Count {
                value: value.trim().to_string(),
                count: count.parse().ok()?,
            })
        })
        .collect()
}

/// A kernel log line (`<unix ts> host kernel: [UFW BLOCK] IN=… SRC=… DPT=…`).
fn parse_packet(line: &str) -> Option<BlockedPacket> {
    let ts = line.split_whitespace().next()?.parse::<f64>().ok()?;
    let field = |key: &str| {
        line.split_whitespace()
            .find_map(|word| word.strip_prefix(key))
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let label = line
        .split_once("kernel:")
        .map(|(_, rest)| rest)
        .and_then(|rest| rest.split_once("IN=").map(|(label, _)| label))
        .map(|label| {
            label
                .trim()
                .trim_start_matches('[')
                .trim_end_matches(']')
                .trim()
                .trim_end_matches(':')
                .to_string()
        })
        .unwrap_or_default();
    Some(BlockedPacket {
        ts: (ts * 1000.0) as i64,
        label,
        iface: field("IN="),
        src: field("SRC="),
        proto: field("PROTO=").map(|p| p.to_ascii_lowercase()),
        port: field("DPT=").and_then(|p| p.parse().ok()),
    })
}

/// Where Linux starts picking ports for outgoing connections.
const EPHEMERAL_PORTS: u16 = 32768;

fn is_loopback(address: &str) -> bool {
    address.starts_with("127.") || address == "::1" || address == "localhost"
}

/// `ss -Htulpn` → listeners beyond this machine (merged by protocol, port and
/// process) and how many listen on loopback only.
fn parse_listeners(lines: &[String]) -> (Vec<Listener>, usize) {
    let mut out: Vec<Listener> = Vec::new();
    let mut local = 0usize;
    for line in lines {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        let proto = cols[0].to_ascii_lowercase();
        if proto != "tcp" && proto != "udp" {
            continue;
        }
        let Some((address, port)) = cols[4].rsplit_once(':') else {
            continue;
        };
        let Ok(port) = port.parse::<u16>() else {
            continue;
        };
        // `[fd7a::1]%tailscale0`, `127.0.0.53%lo`
        let address = address.split('%').next().unwrap_or(address);
        let address = address
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        if is_loopback(&address) {
            local += 1;
            continue;
        }
        // Unconnected UDP sockets on high ports are clients waiting for
        // answers (QUIC, DNS), not services.
        if proto == "udp" && port >= EPHEMERAL_PORTS {
            continue;
        }
        let process = cols.get(6..).map(|rest| rest.join(" ")).and_then(|users| {
            let start = users.find("((\"")? + 3;
            let end = users[start..].find('"')? + start;
            Some(users[start..end].to_string())
        });
        if let Some(known) = out
            .iter_mut()
            .find(|l| l.proto == proto && l.port == port && l.process == process)
        {
            if !known.addresses.contains(&address) {
                known.addresses.push(address);
            }
            continue;
        }
        out.push(Listener {
            proto,
            port,
            addresses: vec![address],
            process,
            exposure: None,
            exposure_detail: None,
        });
    }
    out.sort_by(|a, b| a.port.cmp(&b.port).then(a.proto.cmp(&b.proto)));
    (out, local)
}

// ---------------------------------------------------------------------------
// fail2ban unban
// ---------------------------------------------------------------------------

fn valid_jail(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Unban `ip` from fail2ban's `jail`.
pub async fn unban(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    jail: &str,
    ip: &str,
) -> AppResult<Value> {
    let jail = jail.trim();
    if !valid_jail(jail) {
        return Err(AppError::bad_request("unknown jail"));
    }
    let ip: IpAddr = ip
        .trim()
        .parse()
        .map_err(|_| AppError::bad_request("give an IPv4 or IPv6 address"))?;
    // Both values are checked above, so they are safe inside quotes.
    let script = format!("fail2ban-client set '{jail}' unbanip '{ip}' 2>&1");
    let run = run_root(&script, 30).await.map_err(AppError::unavailable)?;
    let ok = run.exit_code == Some(0);
    let message = [run.stdout.trim(), run.stderr.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    audit::record_with_events(&state.db, &state.events, {
        let log = AuditLog::new("security.fail2ban.unban")
            .actor(user)
            .ip(client_ip)
            .object("fail2ban", jail)
            .detail(format!("unban {ip}"));
        if ok {
            log.success()
        } else {
            log.failure()
        }
    })
    .await;
    if !ok {
        let message: String = message.chars().take(300).collect();
        return Err(AppError::bad_request(if message.is_empty() {
            format!("fail2ban could not unban {ip}")
        } else {
            format!("fail2ban: {message}")
        }));
    }
    let report = report(state, true).await;
    super::changed(state, "firewall", json!({ "unbanned": ip.to_string() }));
    Ok(report_json(&report))
}

// ---------------------------------------------------------------------------
// Changing ufw (Control Panel → Security → Ports & Firewall)
// ---------------------------------------------------------------------------

pub(crate) fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Run a ufw change that undoes itself without an answer ([`super::guard`])
/// and answer with a fresh report.
async fn change_ufw(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    action: &str,
    detail: String,
    script: String,
) -> AppResult<Value> {
    let script = format!(
        "command -v ufw >/dev/null 2>&1 || {{ echo 'ufw is not installed'; exit 4; }}\n{script}"
    );
    let changed = super::guard::change(state, user, client_ip, action, detail, &script).await;
    let report = report(state, true).await;
    super::ports::report(state, true).await;
    super::changed(state, "firewall", json!({}));
    changed?;
    Ok(report_json(&report))
}

/// Turn ufw on or off.
pub async fn set_enabled(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    enabled: bool,
) -> AppResult<Value> {
    let (script, detail) = if enabled {
        ("ufw --force enable 2>&1", "turned the firewall on")
    } else {
        ("ufw disable 2>&1", "turned the firewall off")
    };
    change_ufw(
        state,
        user,
        client_ip,
        "security.firewall.enable",
        detail.into(),
        script.into(),
    )
    .await
}

/// A rule from Edit Rules → Create.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleInput {
    /// `allow`, `deny`, `reject` or `limit`.
    pub action: String,
    /// Empty for every port; `22`, `8000:8100` or `80,443`.
    #[serde(default)]
    pub port: String,
    /// `tcp`, `udp` or `any`.
    #[serde(default)]
    pub proto: String,
    /// Empty or `any` for everywhere; an address or a network.
    #[serde(default)]
    pub from: String,
    /// Only traffic arriving over this network interface.
    #[serde(default)]
    pub interface: String,
    #[serde(default)]
    pub comment: String,
}

fn valid_ports(text: &str) -> bool {
    let parts: Vec<&str> = text.split(',').collect();
    !parts.is_empty()
        && parts.len() <= 15
        && parts.iter().all(|part| {
            let number = |n: &str| n.parse::<u16>().ok().filter(|n| *n > 0);
            match part.split_once(':') {
                Some((a, b)) => matches!((number(a), number(b)), (Some(a), Some(b)) if a < b),
                None => number(part).is_some(),
            }
        })
}

pub(super) fn valid_interface(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && !name.starts_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-' | '@'))
}

/// The ufw words for a new rule, checked.
pub fn rule_words(input: &RuleInput) -> Result<Vec<String>, String> {
    let action = input.action.trim().to_ascii_lowercase();
    if !RULE_ACTIONS.contains(&action.as_str()) {
        return Err("the action is allow, deny, reject or limit".into());
    }
    let port = input.port.replace(' ', "");
    if !port.is_empty() && !valid_ports(&port) {
        return Err("ports are numbers 1–65535: 22, 8000:8100 or 80,443".into());
    }
    let proto = match input.proto.trim().to_ascii_lowercase().as_str() {
        "" | "any" | "all" => None,
        p @ ("tcp" | "udp") => Some(p.to_string()),
        _ => return Err("the protocol is TCP, UDP or both".into()),
    };
    if (port.contains(',') || port.contains(':')) && proto.is_none() {
        return Err("choose TCP or UDP for a port range or a list of ports".into());
    }
    if port.is_empty() && proto.is_some() && action == "limit" {
        return Err("rate limiting needs a port".into());
    }
    let from = match input.from.trim() {
        "" | "any" | "Anywhere" | "anywhere" => "any".to_string(),
        raw => {
            let net = super::autoblock::parse_net(raw)
                .ok_or("the source is an IP address or a network like 192.168.1.0/24")?;
            if net.prefix_len() == net.max_prefix_len() {
                net.addr().to_string()
            } else {
                net.to_string()
            }
        }
    };
    let interface = input.interface.trim();
    if !interface.is_empty() && !valid_interface(interface) {
        return Err("unknown network interface".into());
    }
    let comment = input.comment.trim();
    if comment.chars().count() > 80
        || comment
            .chars()
            .any(|c| c.is_control() || matches!(c, '\'' | '"' | '\\'))
    {
        return Err("the description is up to 80 characters without quotes".into());
    }
    let mut words = vec![action, "in".to_string()];
    if !interface.is_empty() {
        words.extend(["on".to_string(), interface.to_string()]);
    }
    words.extend([
        "from".to_string(),
        from,
        "to".to_string(),
        "any".to_string(),
    ]);
    if !port.is_empty() {
        words.extend(["port".to_string(), port]);
    }
    if let Some(proto) = proto {
        words.extend(["proto".to_string(), proto]);
    }
    if !comment.is_empty() {
        words.extend(["comment".to_string(), comment.to_string()]);
    }
    Ok(words)
}

pub async fn add_rule(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    input: &RuleInput,
) -> AppResult<Value> {
    let words = rule_words(input).map_err(AppError::bad_request)?;
    let quoted: Vec<String> = words.iter().map(|w| sh_quote(w)).collect();
    let script = format!("ufw {} 2>&1", quoted.join(" "));
    change_ufw(
        state,
        user,
        client_ip,
        "security.firewall.rule.add",
        format!("ufw {}", words.join(" ")),
        script,
    )
    .await
}

/// The command that deletes a rule named by its `ufw show added` line, if
/// it is still there.
pub(super) fn delete_command(spec: &str) -> Result<String, String> {
    let spec = spec.trim();
    let unknown = || "unknown rule".to_string();
    let rule = parse_added_rule(spec).ok_or_else(unknown)?;
    let words = ufw_words(&rule.spec).ok_or_else(unknown)?;
    if words.iter().any(|w| w.chars().any(char::is_control)) || spec.len() > 400 {
        return Err(unknown());
    }
    let quoted: Vec<String> = words.iter().map(|w| sh_quote(w)).collect();
    Ok(format!(
        "{{ ufw show added 2>/dev/null | grep -Fxq -- {line} || {{ echo '@@gone'; false; }}; }} && ufw --force delete {words} 2>&1",
        line = sh_quote(&format!("ufw {spec}")),
        words = quoted.join(" "),
    ))
}

/// Delete a rule from the list.
pub async fn delete_rule(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    spec: &str,
) -> AppResult<Value> {
    let spec = spec.trim();
    let script = delete_command(spec).map_err(AppError::bad_request)?;
    change_ufw(
        state,
        user,
        client_ip,
        "security.firewall.rule.delete",
        format!("ufw delete {spec}"),
        script,
    )
    .await
}

// ---------------------------------------------------------------------------
// Watching
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Watch {
    firewall: Option<bool>,
    fail2ban: Option<bool>,
}

/// Look every [`WATCH_EVERY`]; tell administrators when the firewall or
/// fail2ban stops (and when it is back).
pub fn spawn_watch(state: AppState) {
    tokio::spawn(async move {
        tokio::time::sleep(FIRST_WATCH).await;
        loop {
            watch_once(&state).await;
            tokio::time::sleep(WATCH_EVERY).await;
        }
    });
}

async fn watch_once(state: &AppState) {
    let report = report(state, true).await;
    if !report.helper {
        return;
    }
    let seen = Watch {
        firewall: Some(report.active),
        // Turned off on purpose (Security → fail2ban): nothing to tell.
        fail2ban: (report.fail2ban.installed && report.fail2ban.enabled != Some(false))
            .then_some(report.fail2ban.running),
    };
    let before: Watch = db::get_setting(&state.db, WATCH_KEY)
        .await
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    if before == seen {
        return;
    }
    if let Ok(raw) = serde_json::to_string(&seen) {
        if let Err(error) = db::set_setting(&state.db, WATCH_KEY, &raw).await {
            tracing::warn!(%error, "keeping the firewall watch state failed");
            return;
        }
    }
    let mut notes = Vec::new();
    match (before.firewall, seen.firewall) {
        (Some(true), Some(false)) => notes.push((
            "warning",
            "The firewall is off".to_string(),
            "Incoming traffic is no longer filtered. Control Panel → Security shows the details."
                .to_string(),
        )),
        (Some(false), Some(true)) => notes.push((
            "success",
            "The firewall is on again".to_string(),
            format!(
                "{} filters incoming traffic again.",
                report.backend.as_deref().unwrap_or("The firewall")
            ),
        )),
        _ => {}
    }
    match (before.fail2ban, seen.fail2ban) {
        (Some(true), Some(false)) => notes.push((
            "warning",
            "fail2ban stopped".to_string(),
            "Repeated failed sign-ins are no longer banned. Control Panel → Security → fail2ban turns it on again."
                .to_string(),
        )),
        (Some(false), Some(true)) => notes.push((
            "success",
            "fail2ban is running again".to_string(),
            "Repeated failed sign-ins are banned again.".to_string(),
        )),
        _ => {}
    }
    if notes.is_empty() || !super::policy::current().firewall_notify {
        return;
    }
    let admins = notifications::active_admin_ids(&state.db)
        .await
        .unwrap_or_default();
    for (kind, title, body) in notes {
        let section = if title.starts_with("fail2ban") {
            "fail2ban"
        } else {
            "firewall"
        };
        let note = NewNotification::new("controlpanel", "Control Panel", kind, title)
            .body(body)
            .action(
                "controlpanel",
                Some(json!({ "tab": "security", "section": section })),
            );
        notifications::create_for_users(&state.db, &state.events, admins.clone(), note).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_added_rules() {
        let lines = [
            "Added user rules (see 'ufw status' for running firewall):",
            "ufw allow 22/tcp comment 'SSH (key-only)'",
            "ufw allow in on tailscale0 comment 'Tailscale mesh'",
            "ufw allow from 192.168.1.0/24 to any port 8090 proto tcp comment 'monitor (LAN)'",
            "ufw limit OpenSSH",
            "ufw deny out 25",
            "ufw route allow in on wg0 out on eth0",
            "ufw allow 'Nginx Full'",
        ];
        let rules: Vec<AddedRule> = lines
            .iter()
            .filter_map(|line| line.strip_prefix("ufw "))
            .filter_map(parse_added_rule)
            .collect();
        assert_eq!(rules.len(), 6, "{rules:#?}");
        assert_eq!(rules[0].port.as_deref(), Some("22"));
        assert_eq!(rules[0].proto.as_deref(), Some("tcp"));
        assert_eq!(rules[0].comment.as_deref(), Some("SSH (key-only)"));
        assert_eq!(rules[0].spec, "allow 22/tcp comment 'SSH (key-only)'");
        assert_eq!(rules[1].interface.as_deref(), Some("tailscale0"));
        assert_eq!(rules[1].port, None);
        assert_eq!(rules[2].from, "192.168.1.0/24");
        assert_eq!(rules[2].port.as_deref(), Some("8090"));
        assert_eq!(rules[3].action, "limit");
        assert_eq!(rules[3].app.as_deref(), Some("OpenSSH"));
        assert_eq!(rules[4].direction, "out");
        assert_eq!(rules[5].app.as_deref(), Some("Nginx Full"));
        // A routed rule with two interfaces is shown in the status list only.
        assert!(parse_added_rule("route allow in on wg0 out on eth0").is_none());
    }

    #[test]
    fn new_rules_are_checked() {
        let input = |action: &str, port: &str, proto: &str, from: &str| RuleInput {
            action: action.into(),
            port: port.into(),
            proto: proto.into(),
            from: from.into(),
            ..RuleInput::default()
        };
        assert_eq!(
            rule_words(&input("allow", "22", "tcp", "")).unwrap(),
            vec!["allow", "in", "from", "any", "to", "any", "port", "22", "proto", "tcp"]
        );
        assert_eq!(
            rule_words(&RuleInput {
                interface: "tailscale0".into(),
                comment: "VPN".into(),
                ..input("allow", "", "", "10.1.2.3/8")
            })
            .unwrap(),
            vec![
                "allow",
                "in",
                "on",
                "tailscale0",
                "from",
                "10.0.0.0/8",
                "to",
                "any",
                "comment",
                "VPN"
            ]
        );
        assert!(rule_words(&input("allow", "8000:8100", "tcp", "")).is_ok());
        assert!(rule_words(&input("allow", "8000:8100", "", "")).is_err());
        assert!(rule_words(&input("allow", "80,443", "any", "")).is_err());
        assert!(rule_words(&input("allow", "0", "tcp", "")).is_err());
        assert!(rule_words(&input("allow", "70000", "tcp", "")).is_err());
        assert!(rule_words(&input("allow", "9000:8000", "tcp", "")).is_err());
        assert!(rule_words(&input("accept", "22", "tcp", "")).is_err());
        assert!(rule_words(&input("allow", "22", "icmp", "")).is_err());
        assert!(rule_words(&input("allow", "22", "tcp", "example.com")).is_err());
        assert!(rule_words(&RuleInput {
            interface: "eth0; reboot".into(),
            ..input("allow", "22", "tcp", "")
        })
        .is_err());
        assert!(rule_words(&RuleInput {
            comment: "it's".into(),
            ..input("allow", "22", "tcp", "")
        })
        .is_err());
        assert_eq!(sh_quote("a 'b' c"), "'a '\\''b'\\'' c'");
    }

    const NOW: i64 = 1_796_054_400_000; // an exact hour

    fn sample() -> String {
        let hour = NOW / 3_600_000;
        format!(
            "\n@@tools\nufw\nnft\niptables\nip6tables\nfail2ban-client\nss\njournalctl\n\
\n@@ufw\nStatus: active\nLogging: on (low)\nDefault: deny (incoming), allow (outgoing), deny (routed)\nNew profiles: skip\n\n\
To                         Action      From\n\
--                         ------      ----\n\
22/tcp                     ALLOW IN    Anywhere                   # SSH (key-only)\n\
Anywhere on tailscale0     ALLOW IN    Anywhere                   # Tailscale mesh\n\
8090/tcp                   ALLOW IN    192.168.1.0/24             # monitor (LAN)\n\
8090/tcp                   ALLOW IN    172.16.0.0/12              # monitor (docker)\n\
Nginx Full                 LIMIT IN    Anywhere\n\
22/tcp (v6)                ALLOW IN    Anywhere (v6)              # SSH (key-only)\n\
Anywhere (v6) on tailscale0 ALLOW IN    Anywhere (v6)              # Tailscale mesh\n\
\n@@fail2ban\nrunning\n\
\n@@jail sshd\nStatus for the jail: sshd\n|- Filter\n|  |- Currently failed:\t2\n|  |- Total failed:\t31\n|  `- Journal matches:\t_SYSTEMD_UNIT=sshd.service + _COMM=sshd\n`- Actions\n   |- Currently banned:\t2\n   |- Total banned:\t7\n   `- Banned IP list:\t203.0.113.9 2001:db8::7\n@bantime 600\n@findtime 600\n@maxretry 5\n\
\n@@blocked\n@total 14\n\
\n@@blocked-hours\n      4 {h1}\n     10 {h0}\n      3 12\n\
\n@@blocked-sources\n      9 198.51.100.4\n      5 192.0.2.77\n\
\n@@blocked-ports\n      8 23/TCP\n      6 3389/TCP\n\
\n@@blocked-recent\n{ts}.123456 lufria kernel: [UFW BLOCK] IN=wlo1 OUT= MAC=aa:bb SRC=198.51.100.4 DST=192.168.1.6 LEN=40 PROTO=TCP SPT=4444 DPT=23 WINDOW=1024\n\
\n@@ssh\n@total 3\n\n@@ssh-sources\n      3 192.0.2.77\n\
\n@@listen\n\
udp UNCONN 0      0       127.0.0.53%lo:53    0.0.0.0:* users:((\"systemd-resolve\",pid=783,fd=16))\n\
tcp LISTEN 0      4096          0.0.0.0:631   0.0.0.0:* users:((\"cupsd\",pid=7434,fd=8))\n\
tcp LISTEN 0      4096          0.0.0.0:22    0.0.0.0:* users:((\"systemd\",pid=1,fd=118))\n\
tcp LISTEN 0      4096             [::]:22       [::]:* users:((\"systemd\",pid=1,fd=119))\n\
tcp LISTEN 0      2048          0.0.0.0:8090  0.0.0.0:* users:((\"uvicorn\",pid=7706,fd=9))\n\
tcp LISTEN 0      511     100.106.80.24:3080  0.0.0.0:* users:((\"MainThread\",pid=7675,fd=26))\n\
tcp LISTEN 0      4096          0.0.0.0:9000  0.0.0.0:* users:((\"docker-proxy\",pid=9467,fd=7))\n\
tcp LISTEN 0      511         127.0.0.1:8083  0.0.0.0:* users:((\"nginx\",pid=99653,fd=15))\n\
tcp LISTEN 0      511           0.0.0.0:443   0.0.0.0:* users:((\"nginx\",pid=99653,fd=16))\n\
tcp LISTEN 0      4096   100.106.80.24%tailscale0:8082 0.0.0.0:* users:((\"tailscaled\",pid=6636,fd=25))\n\
tcp LISTEN 0      4096   [fd7a:115c:a1e0::b828:5019]%tailscale0:8082 [::]:* users:((\"tailscaled\",pid=6636,fd=26))\n\
udp UNCONN 0      0                   *:48543       *:* users:((\"cloudflared\",pid=70647,fd=7))\n\
\n@@iptables\n-P INPUT DROP\n-P FORWARD DROP\n-P OUTPUT ACCEPT\n-N DOCKER\n-N ufw-before-input\n-A INPUT -j ufw-before-input\n-A FORWARD -j DOCKER\n\
\n@@ip6tables\n-P INPUT DROP\n",
            h0 = hour,
            h1 = hour - 1,
            ts = NOW / 1000 - 30,
        )
    }

    #[test]
    fn reads_a_full_report() {
        let report = parse_report(&sample(), NOW);
        assert!(report.helper);
        assert!(report.active);
        assert_eq!(report.backend.as_deref(), Some("ufw"));

        let ufw = report.ufw.as_ref().unwrap();
        assert!(ufw.active);
        assert_eq!(ufw.incoming.as_deref(), Some("deny"));
        assert_eq!(ufw.outgoing.as_deref(), Some("allow"));
        assert_eq!(ufw.routed.as_deref(), Some("deny"));
        assert_eq!(ufw.logging.as_deref(), Some("on (low)"));
        assert_eq!(ufw.rules.len(), 7);
        assert_eq!(
            ufw.rules[0],
            UfwRule {
                to: "22/tcp".into(),
                action: "ALLOW IN".into(),
                from: "Anywhere".into(),
                comment: Some("SSH (key-only)".into()),
                v6: false,
            }
        );
        let mesh = &ufw.rules[6];
        assert_eq!(mesh.to, "Anywhere (v6) on tailscale0");
        assert_eq!(mesh.action, "ALLOW IN");
        assert_eq!(mesh.from, "Anywhere (v6)");
        assert!(mesh.v6);
        assert_eq!(ufw.rules[4].action, "LIMIT IN");
        assert_eq!(ufw.rules[4].comment, None);

        let ipt = report.iptables.as_ref().unwrap();
        assert_eq!(ipt.policies.get("INPUT").map(String::as_str), Some("DROP"));
        assert_eq!(ipt.rules, 2);
        assert_eq!(ipt.chains, 2);

        assert!(report.fail2ban.installed);
        assert!(report.fail2ban.running);
        let jail = &report.fail2ban.jails[0];
        assert_eq!(jail.name, "sshd");
        assert_eq!(jail.currently_failed, 2);
        assert_eq!(jail.total_failed, 31);
        assert_eq!(jail.currently_banned, 2);
        assert_eq!(jail.total_banned, 7);
        assert_eq!(jail.banned, vec!["203.0.113.9", "2001:db8::7"]);
        assert_eq!(jail.banned_more, 0);
        assert_eq!(
            (jail.bantime, jail.findtime, jail.maxretry),
            (Some(600), Some(600), Some(5))
        );

        let blocked = report.blocked.as_ref().unwrap();
        assert_eq!(blocked.total, 14);
        assert_eq!(blocked.hours.len(), 24);
        assert_eq!(blocked.hours[23].count, 10);
        assert_eq!(blocked.hours[22].count, 4);
        assert_eq!(blocked.hours[23].ts, NOW);
        // Hour 12 (1970) is outside the window.
        assert_eq!(blocked.hours.iter().map(|h| h.count).sum::<u64>(), 14);
        assert_eq!(
            blocked.sources[0],
            Count {
                value: "198.51.100.4".into(),
                count: 9
            }
        );
        assert_eq!(
            blocked.ports[0],
            Count {
                value: "23/tcp".into(),
                count: 8
            }
        );
        let packet = &blocked.recent[0];
        assert_eq!(packet.label, "UFW BLOCK");
        assert_eq!(packet.iface.as_deref(), Some("wlo1"));
        assert_eq!(packet.src.as_deref(), Some("198.51.100.4"));
        assert_eq!(packet.proto.as_deref(), Some("tcp"));
        assert_eq!(packet.port, Some(23));
        assert_eq!(packet.ts, (NOW / 1000 - 30) * 1000 + 123);

        let ssh = report.ssh.as_ref().unwrap();
        assert_eq!(ssh.total, 3);
        assert_eq!(ssh.sources[0].value, "192.0.2.77");

        // Loopback listeners are only counted.
        assert_eq!(report.local_ports, 2);
        let port = |n: u16| report.ports.iter().find(|p| p.port == n).unwrap();
        assert_eq!(port(22).addresses, vec!["0.0.0.0", "::"]);
        assert_eq!(port(22).process.as_deref(), Some("systemd"));
        assert_eq!(port(22).exposure.as_deref(), Some("open"));
        // The tailscale0 rule opens every port on that interface.
        assert_eq!(port(631).exposure.as_deref(), Some("limited"));
        assert_eq!(
            port(631).exposure_detail.as_deref(),
            Some("Only over tailscale0")
        );
        assert_eq!(port(8090).exposure.as_deref(), Some("limited"));
        assert_eq!(
            port(8090).exposure_detail.as_deref(),
            Some("Only from 192.168.1.0/24, 172.16.0.0/12 or over tailscale0")
        );
        assert_eq!(port(3080).exposure.as_deref(), Some("limited"));
        assert_eq!(port(443).exposure.as_deref(), Some("open"));
        assert_eq!(
            port(443).exposure_detail.as_deref(),
            Some("Allowed from anywhere (rate-limited)")
        );
        assert_eq!(
            port(8082).addresses,
            vec!["100.106.80.24", "fd7a:115c:a1e0::b828:5019"]
        );
        assert!(!report.ports.iter().any(|p| p.port == 48543));
        assert_eq!(port(9000).exposure.as_deref(), Some("open"));
        assert!(port(9000)
            .exposure_detail
            .as_deref()
            .unwrap()
            .contains("Docker"));
    }

    #[test]
    fn reads_an_inactive_ufw_and_no_fail2ban() {
        let out = "@@tools\nufw\nss\n@@ufw\nStatus: inactive\n@@listen\ntcp LISTEN 0 4096 0.0.0.0:22 0.0.0.0:* users:((\"sshd\",pid=1,fd=3))\n";
        let report = parse_report(out, NOW);
        assert!(!report.active);
        assert_eq!(report.backend.as_deref(), Some("ufw"));
        assert!(!report.fail2ban.installed);
        assert!(report.blocked.is_none());
        assert_eq!(report.ports[0].exposure.as_deref(), Some("open"));
    }

    #[test]
    fn ports_without_a_rule_are_blocked() {
        let out = "@@ufw\nStatus: active\nDefault: deny (incoming), allow (outgoing), disabled (routed)\n\nTo  Action  From\n--  ------  ----\n22/tcp  ALLOW IN  Anywhere\n@@listen\ntcp LISTEN 0 4096 0.0.0.0:631 0.0.0.0:* users:((\"cupsd\",pid=1,fd=3))\n";
        let report = parse_report(out, NOW);
        assert_eq!(report.ports[0].exposure.as_deref(), Some("blocked"));
        assert_eq!(report.ufw.unwrap().routed.as_deref(), Some("disabled"));
    }

    #[test]
    fn firewalld_and_plain_iptables() {
        let report = parse_report(
            "@@tools\nfirewall-cmd\n@@firewalld\nrunning\n@zone public\n@@firewalld-zone\npublic (active)\n  services: ssh\n",
            NOW,
        );
        assert!(report.active);
        assert_eq!(report.backend.as_deref(), Some("firewalld"));
        let fw = report.firewalld.unwrap();
        assert_eq!(fw.zone.as_deref(), Some("public"));
        assert!(fw.detail.contains("services: ssh"));

        let report = parse_report(
            "@@iptables\n-P INPUT ACCEPT\n-A INPUT -p tcp --dport 22 -j ACCEPT\n",
            NOW,
        );
        assert!(report.active);
        assert_eq!(report.backend.as_deref(), Some("iptables"));

        let report = parse_report("@@iptables\n-P INPUT ACCEPT\n-P OUTPUT ACCEPT\n", NOW);
        assert!(!report.active);
        assert_eq!(report.backend, None);
    }

    #[test]
    fn ufw_rule_edge_cases() {
        let rule = parse_ufw_rule("80,443/tcp                 DENY        10.0.0.0/8").unwrap();
        assert_eq!(rule.action, "DENY");
        assert_eq!(rule.from, "10.0.0.0/8");
        let spec = parse_to("8000:8100/udp").unwrap();
        assert!(spec.covers("udp", 8050));
        assert!(!spec.covers("tcp", 8050));
        assert!(!spec.covers("udp", 8101));
        let spec = parse_to("192.168.1.6 22/tcp").unwrap();
        assert!(spec.covers("tcp", 22));
        assert!(parse_to("Anywhere").unwrap().ranges.is_none());
        assert!(parse_to("10.0.0.0/8").unwrap().ranges.is_none());
        assert_eq!(parse_to("Some Custom App"), None);
        assert!(parse_ufw_rule("To   Action   From").is_none());
    }

    #[test]
    fn long_ban_lists_drop_the_cut_address() {
        let mut ips: Vec<String> = (0..600)
            .map(|n| format!("10.0.{}.{}", n / 250, n % 250))
            .collect();
        let mut line = format!("   `- Banned IP list:\t{}", ips.join(" "));
        line.truncate(6000);
        let lines = vec!["   |- Currently banned:\t600".to_string(), line];
        let jail = parse_jail("sshd", &lines);
        assert!(jail.banned.len() < 600);
        ips.truncate(jail.banned.len());
        assert_eq!(jail.banned, ips);
        assert_eq!(jail.banned_more, 600 - jail.banned.len() as u64);
    }

    #[test]
    fn jail_names_are_checked() {
        assert!(valid_jail("sshd"));
        assert!(valid_jail("nginx-http-auth"));
        assert!(valid_jail("recidive.local_1"));
        assert!(!valid_jail(""));
        assert!(!valid_jail("a'b"));
        assert!(!valid_jail("a b"));
        assert!(!valid_jail(&"x".repeat(65)));
    }

    #[tokio::test]
    #[ignore = "runs the real script; needs root"]
    async fn the_script_runs_here() {
        let report = collect().await;
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
        assert!(report.helper, "{:?}", report.helper_error);
    }
}
