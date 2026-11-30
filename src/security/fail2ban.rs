//! fail2ban from Control Panel → Security → fail2ban, so the terminal is
//! never needed:
//!
//! * install: a server component (`packages::components`, id `fail2ban`);
//! * turn it on or off (`systemctl enable --now` / `disable --now`);
//! * its settings, kept in a file RAST owns, [`SETTINGS_FILE`]: how many
//!   failed sign-ins within how long ban an address, for how long, which
//!   addresses are never banned, and whether SSH is watched. fail2ban
//!   checks the new file (`fail2ban-client -t`) before it is kept;
//! * ban and unban an address by hand.
//!
//! Everything runs through the root helper with values checked here first,
//! and lands in the audit log.

use std::net::IpAddr;

use ipnet::IpNet;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::firewall::{report, report_json, run_root, RootRun};
use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    error::{AppError, AppResult},
    state::AppState,
};

/// The settings file RAST writes (and nothing else does).
pub const SETTINGS_FILE: &str = "/etc/fail2ban/jail.d/rast.local";

/// The first line of [`SETTINGS_FILE`]; RAST reads only files that start so.
const MARK: &str = "# Written by RAST";

/// Never banned, whatever the settings say.
pub const ALWAYS_IGNORED: [&str; 2] = ["127.0.0.1/8", "::1"];

const MAX_IGNORED: usize = 50;

/// What the fail2ban tab's settings show and change.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// The `sshd` jail is on.
    pub ssh: bool,
    /// Failed sign-ins…
    pub max_retry: i64,
    /// …within this many minutes ban the address…
    pub find_minutes: i64,
    /// …for this many minutes (0 = for good).
    pub ban_minutes: i64,
    /// Addresses and networks never banned (besides [`ALWAYS_IGNORED`]).
    pub ignore: Vec<String>,
}

impl Default for Settings {
    /// fail2ban's own defaults on Debian and Ubuntu.
    fn default() -> Self {
        Self {
            ssh: true,
            max_retry: 5,
            find_minutes: 10,
            ban_minutes: 10,
            ignore: Vec::new(),
        }
    }
}

impl Settings {
    /// Check the numbers and tidy the addresses (canonical, no repeats).
    pub fn checked(mut self) -> Result<Self, String> {
        if !(1..=100).contains(&self.max_retry) {
            return Err("failed sign-ins: 1 to 100".into());
        }
        if !(1..=10_080).contains(&self.find_minutes) {
            return Err("within: 1 minute to 7 days (10080 minutes)".into());
        }
        if !(0..=525_600).contains(&self.ban_minutes) {
            return Err("ban time: up to a year (525600 minutes), or 0 for good".into());
        }
        let mut ignore: Vec<String> = Vec::new();
        for entry in &self.ignore {
            let entry = entry.trim();
            if entry.is_empty() {
                continue;
            }
            let net = parse_net(entry).ok_or_else(|| {
                format!("{entry:?} is not an address or network (e.g. 192.168.1.0/24)")
            })?;
            let text = net.to_string();
            let text = text
                .strip_suffix(if net.addr().is_ipv4() { "/32" } else { "/128" })
                .map(str::to_string)
                .unwrap_or(text);
            if !ignore.contains(&text) && !ALWAYS_IGNORED.contains(&text.as_str()) {
                ignore.push(text);
            }
        }
        if ignore.len() > MAX_IGNORED {
            return Err(format!(
                "at most {MAX_IGNORED} addresses that are never banned"
            ));
        }
        self.ignore = ignore;
        Ok(self)
    }

    /// The file RAST keeps in jail.d.
    pub fn file(&self) -> String {
        let minutes = |m: i64| format!("{m}m");
        let mut ignore: Vec<String> = ALWAYS_IGNORED.iter().map(|s| s.to_string()).collect();
        ignore.extend(self.ignore.iter().cloned());
        format!(
            "{MARK} (Control Panel → Security → fail2ban).\n\
             # RAST writes this file again whenever those settings are applied.\n\
             [DEFAULT]\n\
             ignoreip = {}\n\
             maxretry = {}\n\
             findtime = {}\n\
             bantime = {}\n\
             \n\
             [sshd]\n\
             enabled = {}\n",
            ignore.join(" "),
            self.max_retry,
            minutes(self.find_minutes),
            if self.ban_minutes == 0 {
                "-1".to_string()
            } else {
                minutes(self.ban_minutes)
            },
            self.ssh,
        )
    }
}

