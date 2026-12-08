//! The browser program of a session, `rast session browser`
//! (`docs/BROWSER-DESIGN.md` §18.8): it runs as the account's browser user
//! inside the browser unit and starts, in this order, Xvfb, PulseAudio and
//! Chrome, relays Chrome's DevTools pipe to the package, keeps X input focus
//! on Chrome's window and checks Chrome's own sandbox while it runs.
//!
//! The program is one thread: a `poll(2)` loop over the signal pipe, the
//! relay's socket, Chrome's pipe and a 250 ms tick. It starts before any
//! runtime, because the unit's `TasksMax` bounds threads.
//!
//! It logs its own lines to stderr (the unit's journal) and nothing else:
//! the stderr of Chrome, Xvfb and PulseAudio goes to `/dev/null`, and the
//! relay never logs a message. A URL appears in no line.
//!
//! The pure parts (the `session.json` reader, the profile check, the
//! argument lists, the Xauthority bytes, CDP framing, the peer check, the
//! `/proc` sandbox check and the X requests) take plain values or a root path
//! and have tests; [`run`] puts them together.

use std::{
    collections::{HashSet, VecDeque},
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicI32, Ordering},
    time::{Duration, Instant},
};

use serde::Deserialize;

use super::chrome::{self, FlagInput, Scale, CANDIDATES};

// ------------------------------------------------------------ the constants

/// Where the unit binds the session's files (§18.7).
pub const SESSION_DIR: &str = "/run/session";
/// The X socket folder; Xvfb's `X0` and the cookie file live here.
pub const X11_DIR: &str = "/tmp/.X11-unix";
/// The only display the unit runs.
pub const DISPLAY: &str = ":0";
/// The cookie file's name in [`X11_DIR`].
pub const XAUTHORITY_FILE: &str = "Xauthority";
/// The relay's socket in `<SESSION_DIR>/cdp`.
pub const CDP_SOCKET: &str = "cdp.sock";
/// The FIFO PulseAudio's pipe sink writes, in `<SESSION_DIR>/audio`.
pub const AUDIO_FIFO: &str = "pcm";
/// The file the end reason goes in, in `<SESSION_DIR>/private`.
pub const END_REASON_FILE: &str = "end-reason";
/// PulseAudio's script, in `<SESSION_DIR>/private`.
pub const PULSE_SCRIPT: &str = "pulse.pa";
/// PulseAudio's socket, relative to `<SESSION_DIR>/private`.
pub const PULSE_SOCKET: &str = "pulse/native";

pub const XVFB: &str = "/usr/bin/Xvfb";
pub const PULSEAUDIO: &str = "/usr/bin/pulseaudio";
/// The descriptor Xvfb reports its display number on.
pub const DISPLAYFD: RawFd = 5;

/// A CDP message is at most 16 MiB (§18.8 step 6).
pub const MESSAGE_CAP: usize = 16 * 1024 * 1024;
/// What may wait to be written to one side before the client is let go.
pub const OUTBOX_CAP: usize = 4 * MESSAGE_CAP;
/// `session.json` is read up to this many bytes.
const CONFIG_CAP: u64 = 64 * 1024;
/// `/proc/<pid>/status` and `cmdline` are read up to this many bytes.
const PROC_CAP: u64 = 64 * 1024;

const TICK: Duration = Duration::from_millis(250);
const UPLINK_WAIT: Duration = Duration::from_secs(5);
const START_WAIT: Duration = Duration::from_secs(15);
/// Chrome shows its sandboxed processes within this long, or the session
/// ends: a check that never saw one proves nothing.
const SANDBOX_FIRST: Duration = Duration::from_secs(3);
const SANDBOX_DEADLINE: Duration = Duration::from_secs(10);
const STOP_WAIT: Duration = Duration::from_secs(3);

/// `EX_NOPERM`: the profile or the session files were refused.
pub const EXIT_REFUSED: i32 = 77;
/// `EX_CONFIG`: Chrome's sandbox check failed.
pub const EXIT_SANDBOX: i32 = 78;
/// `EX_UNAVAILABLE`: a program of the session would not start or ended.
pub const EXIT_UNAVAILABLE: i32 = 69;

// ----------------------------------------------------------------- errors

/// Why the program ends. Each variant that ends a session names its end
/// reason: letters and `-`, up to 32 characters (the helper reads exactly
/// that from `private/end-reason`).
#[derive(Debug, thiserror::Error)]
pub enum BrowserError {
    #[error("session.json: {0}")]
    Config(String),
    #[error("the profile is refused: {0}")]
    Profile(#[from] ProfileError),
    #[error("cannot start {what}: {source}")]
    Start {
        what: &'static str,
        #[source]
        source: io::Error,
    },
    #[error("{0} did not come up")]
    Display(&'static str),
    #[error("the network uplink is gone")]
    Uplink,
    #[error("Chrome's sandbox check failed: {0}")]
    Sandbox(String),
    #[error("{0} ended by itself")]
    Crashed(&'static str),
    #[error("{what}: {source}")]
    Io {
        what: &'static str,
        #[source]
        source: io::Error,
    },
}

impl BrowserError {
    /// The word for `private/end-reason`.
    pub fn end_reason(&self) -> &'static str {
        match self {
            Self::Config(_) => "config",
            Self::Profile(ProfileError::Changed(_)) => "profile-changed",
            Self::Profile(_) => "profile",
            Self::Start { .. } | Self::Display(_) => "display",
            Self::Uplink => "uplink",
            Self::Sandbox(_) => "sandbox",
            Self::Crashed(_) => "crashed",
            Self::Io { .. } => "failed",
        }
    }

    /// The process's exit status.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Sandbox(_) => EXIT_SANDBOX,
            Self::Config(_) | Self::Profile(_) => EXIT_REFUSED,
            _ => EXIT_UNAVAILABLE,
        }
    }
}

fn io_err(what: &'static str) -> impl FnOnce(io::Error) -> BrowserError {
    move |source| BrowserError::Io { what, source }
}

// ----------------------------------------------------------- session.json

/// What `session.json` says (format 1, written by root, no secret).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionFile {
    pub format: u32,
    pub session: String,
    pub kind: String,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub locale: String,
    pub timezone: String,
    pub audio: bool,
    pub browser_path: String,
    pub browser_kind: String,
    pub package_uid: u32,
    pub browser_uid: u32,
    pub stream_uid: u32,
    /// `st_dev` and `st_ino` of the profile and the cache folder as the
    /// helper checked them (by descriptor).
    pub profile_dev: u64,
    pub profile_ino: u64,
    pub cache_dev: u64,
    pub cache_ino: u64,
}

/// A checked `session.json`: the values the program uses, in their types.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionConfig {
    pub width: u32,
    pub height: u32,
    pub scale: Scale,
    pub locale: String,
    pub timezone: String,
    pub audio: bool,
    pub browser_path: &'static str,
    pub package_uid: u32,
    pub browser_uid: u32,
    /// `(st_dev, st_ino)` the mounted profile and cache must have.
    pub profile_id: (u64, u64),
    pub cache_id: (u64, u64),
}

/// `Europe/Berlin`, `UTC`, `Etc/GMT+5`: letters, digits and `_+-/`, no `..`.
fn valid_timezone(zone: &str) -> bool {
    !zone.is_empty()
        && zone.len() <= 64
        && !zone.contains("..")
        && !zone.starts_with('/')
        && zone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+-/".contains(&b))
}

/// Parses and checks `session.json`. The browser must be one of
/// [`CANDIDATES`] (a path nobody else chose), the size and locale must pass
/// the flag builder's own limits, and the browser's uid must be the one the
/// program runs as (`own_uid`).
pub fn parse_session(text: &str, own_uid: u32) -> Result<SessionConfig, BrowserError> {
    let file: SessionFile =
        serde_json::from_str(text).map_err(|e| BrowserError::Config(e.to_string()))?;
    let bad = |what: &str| Err(BrowserError::Config(what.to_string()));
    if file.format != 1 {
        return bad("unknown format");
    }
    if file.kind != "browser" {
        return bad("not a browser session");
    }
    let Some(scale) = Scale::from_f64(file.scale) else {
        return bad("unknown scale");
    };
    let Some(candidate) = CANDIDATES.iter().find(|c| c.path == file.browser_path) else {
        return bad("the browser is not on the list");
    };
    let kind = match candidate.kind {
        chrome::BrowserKind::Chrome => "chrome",
        chrome::BrowserKind::Chromium => "chromium",
    };
    if file.browser_kind != kind {
        return bad("the browser's kind does not match its path");
    }
    if !valid_timezone(&file.timezone) {
        return bad("unusable time zone");
    }
    if file.browser_uid != own_uid {
        return bad("the browser's uid is not this program's");
    }
    // The flag builder owns the size and locale limits; ask it once.
    chrome::flags(&FlagInput {
        width: file.width,
        height: file.height,
        scale,
        locale: &file.locale,
    })
    .map_err(|e| BrowserError::Config(e.to_string()))?;
    Ok(SessionConfig {
        width: file.width,
        height: file.height,
        scale,
        locale: file.locale,
        timezone: file.timezone,
        audio: file.audio,
        browser_path: candidate.path,
        package_uid: file.package_uid,
        browser_uid: file.browser_uid,
        profile_id: (file.profile_dev, file.profile_ino),
        cache_id: (file.cache_dev, file.cache_ino),
    })
}

/// Reads `session.json` below `dir`, at most [`CONFIG_CAP`] bytes, through no
/// link.
pub fn read_session(dir: &Path, own_uid: u32) -> Result<SessionConfig, BrowserError> {
    let path = dir.join("session.json");
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .map_err(io_err("read session.json"))?;
    let mut text = String::new();
    file.take(CONFIG_CAP)
        .read_to_string(&mut text)
        .map_err(io_err("read session.json"))?;
    parse_session(&text, own_uid)
}

// ---------------------------------------------------------- the profile

