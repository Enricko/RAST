//! RAST's own copy of NVIDIA's video libraries, kept root-owned under
//! `<data_dir>/hardware/nvidia/<version>/` (`docs/BROWSER-DESIGN.md`
//! §17.18.7).
//!
//! ```text
//! <data_dir>/hardware/                  root:root 0755
//! <data_dir>/hardware/nvidia/           root:root 0755
//! <data_dir>/hardware/nvidia/<v>/       root:root 0755
//!     libnvidia-encode.so.<v>  libnvidia-encode.so.1 -> libnvidia-encode.so.<v>
//!     libnvcuvid.so.<v>        libnvcuvid.so.1 -> libnvcuvid.so.<v>
//!     (libcuda.so.<v>, libnvidia-ptxjitcompiler.so.<v> and their .so.1 links)
//!     SHA256SUMS  source.json                                     root:root 0644
//! <data_dir>/hardware-downloads/        rast:rast 0700, empty between installs
//! ```
//!
//! The root helper writes the folder ([`NvidiaLibs::serve`]) and walks it
//! before every use ([`walk`]); RAST reads it for detection
//! ([`rast_folder`]). A walk goes below the data folder with `O_NOFOLLOW` at
//! each step: every folder is owned by root and writable by root only, and
//! inside only the listed regular files (root-owned, 0644) and the `.so.1`
//! links that name their sibling exist. Anything else leaves the folder
//! unused. Nothing here touches `/etc/ld.so.conf.d`: only RAST's NVENC probe
//! units see the folder, through `LD_LIBRARY_PATH` ([`library_dir`]).

use std::{
    collections::HashSet,
    ffi::CString,
    fs,
    io::{self, Read, Seek, Write},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    install::valid_version,
    makeself::{self, Arch, Frame, Lib, Want},
};

pub const HARDWARE_DIR: &str = "hardware";
pub const NVIDIA_DIR: &str = "nvidia";
pub const DOWNLOADS_DIR: &str = "hardware-downloads";
/// The most the downloaded `.run` may weigh.
pub const MAX_DOWNLOAD_BYTES: u64 = 768 * 1024 * 1024;
const SUMS_FILE: &str = "SHA256SUMS";
const SOURCE_FILE: &str = "source.json";
/// Left free beyond the libraries' own bytes.
const SPACE_MARGIN: u64 = 16 * 1024 * 1024;
const STAGING_PREFIX: &str = ".new-";
/// Entries looked at in one folder, and how deep a removal goes.
const MAX_NAMES: usize = 64;
const MAX_DEPTH: usize = 3;
/// The unpack unit's output, at most this long (the frame plus its lines).
const MAX_UNPACK_OUTPUT: u64 = makeself::MAX_KEPT_BYTES + 64 * 1024;

/// The data folder and the account that must own the folders below it:
/// root on a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataDir {
    pub path: PathBuf,
    pub owner: u32,
}

impl DataDir {
    /// The data folder of a server: its library folders belong to root.
    pub fn production(path: PathBuf) -> Self {
        Self { path, owner: 0 }
    }

    /// `<data_dir>/hardware/nvidia/<version>`.
    pub fn version_dir(&self, version: &str) -> PathBuf {
        self.path.join(HARDWARE_DIR).join(NVIDIA_DIR).join(version)
    }
}

/// What a walk found: the folder's version and which libraries it serves.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RastFolder {
    pub version: String,
    pub encode: bool,
    pub decode: bool,
    pub cuda: bool,
}

/// `LD_LIBRARY_PATH` values are made of these characters only and end in
/// `hardware/nvidia/<version>`.
pub fn valid_library_dir(dir: &str) -> bool {
    let Some(version) = dir.rsplit('/').next() else {
        return false;
    };
    dir.starts_with('/')
        && !dir.contains("..")
        && !dir.contains("//")
        && dir
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-'))
        && valid_version(version)
        && dir.ends_with(&format!("/{HARDWARE_DIR}/{NVIDIA_DIR}/{version}"))
}

// ------------------------------------------------------------ syscalls

