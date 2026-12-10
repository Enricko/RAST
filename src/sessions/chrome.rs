//! Google Chrome or Chromium for a session (`docs/BROWSER-DESIGN.md` §18.8):
//! finding the program on disk, reading its version from the package
//! manager, Chrome's fixed flags and the managed policy.
//!
//! Nothing here starts a process. Discovery takes a root path (`/` in
//! production, a fixture tree in tests); the package manager is asked through
//! a function the caller passes in. A package never chooses a flag: the
//! browser program builds the list from [`flags`] and nothing else.

use std::{
    fs,
    io::Read,
    os::unix::fs::MetadataExt,
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use crate::hardware::distro::Manager;

/// Which browser a candidate path holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserKind {
    Chrome,
    Chromium,
}

impl BrowserKind {
    /// The name on the page and in the activity log.
    pub fn name(self) -> &'static str {
        match self {
            Self::Chrome => "Google Chrome",
            Self::Chromium => "Chromium",
        }
    }
}

/// One place a browser may be installed (§18.8's table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Candidate {
    pub kind: BrowserKind,
    /// The program, absolute.
    pub path: &'static str,
    /// Where the browser reads its managed policy.
    pub policy_dir: &'static str,
    /// The folder the unit hides (`TemporaryFileSystem=<this>:ro`) to bind
    /// the session's policy in.
    pub etc_folder: &'static str,
}

/// The fixed list, in order: Google Chrome, then Chromium on Debian and
/// Arch, on Fedora and the RHEL family, and on openSUSE.
pub const CANDIDATES: [Candidate; 4] = [
    Candidate {
        kind: BrowserKind::Chrome,
        path: "/opt/google/chrome/chrome",
        policy_dir: "/etc/opt/chrome/policies/managed",
        etc_folder: "/etc/opt",
    },
    Candidate {
        kind: BrowserKind::Chromium,
        path: "/usr/lib/chromium/chromium",
        policy_dir: "/etc/chromium/policies/managed",
        etc_folder: "/etc/chromium",
    },
    Candidate {
        kind: BrowserKind::Chromium,
        path: "/usr/lib64/chromium-browser/chromium-browser",
        policy_dir: "/etc/chromium/policies/managed",
        etc_folder: "/etc/chromium",
    },
    Candidate {
        kind: BrowserKind::Chromium,
        path: "/usr/lib64/chromium/chromium",
        policy_dir: "/etc/chromium/policies/managed",
        etc_folder: "/etc/chromium",
    },
];

impl Candidate {
    /// The folder that holds the program.
    pub fn folder(&self) -> &'static str {
        self.path.rsplit_once('/').map_or("/", |(dir, _)| dir)
    }
}

/// Why a candidate was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The path cannot be read.
    Unreadable,
    /// A link or folder link that leaves the candidate's folder, or points
    /// nowhere.
    Link,
    /// It resolves into a snap (Ubuntu's `chromium-browser` is a stub that
    /// starts the snap).
    Snap,
    /// Not a regular file.
    NotRegular,
    /// Not an ELF program (a script, for one).
    NotElf,
    /// Not owned by the trusted owner (root).
    Owner,
    /// Writable by its group or by everyone.
    Writable,
    /// Not executable.
    NotExecutable,
}

impl Refusal {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Unreadable => "cannot be read",
            Self::Link => "is a link that leaves its folder",
            Self::Snap => "belongs to a snap",
            Self::NotRegular => "is not a regular file",
            Self::NotElf => "is not an ELF program (a script, perhaps)",
            Self::Owner => "is not owned by root",
            Self::Writable => "is writable by someone other than root",
            Self::NotExecutable => "is not executable",
        }
    }
}

/// Discovery found no usable browser.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DiscoverError {
    /// None of the paths exists.
    #[error("no Google Chrome or Chromium is installed")]
    NotFound,
    /// A path exists and failed a check; discovery stops there instead of
    /// moving on to the next browser.
    #[error("the browser at {path} {}", .reason.describe())]
    Refused { path: &'static str, reason: Refusal },
}

impl DiscoverError {
    /// The helper's refusal code (§18.3).
    pub fn code(&self) -> &'static str {
        "no_browser"
    }
}

/// A browser found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Browser {
    pub candidate: Candidate,
    /// The program's path after resolving links (absolute, below `/`).
    pub path: String,
    /// The version the package manager reports; `None` when it knows
    /// nothing about the file.
    pub version: Option<String>,
}

impl Browser {
    pub fn kind(&self) -> BrowserKind {
        self.candidate.kind
    }

    pub fn name(&self) -> &'static str {
        self.candidate.kind.name()
    }

    /// The browser's folder when it lies below `/opt`: the unit binds it
    /// read-only because `/opt` is hidden.
    pub fn opt_folder(&self) -> Option<&'static str> {
        let folder = self.candidate.folder();
        folder.starts_with("/opt/").then_some(folder)
    }

    /// "Google Chrome 158" (the major version), or the bare name.
    pub fn display(&self) -> String {
        match self.version.as_deref().and_then(|v| v.split('.').next()) {
            Some(major) => format!("{} {major}", self.name()),
            None => self.name().to_string(),
        }
    }
}

/// Where a link may not lead: the snap trees.
fn in_snap(logical: &str) -> bool {
    ["/snap/", "/var/lib/snapd/snap/", "/usr/lib/snapd/"]
        .iter()
        .any(|p| logical.starts_with(p))
}

fn check(root: &Path, candidate: &Candidate, trusted_uid: u32) -> Result<String, Refusal> {
    let full = root.join(candidate.path.trim_start_matches('/'));
    // Every link on the way, the program's own included, is resolved; the
    // result must stay below the candidate's folder.
    let real = fs::canonicalize(&full).map_err(|_| Refusal::Link)?;
    let root_real = fs::canonicalize(root).map_err(|_| Refusal::Unreadable)?;
    let logical = match real.strip_prefix(&root_real) {
        Ok(rest) => format!("/{}", rest.to_string_lossy()),
        Err(_) => return Err(Refusal::Link),
    };
    if in_snap(&logical) {
        return Err(Refusal::Snap);
    }
    let folder = format!("{}/", candidate.folder());
    if !logical.starts_with(&folder) {
        return Err(Refusal::Link);
    }
    let meta = fs::metadata(&real).map_err(|_| Refusal::Unreadable)?;
    if !meta.is_file() {
        return Err(Refusal::NotRegular);
    }
    if meta.uid() != trusted_uid {
        return Err(Refusal::Owner);
    }
    if meta.mode() & 0o022 != 0 {
        return Err(Refusal::Writable);
    }
    if meta.mode() & 0o111 == 0 {
        return Err(Refusal::NotExecutable);
    }
    let mut head = Vec::new();
    fs::File::open(&real)
        .and_then(|f| f.take(512).read_to_end(&mut head))
        .map_err(|_| Refusal::Unreadable)?;
    if !head.starts_with(b"\x7fELF") {
        let snap_stub = head.windows(4).any(|w| w == b"snap");
        return Err(if snap_stub {
            Refusal::Snap
        } else {
            Refusal::NotElf
        });
    }
    Ok(logical)
}

