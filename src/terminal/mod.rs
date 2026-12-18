//! Terminal: administrator shells on the server itself.
//!
//! The web server runs as the unprivileged service account, so the shells
//! come from a separate root service, `rast-terminal.service` (`rast terminal
//! helper`), that the server owner turns on once with `sudo rast terminal
//! enable` ([`unit`]). Nothing gives a browser a root shell until then.
//!
//! The helper listens on a Unix socket ([`socket_path`]) that only the RAST
//! service account (and root) may use: the directory and socket belong to its
//! group and every connection's peer uid is checked. The web server decides
//! who is an administrator; the helper keeps each shell's owner and only lets
//! that account list, reattach or end it.
//!
//! Shells outlive their browser tab: closing the page or losing the network
//! only detaches the viewer, and the shell keeps running with its recent
//! output kept ([`SCROLLBACK`]) for the next attach. A shell ends when it
//! exits, when its tab is closed, after [`DETACHED_IDLE`] without a viewer or
//! output, when its owner stops being an administrator, or when the helper
//! stops.
//!
//! Wire format: one JSON request line ([`Request`]), one JSON response line;
//! `run` answers with the command's output once it ends;
//! `open` and `attach` then switch to the binary frames of
//! [`crate::docker::exec`] (data, resize, exit, close = end the shell,
//! detached = another window took the shell over). Ending the connection
//! without a close frame detaches.
//!
//! The root helper also works on the server's own files for File Station's
//! Server folders ([`Request::Files`], [`files`]); its status says `files`
//! when it does. The web server decides who may (administrators, and the
//! accounts an administrator allowed).

#[cfg(target_os = "linux")]
pub mod apps;
pub mod files;
pub mod helper;
#[cfg(target_os = "linux")]
pub mod sessions;
pub mod unit;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncWriteExt, BufReader},
    net::{
        unix::{OwnedReadHalf, OwnedWriteHalf},
        UnixStream,
    },
};

use crate::docker::exec::read_line_capped;

/// Where the helper listens unless `RAST_TERMINAL_SOCKET` says otherwise.
pub const DEFAULT_SOCKET: &str = "/run/rast-terminal/helper.sock";
/// The account allowed to connect unless `RAST_TERMINAL_PEER_USER` says
/// otherwise (the account `rast.service` runs as).
pub const DEFAULT_PEER_USER: &str = "rast";
/// Shells open at the same time on this server.
pub const MAX_SESSIONS: usize = 8;
/// Recent output kept per shell and replayed on attach.
pub const SCROLLBACK: usize = 256 * 1024;
/// A shell without a viewer and without output for this long is ended.
pub const DETACHED_IDLE: Duration = Duration::from_secs(24 * 60 * 60);
/// Largest request or response line.
pub(crate) const MAX_LINE: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest a `run` command may take.
pub const MAX_RUN_SECS: u32 = 1800;
/// Longest `run` command line.
pub const MAX_RUN_COMMAND: usize = 32 * 1024;
/// At most this many environment variables go with one `run`.
pub const MAX_RUN_ENV: usize = 32;
/// The environment of one `run`, names and values together.
pub const MAX_RUN_ENV_BYTES: usize = 16 * 1024;
/// Output kept per stream of a `run` command.
pub const RUN_OUTPUT: usize = 64 * 1024;
/// Largest `run` answer line (output escaped as JSON).
const MAX_RUN_LINE: usize = 1024 * 1024;
/// Largest hardware probe answer line.
const MAX_HARDWARE_LINE: usize = 1024 * 1024;

/// The helper's socket (`RAST_TERMINAL_SOCKET`, for tests and development).
pub fn socket_path() -> PathBuf {
    std::env::var_os("RAST_TERMINAL_SOCKET")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_SOCKET))
}

/// A request from the web server (or `rast terminal status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Request {
    /// Is the helper running? Answers `{version, sessions, max}`.
    Status,
    /// The account's shells.
    List { user: i64 },
    /// Start a shell for the account and attach to it.
    Open {
        user: i64,
        #[serde(rename = "userName")]
        user_name: String,
        cols: u16,
        rows: u16,
        /// Memory and cores for the account's sandbox, as administrators
        /// chose them for Terminal (Control Panel → Apps); absent means no
        /// limit. Sandboxes only: the root helper's shells have none.
        #[serde(default, skip_serializing_if = "crate::resources::Limits::is_none")]
        limits: crate::resources::Limits,
    },
    /// Attach to one of the account's shells (its recent output first).
    Attach {
        user: i64,
        session: String,
        cols: u16,
        rows: u16,
    },
    /// End one of the account's shells.
    Kill { user: i64, session: String },
    /// End every shell of the account (it lost access) and clean up after
    /// them (sandboxes: remove the account's container).
    KillUser { user: i64 },
    /// Accounts that have shells open: `{owners: [id, …]}`.
    Owners,
    /// Get ready to open shells for the account without waiting (sandboxes:
    /// build the image). Answers like `status`.
    Prepare {
        user: i64,
        #[serde(rename = "userName")]
        user_name: String,
    },
    /// Run one command for the account in a fresh login shell without a
    /// terminal (RAST AI's shell tool) and answer [`RunOutput`] when it
    /// ends; it is stopped after `timeoutSecs`.
    Run {
        user: i64,
        #[serde(rename = "userName")]
        user_name: String,
        command: String,
        #[serde(rename = "timeoutSecs")]
        timeout_secs: u32,
        /// Keep the answer under this id (see [`valid_run_id`]) for
        /// [`Request::RunResult`]: the command runs to its end even when the
        /// one who asked goes away (RAST restarting), and its answer waits.
        #[serde(default, rename = "runId", skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
        /// Variables the command gets besides its login shell's own (see
        /// [`valid_env`]), such as an account's tokens: kept out of the
        /// command's text, which `ps` shows everyone. Host shells only.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        /// Memory and cores for the account's sandbox, as administrators
        /// chose them for Terminal (Control Panel → Apps); absent means no
        /// limit. Sandboxes only: the root helper's shells have none.
        #[serde(default, skip_serializing_if = "crate::resources::Limits::is_none")]
        limits: crate::resources::Limits,
    },
    /// The answer of the account's command started with `runId`, once it
    /// ended (waiting up to `waitSecs`): `{state: "done", …RunOutput}`, or
    /// `{state: "running"}`; refused `unknown_run` when no such command ran
    /// in the last hour.
    RunResult {
        user: i64,
        #[serde(rename = "runId")]
        run_id: String,
        #[serde(rename = "waitSecs")]
        wait_secs: u32,
    },
    /// Work on the server's own files as root for the account (File
    /// Station's Server folders). Only the root helper serves it; its status
    /// says `files` then.
    Files { user: i64, action: FileAction },
    /// Test encodes and device queries for `rast.service`'s hardware report
    /// (`docs/BROWSER-DESIGN.md` §15.4). Takes no parameters: the helper
    /// finds the devices itself. Only the root helper serves it; its status
    /// says `hardware` then.
    Hardware { action: HardwareAction },
    /// Run an app package's server program as a system user of its own, in a
    /// transient unit (`docs/PACKAGE-USERS.md`). Only the root helper serves
    /// it; its status says `apps` then.
    App { action: AppAction },
    /// Start, stop and list browser sessions: a network namespace, three
    /// units and the folders and users around them
    /// (`docs/BROWSER-DESIGN.md` §18.3). Only the root helper serves it;
    /// its status says `session` then.
    Session { action: SessionAction },
}

/// The version of [`HardwareAction`] the root helper serves (its status'
/// `hardware`). 2 added `metrics`; 3 added the probe's skip list; 4 added
/// `nvidia-libs`.
pub const HARDWARE_VERSION: u32 = 4;
/// The first version that serves the probe: RAST asks for this one, so a
/// helper from before GPU metrics still confirms video codecs.
pub const HARDWARE_PROBE_SINCE: u32 = 1;
/// The first version that serves `metrics`.
pub const HARDWARE_METRICS_SINCE: u32 = 2;
/// The first version that takes the probe's skip list
/// ([`HardwareAction::Probe`]). RAST sends `skip` to no older helper.
pub const HARDWARE_PROBE_SKIP_SINCE: u32 = 3;
/// The first version that serves `nvidia-libs` ([`HardwareAction::NvidiaLibs`]).
/// An older helper refuses the op; RAST checks `status` first and says the
/// helper needs a restart, as with [`HARDWARE_PROBE_SKIP_SINCE`].
pub const HARDWARE_NVIDIA_SINCE: u32 = 4;
/// The most devices one probe request can skip.
pub const MAX_PROBE_SKIP: usize = 16;

/// The devices a probe leaves out: each entry is a PCI address or a V4L2
/// node name (`video11`), at most [`MAX_PROBE_SKIP`]. A request with any
/// other entry, or more of them, does not parse. The helper matches the
/// entries against its own `/sys` read, so the list only removes tests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct SkipList(Vec<String>);