/// An address (`/32` or `/128`) or a network.
fn parse_net(text: &str) -> Option<IpNet> {
    let text = text.trim();
    if let Ok(net) = text.parse::<IpNet>() {
        return Some(net.trunc());
    }
    text.parse::<IpAddr>().ok().map(IpNet::from)
}

/// fail2ban time values: `600`, `10m`, `2h`, `1d`, `1w`, `-1` → minutes
/// (0 = for good).
pub fn minutes_of(value: &str) -> Option<i64> {
    let value = value.trim();
    if value == "-1" {
        return Some(0);
    }
    let split = value
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(value.len());
    let (number, unit) = value.split_at(split);
    let number: i64 = number.parse().ok()?;
    let seconds = match unit.trim() {
        "" | "s" | "sec" => number,
        "m" | "min" => number * 60,
        "h" => number * 3600,
        "d" => number * 86_400,
        "w" => number * 604_800,
        _ => return None,
    };
    Some((seconds / 60).max(1))
}

/// Settings from RAST's own file (`None` when it is not RAST's).
pub fn parse_file(text: &str) -> Option<Settings> {
    if !text.starts_with(MARK) {
        return None;
    }
    let mut settings = Settings::default();
    let mut section = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') || line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.to_string();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        match (section.as_str(), key) {
            ("DEFAULT", "ignoreip") => {
                settings.ignore = value
                    .split_whitespace()
                    .filter(|v| !ALWAYS_IGNORED.contains(v))
                    .map(str::to_string)
                    .collect();
            }
            ("DEFAULT", "maxretry") => {
                if let Ok(n) = value.parse() {
                    settings.max_retry = n;
                }
            }
            ("DEFAULT", "findtime") => {
                if let Some(m) = minutes_of(value) {
                    settings.find_minutes = m.max(1);
                }
            }
            ("DEFAULT", "bantime") => {
                if let Some(m) = minutes_of(value) {
                    settings.ban_minutes = m;
                }
            }
            ("sshd", "enabled") => settings.ssh = value == "true",
            _ => {}
        }
    }
    Some(settings)
}

/// What fail2ban runs with now, when RAST's file is not there: the `sshd`
/// jail's values (or the defaults).
pub fn from_jail(
    jail: Option<&super::firewall::Jail>,
    ignore: &[String],
    running: bool,
) -> Settings {
    let defaults = Settings::default();
    let Some(jail) = jail else {
        return Settings {
            // No sshd jail while fail2ban runs: SSH is not watched.
            ssh: !running,
            ..defaults
        };
    };
    let seconds_to_minutes = |s: i64| if s < 0 { 0 } else { (s / 60).max(1) };
    Settings {
        ssh: true,
        max_retry: jail.maxretry.unwrap_or(defaults.max_retry),
        find_minutes: jail
            .findtime
            .map(seconds_to_minutes)
            .unwrap_or(defaults.find_minutes)
            .max(1),
        ban_minutes: jail
            .bantime
            .map(seconds_to_minutes)
            .unwrap_or(defaults.ban_minutes),
        ignore: ignore
            .iter()
            .filter(|v| !ALWAYS_IGNORED.contains(&v.as_str()) && v.as_str() != "127.0.0.1")
            .cloned()
            .collect(),
    }
}

// ---- Changes ----------------------------------------------------------------------

const PATH: &str =
    "export LC_ALL=C\nPATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\n\
     command -v fail2ban-client >/dev/null 2>&1 || { echo 'fail2ban is not installed'; exit 4; }\n";