/// The first usable browser below `root`, owned by root.
pub fn discover(root: &Path) -> Result<Browser, DiscoverError> {
    discover_owned_by(root, 0)
}

/// [`discover`] with another trusted owner (tests, whose fixture files are
/// the test user's).
///
/// A candidate that does not exist is skipped. One that exists and fails a
/// check ends the search with that refusal: a tampered Chrome is no reason to
/// start another browser quietly.
pub fn discover_owned_by(root: &Path, trusted_uid: u32) -> Result<Browser, DiscoverError> {
    for candidate in CANDIDATES {
        let full = root.join(candidate.path.trim_start_matches('/'));
        match fs::symlink_metadata(&full) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => {
                return Err(DiscoverError::Refused {
                    path: candidate.path,
                    reason: Refusal::Unreadable,
                })
            }
            Ok(_) => {}
        }
        return match check(root, &candidate, trusted_uid) {
            Ok(path) => Ok(Browser {
                candidate,
                path,
                version: None,
            }),
            Err(reason) => Err(DiscoverError::Refused {
                path: candidate.path,
                reason,
            }),
        };
    }
    Err(DiscoverError::NotFound)
}

// ------------------------------------------------------------ the version

/// Letters, digits and `._/-` only, absolute: a path safe to pass to a
/// package tool.
fn plain_path(path: &str) -> bool {
    path.starts_with('/')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._/-".contains(&b))
}

fn plain_package(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name.len() <= 100
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-._".contains(&b))
}

/// The command that names the package owning `path` (`dpkg-query -S`,
/// `rpm -qf`, `pacman -Qo`), program first. `None` for a path with odd
/// characters.
pub fn owner_argv(manager: Manager, path: &str) -> Option<Vec<String>> {
    if !plain_path(path) {
        return None;
    }
    let argv: &[&str] = match manager {
        Manager::Apt => &["/usr/bin/dpkg-query", "-S", path],
        Manager::Dnf | Manager::Zypper => &["/usr/bin/rpm", "-qf", "--qf", "%{NAME}\\n", path],
        Manager::Pacman => &["/usr/bin/pacman", "-Qo", path],
    };
    Some(argv.iter().map(|s| s.to_string()).collect())
}

/// The package named in [`owner_argv`]'s output.
pub fn parse_owner(manager: Manager, output: &str) -> Option<String> {
    let line = output.lines().next()?.trim();
    let name = match manager {
        // `name[:arch][, other]: /path`
        Manager::Apt => line.split_once(':')?.0.split(',').next()?.trim(),
        // `/path is owned by name version`
        Manager::Pacman => line.split_once(" is owned by ")?.1.split(' ').next()?,
        Manager::Dnf | Manager::Zypper => line,
    };
    plain_package(name).then(|| name.to_string())
}

/// The command that prints the installed version of `package`.
pub fn version_argv(manager: Manager, package: &str) -> Option<Vec<String>> {
    if !plain_package(package) {
        return None;
    }
    let argv: &[&str] = match manager {
        Manager::Apt => &["/usr/bin/dpkg-query", "-W", package],
        Manager::Dnf | Manager::Zypper => &["/usr/bin/rpm", "-q", "--qf", "%{VERSION}\\n", package],
        Manager::Pacman => &["/usr/bin/pacman", "-Q", package],
    };
    Some(argv.iter().map(|s| s.to_string()).collect())
}

/// The browser's own version in [`version_argv`]'s output: digits and dots,
/// without epoch, packager revision or distribution suffix. Anything else is
/// no version.
pub fn parse_version(manager: Manager, output: &str) -> Option<String> {
    let line = output.lines().next()?.trim();
    let raw = match manager {
        // `name[:arch]<TAB>version`
        Manager::Apt => line.split_once('\t')?.1,
        // `name version`
        Manager::Pacman => line.split_once(' ')?.1,
        Manager::Dnf | Manager::Zypper => line,
    };
    let raw = raw.trim();
    let raw = match raw.split_once(':') {
        Some((epoch, rest)) if epoch.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => raw,
    };
    let version = raw.split(['-', '~', '+']).next()?;
    let parts: Vec<&str> = version.split('.').collect();
    let ok = (1..=6).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 9 && p.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| version.to_string())
}

/// The version of `browser` from the package manager's database, never from
/// running the program. `run` executes an argv (from [`owner_argv`] and
/// [`version_argv`]) unprivileged with a short timeout and returns its output
/// when it succeeded. The version stays `None` when the manager knows nothing
/// about the file.
pub fn read_version(
    browser: &mut Browser,
    manager: Manager,
    run: &mut dyn FnMut(&[String]) -> Option<String>,
) {
    browser.version = owner_argv(manager, &browser.path)
        .and_then(|argv| run(&argv))
        .and_then(|out| parse_owner(manager, &out))
        .and_then(|package| version_argv(manager, &package))
        .and_then(|argv| run(&argv))
        .and_then(|out| parse_version(manager, &out));
}

/// The package tools get this long to answer.
const QUERY_WAIT: Duration = Duration::from_secs(5);
/// The most output kept of a package tool.
const QUERY_CAP: usize = 64 * 1024;

/// Runs one package-manager query for [`read_version`]: `argv[0]` is an
/// absolute program, the environment is empty but `LC_ALL=C` and a plain
/// `PATH`, stdin is `/dev/null`, stderr is dropped, at most
/// 64 KiB of output is kept, and the program is stopped after five seconds
/// (as the owner lookup of `hardware::distro` does). The output when it
/// exited with success.
pub fn system_runner(argv: &[String]) -> Option<String> {
    run_capped(argv, QUERY_WAIT)
}