impl SkipList {
    pub fn new(keys: Vec<String>) -> Result<Self, String> {
        if keys.len() > MAX_PROBE_SKIP {
            return Err(format!("a probe skips at most {MAX_PROBE_SKIP} devices"));
        }
        // `cpu` is a device key of the lease table but never skipped: the
        // CPU's tests always run.
        if keys
            .iter()
            .any(|k| k == "cpu" || !crate::hardware::grants::valid_device_key(k))
        {
            return Err("a skipped device is a PCI address or a video node name".to_string());
        }
        Ok(Self(keys))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn keys(&self) -> &[String] {
        &self.0
    }
}

impl TryFrom<Vec<String>> for SkipList {
    type Error = String;
    fn try_from(keys: Vec<String>) -> Result<Self, String> {
        Self::new(keys)
    }
}

impl From<SkipList> for Vec<String> {
    fn from(list: SkipList) -> Vec<String> {
        list.0
    }
}

/// What [`Request::Hardware`] does. Nothing from a request reaches a device
/// path or an argument list: the fields are a checked skip list and a
/// checked interval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub enum HardwareAction {
    /// Run the probe (or join the one that runs) and answer
    /// [`crate::hardware::probe::Answer`]. An empty struct variant, not a
    /// unit one: serde's `deny_unknown_fields` ignores extra fields next to
    /// the tag of a unit variant. `skip` (helper `hardware` 3) names devices
    /// in use, whose test encodes are left out; absent means none.
    Probe {
        #[serde(default, skip_serializing_if = "SkipList::is_empty")]
        skip: SkipList,
    },
    /// Start or adopt the GPU metrics unit and answer its sample
    /// ([`crate::hardware::metrics::MetricsAnswer`]). The one value is a
    /// checked interval in seconds; the devices, paths and properties come
    /// from the helper's own reads.
    Metrics {
        #[serde(rename = "intervalSecs")]
        interval_secs: MetricsInterval,
    },
    /// Unpack the NVIDIA driver installer RAST downloaded and keep its video
    /// libraries in RAST's root-owned folder (helper `hardware` 4,
    /// `docs/BROWSER-DESIGN.md` §17.18.7). The installer is
    /// `hardware-downloads/NVIDIA-Linux-<arch>-<version>.run` in the data
    /// folder; the helper finds it, hashes it against `sha256` and checks that
    /// `version` is the loaded module's. Every field is a checked value, so
    /// nothing from a request reaches a path or an argument list unchecked.
    NvidiaLibs {
        version: DriverVersion,
        arch: crate::hardware::makeself::Arch,
        sha256: Sha256Hex,
        want: WantedLibs,
    },
}

/// The libraries an `nvidia-libs` request asks for: `["encode","decode"]`,
/// with `"cuda"` last when the system has no CUDA library at the driver's
/// version. Any other list does not parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct WantedLibs(crate::hardware::makeself::Want);

impl WantedLibs {
    pub fn new(want: crate::hardware::makeself::Want) -> Self {
        Self(want)
    }

    pub fn get(self) -> crate::hardware::makeself::Want {
        self.0
    }
}

impl TryFrom<Vec<String>> for WantedLibs {
    type Error = String;
    fn try_from(list: Vec<String>) -> Result<Self, String> {
        crate::hardware::makeself::Want::parse(&list.join(","))
            .filter(|_| list.iter().all(|item| !item.contains(',')))
            .map(Self)
            .ok_or_else(|| {
                "want is [\"encode\",\"decode\"] or with \"cuda\" after them".to_string()
            })
    }
}

impl From<WantedLibs> for Vec<String> {
    fn from(wanted: WantedLibs) -> Vec<String> {
        wanted.0.list().split(',').map(str::to_string).collect()
    }
}

/// What the helper answers to `nvidia-libs`.
pub type NvidiaLibsAnswer = crate::hardware::nvidia_dir::Answer;

/// The seconds between the metrics unit's samples: 1 to 60. A request with
/// any other value, or a value that is not an integer, does not parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct MetricsInterval(u32);

impl MetricsInterval {
    pub fn new(secs: u32) -> Result<Self, String> {
        if crate::hardware::metrics::INTERVALS.contains(&secs) {
            Ok(Self(secs))
        } else {
            Err("the interval is 1 to 60 seconds".to_string())
        }
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for MetricsInterval {
    type Error = String;
    fn try_from(secs: u32) -> Result<Self, String> {
        Self::new(secs)
    }
}

impl From<MetricsInterval> for u32 {
    fn from(interval: MetricsInterval) -> u32 {
        interval.0
    }
}

/// The version of [`AppAction`] the root helper serves (its status' `apps`).
pub const APPS_VERSION: u32 = 1;

/// A string that passed its check: a request with a bad one does not parse,
/// so nothing unchecked reaches a path, an argument list or a unit.
macro_rules! checked_string {
    ($(#[$doc:meta])* $name:ident, $check:expr) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, String> {
                let value = value.into();
                let check: fn(&str) -> Result<(), &'static str> = $check;
                check(&value).map_err(str::to_string)?;
                Ok(Self(value))
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = String;
            fn try_from(value: String) -> Result<Self, String> {
                Self::new(value)
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> String {
                value.0
            }
        }
    };
}

checked_string!(
    /// An app id: the manifest's rule (1-40 of `a-z`, `0-9`, `-`, not ending
    /// in `-`).
    AppId,
    |v| crate::packages::manifest::is_id(v, 40)
        .then_some(())
        .ok_or("not an app id")
);
checked_string!(
    /// A package id: the manifest's rule.
    PackageId,
    |v| crate::packages::manifest::is_id(v, 40)
        .then_some(())
        .ok_or("not a package id")
);
checked_string!(
    /// A package or RAST version: parses as a version, only `0-9A-Za-z.+-`,
    /// starts with a digit, at most 64 characters.
    VersionText,
    |v| {
        let ok = v.len() <= 64
            && v.starts_with(|c: char| c.is_ascii_digit())
            && v.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
            && !v.contains("..")
            && crate::packages::version::Version::parse(v).is_some();
        ok.then_some(()).ok_or("not a version")
    }
);
checked_string!(
    /// A program inside its version folder: a safe relative path of
    /// `A-Za-z0-9._/+-`, at most 255 characters.
    Executable,
    |v| {
        let ok = crate::packages::manifest::is_safe_relative_path(v)
            && v.bytes().all(
                |b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'+' | b'-'),
            );
        ok.then_some(()).ok_or("not a safe relative path")
    }
);
checked_string!(
    /// An app run's token: 64 lowercase hex characters.
    Token,
    |v| {
        let ok = v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        ok.then_some(()).ok_or("not a token")
    }
);
checked_string!(
    /// An NVIDIA driver version such as `595.112.07`: digits and dots.
    DriverVersion,
    |v| crate::hardware::install::valid_version(v)
        .then_some(())
        .ok_or("not a driver version")
);
checked_string!(
    /// A SHA-256 as 64 lowercase hex characters.
    Sha256Hex,
    |v| {
        let ok = v.len() == 64 && v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        ok.then_some(()).ok_or("not a SHA-256")
    }
);
checked_string!(
    /// A `RUST_LOG` filter: at most 256 of `A-Za-z0-9_=,:.-`.
    RustLog,
    |v| {
        let ok = v.len() <= 256
            && v.bytes().all(
                |b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'=' | b',' | b':' | b'.' | b'-'),
            );
        ok.then_some(()).ok_or("not a log filter")
    }
);

// The token is a secret: it never shows in a debug line.
impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token(<hidden>)")
    }
}
impl std::fmt::Debug for AppId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AppId({:?})", self.0)
    }
}
impl std::fmt::Debug for PackageId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PackageId({:?})", self.0)
    }
}
impl std::fmt::Debug for VersionText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "VersionText({:?})", self.0)
    }
}
impl std::fmt::Debug for DriverVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "DriverVersion({:?})", self.0)
    }
}
impl std::fmt::Debug for Sha256Hex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sha256Hex({:?})", self.0)
    }
}
impl std::fmt::Debug for Executable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Executable({:?})", self.0)
    }
}
impl std::fmt::Debug for RustLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RustLog({:?})", self.0)
    }
}

/// The host API version an app server is told: 1-999.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct HostApi(u32);

impl HostApi {
    pub fn new(value: u32) -> Result<Self, String> {
        if (1..=999).contains(&value) {
            Ok(Self(value))
        } else {
            Err("host API versions are 1-999".into())
        }
    }
    pub fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for HostApi {
    type Error = String;
    fn try_from(value: u32) -> Result<Self, String> {
        Self::new(value)
    }
}

impl From<HostApi> for u32 {
    fn from(value: HostApi) -> u32 {
        value.0
    }
}

/// Most variables [`AppAction::Start`] carries besides the token.
pub const MAX_APP_ENV: usize = 16;

/// The OAuth client variables an app gets from RAST's environment
/// (`RAST_<NAME>_CLIENT_ID` and `_CLIENT_SECRET`): at most [`MAX_APP_ENV`];
/// values of 1-1024 characters from `A-Za-z0-9._~+/=:-`, so a value cannot
/// hold a quote, `$`, backslash, space or newline and the env file cannot
/// gain lines. Secrets: the values stay out of debug lines.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    try_from = "BTreeMap<String, String>",
    into = "BTreeMap<String, String>"
)]
pub struct AppEnv(BTreeMap<String, String>);

impl AppEnv {
    pub fn new(vars: BTreeMap<String, String>) -> Result<Self, String> {
        if vars.len() > MAX_APP_ENV {
            return Err(format!("at most {MAX_APP_ENV} variables"));
        }
        for (name, value) in &vars {
            if !valid_client_variable(name) {
                return Err("only RAST_<NAME>_CLIENT_ID and _CLIENT_SECRET".into());
            }
            if value.is_empty()
                || value.len() > 1024
                || !value.bytes().all(|b| {
                    b.is_ascii_alphanumeric()
                        || matches!(b, b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b':' | b'-')
                })
            {
                return Err("a value is 1-1024 of A-Za-z0-9._~+/=:-".into());
            }
        }
        Ok(Self(vars))
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &String)> {
        self.0.iter()
    }
}

impl TryFrom<BTreeMap<String, String>> for AppEnv {
    type Error = String;
    fn try_from(vars: BTreeMap<String, String>) -> Result<Self, String> {
        Self::new(vars)
    }
}

