//! Control Panel → Security → Overview: a look over the server's safety,
//! like a NAS's security advisor. Every check says in plain words what it
//! found and which page deals with it. It only reads.

use std::{
    sync::OnceLock,
    time::{Duration, Instant},
};

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::Mutex;

use super::{certs, firewall, policy, ports};
use crate::{auth::totp, backup, db, packages::components, state::AppState, update_center};

/// How sshd is set up is asked again after this long.
const SSH_FRESH: Duration = Duration::from_secs(120);

const SSH_SCRIPT: &str = "export LC_ALL=C
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
command -v sshd >/dev/null 2>&1 || exit 0
sshd -T 2>/dev/null | grep -iE '^(passwordauthentication|kbdinteractiveauthentication|permitrootlogin) '
";

/// Programs that nobody on the internet should reach by themselves:
/// databases, remote desktops, file shares and Docker's own port.
const INSIDE_ONLY: &[(u16, &str)] = &[
    (139, "Windows file sharing"),
    (445, "Windows file sharing"),
    (1433, "SQL Server"),
    (2049, "NFS"),
    (2375, "Docker"),
    (3306, "MySQL"),
    (3389, "Remote Desktop"),
    (5432, "PostgreSQL"),
    (5900, "VNC"),
    (6379, "Redis"),
    (9200, "Elasticsearch"),
    (11211, "Memcached"),
    (27017, "MongoDB"),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// Somebody can get in.
    Danger,
    /// Worth fixing.
    Warn,
    /// Nothing wrong; there is something to know.
    Info,
    Ok,
}

/// One thing looked at.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Check {
    pub id: &'static str,
    pub status: Status,
    pub title: String,
    pub detail: String,
    /// The button: its label and the place that deals with it.
    pub fix: Option<Fix>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fix {
    pub label: &'static str,
    /// A Control Panel page, or another app.
    pub tab: Option<&'static str>,
    pub section: Option<&'static str>,
    pub app: Option<&'static str>,
    /// Or a server component to install, and its job while it runs.
    pub install: Option<&'static str>,
    pub job_id: Option<String>,
}

fn check(
    id: &'static str,
    status: Status,
    title: impl Into<String>,
    detail: impl Into<String>,
) -> Check {
    Check {
        id,
        status,
        title: title.into(),
        detail: detail.into(),
        fix: None,
    }
}

impl Check {
    fn fix(mut self, label: &'static str, tab: &'static str, section: &'static str) -> Self {
        self.fix = Some(Fix {
            label,
            tab: Some(tab),
            section: (!section.is_empty()).then_some(section),
            ..Fix::default()
        });
        self
    }

    fn fix_in(mut self, label: &'static str, app: &'static str) -> Self {
        self.fix = Some(Fix {
            label,
            app: Some(app),
            ..Fix::default()
        });
        self
    }

    fn install(mut self, label: &'static str, component: &'static str) -> Self {
        self.fix = Some(Fix {
            label,
            install: Some(component),
            job_id: components::running_job(component),
            ..Fix::default()
        });
        self
    }
}

/// `one`, `one and two`, `one, two and 3 more`.
fn listed(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [one, two] => format!("{one} and {two}"),
        [one, two, three] => format!("{one}, {two} and {three}"),
        [one, two, rest @ ..] => format!("{one}, {two} and {} more", rest.len()),
    }
}

// ---- Two-factor ----------------------------------------------------------------

fn two_factor(admins: usize, without: &[String], policy: &str) -> Check {
    let id = "twoFactor";
    if without.is_empty() {
        return check(
            id,
            Status::Ok,
            "Administrators sign in with two steps",
            match admins {
                1 => "The administrator uses 2-factor authentication.".to_string(),
                n => format!("All {n} administrators use 2-factor authentication."),
            },
        );
    }
    let asked = policy != "off";
    let plural = without.len() != 1;
    check(
        id,
        Status::Warn,
        format!(
            "{} sign{} in with a password only",
            listed(without),
            if plural { "" } else { "s" }
        ),
        if asked {
            "RAST asks them to set up 2-factor authentication the next time they sign in."
        } else {
            "An administrator controls the whole server. A second step keeps it safe when a password leaks."
        },
    )
    .fix("Fix", "security", "account")
}