fn run_capped(argv: &[String], wait: Duration) -> Option<String> {
    let (program, args) = argv.split_first()?;
    if !program.starts_with('/') {
        return None;
    }
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("LC_ALL", "C")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    // Drained to its end so a chatty tool never blocks on a full pipe; only
    // the first bytes are kept.
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut buf = [0u8; 8192];
        while let Ok(n) = stdout.read(&mut buf) {
            if n == 0 {
                break;
            }
            let room = QUERY_CAP.saturating_sub(kept.len());
            kept.extend_from_slice(&buf[..n.min(room)]);
        }
        kept
    });
    let deadline = Instant::now() + wait;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };
    let kept = reader.join().ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&kept).into_owned())
}

/// [`read_version`] with [`system_runner`]: what the helper calls.
pub fn read_version_from_system(browser: &mut Browser, manager: Manager) {
    read_version(browser, manager, &mut system_runner);
}

// ---------------------------------------------------------------- the flags

/// Chrome's device scale factors (§18.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scale {
    X1,
    X1_25,
    X1_5,
    X2,
}

impl Scale {
    pub const ALL: [Scale; 4] = [Self::X1, Self::X1_25, Self::X1_5, Self::X2];

    /// Exactly 1, 1.25, 1.5 or 2.
    pub fn from_f64(value: f64) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_f64() == value)
    }

    pub fn as_f64(self) -> f64 {
        match self {
            Self::X1 => 1.0,
            Self::X1_25 => 1.25,
            Self::X1_5 => 1.5,
            Self::X2 => 2.0,
        }
    }

    fn text(self) -> &'static str {
        match self {
            Self::X1 => "1",
            Self::X1_25 => "1.25",
            Self::X1_5 => "1.5",
            Self::X2 => "2",
        }
    }
}

pub const MIN_WIDTH: u32 = 320;
pub const MAX_WIDTH: u32 = 3840;
pub const MIN_HEIGHT: u32 = 240;
pub const MAX_HEIGHT: u32 = 2160;

/// `ll`, `lll` or `ll-CC`: lower-case letters, then optionally an upper-case
/// region.
pub fn valid_locale(locale: &str) -> bool {
    let (language, region) = match locale.split_once('-') {
        Some((l, r)) => (l, Some(r)),
        None => (locale, None),
    };
    (2..=3).contains(&language.len())
        && language.bytes().all(|b| b.is_ascii_lowercase())
        && region.is_none_or(|r| r.len() == 2 && r.bytes().all(|b| b.is_ascii_uppercase()))
}

/// What the flags take from the session.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FlagInput<'a> {
    pub width: u32,
    pub height: u32,
    pub scale: Scale,
    pub locale: &'a str,
}

/// A flag input out of range.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FlagError {
    #[error("the width must be an even number from {MIN_WIDTH} to {MAX_WIDTH}")]
    Width,
    #[error("the height must be an even number from {MIN_HEIGHT} to {MAX_HEIGHT}")]
    Height,
    #[error("the locale must look like en or en-US")]
    Locale,
    /// A flag from [`FORBIDDEN_FLAGS`] reached the list (a bug here).
    #[error("a forbidden browser flag was built")]
    Forbidden,
}

/// Flags that never reach Chrome: they switch off its sandbox, open it to
/// remote control, or weaken page security.
pub const FORBIDDEN_FLAGS: [&str; 29] = [
    "--no-sandbox",
    "--disable-setuid-sandbox",
    "--disable-namespace-sandbox",
    "--disable-seccomp-filter-sandbox",
    "--disable-gpu-sandbox",
    "--no-zygote",
    "--single-process",
    "--enable-automation",
    "--headless",
    "--remote-debugging-port",
    "--remote-debugging-address",
    "--disable-web-security",
    "--ignore-certificate-errors",
    "--allow-running-insecure-content",
    "--user-agent",
    // Programs and libraries Chrome would run, extensions, and the ways to
    // change what its network, its features or its engine do.
    "--renderer-cmd-prefix",
    "--utility-cmd-prefix",
    "--gpu-launcher",
    "--browser-subprocess-path",
    "--disable-features",
    "--js-flags",
    "--disable-site-isolation-trials",
    "--in-process-gpu",
    "--load-extension",
    "--proxy-server",
    "--host-resolver-rules",
    "--remote-allow-origins",
    "--allow-file-access-from-files",
    "--unsafely-treat-insecure-origin-as-secure",
];

/// Where the session's profile is, inside the browser unit.
pub const PROFILE_DIR: &str = "/run/session/profile";
/// Where the session's disk cache is, inside the browser unit: a folder of
/// the session's own on disk (not in the profile, whose size RAST limits, and
/// not on /run, which is memory). It goes with the session.
pub const CACHE_DIR: &str = "/run/session/cache";
/// Chrome's disk cache limit: 256 MiB.
pub const DISK_CACHE_BYTES: u64 = 268_435_456;

/// The forbidden flag `flag` is, if any. A flag matches by prefix, so every
/// form counts: `--user-agent=x`, `--js-flags=--expose-gc` and a longer name
/// that starts with a forbidden one.
fn forbidden(flag: &str) -> Option<&'static str> {
    FORBIDDEN_FLAGS
        .iter()
        .copied()
        .find(|banned| flag.starts_with(banned))
}