impl From<AppEnv> for BTreeMap<String, String> {
    fn from(env: AppEnv) -> Self {
        env.0
    }
}

impl std::fmt::Debug for AppEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
    }
}

/// `RAST_<NAME>_CLIENT_ID` or `_CLIENT_SECRET`, `NAME` of `A-Z`, `0-9`, `_`
/// (the variables RAST passes on to apps), at most 64 characters.
fn valid_client_variable(name: &str) -> bool {
    let stem = name.strip_prefix("RAST_").and_then(|rest| {
        rest.strip_suffix("_CLIENT_ID")
            .or_else(|| rest.strip_suffix("_CLIENT_SECRET"))
    });
    name.len() <= 64
        && stem.is_some_and(|stem| {
            !stem.is_empty()
                && stem
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
}

/// What [`Request::App`] does. Every field is checked when the request is
/// read; paths and the unit are built by the helper from its own settings
/// and these checked values only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub enum AppAction {
    /// The app's user and folders (created or adopted, owners moved once):
    /// `{user, uid, gid, rastGid, created, migrated, skipped, dataDir}`.
    Prepare { app: AppId },
    /// Run the app's server in `rast-app-<app>.service`: `{unit, pid}`. The
    /// token and `env` go to files only root reads, never to the unit's
    /// properties.
    Start {
        app: AppId,
        package: PackageId,
        version: VersionText,
        executable: Executable,
        #[serde(rename = "rastVersion")]
        rast_version: VersionText,
        #[serde(rename = "hostApi")]
        host_api: HostApi,
        token: Token,
        #[serde(default, rename = "rustLog", skip_serializing_if = "Option::is_none")]
        rust_log: Option<RustLog>,
        #[serde(default, skip_serializing_if = "AppEnv::is_empty")]
        env: AppEnv,
        /// The app's manifest declares `app.server.sessions`: the unit binds
        /// the app's `sessions/` folder (root-owned, made here) so the
        /// package reaches each session's download and upload folders
        /// (`docs/BROWSER-DESIGN.md` §18.5). Absent means no.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sessions: bool,
        /// Memory and cores administrators chose for the app (Control Panel
        /// → Apps); absent means no limit.
        #[serde(default, skip_serializing_if = "crate::resources::Limits::is_none")]
        limits: crate::resources::Limits,
        /// The manifest's `app.server.outlivesRast`: the unit is not bound
        /// to RAST's, so it runs on while RAST is stopped. Absent means no
        /// (an older helper refuses the field, and RAST asks again without).
        #[serde(
            default,
            rename = "outlivesRast",
            skip_serializing_if = "std::ops::Not::not"
        )]
        outlives_rast: bool,
    },
    /// Stop the app's unit and remove its secret files: `{was}`.
    Stop { app: AppId },
    /// Every app unit's state: `{apps: [...]}`. An empty struct variant: see
    /// [`HardwareAction::Probe`].
    Status {},
    /// Make the app's own socket reachable by the `rast` group: `{changed}`.
    OpenSocket { app: AppId },
}

/// The version of [`SessionAction`] the root helper serves (its status'
/// `session`; the key `sessions` already counts open shells).
pub const SESSION_VERSION: u32 = 1;

checked_string!(
    /// A session id: `s` and 16 lowercase hex characters.
    SessionId,
    |v| {
        let ok = v.len() == 17
            && v.starts_with('s')
            && v[1..]
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        ok.then_some(()).ok_or("not a session id")
    }
);
checked_string!(
    /// A browser locale: `ll`, `lll` or `ll-CC`.
    Locale,
    |v| crate::sessions::chrome::valid_locale(v)
        .then_some(())
        .ok_or("not a locale")
);
checked_string!(
    /// An IANA time zone name as a path below the zoneinfo folder: parts of
    /// `A-Za-z0-9_+-` (the first of a part a letter or digit), at most 64
    /// characters, no `.`, no empty part.
    Timezone,
    |v| {
        let part = |p: &str| {
            !p.is_empty()
                && p.starts_with(|c: char| c.is_ascii_alphanumeric())
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
        };
        let ok = v.len() <= 64 && v.split('/').all(part);
        ok.then_some(()).ok_or("not a time zone name")
    }
);
checked_string!(
    /// An encoder's device: the PCI address of a GPU or `cpu`.
    EncoderDevice,
    |v| {
        let ok = v == "cpu"
            || (!v.starts_with("video") && crate::hardware::grants::valid_device_key(v));
        ok.then_some(()).ok_or("not a PCI address or cpu")
    }
);

impl std::fmt::Debug for SessionId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SessionId({:?})", self.0)
    }
}
impl std::fmt::Debug for Locale {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Locale({:?})", self.0)
    }
}
impl std::fmt::Debug for Timezone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Timezone({:?})", self.0)
    }
}
impl std::fmt::Debug for EncoderDevice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EncoderDevice({:?})", self.0)
    }
}

/// An account id: 1 to 2^31 - 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub struct AccountId(u32);

impl AccountId {
    pub fn new(value: u32) -> Result<Self, String> {
        if (1..=i32::MAX as u32).contains(&value) {
            Ok(Self(value))
        } else {
            Err("account ids are 1 to 2147483647".into())
        }
    }
    pub fn get(self) -> u32 {
        self.0
    }
}

impl TryFrom<u32> for AccountId {
    type Error = String;
    fn try_from(value: u32) -> Result<Self, String> {
        Self::new(value)
    }
}

impl From<AccountId> for u32 {
    fn from(value: AccountId) -> u32 {
        value.0
    }
}

/// An account's creation stamp in milliseconds: at most 14 digits (it ends
/// up in a user's marker comment and in a profile's owner marker).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "u64", into = "u64")]
pub struct UserStamp(u64);

impl UserStamp {
    /// The largest stamp: 14 digits.
    pub const MAX: u64 = 99_999_999_999_999;

    pub fn new(value: u64) -> Result<Self, String> {
        if value <= Self::MAX {
            Ok(Self(value))
        } else {
            Err("the account's stamp has at most 14 digits".into())
        }
    }
    pub fn get(self) -> u64 {
        self.0
    }
}

impl TryFrom<u64> for UserStamp {
    type Error = String;
    fn try_from(value: u64) -> Result<Self, String> {
        Self::new(value)
    }
}

impl From<UserStamp> for u64 {
    fn from(value: UserStamp) -> u64 {
        value.0
    }
}

/// Chrome's device scale factor: exactly 1, 1.25, 1.5 or 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct SessionScale(crate::sessions::chrome::Scale);

impl SessionScale {
    pub fn get(self) -> crate::sessions::chrome::Scale {
        self.0
    }
}

impl TryFrom<f64> for SessionScale {
    type Error = String;
    fn try_from(value: f64) -> Result<Self, String> {
        crate::sessions::chrome::Scale::from_f64(value)
            .map(Self)
            .ok_or_else(|| "the scale is 1, 1.25, 1.5 or 2".to_string())
    }
}

impl From<SessionScale> for f64 {
    fn from(value: SessionScale) -> f64 {
        value.0.as_f64()
    }
}

/// What a session runs (`browser` is the only kind).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionKind {
    Browser,
}

/// How the stream program encodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EncoderApi {
    Nvenc,
    Vaapi,
    Software,
}

/// The H.264 encoder element: one of a fixed list, never free text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderElement {
    #[serde(rename = "nvh264enc")]
    Nvh264enc,
    #[serde(rename = "vah264enc")]
    Vah264enc,
    #[serde(rename = "x264enc")]
    X264enc,
    #[serde(rename = "openh264enc")]
    Openh264enc,
}

impl EncoderApi {
    /// Whether `element` belongs to this API.
    pub fn allows(self, element: EncoderElement) -> bool {
        matches!(
            (self, element),
            (Self::Nvenc, EncoderElement::Nvh264enc)
                | (Self::Vaapi, EncoderElement::Vah264enc)
                | (
                    Self::Software,
                    EncoderElement::X264enc | EncoderElement::Openh264enc
                )
        )
    }
}

/// The leased encoder a session's stream unit gets, named by the lease's
/// device key; the helper finds the device nodes in its own read of the
/// machine and never takes a path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionEncoder {
    pub device: EncoderDevice,
    pub api: EncoderApi,
    pub element: EncoderElement,
}

/// What [`Request::Session`] does. Every field is checked when the request
/// is read (the checked types above); ranges, the version folder and the
/// pairing of encoder fields are checked again by the helper before
/// anything is made.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub enum SessionAction {
    /// Start a session's three units: `{started, browserUid, streamUid,
    /// audio, browser: {name, version}}`. A refusal leaves nothing behind.
    Start {
        app: AppId,
        package: PackageId,
        version: VersionText,
        session: SessionId,
        user: AccountId,
        /// The account's `created_at` (milliseconds): the browser user's
        /// marker comment and the profile's owner marker carry it, so a
        /// deleted account's user and profile never serve a new account that
        /// got the same id.
        #[serde(rename = "userStamp")]
        user_stamp: UserStamp,
        kind: SessionKind,
        width: u32,
        height: u32,
        scale: SessionScale,
        audio: bool,
        locale: Locale,
        timezone: Timezone,
        /// The stream program, relative to the package's version folder.
        stream: Executable,
        encoder: SessionEncoder,
        /// Memory and cores administrators chose for the app (Control Panel
        /// → Apps), for each of the browser and stream units; absent means
        /// no limit.
        #[serde(default, skip_serializing_if = "crate::resources::Limits::is_none")]
        limits: crate::resources::Limits,
    },
    /// Stop a session's units, delete its network namespace and its two
    /// folders; the profile and the users stay: `{stopped}`.
    Stop { app: AppId, session: SessionId },
    /// Every session's units, the browser program's end reason, whether the
    /// host's addresses changed, the requirements and the nftables version.
    /// An empty struct variant: see [`HardwareAction::Probe`].
    Status {},
}