// ---- Firewall and ports --------------------------------------------------------

fn firewall_check(report: &ports::PortsReport) -> Check {
    use ports::Firewall;
    let id = "firewall";
    if !report.helper {
        return check(
            id,
            Status::Info,
            "The firewall could not be looked at",
            "RAST's root helper reads it. Turn the helper on to see and change ports.",
        )
        .fix("Open", "security", "ports");
    }
    match report.firewall {
        Firewall::Ufw => check(
            id,
            Status::Ok,
            "The firewall is on",
            "Only the ports you open can be reached from other machines.",
        ),
        Firewall::Other => check(
            id,
            Status::Ok,
            "Another firewall protects this server",
            "RAST shows the ports and leaves that firewall alone.",
        ),
        Firewall::UfwOff => check(
            id,
            Status::Danger,
            "The firewall is off",
            "Every program that listens can be reached from other machines.",
        )
        .fix("Turn on", "security", "firewall"),
        Firewall::None => check(
            id,
            Status::Danger,
            "This server has no firewall",
            "Every program that listens can be reached from other machines.",
        )
        .fix("Install", "security", "firewall"),
    }
}

fn open_ports(report: &ports::PortsReport) -> Option<Check> {
    if !report.helper {
        return None;
    }
    let id = "openPorts";
    let open: Vec<&ports::PortView> = report
        .ports
        .iter()
        .filter(|p| p.listening && !p.local && !p.passing && p.access.everyone)
        .collect();
    let named = |p: &ports::PortView| format!("{} ({})", p.name, p.port);
    let unsafe_ones: Vec<String> = open
        .iter()
        .filter(|p| INSIDE_ONLY.iter().any(|(port, _)| *port == p.port))
        .map(|p| named(p))
        .collect();
    if !unsafe_ones.is_empty() {
        return Some(
            check(
                id,
                if report.net.public {
                    Status::Danger
                } else {
                    Status::Warn
                },
                format!("{} is open to everyone", listed(&unsafe_ones)),
                "Programs like these belong on your own network. Choose who may use them.",
            )
            .fix("Close", "security", "ports"),
        );
    }
    // Sign-in and web pages are meant to be found.
    let rest: Vec<String> = open
        .iter()
        .filter(|p| p.care.is_none())
        .map(|p| named(p))
        .collect();
    Some(if rest.is_empty() {
        check(
            id,
            Status::Ok,
            "No other program is open to everyone",
            "Beside SSH and web pages, every port is limited to networks you chose.",
        )
    } else {
        check(
            id,
            Status::Info,
            if rest.len() == 1 {
                "1 program is open to everyone".to_string()
            } else {
                format!("{} programs are open to everyone", rest.len())
            },
            format!("{}. Fine when you meant it.", listed(&rest)),
        )
        .fix("Look", "security", "ports")
    })
}

// ---- SSH -----------------------------------------------------------------------

/// What `sshd -T` says about signing in.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Ssh {
    passwords: bool,
    root_password: bool,
}

fn parse_ssh(text: &str) -> Option<Ssh> {
    let value = |key: &str| {
        text.lines().find_map(|line| {
            let (name, value) = line.trim().split_once(' ')?;
            name.eq_ignore_ascii_case(key)
                .then(|| value.trim().to_lowercase())
        })
    };
    let passwords = value("passwordauthentication")? == "yes"
        || value("kbdinteractiveauthentication").as_deref() == Some("yes");
    Some(Ssh {
        passwords,
        root_password: passwords && value("permitrootlogin").as_deref() == Some("yes"),
    })
}