fn cstring(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

fn owned(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new descriptor nobody else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// An empty file the helper alone holds: a memfd that accepts seals, else
/// (an old kernel) an unnamed root-owned file in the data folder.
fn sealed_copy(data_root: RawFd) -> io::Result<fs::File> {
    // SAFETY: a NUL terminated name and plain flags.
    let fd = unsafe {
        libc::memfd_create(
            c"rast-nvidia-installer".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if fd >= 0 {
        return Ok(fs::File::from(owned(fd)?));
    }
    let why = io::Error::last_os_error();
    if why.raw_os_error() != Some(libc::ENOSYS) && why.raw_os_error() != Some(libc::EPERM) {
        return Err(why);
    }
    // SAFETY: "." below a directory descriptor, an unnamed file.
    let fd = owned(unsafe {
        libc::openat(
            data_root,
            c".".as_ptr(),
            libc::O_TMPFILE | libc::O_RDWR | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    })?;
    Ok(fs::File::from(fd))
}

/// Locks the file's bytes: a memfd gets write, shrink and grow seals; an
/// unnamed file is opened again read-only (nobody else holds it).
fn seal(mut file: fs::File) -> io::Result<fs::File> {
    file.flush()?;
    // SAFETY: fcntl on a descriptor this function owns.
    let sealed = unsafe {
        libc::fcntl(
            file.as_raw_fd(),
            libc::F_ADD_SEALS,
            libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL,
        )
    };
    if sealed == 0 {
        file.rewind()?;
        return Ok(file);
    }
    let why = io::Error::last_os_error();
    if why.raw_os_error() != Some(libc::EINVAL) {
        return Err(why);
    }
    // Not a memfd: the unnamed file, read-only through /proc.
    let again = fs::OpenOptions::new()
        .read(true)
        .open(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
    Ok(again)
}

/// Free bytes for unprivileged writes on the disk of `fd`.
fn free_bytes(fd: RawFd) -> Option<u64> {
    // SAFETY: a zeroed statvfs is a valid out-parameter.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: fstatvfs fills the struct from a descriptor.
    if unsafe { libc::fstatvfs(fd, &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

/// Room for `needed` bytes (and a margin), or the sentence that says not.
fn check_space(free: Option<u64>, needed: u64) -> Result<(), String> {
    let needed = needed.saturating_add(SPACE_MARGIN);
    match free {
        Some(free) if free >= needed => Ok(()),
        Some(free) => Err(format!(
            "RAST's data folder needs {} MB free for the libraries; {} MB are free",
            needed.div_ceil(1024 * 1024),
            free / (1024 * 1024)
        )),
        None => Err("the free space in RAST's data folder is unknown".to_string()),
    }
}

const DIR_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

fn open_root(path: &Path) -> io::Result<OwnedFd> {
    let path = cstring(
        path.to_str()
            .ok_or_else(|| io::Error::from_raw_os_error(libc::EINVAL))?,
    )?;
    // SAFETY: a valid NUL terminated path.
    owned(unsafe { libc::open(path.as_ptr(), DIR_FLAGS) })
}

/// A folder `name` in `dir`; a link in its place is refused.
fn open_child(dir: RawFd, name: &str) -> io::Result<OwnedFd> {
    let name = cstring(name)?;
    // SAFETY: a NUL terminated name below a descriptor.
    owned(unsafe { libc::openat(dir, name.as_ptr(), DIR_FLAGS) })
}

fn fstat(fd: RawFd) -> io::Result<libc::stat> {
    // SAFETY: a zeroed stat is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstat fills the struct.
    if unsafe { libc::fstat(fd, &mut st) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st)
}

fn fstatat(dir: RawFd, name: &str) -> io::Result<libc::stat> {
    let name = cstring(name)?;
    // SAFETY: a zeroed stat is a valid out-parameter.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstatat fills the struct from a NUL terminated name.
    if unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st)
}

fn is_kind(st: &libc::stat, kind: libc::mode_t) -> bool {
    st.st_mode & libc::S_IFMT == kind
}

fn mkdirat(dir: RawFd, name: &str, mode: u32) -> io::Result<()> {
    let name = cstring(name)?;
    // SAFETY: a NUL terminated name below a descriptor.
    if unsafe { libc::mkdirat(dir, name.as_ptr(), mode as libc::mode_t) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn unlinkat(dir: RawFd, name: &str, flags: libc::c_int) -> io::Result<()> {
    let name = cstring(name)?;
    // SAFETY: a NUL terminated name below a descriptor.
    if unsafe { libc::unlinkat(dir, name.as_ptr(), flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn readlinkat(dir: RawFd, name: &str) -> io::Result<String> {
    let name = cstring(name)?;
    let mut buffer = vec![0u8; 512];
    // SAFETY: readlinkat writes at most `buffer.len()` bytes.
    let n = unsafe {
        libc::readlinkat(
            dir,
            name.as_ptr(),
            buffer.as_mut_ptr() as *mut libc::c_char,
            buffer.len(),
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n as usize == buffer.len() {
        return Err(io::Error::from_raw_os_error(libc::ENAMETOOLONG));
    }
    buffer.truncate(n as usize);
    String::from_utf8(buffer).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

fn symlinkat(target: &str, dir: RawFd, name: &str) -> io::Result<()> {
    let (target, name) = (cstring(target)?, cstring(name)?);
    // SAFETY: NUL terminated strings and a descriptor.
    if unsafe { libc::symlinkat(target.as_ptr(), dir, name.as_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn renameat(dir: RawFd, from: &str, to: &str) -> io::Result<()> {
    let (from, to) = (cstring(from)?, cstring(to)?);
    // SAFETY: NUL terminated names below one descriptor.
    if unsafe { libc::renameat(dir, from.as_ptr(), dir, to.as_ptr()) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn fchmod(fd: RawFd, mode: u32) -> io::Result<()> {
    // SAFETY: plain fchmod on a descriptor we own.
    if unsafe { libc::fchmod(fd, mode as libc::mode_t) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn fsync(fd: RawFd) -> io::Result<()> {
    // SAFETY: plain fsync on a descriptor we own.
    if unsafe { libc::fsync(fd) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// A new file `name` in `dir` (0644), never following a link, never
/// replacing a file.
fn create_file(dir: RawFd, name: &str, content: &[u8]) -> io::Result<()> {
    let c = cstring(name)?;
    // SAFETY: a NUL terminated name below a descriptor.
    let fd = owned(unsafe {
        libc::openat(
            dir,
            c.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o644 as libc::c_uint,
        )
    })?;
    fchmod(fd.as_raw_fd(), 0o644)?;
    let mut file = fs::File::from(fd);
    file.write_all(content)?;
    file.sync_all()
}

/// The entries' names of the folder `fd` is open on.
fn names(fd: RawFd) -> io::Result<Vec<String>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(format!("/proc/self/fd/{fd}"))? {
        let name = entry?
            .file_name()
            .into_string()
            .map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))?;
        out.push(name);
        if out.len() > MAX_NAMES {
            return Err(io::Error::from_raw_os_error(libc::E2BIG));
        }
    }
    out.sort();
    Ok(out)
}

// ---------------------------------------------------------------- walk

/// A folder as the walk wants it: owned by `owner`, writable by nobody else.
fn check_dir(fd: RawFd, owner: u32, what: &str) -> Result<(), String> {
    let st = fstat(fd).map_err(|e| format!("{what}: {e}"))?;
    if !is_kind(&st, libc::S_IFDIR) {
        return Err(format!("{what} is not a folder"));
    }
    if st.st_uid != owner {
        return Err(format!("{what} belongs to another account"));
    }
    if st.st_mode & 0o022 != 0 {
        return Err(format!("{what} can be written by others"));
    }
    Ok(())
}

/// `hardware/nvidia` below the data folder, walked; `None` when it is not
/// there (before the first install).
fn open_nvidia(dd: &DataDir) -> Result<Option<OwnedFd>, String> {
    let root = open_root(&dd.path).map_err(|e| format!("the data folder: {e}"))?;
    let mut fd = root;
    for name in [HARDWARE_DIR, NVIDIA_DIR] {
        fd = match open_child(fd.as_raw_fd(), name) {
            Ok(child) => child,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(format!("{name}: {e}")),
        };
        check_dir(fd.as_raw_fd(), dd.owner, name)?;
    }
    Ok(Some(fd))
}

/// Walks `hardware`, `nvidia` and `<version>`, then the files inside. `Err`
/// says why the folder is unused.
pub fn walk(dd: &DataDir, version: &str) -> Result<RastFolder, String> {
    walk_libs(dd, version).map(|(folder, _)| folder)
}

/// [`walk`], with the set of libraries the folder holds.
fn walk_libs(dd: &DataDir, version: &str) -> Result<(RastFolder, HashSet<Lib>), String> {
    if !valid_version(version) {
        return Err("not a driver version".to_string());
    }
    let nvidia = open_nvidia(dd)?.ok_or_else(|| "there is no library folder".to_string())?;
    let dir = open_child(nvidia.as_raw_fd(), version).map_err(|e| format!("{version}: {e}"))?;
    check_dir(dir.as_raw_fd(), dd.owner, version)?;
    let mut libs: HashSet<Lib> = HashSet::new();
    let mut links: HashSet<Lib> = HashSet::new();
    for name in names(dir.as_raw_fd()).map_err(|e| format!("{version}: {e}"))? {
        let st = fstatat(dir.as_raw_fd(), &name).map_err(|e| format!("{name}: {e}"))?;
        if st.st_uid != dd.owner {
            return Err(format!("{name} belongs to another account"));
        }
        if is_kind(&st, libc::S_IFREG) {
            if st.st_mode & 0o7777 != 0o644 {
                return Err(format!("{name} does not have mode 0644"));
            }
            if let Some(lib) = Lib::of_file(&name, version) {
                libs.insert(lib);
            } else if name != SUMS_FILE && name != SOURCE_FILE {
                return Err(format!("{name} is not a library of this folder"));
            }
        } else if is_kind(&st, libc::S_IFLNK) {
            let lib = Lib::of_link(&name).ok_or_else(|| format!("{name} is not a library link"))?;
            let target = readlinkat(dir.as_raw_fd(), &name).map_err(|e| format!("{name}: {e}"))?;
            if target != lib.file_name(version) {
                return Err(format!("{name} does not lead to its sibling"));
            }
            links.insert(lib);
        } else {
            return Err(format!("{name} is not a regular file or a library link"));
        }
    }
    if libs != links {
        return Err("a library and its .so.1 link do not come together".to_string());
    }
    if !libs.contains(&Lib::Encode) && !libs.contains(&Lib::Decode) {
        return Err("the folder holds no video library".to_string());
    }
    let folder = RastFolder {
        version: version.to_string(),
        encode: libs.contains(&Lib::Encode),
        decode: libs.contains(&Lib::Decode),
        cuda: libs.contains(&Lib::Cuda),
    };
    Ok((folder, libs))
}

/// The folder for the loaded module's `version`, when the walk passes.
pub fn rast_folder(dd: &DataDir, version: &str) -> Option<RastFolder> {
    walk(dd, version).ok()
}

/// The `LD_LIBRARY_PATH` of an NVENC test unit: the folder of the loaded
/// module's `version`, after a walk that passes, and only when the path has
/// the plain shape [`valid_library_dir`] wants.
pub fn library_dir(dd: &DataDir, version: &str) -> Option<String> {
    walk(dd, version).ok()?;
    let dir = dd.version_dir(version).to_str()?.to_string();
    valid_library_dir(&dir).then_some(dir)
}

// ------------------------------------------------------------- removal

/// Removes `name` below `parent` with everything inside: entries of `owner`
/// only, links and mounts left alone (never followed).
fn remove_tree(parent: RawFd, name: &str, owner: u32, depth: usize) -> Result<(), String> {
    let st = fstatat(parent, name).map_err(|e| format!("{name}: {e}"))?;
    if st.st_uid != owner {
        return Err(format!("{name} belongs to another account"));
    }
    if !is_kind(&st, libc::S_IFDIR) {
        return unlinkat(parent, name, 0).map_err(|e| format!("{name}: {e}"));
    }
    if depth >= MAX_DEPTH {
        return Err(format!("{name} is nested deeper than expected"));
    }
    let dir = open_child(parent, name).map_err(|e| format!("{name}: {e}"))?;
    for child in names(dir.as_raw_fd()).map_err(|e| format!("{name}: {e}"))? {
        remove_tree(dir.as_raw_fd(), &child, owner, depth + 1)?;
    }
    drop(dir);
    unlinkat(parent, name, libc::AT_REMOVEDIR).map_err(|e| format!("{name}: {e}"))
}

/// Removes the folders the loaded driver no longer uses, at each probe start
/// and after an unpack: `nvidia/<other>` and leftover staging folders when
/// the module's version differs, and `nvidia/<module>` itself when
/// `system_complete` says the system has every library it holds. With no
/// module loaded (`None`) everything stays. Returns the names removed.
///
/// While an unpack writes into this data folder the call removes nothing:
/// the staging folder and the folder being replaced are the unpack's. An
/// unpack that starts meanwhile waits for the call to end.
pub fn cleanup(dd: &DataDir, module: Option<&str>, system_complete: bool) -> Vec<String> {
    let running = UNPACKING.lock().unwrap_or_else(|e| e.into_inner());
    if running.contains(&dd.path) {
        return Vec::new();
    }
    cleanup_locked(dd, module, system_complete)
}

/// [`cleanup`] for the unpack itself, which owns the folder.
fn cleanup_locked(dd: &DataDir, module: Option<&str>, system_complete: bool) -> Vec<String> {
    let Some(module) = module.filter(|m| valid_version(m)) else {
        return Vec::new();
    };
    let Ok(Some(nvidia)) = open_nvidia(dd) else {
        return Vec::new();
    };
    let Ok(listed) = names(nvidia.as_raw_fd()) else {
        return Vec::new();
    };
    let mut removed = Vec::new();
    for name in listed {
        let ours = name.starts_with(STAGING_PREFIX) || valid_version(&name);
        let stale = if name == module {
            system_complete && walk(dd, module).is_ok()
        } else {
            ours
        };
        if !stale {
            continue;
        }
        match remove_tree(nvidia.as_raw_fd(), &name, dd.owner, 0) {
            Ok(()) => removed.push(name),
            Err(why) => tracing::warn!(folder = %name, %why, "an old library folder stays"),
        }
    }
    removed
}

// ------------------------------------------------------------- install

/// One file the helper kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

/// What an unpack left behind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub version: String,
    pub files: Vec<KeptFile>,
    /// Old version folders removed on the way.
    pub removed: Vec<String>,
}

/// A refusal in the helper's terms: a short code and one sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub code: &'static str,
    pub message: String,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn failed(message: impl Into<String>) -> Self {
        Self::new("failed", message)
    }
}

/// Runs the unpack (a unit without network in production) on the downloaded
/// installer and returns its stdout, the frame of [`makeself::unpack`].
pub trait Unpacker: Send + Sync {
    fn unpack(
        &self,
        input: fs::File,
        arch: Arch,
        version: &str,
        want: Want,
    ) -> Result<Vec<u8>, String>;
}

/// `systemd-run` with RAST's own binary, as §17.18.7 lists.
pub struct SystemdUnpacker {
    pub data_dir: PathBuf,
}

/// A path that goes into a unit property: plain characters only.
fn plain_path(path: &Path) -> Option<&str> {
    let text = path.to_str()?;
    (text.starts_with('/')
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'.' | b'_' | b'-')))
    .then_some(text)
}

impl SystemdUnpacker {
    /// The command line (starting with the program) for `exe`.
    pub fn argv(
        &self,
        unit: &str,
        exe: &Path,
        arch: Arch,
        version: &str,
        want: Want,
    ) -> Result<Vec<String>, String> {
        let data = plain_path(&self.data_dir).ok_or("the data folder has an unusual name")?;
        let exe = plain_path(exe).ok_or("RAST's binary has an unusual name")?;
        if !valid_version(version) || !unit.starts_with("rast-hw-nvidia-unpack-") {
            return Err("an unusual unpack request".to_string());
        }
        let mut argv: Vec<String> = [
            super::video::SYSTEMD_RUN,
            "--quiet",
            "--wait",
            "--pipe",
            "--collect",
        ]
        .map(str::to_string)
        .to_vec();
        argv.push(format!("--unit={unit}"));
        for p in [
            "DynamicUser=yes",
            "PrivateNetwork=yes",
            "IPAddressDeny=any",
            "RestrictAddressFamilies=AF_UNIX",
            "PrivateDevices=yes",
            "ProtectSystem=strict",
            "ProtectHome=yes",
            "ProtectKernelTunables=yes",
            "ProtectKernelModules=yes",
            "ProtectKernelLogs=yes",
            "ProtectControlGroups=yes",
            "RestrictNamespaces=yes",
            "LockPersonality=yes",
            "ProtectClock=yes",
            "ProtectHostname=yes",
            "ProtectProc=invisible",
            "ProcSubset=pid",
            "SystemCallArchitectures=native",
            "PrivateIPC=yes",
        ] {
            argv.push("-p".to_string());
            argv.push(p.to_string());
        }
        argv.push("-p".to_string());
        argv.push(format!("InaccessiblePaths=-{data}"));
        for p in [
            "NoNewPrivileges=yes",
            "CapabilityBoundingSet=",
            "MemoryDenyWriteExecute=yes",
            "SystemCallFilter=@system-service",
            "MemoryMax=256M",
            "TasksMax=4",
            "RuntimeMaxSec=300",
            "LimitCORE=0",
        ] {
            argv.push("-p".to_string());
            argv.push(p.to_string());
        }
        for part in [
            "--",
            exe,
            "hardware",
            "nvidia-unpack",
            "--arch",
            arch.as_str(),
            "--version",
            version,
            "--want",
            want.list(),
        ] {
            argv.push(part.to_string());
        }
        Ok(argv)
    }
}

impl Unpacker for SystemdUnpacker {
    fn unpack(
        &self,
        input: fs::File,
        arch: Arch,
        version: &str,
        want: Want,
    ) -> Result<Vec<u8>, String> {
        let exe = super::probe::own_binary()?;
        let unit = format!("rast-hw-nvidia-unpack-{:x}", crate::db::now_ms());
        let argv = self.argv(&unit, &exe, arch, version, want)?;
        let mut child = Command::new(&argv[0])
            .args(&argv[1..])
            .stdin(Stdio::from(input))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("the unpack unit could not be started: {e}"))?;
        let mut stderr = child.stderr.take();
        let reader = std::thread::spawn(move || {
            let mut text = Vec::new();
            if let Some(stream) = stderr.as_mut() {
                let _ = stream.take(64 * 1024).read_to_end(&mut text);
            }
            text
        });
        let mut out = Vec::new();
        let read = child
            .stdout
            .take()
            .ok_or("the unpack unit has no output")?
            .take(MAX_UNPACK_OUTPUT + 1)
            .read_to_end(&mut out);
        if out.len() as u64 > MAX_UNPACK_OUTPUT {
            let _ = child.kill();
        }
        let status = child.wait().map_err(|e| format!("the unpack unit: {e}"))?;
        let stderr = String::from_utf8_lossy(&reader.join().unwrap_or_default()).to_string();
        if out.len() as u64 > MAX_UNPACK_OUTPUT {
            return Err("the unpack answer is larger than expected".to_string());
        }
        if !status.success() {
            let said = stderr
                .lines()
                .rev()
                .map(str::trim)
                .find(|l| l.starts_with("E: "))
                .map(|l| l[3..].to_string());
            return Err(said.unwrap_or_else(|| "the unpack unit did not finish".to_string()));
        }
        read.map_err(|e| format!("the unpack answer could not be read: {e}"))?;
        Ok(out)
    }
}

/// The helper's side of `nvidia-libs`.
pub struct NvidiaLibs {
    pub data: DataDir,
    /// `/` on a server: where `sys/module/nvidia/version` is read.
    pub sys_root: PathBuf,
    /// The account that owns `hardware-downloads` (RAST's service account).
    pub downloads_owner: u32,
    pub unpacker: Box<dyn Unpacker>,
}

/// One request at a time.
static BUSY: Mutex<()> = Mutex::new(());

/// The data folders an unpack is writing into right now: the probe's
/// cleanup leaves these alone.
static UNPACKING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Marks `path` as unpacking until dropped.
struct Unpacking(PathBuf);

impl Unpacking {
    fn start(path: &Path) -> Self {
        UNPACKING
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(path.to_path_buf());
        Self(path.to_path_buf())
    }
}

impl Drop for Unpacking {
    fn drop(&mut self) {
        let mut list = UNPACKING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = list.iter().position(|p| *p == self.0) {
            list.swap_remove(i);
        }
    }
}

impl NvidiaLibs {
    /// This machine: RAST's config for the data folder, `/` for sysfs, and
    /// the peer account (RAST's service account) as the downloads' owner.
    pub fn system() -> Result<Self, String> {
        let config = crate::config::Config::load(None).map_err(|e| e.to_string())?;
        let peer_name = std::env::var("RAST_TERMINAL_PEER_USER")
            .ok()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| crate::terminal::DEFAULT_PEER_USER.to_string());
        let peer = crate::terminal::helper::passwd_by_name(&peer_name).ok_or_else(|| {
            format!("account {peer_name} (RAST_TERMINAL_PEER_USER) does not exist")
        })?;
        Ok(Self {
            data: DataDir::production(config.data_dir.clone()),
            sys_root: PathBuf::from("/"),
            downloads_owner: peer.uid,
            unpacker: Box::new(SystemdUnpacker {
                data_dir: config.data_dir,
            }),
        })
    }

    /// The loaded NVIDIA module's version.
    fn module_version(&self) -> Option<String> {
        super::detect::read_text(
            &self.sys_root.join("sys/module/nvidia/version"),
            super::detect::READ_CAP,
        )
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    }

    /// Opens the downloaded installer the way §17.18.7 says (below the data
    /// folder, no link followed, owned by RAST's account), hashes it and copies
    /// it into a sealed file the unpack reads: the bytes hashed are the bytes
    /// unpacked, whatever RAST's account does to the download afterwards.
    fn open_download(&self, arch: Arch, version: &str, sha256: &str) -> Result<fs::File, Failure> {
        let root = open_root(&self.data.path)
            .map_err(|e| Failure::new("not_found", format!("the data folder: {e}")))?;
        let dir = open_child(root.as_raw_fd(), DOWNLOADS_DIR)
            .map_err(|e| Failure::new("not_found", format!("the download folder: {e}")))?;
        check_dir(dir.as_raw_fd(), self.downloads_owner, "the download folder")
            .map_err(|m| Failure::new("unsafe", m))?;
        let name = cstring(&format!("NVIDIA-Linux-{}-{version}.run", arch.as_str()))
            .map_err(|e| Failure::failed(e.to_string()))?;
        // SAFETY: a NUL terminated name below a descriptor.
        let fd = owned(unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            )
        })
        .map_err(|e| Failure::new("not_found", format!("the downloaded installer: {e}")))?;
        let st = fstat(fd.as_raw_fd()).map_err(|e| Failure::failed(e.to_string()))?;
        if !is_kind(&st, libc::S_IFREG)
            || st.st_uid != self.downloads_owner
            || st.st_size <= 0
            || st.st_size as u64 > MAX_DOWNLOAD_BYTES
        {
            return Err(Failure::new(
                "unsafe",
                "the downloaded installer is not a plain file of RAST's account within its size",
            ));
        }
        let mut file = fs::File::from(fd);
        let mut sealed = sealed_copy(root.as_raw_fd()).map_err(|e| {
            Failure::failed(format!("the downloaded installer could not be held: {e}"))
        })?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; 1024 * 1024];
        let mut total = 0u64;
        loop {
            let n = file
                .read(&mut buffer)
                .map_err(|e| Failure::failed(format!("the downloaded installer: {e}")))?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > MAX_DOWNLOAD_BYTES {
                return Err(Failure::new(
                    "unsafe",
                    "the downloaded installer is not a plain file of RAST's account within its size",
                ));
            }
            hasher.update(&buffer[..n]);
            sealed
                .write_all(&buffer[..n])
                .map_err(|e| Failure::failed(format!("the downloaded installer: {e}")))?;
        }
        drop(file);
        if hex::encode(hasher.finalize()) != sha256 {
            return Err(Failure::new(
                "checksum",
                "the downloaded installer does not match its checksum",
            ));
        }
        seal(sealed).map_err(|e| {
            Failure::failed(format!("the downloaded installer could not be held: {e}"))
        })
    }

    /// `{"do":"nvidia-libs"}`: checks the loaded module and the download,
    /// runs the unpack, checks its frame again and writes the folder.
    pub fn serve(
        &self,
        version: &str,
        arch: Arch,
        sha256: &str,
        want: Want,
    ) -> Result<Answer, Failure> {
        let _one_at_a_time = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        let _unpacking = Unpacking::start(&self.data.path);
        let module = self.module_version();
        if module.as_deref() != Some(version) {
            return Err(Failure::new(
                "unavailable",
                format!("the NVIDIA driver loaded now is not {version}"),
            ));
        }
        let file = self.open_download(arch, version, sha256)?;
        let output = self
            .unpacker
            .unpack(file, arch, version, want)
            .map_err(Failure::failed)?;
        let frames = makeself::read_frame(output.as_slice(), arch, version, want)
            .map_err(Failure::failed)?;
        install_frames(&self.data, version, arch, sha256, want, &frames, &module)
    }
}

fn ensure_dir(parent: RawFd, name: &str, owner: u32) -> Result<OwnedFd, String> {
    match open_child(parent, name) {
        Ok(fd) => {
            check_dir(fd.as_raw_fd(), owner, name)?;
            Ok(fd)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            mkdirat(parent, name, 0o755).map_err(|e| format!("{name}: {e}"))?;
            let fd = open_child(parent, name).map_err(|e| format!("{name}: {e}"))?;
            fchmod(fd.as_raw_fd(), 0o755).map_err(|e| format!("{name}: {e}"))?;
            check_dir(fd.as_raw_fd(), owner, name)?;
            Ok(fd)
        }
        Err(e) => Err(format!("{name}: {e}")),
    }
}

/// Writes the checked frames as `nvidia/<version>`: a staging folder first,
/// synced, then renamed into place; old versions go afterwards.
fn install_frames(
    dd: &DataDir,
    version: &str,
    arch: Arch,
    sha256: &str,
    want: Want,
    frames: &[Frame],
    module: &Option<String>,
) -> Result<Answer, Failure> {
    let failed = |why: String| Failure::failed(why);
    let root = open_root(&dd.path).map_err(|e| failed(format!("the data folder: {e}")))?;
    let hardware = ensure_dir(root.as_raw_fd(), HARDWARE_DIR, dd.owner).map_err(failed)?;
    let nvidia = ensure_dir(hardware.as_raw_fd(), NVIDIA_DIR, dd.owner).map_err(failed)?;
    let needed: u64 = frames.iter().map(|f| f.bytes.len() as u64).sum();
    check_space(free_bytes(nvidia.as_raw_fd()), needed).map_err(failed)?;
    let staging = format!("{STAGING_PREFIX}{version}");
    match fstatat(nvidia.as_raw_fd(), &staging) {
        Ok(_) => remove_tree(nvidia.as_raw_fd(), &staging, dd.owner, 0).map_err(failed)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(failed(format!("{staging}: {e}"))),
    }
    let written = (|| -> Result<Vec<KeptFile>, String> {
        mkdirat(nvidia.as_raw_fd(), &staging, 0o755).map_err(|e| format!("{staging}: {e}"))?;
        let dir =
            open_child(nvidia.as_raw_fd(), &staging).map_err(|e| format!("{staging}: {e}"))?;
        fchmod(dir.as_raw_fd(), 0o755).map_err(|e| format!("{staging}: {e}"))?;
        let mut kept = Vec::new();
        let mut sums = String::new();
        for frame in frames {
            let name = frame.lib.file_name(version);
            let hash = hex::encode(Sha256::digest(&frame.bytes));
            create_file(dir.as_raw_fd(), &name, &frame.bytes)
                .map_err(|e| format!("{name}: {e}"))?;
            symlinkat(&name, dir.as_raw_fd(), &frame.lib.link_name())
                .map_err(|e| format!("{}: {e}", frame.lib.link_name()))?;
            sums.push_str(&format!("{hash}  {name}\n"));
            kept.push(KeptFile {
                name,
                size: frame.bytes.len() as u64,
                sha256: hash,
            });
        }
        create_file(dir.as_raw_fd(), SUMS_FILE, sums.as_bytes())
            .map_err(|e| format!("{SUMS_FILE}: {e}"))?;
        let source = serde_json::json!({
            "version": version,
            "arch": arch.as_str(),
            "file": format!("NVIDIA-Linux-{}-{version}.run", arch.as_str()),
            "sha256": sha256,
            "fetchedAt": crate::db::now_ms(),
        });
        create_file(dir.as_raw_fd(), SOURCE_FILE, source.to_string().as_bytes())
            .map_err(|e| format!("{SOURCE_FILE}: {e}"))?;
        fsync(dir.as_raw_fd()).map_err(|e| format!("{staging}: {e}"))?;
        Ok(kept)
    })();
    let kept = match written {
        Ok(kept) => kept,
        Err(why) => {
            let _ = remove_tree(nvidia.as_raw_fd(), &staging, dd.owner, 0);
            return Err(failed(why));
        }
    };
    let put_in_place = (|| -> Result<(), String> {
        match fstatat(nvidia.as_raw_fd(), version) {
            Ok(_) => remove_tree(nvidia.as_raw_fd(), version, dd.owner, 0)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{version}: {e}")),
        }
        renameat(nvidia.as_raw_fd(), &staging, version).map_err(|e| format!("{version}: {e}"))?;
        fsync(nvidia.as_raw_fd()).map_err(|e| format!("nvidia: {e}"))
    })();
    if let Err(why) = put_in_place {
        let _ = remove_tree(nvidia.as_raw_fd(), &staging, dd.owner, 0);
        return Err(failed(why));
    }
    let walked = walk_libs(dd, version).and_then(|(_, libs)| {
        let asked: HashSet<Lib> = want.libs().into_iter().collect();
        if libs == asked {
            Ok(())
        } else {
            Err("the folder does not hold exactly the libraries asked for".to_string())
        }
    });
    if let Err(why) = walked {
        let _ = remove_tree(nvidia.as_raw_fd(), version, dd.owner, 0);
        return Err(failed(format!(
            "the new folder did not pass its walk: {why}"
        )));
    }
    let removed = cleanup_locked(dd, module.as_deref(), false);
    Ok(Answer {
        version: version.to_string(),
        files: kept,
        removed,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::os::unix::fs::{symlink, PermissionsExt};

    use super::*;
    use crate::hardware::makeself::tests::{elf, libs_items, run_of, V};

    pub(crate) fn euid() -> u32 {
        // SAFETY: geteuid has no inputs and cannot fail.
        unsafe { libc::geteuid() }
    }

    pub(crate) fn data(dir: &Path) -> DataDir {
        DataDir {
            path: dir.to_path_buf(),
            owner: euid(),
        }
    }

    /// Unpacks in this process, as `rast hardware nvidia-unpack` would.
    pub(crate) struct InProcess;

    impl Unpacker for InProcess {
        fn unpack(
            &self,
            input: fs::File,
            arch: Arch,
            version: &str,
            want: Want,
        ) -> Result<Vec<u8>, String> {
            let mut out = Vec::new();
            makeself::unpack(input, arch, version, want, &mut out)?;
            Ok(out)
        }
    }

    /// Answers a canned frame.
    struct Canned(Vec<u8>);

    impl Unpacker for Canned {
        fn unpack(&self, _: fs::File, _: Arch, _: &str, _: Want) -> Result<Vec<u8>, String> {
            Ok(self.0.clone())
        }
    }

    pub(crate) struct Rig {
        pub(crate) dir: tempfile::TempDir,
        pub(crate) sha256: String,
    }

    impl Rig {
        /// A data folder with a downloaded installer and a loaded module.
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir_all(dir.path().join("data/hardware-downloads")).unwrap();
            fs::set_permissions(
                dir.path().join("data/hardware-downloads"),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap();
            fs::create_dir_all(dir.path().join("sys/module/nvidia")).unwrap();
            fs::write(
                dir.path().join("sys/module/nvidia/version"),
                format!("{V}\n"),
            )
            .unwrap();
            let run = run_of("x86_64", V, &libs_items(V));
            let sha256 = hex::encode(Sha256::digest(&run));
            fs::write(
                dir.path().join(format!(
                    "data/hardware-downloads/NVIDIA-Linux-x86_64-{V}.run"
                )),
                run,
            )
            .unwrap();
            Self { dir, sha256 }
        }

        pub(crate) fn data(&self) -> DataDir {
            data(&self.dir.path().join("data"))
        }

        pub(crate) fn libs(&self, unpacker: Box<dyn Unpacker>) -> NvidiaLibs {
            NvidiaLibs {
                data: self.data(),
                sys_root: self.dir.path().to_path_buf(),
                downloads_owner: euid(),
                unpacker,
            }
        }

        pub(crate) fn serve(&self, want: Want) -> Result<Answer, Failure> {
            self.libs(Box::new(InProcess))
                .serve(V, Arch::X86_64, &self.sha256, want)
        }

        pub(crate) fn folder(&self, version: &str) -> PathBuf {
            self.data().version_dir(version)
        }
    }

    #[test]
    fn serve_writes_the_folder_and_its_checks_pass() {
        let rig = Rig::new();
        let answer = rig.serve(Want { cuda: true }).unwrap();
        assert_eq!(answer.version, V);
        assert_eq!(
            answer
                .files
                .iter()
                .map(|f| f.name.as_str())
                .collect::<Vec<_>>(),
            [
                "libnvidia-encode.so.999.1.2",
                "libnvcuvid.so.999.1.2",
                "libcuda.so.999.1.2",
                "libnvidia-ptxjitcompiler.so.999.1.2"
            ]
        );
        assert_eq!(answer.files[0].size, 2000);
        assert_eq!(
            answer.files[0].sha256,
            hex::encode(Sha256::digest(elf(62, 3, 2000)))
        );
        let dir = rig.folder(V);
        let mode = |p: &Path| fs::symlink_metadata(p).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode(&dir), 0o755);
        assert_eq!(mode(dir.parent().unwrap()), 0o755);
        assert_eq!(mode(dir.parent().unwrap().parent().unwrap()), 0o755);
        assert_eq!(mode(&dir.join("libnvcuvid.so.999.1.2")), 0o644);
        assert_eq!(
            fs::read_link(dir.join("libnvcuvid.so.1")).unwrap(),
            Path::new("libnvcuvid.so.999.1.2")
        );
        let sums = fs::read_to_string(dir.join("SHA256SUMS")).unwrap();
        assert!(sums.contains("  libnvidia-encode.so.999.1.2\n"), "{sums}");
        let source: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(dir.join("source.json")).unwrap()).unwrap();
        assert_eq!(source["version"], V);
        assert_eq!(source["sha256"], rig.sha256);
        assert_eq!(source["arch"], "x86_64");
        assert_eq!(
            rast_folder(&rig.data(), V),
            Some(RastFolder {
                version: V.into(),
                encode: true,
                decode: true,
                cuda: true
            })
        );
        let lib_dir = library_dir(&rig.data(), V).unwrap();
        assert!(lib_dir.ends_with("/hardware/nvidia/999.1.2"), "{lib_dir}");
        // The staging folder is gone.
        assert_eq!(fs::read_dir(dir.parent().unwrap()).unwrap().count(), 1);
        // Without CUDA a second install replaces the folder.
        let again = rig.serve(Want { cuda: false }).unwrap();
        assert_eq!(again.files.len(), 2);
        assert!(!rast_folder(&rig.data(), V).unwrap().cuda);
        assert!(!dir.join("libcuda.so.999.1.2").exists());
    }

    #[test]
    fn serve_refuses_what_does_not_fit() {
        let rig = Rig::new();
        let libs = || rig.libs(Box::new(InProcess));
        let want = Want::default();
        // A module that is not the version.
        fs::write(
            rig.dir.path().join("sys/module/nvidia/version"),
            "999.1.3\n",
        )
        .unwrap();
        assert_eq!(
            libs()
                .serve(V, Arch::X86_64, &rig.sha256, want)
                .unwrap_err()
                .code,
            "unavailable"
        );
        fs::write(
            rig.dir.path().join("sys/module/nvidia/version"),
            format!("{V}\n"),
        )
        .unwrap();
        // A checksum that differs.
        let bad = "0".repeat(64);
        assert_eq!(
            libs().serve(V, Arch::X86_64, &bad, want).unwrap_err().code,
            "checksum"
        );
        // Another architecture has no downloaded file.
        assert_eq!(
            libs()
                .serve(V, Arch::Aarch64, &rig.sha256, want)
                .unwrap_err()
                .code,
            "not_found"
        );
        // A download folder of another account, or open to others.
        let mut other = libs();
        other.downloads_owner = euid() + 1;
        assert_eq!(
            other
                .serve(V, Arch::X86_64, &rig.sha256, want)
                .unwrap_err()
                .code,
            "unsafe"
        );
        let downloads = rig.dir.path().join("data/hardware-downloads");
        fs::set_permissions(&downloads, fs::Permissions::from_mode(0o770)).unwrap();
        assert_eq!(
            libs()
                .serve(V, Arch::X86_64, &rig.sha256, want)
                .unwrap_err()
                .code,
            "unsafe"
        );
        fs::set_permissions(&downloads, fs::Permissions::from_mode(0o700)).unwrap();
        // A link in place of the file is not followed.
        let file = downloads.join(format!("NVIDIA-Linux-x86_64-{V}.run"));
        let real = rig.dir.path().join("elsewhere.run");
        fs::rename(&file, &real).unwrap();
        symlink(&real, &file).unwrap();
        assert!(libs().serve(V, Arch::X86_64, &rig.sha256, want).is_err());
        fs::remove_file(&file).unwrap();
        fs::rename(&real, &file).unwrap();
        // The installer is hashed and unpacked as it is now.
        assert!(libs().serve(V, Arch::X86_64, &rig.sha256, want).is_ok());
        assert!(!rig.folder(V).join("libcuda.so.999.1.2").exists());
    }

    #[test]
    fn the_frame_is_checked_again() {
        let rig = Rig::new();
        let good = {
            let mut out = Vec::new();
            makeself::unpack(
                fs::File::open(rig.dir.path().join(format!(
                    "data/hardware-downloads/NVIDIA-Linux-x86_64-{V}.run"
                )))
                .unwrap(),
                Arch::X86_64,
                V,
                Want::default(),
                &mut out,
            )
            .unwrap();
            out
        };
        let try_frame = |frame: Vec<u8>| {
            rig.libs(Box::new(Canned(frame)))
                .serve(V, Arch::X86_64, &rig.sha256, Want::default())
        };
        assert!(try_frame(good.clone()).is_ok());
        fs::remove_dir_all(rig.dir.path().join("data/hardware")).unwrap();
        // No trailer, a library that is no ELF, a name that was not asked for,
        // trailing data: nothing is written.
        let mut forged: Vec<Vec<u8>> = vec![good[..good.len() - 4].to_vec()];
        let mut c = good.clone();
        c.extend(b"extra");
        forged.push(c);
        let mut c = format!("{}\n", makeself::FRAME_HEAD).into_bytes();
        c.extend(format!("libnvidia-encode.so.{V} 100\n").bytes());
        c.extend(vec![b'M'; 100]);
        c.extend(format!("libnvcuvid.so.{V} 100\n").bytes());
        c.extend(elf(62, 3, 100));
        c.extend(format!("{}\n", makeself::FRAME_END).bytes());
        forged.push(c);
        let mut c = format!("{}\n", makeself::FRAME_HEAD).into_bytes();
        c.extend(b"../../etc/passwd 100\n");
        c.extend(elf(62, 3, 100));
        c.extend(format!("{}\n", makeself::FRAME_END).bytes());
        forged.push(c);
        for (n, frame) in forged.into_iter().enumerate() {
            assert!(try_frame(frame).is_err(), "case {n}");
            assert!(!rig.data().path.join("hardware").exists(), "case {n}");
        }
        // A failing unit is an error, too.
        struct Failing;
        impl Unpacker for Failing {
            fn unpack(&self, _: fs::File, _: Arch, _: &str, _: Want) -> Result<Vec<u8>, String> {
                Err("the payload is not zstd".into())
            }
        }
        let error = rig
            .libs(Box::new(Failing))
            .serve(V, Arch::X86_64, &rig.sha256, Want::default())
            .unwrap_err();
        assert_eq!(error.message, "the payload is not zstd");
    }

    #[test]
    fn a_folder_of_another_owner_is_unused() {
        let rig = Rig::new();
        rig.serve(Want { cuda: true }).unwrap();
        assert!(walk(&rig.data(), V).is_ok());
        // The folders must belong to the owner the walk expects.
        let mut other = rig.data();
        other.owner = euid() + 1;
        let why = walk(&other, V).unwrap_err();
        assert!(why.contains("another account"), "{why}");
        assert_eq!(rast_folder(&other, V), None);
        assert_eq!(library_dir(&other, V), None);
        let dir = rig.folder(V);
        // Open to others: the version folder, the parents, a file.
        for (path, mode) in [
            (dir.clone(), 0o775),
            (dir.parent().unwrap().to_path_buf(), 0o757),
            (dir.parent().unwrap().parent().unwrap().to_path_buf(), 0o775),
            (dir.join("libnvcuvid.so.999.1.2"), 0o664),
            (dir.join("SHA256SUMS"), 0o600),
        ] {
            let before = fs::metadata(&path).unwrap().permissions();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(walk(&rig.data(), V).is_err(), "{path:?} {mode:o}");
            assert_eq!(library_dir(&rig.data(), V), None);
            fs::set_permissions(&path, before).unwrap();
            assert!(walk(&rig.data(), V).is_ok(), "{path:?}");
        }
        // A link in place of a folder is not followed.
        let moved = rig.dir.path().join("moved");
        fs::rename(&dir, &moved).unwrap();
        symlink(&moved, &dir).unwrap();
        assert!(walk(&rig.data(), V).is_err());
        fs::remove_file(&dir).unwrap();
        fs::rename(&moved, &dir).unwrap();
        // Extra files and folders leave the folder unused.
        for extra in ["notes.txt", "libcuda.so.999.1.3"] {
            fs::write(dir.join(extra), "x").unwrap();
            fs::set_permissions(dir.join(extra), fs::Permissions::from_mode(0o644)).unwrap();
            assert!(walk(&rig.data(), V).is_err(), "{extra}");
            fs::remove_file(dir.join(extra)).unwrap();
        }
        fs::create_dir(dir.join("sub")).unwrap();
        assert!(walk(&rig.data(), V).is_err());
        fs::remove_dir(dir.join("sub")).unwrap();
        // No folder: unused, with a reason.
        assert!(walk(&rig.data(), "999.9.9").is_err());
        assert!(walk(&rig.data(), "999;9").is_err());
        assert!(walk(&data(&rig.dir.path().join("none")), V).is_err());
    }

    #[test]
    fn only_so_1_links_to_siblings() {
        let rig = Rig::new();
        rig.serve(Want::default()).unwrap();
        let dir = rig.folder(V);
        let link = dir.join("libnvcuvid.so.1");
        for target in [
            "../libnvcuvid.so.999.1.2",
            "/usr/lib/libnvcuvid.so.999.1.2",
            "libnvidia-encode.so.999.1.2",
            "libnvcuvid.so.999.1.3",
        ] {
            fs::remove_file(&link).unwrap();
            symlink(target, &link).unwrap();
            assert!(walk(&rig.data(), V).is_err(), "{target}");
        }
        fs::remove_file(&link).unwrap();
        symlink("libnvcuvid.so.999.1.2", &link).unwrap();
        assert!(walk(&rig.data(), V).is_ok());
        // Another link name, a link without its file, a file without its link.
        symlink("libnvcuvid.so.999.1.2", dir.join("libnvcuvid.so.2")).unwrap();
        assert!(walk(&rig.data(), V).is_err());
        fs::remove_file(dir.join("libnvcuvid.so.2")).unwrap();
        symlink("libcuda.so.999.1.2", dir.join("libcuda.so.1")).unwrap();
        assert!(walk(&rig.data(), V).is_err());
        fs::remove_file(dir.join("libcuda.so.1")).unwrap();
        fs::remove_file(&link).unwrap();
        assert!(walk(&rig.data(), V).is_err());
    }

    /// A folder for `version` with an encode and a decode library.
    pub(crate) fn plant(dd: &DataDir, version: &str) {
        let dir = dd.version_dir(version);
        fs::create_dir_all(&dir).unwrap();
        for lib in [Lib::Encode, Lib::Decode] {
            let name = lib.file_name(version);
            fs::write(dir.join(&name), elf(62, 3, 100)).unwrap();
            fs::set_permissions(dir.join(&name), fs::Permissions::from_mode(0o644)).unwrap();
            symlink(&name, dir.join(lib.link_name())).unwrap();
        }
        for p in [
            dir.clone(),
            dir.parent().unwrap().to_path_buf(),
            dir.parent().unwrap().parent().unwrap().to_path_buf(),
        ] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    #[test]
    fn other_versions_go_when_the_module_differs() {
        let dir = tempfile::tempdir().unwrap();
        let dd = data(dir.path());
        plant(&dd, "595.1.1");
        plant(&dd, "595.2.2");
        plant(&dd, "595.3.3");
        let nvidia = dir.path().join("hardware/nvidia");
        fs::create_dir(nvidia.join(".new-595.9.9")).unwrap();
        fs::write(nvidia.join("notes.txt"), "kept").unwrap();
        fs::create_dir(nvidia.join("custom")).unwrap();
        let removed = cleanup(&dd, Some("595.2.2"), false);
        assert_eq!(removed, [".new-595.9.9", "595.1.1", "595.3.3"]);
        assert!(nvidia.join("595.2.2").is_dir());
        // Names that are not versions are left alone.
        assert!(nvidia.join("notes.txt").exists() && nvidia.join("custom").is_dir());
        // The module's own folder stays while the system lacks a library.
        assert!(cleanup(&dd, Some("595.2.2"), false).is_empty());
        // And goes once the system has them all.
        assert_eq!(cleanup(&dd, Some("595.2.2"), true), ["595.2.2"]);
        assert!(!nvidia.join("595.2.2").exists());
        // A folder that fails its walk is not removed on that ground.
        plant(&dd, "595.4.4");
        fs::write(nvidia.join("595.4.4/stray"), "x").unwrap();
        assert!(cleanup(&dd, Some("595.4.4"), true).is_empty());
        // Entries of another owner stay.
        let mut other = dd.clone();
        other.owner = euid() + 1;
        assert!(cleanup(&other, Some("595.9.9"), false).is_empty());
        assert!(nvidia.join("595.4.4").exists());
    }

    #[test]
    fn everything_stays_without_a_module() {
        let dir = tempfile::tempdir().unwrap();
        let dd = data(dir.path());
        plant(&dd, "595.1.1");
        plant(&dd, "595.2.2");
        assert!(cleanup(&dd, None, false).is_empty());
        assert!(cleanup(&dd, None, true).is_empty());
        assert!(cleanup(&dd, Some("not a version"), false).is_empty());
        assert!(dir.path().join("hardware/nvidia/595.1.1").is_dir());
        assert!(dir.path().join("hardware/nvidia/595.2.2").is_dir());
        // No folder at all is fine.
        assert!(cleanup(&data(&dir.path().join("none")), Some("1.2"), true).is_empty());
    }

    #[test]
    fn an_install_cleans_up_old_versions_and_leftovers() {
        let rig = Rig::new();
        let dd = rig.data();
        plant(&dd, "999.0.1");
        let nvidia = dd.path.join("hardware/nvidia");
        // A staging folder an earlier run left behind.
        fs::create_dir_all(nvidia.join(".new-999.1.2/inner")).unwrap();
        let answer = rig.serve(Want::default()).unwrap();
        assert_eq!(answer.removed, ["999.0.1"]);
        assert!(!nvidia.join("999.0.1").exists());
        assert!(!nvidia.join(".new-999.1.2").exists());
        assert!(walk(&dd, V).is_ok());
    }

    #[test]
    fn library_paths_have_a_plain_shape() {
        for good in [
            "/var/lib/rast/hardware/nvidia/595.112.07",
            "/srv/r-1/data_x/hardware/nvidia/535.1",
        ] {
            assert!(valid_library_dir(good), "{good}");
        }
        for bad in [
            "",
            "hardware/nvidia/595.1",
            "/var/lib/rast/hardware/nvidia/595.1:/tmp",
            "/var/lib/rast/hardware/nvidia/../x/595.1",
            "/var/lib/rast/hardware/nvidia/595.1 ",
            "/var/lib/rast/hardware/nvidia/abc",
            "/var/lib/rast/hardware/other/595.1",
            "/var/lib/rast//hardware/nvidia/595.1",
            "/var/lib/my rast/hardware/nvidia/595.1",
            "/var/lib/rast/hardware/nvidia/595.1/",
        ] {
            assert!(!valid_library_dir(bad), "{bad}");
        }
    }

    #[test]
    fn the_unpack_unit_follows_the_template() {
        let unpacker = SystemdUnpacker {
            data_dir: PathBuf::from("/var/lib/rast"),
        };
        let argv = unpacker
            .argv(
                "rast-hw-nvidia-unpack-1a",
                Path::new("/usr/local/bin/rast"),
                Arch::X86_64,
                "595.112.07",
                Want { cuda: true },
            )
            .unwrap()
            .join(" ");
        assert_eq!(
            argv,
            "/usr/bin/systemd-run --quiet --wait --pipe --collect \
             --unit=rast-hw-nvidia-unpack-1a -p DynamicUser=yes -p PrivateNetwork=yes \
             -p IPAddressDeny=any -p RestrictAddressFamilies=AF_UNIX -p PrivateDevices=yes \
             -p ProtectSystem=strict -p ProtectHome=yes -p ProtectKernelTunables=yes \
             -p ProtectKernelModules=yes -p ProtectKernelLogs=yes -p ProtectControlGroups=yes \
             -p RestrictNamespaces=yes -p LockPersonality=yes -p ProtectClock=yes \
             -p ProtectHostname=yes -p ProtectProc=invisible -p ProcSubset=pid \
             -p SystemCallArchitectures=native -p PrivateIPC=yes \
             -p InaccessiblePaths=-/var/lib/rast \
             -p NoNewPrivileges=yes -p CapabilityBoundingSet= -p MemoryDenyWriteExecute=yes \
             -p SystemCallFilter=@system-service -p MemoryMax=256M -p TasksMax=4 \
             -p RuntimeMaxSec=300 -p LimitCORE=0 -- /usr/local/bin/rast hardware \
             nvidia-unpack --arch x86_64 --version 595.112.07 --want encode,decode,cuda"
        );
        for (data_dir, exe, version) in [
            ("/var/lib/my rast", "/usr/local/bin/rast", "595.1"),
            ("/var/lib/rast", "/usr/local/bin/ra st", "595.1"),
            ("/var/lib/rast", "/usr/local/bin/rast", "595.1; id"),
            ("relative", "/usr/local/bin/rast", "595.1"),
        ] {
            let unpacker = SystemdUnpacker {
                data_dir: PathBuf::from(data_dir),
            };
            assert!(unpacker
                .argv(
                    "rast-hw-nvidia-unpack-1",
                    Path::new(exe),
                    Arch::X86_64,
                    version,
                    Want::default()
                )
                .is_err());
        }
    }

    #[test]
    fn the_probes_cleanup_leaves_an_unpack_alone() {
        let dir = tempfile::tempdir().unwrap();
        let dd = data(dir.path());
        plant(&dd, "595.1.1");
        let nvidia = dir.path().join("hardware/nvidia");
        fs::create_dir_all(nvidia.join(".new-595.2.2/inner")).unwrap();
        {
            // An unpack writes here: nothing goes, not even old versions.
            let _unpack = Unpacking::start(&dd.path);
            assert!(cleanup(&dd, Some("595.2.2"), false).is_empty());
            assert!(nvidia.join(".new-595.2.2/inner").is_dir());
            assert!(nvidia.join("595.1.1").is_dir());
        }
        // Without one the probe tidies as before.
        let removed = cleanup(&dd, Some("595.2.2"), false);
        assert_eq!(removed, [".new-595.2.2", "595.1.1"]);
    }

    #[test]
    fn the_new_folder_holds_exactly_the_libraries_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let dd = data(dir.path());
        let frames = |libs: &[Lib]| -> Vec<Frame> {
            libs.iter()
                .map(|lib| Frame {
                    lib: *lib,
                    bytes: elf(62, 3, 1000),
                })
                .collect()
        };
        let module = Some(V.to_string());
        let put = |libs: &[Lib], want: Want| {
            install_frames(&dd, V, Arch::X86_64, "ab", want, &frames(libs), &module)
        };
        // Fewer than asked for, and more than asked for: both are refused
        // and the folder goes.
        let error = put(&[Lib::Encode, Lib::Decode], Want { cuda: true }).unwrap_err();
        assert!(error.message.contains("exactly"), "{}", error.message);
        assert!(!dd.version_dir(V).exists());
        let error = put(
            &[Lib::Encode, Lib::Decode, Lib::Cuda, Lib::PtxJit],
            Want::default(),
        )
        .unwrap_err();
        assert!(error.message.contains("exactly"), "{}", error.message);
        assert!(!dd.version_dir(V).exists());
        // CUDA without its PTX compiler is not what was asked for either.
        assert!(put(&[Lib::Encode, Lib::Decode, Lib::Cuda], Want { cuda: true }).is_err());
        assert!(put(&[Lib::Encode, Lib::Decode], Want::default()).is_ok());
        assert!(walk(&dd, V).is_ok());
    }

    /// Reads the sealed stdin it is given and says what it found.
    /// The seals, the bytes and whether they could be written.
    type Seen = Option<(i32, Vec<u8>, bool)>;

    struct Inspect(std::sync::Arc<Mutex<Seen>>);

    impl Unpacker for Inspect {
        fn unpack(
            &self,
            mut input: fs::File,
            arch: Arch,
            version: &str,
            want: Want,
        ) -> Result<Vec<u8>, String> {
            // SAFETY: fcntl on a descriptor this function holds.
            let seals = unsafe { libc::fcntl(input.as_raw_fd(), libc::F_GET_SEALS) };
            let mut bytes = Vec::new();
            input.read_to_end(&mut bytes).unwrap();
            // The bytes cannot change through the descriptor or its path.
            let writable = input.write_all(b"x").is_ok()
                || fs::OpenOptions::new()
                    .write(true)
                    .open(format!("/proc/self/fd/{}", input.as_raw_fd()))
                    .and_then(|mut again| again.write_all(b"x"))
                    .is_ok();
            *self.0.lock().unwrap() = Some((seals, bytes, writable));
            let mut out = Vec::new();
            input.rewind().unwrap();
            makeself::unpack(input, arch, version, want, &mut out)?;
            Ok(out)
        }
    }

    #[test]
    fn the_unpack_reads_the_bytes_that_were_hashed() {
        let rig = Rig::new();
        let seen = std::sync::Arc::new(Mutex::new(None));
        rig.libs(Box::new(Inspect(seen.clone())))
            .serve(V, Arch::X86_64, &rig.sha256, Want::default())
            .unwrap();
        let (seals, bytes, writable) = seen.lock().unwrap().take().unwrap();
        assert_eq!(hex::encode(Sha256::digest(&bytes)), rig.sha256);
        let want = libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;
        assert_eq!(seals & want, want, "seals {seals:#x}");
        assert!(!writable);
    }

    #[test]
    fn the_unnamed_file_fallback_is_read_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = open_root(dir.path()).unwrap();
        // SAFETY: "." below a directory descriptor, an unnamed file.
        let fd = owned(unsafe {
            libc::openat(
                root.as_raw_fd(),
                c".".as_ptr(),
                libc::O_TMPFILE | libc::O_RDWR | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        })
        .unwrap();
        let mut file = fs::File::from(fd);
        file.write_all(b"installer").unwrap();
        let mut sealed = seal(file).unwrap();
        let mut text = String::new();
        sealed.read_to_string(&mut text).unwrap();
        assert_eq!(text, "installer");
        assert!(sealed.write_all(b"x").is_err());
    }

    #[test]
    fn the_free_space_covers_the_libraries() {
        assert!(check_space(Some(40 * 1024 * 1024), 20 * 1024 * 1024).is_ok());
        let error = check_space(Some(30 * 1024 * 1024), 20 * 1024 * 1024).unwrap_err();
        assert!(error.contains("MB free"), "{error}");
        assert!(check_space(None, 1).unwrap_err().contains("unknown"));
        // The real disk of a folder answers.
        let dir = tempfile::tempdir().unwrap();
        let root = open_root(dir.path()).unwrap();
        assert!(free_bytes(root.as_raw_fd()).is_some());
    }
}