/// The version of [`FileAction`] the root helper serves (its status' `files`).
pub const FILES_VERSION: u32 = 1;
/// The most bytes one [`FileAction::Read`] answers with.
pub const MAX_FILE_READ: u64 = 1 << 40;

/// What [`Request::Files`] does. Paths are absolute server paths
/// ([`valid_server_path`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "do", rename_all = "kebab-case", deny_unknown_fields)]
pub enum FileAction {
    /// A folder's entries: `{entries: [FileStat…], truncated, unnamed}`.
    List { path: String },
    /// One entry: `{entry: FileStat}`.
    Stat { path: String },
    /// `{size, length}`, then `length` raw bytes of the file from `offset`.
    Read {
        path: String,
        offset: u64,
        length: u64,
    },
    /// A new folder, owned like the folder it is in: `{entry}`.
    Mkdir { path: String },
    /// The web server's uploaded file `from` becomes `to`: a new file is
    /// owned like its folder (mode 644), a replaced one keeps its owner and
    /// mode, and a link is written through. `from` is gone afterwards.
    Put {
        from: String,
        to: String,
        overwrite: bool,
    },
    /// Copy `from` to the new path `to`; new items are owned like `to`'s
    /// folder. With `owner` (copies into RAST's own storage) everything
    /// belongs to it instead, and links and special files stay behind:
    /// `{entry, skipped}`.
    Copy {
        from: String,
        to: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<FileOwner>,
    },
    /// Move `from` to the new path `to` (owners kept): `{entry}`.
    Move { from: String, to: String },
    /// Delete for good, folders with everything in them.
    Delete { path: String },
    /// `{bytes, entries}` under `path` (links not followed, one file system).
    Size { path: String },
}

/// The owner of copies into RAST's storage (RAST's service account).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileOwner {
    pub uid: u32,
    pub gid: u32,
}

/// One entry of a server folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileStat {
    pub name: String,
    /// `dir` or `file`: what a link leads to (`file` for broken links and
    /// special files).
    pub kind: String,
    pub size: u64,
    /// Unix milliseconds.
    pub modified: i64,
    /// Permission bits (`0o644` …).
    pub mode: u32,
    pub owner: String,
    pub group: String,
    /// A symbolic link's target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// `socket`, `fifo`, `char`, `block`, or `broken` (a link to nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub special: Option<String>,
}

/// An absolute server path without `.`, `..`, empty parts or NUL (`/` is
/// the server's root).
pub fn valid_server_path(path: &str) -> bool {
    if path == "/" {
        return true;
    }
    path.len() <= 4096
        && path.starts_with('/')
        && !path.contains('\0')
        && path[1..]
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != ".." && part.len() <= 255)
}

/// A run id: 1-64 letters, digits, `-` and `_`.
/// A `run`'s environment variables: at most [`MAX_RUN_ENV`], named with
/// letters, digits and `_` (not starting with a digit, 64 at most), with
/// [`MAX_RUN_ENV_BYTES`] of names and values in all and no NUL.
pub fn valid_env(env: &BTreeMap<String, String>) -> bool {
    let name = |name: &str| {
        let mut chars = name.chars();
        name.len() <= 64
            && chars
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
    };
    env.len() <= MAX_RUN_ENV
        && env.iter().map(|(k, v)| k.len() + v.len()).sum::<usize>() <= MAX_RUN_ENV_BYTES
        && env.iter().all(|(k, v)| name(k) && !v.contains('\0'))
}

pub fn valid_run_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// What a `run` command printed and how it ended.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunOutput {
    /// `None` when it was stopped (timed out or killed by a signal).
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    /// Output beyond [`RUN_OUTPUT`] per stream was left out.
    pub truncated: bool,
    pub timed_out: bool,
    /// The helper is from before environments (RAST 0.9.24): the command
    /// ran without the `env` it was asked with.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub env_dropped: bool,
}

/// One shell, as listed to its owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: String,
    /// 1, 2, 3 … per account, for tab names.
    pub number: u32,
    /// Unix milliseconds.
    pub created_at: i64,
    /// A browser window shows it right now.
    pub attached: bool,
    /// The program in the foreground (`bash`, `htop`, …), when known.
    #[serde(default)]
    pub program: String,
}

