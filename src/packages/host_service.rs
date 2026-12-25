//! Services this server already runs by itself that App Center also has an
//! app for: the server's own MySQL (`mysql-server` from apt, for one) beside
//! the MySQL app, which gives each account a server of its own. App Center
//! shows the server's with its version, whether it runs and whether an update
//! waits, so nobody takes it for missing, or the app for the same server.
//!
//! This file only looks. The program is found the way system runtimes are (see
//! [`super::system`]), dpkg says which version it is, the kernel's lists of
//! listening sockets say whether it runs and on which port, and apt's own
//! lists say whether an update waits, or which version the server could have
//! when it has none. An administrator installs and updates it with
//! [`super::host_update`].

use std::cmp::Ordering;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;

use super::system::{self, Probe, Search};
use super::version;

/// apt answers from files on the disk; a busy server still gets this long.
const APT_TIMEOUT: Duration = Duration::from_secs(15);

/// Where server programs are when they are not on the system PATH.
const SERVER_DIRS: &[&str] = &["/usr/libexec", "/usr/local/mysql/bin"];

/// A service App Center has an app for, and how to find the server's own.
struct Kind {
    /// The App Center package it stands beside.
    package: &'static str,
    /// The package that brings the whole service where there is none, with the
    /// name people know it by. Distributions without it offer nothing.
    whole: (&'static str, &'static str),
    /// Its server programs, with the names people know them by. The first one
    /// found is the one shown.
    programs: &'static [(&'static str, Probe)],
    /// Sockets its packages listen on.
    sockets: &'static [&'static str],
    /// The account its packages run it as: that account's TCP ports are its.
    user: &'static str,
    /// The TCP port its clients use unless its settings name another one.
    port: u16,
    /// Ports of the same program that ordinary clients do not use.
    other_ports: &'static [u16],
}

const KINDS: &[Kind] = &[Kind {
    package: "mysql",
    whole: ("MySQL", "mysql-server"),
    programs: &[
        // First: MariaDB keeps `mysqld` as a second name for its program.
        (
            "MariaDB",
            Probe {
                id: "mysql",
                command: "mariadbd",
                args: &["--version"],
                extra: SERVER_DIRS,
            },
        ),
        (
            "MySQL",
            Probe {
                id: "mysql",
                command: "mysqld",
                args: &["--version"],
                extra: SERVER_DIRS,
            },
        ),
    ],
    sockets: crate::server_mysql::SOCKETS,
    user: "mysql",
    port: 3306,
    // MySQL's X Protocol.
    other_ports: &[33060],
}];

/// The server's own copy of a service App Center has an app for.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HostService {
    /// What it is: `MySQL` or `MariaDB`.
    pub name: String,
    /// Its server program, e.g. `/usr/sbin/mysqld`.
    pub path: String,
    /// dpkg's version for a package, else what the program itself says;
    /// `None` when neither could be read.
    pub version: Option<String>,
    /// `apt`, `snap` or `manual`.
    pub source: String,
    /// The dpkg package that owns the program (`apt`).
    pub source_package: Option<String>,
    /// It listens right now.
    pub running: bool,
    /// The TCP port it listens on, when it listens on one.
    pub port: Option<u16>,
    /// A newer version the server's package sources have ready (`apt`).
    pub update: Option<String>,
    /// The server installs (security) updates by itself.
    pub automatic_updates: bool,
    pub detected_at: i64,
}

impl HostService {
    /// Whether App Center can bring it to a newer version: apt has one ready.
    pub fn can_update(&self) -> bool {
        self.source == "apt" && self.source_package.is_some() && self.update.is_some()
    }

    /// The same in everything but when it was looked at.
    fn same_as(&self, other: &Self) -> bool {
        Self {
            detected_at: other.detected_at,
            ..self.clone()
        } == *other
    }
}

/// A service this server's package sources have, for a server without one.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HostOffer {
    /// What it is: `MySQL`.
    pub name: String,
    /// The version an install would bring.
    pub version: String,
    /// The package that brings it, e.g. `mysql-server`.
    pub package: String,
}

/// How App Center's last install or update of it ended (until RAST restarts).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HostResult {
    pub ok: bool,
    /// What the person reads: where the backup is, or what went wrong.
    pub message: String,
    pub at: i64,
}

