//! Browser sessions in the root helper (`docs/BROWSER-DESIGN.md` §18).
//!
//! The root helper serves [`SessionAction`]: `start` makes one session's
//! users, folders, network namespace and three transient units (net,
//! browser, stream), `stop` takes them away again, and `status` reports the
//! units, the requirements and the host's addresses. A sweep at the helper's
//! start removes what no session can own any more.
//!
//! The requests are hostile input. Every field was checked when the request
//! was read (the checked types of [`super`]); the helper checks ranges, the
//! package's version folder and the encoder again, finds the browser, the
//! tools and the device nodes by itself, and builds every path, user name and
//! unit property from those values only. No shell runs, nothing from a
//! request is a path, a flag or a URL, and nothing logged names a page.
//!
//! Everything that touches the machine sits behind a seam so the fixture
//! tests run a whole session without root: [`Host`] (accounts and programs:
//! `useradd`, `ip`, `nft`, `systemctl`, `systemd-run`), [`Netns`] (the
//! process that holds the namespace for pasta), the root path of the sysfs,
//! `/proc` and zoneinfo reads, and the folders, which are real folders in a
//! temporary tree. The root-only half is `scripts/test-session-netns.sh`.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs, io,
    net::IpAddr,
    os::{
        fd::{AsRawFd, OwnedFd, RawFd},
        unix::{fs::MetadataExt, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{
    apps::{
        self, adoptable_marked, ensure_folder, io_failed, resolve_program, safe_path, sys,
        useradd_system_argv, Account, Host, Rules, SystemHost, SYSTEMCTL, SYSTEMD_RUN,
    },
    helper::{passwd_by_name, Refusal},
    EncoderApi, SessionAction, SessionEncoder, DEFAULT_PEER_USER,
};
use crate::{
    hardware::{
        detect::Inventory,
        distro::System,
        nvidia_dir::{self, DataDir},
        probe::{own_binary, DevCheck},
        video, Memory,
    },
    sessions::{
        chrome::{self, Browser, BrowserKind, FlagInput},
        netrules::{self, DenySets, HostAddress, HostRoute, NetRulesError},
    },
};

/// Where each session's runtime folder lives (tmpfs).
pub const RUN_DIR: &str = "/run/rast-sessions";
/// Where `ip netns add` puts a namespace.
pub const NETNS_DIR: &str = "/run/netns";
/// The disk folder of an app's sessions below its own folder.
pub const DISK_DIR: &str = "sessions";
/// Sessions per account and app.
pub const MAX_PER_ACCOUNT: usize = 1;
/// Sessions on the server.
pub const MAX_PER_SERVER: usize = 4;
/// Starts in progress at the same time.
pub const MAX_STARTS: usize = 2;
/// A start needs this much `MemAvailable`: 3 GiB.
pub const MIN_AVAILABLE: u64 = 3 << 30;
/// Stream users per app (slots 0 to 3).
pub const STREAM_SLOTS: u32 = 4;
/// The nftables version the read-back comparison was captured from. Another
/// version is reported by `status`; a read-back that differs refuses the
/// start whatever the version (fail closed).
pub const NFT_TESTED: &str = "1.1.6";
/// The home folder of the session users: none (they have `nologin` shells).
const NO_HOME: &str = "/nonexistent";
/// The most output kept of the end-reason file the browser program writes.
const END_REASON_CAP: usize = 32;
/// The most entries one removal of a folder tree deletes; the rest waits for
/// the next retry (status calls and the sweep). Bounds the time of one pass.
const MAX_REMOVE_ENTRIES: usize = 200_000;
/// The most names one folder listing holds in the walks of the session
/// folders (removal, the sweep); a longer folder is read again after the
/// first names are gone. The measuring walk reads folders as streams.
#[cfg(not(test))]
const MAX_NAMES: usize = 65_536;
/// Small in tests, so a few files cross it.
#[cfg(test)]
const MAX_NAMES: usize = 8;
/// The time the first leftover of a status call may take on top of its entry
/// budget.
const FIRST_LEFTOVER_TIME: Duration = Duration::from_secs(10);
/// The most folders a removal or a measurement holds open at once. A deeper
/// tree is walked in several passes (the oldest descriptors are let go).
const MAX_OPEN_DIRS: usize = 64;
/// The most entries one measurement of a tree counts. A bigger tree reports
/// what it counted and `truncated`: RAST ends the session (a profile or a
/// downloads folder of that many files is not a browser's).
const MAX_MEASURE_ENTRIES: usize = 400_000;
/// A session's folders are measured at most this often; `status` answers
/// from the last measurement in between.
const USAGE_TTL: Duration = Duration::from_secs(60);
/// The limits RAST ends a session at (service.rs uses these), and the helper
/// refuses a start at: an account whose profile is over [`PROFILE_LIMIT`], or
/// a data file system with less free than [`free_space_low`] allows, would
/// only start and be ended again.
pub const PROFILE_LIMIT: u64 = 8 << 30;
pub const FREE_FLOOR_BYTES: u64 = 2 << 30;
pub const FREE_FLOOR_PERCENT: u64 = 2;

/// Whether a file system with `free` of `total` bytes has less free than a
/// session may be left with: [`FREE_FLOOR_BYTES`] or [`FREE_FLOOR_PERCENT`]
/// of its size, whichever is more.
pub fn free_space_low(free: u64, total: u64) -> bool {
    free < FREE_FLOOR_BYTES.max(total / 100 * FREE_FLOOR_PERCENT)
}
/// A new browser user needs at least this many free system uids in
/// `SYS_UID_MIN..=SYS_UID_MAX` of `/etc/login.defs`.
pub const MIN_FREE_SYSTEM_UIDS: u32 = 100;
/// `SYS_UID_MIN` and `SYS_UID_MAX` when `login.defs` does not say.
const DEFAULT_SYS_UIDS: (u32, u32) = (100, 999);
/// The most of `/etc/passwd` and `/etc/login.defs` read.
const ACCOUNT_FILE_CAP: u64 = 4 << 20;
/// The most of a profile's owner marker read.
const MARKER_CAP: u64 = 64;
/// The owner marker beside a profile: the account's creation stamp.
pub const PROFILE_MARKER: &str = "profile.owner";
/// The temporary file `profile.owner` is written to before it is renamed.
const PROFILE_MARKER_TMP: &str = "profile.owner.tmp";
/// The attribute that holds a profile's token. Only CAP_SYS_ADMIN reads or
/// sets `trusted.*`, so neither the browser user nor the package can touch
/// it; `cp -a` and `rsync -aX` as root keep it.
pub const OWNER_XATTR: &str = "trusted.rast.owner";
/// Quick programs (`ip`, `nft`, `systemctl show`) get this long.
const QUERY_WAIT: Duration = Duration::from_secs(10);
/// The longest `/proc/meminfo` read.
const MEMINFO_CAP: u64 = 64 * 1024;

/// How long each wait of a start lasts (§18.3, steps 8 to 10).
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// The tap's addresses inside the namespace.
    pub uplink: Duration,
    /// `cdp/cdp.sock`.
    pub cdp: Duration,
    /// `stream/stream.sock`.
    pub stream: Duration,
    /// Between two looks.
    pub poll: Duration,
    /// `systemd-run` and `ip` of a start.
    pub run: Duration,
    /// `systemctl stop` of one unit.
    pub stop: Duration,
    /// The whole of a start. Past it the start is undone and refused with
    /// `timeout`; it ends before the client's own wait (100 s) does.
    pub deadline: Duration,
    /// The slow work of one `status` call (folder retries, measuring): past
    /// it the call answers with what it has, the measuring goes on in the
    /// background and its numbers are marked `usageStale` until it is done.
    pub status_work: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            uplink: Duration::from_secs(5),
            cdp: Duration::from_secs(20),
            stream: Duration::from_secs(10),
            poll: Duration::from_millis(100),
            run: Duration::from_secs(30),
            stop: Duration::from_secs(20),
            deadline: Duration::from_secs(80),
            status_work: Duration::from_secs(3),
        }
    }
}

// ------------------------------------------------------------------ names

/// One of a session's three units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Net,
    Browser,
    Stream,
}

impl Role {
    /// Start order; a stop goes the other way.
    pub const ALL: [Role; 3] = [Role::Net, Role::Browser, Role::Stream];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Net => "net",
            Self::Browser => "browser",
            Self::Stream => "stream",
        }
    }
}

/// `rast-session-<s>-<role>`: the name `systemd-run --unit=` takes.
pub fn unit_stem(session: &str, role: Role) -> String {
    format!("rast-session-{session}-{}", role.as_str())
}

/// `rast-session-<s>-<role>.service`.
pub fn unit_name(session: &str, role: Role) -> String {
    format!("{}.service", unit_stem(session, role))
}

/// `rast-<s>`: the session's network namespace.
pub fn netns_name(session: &str) -> String {
    format!("rast-{session}")
}

/// The session and role in the name of a session unit; `None` for anything
/// that is not exactly one.
pub fn parse_unit(name: &str) -> Option<(String, Role)> {
    let rest = name
        .strip_prefix("rast-session-")?
        .strip_suffix(".service")?;
    let (session, role) = rest.split_once('-')?;
    let role = Role::ALL.into_iter().find(|r| r.as_str() == role)?;
    super::SessionId::new(session).ok()?;
    Some((session.to_string(), role))
}

/// A user's name when the plain one is too long for 31 characters:
/// `rast-ses-` and 12 hex characters of SHA-256 over app, role and id.
fn hashed_user(app: &str, role: &str, id: &str) -> String {
    let digest = Sha256::digest(format!("{app}\0{role}\0{id}").as_bytes());
    format!("rast-ses-{}", &hex::encode(digest)[..12])
}

fn fit(plain: String, app: &str, role: &str, id: &str) -> String {
    if plain.len() <= 31 {
        plain
    } else {
        hashed_user(app, role, id)
    }
}

/// The browser user of an account: `rast-ses-<app>-u<id>`.
pub fn browser_user_name(app: &str, account: u32) -> String {
    fit(
        format!("rast-ses-{app}-u{account}"),
        app,
        "browser",
        &account.to_string(),
    )
}

/// The stream user of a slot: `rast-ses-<app>-s<n>`.
pub fn stream_user_name(app: &str, slot: u32) -> String {
    fit(
        format!("rast-ses-{app}-s{slot}"),
        app,
        "stream",
        &slot.to_string(),
    )
}

/// The net user of a slot, that the slot's pasta runs as:
/// `rast-ses-<app>-n<n>`. One per slot, so the kernel keeps one session's
/// pasta out of another session's holder, pasta and namespace.
pub fn net_user_name(app: &str, slot: u32) -> String {
    fit(
        format!("rast-ses-{app}-n{slot}"),
        app,
        "net",
        &slot.to_string(),
    )
}

/// The marker comment that carries the whole identity of a browser user: the
/// app, the account and the account's creation stamp (milliseconds), so a
/// user left from a deleted account never serves a new one with the same id.
pub fn browser_comment(app: &str, account: u32, stamp: u64) -> String {
    format!("RAST {app} browser of account {account} created {stamp}")
}

/// The marker comment of a stream slot's user.
pub fn stream_comment(app: &str, slot: u32) -> String {
    format!("RAST {app} stream slot {slot}")
}

/// The marker comment of a slot's net user.
pub fn net_comment(app: &str, slot: u32) -> String {
    format!("RAST {app} session network slot {slot}")
}

// ----------------------------------------------------------- unit argvs

/// `systemd-run`'s fixed start: quiet, collected when it ends, one name.
fn run_head(session: &str, role: Role) -> Vec<String> {
    vec![
        SYSTEMD_RUN.into(),
        "--quiet".into(),
        "--collect".into(),
        format!("--unit={}", unit_stem(session, role)),
        // No `%` or `$` of a path or a value is expanded by systemd-run.
        "--expand-environment=no".into(),
    ]
}

fn with_properties(mut argv: Vec<String>, properties: Vec<String>) -> Vec<String> {
    for property in properties {
        argv.push("-p".into());
        argv.push(property);
    }
    argv
}

/// The system calls the net unit denies pasta. `fanotify_init` and
/// `fanotify_mark` are in `@privileged`, which pasta needs: with
/// `CAP_SYS_ADMIN` fanotify would hand it descriptors of the host's files
/// past their permission checks, so they are named one by one.
const NET_SYSCALLS_DENIED: &str = "SystemCallFilter=~@clock @cpu-emulation @debug @keyring \
     @module @obsolete @raw-io @reboot @swap bpf fanotify_init fanotify_mark io_uring_enter \
     io_uring_register io_uring_setup open_by_handle_at pidfd_open process_vm_readv \
     process_vm_writev userfaultfd";

/// What a session's net unit runs.
#[derive(Debug)]
pub struct NetUnit<'a> {
    pub app: &'a str,
    pub session: &'a str,
    /// The slot's net user ([`net_user_name`]); its group has the same name.
    pub user: &'a str,
    /// `IPAddressDeny=` of the browser and net units ([`netrules::ip_address_deny`]).
    pub deny: &'a str,
    /// pasta's arguments ([`netrules::pasta_args`]).
    pub pasta: &'a [String],
}

/// The net unit of §18.7: pasta as the slot's net user from the start, with
/// ambient `CAP_SYS_ADMIN` (to join the holder's netns, which belongs to the
/// host's user namespace) and `CAP_NET_ADMIN` (to make the tap). Once set up,
/// pasta keeps only `CAP_SYS_ADMIN`: it drops `CAP_NET_ADMIN` from its
/// permitted set and cannot get it back (`NoNewPrivileges`, no file
/// capabilities, no ambient set left), so the netns' nftables rules stay out
/// of its reach. `RestrictNamespaces`, `SystemCallFilter` and `ProtectProc`
/// limit what that `CAP_SYS_ADMIN` reaches, whatever pasta's own seccomp
/// filter and sandbox are.
pub fn net_unit_argv(unit: &NetUnit<'_>) -> Vec<String> {
    let (app, session) = (unit.app, unit.session);
    let properties = vec![
        format!("Description=RAST session {session} network"),
        format!("BindsTo={}", apps::unit_name(app)),
        format!("After={}", apps::unit_name(app)),
        "Type=exec".into(),
        "KillMode=control-group".into(),
        "TimeoutStopSec=5".into(),
        "Restart=no".into(),
        format!("User={}", unit.user),
        format!("Group={}", unit.user),
        "AmbientCapabilities=CAP_SYS_ADMIN CAP_NET_ADMIN".into(),
        "CapabilityBoundingSet=CAP_SYS_ADMIN CAP_NET_ADMIN".into(),
        "NoNewPrivileges=yes".into(),
        "ProtectSystem=strict".into(),
        "ProtectHome=yes".into(),
        "PrivateTmp=yes".into(),
        "DevicePolicy=closed".into(),
        "DeviceAllow=/dev/net/tun rw".into(),
        "ProtectKernelModules=yes".into(),
        "ProtectKernelLogs=yes".into(),
        "ProtectControlGroups=yes".into(),
        "ProtectProc=invisible".into(),
        "ProtectHostname=yes".into(),
        // pasta unshares these three for its own sandbox and setns()es net.
        "RestrictNamespaces=net mnt ipc uts".into(),
        "LockPersonality=yes".into(),
        "RestrictRealtime=yes".into(),
        "RestrictSUIDSGID=yes".into(),
        "SystemCallArchitectures=native".into(),
        // pasta needs @privileged (capset, setgroups, setuid, pivot_root)
        // and @mount for its own sandbox; the rest of what CAP_SYS_ADMIN
        // could reach is denied.
        NET_SYSCALLS_DENIED.into(),
        "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK".into(),
        format!("IPAddressDeny={}", unit.deny),
        "MemoryMax=256M".into(),
        "TasksMax=16".into(),
        "CPUWeight=50".into(),
        "LimitCORE=0".into(),
        "StandardOutput=null".into(),
        "StandardError=journal".into(),
    ];
    let mut argv = with_properties(run_head(session, Role::Net), properties);
    argv.push("--".into());
    argv.push(netrules::PASTA_PATH.into());
    argv.extend(unit.pasta.iter().cloned());
    argv
}

/// Where the paths of one session are.
#[derive(Debug, Clone)]
pub struct Paths {
    /// `/run/rast-sessions/<app>/<session>`.
    pub rs: PathBuf,
    /// `<data_dir>/apps/<app>/sessions/<session>`.
    pub ds: PathBuf,
    /// `<data_dir>/apps/<app>/data/accounts/<id>/profile`.
    pub profile: PathBuf,
}

/// What a session's browser unit runs.
#[derive(Debug)]
pub struct BrowserUnit<'a> {
    pub app: &'a str,
    pub session: &'a str,
    pub user: &'a str,
    pub paths: &'a Paths,
    pub deny: &'a str,
    pub browser: &'a Browser,
    pub timezone: &'a str,
    pub data_dir: &'a Path,
    pub storage_dir: &'a Path,
    /// RAST's own program, `<it> session browser`.
    pub rast: &'a Path,
    /// What administrators chose for the app ([`crate::resources`]).
    pub limits: crate::resources::Limits,
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

/// The folders no session unit sees: RAST's data and storage and the known
/// secret folders of a server.
fn inaccessible(data_dir: &Path, storage_dir: &Path, more: &str) -> String {
    format!(
        "InaccessiblePaths=-{} -{} -/etc/rast -/etc/cloudflared -/etc/ssh -/etc/netplan -/etc/NetworkManager -/etc/wireguard{more}",
        shown(data_dir),
        shown(storage_dir)
    )
}

/// What only the browser unit loses on top of [`inaccessible`]: the paths a
/// file dialog or a download handler could lead to something that runs or
/// reconfigures the host (the dialogs list the unit's file system, §18.8).
const BROWSER_INACCESSIBLE: &str = " -/boot -/etc/systemd -/etc/cron.d -/etc/crontab -/etc/sudoers.d -/etc/ssl/private -/usr/bin/xdg-open -/usr/bin/sudo -/usr/bin/pkexec";

const ALLOW_LISTED_RUN: &str =
    "TemporaryFileSystem=/run:mode=0755 /var:mode=0755 /srv /mnt /media /opt:mode=0755";

/// `/dev/shm` of the browser and stream units: its own, small tmpfs (a
/// `PrivateDevices=` unit still shares the host's).
const PRIVATE_SHM: &str = "TemporaryFileSystem=/dev/shm:mode=1777,size=512M";

/// The browser unit of §18.7: RAST's own program as the account's browser
/// user, in the session's network namespace.
pub fn browser_unit_argv(unit: &BrowserUnit<'_>) -> Vec<String> {
    let (app, session) = (unit.app, unit.session);
    let rs = &unit.paths.rs;
    let ds = &unit.paths.ds;
    let config = |name: &str| shown(&rs.join("config").join(name));
    let cand = unit.browser.candidate;
    let mut fonts = String::from("BindReadOnlyPaths=");
    if let Some(folder) = unit.browser.opt_folder() {
        fonts.push_str(folder);
        fonts.push(' ');
    }
    fonts.push_str("-/var/cache/fontconfig");
    let mut properties = vec![
        format!("Description=RAST browser session {session}"),
        format!("BindsTo={}", unit_name(session, Role::Net)),
        format!("After={}", unit_name(session, Role::Net)),
        format!("BindsTo={}", apps::unit_name(app)),
        format!("After={}", apps::unit_name(app)),
        "Type=exec".into(),
        "KillMode=control-group".into(),
        "TimeoutStopSec=10".into(),
        "Restart=no".into(),
        format!("User={}", unit.user),
        format!("Group={}", unit.user),
        format!("NetworkNamespacePath={}/{}", NETNS_DIR, netns_name(session)),
        "NoNewPrivileges=yes".into(),
        "CapabilityBoundingSet=".into(),
        "AmbientCapabilities=".into(),
        "ProtectSystem=strict".into(),
        "ProtectHome=tmpfs".into(),
        "PrivateTmp=yes".into(),
        "PrivateDevices=yes".into(),
        "PrivateIPC=yes".into(),
        "ProtectProc=invisible".into(),
        "ProtectKernelTunables=yes".into(),
        "ProtectKernelModules=yes".into(),
        "ProtectKernelLogs=yes".into(),
        "ProtectControlGroups=yes".into(),
        "ProtectHostname=yes".into(),
        "LockPersonality=yes".into(),
        "RestrictRealtime=yes".into(),
        "RestrictSUIDSGID=yes".into(),
        "SystemCallArchitectures=native".into(),
        "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK".into(),
        format!("IPAddressDeny={}", unit.deny),
        ALLOW_LISTED_RUN.into(),
        PRIVATE_SHM.into(),
        format!("TemporaryFileSystem={}:ro", cand.etc_folder),
        fonts,
        format!(
            "BindReadOnlyPaths={}:{}",
            config("policy"),
            cand.policy_dir
        ),
        format!(
            "BindReadOnlyPaths={}:/etc/resolv.conf {}:/etc/hosts",
            config("resolv.conf"),
            config("hosts")
        ),
        format!(
            "BindReadOnlyPaths={}:/run/session/session.json",
            config("session.json")
        ),
        format!(
            "BindPaths={}:/tmp/.X11-unix {}:/run/session/audio {}:/run/session/cdp {}:/run/session/private",
            shown(&rs.join("x11")),
            shown(&rs.join("audio")),
            shown(&rs.join("cdp")),
            shown(&rs.join("private"))
        ),
        format!(
            "BindPaths={}:/run/session/profile {}:/run/session/downloads {}:/run/session/cache",
            shown(&unit.paths.profile),
            shown(&ds.join("downloads")),
            shown(&ds.join("cache"))
        ),
        format!(
            "BindReadOnlyPaths={}:/run/session/uploads",
            shown(&ds.join("uploads"))
        ),
        // Nothing a download or an upload holds runs (the profile and
        // /dev/shm stay as they are, §18.14).
        "NoExecPaths=/run/session/downloads /run/session/uploads /run/session/cache".into(),
        inaccessible(unit.data_dir, unit.storage_dir, BROWSER_INACCESSIBLE),
        "UMask=0027".into(),
        "LimitCORE=0".into(),
        "CPUWeight=50".into(),
        format!(
            "Environment=HOME={}/home LANG=C.UTF-8 TZ={} XDG_RUNTIME_DIR=/run/session/private",
            chrome::PROFILE_DIR,
            unit.timezone
        ),
        "StandardOutput=null".into(),
        "StandardError=journal".into(),
    ];
    // Memory and cores as administrators chose them (Control Panel → Apps),
    // none by default, like a program on a desktop computer.
    properties.extend(crate::resources::systemd_properties(unit.limits));
    let mut argv = with_properties(run_head(session, Role::Browser), properties);
    argv.push("--".into());
    argv.push(shown(unit.rast));
    argv.push("session".into());
    argv.push("browser".into());
    argv
}

/// What a session's stream unit runs.
#[derive(Debug)]
pub struct StreamUnit<'a> {
    pub app: &'a str,
    pub session: &'a str,
    pub user: &'a str,
    /// The group a GPU's nodes need (`render`), none for software.
    pub gpu_group: Option<&'a str>,
    /// The leased device nodes, each found by the helper.
    pub nodes: &'a [String],
    pub paths: &'a Paths,
    /// `IPAddressDeny=` of the stream unit ([`stream_deny`]).
    pub deny: &'a str,
    /// The package's version folder, bound at `/run/session/package`.
    pub version_dir: &'a Path,
    /// The stream program, relative to the version folder.
    pub program: &'a str,
    /// The host's `env`, which starts the program: `systemd-run` looks for
    /// the command on the host before it makes the unit, and the program
    /// exists only inside it, at `/run/session/package`.
    pub env: &'a str,
    /// RAST's NVIDIA library folder, when the lease uses it.
    pub nvidia_dir: Option<&'a str>,
    /// The system's GStreamer plugin folder, when the helper found it.
    pub plugin_dir: Option<&'a str>,
    pub data_dir: &'a Path,
    pub storage_dir: &'a Path,
    /// What administrators chose for the app ([`crate::resources`]).
    pub limits: crate::resources::Limits,
}

/// The stream unit of §18.7: the package's own stream program, in the host's
/// network namespace, with the leased nodes only.
pub fn stream_unit_argv(unit: &StreamUnit<'_>) -> Vec<String> {
    let (app, session) = (unit.app, unit.session);
    let _ = app;
    let rs = &unit.paths.rs;
    let mut properties = vec![
        format!("Description=RAST stream of session {session}"),
        format!("BindsTo={}", unit_name(session, Role::Browser)),
        format!("After={}", unit_name(session, Role::Browser)),
        "Type=exec".into(),
        "KillMode=control-group".into(),
        "TimeoutStopSec=5".into(),
        "Restart=no".into(),
        format!("User={}", unit.user),
        format!("Group={}", unit.user),
    ];
    if let Some(group) = unit.gpu_group {
        properties.push(format!("SupplementaryGroups={group}"));
    }
    properties.extend(
        [
            "NoNewPrivileges=yes",
            "CapabilityBoundingSet=",
            "AmbientCapabilities=",
            "ProtectSystem=strict",
            "ProtectHome=tmpfs",
            "PrivateTmp=yes",
            "PrivateIPC=yes",
            "PrivateDevices=yes",
        ]
        .map(String::from),
    );
    for node in unit.nodes {
        properties.push(format!("BindPaths={node}"));
        properties.push(format!("DeviceAllow={node} rw"));
    }
    properties.extend(
        [
            "ProtectProc=invisible",
            "ProtectKernelTunables=yes",
            "ProtectKernelModules=yes",
            "ProtectKernelLogs=yes",
            "ProtectControlGroups=yes",
            "ProtectHostname=yes",
            "ProtectClock=yes",
            "RestrictNamespaces=yes",
            "LockPersonality=yes",
            "RestrictRealtime=yes",
            "RestrictSUIDSGID=yes",
            "SystemCallArchitectures=native",
            "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK",
        ]
        .map(String::from),
    );
    properties.push(format!("IPAddressDeny={}", unit.deny));
    // One rule per assignment: systemd-run refuses two in one value.
    properties.push("SocketBindDeny=ipv4:tcp".into());
    properties.push("SocketBindDeny=ipv6:tcp".into());
    properties.push(ALLOW_LISTED_RUN.into());
    properties.push(PRIVATE_SHM.into());
    properties.push(format!(
        "BindReadOnlyPaths={}:/run/session/session.json {}:/run/session/x11 {}:/run/session/audio",
        shown(&rs.join("config").join("session.json")),
        shown(&rs.join("x11")),
        shown(&rs.join("audio"))
    ));
    properties.push(format!(
        "BindPaths={}:/run/session/stream",
        shown(&rs.join("stream"))
    ));
    properties.push(format!(
        "BindReadOnlyPaths={}:/run/session/package",
        shown(unit.version_dir)
    ));
    if let Some(dir) = unit.nvidia_dir {
        properties.push(format!("BindReadOnlyPaths={dir}"));
    }
    properties.push(inaccessible(unit.data_dir, unit.storage_dir, ""));
    properties.extend(["UMask=0007", "LimitCORE=0", "CPUWeight=100"].map(String::from));
    let mut gst = String::from("Environment=");
    if let Some(dir) = unit.plugin_dir {
        gst.push_str(&format!("GST_PLUGIN_SYSTEM_PATH_1_0={dir} "));
    }
    gst.push_str("GST_PLUGIN_PATH_1_0= GST_REGISTRY_1_0=/tmp/gst-registry.bin");
    properties.push(gst);
    if let Some(dir) = unit.nvidia_dir {
        properties.push(format!("Environment=LD_LIBRARY_PATH={dir}"));
    }
    properties.push("StandardOutput=null".into());
    properties.push("StandardError=journal".into());
    // Its lines carry this name, not `env`'s.
    properties.push("SyslogIdentifier=rast-session-stream".into());
    properties.extend(crate::resources::systemd_properties(unit.limits));
    let mut argv = with_properties(run_head(session, Role::Stream), properties);
    argv.push("--".into());
    argv.push(unit.env.to_string());
    argv.push(format!("/run/session/package/{}", unit.program));
    argv
}

/// What systemd's `localhost`, `link-local` and `multicast` stand for in
/// `IPAddressDeny=`, as prefixes: `systemd-run -p` and `systemctl
/// set-property` take one of those names only as the whole value, never in
/// a list with prefixes ("Failed to parse IP address prefix").
pub const STREAM_DENY_FIXED: [&str; 6] = [
    "127.0.0.0/8",
    "::1/128",
    "169.254.0.0/16",
    "fe80::/64",
    "224.0.0.0/4",
    "ff00::/8",
];

/// `IPAddressDeny=` of the stream unit: loopback, link-local and multicast
/// ([`STREAM_DENY_FIXED`]), and each of the host's own addresses alone
/// (`/32` or `/128`), so clients on the server's own network stay reachable
/// (§18.7, decided 2026-12-07).
pub fn stream_deny(hosts: &BTreeSet<IpAddr>) -> String {
    let mut parts: Vec<String> = STREAM_DENY_FIXED.iter().map(|p| p.to_string()).collect();
    parts.extend(hosts.iter().map(|ip| match ip {
        IpAddr::V4(_) => format!("{ip}/32"),
        IpAddr::V6(_) => format!("{ip}/128"),
    }));
    parts.join(" ")
}

fn host_set(host: &[HostAddress]) -> BTreeSet<IpAddr> {
    host.iter().map(|h| h.addr).collect()
}

// -------------------------------------------------------------- the seams

/// A process that keeps a network namespace alive until the uplink is up.
/// It runs as the slot's net user and group, the ones its pasta runs as:
/// pasta opens the netns through the holder's `/proc/<pid>/ns/net`, which
/// the kernel's ptrace check grants to a process of the same uid and gid
/// (and to root). Each slot has its own net user, so no other session's
/// pasta passes that check. Dropping it ends the process.
pub trait Holder {
    fn pid(&self) -> u32;
}

/// Starts the namespace's holder. Tests answer with a stand-in.
pub trait Netns: Send + Sync {
    /// A holder inside the namespace `/run/netns/<name>`, running as
    /// `uid`:`gid` with no supplementary groups.
    fn hold(&self, name: &str, uid: u32, gid: u32) -> io::Result<Box<dyn Holder>>;
}

/// This machine: `cat` started inside the namespace, waiting on a pipe.
pub struct SystemNetns;

struct CatHolder {
    child: Child,
}