/// Session ids are 16 lowercase hex characters.
pub fn valid_session_id(id: &str) -> bool {
    id.len() == 16
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Why the helper could not be used.
#[derive(Debug, thiserror::Error)]
pub enum TerminalError {
    /// The helper is not installed or not running.
    #[error("the terminal helper is not running (turn it on with `sudo rast terminal enable`)")]
    Off,
    /// The helper refused the request.
    #[error("{message}")]
    Refused { code: String, message: String },
    #[error("terminal helper: {0}")]
    Io(String),
}

/// An attached shell: frames flow over `reader`/`writer`.
pub struct HostSession {
    pub info: SessionInfo,
    pub reader: BufReader<OwnedReadHalf>,
    pub writer: OwnedWriteHalf,
}

/// The web server's side of a helper socket (the root helper's, or the
/// Docker worker's for sandboxes).
#[derive(Debug, Clone)]
pub struct TerminalClient {
    socket: PathBuf,
    /// How long `open` may take to answer (starting a sandbox container).
    open_timeout: Duration,
    /// Sent with each shell and command ([`Request::Open`]).
    limits: crate::resources::Limits,
}

impl Default for TerminalClient {
    fn default() -> Self {
        Self::new(socket_path())
    }
}

impl TerminalClient {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            open_timeout: RESPONSE_TIMEOUT,
            limits: crate::resources::Limits::NONE,
        }
    }

    /// Wait up to `timeout` for `open` to answer.
    pub fn with_open_timeout(mut self, timeout: Duration) -> Self {
        self.open_timeout = timeout;
        self
    }

    /// The memory and cores a sandbox gets ([`Request::Open`]).
    pub fn with_limits(mut self, limits: crate::resources::Limits) -> Self {
        self.limits = limits;
        self
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    async fn request(
        &self,
        request: &Request,
    ) -> Result<(Value, BufReader<OwnedReadHalf>, OwnedWriteHalf), TerminalError> {
        let stream =
            match tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(&self.socket)).await {
                Err(_) => return Err(TerminalError::Io("connecting timed out".into())),
                Ok(Err(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                    ) =>
                {
                    return Err(TerminalError::Off)
                }
                Ok(Err(error)) => return Err(TerminalError::Io(error.to_string())),
                Ok(Ok(stream)) => stream,
            };
        let (read, mut write) = stream.into_split();
        let mut line = serde_json::to_vec(request).map_err(|e| TerminalError::Io(e.to_string()))?;
        line.push(b'\n');
        write
            .write_all(&line)
            .await
            .map_err(|e| TerminalError::Io(e.to_string()))?;
        let mut reader = BufReader::new(read);
        let (wait, cap) = match request {
            Request::Open { .. } => (self.open_timeout, MAX_LINE),
            // Starting a sandbox, then the command itself.
            Request::Run { timeout_secs, .. } => (
                self.open_timeout + Duration::from_secs(u64::from(*timeout_secs) + 15),
                MAX_RUN_LINE,
            ),
            Request::RunResult { wait_secs, .. } => (
                RESPONSE_TIMEOUT + Duration::from_secs(u64::from(*wait_secs)),
                MAX_RUN_LINE,
            ),
            // Copies, moves and deletes of whole folders take their time;
            // a long listing answers in one line.
            Request::Files { action, .. } => match action {
                FileAction::Copy { .. }
                | FileAction::Move { .. }
                | FileAction::Delete { .. }
                | FileAction::Size { .. }
                | FileAction::Put { .. } => {
                    (Duration::from_secs(u64::from(MAX_RUN_SECS)), MAX_LINE)
                }
                _ => (Duration::from_secs(60), MAX_RUN_LINE * 16),
            },
            // The metrics unit's sample: a quick, short answer.
            Request::Hardware {
                action: HardwareAction::Metrics { .. },
            } => (RESPONSE_TIMEOUT, crate::hardware::metrics::ANSWER_CAP),
            // The download is hashed and the unpack unit runs up to 300 s.
            Request::Hardware {
                action: HardwareAction::NvidiaLibs { .. },
            } => (Duration::from_secs(420), MAX_HARDWARE_LINE),
            // The probe's budget and the units' last wait; one short line.
            Request::Hardware { .. } => (
                crate::hardware::probe::BUDGET + Duration::from_secs(20),
                MAX_HARDWARE_LINE,
            ),
            // Three units, the tap and two sockets (up to 70 s of waits);
            // the status asks a few tools.
            Request::Session { action } => match action {
                SessionAction::Start { .. } => (Duration::from_secs(100), MAX_LINE),
                SessionAction::Stop { .. } => (Duration::from_secs(90), MAX_LINE),
                SessionAction::Status {} => (Duration::from_secs(30), MAX_LINE),
            },
            // Chowning a whole data folder takes its time; starting a unit
            // waits for `systemd-run`; the rest is quick.
            Request::App { action } => match action {
                AppAction::Prepare { .. } => (Duration::from_secs(600), MAX_LINE),
                AppAction::Start { .. } | AppAction::Stop { .. } => {
                    (Duration::from_secs(90), MAX_LINE)
                }
                _ => (Duration::from_secs(30), MAX_LINE),
            },
            _ => (RESPONSE_TIMEOUT, MAX_LINE),
        };
        let answer = tokio::time::timeout(wait, read_line_capped(&mut reader, cap))
            .await
            .map_err(|_| TerminalError::Io("no answer".into()))?
            .map_err(|e| TerminalError::Io(e.to_string()))?
            .ok_or_else(|| TerminalError::Io("the helper closed the connection".into()))?;
        let value: Value =
            serde_json::from_slice(&answer).map_err(|e| TerminalError::Io(e.to_string()))?;
        if value.get("ok").and_then(Value::as_bool) != Some(true) {
            return Err(TerminalError::Refused {
                code: value
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("error")
                    .to_string(),
                message: value
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("the terminal helper refused the request")
                    .to_string(),
            });
        }
        Ok((value, reader, write))
    }

    /// `{version, sessions, max}` when the helper runs.
    pub async fn status(&self) -> Result<Value, TerminalError> {
        Ok(self.request(&Request::Status).await?.0)
    }

    /// Do `action` on the server's files as root for `user` (see
    /// [`Request::Files`]); [`FileAction::Read`] goes through [`Self::read_file`].
    pub async fn files(&self, user: i64, action: FileAction) -> Result<Value, TerminalError> {
        Ok(self.request(&Request::Files { user, action }).await?.0)
    }

    /// The hardware probe's answer (waits for one that runs): test encodes
    /// and device queries as root, in transient units. An older helper
    /// refuses; check `status`' `hardware` first.
    pub async fn hardware_probe(&self) -> Result<crate::hardware::probe::Answer, TerminalError> {
        self.hardware_probe_skipping(SkipList::default()).await
    }

    /// The probe, leaving out the devices of `skip`. Only a helper with
    /// `hardware` of [`HARDWARE_PROBE_SKIP_SINCE`] or later takes a
    /// non-empty list: RAST checks `status` first.
    pub async fn hardware_probe_skipping(
        &self,
        skip: SkipList,
    ) -> Result<crate::hardware::probe::Answer, TerminalError> {
        let (value, ..) = self
            .request(&Request::Hardware {
                action: HardwareAction::Probe { skip },
            })
            .await?;
        serde_json::from_value(value).map_err(|e| TerminalError::Io(e.to_string()))
    }

    /// The GPU metrics unit's latest sample (see
    /// [`HardwareAction::Metrics`]), waiting 10 s at most. The helper starts
    /// or adopts the unit; an older helper refuses: check `status`'
    /// `hardware` against [`HARDWARE_METRICS_SINCE`] first.
    pub async fn gpu_metrics(
        &self,
        interval: MetricsInterval,
    ) -> Result<crate::hardware::metrics::MetricsAnswer, TerminalError> {
        let (value, ..) = self
            .request(&Request::Hardware {
                action: HardwareAction::Metrics {
                    interval_secs: interval,
                },
            })
            .await?;
        serde_json::from_value(value).map_err(|e| TerminalError::Io(e.to_string()))
    }

    /// Unpack the downloaded NVIDIA installer into RAST's library folder
    /// (see [`HardwareAction::NvidiaLibs`]). An older helper refuses; check
    /// `status`' `hardware` against [`HARDWARE_NVIDIA_SINCE`] first.
    pub async fn nvidia_libs(
        &self,
        version: &str,
        arch: crate::hardware::makeself::Arch,
        sha256: &str,
        want: crate::hardware::makeself::Want,
    ) -> Result<NvidiaLibsAnswer, TerminalError> {
        let action = HardwareAction::NvidiaLibs {
            version: DriverVersion::new(version).map_err(TerminalError::Io)?,
            arch,
            sha256: Sha256Hex::new(sha256).map_err(TerminalError::Io)?,
            want: WantedLibs::new(want),
        };
        let (value, ..) = self.request(&Request::Hardware { action }).await?;
        serde_json::from_value(value).map_err(|e| TerminalError::Io(e.to_string()))
    }

    /// Do `action` for an app package's server (see [`Request::App`]). An
    /// older helper refuses; check `status`' `apps` first.
    pub async fn app(&self, action: AppAction) -> Result<Value, TerminalError> {
        Ok(self.request(&Request::App { action }).await?.0)
    }

    /// Do `action` for browser sessions (see [`Request::Session`]). An older
    /// helper refuses; check `status`' `session` first.
    pub async fn browser_session(&self, action: SessionAction) -> Result<Value, TerminalError> {
        Ok(self.request(&Request::Session { action }).await?.0)
    }

    /// Read `length` bytes of a server file from `offset`: its `{size,
    /// length}`, and the stream the bytes come on.
    pub async fn read_file(
        &self,
        user: i64,
        path: &str,
        offset: u64,
        length: u64,
    ) -> Result<(Value, BufReader<OwnedReadHalf>), TerminalError> {
        let (value, reader, _writer) = self
            .request(&Request::Files {
                user,
                action: FileAction::Read {
                    path: path.to_string(),
                    offset,
                    length: length.min(MAX_FILE_READ),
                },
            })
            .await?;
        Ok((value, reader))
    }

    pub async fn list(&self, user: i64) -> Result<Vec<SessionInfo>, TerminalError> {
        let (value, ..) = self.request(&Request::List { user }).await?;
        serde_json::from_value(value.get("sessions").cloned().unwrap_or(Value::Null))
            .map_err(|e| TerminalError::Io(e.to_string()))
    }

    pub async fn kill(&self, user: i64, session: &str) -> Result<(), TerminalError> {
        self.request(&Request::Kill {
            user,
            session: session.to_string(),
        })
        .await
        .map(|_| ())
    }

    /// End every shell of `user`; returns how many were open.
    pub async fn kill_user(&self, user: i64) -> Result<u64, TerminalError> {
        let (value, ..) = self.request(&Request::KillUser { user }).await?;
        Ok(value.get("killed").and_then(Value::as_u64).unwrap_or(0))
    }

    /// Accounts that have shells open.
    pub async fn owners(&self) -> Result<Vec<i64>, TerminalError> {
        let (value, ..) = self.request(&Request::Owners).await?;
        serde_json::from_value(value.get("owners").cloned().unwrap_or(Value::Null))
            .map_err(|e| TerminalError::Io(e.to_string()))
    }

    /// Get ready to open shells for `user` (answers like `status`).
    pub async fn prepare(&self, user: i64, user_name: &str) -> Result<Value, TerminalError> {
        Ok(self
            .request(&Request::Prepare {
                user,
                user_name: user_name.to_string(),
            })
            .await?
            .0)
    }

    /// Run `command` for `user` (see [`Request::Run`]).
    pub async fn run(
        &self,
        user: i64,
        user_name: &str,
        command: &str,
        timeout_secs: u32,
    ) -> Result<RunOutput, TerminalError> {
        self.run_kept(user, user_name, command, timeout_secs, None)
            .await
    }

    /// [`Self::run`], its answer kept under `run_id` for
    /// [`Self::run_result`]. A helper from before kept runs is asked
    /// without the id (it refuses the request before running anything).
    pub async fn run_kept(
        &self,
        user: i64,
        user_name: &str,
        command: &str,
        timeout_secs: u32,
        run_id: Option<&str>,
    ) -> Result<RunOutput, TerminalError> {
        self.run_with(
            user,
            user_name,
            command,
            timeout_secs,
            run_id,
            &BTreeMap::new(),
        )
        .await
    }

    /// [`Self::run_kept`] with environment variables (see
    /// [`Request::Run`]). An older helper reads no request with what it
    /// does not know: it is asked again without the environment
    /// ([`RunOutput::env_dropped`]), then without the run id.
    pub async fn run_with(
        &self,
        user: i64,
        user_name: &str,
        command: &str,
        timeout_secs: u32,
        run_id: Option<&str>,
        env: &BTreeMap<String, String>,
    ) -> Result<RunOutput, TerminalError> {
        let none = BTreeMap::new();
        let mut tries = vec![(run_id, env)];
        if !env.is_empty() {
            tries.push((run_id, &none));
        }
        if run_id.is_some() {
            tries.push((None, &none));
        }
        let last = tries.len() - 1;
        for (index, (run_id, vars)) in tries.into_iter().enumerate() {
            let ask = Request::Run {
                user,
                user_name: user_name.to_string(),
                command: command.to_string(),
                timeout_secs: timeout_secs.clamp(1, MAX_RUN_SECS),
                run_id: run_id.map(str::to_string),
                env: vars.clone(),
                limits: self.limits,
            };
            match self.request(&ask).await {
                Err(TerminalError::Refused { code, message })
                    if code == "invalid" && message == "malformed request" && index < last => {}
                Err(error) => return Err(error),
                Ok((value, ..)) => {
                    let mut output: RunOutput = serde_json::from_value(value)
                        .map_err(|e| TerminalError::Io(e.to_string()))?;
                    output.env_dropped = !env.is_empty() && vars.is_empty();
                    return Ok(output);
                }
            }
        }
        Err(TerminalError::Io("the helper read no request".into()))
    }

    /// The answer of the command started with `run_id` (see
    /// [`Request::RunResult`]): `None` while it still runs after
    /// `wait_secs`.
    pub async fn run_result(
        &self,
        user: i64,
        run_id: &str,
        wait_secs: u32,
    ) -> Result<Option<RunOutput>, TerminalError> {
        let (value, ..) = self
            .request(&Request::RunResult {
                user,
                run_id: run_id.to_string(),
                wait_secs: wait_secs.min(MAX_RUN_SECS),
            })
            .await?;
        if value.get("state").and_then(Value::as_str) == Some("running") {
            return Ok(None);
        }
        serde_json::from_value(value)
            .map(Some)
            .map_err(|e| TerminalError::Io(e.to_string()))
    }

    pub async fn open(
        &self,
        user: i64,
        user_name: &str,
        cols: u16,
        rows: u16,
    ) -> Result<HostSession, TerminalError> {
        self.session(&Request::Open {
            user,
            user_name: user_name.to_string(),
            cols,
            rows,
            limits: self.limits,
        })
        .await
    }

    pub async fn attach(
        &self,
        user: i64,
        session: &str,
        cols: u16,
        rows: u16,
    ) -> Result<HostSession, TerminalError> {
        self.session(&Request::Attach {
            user,
            session: session.to_string(),
            cols,
            rows,
        })
        .await
    }

    async fn session(&self, request: &Request) -> Result<HostSession, TerminalError> {
        let (value, reader, writer) = self.request(request).await?;
        let info = serde_json::from_value(value.get("session").cloned().unwrap_or(Value::Null))
            .map_err(|e| TerminalError::Io(e.to_string()))?;
        Ok(HostSession {
            info,
            reader,
            writer,
        })
    }
}