/// Chrome's arguments (§18.8), fixed: kiosk, the screen's size and scale,
/// the profile and cache folders, the CDP pipe, software drawing on X (no GPU
/// flag, as the measured d1 setup), no background throttling, and `about:blank`.
/// Values are numbers and a checked locale. The sandbox flags are never
/// built, and the finished list is checked against [`FORBIDDEN_FLAGS`].
pub fn flags(input: &FlagInput<'_>) -> Result<Vec<String>, FlagError> {
    let FlagInput {
        width,
        height,
        scale,
        locale,
    } = *input;
    if !(MIN_WIDTH..=MAX_WIDTH).contains(&width) || width % 2 != 0 {
        return Err(FlagError::Width);
    }
    if !(MIN_HEIGHT..=MAX_HEIGHT).contains(&height) || height % 2 != 0 {
        return Err(FlagError::Height);
    }
    if !valid_locale(locale) {
        return Err(FlagError::Locale);
    }
    let list = vec![
        "--kiosk".to_string(),
        "--window-position=0,0".to_string(),
        format!("--window-size={width},{height}"),
        format!("--force-device-scale-factor={}", scale.text()),
        format!("--user-data-dir={PROFILE_DIR}/chrome"),
        format!("--disk-cache-dir={CACHE_DIR}"),
        format!("--disk-cache-size={DISK_CACHE_BYTES}"),
        "--remote-debugging-pipe".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--password-store=basic".to_string(),
        "--hide-crash-restore-bubble".to_string(),
        format!("--lang={locale}"),
        "--ozone-platform=x11".to_string(),
        "--disable-background-timer-throttling".to_string(),
        "--disable-renderer-backgrounding".to_string(),
        "--autoplay-policy=no-user-gesture-required".to_string(),
        "about:blank".to_string(),
    ];
    if list.iter().any(|f| forbidden(f).is_some()) {
        return Err(FlagError::Forbidden);
    }
    Ok(list)
}

// ---------------------------------------------------------------- the policy

/// The managed policy (§18.8), the document written to
/// `config/policy/rast.json`.
pub fn policy() -> Value {
    json!({
        "URLBlocklist": ["file://*", "chrome://*", "devtools://*", "chrome-untrusted://*", "view-source:*"],
        "ExtensionInstallBlocklist": ["*"],
        // No extension may drive tabs through chrome.debugger.
        // `installation_mode` repeats the blocklist: ExtensionSettings takes
        // precedence over it. Phase 5, which lets groups allow extensions,
        // repeats `blocked_permissions` in each extension's own entry (an
        // entry may not inherit it from "*") and pins that in a test.
        "ExtensionSettings": {"*": {"installation_mode": "blocked", "blocked_permissions": ["debugger"]}},
        "DownloadDirectory": "/run/session/downloads",
        "PromptForDownloadLocation": false,
        "DownloadRestrictions": 1,
        // Chrome's default (0): with 2, Chrome refuses the package's DevTools
        // session on a tab ("Not allowed"), and so every page command
        // (navigate, history, typed text). The DevTools window stays shut
        // by two walls, each enough on its own on Chrome 158: `--kiosk`
        // (Chrome refuses DevTools there) and `devtools://*` in the
        // URLBlocklist. The window's key filter only spares the person
        // Chrome's refusal dialog.
        "DeveloperToolsAvailability": 0,
        "IncognitoModeAvailability": 1,
        "BrowserSignin": 0,
        "SyncDisabled": true,
        "PasswordManagerEnabled": false,
        "BrowserGuestModeEnabled": false,
        "BrowserAddPersonEnabled": false,
        "RestoreOnStartup": 1,
        "PrintingEnabled": false,
        "WebRtcIPHandling": "default_public_interface_only",
        "DefaultNotificationsSetting": 2,
        "DefaultGeolocationSetting": 2,
        "DefaultSensorsSetting": 2,
        "DefaultSerialGuardSetting": 2,
        "DefaultWebUsbGuardSetting": 2,
        "DefaultWebHidGuardSetting": 2,
        "DefaultWebBluetoothGuardSetting": 2,
        "DefaultFileSystemReadGuardSetting": 2,
        "DefaultFileSystemWriteGuardSetting": 2,
        // `navigator.clipboard` reads, and writes without the person's click
        // or key, are refused, and no site can be granted more (a grant
        // already in the profile is overridden): the package bridges X's
        // clipboard to the person's device, so a granted site could read
        // their last paste or replace their clipboard at will. Copy and
        // paste by the keyboard and the menu still work.
        "DefaultClipboardSetting": 2,
        "AudioCaptureAllowed": false,
        "VideoCaptureAllowed": false,
        // Off: Chrome opens no file dialog of its own (it would list the
        // unit's file system). The package intercepts every chooser over
        // CDP (`Page.setInterceptFileChooserDialog`), which still works with
        // the policy off (checked on Chrome 158, frames of other sites
        // included); a chooser it misses opens nothing (§18.8).
        "AllowFileSelectionDialogs": false,
        "ExternalProtocolDialogShowAlwaysOpenCheckbox": false,
        "AutoLaunchProtocolsFromOrigins": [],
        "MetricsReportingEnabled": false,
        "BackgroundModeEnabled": false,
        "DefaultBrowserSettingEnabled": false
    })
}