impl Holder for CatHolder {
    fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for CatHolder {
    fn drop(&mut self) {
        // Closing its stdin ends `cat`; kill covers a stuck one.
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Netns for SystemNetns {
    fn hold(&self, name: &str, uid: u32, gid: u32) -> io::Result<Box<dyn Holder>> {
        if uid == 0 || gid == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the holder runs as the slot's net user, never as root",
            ));
        }
        let path = Path::new(NETNS_DIR).join(name);
        let file = fs::File::open(&path)?;
        let fd = file.as_raw_fd();
        let mut command = Command::new("/usr/bin/cat");
        command
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        // SAFETY: between fork and exec the child only makes plain system
        // calls (`setns`, `close_range` or `fcntl`, `getrlimit`, `setgroups`,
        // `setgid`, `setuid`), the sequence std itself runs for
        // `Command::uid`/`gid`, in a child with one thread; `file` outlives
        // the spawn.
        unsafe {
            command.pre_exec(move || {
                if libc::setns(fd, libc::CLONE_NEWNET) < 0 {
                    return Err(io::Error::last_os_error());
                }
                // Another thread may have opened a descriptor without
                // CLOEXEC yet (a terminal's pty, say): none reaches the
                // holder, which another uid can read through /proc.
                cloexec_from(3)?;
                if libc::setgroups(0, std::ptr::null()) < 0
                    || libc::setgid(gid) < 0
                    || libc::setuid(uid) < 0
                {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        drop(file);
        Ok(Box::new(CatHolder { child }))
    }
}

/// Marks every descriptor from `first` on close-on-exec, in a forked child:
/// one `close_range` call, or `fcntl` over every possible descriptor on a
/// kernel older than 5.11.
fn cloexec_from(first: libc::c_int) -> io::Result<()> {
    // SAFETY: plain system calls on descriptor numbers; a number that is not
    // open answers EBADF and is skipped.
    unsafe {
        if libc::syscall(
            libc::SYS_close_range,
            first as libc::c_uint,
            libc::c_uint::MAX,
            libc::CLOSE_RANGE_CLOEXEC,
        ) == 0
        {
            return Ok(());
        }
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) < 0 {
            return Err(io::Error::last_os_error());
        }
        let last = libc::c_int::try_from(limit.rlim_cur.min(1 << 20)).unwrap_or(1 << 20);
        for fd in first..last {
            let flags = libc::fcntl(fd, libc::F_GETFD);
            if flags >= 0
                && flags & libc::FD_CLOEXEC == 0
                && libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0
            {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

/// Runs a package-manager query and answers its output.
pub type VersionRunner = Box<dyn Fn(&[String]) -> Option<String> + Send + Sync>;

/// What a session's start or stop needs to know about the machine.
pub struct SessionSettings {
    pub data_dir: PathBuf,
    pub storage_dir: PathBuf,
    /// `/run/rast-sessions`.
    pub run_dir: PathBuf,
    /// `/run/netns`.
    pub netns_dir: PathBuf,
    /// `/` in production: the root of the reads of sysfs, `/proc`, zoneinfo,
    /// the tools and the browser. A fixture tree in tests.
    pub root: PathBuf,
    pub rules: Rules,
    /// RAST's service account: it may own the package's version folder.
    pub rast_uid: u32,
    /// The owner the tools and the browser must have (root).
    pub trusted_uid: u32,
    /// RAST's data folder with the owner of its NVIDIA folder, when the
    /// libraries there may be used.
    pub nvidia: Option<DataDir>,
    /// How device nodes are checked.
    pub dev: DevCheck,
    /// RAST's own program (`session browser`), checked at each start.
    pub own: Box<dyn Fn() -> Result<PathBuf, String> + Send + Sync>,
    /// Runs a package-manager query for the browser's version.
    pub version_runner: VersionRunner,
    pub timing: Timing,
    /// `MemAvailable` a start needs.
    pub min_available: u64,
    /// The extended attribute that proves a profile folder
    /// ([`OWNER_XATTR`]); another one in tests.
    pub owner_xattr: &'static str,
}

// ----------------------------------------------------------------- state

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Running,
}

#[derive(Debug, Clone)]
struct Record {
    app: String,
    user: u32,
    slot: u32,
    phase: Phase,
    started_at: i64,
    /// The sets in the session's namespace and the browser and net units.
    sets: Option<DenySets>,
    /// The host's addresses the stream unit denies alone.
    hosts: BTreeSet<IpAddr>,
    /// The last measurement of the session's folders, and whether one runs.
    measure: Arc<Mutex<Measure>>,
}

/// What `profile.owner` holds: `STAMP`, `STAMP TOKEN` or `STAMP ino:N`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Marker {
    stamp: String,
    /// What proves the profile folder; `None` for a marker an interrupted
    /// start left (the stamp only).
    proof: Option<Proof>,
}

/// What ties a marker to one profile folder.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Proof {
    /// 128 random bits as 32 lower-case hex characters, also in the folder's
    /// `trusted.rast.owner` attribute: they move with the folder (a restore
    /// or a copy with attributes keeps them; a device number would not).
    Token(String),
    /// Where the file system keeps no such attribute: the folder's inode.
    Inode(u64),
}

impl Proof {
    fn text(&self) -> String {
        match self {
            Self::Token(token) => token.clone(),
            Self::Inode(ino) => format!("ino:{ino}"),
        }
    }

    fn parse(word: &str) -> Option<Self> {
        if let Some(n) = word.strip_prefix("ino:") {
            return (!n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
                .then(|| n.parse().ok().map(Self::Inode))
                .flatten();
        }
        (word.len() == 32 && word.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .then(|| Self::Token(word.to_string()))
    }
}

#[derive(Debug, Default)]
struct Measure {
    last: Option<Usage>,
    running: bool,
}

/// What a session's downloads and its account's profile take on disk.
#[derive(Debug, Clone, Copy)]
struct Usage {
    at: Instant,
    downloads: u64,
    profile: u64,
    /// A tree was bigger than the walk goes (entries or depth): the numbers
    /// are what was counted.
    truncated: bool,
}

#[derive(Debug, Default)]
struct State {
    records: BTreeMap<String, Record>,
    /// Sessions that are gone but whose folders would not be removed: `(app,
    /// session)`. The status and the sweep try again.
    leftovers: BTreeSet<(String, String)>,
    /// The starts that are running, by session: a stop of such a session
    /// sets its flag instead of tearing down, and the start undoes itself.
    flights: BTreeMap<String, Arc<AtomicBool>>,
    /// The leftover the last retry ended on: the next one starts after it.
    retry_after: Option<(String, String)>,
}

/// A start in the table of running starts; it leaves again when the start
/// returns.
struct Flight<'a> {
    sessions: &'a Sessions,
    id: String,
    cancel: Arc<AtomicBool>,
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        let mut state = self.sessions.lock();
        if state
            .flights
            .get(&self.id)
            .is_some_and(|c| Arc::ptr_eq(c, &self.cancel))
        {
            state.flights.remove(&self.id);
        }
    }
}

/// The time a start has left (`Timing::deadline`), and whether a stop asked
/// it to end.
struct Clock {
    end: Instant,
    cancel: Arc<AtomicBool>,
}

impl Clock {
    fn new(total: Duration, cancel: Arc<AtomicBool>) -> Self {
        Self {
            end: Instant::now() + total,
            cancel,
        }
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    /// Nothing is left of a start that a stop cancelled.
    fn left(&self) -> Duration {
        if self.cancelled() {
            return Duration::ZERO;
        }
        self.end.saturating_duration_since(Instant::now())
    }

    /// `wait`, or what is left of the start when that is less.
    fn cap(&self, wait: Duration) -> Duration {
        wait.min(self.left())
    }

    fn expired(&self) -> bool {
        self.left().is_zero()
    }

    fn check(&self) -> Result<(), Refusal> {
        if self.cancelled() {
            Err(cancelled())
        } else if self.expired() {
            Err(timed_out())
        } else {
            Ok(())
        }
    }
}

fn cancelled() -> Refusal {
    refusal("cancelled", "a stop ended the start, which was undone")
}

fn timed_out() -> Refusal {
    refusal("timeout", "the start took too long and was undone")
}

/// A slot in the table while a start runs; it leaves the table again unless
/// the start finished.
struct Reservation<'a> {
    sessions: &'a Sessions,
    id: String,
    done: bool,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.done {
            self.sessions.lock().records.remove(&self.id);
        }
    }
}

/// What a start has made so far, undone in reverse when a later step fails.
#[derive(Debug, Default)]
struct Made {
    runtime: bool,
    disk: bool,
    netns: bool,
    units: Vec<Role>,
}

/// The tools and the browser a start needs, as found.
struct Ready {
    browser: Browser,
    ip: String,
    nft: String,
    env: String,
    pulse: bool,
}

/// What `start` carries, checked.
struct StartArgs<'a> {
    app: &'a str,
    package: &'a super::PackageId,
    version: &'a super::VersionText,
    session: &'a str,
    user: u32,
    /// The account's creation stamp (milliseconds).
    stamp: u64,
    width: u32,
    height: u32,
    scale: chrome::Scale,
    audio: bool,
    locale: &'a str,
    timezone: &'a str,
    stream: &'a super::Executable,
    encoder: &'a SessionEncoder,
    limits: crate::resources::Limits,
}

/// The devices of the lease, found in the helper's own read.
struct Leased {
    nodes: Vec<String>,
    gpu_group: Option<&'static str>,
    nvidia_dir: Option<String>,
    plugin_dir: Option<String>,
}

#[cfg(test)]
type RaceHook = Box<dyn Fn(&Path) + Send + Sync>;
#[cfg(test)]
type StepHook = Box<dyn Fn(&Sessions, &str) + Send + Sync>;

/// The session side of a helper: users, folders, namespace and units, from
/// its own settings.
pub struct Sessions {
    host: Box<dyn Host>,
    netns: Box<dyn Netns>,
    settings: SessionSettings,
    /// Whoever owns the files this helper makes (root; a test's user).
    euid: u32,
    egid: u32,
    /// Users are shared state: one creation at a time.
    users: Mutex<()>,
    state: Mutex<State>,
    /// The last browser discovery, for the status that RAST asks for every
    /// ten seconds (the package manager's queries are not free). A start
    /// always looks again.
    browser: Mutex<Option<(Instant, Result<Browser, chrome::DiscoverError>)>>,
    /// Runs between a profile's `fstatat` and its `mkdirat` (tests make the
    /// folder appear there).
    #[cfg(test)]
    profile_race: Mutex<Option<RaceHook>>,
    #[cfg(test)]
    step_hook: Mutex<Option<StepHook>>,
    /// Test: the data file system's `(free, total)` and the profile limit.
    #[cfg(test)]
    disk_override: Mutex<Option<(u64, u64)>>,
    #[cfg(test)]
    profile_limit_override: Mutex<Option<u64>>,
}

/// How long a status trusts the last browser discovery.
const BROWSER_TTL: Duration = Duration::from_secs(30);

fn refusal(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal::new(code, message)
}

fn net_refusal(error: NetRulesError) -> Refusal {
    Refusal::new(error.code(), error.to_string())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// The program with the owner and mode of a trusted tool: a regular file
/// (links resolved) owned by `uid`, writable by nobody else, executable.
fn trusted_tool(root: &Path, candidates: &[&str], uid: u32) -> Option<String> {
    candidates.iter().find_map(|candidate| {
        let meta = fs::metadata(root.join(candidate.trim_start_matches('/'))).ok()?;
        let ok = meta.is_file()
            && meta.uid() == uid
            && meta.mode() & 0o022 == 0
            && meta.mode() & 0o111 != 0;
        ok.then(|| candidate.to_string())
    })
}

const IP_PATHS: [&str; 4] = ["/usr/sbin/ip", "/usr/bin/ip", "/sbin/ip", "/bin/ip"];
const NFT_PATHS: [&str; 4] = ["/usr/sbin/nft", "/usr/bin/nft", "/sbin/nft", "/bin/nft"];
const XVFB_PATHS: [&str; 1] = ["/usr/bin/Xvfb"];
const PULSE_PATHS: [&str; 2] = ["/usr/bin/pulseaudio", "/usr/sbin/pulseaudio"];
/// What starts the stream program ([`StreamUnit::env`]).
const ENV_PATHS: [&str; 2] = ["/usr/bin/env", "/bin/env"];

impl Sessions {
    pub fn new(
        host: Box<dyn Host>,
        netns: Box<dyn Netns>,
        settings: SessionSettings,
    ) -> Result<Self, String> {
        for (what, path) in [
            ("data_dir", &settings.data_dir),
            ("storage_dir", &settings.storage_dir),
            ("the run folder", &settings.run_dir),
        ] {
            if !safe_path(path) {
                return Err(format!(
                    "{what} ({}) must be an absolute path of A-Za-z0-9._/+- for sessions",
                    path.display()
                ));
            }
        }
        Ok(Self {
            host,
            netns,
            settings,
            // SAFETY: geteuid and getegid never fail.
            euid: unsafe { libc::geteuid() },
            egid: unsafe { libc::getegid() },
            users: Mutex::new(()),
            state: Mutex::new(State::default()),
            browser: Mutex::new(None),
            #[cfg(test)]
            profile_race: Mutex::new(None),
            #[cfg(test)]
            step_hook: Mutex::new(None),
            #[cfg(test)]
            disk_override: Mutex::new(None),
            #[cfg(test)]
            profile_limit_override: Mutex::new(None),
        })
    }

    /// This machine: RAST's config for the folders, `RAST_TERMINAL_PEER_USER`
    /// for RAST's account.
    pub fn system() -> Result<Self, String> {
        let config = crate::config::Config::load(None).map_err(|e| e.to_string())?;
        let peer_name = std::env::var("RAST_TERMINAL_PEER_USER")
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| DEFAULT_PEER_USER.into());
        let peer = passwd_by_name(&peer_name).ok_or_else(|| {
            format!("account {peer_name} (RAST_TERMINAL_PEER_USER) does not exist")
        })?;
        Self::new(
            Box::new(SystemHost),
            Box::new(SystemNetns),
            SessionSettings {
                nvidia: Some(DataDir::production(config.data_dir.clone())),
                data_dir: config.data_dir,
                storage_dir: config.storage_dir,
                run_dir: PathBuf::from(RUN_DIR),
                netns_dir: PathBuf::from(NETNS_DIR),
                root: PathBuf::from("/"),
                rules: Rules {
                    uid_max: 1000,
                    not_uid: peer.uid,
                },
                rast_uid: peer.uid,
                trusted_uid: 0,
                dev: DevCheck::Real,
                own: Box::new(own_binary),
                version_runner: Box::new(chrome::system_runner),
                timing: Timing::default(),
                min_available: MIN_AVAILABLE,
                owner_xattr: OWNER_XATTR,
            },
        )
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Do one action; blocks (programs, folder work, waits).
    pub fn serve(&self, action: SessionAction) -> Result<Value, Refusal> {
        match action {
            SessionAction::Start {
                app,
                package,
                version,
                session,
                user,
                user_stamp,
                kind: _,
                width,
                height,
                scale,
                audio,
                locale,
                timezone,
                stream,
                encoder,
                limits,
            } => self.start(&StartArgs {
                app: app.as_str(),
                package: &package,
                version: &version,
                session: session.as_str(),
                user: user.get(),
                stamp: user_stamp.get(),
                width,
                height,
                scale: scale.get(),
                audio,
                locale: locale.as_str(),
                timezone: timezone.as_str(),
                stream: &stream,
                encoder: &encoder,
                limits,
            }),
            SessionAction::Stop { app, session } => self.stop(app.as_str(), session.as_str()),
            SessionAction::Status {} => self.status(),
        }
    }

    // ------------------------------------------------------- the machine

    fn exec(&self, argv: &[String], wait: Duration) -> apps::ExecOutput {
        self.host.exec(argv, wait)
    }

    fn query(&self, argv: &[&str]) -> apps::ExecOutput {
        let argv: Vec<String> = argv.iter().map(|s| s.to_string()).collect();
        self.exec(&argv, QUERY_WAIT)
    }

    /// `systemctl show --value` of one property.
    fn show(&self, unit: &str, property: &str) -> Option<String> {
        let out = self.query(&[
            SYSTEMCTL,
            "show",
            &format!("--property={property}"),
            "--value",
            unit,
        ]);
        out.ok().then(|| out.text().trim().to_string())
    }

    fn unit_loaded(&self, unit: &str) -> bool {
        self.show(unit, "LoadState")
            .is_some_and(|state| !matches!(state.as_str(), "" | "not-found"))
    }

    fn unit_dead(&self, unit: &str) -> bool {
        self.show(unit, "ActiveState")
            .is_some_and(|state| matches!(state.as_str(), "failed" | "inactive"))
    }

    /// `MemAvailable` in bytes from `<root>/proc/meminfo`.
    fn mem_available(&self) -> Option<u64> {
        let text = crate::hardware::detect::read_text(
            &self.settings.root.join("proc/meminfo"),
            MEMINFO_CAP,
        )?;
        text.lines().find_map(|line| {
            let kb = line.strip_prefix("MemAvailable:")?;
            let kb = kb.trim().strip_suffix("kB")?.trim();
            kb.parse::<u64>().ok()?.checked_mul(1024)
        })
    }

    // ---------------------------------------------------- requirements

    fn tool(&self, candidates: &[&str]) -> Option<String> {
        trusted_tool(&self.settings.root, candidates, self.settings.trusted_uid)
    }

    fn pasta(&self) -> Option<String> {
        self.tool(&[netrules::PASTA_PATH])
    }

    /// The browser, with its version from the package manager.
    fn find_browser(&self) -> Result<Browser, chrome::DiscoverError> {
        let found = chrome::discover_owned_by(&self.settings.root, self.settings.trusted_uid).map(
            |mut browser| {
                if let Some(manager) = System::read(&self.settings.root).manager {
                    chrome::read_version(&mut browser, manager, &mut |argv: &[String]| {
                        (self.settings.version_runner)(argv)
                    });
                }
                browser
            },
        );
        *self.browser.lock().unwrap_or_else(|e| e.into_inner()) =
            Some((Instant::now(), found.clone()));
        found
    }

    /// [`Self::find_browser`], or the answer of the last 30 seconds.
    fn browser_cached(&self) -> Result<Browser, chrome::DiscoverError> {
        let cached = self
            .browser
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(at, _)| at.elapsed() < BROWSER_TTL)
            .map(|(_, found)| found.clone());
        cached.unwrap_or_else(|| self.find_browser())
    }

    /// The first missing requirement refuses; sound is optional.
    fn require(&self) -> Result<Ready, Refusal> {
        let browser = self
            .find_browser()
            .map_err(|e| refusal(e.code(), e.to_string()))?;
        if self.pasta().is_none() {
            return Err(refusal(
                "no_pasta",
                "pasta is not installed (package passt)",
            ));
        }
        if self.tool(&XVFB_PATHS).is_none() {
            return Err(refusal("no_xvfb", "Xvfb is not installed"));
        }
        let nft = self
            .tool(&NFT_PATHS)
            .ok_or_else(|| refusal("no_nft", "nftables is not installed"))?;
        let ip = self
            .tool(&IP_PATHS)
            .ok_or_else(|| refusal("no_ip", "iproute2 is not installed"))?;
        let env = self
            .tool(&ENV_PATHS)
            .ok_or_else(|| refusal("no_env", "env (coreutils) is not installed"))?;
        Ok(Ready {
            browser,
            ip,
            nft,
            env,
            pulse: self.tool(&PULSE_PATHS).is_some(),
        })
    }

    /// One requirement as the `status` answer shows it.
    fn requirement(found: Option<Value>, code: &str, message: &str) -> Value {
        found.unwrap_or_else(|| json!({"state": "missing", "code": code, "message": message}))
    }

    fn requirements(&self) -> Value {
        let tool = |found: Option<String>, code: &str, message: &str| {
            Self::requirement(found.map(|_| json!({"state": "ok"})), code, message)
        };
        let browser = match self.browser_cached() {
            Ok(b) => json!({"state": "ok", "name": b.name(), "version": b.version}),
            Err(e) => json!({"state": "missing", "code": e.code(), "message": e.to_string()}),
        };
        let nft = match self.tool(&NFT_PATHS) {
            Some(path) => {
                let out = self.query(&[&path, "--version"]);
                let version = out.ok().then(|| nft_version(&out.text())).flatten();
                json!({
                    "state": "ok",
                    "version": version,
                    "tested": NFT_TESTED,
                    "matchesTested": version.as_deref() == Some(NFT_TESTED),
                })
            }
            None => {
                json!({"state": "missing", "code": "no_nft", "message": "nftables is not installed"})
            }
        };
        let pasta = tool(
            self.pasta(),
            "no_pasta",
            "pasta is not installed (package passt)",
        );
        let xvfb = tool(self.tool(&XVFB_PATHS), "no_xvfb", "Xvfb is not installed");
        let ip = tool(self.tool(&IP_PATHS), "no_ip", "iproute2 is not installed");
        let env = tool(
            self.tool(&ENV_PATHS),
            "no_env",
            "env (coreutils) is not installed",
        );
        let pulse = tool(
            self.tool(&PULSE_PATHS),
            "no_pulseaudio",
            "PulseAudio is not installed: sessions run without sound",
        );
        let ok = |v: &Value| v["state"] == "ok";
        let ready = [&browser, &nft, &pasta, &xvfb, &ip, &env]
            .into_iter()
            .all(ok);
        // Not part of `ready`: it only stops a browser user nobody has had
        // yet, so the accounts that have one keep their sessions.
        let system_uids = match self.free_system_uids() {
            Ok(free) if free >= MIN_FREE_SYSTEM_UIDS => {
                json!({"state": "ok", "free": free, "needed": MIN_FREE_SYSTEM_UIDS})
            }
            Ok(free) => json!({
                "state": "missing",
                "code": "no_system_uids",
                "message": "too few system user ids are free for a new browser user",
                "free": free,
                "needed": MIN_FREE_SYSTEM_UIDS,
            }),
            Err(why) => json!({"state": "missing", "code": "no_system_uids", "message": why}),
        };
        json!({
            "ready": ready,
            "systemUids": system_uids,
            "browser": browser,
            "pasta": pasta,
            "xvfb": xvfb,
            "nft": nft,
            "ip": ip,
            "env": env,
            "pulseaudio": pulse,
        })
    }

    // ------------------------------------------------------------ checks

    fn bad(&self, message: &str) -> Refusal {
        refusal("bad_request", message)
    }

    /// The zone's file below `<root>/usr/share/zoneinfo`, walked without
    /// following a link: a regular file.
    fn check_timezone(&self, zone: &str) -> Result<(), Refusal> {
        let base = self.settings.root.join("usr/share/zoneinfo");
        let dir =
            sys::open_dir(&base).map_err(|_| self.bad("the time zone database is missing"))?;
        let fd = sys::openat2(
            dir.as_raw_fd(),
            OsStr::new(zone),
            libc::O_RDONLY | libc::O_NONBLOCK,
            sys::BENEATH | sys::NO_SYMLINKS | sys::NO_MAGICLINKS,
        )
        .map_err(|_| self.bad("the time zone is not a regular file of the zone database"))?;
        let st =
            sys::fstat(fd.as_raw_fd()).map_err(|_| self.bad("the time zone cannot be read"))?;
        if !sys::is(&st, libc::S_IFREG) {
            return Err(self.bad("the time zone is not a regular file of the zone database"));
        }
        Ok(())
    }

    fn check_fields(&self, a: &StartArgs<'_>) -> Result<(), Refusal> {
        let even = |n: u32| n.is_multiple_of(2);
        if !(chrome::MIN_WIDTH..=chrome::MAX_WIDTH).contains(&a.width) || !even(a.width) {
            return Err(self.bad("the width is an even number from 320 to 3840"));
        }
        if !(chrome::MIN_HEIGHT..=chrome::MAX_HEIGHT).contains(&a.height) || !even(a.height) {
            return Err(self.bad("the height is an even number from 240 to 2160"));
        }
        if !a.encoder.api.allows(a.encoder.element) {
            return Err(self.bad("the encoder element does not belong to its API"));
        }
        if (a.encoder.api == EncoderApi::Software) != (a.encoder.device.as_str() == "cpu") {
            return Err(self.bad("software encoding uses the device cpu, a GPU encoder a GPU"));
        }
        // The flags are built the same way inside the unit; refuse here what
        // they would refuse.
        chrome::flags(&FlagInput {
            width: a.width,
            height: a.height,
            scale: a.scale,
            locale: a.locale,
        })
        .map_err(|e| self.bad(&e.to_string()))?;
        self.check_timezone(a.timezone)
    }

    /// The package's version folder and the stream program in it, and that
    /// the app's server unit runs this very version. The version folder.
    fn check_package(&self, a: &StartArgs<'_>) -> Result<PathBuf, Refusal> {
        let (folder, _program) = resolve_program(
            &self.settings.data_dir,
            self.settings.rast_uid,
            a.package,
            a.version,
            a.stream,
        )
        .map_err(|r| refusal("bad_request", r.message))?;
        let shown_exec = self
            .show(&apps::unit_name(a.app), "ExecStart")
            .unwrap_or_default();
        let path = shown_exec
            .split("path=")
            .nth(1)
            .and_then(|rest| rest.split(" ;").next())
            .unwrap_or("")
            .trim();
        if !Path::new(path).starts_with(&folder) {
            return Err(self.bad("the app's server does not run this package version"));
        }
        Ok(folder)
    }

    /// The nodes of the lease's device, from the helper's own read of the
    /// machine. Nothing here comes from the request but the device key, the
    /// API and the element, and the key only picks among the GPUs found.
    fn leased(&self, encoder: &SessionEncoder) -> Result<Leased, Refusal> {
        let inventory = Inventory::read_with(
            &self.settings.root,
            Memory::default(),
            self.settings.nvidia.as_ref(),
        );
        let plugin_dir = inventory.userspace.iter().find_map(|file| {
            let (dir, _) = file.path.rsplit_once('/')?;
            dir.ends_with("/gstreamer-1.0").then(|| dir.to_string())
        });
        let none = |plugin_dir| Leased {
            nodes: Vec::new(),
            gpu_group: None,
            nvidia_dir: None,
            plugin_dir,
        };
        if encoder.api == EncoderApi::Software {
            return Ok(none(plugin_dir));
        }
        let missing = |what: &str| refusal("bad_device", what.to_string());
        let gpu = inventory
            .gpus
            .iter()
            .find(|g| g.pci_address == encoder.device.as_str())
            .ok_or_else(|| missing("no such GPU"))?;
        let is_nvidia = gpu.driver.as_deref() == Some("nvidia");
        let (nodes, nvidia_dir) = match encoder.api {
            EncoderApi::Nvenc => {
                let info = gpu
                    .nvidia
                    .as_ref()
                    .filter(|n| is_nvidia && gpu.available && !n.mismatch)
                    .ok_or_else(|| missing("the GPU has no usable NVIDIA driver"))?;
                let minor = info
                    .device_minor
                    .ok_or_else(|| missing("the GPU's device number is unknown"))?;
                let library = match (&self.settings.nvidia, &info.rast_folder) {
                    (Some(dd), Some(_)) if !info.system_complete() => info
                        .kernel_module
                        .as_deref()
                        .and_then(|module| nvidia_dir::library_dir(dd, module)),
                    _ => None,
                };
                (
                    vec![
                        "/dev/nvidiactl".to_string(),
                        format!("/dev/nvidia{minor}"),
                        "/dev/nvidia-uvm".to_string(),
                    ],
                    library,
                )
            }
            _ => {
                let render = gpu
                    .render_node
                    .clone()
                    .filter(|_| !is_nvidia && gpu.available)
                    .ok_or_else(|| missing("the GPU has no usable render node"))?;
                (vec![render], None)
            }
        };
        for node in &nodes {
            if !video::valid_node(node) {
                return Err(missing("a device node has an unexpected name"));
            }
            self.settings
                .dev
                .check(&self.settings.root, node)
                .map_err(|why| refusal("bad_device", format!("{node}: {why}")))?;
        }
        Ok(Leased {
            nodes,
            gpu_group: Some("render"),
            nvidia_dir,
            plugin_dir,
        })
    }

    // ------------------------------------------------------------- users

    /// A user this helper made or can take over: the marker comment, a
    /// `nologin` shell, a group of its own.
    fn ensure_user(&self, name: &str, comment: &str) -> Result<Account, Refusal> {
        let _one_at_a_time = self.users.lock().unwrap_or_else(|e| e.into_inner());
        let taken = |why: String| {
            refusal(
                "user_conflict",
                format!("{name} exists and is not a RAST session user: {why}"),
            )
        };
        if let Some(account) = self.host.account(name) {
            adoptable_marked(&account, comment, self.settings.rules).map_err(taken)?;
            return Ok(account);
        }
        let made = self.exec(
            &useradd_system_argv(name, Path::new(NO_HOME), comment),
            self.settings.timing.run,
        );
        if !made.ok() {
            return Err(refusal(
                "failed",
                format!("cannot create the user {name}: {}", made.complaint()),
            ));
        }
        let account = self
            .host
            .account(name)
            .ok_or_else(|| refusal("failed", format!("{name} was not created")))?;
        adoptable_marked(&account, comment, self.settings.rules).map_err(taken)?;
        tracing::info!(user = %name, uid = account.uid, "created a session user");
        Ok(account)
    }

    /// The app's own user: prepared and adoptable.
    fn package_user(&self, app: &str) -> Result<Account, Refusal> {
        let name = apps::user_name(app);
        let account = self.host.account(&name).ok_or_else(|| {
            refusal(
                "not_prepared",
                format!("{name} does not exist: start the app first"),
            )
        })?;
        adoptable_marked(&account, &format!("RAST app {app}"), self.settings.rules).map_err(
            |why| {
                refusal(
                    "user_conflict",
                    format!("{name} is not this app's user: {why}"),
                )
            },
        )?;
        Ok(account)
    }

    /// The free system uids: the size of `SYS_UID_MIN..=SYS_UID_MAX` of
    /// `<root>/etc/login.defs` (100 and 999 when it does not say) less the
    /// uids `<root>/etc/passwd` uses in that range.
    fn free_system_uids(&self) -> Result<u32, String> {
        let read = |rel: &str| {
            crate::hardware::detect::read_text(&self.settings.root.join(rel), ACCOUNT_FILE_CAP)
        };
        let defs = read("etc/login.defs").unwrap_or_default();
        let value = |key: &str| {
            defs.lines().find_map(|line| {
                let mut words = line.split_whitespace();
                (words.next()? == key).then(|| words.next()?.parse::<u32>().ok())?
            })
        };
        let (min, max) = (
            value("SYS_UID_MIN").unwrap_or(DEFAULT_SYS_UIDS.0),
            value("SYS_UID_MAX").unwrap_or(DEFAULT_SYS_UIDS.1),
        );
        if min == 0 || min > max {
            return Err("login.defs gives no usable system uid range".into());
        }
        let passwd = read("etc/passwd").ok_or("the account list cannot be read")?;
        let used: BTreeSet<u32> = passwd
            .lines()
            .filter_map(|line| line.split(':').nth(2)?.parse::<u32>().ok())
            .filter(|uid| (min..=max).contains(uid))
            .collect();
        Ok((max - min + 1).saturating_sub(used.len() as u32))
    }

    /// A new browser user needs [`MIN_FREE_SYSTEM_UIDS`] free system uids.
    fn check_system_uids(&self) -> Result<(), Refusal> {
        match self.free_system_uids() {
            Ok(free) if free >= MIN_FREE_SYSTEM_UIDS => Ok(()),
            Ok(free) => Err(refusal(
                "no_system_uids",
                format!(
                    "only {free} system user ids are free; a new browser user needs {MIN_FREE_SYSTEM_UIDS}"
                ),
            )),
            Err(why) => Err(refusal("no_system_uids", why)),
        }
    }

    // ---------------------------------------------------------- the table

    fn reserve(&self, app: &str, session: &str, user: u32) -> Result<Reservation<'_>, Refusal> {
        let mut state = self.lock();
        if state.records.contains_key(session) {
            return Err(refusal("exists", "a session of that name exists"));
        }
        if state
            .records
            .values()
            .filter(|r| r.app == app && r.user == user)
            .count()
            >= MAX_PER_ACCOUNT
        {
            return Err(refusal(
                "session_exists",
                "the account has a session of this app",
            ));
        }
        if state.records.len() >= MAX_PER_SERVER {
            return Err(refusal(
                "too_many_sessions",
                format!("{MAX_PER_SERVER} sessions run on the server"),
            ));
        }
        let starting = state
            .records
            .values()
            .filter(|r| r.phase == Phase::Starting)
            .count();
        if starting >= MAX_STARTS {
            return Err(refusal("busy", "two sessions are starting"));
        }
        let used: BTreeSet<u32> = state
            .records
            .values()
            .filter(|r| r.app == app)
            .map(|r| r.slot)
            .collect();
        let slot = (0..STREAM_SLOTS)
            .find(|n| !used.contains(n))
            .ok_or_else(|| refusal("too_many_sessions", "every stream slot of the app is taken"))?;
        state.records.insert(
            session.to_string(),
            Record {
                app: app.to_string(),
                user,
                slot,
                phase: Phase::Starting,
                started_at: now_ms(),
                sets: None,
                hosts: BTreeSet::new(),
                measure: Arc::default(),
            },
        );
        Ok(Reservation {
            sessions: self,
            id: session.to_string(),
            done: false,
        })
    }

    fn slot_of(&self, session: &str) -> u32 {
        self.lock().records.get(session).map_or(0, |r| r.slot)
    }

    // -------------------------------------------------------------- start

    /// The test's chance to act at a named step of a start.
    #[cfg(test)]
    fn step(&self, label: &str) {
        if let Some(hook) = &*self.step_hook.lock().unwrap_or_else(|e| e.into_inner()) {
            hook(self, label);
        }
    }

    fn exists(&self, app: &str, session: &str) -> bool {
        let netns = self.settings.netns_dir.join(netns_name(session));
        let runtime = self.settings.run_dir.join(app).join(session);
        let disk = self
            .settings
            .data_dir
            .join("apps")
            .join(app)
            .join(DISK_DIR)
            .join(session);
        fs::symlink_metadata(&netns).is_ok()
            || fs::symlink_metadata(&runtime).is_ok()
            || fs::symlink_metadata(&disk).is_ok()
            || Role::ALL
                .iter()
                .any(|role| self.unit_loaded(&unit_name(session, *role)))
    }

    fn start(&self, a: &StartArgs<'_>) -> Result<Value, Refusal> {
        let (app, session) = (a.app, a.session);
        self.check_fields(a)?;
        // The clock runs from here: `check_package` and `exists` ask systemd
        // (10 s a call), and a stop may come while they wait.
        let cancel = Arc::new(AtomicBool::new(false));
        {
            let mut state = self.lock();
            if state.flights.contains_key(session) {
                return Err(refusal("exists", "a start of that session is running"));
            }
            state.flights.insert(session.to_string(), cancel.clone());
        }
        let _flight = Flight {
            sessions: self,
            id: session.to_string(),
            cancel: cancel.clone(),
        };
        let clock = Clock::new(self.settings.timing.deadline, cancel);
        #[cfg(test)]
        self.step("start");
        let version_dir = self.check_package(a)?;
        clock.check()?;
        let leased = self.leased(a.encoder)?;
        if self.exists(app, session) {
            return Err(refusal(
                "exists",
                "a unit, namespace or folder of that session exists",
            ));
        }
        clock.check()?;
        let reservation = self.reserve(app, session, a.user)?;
        if self.mem_available().unwrap_or(0) < self.settings.min_available {
            return Err(refusal(
                "low_memory",
                "the server has less than 3 GiB of memory available",
            ));
        }
        let mut made = Made::default();
        match self.begin(a, &version_dir, &leased, &mut made, &clock) {
            Ok((answer, sets, hosts)) => {
                let mut state = self.lock();
                // A stop that came while the last steps ran has set the
                // flag: whatever started is undone, not left running with no
                // record. The flag and the table change under one lock, so
                // a stop either cancels or finds a running session.
                if clock.cancelled() || !state.records.contains_key(session) {
                    drop(state);
                    self.undo(app, session, &made);
                    tracing::info!(app, session, "a stop cancelled a browser session's start");
                    return Err(cancelled());
                }
                if let Some(record) = state.records.get_mut(session) {
                    record.phase = Phase::Running;
                    record.sets = Some(sets);
                    record.hosts = hosts;
                    record.started_at = now_ms();
                }
                state.flights.remove(session);
                drop(state);
                let mut reservation = reservation;
                reservation.done = true;
                tracing::info!(app, session, "started a browser session");
                Ok(answer)
            }
            Err(error) => {
                // A start that ran out of time says so, whichever wait it
                // was in.
                let error = if clock.cancelled() {
                    cancelled()
                } else if clock.expired() && error.code != "timeout" {
                    timed_out()
                } else {
                    error
                };
                self.undo(app, session, &made);
                tracing::info!(
                    app,
                    session,
                    code = error.code,
                    "a browser session did not start"
                );
                Err(error)
            }
        }
    }

    /// Steps 1 to 10 of §18.3. Whatever was made is in `made` when one fails.
    fn begin(
        &self,
        a: &StartArgs<'_>,
        version_dir: &Path,
        leased: &Leased,
        made: &mut Made,
        clock: &Clock,
    ) -> Result<(Value, DenySets, BTreeSet<IpAddr>), Refusal> {
        let (app, session) = (a.app, a.session);
        let timing = self.settings.timing;
        // Every program waits at most what is left of the start.
        let run = |argv: &[String]| self.exec(argv, clock.cap(timing.run));
        // 1. Requirements.
        let ready = self.require()?;
        clock.check()?;
        let rast = (self.settings.own)().map_err(|e| refusal("failed", e))?;
        if !safe_path(&rast) {
            return Err(refusal(
                "failed",
                "RAST's program path has unusual characters",
            ));
        }
        // A data file system this full ends the session at its next look:
        // refused here, there is no start to loop on.
        if let Some((free, total)) = self.disk_numbers() {
            if free_space_low(free, total) {
                return Err(refusal(
                    "disk",
                    "the server's data disk has too little free space for a browser session",
                ));
            }
        }
        // 2. Users.
        let slot = self.slot_of(session);
        let package = self.package_user(app)?;
        let browser_name = browser_user_name(app, a.user);
        if self.host.account(&browser_name).is_none() {
            // A new browser user takes one of the system uids.
            self.check_system_uids()?;
        }
        let browser_user =
            self.ensure_user(&browser_name, &browser_comment(app, a.user, a.stamp))?;
        clock.check()?;
        let stream_user =
            self.ensure_user(&stream_user_name(app, slot), &stream_comment(app, slot))?;
        let net_name = net_user_name(app, slot);
        let net_user = self.ensure_user(&net_name, &net_comment(app, slot))?;
        clock.check()?;
        // 3. Folders.
        let folders =
            self.make_folders(app, session, &package, &browser_user, &stream_user, made)?;
        // 4. The profile.
        let (profile, profile_id) = self.profile(app, a.user, a.stamp, &package, &browser_user)?;
        // A profile over the limit would be ended at the first look.
        if let Some((bytes, truncated)) = self.profile_bytes(app, a.user) {
            if truncated || bytes > self.profile_limit() {
                // `profile/cache` is what older layouts kept Chrome's disk
                // cache in: it can be rebuilt, so it goes first, and the
                // profile is measured again before it is refused.
                self.clear_profile_cache(app, a.user);
                let again = self
                    .profile_bytes(app, a.user)
                    .unwrap_or((bytes, truncated));
                if again.1 || again.0 > self.profile_limit() {
                    return Err(refusal(
                        "disk",
                        "the account's browser profile is over the size a session may start with",
                    ));
                }
            }
        }
        let paths = Paths {
            rs: folders.rs.clone(),
            ds: folders.ds.clone(),
            profile,
        };
        // 5. The host's addresses and routes, and the deny sets.
        clock.check()?;
        let (host, routes) = self.host_net(&ready.ip)?;
        #[cfg(test)]
        self.step("net");
        let short = netrules::short_prefixes(&host).len();
        if short > 0 {
            tracing::warn!(
                session,
                short,
                "host addresses with a prefix shorter than trusted count alone"
            );
        }
        let sets = netrules::deny_sets(&host, &routes).map_err(net_refusal)?;
        let hosts = host_set(&host);
        // 6. The namespace and its ruleset.
        clock.check()?;
        let ns = netns_name(session);
        let added = run(&[ready.ip.clone(), "netns".into(), "add".into(), ns.clone()]);
        if !added.ok() {
            return Err(refusal(
                "netns_failed",
                format!("cannot add the namespace: {}", added.complaint()),
            ));
        }
        made.netns = true;
        let lo = run(&[
            ready.ip.clone(),
            "-n".into(),
            ns.clone(),
            "link".into(),
            "set".into(),
            "lo".into(),
            "up".into(),
        ]);
        if !lo.ok() {
            return Err(refusal(
                "netns_failed",
                format!("cannot bring loopback up: {}", lo.complaint()),
            ));
        }
        sys::create_file(
            folders.session_fd.as_raw_fd(),
            OsStr::new("nft.rules"),
            netrules::ruleset(&sets).as_bytes(),
            0o600,
        )
        .map_err(|e| io_failed("write the ruleset", e))?;
        let loaded = run(&[
            ready.ip.clone(),
            "netns".into(),
            "exec".into(),
            ns.clone(),
            ready.nft.clone(),
            "-f".into(),
            shown(&paths.rs.join("nft.rules")),
        ]);
        if !loaded.ok() {
            return Err(refusal(
                "nft_failed",
                format!("nft refused the ruleset: {}", loaded.complaint()),
            ));
        }
        let mut readback = vec![
            ready.ip.clone(),
            "netns".into(),
            "exec".into(),
            ns.clone(),
            ready.nft.clone(),
        ];
        readback.extend(netrules::READBACK_ARGV[1..].iter().map(|s| s.to_string()));
        let read = run(&readback);
        if !read.ok() {
            return Err(refusal(
                "nft_failed",
                format!("nft could not list the ruleset: {}", read.complaint()),
            ));
        }
        netrules::verify_readback(&sets, &read.text()).map_err(net_refusal)?;
        // 7. The files the units read.
        clock.check()?;
        let audio = a.audio && ready.pulse;
        self.write_config(
            &folders,
            &ConfigFiles {
                session: a.session,
                width: a.width,
                height: a.height,
                scale: a.scale.as_f64(),
                locale: a.locale,
                timezone: a.timezone,
                audio,
                browser: &ready.browser,
                package_uid: package.uid,
                browser_uid: browser_user.uid,
                stream_uid: stream_user.uid,
                profile_id,
                cache_id: folders.cache_id,
            },
        )?;
        // 8. The holder, the net unit, the tap.
        clock.check()?;
        let deny = netrules::ip_address_deny(&sets);
        let holder = self
            .netns
            .hold(&ns, net_user.uid, net_user.gid)
            .map_err(|e| refusal("netns_failed", format!("cannot hold the namespace: {e}")))?;
        let pasta = netrules::pasta_args(holder.pid()).map_err(net_refusal)?;
        made.units.push(Role::Net);
        self.start_unit(
            &net_unit_argv(&NetUnit {
                app,
                session,
                user: &net_user.name,
                deny: &deny,
                pasta: &pasta,
            }),
            Role::Net,
            clock,
        )?;
        if !self.wait_tap(&ready.ip, &ns, clock) {
            return Err(refusal(
                "uplink_failed",
                "pasta gave the tap no address in time",
            ));
        }
        drop(holder);
        // 9. The browser unit and its socket.
        clock.check()?;
        made.units.push(Role::Browser);
        self.start_unit(
            &browser_unit_argv(&BrowserUnit {
                app,
                session,
                user: &browser_user.name,
                paths: &paths,
                deny: &deny,
                browser: &ready.browser,
                timezone: a.timezone,
                data_dir: &self.settings.data_dir,
                storage_dir: &self.settings.storage_dir,
                rast: &rast,
                limits: a.limits,
            }),
            Role::Browser,
            clock,
        )?;
        let cdp = paths.rs.join("cdp").join("cdp.sock");
        if !self.wait_socket(
            &cdp,
            browser_user.uid,
            session,
            Role::Browser,
            clock.cap(timing.cdp),
        ) {
            return Err(refusal(
                "unit_failed",
                "the browser's control socket did not appear",
            ));
        }
        // 10. The stream unit and its socket.
        clock.check()?;
        made.units.push(Role::Stream);
        self.start_unit(
            &stream_unit_argv(&StreamUnit {
                app,
                session,
                user: &stream_user.name,
                gpu_group: leased.gpu_group,
                nodes: &leased.nodes,
                paths: &paths,
                deny: &stream_deny(&hosts),
                version_dir,
                program: a.stream.as_str(),
                env: &ready.env,
                nvidia_dir: leased.nvidia_dir.as_deref(),
                plugin_dir: leased.plugin_dir.as_deref(),
                data_dir: &self.settings.data_dir,
                storage_dir: &self.settings.storage_dir,
                limits: a.limits,
            }),
            Role::Stream,
            clock,
        )?;
        let sock = paths.rs.join("stream").join("stream.sock");
        if !self.wait_socket(
            &sock,
            stream_user.uid,
            session,
            Role::Stream,
            clock.cap(timing.stream),
        ) {
            return Err(refusal(
                "unit_failed",
                "the stream program's socket did not appear",
            ));
        }
        Ok((
            json!({
                "started": true,
                "browserUid": browser_user.uid,
                "streamUid": stream_user.uid,
                "audio": audio,
                "browser": {
                    "name": ready.browser.name(),
                    "version": ready.browser.version,
                },
            }),
            sets,
            hosts,
        ))
    }

    fn start_unit(&self, argv: &[String], role: Role, clock: &Clock) -> Result<(), Refusal> {
        let started = self.exec(argv, clock.cap(self.settings.timing.run));
        if started.ok() {
            Ok(())
        } else {
            Err(refusal(
                "unit_failed",
                format!(
                    "the {} unit did not start: {}",
                    role.as_str(),
                    started.complaint()
                ),
            ))
        }
    }

    /// The tap has an address that is neither loopback nor link-local (the
    /// kernel adds `fe80::` the moment the link is up; pasta's own come
    /// after).
    fn wait_tap(&self, ip: &str, ns: &str, clock: &Clock) -> bool {
        let timing = self.settings.timing;
        let deadline = Instant::now() + clock.cap(timing.uplink);
        loop {
            let out = self.exec(
                &[
                    ip.to_string(),
                    "-n".into(),
                    ns.to_string(),
                    "-j".into(),
                    "addr".into(),
                    "show".into(),
                    "dev".into(),
                    netrules::TAP_NAME.into(),
                ],
                QUERY_WAIT,
            );
            if out.ok() {
                if let Ok(list) = netrules::parse_ip_addr_json(&out.text()) {
                    if list.iter().any(|h| !is_local(h.addr)) {
                        return true;
                    }
                }
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(timing.poll);
        }
    }

    /// A socket of this user at `path` before `wait` is over, and the unit
    /// still alive.
    fn wait_socket(
        &self,
        path: &Path,
        uid: u32,
        session: &str,
        role: Role,
        wait: Duration,
    ) -> bool {
        use std::os::unix::fs::FileTypeExt;
        let deadline = Instant::now() + wait;
        loop {
            if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket() && m.uid() == uid)
            {
                return true;
            }
            if self.unit_dead(&unit_name(session, role)) || Instant::now() >= deadline {
                return false;
            }
            thread::sleep(self.settings.timing.poll);
        }
    }

    fn host_addresses(&self, ip: &str) -> Result<Vec<HostAddress>, Refusal> {
        let out = self.exec(&[ip.to_string(), "-j".into(), "addr".into()], QUERY_WAIT);
        if !out.ok() {
            return Err(refusal(
                "addresses",
                format!("the host's addresses cannot be read: {}", out.complaint()),
            ));
        }
        netrules::parse_ip_addr_json(&out.text()).map_err(net_refusal)
    }

    /// The destinations of every routing table, both families (`ip -j -4`
    /// and `ip -j -6 route show table all`: without a family `ip` lists
    /// IPv4 only). A host without IPv6 addresses may have no IPv6 routing
    /// table to list; any other failure, or an answer that is odd, refuses.
    fn host_routes(&self, ip: &str, has_v6: bool) -> Result<Vec<HostRoute>, Refusal> {
        let ask = |family: &str| {
            self.exec(
                &[
                    ip.to_string(),
                    "-j".into(),
                    family.into(),
                    "route".into(),
                    "show".into(),
                    "table".into(),
                    "all".into(),
                ],
                QUERY_WAIT,
            )
        };
        let four = ask("-4");
        if !four.ok() {
            return Err(refusal(
                "addresses",
                format!("the host's routes cannot be read: {}", four.complaint()),
            ));
        }
        let mut routes = netrules::parse_ip_route_json(&four.text(), false).map_err(net_refusal)?;
        let six = ask("-6");
        if six.ok() {
            routes.extend(netrules::parse_ip_route_json(&six.text(), true).map_err(net_refusal)?);
        } else if has_v6 {
            return Err(refusal(
                "addresses",
                format!("the host's IPv6 routes cannot be read: {}", six.complaint()),
            ));
        }
        if routes.is_empty() {
            return Err(net_refusal(NetRulesError::Empty));
        }
        Ok(routes)
    }

    /// The host's addresses and routes: what the deny sets are built from.
    fn host_net(&self, ip: &str) -> Result<(Vec<HostAddress>, Vec<HostRoute>), Refusal> {
        let host = self.host_addresses(ip)?;
        let has_v6 = host.iter().any(|h| h.addr.is_ipv6());
        let routes = self.host_routes(ip, has_v6)?;
        Ok((host, routes))
    }

    // ------------------------------------------------------------ folders

    /// `/run/rast-sessions`, root-owned and traversable by everyone (the
    /// folders below decide who may go on).
    fn run_root(&self) -> Result<OwnedFd, Refusal> {
        let dir = &self.settings.run_dir;
        match fs::create_dir(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(io_failed("make the sessions folder", e)),
        }
        let fd = sys::open_dir(dir).map_err(|e| io_failed("open the sessions folder", e))?;
        let st =
            sys::fstat(fd.as_raw_fd()).map_err(|e| io_failed("read the sessions folder", e))?;
        if st.st_uid != self.euid {
            return Err(refusal(
                "unsafe",
                "the sessions folder belongs to someone else",
            ));
        }
        if st.st_mode & 0o7777 != 0o711 {
            sys::fchmod(fd.as_raw_fd(), 0o711)
                .map_err(|e| io_failed("prepare the sessions folder", e))?;
        }
        Ok(fd)
    }

    /// The app's `sessions/` folder: root-owned, closed to others' writes.
    fn disk_root(&self, app: &str) -> Result<OwnedFd, Refusal> {
        let root = sys::open_dir(&self.settings.data_dir)
            .map_err(|e| io_failed("open the data folder", e))?;
        let fd =
            sys::open_below(root.as_raw_fd(), &format!("apps/{app}/{DISK_DIR}")).map_err(|e| {
                if e.kind() == io::ErrorKind::NotFound {
                    refusal(
                        "not_prepared",
                        "the app's sessions folder is missing: restart the app",
                    )
                } else {
                    io_failed("open the app's sessions folder", e)
                }
            })?;
        let st =
            sys::fstat(fd.as_raw_fd()).map_err(|e| io_failed("read the sessions folder", e))?;
        if st.st_uid != self.euid || st.st_mode & 0o022 != 0 {
            return Err(refusal(
                "unsafe",
                "the app's sessions folder is not root's or is open to writes",
            ));
        }
        Ok(fd)
    }

    fn make_folders(
        &self,
        app: &str,
        session: &str,
        package: &Account,
        browser: &Account,
        stream: &Account,
        made: &mut Made,
    ) -> Result<Folders, Refusal> {
        let run = self.run_root()?;
        let (app_dir, _) = ensure_folder(&run, app, self.euid, package.gid, 0o750)?;
        let (rs_fd, fresh) = ensure_folder(&app_dir, session, self.euid, self.egid, 0o711)?;
        if !fresh {
            return Err(refusal("exists", "the session's runtime folder exists"));
        }
        made.runtime = true;
        let (config, _) = ensure_folder(&rs_fd, "config", self.euid, self.egid, 0o755)?;
        ensure_folder(&rs_fd, "x11", browser.uid, stream.gid, 0o2750)?;
        ensure_folder(&rs_fd, "audio", browser.uid, stream.gid, 0o2750)?;
        ensure_folder(&rs_fd, "cdp", browser.uid, package.gid, 0o2750)?;
        ensure_folder(&rs_fd, "stream", stream.uid, package.gid, 0o2750)?;
        ensure_folder(&rs_fd, "private", browser.uid, browser.gid, 0o700)?;

        let disk = self.disk_root(app)?;
        let (ds_fd, fresh) = ensure_folder(&disk, session, self.euid, self.egid, 0o711)?;
        if !fresh {
            return Err(refusal("exists", "the session's disk folder exists"));
        }
        made.disk = true;
        ensure_folder(&ds_fd, "downloads", browser.uid, package.gid, 0o2770)?;
        ensure_folder(&ds_fd, "uploads", package.uid, browser.gid, 0o2750)?;
        // Chrome's disk cache: the browser user's own, on disk, gone with the
        // session (the profile's size is RAST's to limit, so no cache lives
        // in it).
        let (cache_fd, _) = ensure_folder(&ds_fd, "cache", browser.uid, browser.gid, 0o700)?;
        let cache =
            sys::fstat(cache_fd.as_raw_fd()).map_err(|e| io_failed("read the cache folder", e))?;
        Ok(Folders {
            cache_id: (cache.st_dev, cache.st_ino),
            rs: self.settings.run_dir.join(app).join(session),
            ds: self
                .settings
                .data_dir
                .join("apps")
                .join(app)
                .join(DISK_DIR)
                .join(session),
            session_fd: rs_fd,
            config,
        })
    }

    /// The account's profile: `accounts/<id>/profile` below the app's data
    /// folder, walked without following a link, every folder on the way the
    /// package's. An existing profile must be the browser user's, mode
    /// 0700; a missing one is made empty and handed over by descriptor. The
    /// root-owned marker `profile.owner` beside it holds the account's
    /// creation stamp: another stamp (the id of a deleted account) refuses
    /// with `user_conflict`.
    fn profile(
        &self,
        app: &str,
        account: u32,
        stamp: u64,
        package: &Account,
        browser: &Account,
    ) -> Result<(PathBuf, (u64, u64)), Refusal> {
        let owner = |what: &str| refusal("profile_owner", what.to_string());
        let walk = |e: io::Error, what: &str| {
            if matches!(
                e.raw_os_error(),
                Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR | libc::EXDEV)
            ) {
                owner(&format!("the {what} is missing or not a plain folder"))
            } else {
                io_failed(&format!("open the {what}"), e)
            }
        };
        let root = sys::open_dir(&self.settings.data_dir)
            .map_err(|e| io_failed("open the data folder", e))?;
        let step = |parent: &OwnedFd, rel: &str, what: &str| -> Result<OwnedFd, Refusal> {
            let fd = sys::open_below(parent.as_raw_fd(), rel).map_err(|e| walk(e, what))?;
            let st = sys::fstat(fd.as_raw_fd()).map_err(|e| io_failed("read a folder", e))?;
            if st.st_uid != package.uid {
                return Err(owner(&format!("the {what} does not belong to the app")));
            }
            Ok(fd)
        };
        let data = step(&root, &format!("apps/{app}/data"), "app's data folder")?;
        let accounts = step(&data, "accounts", "accounts folder")?;
        let id = account.to_string();
        let own = step(&accounts, &id, "account's folder")?;
        let path = self
            .settings
            .data_dir
            .join("apps")
            .join(app)
            .join("data")
            .join("accounts")
            .join(&id)
            .join("profile");
        if !safe_path(&path) {
            return Err(owner("the profile's path has unusual characters"));
        }
        let marker = self.read_marker(&own)?;
        let stamp_text = stamp.to_string();
        let conflict = || {
            refusal(
                "user_conflict",
                "the profile belongs to another account that had this id",
            )
        };
        let found = sys::fstatat_nofollow(own.as_raw_fd(), OsStr::new("profile"));
        #[cfg(test)]
        if let Some(hook) = &*self.profile_race.lock().unwrap_or_else(|e| e.into_inner()) {
            hook(&path);
        }
        // `st_dev` and `st_ino` of the folder this function checked, by
        // descriptor: the browser program compares them with the folder the
        // unit mounts (the package could rename the profile and put another
        // folder in its place between the check and the mount).
        let checked: (u64, u64);
        match found {
            Ok(st) => {
                if !sys::is(&st, libc::S_IFDIR)
                    || st.st_uid != browser.uid
                    || st.st_mode & 0o7777 != 0o700
                {
                    return Err(owner(
                        "the profile is a link, belongs to another user or has another mode",
                    ));
                }
                // The profile of an account is proven by its marker only:
                // the stamp, and what proves this very folder (a token in
                // an attribute only root reaches, or its inode where the
                // file system keeps no such attribute).
                let fd =
                    sys::open_below(own.as_raw_fd(), "profile").map_err(|e| walk(e, "profile"))?;
                let held =
                    sys::fstat(fd.as_raw_fd()).map_err(|e| io_failed("read the profile", e))?;
                if held.st_ino != st.st_ino || held.st_uid != browser.uid {
                    return Err(owner("the profile changed while it was opened"));
                }
                checked = (held.st_dev, held.st_ino);
                match &marker {
                    Some(m) if m.stamp == stamp_text => match &m.proof {
                        Some(Proof::Token(token)) => {
                            let seen =
                                sys::fgetxattr(fd.as_raw_fd(), self.settings.owner_xattr, 64);
                            match seen {
                                Ok(Some(seen)) if seen == token.as_bytes() => {}
                                _ => return Err(conflict()),
                            }
                        }
                        Some(Proof::Inode(ino)) if *ino == held.st_ino => {}
                        Some(Proof::Inode(_)) => return Err(conflict()),
                        // A marker with the stamp only is what an interrupted
                        // `profile()` leaves, next to an empty profile. A
                        // profile with content is not proven by it: whoever
                        // swapped it in would be accepted.
                        None => {
                            let empty = sys::names_capped(fd.as_raw_fd(), 1)
                                .map_err(|e| io_failed("read the profile", e))?
                                .0
                                .is_empty();
                            if !empty {
                                return Err(conflict());
                            }
                            let proof = self.prove(&fd, &held)?;
                            self.write_marker(&own, &stamp_text, Some(&proof), true)?;
                        }
                    },
                    Some(_) => return Err(conflict()),
                    None => {
                        return Err(refusal(
                            "profile_unmarked",
                            format!(
                                "the account's browser profile has no owner marker, so it is \
                                 not trusted. An administrator can clear it: stop the app's \
                                 sessions, then remove the folder {} as root; the next start \
                                 makes a fresh profile (the account's browsing data in it is \
                                 lost)",
                                path.display()
                            ),
                        ))
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // A marker left by an earlier profile of another account.
                if marker.as_ref().is_some_and(|m| m.stamp != stamp_text) {
                    return Err(conflict());
                }
                // The marker first: a start cut short after it leaves a
                // marker and no profile, which the next start completes. The
                // other order would leave a profile nobody can prove.
                if marker.is_none() {
                    self.write_marker(&own, &stamp_text, None, false)?;
                }
                let made = sys::mkdirat(own.as_raw_fd(), OsStr::new("profile"))
                    .map_err(|e| io_failed("make the profile", e))?;
                if !made {
                    // Someone made it between the look and the make: it is
                    // not ours, whatever it holds.
                    return Err(owner("the profile appeared while it was made"));
                }
                let fd =
                    sys::open_below(own.as_raw_fd(), "profile").map_err(|e| walk(e, "profile"))?;
                let st =
                    sys::fstat(fd.as_raw_fd()).map_err(|e| io_failed("read the new profile", e))?;
                if st.st_uid != self.euid {
                    return Err(owner("the new profile is not ours"));
                }
                if !sys::names_capped(fd.as_raw_fd(), 1)
                    .map_err(|e| io_failed("read the new profile", e))?
                    .0
                    .is_empty()
                {
                    return Err(owner("a new profile was not empty"));
                }
                sys::fchown(fd.as_raw_fd(), browser.uid, browser.gid)
                    .map_err(|e| io_failed("hand the profile over", e))?;
                sys::fchmod(fd.as_raw_fd(), 0o700)
                    .map_err(|e| io_failed("prepare the profile", e))?;
                // The marker now names this very folder. A start cut short
                // before this leaves the stamp-only marker, which the next
                // start completes next to this still empty profile.
                let proof = self.prove(&fd, &st)?;
                self.write_marker(&own, &stamp_text, Some(&proof), true)?;
                checked = (st.st_dev, st.st_ino);
            }
            Err(e) => return Err(io_failed("read the profile", e)),
        }
        Ok((path, checked))
    }

    /// Makes the proof of a profile folder: a fresh 128-bit token in the
    /// owner attribute (set by descriptor), or the folder's inode where the
    /// file system keeps no such attribute.
    fn prove(&self, fd: &OwnedFd, st: &libc::stat) -> Result<Proof, Refusal> {
        let token = hex::encode(rand::random::<[u8; 16]>());
        match sys::fsetxattr(fd.as_raw_fd(), self.settings.owner_xattr, token.as_bytes()) {
            Ok(()) => Ok(Proof::Token(token)),
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTSUP)) => {
                tracing::warn!(
                    "the data file system keeps no owner attribute; profiles are told by inode"
                );
                Ok(Proof::Inode(st.st_ino))
            }
            Err(e) => Err(io_failed("mark the profile", e)),
        }
    }