/// Run a fail2ban change, audit it and answer with a fresh report.
async fn change(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    action: &str,
    detail: String,
    script: String,
) -> AppResult<Value> {
    let run: RootRun = run_root(&format!("{PATH}{script}"), 90)
        .await
        .map_err(AppError::unavailable)?;
    let ok = run.exit_code == Some(0);
    audit::record_with_events(&state.db, &state.events, {
        let log = AuditLog::new(action)
            .actor(user)
            .ip(client_ip)
            .object("fail2ban", "fail2ban")
            .detail(detail);
        if ok {
            log.success()
        } else {
            log.failure()
        }
    })
    .await;
    let report = report(state, true).await;
    super::changed(state, "firewall", json!({}));
    if !ok {
        let said: String = [run.stdout.trim(), run.stderr.trim()]
            .into_iter()
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
            .lines()
            .rev()
            .find(|line| !line.trim().is_empty())
            .unwrap_or("")
            .chars()
            .take(300)
            .collect();
        return Err(AppError::bad_request(if said.is_empty() {
            "fail2ban did not take the change".to_string()
        } else {
            format!("fail2ban: {said}")
        }));
    }
    Ok(report_json(&report))
}

/// Turn fail2ban on (now and at start) or off.
pub async fn set_service(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    enabled: bool,
) -> AppResult<Value> {
    let (script, detail) = if enabled {
        ("systemctl enable --now fail2ban 2>&1\nsleep 1\nfail2ban-client ping >/dev/null 2>&1 || { sleep 2; fail2ban-client ping 2>&1; }", "turned fail2ban on")
    } else {
        (
            "systemctl disable --now fail2ban 2>&1",
            "turned fail2ban off",
        )
    };
    change(
        state,
        user,
        client_ip,
        "security.fail2ban.service",
        detail.into(),
        script.into(),
    )
    .await
}

/// The script that keeps `settings` in [`SETTINGS_FILE`]: write it, let
/// fail2ban check the whole configuration, put the old file back when the
/// check fails, and reload a running fail2ban.
pub fn settings_script(settings: &Settings) -> String {
    // The file holds numbers and parsed addresses only, so it is safe in a
    // quoted heredoc.
    format!(
        "umask 022\n\
         mkdir -p /etc/fail2ban/jail.d\n\
         F={SETTINGS_FILE}\n\
         if [ -f \"$F\" ]; then cp -p \"$F\" \"$F.rast-before\"; fi\n\
         cat > \"$F.tmp\" <<'RAST_FAIL2BAN'\n{}RAST_FAIL2BAN\n\
         mv \"$F.tmp\" \"$F\"\n\
         if ! out=$(fail2ban-client -t 2>&1); then\n\
           printf '%s\\n' \"$out\" | tail -n 3\n\
           if [ -f \"$F.rast-before\" ]; then mv \"$F.rast-before\" \"$F\"; else rm -f \"$F\"; fi\n\
           exit 3\n\
         fi\n\
         rm -f \"$F.rast-before\"\n\
         if fail2ban-client ping >/dev/null 2>&1; then fail2ban-client reload 2>&1 | tail -n 3; fi\n",
        settings.file()
    )
}

/// Apply new settings.
pub async fn set_settings(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    settings: Settings,
) -> AppResult<Value> {
    let settings = settings.checked().map_err(AppError::bad_request)?;
    let detail = format!(
        "ssh {}, {} failures within {} min, ban {} , never ban {}",
        if settings.ssh { "on" } else { "off" },
        settings.max_retry,
        settings.find_minutes,
        if settings.ban_minutes == 0 {
            "for good".to_string()
        } else {
            format!("{} min", settings.ban_minutes)
        },
        if settings.ignore.is_empty() {
            "-".to_string()
        } else {
            settings.ignore.join(" ")
        }
    );
    change(
        state,
        user,
        client_ip,
        "security.fail2ban.settings",
        detail,
        settings_script(&settings),
    )
    .await
}