/// What a look at the server found, by App Center package id: the services it
/// has, and those it could have.
#[derive(Debug, Clone, Default)]
pub struct Found {
    pub services: HashMap<String, HostService>,
    pub offers: HashMap<String, HostOffer>,
}

impl Found {
    /// Whether two looks found different things.
    pub fn differs(&self, other: &Self) -> bool {
        self.offers != other.offers
            || self.services.len() != other.services.len()
            || self
                .services
                .iter()
                .any(|(id, s)| other.services.get(id).is_none_or(|found| !s.same_as(found)))
    }
}

/// Where to look; the defaults describe the real system, tests point them at
/// a temporary tree.
#[derive(Debug, Clone)]
pub struct Places {
    /// Its `extra_root` is the root of every other file read here, too.
    pub search: Search,
    pub proc_net: PathBuf,
}

impl Default for Places {
    fn default() -> Self {
        Self {
            search: Search::default(),
            proc_net: PathBuf::from("/proc/net"),
        }
    }
}

/// Find the server's own copy of every service App Center has an app for, and
/// what its package sources have where there is none. `own_root` is App
/// Center's directory; `scratch` is a private directory for version commands.
pub async fn detect_all(own_root: PathBuf, scratch: PathBuf) -> Found {
    let mut services = tokio::task::spawn_blocking(move || {
        detect_with(KINDS, &Places::default(), &own_root, &scratch)
    })
    .await
    .unwrap_or_default();
    let mut automatic = None;
    for service in services.values_mut() {
        let Some(package) = service
            .source_package
            .as_deref()
            .filter(|_| service.source == "apt")
        else {
            continue;
        };
        service.update = ask_apt("/usr/bin/apt-cache", &["policy", package])
            .await
            .and_then(|policy| waiting_update(&policy));
        if automatic.is_none() {
            automatic = Some(updates_itself().await);
        }
        service.automatic_updates = automatic.unwrap_or(false);
    }
    let mut offers = HashMap::new();
    for kind in KINDS {
        if services.contains_key(kind.package) {
            continue;
        }
        let (name, package) = kind.whole;
        let policy = ask_apt("/usr/bin/apt-cache", &["policy", package]).await;
        if let Some(version) = policy.as_deref().and_then(offered_version) {
            offers.insert(
                kind.package.to_string(),
                HostOffer {
                    name: name.into(),
                    version,
                    package: package.into(),
                },
            );
        }
    }
    Found { services, offers }
}

/// Whether each service listens right now, and on which TCP port, by package
/// id.
pub fn states() -> HashMap<&'static str, (bool, Option<u16>)> {
    let places = Places::default();
    KINDS
        .iter()
        .map(|kind| (kind.package, state(kind, &places)))
        .collect()
}

/// The socket `package`'s service listens on right now.
pub fn listening_socket(package: &str) -> Option<&'static str> {
    let unix = fs::read_to_string(Places::default().proc_net.join("unix")).unwrap_or_default();
    KINDS
        .iter()
        .find(|kind| kind.package == package)?
        .sockets
        .iter()
        .find(|path| socket_listens(&unix, path))
        .copied()
}

fn detect_with(
    kinds: &[Kind],
    places: &Places,
    own_root: &Path,
    scratch: &Path,
) -> HashMap<String, HostService> {
    let own = fs::canonicalize(own_root).unwrap_or_else(|_| own_root.to_path_buf());
    let info = &places.search.dpkg_info;
    let mut out = HashMap::new();
    for kind in kinds {
        let Some((name, probe, found)) = kind.programs.iter().find_map(|(name, probe)| {
            system::find(probe, &places.search, &own).map(|found| (*name, probe, found))
        }) else {
            continue;
        };
        let path = found.path.display().to_string();
        let real = found.real.display().to_string();
        let owners = system::dpkg_owners(info, &[real.clone(), path.clone()]);
        let source_package = owners.get(&real).or_else(|| owners.get(&path)).cloned();
        // dpkg first: the program leaves out the last part of some versions
        // (MySQL 8.4.13.1 calls itself 8.4.13).
        let version = source_package
            .as_deref()
            .and_then(|package| system::dpkg_version(info, package))
            .map(|(version, _)| version)
            .or_else(|| {
                system::read_version(probe, &found, scratch)
                    .ok()
                    .map(|(version, _)| version)
            });
        let (running, port) = state(kind, places);
        out.insert(
            kind.package.to_string(),
            HostService {
                name: name.to_string(),
                source: system::source_of(&path, &real, source_package.as_deref()).into(),
                path,
                version,
                source_package,
                running,
                port,
                update: None,
                automatic_updates: false,
                detected_at: crate::db::now_ms(),
            },
        );
    }
    out
}