    /// Writes `profile.owner`: the stamp, and the proof of the profile folder
    /// when there is one. `replace` writes a temporary file beside it
    /// (`O_EXCL`, no link followed), flushes it and renames it over the old
    /// one: the marker is never missing or half written.
    fn write_marker(
        &self,
        own: &OwnedFd,
        stamp: &str,
        proof: Option<&Proof>,
        replace: bool,
    ) -> Result<(), Refusal> {
        let text = match proof {
            Some(proof) => format!("{stamp} {}\n", proof.text()),
            None => format!("{stamp}\n"),
        };
        let fail = |e| io_failed("write the profile's owner marker", e);
        if !replace {
            return sys::create_file(
                own.as_raw_fd(),
                OsStr::new(PROFILE_MARKER),
                text.as_bytes(),
                0o644,
            )
            .map_err(fail);
        }
        let tmp = OsStr::new(PROFILE_MARKER_TMP);
        // A leftover of an earlier try (or a planted name) is taken away
        // once; the file itself is made by us, `O_EXCL`.
        let _ = sys::unlinkat(own.as_raw_fd(), tmp, 0);
        sys::create_file_synced(own.as_raw_fd(), tmp, text.as_bytes(), 0o644).map_err(fail)?;
        sys::renameat(
            own.as_raw_fd(),
            tmp,
            own.as_raw_fd(),
            OsStr::new(PROFILE_MARKER),
        )
        .map_err(|e| {
            let _ = sys::unlinkat(own.as_raw_fd(), tmp, 0);
            fail(e)
        })?;
        let _ = sys::fsync(own.as_raw_fd());
        Ok(())
    }