/// [`policy`] as the file's text: keys sorted, two-space indent, a final
/// newline.
pub fn policy_json() -> String {
    let mut text = serde_json::to_string_pretty(&policy()).unwrap_or_default();
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn me() -> u32 {
        fs::metadata(env!("CARGO_MANIFEST_DIR")).unwrap().uid()
    }

    /// A fixture tree with a file at `path` (absolute) holding `content`.
    fn put(root: &Path, path: &str, content: &[u8], mode: u32) {
        let full = root.join(path.trim_start_matches('/'));
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, content).unwrap();
        fs::set_permissions(&full, fs::Permissions::from_mode(mode)).unwrap();
    }

    const ELF: &[u8] = b"\x7fELF\x02\x01\x01\0rest of the program";

    fn tree() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn each_row_of_the_table_is_found() {
        for candidate in CANDIDATES {
            let dir = tree();
            put(dir.path(), candidate.path, ELF, 0o755);
            let found = discover_owned_by(dir.path(), me()).unwrap();
            assert_eq!(found.candidate, candidate, "{}", candidate.path);
            assert_eq!(found.path, candidate.path);
            assert_eq!(found.version, None);
            assert_eq!(found.name(), candidate.kind.name());
        }
        let names: Vec<_> = CANDIDATES
            .iter()
            .map(|c| (c.kind.name(), c.policy_dir))
            .collect();
        assert_eq!(
            names,
            [
                ("Google Chrome", "/etc/opt/chrome/policies/managed"),
                ("Chromium", "/etc/chromium/policies/managed"),
                ("Chromium", "/etc/chromium/policies/managed"),
                ("Chromium", "/etc/chromium/policies/managed"),
            ]
        );
        assert_eq!(CANDIDATES[0].etc_folder, "/etc/opt");
        assert_eq!(CANDIDATES[1].etc_folder, "/etc/chromium");
    }

    #[test]
    fn the_order_prefers_chrome() {
        let dir = tree();
        put(dir.path(), CANDIDATES[3].path, ELF, 0o755);
        put(dir.path(), CANDIDATES[1].path, ELF, 0o755);
        assert_eq!(
            discover_owned_by(dir.path(), me()).unwrap().candidate,
            CANDIDATES[1]
        );
        put(dir.path(), CANDIDATES[0].path, ELF, 0o755);
        let found = discover_owned_by(dir.path(), me()).unwrap();
        assert_eq!(found.candidate, CANDIDATES[0]);
        assert_eq!(found.opt_folder(), Some("/opt/google/chrome"));
        assert_eq!(found.display(), "Google Chrome");
        let chromium = Browser {
            candidate: CANDIDATES[1],
            path: CANDIDATES[1].path.into(),
            version: Some("158.0.7778.96".into()),
        };
        assert_eq!(chromium.opt_folder(), None);
        assert_eq!(chromium.display(), "Chromium 158");
    }

    #[test]
    fn an_empty_tree_finds_nothing() {
        let dir = tree();
        assert_eq!(
            discover_owned_by(dir.path(), me()),
            Err(DiscoverError::NotFound)
        );
        assert_eq!(DiscoverError::NotFound.code(), "no_browser");
        // Ubuntu's chromium-browser lives outside the list, so it is never looked at.
        put(
            dir.path(),
            "/usr/bin/chromium-browser",
            b"#!/bin/sh\nexec snap run chromium\n",
            0o755,
        );
        assert_eq!(
            discover_owned_by(dir.path(), me()),
            Err(DiscoverError::NotFound)
        );
    }

    fn refused(dir: &tempfile::TempDir, uid: u32) -> Refusal {
        match discover_owned_by(dir.path(), uid) {
            Err(DiscoverError::Refused { reason, .. }) => reason,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_snap_stub_is_refused() {
        // A script that starts the snap.
        let dir = tree();
        put(
            dir.path(),
            CANDIDATES[1].path,
            b"#!/bin/sh\n# stub\nexec /snap/bin/chromium \"$@\"\n",
            0o755,
        );
        assert_eq!(refused(&dir, me()), Refusal::Snap);
        // A link into the snap tree.
        let dir = tree();
        put(
            dir.path(),
            "/snap/chromium/current/usr/lib/chromium/chromium",
            ELF,
            0o755,
        );
        let full = dir.path().join("usr/lib/chromium");
        fs::create_dir_all(&full).unwrap();
        // The link is relative so that it stays below the fixture root.
        symlink(
            "../../../snap/chromium/current/usr/lib/chromium/chromium",
            full.join("chromium"),
        )
        .unwrap();
        assert_eq!(refused(&dir, me()), Refusal::Snap);
        // The error says so in words.
        let error = discover_owned_by(dir.path(), me()).unwrap_err();
        assert!(error.to_string().contains("snap"), "{error}");
    }

    #[test]
    fn scripts_are_refused() {
        let dir = tree();
        put(
            dir.path(),
            CANDIDATES[0].path,
            b"#!/bin/sh\nexec /usr/bin/other\n",
            0o755,
        );
        assert_eq!(refused(&dir, me()), Refusal::NotElf);
        let dir = tree();
        put(dir.path(), CANDIDATES[0].path, b"", 0o755);
        assert_eq!(refused(&dir, me()), Refusal::NotElf);
        // A refusal ends the search: the Chromium behind it is not used.
        put(dir.path(), CANDIDATES[1].path, ELF, 0o755);
        assert_eq!(refused(&dir, me()), Refusal::NotElf);
    }

    #[test]
    fn links_that_leave_the_folder_are_refused() {
        // A link to another folder of the same tree.
        let dir = tree();
        put(dir.path(), "/usr/bin/other-elf", ELF, 0o755);
        let folder = dir.path().join("opt/google/chrome");
        fs::create_dir_all(&folder).unwrap();
        symlink("../../../usr/bin/other-elf", folder.join("chrome")).unwrap();
        assert_eq!(refused(&dir, me()), Refusal::Link);
        // A link out of the whole tree.
        let dir = tree();
        let outside = tree();
        put(outside.path(), "elf", ELF, 0o755);
        let folder = dir.path().join("opt/google/chrome");
        fs::create_dir_all(&folder).unwrap();
        symlink(outside.path().join("elf"), folder.join("chrome")).unwrap();
        assert_eq!(refused(&dir, me()), Refusal::Link);
        // A link to nothing.
        let dir = tree();
        let folder = dir.path().join("opt/google/chrome");
        fs::create_dir_all(&folder).unwrap();
        symlink("missing", folder.join("chrome")).unwrap();
        assert_eq!(refused(&dir, me()), Refusal::Link);
        // A folder that is a link elsewhere.
        let dir = tree();
        put(dir.path(), "/elsewhere/chrome", ELF, 0o755);
        fs::create_dir_all(dir.path().join("opt/google")).unwrap();
        symlink("../../elsewhere", dir.path().join("opt/google/chrome")).unwrap();
        assert_eq!(refused(&dir, me()), Refusal::Link);
    }

    #[test]
    fn a_link_inside_the_folder_is_followed() {
        let dir = tree();
        put(dir.path(), "/opt/google/chrome/chrome-real", ELF, 0o755);
        symlink("chrome-real", dir.path().join("opt/google/chrome/chrome")).unwrap();
        let found = discover_owned_by(dir.path(), me()).unwrap();
        assert_eq!(found.path, "/opt/google/chrome/chrome-real");
        assert_eq!(found.candidate, CANDIDATES[0]);
    }

    #[test]
    fn owner_mode_and_kind_are_checked() {
        // Another owner than the trusted one.
        let dir = tree();
        put(dir.path(), CANDIDATES[0].path, ELF, 0o755);
        assert_eq!(refused(&dir, me().wrapping_add(1)), Refusal::Owner);
        // Group- or world-writable.
        for mode in [0o775, 0o757, 0o777, 0o766] {
            let dir = tree();
            put(dir.path(), CANDIDATES[0].path, ELF, mode);
            assert_eq!(refused(&dir, me()), Refusal::Writable, "{mode:o}");
        }
        // Not executable.
        let dir = tree();
        put(dir.path(), CANDIDATES[0].path, ELF, 0o644);
        assert_eq!(refused(&dir, me()), Refusal::NotExecutable);
        // A folder where the program should be.
        let dir = tree();
        fs::create_dir_all(dir.path().join(CANDIDATES[0].path.trim_start_matches('/'))).unwrap();
        assert_eq!(refused(&dir, me()), Refusal::NotRegular);
        // Read-only and owner-only are fine.
        let dir = tree();
        put(dir.path(), CANDIDATES[0].path, ELF, 0o500);
        assert!(discover_owned_by(dir.path(), me()).is_ok());
        // `discover` trusts root only: a file of another user refuses unless
        // the tests run as root.
        if me() != 0 {
            let dir = tree();
            put(dir.path(), CANDIDATES[0].path, ELF, 0o755);
            assert_eq!(
                discover(dir.path()),
                Err(DiscoverError::Refused {
                    path: CANDIDATES[0].path,
                    reason: Refusal::Owner
                })
            );
        }
    }

    // ---- the version

    fn runner<'a>(
        answers: &'a [(&'a str, &'a str)],
    ) -> impl FnMut(&[String]) -> Option<String> + 'a {
        move |argv: &[String]| {
            let line = argv.join(" ");
            answers
                .iter()
                .find(|(k, _)| *k == line)
                .map(|(_, v)| v.to_string())
        }
    }

    fn chrome_at(path: &str) -> Browser {
        Browser {
            candidate: CANDIDATES[0],
            path: path.into(),
            version: None,
        }
    }

    #[test]
    fn the_version_comes_from_the_package_manager() {
        // Debian: dpkg-query -S, then -W.
        let mut b = chrome_at("/opt/google/chrome/chrome");
        read_version(
            &mut b,
            Manager::Apt,
            &mut runner(&[
                (
                    "/usr/bin/dpkg-query -S /opt/google/chrome/chrome",
                    "google-chrome-stable: /opt/google/chrome/chrome\n",
                ),
                (
                    "/usr/bin/dpkg-query -W google-chrome-stable",
                    "google-chrome-stable\t158.0.8127.36-1\n",
                ),
            ]),
        );
        assert_eq!(b.version.as_deref(), Some("158.0.8127.36"));
        // Fedora: rpm -qf, then -q.
        let mut b = chrome_at("/usr/lib64/chromium-browser/chromium-browser");
        read_version(
            &mut b,
            Manager::Dnf,
            &mut runner(&[
                (
                    "/usr/bin/rpm -qf --qf %{NAME}\\n /usr/lib64/chromium-browser/chromium-browser",
                    "chromium\n",
                ),
                (
                    "/usr/bin/rpm -q --qf %{VERSION}\\n chromium",
                    "158.0.7778.96\n",
                ),
            ]),
        );
        assert_eq!(b.version.as_deref(), Some("158.0.7778.96"));
        // Arch: pacman -Qo, then -Q.
        let mut b = chrome_at("/usr/lib/chromium/chromium");
        read_version(
            &mut b,
            Manager::Pacman,
            &mut runner(&[
                (
                    "/usr/bin/pacman -Qo /usr/lib/chromium/chromium",
                    "/usr/lib/chromium/chromium is owned by chromium 158.0.7778.96-1\n",
                ),
                ("/usr/bin/pacman -Q chromium", "chromium 158.0.7778.96-1\n"),
            ]),
        );
        assert_eq!(b.version.as_deref(), Some("158.0.7778.96"));
        // The manager knows nothing about the file: unknown, not an error.
        let mut b = chrome_at("/opt/google/chrome/chrome");
        read_version(&mut b, Manager::Apt, &mut runner(&[]));
        assert_eq!(b.version, None);
        // The program itself is never one of the commands.
        let mut seen = Vec::new();
        let mut b = chrome_at("/opt/google/chrome/chrome");
        read_version(&mut b, Manager::Apt, &mut |argv: &[String]| {
            seen.push(argv.join(" "));
            None
        });
        assert!(
            seen.iter().all(|c| c.starts_with("/usr/bin/dpkg-query")),
            "{seen:?}"
        );
    }

    #[test]
    fn the_real_runner_is_bounded_and_clean() {
        let argv = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Output comes back; the environment holds nothing but LC_ALL and PATH.
        let out = run_capped(&argv(&["/usr/bin/env"]), Duration::from_secs(5)).unwrap();
        let mut names: Vec<&str> = out.lines().filter_map(|l| l.split('=').next()).collect();
        names.sort_unstable();
        assert_eq!(names, ["LC_ALL", "PATH"], "{out}");
        assert!(out.contains("LC_ALL=C"));
        // Relative programs and failures are no answer.
        assert_eq!(run_capped(&argv(&["env"]), Duration::from_secs(5)), None);
        assert_eq!(run_capped(&argv(&[]), Duration::from_secs(5)), None);
        assert_eq!(
            run_capped(&argv(&["/usr/bin/false"]), Duration::from_secs(5)),
            None
        );
        assert_eq!(
            run_capped(&argv(&["/no/such/program"]), Duration::from_secs(5)),
            None
        );
        // A program that outlives its wait is stopped.
        let began = Instant::now();
        assert_eq!(
            run_capped(&argv(&["/usr/bin/sleep", "20"]), Duration::from_millis(200)),
            None
        );
        assert!(began.elapsed() < Duration::from_secs(5));
        // stdin is /dev/null: `cat` ends at once; output beyond the cap is
        // read and dropped without blocking the tool.
        assert_eq!(
            run_capped(&argv(&["/usr/bin/cat"]), Duration::from_secs(5)).as_deref(),
            Some("")
        );
        let big = run_capped(
            &argv(&["/usr/bin/head", "-c", "1000000", "/dev/zero"]),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(big.len(), QUERY_CAP);
    }

    #[test]
    fn owner_and_version_lines_parse_strictly() {
        assert_eq!(
            parse_owner(Manager::Apt, "chromium:amd64: /usr/lib/chromium/chromium\n"),
            Some("chromium".into())
        );
        assert_eq!(
            parse_owner(
                Manager::Apt,
                "chromium, chromium-common: /usr/lib/chromium/chromium"
            ),
            Some("chromium".into())
        );
        assert_eq!(
            parse_owner(Manager::Apt, "no path found matching pattern"),
            None
        );
        assert_eq!(
            parse_owner(Manager::Dnf, "chromium\n"),
            Some("chromium".into())
        );
        assert_eq!(
            parse_owner(Manager::Dnf, "file is not owned by any package"),
            None
        );
        assert_eq!(
            parse_owner(Manager::Zypper, "chromium"),
            Some("chromium".into())
        );
        assert_eq!(
            parse_owner(Manager::Pacman, "error: No package owns /x"),
            None
        );
        for bad in ["", "a;b", "$(x)", "../x"] {
            assert_eq!(parse_owner(Manager::Dnf, bad), None, "{bad:?}");
        }
        for (manager, text, want) in [
            (
                Manager::Apt,
                "chromium\t158.0.7778.96-1~deb12u1",
                Some("158.0.7778.96"),
            ),
            (
                Manager::Apt,
                "chromium:amd64\t1:158.0.7778.96-1",
                Some("158.0.7778.96"),
            ),
            (
                Manager::Apt,
                "google-chrome-stable\t158.0.8127.36-1",
                Some("158.0.8127.36"),
            ),
            (Manager::Apt, "chromium\t", None),
            (Manager::Apt, "chromium 158.0", None),
            (Manager::Dnf, "158.0.7778.96", Some("158.0.7778.96")),
            (Manager::Zypper, "158.0.7778.96", Some("158.0.7778.96")),
            (Manager::Dnf, "package chromium is not installed", None),
            (
                Manager::Pacman,
                "chromium 158.0.7778.96-1",
                Some("158.0.7778.96"),
            ),
            (Manager::Pacman, "chromium 2:158.0.1-3", Some("158.0.1")),
            (Manager::Pacman, "chromium r158", None),
            (
                Manager::Apt,
                "x\t158.0.7778.96+dfsg-1",
                Some("158.0.7778.96"),
            ),
            (Manager::Dnf, "1.2.3.4.5.6.7", None),
            (Manager::Dnf, "1..2", None),
            (Manager::Dnf, "1.2; id", None),
            (Manager::Dnf, "", None),
        ] {
            assert_eq!(
                parse_version(manager, text).as_deref(),
                want,
                "{manager:?} {text:?}"
            );
        }
        // Odd paths and names never reach a command line.
        assert_eq!(owner_argv(Manager::Apt, "/opt/x y"), None);
        assert_eq!(owner_argv(Manager::Apt, "relative"), None);
        assert_eq!(owner_argv(Manager::Apt, "/opt/$(x)"), None);
        assert_eq!(version_argv(Manager::Apt, "-x"), None);
        assert_eq!(version_argv(Manager::Apt, "a b"), None);
        assert_eq!(version_argv(Manager::Apt, ""), None);
    }

    // ---- the flags

    fn input(width: u32, height: u32, scale: Scale, locale: &str) -> FlagInput<'_> {
        FlagInput {
            width,
            height,
            scale,
            locale,
        }
    }

    #[test]
    fn the_flags_are_the_fixed_list() {
        let list = flags(&input(1920, 1080, Scale::X1, "en-US")).unwrap();
        assert_eq!(
            list.join("\n"),
            "--kiosk
--window-position=0,0
--window-size=1920,1080
--force-device-scale-factor=1
--user-data-dir=/run/session/profile/chrome
--disk-cache-dir=/run/session/cache
--disk-cache-size=268435456
--remote-debugging-pipe
--no-first-run
--no-default-browser-check
--password-store=basic
--hide-crash-restore-bubble
--lang=en-US
--ozone-platform=x11
--disable-background-timer-throttling
--disable-renderer-backgrounding
--autoplay-policy=no-user-gesture-required
about:blank"
        );
        let scaled = flags(&input(2560, 1440, Scale::X1_25, "ja")).unwrap();
        assert!(scaled.contains(&"--force-device-scale-factor=1.25".to_string()));
        assert!(scaled.contains(&"--window-size=2560,1440".to_string()));
        assert!(scaled.contains(&"--lang=ja".to_string()));
        assert_eq!(scaled.last().map(String::as_str), Some("about:blank"));
        // No GPU or Vulkan flag: the measured software-drawing setup.
        for f in &list {
            assert!(
                !f.contains("gpu") && !f.contains("vulkan") && !f.contains("angle"),
                "{f}"
            );
        }
    }

    #[test]
    fn the_flags_never_hold_a_forbidden_flag() {
        assert_eq!(FORBIDDEN_FLAGS.len(), 29);
        for must in [
            "--no-sandbox",
            "--disable-setuid-sandbox",
            "--single-process",
            "--remote-debugging-port",
            "--disable-web-security",
            "--renderer-cmd-prefix",
            "--utility-cmd-prefix",
            "--gpu-launcher",
            "--browser-subprocess-path",
            "--disable-features",
            "--js-flags",
            "--disable-site-isolation-trials",
            "--in-process-gpu",
            "--load-extension",
            "--proxy-server",
            "--host-resolver-rules",
            "--remote-allow-origins",
            "--allow-file-access-from-files",
            "--unsafely-treat-insecure-origin-as-secure",
        ] {
            assert!(FORBIDDEN_FLAGS.contains(&must), "{must}");
        }
        let locales = ["en", "en-US", "ja", "zh-CN", "pt-BR", "fil", "de-DE"];
        let sizes = [
            (MIN_WIDTH, MIN_HEIGHT),
            (1920, 1080),
            (3840, 2160),
            (MAX_WIDTH, MIN_HEIGHT),
            (MIN_WIDTH, MAX_HEIGHT),
            (1366, 768),
        ];
        let mut count = 0;
        for scale in Scale::ALL {
            for (w, h) in sizes {
                for locale in locales {
                    let list = flags(&input(w, h, scale, locale)).unwrap();
                    for flag in &list {
                        assert_eq!(forbidden(flag), None, "{flag}");
                        for banned in FORBIDDEN_FLAGS {
                            assert!(!flag.starts_with(banned), "{flag} starts with {banned}");
                        }
                        // Every flag is a switch, a flag with a value made of
                        // plain characters, or the start page.
                        assert!(
                            flag == "about:blank"
                                || (flag.starts_with("--")
                                    && flag.bytes().all(|b| b.is_ascii_graphic()
                                        && b != b'\''
                                        && b != b'"'
                                        && b != b' ')),
                            "{flag}"
                        );
                    }
                    count += 1;
                }
            }
        }
        assert_eq!(count, 4 * sizes.len() * locales.len());
        // The checker itself catches each forbidden flag, with and without a value.
        for banned in FORBIDDEN_FLAGS {
            assert_eq!(forbidden(banned), Some(banned));
            assert_eq!(forbidden(&format!("{banned}=x")), Some(banned));
        }
        assert_eq!(forbidden("--user-data-dir=/x"), None);
        assert_eq!(forbidden("--remote-debugging-pipe"), None);
        // Matching is by prefix: every `=` form and a longer name count, and
        // a flag the fixed list builds today is not among them.
        for flag in [
            "--js-flags=--expose-gc",
            "--disable-features=SitePerProcess",
            "--proxy-server=socks5://x",
            "--load-extension=/tmp/e",
            "--renderer-cmd-prefix=strace",
            "--host-resolver-rules=MAP * x",
            "--remote-allow-origins=*",
            "--no-sandbox-and-elevated",
            "--unsafely-treat-insecure-origin-as-secure=http://x",
        ] {
            assert!(forbidden(flag).is_some(), "{flag}");
        }
        assert_eq!(forbidden("--disable-background-timer-throttling"), None);
        assert_eq!(
            forbidden("--autoplay-policy=no-user-gesture-required"),
            None
        );
    }

    #[test]
    fn sizes_scales_and_locales_out_of_range_are_refused() {
        let ok = |w, h, l| flags(&input(w, h, Scale::X1, l));
        assert!(ok(1920, 1080, "en").is_ok());
        for (w, h) in [
            (MIN_WIDTH - 2, 1080),
            (MAX_WIDTH + 2, 1080),
            (1921, 1080),
            (0, 1080),
            (u32::MAX, 1080),
        ] {
            assert_eq!(ok(w, h, "en"), Err(FlagError::Width), "{w}x{h}");
        }
        for (w, h) in [
            (1920, MIN_HEIGHT - 2),
            (1920, MAX_HEIGHT + 2),
            (1920, 1081),
            (1920, 0),
            (1920, u32::MAX),
        ] {
            assert_eq!(ok(w, h, "en"), Err(FlagError::Height), "{w}x{h}");
        }
        for locale in [
            "", "e", "EN", "en-us", "en_US", "en-USA", "en-", "-US", "english", "en-US-x", "e1",
            "en US", "en;id", "--x", "en-U1", "en\n", "ＥＮ",
        ] {
            assert!(!valid_locale(locale), "{locale:?}");
            assert_eq!(ok(1920, 1080, locale), Err(FlagError::Locale), "{locale:?}");
        }
        for locale in ["en", "en-US", "fil", "zh-TW"] {
            assert!(valid_locale(locale), "{locale}");
        }
        for (value, want) in [
            (1.0, Some(Scale::X1)),
            (1.25, Some(Scale::X1_25)),
            (1.5, Some(Scale::X1_5)),
            (2.0, Some(Scale::X2)),
            (0.0, None),
            (0.75, None),
            (1.1, None),
            (3.0, None),
            (f64::NAN, None),
            (f64::INFINITY, None),
            (-1.0, None),
        ] {
            assert_eq!(Scale::from_f64(value), want, "{value}");
        }
    }

    // ---- the policy

    #[test]
    fn the_policy_matches_its_golden_file() {
        let golden = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/sessions/chrome-policy.golden.json"),
        )
        .unwrap();
        assert_eq!(policy_json(), golden);
        assert!(serde_json::from_str::<Value>(&golden).is_ok());
    }

    #[test]
    fn the_policy_holds_the_plans_walls() {
        let p = policy();
        assert_eq!(p["ExtensionInstallBlocklist"], json!(["*"]));
        assert_eq!(p["DeveloperToolsAvailability"], 0);
        assert_eq!(p["IncognitoModeAvailability"], 1);
        assert_eq!(
            p["ExtensionSettings"],
            json!({"*": {"installation_mode": "blocked", "blocked_permissions": ["debugger"]}})
        );
        assert_eq!(p["BrowserSignin"], 0);
        assert_eq!(p["SyncDisabled"], true);
        assert_eq!(p["PasswordManagerEnabled"], false);
        assert_eq!(p["WebRtcIPHandling"], "default_public_interface_only");
        assert_eq!(p["DownloadDirectory"], "/run/session/downloads");
        assert_eq!(p["DownloadRestrictions"], 1);
        assert_eq!(p["RestoreOnStartup"], 1);
        assert_eq!(p["AudioCaptureAllowed"], false);
        assert_eq!(p["VideoCaptureAllowed"], false);
        // Chrome's own file dialogs, the file system guards and the
        // external protocol prompts are shut (the package intercepts file
        // choosers, §18.8).
        assert_eq!(p["AllowFileSelectionDialogs"], false);
        assert_eq!(p["DefaultFileSystemReadGuardSetting"], 2);
        assert_eq!(p["DefaultFileSystemWriteGuardSetting"], 2);
        assert_eq!(p["ExternalProtocolDialogShowAlwaysOpenCheckbox"], false);
        assert_eq!(p["AutoLaunchProtocolsFromOrigins"], json!([]));
        let blocked: Vec<&str> = p["URLBlocklist"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for scheme in [
            "file://*",
            "chrome://*",
            "devtools://*",
            "chrome-untrusted://*",
            "view-source:*",
        ] {
            assert!(blocked.contains(&scheme), "{scheme}");
        }
        for key in [
            "DefaultNotificationsSetting",
            "DefaultGeolocationSetting",
            "DefaultSensorsSetting",
            "DefaultSerialGuardSetting",
            "DefaultWebUsbGuardSetting",
            "DefaultWebHidGuardSetting",
            "DefaultWebBluetoothGuardSetting",
            "DefaultFileSystemWriteGuardSetting",
            "DefaultClipboardSetting",
        ] {
            assert_eq!(p[key], 2, "{key}");
        }
        for key in [
            "BrowserGuestModeEnabled",
            "BrowserAddPersonEnabled",
            "PrintingEnabled",
            "MetricsReportingEnabled",
            "BackgroundModeEnabled",
            "DefaultBrowserSettingEnabled",
        ] {
            assert_eq!(p[key], false, "{key}");
        }
        assert_eq!(p.as_object().unwrap().len(), 34);
        // No path or address of this host in it.
        assert!(!policy_json().contains("/home") && !policy_json().contains("/root"));
    }
}