fn valid_jail(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Ban `ip` in `jail` by hand.
pub async fn ban(
    state: &AppState,
    user: &AuthUser,
    client_ip: Option<IpAddr>,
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
    if ip.is_loopback() || ip.is_unspecified() {
        return Err(AppError::bad_request(
            "this machine's own address is never banned",
        ));
    }
    if client_ip == Some(ip) {
        return Err(AppError::bad_request(
            "this is the address you are signed in from; banning it would lock you out",
        ));
    }
    // Both values are checked above, so they are safe inside quotes.
    let script = format!("fail2ban-client set '{jail}' banip '{ip}' 2>&1");
    let client = client_ip.map(|ip| ip.to_string()).unwrap_or_default();
    change(
        state,
        user,
        &client,
        "security.fail2ban.ban",
        format!("ban {ip} in {jail}"),
        script,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_are_checked() {
        let good = Settings {
            ssh: true,
            max_retry: 3,
            find_minutes: 30,
            ban_minutes: 0,
            ignore: vec![
                " 192.168.1.7/24 ".into(),
                "10.0.0.5".into(),
                "10.0.0.5/32".into(),
                "::1".into(),
                "".into(),
            ],
        }
        .checked()
        .unwrap();
        assert_eq!(good.ignore, vec!["192.168.1.0/24", "10.0.0.5"]);
        for bad in [
            Settings {
                max_retry: 0,
                ..Settings::default()
            },
            Settings {
                find_minutes: 0,
                ..Settings::default()
            },
            Settings {
                ban_minutes: -5,
                ..Settings::default()
            },
            Settings {
                ignore: vec!["example.com".into()],
                ..Settings::default()
            },
            Settings {
                ignore: vec!["1.2.3.4; rm -rf /".into()],
                ..Settings::default()
            },
        ] {
            assert!(bad.checked().is_err());
        }
    }

    #[test]
    fn the_file_reads_back() {
        let settings = Settings {
            ssh: false,
            max_retry: 4,
            find_minutes: 15,
            ban_minutes: 0,
            ignore: vec!["192.168.1.0/24".into()],
        };
        let file = settings.file();
        assert!(file.starts_with(MARK));
        assert!(file.contains("ignoreip = 127.0.0.1/8 ::1 192.168.1.0/24\n"));
        assert!(file.contains("bantime = -1\n"));
        assert!(file.contains("findtime = 15m\n"));
        assert!(file.contains("[sshd]\nenabled = false\n"));
        assert_eq!(parse_file(&file), Some(settings));
        assert_eq!(parse_file("[DEFAULT]\nbantime = 1h\n"), None);

        let script = settings_script(&Settings::default());
        assert!(script.contains("fail2ban-client -t"));
        assert!(script.contains("<<'RAST_FAIL2BAN'"));
        assert!(script.contains(SETTINGS_FILE));
    }

    #[test]
    fn reads_fail2ban_times() {
        assert_eq!(minutes_of("600"), Some(10));
        assert_eq!(minutes_of("10m"), Some(10));
        assert_eq!(minutes_of("2h"), Some(120));
        assert_eq!(minutes_of("1d"), Some(1440));
        assert_eq!(minutes_of("-1"), Some(0));
        assert_eq!(minutes_of("soon"), None);
    }

    #[test]
    fn running_jail_gives_the_settings() {
        let jail = super::super::firewall::Jail {
            name: "sshd".into(),
            maxretry: Some(3),
            findtime: Some(1200),
            bantime: Some(-1),
            ..Default::default()
        };
        let ignore = vec![
            "127.0.0.1/8".to_string(),
            "::1".to_string(),
            "10.0.0.0/8".to_string(),
        ];
        let s = from_jail(Some(&jail), &ignore, true);
        assert_eq!(
            s,
            Settings {
                ssh: true,
                max_retry: 3,
                find_minutes: 20,
                ban_minutes: 0,
                ignore: vec!["10.0.0.0/8".into()],
            }
        );
        assert!(!from_jail(None, &[], true).ssh);
        assert_eq!(from_jail(None, &[], false), Settings::default());
    }
}