fn ssh_check(ssh: Option<Ssh>, report: &ports::PortsReport, guarded: bool) -> Option<Check> {
    let id = "ssh";
    let port = report
        .ports
        .iter()
        .find(|p| p.care == Some("ssh") && p.listening)?;
    let everyone = port.access.everyone;
    let ssh = ssh?;
    Some(if !ssh.passwords {
        check(
            id,
            Status::Ok,
            "SSH accepts keys only",
            "Guessing passwords gets nobody in.",
        )
    } else if !everyone {
        check(
            id,
            Status::Ok,
            "SSH is limited to your own networks",
            "Passwords are accepted there; a key would be safer still.",
        )
    } else if ssh.root_password {
        check(
            id,
            Status::Danger,
            "Anybody may try root's password over SSH",
            "Choose who may reach SSH, or let sshd accept keys only (PasswordAuthentication no).",
        )
        .fix("Limit", "security", "ports")
    } else if guarded {
        check(
            id,
            Status::Info,
            "SSH accepts passwords from everyone",
            "fail2ban blocks addresses that keep guessing. A key would be safer still.",
        )
        .fix("Limit", "security", "ports")
    } else {
        check(
            id,
            Status::Warn,
            "SSH accepts passwords from everyone",
            "Choose who may reach SSH under Ports, or let fail2ban block addresses that keep guessing.",
        )
        .fix("Set up fail2ban", "security", "fail2ban")
    })
}

// ---- Blocking ------------------------------------------------------------------

fn blocking(
    auto_block: bool,
    lockout: bool,
    fail2ban: bool,
    ssh_open: bool,
    ssh_known: bool,
) -> Vec<Check> {
    let mut out = vec![if auto_block {
        check(
            "autoBlock",
            Status::Ok,
            "RAST blocks addresses that guess passwords",
            "Auto Block turns them away after a few failed sign-ins.",
        )
    } else if lockout {
        check(
            "autoBlock",
            Status::Info,
            "Auto Block is off",
            "Accounts lock after failed sign-ins. Auto Block turns the address away as well.",
        )
        .fix("Turn on", "security", "protection")
    } else {
        check(
            "autoBlock",
            Status::Warn,
            "Nothing slows down password guessing",
            "Auto Block turns an address away after a few failed sign-ins.",
        )
        .fix("Turn on", "security", "protection")
    }];
    // What is known of SSH's passwords already says when nothing guards them.
    if ssh_open && (fail2ban || !ssh_known) {
        out.push(if fail2ban {
            check(
                "fail2ban",
                Status::Ok,
                "fail2ban guards SSH",
                "Addresses that keep failing to sign in are blocked for a while.",
            )
        } else {
            check(
                "fail2ban",
                Status::Warn,
                "Nothing guards SSH against guessing",
                "SSH is open to everyone. fail2ban blocks addresses that keep failing.",
            )
            .fix("Set up", "security", "fail2ban")
        });
    }
    out
}

// ---- Certificates --------------------------------------------------------------

fn certificates(view: &Value) -> Option<Check> {
    let items = view.get("items")?.as_array()?;
    let having = |wanted: &[&str]| -> Vec<String> {
        items
            .iter()
            .filter(|item| {
                item.get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|s| wanted.contains(&s))
            })
            .filter_map(|item| item.get("host").and_then(Value::as_str))
            .map(str::to_string)
            .collect()
    };
    let id = "certificates";
    let expired = having(&["expired"]);
    let soon = having(&["critical", "warning"]);
    let good = having(&["ok"]);
    if !expired.is_empty() {
        return Some(
            check(
                id,
                Status::Danger,
                format!("The certificate of {} expired", listed(&expired)),
                "Browsers warn people who open it.",
            )
            .fix("Look", "security", "certificate"),
        );
    }
    if !soon.is_empty() {
        return Some(
            check(
                id,
                Status::Warn,
                format!("The certificate of {} expires soon", listed(&soon)),
                "Renew it before browsers start to warn people.",
            )
            .fix("Look", "security", "certificate"),
        );
    }
    (!good.is_empty()).then(|| {
        check(
            id,
            Status::Ok,
            "Certificates are valid",
            if good.len() == 1 {
                "1 domain was checked.".to_string()
            } else {
                format!("{} domains were checked.", good.len())
            },
        )
    })
}

// ---- Updates and backups -------------------------------------------------------