/// Why the profile is refused (§18.5's second check).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProfileError {
    #[error("{0} cannot be read")]
    Unreadable(&'static str),
    #[error("{0} is a link")]
    Link(&'static str),
    #[error("{0} is not a folder")]
    NotFolder(&'static str),
    #[error("{0} is not owned by the browser user")]
    Owner(&'static str),
    #[error("the profile's mode is not 0700")]
    Mode,
    #[error("{0} cannot be made")]
    Create(&'static str),
    /// The folder mounted is not the one the helper checked.
    #[error("{0} is not the folder the helper checked")]
    Changed(&'static str),
}

/// The folder at `dir` must be the one the helper checked: the same device
/// and inode as `session.json` says. The package owns the folders around the
/// profile and could rename it between the helper's check and the unit's
/// mount; a bind mount shows the source's own numbers, so a swap shows here.
pub fn check_identity(
    dir: &Path,
    expect: (u64, u64),
    what: &'static str,
) -> Result<(), ProfileError> {
    let meta = fs::symlink_metadata(dir).map_err(|_| ProfileError::Unreadable(what))?;
    if (meta.dev(), meta.ino()) != expect {
        return Err(ProfileError::Changed(what));
    }
    Ok(())
}

/// The folders Chrome uses inside the profile (its disk cache is a folder of
/// the session's own, [`check_cache`]).
pub const PROFILE_PARTS: [&str; 2] = ["chrome", "home"];

/// The session's disk cache at `dir` after systemd's bind: a folder (no
/// link) owned by `uid` with mode 0700. Nothing is changed.
pub fn check_cache(dir: &Path, uid: u32) -> Result<(), ProfileError> {
    let meta = fs::symlink_metadata(dir).map_err(|_| ProfileError::Unreadable("the cache"))?;
    if meta.file_type().is_symlink() {
        return Err(ProfileError::Link("the cache"));
    }
    if !meta.is_dir() {
        return Err(ProfileError::NotFolder("the cache"));
    }
    if meta.uid() != uid {
        return Err(ProfileError::Owner("the cache"));
    }
    if meta.mode() & 0o7777 != 0o700 {
        return Err(ProfileError::Mode);
    }
    Ok(())
}

/// The profile at `dir` after systemd's bind: a folder (no link) owned by
/// `uid` with mode 0700. `chrome/` and `home/` inside are made
/// 0700 when absent, and are checked to be folders, no links, owned by
/// `uid` otherwise. Nothing existing is changed.
pub fn check_profile(dir: &Path, uid: u32) -> Result<(), ProfileError> {
    let meta = fs::symlink_metadata(dir).map_err(|_| ProfileError::Unreadable("the profile"))?;
    if meta.file_type().is_symlink() {
        return Err(ProfileError::Link("the profile"));
    }
    if !meta.is_dir() {
        return Err(ProfileError::NotFolder("the profile"));
    }
    if meta.uid() != uid {
        return Err(ProfileError::Owner("the profile"));
    }
    if meta.mode() & 0o7777 != 0o700 {
        return Err(ProfileError::Mode);
    }
    for part in PROFILE_PARTS {
        let path = dir.join(part);
        match fs::symlink_metadata(&path) {
            Ok(m) if m.file_type().is_symlink() => return Err(ProfileError::Link(part)),
            Ok(m) if !m.is_dir() => return Err(ProfileError::NotFolder(part)),
            Ok(m) if m.uid() != uid => return Err(ProfileError::Owner(part)),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(&path)
                    .map_err(|_| ProfileError::Create(part))?;
            }
            Err(_) => return Err(ProfileError::Unreadable(part)),
        }
    }
    Ok(())
}

// ------------------------------------------------------ the argument lists

/// `Xvfb :0 -screen 0 <w>x<h>x24 -nolisten tcp -auth <cookie file>
/// -displayfd 5` (§18.8 step 3). The cookie never appears here: it is in the
/// file.
pub fn xvfb_argv(width: u32, height: u32, x11_dir: &Path) -> Vec<String> {
    vec![
        XVFB.to_string(),
        DISPLAY.to_string(),
        "-screen".into(),
        "0".into(),
        format!("{width}x{height}x24"),
        "-nolisten".into(),
        "tcp".into(),
        "-auth".into(),
        x11_dir.join(XAUTHORITY_FILE).display().to_string(),
        "-displayfd".into(),
        DISPLAYFD.to_string(),
    ]
}

/// PulseAudio's script (§18.8 step 4), for a session folder `dir`
/// (`/run/session` in the unit).
pub fn pulse_script(dir: &Path) -> String {
    let private = dir.join("private");
    format!(
        "load-module module-native-protocol-unix socket={} auth-anonymous=1\n\
         load-module module-pipe-sink file={} sink_name=rast format=s16le rate=48000 channels=2 use_system_clock_for_timing=yes\n\
         set-default-sink rast\n",
        private.join(PULSE_SOCKET).display(),
        dir.join("audio").join(AUDIO_FIFO).display(),
    )
}

/// `pulseaudio -n -F <script> --daemonize=no --system=no --exit-idle-time=-1
/// --disallow-exit --disallow-module-loading --use-pid-file=no`.
pub fn pulseaudio_argv(dir: &Path) -> Vec<String> {
    vec![
        PULSEAUDIO.to_string(),
        "-n".into(),
        "-F".into(),
        dir.join("private").join(PULSE_SCRIPT).display().to_string(),
        "--daemonize=no".into(),
        "--system=no".into(),
        "--exit-idle-time=-1".into(),
        "--disallow-exit".into(),
        "--disallow-module-loading".into(),
        "--use-pid-file=no".into(),
    ]
}

/// Chrome's program and the fixed flags of [`chrome::flags`] (the CDP pipe
/// travels on descriptors 3 and 4, not in the list).
pub fn chrome_argv(config: &SessionConfig) -> Result<Vec<String>, BrowserError> {
    let flags = chrome::flags(&FlagInput {
        width: config.width,
        height: config.height,
        scale: config.scale,
        locale: &config.locale,
    })
    .map_err(|e| BrowserError::Config(e.to_string()))?;
    let mut argv = vec![config.browser_path.to_string()];
    argv.extend(flags);
    Ok(argv)
}

/// The environment of Xvfb and PulseAudio: nothing inherited but a path.
fn base_env(config: &SessionConfig, dir: &Path) -> Vec<(String, String)> {
    vec![
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("HOME".into(), format!("{}/home", chrome::PROFILE_DIR)),
        ("LANG".into(), "C.UTF-8".into()),
        ("TZ".into(), config.timezone.clone()),
        (
            "XDG_RUNTIME_DIR".into(),
            dir.join("private").display().to_string(),
        ),
    ]
}

/// Xvfb's environment: the base, and no EGL vendor. Xvfb draws in software;
/// with NVIDIA's userspace libraries installed and no device node in the unit
/// (`PrivateDevices=yes`), libglvnd loads NVIDIA's EGL library, which crashes
/// the server at start.
pub fn xvfb_env(config: &SessionConfig, dir: &Path) -> Vec<(String, String)> {
    let mut env = base_env(config, dir);
    env.push(("__EGL_VENDOR_LIBRARY_DIRS".into(), "/nonexistent".into()));
    env
}

/// Chrome's environment (§18.8 step 5): the base plus `DISPLAY`,
/// `XAUTHORITY` and, with audio, `PULSE_SERVER`.
pub fn chrome_env(config: &SessionConfig, dir: &Path, x11_dir: &Path) -> Vec<(String, String)> {
    let mut env = base_env(config, dir);
    env.push(("DISPLAY".into(), DISPLAY.into()));
    env.push((
        "XAUTHORITY".into(),
        x11_dir.join(XAUTHORITY_FILE).display().to_string(),
    ));
    if config.audio {
        env.push((
            "PULSE_SERVER".into(),
            format!("unix:{}", dir.join("private").join(PULSE_SOCKET).display()),
        ));
    }
    env
}

// ------------------------------------------------------------ the X cookie

/// An `Xauthority` entry of family local: `<family 0x0100><host><display
/// number><name><cookie>`, each string counted by a big-endian `u16`. The
/// server ignores the host; clients match it against their own.
pub fn xauthority_entry(host: &str, number: &str, cookie: &[u8; 16]) -> Vec<u8> {
    fn counted(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
        out.extend_from_slice(bytes);
    }
    let mut out = 256u16.to_be_bytes().to_vec();
    counted(&mut out, host.as_bytes());
    counted(&mut out, number.as_bytes());
    counted(&mut out, b"MIT-MAGIC-COOKIE-1");
    counted(&mut out, cookie);
    out
}

fn random_cookie() -> io::Result<[u8; 16]> {
    let mut cookie = [0u8; 16];
    // SAFETY: the buffer is 16 bytes and the length says so.
    let n = unsafe { libc::getrandom(cookie.as_mut_ptr().cast(), cookie.len(), 0) };
    if n == cookie.len() as isize {
        Ok(cookie)
    } else {
        Err(io::Error::last_os_error())
    }
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: the buffer's length is passed.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) };
    if rc != 0 {
        return String::new();
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).into_owned()
}

/// Writes the cookie file (mode 0640, so the stream user's group reads it),
/// replacing a leftover one.
pub fn write_xauthority(x11_dir: &Path, cookie: &[u8; 16]) -> io::Result<()> {
    let path = x11_dir.join(XAUTHORITY_FILE);
    let _ = fs::remove_file(&path);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o640)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)?;
    file.set_permissions(fs::Permissions::from_mode(0o640))?;
    file.write_all(&xauthority_entry(&hostname(), "0", cookie))
}

// ------------------------------------------------------------ CDP framing

/// What [`Framer::push`] found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pushed {
    /// Complete messages, without their NUL.
    pub messages: Vec<Vec<u8>>,
    /// A message went over [`MESSAGE_CAP`]: it is skipped up to its NUL.
    pub overflowed: bool,
}

/// Splits a byte stream into NUL-terminated messages of at most `cap` bytes.
#[derive(Debug)]
pub struct Framer {
    buf: Vec<u8>,
    cap: usize,
    discarding: bool,
}

impl Framer {
    pub fn new(cap: usize) -> Self {
        Self {
            buf: Vec::new(),
            cap,
            discarding: false,
        }
    }

    pub fn push(&mut self, data: &[u8]) -> Pushed {
        let mut out = Pushed::default();
        let mut rest = data;
        while !rest.is_empty() {
            let nul = rest.iter().position(|b| *b == 0);
            let take = nul.unwrap_or(rest.len());
            if self.discarding {
                if nul.is_some() {
                    self.discarding = false;
                }
            } else if self.buf.len() + take > self.cap {
                self.buf.clear();
                out.overflowed = true;
                // Skip the rest of this message; a NUL here ends it already.
                self.discarding = nul.is_none();
            } else {
                self.buf.extend_from_slice(&rest[..take]);
                if nul.is_some() {
                    out.messages.push(std::mem::take(&mut self.buf));
                }
            }
            rest = &rest[(take + usize::from(nul.is_some())).min(rest.len())..];
        }
        out
    }
}

/// Whole frames waiting to be written to one descriptor. A frame already
/// begun is finished; the rest can be dropped without breaking the framing.
#[derive(Debug, Default)]
pub struct Outbox {
    frames: VecDeque<Vec<u8>>,
    offset: usize,
    queued: usize,
}

impl Outbox {
    pub fn push(&mut self, message: &[u8]) {
        let mut frame = Vec::with_capacity(message.len() + 1);
        frame.extend_from_slice(message);
        frame.push(0);
        self.queued += frame.len();
        self.frames.push_back(frame);
    }

    pub fn queued(&self) -> usize {
        self.queued
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    /// Drops every frame not begun yet.
    pub fn drop_unstarted(&mut self) {
        if self.offset == 0 {
            self.frames.clear();
            self.queued = 0;
        } else {
            self.frames.truncate(1);
            self.queued = self.frames.front().map_or(0, Vec::len);
        }
    }

    /// Writes what the descriptor takes. `Ok(true)` when everything went.
    pub fn flush(&mut self, mut write: impl FnMut(&[u8]) -> io::Result<usize>) -> io::Result<bool> {
        while let Some(front) = self.frames.front() {
            match write(&front[self.offset..]) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.offset += n;
                    if self.offset == front.len() {
                        self.queued -= front.len();
                        self.offset = 0;
                        self.frames.pop_front();
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }
}

// --------------------------------------------------------------- the peer

/// The uid at the other end of a Unix socket (`SO_PEERCRED`).
pub fn peer_uid(stream: &UnixStream) -> io::Result<u32> {
    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` match what SO_PEERCRED fills.
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if rc == 0 {
        Ok(cred.uid)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Whether `stream`'s peer is the package's user.
pub fn peer_allowed(stream: &UnixStream, package_uid: u32) -> bool {
    peer_uid(stream).is_ok_and(|uid| uid == package_uid)
}

/// The relay's side of the package: at most one client, replaced by the next
/// that passes the peer check.
struct Relay {
    listener: UnixListener,
    path: PathBuf,
    package_uid: u32,
    client: Option<UnixStream>,
    from_client: Framer,
    to_client: Outbox,
    from_chrome: Framer,
    to_chrome: Outbox,
}

impl Relay {
    fn bind(dir: &Path, package_uid: u32) -> io::Result<Self> {
        let path = dir.join(CDP_SOCKET);
        let _ = fs::remove_file(&path);
        // The folder is 2750 (browser, the package's group), so only those
        // reach the socket; 0660 with the folder's group follows at once,
        // and the peer check below is what lets one user in. No umask
        // change: it would reach every thread of a test run.
        let listener = UnixListener::bind(&path)?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o660))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            listener,
            path,
            package_uid,
            client: None,
            from_client: Framer::new(MESSAGE_CAP),
            to_client: Outbox::default(),
            from_chrome: Framer::new(MESSAGE_CAP),
            to_chrome: Outbox::default(),
        })
    }

    fn accept(&mut self) {
        loop {
            match self.listener.accept() {
                Ok((stream, _)) => {
                    if !peer_allowed(&stream, self.package_uid) {
                        continue; // closed on drop
                    }
                    if stream.set_nonblocking(true).is_err() {
                        continue;
                    }
                    self.drop_client();
                    self.client = Some(stream);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return,
            }
        }
    }

    fn drop_client(&mut self) {
        self.client = None;
        self.from_client = Framer::new(MESSAGE_CAP);
        self.to_client = Outbox::default();
        self.to_chrome.drop_unstarted();
    }

    /// The client's bytes become Chrome's messages.
    fn client_readable(&mut self) {
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let Some(client) = self.client.as_mut() else {
                return;
            };
            match client.read(&mut buf) {
                Ok(0) => return self.drop_client(),
                Ok(n) => {
                    let pushed = self.from_client.push(&buf[..n]);
                    for message in &pushed.messages {
                        self.to_chrome.push(message);
                    }
                    if pushed.overflowed || self.to_chrome.queued() > OUTBOX_CAP {
                        return self.drop_client();
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => return self.drop_client(),
            }
        }
    }

    /// Chrome's bytes become the client's messages (dropped without one).
    fn chrome_bytes(&mut self, data: &[u8]) {
        let pushed = self.from_chrome.push(data);
        if self.client.is_none() {
            return;
        }
        for message in &pushed.messages {
            self.to_client.push(message);
        }
        if self.to_client.queued() > OUTBOX_CAP {
            self.drop_client();
        }
    }

    fn flush_client(&mut self) {
        let Some(client) = self.client.as_mut() else {
            return;
        };
        let mut writer: &UnixStream = client;
        if self.to_client.flush(|b| writer.write(b)).is_err() {
            self.drop_client();
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

// -------------------------------------------------------- the sandbox check

/// The lines of `/proc/<pid>/status` the check reads.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcStatus {
    pub uid: Option<u32>,
    pub seccomp: Option<u32>,
    /// The number of filters stacked (`Seccomp_filters`, Linux 6.x).
    pub seccomp_filters: Option<u32>,
    pub no_new_privs: Option<u32>,
}

pub fn parse_status(text: &str) -> ProcStatus {
    let mut status = ProcStatus::default();
    for line in text.lines() {
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match key {
            "Uid" => status.uid = value.split_whitespace().next().and_then(|v| v.parse().ok()),
            "Seccomp" => status.seccomp = value.parse().ok(),
            "Seccomp_filters" => status.seccomp_filters = value.parse().ok(),
            "NoNewPrivs" => status.no_new_privs = value.parse().ok(),
            _ => {}
        }
    }
    status
}

/// What a Chrome process is, from `--type=` in its command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcKind {
    /// No `--type=`: Chrome's own main process (or something else).
    Main,
    Zygote,
    Renderer,
    Gpu,
    Utility {
        /// `--service-sandbox-type=`, when given.
        sandbox_type: Option<String>,
    },
    /// Crashpad, broker and the rest: not checked.
    Other(String),
}

/// The kind of the process whose `cmdline` (NUL-separated) is `raw`.
pub fn proc_kind(raw: &[u8]) -> ProcKind {
    let mut kind = None;
    let mut sandbox_type = None;
    // Chrome's children rewrite their command line into one string with
    // spaces, so both NUL and a space separate words here.
    for arg in raw.split(|b| *b == 0 || *b == b' ').skip(1) {
        if let Some(t) = arg.strip_prefix(b"--type=") {
            kind = Some(String::from_utf8_lossy(t).into_owned());
        } else if let Some(t) = arg.strip_prefix(b"--service-sandbox-type=") {
            sandbox_type = Some(String::from_utf8_lossy(t).into_owned());
        }
    }
    match kind.as_deref() {
        None => ProcKind::Main,
        Some("zygote") => ProcKind::Zygote,
        Some("renderer") => ProcKind::Renderer,
        Some("gpu-process") => ProcKind::Gpu,
        Some("utility") => ProcKind::Utility { sandbox_type },
        Some(other) => ProcKind::Other(other.chars().take(24).collect()),
    }
}

/// Whether a process is in a user namespace other than the program's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserNs {
    Other,
    Same,
    /// The link cannot be read (a process that is not dumpable).
    Unknown,
}

/// One process judged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Sandboxed, as the rule wants.
    Sandboxed,
    /// Not a kind the rule covers.
    Skipped,
    /// The rule is not met; the text names what.
    Failed(&'static str),
}

/// §18.8 step 8's rule for one process: renderers, GPU and utility processes
/// show `Seccomp: 2` and `NoNewPrivs: 1`, and renderers also sit in a user
/// namespace of their own. A line that is missing counts as a miss.
///
/// The unit's own filters (`LockPersonality`, `RestrictRealtime` and the like)
/// already give every process `Seccomp: 2`, so a renderer must also carry more
/// filters than the program itself (`own_filters`, from its own status): the
/// one Chrome's sandbox adds. Without a count to compare (an older kernel)
/// that last rule is left out.
pub fn judge(
    kind: &ProcKind,
    status: &ProcStatus,
    user_ns: UserNs,
    own_filters: Option<u32>,
) -> Verdict {
    let covered = match kind {
        ProcKind::Renderer | ProcKind::Gpu | ProcKind::Utility { .. } => true,
        ProcKind::Main | ProcKind::Zygote | ProcKind::Other(_) => false,
    };
    if !covered {
        return Verdict::Skipped;
    }
    if status.seccomp != Some(2) {
        return Verdict::Failed("a process has no seccomp filter");
    }
    if status.no_new_privs != Some(1) {
        return Verdict::Failed("a process may gain privileges");
    }
    if *kind == ProcKind::Renderer && user_ns != UserNs::Other {
        return Verdict::Failed("a renderer is not in a user namespace of its own");
    }
    if *kind == ProcKind::Renderer {
        if let Some(own) = own_filters {
            if status.seccomp_filters.is_none_or(|n| n <= own) {
                return Verdict::Failed("a renderer has no sandbox filter of its own");
            }
        }
    }
    Verdict::Sandboxed
}

/// One Chrome process found under a `/proc` root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub pid: u32,
    /// The process's start time (`starttime` of `/proc/<pid>/stat`, clock
    /// ticks since boot): with the pid it names one process, so a pid the
    /// kernel hands out again is a new process to the watch.
    pub start: u64,
    pub kind: ProcKind,
    pub status: ProcStatus,
    pub user_ns: UserNs,
}

/// The 22nd field of `/proc/<pid>/stat`: the process's start time. The
/// command name (field 2) sits in parentheses and may hold spaces and
/// parentheses of its own, so the fields are counted after the last `)`.
pub fn parse_start_time(stat: &str) -> Option<u64> {
    let rest = &stat[stat.rfind(')')? + 1..];
    // Field 3 (the state) is the first after the name.
    rest.split_whitespace().nth(19)?.parse().ok()
}

fn read_capped(path: &Path) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    fs::File::open(path)?.take(PROC_CAP).read_to_end(&mut out)?;
    Ok(out)
}

/// Every process under `proc_root` that has `--type=` in its command line
/// and the program's own uid (with `ProtectProc=invisible` nothing else is
/// visible anyway). `own_ns` is what `<proc_root>/self/ns/user` points at.
/// A process that ends while it is read is left out.
pub fn scan(proc_root: &Path, own_uid: u32, own_ns: Option<&OsStr>) -> Vec<Found> {
    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        let dir = entry.path();
        let Ok(raw) = read_capped(&dir.join("cmdline")) else {
            continue;
        };
        let kind = proc_kind(&raw);
        if kind == ProcKind::Main {
            continue;
        }
        let Ok(text) = read_capped(&dir.join("status")) else {
            continue;
        };
        let status = parse_status(&String::from_utf8_lossy(&text));
        if status.uid != Some(own_uid) {
            continue;
        }
        // A process whose start time cannot be read cannot be told from the
        // next one with its pid: left out like one that ended.
        let Some(start) = read_capped(&dir.join("stat"))
            .ok()
            .and_then(|raw| parse_start_time(&String::from_utf8_lossy(&raw)))
        else {
            continue;
        };
        let user_ns = match (fs::read_link(dir.join("ns/user")), own_ns) {
            (Ok(link), Some(own)) if link.as_os_str() == own => UserNs::Same,
            (Ok(_), Some(_)) => UserNs::Other,
            _ => UserNs::Unknown,
        };
        found.push(Found {
            pid,
            start,
            kind,
            status,
            user_ns,
        });
    }
    found.sort_by_key(|f| f.pid);
    found
}

/// The program's own `/proc/self/status` lines.
pub fn own_status(proc_root: &Path) -> ProcStatus {
    read_capped(&proc_root.join("self/status"))
        .map(|text| parse_status(&String::from_utf8_lossy(&text)))
        .unwrap_or_default()
}

/// The sandbox check's memory between ticks.
#[derive(Debug, Default)]
pub struct SandboxWatch {
    /// Seen once: judged on the next scan, so a process that has just forked
    /// has time to install its filter. Processes are named by pid and start
    /// time.
    pending: HashSet<(u32, u64)>,
    judged: HashSet<(u32, u64)>,
    /// The program's own `Seccomp_filters`, when the kernel says.
    pub own_filters: Option<u32>,
    /// A renderer passed: in a user namespace of its own, and (where the
    /// kernel prints the count) with more filters than the program has. A
    /// GPU process alone never sets it.
    pub verified: bool,
}

impl SandboxWatch {
    /// Takes one scan; the first miss is the answer.
    pub fn observe(&mut self, scanned: &[Found]) -> Result<(), &'static str> {
        let present: HashSet<(u32, u64)> = scanned.iter().map(|f| (f.pid, f.start)).collect();
        self.pending.retain(|p| present.contains(p));
        self.judged.retain(|p| present.contains(p));
        for f in scanned {
            let key = (f.pid, f.start);
            if self.judged.contains(&key) {
                continue;
            }
            if !self.pending.remove(&key) {
                self.pending.insert(key);
                continue;
            }
            match judge(&f.kind, &f.status, f.user_ns, self.own_filters) {
                Verdict::Failed(why) => return Err(why),
                Verdict::Sandboxed => {
                    // Only a renderer proves the sandbox: it must sit in a
                    // user namespace of its own and carry the filter Chrome
                    // adds (more than the program's own, where the kernel
                    // counts them).
                    let more_filters = self
                        .own_filters
                        .is_none_or(|own| f.status.seccomp_filters.is_some_and(|n| n > own));
                    if f.kind == ProcKind::Renderer && f.user_ns == UserNs::Other && more_filters {
                        self.verified = true;
                    }
                    self.judged.insert(key);
                }
                Verdict::Skipped => {
                    self.judged.insert(key);
                }
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------- X11 focus

/// A small X11 client for one job: give the largest viewable top-level
/// window the input focus (no window manager runs, so nothing else does).
/// It speaks the core protocol over the display's socket with the session's
/// cookie, and never selects events.
pub struct XClient {
    stream: UnixStream,
    root: u32,
}

/// The connection request of the core protocol with MIT-MAGIC-COOKIE-1.
pub fn x_setup_request(cookie: &[u8; 16]) -> Vec<u8> {
    let name = b"MIT-MAGIC-COOKIE-1";
    let mut out = vec![b'l', 0];
    out.extend_from_slice(&11u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(name.len() as u16).to_le_bytes());
    out.extend_from_slice(&(cookie.len() as u16).to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out.extend_from_slice(name);
    out.extend_from_slice(&[0, 0]); // 18 bytes padded to 20
    out.extend_from_slice(cookie);
    out
}

fn pad4(n: usize) -> usize {
    (n + 3) & !3
}

/// The first screen's root window out of a successful setup reply (header
/// included).
pub fn x_root_window(reply: &[u8]) -> Option<u32> {
    if reply.first() != Some(&1) || reply.len() < 40 {
        return None;
    }
    let vendor = u16::from_le_bytes([reply[24], reply[25]]) as usize;
    let screens = reply[28];
    let formats = reply[29] as usize;
    if screens == 0 {
        return None;
    }
    let at = 40 + pad4(vendor) + 8 * formats;
    let bytes = reply.get(at..at + 4)?;
    Some(u32::from_le_bytes(bytes.try_into().ok()?))
}

fn x_window_request(opcode: u8, window: u32) -> Vec<u8> {
    let mut out = vec![opcode, 0];
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&window.to_le_bytes());
    out
}

pub fn x_query_tree(window: u32) -> Vec<u8> {
    x_window_request(15, window)
}

pub fn x_get_attributes(window: u32) -> Vec<u8> {
    x_window_request(3, window)
}

pub fn x_get_geometry(window: u32) -> Vec<u8> {
    x_window_request(14, window)
}

pub fn x_get_input_focus() -> Vec<u8> {
    let mut out = vec![43, 0];
    out.extend_from_slice(&1u16.to_le_bytes());
    out
}

/// `SetInputFocus(window, RevertToParent, CurrentTime)`.
pub fn x_set_input_focus(window: u32) -> Vec<u8> {
    let mut out = vec![42, 2];
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&window.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out
}

/// The children of a `QueryTree` reply.
pub fn x_children(reply: &[u8]) -> Vec<u32> {
    let Some(count) = reply.get(16..18).map(|b| u16::from_le_bytes([b[0], b[1]])) else {
        return Vec::new();
    };
    (0..count as usize)
        .filter_map(|i| reply.get(32 + 4 * i..36 + 4 * i))
        .filter_map(|b| b.try_into().ok().map(u32::from_le_bytes))
        .collect()
}

/// Whether a `GetWindowAttributes` reply says the window is viewable.
pub fn x_viewable(reply: &[u8]) -> bool {
    reply.get(26) == Some(&2)
}

/// Width times height out of a `GetGeometry` reply.
pub fn x_area(reply: &[u8]) -> Option<u64> {
    let w = u16::from_le_bytes(reply.get(16..18)?.try_into().ok()?);
    let h = u16::from_le_bytes(reply.get(18..20)?.try_into().ok()?);
    Some(u64::from(w) * u64::from(h))
}

/// The focus window out of a `GetInputFocus` reply.
pub fn x_focus(reply: &[u8]) -> Option<u32> {
    Some(u32::from_le_bytes(reply.get(8..12)?.try_into().ok()?))
}

fn x_error(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

impl XClient {
    /// Connects to display `:0` in `x11_dir` with `cookie`.
    pub fn connect(x11_dir: &Path, cookie: &[u8; 16]) -> io::Result<Self> {
        let mut stream = UnixStream::connect(x11_dir.join("X0"))?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        stream.write_all(&x_setup_request(cookie))?;
        let mut head = [0u8; 8];
        stream.read_exact(&mut head)?;
        let extra = u16::from_le_bytes([head[6], head[7]]) as usize * 4;
        if extra > 1 << 20 {
            return Err(x_error("oversized setup reply"));
        }
        let mut reply = head.to_vec();
        reply.resize(8 + extra, 0);
        stream.read_exact(&mut reply[8..])?;
        let root = x_root_window(&reply).ok_or_else(|| x_error("the X server refused us"))?;
        Ok(Self { stream, root })
    }

    /// One request, one reply; `None` when the server answers with an error
    /// (the window is gone). Events, if any arrive, are skipped.
    fn call(&mut self, request: &[u8], reply_len: usize) -> io::Result<Option<Vec<u8>>> {
        self.stream.write_all(request)?;
        loop {
            let mut head = [0u8; 32];
            self.stream.read_exact(&mut head)?;
            match head[0] {
                0 => return Ok(None),
                1 => {
                    let extra =
                        u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize * 4;
                    if extra > 1 << 20 {
                        return Err(x_error("oversized reply"));
                    }
                    let mut reply = head.to_vec();
                    reply.resize(32 + extra, 0);
                    self.stream.read_exact(&mut reply[32..])?;
                    return if reply.len() >= reply_len {
                        Ok(Some(reply))
                    } else {
                        Err(x_error("short reply"))
                    };
                }
                _ => {} // an event
            }
        }
    }

    /// The largest viewable top-level window, if one is mapped.
    fn top_window(&mut self) -> io::Result<Option<u32>> {
        let Some(tree) = self.call(&x_query_tree(self.root), 32)? else {
            return Ok(None);
        };
        let mut best: Option<(u64, u32)> = None;
        for window in x_children(&tree) {
            let Some(attrs) = self.call(&x_get_attributes(window), 44)? else {
                continue;
            };
            if !x_viewable(&attrs) {
                continue;
            }
            let Some(geometry) = self.call(&x_get_geometry(window), 32)? else {
                continue;
            };
            let area = x_area(&geometry).unwrap_or(0);
            if best.is_none_or(|(a, _)| area > a) {
                best = Some((area, window));
            }
        }
        Ok(best.map(|(_, w)| w))
    }

    /// Gives that window the focus when it lacks it; whether it has it now.
    pub fn focus_top(&mut self) -> io::Result<bool> {
        let Some(window) = self.top_window()? else {
            return Ok(false);
        };
        let current = self
            .call(&x_get_input_focus(), 32)?
            .and_then(|r| x_focus(&r));
        if current != Some(window) {
            // SetInputFocus has no reply; a following request flushes it.
            self.stream.write_all(&x_set_input_focus(window))?;
        }
        Ok(true)
    }
}

// ------------------------------------------------------------- the uplink

/// Whether `/proc/net/route` (the program's own network namespace) holds a
/// default route on `tap0`.
pub fn has_uplink(route_table: &str) -> bool {
    route_table.lines().skip(1).any(|line| {
        let mut fields = line.split_whitespace();
        let (iface, destination, _gateway, flags) =
            (fields.next(), fields.next(), fields.next(), fields.next());
        iface == Some("tap0")
            && destination == Some("00000000")
            && flags
                .and_then(|f| u32::from_str_radix(f, 16).ok())
                .is_some_and(|f| f & 0x1 != 0)
    })
}

fn uplink_up() -> bool {
    fs::read_to_string("/proc/net/route").is_ok_and(|t| has_uplink(&t))
}

// ------------------------------------------------------------- the signals

static SIGNAL_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
    let fd = SIGNAL_FD.load(Ordering::Relaxed);
    if fd >= 0 {
        let byte = 1u8;
        // SAFETY: write(2) is async-signal-safe; the pipe is nonblocking.
        unsafe { libc::write(fd, (&byte as *const u8).cast(), 1) };
    }
}

/// SIGTERM and SIGINT write to a pipe the loop polls. Returns the read end.
fn install_signals() -> io::Result<OwnedFd> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` holds the two descriptors pipe2 writes.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both descriptors are new and owned here.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    SIGNAL_FD.store(write.as_raw_fd(), Ordering::Relaxed);
    std::mem::forget(write); // lives as long as the process
    for signal in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: an all-zero sigaction is valid; the handler is
        // async-signal-safe.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = on_signal as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(read)
}

// ---------------------------------------------------------- the processes

fn set_not_dumpable() -> io::Result<()> {
    // SAFETY: prctl with plain integers.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// A descriptor moved to 10 or above, close-on-exec, so a later `dup2` to 3,
/// 4 or 5 cannot overwrite it.
fn park(fd: RawFd) -> io::Result<OwnedFd> {
    // SAFETY: fcntl on a descriptor the caller owns.
    let moved = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) };
    if moved < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `moved` is new.
    Ok(unsafe { OwnedFd::from_raw_fd(moved) })
}

fn pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as RawFd; 2];
    // SAFETY: `fds` holds the two descriptors pipe2 writes.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: both are new.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: fcntl on a descriptor the caller owns.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Starts `argv` with `env` alone, its own process group, stdio on
/// `/dev/null` and `(source, target)` descriptors duplicated into place.
fn spawn(argv: &[String], env: &[(String, String)], map: &[(RawFd, RawFd)]) -> io::Result<Child> {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .env_clear()
        .envs(
            env.iter()
                .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    let map = map.to_vec();
    // SAFETY: the closure only calls dup2, which is async-signal-safe.
    unsafe {
        cmd.pre_exec(move || {
            for (from, to) in &map {
                if libc::dup2(*from, *to) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    cmd.spawn()
}

fn signal_group(child: &Child, signal: libc::c_int) {
    // SAFETY: kill(2) on the child's own process group.
    unsafe { libc::kill(-(child.id() as i32), signal) };
}

/// SIGTERM to the group, a wait, then SIGKILL.
fn stop_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    signal_group(child, libc::SIGTERM);
    let end = Instant::now() + STOP_WAIT;
    while Instant::now() < end {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    signal_group(child, libc::SIGKILL);
    let _ = child.wait();
}

fn poll(fds: &mut [libc::pollfd], timeout: Duration) {
    // SAFETY: the slice is valid for its length.
    unsafe {
        libc::poll(
            fds.as_mut_ptr(),
            fds.len() as libc::nfds_t,
            timeout.as_millis() as libc::c_int,
        )
    };
}

fn readable(fd: RawFd) -> libc::pollfd {
    libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    }
}

/// Writes the end reason for the helper to read.
pub fn write_end_reason(private: &Path, reason: &str) -> io::Result<()> {
    debug_assert!(
        reason.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') && reason.len() <= 32
    );
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(private.join(END_REASON_FILE))?;
    file.write_all(reason.as_bytes())?;
    file.write_all(b"\n")
}

// --------------------------------------------------------------- the run

/// Where the program reads and writes. The unit's binds make these the
/// defaults; a test points them at folders of its own.
#[derive(Debug, Clone)]
pub struct Layout {
    pub session: PathBuf,
    pub x11: PathBuf,
    pub proc_root: PathBuf,
}

impl Default for Layout {
    fn default() -> Self {
        Self {
            session: SESSION_DIR.into(),
            x11: X11_DIR.into(),
            proc_root: "/proc".into(),
        }
    }
}

/// What the command line gives the program.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Skip §18.8 step 2 (`tap0` with a default route, watched). Only for a
    /// manual run in a namespace with no uplink; the helper never sets it.
    pub without_uplink: bool,
}

fn log(line: &str) {
    eprintln!("rast session browser: {line}");
}

fn own_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

fn wait_displayfd(read: &OwnedFd, xvfb: &mut Child) -> Result<(), BrowserError> {
    let end = Instant::now() + START_WAIT;
    let mut seen = Vec::new();
    while Instant::now() < end {
        let mut fds = [readable(read.as_raw_fd())];
        poll(&mut fds, Duration::from_millis(100));
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP) != 0 {
            let mut buf = [0u8; 16];
            // SAFETY: the buffer's length is passed.
            let n = unsafe { libc::read(read.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n > 0 {
                seen.extend_from_slice(&buf[..n as usize]);
                if seen.contains(&b'\n') {
                    return if seen.starts_with(b"0\n") {
                        Ok(())
                    } else {
                        Err(BrowserError::Display("Xvfb on :0"))
                    };
                }
            }
        }
        if matches!(xvfb.try_wait(), Ok(Some(_))) {
            break;
        }
    }
    Err(BrowserError::Display("Xvfb"))
}

fn wait_for_path(path: &Path, child: &mut Child, what: &'static str) -> Result<(), BrowserError> {
    let end = Instant::now() + START_WAIT;
    while Instant::now() < end {
        if path.exists() {
            return Ok(());
        }
        if matches!(child.try_wait(), Ok(Some(_))) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Err(BrowserError::Display(what))
}

/// The running session: the three programs, the relay, the X client.
struct Running {
    layout: Layout,
    config: SessionConfig,
    cookie: [u8; 16],
    xvfb: Child,
    pulse: Option<Child>,
    chrome: Child,
    relay: Relay,
    chrome_out: OwnedFd,
    chrome_in: OwnedFd,
    x: Option<XClient>,
    sandbox: SandboxWatch,
    own_ns: Option<OsString>,
    started: Instant,
}

impl Running {
    fn start(layout: &Layout, config: SessionConfig) -> Result<Self, BrowserError> {
        let session = &layout.session;
        let cookie = random_cookie().map_err(io_err("make the X cookie"))?;
        write_xauthority(&layout.x11, &cookie).map_err(io_err("write the X cookie"))?;

        let (display_r, display_w) = pipe().map_err(io_err("make a pipe"))?;
        let display_w = park(display_w.as_raw_fd()).map_err(io_err("make a pipe"))?;
        let mut xvfb = spawn(
            &xvfb_argv(config.width, config.height, &layout.x11),
            &xvfb_env(&config, session),
            &[(display_w.as_raw_fd(), DISPLAYFD)],
        )
        .map_err(|source| BrowserError::Start {
            what: "Xvfb",
            source,
        })?;
        drop(display_w);
        if let Err(e) = wait_displayfd(&display_r, &mut xvfb) {
            stop_child(&mut xvfb);
            return Err(e);
        }

        let mut pulse = None;
        if config.audio {
            match start_pulse(session, &config) {
                Ok(child) => pulse = Some(child),
                Err(e) => {
                    stop_child(&mut xvfb);
                    return Err(e);
                }
            }
        }

        let started = (|| {
            let relay = Relay::bind(&session.join("cdp"), config.package_uid)
                .map_err(io_err("bind the DevTools socket"))?;
            let (in_r, in_w) = pipe().map_err(io_err("make a pipe"))?;
            let (out_r, out_w) = pipe().map_err(io_err("make a pipe"))?;
            let (in_r, out_w) = (
                park(in_r.as_raw_fd()).map_err(io_err("make a pipe"))?,
                park(out_w.as_raw_fd()).map_err(io_err("make a pipe"))?,
            );
            let chrome = spawn(
                &chrome_argv(&config)?,
                &chrome_env(&config, session, &layout.x11),
                &[(in_r.as_raw_fd(), 3), (out_w.as_raw_fd(), 4)],
            )
            .map_err(|source| BrowserError::Start {
                what: "Chrome",
                source,
            })?;
            set_nonblocking(in_w.as_raw_fd()).map_err(io_err("set a pipe"))?;
            set_nonblocking(out_r.as_raw_fd()).map_err(io_err("set a pipe"))?;
            Ok::<_, BrowserError>((relay, chrome, out_r, in_w))
        })();
        let (relay, chrome, chrome_out, chrome_in) = match started {
            Ok(parts) => parts,
            Err(e) => {
                if let Some(p) = pulse.as_mut() {
                    stop_child(p);
                }
                stop_child(&mut xvfb);
                return Err(e);
            }
        };
        log("started");
        Ok(Self {
            own_ns: fs::read_link(layout.proc_root.join("self/ns/user"))
                .ok()
                .map(PathBuf::into_os_string),
            layout: layout.clone(),
            config,
            cookie,
            xvfb,
            pulse,
            chrome,
            relay,
            chrome_out,
            chrome_in,
            x: None,
            sandbox: SandboxWatch {
                own_filters: own_status(&layout.proc_root).seccomp_filters,
                ..SandboxWatch::default()
            },
            started: Instant::now(),
        })
    }

    /// Runs until a signal, a program's end, or a failed check.
    fn run(&mut self, signals: &OwnedFd, options: &Options) -> Result<(), BrowserError> {
        let mut last_focus = Instant::now() - Duration::from_secs(1);
        let mut last_uplink = Instant::now();
        loop {
            let mut fds = vec![
                readable(signals.as_raw_fd()),
                readable(self.relay.listener.as_raw_fd()),
                readable(self.chrome_out.as_raw_fd()),
            ];
            let client_at = self.relay.client.as_ref().map(|c| {
                let mut p = readable(c.as_raw_fd());
                if !self.relay.to_client.is_empty() {
                    p.events |= libc::POLLOUT;
                }
                fds.push(p);
                fds.len() - 1
            });
            if !self.relay.to_chrome.is_empty() {
                // Wake as soon as Chrome's pipe takes more.
                fds.push(libc::pollfd {
                    fd: self.chrome_in.as_raw_fd(),
                    events: libc::POLLOUT,
                    revents: 0,
                });
            }
            poll(&mut fds, TICK);

            if fds[0].revents != 0 {
                return Ok(());
            }
            if fds[1].revents != 0 {
                self.relay.accept();
            }
            if fds[2].revents != 0 {
                self.read_chrome()?;
            }
            if client_at.is_some_and(|i| fds[i].revents & libc::POLLIN != 0) {
                self.relay.client_readable();
            }
            self.relay.flush_client();
            self.flush_chrome();

            self.reap()?;
            if !options.without_uplink && last_uplink.elapsed() >= Duration::from_secs(1) {
                last_uplink = Instant::now();
                if !uplink_up() {
                    return Err(BrowserError::Uplink);
                }
            }
            if last_focus.elapsed() >= Duration::from_secs(1) {
                last_focus = Instant::now();
                self.keep_focus();
            }
            self.check_sandbox()?;
        }
    }

    fn read_chrome(&mut self) -> Result<(), BrowserError> {
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            // SAFETY: the buffer's length is passed.
            let n = unsafe {
                libc::read(
                    self.chrome_out.as_raw_fd(),
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                )
            };
            match n {
                0 => return Err(BrowserError::Crashed("Chrome")),
                n if n > 0 => self.relay.chrome_bytes(&buf[..n as usize]),
                _ => {
                    let e = io::Error::last_os_error();
                    return match e.kind() {
                        io::ErrorKind::WouldBlock => Ok(()),
                        io::ErrorKind::Interrupted => continue,
                        _ => Err(BrowserError::Crashed("Chrome")),
                    };
                }
            }
        }
    }

    fn flush_chrome(&mut self) {
        let fd = self.chrome_in.as_raw_fd();
        let result = self.relay.to_chrome.flush(|bytes| {
            // SAFETY: the slice's pointer and length are passed.
            let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
            if n >= 0 {
                Ok(n as usize)
            } else {
                Err(io::Error::last_os_error())
            }
        });
        if result.is_err() {
            self.relay.drop_client();
        }
    }

    /// A program of the session ended: the session ends with it.
    fn reap(&mut self) -> Result<(), BrowserError> {
        if matches!(self.chrome.try_wait(), Ok(Some(_))) {
            return Err(BrowserError::Crashed("Chrome"));
        }
        if matches!(self.xvfb.try_wait(), Ok(Some(_))) {
            return Err(BrowserError::Display("Xvfb"));
        }
        if let Some(p) = self.pulse.as_mut() {
            if matches!(p.try_wait(), Ok(Some(_))) {
                return Err(BrowserError::Crashed("PulseAudio"));
            }
        }
        Ok(())
    }

    fn keep_focus(&mut self) {
        if self.x.is_none() {
            self.x = XClient::connect(&self.layout.x11, &self.cookie).ok();
        }
        if let Some(x) = self.x.as_mut() {
            if x.focus_top().is_err() {
                self.x = None; // reconnect next time
            }
        }
    }

    fn check_sandbox(&mut self) -> Result<(), BrowserError> {
        let elapsed = self.started.elapsed();
        if elapsed < Duration::from_millis(500) {
            return Ok(());
        }
        let found = scan(
            &self.layout.proc_root,
            self.config.browser_uid,
            self.own_ns.as_deref(),
        );
        self.sandbox
            .observe(&found)
            .map_err(|why| BrowserError::Sandbox(why.to_string()))?;
        if !self.sandbox.verified && elapsed >= SANDBOX_DEADLINE {
            return Err(BrowserError::Sandbox(format!(
                "no sandboxed renderer was seen within {} s (first look at {} s)",
                SANDBOX_DEADLINE.as_secs(),
                SANDBOX_FIRST.as_secs()
            )));
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        self.relay.drop_client();
        stop_child(&mut self.chrome);
        if let Some(p) = self.pulse.as_mut() {
            stop_child(p);
        }
        stop_child(&mut self.xvfb);
    }
}

fn start_pulse(session: &Path, config: &SessionConfig) -> Result<Child, BrowserError> {
    let private = session.join("private");
    match fs::DirBuilder::new()
        .mode(0o700)
        .create(private.join("pulse"))
    {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(io_err("make PulseAudio's folder")(e)),
    }
    let script = private.join(PULSE_SCRIPT);
    let _ = fs::remove_file(&script);
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&script)
        .and_then(|mut f| f.write_all(pulse_script(session).as_bytes()))
        .map_err(io_err("write PulseAudio's script"))?;
    let mut child =
        spawn(&pulseaudio_argv(session), &base_env(config, session), &[]).map_err(|source| {
            BrowserError::Start {
                what: "PulseAudio",
                source,
            }
        })?;
    let fifo = session.join("audio").join(AUDIO_FIFO);
    let up = wait_for_path(&private.join(PULSE_SOCKET), &mut child, "PulseAudio")
        .and_then(|()| wait_for_path(&fifo, &mut child, "PulseAudio's sink"))
        // The module makes the FIFO 0666 whatever the umask; the stream
        // user's group reads it (§18.5: 0640).
        .and_then(|()| {
            fs::set_permissions(&fifo, fs::Permissions::from_mode(0o640))
                .map_err(io_err("set the audio FIFO's mode"))
        });
    if let Err(e) = up {
        stop_child(&mut child);
        return Err(e);
    }
    Ok(child)
}

/// The program: a session's browser. The exit status is 0 after a clean stop
/// (SIGTERM, or Chrome closed by the person), and
/// [`BrowserError::exit_code`] after a failure, with the end reason written
/// to `private/end-reason`.
pub fn run(layout: &Layout, options: &Options) -> i32 {
    // The program holds the session's secrets (the cookie): no core, no
    // ptrace from its own user's other processes.
    if let Err(e) = set_not_dumpable() {
        log(&format!("cannot make the program undumpable: {e}"));
        return EXIT_UNAVAILABLE;
    }
    let private = layout.session.join("private");
    let outcome = run_inner(layout, options);
    match outcome {
        Ok(()) => 0,
        Err(e) => {
            log(&format!("ending: {e}"));
            if let Err(w) = write_end_reason(&private, e.end_reason()) {
                log(&format!("cannot write the end reason: {w}"));
            }
            e.exit_code()
        }
    }
}

fn run_inner(layout: &Layout, options: &Options) -> Result<(), BrowserError> {
    let signals = install_signals().map_err(io_err("install the signal handlers"))?;
    // A reason left by an earlier run must not outlive it.
    let _ = fs::remove_file(layout.session.join("private").join(END_REASON_FILE));
    let uid = own_uid();
    let config = read_session(&layout.session, uid)?;
    check_profile(&layout.session.join("profile"), uid)?;
    check_cache(&layout.session.join("cache"), uid)?;
    // The folders mounted are the ones the helper checked, not others put in
    // their place since.
    check_identity(
        &layout.session.join("profile"),
        config.profile_id,
        "the profile",
    )?;
    check_identity(&layout.session.join("cache"), config.cache_id, "the cache")?;
    if !options.without_uplink {
        let end = Instant::now() + UPLINK_WAIT;
        while !uplink_up() {
            if Instant::now() >= end {
                return Err(BrowserError::Uplink);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    let mut running = Running::start(layout, config)?;
    let result = running.run(&signals, options);
    running.shutdown();
    result
}

// ------------------------------------------------------------------ tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    fn session_json(extra: &[(&str, serde_json::Value)]) -> String {
        let mut value = serde_json::json!({
            "format": 1,
            "session": "s3f9a0c41d2b7e655",
            "kind": "browser",
            "width": 1280,
            "height": 720,
            "scale": 1.0,
            "locale": "en-US",
            "timezone": "Europe/Berlin",
            "audio": true,
            "browserPath": "/opt/google/chrome/chrome",
            "browserKind": "chrome",
            "packageUid": 980,
            "browserUid": 1234,
            "streamUid": 1235,
            "profileDev": 64512,
            "profileIno": 4242,
            "cacheDev": 64512,
            "cacheIno": 4343,
        });
        for (k, v) in extra {
            value[*k] = v.clone();
        }
        value.to_string()
    }

    fn config() -> SessionConfig {
        parse_session(&session_json(&[]), 1234).unwrap()
    }

    // ------------------------------------------------------ session.json

    #[test]
    fn session_json_parses() {
        let c = config();
        assert_eq!((c.width, c.height), (1280, 720));
        assert_eq!(c.scale, Scale::X1);
        assert_eq!(c.locale, "en-US");
        assert_eq!(c.timezone, "Europe/Berlin");
        assert!(c.audio);
        assert_eq!(c.browser_path, "/opt/google/chrome/chrome");
        assert_eq!((c.package_uid, c.browser_uid), (980, 1234));
        assert_eq!((c.profile_id, c.cache_id), ((64512, 4242), (64512, 4343)));
    }

    #[test]
    fn the_mounted_folders_must_be_the_ones_the_helper_checked() {
        let dir = profile_dir(0o700);
        let meta = fs::metadata(dir.path()).unwrap();
        let id = (meta.dev(), meta.ino());
        check_identity(dir.path(), id, "the profile").unwrap();
        // Another folder with the same owner and mode in its place.
        let other = profile_dir(0o700);
        assert_eq!(
            check_identity(other.path(), id, "the profile"),
            Err(ProfileError::Changed("the profile"))
        );
        // Either number off.
        assert!(check_identity(dir.path(), (id.0 + 1, id.1), "the cache").is_err());
        assert!(check_identity(dir.path(), (id.0, id.1 + 1), "the cache").is_err());
        assert_eq!(
            check_identity(&dir.path().join("none"), id, "the cache"),
            Err(ProfileError::Unreadable("the cache"))
        );
        // The end reason says so, and the exit is a refusal.
        let error = BrowserError::from(ProfileError::Changed("the profile"));
        assert_eq!(error.end_reason(), "profile-changed");
        assert_eq!(error.exit_code(), EXIT_REFUSED);
        assert!(error.end_reason().len() <= 32);
        assert!(error
            .end_reason()
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'-'));
        assert_eq!(
            BrowserError::from(ProfileError::Mode).end_reason(),
            "profile"
        );
    }

    #[test]
    fn session_json_refuses_what_it_should() {
        use serde_json::json;
        let cases: Vec<(&str, serde_json::Value)> = vec![
            ("format", json!(2)),
            ("kind", json!("stream")),
            ("scale", json!(1.1)),
            ("width", json!(1281)),
            ("height", json!(100)),
            ("locale", json!("en_US")),
            ("timezone", json!("../etc/passwd")),
            ("timezone", json!("")),
            ("browserPath", json!("/usr/bin/evil")),
            ("browserKind", json!("chromium")),
            ("browserUid", json!(1)),
            ("audio", json!("yes")),
        ];
        for (key, value) in cases {
            let text = session_json(&[(key, value.clone())]);
            assert!(
                parse_session(&text, 1234).is_err(),
                "{key}={value} was accepted"
            );
        }
        assert!(parse_session("not json", 1234).is_err());
        assert!(parse_session("{}", 1234).is_err());
        // a missing field is refused too
        let mut v: serde_json::Value = serde_json::from_str(&session_json(&[])).unwrap();
        v.as_object_mut().unwrap().remove("packageUid");
        assert!(parse_session(&v.to_string(), 1234).is_err());
        // the folders' numbers are required too
        for key in ["profileDev", "profileIno", "cacheDev", "cacheIno"] {
            let mut v: serde_json::Value = serde_json::from_str(&session_json(&[])).unwrap();
            v.as_object_mut().unwrap().remove(key);
            assert!(parse_session(&v.to_string(), 1234).is_err(), "{key}");
        }
    }

    #[test]
    fn session_json_accepts_chromium_paths() {
        let text = session_json(&[
            ("browserPath", "/usr/lib/chromium/chromium".into()),
            ("browserKind", "chromium".into()),
        ]);
        assert_eq!(
            parse_session(&text, 1234).unwrap().browser_path,
            "/usr/lib/chromium/chromium"
        );
    }

    #[test]
    fn session_json_is_read_through_no_link_and_capped() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("real.json"), session_json(&[])).unwrap();
        symlink(
            dir.path().join("real.json"),
            dir.path().join("session.json"),
        )
        .unwrap();
        assert!(read_session(dir.path(), 1234).is_err());
        fs::remove_file(dir.path().join("session.json")).unwrap();
        fs::write(dir.path().join("session.json"), session_json(&[])).unwrap();
        assert!(read_session(dir.path(), 1234).is_ok());
        let padded = format!("{}{}", session_json(&[]), " ".repeat(70_000));
        fs::write(dir.path().join("session.json"), padded).unwrap();
        // the cap cuts the file inside the padding, which JSON allows: still
        // parses, and what lies beyond the cap is never read
        assert!(read_session(dir.path(), 1234).is_ok());
        let long = format!("{}{}", " ".repeat(70_000), session_json(&[]));
        fs::write(dir.path().join("session.json"), long).unwrap();
        assert!(read_session(dir.path(), 1234).is_err());
    }

    // --------------------------------------------------------- the profile

    fn my_uid() -> u32 {
        own_uid()
    }

    fn profile_dir(mode: u32) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(mode)).unwrap();
        dir
    }

    #[test]
    fn profile_passes_and_gets_its_parts() {
        let dir = profile_dir(0o700);
        check_profile(dir.path(), my_uid()).unwrap();
        for part in PROFILE_PARTS {
            let m = fs::symlink_metadata(dir.path().join(part)).unwrap();
            assert!(m.is_dir());
            assert_eq!(m.mode() & 0o7777, 0o700, "{part}");
        }
        // again: parts exist now
        check_profile(dir.path(), my_uid()).unwrap();
    }

    #[test]
    fn the_session_cache_is_a_plain_folder_of_the_browser_user_with_mode_0700() {
        let dir = profile_dir(0o700);
        check_cache(dir.path(), my_uid()).unwrap();
        // The profile no longer holds a cache folder of its own.
        check_profile(dir.path(), my_uid()).unwrap();
        assert!(!dir.path().join("cache").exists());
        assert_eq!(
            check_cache(dir.path(), my_uid() + 1),
            Err(ProfileError::Owner("the cache"))
        );
        for mode in [0o750, 0o755, 0o701, 0o500] {
            assert_eq!(
                check_cache(profile_dir(mode).path(), my_uid()),
                Err(ProfileError::Mode),
                "{mode:o}"
            );
        }
        let target = profile_dir(0o700);
        let holder = tempfile::tempdir().unwrap();
        let link = holder.path().join("cache");
        symlink(target.path(), &link).unwrap();
        assert_eq!(
            check_cache(&link, my_uid()),
            Err(ProfileError::Link("the cache"))
        );
        let file = holder.path().join("file");
        fs::write(&file, b"x").unwrap();
        assert_eq!(
            check_cache(&file, my_uid()),
            Err(ProfileError::NotFolder("the cache"))
        );
        assert_eq!(
            check_cache(&holder.path().join("none"), my_uid()),
            Err(ProfileError::Unreadable("the cache"))
        );
    }

    #[test]
    fn profile_mode_must_be_0700() {
        for mode in [0o750, 0o755, 0o770, 0o701, 0o2700, 0o500] {
            let dir = profile_dir(mode);
            assert_eq!(
                check_profile(dir.path(), my_uid()),
                Err(ProfileError::Mode),
                "{mode:o}"
            );
        }
    }

    #[test]
    fn profile_owner_must_be_the_browser_user() {
        let dir = profile_dir(0o700);
        assert_eq!(
            check_profile(dir.path(), my_uid() + 1),
            Err(ProfileError::Owner("the profile"))
        );
    }

    #[test]
    fn profile_may_not_be_a_link_or_a_file() {
        let dir = profile_dir(0o700);
        let target = profile_dir(0o700);
        let link = dir.path().join("link");
        symlink(target.path(), &link).unwrap();
        assert_eq!(
            check_profile(&link, my_uid()),
            Err(ProfileError::Link("the profile"))
        );
        let file = dir.path().join("file");
        fs::write(&file, "x").unwrap();
        assert_eq!(
            check_profile(&file, my_uid()),
            Err(ProfileError::NotFolder("the profile"))
        );
        assert_eq!(
            check_profile(&dir.path().join("none"), my_uid()),
            Err(ProfileError::Unreadable("the profile"))
        );
    }

    #[test]
    fn profile_parts_may_not_be_links_or_files() {
        let dir = profile_dir(0o700);
        let elsewhere = profile_dir(0o700);
        symlink(elsewhere.path(), dir.path().join("chrome")).unwrap();
        assert_eq!(
            check_profile(dir.path(), my_uid()),
            Err(ProfileError::Link("chrome"))
        );
        fs::remove_file(dir.path().join("chrome")).unwrap();
        fs::write(dir.path().join("chrome"), "x").unwrap();
        assert_eq!(
            check_profile(dir.path(), my_uid()),
            Err(ProfileError::NotFolder("chrome"))
        );
    }

    // ------------------------------------------------------ the argv (golden)

    #[test]
    fn xvfb_argv_is_golden() {
        assert_eq!(
            xvfb_argv(1280, 720, Path::new("/tmp/.X11-unix")),
            [
                "/usr/bin/Xvfb",
                ":0",
                "-screen",
                "0",
                "1280x720x24",
                "-nolisten",
                "tcp",
                "-auth",
                "/tmp/.X11-unix/Xauthority",
                "-displayfd",
                "5",
            ]
        );
    }

    #[test]
    fn pulseaudio_argv_and_script_are_golden() {
        let dir = Path::new("/run/session");
        assert_eq!(
            pulseaudio_argv(dir),
            [
                "/usr/bin/pulseaudio",
                "-n",
                "-F",
                "/run/session/private/pulse.pa",
                "--daemonize=no",
                "--system=no",
                "--exit-idle-time=-1",
                "--disallow-exit",
                "--disallow-module-loading",
                "--use-pid-file=no",
            ]
        );
        assert_eq!(
            pulse_script(dir),
            "load-module module-native-protocol-unix socket=/run/session/private/pulse/native auth-anonymous=1\n\
             load-module module-pipe-sink file=/run/session/audio/pcm sink_name=rast format=s16le rate=48000 channels=2 use_system_clock_for_timing=yes\n\
             set-default-sink rast\n"
        );
    }

    #[test]
    fn chrome_argv_is_golden_and_never_forbidden() {
        let argv = chrome_argv(&config()).unwrap();
        assert_eq!(
            argv,
            [
                "/opt/google/chrome/chrome",
                "--kiosk",
                "--window-position=0,0",
                "--window-size=1280,720",
                "--force-device-scale-factor=1",
                "--user-data-dir=/run/session/profile/chrome",
                "--disk-cache-dir=/run/session/cache",
                "--disk-cache-size=268435456",
                "--remote-debugging-pipe",
                "--no-first-run",
                "--no-default-browser-check",
                "--password-store=basic",
                "--hide-crash-restore-bubble",
                "--lang=en-US",
                "--ozone-platform=x11",
                "--disable-background-timer-throttling",
                "--disable-renderer-backgrounding",
                "--autoplay-policy=no-user-gesture-required",
                "about:blank",
            ]
        );
        for flag in &argv {
            let name = flag.split('=').next().unwrap();
            assert!(!chrome::FORBIDDEN_FLAGS.contains(&name), "{flag}");
        }
    }

    #[test]
    fn xvfb_env_has_no_egl_vendor() {
        let env = xvfb_env(&config(), Path::new("/run/session"));
        assert!(env.contains(&("__EGL_VENDOR_LIBRARY_DIRS".into(), "/nonexistent".into())));
        assert_eq!(env[..5], base_env(&config(), Path::new("/run/session"))[..]);
    }

    #[test]
    fn chrome_env_is_golden() {
        let c = config();
        let env = chrome_env(&c, Path::new("/run/session"), Path::new("/tmp/.X11-unix"));
        assert_eq!(
            env,
            [
                ("PATH", "/usr/bin:/bin"),
                ("HOME", "/run/session/profile/home"),
                ("LANG", "C.UTF-8"),
                ("TZ", "Europe/Berlin"),
                ("XDG_RUNTIME_DIR", "/run/session/private"),
                ("DISPLAY", ":0"),
                ("XAUTHORITY", "/tmp/.X11-unix/Xauthority"),
                ("PULSE_SERVER", "unix:/run/session/private/pulse/native"),
            ]
            .map(|(k, v)| (k.to_string(), v.to_string()))
        );
        let silent = SessionConfig { audio: false, ..c };
        let env = chrome_env(
            &silent,
            Path::new("/run/session"),
            Path::new("/tmp/.X11-unix"),
        );
        assert!(env.iter().all(|(k, _)| k != "PULSE_SERVER"));
    }

    // ------------------------------------------------------- the X cookie

    #[test]
    fn xauthority_bytes() {
        let cookie = [0xab; 16];
        let bytes = xauthority_entry("host", "0", &cookie);
        let mut want = vec![0x01, 0x00, 0x00, 0x04];
        want.extend_from_slice(b"host");
        want.extend_from_slice(&[0x00, 0x01, b'0', 0x00, 0x12]);
        want.extend_from_slice(b"MIT-MAGIC-COOKIE-1");
        want.extend_from_slice(&[0x00, 0x10]);
        want.extend_from_slice(&cookie);
        assert_eq!(bytes, want);
    }

    #[test]
    fn xauthority_file_is_0640_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(XAUTHORITY_FILE), "old").unwrap();
        let cookie = [7u8; 16];
        write_xauthority(dir.path(), &cookie).unwrap();
        let path = dir.path().join(XAUTHORITY_FILE);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o640);
        let bytes = fs::read(&path).unwrap();
        assert_eq!(bytes, xauthority_entry(&hostname(), "0", &cookie));
        assert!(bytes.ends_with(&cookie));
    }

    #[test]
    fn cookies_differ() {
        assert_ne!(random_cookie().unwrap(), random_cookie().unwrap());
    }

    // ------------------------------------------------------------- framing

    #[test]
    fn framer_splits_messages_across_reads() {
        let mut f = Framer::new(100);
        assert_eq!(f.push(b"{\"a\":1"), Pushed::default());
        let p = f.push(b"}\0{\"b\":2}\0{\"c\"");
        assert_eq!(p.messages, [b"{\"a\":1}".to_vec(), b"{\"b\":2}".to_vec()]);
        assert!(!p.overflowed);
        let p = f.push(b":3}\0");
        assert_eq!(p.messages, [b"{\"c\":3}".to_vec()]);
    }

    #[test]
    fn framer_caps_a_message_and_recovers() {
        let mut f = Framer::new(8);
        let p = f.push(b"123456789");
        assert!(p.overflowed && p.messages.is_empty());
        // the rest of the long message is skipped up to its NUL
        let p = f.push(b"abc\0ok\0");
        assert!(!p.overflowed);
        assert_eq!(p.messages, [b"ok".to_vec()]);
        // exactly at the cap passes
        let p = f.push(b"12345678\0");
        assert_eq!(p.messages, [b"12345678".to_vec()]);
        // an over-long message that ends inside the same read
        let p = f.push(b"123456789\0fine\0");
        assert!(p.overflowed);
        assert_eq!(p.messages, [b"fine".to_vec()]);
    }

    #[test]
    fn framer_caps_at_sixteen_mebibytes() {
        assert_eq!(MESSAGE_CAP, 16 * 1024 * 1024);
        let mut f = Framer::new(MESSAGE_CAP);
        let big = vec![b'x'; MESSAGE_CAP];
        assert!(!f.push(&big).overflowed);
        assert!(f.push(b"x").overflowed);
    }

    #[test]
    fn framer_handles_empty_messages() {
        let mut f = Framer::new(8);
        assert_eq!(f.push(b"\0\0").messages, [Vec::<u8>::new(), Vec::new()]);
    }

    #[test]
    fn outbox_writes_whole_frames_in_order() {
        let mut out = Outbox::default();
        out.push(b"ab");
        out.push(b"c");
        let mut sink = Vec::new();
        // a descriptor that takes two bytes per call, then blocks
        let mut budget = 2;
        let done = out
            .flush(|b| {
                if budget == 0 {
                    return Err(io::ErrorKind::WouldBlock.into());
                }
                budget -= 1;
                let n = b.len().min(2);
                sink.extend_from_slice(&b[..n]);
                Ok(n)
            })
            .unwrap();
        assert!(!done);
        assert_eq!(sink, b"ab\0");
        assert!(!out.is_empty());
        let done = out
            .flush(|b| {
                sink.extend_from_slice(b);
                Ok(b.len())
            })
            .unwrap();
        assert!(done);
        assert_eq!(sink, b"ab\0c\0");
        assert!(out.is_empty());
        assert_eq!(out.queued(), 0);
    }

    #[test]
    fn outbox_drops_unstarted_frames_only() {
        let mut out = Outbox::default();
        out.push(b"first");
        out.push(b"second");
        // write 3 bytes of the first frame
        out.flush(|b| {
            if b.len() > 3 {
                Ok(3)
            } else {
                Err(io::ErrorKind::WouldBlock.into())
            }
        })
        .unwrap();
        out.drop_unstarted();
        let mut sink = Vec::new();
        out.flush(|b| {
            sink.extend_from_slice(b);
            Ok(b.len())
        })
        .unwrap();
        assert_eq!(sink, b"st\0");
        out.push(b"x");
        out.drop_unstarted();
        assert!(out.is_empty());
    }

    // ------------------------------------------------------------ the peer

    #[test]
    fn peer_check_reads_the_uid_at_the_other_end() {
        let (a, b) = UnixStream::pair().unwrap();
        let me = own_uid();
        assert_eq!(peer_uid(&a).unwrap(), me);
        assert!(peer_allowed(&a, me));
        assert!(peer_allowed(&b, me));
        assert!(!peer_allowed(&a, me + 1));
        assert!(!peer_allowed(&a, 0) || me == 0);
    }

    #[test]
    fn relay_serves_only_the_package_uid() {
        let dir = tempfile::tempdir().unwrap();
        // a package uid that is not ours: every client is refused
        let mut relay = Relay::bind(dir.path(), own_uid() + 1).unwrap();
        let path = dir.path().join(CDP_SOCKET);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o660);
        let _refused = UnixStream::connect(&path).unwrap();
        relay.accept();
        assert!(relay.client.is_none());
        drop(relay);
        assert!(!path.exists(), "the socket goes with the relay");

        // our own uid: the client is taken, and a newer one replaces it
        let mut relay = Relay::bind(dir.path(), own_uid()).unwrap();
        let first = UnixStream::connect(&path).unwrap();
        relay.accept();
        assert!(relay.client.is_some());
        let mut second = UnixStream::connect(&path).unwrap();
        relay.accept();
        assert!(relay.client.is_some());
        // the first was dropped: it reads end of file
        let mut first = first;
        first
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert_eq!(first.read(&mut [0u8; 4]).unwrap(), 0);

        // the second talks both ways
        second.write_all(b"{\"id\":1}\0{\"id\"").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        relay.client_readable();
        assert_eq!(relay.to_chrome.queued(), 9);
        relay.chrome_bytes(b"{\"id\":1,\"result\":{}}\0");
        relay.flush_client();
        second
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut got = vec![0u8; 21];
        second.read_exact(&mut got).unwrap();
        assert_eq!(got, b"{\"id\":1,\"result\":{}}\0");
    }

    #[test]
    fn relay_drops_a_client_that_overflows() {
        let dir = tempfile::tempdir().unwrap();
        let mut relay = Relay::bind(dir.path(), own_uid()).unwrap();
        let mut client = UnixStream::connect(dir.path().join(CDP_SOCKET)).unwrap();
        relay.accept();
        relay.from_client = Framer::new(8);
        client.write_all(b"123456789").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        relay.client_readable();
        assert!(relay.client.is_none());
    }

    #[test]
    fn relay_ignores_chrome_without_a_client() {
        let dir = tempfile::tempdir().unwrap();
        let mut relay = Relay::bind(dir.path(), own_uid()).unwrap();
        relay.chrome_bytes(b"{\"method\":\"x\"}\0");
        assert!(relay.to_client.is_empty());
    }

    // -------------------------------------------------------- the sandbox

    const OK_STATUS: &str = "Name:\tchrome\nUmask:\t0027\nState:\tS (sleeping)\nUid:\t1234\t1234\t1234\t1234\nNoNewPrivs:\t1\nSeccomp:\t2\nSeccomp_filters:\t1\n";

    #[test]
    fn status_parsing() {
        let s = parse_status(OK_STATUS);
        assert_eq!(
            s,
            ProcStatus {
                uid: Some(1234),
                seccomp: Some(2),
                seccomp_filters: Some(1),
                no_new_privs: Some(1)
            }
        );
        assert_eq!(parse_status("Name:\tx\n"), ProcStatus::default());
        assert_eq!(
            parse_status("Seccomp:\tnope\nNoNewPrivs:\t\n").seccomp,
            None
        );
    }

    #[test]
    fn cmdline_kinds() {
        let k = |s: &str| proc_kind(s.replace(' ', "\0").as_bytes());
        assert_eq!(
            k("/opt/google/chrome/chrome --kiosk about:blank"),
            ProcKind::Main
        );
        assert_eq!(
            k("chrome --type=zygote --no-zygote-sandbox"),
            ProcKind::Zygote
        );
        assert_eq!(k("chrome --type=renderer --lang=en"), ProcKind::Renderer);
        assert_eq!(k("chrome --type=gpu-process"), ProcKind::Gpu);
        assert_eq!(
            k("chrome --type=utility --service-sandbox-type=service"),
            ProcKind::Utility {
                sandbox_type: Some("service".into())
            }
        );
        assert_eq!(
            k("chrome_crashpad_handler --type=crashpad"),
            ProcKind::Other("crashpad".into())
        );
        // Chrome's children rewrite argv into one string with spaces
        assert_eq!(
            proc_kind(b"/opt/google/chrome/chrome --type=renderer --lang=en-US"),
            ProcKind::Renderer
        );
        // the program name is never read as a flag
        assert_eq!(k("--type=renderer"), ProcKind::Main);
    }

    fn status(seccomp: u32, nnp: u32) -> ProcStatus {
        ProcStatus {
            uid: Some(1234),
            seccomp: Some(seccomp),
            seccomp_filters: None,
            no_new_privs: Some(nnp),
        }
    }

    #[test]
    fn judging() {
        let utility = ProcKind::Utility { sandbox_type: None };
        for kind in [&ProcKind::Renderer, &ProcKind::Gpu, &utility] {
            assert_eq!(
                judge(kind, &status(2, 1), UserNs::Other, None),
                Verdict::Sandboxed
            );
            assert!(matches!(
                judge(kind, &status(0, 1), UserNs::Other, None),
                Verdict::Failed(_)
            ));
            assert!(matches!(
                judge(kind, &status(1, 1), UserNs::Other, None),
                Verdict::Failed(_)
            ));
            assert!(matches!(
                judge(kind, &status(2, 0), UserNs::Other, None),
                Verdict::Failed(_)
            ));
        }
        // only renderers need a namespace of their own
        assert_eq!(
            judge(&ProcKind::Gpu, &status(2, 1), UserNs::Same, None),
            Verdict::Sandboxed
        );
        assert_eq!(
            judge(&utility, &status(2, 1), UserNs::Unknown, None),
            Verdict::Sandboxed
        );
        for ns in [UserNs::Same, UserNs::Unknown] {
            assert!(matches!(
                judge(&ProcKind::Renderer, &status(2, 1), ns, None),
                Verdict::Failed(_)
            ));
        }
        // a renderer needs a filter beyond the program's own
        let with = |n| ProcStatus {
            seccomp_filters: Some(n),
            ..status(2, 1)
        };
        assert_eq!(
            judge(&ProcKind::Renderer, &with(25), UserNs::Other, Some(24)),
            Verdict::Sandboxed
        );
        for n in [24, 1] {
            assert!(matches!(
                judge(&ProcKind::Renderer, &with(n), UserNs::Other, Some(24)),
                Verdict::Failed(_)
            ));
        }
        assert!(matches!(
            judge(&ProcKind::Renderer, &status(2, 1), UserNs::Other, Some(24)),
            Verdict::Failed(_)
        ));
        // other kinds do not need one
        assert_eq!(
            judge(&ProcKind::Gpu, &with(24), UserNs::Same, Some(24)),
            Verdict::Sandboxed
        );
        // a missing line is a miss
        assert!(matches!(
            judge(
                &ProcKind::Renderer,
                &ProcStatus::default(),
                UserNs::Other,
                None
            ),
            Verdict::Failed(_)
        ));
        // not covered
        for kind in [
            ProcKind::Main,
            ProcKind::Zygote,
            ProcKind::Other("x".into()),
        ] {
            assert_eq!(
                judge(&kind, &status(0, 0), UserNs::Same, None),
                Verdict::Skipped
            );
        }
    }

    /// A `/proc/<pid>/stat` line: 52 fields, the name with a space and a
    /// parenthesis in it, `start` the 22nd.
    fn proc_stat(pid: u32, start: u64) -> String {
        let mut fields: Vec<String> = vec!["S".into()];
        fields.extend((4..=21).map(|n| n.to_string()));
        fields.push(start.to_string());
        fields.extend((23..=52).map(|n| n.to_string()));
        format!("{pid} (chrome (sand) box) {}\n", fields.join(" "))
    }

    fn fixture_process(root: &Path, pid: u32, cmdline: &str, status: &str, ns: Option<&str>) {
        let dir = root.join(pid.to_string());
        fs::create_dir_all(dir.join("ns")).unwrap();
        fs::write(dir.join("cmdline"), cmdline.replace(' ', "\0")).unwrap();
        fs::write(dir.join("status"), status).unwrap();
        fs::write(dir.join("stat"), proc_stat(pid, 1000 + u64::from(pid))).unwrap();
        if let Some(ns) = ns {
            symlink(ns, dir.join("ns/user")).unwrap();
        }
    }

    #[test]
    fn scan_reads_a_proc_tree() {
        let root = tempfile::tempdir().unwrap();
        let p = root.path();
        fs::create_dir_all(p.join("self")).unwrap();
        fs::create_dir_all(p.join("sys")).unwrap();
        fixture_process(
            p,
            100,
            "/opt/google/chrome/chrome --kiosk",
            OK_STATUS,
            Some("user:[1]"),
        );
        fixture_process(p, 101, "chrome --type=zygote", OK_STATUS, Some("user:[1]"));
        fixture_process(
            p,
            102,
            "chrome --type=renderer",
            OK_STATUS,
            Some("user:[2]"),
        );
        fixture_process(p, 103, "chrome --type=gpu-process", OK_STATUS, None);
        let other_user = OK_STATUS.replace("Uid:\t1234", "Uid:\t999");
        fixture_process(
            p,
            104,
            "chrome --type=renderer",
            &other_user,
            Some("user:[3]"),
        );
        fs::write(p.join("105"), "not a folder").unwrap();
        let found = scan(p, 1234, Some(OsStr::new("user:[1]")));
        let pids: Vec<u32> = found.iter().map(|f| f.pid).collect();
        assert_eq!(pids, [101, 102, 103]);
        assert_eq!(found[0].start, 1101);
        assert_eq!(found[0].user_ns, UserNs::Same);
        assert_eq!(found[1].user_ns, UserNs::Other);
        assert_eq!(found[1].kind, ProcKind::Renderer);
        assert_eq!(found[2].user_ns, UserNs::Unknown);
        assert_eq!(scan(&p.join("missing"), 1234, None), []);
        // A process whose start time cannot be read is left out.
        fs::remove_file(p.join("102/stat")).unwrap();
        let found = scan(p, 1234, Some(OsStr::new("user:[1]")));
        assert_eq!(found.iter().map(|f| f.pid).collect::<Vec<_>>(), [101, 103]);
    }

    fn found(pid: u32, kind: ProcKind, st: ProcStatus, ns: UserNs) -> Found {
        Found {
            pid,
            start: 1000,
            kind,
            status: st,
            user_ns: ns,
        }
    }

    #[test]
    fn watch_gives_a_new_process_one_scan_of_grace() {
        let mut w = SandboxWatch::default();
        let fresh = found(7, ProcKind::Renderer, status(0, 0), UserNs::Same);
        assert_eq!(w.observe(std::slice::from_ref(&fresh)), Ok(()));
        assert!(!w.verified);
        // still unfiltered a scan later: the miss ends the session
        assert!(w.observe(&[fresh]).is_err());
    }

    #[test]
    fn watch_verifies_and_forgets() {
        let mut w = SandboxWatch::default();
        let good = found(7, ProcKind::Renderer, status(2, 1), UserNs::Other);
        w.observe(std::slice::from_ref(&good)).unwrap();
        assert!(!w.verified);
        w.observe(std::slice::from_ref(&good)).unwrap();
        assert!(w.verified);
        // a process that ended before its second scan is never judged
        let mut w = SandboxWatch::default();
        let flash = found(8, ProcKind::Renderer, status(0, 0), UserNs::Same);
        w.observe(&[flash]).unwrap();
        w.observe(&[]).unwrap();
        assert!(!w.verified);
        // a GPU process alone never verifies, in a namespace of its own or not
        let gpu = found(8, ProcKind::Gpu, status(2, 1), UserNs::Other);
        w.observe(std::slice::from_ref(&gpu)).unwrap();
        w.observe(&[gpu]).unwrap();
        assert!(!w.verified);
        let renderer = found(9, ProcKind::Renderer, status(2, 1), UserNs::Other);
        w.observe(std::slice::from_ref(&renderer)).unwrap();
        w.observe(&[renderer]).unwrap();
        assert!(w.verified);
        // skipped kinds never verify
        let mut w = SandboxWatch::default();
        let zygote = found(9, ProcKind::Zygote, status(0, 0), UserNs::Same);
        w.observe(std::slice::from_ref(&zygote)).unwrap();
        w.observe(&[zygote]).unwrap();
        assert!(!w.verified);
    }

    #[test]
    fn only_a_renderer_with_its_own_filters_and_namespace_verifies() {
        let with_filters = |n: u32| ProcStatus {
            seccomp_filters: Some(n),
            ..status(2, 1)
        };
        let twice = |w: &mut SandboxWatch, f: &Found| {
            w.observe(std::slice::from_ref(f))?;
            w.observe(std::slice::from_ref(f))
        };
        // The kernel counts: the program has 3 filters.
        let mut w = SandboxWatch {
            own_filters: Some(3),
            ..SandboxWatch::default()
        };
        // GPU process with more filters: judged fine, still no proof.
        let gpu = found(1, ProcKind::Gpu, with_filters(5), UserNs::Other);
        twice(&mut w, &gpu).unwrap();
        assert!(!w.verified);
        // A renderer with the program's own count only: refused.
        let plain = found(2, ProcKind::Renderer, with_filters(3), UserNs::Other);
        assert!(twice(&mut w, &plain).is_err());
        assert!(!w.verified);
        // One in the program's namespace: refused.
        let mut w = SandboxWatch {
            own_filters: Some(3),
            ..SandboxWatch::default()
        };
        let same = found(3, ProcKind::Renderer, with_filters(4), UserNs::Same);
        assert!(twice(&mut w, &same).is_err());
        assert!(!w.verified);
        // One with a namespace of its own and a filter more: the proof.
        let mut w = SandboxWatch {
            own_filters: Some(3),
            ..SandboxWatch::default()
        };
        let good = found(4, ProcKind::Renderer, with_filters(4), UserNs::Other);
        twice(&mut w, &good).unwrap();
        assert!(w.verified);
        // No count on this kernel: the namespace and seccomp decide.
        let mut w = SandboxWatch::default();
        let good = found(5, ProcKind::Renderer, status(2, 1), UserNs::Other);
        twice(&mut w, &good).unwrap();
        assert!(w.verified);
    }

    #[test]
    fn processes_are_named_by_pid_and_start_time() {
        let mut w = SandboxWatch::default();
        let good = found(7, ProcKind::Renderer, status(2, 1), UserNs::Other);
        w.observe(std::slice::from_ref(&good)).unwrap();
        w.observe(std::slice::from_ref(&good)).unwrap();
        // The pid comes back for another process (a later start time) with
        // no filter: it is a new process, seen once, then judged and refused.
        let reused = Found {
            start: 2000,
            ..found(7, ProcKind::Renderer, status(0, 0), UserNs::Same)
        };
        assert_eq!(w.observe(std::slice::from_ref(&reused)), Ok(()));
        assert!(w.observe(&[reused]).is_err());
        // The same pid with the same start time stays judged.
        let mut w = SandboxWatch::default();
        w.observe(std::slice::from_ref(&good)).unwrap();
        w.observe(std::slice::from_ref(&good)).unwrap();
        w.observe(&[good]).unwrap();
    }

    #[test]
    fn the_start_time_is_the_22nd_field_after_the_name() {
        assert_eq!(parse_start_time(&proc_stat(77, 123_456)), Some(123_456));
        // A name with spaces and parentheses cannot move the count (the
        // fixture's is `chrome (sand) box`).
        assert!(proc_stat(1, 9).contains("(chrome (sand) box)"));
        for bad in [
            "",
            "1 (x",
            "1 (x) S 1 2",
            "1 (x) S a b c d e f g h i j k l m n o p q r s",
        ] {
            assert_eq!(parse_start_time(bad), None, "{bad:?}");
        }
    }

    // ----------------------------------------------------------- X11 bytes

    #[test]
    fn x_setup_request_bytes() {
        let req = x_setup_request(&[9; 16]);
        assert_eq!(&req[..2], b"l\0");
        assert_eq!(&req[2..6], [11, 0, 0, 0]);
        assert_eq!(&req[6..8], [18, 0]);
        assert_eq!(&req[8..10], [16, 0]);
        assert_eq!(&req[12..30], b"MIT-MAGIC-COOKIE-1");
        assert_eq!(&req[30..32], [0, 0]);
        assert_eq!(&req[32..], [9; 16]);
        assert_eq!(req.len() % 4, 0);
    }

    #[test]
    fn x_root_from_the_setup_reply() {
        // 8-byte header, 32 fixed bytes (vendor length at 24, screens at 28,
        // formats at 29), then the vendor padded to 4, the formats (8 each)
        // and the first screen, which starts with the root window.
        let mut r = vec![1u8, 0, 11, 0, 0, 0, 0, 0];
        r.extend_from_slice(&[0u8; 16]);
        r.extend_from_slice(&6u16.to_le_bytes());
        r.extend_from_slice(&[0u8; 2]);
        r.extend_from_slice(&[1, 2]);
        r.extend_from_slice(&[0u8; 10]);
        assert_eq!(r.len(), 40);
        r.extend_from_slice(b"vendor\0\0");
        r.extend_from_slice(&[0u8; 16]);
        r.extend_from_slice(&0x1a2b3c4du32.to_le_bytes());
        assert_eq!(x_root_window(&r), Some(0x1a2b3c4d));
        r[0] = 0;
        assert_eq!(x_root_window(&r), None);
        assert_eq!(x_root_window(&[1, 0, 0]), None);
    }

    #[test]
    fn x_requests_are_exact() {
        assert_eq!(x_query_tree(0x10), [15, 0, 2, 0, 0x10, 0, 0, 0]);
        assert_eq!(x_get_attributes(0x10), [3, 0, 2, 0, 0x10, 0, 0, 0]);
        assert_eq!(x_get_geometry(0x10), [14, 0, 2, 0, 0x10, 0, 0, 0]);
        assert_eq!(x_get_input_focus(), [43, 0, 1, 0]);
        assert_eq!(
            x_set_input_focus(0x20),
            [42, 2, 3, 0, 0x20, 0, 0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn x_replies_are_read_at_their_offsets() {
        let mut tree = vec![0u8; 32];
        tree[0] = 1;
        tree[16..18].copy_from_slice(&2u16.to_le_bytes());
        tree.extend_from_slice(&5u32.to_le_bytes());
        tree.extend_from_slice(&6u32.to_le_bytes());
        assert_eq!(x_children(&tree), [5, 6]);
        assert_eq!(x_children(&[1, 0]), Vec::<u32>::new());

        let mut attrs = vec![0u8; 44];
        attrs[26] = 2;
        assert!(x_viewable(&attrs));
        attrs[26] = 1;
        assert!(!x_viewable(&attrs));

        let mut geometry = vec![0u8; 32];
        geometry[16..18].copy_from_slice(&1280u16.to_le_bytes());
        geometry[18..20].copy_from_slice(&720u16.to_le_bytes());
        assert_eq!(x_area(&geometry), Some(1280 * 720));

        let mut focus = vec![0u8; 32];
        focus[8..12].copy_from_slice(&0x400001u32.to_le_bytes());
        assert_eq!(x_focus(&focus), Some(0x400001));
    }

    /// A fake X server: one window, 1280x720, viewable, and an unmapped one.
    fn fake_x_server(dir: &Path, expect_focus: u32) -> std::thread::JoinHandle<Vec<u8>> {
        let listener = UnixListener::bind(dir.join("X0")).unwrap();
        std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut setup = [0u8; 48];
            s.read_exact(&mut setup).unwrap();
            let mut r = vec![1u8, 0, 11, 0, 0, 0, 0, 0];
            r.extend_from_slice(&[0u8; 16]);
            r.extend_from_slice(&0u16.to_le_bytes());
            r.extend_from_slice(&[0u8; 2]);
            r.extend_from_slice(&[1, 0]);
            r.extend_from_slice(&[0u8; 10]);
            r.extend_from_slice(&0x500u32.to_le_bytes());
            r.extend_from_slice(&[0u8; 36]);
            let words = ((r.len() - 8) / 4) as u16;
            r[6..8].copy_from_slice(&words.to_le_bytes());
            s.write_all(&r).unwrap();
            let mut last = Vec::new();
            loop {
                let mut head = [0u8; 4];
                if s.read_exact(&mut head).is_err() {
                    return last;
                }
                let len = u16::from_le_bytes([head[2], head[3]]) as usize * 4;
                let mut rest = vec![0u8; len - 4];
                s.read_exact(&mut rest).unwrap();
                let window = rest
                    .get(..4)
                    .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
                    .unwrap_or(0);
                let mut reply = vec![0u8; 32];
                reply[0] = 1;
                match head[0] {
                    15 => {
                        reply[16..18].copy_from_slice(&2u16.to_le_bytes());
                        reply[4..8].copy_from_slice(&2u32.to_le_bytes());
                        reply.extend_from_slice(&0x600u32.to_le_bytes());
                        reply.extend_from_slice(&expect_focus.to_le_bytes());
                    }
                    3 => {
                        reply.resize(44, 0);
                        reply[4..8].copy_from_slice(&3u32.to_le_bytes());
                        reply[26] = if window == expect_focus { 2 } else { 0 };
                    }
                    14 => {
                        reply[16..18].copy_from_slice(&1280u16.to_le_bytes());
                        reply[18..20].copy_from_slice(&720u16.to_le_bytes());
                    }
                    43 => reply[8..12].copy_from_slice(&1u32.to_le_bytes()),
                    42 => {
                        last = [head.as_slice(), rest.as_slice()].concat();
                        continue;
                    }
                    _ => continue,
                }
                s.write_all(&reply).unwrap();
            }
        })
    }

    #[test]
    fn x_client_focuses_the_largest_viewable_window() {
        let dir = tempfile::tempdir().unwrap();
        let server = fake_x_server(dir.path(), 0x601);
        let mut x = XClient::connect(dir.path(), &[1; 16]).unwrap();
        assert!(x.focus_top().unwrap());
        drop(x);
        assert_eq!(server.join().unwrap(), x_set_input_focus(0x601));
    }

    // ------------------------------------------------------------- the rest

    #[test]
    fn uplink_means_a_default_route_on_tap0() {
        let head = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\n";
        let up = format!("{head}tap0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\n");
        assert!(has_uplink(&up));
        let no_default = format!("{head}tap0\t0001A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\n");
        assert!(!has_uplink(&no_default));
        let other = format!("{head}eth0\t00000000\t0101A8C0\t0003\t0\t0\t100\t00000000\n");
        assert!(!has_uplink(&other));
        let down = format!("{head}tap0\t00000000\t0101A8C0\t0002\t0\t0\t100\t00000000\n");
        assert!(!has_uplink(&down));
        assert!(!has_uplink(head));
        assert!(!has_uplink(""));
    }

    #[test]
    fn end_reasons_are_letters_and_dashes() {
        let errors = [
            BrowserError::Config("x".into()),
            BrowserError::Profile(ProfileError::Mode),
            BrowserError::Display("Xvfb"),
            BrowserError::Uplink,
            BrowserError::Sandbox("x".into()),
            BrowserError::Crashed("Chrome"),
            BrowserError::Io {
                what: "x",
                source: io::ErrorKind::Other.into(),
            },
        ];
        for e in &errors {
            let r = e.end_reason();
            assert!(r.len() <= 32 && r.bytes().all(|b| b.is_ascii_lowercase() || b == b'-'));
        }
        assert_eq!(errors[3].end_reason(), "uplink");
        assert_eq!(errors[4].end_reason(), "sandbox");
        assert_eq!(errors[4].exit_code(), 78);
        assert_eq!(errors[2].end_reason(), "display");
        assert_eq!(errors[5].end_reason(), "crashed");
    }

    #[test]
    fn own_status_reads_a_status_file() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir(root.path().join("self")).unwrap();
        assert_eq!(own_status(root.path()), ProcStatus::default());
        fs::write(root.path().join("self/status"), OK_STATUS).unwrap();
        assert_eq!(own_status(root.path()).seccomp_filters, Some(1));
    }

    #[test]
    fn end_reason_file() {
        let dir = tempfile::tempdir().unwrap();
        write_end_reason(dir.path(), "sandbox").unwrap();
        let path = dir.path().join(END_REASON_FILE);
        assert_eq!(fs::read_to_string(&path).unwrap(), "sandbox\n");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o7777, 0o600);
        // a link planted there is not followed
        fs::remove_file(&path).unwrap();
        symlink(dir.path().join("elsewhere"), &path).unwrap();
        assert!(write_end_reason(dir.path(), "sandbox").is_err());
        assert!(!dir.path().join("elsewhere").exists());
    }

    #[test]
    fn program_logs_hold_no_url() {
        // every error text built here names a thing, never page content
        let e = BrowserError::Sandbox("a process has no seccomp filter".into());
        assert!(!e.to_string().contains("://"));
    }
}