/// End every shell of an account that is no longer an administrator (role
/// change, deactivation, deletion). Best effort: nothing to do when the
/// helper is off.
pub async fn end_shells_of(user: i64) {
    match TerminalClient::default().kill_user(user).await {
        Ok(0) | Err(TerminalError::Off) => {}
        Ok(killed) => tracing::info!(
            user,
            killed,
            "ended the terminals of a former administrator"
        ),
        Err(error) => tracing::warn!(user, error = %error, "could not end the account's terminals"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_are_strict() {
        let open: Request = serde_json::from_str(
            r#"{"op":"open","user":1,"userName":"admin","cols":80,"rows":24}"#,
        )
        .unwrap();
        assert_eq!(
            open,
            Request::Open {
                user: 1,
                user_name: "admin".into(),
                cols: 80,
                rows: 24,
                limits: crate::resources::Limits::NONE,
            }
        );
        // A sandbox's limits go with its shell; none is no field.
        let limited = Request::Open {
            user: 2,
            user_name: "bob".into(),
            cols: 80,
            rows: 24,
            limits: crate::resources::Limits {
                memory_mb: Some(2048),
                cpus: None,
            },
        };
        let text = serde_json::to_string(&limited).unwrap();
        assert!(
            text.contains(r#""limits":{"memoryMb":2048,"cpus":null}"#),
            "{text}"
        );
        assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), limited);
        let kill: Request = serde_json::from_str(r#"{"op":"kill-user","user":7}"#).unwrap();
        assert_eq!(kill, Request::KillUser { user: 7 });
        let probe: Request =
            serde_json::from_str(r#"{"op":"hardware","action":{"do":"probe"}}"#).unwrap();
        assert_eq!(
            probe,
            Request::Hardware {
                action: HardwareAction::Probe {
                    skip: SkipList::default()
                }
            }
        );
        assert_eq!(
            serde_json::to_string(&probe).unwrap(),
            r#"{"op":"hardware","action":{"do":"probe"}}"#
        );
        // The skip list: PCI addresses and V4L2 node names, at most 16.
        let skipping: Request = serde_json::from_str(
            r#"{"op":"hardware","action":{"do":"probe","skip":["0000:00:02.0","video11"]}}"#,
        )
        .unwrap();
        assert_eq!(
            skipping,
            Request::Hardware {
                action: HardwareAction::Probe {
                    skip: SkipList::new(vec!["0000:00:02.0".into(), "video11".into()]).unwrap()
                }
            }
        );
        assert_eq!(
            serde_json::to_string(&skipping).unwrap(),
            r#"{"op":"hardware","action":{"do":"probe","skip":["0000:00:02.0","video11"]}}"#
        );
        let empty: Request =
            serde_json::from_str(r#"{"op":"hardware","action":{"do":"probe","skip":[]}}"#).unwrap();
        assert_eq!(empty, probe);
        let sixteen = serde_json::to_string(&vec!["video1"; MAX_PROBE_SKIP]).unwrap();
        let line = format!(r#"{{"op":"hardware","action":{{"do":"probe","skip":{sixteen}}}}}"#);
        assert!(serde_json::from_str::<Request>(&line).is_ok(), "{line}");
        let seventeen = serde_json::to_string(&vec!["video1"; MAX_PROBE_SKIP + 1]).unwrap();
        let line = format!(r#"{{"op":"hardware","action":{{"do":"probe","skip":{seventeen}}}}}"#);
        assert!(serde_json::from_str::<Request>(&line).is_err(), "{line}");
        for bad in [
            // A path, a render node, a node without digits or with too many,
            // an address with the wrong shape, the CPU, and other types.
            r#"{"op":"hardware","action":{"do":"probe","skip":["/dev/video11"]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":["renderD128"]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":["video"]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":["video1234"]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":["0000:00:02"]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":["0000:00:02.8"]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":["0000:00:02.0 "]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":["0000:0G:02.0"]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":["cpu"]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":[""]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":[1]}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":"video11"}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":null}}"#,
            r#"{"op":"hardware","action":{"do":"probe","skip":[],"path":"/etc"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5,"skip":["video11"]}}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
        let metrics: Request =
            serde_json::from_str(r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5}}"#)
                .unwrap();
        assert_eq!(
            metrics,
            Request::Hardware {
                action: HardwareAction::Metrics {
                    interval_secs: MetricsInterval::new(5).unwrap()
                }
            }
        );
        assert_eq!(
            serde_json::to_string(&metrics).unwrap(),
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5}}"#
        );
        for secs in [1, 60] {
            let line =
                format!(r#"{{"op":"hardware","action":{{"do":"metrics","intervalSecs":{secs}}}}}"#);
            assert!(serde_json::from_str::<Request>(&line).is_ok(), "{line}");
        }
        for bad in [
            // The interval: 1 to 60, an integer, present.
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":0}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":61}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":-1}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":"5"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5.5}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":null}}"#,
            r#"{"op":"hardware","action":{"do":"metrics"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","interval_secs":5}}"#,
            // Nothing names a device, path, unit, PMU or command.
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5,"device":"/dev/nvidia0"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5,"path":"/run/x"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5,"unit":"sshd"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5,"pmu":"i915"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5,"command":"id"}}"#,
            r#"{"op":"hardware","action":{"do":"metrics","intervalSecs":5},"user":1}"#,
            r#"{"op":"hardware","action":{"do":"Metrics","intervalSecs":5}}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
        for bad in [
            // Extra fields, paths, devices, elements and commands.
            r#"{"op":"hardware","action":{"do":"probe","device":"/dev/dri/renderD128"}}"#,
            r#"{"op":"hardware","action":{"do":"probe","path":"/etc/shadow"}}"#,
            r#"{"op":"hardware","action":{"do":"probe","element":"x264enc"}}"#,
            r#"{"op":"hardware","action":{"do":"probe","command":"id"}}"#,
            r#"{"op":"hardware","action":{"do":"probe"},"user":1}"#,
            r#"{"op":"hardware","action":{"do":"probe"},"path":"/dev/null"}"#,
            r#"{"op":"hardware","action":{"do":"exec","command":"id"}}"#,
            r#"{"op":"hardware","action":{"do":"nvml"}}"#,
            r#"{"op":"hardware","action":{"do":"Probe"}}"#,
            r#"{"op":"hardware","action":{}}"#,
            r#"{"op":"hardware","action":"probe"}"#,
            r#"{"op":"hardware"}"#,
            r#"{"op":"hardware","do":"probe"}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
        for bad in [
            r#"{"op":"exec","cmd":"id"}"#,
            r#"{"op":"open","user":1,"userName":"a","cols":80,"rows":24,"command":"id"}"#,
            r#"{"op":"attach","user":1,"cols":80,"rows":24}"#,
            r#"{"op":"list"}"#,
            r#"{"user":1}"#,
        ] {
            assert!(serde_json::from_str::<Request>(bad).is_err(), "{bad}");
        }
        app_requests_are_strict();
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn start_line(extra: &str) -> String {
        format!(
            r#"{{"op":"app","action":{{"do":"start","app":"agent","package":"ai-agent","version":"1.20.0","executable":"bin/rast-ai-agent","rastVersion":"0.12.0","hostApi":11,"token":"{TOKEN}"{extra}}}}}"#
        )
    }

    /// The `app` op's cases of [`requests_are_strict`].
    fn app_requests_are_strict() {
        let start: Request = serde_json::from_str(&start_line(
            r#","rustLog":"info","env":{"RAST_ANTIGRAVITY_CLIENT_ID":"id-1","RAST_ANTIGRAVITY_CLIENT_SECRET":"s3cr3t.~+/=:-"}"#,
        ))
        .unwrap();
        let Request::App {
            action:
                AppAction::Start {
                    app,
                    executable,
                    host_api,
                    env,
                    ..
                },
        } = &start
        else {
            panic!("{start:?}");
        };
        assert_eq!(
            (app.as_str(), executable.as_str(), host_api.get()),
            ("agent", "bin/rast-ai-agent", 11)
        );
        assert_eq!(env.iter().count(), 2);
        // The secrets stay out of debug lines, and the request round-trips.
        let shown = format!("{start:?}");
        assert!(
            !shown.contains(TOKEN) && !shown.contains("s3cr3t"),
            "{shown}"
        );
        let again: Request = serde_json::from_str(&serde_json::to_string(&start).unwrap()).unwrap();
        assert_eq!(again, start);

        for good in [
            r#"{"op":"app","action":{"do":"prepare","app":"agent"}}"#,
            r#"{"op":"app","action":{"do":"stop","app":"a"}}"#,
            r#"{"op":"app","action":{"do":"status"}}"#,
            r#"{"op":"app","action":{"do":"open-socket","app":"rastweb"}}"#,
        ] {
            assert!(serde_json::from_str::<Request>(good).is_ok(), "{good}");
        }
        assert_eq!(
            serde_json::to_string(&Request::App {
                action: AppAction::Status {}
            })
            .unwrap(),
            r#"{"op":"app","action":{"do":"status"}}"#
        );
        let long = "a".repeat(41);
        let mut bad: Vec<String> = [
            // Extra fields at every level.
            r#"{"op":"app","action":{"do":"prepare","app":"agent","user":"root"}}"#,
            r#"{"op":"app","action":{"do":"prepare","app":"agent","path":"/etc"}}"#,
            r#"{"op":"app","action":{"do":"stop","app":"agent","unit":"ssh.service"}}"#,
            r#"{"op":"app","action":{"do":"status","property":"User=root"}}"#,
            r#"{"op":"app","action":{"do":"status","command":"id"}}"#,
            r#"{"op":"app","action":{"do":"open-socket","app":"agent","path":"/x"}}"#,
            r#"{"op":"app","action":{"do":"prepare","app":"agent"},"user":1}"#,
            r#"{"op":"app","do":"prepare","app":"agent"}"#,
            // Other actions, missing parts, wrong shapes.
            r#"{"op":"app","action":{"do":"exec","command":"id"}}"#,
            r#"{"op":"app","action":{"do":"Prepare","app":"agent"}}"#,
            r#"{"op":"app","action":{"do":"prepare"}}"#,
            r#"{"op":"app","action":{}}"#,
            r#"{"op":"app","action":"status"}"#,
            r#"{"op":"app"}"#,
            // App ids.
            r#"{"op":"app","action":{"do":"prepare","app":"a/b"}}"#,
            r#"{"op":"app","action":{"do":"prepare","app":".."}}"#,
            r#"{"op":"app","action":{"do":"prepare","app":"../etc"}}"#,
            r#"{"op":"app","action":{"do":"prepare","app":"Agent"}}"#,
            r#"{"op":"app","action":{"do":"prepare","app":"agent-"}}"#,
            r#"{"op":"app","action":{"do":"prepare","app":""}}"#,
            r#"{"op":"app","action":{"do":"prepare","app":"a b"}}"#,
            r#"{"op":"app","action":{"do":"stop","app":"a;id"}}"#,
        ]
        .map(str::to_string)
        .into();
        bad.push(format!(
            r#"{{"op":"app","action":{{"do":"prepare","app":"{long}"}}}}"#
        ));
        // Start: extra fields, then every field wrong in turn.
        bad.push(start_line(r#","user":"root""#));
        bad.push(start_line(r#","unit":"x.service""#));
        bad.push(start_line(r#","path":"/etc""#));
        bad.push(start_line(r#","property":"User=root""#));
        bad.push(start_line(r#","command":"id""#));
        for (from, to) in [
            (r#""package":"ai-agent""#, r#""package":"Ai/Agent""#),
            (r#""package":"ai-agent""#, r#""package":"""#),
            (r#""version":"1.20.0""#, r#""version":"1.20 0""#),
            (r#""version":"1.20.0""#, r#""version":"1.20.0'""#),
            (r#""version":"1.20.0""#, r#""version":"1.20.0\"x""#),
            (r#""version":"1.20.0""#, r#""version":"../1.0""#),
            (r#""version":"1.20.0""#, r#""version":"""#),
            (r#""version":"1.20.0""#, r#""version":"1.0.0;id""#),
            (r#""rastVersion":"0.12.0""#, r#""rastVersion":"0.12 0""#),
            (
                r#""executable":"bin/rast-ai-agent""#,
                r#""executable":"/bin/sh""#,
            ),
            (
                r#""executable":"bin/rast-ai-agent""#,
                r#""executable":"../x""#,
            ),
            (
                r#""executable":"bin/rast-ai-agent""#,
                r#""executable":"bin/../x""#,
            ),
            (
                r#""executable":"bin/rast-ai-agent""#,
                r#""executable":"bin//x""#,
            ),
            (
                r#""executable":"bin/rast-ai-agent""#,
                r#""executable":"bin/a b""#,
            ),
            (
                r#""executable":"bin/rast-ai-agent""#,
                r#""executable":"bin/$x""#,
            ),
            (r#""executable":"bin/rast-ai-agent""#, r#""executable":"""#),
            (r#""hostApi":11"#, r#""hostApi":0"#),
            (r#""hostApi":11"#, r#""hostApi":1000"#),
            (r#""hostApi":11"#, r#""hostApi":"11""#),
            (r#""hostApi":11"#, r#""hostApi":-1"#),
        ] {
            bad.push(start_line("").replace(from, to));
        }
        let uppercase = TOKEN.to_uppercase();
        for token in [
            "".to_string(),
            "abc".to_string(),
            uppercase,
            format!("{TOKEN}0"),
            TOKEN.replace('0', "g"),
            TOKEN.replace('1', "\\n"),
        ] {
            bad.push(start_line("").replace(TOKEN, &token));
        }
        for extra in [
            r#","rustLog":"info\nX=1""#,
            r#","rustLog":"info 'x'""#,
            r#","rustLog":"$HOME""#,
            // Environment names outside the rule, and too many.
            r#","env":{"PATH":"x"}"#,
            r#","env":{"LD_PRELOAD":"/x.so"}"#,
            r#","env":{"RAST_APP_TOKEN":"abc"}"#,
            r#","env":{"RAST__CLIENT_ID":"a"}"#,
            r#","env":{"RAST_x_CLIENT_ID":"a"}"#,
            r#","env":{"RAST_A_CLIENT_ID ":"a"}"#,
            r#","env":{"RAST_A_CLIENT_IDX":"a"}"#,
            // Values with a newline, quote, `$`, backslash, space; empty.
            r#","env":{"RAST_A_CLIENT_ID":"a\nB=1"}"#,
            r#","env":{"RAST_A_CLIENT_ID":"a\"b"}"#,
            r#","env":{"RAST_A_CLIENT_ID":"a'b"}"#,
            r#","env":{"RAST_A_CLIENT_ID":"$HOME"}"#,
            r#","env":{"RAST_A_CLIENT_ID":"a\\b"}"#,
            r#","env":{"RAST_A_CLIENT_ID":"a b"}"#,
            r#","env":{"RAST_A_CLIENT_ID":"a#b"}"#,
            r#","env":{"RAST_A_CLIENT_ID":"a%b"}"#,
            r#","env":{"RAST_A_CLIENT_ID":""}"#,
            r#","env":{"RAST_A_CLIENT_ID":1}"#,
            r#","env":["RAST_A_CLIENT_ID"]"#,
        ] {
            bad.push(start_line(extra));
        }
        let many: Vec<String> = (0..17)
            .map(|i| format!(r#""RAST_V{i}_CLIENT_ID":"x""#))
            .collect();
        bad.push(start_line(&format!(r#","env":{{{}}}"#, many.join(","))));
        bad.push(start_line(&format!(
            r#","env":{{"RAST_A_CLIENT_ID":"{}"}}"#,
            "x".repeat(1025)
        )));
        for line in &bad {
            assert!(serde_json::from_str::<Request>(line).is_err(), "{line}");
        }
        // The limits themselves are fine.
        let many: Vec<String> = (0..16)
            .map(|i| format!(r#""RAST_V{i}_CLIENT_ID":"x""#))
            .collect();
        for ok in [
            start_line(&format!(r#","env":{{{}}}"#, many.join(","))),
            start_line(&format!(
                r#","env":{{"RAST_A_CLIENT_ID":"{}"}}"#,
                "x".repeat(1024)
            )),
            start_line("").replace(
                r#""app":"agent""#,
                &format!(r#""app":"{}""#, "a".repeat(40)),
            ),
        ] {
            assert!(serde_json::from_str::<Request>(&ok).is_ok(), "{ok}");
        }
    }

    #[test]
    fn nvidia_libs_requests_are_strict() {
        use crate::hardware::makeself::{Arch, Want};
        let sha = "ab".repeat(32);
        let line = |version: &str, arch: &str, sha: &str, want: &str, extra: &str| {
            format!(
                r#"{{"op":"hardware","action":{{"do":"nvidia-libs","version":"{version}","arch":"{arch}","sha256":"{sha}","want":{want}{extra}}}}}"#
            )
        };
        let good = line("595.112.07", "x86_64", &sha, r#"["encode","decode"]"#, "");
        let request: Request = serde_json::from_str(&good).unwrap();
        assert_eq!(
            request,
            Request::Hardware {
                action: HardwareAction::NvidiaLibs {
                    version: DriverVersion::new("595.112.07").unwrap(),
                    arch: Arch::X86_64,
                    sha256: Sha256Hex::new(sha.clone()).unwrap(),
                    want: WantedLibs::new(Want { cuda: false }),
                }
            }
        );
        // It goes out as it came in.
        assert_eq!(serde_json::to_string(&request).unwrap(), good);
        let with_cuda = line(
            "595.112.07",
            "aarch64",
            &sha,
            r#"["encode","decode","cuda"]"#,
            "",
        );
        let request: Request = serde_json::from_str(&with_cuda).unwrap();
        assert_eq!(serde_json::to_string(&request).unwrap(), with_cuda);
        let Request::Hardware {
            action: HardwareAction::NvidiaLibs { want, arch, .. },
        } = request
        else {
            panic!("not an nvidia-libs request");
        };
        assert!(want.get().cuda);
        assert_eq!(arch, Arch::Aarch64);

        // A path, a version that is not a version, an unknown want, another
        // field, a hash of the wrong shape: none parses.
        let upper = sha.to_uppercase();
        let short = &sha[..63];
        let not_hex = "g".repeat(64);
        let ok_want = r#"["encode","decode"]"#;
        let mut bad = vec![
            line("595.112.07", "x86_64", &sha, ok_want, r#","path":"/etc""#),
            line("595.112.07", "x86_64", &sha, ok_want, r#","file":"x.run""#),
            line("595.112.07", "x86_64", &sha, ok_want, r#","unit":"ssh""#),
            line("595.112.07", "x86_64", &sha, ok_want, r#","dir":"/tmp""#),
            line("../etc", "x86_64", &sha, ok_want, ""),
            line("595.112.07/../x", "x86_64", &sha, ok_want, ""),
            line("595.112.07;id", "x86_64", &sha, ok_want, ""),
            line("595.", "x86_64", &sha, ok_want, ""),
            line("", "x86_64", &sha, ok_want, ""),
            line("595.112.07", "arm", &sha, ok_want, ""),
            line("595.112.07", "x86_64 ", &sha, ok_want, ""),
            line("595.112.07", "../x86_64", &sha, ok_want, ""),
            line("595.112.07", "x86_64", &upper, ok_want, ""),
            line("595.112.07", "x86_64", short, ok_want, ""),
            line("595.112.07", "x86_64", &not_hex, ok_want, ""),
            line("595.112.07", "x86_64", "", ok_want, ""),
            line("595.112.07", "x86_64", &sha, r#"["encode"]"#, ""),
            line("595.112.07", "x86_64", &sha, r#"["decode","encode"]"#, ""),
            line(
                "595.112.07",
                "x86_64",
                &sha,
                r#"["encode","decode","encode"]"#,
                "",
            ),
            line(
                "595.112.07",
                "x86_64",
                &sha,
                r#"["encode","decode","cuda","extra"]"#,
                "",
            ),
            line("595.112.07", "x86_64", &sha, r#"["encode,decode"]"#, ""),
            line(
                "595.112.07",
                "x86_64",
                &sha,
                r#"["encode","decode","ptx"]"#,
                "",
            ),
            line("595.112.07", "x86_64", &sha, r#"[]"#, ""),
            line("595.112.07", "x86_64", &sha, r#""encode,decode""#, ""),
            line("595.112.07", "x86_64", &sha, r#"null"#, ""),
            r#"{"op":"hardware","action":{"do":"nvidia-libs"}}"#.to_string(),
            format!(
                r#"{{"op":"hardware","action":{{"do":"nvidia-libs","version":"595.1","sha256":"{sha}","want":["encode","decode"]}}}}"#
            ),
            r#"{"op":"hardware","action":{"do":"nvidia_libs","version":"595.1"}}"#.to_string(),
        ];
        bad.push(good.replace(r#""do":"nvidia-libs""#, r#""do":"Nvidia-Libs""#));
        for line in bad {
            assert!(serde_json::from_str::<Request>(&line).is_err(), "{line}");
        }
        // The helper's version gap: 4 serves it, the probe's skip list was 3.
        assert_eq!(HARDWARE_VERSION, HARDWARE_NVIDIA_SINCE);
        const { assert!(HARDWARE_NVIDIA_SINCE > HARDWARE_PROBE_SKIP_SINCE) };
    }

    fn session_start(patch: impl Fn(&str) -> String) -> String {
        patch(
            r#"{"op":"session","action":{"do":"start","app":"browser","package":"rast-browser","version":"0.1.0","session":"s3f9a0c41d2b7e655","user":7,"userStamp":1780000000000,"kind":"browser","width":1920,"height":1080,"scale":1.25,"audio":true,"locale":"en-US","timezone":"Europe/Berlin","stream":"bin/rast-browser-stream","encoder":{"device":"0000:01:00.0","api":"nvenc","element":"nvh264enc"}}}"#,
        )
    }

    #[test]
    fn session_requests_are_strict() {
        let good: Request = serde_json::from_str(&session_start(str::to_string)).unwrap();
        let Request::Session {
            action:
                SessionAction::Start {
                    app,
                    session,
                    user,
                    scale,
                    encoder,
                    stream,
                    ..
                },
        } = &good
        else {
            panic!("{good:?}");
        };
        assert_eq!(
            (app.as_str(), session.as_str(), user.get(), stream.as_str()),
            ("browser", "s3f9a0c41d2b7e655", 7, "bin/rast-browser-stream")
        );
        assert_eq!(f64::from(*scale), 1.25);
        assert!(matches!(
            &good,
            Request::Session {
                action: SessionAction::Start { user_stamp, .. }
            } if user_stamp.get() == 1_780_000_000_000
        ));
        assert_eq!(
            (encoder.device.as_str(), encoder.api, encoder.element),
            ("0000:01:00.0", EncoderApi::Nvenc, EncoderElement::Nvh264enc)
        );
        // It round-trips, and the scale stays a plain number.
        let text = serde_json::to_string(&good).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), good);
        assert!(text.contains(r#""scale":1.25"#), "{text}");
        for other in [
            r#"{"op":"session","action":{"do":"stop","app":"browser","session":"s3f9a0c41d2b7e655"}}"#,
            r#"{"op":"session","action":{"do":"status"}}"#,
        ] {
            assert!(serde_json::from_str::<Request>(other).is_ok(), "{other}");
        }
        let swaps: [(&str, &str); 25] = [
            // Ids and names that are no ids.
            (
                r#""session":"s3f9a0c41d2b7e655""#,
                r#""session":"s3f9a0c41d2b7e65""#,
            ),
            (
                r#""session":"s3f9a0c41d2b7e655""#,
                r#""session":"S3F9A0C41D2B7E655""#,
            ),
            (
                r#""session":"s3f9a0c41d2b7e655""#,
                r#""session":"../etc/passwd""#,
            ),
            (r#""app":"browser""#, r#""app":"../browser""#),
            (r#""user":7"#, r#""user":0"#),
            (r#""user":7"#, r#""user":2147483648"#),
            (r#""user":7"#, r#""user":-1"#),
            (r#""userStamp":1780000000000"#, r#""userStamp":-1"#),
            (
                r#""userStamp":1780000000000"#,
                r#""userStamp":100000000000000"#,
            ),
            (r#""userStamp":1780000000000"#, r#""userStamp":"17800""#),
            (r#""kind":"browser""#, r#""kind":"terminal""#),
            // The scale is one of four.
            (r#""scale":1.25"#, r#""scale":3"#),
            (r#""scale":1.25"#, r#""scale":"1.25""#),
            (r#""locale":"en-US""#, r#""locale":"en_US""#),
            (r#""locale":"en-US""#, r#""locale":"--kiosk""#),
            // A zone is a name, not a path.
            (
                r#""timezone":"Europe/Berlin""#,
                r#""timezone":"../Europe/Berlin""#,
            ),
            (
                r#""timezone":"Europe/Berlin""#,
                r#""timezone":"/etc/passwd""#,
            ),
            (
                r#""timezone":"Europe/Berlin""#,
                r#""timezone":"Europe Berlin""#,
            ),
            (
                r#""timezone":"Europe/Berlin""#,
                r#""timezone":"Europe/Berlin;rm""#,
            ),
            // The stream program is a safe relative path.
            (
                r#""stream":"bin/rast-browser-stream""#,
                r#""stream":"/bin/sh""#,
            ),
            (
                r#""stream":"bin/rast-browser-stream""#,
                r#""stream":"bin/../../sh""#,
            ),
            // The encoder: a PCI address or cpu, an API and an element of the list.
            (r#""device":"0000:01:00.0""#, r#""device":"/dev/nvidia0""#),
            (r#""device":"0000:01:00.0""#, r#""device":"video11""#),
            (r#""api":"nvenc""#, r#""api":"cuda""#),
            (
                r#""element":"nvh264enc""#,
                r#""element":"x264enc ! fdsink""#,
            ),
        ];
        for (from, to) in swaps {
            let line = session_start(|s| s.replace(from, to));
            assert_ne!(line, session_start(str::to_string), "{from}");
            assert!(serde_json::from_str::<Request>(&line).is_err(), "{to}");
        }
        // Unknown fields anywhere and missing ones.
        for line in [
            session_start(|s| s.replace(r#""audio":true"#, r#""audio":true,"flags":"--no-sandbox""#)),
            session_start(|s| {
                s.replace(
                    r#""element":"nvh264enc""#,
                    r#""element":"nvh264enc","node":"/dev/nvidia0""#,
                )
            }),
            session_start(|s| s.replace(r#""audio":true,"#, "")),
            session_start(|s| s.replace(r#""userStamp":1780000000000,"#, "")),
            session_start(|s| s.replace(r#""encoder":{"device":"0000:01:00.0","api":"nvenc","element":"nvh264enc"}"#, r#""encoder":{"api":"nvenc"}"#)),
            r#"{"op":"session","action":{"do":"stop","app":"browser","session":"s3f9a0c41d2b7e655","force":true}}"#.to_string(),
            r#"{"op":"session","action":{"do":"status","app":"browser"}}"#.to_string(),
            r#"{"op":"session","action":{"do":"restart"}}"#.to_string(),
            r#"{"op":"session","action":"start"}"#.to_string(),
            r#"{"op":"session"}"#.to_string(),
        ] {
            assert!(serde_json::from_str::<Request>(&line).is_err(), "{line}");
        }
        // An encoder device may be the CPU.
        assert!(EncoderDevice::new("cpu").is_ok());
        assert_eq!(SESSION_VERSION, 1);
    }

    #[test]
    fn session_ids_are_checked() {
        assert!(valid_session_id("0123456789abcdef"));
        for bad in [
            "",
            "0123456789ABCDEF",
            "0123456789abcde",
            "../../etc/passwd",
            "0123456789abcdefg",
        ] {
            assert!(!valid_session_id(bad), "{bad}");
        }
    }
}