    /// The account's `profile.owner`: a regular file of ours (root's), at
    /// most [`MARKER_CAP`] bytes, `STAMP` or `STAMP DEV INO`. `None` when
    /// there is none; anything else odd about it refuses.
    fn read_marker(&self, own: &OwnedFd) -> Result<Option<Marker>, Refusal> {
        let odd = || {
            refusal(
                "profile_owner",
                "the profile's owner marker is not a small file of ours",
            )
        };
        let fd = match sys::openat2(
            own.as_raw_fd(),
            OsStr::new(PROFILE_MARKER),
            libc::O_RDONLY | libc::O_NONBLOCK,
            sys::STRICT,
        ) {
            Ok(fd) => fd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) if matches!(e.raw_os_error(), Some(libc::ELOOP | libc::EXDEV)) => {
                return Err(odd())
            }
            Err(e) => return Err(io_failed("open the profile's owner marker", e)),
        };
        let st = sys::fstat(fd.as_raw_fd()).map_err(|e| io_failed("read the owner marker", e))?;
        if !sys::is(&st, libc::S_IFREG) || st.st_uid != self.euid || st.st_size as u64 > MARKER_CAP
        {
            return Err(odd());
        }
        let mut text = Vec::new();
        io::Read::read_to_end(
            &mut io::Read::take(fs::File::from(fd), MARKER_CAP),
            &mut text,
        )
        .map_err(|e| io_failed("read the owner marker", e))?;
        let text = String::from_utf8(text).map_err(|_| odd())?;
        let words: Vec<&str> = text.split_whitespace().collect();
        let number = |w: &str| !w.is_empty() && w.bytes().all(|b| b.is_ascii_digit());
        let proof = match words.as_slice() {
            [stamp] if number(stamp) => None,
            [stamp, proof] if number(stamp) => Some(Proof::parse(proof).ok_or_else(odd)?),
            _ => return Err(odd()),
        };
        Ok(Some(Marker {
            stamp: words[0].to_string(),
            proof,
        }))
    }

    /// `session.json` (format 1, no secret), the policy, `resolv.conf` and
    /// `hosts`: root's files in the config folder, readable by the units.
    fn write_config(&self, folders: &Folders, files: &ConfigFiles<'_>) -> Result<(), Refusal> {
        let config = folders.config.as_raw_fd();
        let write = |name: &str, text: &str| {
            sys::create_file(config, OsStr::new(name), text.as_bytes(), 0o644)
                .map_err(|e| io_failed(&format!("write {name}"), e))
        };
        let mut session = serde_json::to_string_pretty(&files.json()).unwrap_or_default();
        session.push('\n');
        write("session.json", &session)?;
        write("resolv.conf", &netrules::resolv_conf())?;
        write("hosts", &netrules::hosts_file())?;
        let (policy, _) = ensure_folder(&folders.config, "policy", self.euid, self.egid, 0o755)?;
        sys::create_file(
            policy.as_raw_fd(),
            OsStr::new("rast.json"),
            chrome::policy_json().as_bytes(),
            0o644,
        )
        .map_err(|e| io_failed("write the policy", e))
    }

    // ------------------------------------------------------ undo and stop

    /// Stop one unit; it may be unknown. `Err` when it stays.
    fn stop_unit(&self, unit: &str) -> Result<(), Refusal> {
        let stopped = self.exec(
            &[SYSTEMCTL.into(), "stop".into(), unit.into()],
            self.settings.timing.stop,
        );
        // 5: "not loaded", which is what a stop wants.
        if !stopped.ok() && stopped.status != Some(5) {
            return Err(refusal(
                "failed",
                format!("{unit} would not stop: {}", stopped.complaint()),
            ));
        }
        let _ = self.query(&[SYSTEMCTL, "reset-failed", unit]);
        Ok(())
    }

    /// The units (last first), then the namespace, then both folders. A unit
    /// that would not stop or a namespace that stays is an error: nothing
    /// else is touched and the record stays. Once both are gone the session
    /// is over whatever happens to the folders: `Ok(true)` when some would
    /// not go (the caller keeps them in the leftovers, which the status and
    /// the sweep try again).
    fn teardown(
        &self,
        app: &str,
        session: &str,
        roles: &[Role],
        netns: bool,
    ) -> Result<bool, Refusal> {
        let mut stuck = None;
        for role in roles.iter().rev() {
            if let Err(e) = self.stop_unit(&unit_name(session, *role)) {
                stuck.get_or_insert(e);
            }
        }
        if let Some(e) = stuck {
            return Err(e);
        }
        let ns = netns_name(session);
        let ns_path = self.settings.netns_dir.join(&ns);
        if netns || fs::symlink_metadata(&ns_path).is_ok() {
            if let Some(ip) = self.tool(&IP_PATHS) {
                let gone = self.exec(&[ip, "netns".into(), "delete".into(), ns], QUERY_WAIT);
                if !gone.ok() {
                    tracing::warn!(session, "a session's namespace was not deleted");
                }
            }
            if fs::symlink_metadata(&ns_path).is_ok() {
                return Err(refusal(
                    "netns_failed",
                    "the session's network namespace would not go",
                ));
            }
        }
        let clean = self.remove_folders(app, session, None);
        let mut state = self.lock();
        if clean {
            state
                .leftovers
                .remove(&(app.to_string(), session.to_string()));
        } else {
            tracing::warn!(session, "a session's folders were not removed completely");
            state
                .leftovers
                .insert((app.to_string(), session.to_string()));
        }
        Ok(!clean)
    }

    /// Removes the session's disk folder and runtime folder; whether both
    /// are gone.
    fn remove_folders(&self, app: &str, session: &str, until: Option<Instant>) -> bool {
        let mut clean = true;
        let mut gone = |result: io::Result<bool>| match result {
            Ok(true) => {}
            Ok(false) => clean = false,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => clean = false,
        };
        gone((|| {
            let root = sys::open_dir(&self.settings.data_dir)?;
            let disk = sys::open_below(root.as_raw_fd(), &format!("apps/{app}/{DISK_DIR}"))?;
            remove_tree_all_until(
                &disk,
                OsStr::new(session),
                &mut { MAX_REMOVE_ENTRIES },
                until,
            )
        })());
        gone((|| {
            let run = sys::open_dir(&self.settings.run_dir)?;
            let dir = sys::open_below(run.as_raw_fd(), app)?;
            remove_tree_all_until(
                &dir,
                OsStr::new(session),
                &mut { MAX_REMOVE_ENTRIES },
                until,
            )
        })());
        clean
    }

    /// Tries the folders of the leftovers again. Each call starts after the
    /// leftover the last call tried last, so a package that keeps refilling
    /// one folder cannot starve the others. The first one of a call gets its
    /// whole entry budget (the call always makes progress on one); the rest
    /// wait for `until` at most and then for the next call.
    fn retry_leftovers(&self, until: Option<Instant>) {
        let mut pending: Vec<(String, String)> = self.lock().leftovers.iter().cloned().collect();
        if pending.is_empty() {
            return;
        }
        // Rotate: what comes after the last one tried goes first.
        let after = self.lock().retry_after.clone();
        if let Some(last) = after {
            let at = pending.partition_point(|p| *p <= last);
            let by = at % pending.len();
            pending.rotate_left(by);
        }
        for (index, (app, session)) in pending.into_iter().enumerate() {
            if index > 0 && until.is_some_and(|u| Instant::now() >= u) {
                return;
            }
            // The first of a call always gets its turn: its entry budget and
            // at most [`FIRST_LEFTOVER_TIME`]. The rest wait for `until`.
            let limit = if index == 0 {
                Some(Instant::now() + FIRST_LEFTOVER_TIME)
            } else {
                until
            };
            let key = (app.clone(), session.clone());
            let clean = self.remove_folders(&app, &session, limit);
            let mut state = self.lock();
            if clean {
                state.leftovers.remove(&key);
            }
            state.retry_after = Some(key);
        }
    }

    /// A failed start's clean-up: what was made, in reverse.
    fn undo(&self, app: &str, session: &str, made: &Made) {
        let roles: Vec<Role> = made.units.clone();
        if made.runtime || made.disk || made.netns || !roles.is_empty() {
            if let Err(e) = self.teardown(app, session, &roles, made.netns) {
                tracing::warn!(
                    session,
                    code = e.code,
                    "a failed start left something behind"
                );
            }
        }
    }

    fn stop(&self, app: &str, session: &str) -> Result<Value, Refusal> {
        // A start that is still running undoes itself at its next step: the
        // flag is set under the lock the start takes to become running, so
        // the stop either cancels it or tears a running session down.
        {
            let state = self.lock();
            if let Some(cancel) = state.flights.get(session) {
                cancel.store(true, Ordering::SeqCst);
                tracing::info!(app, session, "a stop cancelled a browser session's start");
                return Ok(json!({"stopped": true, "cancelled": true}));
            }
        }
        let left = self.teardown(app, session, &Role::ALL, false)?;
        self.lock().records.remove(session);
        tracing::info!(app, session, "stopped a browser session");
        let mut answer = json!({"stopped": true});
        if left {
            answer["foldersLeft"] = json!(true);
        }
        Ok(answer)
    }

    // ------------------------------------------------------------- status

    /// The browser program's end reason, when it left one: letters and `-`,
    /// 32 characters at most.
    fn end_reason(&self, app: &str, session: &str) -> Option<String> {
        let run = sys::open_dir(&self.settings.run_dir).ok()?;
        let fd = sys::openat2(
            run.as_raw_fd(),
            OsStr::new(&format!("{app}/{session}/private/end-reason")),
            libc::O_RDONLY | libc::O_NONBLOCK,
            sys::BENEATH | sys::NO_SYMLINKS | sys::NO_MAGICLINKS,
        )
        .ok()?;
        let st = sys::fstat(fd.as_raw_fd()).ok()?;
        if !sys::is(&st, libc::S_IFREG) {
            return None;
        }
        let mut text = Vec::new();
        io::Read::read_to_end(
            &mut io::Read::take(fs::File::from(fd), END_REASON_CAP as u64),
            &mut text,
        )
        .ok()?;
        let text = String::from_utf8(text).ok()?;
        let text = text.trim();
        (!text.is_empty() && text.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'))
            .then(|| text.to_string())
    }

    fn unit_state(&self, unit: &str) -> &'static str {
        match self.show(unit, "ActiveState").as_deref() {
            Some("active" | "reloading") => "active",
            Some("failed") => "failed",
            _ => "inactive",
        }
    }

    /// Adds the host's new addresses to a running session's sets and the
    /// units' `IPAddressDeny` (§18.6); whether it all worked.
    fn add_addresses(
        &self,
        ip: &str,
        app: &str,
        session: &str,
        sets: &DenySets,
        add: &netrules::Additions,
        hosts: &BTreeSet<IpAddr>,
    ) -> bool {
        let mut ok = true;
        if let Some(script) = add.nft_script() {
            let file = (|| -> io::Result<()> {
                let run = sys::open_dir(&self.settings.run_dir)?;
                let dir = sys::open_below(run.as_raw_fd(), &format!("{app}/{session}"))?;
                let _ = sys::unlinkat(dir.as_raw_fd(), OsStr::new("nft-add.rules"), 0);
                sys::create_file(
                    dir.as_raw_fd(),
                    OsStr::new("nft-add.rules"),
                    script.as_bytes(),
                    0o600,
                )
            })();
            let path = self
                .settings
                .run_dir
                .join(app)
                .join(session)
                .join("nft-add.rules");
            let done = file.is_ok()
                && self
                    .exec(
                        &[
                            ip.to_string(),
                            "netns".into(),
                            "exec".into(),
                            netns_name(session),
                            self.tool(&NFT_PATHS).unwrap_or_default(),
                            "-f".into(),
                            shown(&path),
                        ],
                        QUERY_WAIT,
                    )
                    .ok();
            ok &= done;
        }
        let deny = netrules::ip_address_deny(sets);
        if sets.check_length().is_err() {
            return false;
        }
        for (role, value) in [
            (Role::Net, deny.clone()),
            (Role::Browser, deny),
            (Role::Stream, stream_deny(hosts)),
        ] {
            let set = self.exec(
                &[
                    SYSTEMCTL.into(),
                    "set-property".into(),
                    "--runtime".into(),
                    unit_name(session, role),
                    format!("IPAddressDeny={value}"),
                ],
                QUERY_WAIT,
            );
            ok &= set.ok();
        }
        ok
    }

    /// The session's downloads and its account's profile, measured at most
    /// every [`USAGE_TTL`]; the last measurement in between. A measurement
    /// runs on a thread of its own: the call waits for it until `until`, and
    /// then answers with the last numbers (none before the first), marked
    /// stale; the thread finishes and the next call finds its numbers.
    fn usage(&self, id: &str, record: &Record, until: Instant) -> (Option<Usage>, bool) {
        let fresh = |u: &Usage| u.at.elapsed() < USAGE_TTL;
        {
            let mut m = record.measure.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(u) = m.last.filter(fresh) {
                return (Some(u), false);
            }
            if !m.running {
                m.running = true;
                let slot = record.measure.clone();
                let data = self.settings.data_dir.clone();
                let (app, user, id) = (record.app.clone(), record.user, id.to_string());
                let spawned = std::thread::Builder::new()
                    .name("session-usage".into())
                    .spawn(move || {
                        let usage = measure_usage(&data, &app, user, &id);
                        let mut m = slot.lock().unwrap_or_else(|e| e.into_inner());
                        m.running = false;
                        if let Some(usage) = usage {
                            m.last = Some(usage);
                        }
                    });
                if spawned.is_err() {
                    m.running = false;
                }
            }
        }
        loop {
            {
                let m = record.measure.lock().unwrap_or_else(|e| e.into_inner());
                if !m.running {
                    return match m.last {
                        Some(u) => (Some(u), !fresh(&u)),
                        None => (None, true),
                    };
                }
                if Instant::now() >= until {
                    return (m.last, true);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Removes `profile/cache` of an account by descriptor (nothing is
    /// followed, no mount crossed), what an older layout kept the disk cache
    /// in. Bounded like every removal; what is left goes at the next try.
    fn clear_profile_cache(&self, app: &str, user: u32) {
        let removed = (|| -> io::Result<bool> {
            let root = sys::open_dir(&self.settings.data_dir)?;
            let profile = sys::open_below(
                root.as_raw_fd(),
                &format!("apps/{app}/data/accounts/{user}/profile"),
            )?;
            remove_tree_all(&profile, OsStr::new("cache"), &mut { MAX_REMOVE_ENTRIES })
        })();
        match removed {
            Ok(true) => tracing::info!(app, user, "removed an old profile cache"),
            Ok(false) => tracing::warn!(app, user, "an old profile cache is not all removed"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(app, user, %e, "cannot remove an old profile cache"),
        }
    }

    /// Every loaded `rast-session-*` unit: `(session, role)`.
    fn loaded_units(&self) -> Vec<(String, Role)> {
        let listed = self.query(&[
            SYSTEMCTL,
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
            "--type=service",
            "rast-session-*.service",
        ]);
        if !listed.ok() {
            return Vec::new();
        }
        listed
            .text()
            .lines()
            .filter_map(|line| line.split_whitespace().next().and_then(parse_unit))
            .collect()
    }

    /// The app whose runtime or disk folder holds `session`, if one does.
    fn app_of(&self, session: &str) -> Option<String> {
        let has = |dir: &OwnedFd, rel: String| {
            sys::fstatat_nofollow(dir.as_raw_fd(), OsStr::new(&rel)).is_ok()
        };
        let ids = |dir: &OwnedFd| -> Vec<String> {
            sys::names_capped(dir.as_raw_fd(), MAX_NAMES)
                .map(|(names, _)| names)
                .unwrap_or_default()
                .into_iter()
                .filter_map(|a| a.into_string().ok())
                .filter(|a| crate::packages::manifest::is_id(a, 40))
                .collect()
        };
        if let Ok(run) = sys::open_dir(&self.settings.run_dir) {
            if let Some(app) = ids(&run)
                .into_iter()
                .find(|app| has(&run, format!("{app}/{session}")))
            {
                return Some(app);
            }
        }
        // The runtime folder is gone but the disk folder is not.
        let root = sys::open_dir(&self.settings.data_dir).ok()?;
        let apps = sys::open_below(root.as_raw_fd(), "apps").ok()?;
        ids(&apps)
            .into_iter()
            .find(|app| has(&apps, format!("{app}/{DISK_DIR}/{session}")))
    }

    /// The profile of an account, measured now (a bounded walk).
    fn profile_bytes(&self, app: &str, user: u32) -> Option<(u64, bool)> {
        let root = sys::open_dir(&self.settings.data_dir).ok()?;
        sys::open_below(
            root.as_raw_fd(),
            &format!("apps/{app}/data/accounts/{user}/profile"),
        )
        .ok()
        .map(tree_bytes)
    }

    /// Free and total bytes of the data folder's file system.
    fn data_disk(&self) -> Value {
        match self.disk_numbers() {
            Some((free, total)) => json!({"freeBytes": free, "totalBytes": total}),
            None => Value::Null,
        }
    }

    fn profile_limit(&self) -> u64 {
        #[cfg(test)]
        if let Some(limit) = *self
            .profile_limit_override
            .lock()
            .unwrap_or_else(|e| e.into_inner())
        {
            return limit;
        }
        PROFILE_LIMIT
    }

    fn disk_numbers(&self) -> Option<(u64, u64)> {
        #[cfg(test)]
        if let Some(numbers) = *self.disk_override.lock().unwrap_or_else(|e| e.into_inner()) {
            return Some(numbers);
        }
        let Ok(path) =
            std::ffi::CString::new(self.settings.data_dir.as_os_str().as_encoded_bytes())
        else {
            return None;
        };
        // SAFETY: a zeroed statvfs is a valid out-parameter; statvfs fills
        // it from a NUL terminated path.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
            return None;
        }
        let unit = st.f_frsize as u64;
        Some((
            (st.f_bavail as u64).saturating_mul(unit),
            (st.f_blocks as u64).saturating_mul(unit),
        ))
    }

    fn status(&self) -> Result<Value, Refusal> {
        // The slow work of this call ends at `until`.
        let until = Instant::now() + self.settings.timing.status_work;
        // Folders that would not go are tried again.
        self.retry_leftovers(Some(until));
        // The loaded session units first, the records after: a start or a
        // stop in between can only make a unit look unrecorded that is gone.
        let loaded = self.loaded_units();
        let records: Vec<(String, Record)> = self
            .lock()
            .records
            .iter()
            .map(|(id, r)| (id.clone(), r.clone()))
            .collect();
        let any_running = records.iter().any(|(_, r)| r.phase == Phase::Running);
        let ip = self.tool(&IP_PATHS);
        // The host's addresses and routes, read once for every session; an
        // unreadable or odd answer leaves the sessions' rules unapplied.
        let current = ip
            .as_deref()
            .filter(|_| any_running)
            .map(|ip| self.host_net(ip));
        let mut sessions = Vec::new();
        for (id, record) in records {
            let mut entry = json!({
                "session": id,
                "app": record.app,
                "user": record.user,
                "startedAt": record.started_at,
            });
            if record.phase == Phase::Starting {
                entry["state"] = json!("starting");
                sessions.push(entry);
                continue;
            }
            entry["state"] = json!("running");
            for role in Role::ALL {
                entry[role.as_str()] = json!(self.unit_state(&unit_name(&id, role)));
            }
            entry["endReason"] = json!(self.end_reason(&record.app, &id));
            let mut changed = false;
            // Fail closed: only a list that was read, understood and (when
            // it changed) applied counts as applied.
            let mut applied = false;
            if let (Some(ip), Some(Ok((host, routes))), Some(sets)) = (&ip, &current, &record.sets)
            {
                if let Ok(now) = netrules::deny_sets(host, routes) {
                    applied = true;
                    let add = netrules::additions(sets, &now);
                    let hosts: BTreeSet<IpAddr> =
                        record.hosts.union(&host_set(host)).copied().collect();
                    if !add.is_empty() || hosts != record.hosts {
                        changed = true;
                        let union = sets.union(&now);
                        applied = self.add_addresses(ip, &record.app, &id, &union, &add, &hosts);
                        if applied {
                            if let Some(r) = self.lock().records.get_mut(&id) {
                                r.sets = Some(union);
                                r.hosts = hosts;
                            }
                        }
                    }
                }
            }
            entry["addressesChanged"] = json!(changed);
            entry["addressesApplied"] = json!(applied);
            let (usage, stale) = self.usage(&id, &record, until);
            if let Some(usage) = usage {
                entry["downloadsBytes"] = json!(usage.downloads);
                entry["profileBytes"] = json!(usage.profile);
                entry["usageTruncated"] = json!(usage.truncated);
            }
            // Numbers older than a measuring period, or none yet: RAST may
            // not rely on them (its disk check waits for fresh ones).
            entry["usageStale"] = json!(stale);
            sessions.push(entry);
        }
        let mut answer = json!({"sessions": sessions});
        // Loaded `rast-session-*` units no record holds (a start that RAST
        // gave up on, a helper that lost its table): RAST stops them by name.
        let held = self.lock().records.clone();
        let mut unrecorded: BTreeMap<String, Vec<&'static str>> = BTreeMap::new();
        for (session, role) in &loaded {
            if !held.contains_key(session) {
                unrecorded
                    .entry(session.clone())
                    .or_default()
                    .push(role.as_str());
            }
        }
        answer["unrecorded"] = json!(unrecorded
            .into_iter()
            .map(|(session, units)| json!({
                "session": session,
                "app": self.app_of(&session).unwrap_or_else(|| "unknown".to_string()),
                "units": units,
            }))
            .collect::<Vec<_>>());
        answer["disk"] = self.data_disk();
        let leftovers: Vec<Value> = self
            .lock()
            .leftovers
            .iter()
            .map(|(app, session)| json!({"app": app, "session": session}))
            .collect();
        answer["leftovers"] = json!(leftovers);
        let requirements = self.requirements();
        answer["ready"] = requirements["ready"].clone();
        answer["requirements"] = requirements;
        Ok(answer)
    }

    // -------------------------------------------------------------- sweep

    /// At the helper's start: stops every session unit, deletes every
    /// session namespace and removes every session folder. No session of an
    /// earlier helper can be managed any more, so none is left running.
    pub fn sweep(&self) -> SweepReport {
        let mut report = SweepReport::default();
        let listed = self.query(&[
            SYSTEMCTL,
            "list-units",
            "--all",
            "--plain",
            "--no-legend",
            "--no-pager",
            "--type=service",
            "rast-session-*.service",
        ]);
        let mut units: Vec<(String, Role)> = Vec::new();
        if listed.ok() {
            for line in listed.text().lines() {
                if let Some((session, role)) = line.split_whitespace().next().and_then(parse_unit) {
                    units.push((session, role));
                }
            }
        }
        // The stream first, the net unit last.
        units.sort_by_key(|(_, role)| std::cmp::Reverse(Role::ALL.iter().position(|r| r == role)));
        for (session, role) in &units {
            match self.stop_unit(&unit_name(session, *role)) {
                Ok(()) => report.units += 1,
                Err(e) => {
                    tracing::warn!(session = %session, code = e.code, "a leftover session unit would not stop")
                }
            }
        }
        if let (Ok(read), Some(ip)) = (fs::read_dir(&self.settings.netns_dir), self.tool(&IP_PATHS))
        {
            for entry in read.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let ours = name
                    .strip_prefix("rast-")
                    .is_some_and(|s| super::SessionId::new(s).is_ok());
                if ours
                    && self
                        .exec(
                            &[ip.clone(), "netns".into(), "delete".into(), name],
                            QUERY_WAIT,
                        )
                        .ok()
                {
                    report.netns += 1;
                }
            }
        }
        report.folders += self.sweep_folders();
        self.retry_leftovers(None);
        tracing::info!(
            units = report.units,
            netns = report.netns,
            folders = report.folders,
            "swept leftover browser sessions"
        );
        report
    }

    /// Removes every session folder; what would not go joins the leftovers.
    fn sweep_folders(&self) -> usize {
        let mut removed = 0;
        let mut stuck: Vec<(String, String)> = Vec::new();
        let session_names = |fd: &OwnedFd| -> Vec<String> {
            sys::names_capped(fd.as_raw_fd(), MAX_NAMES)
                .unwrap_or_default()
                .0
                .into_iter()
                .filter_map(|n| n.into_string().ok())
                .filter(|n| super::SessionId::new(n.as_str()).is_ok())
                .collect()
        };
        // The runtime folders: `<run>/<app>/<session>`.
        if let Ok(run) = sys::open_dir(&self.settings.run_dir) {
            for app in sys::names_capped(run.as_raw_fd(), MAX_NAMES)
                .unwrap_or_default()
                .0
            {
                let Some(app) = app
                    .to_str()
                    .filter(|a| crate::packages::manifest::is_id(a, 40))
                else {
                    continue;
                };
                let Ok(dir) = sys::open_below(run.as_raw_fd(), app) else {
                    continue;
                };
                for session in session_names(&dir) {
                    if matches!(
                        remove_tree_all(&dir, OsStr::new(&session), &mut { MAX_REMOVE_ENTRIES }),
                        Ok(true)
                    ) {
                        removed += 1;
                    } else {
                        stuck.push((app.to_string(), session));
                    }
                }
            }
        }
        // The disk folders: `<data>/apps/<app>/sessions/<session>`.
        if let Ok(root) = sys::open_dir(&self.settings.data_dir) {
            if let Ok(apps_dir) = sys::open_below(root.as_raw_fd(), "apps") {
                for app in sys::names_capped(apps_dir.as_raw_fd(), MAX_NAMES)
                    .unwrap_or_default()
                    .0
                {
                    let Some(app) = app
                        .to_str()
                        .filter(|a| crate::packages::manifest::is_id(a, 40))
                    else {
                        continue;
                    };
                    let Ok(sessions) =
                        sys::open_below(apps_dir.as_raw_fd(), &format!("{app}/{DISK_DIR}"))
                    else {
                        continue;
                    };
                    for session in session_names(&sessions) {
                        if matches!(
                            remove_tree_all(&sessions, OsStr::new(&session), &mut {
                                MAX_REMOVE_ENTRIES
                            }),
                            Ok(true)
                        ) {
                            removed += 1;
                        } else {
                            stuck.push((app.to_string(), session));
                        }
                    }
                }
            }
        }
        if !stuck.is_empty() {
            self.lock().leftovers.extend(stuck);
        }
        removed
    }
}

/// What the sweep removed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SweepReport {
    pub units: usize,
    pub netns: usize,
    pub folders: usize,
}

/// A session's folders as `start` made them.
struct Folders {
    rs: PathBuf,
    ds: PathBuf,
    /// The runtime folder, open.
    session_fd: OwnedFd,
    /// Its `config/`, open.
    config: OwnedFd,
    /// `st_dev` and `st_ino` of the cache folder, by descriptor.
    cache_id: (u64, u64),
}

/// What `session.json` says.
struct ConfigFiles<'a> {
    session: &'a str,
    width: u32,
    height: u32,
    scale: f64,
    locale: &'a str,
    timezone: &'a str,
    audio: bool,
    browser: &'a Browser,
    package_uid: u32,
    browser_uid: u32,
    stream_uid: u32,
    /// The profile and cache folders as the helper checked them: the browser
    /// program requires the mounted folders to be these (`profile-changed`).
    profile_id: (u64, u64),
    cache_id: (u64, u64),
}

impl ConfigFiles<'_> {
    /// Format 1: no secret, root-written, read by the browser program and
    /// the stream program.
    fn json(&self) -> Value {
        json!({
            "format": 1,
            "session": self.session,
            "kind": "browser",
            "width": self.width,
            "height": self.height,
            "scale": self.scale,
            "locale": self.locale,
            "timezone": self.timezone,
            "audio": self.audio,
            "browserPath": self.browser.path,
            "browserKind": match self.browser.kind() {
                BrowserKind::Chrome => "chrome",
                BrowserKind::Chromium => "chromium",
            },
            "packageUid": self.package_uid,
            "browserUid": self.browser_uid,
            "streamUid": self.stream_uid,
            "profileDev": self.profile_id.0,
            "profileIno": self.profile_id.1,
            "cacheDev": self.cache_id.0,
            "cacheIno": self.cache_id.1,
        })
    }
}

/// Loopback and link-local addresses: not an uplink's.
fn is_local(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(a) => a.is_loopback() || a.is_link_local(),
        IpAddr::V6(a) => a.is_loopback() || (a.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// `nftables v1.1.6 (Commodore Bullmoose #7)` → `1.1.6`.
pub fn nft_version(text: &str) -> Option<String> {
    let word = text.lines().next()?.split_whitespace().nth(1)?;
    let version = word.strip_prefix('v')?;
    let ok = !version.is_empty()
        && version.len() <= 16
        && version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && !version.starts_with('.');
    ok.then(|| version.to_string())
}

/// One folder of a walk: open, with the names not seen yet.
struct Frame {
    dir: OwnedFd,
    /// More names than the listing held (it is capped at [`MAX_NAMES`]).
    more: bool,
    /// Its name in the folder below it in the stack; `None` when that
    /// folder was let go (a tree deeper than [`MAX_OPEN_DIRS`]).
    name: Option<OsString>,
    todo: Vec<OsString>,
}

/// Removes `name` below `parent` with everything inside by descriptor: a link
/// is unlinked, never followed, and no mount is crossed. Names are bytes
/// (no UTF-8 is needed) and the walk keeps its own stack, so no depth makes
/// it fail. `budget` bounds the entries one call removes and the folders it
/// holds open: `Ok(true)` when everything is gone, `Ok(false)` when some of
/// it is left for another call (the budget ran out, or the tree is deeper
/// than [`MAX_OPEN_DIRS`] and its upper part waits).
#[cfg(test)]
fn remove_tree(parent: &OwnedFd, name: &OsStr, budget: &mut usize) -> io::Result<bool> {
    remove_tree_until(parent, name, budget, None)
}

/// [`remove_tree`] that also stops (`Ok(false)`) when `until` has passed.
fn remove_tree_until(
    parent: &OwnedFd,
    name: &OsStr,
    budget: &mut usize,
    until: Option<Instant>,
) -> io::Result<bool> {
    let st = match sys::fstatat_nofollow(parent.as_raw_fd(), name) {
        Ok(st) => st,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(e) => return Err(e),
    };
    if !sys::is(&st, libc::S_IFDIR) {
        sys::unlinkat(parent.as_raw_fd(), name, 0)?;
        return Ok(true);
    }
    let open = |dir: RawFd, name: &OsStr, own: Option<OsString>| -> io::Result<Frame> {
        let fd = sys::openat2(dir, name, sys::DIR_FLAGS, sys::STRICT)?;
        let (todo, more) = sys::names_capped(fd.as_raw_fd(), MAX_NAMES)?;
        Ok(Frame {
            dir: fd,
            more,
            name: own,
            todo,
        })
    };
    let mut complete = true;
    let mut stack = vec![open(parent.as_raw_fd(), name, Some(name.to_os_string()))?];
    while let Some(top) = stack.last_mut() {
        let Some(child) = top.todo.pop() else {
            if top.more {
                // The listing was capped: list what is left.
                let (todo, more) = sys::names_capped(top.dir.as_raw_fd(), MAX_NAMES)?;
                top.todo = todo;
                top.more = more;
                if !top.todo.is_empty() {
                    continue;
                }
            }
            // Empty: take it away, from the folder below it.
            let Some(done) = stack.pop() else { break };
            if let Some(own) = &done.name {
                let above = stack
                    .last()
                    .map_or(parent.as_raw_fd(), |f| f.dir.as_raw_fd());
                drop(done.dir);
                sys::unlinkat(above, own, libc::AT_REMOVEDIR)?;
            }
            continue;
        };
        if *budget == 0 || until.is_some_and(|u| Instant::now() >= u) {
            return Ok(false);
        }
        *budget -= 1;
        let st = match sys::fstatat_nofollow(top.dir.as_raw_fd(), &child) {
            Ok(st) => st,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !sys::is(&st, libc::S_IFDIR) {
            sys::unlinkat(top.dir.as_raw_fd(), &child, 0)?;
            continue;
        }
        let frame = open(top.dir.as_raw_fd(), &child, Some(child.clone()))?;
        if stack.len() >= MAX_OPEN_DIRS {
            // Too deep to keep every folder open: let the upper half go. The
            // folders above stay for the next pass, which then starts
            // below what this one emptied.
            complete = false;
            stack.drain(..MAX_OPEN_DIRS / 2);
            if let Some(bottom) = stack.first_mut() {
                bottom.name = None;
            }
        }
        stack.push(frame);
    }
    Ok(complete)
}

/// [`remove_tree`] again and again while the passes make progress and the
/// budget lasts: a tree deeper than [`MAX_OPEN_DIRS`] takes several passes.
fn remove_tree_all(parent: &OwnedFd, name: &OsStr, budget: &mut usize) -> io::Result<bool> {
    remove_tree_all_until(parent, name, budget, None)
}

/// [`remove_tree_all`] that also gives up when `until` has passed.
fn remove_tree_all_until(
    parent: &OwnedFd,
    name: &OsStr,
    budget: &mut usize,
    until: Option<Instant>,
) -> io::Result<bool> {
    loop {
        if remove_tree_until(parent, name, budget, until)? {
            return Ok(true);
        }
        // Every pass that does not finish removed at least the folder it
        // ended in, and every entry costs budget: this ends.
        if *budget == 0 || until.is_some_and(|u| Instant::now() >= u) {
            return Ok(false);
        }
    }
}

/// The measurement of a session's downloads and its account's profile.
fn measure_usage(data: &Path, app: &str, user: u32, id: &str) -> Option<Usage> {
    let root = sys::open_dir(data).ok()?;
    let walk = |rel: String| {
        sys::open_below(root.as_raw_fd(), &rel)
            .map(tree_bytes)
            .unwrap_or((0, false))
    };
    let downloads = walk(format!("apps/{app}/{DISK_DIR}/{id}/downloads"));
    let profile = walk(format!("apps/{app}/data/accounts/{user}/profile"));
    Some(Usage {
        at: Instant::now(),
        downloads: downloads.0,
        profile: profile.0,
        truncated: downloads.1 || profile.1,
    })
}

/// What the files below a folder take on disk, links never followed and no
/// mount crossed; `(bytes, truncated)`. More than [`MAX_MEASURE_ENTRIES`]
/// entries in all, or a tree deeper than [`MAX_OPEN_DIRS`], stop the walk
/// early: `truncated`. One folder of any number of names is no reason.
fn tree_bytes(dir: OwnedFd) -> (u64, bool) {
    tree_bytes_capped(dir, MAX_MEASURE_ENTRIES)
}

/// [`tree_bytes`] with its own entry cap.
///
/// Every folder is read as a stream (its `ReadDir` stays in the walk's stack),
/// so a folder of any number of names costs no more memory than its depth:
/// memory is proportional to the depth, and only the entry cap (and the depth
/// cap) counts as truncated.
fn tree_bytes_capped(dir: OwnedFd, cap: usize) -> (u64, bool) {
    let mut bytes = 0u64;
    let mut seen = 0usize;
    let mut truncated = false;
    let listing = |fd: &OwnedFd| fs::read_dir(format!("/proc/self/fd/{}", fd.as_raw_fd())).ok();
    // Whatever cannot be read is not counted, so it is not "small": the
    // walk says truncated and RAST treats it as over the limit.
    let Some(first) = listing(&dir) else {
        return (0, true);
    };
    let mut stack = vec![(dir, first)];
    loop {
        let depth = stack.len();
        let Some((fd, entries)) = stack.last_mut() else {
            break;
        };
        let Some(entry) = entries.next() else {
            stack.pop();
            continue;
        };
        let Ok(entry) = entry else {
            truncated = true;
            continue;
        };
        let child = entry.file_name();
        seen += 1;
        if seen > cap {
            truncated = true;
            break;
        }
        let st = match sys::fstatat_nofollow(fd.as_raw_fd(), &child) {
            Ok(st) => st,
            // Gone since it was listed: nothing to count.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                truncated = true;
                continue;
            }
        };
        bytes = bytes.saturating_add((st.st_blocks.max(0) as u64).saturating_mul(512));
        if !sys::is(&st, libc::S_IFDIR) {
            continue;
        }
        if depth >= MAX_OPEN_DIRS {
            truncated = true;
            continue;
        }
        let sub = match sys::openat2(fd.as_raw_fd(), &child, sys::DIR_FLAGS, sys::STRICT) {
            Ok(sub) => sub,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                truncated = true;
                continue;
            }
        };
        let Some(entries) = listing(&sub) else {
            truncated = true;
            continue;
        };
        stack.push((sub, entries));
    }
    (bytes, truncated)
}

// ---------------------------------------------------- the host's instance

static HOST_SESSIONS: Mutex<Option<Arc<Sessions>>> = Mutex::new(None);

/// The root helper's session side: loaded on the first use (RAST's config,
/// RAST's account) and kept until the helper restarts.
fn host_sessions() -> Result<Arc<Sessions>, Refusal> {
    let mut slot = HOST_SESSIONS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sessions) = &*slot {
        return Ok(sessions.clone());
    }
    let sessions = Arc::new(
        Sessions::system()
            .map_err(|e| Refusal::new("unavailable", format!("browser sessions: {e}")))?,
    );
    *slot = Some(sessions.clone());
    Ok(sessions)
}

/// Do `action` on this machine (the root helper's launcher calls it).
pub async fn serve_host(action: SessionAction) -> Result<Value, Refusal> {
    serve_with(host_sessions()?, action).await
}

/// Do `action` with `sessions`, off the async threads.
pub async fn serve_with(sessions: Arc<Sessions>, action: SessionAction) -> Result<Value, Refusal> {
    tokio::task::spawn_blocking(move || sessions.serve(action))
        .await
        .map_err(|_| Refusal::new("failed", "the session action stopped unexpectedly"))?
}

