//! App package servers as system users of their own (`docs/PACKAGE-USERS.md`).
//!
//! The root helper serves [`AppAction`]: `prepare` creates or adopts the app's
//! user and moves its folders to it, `start` runs the server in the transient
//! unit `rast-app-<id>.service`, `stop`, `status` and `open-socket` follow.
//!
//! The requests are hostile input. Every field was checked when the request
//! was read ([`AppId`] and the other checked strings); paths are built here
//! from the helper's own settings and those values only, no shell runs, and
//! nothing from a request reaches a unit property without a charset check.
//! Secrets (the app's token and OAuth clients) go to files only root reads
//! and never to a unit property, an argument list or a log line.

use std::{
    ffi::{CString, OsStr, OsString},
    fs, io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{
    helper::{clean_output, passwd_by_name, Refusal},
    AppAction, AppEnv, AppId, Executable, HostApi, PackageId, RustLog, Token, VersionText,
    DEFAULT_PEER_USER,
};

/// Programs the helper runs, by absolute path.
pub const USERADD: &str = "/usr/sbin/useradd";
pub const NOLOGIN: &str = "/usr/sbin/nologin";
pub const SYSTEMD_RUN: &str = crate::hardware::video::SYSTEMD_RUN;
pub const SYSTEMCTL: &str = "/usr/bin/systemctl";
pub const JOURNALCTL: &str = "/usr/bin/journalctl";
/// The helper's files for systemd: one folder per app with `env` and `token`.
pub const RUN_DIR: &str = "/run/rast-apps";
/// The unit app units are bound to unless `RAST_TERMINAL_PEER_UNIT` says
/// otherwise.
pub const DEFAULT_PEER_UNIT: &str = "rast.service";
/// System users are below this uid.
const SYSTEM_UID_MAX: u32 = 1000;
/// `systemd-run` and the stop of a unit get this long.
const START_WAIT: Duration = Duration::from_secs(30);
const STOP_WAIT: Duration = Duration::from_secs(45);
const QUERY_WAIT: Duration = Duration::from_secs(10);
/// A `prepare` answer lists at most this many skipped files.
const MAX_SKIPPED: usize = 100;
/// Deepest folder the owner walk enters.
const MAX_DEPTH: usize = 128;
/// Most output kept of a program the helper runs.
const OUTPUT_CAP: usize = 256 * 1024;
/// Longest line of a unit's journal in a `status` answer.
const LINE_CAP: usize = 240;

// ------------------------------------------------------------------ users

/// `rast-app-<id>` when it fits 31 characters (ids up to 22 characters),
/// otherwise `rast-app-<first 15 of the id>-<first 6 hex of SHA-256(id)>`.
pub fn user_name(app: &str) -> String {
    if app.len() <= 22 {
        return format!("rast-app-{app}");
    }
    let digest = Sha256::digest(app.as_bytes());
    format!("rast-app-{}-{}", &app[..15], &hex::encode(digest)[..6])
}

/// The argument list that creates the app's user: fixed, by absolute path.
pub fn useradd_argv(app: &str, name: &str, data_dir: &Path) -> Vec<String> {
    useradd_system_argv(name, data_dir, &format!("RAST app {app}"))
}

/// The same fixed list for any RAST system user: own group, no created home,
/// `nologin`, the marker `comment` that adoption checks.
pub fn useradd_system_argv(name: &str, home: &Path, comment: &str) -> Vec<String> {
    vec![
        USERADD.into(),
        "--system".into(),
        "--user-group".into(),
        "--no-create-home".into(),
        "--home-dir".into(),
        home.display().to_string(),
        "--shell".into(),
        NOLOGIN.into(),
        "--comment".into(),
        comment.into(),
        name.into(),
    ]
}

/// An account as the helper reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub comment: String,
    pub shell: String,
    /// The primary group's name.
    pub group: Option<String>,
    /// Every group the user belongs to (its primary group included).
    pub groups: Vec<u32>,
}

/// What an existing user must be like to be taken over.
#[derive(Debug, Clone, Copy)]
pub struct Rules {
    /// The uid is below this (system users; 1000).
    pub uid_max: u32,
    /// The uid is not this one (RAST's own).
    pub not_uid: u32,
}

/// An existing user is adopted only when it is what the helper would have
/// made: the marker comment, exactly the `nologin` shell, a primary group of
/// its own name and no other group, and a system uid that is neither 0 nor
/// RAST's.
pub fn adoptable(account: &Account, app: &str, rules: Rules) -> Result<(), String> {
    adoptable_marked(account, &format!("RAST app {app}"), rules)
}

/// [`adoptable`] for a user with this exact marker comment.
pub fn adoptable_marked(account: &Account, comment: &str, rules: Rules) -> Result<(), String> {
    if account.comment != comment {
        return Err("it is not marked as this RAST user".into());
    }
    if account.shell != NOLOGIN && account.shell != "/sbin/nologin" {
        return Err("it has a login shell".into());
    }
    if account.group.as_deref() != Some(account.name.as_str()) {
        return Err("its primary group is not its own".into());
    }
    if account.groups != [account.gid] {
        return Err("it belongs to other groups".into());
    }
    if account.uid == 0 || account.gid == 0 || account.uid >= rules.uid_max {
        return Err("it is not a system user".into());
    }
    if account.uid == rules.not_uid {
        return Err("it has RAST's own uid".into());
    }
    Ok(())
}

// ------------------------------------------------------------------- host

/// What a program the helper ran printed and how it ended.
#[derive(Debug, Clone, Default)]
pub struct ExecOutput {
    /// `None` when it was stopped (timed out) or could not start.
    pub status: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl ExecOutput {
    pub(crate) fn ok(&self) -> bool {
        self.status == Some(0)
    }
    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.stdout).into_owned()
    }
    /// The first line of what it complained about, for a refusal.
    pub(crate) fn complaint(&self) -> String {
        let text = clean_output(&self.stderr);
        let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        let line: String = line.chars().take(LINE_CAP).collect();
        if line.is_empty() {
            match self.status {
                Some(code) => format!("exit status {code}"),
                None => "it did not finish".into(),
            }
        } else {
            line
        }
    }
}

/// The helper's window on the machine: accounts and programs. Tests use a
/// stand-in.
pub trait Host: Send + Sync {
    fn account(&self, name: &str) -> Option<Account>;
    /// Run `argv` (absolute program path, no shell, empty environment) and
    /// stop it after `wait`.
    fn exec(&self, argv: &[String], wait: Duration) -> ExecOutput;
}

/// This machine.
pub struct SystemHost;

impl Host for SystemHost {
    fn account(&self, name: &str) -> Option<Account> {
        let name = CString::new(name).ok()?;
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut buffer = vec![0 as libc::c_char; 16 * 1024];
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: valid pointers to an entry, a buffer of the given size and a result slot.
        let rc = unsafe {
            libc::getpwnam_r(
                name.as_ptr(),
                &mut entry,
                buffer.as_mut_ptr(),
                buffer.len(),
                &mut result,
            )
        };
        if rc != 0 || result.is_null() {
            return None;
        }
        let text = |ptr: *const libc::c_char| {
            if ptr.is_null() {
                String::new()
            } else {
                // SAFETY: getpwnam_r filled these with NUL terminated strings in `buffer`.
                unsafe { std::ffi::CStr::from_ptr(ptr) }
                    .to_string_lossy()
                    .into_owned()
            }
        };
        Some(Account {
            name: text(entry.pw_name),
            uid: entry.pw_uid,
            gid: entry.pw_gid,
            comment: text(entry.pw_gecos),
            shell: text(entry.pw_shell),
            group: group_name(entry.pw_gid),
            groups: group_list(&name, entry.pw_gid),
        })
    }

    fn exec(&self, argv: &[String], wait: Duration) -> ExecOutput {
        let Some((program, args)) = argv.split_first() else {
            return ExecOutput::default();
        };
        let spawned = Command::new(program)
            .args(args)
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let Ok(mut child) = spawned else {
            return ExecOutput::default();
        };
        let drain = |stream: Option<Box<dyn io::Read + Send>>| {
            std::thread::spawn(move || {
                let mut kept = Vec::new();
                if let Some(mut stream) = stream {
                    let mut buf = [0u8; 8192];
                    while let Ok(n) = stream.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        let room = OUTPUT_CAP.saturating_sub(kept.len());
                        kept.extend_from_slice(&buf[..n.min(room)]);
                    }
                }
                kept
            })
        };
        let out = drain(
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn io::Read + Send>),
        );
        let err = drain(
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn io::Read + Send>),
        );
        let began = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code(),
                Ok(None) if began.elapsed() >= wait => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break None,
            }
        };
        ExecOutput {
            status,
            stdout: out.join().unwrap_or_default(),
            stderr: err.join().unwrap_or_default(),
        }
    }
}

/// Every group of the user, its primary group included (`getgrouplist`).
/// Unreadable: an empty list, which no rule accepts.
fn group_list(user: &std::ffi::CStr, gid: u32) -> Vec<u32> {
    let mut count: libc::c_int = 32;
    for _ in 0..4 {
        let mut groups = vec![0 as libc::gid_t; usize::try_from(count).unwrap_or(32)];
        // SAFETY: a NUL terminated name and a buffer of `count` group ids.
        let rc = unsafe { libc::getgrouplist(user.as_ptr(), gid, groups.as_mut_ptr(), &mut count) };
        if rc >= 0 {
            groups.truncate(usize::try_from(count).unwrap_or(0));
            groups.sort_unstable();
            groups.dedup();
            return groups;
        }
        // Too small: `count` is the number needed.
    }
    Vec::new()
}

fn group_name(gid: u32) -> Option<String> {
    let mut entry: libc::group = unsafe { std::mem::zeroed() };
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    let mut result: *mut libc::group = std::ptr::null_mut();
    // SAFETY: valid pointers to an entry, a buffer of the given size and a result slot.
    let rc = unsafe {
        libc::getgrgid_r(
            gid,
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut result,
        )
    };
    if rc != 0 || result.is_null() || entry.gr_name.is_null() {
        return None;
    }
    // SAFETY: getgrgid_r filled the name with a NUL terminated string in `buffer`.
    Some(
        unsafe { std::ffi::CStr::from_ptr(entry.gr_name) }
            .to_string_lossy()
            .into_owned(),
    )
}

// ------------------------------------------------------------- descriptors

/// File system calls by descriptor, so a folder the package could write to
/// (it ran as RAST's own user until now) cannot redirect them with a link.
pub(crate) mod sys {
    use super::*;

    pub const BENEATH: u64 = 0x08;
    pub const NO_SYMLINKS: u64 = 0x04;
    pub const NO_MAGICLINKS: u64 = 0x02;
    pub const NO_XDEV: u64 = 0x01;
    /// Everything below `dir`, no link followed, no mount crossed.
    pub const STRICT: u64 = BENEATH | NO_SYMLINKS | NO_MAGICLINKS | NO_XDEV;
    /// Like [`STRICT`] for the final component only, a link opened itself.
    pub const LINK_OK: u64 = BENEATH | NO_MAGICLINKS | NO_XDEV;
    pub const DIR_FLAGS: i32 = libc::O_RDONLY | libc::O_DIRECTORY;