/// Whether the service listens right now, and the TCP port for its clients.
fn state(kind: &Kind, places: &Places) -> (bool, Option<u16>) {
    let read = |name: &str| fs::read_to_string(places.proc_net.join(name)).unwrap_or_default();
    let passwd = fs::read_to_string(places.search.extra_root.join("etc/passwd"));
    let mut ports: Vec<u16> = passwd
        .ok()
        .and_then(|passwd| uid_of(&passwd, kind.user))
        .map(|uid| {
            ["tcp", "tcp6"]
                .iter()
                .flat_map(|name| listening_ports(&read(name), uid))
                .filter(|port| !kind.other_ports.contains(port))
                .collect()
        })
        .unwrap_or_default();
    ports.sort_unstable();
    let port = ports
        .iter()
        .find(|port| **port == kind.port)
        .or_else(|| ports.first())
        .copied();
    let unix = read("unix");
    let running = port.is_some() || kind.sockets.iter().any(|s| socket_listens(&unix, s));
    (running, port)
}

/// The user id of `name` in `/etc/passwd`.
fn uid_of(passwd: &str, name: &str) -> Option<u32> {
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        (fields.next() == Some(name))
            .then(|| fields.nth(1)?.parse().ok())
            .flatten()
    })
}

/// Whether `/proc/net/unix` lists a listening socket at `path`:
/// `Num RefCount Protocol Flags Type St Inode Path`, where the flag
/// `00010000` is a socket that accepts connections.
fn socket_listens(unix: &str, path: &str) -> bool {
    unix.lines().any(|line| {
        let mut fields = line.split_whitespace().skip(3);
        let (flags, at) = (fields.next(), fields.nth(3));
        flags == Some("00010000")
            && at.is_some_and(|at| {
                at == path
                    || at
                        .strip_prefix("/var/run/")
                        .is_some_and(|rest| path.strip_prefix("/run/") == Some(rest))
            })
    })
}

/// The ports on which `uid` listens, from `/proc/net/tcp` or `tcp6`:
/// `sl local_address rem_address st tx:rx tr:when retrnsmt uid …`, with state
/// `0A` for a listening socket and the port in hex after the address.
fn listening_ports(tcp: &str, uid: u32) -> Vec<u16> {
    tcp.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if *fields.get(3)? != "0A" || fields.get(7)?.parse::<u32>().ok()? != uid {
                return None;
            }
            u16::from_str_radix(fields[1].rsplit_once(':')?.1, 16).ok()
        })
        .collect()
}

/// Run one of apt's programs that only read, as RAST's own account.
async fn ask_apt(program: &str, args: &[&str]) -> Option<String> {
    let output = tokio::time::timeout(
        APT_TIMEOUT,
        tokio::process::Command::new(program)
            .args(args)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// A line of `apt-cache policy <package>`, without `(none)`.
fn policy_field<'a>(policy: &'a str, name: &str) -> Option<&'a str> {
    policy
        .lines()
        .find_map(|line| line.trim().strip_prefix(name))
        .map(str::trim)
        .filter(|value| !value.is_empty() && *value != "(none)")
}

/// The version an install would bring, from the answer of
/// `apt-cache policy <package>`.
fn offered_version(policy: &str) -> Option<String> {
    system::upstream_version(policy_field(policy, "Candidate:")?)
}