/// The sweep of the helper's start, off the async threads. Failures are
/// logged; the helper serves either way.
pub async fn sweep_host() {
    let result = tokio::task::spawn_blocking(|| {
        host_sessions()
            .map(|sessions| sessions.sweep())
            .map_err(|r| r.message)
    })
    .await;
    match result {
        Ok(Ok(_)) => {}
        Ok(Err(why)) => tracing::warn!(%why, "no sweep of leftover browser sessions"),
        Err(_) => tracing::warn!("the sweep of leftover browser sessions stopped unexpectedly"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::terminal::{
        AccountId, EncoderApi, EncoderDevice, EncoderElement, Executable, Locale, PackageId,
        SessionId, SessionKind, SessionScale, Timezone, VersionText,
    };
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};

    pub(crate) const SESSION: &str = "s3f9a0c41d2b7e655";
    /// The creation stamp of the fixture's account.
    pub(crate) const STAMP: u64 = 1_780_000_000_000;
    const OTHER: &str = "s0b6e2d94a1c7f310";
    const THIRD: &str = "s1111111111111111";

    fn euid() -> u32 {
        // SAFETY: geteuid never fails.
        unsafe { libc::geteuid() }
    }

    fn egid() -> u32 {
        // SAFETY: getegid never fails.
        unsafe { libc::getegid() }
    }

    fn fixture_file(name: &str) -> String {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/sessions")
            .join(name);
        fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    /// The tap as `ip -j addr show dev tap0` reports it once pasta is done.
    const TAP: &str = r#"[{"ifname":"tap0","addr_info":[
        {"family":"inet","local":"192.0.2.10","prefixlen":24},
        {"family":"inet6","local":"fe80::1","prefixlen":64}]}]"#;
    /// Only the link-local address: pasta has not configured the tap yet.
    const TAP_EARLY: &str = r#"[{"ifname":"tap0","addr_info":[
        {"family":"inet6","local":"fe80::1","prefixlen":64}]}]"#;

    #[derive(Default)]
    struct Script {
        accounts: BTreeMap<String, Account>,
        /// Every program run and every holder event, in order.
        log: Vec<String>,
        /// Units started and not stopped, with `.service`.
        units: BTreeSet<String>,
        /// Units whose `ActiveState` is `failed`.
        dead: BTreeSet<String>,
        sockets: Vec<UnixListener>,
        /// An argument list that starts with one of these fails.
        fail: Vec<String>,
        addr_json: String,
        route4_json: String,
        route6_json: String,
        readback: String,
        tap_json: String,
        list_units: String,
        exec_start: String,
        make_cdp: bool,
        make_stream: bool,
        /// The text of every ruleset file `nft -f` was given.
        rules: Vec<String>,
        /// Where `ip netns add` puts a file.
        netns_dir: PathBuf,
        run_dir: PathBuf,
        /// `ip -j addr` answers these in turn, the last one for good.
        later_addr: Vec<String>,
        /// The uid and gid the last netns holder was asked to run as.
        holder_ids: Option<(u32, u32)>,
    }

    #[derive(Clone, Default)]
    pub(crate) struct FakeHost(Arc<Mutex<Script>>);

    impl FakeHost {
        fn with<T>(&self, f: impl FnOnce(&mut Script) -> T) -> T {
            f(&mut self.0.lock().unwrap())
        }
        pub(crate) fn log(&self) -> Vec<String> {
            self.with(|s| s.log.clone())
        }
        fn clear_log(&self) {
            self.with(|s| s.log.clear());
        }
        fn has_account(&self, name: &str) -> bool {
            self.with(|s| s.accounts.contains_key(name))
        }
        fn add_account(&self, account: Account) {
            self.with(|s| {
                s.accounts.insert(account.name.clone(), account);
            });
        }
        fn fail_on(&self, prefix: &str) {
            self.with(|s| s.fail.push(prefix.to_string()));
        }
        /// The position of the first log line that starts with `prefix`.
        fn at(&self, prefix: &str) -> Option<usize> {
            self.log().iter().position(|l| l.starts_with(prefix))
        }
        fn ruleset_files(&self) -> Vec<String> {
            self.with(|s| s.rules.clone())
        }
    }

    fn done(stdout: &str) -> apps::ExecOutput {
        apps::ExecOutput {
            status: Some(0),
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    fn failed(status: i32) -> apps::ExecOutput {
        apps::ExecOutput {
            status: Some(status),
            stdout: Vec::new(),
            stderr: b"fake refusal\n".to_vec(),
        }
    }

    impl Host for FakeHost {
        fn account(&self, name: &str) -> Option<Account> {
            self.with(|s| s.accounts.get(name).cloned())
        }

        fn exec(&self, argv: &[String], _wait: Duration) -> apps::ExecOutput {
            let mut s = self.0.lock().unwrap();
            let line = argv.join(" ");
            s.log.push(line.clone());
            if s.fail.iter().any(|f| line.starts_with(f.as_str())) {
                return failed(1);
            }
            let program = argv[0].as_str();
            if program == apps::USERADD {
                let name = argv.last().unwrap().clone();
                let comment = argv[argv.iter().position(|a| a == "--comment").unwrap() + 1].clone();
                s.accounts.insert(
                    name.clone(),
                    Account {
                        uid: euid(),
                        gid: egid(),
                        comment,
                        shell: apps::NOLOGIN.into(),
                        group: Some(name.clone()),
                        groups: vec![egid()],
                        name,
                    },
                );
                return done("");
            }
            if program == SYSTEMD_RUN {
                let unit = argv
                    .iter()
                    .find_map(|a| a.strip_prefix("--unit="))
                    .unwrap()
                    .to_string();
                let full = format!("{unit}.service");
                s.units.insert(full.clone());
                if let Some((session, role)) = parse_unit(&full) {
                    let sock = |dir: &str, file: &str| {
                        s.run_dir
                            .join("browser")
                            .join(&session)
                            .join(dir)
                            .join(file)
                    };
                    let path = match role {
                        Role::Browser if s.make_cdp => Some(sock("cdp", "cdp.sock")),
                        Role::Stream if s.make_stream => Some(sock("stream", "stream.sock")),
                        _ => None,
                    };
                    if let Some(path) = path {
                        let listener = UnixListener::bind(&path)
                            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
                        s.sockets.push(listener);
                    }
                }
                return done("");
            }
            if program == SYSTEMCTL {
                let unit = argv.last().unwrap().clone();
                return match argv[1].as_str() {
                    "show" => {
                        let property = argv[2].trim_start_matches("--property=");
                        let text = match property {
                            "ActiveState" if s.dead.contains(&unit) => "failed".to_string(),
                            "ActiveState" if s.units.contains(&unit) => "active".to_string(),
                            "ActiveState" => "inactive".to_string(),
                            "LoadState" if s.units.contains(&unit) => "loaded".to_string(),
                            "LoadState" => "not-found".to_string(),
                            "ExecStart" => s.exec_start.clone(),
                            _ => String::new(),
                        };
                        done(&format!("{text}\n"))
                    }
                    "stop" => {
                        if s.units.remove(&unit) {
                            done("")
                        } else {
                            failed(5)
                        }
                    }
                    "list-units" => done(&s.list_units.clone()),
                    _ => done(""),
                };
            }
            if program.ends_with("/nft") {
                return done("nftables v1.1.6 (Commodore Bullmoose #7)\n");
            }
            if program.ends_with("/ip") {
                let rest: Vec<&str> = argv[1..].iter().map(String::as_str).collect();
                return match rest.as_slice() {
                    ["-j", "addr"] => {
                        if s.later_addr.len() > 1 {
                            return done(&s.later_addr.remove(0));
                        }
                        let text = s
                            .later_addr
                            .first()
                            .cloned()
                            .unwrap_or_else(|| s.addr_json.clone());
                        done(&text)
                    }
                    ["-j", "-4", "route", "show", "table", "all"] => {
                        if s.route4_json.is_empty() {
                            failed(1)
                        } else {
                            done(&s.route4_json.clone())
                        }
                    }
                    ["-j", "-6", "route", "show", "table", "all"] => {
                        if s.route6_json.is_empty() {
                            failed(1)
                        } else {
                            done(&s.route6_json.clone())
                        }
                    }
                    ["netns", "add", ns] => {
                        fs::write(s.netns_dir.join(ns), b"").unwrap();
                        done("")
                    }
                    ["netns", "delete", ns] => {
                        if fs::remove_file(s.netns_dir.join(ns)).is_ok() {
                            done("")
                        } else {
                            failed(1)
                        }
                    }
                    ["-n", _, "-j", "addr", "show", "dev", "tap0"] => {
                        if s.tap_json.is_empty() {
                            failed(1)
                        } else {
                            done(&s.tap_json.clone())
                        }
                    }
                    ["netns", "exec", _, _, "-f", file] => {
                        let text = fs::read_to_string(file).unwrap();
                        s.rules.push(text);
                        done("")
                    }
                    ["netns", "exec", _, _, "-j", "list", "table", "inet", "rast"] => {
                        done(&s.readback.clone())
                    }
                    _ => done(""),
                };
            }
            done("")
        }
    }

    struct FakeHolder {
        log: Arc<Mutex<Script>>,
    }

    impl Holder for FakeHolder {
        fn pid(&self) -> u32 {
            4242
        }
    }

    impl Drop for FakeHolder {
        fn drop(&mut self) {
            self.log.lock().unwrap().log.push("holder end".into());
        }
    }

    struct FakeNetns(FakeHost);

    impl Netns for FakeNetns {
        fn hold(&self, name: &str, uid: u32, gid: u32) -> io::Result<Box<dyn Holder>> {
            let mut s = (self.0).0.lock().unwrap();
            s.log.push(format!("holder start {name}"));
            s.holder_ids = Some((uid, gid));
            drop(s);
            Ok(Box::new(FakeHolder {
                log: (self.0).0.clone(),
            }))
        }
    }

    pub(crate) struct Fixture {
        pub(crate) dir: tempfile::TempDir,
        pub(crate) sysroot: PathBuf,
        pub(crate) host: FakeHost,
        pub(crate) sessions: Sessions,
        _copy: tempfile::TempDir,
    }

    impl Fixture {
        fn data(&self, rel: &str) -> PathBuf {
            self.dir.path().join("data").join(rel)
        }
        fn run(&self, rel: &str) -> PathBuf {
            self.dir.path().join("r").join(rel)
        }
        fn netns(&self, rel: &str) -> PathBuf {
            self.dir.path().join("n").join(rel)
        }
        fn session_dir(&self, session: &str) -> PathBuf {
            self.run(&format!("browser/{session}"))
        }
        fn disk_dir(&self, session: &str) -> PathBuf {
            self.data(&format!("apps/browser/sessions/{session}"))
        }
        fn profile(&self) -> PathBuf {
            self.data("apps/browser/data/accounts/7/profile")
        }
        pub(crate) fn start(&self, session: &str) -> Result<Value, Refusal> {
            self.sessions.serve(action(session, |_| {}))
        }
        /// Nothing of the session is left: no folder, namespace or unit.
        fn assert_clean(&self, session: &str) {
            assert!(!self.session_dir(session).exists(), "runtime folder");
            assert!(!self.disk_dir(session).exists(), "disk folder");
            assert!(!self.netns(&netns_name(session)).exists(), "namespace");
            let units = self.host.with(|s| s.units.clone());
            assert!(units.iter().all(|u| !u.contains(session)), "{units:?}");
            assert!(!self.sessions.lock().records.contains_key(session));
        }
    }

    fn put(path: &Path, content: &[u8], mode: u32) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn account(name: &str, comment: &str) -> Account {
        Account {
            name: name.into(),
            uid: euid(),
            gid: egid(),
            comment: comment.into(),
            shell: apps::NOLOGIN.into(),
            group: Some(name.into()),
            groups: vec![egid()],
        }
    }

    pub(crate) fn fixture() -> Fixture {
        let (copy, sysroot) = crate::hardware::tests::copy_root("nvidia");
        let dir = tempfile::tempdir().unwrap();
        for sub in ["data", "r", "n", "storage"] {
            fs::create_dir_all(dir.path().join(sub)).unwrap();
        }
        // The machine: Chrome, the tools, the system's own facts.
        put(
            &sysroot.join("opt/google/chrome/chrome"),
            b"\x7fELF\x02\x01\x01\0program",
            0o755,
        );
        for tool in [
            "usr/bin/pasta",
            "usr/bin/Xvfb",
            "usr/sbin/nft",
            "usr/sbin/ip",
            "usr/bin/env",
            "usr/bin/pulseaudio",
            "usr/bin/apt-get",
            "usr/bin/dpkg-query",
        ] {
            put(&sysroot.join(tool), b"#!/bin/sh\n", 0o755);
        }
        put(
            &sysroot.join("etc/os-release"),
            b"ID=debian\nVERSION_ID=\"13\"\n",
            0o644,
        );
        put(
            &sysroot.join("etc/passwd"),
            b"root:x:0:0:root:/root:/bin/bash\nrast:x:998:998::/var/lib/rast:/usr/sbin/nologin\n",
            0o644,
        );
        put(
            &sysroot.join("etc/login.defs"),
            b"# the range of system users\nSYS_UID_MIN\t\t  100\nSYS_UID_MAX\t\t  999\n",
            0o644,
        );
        put(
            &sysroot.join("proc/meminfo"),
            b"MemTotal:       16000000 kB\nMemAvailable:    8000000 kB\n",
            0o644,
        );
        put(
            &sysroot.join("usr/share/zoneinfo/Europe/Berlin"),
            b"TZif2",
            0o644,
        );
        std::os::unix::fs::symlink("../Europe/Berlin", {
            fs::create_dir_all(sysroot.join("usr/share/zoneinfo/US")).unwrap();
            sysroot.join("usr/share/zoneinfo/US/Pacific")
        })
        .unwrap();
        // The app: its folders, its user, its package version.
        let app = dir.path().join("data/apps/browser");
        for sub in ["data/accounts/7", "sessions"] {
            fs::create_dir_all(app.join(sub)).unwrap();
        }
        fs::set_permissions(app.join("data"), fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(app.join("sessions"), fs::Permissions::from_mode(0o711)).unwrap();
        let version_dir = dir.path().join("data/packages/runtimes/rast-browser/0.1.0");
        put(
            &version_dir.join("bin/rast-browser-stream"),
            b"#!/bin/sh\n",
            0o755,
        );
        let version_dir = fs::canonicalize(&version_dir).unwrap();

        let host = FakeHost::default();
        host.with(|s| {
            s.addr_json = fixture_file("ip-addr.json");
            s.route4_json = fixture_file("ip-route4.json");
            s.route6_json = fixture_file("ip-route6.json");
            s.readback = fixture_file("nft-readback.json");
            s.tap_json = TAP.into();
            s.make_cdp = true;
            s.make_stream = true;
            s.netns_dir = dir.path().join("n");
            s.run_dir = dir.path().join("r");
            s.exec_start = format!(
                "{{ path={}/bin/rast-browser ; argv[]={0}/bin/rast-browser ; ignore_errors=no ; }}",
                version_dir.display()
            );
        });
        host.add_account(account("rast-app-browser", "RAST app browser"));

        let settings = SessionSettings {
            data_dir: dir.path().join("data"),
            storage_dir: dir.path().join("storage"),
            run_dir: dir.path().join("r"),
            netns_dir: dir.path().join("n"),
            root: sysroot.clone(),
            rules: Rules {
                uid_max: u32::MAX,
                not_uid: u32::MAX,
            },
            rast_uid: euid(),
            trusted_uid: euid(),
            nvidia: None,
            dev: DevCheck::Fixture(sysroot.clone()),
            own: Box::new(|| Ok(PathBuf::from("/usr/local/bin/rast"))),
            version_runner: Box::new(|argv: &[String]| {
                Some(match argv[1].as_str() {
                    "-S" => "google-chrome-stable: /opt/google/chrome/chrome\n".to_string(),
                    "-W" => "google-chrome-stable\t158.0.8127.36-1\n".to_string(),
                    _ => return None,
                })
            }),
            timing: Timing {
                uplink: Duration::from_millis(150),
                cdp: Duration::from_millis(150),
                stream: Duration::from_millis(150),
                poll: Duration::from_millis(5),
                run: Duration::from_secs(1),
                stop: Duration::from_secs(1),
                deadline: Duration::from_secs(30),
                status_work: Duration::from_secs(5),
            },
            min_available: MIN_AVAILABLE,
            owner_xattr: "user.rast.owner",
        };
        let sessions = Sessions::new(
            Box::new(host.clone()),
            Box::new(FakeNetns(host.clone())),
            settings,
        )
        .unwrap();
        Fixture {
            dir,
            sysroot,
            host,
            sessions,
            _copy: copy,
        }
    }

    /// What a start asks for, before a test changes a field.
    struct Params {
        width: u32,
        height: u32,
        user: u32,
        timezone: &'static str,
        stamp: u64,
        stream: &'static str,
        api: EncoderApi,
        element: EncoderElement,
        device: &'static str,
        audio: bool,
    }

    fn action(session: &str, change: impl FnOnce(&mut Params)) -> SessionAction {
        let mut p = Params {
            width: 1920,
            height: 1080,
            user: 7,
            timezone: "Europe/Berlin",
            stamp: STAMP,
            stream: "bin/rast-browser-stream",
            api: EncoderApi::Software,
            element: EncoderElement::X264enc,
            device: "cpu",
            audio: true,
        };
        change(&mut p);
        SessionAction::Start {
            app: crate::terminal::AppId::new("browser").unwrap(),
            package: PackageId::new("rast-browser").unwrap(),
            version: VersionText::new("0.1.0").unwrap(),
            session: SessionId::new(session).unwrap(),
            user: AccountId::new(p.user).unwrap(),
            user_stamp: crate::terminal::UserStamp::new(p.stamp).unwrap(),
            kind: SessionKind::Browser,
            width: p.width,
            height: p.height,
            scale: SessionScale::try_from(1.0).unwrap(),
            audio: p.audio,
            locale: Locale::new("en-US").unwrap(),
            timezone: Timezone::new(p.timezone).unwrap(),
            stream: Executable::new(p.stream).unwrap(),
            encoder: SessionEncoder {
                device: EncoderDevice::new(p.device).unwrap(),
                api: p.api,
                element: p.element,
            },
            limits: crate::resources::Limits::NONE,
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o7777
    }

    // ---------------------------------------------------------------- names

    #[test]
    fn user_names_fit_31_characters_and_stay_unique() {
        assert_eq!(browser_user_name("browser", 7), "rast-ses-browser-u7");
        assert_eq!(stream_user_name("browser", 3), "rast-ses-browser-s3");
        assert_eq!(net_user_name("browser", 3), "rast-ses-browser-n3");
        assert_eq!(
            net_comment("browser", 3),
            "RAST browser session network slot 3"
        );
        assert_eq!(
            browser_comment("browser", 7, STAMP),
            "RAST browser browser of account 7 created 1780000000000"
        );
        assert_eq!(stream_comment("browser", 3), "RAST browser stream slot 3");
        // A long app id shortens to rast-ses- and 12 hex characters.
        let long = "an-app-with-a-rather-long-identifier";
        for name in [
            browser_user_name(long, 2_147_483_647),
            stream_user_name(long, 0),
            net_user_name(long, 0),
        ] {
            assert!(name.len() <= 31, "{name}");
            assert!(name.starts_with("rast-ses-"), "{name}");
            assert!(name[9..].bytes().all(|b| b.is_ascii_hexdigit()), "{name}");
        }
        // Over a generated set, no two identities share a name.
        let mut seen = BTreeMap::new();
        let apps = ["browser", "b", "browser-two", "x-1", long, "rast-web"];
        for app in apps {
            for id in [1u32, 2, 7, 10, 11, 100, 1234567, 2_147_483_647] {
                let name = browser_user_name(app, id);
                assert!(
                    seen.insert(name.clone(), (app, "browser", id)).is_none(),
                    "{name}"
                );
            }
            for slot in 0..STREAM_SLOTS {
                let name = stream_user_name(app, slot);
                assert!(
                    seen.insert(name.clone(), (app, "stream", slot)).is_none(),
                    "{name}"
                );
                let name = net_user_name(app, slot);
                assert!(
                    seen.insert(name.clone(), (app, "net", slot)).is_none(),
                    "{name}"
                );
            }
        }
        // The units and the namespace carry the session id.
        assert_eq!(
            unit_name(SESSION, Role::Browser),
            "rast-session-s3f9a0c41d2b7e655-browser.service"
        );
        assert_eq!(netns_name(SESSION), "rast-s3f9a0c41d2b7e655");
        for role in Role::ALL {
            assert_eq!(
                parse_unit(&unit_name(SESSION, role)),
                Some((SESSION.into(), role))
            );
        }
        for bad in [
            "rast-session-s3f9a0c41d2b7e655-other.service",
            "rast-session-s3f9a0c41d2b7e65-net.service",
            "rast-session-S3F9A0C41D2B7E655-net.service",
            "rast-session-s3f9a0c41d2b7e655-net",
            "rast-app-browser.service",
        ] {
            assert_eq!(parse_unit(bad), None, "{bad}");
        }
    }

    // --------------------------------------------------------- golden argvs

    fn sample_paths() -> Paths {
        Paths {
            rs: "/run/rast-sessions/browser/s3f9a0c41d2b7e655".into(),
            ds: "/var/lib/rast/apps/browser/sessions/s3f9a0c41d2b7e655".into(),
            profile: "/var/lib/rast/apps/browser/data/accounts/7/profile".into(),
        }
    }

    fn strings(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// `-p` before each property.
    fn props(head: &[&str], properties: &[&str], tail: &[&str]) -> Vec<String> {
        let mut out = strings(head);
        for p in properties {
            out.push("-p".into());
            out.push(p.to_string());
        }
        out.extend(strings(tail));
        out
    }

    /// `IPAddressDeny=` as systemd 259's `systemd-run -p` and `systemctl
    /// set-property` parse it (measured 2026-12-08): one of its names alone,
    /// or prefixes only. A name in a list refuses the whole unit.
    fn assert_systemd_takes_ip_list(value: &str) {
        if ["any", "localhost", "link-local", "multicast"].contains(&value) {
            return;
        }
        for item in value.split(' ') {
            let (addr, len) = item.split_once('/').unwrap_or((item, ""));
            let ip: IpAddr = addr
                .parse()
                .unwrap_or_else(|_| panic!("{item:?} in {value:?}"));
            if !len.is_empty() {
                let max = if ip.is_ipv4() { 32 } else { 128 };
                assert!(
                    len.parse::<u8>().is_ok_and(|n| n <= max),
                    "{item:?} in {value:?}"
                );
            }
        }
    }

    /// The properties `systemd-run` (systemd 259) refuses before it makes a
    /// unit, none of them in `argv`: a name in an `IPAddressDeny=` list, two
    /// rules in one `SocketBindDeny=`.
    fn assert_systemd_run_takes(argv: &[String]) {
        for pair in argv.windows(2).filter(|w| w[0] == "-p") {
            let (key, value) = pair[1].split_once('=').unwrap();
            match key {
                "IPAddressDeny" | "IPAddressAllow" => assert_systemd_takes_ip_list(value),
                "SocketBindDeny" | "SocketBindAllow" => {
                    assert!(!value.contains(' '), "{}", pair[1])
                }
                _ => {}
            }
        }
    }

    #[test]
    fn the_net_unit_argv_is_fixed() {
        let pasta = netrules::pasta_args(4242).unwrap();
        let argv = net_unit_argv(&NetUnit {
            app: "browser",
            session: SESSION,
            user: "rast-ses-browser-n0",
            deny: "10.0.0.0/8 192.168.0.0/16 fc00::/7",
            pasta: &pasta,
        });
        let expected = props(
            &[
                "/usr/bin/systemd-run",
                "--quiet",
                "--collect",
                "--unit=rast-session-s3f9a0c41d2b7e655-net",
                "--expand-environment=no",
            ],
            &[
                "Description=RAST session s3f9a0c41d2b7e655 network",
                "BindsTo=rast-app-browser.service",
                "After=rast-app-browser.service",
                "Type=exec",
                "KillMode=control-group",
                "TimeoutStopSec=5",
                "Restart=no",
                "User=rast-ses-browser-n0",
                "Group=rast-ses-browser-n0",
                "AmbientCapabilities=CAP_SYS_ADMIN CAP_NET_ADMIN",
                "CapabilityBoundingSet=CAP_SYS_ADMIN CAP_NET_ADMIN",
                "NoNewPrivileges=yes",
                "ProtectSystem=strict",
                "ProtectHome=yes",
                "PrivateTmp=yes",
                "DevicePolicy=closed",
                "DeviceAllow=/dev/net/tun rw",
                "ProtectKernelModules=yes",
                "ProtectKernelLogs=yes",
                "ProtectControlGroups=yes",
                "ProtectProc=invisible",
                "ProtectHostname=yes",
                "RestrictNamespaces=net mnt ipc uts",
                "LockPersonality=yes",
                "RestrictRealtime=yes",
                "RestrictSUIDSGID=yes",
                "SystemCallArchitectures=native",
                "SystemCallFilter=~@clock @cpu-emulation @debug @keyring @module @obsolete @raw-io @reboot @swap bpf fanotify_init fanotify_mark io_uring_enter io_uring_register io_uring_setup open_by_handle_at pidfd_open process_vm_readv process_vm_writev userfaultfd",
                "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK",
                "IPAddressDeny=10.0.0.0/8 192.168.0.0/16 fc00::/7",
                "MemoryMax=256M",
                "TasksMax=16",
                "CPUWeight=50",
                "LimitCORE=0",
                "StandardOutput=null",
                "StandardError=journal",
            ],
            &[
                "--",
                "/usr/bin/pasta",
                "--config-net",
                "--netns",
                "/proc/4242/ns/net",
                "--no-netns-quit",
                "--foreground",
                "--quiet",
                "--ns-ifname",
                "tap0",
                "--map-host-loopback",
                "none",
                "--map-guest-addr",
                "none",
                "-t",
                "none",
                "-u",
                "none",
                "-T",
                "none",
                "-U",
                "none",
                "--no-dhcp",
                "--no-dhcpv6",
                "--no-ra",
            ],
        );
        assert_eq!(argv, expected);
        assert_systemd_run_takes(&argv);
    }

    fn chrome_browser() -> Browser {
        Browser {
            candidate: chrome::CANDIDATES[0],
            path: "/opt/google/chrome/chrome".into(),
            version: Some("158.0.8127.36".into()),
        }
    }

    #[test]
    fn the_browser_unit_argv_is_fixed() {
        let paths = sample_paths();
        let browser = chrome_browser();
        let argv = browser_unit_argv(&BrowserUnit {
            app: "browser",
            session: SESSION,
            user: "rast-ses-browser-u7",
            paths: &paths,
            deny: "10.0.0.0/8 192.168.0.0/16 fc00::/7",
            browser: &browser,
            timezone: "Europe/Berlin",
            data_dir: Path::new("/var/lib/rast"),
            storage_dir: Path::new("/srv/rast"),
            rast: Path::new("/usr/local/bin/rast"),
            limits: crate::resources::Limits::NONE,
        });
        let expected = props(
            &[
                "/usr/bin/systemd-run",
                "--quiet",
                "--collect",
                "--unit=rast-session-s3f9a0c41d2b7e655-browser",
                "--expand-environment=no",
            ],
            &[
                "Description=RAST browser session s3f9a0c41d2b7e655",
                "BindsTo=rast-session-s3f9a0c41d2b7e655-net.service",
                "After=rast-session-s3f9a0c41d2b7e655-net.service",
                "BindsTo=rast-app-browser.service",
                "After=rast-app-browser.service",
                "Type=exec",
                "KillMode=control-group",
                "TimeoutStopSec=10",
                "Restart=no",
                "User=rast-ses-browser-u7",
                "Group=rast-ses-browser-u7",
                "NetworkNamespacePath=/run/netns/rast-s3f9a0c41d2b7e655",
                "NoNewPrivileges=yes",
                "CapabilityBoundingSet=",
                "AmbientCapabilities=",
                "ProtectSystem=strict",
                "ProtectHome=tmpfs",
                "PrivateTmp=yes",
                "PrivateDevices=yes",
                "PrivateIPC=yes",
                "ProtectProc=invisible",
                "ProtectKernelTunables=yes",
                "ProtectKernelModules=yes",
                "ProtectKernelLogs=yes",
                "ProtectControlGroups=yes",
                "ProtectHostname=yes",
                "LockPersonality=yes",
                "RestrictRealtime=yes",
                "RestrictSUIDSGID=yes",
                "SystemCallArchitectures=native",
                "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK",
                "IPAddressDeny=10.0.0.0/8 192.168.0.0/16 fc00::/7",
                "TemporaryFileSystem=/run:mode=0755 /var:mode=0755 /srv /mnt /media /opt:mode=0755",
                "TemporaryFileSystem=/dev/shm:mode=1777,size=512M",
                "TemporaryFileSystem=/etc/opt:ro",
                "BindReadOnlyPaths=/opt/google/chrome -/var/cache/fontconfig",
                "BindReadOnlyPaths=/run/rast-sessions/browser/s3f9a0c41d2b7e655/config/policy:/etc/opt/chrome/policies/managed",
                "BindReadOnlyPaths=/run/rast-sessions/browser/s3f9a0c41d2b7e655/config/resolv.conf:/etc/resolv.conf /run/rast-sessions/browser/s3f9a0c41d2b7e655/config/hosts:/etc/hosts",
                "BindReadOnlyPaths=/run/rast-sessions/browser/s3f9a0c41d2b7e655/config/session.json:/run/session/session.json",
                "BindPaths=/run/rast-sessions/browser/s3f9a0c41d2b7e655/x11:/tmp/.X11-unix /run/rast-sessions/browser/s3f9a0c41d2b7e655/audio:/run/session/audio /run/rast-sessions/browser/s3f9a0c41d2b7e655/cdp:/run/session/cdp /run/rast-sessions/browser/s3f9a0c41d2b7e655/private:/run/session/private",
                "BindPaths=/var/lib/rast/apps/browser/data/accounts/7/profile:/run/session/profile /var/lib/rast/apps/browser/sessions/s3f9a0c41d2b7e655/downloads:/run/session/downloads /var/lib/rast/apps/browser/sessions/s3f9a0c41d2b7e655/cache:/run/session/cache",
                "BindReadOnlyPaths=/var/lib/rast/apps/browser/sessions/s3f9a0c41d2b7e655/uploads:/run/session/uploads",
                "NoExecPaths=/run/session/downloads /run/session/uploads /run/session/cache",
                "InaccessiblePaths=-/var/lib/rast -/srv/rast -/etc/rast -/etc/cloudflared -/etc/ssh -/etc/netplan -/etc/NetworkManager -/etc/wireguard -/boot -/etc/systemd -/etc/cron.d -/etc/crontab -/etc/sudoers.d -/etc/ssl/private -/usr/bin/xdg-open -/usr/bin/sudo -/usr/bin/pkexec",
                "UMask=0027",
                "LimitCORE=0",
                "CPUWeight=50",
                "Environment=HOME=/run/session/profile/home LANG=C.UTF-8 TZ=Europe/Berlin XDG_RUNTIME_DIR=/run/session/private",
                "StandardOutput=null",
                "StandardError=journal",
                "TasksMax=infinity",
            ],
            &["--", "/usr/local/bin/rast", "session", "browser"],
        );
        assert_eq!(argv, expected);
        assert_systemd_run_takes(&argv);

        // Chromium: its own folders, and no `/opt` bind.
        let chromium = Browser {
            candidate: chrome::CANDIDATES[1],
            path: "/usr/lib/chromium/chromium".into(),
            version: None,
        };
        let argv = browser_unit_argv(&BrowserUnit {
            browser: &chromium,
            ..BrowserUnit {
                app: "browser",
                session: SESSION,
                user: "rast-ses-browser-u7",
                paths: &paths,
                deny: "10.0.0.0/8",
                browser: &browser,
                timezone: "Europe/Berlin",
                data_dir: Path::new("/var/lib/rast"),
                storage_dir: Path::new("/srv/rast"),
                rast: Path::new("/usr/local/bin/rast"),
                limits: crate::resources::Limits::NONE,
            }
        });
        assert!(argv.contains(&"TemporaryFileSystem=/etc/chromium:ro".to_string()));
        assert!(argv.contains(&"BindReadOnlyPaths=-/var/cache/fontconfig".to_string()));
        assert!(argv
            .iter()
            .any(|a| a.ends_with(":/etc/chromium/policies/managed")));
    }

    #[test]
    fn a_session_gets_the_limits_administrators_chose() {
        let paths = sample_paths();
        let browser = chrome_browser();
        let limits = crate::resources::Limits {
            memory_mb: Some(4096),
            cpus: Some(2),
        };
        let argv = browser_unit_argv(&BrowserUnit {
            app: "browser",
            session: SESSION,
            user: "rast-ses-browser-u7",
            paths: &paths,
            deny: "10.0.0.0/8",
            browser: &browser,
            timezone: "Europe/Berlin",
            data_dir: Path::new("/var/lib/rast"),
            storage_dir: Path::new("/srv/rast"),
            rast: Path::new("/usr/local/bin/rast"),
            limits,
        });
        for p in [
            "MemoryHigh=3686M",
            "MemoryMax=4096M",
            "CPUQuota=200%",
            "TasksMax=infinity",
        ] {
            assert!(argv.contains(&p.to_string()), "{p}");
        }
        let nodes: Vec<String> = Vec::new();
        let argv = stream_unit_argv(&StreamUnit {
            limits,
            ..stream_unit(&paths, &nodes, None, None, "127.0.0.0/8")
        });
        assert!(argv.contains(&"MemoryMax=4096M".to_string()));
        assert!(argv.contains(&"CPUQuota=200%".to_string()));
        assert_systemd_run_takes(&argv);
    }

    fn stream_unit<'a>(
        paths: &'a Paths,
        nodes: &'a [String],
        group: Option<&'a str>,
        nvidia: Option<&'a str>,
        deny: &'a str,
    ) -> StreamUnit<'a> {
        StreamUnit {
            app: "browser",
            session: SESSION,
            user: "rast-ses-browser-s0",
            gpu_group: group,
            nodes,
            paths,
            deny,
            version_dir: Path::new("/var/lib/rast/packages/runtimes/rast-browser/0.1.0"),
            program: "bin/rast-browser-stream",
            env: "/usr/bin/env",
            nvidia_dir: nvidia,
            plugin_dir: Some("/usr/lib/x86_64-linux-gnu/gstreamer-1.0"),
            data_dir: Path::new("/var/lib/rast"),
            storage_dir: Path::new("/srv/rast"),
            limits: crate::resources::Limits::NONE,
        }
    }

    #[test]
    fn the_stream_unit_argv_is_fixed() {
        let paths = sample_paths();
        let nodes = strings(&["/dev/nvidiactl", "/dev/nvidia0", "/dev/nvidia-uvm"]);
        let hosts: BTreeSet<IpAddr> = ["192.0.2.10", "2001:db8:1:2::10"]
            .iter()
            .map(|s| s.parse().unwrap())
            .collect();
        let deny = stream_deny(&hosts);
        assert_eq!(
            deny,
            "127.0.0.0/8 ::1/128 169.254.0.0/16 fe80::/64 224.0.0.0/4 ff00::/8 192.0.2.10/32 2001:db8:1:2::10/128"
        );
        let nvidia = "/var/lib/rast/hardware/nvidia/595.112.07";
        let argv = stream_unit_argv(&stream_unit(
            &paths,
            &nodes,
            Some("render"),
            Some(nvidia),
            &deny,
        ));
        let expected = props(
            &[
                "/usr/bin/systemd-run",
                "--quiet",
                "--collect",
                "--unit=rast-session-s3f9a0c41d2b7e655-stream",
                "--expand-environment=no",
            ],
            &[
                "Description=RAST stream of session s3f9a0c41d2b7e655",
                "BindsTo=rast-session-s3f9a0c41d2b7e655-browser.service",
                "After=rast-session-s3f9a0c41d2b7e655-browser.service",
                "Type=exec",
                "KillMode=control-group",
                "TimeoutStopSec=5",
                "Restart=no",
                "User=rast-ses-browser-s0",
                "Group=rast-ses-browser-s0",
                "SupplementaryGroups=render",
                "NoNewPrivileges=yes",
                "CapabilityBoundingSet=",
                "AmbientCapabilities=",
                "ProtectSystem=strict",
                "ProtectHome=tmpfs",
                "PrivateTmp=yes",
                "PrivateIPC=yes",
                "PrivateDevices=yes",
                "BindPaths=/dev/nvidiactl",
                "DeviceAllow=/dev/nvidiactl rw",
                "BindPaths=/dev/nvidia0",
                "DeviceAllow=/dev/nvidia0 rw",
                "BindPaths=/dev/nvidia-uvm",
                "DeviceAllow=/dev/nvidia-uvm rw",
                "ProtectProc=invisible",
                "ProtectKernelTunables=yes",
                "ProtectKernelModules=yes",
                "ProtectKernelLogs=yes",
                "ProtectControlGroups=yes",
                "ProtectHostname=yes",
                "ProtectClock=yes",
                "RestrictNamespaces=yes",
                "LockPersonality=yes",
                "RestrictRealtime=yes",
                "RestrictSUIDSGID=yes",
                "SystemCallArchitectures=native",
                "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK",
                "IPAddressDeny=127.0.0.0/8 ::1/128 169.254.0.0/16 fe80::/64 224.0.0.0/4 ff00::/8 192.0.2.10/32 2001:db8:1:2::10/128",
                "SocketBindDeny=ipv4:tcp",
                "SocketBindDeny=ipv6:tcp",
                "TemporaryFileSystem=/run:mode=0755 /var:mode=0755 /srv /mnt /media /opt:mode=0755",
                "TemporaryFileSystem=/dev/shm:mode=1777,size=512M",
                "BindReadOnlyPaths=/run/rast-sessions/browser/s3f9a0c41d2b7e655/config/session.json:/run/session/session.json /run/rast-sessions/browser/s3f9a0c41d2b7e655/x11:/run/session/x11 /run/rast-sessions/browser/s3f9a0c41d2b7e655/audio:/run/session/audio",
                "BindPaths=/run/rast-sessions/browser/s3f9a0c41d2b7e655/stream:/run/session/stream",
                "BindReadOnlyPaths=/var/lib/rast/packages/runtimes/rast-browser/0.1.0:/run/session/package",
                "BindReadOnlyPaths=/var/lib/rast/hardware/nvidia/595.112.07",
                "InaccessiblePaths=-/var/lib/rast -/srv/rast -/etc/rast -/etc/cloudflared -/etc/ssh -/etc/netplan -/etc/NetworkManager -/etc/wireguard",
                "UMask=0007",
                "LimitCORE=0",
                "CPUWeight=100",
                "Environment=GST_PLUGIN_SYSTEM_PATH_1_0=/usr/lib/x86_64-linux-gnu/gstreamer-1.0 GST_PLUGIN_PATH_1_0= GST_REGISTRY_1_0=/tmp/gst-registry.bin",
                "Environment=LD_LIBRARY_PATH=/var/lib/rast/hardware/nvidia/595.112.07",
                "StandardOutput=null",
                "StandardError=journal",
                "SyslogIdentifier=rast-session-stream",
                "TasksMax=infinity",
            ],
            &[
                "--",
                "/usr/bin/env",
                "/run/session/package/bin/rast-browser-stream",
            ],
        );
        assert_eq!(argv, expected);
        assert_systemd_run_takes(&argv);

        // Software: no node, no group, no NVIDIA folder.
        let argv = stream_unit_argv(&stream_unit(&paths, &[], None, None, &deny));
        for gone in [
            "SupplementaryGroups",
            "BindPaths=/dev",
            "DeviceAllow",
            "LD_LIBRARY_PATH",
        ] {
            assert!(!argv.iter().any(|a| a.contains(gone)), "{gone}");
        }
        // The program is the manifest's, bound at /run/session/package.
        assert_eq!(
            argv.last().map(String::as_str),
            Some("/run/session/package/bin/rast-browser-stream")
        );
    }

    #[test]
    fn the_systemd_run_rules_refuse_what_systemd_259_refused() {
        // Both refused on the server ("Failed to parse ..."), 2026-12-08.
        let refused = |argv: Vec<String>| {
            std::panic::catch_unwind(|| assert_systemd_run_takes(&argv)).is_err()
        };
        assert!(refused(props(
            &[],
            &["IPAddressDeny=localhost link-local multicast 192.0.2.10/32"],
            &[]
        )));
        assert!(refused(props(
            &[],
            &["SocketBindDeny=ipv4:tcp ipv6:tcp"],
            &[]
        )));
        // Both taken.
        assert!(!refused(props(
            &[],
            &[
                "IPAddressDeny=localhost",
                "IPAddressDeny=127.0.0.0/8 ::1/128 192.0.2.10/32"
            ],
            &[]
        )));
        assert!(!refused(props(
            &[],
            &["SocketBindDeny=ipv4:tcp", "SocketBindDeny=ipv6:tcp"],
            &[]
        )));
    }

    #[test]
    fn the_stream_unit_denies_each_host_address_alone() {
        // The fixture's host: its LAN, a global IPv6 /64, Docker, Tailscale.
        let host = netrules::parse_ip_addr_json(&fixture_file("ip-addr.json")).unwrap();
        let hosts = host_set(&host);
        let deny = stream_deny(&hosts);
        let parts: Vec<&str> = deny.split(' ').collect();
        let fixed = STREAM_DENY_FIXED.len();
        assert_eq!(&parts[..fixed], STREAM_DENY_FIXED);
        // Each address of the host with a single-address prefix, never its
        // network (so clients on the LAN stay reachable).
        for h in &host {
            let single = format!("{}/{}", h.addr, if h.addr.is_ipv4() { 32 } else { 128 });
            assert!(parts.contains(&single.as_str()), "{single}");
        }
        assert!(parts[fixed..]
            .iter()
            .all(|p| p.ends_with("/32") || p.ends_with("/128")));
        // The only /64 is link-local's, never the host's global network.
        assert!(
            !deny.contains("192.0.2.0/24") && deny.matches("/64").count() == 1,
            "{deny}"
        );
        assert_systemd_takes_ip_list(&deny);
        // The browser and net units get the sets with prefixes.
        let sets = netrules::deny_sets(&host, &[]).unwrap();
        assert!(netrules::ip_address_deny(&sets).contains("192.0.2.0/24"));
    }

    /// The routes of `ip-route4.json` and `ip-route6.json`.
    fn sample_routes() -> Vec<HostRoute> {
        let mut routes =
            netrules::parse_ip_route_json(&fixture_file("ip-route4.json"), false).unwrap();
        routes
            .extend(netrules::parse_ip_route_json(&fixture_file("ip-route6.json"), true).unwrap());
        routes
    }

    // ------------------------------------------------------------ start/stop

    #[test]
    fn a_start_runs_the_ten_steps_in_order_and_a_stop_undoes_them() {
        let fx = fixture();
        let answer = fx.start(SESSION).unwrap();
        assert_eq!(answer["started"], true);
        assert_eq!(answer["browserUid"], euid());
        assert_eq!(answer["streamUid"], euid());
        assert_eq!(answer["audio"], true);
        assert_eq!(answer["browser"]["name"], "Google Chrome");
        assert_eq!(answer["browser"]["version"], "158.0.8127.36");

        // The order of the steps.
        let order = [
            "/usr/sbin/useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --comment RAST browser browser of account 7 created 1780000000000 rast-ses-browser-u7",
            "/usr/sbin/useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --comment RAST browser stream slot 0 rast-ses-browser-s0",
            "/usr/sbin/useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --comment RAST browser session network slot 0 rast-ses-browser-n0",
            "/usr/sbin/ip -j addr",
            "/usr/sbin/ip -j -4 route show table all",
            "/usr/sbin/ip -j -6 route show table all",
            "/usr/sbin/ip netns add rast-s3f9a0c41d2b7e655",
            "/usr/sbin/ip -n rast-s3f9a0c41d2b7e655 link set lo up",
            "/usr/sbin/ip netns exec rast-s3f9a0c41d2b7e655 /usr/sbin/nft -f ",
            "/usr/sbin/ip netns exec rast-s3f9a0c41d2b7e655 /usr/sbin/nft -j list table inet rast",
            "holder start rast-s3f9a0c41d2b7e655",
            "/usr/bin/systemd-run --quiet --collect --unit=rast-session-s3f9a0c41d2b7e655-net",
            "/usr/sbin/ip -n rast-s3f9a0c41d2b7e655 -j addr show dev tap0",
            "holder end",
            "/usr/bin/systemd-run --quiet --collect --unit=rast-session-s3f9a0c41d2b7e655-browser",
            "/usr/bin/systemd-run --quiet --collect --unit=rast-session-s3f9a0c41d2b7e655-stream",
        ];
        let mut from = 0;
        let log = fx.host.log();
        for step in order {
            let at = log[from..]
                .iter()
                .position(|l| l.starts_with(step))
                .unwrap_or_else(|| panic!("{step} is missing or out of order in {log:#?}"));
            from += at + 1;
        }
        // The holder runs as the slot's net user, so its pasta may open the
        // netns.
        let net = fx.host.account("rast-ses-browser-n0").unwrap();
        assert_ne!(net.uid, 0);
        assert_eq!(fx.host.with(|s| s.holder_ids), Some((net.uid, net.gid)));

        // The folders, owners and modes (the ids are the test user's).
        let rs = fx.session_dir(SESSION);
        assert_eq!(mode(&fx.run("browser")), 0o750);
        assert_eq!(mode(&rs), 0o711);
        for (dir, m) in [
            ("config", 0o755),
            ("x11", 0o2750),
            ("audio", 0o2750),
            ("cdp", 0o2750),
            ("stream", 0o2750),
            ("private", 0o700),
            ("config/policy", 0o755),
        ] {
            assert_eq!(mode(&rs.join(dir)), m, "{dir}");
        }
        for (file, m) in [
            ("config/session.json", 0o644),
            ("config/resolv.conf", 0o644),
            ("config/hosts", 0o644),
            ("config/policy/rast.json", 0o644),
            ("nft.rules", 0o600),
        ] {
            assert_eq!(mode(&rs.join(file)), m, "{file}");
        }
        let ds = fx.disk_dir(SESSION);
        assert_eq!(mode(&ds), 0o711);
        assert_eq!(mode(&ds.join("downloads")), 0o2770);
        assert_eq!(mode(&ds.join("uploads")), 0o2750);
        assert_eq!(mode(&fx.profile()), 0o700);

        // The files the units read.
        let session: Value =
            serde_json::from_str(&fs::read_to_string(rs.join("config/session.json")).unwrap())
                .unwrap();
        assert_eq!(session["format"], 1);
        assert_eq!(session["session"], SESSION);
        assert_eq!(
            (session["width"].clone(), session["height"].clone()),
            (json!(1920), json!(1080))
        );
        assert_eq!(session["browserPath"], "/opt/google/chrome/chrome");
        assert_eq!(session["browserKind"], "chrome");
        assert_eq!(session["audio"], true);
        assert_eq!(session["timezone"], "Europe/Berlin");
        assert_eq!(session["locale"], "en-US");
        assert_eq!(session["browserUid"], euid());
        assert_eq!(session["packageUid"], euid());
        assert_eq!(session["streamUid"], euid());
        assert!(session.get("token").is_none());
        assert_eq!(
            fs::read_to_string(rs.join("config/policy/rast.json")).unwrap(),
            chrome::policy_json()
        );
        assert_eq!(
            fs::read_to_string(rs.join("config/resolv.conf")).unwrap(),
            netrules::resolv_conf()
        );
        assert_eq!(
            fs::read_to_string(rs.join("config/hosts")).unwrap(),
            netrules::hosts_file()
        );

        // The ruleset the host's addresses made, loaded from root's file.
        let host = netrules::parse_ip_addr_json(&fixture_file("ip-addr.json")).unwrap();
        let sets = netrules::deny_sets(&host, &sample_routes()).unwrap();
        assert_eq!(fx.host.ruleset_files(), [netrules::ruleset(&sets)]);

        // The three units are the builders' output for what the helper found.
        let runs: Vec<Vec<String>> = log
            .iter()
            .filter(|l| l.starts_with(SYSTEMD_RUN))
            .map(|l| l.split(' ').map(String::from).collect())
            .collect();
        assert_eq!(runs.len(), 3);
        let paths = Paths {
            rs: rs.clone(),
            ds: ds.clone(),
            profile: fx.profile(),
        };
        let deny = netrules::ip_address_deny(&sets);
        let pasta = netrules::pasta_args(4242).unwrap();
        // (Split on spaces loses the values with spaces; compare the pieces
        // that matter and the unit names.)
        let net = net_unit_argv(&NetUnit {
            app: "browser",
            session: SESSION,
            user: "rast-ses-browser-n0",
            deny: &deny,
            pasta: &pasta,
        });
        assert!(log.iter().any(|l| *l == net.join(" ")));
        let browser = Browser {
            candidate: chrome::CANDIDATES[0],
            path: "/opt/google/chrome/chrome".into(),
            version: Some("158.0.8127.36".into()),
        };
        let data_dir = fx.data("");
        let storage = fx.dir.path().join("storage");
        let browser_argv = browser_unit_argv(&BrowserUnit {
            app: "browser",
            session: SESSION,
            user: "rast-ses-browser-u7",
            paths: &paths,
            deny: &deny,
            browser: &browser,
            timezone: "Europe/Berlin",
            data_dir: &fx.dir.path().join("data"),
            storage_dir: &storage,
            rast: Path::new("/usr/local/bin/rast"),
            limits: crate::resources::Limits::NONE,
        });
        let _ = data_dir;
        assert!(log.iter().any(|l| *l == browser_argv.join(" ")));
        let version_dir =
            fs::canonicalize(fx.data("packages/runtimes/rast-browser/0.1.0")).unwrap();
        let nodes: Vec<String> = Vec::new();
        let stream_argv = stream_unit_argv(&StreamUnit {
            plugin_dir: Some("/usr/lib/x86_64-linux-gnu/gstreamer-1.0"),
            ..stream_unit(&paths, &nodes, None, None, &stream_deny(&host_set(&host)))
        });
        let stream_argv = {
            // Same unit with this fixture's version folder and folders.
            let mut a = stream_argv;
            for item in a.iter_mut() {
                *item = item
                    .replace(
                        "/var/lib/rast/packages/runtimes/rast-browser/0.1.0",
                        version_dir.to_str().unwrap(),
                    )
                    .replace(
                        "-/var/lib/rast -/srv/rast",
                        &format!(
                            "-{} -{}",
                            fx.dir.path().join("data").display(),
                            storage.display()
                        ),
                    );
            }
            a
        };
        assert!(
            log.iter().any(|l| *l == stream_argv.join(" ")),
            "{stream_argv:?}\n{log:#?}"
        );
        for argv in [&net, &browser_argv, &stream_argv] {
            assert_systemd_run_takes(argv);
        }

        // The holder ended before the browser started; the table has it.
        assert!(fx.host.at("holder end").unwrap() < fx.host.at("/usr/bin/systemd-run --quiet --collect --unit=rast-session-s3f9a0c41d2b7e655-browser").unwrap());
        assert_eq!(fx.sessions.lock().records[SESSION].phase, Phase::Running);

        // Status: running, the sets unchanged, the nft version recorded.
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        let entry = &status["sessions"][0];
        assert_eq!(entry["session"], SESSION);
        assert_eq!(entry["state"], "running");
        for role in ["net", "browser", "stream"] {
            assert_eq!(entry[role], "active", "{role}");
        }
        assert_eq!(entry["endReason"], Value::Null);
        assert_eq!(entry["addressesChanged"], false);
        assert_eq!(entry["addressesApplied"], true);
        assert_eq!(status["ready"], true);
        assert_eq!(status["leftovers"], json!([]));
        assert_eq!(status["requirements"]["nft"]["version"], "1.1.6");
        assert_eq!(status["requirements"]["nft"]["tested"], NFT_TESTED);
        assert_eq!(status["requirements"]["nft"]["matchesTested"], true);
        assert_eq!(
            status["requirements"]["browser"]["version"],
            "158.0.8127.36"
        );
        assert_eq!(status["requirements"]["pulseaudio"]["state"], "ok");

        // Stop: the units from the last to the first, the namespace, both
        // folders; the profile and the users stay.
        fx.host.clear_log();
        assert_eq!(
            fx.sessions
                .serve(SessionAction::Stop {
                    app: crate::terminal::AppId::new("browser").unwrap(),
                    session: SessionId::new(SESSION).unwrap(),
                })
                .unwrap(),
            json!({"stopped": true})
        );
        let log = fx.host.log();
        let pos = |what: &str| {
            log.iter()
                .position(|l| l.contains(what))
                .unwrap_or_else(|| panic!("{what} in {log:#?}"))
        };
        assert!(
            pos("stop rast-session-s3f9a0c41d2b7e655-stream")
                < pos("stop rast-session-s3f9a0c41d2b7e655-browser")
        );
        assert!(
            pos("stop rast-session-s3f9a0c41d2b7e655-browser")
                < pos("stop rast-session-s3f9a0c41d2b7e655-net")
        );
        assert!(
            pos("stop rast-session-s3f9a0c41d2b7e655-net")
                < pos("netns delete rast-s3f9a0c41d2b7e655")
        );
        fx.assert_clean(SESSION);
        assert!(fx.profile().is_dir(), "the profile stays");
        assert!(fx.host.has_account("rast-ses-browser-u7"));
        assert!(fx.host.has_account("rast-ses-browser-s0"));
        assert!(fx.host.has_account("rast-ses-browser-n0"));
        // The run folder of the app stays; a second stop is harmless.
        fx.sessions
            .serve(SessionAction::Stop {
                app: crate::terminal::AppId::new("browser").unwrap(),
                session: SessionId::new(SESSION).unwrap(),
            })
            .unwrap();
    }

    #[test]
    fn a_session_without_pulseaudio_starts_without_sound() {
        let fx = fixture();
        fs::remove_file(fx.sysroot.join("usr/bin/pulseaudio")).unwrap();
        let answer = fx.start(SESSION).unwrap();
        assert_eq!(answer["audio"], false);
        let session: Value = serde_json::from_str(
            &fs::read_to_string(fx.session_dir(SESSION).join("config/session.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(session["audio"], false);
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["ready"], true, "sound is optional");
        assert_eq!(status["requirements"]["pulseaudio"]["state"], "missing");
        // The caller asked for no sound: audio false either way.
        let fx = fixture();
        let answer = fx
            .sessions
            .serve(action(SESSION, |p| p.audio = false))
            .unwrap();
        assert_eq!(answer["audio"], false);
    }

    #[test]
    fn the_leased_nodes_come_from_the_helpers_own_read() {
        // NVENC: the control node, the device's minor, uvm; the card's group.
        let fx = fixture();
        fx.sessions
            .serve(action(SESSION, |p| {
                p.api = EncoderApi::Nvenc;
                p.element = EncoderElement::Nvh264enc;
                p.device = "0000:01:00.0";
            }))
            .unwrap();
        let stream = fx
            .host
            .log()
            .into_iter()
            .find(|l| l.contains("--unit=rast-session-s3f9a0c41d2b7e655-stream"))
            .unwrap();
        for part in [
            "-p SupplementaryGroups=render",
            "-p BindPaths=/dev/nvidiactl -p DeviceAllow=/dev/nvidiactl rw",
            "-p BindPaths=/dev/nvidia0 -p DeviceAllow=/dev/nvidia0 rw",
            "-p BindPaths=/dev/nvidia-uvm -p DeviceAllow=/dev/nvidia-uvm rw",
        ] {
            assert!(stream.contains(part), "{part} in {stream}");
        }
        assert!(!stream.contains("renderD"), "NVENC needs no render node");
        assert!(
            stream.contains("GST_PLUGIN_SYSTEM_PATH_1_0=/usr/lib/x86_64-linux-gnu/gstreamer-1.0 ")
        );

        // VA-API: the render node of the Intel GPU.
        let fx = fixture();
        fx.sessions
            .serve(action(SESSION, |p| {
                p.api = EncoderApi::Vaapi;
                p.element = EncoderElement::Vah264enc;
                p.device = "0000:00:02.0";
            }))
            .unwrap();
        let stream = fx
            .host
            .log()
            .into_iter()
            .find(|l| l.contains("--unit=rast-session-s3f9a0c41d2b7e655-stream"))
            .unwrap();
        assert!(stream
            .contains("-p BindPaths=/dev/dri/renderD128 -p DeviceAllow=/dev/dri/renderD128 rw"));
        assert!(!stream.contains("nvidia"));

        // Software: no node at all.
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let stream = fx
            .host
            .log()
            .into_iter()
            .find(|l| l.contains("--unit=rast-session-s3f9a0c41d2b7e655-stream"))
            .unwrap();
        assert!(
            !stream.contains("BindPaths=/dev/")
                && !stream.contains("DeviceAllow")
                && !stream.contains("SupplementaryGroups")
        );
    }

    fn refused(fx: &Fixture, session: &str, change: impl FnOnce(&mut Params)) -> Refusal {
        fx.sessions.serve(action(session, change)).unwrap_err()
    }

    #[test]
    fn bad_values_are_refused_before_anything_is_made() {
        let fx = fixture();
        // A program that is a link leaving the version folder.
        fs::write(fx.dir.path().join("outside"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(
            fx.dir.path().join("outside"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            fx.dir.path().join("outside"),
            fx.data("packages/runtimes/rast-browser/0.1.0/bin/outside"),
        )
        .unwrap();
        for (what, refusal) in [
            ("odd width", refused(&fx, SESSION, |p| p.width = 1921)),
            ("small width", refused(&fx, SESSION, |p| p.width = 318)),
            ("big height", refused(&fx, SESSION, |p| p.height = 2162)),
            (
                "zone link",
                refused(&fx, SESSION, |p| p.timezone = "US/Pacific"),
            ),
            (
                "zone missing",
                refused(&fx, SESSION, |p| p.timezone = "Europe/Nowhere"),
            ),
            (
                "zone folder",
                refused(&fx, SESSION, |p| p.timezone = "Europe"),
            ),
            (
                "pairing",
                refused(&fx, SESSION, |p| {
                    p.api = EncoderApi::Nvenc;
                    p.device = "0000:01:00.0";
                }),
            ),
            (
                "software on a GPU",
                refused(&fx, SESSION, |p| p.device = "0000:01:00.0"),
            ),
            (
                "GPU on cpu",
                refused(&fx, SESSION, |p| {
                    p.api = EncoderApi::Nvenc;
                    p.element = EncoderElement::Nvh264enc;
                }),
            ),
            (
                "stream outside",
                refused(&fx, SESSION, |p| p.stream = "bin/outside"),
            ),
            (
                "stream missing",
                refused(&fx, SESSION, |p| p.stream = "bin/nothing"),
            ),
        ] {
            assert!(
                matches!(refusal.code, "bad_request" | "bad_device"),
                "{what}: {} {}",
                refusal.code,
                refusal.message
            );
        }
        // No GPU of that key, a node that is not there.
        let r = refused(&fx, SESSION, |p| {
            p.api = EncoderApi::Vaapi;
            p.element = EncoderElement::Vah264enc;
            p.device = "0000:0a:00.0";
        });
        assert_eq!(r.code, "bad_device");
        fs::remove_file(fx.sysroot.join("dev/dri/renderD128")).unwrap();
        let r = refused(&fx, SESSION, |p| {
            p.api = EncoderApi::Vaapi;
            p.element = EncoderElement::Vah264enc;
            p.device = "0000:00:02.0";
        });
        assert_eq!(r.code, "bad_device");
        // V4L2 keys are no encoder device at all.
        assert!(EncoderDevice::new("video11").is_err());
        // The package's server runs another version.
        fx.host
            .with(|s| s.exec_start = "{ path=/elsewhere/bin/x ; }".into());
        let r = refused(&fx, SESSION, |_| {});
        assert_eq!(r.code, "bad_request");
        // Nothing ran: no program, no folder.
        assert!(fx
            .host
            .log()
            .iter()
            .all(|l| !l.starts_with(apps::USERADD) && !l.contains("netns")));
        fx.assert_clean(SESSION);
        assert!(!fx.run("browser").exists());
    }

    #[test]
    fn a_missing_requirement_refuses_and_leaves_nothing() {
        for (remove, code) in [
            ("opt/google/chrome/chrome", "no_browser"),
            ("usr/bin/pasta", "no_pasta"),
            ("usr/bin/Xvfb", "no_xvfb"),
            ("usr/sbin/nft", "no_nft"),
            ("usr/sbin/ip", "no_ip"),
            ("usr/bin/env", "no_env"),
        ] {
            let fx = fixture();
            fs::remove_file(fx.sysroot.join(remove)).unwrap();
            let r = fx.start(SESSION).unwrap_err();
            assert_eq!(r.code, code, "{remove}: {}", r.message);
            fx.assert_clean(SESSION);
            assert!(fx.host.log().iter().all(|l| !l.starts_with(apps::USERADD)));
            // The status says what is missing and that it is not ready.
            let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
            assert_eq!(status["ready"], false, "{remove}");
        }
        // A script or a snap stub is no browser.
        let fx = fixture();
        put(
            &fx.sysroot.join("opt/google/chrome/chrome"),
            b"#!/bin/sh\n",
            0o755,
        );
        assert_eq!(fx.start(SESSION).unwrap_err().code, "no_browser");
        // A tool owned by someone else is not trusted.
        let mut fx = fixture();
        fx.sessions.settings.trusted_uid = euid().wrapping_add(1);
        assert_eq!(fx.start(SESSION).unwrap_err().code, "no_browser");
        let _ = &mut fx;
    }

    #[test]
    fn users_without_the_marker_are_never_taken() {
        for name in [
            browser_user_name("browser", 7),
            stream_user_name("browser", 0),
            net_user_name("browser", 0),
        ] {
            let fx = fixture();
            let mut stranger = account(&name, "someone else's user");
            stranger.comment = "a real person".into();
            fx.host.add_account(stranger);
            let r = fx.start(SESSION).unwrap_err();
            assert_eq!(r.code, "user_conflict", "{name}");
            assert!(!r.message.contains("a real person"));
            fx.assert_clean(SESSION);
        }
        // A marked user with a login shell is not adopted either.
        let fx = fixture();
        let mut login = account("rast-ses-browser-u7", &browser_comment("browser", 7, STAMP));
        login.shell = "/bin/bash".into();
        fx.host.add_account(login);
        assert_eq!(fx.start(SESSION).unwrap_err().code, "user_conflict");
        // The app's own user missing: the app has not been prepared.
        let fx = fixture();
        fx.host.with(|s| s.accounts.remove("rast-app-browser"));
        assert_eq!(fx.start(SESSION).unwrap_err().code, "not_prepared");
        fx.assert_clean(SESSION);
        // A marked user is adopted, nothing created.
        let fx = fixture();
        fx.host.add_account(account(
            "rast-ses-browser-u7",
            &browser_comment("browser", 7, STAMP),
        ));
        fx.start(SESSION).unwrap();
        let log = fx.host.log();
        assert!(!log
            .iter()
            .any(|l| l.ends_with("rast-ses-browser-u7") && l.starts_with(apps::USERADD)));
        // A user of the same id from another account (another stamp), and one
        // from before the stamp existed, are never taken.
        for comment in [
            browser_comment("browser", 7, STAMP + 1),
            "RAST browser browser of account 7".to_string(),
        ] {
            let fx = fixture();
            fx.host
                .add_account(account("rast-ses-browser-u7", &comment));
            let r = fx.start(SESSION).unwrap_err();
            assert_eq!(r.code, "user_conflict", "{comment}");
            fx.assert_clean(SESSION);
        }
    }

    #[test]
    fn the_profile_walk_refuses_what_it_cannot_trust() {
        let make = |fx: &Fixture| fx.profile();
        // The marker a profile of this account has beside it.
        let mark = |fx: &Fixture| {
            let token = "ab".repeat(16);
            set_token(&fx.profile(), &token);
            fs::write(
                fx.data("apps/browser/data/accounts/7/profile.owner"),
                format!("{STAMP} {token}\n"),
            )
            .unwrap()
        };
        // Missing `accounts/<id>`: the package has not made it.
        let fx = fixture();
        fs::remove_dir(fx.data("apps/browser/data/accounts/7")).unwrap();
        let r = fx.start(SESSION).unwrap_err();
        assert_eq!(r.code, "profile_owner", "{}", r.message);
        fx.assert_clean(SESSION);
        // A link in place of the profile.
        let fx = fixture();
        fs::create_dir_all(fx.data("elsewhere")).unwrap();
        std::os::unix::fs::symlink(fx.data("elsewhere"), make(&fx)).unwrap();
        assert_eq!(fx.start(SESSION).unwrap_err().code, "profile_owner");
        fx.assert_clean(SESSION);
        // A link in place of `accounts`.
        let fx = fixture();
        let data = fx.data("apps/browser/data");
        fs::rename(data.join("accounts"), fx.data("moved")).unwrap();
        std::os::unix::fs::symlink(fx.data("moved"), data.join("accounts")).unwrap();
        assert_eq!(fx.start(SESSION).unwrap_err().code, "profile_owner");
        fx.assert_clean(SESSION);
        // A profile with another mode.
        let fx = fixture();
        fs::create_dir(make(&fx)).unwrap();
        fs::set_permissions(make(&fx), fs::Permissions::from_mode(0o750)).unwrap();
        assert_eq!(fx.start(SESSION).unwrap_err().code, "profile_owner");
        fx.assert_clean(SESSION);
        // A file in place of the profile.
        let fx = fixture();
        fs::write(make(&fx), b"x").unwrap();
        assert_eq!(fx.start(SESSION).unwrap_err().code, "profile_owner");
        // A profile the browser user does not own, and a package folder the
        // package does not own: the owners are the test user's, so the
        // accounts are asked about other uids directly.
        let fx = fixture();
        fs::create_dir(make(&fx)).unwrap();
        fs::set_permissions(make(&fx), fs::Permissions::from_mode(0o700)).unwrap();
        mark(&fx);
        let package = account("rast-app-browser", "RAST app browser");
        let mut browser = account("rast-ses-browser-u7", &browser_comment("browser", 7, STAMP));
        assert!(fx
            .sessions
            .profile("browser", 7, STAMP, &package, &browser)
            .is_ok());
        browser.uid = euid().wrapping_add(5);
        let r = fx
            .sessions
            .profile("browser", 7, STAMP, &package, &browser)
            .unwrap_err();
        assert_eq!(r.code, "profile_owner");
        browser.uid = euid();
        let mut stranger = package.clone();
        stranger.uid = euid().wrapping_add(5);
        let r = fx
            .sessions
            .profile("browser", 7, STAMP, &stranger, &browser)
            .unwrap_err();
        assert_eq!(r.code, "profile_owner");
        // An existing profile of the right owner and mode is used as it is.
        let fx = fixture();
        fs::create_dir(make(&fx)).unwrap();
        fs::set_permissions(make(&fx), fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(make(&fx).join("kept"), b"x").unwrap();
        mark(&fx);
        fx.start(SESSION).unwrap();
        assert_eq!(fs::read(make(&fx).join("kept")).unwrap(), b"x");
        // Stopping keeps it.
        fx.sessions.stop("browser", SESSION).unwrap();
        assert_eq!(fs::read(make(&fx).join("kept")).unwrap(), b"x");
    }

    /// The owner attribute of a folder (what the fixture's helper sets).
    const TEST_XATTR: &str = "user.rast.owner";

    fn token_of(path: &Path) -> String {
        let fd = sys::open_dir(path).unwrap();
        let got = sys::fgetxattr(fd.as_raw_fd(), TEST_XATTR, 64)
            .unwrap()
            .expect("the folder carries the token");
        String::from_utf8(got).unwrap()
    }

    fn set_token(path: &Path, token: &str) {
        let fd = sys::open_dir(path).unwrap();
        sys::fsetxattr(fd.as_raw_fd(), TEST_XATTR, token.as_bytes()).unwrap();
    }

    fn marker_path(fx: &Fixture) -> PathBuf {
        fx.data("apps/browser/data/accounts/7/profile.owner")
    }

    #[test]
    fn a_new_profile_gets_the_owner_marker_and_an_old_one_must_match_it() {
        let fx = fixture();
        // The browser user of the id is made again for each account's start.
        let forget = || {
            fx.host.with(|s| {
                s.accounts.remove("rast-ses-browser-u7");
            })
        };
        fx.start(SESSION).unwrap();
        // A root-owned file beside the profile holds the account's stamp.
        let marker = marker_path(&fx);
        // The stamp, and the device and inode of the profile folder.
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            format!("{STAMP} {}\n", token_of(&fx.profile()))
        );
        assert_eq!(mode(&marker), 0o644);
        assert_eq!(fs::metadata(&marker).unwrap().uid(), euid());
        fx.sessions.stop("browser", SESSION).unwrap();
        // The same account again: the profile is used.
        fx.start(OTHER).unwrap();
        fx.sessions.stop("browser", OTHER).unwrap();
        // The id of a deleted account, now another account (another stamp):
        // its profile and its marker are not the new account's.
        forget();
        let r = fx
            .sessions
            .serve(action(THIRD, |p| p.stamp = STAMP + 1))
            .unwrap_err();
        assert_eq!(r.code, "user_conflict", "{}", r.message);
        assert!(r.message.contains("another account"), "{}", r.message);
        fx.assert_clean(THIRD);
        // A profile that lost its marker proves nothing.
        forget();
        fs::remove_file(&marker).unwrap();
        let r = fx.start(THIRD).unwrap_err();
        assert_eq!(r.code, "profile_unmarked", "{}", r.message);
        assert!(
            r.message.contains("administrator") && r.message.contains("remove the folder"),
            "{}",
            r.message
        );
        assert!(r.message.contains("accounts/7/profile"), "{}", r.message);
        fx.assert_clean(THIRD);
        // A marker with no profile (the profile was removed) of another
        // stamp refuses before a profile is made; of the same stamp it is
        // used.
        fs::remove_dir_all(fx.profile()).unwrap();
        fs::write(&marker, format!("{}\n", STAMP + 1)).unwrap();
        forget();
        let r = fx.start(THIRD).unwrap_err();
        assert_eq!(r.code, "user_conflict", "{}", r.message);
        assert!(!fx.profile().exists(), "no profile is made for a stranger");
        fs::write(&marker, format!("{STAMP}\n")).unwrap();
        forget();
        fx.start(THIRD).unwrap();
        assert!(fx.profile().is_dir());
        // A marker that is not a small file of ours, or not numbers.
        fx.sessions.stop("browser", THIRD).unwrap();
        let long = "9".repeat(65);
        for bad in ["not a stamp\n", "", "12 34\n", long.as_str()] {
            fs::write(&marker, bad).unwrap();
            let r = fx.start(THIRD).unwrap_err();
            assert_eq!(r.code, "profile_owner", "{bad:?}");
            fx.assert_clean(THIRD);
        }
        fs::remove_file(&marker).unwrap();
        fs::write(fx.dir.path().join("elsewhere"), format!("{STAMP}\n")).unwrap();
        std::os::unix::fs::symlink(fx.dir.path().join("elsewhere"), &marker).unwrap();
        assert_eq!(fx.start(THIRD).unwrap_err().code, "profile_owner");
    }

    #[test]
    fn a_profile_that_appears_between_the_look_and_the_make_is_never_adopted() {
        let fx = fixture();
        *fx.sessions.profile_race.lock().unwrap() = Some(Box::new(|profile: &Path| {
            // Someone else made it, with something inside.
            fs::create_dir(profile).unwrap();
            fs::write(profile.join("planted"), b"x").unwrap();
        }));
        let r = fx.start(SESSION).unwrap_err();
        assert_eq!(r.code, "profile_owner", "{}", r.message);
        assert!(r.message.contains("appeared"), "{}", r.message);
        fx.assert_clean(SESSION);
        // Not handed over. The marker (written first, so that a start cut
        // short never leaves a profile nobody can prove) holds the account's
        // stamp; the folder is still refused for its owner on every start.
        assert_eq!(fs::read(fx.profile().join("planted")).unwrap(), b"x");
        assert_eq!(
            fs::read_to_string(marker_path(&fx)).unwrap(),
            format!("{STAMP}\n")
        );
        *fx.sessions.profile_race.lock().unwrap() = None;
        let r = fx.start(OTHER).unwrap_err();
        assert_eq!(r.code, "profile_owner", "{}", r.message);
        fx.assert_clean(OTHER);
    }

    #[test]
    fn a_new_browser_user_needs_free_system_uids() {
        let fx = fixture();
        let passwd = |used: u32, min: u32| {
            (0..used)
                .map(|n| {
                    format!(
                        "u{n}:x:{}:{}::/nonexistent:/usr/sbin/nologin\n",
                        min + n,
                        min + n
                    )
                })
                .collect::<String>()
        };
        let set = |fx: &Fixture, used: u32| {
            put(
                &fx.sysroot.join("etc/passwd"),
                passwd(used, 100).as_bytes(),
                0o644,
            );
        };
        // 900 system uids (100 to 999): 800 used leaves exactly 100 free.
        set(&fx, 800);
        assert_eq!(fx.sessions.free_system_uids(), Ok(100));
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["requirements"]["systemUids"]["state"], "ok");
        assert_eq!(status["requirements"]["systemUids"]["free"], 100);
        fx.start(SESSION).unwrap();
        fx.sessions.stop("browser", SESSION).unwrap();
        // 801 used: 99 free. The user already made keeps working; a new
        // account's is refused with its own code, nothing made.
        set(&fx, 801);
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["requirements"]["systemUids"]["state"], "missing");
        assert_eq!(
            status["requirements"]["systemUids"]["code"],
            "no_system_uids"
        );
        assert_eq!(status["ready"], true, "it only stops new browser users");
        fx.start(OTHER).unwrap();
        fx.sessions.stop("browser", OTHER).unwrap();
        fs::create_dir_all(fx.data("apps/browser/data/accounts/8")).unwrap();
        let r = fx
            .sessions
            .serve(action(THIRD, |p| p.user = 8))
            .unwrap_err();
        assert_eq!(r.code, "no_system_uids", "{}", r.message);
        assert!(!fx.host.has_account("rast-ses-browser-u8"));
        fx.assert_clean(THIRD);
        // The range comes from login.defs; odd text falls back to 100-999.
        put(
            &fx.sysroot.join("etc/login.defs"),
            b"SYS_UID_MIN 200\nSYS_UID_MAX 399\n",
            0o644,
        );
        put(
            &fx.sysroot.join("etc/passwd"),
            passwd(150, 200).as_bytes(),
            0o644,
        );
        assert_eq!(fx.sessions.free_system_uids(), Ok(50));
        fx.sessions.check_system_uids().unwrap_err();
        put(
            &fx.sysroot.join("etc/login.defs"),
            b"SYS_UID_MIN lots\n",
            0o644,
        );
        assert_eq!(fx.sessions.free_system_uids(), Ok(750));
        fs::remove_file(fx.sysroot.join("etc/login.defs")).unwrap();
        assert_eq!(fx.sessions.free_system_uids(), Ok(750));
        // An unreadable account list refuses (fail closed).
        fs::remove_file(fx.sysroot.join("etc/passwd")).unwrap();
        let r = fx
            .sessions
            .serve(action(THIRD, |p| p.user = 8))
            .unwrap_err();
        assert_eq!(r.code, "no_system_uids");
        // A reversed range gives none.
        put(
            &fx.sysroot.join("etc/login.defs"),
            b"SYS_UID_MIN 500\nSYS_UID_MAX 300\n",
            0o644,
        );
        assert!(fx.sessions.free_system_uids().is_err());
    }

    #[test]
    fn a_failure_at_each_step_gives_its_code_and_undoes_in_reverse() {
        // (a prefix of the failing argument list, the refusal code)
        let cases: [(&str, &str); 10] = [
            ("/usr/sbin/ip -j addr", "addresses"),
            ("/usr/sbin/ip netns add", "netns_failed"),
            ("/usr/sbin/ip -n rast-s3f9a0c41d2b7e655 link set lo up", "netns_failed"),
            ("/usr/sbin/ip netns exec rast-s3f9a0c41d2b7e655 /usr/sbin/nft -f", "nft_failed"),
            ("/usr/sbin/ip netns exec rast-s3f9a0c41d2b7e655 /usr/sbin/nft -j", "nft_failed"),
            ("/usr/bin/systemd-run --quiet --collect --unit=rast-session-s3f9a0c41d2b7e655-net", "unit_failed"),
            ("/usr/bin/systemd-run --quiet --collect --unit=rast-session-s3f9a0c41d2b7e655-browser", "unit_failed"),
            ("/usr/bin/systemd-run --quiet --collect --unit=rast-session-s3f9a0c41d2b7e655-stream", "unit_failed"),
            ("/usr/sbin/useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --comment RAST browser stream", "failed"),
            ("/usr/sbin/useradd --system --user-group --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --comment RAST browser session network", "failed"),
        ];
        for (prefix, code) in cases {
            let fx = fixture();
            fx.host.fail_on(prefix);
            let r = fx.start(SESSION).unwrap_err();
            assert_eq!(r.code, code, "{prefix}: {}", r.message);
            fx.assert_clean(SESSION);
            // Reverse order: units last started first, then the namespace.
            let log = fx.host.log();
            let stops: Vec<&String> = log.iter().filter(|l| l.contains(" stop ")).collect();
            let roles: Vec<&str> = stops
                .iter()
                .filter_map(|l| l.rsplit('-').next())
                .map(|r| r.trim_end_matches(".service"))
                .collect();
            let ranks: Vec<usize> = roles
                .iter()
                .map(|r| {
                    ["stream", "browser", "net"]
                        .iter()
                        .position(|x| x == r)
                        .unwrap()
                })
                .collect();
            assert!(ranks.windows(2).all(|w| w[0] < w[1]), "{prefix}: {roles:?}");
            if let Some(ns) = fx.host.at("/usr/sbin/ip netns delete") {
                assert!(
                    stops.is_empty()
                        || log.iter().rposition(|l| l.contains(" stop ")).unwrap() < ns
                );
            }
        }

        // The table of a failed start is empty and a later start works.
        let fx = fixture();
        fx.host.fail_on("/usr/sbin/ip netns add");
        assert!(fx.start(SESSION).is_err());
        fx.host.with(|s| s.fail.clear());
        fx.start(SESSION).unwrap();

        // A failure of the stream unit stops the net and browser units too.
        let fx = fixture();
        fx.host.fail_on(
            "/usr/bin/systemd-run --quiet --collect --unit=rast-session-s3f9a0c41d2b7e655-stream",
        );
        fx.start(SESSION).unwrap_err();
        let log = fx.host.log();
        let a = log
            .iter()
            .position(|l| l.ends_with("stop rast-session-s3f9a0c41d2b7e655-stream.service"))
            .unwrap();
        let b = log
            .iter()
            .position(|l| l.ends_with("stop rast-session-s3f9a0c41d2b7e655-browser.service"))
            .unwrap();
        let c = log
            .iter()
            .position(|l| l.ends_with("stop rast-session-s3f9a0c41d2b7e655-net.service"))
            .unwrap();
        let d = log
            .iter()
            .position(|l| l.starts_with("/usr/sbin/ip netns delete"))
            .unwrap();
        assert!(a < b && b < c && c < d, "{log:#?}");
    }

    #[test]
    fn an_empty_or_odd_address_list_refuses() {
        for text in [
            "[]",
            "not json",
            r#"[{"ifname":"x","addr_info":[{"family":"inet","local":"999.1.1.1","prefixlen":8}]}]"#,
        ] {
            let fx = fixture();
            fx.host.with(|s| s.addr_json = text.into());
            let r = fx.start(SESSION).unwrap_err();
            assert_eq!(r.code, "addresses", "{text}");
            fx.assert_clean(SESSION);
        }
    }

    #[test]
    fn a_read_back_that_differs_refuses_the_start() {
        let fx = fixture();
        // An element of the first set missing.
        let mut value: Value = serde_json::from_str(&fixture_file("nft-readback.json")).unwrap();
        for item in value["nftables"].as_array_mut().unwrap() {
            if let Some(set) = item.get_mut("set") {
                if set["name"] == "deny4" {
                    set["elem"].as_array_mut().unwrap().pop();
                }
            }
        }
        fx.host.with(|s| s.readback = value.to_string());
        let r = fx.start(SESSION).unwrap_err();
        assert_eq!(r.code, "nft_mismatch", "{}", r.message);
        fx.assert_clean(SESSION);
        // Not nft's JSON at all.
        let fx = fixture();
        fx.host.with(|s| s.readback = "table inet rast {}".into());
        assert_eq!(fx.start(SESSION).unwrap_err().code, "nft_mismatch");
        fx.assert_clean(SESSION);
        // No unit was started with a ruleset that differs.
        assert!(fx.host.log().iter().all(|l| !l.starts_with(SYSTEMD_RUN)));
    }

    #[test]
    fn the_uplink_and_the_sockets_must_arrive() {
        // The tap has only its link-local address: pasta is not done.
        let fx = fixture();
        fx.host.with(|s| s.tap_json = TAP_EARLY.into());
        assert_eq!(fx.start(SESSION).unwrap_err().code, "uplink_failed");
        fx.assert_clean(SESSION);
        assert!(fx.host.at("holder end").is_some(), "the holder ended");
        // The tap does not exist.
        let fx = fixture();
        fx.host.with(|s| s.tap_json = String::new());
        assert_eq!(fx.start(SESSION).unwrap_err().code, "uplink_failed");
        fx.assert_clean(SESSION);
        // No control socket.
        let fx = fixture();
        fx.host.with(|s| s.make_cdp = false);
        assert_eq!(fx.start(SESSION).unwrap_err().code, "unit_failed");
        fx.assert_clean(SESSION);
        // The browser unit died: no waiting for the deadline.
        let fx = fixture();
        fx.host.with(|s| {
            s.make_cdp = false;
            s.dead
                .insert("rast-session-s3f9a0c41d2b7e655-browser.service".into());
        });
        assert_eq!(fx.start(SESSION).unwrap_err().code, "unit_failed");
        // No stream socket.
        let fx = fixture();
        fx.host.with(|s| s.make_stream = false);
        assert_eq!(fx.start(SESSION).unwrap_err().code, "unit_failed");
        fx.assert_clean(SESSION);
    }

    // ---------------------------------------------------------------- limits

    fn fixture_with_accounts(ids: &[u32]) -> Fixture {
        let fx = fixture();
        for id in ids {
            fs::create_dir_all(fx.data(&format!("apps/browser/data/accounts/{id}"))).unwrap();
        }
        fx
    }

    #[test]
    fn the_limits_hold_in_the_helper_too() {
        let fx = fixture_with_accounts(&[8, 9, 10, 11]);
        let start =
            |session: &str, user: u32| fx.sessions.serve(action(session, |p| p.user = user));
        start(SESSION, 7).unwrap();
        // One session per account and app.
        assert_eq!(start(OTHER, 7).unwrap_err().code, "session_exists");
        // The same session id twice: the namespace and folders exist.
        assert_eq!(start(SESSION, 8).unwrap_err().code, "exists");
        // Four on the server.
        start(OTHER, 8).unwrap();
        start(THIRD, 9).unwrap();
        start("s2222222222222222", 10).unwrap();
        assert_eq!(
            start("s3333333333333333", 11).unwrap_err().code,
            "too_many_sessions"
        );
        // Each runs on its own stream slot, with the slot's net user.
        for slot in 0..4 {
            assert!(
                fx.host.has_account(&stream_user_name("browser", slot)),
                "{slot}"
            );
            assert!(
                fx.host.has_account(&net_user_name("browser", slot)),
                "{slot}"
            );
        }
        // A refused start left no folder.
        assert!(!fx.session_dir("s3333333333333333").exists());
        // Stopping one frees its place and its slot.
        fx.sessions.stop("browser", OTHER).unwrap();
        start("s3333333333333333", 11).unwrap();
        assert_eq!(fx.sessions.slot_of("s3333333333333333"), 1);
    }

    #[test]
    fn two_starts_at_once_and_the_memory_floor() {
        let fx = fixture_with_accounts(&[8, 9]);
        // Two starts are in progress: a third waits.
        let one = fx.sessions.reserve("browser", OTHER, 8).unwrap();
        let two = fx.sessions.reserve("browser", THIRD, 9).unwrap();
        let r = fx.sessions.serve(action(SESSION, |_| {})).unwrap_err();
        assert_eq!(r.code, "busy");
        drop(two);
        drop(one);
        // Dropped reservations leave the table.
        assert!(fx.sessions.lock().records.is_empty());
        fx.start(SESSION).unwrap();

        // Below 3 GiB available: refused, nothing made.
        let fx = fixture();
        put(
            &fx.sysroot.join("proc/meminfo"),
            b"MemTotal: 16000000 kB\nMemAvailable: 3145727 kB\n",
            0o644,
        );
        let r = fx.start(SESSION).unwrap_err();
        assert_eq!(r.code, "low_memory");
        fx.assert_clean(SESSION);
        // Exactly 3 GiB passes; so does the floor of another size.
        put(
            &fx.sysroot.join("proc/meminfo"),
            b"MemTotal: 16000000 kB\nMemAvailable: 3145728 kB\n",
            0o644,
        );
        fx.start(SESSION).unwrap();
        // An unreadable /proc/meminfo is low memory (fail closed).
        let fx = fixture();
        fs::remove_file(fx.sysroot.join("proc/meminfo")).unwrap();
        assert_eq!(fx.start(SESSION).unwrap_err().code, "low_memory");
    }

    // ------------------------------------------------- status and sweeping

    #[test]
    fn a_new_host_address_is_added_to_every_set_and_unit() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        fx.host.clear_log();
        // A new address on the LAN card, and a second one: the list grows.
        let mut value: Value = serde_json::from_str(&fixture_file("ip-addr.json")).unwrap();
        for interface in value.as_array_mut().unwrap() {
            if interface["ifname"] == "eth1" {
                interface["addr_info"].as_array_mut().unwrap().push(json!({
                    "family": "inet", "local": "203.0.114.77", "prefixlen": 32
                }));
            }
        }
        fx.host.with(|s| s.later_addr = vec![value.to_string()]);
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        let entry = &status["sessions"][0];
        assert_eq!(entry["addressesChanged"], true);
        assert_eq!(entry["addressesApplied"], true);
        let log = fx.host.log();
        // The element goes into the namespace's set from a file.
        let rules = fx.host.ruleset_files();
        assert_eq!(rules.len(), 2, "{rules:?}");
        assert!(
            rules[1].starts_with("add element inet rast deny4 {"),
            "{}",
            rules[1]
        );
        assert!(rules[1].contains("203.0.114.77"));
        // All three units gain it: the stream unit alone, the others with sets.
        for role in ["net", "browser", "stream"] {
            let line = log
                .iter()
                .find(|l| {
                    l.contains(&format!(
                        "set-property --runtime rast-session-{SESSION}-{role}.service"
                    ))
                })
                .unwrap_or_else(|| panic!("{role} in {log:#?}"));
            assert!(line.contains("203.0.114.77"), "{line}");
        }
        let stream_line = log
            .iter()
            .find(|l| l.contains("-stream.service IPAddressDeny"))
            .unwrap();
        assert!(
            stream_line.contains("203.0.114.77/32")
                && stream_line.contains(&STREAM_DENY_FIXED.join(" "))
        );
        // Each value is one `systemctl set-property` takes.
        for line in log.iter().filter(|l| l.contains("set-property")) {
            let value = line.split_once("IPAddressDeny=").unwrap().1;
            assert_systemd_takes_ip_list(value);
        }
        // Asked again with the same list: nothing more.
        fx.host.clear_log();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["sessions"][0]["addressesChanged"], false);
        assert!(fx.host.log().iter().all(|l| !l.contains("set-property")));
        // The address is gone again: it stays denied (no change to apply).
        fx.host
            .with(|s| s.later_addr = vec![fixture_file("ip-addr.json")]);
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["sessions"][0]["addressesChanged"], false);
    }

    #[test]
    fn the_status_reports_a_session_that_ended_with_its_reason() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        fx.host.with(|s| {
            s.units
                .remove(&format!("rast-session-{SESSION}-browser.service"));
            s.dead.insert(format!("rast-session-{SESSION}-net.service"));
        });
        let private = fx.session_dir(SESSION).join("private");
        fs::write(private.join("end-reason"), "sandbox\n").unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        let entry = &status["sessions"][0];
        assert_eq!(entry["browser"], "inactive");
        assert_eq!(entry["net"], "failed");
        assert_eq!(entry["stream"], "active");
        assert_eq!(entry["endReason"], "sandbox");
        // Anything but letters and dashes is no reason.
        fs::remove_file(private.join("end-reason")).unwrap();
        fs::write(private.join("end-reason"), "https://example.org/secret").unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["sessions"][0]["endReason"], Value::Null);
        // A link is not followed.
        fs::remove_file(private.join("end-reason")).unwrap();
        fs::write(fx.dir.path().join("secret"), "crashed").unwrap();
        std::os::unix::fs::symlink(fx.dir.path().join("secret"), private.join("end-reason"))
            .unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["sessions"][0]["endReason"], Value::Null);
    }

    #[test]
    fn the_sweep_removes_what_no_session_can_own() {
        let fx = fixture();
        // Leftovers of an earlier helper: two sessions' folders, a namespace,
        // a run folder with a link and a mount-like file, and units.
        for session in [SESSION, OTHER] {
            fs::create_dir_all(fx.session_dir(session).join("cdp")).unwrap();
            fs::create_dir_all(fx.disk_dir(session).join("downloads")).unwrap();
            fs::write(fx.disk_dir(session).join("downloads/file.pdf"), b"x").unwrap();
            fs::write(fx.netns(&netns_name(session)), b"").unwrap();
        }
        fs::write(fx.netns("rast-ses-other"), b"").unwrap();
        fs::write(fx.netns("unrelated"), b"").unwrap();
        // A link inside a session folder is removed, its target is not.
        fs::write(fx.dir.path().join("precious"), b"keep").unwrap();
        std::os::unix::fs::symlink(
            fx.dir.path().join("precious"),
            fx.session_dir(SESSION).join("link"),
        )
        .unwrap();
        std::os::unix::fs::symlink(fx.dir.path(), fx.disk_dir(OTHER).join("up")).unwrap();
        // A folder that is not a session's stays.
        fs::create_dir_all(fx.run("browser/notes")).unwrap();
        fx.host.with(|s| {
            s.list_units = format!(
                "rast-session-{SESSION}-net.service loaded active running RAST\n\
                 rast-session-{SESSION}-browser.service loaded failed failed RAST\n\
                 rast-session-{SESSION}-stream.service loaded active running RAST\n\
                 rast-session-evil.service loaded active running x\n\
                 rast-app-browser.service loaded active running RAST app\n"
            );
            for role in ["net", "browser", "stream"] {
                s.units
                    .insert(format!("rast-session-{SESSION}-{role}.service"));
            }
        });
        let report = fx.sessions.sweep();
        assert_eq!(
            report,
            SweepReport {
                units: 3,
                netns: 2,
                folders: 4
            }
        );
        for session in [SESSION, OTHER] {
            assert!(!fx.session_dir(session).exists());
            assert!(!fx.disk_dir(session).exists());
            assert!(!fx.netns(&netns_name(session)).exists());
        }
        assert_eq!(fs::read(fx.dir.path().join("precious")).unwrap(), b"keep");
        assert!(fx.dir.path().join("data").is_dir());
        assert!(fx.run("browser/notes").is_dir());
        assert!(fx.netns("unrelated").exists() && fx.netns("rast-ses-other").exists());
        // The stream unit stopped first, the net unit last; only session
        // units were touched.
        let log = fx.host.log();
        let stops: Vec<&String> = log.iter().filter(|l| l.contains(" stop ")).collect();
        assert_eq!(stops.len(), 3, "{stops:?}");
        assert!(stops[0].ends_with("-stream.service") && stops[2].ends_with("-net.service"));
        assert!(log.iter().all(|l| !l.contains("rast-app-browser")));
        // The sweep leaves the profile and the app folder alone.
        assert!(fx.data("apps/browser/sessions").is_dir());
    }

    // ----------------------------------------------------------- the helper

    #[test]
    fn the_real_netns_holder_needs_a_namespace() {
        // Not root, and no namespace of that name: an error, no process.
        assert!(SystemNetns
            .hold("rast-s0000000000000000", 65534, 65534)
            .is_err());
        // Never as root.
        for (uid, gid) in [(0, 65534), (65534, 0)] {
            let error = SystemNetns
                .hold("rast-s0000000000000000", uid, gid)
                .err()
                .unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn the_status_reuses_the_browser_lookup_and_a_start_looks_again() {
        let fx = fixture();
        let status = |fx: &Fixture| fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status(&fx)["requirements"]["browser"]["state"], "ok");
        fs::remove_file(fx.sysroot.join("opt/google/chrome/chrome")).unwrap();
        // Within the TTL the status keeps its answer (the package manager is
        // not asked every ten seconds).
        assert_eq!(status(&fx)["requirements"]["browser"]["state"], "ok");
        // A start looks again and the next status follows it.
        assert_eq!(fx.start(SESSION).unwrap_err().code, "no_browser");
        let after = status(&fx);
        assert_eq!(after["requirements"]["browser"]["state"], "missing");
        assert_eq!(after["ready"], false);
    }

    #[test]
    fn requirements_name_what_is_missing_for_people() {
        let fx = fixture();
        for tool in ["usr/bin/pasta", "usr/sbin/nft"] {
            fs::remove_file(fx.sysroot.join(tool)).unwrap();
        }
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["ready"], false);
        let req = &status["requirements"];
        assert_eq!(req["pasta"]["code"], "no_pasta");
        assert_eq!(req["nft"]["code"], "no_nft");
        assert_eq!(req["browser"]["state"], "ok");
        assert!(req["pasta"]["message"].as_str().unwrap().contains("passt"));
        assert_eq!(status["sessions"], json!([]));
    }

    // ------------------------------------------- routes, fail closed, limits

    #[test]
    fn the_routes_of_every_table_join_the_deny_sets() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let log = fx.host.log();
        for asked in [
            "/usr/sbin/ip -j -4 route show table all",
            "/usr/sbin/ip -j -6 route show table all",
        ] {
            assert!(log.iter().any(|l| l == asked), "{asked}");
        }
        // A route over the LAN gateway, one in a VPN's table and an IPv6
        // /48 are denied like the local networks.
        let rules = &fx.host.ruleset_files()[0];
        for net in ["198.51.100.0/24", "203.0.113.64/26", "2001:db8:77::/48"] {
            assert!(rules.contains(net), "{net}");
        }
        let browser = log
            .iter()
            .find(|l| l.contains("--unit=rast-session-s3f9a0c41d2b7e655-browser"))
            .unwrap();
        assert!(browser.contains("IPAddressDeny=") && browser.contains("198.51.100.0/24"));
    }

    #[test]
    fn an_unreadable_or_odd_route_list_refuses_the_start() {
        for (what, route4, route6) in [
            ("no IPv4 answer", "", ""),
            ("not JSON", "default via 192.0.2.1", "[]"),
            (
                "an entry without a destination",
                r#"[{"dev":"eth0"}]"#,
                "[]",
            ),
            ("no routes at all", "[]", "[]"),
            ("an odd destination", r#"[{"dst":"192.0.2/24"}]"#, "[]"),
        ] {
            let fx = fixture();
            fx.host.with(|s| {
                s.route4_json = route4.into();
                s.route6_json = route6.into();
            });
            let r = fx.start(SESSION).unwrap_err();
            assert_eq!(r.code, "addresses", "{what}: {}", r.message);
            fx.assert_clean(SESSION);
            assert!(
                fx.host.log().iter().all(|l| !l.contains("netns add")),
                "{what}"
            );
        }
        // The IPv6 table cannot be read while the host has IPv6 addresses.
        let fx = fixture();
        fx.host.with(|s| s.route6_json = String::new());
        assert_eq!(fx.start(SESSION).unwrap_err().code, "addresses");
        fx.assert_clean(SESSION);
        // A host without IPv6 addresses may have no IPv6 table to list.
        let fx = fixture();
        fx.host.with(|s| {
            s.addr_json = r#"[{"ifname":"eth0","addr_info":[
                {"family":"inet","local":"192.0.2.10","prefixlen":24}]}]"#
                .into();
            s.route6_json = String::new();
        });
        assert!(fx.sessions.host_net("/usr/sbin/ip").is_ok());
    }

    #[test]
    fn a_session_whose_rules_cannot_be_checked_is_reported_unapplied() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let applied = |fx: &Fixture| {
            fx.sessions.serve(SessionAction::Status {}).unwrap()["sessions"][0]["addressesApplied"]
                .clone()
        };
        assert_eq!(applied(&fx), true);
        // An address list that does not parse, one `ip` cannot give, odd
        // routes, a route list that cannot be read, no `ip` at all.
        let original = fixture_file("ip-addr.json");
        type Patch = Box<dyn Fn(&mut Script)>;
        let cases: Vec<(&str, Patch)> = vec![
            (
                "odd addresses",
                Box::new(|s| s.addr_json = "not json".into()),
            ),
            ("no addresses", Box::new(|s| s.addr_json = "[]".into())),
            ("odd routes", Box::new(|s| s.route4_json = "[1]".into())),
            (
                "no IPv4 routes",
                Box::new(|s| s.route4_json = String::new()),
            ),
            (
                "no IPv6 routes",
                Box::new(|s| s.route6_json = String::new()),
            ),
        ];
        for (what, patch) in cases {
            fx.host.with(|s| patch(s));
            assert_eq!(applied(&fx), false, "{what}");
            fx.host.with(|s| {
                s.addr_json = original.clone();
                s.route4_json = fixture_file("ip-route4.json");
                s.route6_json = fixture_file("ip-route6.json");
            });
            assert_eq!(applied(&fx), true, "{what} again");
        }
        fs::remove_file(fx.sysroot.join("usr/sbin/ip")).unwrap();
        assert_eq!(applied(&fx), false, "no ip");
        // A new address whose update fails is not applied either.
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let mut value: Value = serde_json::from_str(&original).unwrap();
        value.as_array_mut().unwrap()[2]["addr_info"]
            .as_array_mut()
            .unwrap()
            .push(json!({"family": "inet", "local": "198.51.100.77", "prefixlen": 32}));
        fx.host.with(|s| s.later_addr = vec![value.to_string()]);
        fx.host.fail_on("/usr/bin/systemctl set-property");
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["sessions"][0]["addressesChanged"], true);
        assert_eq!(status["sessions"][0]["addressesApplied"], false);
        // A route that appears is added the same way.
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let mut routes: Value = serde_json::from_str(&fixture_file("ip-route4.json")).unwrap();
        routes.as_array_mut().unwrap().push(
            json!({"type": "unicast", "dst": "192.0.0.0/22", "dev": "eth0", "protocol": "static"}),
        );
        fx.host.with(|s| s.route4_json = routes.to_string());
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["sessions"][0]["addressesChanged"], true);
        assert_eq!(status["sessions"][0]["addressesApplied"], true);
        assert!(fx.host.ruleset_files()[1].contains("192.0.1.0/24"));
    }

    #[test]
    fn a_start_past_its_deadline_is_undone_and_refused_with_timeout() {
        // A socket that never comes, with a long wait of its own: the
        // deadline ends it first. Five seconds leave a loaded machine time to
        // make the units before the deadline, so their stop is seen.
        let mut fx = fixture();
        fx.sessions.settings.timing.cdp = Duration::from_secs(60);
        fx.sessions.settings.timing.deadline = Duration::from_secs(5);
        fx.host.with(|s| s.make_cdp = false);
        let begun = Instant::now();
        let r = fx.start(SESSION).unwrap_err();
        assert_eq!(r.code, "timeout", "{}", r.message);
        assert!(begun.elapsed() < Duration::from_secs(20));
        fx.assert_clean(SESSION);
        assert!(
            fx.host.at("/usr/bin/systemctl stop").is_some(),
            "units were stopped"
        );
        // A deadline that is over before the first step makes nothing.
        let mut fx = fixture();
        fx.sessions.settings.timing.deadline = Duration::ZERO;
        let r = fx.start(SESSION).unwrap_err();
        assert_eq!(r.code, "timeout");
        fx.assert_clean(SESSION);
        assert!(fx.host.log().iter().all(|l| !l.starts_with(apps::USERADD)));
        // The helper's deadline is below the client's wait for a start.
        let default = Timing::default();
        assert!(default.deadline < Duration::from_secs(100));
        assert!(default.deadline >= default.cdp + default.stream + default.uplink);
        let _ = &mut fx;
    }

    /// A tree `levels` folders deep below `parent`'s `name`, a file at every
    /// tenth level, and a file whose name is not UTF-8.
    fn deep_tree(parent: &OwnedFd, name: &str, levels: usize) {
        sys::mkdirat(parent.as_raw_fd(), OsStr::new(name)).unwrap();
        let mut dir = sys::open_below(parent.as_raw_fd(), name).unwrap();
        for level in 0..levels {
            if level % 10 == 0 {
                sys::create_file(dir.as_raw_fd(), OsStr::new("f"), b"x", 0o600).unwrap();
            }
            sys::mkdirat(dir.as_raw_fd(), OsStr::new("d")).unwrap();
            dir = sys::open_below(dir.as_raw_fd(), "d").unwrap();
        }
        use std::os::unix::ffi::OsStrExt;
        sys::create_file(
            dir.as_raw_fd(),
            OsStr::from_bytes(b"caf\xe9\xff"),
            b"x",
            0o600,
        )
        .unwrap();
    }

    #[test]
    fn a_tree_of_any_depth_and_any_name_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let parent = sys::open_dir(dir.path()).unwrap();
        fs::write(dir.path().join("keep"), b"keep").unwrap();
        fs::write(dir.path().join("target"), b"precious").unwrap();
        // Far past the folders a removal keeps open at once, and past what
        // a path can name.
        deep_tree(&parent, "tree", 400);
        {
            // Links inside are unlinked, never followed.
            let tree = sys::open_below(parent.as_raw_fd(), "tree").unwrap();
            std::os::unix::fs::symlink(dir.path(), dir.path().join("tree/up")).unwrap();
            drop(tree);
        }
        // One pass cannot finish, and says so.
        let mut budget = MAX_REMOVE_ENTRIES;
        assert!(!remove_tree(&parent, OsStr::new("tree"), &mut budget).unwrap());
        assert!(dir.path().join("tree").exists());
        // The passes together do.
        let mut budget = MAX_REMOVE_ENTRIES;
        assert!(remove_tree_all(&parent, OsStr::new("tree"), &mut budget).unwrap());
        assert!(!dir.path().join("tree").exists());
        assert_eq!(fs::read(dir.path().join("keep")).unwrap(), b"keep");
        assert_eq!(fs::read(dir.path().join("target")).unwrap(), b"precious");
        // A name that is not there, a plain file and a link.
        assert!(remove_tree(&parent, OsStr::new("nothing"), &mut { 5 }).unwrap());
        assert!(remove_tree(&parent, OsStr::new("keep"), &mut { 5 }).unwrap());
        assert!(!dir.path().join("keep").exists());
        std::os::unix::fs::symlink(dir.path().join("target"), dir.path().join("l")).unwrap();
        assert!(remove_tree(&parent, OsStr::new("l"), &mut { 5 }).unwrap());
        assert_eq!(fs::read(dir.path().join("target")).unwrap(), b"precious");
    }

    #[test]
    fn a_removal_is_bounded_and_leaves_the_rest_for_the_next_call() {
        let dir = tempfile::tempdir().unwrap();
        let parent = sys::open_dir(dir.path()).unwrap();
        fs::create_dir(dir.path().join("t")).unwrap();
        for n in 0..10 {
            fs::write(dir.path().join(format!("t/{n}")), b"x").unwrap();
        }
        let mut budget = 4;
        assert!(!remove_tree(&parent, OsStr::new("t"), &mut budget).unwrap());
        assert_eq!(budget, 0);
        let left = fs::read_dir(dir.path().join("t")).unwrap().count();
        assert_eq!(left, 6);
        assert!(!remove_tree_all(&parent, OsStr::new("t"), &mut { 0 }).unwrap());
        assert!(remove_tree_all(&parent, OsStr::new("t"), &mut { 100 }).unwrap());
        assert!(!dir.path().join("t").exists());
        assert_eq!(MAX_REMOVE_ENTRIES, 200_000);
    }

    #[test]
    fn a_walk_counts_what_a_tree_takes_and_stops_at_its_caps() {
        let dir = tempfile::tempdir().unwrap();
        let parent = sys::open_dir(dir.path()).unwrap();
        fs::create_dir_all(dir.path().join("t/sub")).unwrap();
        fs::write(dir.path().join("t/a.bin"), vec![1u8; 1 << 20]).unwrap();
        fs::write(dir.path().join("t/sub/b.bin"), vec![1u8; 2 << 20]).unwrap();
        // A link to a big folder outside is no part of the tree.
        fs::write(dir.path().join("big"), vec![1u8; 8 << 20]).unwrap();
        std::os::unix::fs::symlink(dir.path().join("big"), dir.path().join("t/link")).unwrap();
        let (bytes, truncated) = tree_bytes(sys::open_below(parent.as_raw_fd(), "t").unwrap());
        assert!(!truncated);
        assert!((3 << 20..4 << 20).contains(&bytes), "{bytes}");
        // Past the entry cap the walk stops and says so.
        let (_, truncated) =
            tree_bytes_capped(sys::open_below(parent.as_raw_fd(), "t").unwrap(), 2);
        assert!(truncated);
        let (_, truncated) =
            tree_bytes_capped(sys::open_below(parent.as_raw_fd(), "t").unwrap(), 4);
        assert!(!truncated);
        // So does a tree deeper than the folders a walk keeps open.
        deep_tree(&parent, "deep", MAX_OPEN_DIRS + 8);
        let (_, truncated) = tree_bytes(sys::open_below(parent.as_raw_fd(), "deep").unwrap());
        assert!(truncated);
    }

    #[test]
    fn the_status_reports_the_disk_a_session_and_its_profile_take() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        let entry = &status["sessions"][0];
        assert_eq!(entry["usageTruncated"], false);
        let free = status["disk"]["freeBytes"].as_u64().unwrap();
        let total = status["disk"]["totalBytes"].as_u64().unwrap();
        assert!(free > 0 && total >= free, "{free} of {total}");
        let before = entry["downloadsBytes"].as_u64().unwrap();
        assert_eq!(entry["profileBytes"].as_u64().unwrap() % 4096, 0);
        // Files appear in the downloads and in the profile.
        fs::write(
            fx.disk_dir(SESSION).join("downloads/a.bin"),
            vec![1u8; 1 << 20],
        )
        .unwrap();
        fs::write(fx.profile().join("p.bin"), vec![1u8; 2 << 20]).unwrap();
        // The last measurement answers for a minute: the helper does not
        // walk the folders on every status.
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["sessions"][0]["downloadsBytes"], before);
        // A measurement older than that is made again.
        {
            let mut state = fx.sessions.lock();
            let record = state.records.get_mut(SESSION).unwrap();
            let mut m = record.measure.lock().unwrap();
            let usage = m.last.as_mut().unwrap();
            usage.at = Instant::now()
                .checked_sub(USAGE_TTL + Duration::from_secs(1))
                .unwrap_or_else(Instant::now);
        }
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        let entry = &status["sessions"][0];
        if Instant::now().checked_sub(USAGE_TTL).is_some() {
            assert!(entry["downloadsBytes"].as_u64().unwrap() >= before + (1 << 20));
            assert!(entry["profileBytes"].as_u64().unwrap() >= 2 << 20);
        }
        // A session that is still starting has no numbers.
        let _hold = fx.sessions.reserve("browser", OTHER, 8).unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        let starting = status["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["session"] == OTHER)
            .unwrap();
        assert!(starting.get("downloadsBytes").is_none());
    }

    /// Makes `downloads/locked/f` that no removal can unlink.
    fn lock_a_file(fx: &Fixture, session: &str) -> PathBuf {
        let locked = fx.disk_dir(session).join("downloads/locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("f"), b"x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
        locked
    }

    #[test]
    fn folders_that_would_not_go_leave_no_record_and_are_retried() {
        if euid() == 0 {
            return; // root unlinks from a read-only folder
        }
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let locked = lock_a_file(&fx, SESSION);
        let answer = fx
            .sessions
            .serve(SessionAction::Stop {
                app: crate::terminal::AppId::new("browser").unwrap(),
                session: SessionId::new(SESSION).unwrap(),
            })
            .unwrap();
        assert_eq!(answer, json!({"stopped": true, "foldersLeft": true}));
        // The session is over: no record, no unit, no namespace.
        assert!(!fx.sessions.lock().records.contains_key(SESSION));
        assert!(fx.host.with(|s| s.units.is_empty()));
        assert!(!fx.netns(&netns_name(SESSION)).exists());
        assert!(
            fx.disk_dir(SESSION).exists(),
            "the folder that would not go"
        );
        assert!(!fx.session_dir(SESSION).exists(), "the other folder went");
        // The status names what is left, and tries again on every call.
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["sessions"], json!([]));
        assert_eq!(
            status["leftovers"],
            json!([{"app": "browser", "session": SESSION}])
        );
        // The same account may start again meanwhile.
        fx.start(OTHER).unwrap();
        fx.sessions.stop("browser", OTHER).unwrap();
        // Once it can go, the next status removes it and forgets it.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["leftovers"], json!([]));
        assert!(!fx.disk_dir(SESSION).exists());
        fx.assert_clean(SESSION);
    }

    #[test]
    fn the_sweep_keeps_the_folders_it_could_not_remove_as_leftovers() {
        if euid() == 0 {
            return;
        }
        let fx = fixture();
        fs::create_dir_all(fx.disk_dir(SESSION).join("downloads")).unwrap();
        let locked = lock_a_file(&fx, SESSION);
        fs::create_dir_all(fx.session_dir(OTHER).join("cdp")).unwrap();
        let report = fx.sessions.sweep();
        assert_eq!(report.folders, 1, "only the other session's folder went");
        assert!(fx.disk_dir(SESSION).exists() && !fx.session_dir(OTHER).exists());
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(
            status["leftovers"],
            json!([{"app": "browser", "session": SESSION}])
        );
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["leftovers"], json!([]));
        assert!(!fx.disk_dir(SESSION).exists());
    }

    #[test]
    fn a_namespace_that_stays_keeps_the_record_so_a_stop_can_try_again() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        fx.host.fail_on("/usr/sbin/ip netns delete");
        let r = fx
            .sessions
            .serve(SessionAction::Stop {
                app: crate::terminal::AppId::new("browser").unwrap(),
                session: SessionId::new(SESSION).unwrap(),
            })
            .unwrap_err();
        assert_eq!(r.code, "netns_failed");
        assert!(fx.sessions.lock().records.contains_key(SESSION));
        assert!(fx.disk_dir(SESSION).exists(), "nothing else was touched");
        // The next stop (RAST stops what it does not hold) finishes.
        fx.host.with(|s| s.fail.clear());
        fx.sessions.stop("browser", SESSION).unwrap();
        fx.assert_clean(SESSION);
    }

    #[test]
    fn the_session_units_do_not_expand_environment_and_take_a_private_shm() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let log = fx.host.log();
        let runs: Vec<&String> = log.iter().filter(|l| l.starts_with(SYSTEMD_RUN)).collect();
        assert_eq!(runs.len(), 3);
        for run in &runs {
            assert!(run.contains(" --expand-environment=no "), "{run}");
        }
        for role in ["browser", "stream"] {
            let run = runs
                .iter()
                .find(|l| l.contains(&format!("-{role} ")))
                .unwrap();
            assert!(
                run.contains("TemporaryFileSystem=/dev/shm:mode=1777,size=512M"),
                "{role}"
            );
        }
    }

    // ---- gate A, second round

    #[test]
    fn a_stop_during_a_start_cancels_it_and_nothing_is_left_running() {
        // The stop arrives while the start is at its network step.
        let fx = fixture();
        *fx.sessions.step_hook.lock().unwrap() = Some(Box::new(|sessions, label| {
            if label == "net" {
                let answer = sessions.stop("browser", SESSION).unwrap();
                assert_eq!(answer, json!({"stopped": true, "cancelled": true}));
            }
        }));
        let r = fx.start(SESSION).unwrap_err();
        assert_eq!(r.code, "cancelled", "{}", r.message);
        fx.assert_clean(SESSION);
        assert!(fx.sessions.lock().flights.is_empty());
        assert!(fx.host.with(|s| s.units.is_empty()));
        // The same session id starts again afterwards.
        *fx.sessions.step_hook.lock().unwrap() = None;
        fx.start(SESSION).unwrap();
        fx.sessions.stop("browser", SESSION).unwrap();

        // A stop before the package is even checked (the slow systemctl
        // calls of `check_package` and `exists` come after it).
        let fx = fixture();
        *fx.sessions.step_hook.lock().unwrap() = Some(Box::new(|sessions, label| {
            if label == "start" {
                sessions.stop("browser", SESSION).unwrap();
            }
        }));
        let r = fx.start(SESSION).unwrap_err();
        assert_eq!(r.code, "cancelled", "{}", r.message);
        fx.assert_clean(SESSION);
        assert!(
            fx.host.log().iter().all(|l| !l.starts_with(apps::USERADD)),
            "nothing was made"
        );
        assert!(fx.sessions.lock().flights.is_empty());
    }

    #[test]
    fn a_stop_after_the_start_finished_tears_it_down_as_before() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        assert!(fx.sessions.lock().flights.is_empty());
        let answer = fx.sessions.stop("browser", SESSION).unwrap();
        assert_eq!(answer, json!({"stopped": true}));
        fx.assert_clean(SESSION);
        // A start that fails leaves no flight either.
        fx.host.fail_on("/usr/bin/systemd-run");
        fx.start(OTHER).unwrap_err();
        assert!(fx.sessions.lock().flights.is_empty());
        // A second start of a session that is still starting is refused.
        let fx = fixture();
        *fx.sessions.step_hook.lock().unwrap() = Some(Box::new(|sessions, label| {
            if label == "net" {
                let again = sessions.serve(action(SESSION, |_| {}));
                assert_eq!(again.unwrap_err().code, "exists");
            }
        }));
        fx.start(SESSION).unwrap();
    }

    #[test]
    fn the_marker_is_written_before_the_profile_and_an_unmarked_profile_has_its_own_code() {
        let fx = fixture();
        // A start cut short after the marker leaves the marker and no
        // profile; the next start completes the profile.
        fx.host.fail_on("/usr/sbin/ip netns add");
        fx.start(SESSION).unwrap_err();
        fx.assert_clean(SESSION);
        let marker = marker_path(&fx);
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            format!("{STAMP} {}\n", token_of(&fx.profile()))
        );
        assert!(fx.profile().is_dir(), "the profile was made after it");
        // Marker and no profile: healed.
        fs::remove_dir_all(fx.profile()).unwrap();
        fx.host.with(|s| s.fail.clear());
        fx.host.with(|s| {
            s.accounts.remove("rast-ses-browser-u7");
        });
        fx.start(OTHER).unwrap();
        assert!(fx.profile().is_dir());
        fx.sessions.stop("browser", OTHER).unwrap();
        // A profile with no marker is `profile_unmarked`, with a text for
        // the administrator.
        fs::remove_file(&marker).unwrap();
        fx.host.with(|s| {
            s.accounts.remove("rast-ses-browser-u7");
        });
        let r = fx.start(THIRD).unwrap_err();
        assert_eq!(r.code, "profile_unmarked");
        assert!(r.message.contains("administrator"));
    }

    #[test]
    fn a_slow_status_answers_in_time_and_the_measuring_finishes_behind_it() {
        let mut fx = fixture();
        fx.sessions.settings.timing.status_work = Duration::ZERO;
        fx.start(SESSION).unwrap();
        // Many files: more than one listing holds.
        for n in 0..30 {
            fs::write(fx.disk_dir(SESSION).join(format!("downloads/f{n}")), b"x").unwrap();
        }
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        let entry = &status["sessions"][0];
        // No time to wait: no numbers yet and the call says so.
        assert_eq!(entry["usageStale"], true, "{entry}");
        // The measuring went on in its own thread: its numbers arrive.
        let begun = Instant::now();
        loop {
            let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
            let entry = &status["sessions"][0];
            if entry["usageStale"] == false {
                assert!(entry["downloadsBytes"].is_u64());
                // 30 files in a folder that lists 8 names at a time: read
                // as a stream, so nothing is cut.
                assert_eq!(entry["usageTruncated"], false);
                break;
            }
            assert!(begun.elapsed() < Duration::from_secs(10), "{entry}");
            std::thread::sleep(Duration::from_millis(20));
        }
        // With time to wait, a first look answers with numbers at once.
        let mut fx = fixture();
        fx.sessions.settings.timing.status_work = Duration::from_secs(5);
        fx.start(SESSION).unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["sessions"][0]["usageStale"], false);
        let _ = &mut fx;
    }

    #[test]
    fn the_folder_retries_take_turns_and_stop_at_their_time_budget() {
        if euid() == 0 {
            return;
        }
        let fx = {
            let mut fx = fixture();
            fx.sessions.settings.timing.status_work = Duration::ZERO;
            fx
        };
        // Three leftovers; the first (in order) can never go.
        let make = |session: &str| {
            let dir = fx.disk_dir(session);
            fs::create_dir_all(dir.join("downloads")).unwrap();
            fx.sessions
                .lock()
                .leftovers
                .insert(("browser".into(), session.into()));
            dir
        };
        let (a, b, c) = (make(OTHER), make(THIRD), make(SESSION));
        let locked = a.join("downloads/locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("f"), b"x").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
        let left = |fx: &Fixture| fx.sessions.lock().leftovers.len();
        // With no time at all each call still works on one, the next in turn
        // after the one the last call ended on: the locked one does not
        // keep the others waiting.
        fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert!(
            a.exists() && b.exists() && c.exists(),
            "the locked one first"
        );
        assert_eq!(left(&fx), 3);
        fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert!(!b.exists() && c.exists());
        fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert!(!c.exists());
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(
            status["leftovers"],
            json!([{"app": "browser", "session": OTHER}])
        );
        // With time, one call goes through all of them.
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        let mut fx = fx;
        fx.sessions.settings.timing.status_work = Duration::from_secs(5);
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["leftovers"], json!([]));
        assert!(!a.exists());
        let _ = &mut fx;
    }

    #[test]
    fn a_start_is_refused_with_disk_when_the_disk_or_the_profile_is_full() {
        let fx = fixture();
        let gib = 1u64 << 30;
        // Free space below the floor.
        *fx.sessions.disk_override.lock().unwrap() = Some((2 * gib - 1, 1000 * gib));
        let r = fx.start(SESSION).unwrap_err();
        assert_eq!(r.code, "disk", "{}", r.message);
        fx.assert_clean(SESSION);
        assert!(fx.host.log().iter().all(|l| !l.starts_with(apps::USERADD)));
        // 2 % of a big disk is the floor when it is above 2 GiB.
        *fx.sessions.disk_override.lock().unwrap() = Some((19 * gib, 1000 * gib));
        assert_eq!(fx.start(SESSION).unwrap_err().code, "disk");
        *fx.sessions.disk_override.lock().unwrap() = Some((20 * gib, 1000 * gib));
        fx.start(SESSION).unwrap();
        fx.sessions.stop("browser", SESSION).unwrap();
        // A profile over the limit.
        *fx.sessions.disk_override.lock().unwrap() = None;
        *fx.sessions.profile_limit_override.lock().unwrap() = Some(1 << 20);
        fs::write(fx.profile().join("big.bin"), vec![1u8; 2 << 20]).unwrap();
        let r = fx.start(OTHER).unwrap_err();
        assert_eq!(r.code, "disk", "{}", r.message);
        fx.assert_clean(OTHER);
        // Under the limit it starts.
        fs::remove_file(fx.profile().join("big.bin")).unwrap();
        fx.start(OTHER).unwrap();
        assert!(free_space_low(2 * gib - 1, 1000 * gib));
        assert!(!free_space_low(20 * gib, 1000 * gib));
    }

    #[test]
    fn a_deny_list_too_long_for_a_unit_refuses_the_start_with_addresses() {
        let fx = fixture();
        // 4000 separate IPv6 host routes: far past 64 KiB of text.
        let routes: Vec<Value> = (0..4000u32)
            .map(|n| json!({"dst": format!("2001:db8:{n:x}:{n:x}::1"), "dev": "eth0"}))
            .collect();
        fx.host
            .with(|s| s.route6_json = serde_json::to_string(&routes).unwrap());
        let r = fx.start(SESSION).unwrap_err();
        assert_eq!(r.code, "addresses", "{}", r.message);
        assert!(r.message.contains("too long"), "{}", r.message);
        fx.assert_clean(SESSION);
    }

    #[test]
    fn the_names_of_a_folder_are_read_up_to_a_cap() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..10 {
            fs::write(dir.path().join(format!("f{n}")), b"x").unwrap();
        }
        let fd = sys::open_dir(dir.path()).unwrap();
        let (names, more) = sys::names_capped(fd.as_raw_fd(), 4).unwrap();
        assert_eq!((names.len(), more), (4, true));
        let (names, more) = sys::names_capped(fd.as_raw_fd(), 10).unwrap();
        assert_eq!((names.len(), more), (10, false));
        let (names, more) = sys::names_capped(fd.as_raw_fd(), 1).unwrap();
        assert_eq!((names.len(), more), (1, true));
        assert_eq!(sys::names(fd.as_raw_fd()).unwrap().len(), 10);
        // A folder longer than a listing is removed in several reads.
        let parent = sys::open_dir(dir.path().parent().unwrap()).unwrap();
        let name = dir.path().file_name().unwrap();
        assert!(remove_tree_all(&parent, name, &mut { 1000 }).unwrap());
        assert!(!dir.path().exists());
        std::mem::forget(dir);
    }

    // ---- gate A, last round

    #[test]
    fn a_profile_folder_of_more_than_65_536_entries_measures_and_is_not_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("Cache_Data");
        fs::create_dir_all(&cache).unwrap();
        for n in 0..70_000u32 {
            fs::File::create(cache.join(format!("f_{n:06}"))).unwrap();
        }
        fs::write(dir.path().join("big"), vec![1u8; 1 << 20]).unwrap();
        let (bytes, truncated) = tree_bytes(sys::open_dir(dir.path()).unwrap());
        assert!(!truncated, "one folder of any size is no reason");
        assert!(bytes >= 1 << 20);
        // A start with such a profile is not refused.
        let fx = fixture();
        fx.start(SESSION).unwrap();
        fx.sessions.stop("browser", SESSION).unwrap();
        let big = fx.profile().join("chrome/Default/Cache_Data");
        fs::create_dir_all(&big).unwrap();
        for n in 0..66_000u32 {
            fs::File::create(big.join(format!("f_{n:06}"))).unwrap();
        }
        fx.start(OTHER).unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["sessions"][0]["usageTruncated"], false);
    }

    #[test]
    fn the_cache_is_a_folder_of_the_session_on_disk_that_goes_with_it() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let cache = fx.disk_dir(SESSION).join("cache");
        assert!(cache.is_dir());
        assert_eq!(mode(&cache), 0o700);
        assert!(
            !fx.session_dir(SESSION).join("cache").exists(),
            "not on /run, which is memory"
        );
        // Chrome is pointed at the bind, not at the profile.
        let flags = chrome::flags(&chrome::FlagInput {
            width: 1920,
            height: 1080,
            scale: chrome::Scale::X1,
            locale: "en-US",
        })
        .unwrap();
        assert!(flags.contains(&"--disk-cache-dir=/run/session/cache".to_string()));
        assert!(flags.iter().all(|f| !f.contains("profile/cache")));
        fs::write(cache.join("data_0"), b"x").unwrap();
        fx.sessions.stop("browser", SESSION).unwrap();
        assert!(!cache.exists());
        fx.assert_clean(SESSION);
    }

    #[test]
    fn an_old_profile_cache_is_cleared_before_a_big_profile_is_refused() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        fx.sessions.stop("browser", SESSION).unwrap();
        *fx.sessions.profile_limit_override.lock().unwrap() = Some(1 << 20);
        // The old layout's cache makes the profile big: it goes, the
        // account may start.
        let old = fx.profile().join("cache/Cache_Data");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("data_1"), vec![1u8; 2 << 20]).unwrap();
        fs::write(fx.profile().join("chrome-pref"), b"keep").unwrap();
        fx.start(OTHER).unwrap();
        assert!(!fx.profile().join("cache").exists());
        assert_eq!(fs::read(fx.profile().join("chrome-pref")).unwrap(), b"keep");
        fx.sessions.stop("browser", OTHER).unwrap();
        // A profile that is big on its own is still refused, and nothing but
        // its cache was touched.
        fs::create_dir_all(fx.profile().join("cache")).unwrap();
        fs::create_dir_all(fx.profile().join("chrome")).unwrap();
        fs::write(fx.profile().join("chrome/History"), vec![1u8; 2 << 20]).unwrap();
        let r = fx.start(THIRD).unwrap_err();
        assert_eq!(r.code, "disk", "{}", r.message);
        assert!(!fx.profile().join("cache").exists());
        assert!(fx.profile().join("chrome/History").exists());
    }

    #[test]
    fn the_marker_holds_a_token_that_moves_with_the_profile_folder() {
        let fx = fixture();
        let forget = || {
            fx.host.with(|s| {
                s.accounts.remove("rast-ses-browser-u7");
            })
        };
        fx.start(SESSION).unwrap();
        fx.sessions.stop("browser", SESSION).unwrap();
        let marker = marker_path(&fx);
        let token = token_of(&fx.profile());
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        let current = format!("{STAMP} {token}\n");
        assert_eq!(fs::read_to_string(&marker).unwrap(), current);
        assert!(!marker.with_file_name("profile.owner.tmp").exists());
        // The folder moved or restored (another inode and device, same
        // token): accepted. This is a reboot on LVM or a restore from backup.
        let profile = fx.profile();
        let away = profile.with_file_name("profile-away");
        fs::rename(&profile, &away).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(profile.join("restored"), b"x").unwrap();
        set_token(&profile, &token);
        forget();
        fx.start(OTHER).unwrap();
        fx.sessions.stop("browser", OTHER).unwrap();
        assert_eq!(fs::read_to_string(&marker).unwrap(), current, "unchanged");
        // Another folder in its place (same owner and mode, no token, or
        // another one): not the folder the marker was written for.
        fs::remove_dir_all(&profile).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
        forget();
        let r = fx.start(THIRD).unwrap_err();
        assert_eq!(r.code, "user_conflict", "{}", r.message);
        set_token(&profile, &"cd".repeat(16));
        forget();
        assert_eq!(fx.start(THIRD).unwrap_err().code, "user_conflict");
        fx.assert_clean(THIRD);
        // Put the real one back.
        fs::remove_dir_all(&profile).unwrap();
        fs::rename(&away, &profile).unwrap();
        forget();
        fx.start(THIRD).unwrap();
        fx.sessions.stop("browser", THIRD).unwrap();
        // Marker of the wrong shape.
        let long = "a".repeat(33);
        let bad_words = [
            "12 34 56\n".to_string(),
            format!("{STAMP} xyz\n"),
            format!("{STAMP} ino:\n"),
            format!("{STAMP} ino:1x\n"),
            format!("{STAMP} {long}\n"),
            format!("{STAMP} {}\n", "AB".repeat(16)),
            "x y\n".to_string(),
        ];
        for bad in bad_words {
            fs::write(&marker, &bad).unwrap();
            forget();
            assert_eq!(
                fx.start(THIRD).unwrap_err().code,
                "profile_owner",
                "{bad:?}"
            );
        }
        // A marker whose token the folder no longer has.
        fs::write(&marker, format!("{STAMP} {}\n", "ef".repeat(16))).unwrap();
        forget();
        assert_eq!(fx.start(THIRD).unwrap_err().code, "user_conflict");
        // The right marker again: accepted.
        fs::write(&marker, &current).unwrap();
        forget();
        fx.start(THIRD).unwrap();
    }

    #[test]
    fn a_stamp_only_marker_is_accepted_next_to_an_empty_profile_only() {
        let fx = fixture();
        let forget = || {
            fx.host.with(|s| {
                s.accounts.remove("rast-ses-browser-u7");
            })
        };
        fx.start(SESSION).unwrap();
        fx.sessions.stop("browser", SESSION).unwrap();
        let marker = marker_path(&fx);
        // What an interrupted `profile()` leaves: the stamp, an empty profile.
        fs::write(&marker, format!("{STAMP}\n")).unwrap();
        forget();
        fx.start(OTHER).unwrap();
        fx.sessions.stop("browser", OTHER).unwrap();
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            format!("{STAMP} {}\n", token_of(&fx.profile()))
        );
        // A planted temporary name is taken away, and nothing is left of it.
        let tmp = marker.with_file_name("profile.owner.tmp");
        std::os::unix::fs::symlink("/etc/passwd", &tmp).unwrap();
        fs::write(&marker, format!("{STAMP}\n")).unwrap();
        forget();
        fx.start(THIRD).unwrap();
        fx.sessions.stop("browser", THIRD).unwrap();
        assert!(!tmp.exists() && fs::symlink_metadata(&tmp).is_err());
        assert!(fs::read_to_string(&marker).unwrap().contains(' '));
        // A profile with something in it is not proven by the stamp alone: a
        // swapped-in folder would be accepted.
        fs::write(fx.profile().join("planted"), b"x").unwrap();
        fs::write(&marker, format!("{STAMP}\n")).unwrap();
        forget();
        let r = fx.start(OTHER).unwrap_err();
        assert_eq!(r.code, "user_conflict", "{}", r.message);
        fx.assert_clean(OTHER);
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            format!("{STAMP}\n"),
            "left as it was"
        );
    }

    #[test]
    fn where_the_file_system_keeps_no_attribute_the_inode_is_compared() {
        let mut fx = fixture();
        // A namespace the kernel does not know: ENOTSUP, as on a file
        // system without trusted attributes.
        fx.sessions.settings.owner_xattr = "nosuchns.rast.owner";
        let forget = || {
            fx.host.with(|s| {
                s.accounts.remove("rast-ses-browser-u7");
            })
        };
        fx.start(SESSION).unwrap();
        fx.sessions.stop("browser", SESSION).unwrap();
        let marker = marker_path(&fx);
        let ino = fs::metadata(fx.profile()).unwrap().ino();
        assert_eq!(
            fs::read_to_string(&marker).unwrap(),
            format!("{STAMP} ino:{ino}\n")
        );
        forget();
        fx.start(OTHER).unwrap();
        fx.sessions.stop("browser", OTHER).unwrap();
        // Another folder with the same owner and mode: another inode.
        let profile = fx.profile();
        fs::rename(&profile, profile.with_file_name("profile-away")).unwrap();
        fs::create_dir(&profile).unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o700)).unwrap();
        forget();
        assert_eq!(fx.start(THIRD).unwrap_err().code, "user_conflict");
        let _ = &mut fx;
    }

    #[test]
    fn units_no_record_holds_are_listed_as_unrecorded() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["unrecorded"], json!([]));
        // The helper loses its record (a table that was reset): the units
        // are still loaded.
        let loaded: String = Role::ALL
            .iter()
            .map(|r| {
                format!(
                    "{} loaded active running RAST session\n",
                    unit_name(SESSION, *r)
                )
            })
            .collect();
        fx.host.with(|s| s.list_units = loaded);
        fx.sessions.lock().records.remove(SESSION);
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        let listed = status["unrecorded"].as_array().unwrap();
        assert_eq!(listed.len(), 1, "{status}");
        assert_eq!(listed[0]["session"], SESSION);
        assert_eq!(listed[0]["app"], "browser");
        let mut roles: Vec<&str> = listed[0]["units"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        roles.sort();
        assert_eq!(roles, ["browser", "net", "stream"]);
        // A stop by name removes them.
        fx.sessions.stop("browser", SESSION).unwrap();
        fx.host.with(|s| s.list_units.clear());
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["unrecorded"], json!([]));
        // A session that is only starting has its record: never listed.
        let _hold = fx.sessions.reserve("browser", OTHER, 8).unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["unrecorded"], json!([]));
    }

    #[test]
    fn what_a_walk_cannot_read_counts_as_truncated_not_as_small() {
        if euid() == 0 {
            return; // root reads every folder
        }
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a"), vec![1u8; 4096]).unwrap();
        let shut = dir.path().join("shut");
        fs::create_dir(&shut).unwrap();
        fs::write(shut.join("big"), vec![1u8; 1 << 20]).unwrap();
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o000)).unwrap();
        let (_, truncated) = tree_bytes(sys::open_dir(dir.path()).unwrap());
        fs::set_permissions(&shut, fs::Permissions::from_mode(0o700)).unwrap();
        assert!(
            truncated,
            "a folder that cannot be opened is not zero bytes"
        );
        // A folder that is fine, or that vanished, is not.
        let (bytes, truncated) = tree_bytes(sys::open_dir(dir.path()).unwrap());
        assert!(!truncated && bytes >= (1 << 20));
    }

    #[test]
    fn an_unrecorded_session_whose_runtime_folder_is_gone_is_found_by_its_disk_folder() {
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let loaded: String = Role::ALL
            .iter()
            .map(|r| format!("{} loaded active running x\n", unit_name(SESSION, *r)))
            .collect();
        fx.host.with(|s| s.list_units = loaded);
        fx.sessions.lock().records.remove(SESSION);
        fs::remove_dir_all(fx.session_dir(SESSION)).unwrap();
        assert!(fx.disk_dir(SESSION).exists());
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["unrecorded"][0]["app"], "browser", "{status}");
        // Neither folder: the app is not known.
        fs::remove_dir_all(fx.disk_dir(SESSION)).unwrap();
        let status = fx.sessions.serve(SessionAction::Status {}).unwrap();
        assert_eq!(status["unrecorded"][0]["app"], "unknown");
    }

    #[test]
    fn session_json_carries_the_numbers_of_the_folders_the_helper_checked() {
        use std::os::unix::fs::MetadataExt;
        let fx = fixture();
        fx.start(SESSION).unwrap();
        let text = fs::read_to_string(fx.session_dir(SESSION).join("config/session.json")).unwrap();
        let json: Value = serde_json::from_str(&text).unwrap();
        let of = |path: &Path| {
            let meta = fs::metadata(path).unwrap();
            (meta.dev(), meta.ino())
        };
        // The very folders the unit mounts, as the helper's descriptors saw
        // them.
        let (dev, ino) = of(&fx.profile());
        assert_eq!(json["profileDev"], dev);
        assert_eq!(json["profileIno"], ino);
        let (dev, ino) = of(&fx.disk_dir(SESSION).join("cache"));
        assert_eq!(json["cacheDev"], dev);
        assert_eq!(json["cacheIno"], ino);
        // And the browser program reads them back.
        let config = crate::sessions::browser::parse_session(
            &text,
            json["browserUid"].as_u64().unwrap() as u32,
        )
        .unwrap();
        assert_eq!(config.profile_id, of(&fx.profile()));
        fx.sessions.stop("browser", SESSION).unwrap();
        // A profile made fresh later has other numbers in the next file: the
        // fields follow the folder checked at that start.
        let before = of(&fx.profile());
        fs::remove_dir_all(fx.profile()).unwrap();
        fx.host.with(|s| {
            s.accounts.remove("rast-ses-browser-u7");
        });
        fx.start(OTHER).unwrap();
        let text = fs::read_to_string(fx.session_dir(OTHER).join("config/session.json")).unwrap();
        let json: Value = serde_json::from_str(&text).unwrap();
        let now = of(&fx.profile());
        assert_eq!(
            (
                json["profileDev"].as_u64().unwrap(),
                json["profileIno"].as_u64().unwrap()
            ),
            now
        );
        let _ = before;
        // An existing profile (the token path) gives its numbers the same way.
        fx.sessions.stop("browser", OTHER).unwrap();
        fx.host.with(|s| {
            s.accounts.remove("rast-ses-browser-u7");
        });
        fx.start(THIRD).unwrap();
        let text = fs::read_to_string(fx.session_dir(THIRD).join("config/session.json")).unwrap();
        let json: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            (
                json["profileDev"].as_u64().unwrap(),
                json["profileIno"].as_u64().unwrap()
            ),
            of(&fx.profile())
        );
    }
}