fn rast_update(available: bool, latest: Option<&str>) -> Check {
    match latest.filter(|_| available) {
        Some(version) => check(
            "update",
            Status::Warn,
            format!("RAST {version} is ready to install"),
            format!("This server runs {}.", crate::VERSION),
        )
        .fix("Update", "update", ""),
        None => check(
            "update",
            Status::Ok,
            "RAST is up to date",
            format!("Version {}.", crate::VERSION),
        ),
    }
}

/// The component that installs Ubuntu's security updates.
const UPDATES: &str = "unattended-upgrades";

/// `None`: another system than Debian or Ubuntu.
fn system_updates(by_itself: Option<bool>, restart: bool, installed: bool) -> Option<Check> {
    let id = "systemUpdates";
    let by_itself = by_itself?;
    Some(if restart {
        check(
            id,
            Status::Info,
            "A restart finishes a system update",
            "Updated parts of the system take effect after the server restarts. Pick a quiet moment.",
        )
    } else if by_itself {
        check(
            id,
            Status::Ok,
            "Security updates install themselves",
            "Ubuntu's unattended-upgrades is on.",
        )
    } else if installed {
        check(
            id,
            Status::Warn,
            "Security updates wait for you",
            "In Terminal, sudo dpkg-reconfigure -plow unattended-upgrades lets them install by themselves.",
        )
    } else {
        check(
            id,
            Status::Warn,
            "Security updates wait for you",
            "Ubuntu can install its security updates by itself, every day.",
        )
        .install("Install automatic updates", UPDATES)
    })
}

fn backups(schedules: usize, last_good: Option<i64>, last_failed: bool, now: i64) -> Check {
    const DAY: i64 = 86_400_000;
    let id = "backups";
    let days = last_good.map(|at| (now - at).max(0) / DAY);
    let when = match days {
        None => "RAST has no backup yet.".to_string(),
        Some(0) => "The last one is from today.".to_string(),
        Some(1) => "The last one is from yesterday.".to_string(),
        Some(n) => format!("The last one is {n} days old."),
    };
    if last_failed {
        check(id, Status::Warn, "The last backup failed", when).fix_in("Look", "backup")
    } else if schedules == 0 {
        check(id, Status::Warn, "Backups are not planned", when).fix_in("Set up", "backup")
    } else if days.is_none_or(|n| n > 8) {
        check(id, Status::Warn, "The last backup is old", when).fix_in("Look", "backup")
    } else {
        check(id, Status::Ok, "Backups run by themselves", when)
    }
}

fn https_only(public_url: Option<&str>, secure_cookies: bool) -> Option<Check> {
    let url = public_url.filter(|url| url.starts_with("https://"))?;
    Some(if secure_cookies {
        check(
            "cookies",
            Status::Ok,
            "Sign-ins travel over HTTPS only",
            format!("RAST is opened at {url}."),
        )
    } else {
        check(
            "cookies",
            Status::Warn,
            "The sign-in cookie also travels without HTTPS",
            "Set secure_cookies = true in /etc/rast/rast.toml and restart RAST.",
        )
    })
}

// ---- Looking -------------------------------------------------------------------

/// When sshd was asked last, and what it said.
type SshLook = Option<(Instant, Option<Ssh>)>;

async fn ssh() -> Option<Ssh> {
    static CACHE: OnceLock<Mutex<SshLook>> = OnceLock::new();
    let mut slot = CACHE.get_or_init(|| Mutex::new(None)).lock().await;
    if let Some((at, ssh)) = slot.as_ref() {
        if at.elapsed() < SSH_FRESH {
            return *ssh;
        }
    }
    let ssh = firewall::run_root(SSH_SCRIPT, 10)
        .await
        .ok()
        .and_then(|run| parse_ssh(&run.stdout));
    *slot = Some((Instant::now(), ssh));
    ssh
}