/// The newer version in the answer of `apt-cache policy <package>`, if there
/// is one: the program's own version, or the whole package version when only
/// the distribution's build of the same one is newer.
fn waiting_update(policy: &str) -> Option<String> {
    let (installed, candidate) = (
        policy_field(policy, "Installed:")?,
        policy_field(policy, "Candidate:")?,
    );
    if installed == candidate {
        return None;
    }
    let newer = system::upstream_version(candidate)?;
    match version::compare(&newer, &system::upstream_version(installed)?) {
        Ordering::Greater => Some(newer),
        Ordering::Equal => Some(candidate.to_string()),
        Ordering::Less => None,
    }
}

/// Whether the server installs updates by itself (unattended-upgrades).
pub(crate) async fn updates_itself() -> bool {
    if !Path::new("/usr/bin/unattended-upgrade").exists() {
        return false;
    }
    ask_apt(
        "/usr/bin/apt-config",
        &["dump", "APT::Periodic::Unattended-Upgrade"],
    )
    .await
    .is_some_and(|config| periodic_on(&config))
}

/// `APT::Periodic::Unattended-Upgrade "1";`: how often, in days; `0` is never.
fn periodic_on(config: &str) -> bool {
    config.lines().any(|line| {
        line.trim()
            .strip_prefix("APT::Periodic::Unattended-Upgrade ")
            .map(|value| value.trim_matches(|c| matches!(c, '"' | ';' | ' ')))
            .is_some_and(|value| !value.is_empty() && value != "0")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    const UNIX: &str = "\
Num       RefCount Protocol Flags    Type St Inode Path
ffff89cab9a90480: 00000002 00000000 00010000 0001 01 36177 /var/run/mysqld/mysqlx.sock
ffff89cab9a94800: 00000002 00000000 00010000 0001 01   180 /var/run/mysqld/mysqld.sock
ffff89cab9a94c00: 00000003 00000000 00000000 0001 03 36181 /run/other/client.sock
ffff89cab9a94d00: 00000003 00000000 00000000 0001 03 36182
";

    const TCP: &str = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   4: 3500007F:0035 00000000:0000 0A 00000000:00000000 00:00000000 00000000   990        0 2715 1 ffff89ca550d4280 100 0 0 10 5
   6: 0100007F:8124 00000000:0000 0A 00000000:00000000 00:00000000 00000000   105        0 36176 1 ffff89ca6a88df00 100 0 0 10 0
  15: 0100007F:0CEA 00000000:0000 0A 00000000:00000000 00:00000000 00000000   105        0 36179 1 ffff89ca6a88a600 100 0 0 10 0
  16: 0100007F:0CEA 0100007F:D2E6 01 00000000:00000000 00:00000000 00000000   105        0 45172 2 ffff89ca550d1c80 100 0 0 10 0
";

    fn program(path: &Path, prints: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\necho '{prints}'\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A server's files in a temporary tree.
    struct Server {
        dir: tempfile::TempDir,
        places: Places,
    }

    impl Server {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            let info = root.join("dpkg/info");
            for d in [&info, &root.join("net"), &root.join("etc")] {
                fs::create_dir_all(d).unwrap();
            }
            fs::write(
                root.join("etc/passwd"),
                "root:x:0:0:root:/root:/bin/bash\nmysql:x:105:110:MySQL Server:/nonexistent:/bin/false\n",
            )
            .unwrap();
            let places = Places {
                search: Search {
                    path: vec![root.join("usr/sbin"), root.join("usr/bin")],
                    extra_root: root.to_path_buf(),
                    dpkg_info: info,
                },
                proc_net: root.join("net"),
            };
            Self { dir, places }
        }

        fn at(&self, path: &str) -> PathBuf {
            self.dir.path().join(path)
        }

        /// dpkg knows `package` with this version and these files.
        fn package(&self, package: &str, version: &str, files: &[&str]) {
            let list: String = files
                .iter()
                .map(|f| format!("{}\n", self.at(f).display()))
                .collect();
            fs::write(
                self.places.search.dpkg_info.join(format!("{package}.list")),
                list,
            )
            .unwrap();
            fs::write(
                self.at("dpkg/status"),
                format!("Package: {package}\nStatus: install ok installed\nVersion: {version}\n\n"),
            )
            .unwrap();
        }

        fn mysql(&self) -> Option<HostService> {
            let scratch = self.at("scratch");
            fs::create_dir_all(&scratch).unwrap();
            detect_with(KINDS, &self.places, &self.at("own"), &scratch).remove("mysql")
        }
    }

    #[test]
    fn the_servers_own_mysql_is_found_with_dpkgs_version_and_its_port() {
        let server = Server::new();
        assert_eq!(server.mysql(), None, "nothing there");
        // MySQL calls itself 8.4.13; the package is 8.4.13.1.
        program(
            &server.at("usr/sbin/mysqld"),
            "/usr/sbin/mysqld  Ver 8.4.13-0ubuntu0.26.04.1 for Linux on x86_64 ((Ubuntu))",
        );
        server.package(
            "mysql-server-core",
            "8.4.13.1-0ubuntu0.26.04.1",
            &["usr/sbin/mysqld"],
        );
        let stopped = server.mysql().unwrap();
        assert_eq!(stopped.name, "MySQL");
        assert_eq!(stopped.version.as_deref(), Some("8.4.13.1"));
        assert_eq!(stopped.source, "apt");
        assert_eq!(stopped.source_package.as_deref(), Some("mysql-server-core"));
        assert_eq!(
            stopped.path,
            server.at("usr/sbin/mysqld").display().to_string()
        );
        assert!(!stopped.running, "installed, and nothing listens");
        assert_eq!(stopped.port, None);

        fs::write(server.at("net/unix"), UNIX).unwrap();
        let socket_only = server.mysql().unwrap();
        assert!(socket_only.running, "a socket and no TCP port");
        assert_eq!(socket_only.port, None);

        fs::write(server.at("net/tcp"), TCP).unwrap();
        let running = server.mysql().unwrap();
        assert!(running.running);
        assert_eq!(running.port, Some(3306), "not the X Protocol's port");
    }

    #[test]
    #[cfg_attr(
        not(target_os = "linux"),
        ignore = "version commands run only on Linux"
    )]
    fn mariadb_is_named_and_a_manual_install_says_its_own_version() {
        let server = Server::new();
        program(
            &server.at("usr/sbin/mariadbd"),
            "mariadbd  Ver 11.8.3-MariaDB-0+deb13u1 from Debian for debian-linux-gnu on x86_64",
        );
        symlink("mariadbd", server.at("usr/sbin/mysqld")).unwrap();
        let found = server.mysql().unwrap();
        assert_eq!(found.name, "MariaDB");
        assert_eq!(found.version.as_deref(), Some("11.8.3"));
        assert_eq!(found.source, "manual");
        assert_eq!(found.source_package, None);
        assert!(
            fs::read_dir(server.at("scratch")).unwrap().next().is_none(),
            "scratch cleaned"
        );

        // App Center's own files are never the server's.
        let own = Server::new();
        program(&own.at("own/mysql/bin/mysqld"), "mysqld  Ver 8.4.13");
        fs::create_dir_all(own.at("usr/sbin")).unwrap();
        symlink(own.at("own/mysql/bin/mysqld"), own.at("usr/sbin/mysqld")).unwrap();
        assert_eq!(own.mysql(), None);
    }

    #[test]
    fn only_listening_sockets_of_the_service_count() {
        assert!(socket_listens(UNIX, "/run/mysqld/mysqld.sock"));
        assert!(socket_listens(UNIX, "/var/run/mysqld/mysqld.sock"));
        assert!(!socket_listens(UNIX, "/run/other/client.sock"));
        assert!(!socket_listens(UNIX, "/run/mysqld/mysqld"));
        assert!(!socket_listens("", "/run/mysqld/mysqld.sock"));
        assert_eq!(listening_ports(TCP, 105), [33060, 3306]);
        assert_eq!(listening_ports(TCP, 990), [53]);
        assert!(listening_ports(TCP, 1).is_empty());
        assert!(listening_ports("garbage\n1: 2: 3 0A", 105).is_empty());
        let passwd = "root:x:0:0::/root:/bin/sh\nmysqlx:x:7:7::/:/bin/sh\nmysql:x:105:110::/:/bin/false\nbroken";
        assert_eq!(uid_of(passwd, "mysql"), Some(105));
        assert_eq!(uid_of(passwd, "broken"), None);
        assert_eq!(uid_of(passwd, "nobody"), None);
    }

    #[test]
    fn another_port_is_shown_when_the_settings_name_one() {
        let server = Server::new();
        program(&server.at("usr/sbin/mysqld"), "mysqld  Ver 8.4.13");
        server.package("mysql-server-core", "8.4.13-1", &["usr/sbin/mysqld"]);
        // 40000 (0x9C40), above the X Protocol's 33060 (0x8124).
        fs::write(
            server.at("net/tcp6"),
            TCP.replace(":0CEA", ":9C40")
                .replace("0100007F", "00000000000000000000000001000000"),
        )
        .unwrap();
        let found = server.mysql().unwrap();
        assert!(found.running, "a TCP port and no known socket");
        assert_eq!(found.port, Some(40000));
    }

    #[test]
    fn apts_answer_says_whether_an_update_waits() {
        let policy = |installed: &str, candidate: &str| {
            waiting_update(&format!(
                "mysql-server-core:\n  Installed: {installed}\n  Candidate: {candidate}\n  Version table:\n *** {installed} 500\n"
            ))
        };
        let now = "8.4.13.1-0ubuntu0.26.04.1";
        assert_eq!(policy(now, now), None);
        assert_eq!(
            policy(now, "8.4.14-0ubuntu0.26.04.1").as_deref(),
            Some("8.4.14")
        );
        // The same MySQL, built again by the distribution.
        assert_eq!(
            policy(now, "8.4.13.1-0ubuntu0.26.04.2").as_deref(),
            Some("8.4.13.1-0ubuntu0.26.04.2")
        );
        assert_eq!(
            policy("1:11.8.3-0+deb13u1", "1:11.8.5-0+deb13u1").as_deref(),
            Some("11.8.5")
        );
        // Held back to an older one, not installed, or no answer.
        assert_eq!(policy(now, "8.4.8-0ubuntu1"), None);
        assert_eq!(policy("(none)", now), None);
        assert_eq!(policy(now, "(none)"), None);
        assert_eq!(waiting_update(""), None);

        // A server without it: what an install would bring.
        let offer = |candidate: &str| {
            offered_version(&format!(
                "mysql-server:\n  Installed: (none)\n  Candidate: {candidate}\n  Version table:\n"
            ))
        };
        assert_eq!(offer(now).as_deref(), Some("8.4.13.1"));
        assert_eq!(offer("(none)"), None);
        assert_eq!(offered_version(""), None, "Debian has no such package");

        assert!(periodic_on("APT::Periodic::Unattended-Upgrade \"1\";\n"));
        assert!(periodic_on("APT::Periodic::Unattended-Upgrade \"7\";\n"));
        assert!(!periodic_on("APT::Periodic::Unattended-Upgrade \"0\";\n"));
        assert!(!periodic_on("APT::Periodic::Unattended-Upgrade \"\";\n"));
        assert!(!periodic_on(""));
    }

    #[test]
    fn two_looks_differ_by_what_they_found_not_by_when() {
        let one = HostService {
            name: "MySQL".into(),
            path: "/usr/sbin/mysqld".into(),
            version: Some("8.4.13.1".into()),
            source: "apt".into(),
            source_package: Some("mysql-server-core".into()),
            running: true,
            port: Some(3306),
            update: None,
            automatic_updates: true,
            detected_at: 1,
        };
        let found = |s: HostService| Found {
            services: HashMap::from([("mysql".to_string(), s)]),
            offers: HashMap::new(),
        };
        let later = HostService {
            detected_at: 2,
            ..one.clone()
        };
        assert!(!found(one.clone()).differs(&found(later)));
        let stopped = HostService {
            running: false,
            ..one.clone()
        };
        assert!(found(one.clone()).differs(&found(stopped)));
        assert!(found(one.clone()).differs(&Found::default()));
        assert!(Found::default().differs(&found(one)));
        let offered = |version: &str| Found {
            services: HashMap::new(),
            offers: HashMap::from([(
                "mysql".to_string(),
                HostOffer {
                    name: "MySQL".into(),
                    version: version.into(),
                    package: "mysql-server".into(),
                },
            )]),
        };
        assert!(Found::default().differs(&offered("8.4.13.1")));
        assert!(offered("8.4.14").differs(&offered("8.4.13.1")));
        assert!(!offered("8.4.14").differs(&offered("8.4.14")));
    }
}