    /// `struct open_how` of `openat2(2)`.
    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }

    fn cstring(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
    }

    pub fn open_dir(path: &Path) -> io::Result<OwnedFd> {
        let path = cstring(path.as_os_str())?;
        // SAFETY: a valid NUL terminated path.
        let fd = unsafe {
            libc::open(
                path.as_ptr(),
                DIR_FLAGS | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new descriptor nobody else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    pub fn openat2(dir: RawFd, path: &OsStr, flags: i32, resolve: u64) -> io::Result<OwnedFd> {
        let path = cstring(path)?;
        let how = OpenHow {
            flags: (flags | libc::O_CLOEXEC) as u64,
            mode: 0,
            resolve,
        };
        loop {
            // SAFETY: openat2 reads the path and the how struct of the given size.
            let fd = unsafe {
                libc::syscall(
                    libc::SYS_openat2,
                    dir,
                    path.as_ptr(),
                    &how as *const OpenHow,
                    std::mem::size_of::<OpenHow>(),
                )
            };
            if fd >= 0 {
                // SAFETY: a new descriptor nobody else owns.
                return Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) });
            }
            let error = io::Error::last_os_error();
            if error.kind() != io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
    }

    /// A folder below `dir`, no link on the way.
    pub fn open_below(dir: RawFd, path: &str) -> io::Result<OwnedFd> {
        openat2(
            dir,
            OsStr::new(path),
            DIR_FLAGS,
            BENEATH | NO_SYMLINKS | NO_MAGICLINKS,
        )
    }

    pub fn fstat(fd: RawFd) -> io::Result<libc::stat> {
        // SAFETY: a zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: fstat fills the struct.
        if unsafe { libc::fstat(fd, &mut st) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(st)
    }

    pub fn fstatat_nofollow(dir: RawFd, name: &OsStr) -> io::Result<libc::stat> {
        let name = cstring(name)?;
        // SAFETY: a zeroed stat is a valid out-parameter.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: fstatat fills the struct from a NUL terminated name.
        if unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(st)
    }

    /// Make the folder `name` in `dir` (0700) unless it is there; whether
    /// it was made.
    pub fn mkdirat(dir: RawFd, name: &OsStr) -> io::Result<bool> {
        let name = cstring(name)?;
        // SAFETY: a NUL terminated name.
        if unsafe { libc::mkdirat(dir, name.as_ptr(), 0o700) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::EEXIST) {
            Ok(false)
        } else {
            Err(error)
        }
    }

    pub fn fchown(fd: RawFd, uid: u32, gid: u32) -> io::Result<()> {
        // SAFETY: plain fchown on a descriptor we own.
        if unsafe { libc::fchown(fd, uid, gid) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The owner of what an `O_PATH` descriptor leads to (a link itself, a
    /// socket, a FIFO), which `fchown` does not take.
    pub fn fchown_path(fd: RawFd, uid: u32, gid: u32) -> io::Result<()> {
        // SAFETY: an empty path with AT_EMPTY_PATH works on the descriptor.
        if unsafe { libc::fchownat(fd, c"".as_ptr(), uid, gid, libc::AT_EMPTY_PATH) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn fchmod(fd: RawFd, mode: u32) -> io::Result<()> {
        // SAFETY: plain fchmod on a descriptor we own.
        if unsafe { libc::fchmod(fd, mode as libc::mode_t) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn unlinkat(dir: RawFd, name: &OsStr, flags: i32) -> io::Result<()> {
        let name = cstring(name)?;
        // SAFETY: a NUL terminated name below a descriptor.
        if unsafe { libc::unlinkat(dir, name.as_ptr(), flags) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// A new file `name` in `dir`, mode 0400, never following a link.
    pub fn create_secret(dir: RawFd, name: &OsStr, content: &[u8]) -> io::Result<()> {
        create_file(dir, name, content, 0o400)
    }

    /// A new file `name` in `dir` with exactly `mode`, never following a
    /// link and never replacing a file.
    pub fn create_file(dir: RawFd, name: &OsStr, content: &[u8], mode: u32) -> io::Result<()> {
        create_file_with(dir, name, content, mode, false)
    }

    /// [`create_file`] that also flushes the file to disk (`fsync`) before it
    /// returns: for a file that is renamed over another one.
    pub fn create_file_synced(
        dir: RawFd,
        name: &OsStr,
        content: &[u8],
        mode: u32,
    ) -> io::Result<()> {
        create_file_with(dir, name, content, mode, true)
    }

    fn create_file_with(
        dir: RawFd,
        name: &OsStr,
        content: &[u8],
        mode: u32,
        sync: bool,
    ) -> io::Result<()> {
        let c = cstring(name)?;
        // SAFETY: a NUL terminated name below a descriptor.
        let fd = unsafe {
            libc::openat(
                dir,
                c.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                mode as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new descriptor nobody else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        fchmod(fd.as_raw_fd(), mode)?;
        let mut file = fs::File::from(fd);
        io::Write::write_all(&mut file, content)?;
        if sync {
            file.sync_all()?;
        }
        Ok(())
    }

    /// `renameat`: `from` below `from_dir` takes the place of `to` below
    /// `to_dir`, atomically.
    pub fn renameat(from_dir: RawFd, from: &OsStr, to_dir: RawFd, to: &OsStr) -> io::Result<()> {
        let (from, to) = (cstring(from)?, cstring(to)?);
        // SAFETY: NUL terminated names below descriptors.
        if unsafe { libc::renameat(from_dir, from.as_ptr(), to_dir, to.as_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn fsync(fd: RawFd) -> io::Result<()> {
        // SAFETY: plain fsync on a descriptor we own.
        if unsafe { libc::fsync(fd) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Sets the extended attribute `name` of the file `fd` is open on.
    pub fn fsetxattr(fd: RawFd, name: &str, value: &[u8]) -> io::Result<()> {
        let name = std::ffi::CString::new(name).map_err(|_| io::ErrorKind::InvalidInput)?;
        // SAFETY: a NUL terminated name and a value of the length given.
        let done =
            unsafe { libc::fsetxattr(fd, name.as_ptr(), value.as_ptr().cast(), value.len(), 0) };
        if done < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// The extended attribute `name` of the file `fd` is open on, at most
    /// `cap` bytes; `None` when it is not set.
    pub fn fgetxattr(fd: RawFd, name: &str, cap: usize) -> io::Result<Option<Vec<u8>>> {
        let name = std::ffi::CString::new(name).map_err(|_| io::ErrorKind::InvalidInput)?;
        let mut buf = vec![0u8; cap];
        // SAFETY: a NUL terminated name and a buffer of the length given.
        let got = unsafe { libc::fgetxattr(fd, name.as_ptr(), buf.as_mut_ptr().cast(), cap) };
        if got < 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(libc::ENODATA) {
                Ok(None)
            } else {
                Err(error)
            };
        }
        buf.truncate(got as usize);
        Ok(Some(buf))
    }

    pub fn is(st: &libc::stat, kind: libc::mode_t) -> bool {
        st.st_mode & libc::S_IFMT == kind
    }

    /// At most `cap` of the entries' names of the folder `fd` is open on,
    /// and whether there are more. Nothing is read past the cap, so a folder
    /// of millions of entries costs no more memory than `cap` names.
    pub fn names_capped(fd: RawFd, cap: usize) -> io::Result<(Vec<OsString>, bool)> {
        let mut names = Vec::new();
        for entry in fs::read_dir(format!("/proc/self/fd/{fd}"))? {
            if names.len() >= cap {
                return Ok((names, true));
            }
            names.push(entry?.file_name());
        }
        Ok((names, false))
    }

    /// The entries' names of the folder `fd` is open on, all of them. The
    /// package-ownership walk needs every name (a missed one would stay
    /// another user's), so it keeps this; the browser sessions' walks use
    /// [`names_capped`].
    pub fn names(fd: RawFd) -> io::Result<Vec<OsString>> {
        let mut names = Vec::new();
        for entry in fs::read_dir(format!("/proc/self/fd/{fd}"))? {
            names.push(entry?.file_name());
        }
        Ok(names)
    }
}

pub(crate) fn io_failed(what: &str, error: io::Error) -> Refusal {
    // `EXDEV`, `ELOOP` and `ENOTDIR` below the data folder mean something
    // swapped a folder for a link or another mount.
    let unsafe_tree = matches!(
        error.raw_os_error(),
        Some(libc::ELOOP | libc::EXDEV | libc::ENOTDIR)
    );
    let code = if unsafe_tree {
        "unsafe"
    } else if error.kind() == io::ErrorKind::NotFound {
        "not_found"
    } else {
        "failed"
    };
    Refusal::new(code, format!("cannot {what}: {error}"))
}

/// The program inside its version folder, by what the helper finds on
/// disk: the real path stays in the version folder and every folder up to
/// the data folder and the program itself belong to RAST (or root) and
/// are closed to everyone else's writes. Returns the version folder and
/// the program, both with links resolved.
pub(crate) fn resolve_program(
    data_dir: &Path,
    rast_uid: u32,
    package: &PackageId,
    version: &VersionText,
    executable: &Executable,
) -> Result<(PathBuf, PathBuf), Refusal> {
    let unsafe_exe =
        |why: &str| Refusal::new("unsafe", format!("the program is not safe to run: {why}"));
    let version_dir = data_dir
        .join("packages")
        .join("runtimes")
        .join(package.as_str())
        .join(version.as_str());
    let missing =
        |what: &str, error: io::Error| Refusal::new("not_installed", format!("{what}: {error}"));
    let data = fs::canonicalize(data_dir).map_err(|e| missing("the data folder", e))?;
    let folder = fs::canonicalize(&version_dir)
        .map_err(|e| missing("this package version is not installed", e))?;
    if !folder.starts_with(&data) {
        return Err(unsafe_exe("the version folder leaves the data folder"));
    }
    let exe = fs::canonicalize(folder.join(executable.as_str()))
        .map_err(|e| missing("the program", e))?;
    if !exe.starts_with(&folder) || exe == folder {
        return Err(unsafe_exe("it resolves outside its version folder"));
    }
    if !safe_path(&exe) || !safe_path(&folder) {
        return Err(unsafe_exe("its path has unusual characters"));
    }
    let meta = fs::metadata(&exe).map_err(|e| missing("the program", e))?;
    if !meta.is_file() {
        return Err(unsafe_exe("it is not a regular file"));
    }
    if meta.mode() & 0o001 == 0 {
        return Err(unsafe_exe("others cannot run it"));
    }
    let owned_by_rast = |uid: u32| uid == rast_uid || uid == 0;
    if !owned_by_rast(meta.uid()) || meta.mode() & 0o022 != 0 {
        return Err(unsafe_exe(
            "it must belong to RAST or root, closed to others' writes",
        ));
    }
    for dir in exe.ancestors().skip(1) {
        let meta = fs::metadata(dir).map_err(|e| missing("a folder", e))?;
        if !owned_by_rast(meta.uid()) || meta.mode() & 0o022 != 0 {
            return Err(unsafe_exe(
                "a folder on its way belongs to someone else or is open to writes",
            ));
        }
        if dir == data {
            break;
        }
    }
    Ok((folder, exe))
}

/// A folder below `parent` with this owner and mode, made when missing;
/// whether it was made. Never follows a link: the folder is opened with
/// `openat2` and its owner and mode are set by descriptor.
pub(crate) fn ensure_folder(
    parent: &OwnedFd,
    name: &str,
    uid: u32,
    gid: u32,
    mode: u32,
) -> Result<(OwnedFd, bool), Refusal> {
    let what = format!("prepare {name}");
    let made =
        sys::mkdirat(parent.as_raw_fd(), OsStr::new(name)).map_err(|e| io_failed(&what, e))?;
    let fd = sys::open_below(parent.as_raw_fd(), name).map_err(|e| io_failed(&what, e))?;
    let st = sys::fstat(fd.as_raw_fd()).map_err(|e| io_failed(&what, e))?;
    if st.st_uid != uid || st.st_gid != gid {
        sys::fchown(fd.as_raw_fd(), uid, gid).map_err(|e| io_failed(&what, e))?;
    }
    // After the owner: a new owner can drop the setgid bit.
    let st = sys::fstat(fd.as_raw_fd()).map_err(|e| io_failed(&what, e))?;
    if st.st_mode & 0o7777 != mode {
        sys::fchmod(fd.as_raw_fd(), mode).map_err(|e| io_failed(&what, e))?;
    }
    Ok((fd, made))
}

// ------------------------------------------------------------ owner walk

/// What a walk over an app's data folder did.
#[derive(Debug, Default)]
pub struct WalkReport {
    /// Entries whose owner was set.
    pub changed: u64,
    /// Left alone, as `path (why)`; the first [`MAX_SKIPPED`].
    pub skipped: Vec<String>,
    pub skipped_total: usize,
    /// Every entry changed (tests only; production keeps the count).
    pub changed_paths: Option<Vec<String>>,
}

struct Walk {
    uid: u32,
    gid: u32,
    /// RAST's uid: the only other owner whose entries are taken over.
    rast_uid: u32,
    dev: u64,
    report: WalkReport,
}

impl Walk {
    fn skip(&mut self, path: &str, why: &str) {
        self.report.skipped_total += 1;
        if self.report.skipped.len() < MAX_SKIPPED {
            self.report.skipped.push(format!("{path} ({why})"));
        }
        tracing::warn!(path, why, "left an app's file alone");
    }

    fn changed(&mut self, path: &str) {
        self.report.changed += 1;
        if let Some(paths) = &mut self.report.changed_paths {
            paths.push(path.to_string());
        }
    }

    /// Entries of RAST (the package ran as RAST's user until now) and of the
    /// package user itself are taken over; anyone else's stay as they are.
    fn mine(&self, owner: u32) -> bool {
        owner == self.rast_uid || owner == self.uid
    }

    fn dir(&mut self, dir: &OwnedFd, rel: &str, depth: usize) -> io::Result<()> {
        let mut names = sys::names(dir.as_raw_fd())?;
        names.sort();
        for name in names {
            let path = if rel.is_empty() {
                name.to_string_lossy().into_owned()
            } else {
                format!("{rel}/{}", name.to_string_lossy())
            };
            let st = match sys::fstatat_nofollow(dir.as_raw_fd(), &name) {
                Ok(st) => st,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if st.st_dev != self.dev {
                self.skip(&path, "another file system");
                continue;
            }
            if sys::is(&st, libc::S_IFDIR) {
                if !self.mine(st.st_uid) {
                    self.skip(&path, "another owner");
                    continue;
                }
                if depth >= MAX_DEPTH {
                    self.skip(&path, "too deep");
                    continue;
                }
                let child = match sys::openat2(dir.as_raw_fd(), &name, sys::DIR_FLAGS, sys::STRICT)
                {
                    Ok(child) => child,
                    Err(error) if swapped(&error) => {
                        self.skip(&path, why_swapped(&error));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                let opened = sys::fstat(child.as_raw_fd())?;
                if opened.st_dev != self.dev {
                    self.skip(&path, "another file system");
                    continue;
                }
                if !self.mine(opened.st_uid) {
                    self.skip(&path, "another owner");
                    continue;
                }
                self.dir(&child, &path, depth + 1)?;
                sys::fchown(child.as_raw_fd(), self.uid, self.gid)?;
                self.changed(&path);
                continue;
            }
            let kind = st.st_mode & libc::S_IFMT;
            if ![libc::S_IFREG, libc::S_IFSOCK, libc::S_IFIFO, libc::S_IFLNK].contains(&kind) {
                self.skip(&path, "a device file");
                continue;
            }
            // An `O_PATH` descriptor on the entry itself (never what a link
            // leads to, and no open of a FIFO that would wait for a writer),
            // checked again before it is changed.
            let fd = match sys::openat2(
                dir.as_raw_fd(),
                &name,
                libc::O_PATH | libc::O_NOFOLLOW,
                sys::LINK_OK,
            ) {
                Ok(fd) => fd,
                Err(error) if swapped(&error) => {
                    self.skip(&path, why_swapped(&error));
                    continue;
                }
                Err(error) => return Err(error),
            };
            let now = sys::fstat(fd.as_raw_fd())?;
            if now.st_mode & libc::S_IFMT != kind || now.st_dev != self.dev {
                self.skip(&path, "changed while walking");
                continue;
            }
            if now.st_nlink > 1 {
                // Maybe one of RAST's own files, linked in while the package
                // ran as RAST's user.
                self.skip(&path, "more than one link");
                continue;
            }
            if !self.mine(now.st_uid) {
                self.skip(&path, "another owner");
                continue;
            }
            sys::fchown_path(fd.as_raw_fd(), self.uid, self.gid)?;
            self.changed(&path);
        }
        Ok(())
    }
}

/// What an entry that cannot be opened below the folder was: a mount point
/// (a bind mount has its file system's device number), or an entry that
/// changed between the listing and the open.
fn why_swapped(error: &io::Error) -> &'static str {
    if error.raw_os_error() == Some(libc::EXDEV) {
        "another mount"
    } else {
        "changed while walking"
    }
}

fn swapped(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::ELOOP | libc::EXDEV | libc::ENOTDIR | libc::ENOENT)
    )
}

/// Give everything under the folder `root` to `uid`:`gid`, the folder itself
/// last (an interrupted walk finds it still unchanged and runs again).
/// Descriptors only, no link followed, one file system; entries of any owner
/// but `rast_uid` and `uid`, entries with more than one link (directories
/// apart), device files and other mounts are left and listed. A folder `root`
/// of another owner (neither of the two, nor the helper's own user, which
/// makes new ones) is refused.
pub fn chown_tree(
    root: &OwnedFd,
    uid: u32,
    gid: u32,
    rast_uid: u32,
    keep_paths: bool,
) -> io::Result<WalkReport> {
    let top = sys::fstat(root.as_raw_fd())?;
    // SAFETY: geteuid never fails.
    let helper = unsafe { libc::geteuid() };
    if ![rast_uid, uid, helper].contains(&top.st_uid) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the folder belongs to another user",
        ));
    }
    let mut walk = Walk {
        uid,
        gid,
        rast_uid,
        dev: top.st_dev,
        report: WalkReport {
            changed_paths: keep_paths.then(Vec::new),
            ..WalkReport::default()
        },
    };
    walk.dir(root, "", 0)?;
    sys::fchown(root.as_raw_fd(), uid, gid)?;
    walk.changed("");
    Ok(walk.report)
}

// ------------------------------------------------------------ the helper

/// The helper's settings for app servers.
#[derive(Debug, Clone)]
pub struct Settings {
    pub data_dir: PathBuf,
    pub storage_dir: PathBuf,
    /// Where the env and token files live (`/run/rast-apps`).
    pub run_dir: PathBuf,
    /// RAST's service account (`RAST_TERMINAL_PEER_USER`).
    pub rast_uid: u32,
    pub rast_gid: u32,
    pub rules: Rules,
    /// The unit app units are bound to.
    pub peer_unit: String,
}

/// The app side of a helper: users, folders and units, from its own
/// settings.
pub struct Apps {
    host: Box<dyn Host>,
    settings: Settings,
    /// Whoever owns the files this helper makes (root; a test's user).
    euid: u32,
    /// One action at a time: users, folders and units are shared state.
    lock: Mutex<()>,
}

pub(crate) fn safe_path(path: &Path) -> bool {
    let text = path.as_os_str().as_bytes();
    path.is_absolute()
        && text.len() <= 200
        && text
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'+' | b'-'))
        && path.components().all(|c| {
            !matches!(
                c,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
        && !path.to_string_lossy().contains("//")
}

fn valid_unit_name(name: &str) -> bool {
    name.len() <= 100
        && name.ends_with(".service")
        && name.len() > ".service".len()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@' | b':'))
}

/// `rast-app-<id>.service`.
pub fn unit_name(app: &str) -> String {
    format!("rast-app-{app}.service")
}

impl Apps {
    pub fn new(host: Box<dyn Host>, settings: Settings) -> Result<Self, String> {
        for (what, path) in [
            ("data_dir", &settings.data_dir),
            ("storage_dir", &settings.storage_dir),
            ("the run folder", &settings.run_dir),
        ] {
            if !safe_path(path) {
                return Err(format!(
                    "{what} ({}) must be an absolute path of A-Za-z0-9._/+- for app servers",
                    path.display()
                ));
            }
        }
        if !valid_unit_name(&settings.peer_unit) {
            return Err(format!("{:?} is not a unit name", settings.peer_unit));
        }
        Ok(Self {
            host,
            settings,
            // SAFETY: geteuid never fails.
            euid: unsafe { libc::geteuid() },
            lock: Mutex::new(()),
        })
    }

    /// This machine: RAST's config for the folders, `RAST_TERMINAL_PEER_USER`
    /// for RAST's account, `RAST_TERMINAL_PEER_UNIT` for the unit.
    pub fn system() -> Result<Self, String> {
        let config = crate::config::Config::load(None).map_err(|e| e.to_string())?;
        let peer_name = std::env::var("RAST_TERMINAL_PEER_USER")
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| DEFAULT_PEER_USER.into());
        let peer = passwd_by_name(&peer_name).ok_or_else(|| {
            format!("account {peer_name} (RAST_TERMINAL_PEER_USER) does not exist")
        })?;
        let peer_unit = std::env::var("RAST_TERMINAL_PEER_UNIT")
            .ok()
            .filter(|unit| !unit.is_empty())
            .unwrap_or_else(|| DEFAULT_PEER_UNIT.into());
        Self::new(
            Box::new(SystemHost),
            Settings {
                data_dir: config.data_dir,
                storage_dir: config.storage_dir,
                run_dir: PathBuf::from(RUN_DIR),
                rast_uid: peer.uid,
                rast_gid: peer.gid,
                rules: Rules {
                    uid_max: SYSTEM_UID_MAX,
                    not_uid: peer.uid,
                },
                peer_unit,
            },
        )
    }

    fn app_dir(&self, app: &str) -> PathBuf {
        self.settings.data_dir.join("apps").join(app)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ()> {
        self.lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Do one action; blocks (users, programs, owner walks).
    pub fn serve(&self, action: AppAction) -> Result<Value, Refusal> {
        let _one_at_a_time = self.lock();
        match action {
            AppAction::Prepare { app } => self.prepare(app.as_str()),
            AppAction::Start {
                app,
                package,
                version,
                executable,
                rast_version,
                host_api,
                token,
                rust_log,
                env,
                sessions,
                limits,
                outlives_rast,
            } => self.start(&Start {
                app: &app,
                package: &package,
                version: &version,
                executable: &executable,
                rast_version: &rast_version,
                host_api,
                token: &token,
                rust_log: rust_log.as_ref(),
                env: &env,
                sessions,
                limits,
                outlives_rast,
            }),
            AppAction::Stop { app } => self.stop(app.as_str()),
            AppAction::Status {} => self.status(),
            AppAction::OpenSocket { app } => self.open_socket(app.as_str()),
        }
    }

    // -------------------------------------------------------------- users

    fn existing_user(&self, app: &str) -> Result<Account, Refusal> {
        let name = user_name(app);
        let account = self.host.account(&name).ok_or_else(|| {
            Refusal::new(
                "no_user",
                format!("{name} does not exist: prepare the app first"),
            )
        })?;
        adoptable(&account, app, self.settings.rules).map_err(|why| {
            Refusal::new(
                "user_taken",
                format!("{name} is not this app's user: {why}"),
            )
        })?;
        Ok(account)
    }

    /// The app's user: adopted when it is what this helper would have made,
    /// created otherwise; whether it was created.
    fn ensure_user(&self, app: &str) -> Result<(Account, bool), Refusal> {
        let name = user_name(app);
        let taken = |why: String| {
            Refusal::new(
                "user_taken",
                format!("{name} exists and is not this app's user: {why}"),
            )
        };
        if let Some(account) = self.host.account(&name) {
            adoptable(&account, app, self.settings.rules).map_err(taken)?;
            return Ok((account, false));
        }
        let home = self.app_dir(app).join("data");
        let made = self.host.exec(&useradd_argv(app, &name, &home), START_WAIT);
        if !made.ok() {
            return Err(Refusal::new(
                "failed",
                format!("cannot create the user {name}: {}", made.complaint()),
            ));
        }
        let account = self
            .host
            .account(&name)
            .ok_or_else(|| Refusal::new("failed", format!("{name} was not created")))?;
        adoptable(&account, app, self.settings.rules).map_err(taken)?;
        tracing::info!(user = %name, uid = account.uid, "created an app user");
        Ok((account, true))
    }

    // ------------------------------------------------------------ prepare

    /// A folder below `parent` with this owner and mode, made when missing;
    /// whether it was made.
    fn folder(
        &self,
        parent: &OwnedFd,
        name: &str,
        uid: u32,
        gid: u32,
        mode: u32,
    ) -> Result<(OwnedFd, bool), Refusal> {
        ensure_folder(parent, name, uid, gid, mode)
    }

    fn prepare(&self, app: &str) -> Result<Value, Refusal> {
        // A Docker app's folder (`apps/<slug>/compose.yaml`) is never a
        // package's: nothing is made or handed over there.
        match std::fs::symlink_metadata(self.app_dir(app).join("compose.yaml")) {
            Ok(_) => {
                return Err(Refusal::new(
                    "docker_app_folder",
                    format!("apps/{app} is a Docker app's folder"),
                ))
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) => {}
            Err(error) => return Err(io_failed("look for compose.yaml", error)),
        }
        let (account, created) = self.ensure_user(app)?;
        let rast = (self.settings.rast_uid, self.settings.rast_gid);
        let root = sys::open_dir(&self.settings.data_dir)
            .map_err(|e| io_failed(&format!("open {}", self.settings.data_dir.display()), e))?;
        let (apps, _) = self.folder(&root, "apps", rast.0, rast.1, 0o751)?;
        let (app_dir, _) = self.folder(&apps, app, rast.0, rast.1, 0o711)?;

        // `data/` first made by root, then the one owner walk below hands it
        // over (an empty tree for a new app).
        let fresh_data = sys::mkdirat(app_dir.as_raw_fd(), OsStr::new("data"))
            .map_err(|e| io_failed("prepare data", e))?;
        let data = sys::open_below(app_dir.as_raw_fd(), "data")
            .map_err(|e| io_failed("prepare data", e))?;

        // `app/`: the package creates `app.sock`, which gets RAST's group
        // from the setgid folder. `host/`: RAST creates `host.sock`, which
        // gets the package's group; the package cannot add entries.
        self.folder(&app_dir, "app", account.uid, rast.1, 0o2750)?;
        self.folder(&app_dir, "host", rast.0, account.gid, 0o2750)?;

        // Sockets of the layout before this one (the old process stopped
        // with RAST).
        for old in ["app.sock", "host.sock"] {
            remove_socket(&app_dir, OsStr::new(old))
                .map_err(|e| io_failed("remove an old socket", e))?;
        }

        let st = sys::fstat(data.as_raw_fd()).map_err(|e| io_failed("read data", e))?;
        let mut migrated = false;
        let mut report = WalkReport::default();
        if st.st_uid != account.uid || st.st_gid != account.gid {
            report = chown_tree(&data, account.uid, account.gid, rast.0, false)
                .map_err(|e| io_failed("hand the data folder over", e))?;
            migrated = !fresh_data;
            tracing::info!(
                app,
                user = %account.name,
                changed = report.changed,
                skipped = report.skipped_total,
                "handed an app's data folder to its user"
            );
        }
        let st = sys::fstat(data.as_raw_fd()).map_err(|e| io_failed("read data", e))?;
        if st.st_mode & 0o7777 != 0o700 {
            sys::fchmod(data.as_raw_fd(), 0o700).map_err(|e| io_failed("prepare data", e))?;
        }
        Ok(json!({
            "user": account.name,
            "uid": account.uid,
            "gid": account.gid,
            "rastGid": self.settings.rast_gid,
            "created": created,
            "migrated": migrated,
            "skipped": report.skipped,
            "skippedTotal": report.skipped_total,
            "dataDir": self.settings.data_dir,
        }))
    }

    // -------------------------------------------------------------- start

    /// The program inside its version folder (see [`resolve_program`]).
    fn executable(
        &self,
        package: &PackageId,
        version: &VersionText,
        executable: &Executable,
    ) -> Result<(PathBuf, PathBuf), Refusal> {
        resolve_program(
            &self.settings.data_dir,
            self.settings.rast_uid,
            package,
            version,
            executable,
        )
    }

    fn start(&self, start: &Start<'_>) -> Result<Value, Refusal> {
        let app = start.app.as_str();
        let account = self.existing_user(app)?;
        let app_dir = self.app_dir(app);
        // Prepared: the folders are there and the data belongs to the user.
        let prepared = (|| {
            let root = sys::open_dir(&self.settings.data_dir).ok()?;
            let dir = sys::open_below(root.as_raw_fd(), &format!("apps/{app}")).ok()?;
            let data = sys::open_below(dir.as_raw_fd(), "data").ok()?;
            sys::open_below(dir.as_raw_fd(), "app").ok()?;
            sys::open_below(dir.as_raw_fd(), "host").ok()?;
            let st = sys::fstat(data.as_raw_fd()).ok()?;
            (st.st_uid == account.uid).then_some(())
        })();
        if prepared.is_none() {
            return Err(Refusal::new(
                "not_prepared",
                format!("the folders of {app} are not ready: prepare the app first"),
            ));
        }
        let (version_dir, exe) = self.executable(start.package, start.version, start.executable)?;
        if start.sessions {
            self.sessions_folder(app)?;
        }
        let unit = unit_name(app);
        self.stop_unit(&unit)?;
        self.remove_stale_socket(app);
        self.write_secrets(app, start.token, start.env)
            .map_err(|e| io_failed("write the app's secret files", e))?;
        let argv = self.unit_argv(&UnitSpec {
            start,
            user: &account.name,
            version_dir: &version_dir,
            exe: &exe,
        });
        let started = self.host.exec(&argv, START_WAIT);
        if !started.ok() {
            let _ = self.stop_unit(&unit);
            self.remove_secrets(app);
            return Err(Refusal::new(
                "failed",
                format!(
                    "systemd-run could not start {unit}: {}",
                    started.complaint()
                ),
            ));
        }
        let pid = self
            .show_value(&unit, "MainPID")
            .and_then(|pid| pid.parse::<u32>().ok())
            .filter(|pid| *pid > 0);
        tracing::info!(app, unit = %unit, ?pid, "started an app server");
        let _ = app_dir;
        Ok(json!({"unit": unit, "pid": pid}))
    }

    /// `<data_dir>/apps/<app>/sessions`, owned by whoever owns the files this
    /// helper makes (root) with mode 0711: the folder the app's unit binds
    /// for browser sessions. Each session's own folders are made inside it
    /// by the `session` area.
    fn sessions_folder(&self, app: &str) -> Result<(), Refusal> {
        let root = sys::open_dir(&self.settings.data_dir)
            .map_err(|e| io_failed("open the data folder", e))?;
        let dir = sys::open_below(root.as_raw_fd(), &format!("apps/{app}"))
            .map_err(|e| io_failed("open the app's folder", e))?;
        // SAFETY: getegid never fails.
        let gid = unsafe { libc::getegid() };
        ensure_folder(&dir, "sessions", self.euid, gid, 0o711)?;
        Ok(())
    }

    /// The `systemd-run` argument list: the fixed template of
    /// `docs/PACKAGE-USERS.md` §4.5. Every value is a checked id, version or
    /// path of the helper's own settings; the token and OAuth secrets are
    /// not in it.
    pub fn unit_argv(&self, spec: &UnitSpec<'_>) -> Vec<String> {
        let start = spec.start;
        let app = start.app.as_str();
        let user = spec.user;
        let app_dir = self.app_dir(app);
        let data = app_dir.join("data");
        let shown = |path: &Path| path.display().to_string();
        let secrets = self.settings.run_dir.join(app);
        let mut argv: Vec<String> = vec![
            SYSTEMD_RUN.into(),
            "--quiet".into(),
            format!("--unit=rast-app-{app}"),
            format!(
                "--description=RAST app {app} ({} {})",
                start.package.as_str(),
                start.version.as_str()
            ),
            "--service-type=exec".into(),
            "--expand-environment=no".into(),
        ];
        let mut properties = vec![format!("User={user}"), format!("Group={user}")];
        // Stopped with RAST, unless it watches over RAST.
        if !start.outlives_rast {
            properties.push(format!("BindsTo={}", self.settings.peer_unit));
        }
        properties.extend([
            format!("After={}", self.settings.peer_unit),
            "Restart=always".into(),
            "RestartSec=1s".into(),
            "RestartSteps=6".into(),
            "RestartMaxDelaySec=60s".into(),
            "StartLimitIntervalSec=0".into(),
            "TimeoutStopSec=10".into(),
            "KillMode=control-group".into(),
            // The kernel ends one process of it: the others go on.
            "OOMPolicy=continue".into(),
            format!("WorkingDirectory={}", shown(&data)),
            format!("TemporaryFileSystem={}:ro", shown(&self.settings.data_dir)),
            format!(
                "BindReadOnlyPaths={} {}",
                shown(spec.version_dir),
                shown(&app_dir.join("host"))
            ),
            format!(
                "BindPaths={} {}",
                shown(&data),
                shown(&app_dir.join("app"))
            ),
            format!(
                "InaccessiblePaths=-/run/rast-terminal -/run/rast -{} -/etc/rast -{} -/run/docker.sock -/var/run/docker.sock",
                shown(&self.settings.run_dir),
                shown(&self.settings.storage_dir)
            ),
            "ProtectSystem=strict".into(),
            "ProtectHome=yes".into(),
            "PrivateTmp=yes".into(),
            "PrivateDevices=yes".into(),
            "NoNewPrivileges=yes".into(),
            "CapabilityBoundingSet=".into(),
            "AmbientCapabilities=".into(),
            "RestrictSUIDSGID=yes".into(),
            "RestrictNamespaces=yes".into(),
            "RestrictRealtime=yes".into(),
            "LockPersonality=yes".into(),
            "MemoryDenyWriteExecute=yes".into(),
            "ProtectKernelTunables=yes".into(),
            "ProtectKernelModules=yes".into(),
            "ProtectKernelLogs=yes".into(),
            "ProtectControlGroups=yes".into(),
            "ProtectClock=yes".into(),
            "ProtectHostname=yes".into(),
            "ProtectProc=invisible".into(),
            "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6".into(),
            "SystemCallArchitectures=native".into(),
            "SystemCallFilter=@system-service".into(),
            "SystemCallErrorNumber=EPERM".into(),
            "RemoveIPC=yes".into(),
            "UMask=0007".into(),
            "LimitCORE=0".into(),
            "CPUWeight=100".into(),
            "StandardOutput=journal".into(),
            "StandardError=journal".into(),
            format!("SyslogIdentifier=rast-app-{app}"),
            format!("LogExtraFields=RAST_APP={app}"),
            format!("EnvironmentFile={}", shown(&secrets.join("env"))),
            format!(
                "LoadCredential=rast-app-token:{}",
                shown(&secrets.join("token"))
            ),
        ]);
        if start.sessions {
            // `-`: a missing folder is skipped; `start` makes it first.
            properties.push(format!("BindPaths=-{}", shown(&app_dir.join("sessions"))));
        }
        // None by default, as a program on a desktop computer.
        properties.extend(crate::resources::systemd_properties(start.limits));
        for property in properties {
            argv.push("-p".into());
            argv.push(property);
        }
        let mut setenv = vec![
            ("PATH", "/usr/local/bin:/usr/bin:/bin".to_string()),
            ("HOME", shown(&data)),
            ("RAST_APP_DATA", shown(&data)),
            ("LANG", "C.UTF-8".into()),
            ("TMPDIR", "/tmp".into()),
            ("RAST_VERSION", start.rast_version.as_str().into()),
            ("RAST_HOST_API", start.host_api.get().to_string()),
            ("RAST_APP_ID", app.into()),
            ("RAST_APP_VERSION", start.version.as_str().into()),
            (
                "RAST_APP_SOCKET",
                shown(&app_dir.join("app").join("app.sock")),
            ),
            (
                "RAST_HOST_SOCKET",
                shown(&app_dir.join("host").join("host.sock")),
            ),
        ];
        if let Some(filter) = start.rust_log.filter(|f| !f.as_str().is_empty()) {
            setenv.push(("RUST_LOG", filter.as_str().into()));
        }
        for (name, value) in setenv {
            argv.push(format!("--setenv={name}={value}"));
        }
        argv.push("--".into());
        argv.push(shown(spec.exe));
        argv
    }

    /// `/run/rast-apps/<id>/{env,token}`, root only: the token and the OAuth
    /// clients for systemd to read when it starts the unit.
    fn write_secrets(&self, app: &str, token: &Token, env: &AppEnv) -> io::Result<()> {
        let run = &self.settings.run_dir;
        match fs::create_dir(run) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let run = sys::open_dir(run)?;
        self.own_private(&run)?;
        sys::mkdirat(run.as_raw_fd(), OsStr::new(app))?;
        let dir = sys::open_below(run.as_raw_fd(), app)?;
        self.own_private(&dir)?;
        for (name, content) in [
            ("env", env_file(token, env)),
            ("token", token.as_str().to_string()),
        ] {
            match sys::unlinkat(dir.as_raw_fd(), OsStr::new(name), 0) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
            sys::create_secret(dir.as_raw_fd(), OsStr::new(name), content.as_bytes())?;
        }
        Ok(())
    }

    /// A folder that is ours alone: owned by whoever runs this helper (a
    /// folder of someone else is refused), mode 0700.
    fn own_private(&self, dir: &OwnedFd) -> io::Result<()> {
        let st = sys::fstat(dir.as_raw_fd())?;
        if st.st_uid != self.euid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "a folder for secrets belongs to someone else",
            ));
        }
        if st.st_mode & 0o7777 != 0o700 {
            sys::fchmod(dir.as_raw_fd(), 0o700)?;
        }
        Ok(())
    }

    fn remove_secrets(&self, app: &str) {
        let Ok(run) = sys::open_dir(&self.settings.run_dir) else {
            return;
        };
        let Ok(dir) = sys::open_below(run.as_raw_fd(), app) else {
            return;
        };
        for name in ["env", "token"] {
            let _ = sys::unlinkat(dir.as_raw_fd(), OsStr::new(name), 0);
        }
        drop(dir);
        let _ = sys::unlinkat(run.as_raw_fd(), OsStr::new(app), libc::AT_REMOVEDIR);
    }

    fn remove_stale_socket(&self, app: &str) {
        let Ok(root) = sys::open_dir(&self.settings.data_dir) else {
            return;
        };
        if let Ok(dir) = sys::open_below(root.as_raw_fd(), &format!("apps/{app}/app")) {
            let _ = remove_socket(&dir, OsStr::new("app.sock"));
        }
    }

    // ------------------------------------------------------ stop and query

    /// One property of a unit (`systemctl show --value`).
    fn show_value(&self, unit: &str, property: &str) -> Option<String> {
        let out = self.host.exec(
            &[
                SYSTEMCTL.into(),
                "show".into(),
                format!("--property={property}"),
                "--value".into(),
                unit.into(),
            ],
            QUERY_WAIT,
        );
        out.ok().then(|| out.text().trim().to_string())
    }

    /// Stop the unit when it is loaded and clear a failed state; an error
    /// when it stays.
    fn stop_unit(&self, unit: &str) -> Result<(), Refusal> {
        let stopped = self
            .host
            .exec(&[SYSTEMCTL.into(), "stop".into(), unit.into()], STOP_WAIT);
        // 5: "not loaded", which is what a stop wants.
        if !stopped.ok() && stopped.status != Some(5) {
            return Err(Refusal::new(
                "failed",
                format!("{unit} would not stop: {}", stopped.complaint()),
            ));
        }
        let _ = self.host.exec(
            &[SYSTEMCTL.into(), "reset-failed".into(), unit.into()],
            QUERY_WAIT,
        );
        Ok(())
    }

    fn stop(&self, app: &str) -> Result<Value, Refusal> {
        let unit = unit_name(app);
        let was = self
            .show_value(&unit, "ActiveState")
            .filter(|state| {
                !state.is_empty() && state.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            })
            .unwrap_or_else(|| "unknown".into());
        self.stop_unit(&unit)?;
        self.remove_secrets(app);
        self.remove_stale_socket(app);
        tracing::info!(app, was = %was, "stopped an app server");
        Ok(json!({"was": was}))
    }

    fn status(&self) -> Result<Value, Refusal> {
        let shown = self.host.exec(
            &[
                SYSTEMCTL.into(),
                "show".into(),
                "--property=Id,ActiveState,SubState,MainPID,NRestarts,ExecMainCode,ExecMainStatus,StateChangeTimestamp"
                    .into(),
                "--timestamp=unix".into(),
                "rast-app-*.service".into(),
            ],
            QUERY_WAIT,
        );
        if !shown.ok() {
            return Err(Refusal::new(
                "failed",
                format!(
                    "systemctl could not list the app units: {}",
                    shown.complaint()
                ),
            ));
        }
        let mut apps = Vec::new();
        for state in parse_show(&shown.text()) {
            let running = state.active == "active" && state.sub == "running";
            let lines = if running {
                Vec::new()
            } else {
                self.journal_lines(&unit_name(&state.app))
            };
            apps.push(json!({
                "app": state.app,
                "active": state.active,
                "sub": state.sub,
                "pid": state.pid,
                "restarts": state.restarts,
                "since": state.since,
                "exit": state.exit,
                "lines": lines,
            }));
        }
        Ok(json!({"apps": apps}))
    }

    /// The last 3 lines of the unit's journal, cleaned of control characters
    /// and cut at [`LINE_CAP`].
    fn journal_lines(&self, unit: &str) -> Vec<String> {
        let out = self.host.exec(
            &[
                JOURNALCTL.into(),
                "-u".into(),
                unit.into(),
                "-n".into(),
                "3".into(),
                "-o".into(),
                "cat".into(),
                "--no-pager".into(),
            ],
            QUERY_WAIT,
        );
        if !out.ok() {
            return Vec::new();
        }
        journal_lines_from(&out.stdout)
    }

    // -------------------------------------------------------- open-socket

    /// Group read and write on the app's socket, for server versions that
    /// make it 0600: one inode, by descriptor, only a socket the app's user
    /// owns.
    fn open_socket(&self, app: &str) -> Result<Value, Refusal> {
        let account = self.existing_user(app)?;
        let root = sys::open_dir(&self.settings.data_dir)
            .map_err(|e| io_failed("open the data folder", e))?;
        let fd = sys::openat2(
            root.as_raw_fd(),
            OsStr::new(&format!("apps/{app}/app/app.sock")),
            libc::O_PATH | libc::O_NOFOLLOW,
            sys::BENEATH | sys::NO_SYMLINKS | sys::NO_MAGICLINKS,
        )
        .map_err(|e| io_failed("open the app's socket", e))?;
        let st = sys::fstat(fd.as_raw_fd()).map_err(|e| io_failed("read the app's socket", e))?;
        if !sys::is(&st, libc::S_IFSOCK) || st.st_uid != account.uid {
            return Err(Refusal::new(
                "unsafe",
                "that is not a socket of the app's user",
            ));
        }
        if st.st_mode & 0o060 == 0o060 {
            return Ok(json!({"changed": false}));
        }
        let path = CString::new(format!("/proc/self/fd/{}", fd.as_raw_fd()))
            .map_err(|_| Refusal::new("failed", "cannot name the descriptor"))?;
        // SAFETY: chmod through the magic link of a descriptor we hold: it
        // changes that very inode, whatever the path was swapped for.
        if unsafe { libc::chmod(path.as_ptr(), 0o660) } < 0 {
            return Err(io_failed(
                "open the app's socket",
                io::Error::last_os_error(),
            ));
        }
        Ok(json!({"changed": true}))
    }
}

/// An old-layout socket (`app.sock`, `host.sock` straight in the app's
/// folder): removed only when it is a socket.
fn remove_socket(dir: &OwnedFd, name: &OsStr) -> io::Result<()> {
    match sys::fstatat_nofollow(dir.as_raw_fd(), name) {
        Ok(st) if sys::is(&st, libc::S_IFSOCK) => sys::unlinkat(dir.as_raw_fd(), name, 0),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// What `start` carries, checked.
pub struct Start<'a> {
    pub app: &'a AppId,
    pub package: &'a PackageId,
    pub version: &'a VersionText,
    pub executable: &'a Executable,
    pub rast_version: &'a VersionText,
    pub host_api: HostApi,
    pub token: &'a Token,
    pub rust_log: Option<&'a RustLog>,
    pub env: &'a AppEnv,
    /// The app declares sessions: bind its `sessions/` folder.
    pub sessions: bool,
    /// What administrators chose for it ([`crate::resources`]).
    pub limits: crate::resources::Limits,
    /// Runs on while RAST is stopped: no `BindsTo=` RAST's unit.
    pub outlives_rast: bool,
}

/// What [`Apps::unit_argv`] needs besides the request.
pub struct UnitSpec<'a> {
    pub start: &'a Start<'a>,
    pub user: &'a str,
    pub version_dir: &'a Path,
    pub exe: &'a Path,
}

/// The env file systemd reads (`EnvironmentFile`): `NAME=value` lines. Every
/// value is from a charset without quotes, `$`, backslash, spaces and
/// newlines, so no value adds a line or a variable.
pub fn env_file(token: &Token, env: &AppEnv) -> String {
    let mut text = format!("RAST_APP_TOKEN={}\n", token.as_str());
    for (name, value) in env.iter() {
        text.push_str(&format!("{name}={value}\n"));
    }
    text
}

// ---------------------------------------------------------------- status

/// One app unit, as `systemctl show` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitState {
    pub app: String,
    pub active: String,
    pub sub: String,
    pub pid: Option<u32>,
    pub restarts: u64,
    /// Unix milliseconds of the last state change.
    pub since: Option<i64>,
    /// How the process last ended: `exit status 1`, `signal KILL`.
    pub exit: Option<String>,
}

fn signal_name(number: i32) -> String {
    match number {
        1 => "HUP".into(),
        2 => "INT".into(),
        3 => "QUIT".into(),
        4 => "ILL".into(),
        6 => "ABRT".into(),
        7 => "BUS".into(),
        8 => "FPE".into(),
        9 => "KILL".into(),
        11 => "SEGV".into(),
        13 => "PIPE".into(),
        14 => "ALRM".into(),
        15 => "TERM".into(),
        other => other.to_string(),
    }
}

/// The blocks of `systemctl show --timestamp=unix` for `rast-app-*.service`.
/// A block of another name is left out.
pub fn parse_show(text: &str) -> Vec<UnitState> {
    let mut states = Vec::new();
    for block in text.split("\n\n") {
        let field = |key: &str| {
            block
                .lines()
                .find_map(|line| line.strip_prefix(key).and_then(|v| v.strip_prefix('=')))
                .map(str::trim)
        };
        let Some(app) = field("Id")
            .and_then(|id| id.strip_prefix("rast-app-"))
            .and_then(|id| id.strip_suffix(".service"))
            .filter(|id| crate::packages::manifest::is_id(id, 40))
        else {
            continue;
        };
        let number = |key: &str| field(key).and_then(|v| v.parse::<i64>().ok());
        let exit = match (number("ExecMainCode"), number("ExecMainStatus")) {
            // CLD_EXITED
            (Some(1), Some(code)) => Some(format!("exit status {code}")),
            // CLD_KILLED, CLD_DUMPED
            (Some(2 | 3), Some(signal)) => Some(format!("signal {}", signal_name(signal as i32))),
            _ => None,
        };
        states.push(UnitState {
            app: app.to_string(),
            active: field("ActiveState").unwrap_or("unknown").to_string(),
            sub: field("SubState").unwrap_or("").to_string(),
            pid: number("MainPID")
                .and_then(|pid| u32::try_from(pid).ok())
                .filter(|pid| *pid > 0),
            restarts: number("NRestarts")
                .and_then(|n| u64::try_from(n).ok())
                .unwrap_or(0),
            since: field("StateChangeTimestamp")
                .and_then(|t| t.strip_prefix('@'))
                .and_then(|secs| secs.parse::<i64>().ok())
                .filter(|secs| *secs > 0)
                .map(|secs| secs.saturating_mul(1000)),
            exit,
        });
    }
    states
}

/// Journal lines for a `status` answer: control characters and escape
/// sequences removed, at most [`LINE_CAP`] characters each, at most 3.
pub fn journal_lines_from(raw: &[u8]) -> Vec<String> {
    clean_output(raw)
        .lines()
        .map(|line| line.chars().take(LINE_CAP).collect::<String>())
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .take(3)
        .rev()
        .collect()
}

// ---------------------------------------------------- the host's instance

static HOST_APPS: Mutex<Option<Arc<Apps>>> = Mutex::new(None);

/// The root helper's app side: loaded on the first request (RAST's config,
/// RAST's account) and kept until the helper restarts.
fn host_apps() -> Result<Arc<Apps>, Refusal> {
    let mut slot = HOST_APPS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(apps) = &*slot {
        return Ok(apps.clone());
    }
    let apps = Arc::new(
        Apps::system().map_err(|e| Refusal::new("unavailable", format!("app servers: {e}")))?,
    );
    *slot = Some(apps.clone());
    Ok(apps)
}

/// Do `action` on this machine (the root helper's launcher calls it).
pub async fn serve_host(action: AppAction) -> Result<Value, Refusal> {
    serve_with(host_apps()?, action).await
}

/// Do `action` with `apps`, off the async threads.
pub async fn serve_with(apps: Arc<Apps>, action: AppAction) -> Result<Value, Refusal> {
    tokio::task::spawn_blocking(move || apps.serve(action))
        .await
        .map_err(|_| Refusal::new("failed", "the app action stopped unexpectedly"))?
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        collections::BTreeMap,
        os::unix::{fs::PermissionsExt, net::UnixListener},
        sync::atomic::{AtomicU32, Ordering},
    };

    // The folder tests run as an ordinary user and hand everything to that
    // same user: owners can only be set to one's own. The root-only half is
    // `live_app_unit_on_this_server`.

    fn euid() -> u32 {
        // SAFETY: geteuid never fails.
        unsafe { libc::geteuid() }
    }

    fn egid() -> u32 {
        // SAFETY: getegid never fails.
        unsafe { libc::getegid() }
    }

    /// A temporary root, removed afterwards.
    pub(crate) struct Root(PathBuf);

    impl Root {
        pub(crate) fn new(name: &str) -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!(
                "rast-apps-{name}-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        pub(crate) fn path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Default)]
    struct Fake {
        accounts: BTreeMap<String, Account>,
        calls: Vec<Vec<String>>,
        /// Stdout for a `systemctl show` of this property.
        shown: BTreeMap<String, String>,
        /// Exit status of a program, by its first two words.
        statuses: BTreeMap<String, i32>,
        journal: String,
        status_text: String,
    }

    #[derive(Clone, Default)]
    pub(crate) struct FakeHost(Arc<Mutex<Fake>>);

    impl FakeHost {
        pub(crate) fn calls(&self) -> Vec<Vec<String>> {
            self.0.lock().unwrap().calls.clone()
        }
        fn add(&self, account: Account) {
            self.0
                .lock()
                .unwrap()
                .accounts
                .insert(account.name.clone(), account);
        }
    }

    impl Host for FakeHost {
        fn account(&self, name: &str) -> Option<Account> {
            self.0.lock().unwrap().accounts.get(name).cloned()
        }

        fn exec(&self, argv: &[String], _wait: Duration) -> ExecOutput {
            let mut fake = self.0.lock().unwrap();
            fake.calls.push(argv.to_vec());
            let ok = |stdout: &str| ExecOutput {
                status: Some(0),
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
            };
            let key = argv.iter().take(2).cloned().collect::<Vec<_>>().join(" ");
            if let Some(code) = fake.statuses.get(&key) {
                return ExecOutput {
                    status: Some(*code),
                    stdout: Vec::new(),
                    stderr: b"fake refusal\n".to_vec(),
                };
            }
            match argv[0].as_str() {
                USERADD => {
                    let name = argv.last().unwrap().clone();
                    let comment =
                        argv[argv.iter().position(|a| a == "--comment").unwrap() + 1].clone();
                    fake.accounts.insert(
                        name.clone(),
                        Account {
                            // Ids the test process may hand files to.
                            uid: euid(),
                            gid: egid(),
                            comment,
                            shell: NOLOGIN.into(),
                            group: Some(name.clone()),
                            groups: vec![egid()],
                            name,
                        },
                    );
                    ok("")
                }
                SYSTEMCTL if argv[1] == "show" && argv.iter().any(|a| a == "--value") => {
                    let property = argv[2].trim_start_matches("--property=");
                    ok(&format!(
                        "{}\n",
                        fake.shown.get(property).cloned().unwrap_or_default()
                    ))
                }
                SYSTEMCTL if argv[1] == "show" => ok(&fake.status_text),
                JOURNALCTL => ok(&fake.journal),
                _ => ok(""),
            }
        }
    }

    fn settings(root: &Root) -> Settings {
        Settings {
            data_dir: root.path("data"),
            storage_dir: root.path("storage"),
            run_dir: root.path("run"),
            rast_uid: euid(),
            rast_gid: egid(),
            rules: Rules {
                uid_max: u32::MAX,
                not_uid: u32::MAX,
            },
            peer_unit: "rast-test.service".into(),
        }
    }

    pub(crate) fn apps_in(root: &Root) -> (Apps, FakeHost) {
        fs::create_dir_all(root.path("data")).unwrap();
        let host = FakeHost::default();
        let apps = Apps::new(Box::new(host.clone()), settings(root)).unwrap();
        (apps, host)
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().mode() & 0o7777
    }

    fn app(id: &str) -> AppId {
        AppId::new(id).unwrap()
    }

    fn prepare(apps: &Apps, id: &str) -> Value {
        apps.serve(AppAction::Prepare { app: app(id) }).unwrap()
    }

    #[test]
    fn user_names_fit_31_characters() {
        assert_eq!(user_name("agent"), "rast-app-agent");
        assert_eq!(user_name("a"), "rast-app-a");
        let longest_plain = "a".repeat(22);
        assert_eq!(
            user_name(&longest_plain),
            format!("rast-app-{longest_plain}")
        );
        assert_eq!(user_name(&longest_plain).len(), 31);
        // 23 characters and more: 15 of the id, a dash, 6 hex of its hash.
        let long = "abcdefghijklmnopqrstuvw";
        let name = user_name(long);
        assert_eq!(name.len(), 31);
        assert!(name.starts_with("rast-app-abcdefghijklmno-"), "{name}");
        let digest = hex::encode(Sha256::digest(long.as_bytes()));
        assert_eq!(&name[25..], &digest[..6]);
        for len in 1..=40 {
            let id = "x".repeat(len);
            let name = user_name(&id);
            assert!(name.len() <= 31, "{name}");
            assert!(name.starts_with("rast-app-"));
            assert!(name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'));
        }
        // Ids that share their first 15 characters stay apart.
        let a = user_name("shared-prefix-0001-aaaa");
        let b = user_name("shared-prefix-0001-aaab");
        assert_ne!(a, b);
        assert_eq!(user_name("shared-prefix-0001-aaaa"), a);
    }

    #[test]
    fn useradd_argv_is_fixed() {
        let argv = useradd_argv(
            "agent",
            "rast-app-agent",
            Path::new("/var/lib/rast/apps/agent/data"),
        );
        assert_eq!(
            argv,
            [
                "/usr/sbin/useradd",
                "--system",
                "--user-group",
                "--no-create-home",
                "--home-dir",
                "/var/lib/rast/apps/agent/data",
                "--shell",
                "/usr/sbin/nologin",
                "--comment",
                "RAST app agent",
                "rast-app-agent",
            ]
        );
    }

    fn account(app: &str) -> Account {
        let name = user_name(app);
        Account {
            comment: format!("RAST app {app}"),
            shell: NOLOGIN.into(),
            group: Some(name.clone()),
            groups: vec![996],
            name,
            uid: 996,
            gid: 996,
        }
    }

    #[test]
    fn foreign_users_are_not_adopted() {
        let rules = Rules {
            uid_max: 1000,
            not_uid: 980,
        };
        assert_eq!(adoptable(&account("agent"), "agent", rules), Ok(()));
        let with = |change: &dyn Fn(&mut Account)| {
            let mut account = account("agent");
            change(&mut account);
            adoptable(&account, "agent", rules).unwrap_err()
        };
        // Not marked, marked for another app, a login shell, a group of
        // another name or none, root, a regular user's uid, RAST's uid.
        with(&|a| a.comment = String::new());
        with(&|a| a.comment = "RAST app other".into());
        with(&|a| a.comment = "RAST app agent ".into());
        with(&|a| a.shell = "/bin/bash".into());
        with(&|a| a.shell = String::new());
        // Shells that only end in nologin, or lead somewhere else.
        with(&|a| a.shell = "/tmp/nologin".into());
        with(&|a| a.shell = "/usr/sbin/nologin ".into());
        with(&|a| a.shell = "nologin".into());
        // Members of other groups, or of none (an unreadable list).
        with(&|a| a.groups = vec![996, 27]);
        with(&|a| a.groups = vec![27, 996]);
        with(&|a| a.groups = vec![27]);
        with(&|a| a.groups = Vec::new());
        with(&|a| a.group = Some("users".into()));
        with(&|a| a.group = None);
        with(&|a| a.uid = 0);
        with(&|a| a.gid = 0);
        with(&|a| a.uid = 1000);
        with(&|a| a.uid = 1001);
        with(&|a| a.uid = 980);
        // The other usual path of nologin is the same thing.
        let mut other = account("agent");
        other.shell = "/sbin/nologin".into();
        assert_eq!(adoptable(&other, "agent", rules), Ok(()));
        // An account for a different app is not this app's.
        assert!(adoptable(&account("other"), "agent", rules).is_err());

        // Through the helper: a foreign user stops everything (no useradd, no
        // folder), an adoptable one is taken as it is, a missing one made.
        let root = Root::new("adopt");
        let (apps, host) = apps_in(&root);
        let mut foreign = account("agent");
        foreign.uid = euid();
        foreign.gid = egid();
        foreign.comment = "somebody's account".into();
        host.add(foreign);
        let error = apps
            .serve(AppAction::Prepare { app: app("agent") })
            .unwrap_err();
        assert_eq!(error.code, "user_taken");
        assert!(host.calls().is_empty(), "no useradd for a taken name");
        assert!(!root.path("data/apps").exists());

        let root = Root::new("adopt2");
        let (apps, host) = apps_in(&root);
        let answer = prepare(&apps, "agent");
        assert_eq!(answer["created"], true);
        assert_eq!(answer["user"], "rast-app-agent");
        let calls = host.calls();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0],
            useradd_argv(
                "agent",
                "rast-app-agent",
                &root.path("data/apps/agent/data")
            )
        );
        // Now it exists: adopted, not created again.
        assert_eq!(prepare(&apps, "agent")["created"], false);
        assert_eq!(host.calls().len(), 1);

        // A failing useradd is a refusal with its complaint.
        let root = Root::new("adopt3");
        let (apps, host) = apps_in(&root);
        host.0
            .lock()
            .unwrap()
            .statuses
            .insert("/usr/sbin/useradd --system".into(), 9);
        let error = apps
            .serve(AppAction::Prepare { app: app("agent") })
            .unwrap_err();
        assert_eq!(error.code, "failed");
        assert!(error.message.contains("fake refusal"), "{}", error.message);
    }

    #[test]
    fn prepare_makes_the_folders() {
        let root = Root::new("prepare");
        let (apps, _host) = apps_in(&root);
        // The layout before this one: sockets straight in the app's folder,
        // and an unrelated file called like one.
        let old = root.path("data/apps/agent");
        fs::create_dir_all(old.join("data")).unwrap();
        fs::write(old.join("data/agent.db"), b"db").unwrap();
        let _app_sock = UnixListener::bind(old.join("app.sock")).unwrap();
        fs::write(old.join("host.sock"), b"not a socket").unwrap();

        let answer = prepare(&apps, "agent");
        assert_eq!(answer["user"], "rast-app-agent");
        assert_eq!(answer["uid"], euid());
        assert_eq!(answer["rastGid"], egid());
        assert_eq!(answer["created"], true);
        assert_eq!(answer["skipped"], json!([]));
        assert_eq!(answer["dataDir"], root.path("data").display().to_string());

        let data = root.path("data");
        assert_eq!(mode(&data.join("apps")), 0o751);
        assert_eq!(mode(&old), 0o711);
        assert_eq!(mode(&old.join("data")), 0o700);
        assert_eq!(mode(&old.join("app")), 0o2750);
        assert_eq!(mode(&old.join("host")), 0o2750);
        assert_eq!(fs::read(old.join("data/agent.db")).unwrap(), b"db");
        assert!(!old.join("app.sock").exists(), "the old socket is gone");
        assert!(old.join("host.sock").exists(), "only sockets are removed");

        // Window-only folders and other apps are not touched.
        assert!(!data.join("apps/code").exists());

        // A link where a folder belongs is refused, not followed.
        let outside = Root::new("outside");
        fs::create_dir_all(outside.path("victim")).unwrap();
        fs::create_dir_all(data.join("apps")).unwrap();
        std::os::unix::fs::symlink(outside.path("victim"), data.join("apps/linked")).unwrap();
        let error = apps
            .serve(AppAction::Prepare { app: app("linked") })
            .unwrap_err();
        assert_eq!(error.code, "unsafe", "{}", error.message);
        assert!(fs::read_dir(outside.path("victim"))
            .unwrap()
            .next()
            .is_none());
    }

    #[test]
    fn prepare_is_idempotent() {
        let root = Root::new("again");
        let (apps, host) = apps_in(&root);
        let first = prepare(&apps, "rastweb");
        let dir = root.path("data/apps/rastweb");
        fs::write(dir.join("data/cookie"), b"x").unwrap();
        // A socket the app made since.
        fs::write(dir.join("app/keep"), b"y").unwrap();
        let second = prepare(&apps, "rastweb");
        let third = prepare(&apps, "rastweb");
        assert_eq!(first["created"], true);
        assert_eq!(second["created"], false);
        for key in [
            "user", "uid", "gid", "rastGid", "migrated", "skipped", "dataDir",
        ] {
            assert_eq!(first[key], second[key], "{key}");
            assert_eq!(second[key], third[key], "{key}");
        }
        assert_eq!(first["migrated"], false);
        assert_eq!(fs::read(dir.join("data/cookie")).unwrap(), b"x");
        assert_eq!(fs::read(dir.join("app/keep")).unwrap(), b"y");
        assert_eq!(mode(&dir.join("app")), 0o2750);
        assert_eq!(mode(&dir.join("host")), 0o2750);
        assert_eq!(
            host.calls().iter().filter(|c| c[0] == USERADD).count(),
            1,
            "the user is made once"
        );
        // Wrong modes are put right.
        fs::set_permissions(dir.join("data"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        prepare(&apps, "rastweb");
        assert_eq!(mode(&dir.join("data")), 0o700);
        assert_eq!(mode(&dir), 0o711);
    }

    #[test]
    fn chown_walk_skips_links_hardlinks_and_mounts() {
        let root = Root::new("walk");
        let outside = Root::new("walk-outside");
        let victim = outside.path("victim");
        fs::write(&victim, b"rast's own file").unwrap();
        fs::create_dir_all(outside.path("folder")).unwrap();
        fs::write(outside.path("folder/inner"), b"x").unwrap();
        let tree = root.path("data");
        fs::create_dir_all(tree.join("sub/deeper")).unwrap();
        fs::write(tree.join("plain"), b"a").unwrap();
        fs::write(tree.join("sub/deeper/file"), b"b").unwrap();
        // Links to a file and a folder outside: the link itself only.
        std::os::unix::fs::symlink(&victim, tree.join("to-file")).unwrap();
        std::os::unix::fs::symlink(outside.path("folder"), tree.join("sub/to-folder")).unwrap();
        std::os::unix::fs::symlink("/etc", tree.join("to-etc")).unwrap();
        std::os::unix::fs::symlink("missing", tree.join("dangling")).unwrap();
        // A hard link to a file (and the file's other name): both skipped.
        fs::hard_link(&victim, tree.join("linked-in")).unwrap();
        fs::write(tree.join("twin-a"), b"t").unwrap();
        fs::hard_link(tree.join("twin-a"), tree.join("sub/twin-b")).unwrap();
        // A FIFO and a socket belong to the walk.
        let fifo = CString::new(tree.join("fifo").as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let _sock = UnixListener::bind(tree.join("sub/s.sock")).unwrap();

        let fd = sys::open_dir(&tree).unwrap();
        let report = chown_tree(&fd, euid(), egid(), euid(), true).unwrap();
        let mut changed = report.changed_paths.clone().unwrap();
        changed.sort();
        assert_eq!(
            changed,
            [
                "",
                "dangling",
                "fifo",
                "plain",
                "sub",
                "sub/deeper",
                "sub/deeper/file",
                "sub/s.sock",
                "sub/to-folder",
                "to-etc",
                "to-file",
            ]
        );
        let mut skipped = report.skipped.clone();
        skipped.sort();
        assert_eq!(
            skipped,
            [
                "linked-in (more than one link)",
                "sub/twin-b (more than one link)",
                "twin-a (more than one link)",
            ]
        );
        assert_eq!(report.skipped_total, 3);
        // Nothing outside was entered or changed.
        assert_eq!(fs::read(&victim).unwrap(), b"rast's own file");
        assert_eq!(fs::read(outside.path("folder/inner")).unwrap(), b"x");
        assert_eq!(report.changed, changed.len() as u64);
        // Run again: the same, nothing breaks.
        let again = chown_tree(&fd, euid(), egid(), euid(), false).unwrap();
        assert_eq!(again.changed, report.changed);
        assert_eq!(again.skipped_total, 3);
    }

    #[test]
    fn chown_walk_takes_over_only_rast_and_package_owners() {
        let root = Root::new("walk-owners");
        let tree = root.path("data");
        fs::create_dir_all(tree.join("sub")).unwrap();
        fs::write(tree.join("plain"), b"a").unwrap();
        fs::write(tree.join("sub/file"), b"b").unwrap();
        let fifo = CString::new(tree.join("fifo").as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        std::os::unix::fs::symlink("plain", tree.join("link")).unwrap();
        let fd = sys::open_dir(&tree).unwrap();
        let walk = |uid: u32, rast_uid: u32| {
            let mut walk = Walk {
                uid,
                gid: egid(),
                rast_uid,
                dev: sys::fstat(fd.as_raw_fd()).unwrap().st_dev,
                report: WalkReport::default(),
            };
            walk.dir(&fd, "", 0).unwrap();
            walk.report
        };
        // Everything belongs to this user, who is neither RAST nor the
        // package user here: nothing is touched, a folder is not entered.
        let report = walk(euid() + 5, euid() + 6);
        assert_eq!(report.changed, 0);
        let mut skipped = report.skipped;
        skipped.sort();
        assert_eq!(
            skipped,
            [
                "fifo (another owner)",
                "link (another owner)",
                "plain (another owner)",
                "sub (another owner)",
            ]
        );
        // The same user as RAST, or as the package: all taken over.
        for (uid, rast) in [(euid(), euid() + 6), (euid(), euid())] {
            let report = walk(uid, rast);
            assert_eq!(
                (report.changed, report.skipped_total),
                (5, 0),
                "{uid}/{rast}"
            );
        }
        // The folder itself is the helper's, RAST's or the package's.
        let other = chown_tree(&fd, euid(), egid(), euid() + 6, false).unwrap();
        assert_eq!((other.changed, other.skipped_total), (6, 0));
    }

    #[test]
    fn chown_walk_skips_every_hard_linked_non_directory() {
        let root = Root::new("walk-nlink");
        let tree = root.path("data");
        fs::create_dir_all(&tree).unwrap();
        let fifo = tree.join("fifo");
        let c = CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        fs::hard_link(&fifo, tree.join("fifo-again")).unwrap();
        std::os::unix::fs::symlink("x", tree.join("link")).unwrap();
        fs::hard_link(tree.join("link"), tree.join("link-again")).unwrap();
        let _sock = UnixListener::bind(tree.join("s.sock")).unwrap();
        fs::hard_link(tree.join("s.sock"), tree.join("s-again")).unwrap();
        fs::write(tree.join("alone"), b"x").unwrap();
        let fd = sys::open_dir(&tree).unwrap();
        let report = chown_tree(&fd, euid(), egid(), euid(), true).unwrap();
        let mut changed = report.changed_paths.unwrap();
        changed.sort();
        assert_eq!(changed, ["", "alone"]);
        let mut skipped = report.skipped;
        skipped.sort();
        assert_eq!(
            skipped,
            [
                "fifo (more than one link)",
                "fifo-again (more than one link)",
                "link (more than one link)",
                "link-again (more than one link)",
                "s-again (more than one link)",
                "s.sock (more than one link)",
            ]
        );
    }

    #[test]
    fn prepare_refuses_a_docker_app_folder() {
        let root = Root::new("docker-folder");
        let (apps, host) = apps_in(&root);
        let dir = root.path("data/apps/shop");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("compose.yaml"), b"services: {}\n").unwrap();
        fs::write(dir.join(".env"), b"A=1\n").unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        let error = apps
            .serve(AppAction::Prepare { app: app("shop") })
            .unwrap_err();
        assert_eq!(error.code, "docker_app_folder");
        // No user, no folder made or changed.
        assert!(host.calls().iter().all(|c| c[0] != USERADD));
        assert_eq!(mode(&dir), 0o755);
        assert!(!dir.join("data").exists() && !dir.join("app").exists());
        // A dangling link of that name counts as well.
        let linked = root.path("data/apps/other");
        fs::create_dir_all(&linked).unwrap();
        std::os::unix::fs::symlink("nowhere", linked.join("compose.yaml")).unwrap();
        let error = apps
            .serve(AppAction::Prepare { app: app("other") })
            .unwrap_err();
        assert_eq!(error.code, "docker_app_folder");
    }

    fn start_action(id: &str) -> Start<'static> {
        // Leaked checked values: a test's lifetime is the process'.
        fn leak<T>(value: T) -> &'static T {
            Box::leak(Box::new(value))
        }
        Start {
            app: leak(app(id)),
            package: leak(PackageId::new("ai-agent").unwrap()),
            version: leak(VersionText::new("1.20.0").unwrap()),
            executable: leak(Executable::new("bin/rast-ai-agent").unwrap()),
            rast_version: leak(VersionText::new("0.12.0").unwrap()),
            host_api: HostApi::new(11).unwrap(),
            token: leak(Token::new("ab".repeat(32)).unwrap()),
            rust_log: Some(leak(RustLog::new("info").unwrap())),
            env: leak(
                AppEnv::new(BTreeMap::from([
                    ("RAST_ANTIGRAVITY_CLIENT_ID".to_string(), "id-1".to_string()),
                    (
                        "RAST_ANTIGRAVITY_CLIENT_SECRET".to_string(),
                        "s3cr3t-value".to_string(),
                    ),
                ]))
                .unwrap(),
            ),
            sessions: false,
            limits: crate::resources::Limits::NONE,
            outlives_rast: false,
        }
    }

    #[test]
    fn unit_argv_is_fixed() {
        let host = FakeHost::default();
        let apps = Apps::new(
            Box::new(host),
            Settings {
                data_dir: "/var/lib/rast".into(),
                storage_dir: "/srv/rast".into(),
                run_dir: RUN_DIR.into(),
                rast_uid: 980,
                rast_gid: 980,
                rules: Rules {
                    uid_max: 1000,
                    not_uid: 980,
                },
                peer_unit: "rast.service".into(),
            },
        )
        .unwrap();
        let start = start_action("agent");
        let argv = apps.unit_argv(&UnitSpec {
            start: &start,
            user: "rast-app-agent",
            version_dir: Path::new("/var/lib/rast/packages/runtimes/ai-agent/1.20.0"),
            exe: Path::new("/var/lib/rast/packages/runtimes/ai-agent/1.20.0/bin/rast-ai-agent"),
        });
        let mut expected: Vec<String> = [
            "/usr/bin/systemd-run",
            "--quiet",
            "--unit=rast-app-agent",
            "--description=RAST app agent (ai-agent 1.20.0)",
            "--service-type=exec",
            "--expand-environment=no",
        ]
        .map(String::from)
        .into();
        for property in [
            "User=rast-app-agent",
            "Group=rast-app-agent",
            "BindsTo=rast.service",
            "After=rast.service",
            "Restart=always",
            "RestartSec=1s",
            "RestartSteps=6",
            "RestartMaxDelaySec=60s",
            "StartLimitIntervalSec=0",
            "TimeoutStopSec=10",
            "KillMode=control-group",
            "OOMPolicy=continue",
            "WorkingDirectory=/var/lib/rast/apps/agent/data",
            "TemporaryFileSystem=/var/lib/rast:ro",
            "BindReadOnlyPaths=/var/lib/rast/packages/runtimes/ai-agent/1.20.0 /var/lib/rast/apps/agent/host",
            "BindPaths=/var/lib/rast/apps/agent/data /var/lib/rast/apps/agent/app",
            "InaccessiblePaths=-/run/rast-terminal -/run/rast -/run/rast-apps -/etc/rast -/srv/rast -/run/docker.sock -/var/run/docker.sock",
            "ProtectSystem=strict",
            "ProtectHome=yes",
            "PrivateTmp=yes",
            "PrivateDevices=yes",
            "NoNewPrivileges=yes",
            "CapabilityBoundingSet=",
            "AmbientCapabilities=",
            "RestrictSUIDSGID=yes",
            "RestrictNamespaces=yes",
            "RestrictRealtime=yes",
            "LockPersonality=yes",
            "MemoryDenyWriteExecute=yes",
            "ProtectKernelTunables=yes",
            "ProtectKernelModules=yes",
            "ProtectKernelLogs=yes",
            "ProtectControlGroups=yes",
            "ProtectClock=yes",
            "ProtectHostname=yes",
            "ProtectProc=invisible",
            "RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6",
            "SystemCallArchitectures=native",
            "SystemCallFilter=@system-service",
            "SystemCallErrorNumber=EPERM",
            "RemoveIPC=yes",
            "UMask=0007",
            "LimitCORE=0",
            "CPUWeight=100",
            "StandardOutput=journal",
            "StandardError=journal",
            "SyslogIdentifier=rast-app-agent",
            "LogExtraFields=RAST_APP=agent",
            "EnvironmentFile=/run/rast-apps/agent/env",
            "LoadCredential=rast-app-token:/run/rast-apps/agent/token",
            // No limit until administrators choose one.
            "TasksMax=infinity",
        ] {
            expected.push("-p".into());
            expected.push(property.into());
        }
        for setenv in [
            "PATH=/usr/local/bin:/usr/bin:/bin",
            "HOME=/var/lib/rast/apps/agent/data",
            "RAST_APP_DATA=/var/lib/rast/apps/agent/data",
            "LANG=C.UTF-8",
            "TMPDIR=/tmp",
            "RAST_VERSION=0.12.0",
            "RAST_HOST_API=11",
            "RAST_APP_ID=agent",
            "RAST_APP_VERSION=1.20.0",
            "RAST_APP_SOCKET=/var/lib/rast/apps/agent/app/app.sock",
            "RAST_HOST_SOCKET=/var/lib/rast/apps/agent/host/host.sock",
            "RUST_LOG=info",
        ] {
            expected.push(format!("--setenv={setenv}"));
        }
        expected.push("--".into());
        expected.push("/var/lib/rast/packages/runtimes/ai-agent/1.20.0/bin/rast-ai-agent".into());
        assert_eq!(argv, expected);
        // An app that outlives RAST: the same unit without the binding.
        let watching = Start {
            outlives_rast: true,
            ..start_action("agent")
        };
        let unbound = apps.unit_argv(&UnitSpec {
            start: &watching,
            user: "rast-app-agent",
            version_dir: Path::new("/var/lib/rast/packages/runtimes/ai-agent/1.20.0"),
            exe: Path::new("/var/lib/rast/packages/runtimes/ai-agent/1.20.0/bin/rast-ai-agent"),
        });
        let at = expected
            .iter()
            .position(|arg| arg == "BindsTo=rast.service")
            .unwrap();
        let mut without = expected.clone();
        without.drain(at - 1..=at); // "-p" and the property
        assert_eq!(unbound, without);
        assert!(unbound.contains(&"After=rast.service".to_string()));
        // The secrets are in no argument.
        let joined = argv.join("\n");
        for secret in [
            start.token.as_str(),
            "s3cr3t-value",
            "id-1",
            "RAST_APP_TOKEN",
        ] {
            assert!(!joined.contains(secret), "{secret}");
        }
    }

    #[test]
    fn an_app_gets_the_limits_administrators_chose() {
        let root = Root::new("limits");
        let (apps, _host) = apps_in(&root);
        let mut start = start_action("agent");
        start.limits = crate::resources::Limits {
            memory_mb: Some(2048),
            cpus: Some(2),
        };
        let argv = apps.unit_argv(&UnitSpec {
            start: &start,
            user: "rast-app-agent",
            version_dir: Path::new("/var/lib/rast/packages/runtimes/ai-agent/1.20.0"),
            exe: Path::new("/var/lib/rast/packages/runtimes/ai-agent/1.20.0/bin/x"),
        });
        for property in [
            "MemoryHigh=1843M",
            "MemoryMax=2048M",
            "CPUQuota=200%",
            "TasksMax=infinity",
        ] {
            assert!(argv.iter().any(|a| a == property), "{property}: {argv:?}");
        }
    }

    #[test]
    fn an_app_that_declares_sessions_gains_one_bind() {
        let root = Root::new("sessions-bind");
        let (apps, host) = apps_in(&root);
        let argv_of = |start: &Start<'_>| {
            apps.unit_argv(&UnitSpec {
                start,
                user: "rast-app-agent",
                version_dir: Path::new("/var/lib/rast/packages/runtimes/ai-agent/1.20.0"),
                exe: Path::new("/var/lib/rast/packages/runtimes/ai-agent/1.20.0/bin/x"),
            })
        };
        let mut start = start_action("agent");
        let without = argv_of(&start);
        assert!(!without.iter().any(|a| a.contains("/sessions")));
        start.sessions = true;
        let with = argv_of(&start);
        let extra: Vec<&String> = with.iter().filter(|a| !without.contains(a)).collect();
        assert_eq!(extra.len(), 1, "{extra:?}");
        assert!(
            extra[0].starts_with("BindPaths=-") && extra[0].ends_with("/apps/agent/sessions"),
            "{extra:?}"
        );
        // The same property without a `-` would stop the unit when the
        // folder is missing; `start` makes the folder first, root-owned,
        // closed to everyone's writes.
        let _ = host;
        prepare(&apps, "agent");
        apps.sessions_folder("agent").unwrap();
        let folder = root.path("data/apps/agent/sessions");
        assert_eq!(mode(&folder), 0o711);
        assert_eq!(fs::metadata(&folder).unwrap().uid(), euid());
        // Again: nothing changes.
        apps.sessions_folder("agent").unwrap();
    }

    #[test]
    fn env_file_cannot_gain_lines() {
        let token = Token::new("0f".repeat(32)).unwrap();
        let env = AppEnv::new(BTreeMap::from([
            (
                "RAST_A_CLIENT_ID".to_string(),
                "abc.DEF_1~+/=:-".to_string(),
            ),
            ("RAST_A_CLIENT_SECRET".to_string(), "x".repeat(1024)),
        ]))
        .unwrap();
        let text = env_file(&token, &env);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "{text}");
        assert_eq!(lines[0], format!("RAST_APP_TOKEN={}", token.as_str()));
        assert_eq!(lines[1], "RAST_A_CLIENT_ID=abc.DEF_1~+/=:-");
        assert!(text.ends_with('\n') && !text.contains("\n\n"));
        // Values that could add a line, a variable or an expansion do not
        // make an `AppEnv`.
        for value in [
            "a\nB=1", "a\rB=1", "a\"b", "a'b", "a$b", "a\\b", "a b", "a\tb", "a#b", "a%b", "a`b",
            "a;b", "a\0b", "",
        ] {
            let vars = BTreeMap::from([("RAST_A_CLIENT_ID".to_string(), value.to_string())]);
            assert!(AppEnv::new(vars).is_err(), "{value:?}");
        }
        for name in [
            "PATH",
            "RAST_APP_TOKEN",
            "RAST_A_CLIENT_ID\nX",
            "RAST_a_CLIENT_ID",
            "A=B",
        ] {
            let vars = BTreeMap::from([(name.to_string(), "x".to_string())]);
            assert!(AppEnv::new(vars).is_err(), "{name:?}");
        }
    }

    /// An installed package: `data/packages/runtimes/<package>/<version>/bin/<name>`.
    fn install(root: &Root, version: &str) -> PathBuf {
        let dir = root.path("data/packages/runtimes/ai-agent").join(version);
        fs::create_dir_all(dir.join("bin")).unwrap();
        let exe = dir.join("bin/rast-ai-agent");
        fs::write(&exe, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    fn resolve(apps: &Apps, exe: &str) -> Result<(PathBuf, PathBuf), Refusal> {
        apps.executable(
            &PackageId::new("ai-agent").unwrap(),
            &VersionText::new("1.20.0").unwrap(),
            &Executable::new(exe).unwrap(),
        )
    }

    #[test]
    fn executable_must_live_in_its_version_folder() {
        let root = Root::new("exe");
        let (apps, _) = apps_in(&root);
        let dir = install(&root, "1.20.0");
        let folder = fs::canonicalize(&dir).unwrap();
        let (found_dir, exe) = resolve(&apps, "bin/rast-ai-agent").unwrap();
        assert_eq!(found_dir, folder);
        assert_eq!(exe, folder.join("bin/rast-ai-agent"));

        // A link inside the folder is followed to its target inside it.
        std::os::unix::fs::symlink("rast-ai-agent", dir.join("bin/alias")).unwrap();
        assert_eq!(resolve(&apps, "bin/alias").unwrap().1, exe);
        // A link out of it is refused, whatever it leads to.
        std::os::unix::fs::symlink("/bin/sh", dir.join("bin/out")).unwrap();
        std::os::unix::fs::symlink("../../../../../..", dir.join("bin/up")).unwrap();
        for bad in ["bin/out", "bin/up", "bin/up/bin/sh"] {
            let error = resolve(&apps, bad).unwrap_err();
            assert!(
                matches!(error.code, "unsafe" | "not_installed"),
                "{bad}: {} {}",
                error.code,
                error.message
            );
        }
        // Missing programs and folders.
        assert_eq!(
            resolve(&apps, "bin/none").unwrap_err().code,
            "not_installed"
        );
        let error = apps
            .executable(
                &PackageId::new("ai-agent").unwrap(),
                &VersionText::new("9.9.9").unwrap(),
                &Executable::new("bin/rast-ai-agent").unwrap(),
            )
            .unwrap_err();
        assert_eq!(error.code, "not_installed");
        // A version folder that is a link out of the data folder.
        std::os::unix::fs::symlink("/usr", dir.parent().unwrap().join("2.0.0")).unwrap();
        let error = apps
            .executable(
                &PackageId::new("ai-agent").unwrap(),
                &VersionText::new("2.0.0").unwrap(),
                &Executable::new("bin/env").unwrap(),
            )
            .unwrap_err();
        assert_eq!(error.code, "unsafe", "{}", error.message);
        // A folder is no program.
        assert_eq!(resolve(&apps, "bin").unwrap_err().code, "unsafe");

        // Modes: closed to writes of group and others, runnable by others.
        let exe_path = dir.join("bin/rast-ai-agent");
        for (set, why) in [
            (0o775, "group writable"),
            (0o757, "world writable"),
            (0o700, "not runnable by others"),
        ] {
            fs::set_permissions(&exe_path, fs::Permissions::from_mode(set)).unwrap();
            assert_eq!(
                resolve(&apps, "bin/rast-ai-agent").unwrap_err().code,
                "unsafe",
                "{why}"
            );
        }
        fs::set_permissions(&exe_path, fs::Permissions::from_mode(0o755)).unwrap();
        // Every folder on the way, up to the data folder.
        for open in [
            dir.join("bin"),
            dir.clone(),
            dir.parent().unwrap().to_path_buf(),
            root.path("data/packages"),
            root.path("data"),
        ] {
            let before = mode(&open);
            fs::set_permissions(&open, fs::Permissions::from_mode(0o777)).unwrap();
            assert_eq!(
                resolve(&apps, "bin/rast-ai-agent").unwrap_err().code,
                "unsafe",
                "{}",
                open.display()
            );
            fs::set_permissions(&open, fs::Permissions::from_mode(before)).unwrap();
        }
        assert!(resolve(&apps, "bin/rast-ai-agent").is_ok());

        // An owner that is neither RAST nor root.
        let mut other = settings(&root);
        other.rast_uid = euid().wrapping_add(1);
        let apps = Apps::new(Box::new(FakeHost::default()), other).unwrap();
        let error = resolve(&apps, "bin/rast-ai-agent").unwrap_err();
        assert_eq!(error.code, "unsafe");
        assert!(error.message.contains("belong"), "{}", error.message);
    }

    #[test]
    fn start_writes_the_secret_files_and_stop_removes_them() {
        let root = Root::new("start");
        let (apps, host) = apps_in(&root);
        install(&root, "1.20.0");
        let start = start_action("agent");
        let to_action = |s: &Start<'_>| AppAction::Start {
            app: s.app.clone(),
            package: s.package.clone(),
            version: s.version.clone(),
            executable: s.executable.clone(),
            rast_version: s.rast_version.clone(),
            host_api: s.host_api,
            token: s.token.clone(),
            rust_log: s.rust_log.cloned(),
            env: s.env.clone(),
            sessions: s.sessions,
            limits: s.limits,
            outlives_rast: s.outlives_rast,
        };
        // Not prepared: refused before anything runs.
        let error = apps.serve(to_action(&start)).unwrap_err();
        assert_eq!(error.code, "no_user");
        prepare(&apps, "agent");
        host.0.lock().unwrap().calls.clear();
        host.0
            .lock()
            .unwrap()
            .shown
            .insert("MainPID".into(), "4242".into());
        let answer = apps.serve(to_action(&start)).unwrap();
        assert_eq!(answer["unit"], "rast-app-agent.service");
        assert_eq!(answer["pid"], 4242);
        let run = root.path("run/agent");
        assert_eq!(mode(&root.path("run")), 0o700);
        assert_eq!(mode(&run), 0o700);
        assert_eq!(mode(&run.join("env")), 0o400);
        assert_eq!(mode(&run.join("token")), 0o400);
        assert_eq!(
            fs::read_to_string(run.join("token")).unwrap(),
            start.token.as_str()
        );
        let env = fs::read_to_string(run.join("env")).unwrap();
        assert!(env.contains("RAST_ANTIGRAVITY_CLIENT_SECRET=s3cr3t-value\n"));
        let calls = host.calls();
        let words: Vec<String> = calls
            .iter()
            .map(|c| c[..2.min(c.len())].join(" "))
            .collect();
        // The old unit goes first, then the new one starts.
        let stop = words
            .iter()
            .position(|w| w == "/usr/bin/systemctl stop")
            .unwrap();
        let reset = words
            .iter()
            .position(|w| w == "/usr/bin/systemctl reset-failed")
            .unwrap();
        let run_at = words
            .iter()
            .position(|w| w == "/usr/bin/systemd-run --quiet")
            .unwrap();
        assert!(stop < reset && reset < run_at, "{words:?}");
        for call in &calls {
            let line = call.join(" ");
            assert!(!line.contains("s3cr3t") && !line.contains(start.token.as_str()));
        }
        // Started again: the files are replaced, not appended to.
        apps.serve(to_action(&start)).unwrap();
        assert_eq!(fs::read_to_string(run.join("env")).unwrap(), env);

        host.0
            .lock()
            .unwrap()
            .shown
            .insert("ActiveState".into(), "active".into());
        let answer = apps.serve(AppAction::Stop { app: app("agent") }).unwrap();
        assert_eq!(answer["was"], "active");
        assert!(!run.exists(), "no secret files after a stop");
        // A systemd-run that fails leaves no files either.
        host.0
            .lock()
            .unwrap()
            .statuses
            .insert("/usr/bin/systemd-run --quiet".into(), 1);
        let error = apps.serve(to_action(&start)).unwrap_err();
        assert_eq!(error.code, "failed");
        assert!(!run.exists());
        // A unit that will not stop is an error and keeps the files.
        host.0.lock().unwrap().statuses.clear();
        apps.serve(to_action(&start)).unwrap();
        host.0
            .lock()
            .unwrap()
            .statuses
            .insert("/usr/bin/systemctl stop".into(), 1);
        assert_eq!(
            apps.serve(AppAction::Stop { app: app("agent") })
                .unwrap_err()
                .code,
            "failed"
        );
        assert!(run.join("token").exists());
    }

    #[test]
    fn status_maps_unit_states() {
        let text = "\
Id=rast-app-agent.service
ActiveState=active
SubState=running
MainPID=12345
NRestarts=0
ExecMainCode=0
ExecMainStatus=0
StateChangeTimestamp=@1764950000

Id=rast-app-rastweb.service
ActiveState=activating
SubState=auto-restart
MainPID=0
NRestarts=3
ExecMainCode=1
ExecMainStatus=1
StateChangeTimestamp=@1764950100

Id=rast-app-killed.service
ActiveState=failed
SubState=failed
MainPID=0
NRestarts=6
ExecMainCode=2
ExecMainStatus=9
StateChangeTimestamp=@1764950200

Id=rast-app-idle.service
ActiveState=inactive
SubState=dead
MainPID=0
NRestarts=0
ExecMainCode=0
ExecMainStatus=0
StateChangeTimestamp=

Id=rast-app-Bad_Name.service
ActiveState=active
SubState=running

Id=rast-app-.service
ActiveState=active
SubState=running

Id=other.service
ActiveState=active
SubState=running
";
        let states = parse_show(text);
        let names: Vec<&str> = states.iter().map(|s| s.app.as_str()).collect();
        assert_eq!(names, ["agent", "rastweb", "killed", "idle"]);
        assert_eq!(
            states[0],
            UnitState {
                app: "agent".into(),
                active: "active".into(),
                sub: "running".into(),
                pid: Some(12345),
                restarts: 0,
                since: Some(1_764_950_000_000),
                exit: None,
            }
        );
        assert_eq!(states[1].sub, "auto-restart");
        assert_eq!(states[1].pid, None);
        assert_eq!(states[1].restarts, 3);
        assert_eq!(states[1].exit.as_deref(), Some("exit status 1"));
        assert_eq!(states[2].exit.as_deref(), Some("signal KILL"));
        assert_eq!(states[3].since, None);
        assert_eq!(states[3].exit, None);

        // Journal lines: the last 3, control characters and escapes gone,
        // cut at 240 characters.
        let raw = format!(
            "one\n\u{1b}[31mtwo\u{1b}[0m\nthree\u{7}\n{}\n\nfive\n",
            "x".repeat(300)
        );
        let lines = journal_lines_from(raw.as_bytes());
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "three");
        assert_eq!(lines[1].len(), 240);
        assert_eq!(lines[2], "five");

        // Through the helper: running units carry no journal lines, others
        // their last lines.
        let root = Root::new("status");
        let (apps, host) = apps_in(&root);
        {
            let mut fake = host.0.lock().unwrap();
            fake.status_text = text.to_string();
            fake.journal = "boom\n".into();
        }
        let answer = apps.serve(AppAction::Status {}).unwrap();
        let listed = answer["apps"].as_array().unwrap();
        assert_eq!(listed.len(), 4);
        assert_eq!(listed[0]["app"], "agent");
        assert_eq!(listed[0]["lines"], json!([]));
        assert_eq!(listed[0]["pid"], 12345);
        assert_eq!(listed[1]["lines"], json!(["boom"]));
        assert_eq!(listed[1]["exit"], "exit status 1");
        assert_eq!(listed[1]["restarts"], 3);
        let shown = host
            .calls()
            .into_iter()
            .find(|c| c.get(1).is_some_and(|a| a == "show"))
            .unwrap();
        assert_eq!(shown.last().unwrap(), "rast-app-*.service");
        assert!(shown[2].contains("StateChangeTimestamp"));
    }

    #[test]
    fn open_socket_opens_one_socket_of_the_apps_user() {
        let root = Root::new("sock");
        let (apps, _host) = apps_in(&root);
        prepare(&apps, "agent");
        let dir = root.path("data/apps/agent/app");
        let sock = dir.join("app.sock");
        let _listener = UnixListener::bind(&sock).unwrap();
        fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();
        let open = |apps: &Apps| apps.serve(AppAction::OpenSocket { app: app("agent") });
        assert_eq!(open(&apps).unwrap()["changed"], true);
        assert_eq!(mode(&sock), 0o660);
        assert_eq!(open(&apps).unwrap()["changed"], false);
        // 0770 stays as it is.
        fs::set_permissions(&sock, fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(open(&apps).unwrap()["changed"], false);
        assert_eq!(mode(&sock), 0o770);

        // A plain file, a link, and a socket of another owner are refused.
        fs::remove_file(&sock).unwrap();
        fs::write(&sock, b"x").unwrap();
        fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(open(&apps).unwrap_err().code, "unsafe");
        assert_eq!(mode(&sock), 0o600);
        fs::remove_file(&sock).unwrap();
        let target = root.path("data/target.sock");
        let _other = UnixListener::bind(&target).unwrap();
        fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, &sock).unwrap();
        assert!(open(&apps).is_err());
        assert_eq!(mode(&target), 0o600, "the link's target is untouched");
        fs::remove_file(&sock).unwrap();
        // A socket owned by someone else.
        let mut other = settings(&root);
        other.rast_uid = euid();
        let host = FakeHost::default();
        let mut account = account("agent");
        account.uid = euid().wrapping_add(1);
        host.add(account);
        let strange = Apps::new(Box::new(host), other).unwrap();
        let _again = UnixListener::bind(&sock).unwrap();
        fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            strange
                .serve(AppAction::OpenSocket { app: app("agent") })
                .unwrap_err()
                .code,
            "unsafe"
        );
        assert_eq!(mode(&sock), 0o600);
        // No user, no socket.
        let (empty, _) = apps_in(&Root::new("sock-none"));
        assert_eq!(
            empty
                .serve(AppAction::OpenSocket { app: app("agent") })
                .unwrap_err()
                .code,
            "no_user"
        );
    }
    /// A throwaway app on this machine: a real user, real folders, a real
    /// transient unit. Needs root and touches nothing of the real RAST
    /// (its own data folder under /opt, its own secrets folder under /run, a
    /// unit of its own to bind to):
    /// `sudo target/debug/deps/rast-… --ignored live_app_unit_on_this_server`.
    #[test]
    #[ignore = "needs root: creates a user, folders and transient units, then removes them"]
    fn live_app_unit_on_this_server() {
        use std::os::unix::process::CommandExt;

        assert_eq!(euid(), 0, "run this test as root");
        const APP: &str = "hwtest";
        const USER: &str = "rast-app-hwtest";
        const PEER: &str = "rast-livetest-peer";
        let pid = std::process::id();
        let base = PathBuf::from(format!("/opt/rast-pkgusers-live-{pid}"));
        let run_dir = PathBuf::from(format!("/run/rast-apps-livetest-{pid}"));

        fn run(argv: &[&str]) -> (i32, String) {
            let out = Command::new(argv[0])
                .args(&argv[1..])
                .env_clear()
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&out.stderr));
            (out.status.code().unwrap_or(-1), text)
        }

        /// Takes everything the test made away again, also after a failure.
        struct Cleanup {
            base: PathBuf,
            run_dir: PathBuf,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = run(&["/usr/bin/systemctl", "stop", "rast-app-hwtest.service"]);
                let _ = run(&[
                    "/usr/bin/systemctl",
                    "reset-failed",
                    "rast-app-hwtest.service",
                ]);
                let _ = run(&["/usr/bin/systemctl", "stop", "rast-livetest-peer.service"]);
                let _ = run(&[
                    "/usr/bin/systemctl",
                    "reset-failed",
                    "rast-livetest-peer.service",
                ]);
                let mount = self.base.join("data/apps/hwtest/data/mnt");
                let _ = run(&["/usr/bin/umount", "-l", &mount.display().to_string()]);
                let _ = run(&["/usr/sbin/userdel", "rast-app-hwtest"]);
                let _ = fs::remove_dir_all(&self.run_dir);
                let _ = fs::remove_dir_all(&self.base);
            }
        }
        // A leftover user from an earlier failed run would be adopted: say so.
        assert!(
            SystemHost.account(USER).is_none(),
            "{USER} exists already: remove it first (userdel {USER})"
        );
        let _cleanup = Cleanup {
            base: base.clone(),
            run_dir: run_dir.clone(),
        };
        let wait = |what: &str, secs: u64, mut done: Box<dyn FnMut() -> bool>| {
            let until = Instant::now() + Duration::from_secs(secs);
            while !done() {
                assert!(Instant::now() < until, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(100));
            }
        };

        let rast = passwd_by_name("rast").expect("the rast account (only its ids are used)");
        let data_dir = base.join("data");
        fs::create_dir_all(data_dir.join("packages/runtimes/hwpkg/1.0.0/bin")).unwrap();
        for dir in [&base, &data_dir] {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        // Things the real data folder holds and the unit must not see.
        fs::write(data_dir.join("rast.db"), b"database").unwrap();
        fs::write(data_dir.join("secret.key"), b"key").unwrap();
        fs::set_permissions(
            data_dir.join("secret.key"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();

        // The program: a Python script that reports what it sees, listens on
        // `app.sock` and connects to `host.sock`.
        let version_dir = data_dir.join("packages/runtimes/hwpkg/1.0.0");
        let script = format!(
            r#"#!/usr/bin/python3
import json, os, socket, time
data = os.environ["RAST_APP_DATA"]
data_dir = os.path.dirname(os.path.dirname(os.path.dirname(data)))
def ls(path):
    try:
        return sorted(os.listdir(path))
    except Exception as e:
        return "ERR " + type(e).__name__
def read(path):
    try:
        return open(path).read()
    except Exception as e:
        return "ERR " + type(e).__name__
report = {{
    "uid": os.getuid(), "gid": os.getgid(), "groups": os.getgroups(),
    "cwd": os.getcwd(), "home": os.environ.get("HOME"),
    "env_token": os.environ.get("RAST_APP_TOKEN"),
    "env_client": os.environ.get("RAST_TESTING_CLIENT_SECRET"),
    "credential": read(os.environ.get("CREDENTIALS_DIRECTORY", "/nonexistent") + "/rast-app-token"),
    "data_dir": ls(data_dir), "apps": ls(data_dir + "/apps"), "app_dir": ls(data_dir + "/apps/hwtest"),
    "rast_db": read(data_dir + "/rast.db"), "secret": read(data_dir + "/secret.key"),
    "run_apps": ls("{run}"), "run_terminal": ls("/run/rast-terminal"), "etc_rast": ls("/etc/rast"),
    "procs": len([p for p in os.listdir("/proc") if p.isdigit()]),
    "tmp_is_private": ls("/tmp"),
    "write_host": "ok" if os.access(data_dir + "/apps/hwtest/host", os.W_OK) else "no",
    "write_version": "ok" if os.access("{version}", os.W_OK) else "no",
    "write_usr": "ok" if os.access("/usr", os.W_OK) else "no",
    "can_ptrace_init": read("/proc/1/environ"),
}}
# Like the real packages: a restart by systemd finds the old socket.
try:
    os.unlink(os.environ["RAST_APP_SOCKET"])
except FileNotFoundError:
    pass
srv = socket.socket(socket.AF_UNIX)
srv.bind(os.environ["RAST_APP_SOCKET"])
srv.listen(5)
host = socket.socket(socket.AF_UNIX)
host.connect(os.environ["RAST_HOST_SOCKET"])
host.send(b"hello from " + str(os.getpid()).encode())
report["host"] = "connected"
open(data + "/report.json", "w").write(json.dumps(report))
while True:
    c, _ = srv.accept()
    c.send(b"pong")
    c.close()
"#,
            run = run_dir.display(),
            version = version_dir.display(),
        );
        let exe = version_dir.join("bin/serve");
        fs::write(&exe, script).unwrap();
        for dir in [
            data_dir.join("packages"),
            data_dir.join("packages/runtimes"),
            data_dir.join("packages/runtimes/hwpkg"),
            version_dir.clone(),
            version_dir.join("bin"),
        ] {
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();

        // The app's data before the helper's first look: RAST's own user owns
        // it, and it holds a link out, a hard link to a RAST file, a FIFO, a
        // socket and another mount.
        let data = data_dir.join("apps/hwtest/data");
        fs::create_dir_all(data.join("sub")).unwrap();
        fs::write(data.join("agent.db"), b"db").unwrap();
        fs::write(data.join("sub/deep"), b"deep").unwrap();
        let outside = base.join("rast-owned-file");
        fs::write(&outside, b"belongs to rast").unwrap();
        std::os::unix::fs::chown(&outside, Some(rast.uid), Some(rast.gid)).unwrap();
        fs::hard_link(&outside, data.join("linked")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", data.join("to-passwd")).unwrap();
        let fifo = CString::new(data.join("fifo").as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let _old_socket = UnixListener::bind(data.join("sub/old.sock")).unwrap();
        fs::create_dir_all(base.join("mount-src")).unwrap();
        // RAST's own, so the mount (not the owner) is why it is skipped.
        std::os::unix::fs::chown(base.join("mount-src"), Some(rast.uid), Some(rast.gid)).unwrap();
        fs::write(base.join("mount-src/inside"), b"other file system").unwrap();
        // Someone else's file: left alone.
        fs::write(data.join("root-file"), b"root's").unwrap();
        fs::create_dir_all(data.join("mnt")).unwrap();
        let (code, text) = run(&[
            "/usr/bin/mount",
            "--bind",
            &base.join("mount-src").display().to_string(),
            &data.join("mnt").display().to_string(),
        ]);
        assert_eq!(code, 0, "{text}");
        let apps_dir = data_dir.join("apps");
        let app_dir = apps_dir.join("hwtest");
        for path in [&apps_dir, &app_dir, &data] {
            std::os::unix::fs::chown(path, Some(rast.uid), Some(rast.gid)).unwrap();
        }
        for entry in ["agent.db", "sub", "sub/deep", "fifo", "sub/old.sock"] {
            std::os::unix::fs::chown(data.join(entry), Some(rast.uid), Some(rast.gid)).unwrap();
        }
        std::os::unix::fs::lchown(data.join("to-passwd"), Some(rast.uid), Some(rast.gid)).unwrap();
        let old_top_socket = UnixListener::bind(app_dir.join("app.sock")).unwrap();
        drop(old_top_socket);

        // A unit of its own to bind the app to.
        let (code, text) = run(&[
            SYSTEMD_RUN,
            "--quiet",
            &format!("--unit={PEER}"),
            "--service-type=simple",
            "/bin/sleep",
            "600",
        ]);
        assert_eq!(code, 0, "{text}");

        let apps = Apps::new(
            Box::new(SystemHost),
            Settings {
                data_dir: data_dir.clone(),
                storage_dir: base.join("storage"),
                run_dir: run_dir.clone(),
                rast_uid: rast.uid,
                rast_gid: rast.gid,
                rules: Rules {
                    uid_max: SYSTEM_UID_MAX,
                    not_uid: rast.uid,
                },
                peer_unit: format!("{PEER}.service"),
            },
        )
        .unwrap();

        // prepare: the user, the folders, the hand-over.
        let prepared = prepare(&apps, APP);
        assert_eq!(prepared["created"], true);
        assert_eq!(prepared["migrated"], true);
        assert_eq!(prepared["user"], USER);
        let uid = prepared["uid"].as_u64().unwrap() as u32;
        let gid = prepared["gid"].as_u64().unwrap() as u32;
        assert!(uid < 1000 && uid != 0 && uid != rast.uid);
        let account = SystemHost.account(USER).unwrap();
        assert_eq!(account.comment, "RAST app hwtest");
        assert!(account.shell.ends_with("nologin"));
        assert_eq!(account.group.as_deref(), Some(USER));
        let (_, groups) = run(&["/usr/bin/id", "-G", USER]);
        assert_eq!(groups.trim(), gid.to_string(), "no other groups");
        let skipped = prepared["skipped"].to_string();
        assert!(skipped.contains("linked (more than one link)"), "{skipped}");
        assert!(skipped.contains("mnt (another mount)"), "{skipped}");
        assert!(skipped.contains("root-file (another owner)"), "{skipped}");
        let owner = |path: &Path| {
            let meta = fs::symlink_metadata(path).unwrap();
            (meta.uid(), meta.gid(), meta.mode() & 0o7777)
        };
        assert_eq!(owner(&apps_dir), (rast.uid, rast.gid, 0o751));
        assert_eq!(owner(&app_dir), (rast.uid, rast.gid, 0o711));
        assert_eq!(owner(&data), (uid, gid, 0o700));
        assert_eq!(owner(&app_dir.join("app")), (uid, rast.gid, 0o2750));
        assert_eq!(owner(&app_dir.join("host")), (rast.uid, gid, 0o2750));
        assert_eq!(owner(&data.join("agent.db")).0, uid);
        assert_eq!(owner(&data.join("sub/deep")).0, uid);
        assert_eq!(owner(&data.join("sub")).0, uid);
        assert_eq!(owner(&data.join("fifo")).0, uid);
        assert_eq!(owner(&data.join("sub/old.sock")).0, uid);
        assert_eq!(owner(&data.join("to-passwd")).0, uid, "the link itself");
        assert_eq!(owner(Path::new("/etc/passwd")).0, 0, "what it points to");
        assert_eq!(
            owner(&data.join("root-file")).0,
            0,
            "someone else's file stays theirs"
        );
        assert_eq!(
            owner(&outside).0,
            rast.uid,
            "the hard-linked file stays RAST's"
        );
        assert_eq!(
            owner(&data.join("mnt/inside")).0,
            0,
            "another file system untouched"
        );
        assert!(!app_dir.join("app.sock").exists(), "the old socket is gone");
        // Again: nothing to do, nothing changes.
        let again = prepare(&apps, APP);
        assert_eq!(
            (again["created"].clone(), again["migrated"].clone()),
            (json!(false), json!(false))
        );
        let (code, text) = run(&["/usr/bin/umount", &data.join("mnt").display().to_string()]);
        assert_eq!(code, 0, "{text}");

        // RAST's side of the host socket: it listens, the package connects.
        let host_sock = app_dir.join("host/host.sock");
        let listener = UnixListener::bind(&host_sock).unwrap();
        std::os::unix::fs::chown(&host_sock, Some(rast.uid), Some(gid)).unwrap();
        fs::set_permissions(&host_sock, fs::Permissions::from_mode(0o660)).unwrap();
        listener.set_nonblocking(true).unwrap();

        // start.
        let token = "ab".repeat(32);
        let action = |token: &str| AppAction::Start {
            app: app(APP),
            package: PackageId::new("hwpkg").unwrap(),
            version: VersionText::new("1.0.0").unwrap(),
            executable: Executable::new("bin/serve").unwrap(),
            rast_version: VersionText::new("0.12.0").unwrap(),
            host_api: HostApi::new(11).unwrap(),
            token: Token::new(token).unwrap(),
            rust_log: Some(RustLog::new("info").unwrap()),
            env: AppEnv::new(BTreeMap::from([(
                "RAST_TESTING_CLIENT_SECRET".to_string(),
                "client-secret-value".to_string(),
            )]))
            .unwrap(),
            sessions: false,
            limits: crate::resources::Limits::NONE,
            outlives_rast: false,
        };
        let started = apps.serve(action(&token)).unwrap();
        assert_eq!(started["unit"], "rast-app-hwtest.service");
        let main_pid = started["pid"].as_u64().expect("a main pid");
        let (_, owner_of) = run(&["/usr/bin/ps", "-o", "user=", "-p", &main_pid.to_string()]);
        assert_eq!(owner_of.trim(), USER, "the server runs as its user");
        let report_path = data.join("report.json");
        wait("the app's report", 20, {
            let report_path = report_path.clone();
            Box::new(move || report_path.exists())
        });
        let report: Value =
            serde_json::from_str(&fs::read_to_string(&report_path).unwrap()).unwrap();
        assert_eq!(
            (report["uid"].as_u64(), report["gid"].as_u64()),
            (Some(uid as u64), Some(gid as u64))
        );
        let groups = report["groups"].to_string();
        assert!(!groups.contains(&rast.gid.to_string()), "{groups}");
        assert_eq!(report["cwd"], data.display().to_string());
        assert_eq!(report["home"], data.display().to_string());
        assert_eq!(
            report["env_token"], token,
            "the env var stays for old packages"
        );
        assert_eq!(report["credential"], token, "the credential is there too");
        assert_eq!(report["env_client"], "client-secret-value");
        assert_eq!(report["data_dir"], json!(["apps", "packages"]), "{report}");
        assert_eq!(report["apps"], json!(["hwtest"]));
        assert_eq!(report["app_dir"], json!(["app", "data", "host"]));
        for hidden in ["rast_db", "secret", "can_ptrace_init"] {
            assert!(
                report[hidden].as_str().unwrap().starts_with("ERR"),
                "{hidden}: {report}"
            );
        }
        for hidden in ["run_apps", "run_terminal", "etc_rast"] {
            let listing = report[hidden].to_string();
            assert!(
                listing.contains("ERR") || listing == "[]",
                "{hidden}: {listing}"
            );
            assert!(
                !listing.contains("helper.sock") && !listing.contains("hwtest"),
                "{hidden}: {listing}"
            );
        }
        assert!(
            report["procs"].as_u64().unwrap() <= 3,
            "other processes are out of sight: {report}"
        );
        assert_eq!(report["tmp_is_private"], json!([]), "{report}");
        for no_write in ["write_host", "write_version", "write_usr"] {
            assert_eq!(report[no_write], "no", "{no_write}");
        }
        assert_eq!(report["host"], "connected");
        // host.sock connects, and the package's bytes arrive.
        let hello = {
            let until = Instant::now() + Duration::from_secs(5);
            loop {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let mut buf = [0u8; 64];
                        let n = io::Read::read(&mut stream, &mut buf).unwrap();
                        break String::from_utf8_lossy(&buf[..n]).into_owned();
                    }
                    Err(_) if Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(50))
                    }
                    Err(error) => panic!("host.sock never connected: {error}"),
                }
            }
        };
        assert!(hello.starts_with("hello from "), "{hello}");
        // app.sock: the package's, group rast, reachable by RAST's group.
        let app_sock = app_dir.join("app/app.sock");
        let (sock_uid, sock_gid, sock_mode) = owner(&app_sock);
        // Python binds with 0777 and the unit's umask 0007: 0770 (a package
        // that sets 0660 itself gets that).
        assert!(matches!(sock_mode, 0o660 | 0o770), "{sock_mode:o}");
        assert_eq!((sock_uid, sock_gid), (uid, rast.gid));
        let reached = Command::new("/usr/bin/python3")
            .args(["-I", "-c", "import socket,sys\ns=socket.socket(socket.AF_UNIX)\ns.connect(sys.argv[1])\nprint(s.recv(8).decode())"])
            .arg(&app_sock)
            .env_clear()
            .uid(rast.uid)
            .gid(rast.gid)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&reached.stdout).trim(),
            "pong",
            "{reached:?}"
        );
        // Another account is not let in (the folder is closed to others).
        let other = Command::new("/usr/bin/python3")
            .args([
                "-I",
                "-c",
                "import socket,sys\ns=socket.socket(socket.AF_UNIX)\ns.connect(sys.argv[1])",
            ])
            .arg(&app_sock)
            .env_clear()
            .uid(65534)
            .gid(65534)
            .output()
            .unwrap();
        assert!(!other.status.success(), "nobody reached app.sock");
        assert_eq!(
            apps.serve(AppAction::OpenSocket { app: app(APP) }).unwrap()["changed"],
            false
        );

        // No secret in the unit's properties.
        let (_, shown) = run(&[
            "/usr/bin/systemctl",
            "show",
            "rast-app-hwtest.service",
            "--property=Environment,ExecStart,EnvironmentFiles,LoadCredential,User,BindsTo,Restart,MemoryMax",
        ]);
        assert!(
            shown.contains("User=rast-app-hwtest") && shown.contains("MemoryMax=infinity"),
            "{shown}"
        );
        for secret in [&token[..], "client-secret-value"] {
            assert!(!shown.contains(secret), "{secret} is in the unit: {shown}");
        }
        let (_, all) = run(&["/usr/bin/systemctl", "show", "rast-app-hwtest.service"]);
        for secret in [&token[..], "client-secret-value"] {
            assert!(
                !all.contains(secret),
                "{secret} is in the unit's properties"
            );
        }
        assert_eq!(owner(&run_dir.join("hwtest/env")), (0, 0, 0o400));
        assert_eq!(owner(&run_dir.join("hwtest/token")), (0, 0, 0o400));

        // status: running, then a kill: systemd starts it again with the
        // files still there.
        let listed = apps.serve(AppAction::Status {}).unwrap();
        let entry = listed["apps"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["app"] == APP)
            .expect("listed");
        assert_eq!(
            (entry["active"].as_str(), entry["sub"].as_str()),
            (Some("active"), Some("running"))
        );
        assert_eq!(entry["pid"].as_u64(), Some(main_pid));
        let _ = fs::remove_file(&report_path);
        let (code, text) = run(&["/usr/bin/kill", "-KILL", &main_pid.to_string()]);
        assert_eq!(code, 0, "{text}");
        wait("systemd's restart", 20, {
            let report_path = report_path.clone();
            Box::new(move || report_path.exists())
        });
        let listed = apps.serve(AppAction::Status {}).unwrap();
        let entry = &listed["apps"][0];
        assert!(entry["restarts"].as_u64().unwrap() >= 1, "{entry}");
        assert_ne!(entry["pid"].as_u64(), Some(main_pid));

        // The unit stops when what it is bound to stops.
        let (code, text) = run(&["/usr/bin/systemctl", "stop", &format!("{PEER}.service")]);
        assert_eq!(code, 0, "{text}");
        wait(
            "the bound unit to stop with its peer",
            20,
            Box::new(|| {
                run(&["/usr/bin/systemctl", "is-active", "rast-app-hwtest.service"])
                    .1
                    .trim()
                    != "active"
            }),
        );

        // stop: nothing left of the unit or the secret files.
        let stopped = apps.serve(AppAction::Stop { app: app(APP) }).unwrap();
        assert!(stopped["was"].is_string());
        assert!(
            !run_dir.join("hwtest").exists(),
            "no secret files after a stop"
        );
        let (_, listing) = run(&[
            "/usr/bin/systemctl",
            "list-units",
            "rast-app-hwtest*",
            "--all",
            "--no-legend",
        ]);
        assert!(listing.trim().is_empty(), "{listing}");
        assert!(!app_sock.exists(), "no stale socket");
    }
}