/// GET /api/security/advisor.
pub async fn view(state: &AppState) -> Value {
    let (ports, firewall, ssh, certs, update, by_itself) = tokio::join!(
        ports::report(state, false),
        firewall::report(state, false),
        ssh(),
        certs::view(state),
        update_center::view(state),
        crate::packages::host_service::updates_itself(),
    );
    let policy = policy::current();
    let admins: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin' AND active = 1")
            .fetch_one(&state.db)
            .await
            .unwrap_or(0);
    let without: Vec<String> = sqlx::query_scalar(
        "SELECT u.username FROM users u
         LEFT JOIN user_totp t ON t.user_id = u.id AND t.enabled = 1
         WHERE u.role = 'admin' AND u.active = 1 AND t.user_id IS NULL ORDER BY u.id",
    )
    .fetch_all(&state.db)
    .await
    .unwrap_or_default();
    let enforced = totp::enforcement_policy(&state.db).await;
    let schedules = backup::schedule::list(&state.db)
        .await
        .map(|list| list.iter().filter(|s| s.enabled).count())
        .unwrap_or(0);
    let last: Option<(String, i64)> =
        sqlx::query_as("SELECT status, created_at FROM backups WHERE status != 'running' ORDER BY created_at DESC LIMIT 1")
            .fetch_optional(&state.db)
            .await
            .unwrap_or(None);
    let last_good: Option<i64> =
        sqlx::query_scalar("SELECT MAX(created_at) FROM backups WHERE status = 'done'")
            .fetch_one(&state.db)
            .await
            .unwrap_or(None);

    let guarded = firewall.fail2ban_guards_ssh();
    let ssh_open = ports
        .ports
        .iter()
        .any(|p| p.care == Some("ssh") && p.listening && p.access.everyone);
    let mut checks = vec![two_factor(
        admins.max(0) as usize,
        &without,
        enforced.as_str(),
    )];
    checks.push(firewall_check(&ports));
    checks.extend(open_ports(&ports));
    checks.extend(ssh_check(ssh, &ports, guarded));
    checks.extend(blocking(
        policy.auto_block,
        policy.lockout_enabled,
        guarded,
        ssh_open,
        ssh.is_some(),
    ));
    checks.extend(certificates(&certs));
    checks.extend(https_only(
        state.config.public_url.as_deref(),
        state.config.secure_cookies,
    ));
    checks.push(rast_update(
        update["available"].as_bool().unwrap_or(false),
        update["latest"]["version"].as_str(),
    ));
    let debian = std::path::Path::new("/usr/bin/apt-config").exists();
    checks.extend(system_updates(
        debian.then_some(by_itself),
        std::path::Path::new("/run/reboot-required").exists(),
        components::installed(UPDATES),
    ));
    checks.push(backups(
        schedules,
        last_good,
        last.is_some_and(|(status, _)| status == "failed"),
        db::now_ms(),
    ));
    // The most pressing first; the order above among equals.
    checks.sort_by_key(|check| check.status);
    json!({ "checkedAt": db::now_ms(), "checks": checks })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::security::reach::{Access, Net};
    use ports::{Firewall, PortView, PortsReport};

    fn report(list: Vec<PortView>) -> PortsReport {
        PortsReport {
            helper: true,
            firewall: Firewall::Ufw,
            ports: list,
            ..PortsReport::default()
        }
    }

    fn open(port: u16, name: &str, care: Option<&'static str>) -> PortView {
        PortView {
            proto: "tcp".into(),
            port,
            name: name.into(),
            listening: true,
            care,
            access: Access {
                everyone: true,
                ..Access::default()
            }
            .normal(),
            ..PortView::default()
        }
    }

    #[test]
    fn administrators_without_a_second_step_are_named() {
        let names = |n: usize| -> Vec<String> {
            ["ana", "ben", "cai", "dia"][..n]
                .iter()
                .map(|s| s.to_string())
                .collect()
        };
        assert_eq!(two_factor(2, &names(0), "off").status, Status::Ok);
        let one = two_factor(2, &names(1), "off");
        assert_eq!(one.title, "ana signs in with a password only");
        assert_eq!(one.fix.unwrap().section, Some("account"));
        assert_eq!(
            two_factor(4, &names(4), "admins").title,
            "ana, ben and 2 more sign in with a password only"
        );
    }

    #[test]
    fn a_database_open_to_everyone_is_worse_than_a_game() {
        let game = report(vec![open(25565, "Minecraft", None)]);
        assert_eq!(open_ports(&game).unwrap().status, Status::Info);
        let mut db = report(vec![
            open(25565, "Minecraft", None),
            open(3306, "MySQL", None),
        ]);
        let found = open_ports(&db).unwrap();
        assert_eq!(found.status, Status::Warn);
        assert_eq!(found.title, "MySQL (3306) is open to everyone");
        db.net = Net {
            public: true,
            ..Net::default()
        };
        assert_eq!(open_ports(&db).unwrap().status, Status::Danger);
        let quiet = report(vec![open(22, "SSH", Some("ssh"))]);
        assert_eq!(open_ports(&quiet).unwrap().status, Status::Ok);
    }

    #[test]
    fn ssh_depends_on_keys_and_on_who_reaches_it() {
        let keys = parse_ssh(
            "permitrootlogin without-password\npasswordauthentication no\nkbdinteractiveauthentication no\n",
        );
        let passwords = parse_ssh("permitrootlogin no\npasswordauthentication yes\n");
        let root = parse_ssh("permitrootlogin yes\npasswordauthentication yes\n");
        assert_eq!(parse_ssh(""), None);
        let everyone = report(vec![open(22, "SSH", Some("ssh"))]);
        let mut home = everyone.clone();
        home.ports[0].access.everyone = false;
        let status =
            |ssh, report: &PortsReport, guarded| ssh_check(ssh, report, guarded).map(|c| c.status);
        assert_eq!(status(keys, &everyone, false), Some(Status::Ok));
        assert_eq!(status(passwords, &everyone, false), Some(Status::Warn));
        assert_eq!(status(passwords, &everyone, true), Some(Status::Info));
        assert_eq!(status(root, &everyone, true), Some(Status::Danger));
        assert_eq!(status(root, &home, false), Some(Status::Ok));
        assert_eq!(status(keys, &report(vec![]), false), None);
    }

    #[test]
    fn blocking_backups_updates_and_certificates() {
        let all = blocking(false, false, false, true, false);
        assert_eq!(
            all.iter().map(|c| c.status).collect::<Vec<_>>(),
            [Status::Warn, Status::Warn]
        );
        assert_eq!(blocking(true, true, false, true, true).len(), 1);
        assert_eq!(blocking(true, true, true, true, true).len(), 2);
        assert_eq!(blocking(true, true, true, false, true).len(), 1);

        const DAY: i64 = 86_400_000;
        let now = 100 * DAY;
        assert_eq!(backups(1, Some(now), false, now).status, Status::Ok);
        assert_eq!(backups(0, Some(now), false, now).status, Status::Warn);
        assert_eq!(
            backups(1, Some(now - 20 * DAY), false, now).detail,
            "The last one is 20 days old."
        );
        assert_eq!(
            backups(1, Some(now), true, now).title,
            "The last backup failed"
        );

        assert!(rast_update(true, Some("9.9.9")).title.contains("9.9.9"));
        assert_eq!(rast_update(false, Some("0.1.0")).status, Status::Ok);
        assert_eq!(system_updates(None, true, false), None);
        assert_eq!(system_updates(Some(false), false, true).unwrap().fix, None);
        let install = system_updates(Some(false), false, false).unwrap();
        assert_eq!(install.status, Status::Warn);
        assert_eq!(install.fix.unwrap().install, Some("unattended-upgrades"));

        let certs = json!({"items": [
            {"host": "a.example", "status": "ok"},
            {"host": "b.example", "status": "expired"},
        ]});
        let found = certificates(&certs).unwrap();
        assert_eq!(found.status, Status::Danger);
        assert!(found.title.contains("b.example"));
        assert_eq!(certificates(&json!({"items": []})), None);
        assert_eq!(https_only(None, false), None);
        assert_eq!(
            https_only(Some("https://r.example"), false).unwrap().status,
            Status::Warn
        );
    }

    #[test]
    fn the_most_pressing_come_first() {
        let mut order = [Status::Ok, Status::Info, Status::Danger, Status::Warn];
        order.sort();
        assert_eq!(
            order,
            [Status::Danger, Status::Warn, Status::Info, Status::Ok]
        );
    }
}
