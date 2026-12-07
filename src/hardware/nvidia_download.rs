//! NVIDIA's own download of the video libraries (`docs/BROWSER-DESIGN.md`
//! §17.18.7), the step the Install button takes when the distribution has no
//! package at the loaded driver's version.
//!
//! RAST downloads the `.run` installer of exactly the loaded driver's
//! version, over HTTPS from `download.nvidia.com` only, and checks it against
//! NVIDIA's own `.sha256sum`, its size and (in the unpack) the ELF headers of
//! what it keeps. The root helper then hashes the file again and unpacks it
//! in a unit without network ([`super::nvidia_dir`]); NVIDIA's installer never
//! runs. The file is fetched in ranged pieces into
//! `<data_dir>/hardware-downloads/<file>.part` (RAST's account, 0600, folder
//! 0700), so every piece has its own timeout and a restart resumes where the
//! last piece ended.

use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, SystemTime},
};

use sha2::{Digest, Sha256};

use super::{
    detect::Inventory,
    makeself::{Arch, Want},
    nvidia_dir::{KeptFile, DOWNLOADS_DIR, MAX_DOWNLOAD_BYTES},
    Hardware,
};
use crate::{error::AppError, terminal::TerminalError};

/// The only host a production download talks to.
pub const HOST: &str = "download.nvidia.com";
/// Where the drivers are, below [`HOST`].
pub const BASE: &str = "https://download.nvidia.com/XFree86";
/// The checksum file is at most this long.
const MAX_CHECKSUM_BYTES: usize = 4096;
/// Free space left on the data folder's disk after the download.
const FREE_MARGIN: u64 = 256 * 1024 * 1024;
/// One request asks for this much.
const CHUNK: u64 = 8 * 1024 * 1024;
const MIB: u64 = 1024 * 1024;
/// A `.part` file this old is not resumed and is removed at start.
const PART_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const REDIRECT_LIMIT: usize = 3;
const PIECE_TIMEOUT: Duration = Duration::from_secs(120);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// A server that ignores `Range` sends the whole file in one answer.
const WHOLE_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);
/// Tries per piece before the download gives up (a connection that fails
/// halfway resumes from the last byte written).
const PIECE_TRIES: usize = 3;

pub const NO_CHECKSUM: &str = "NVIDIA publishes no checksum for this driver version; install the libraries with the server's package manager";

/// Where the installers come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    base: String,
    /// Tests only: a local server over plain HTTP.
    local: bool,
}

impl Source {
    /// NVIDIA's own host over HTTPS.
    pub fn nvidia() -> Self {
        Self {
            base: BASE.to_string(),
            local: false,
        }
    }

    /// A test server below `base` (`http://127.0.0.1:<port>/XFree86`).
    pub fn local(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            local: true,
        }
    }

    /// The source a server uses: NVIDIA's, unless a test set another base.
    pub fn of(hardware: &Hardware) -> Self {
        hardware
            .download_base()
            .map_or_else(Self::nvidia, Self::local)
    }

    /// `<base>/Linux-<arch>/<version>/<file>`.
    pub fn url(&self, arch: Arch, version: &str, file: &str) -> String {
        format!("{}/Linux-{}/{version}/{file}", self.base, arch.as_str())
    }

    /// NVIDIA's license text for the driver version.
    pub fn license_url(&self, arch: Arch, version: &str) -> String {
        self.url(arch, version, "license.txt")
    }

    /// `scheme://host[:port]` of `url`, when it has no user info.
    fn origin(url: &str) -> Option<(&str, &str)> {
        let (scheme, rest) = url.split_once("://")?;
        let authority = rest.split(['/', '?', '#']).next()?;
        (!authority.is_empty() && !authority.contains('@')).then_some((scheme, authority))
    }

    /// Whether a request to `url` may go out: HTTPS to [`HOST`] on its own
    /// port for NVIDIA; the test server's own origin for a local source.
    pub fn allows(&self, url: &str) -> Result<(), String> {
        let Some((scheme, authority)) = Self::origin(url) else {
            return Err("an address without a host".to_string());
        };
        if self.local {
            let (base_scheme, base_authority) = Self::origin(&self.base).unwrap_or(("", ""));
            return (scheme == base_scheme && authority == base_authority)
                .then_some(())
                .ok_or_else(|| "a host other than the download server".to_string());
        }
        if scheme == "https" && authority.eq_ignore_ascii_case(HOST) {
            Ok(())
        } else {
            Err(format!("only https://{HOST} is used for NVIDIA's download"))
        }
    }
}

/// The installer file names NVIDIA publishes for `version`, in the order
/// RAST tries them: without the 32-bit libraries first (x86_64).
pub fn candidates(arch: Arch, version: &str) -> Vec<String> {
    match arch {
        Arch::X86_64 => vec![
            format!("NVIDIA-Linux-x86_64-{version}-no-compat32.run"),
            format!("NVIDIA-Linux-x86_64-{version}.run"),
        ],
        Arch::Aarch64 => vec![format!("NVIDIA-Linux-aarch64-{version}.run")],
    }
}

/// The name of the downloaded file the helper looks for.
pub fn staged_name(arch: Arch, version: &str) -> String {
    format!("NVIDIA-Linux-{}-{version}.run", arch.as_str())
}

/// One line `<64 hex>  <file>`, as NVIDIA's `.sha256sum` holds it: the hash
/// (lowercase) when the line names `file`; anything else is refused.
pub fn parse_checksum(text: &str, file: &str) -> Result<String, String> {
    let bad = || "NVIDIA's checksum file is not in its usual form".to_string();
    let line = text.strip_suffix('\n').unwrap_or(text);
    if line.contains('\n') || line.contains('\r') {
        return Err(bad());
    }
    let (hash, name) = line.split_once("  ").ok_or_else(bad)?;
    let hex_ok = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    if !hex_ok || name != file {
        return Err(bad());
    }
    Ok(hash.to_ascii_lowercase())
}

/// Knobs a test turns; the defaults are the production values.
#[derive(Clone)]
pub struct Options {
    /// Bytes asked for in one request.
    pub chunk: u64,
    /// The largest download.
    pub max_bytes: u64,
    /// Free bytes on the disk of a path (`None`: unknown).
    pub free_space: fn(&Path) -> Option<u64>,
    /// Bytes the unpacked libraries may take beside the installer.
    pub kept_bytes: u64,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            chunk: CHUNK,
            max_bytes: MAX_DOWNLOAD_BYTES,
            free_space,
            kept_bytes: 0,
        }
    }
}

fn free_space(path: &Path) -> Option<u64> {
    let c = std::ffi::CString::new(path.to_str()?).ok()?;
    // SAFETY: a zeroed statvfs is a valid out-parameter.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: statvfs fills the struct from a NUL terminated path.
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

/// A finished download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetched {
    /// `<data_dir>/hardware-downloads/NVIDIA-Linux-<arch>-<version>.run`.
    pub path: PathBuf,
    /// NVIDIA's name for the installer (`…-no-compat32.run` or not).
    pub file: String,
    pub sha256: String,
    pub size: u64,
}

fn agent(source: &Source, timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .user_agent(format!("RAST/{}", crate::VERSION))
        .max_redirects(0)
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .https_only(!source.local)
        .build()
        .new_agent()
}

fn resolve_location(current: &str, location: &str) -> Result<String, String> {
    if location.contains("://") {
        return Ok(location.to_string());
    }
    if location.starts_with('/') && !location.starts_with("//") {
        let (scheme, authority) =
            Source::origin(current).ok_or_else(|| "an address without a host".to_string())?;
        return Ok(format!("{scheme}://{authority}{location}"));
    }
    Err("a redirect to an unusual address".to_string())
}

/// GET `url` (with a byte range when given), following at most
/// [`REDIRECT_LIMIT`] redirects, every hop checked by `source`.
fn get(
    agent: &ureq::Agent,
    source: &Source,
    url: &str,
    range: Option<(u64, u64)>,
) -> Result<ureq::http::Response<ureq::Body>, String> {
    let mut current = url.to_string();
    for _ in 0..=REDIRECT_LIMIT {
        source.allows(&current)?;
        let mut request = agent.get(&current);
        if let Some((from, to)) = range {
            request = request.header("Range", format!("bytes={from}-{to}"));
        }
        let response = request
            .call()
            .map_err(|e| format!("NVIDIA's download server did not answer: {e}"))?;
        if (300..400).contains(&response.status().as_u16()) {
            let location = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or("NVIDIA's download server redirected without an address")?;
            let next = resolve_location(&current, location)?;
            source
                .allows(&next)
                .map_err(|why| format!("a redirect was refused: {why}"))?;
            current = next;
            continue;
        }
        return Ok(response);
    }
    Err("NVIDIA's download server redirected too often".to_string())
}

fn header_u64(response: &ureq::http::Response<ureq::Body>, name: &str) -> Option<u64> {
    response
        .headers()
        .get(name)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// NVIDIA's checksum for `file`; `None` when the server has none (404).
fn fetch_checksum(
    agent: &ureq::Agent,
    source: &Source,
    arch: Arch,
    version: &str,
    file: &str,
) -> Result<Option<String>, String> {
    let url = source.url(arch, version, &format!("{file}.sha256sum"));
    let response = get(agent, source, &url, None)?;
    match response.status().as_u16() {
        200 => {}
        404 => return Ok(None),
        status => return Err(format!("NVIDIA's download server answered HTTP {status}")),
    }
    let mut body = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(MAX_CHECKSUM_BYTES as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|e| format!("NVIDIA's checksum file could not be read: {e}"))?;
    if body.len() > MAX_CHECKSUM_BYTES {
        return Err("NVIDIA's checksum file is longer than expected".to_string());
    }
    let text = String::from_utf8(body).map_err(|_| "NVIDIA's checksum file is unreadable")?;
    parse_checksum(&text, file).map(Some)
}

/// `<data_dir>/hardware-downloads`: RAST's own, 0700, no link.
pub fn downloads_dir(data_dir: &Path) -> Result<PathBuf, String> {
    let dir = data_dir.join(DOWNLOADS_DIR);
    match fs::symlink_metadata(&dir) {
        Ok(meta) => {
            // SAFETY: geteuid has no inputs and cannot fail.
            let me = unsafe { libc::geteuid() };
            if !meta.is_dir() || meta.uid() != me {
                return Err("the download folder is not RAST's own folder".to_string());
            }
            fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("the download folder: {e}"))?;
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&dir)
                .map_err(|e| format!("the download folder could not be made: {e}"))?;
        }
        Err(e) => return Err(format!("the download folder: {e}")),
    }
    Ok(dir)
}

/// Removes the installers a failed job left, and `.part` files older than a
/// day (RAST calls it when it starts).
pub fn clean_leftovers(data_dir: &Path) {
    let dir = data_dir.join(DOWNLOADS_DIR);
    let Ok(read) = fs::read_dir(&dir) else {
        return;
    };
    for entry in read.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("NVIDIA-Linux-") {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        let old = meta
            .modified()
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age >= PART_MAX_AGE);
        let stale = (name.ends_with(".run") && meta.is_file())
            || (name.ends_with(".part") && meta.is_file() && old);
        if stale {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// What the file already holds: its size and SHA-256, when it is a plain
/// `.part` of RAST's own younger than a day; anything else is removed.
fn resume_state(part: &Path) -> Result<(u64, Sha256), String> {
    let fresh = Ok((0, Sha256::new()));
    let Ok(meta) = fs::symlink_metadata(part) else {
        return fresh;
    };
    let old = meta
        .modified()
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age >= PART_MAX_AGE);
    if !meta.is_file() || old || meta.len() > MAX_DOWNLOAD_BYTES {
        let _ = fs::remove_file(part);
        return fresh;
    }
    let mut hasher = Sha256::new();
    let mut file = fs::File::open(part).map_err(|e| format!("the partial download: {e}"))?;
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|e| format!("the partial download: {e}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok((meta.len(), hasher))
}

fn open_part(part: &Path, truncate: bool) -> Result<fs::File, String> {
    let mut options = fs::OpenOptions::new();
    options
        .create(true)
        .append(!truncate)
        .write(truncate)
        .truncate(truncate)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    options
        .open(part)
        .map_err(|e| format!("the partial download could not be opened: {e}"))
}

/// Parses `bytes <from>-<to>/<total>`.
fn content_range(value: &str) -> Option<(u64, u64, u64)> {
    let rest = value.trim().strip_prefix("bytes ")?;
    let (span, total) = rest.split_once('/')?;
    let (from, to) = span.split_once('-')?;
    Some((from.parse().ok()?, to.parse().ok()?, total.parse().ok()?))
}

/// Downloads NVIDIA's installer for `version` into the download folder of
/// `data_dir`, checked against NVIDIA's checksum. `progress(done, total)` is
/// called about once a MiB; `cancel` stops it between reads (the `.part`
/// stays for a resume).
pub fn download(
    source: &Source,
    options: &Options,
    data_dir: &Path,
    arch: Arch,
    version: &str,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64, u64),
) -> Result<Fetched, String> {
    let dir = downloads_dir(data_dir)?;
    let agent = agent(source, PIECE_TIMEOUT);
    let mut chosen: Option<(String, String)> = None;
    for file in candidates(arch, version) {
        if let Some(hash) = fetch_checksum(&agent, source, arch, version, &file)? {
            chosen = Some((file, hash));
            break;
        }
    }
    let (file, expected) = chosen.ok_or(NO_CHECKSUM)?;
    let part = dir.join(format!("{file}.part"));
    let target = dir.join(staged_name(arch, version));
    let url = source.url(arch, version, &file);

    let (mut have, mut hasher) = resume_state(&part)?;
    let mut out = open_part(&part, false)?;
    let mut total: Option<u64> = None;
    let mut checked_space = false;
    let mut tries = 0;
    while total != Some(have) {
        if cancel.load(Ordering::Relaxed) {
            return Err("The install was cancelled".to_string());
        }
        let to = have + options.chunk.max(1) - 1;
        let response = get(&agent, source, &url, Some((have, to)))?;
        let status = response.status().as_u16();
        // How many bytes this answer carries and whether it starts at the
        // beginning of the file (a server that ignores `Range`).
        let (answer_total, length, whole) = match status {
            206 => {
                let range = response
                    .headers()
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .and_then(content_range)
                    .ok_or("NVIDIA's download server sent an unreadable range")?;
                let (from, last, total_len) = range;
                if from != have || last < from || last >= total_len {
                    return Err("NVIDIA's download server sent another range than asked".into());
                }
                (total_len, last - from + 1, false)
            }
            200 => {
                let length = header_u64(&response, "content-length")
                    .ok_or("NVIDIA's download server sent no length")?;
                (length, length, true)
            }
            416 => {
                // `bytes */<length>`: a part file that is the whole file
                // needs no more bytes; a longer one starts again.
                let length = response
                    .headers()
                    .get("content-range")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().strip_prefix("bytes */"))
                    .and_then(|n| n.parse::<u64>().ok());
                if length == Some(have) && have > 0 && have <= options.max_bytes {
                    total = Some(have);
                    continue;
                }
                drop(out);
                fs::remove_file(&part).ok();
                have = 0;
                hasher = Sha256::new();
                out = open_part(&part, true)?;
                tries += 1;
                if tries > PIECE_TRIES {
                    return Err("NVIDIA's download server did not give the file".to_string());
                }
                continue;
            }
            404 => return Err("NVIDIA's download server no longer has this file".to_string()),
            other => return Err(format!("NVIDIA's download server answered HTTP {other}")),
        };
        if answer_total == 0 || answer_total > options.max_bytes {
            return Err(format!(
                "NVIDIA's installer is {} MB, more than expected",
                answer_total / MIB
            ));
        }
        if let Some(known) = total {
            if known != answer_total {
                return Err("NVIDIA's download server changed the file's length".to_string());
            }
        }
        if let Some(header) = header_u64(&response, "content-length") {
            if header != length {
                return Err("NVIDIA's download server sent a length that does not match".into());
            }
        }
        total = Some(answer_total);
        if whole && have != 0 {
            // The server sent the file from the start: begin again with it.
            drop(out);
            have = 0;
            hasher = Sha256::new();
            out = open_part(&part, true)?;
        }
        if !checked_space {
            checked_space = true;
            let needed = (answer_total - have)
                .saturating_add(options.kept_bytes)
                .saturating_add(FREE_MARGIN);
            match (options.free_space)(&dir) {
                Some(free) if free >= needed => {}
                Some(free) => {
                    return Err(format!(
                        "NVIDIA's download needs {} MB free in RAST's data folder; {} MB are free",
                        needed / MIB,
                        free / MIB
                    ));
                }
                None => return Err("the free space in RAST's data folder is unknown".to_string()),
            }
        }
        // `Range` pieces are cut short by the length of the answer; a whole
        // answer reads to the file's end under its own, longer timeout.
        let mut reader = if whole {
            drop(response);
            let long = agent_whole(source);
            let again = get(&long, source, &url, None)?;
            if again.status().as_u16() != 200
                || header_u64(&again, "content-length") != Some(answer_total)
            {
                return Err("NVIDIA's download server changed its answer".to_string());
            }
            again.into_body().into_reader()
        } else {
            response.into_body().into_reader()
        };
        let mut left = if whole { answer_total } else { length };
        let mut buffer = vec![0u8; 64 * 1024];
        let mut announced = have / MIB;
        let mut failed = None;
        while left > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err("The install was cancelled".to_string());
            }
            let want = buffer.len().min(left as usize);
            match reader.read(&mut buffer[..want]) {
                Ok(0) => {
                    failed = Some("the connection ended early".to_string());
                    break;
                }
                Ok(n) => {
                    out.write_all(&buffer[..n])
                        .map_err(|e| format!("the partial download could not be written: {e}"))?;
                    hasher.update(&buffer[..n]);
                    have += n as u64;
                    left -= n as u64;
                    if have / MIB > announced {
                        announced = have / MIB;
                        progress(have, answer_total);
                    }
                }
                Err(e) => {
                    failed = Some(e.to_string());
                    break;
                }
            }
        }
        out.flush()
            .map_err(|e| format!("the partial download could not be written: {e}"))?;
        if let Some(why) = failed {
            // The bytes written stay; the next piece starts after them.
            tries += 1;
            if tries >= PIECE_TRIES {
                return Err(format!("NVIDIA's download stopped: {why}"));
            }
            drop(reader);
            hasher = rehash(&part, &mut have)?;
            out = open_part(&part, false)?;
            continue;
        }
        tries = 0;
        if have > answer_total {
            return Err("NVIDIA's download is longer than its length".to_string());
        }
    }
    progress(have, have);
    drop(out);
    let sha256 = hex::encode(hasher.finalize());
    if sha256 != expected {
        let _ = fs::remove_file(&part);
        return Err("the download does not match NVIDIA's checksum and was removed".to_string());
    }
    fs::rename(&part, &target).map_err(|e| format!("the download could not be kept: {e}"))?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("the download could not be kept: {e}"))?;
    Ok(Fetched {
        path: target,
        file,
        sha256,
        size: have,
    })
}

fn agent_whole(source: &Source) -> ureq::Agent {
    agent(source, WHOLE_TIMEOUT)
}

/// Hashes the `.part` again after a failed piece (the file is the truth);
/// sets `have` to its length.
fn rehash(part: &Path, have: &mut u64) -> Result<Sha256, String> {
    let (len, hasher) = resume_state(part)?;
    *have = len;
    Ok(hasher)
}

/// Bytes as the job's message counts them: MiB, rounded ("120 of 302 MB").
pub fn megabytes(bytes: u64) -> u64 {
    (bytes + MIB / 2) / MIB
}

/// The libraries to ask for: CUDA (with its PTX compiler) only when the
/// system has no `libcuda.so.1` at the driver's version.
pub fn want_for(inventory: &Inventory, version: &str) -> Want {
    let has_cuda = inventory.gpus.iter().any(|g| {
        g.nvidia
            .as_ref()
            .is_some_and(|n| n.libraries.cuda.as_deref() == Some(version))
    });
    Want { cuda: !has_cuda }
}

/// The most the libraries of `want` take once unpacked: the size caps of
/// each (about 30 MB for encode and decode and 200 MB more for CUDA in
/// practice; the caps keep the estimate safe).
pub fn kept_bytes(want: Want) -> u64 {
    want.libs().iter().map(|lib| lib.cap()).sum()
}

/// Where one NVIDIA install reports to.
pub type Report = Arc<dyn Fn(u64, u64, String) + Send + Sync>;

/// What an NVIDIA install did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Done {
    /// `NVIDIA-Linux-x86_64-595.112.07`, as the install names itself.
    pub package: String,
    pub version: String,
    /// NVIDIA's name for the installer.
    pub file: String,
    pub sha256: String,
    pub files: Vec<KeptFile>,
    pub removed: Vec<String>,
}

/// The NVIDIA install: the checksum, the download, the helper's unpack and
/// the cleanup of the installer, one step after the other. `report` receives
/// the job's progress.
pub async fn install(
    hardware: &Hardware,
    version: &str,
    want: Want,
    cancel: Arc<AtomicBool>,
    report: Report,
) -> Result<Done, AppError> {
    let arch = Arch::current()
        .ok_or_else(|| AppError::unavailable("NVIDIA's download covers x86_64 and aarch64"))?;
    let client = hardware.client();
    let status = client.status().await.map_err(|error| match error {
        TerminalError::Off => AppError::unavailable(
            "Installing from NVIDIA needs Terminal turned on (sudo rast terminal enable)",
        ),
        other => AppError::unavailable(format!("the root helper did not answer: {other}")),
    })?;
    let helper = status["hardware"].as_u64().unwrap_or(0);
    if helper < u64::from(crate::terminal::HARDWARE_NVIDIA_SINCE) {
        return Err(AppError::unavailable(
            "NVIDIA's download needs a newer root helper: sudo systemctl restart rast-terminal.service",
        ));
    }
    let data_dir = hardware
        .library_folder()
        .ok_or_else(|| AppError::internal("RAST's data folder is not known"))?
        .path;
    let source = Source::of(hardware);
    let options = Options {
        kept_bytes: kept_bytes(want),
        ..Options::default()
    };
    let fetched = {
        let (dir, version, report, cancel) = (
            data_dir.clone(),
            version.to_string(),
            report.clone(),
            cancel.clone(),
        );
        tokio::task::spawn_blocking(move || {
            let progress = |done: u64, total: u64| {
                report(
                    done,
                    total,
                    format!(
                        "Downloading from NVIDIA: {} of {} MB",
                        megabytes(done),
                        megabytes(total)
                    ),
                );
            };
            download(&source, &options, &dir, arch, &version, &cancel, &progress)
        })
        .await
        .map_err(|_| AppError::internal("the download stopped unexpectedly"))?
        .map_err(AppError::unavailable)?
    };
    report(0, 0, "Unpacking NVIDIA's libraries".to_string());
    let unpacked = client
        .nvidia_libs(version, arch, &fetched.sha256, want)
        .await;
    // The installer is not needed again; the folder holds what was kept.
    let _ = fs::remove_file(&fetched.path);
    let answer = unpacked.map_err(|error| match error {
        TerminalError::Refused { message, .. } => AppError::unavailable(message),
        other => AppError::unavailable(format!("the root helper did not finish: {other}")),
    })?;
    Ok(Done {
        package: format!("NVIDIA-Linux-{}-{version}", arch.as_str()),
        version: version.to_string(),
        file: fetched.file,
        sha256: fetched.sha256,
        files: answer.files,
        removed: answer.removed,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        collections::HashMap,
        io::{BufRead, BufReader},
        net::{TcpListener, TcpStream},
        sync::{Mutex, RwLock},
    };

    use super::*;

    /// A plain-HTTP stand-in for `download.nvidia.com` on a local port.
    pub(crate) struct TestServer {
        pub(crate) port: u16,
        files: Arc<RwLock<HashMap<String, Vec<u8>>>>,
        redirects: Arc<RwLock<HashMap<String, String>>>,
        /// Answers 200 with the whole body even for a ranged request.
        pub(crate) ignore_range: Arc<AtomicBool>,
        /// Every request: path and `Range` header.
        pub(crate) log: Arc<Mutex<Vec<Seen>>>,
        /// Drops a ranged answer's connection after this many bytes, once.
        pub(crate) cut_once: Arc<Mutex<Option<usize>>>,
    }

    impl TestServer {
        pub(crate) fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = Self {
                port,
                files: Arc::default(),
                redirects: Arc::default(),
                ignore_range: Arc::default(),
                log: Arc::default(),
                cut_once: Arc::default(),
            };
            let (files, redirects, ignore, log, cut) = (
                server.files.clone(),
                server.redirects.clone(),
                server.ignore_range.clone(),
                server.log.clone(),
                server.cut_once.clone(),
            );
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let (files, redirects, ignore, log, cut) = (
                        files.clone(),
                        redirects.clone(),
                        ignore.clone(),
                        log.clone(),
                        cut.clone(),
                    );
                    std::thread::spawn(move || {
                        let _ = serve(stream, &files, &redirects, &ignore, &log, &cut);
                    });
                }
            });
            server
        }

        pub(crate) fn base(&self) -> String {
            format!("http://127.0.0.1:{}/XFree86", self.port)
        }

        /// Serves `body` at `Linux-<arch>/<version>/<name>`.
        pub(crate) fn put(&self, arch: &str, version: &str, name: &str, body: Vec<u8>) {
            self.files
                .write()
                .unwrap()
                .insert(format!("/XFree86/Linux-{arch}/{version}/{name}"), body);
        }

        /// Serves the installer and NVIDIA's checksum line for it.
        pub(crate) fn put_run(&self, arch: &str, version: &str, name: &str, run: &[u8]) {
            self.put(arch, version, name, run.to_vec());
            let line = format!("{}  {name}\n", hex::encode(Sha256::digest(run)));
            self.put(
                arch,
                version,
                &format!("{name}.sha256sum"),
                line.into_bytes(),
            );
        }

        pub(crate) fn redirect(&self, path: &str, to: &str) {
            self.redirects
                .write()
                .unwrap()
                .insert(path.to_string(), to.to_string());
        }

        pub(crate) fn requests(&self) -> Vec<(String, Option<String>)> {
            self.log.lock().unwrap().clone()
        }
    }

    type Files = RwLock<HashMap<String, Vec<u8>>>;

    fn serve(
        stream: TcpStream,
        files: &Files,
        redirects: &RwLock<HashMap<String, String>>,
        ignore_range: &AtomicBool,
        log: &Mutex<Vec<(String, Option<String>)>>,
        cut: &Mutex<Option<usize>>,
    ) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream.try_clone()?);
        let mut request = String::new();
        reader.read_line(&mut request)?;
        let path = request.split(' ').nth(1).unwrap_or("/").to_string();
        let mut range = None;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            if line.trim().is_empty() {
                break;
            }
            if let Some(v) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
                range = Some(v.trim().to_string());
            }
        }
        log.lock().unwrap().push((path.clone(), range.clone()));
        let mut out = stream;
        if let Some(to) = redirects.read().unwrap().get(&path) {
            write!(out, "HTTP/1.1 302 Found\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
            return Ok(());
        }
        let Some(body) = files.read().unwrap().get(&path).cloned() else {
            write!(
                out,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )?;
            return Ok(());
        };
        let ranged = range.as_deref().and_then(|r| {
            let (a, b) = r.split_once('-')?;
            Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?))
        });
        match ranged.filter(|_| !ignore_range.load(Ordering::SeqCst)) {
            Some((from, _)) if from >= body.len() => {
                write!(out, "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", body.len())?;
            }
            Some((from, to)) => {
                let to = to.min(body.len() - 1);
                let slice = &body[from..=to];
                write!(out, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {from}-{to}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len(), slice.len())?;
                let cut_at = cut.lock().unwrap().take();
                match cut_at {
                    Some(n) if n < slice.len() => {
                        out.write_all(&slice[..n])?;
                        // The connection drops with the answer unfinished.
                    }
                    _ => out.write_all(slice)?,
                }
            }
            None => {
                write!(
                    out,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )?;
                out.write_all(&body)?;
            }
        }
        Ok(())
    }

    const V: &str = "999.1.2";
    const NAME: &str = "NVIDIA-Linux-x86_64-999.1.2-no-compat32.run";
    const PLAIN: &str = "NVIDIA-Linux-x86_64-999.1.2.run";

    fn body(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 7 % 251) as u8).collect()
    }

    struct Rig {
        server: TestServer,
        dir: tempfile::TempDir,
        options: Options,
    }

    /// A request the stand-in saw: its path and its Range header.
    pub(crate) type Seen = (String, Option<String>);

    impl Rig {
        fn new() -> Self {
            let options = Options {
                chunk: 64 * 1024,
                free_space: |_| Some(u64::MAX),
                ..Options::default()
            };
            Self {
                server: TestServer::start(),
                dir: tempfile::tempdir().unwrap(),
                options,
            }
        }

        fn source(&self) -> Source {
            Source::local(self.server.base())
        }

        fn run(&self) -> Result<Fetched, String> {
            self.run_with(&AtomicBool::new(false), &|_, _| {})
        }

        fn run_with(
            &self,
            cancel: &AtomicBool,
            progress: &dyn Fn(u64, u64),
        ) -> Result<Fetched, String> {
            download(
                &self.source(),
                &self.options,
                self.dir.path(),
                Arch::X86_64,
                V,
                cancel,
                progress,
            )
        }

        fn downloads(&self) -> PathBuf {
            self.dir.path().join(DOWNLOADS_DIR)
        }
    }

    #[test]
    fn the_checksum_line_is_strict() {
        let hash = "a".repeat(64);
        assert_eq!(
            parse_checksum(&format!("{hash}  {NAME}\n"), NAME).unwrap(),
            hash
        );
        assert_eq!(
            parse_checksum(&format!("{hash}  {NAME}"), NAME).unwrap(),
            hash
        );
        // Upper case hex is read as lower case.
        assert_eq!(
            parse_checksum(&format!("{}  {NAME}\n", "AB".repeat(32)), NAME).unwrap(),
            "ab".repeat(32)
        );
        for bad in [
            String::new(),
            format!("{hash} {NAME}\n"),
            format!("{hash}   {NAME}\n"),
            format!("{hash}  {PLAIN}\n"),
            format!("{hash}  {NAME}\n{hash}  {NAME}\n"),
            format!("{hash}  {NAME}\r\n"),
            format!("{}  {NAME}\n", "a".repeat(63)),
            format!("{}  {NAME}\n", "a".repeat(65)),
            format!("{}g  {NAME}\n", "a".repeat(63)),
            format!("{hash}  {NAME} extra\n"),
            format!("{hash}  ../{NAME}\n"),
            format!("\n{hash}  {NAME}\n"),
            hash.clone(),
        ] {
            assert!(parse_checksum(&bad, NAME).is_err(), "{bad:?}");
        }
        // A checksum file over 4 KiB is refused before it is parsed.
        let rig = Rig::new();
        rig.server
            .put("x86_64", V, &format!("{NAME}.sha256sum"), vec![b'a'; 5000]);
        let error = rig.run().unwrap_err();
        assert!(error.contains("longer than expected"), "{error}");
    }

    #[test]
    fn a_download_is_checked_and_kept() {
        let rig = Rig::new();
        let run = body(300_000);
        rig.server.put_run("x86_64", V, NAME, &run);
        let seen = Mutex::new(Vec::new());
        let fetched = rig
            .run_with(&AtomicBool::new(false), &|done, total| {
                seen.lock().unwrap().push((done, total))
            })
            .unwrap();
        assert_eq!(fetched.file, NAME);
        assert_eq!(fetched.size, 300_000);
        assert_eq!(fetched.sha256, hex::encode(Sha256::digest(&run)));
        assert_eq!(
            fetched.path,
            rig.downloads().join(staged_name(Arch::X86_64, V))
        );
        assert_eq!(fs::read(&fetched.path).unwrap(), run);
        let meta = fs::metadata(&fetched.path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(
            fs::metadata(rig.downloads()).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // No `.part` is left, and the pieces were asked for with ranges.
        assert_eq!(fs::read_dir(rig.downloads()).unwrap().count(), 1);
        let ranges: Vec<_> = rig
            .server
            .requests()
            .into_iter()
            .filter_map(|(_, r)| r)
            .collect();
        assert_eq!(ranges.len(), 5, "{ranges:?}");
        assert_eq!(ranges[0], "0-65535");
        // Progress ends on the whole file.
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.last(), Some(&(300_000, 300_000)));
    }

    #[test]
    fn the_file_without_compat32_comes_first_then_the_full_one() {
        let rig = Rig::new();
        let run = body(10_000);
        rig.server.put_run("x86_64", V, PLAIN, &run);
        let fetched = rig.run().unwrap();
        assert_eq!(fetched.file, PLAIN);
        let paths: Vec<_> = rig.server.requests().into_iter().map(|(p, _)| p).collect();
        assert!(
            paths[0].ends_with(&format!("{NAME}.sha256sum")),
            "{paths:?}"
        );
        assert!(
            paths[1].ends_with(&format!("{PLAIN}.sha256sum")),
            "{paths:?}"
        );
        // The checksum of a driver published only under /tesla/ is missing.
        let rig = Rig::new();
        assert_eq!(rig.run().unwrap_err(), NO_CHECKSUM);
        assert!(!rig.downloads().join(staged_name(Arch::X86_64, V)).exists());
    }

    #[test]
    fn size_and_hash_must_match() {
        // A body that differs from its checksum is deleted, not kept.
        let rig = Rig::new();
        let run = body(100_000);
        rig.server.put_run("x86_64", V, NAME, &run);
        let mut other = run.clone();
        other[50_000] ^= 1;
        rig.server.put("x86_64", V, NAME, other);
        let error = rig.run().unwrap_err();
        assert!(
            error.contains("does not match NVIDIA's checksum"),
            "{error}"
        );
        assert_eq!(fs::read_dir(rig.downloads()).unwrap().count(), 0);

        // A file over the cap is refused from its declared length.
        let mut rig = Rig::new();
        rig.server.put_run("x86_64", V, NAME, &body(100_000));
        rig.options.max_bytes = 50_000;
        let error = rig.run().unwrap_err();
        assert!(error.contains("more than expected"), "{error}");
        assert!(!rig.downloads().join(staged_name(Arch::X86_64, V)).exists());

        // A server that answers HTTP errors.
        let rig = Rig::new();
        rig.server.put_run("x86_64", V, NAME, &body(1000));
        rig.server.put(
            "x86_64",
            V,
            &format!("{NAME}.sha256sum"),
            b"not a checksum".to_vec(),
        );
        assert!(rig.run().unwrap_err().contains("not in its usual form"));
    }

    #[test]
    fn a_part_file_resumes() {
        let rig = Rig::new();
        let run = body(400_000);
        rig.server.put_run("x86_64", V, NAME, &run);
        // A restart left the first 150,000 bytes.
        let dir = downloads_dir(rig.dir.path()).unwrap();
        fs::write(dir.join(format!("{NAME}.part")), &run[..150_000]).unwrap();
        let fetched = rig.run().unwrap();
        assert_eq!(fs::read(&fetched.path).unwrap(), run);
        let ranges: Vec<_> = rig
            .server
            .requests()
            .into_iter()
            .filter_map(|(_, r)| r)
            .collect();
        assert_eq!(ranges[0], "150000-215535", "{ranges:?}");

        // A part file that is not the file's beginning fails the checksum.
        let rig = Rig::new();
        rig.server.put_run("x86_64", V, NAME, &run);
        let dir = downloads_dir(rig.dir.path()).unwrap();
        fs::write(dir.join(format!("{NAME}.part")), vec![9u8; 1000]).unwrap();
        assert!(rig.run().unwrap_err().contains("checksum"));
        assert!(!dir.join(format!("{NAME}.part")).exists());

        // A part file that already is the whole file is only checked.
        let rig = Rig::new();
        rig.server.put_run("x86_64", V, NAME, &run);
        let dir = downloads_dir(rig.dir.path()).unwrap();
        fs::write(dir.join(format!("{NAME}.part")), &run).unwrap();
        let fetched = rig.run().unwrap();
        assert_eq!(fs::read(&fetched.path).unwrap(), run);

        // A part file longer than the file starts again.
        let rig = Rig::new();
        rig.server.put_run("x86_64", V, NAME, &run);
        let dir = downloads_dir(rig.dir.path()).unwrap();
        fs::write(dir.join(format!("{NAME}.part")), vec![9u8; 500_000]).unwrap();
        let fetched = rig.run().unwrap();
        assert_eq!(fs::read(&fetched.path).unwrap(), run);

        // A connection that drops halfway continues from the last byte.
        let rig = Rig::new();
        rig.server.put_run("x86_64", V, NAME, &run);
        *rig.server.cut_once.lock().unwrap() = Some(20_000);
        let fetched = rig.run().unwrap();
        assert_eq!(fs::read(&fetched.path).unwrap(), run);

        // A cancelled download keeps its part for the next try.
        let rig = Rig::new();
        rig.server.put_run("x86_64", V, NAME, &run);
        let cancel = AtomicBool::new(true);
        assert!(rig
            .run_with(&cancel, &|_, _| {})
            .unwrap_err()
            .contains("cancelled"));
    }

    #[test]
    fn a_server_that_ignores_ranges_sends_the_whole_file() {
        let rig = Rig::new();
        let run = body(200_000);
        rig.server.put_run("x86_64", V, NAME, &run);
        rig.server.ignore_range.store(true, Ordering::SeqCst);
        let fetched = rig.run().unwrap();
        assert_eq!(fs::read(&fetched.path).unwrap(), run);
        // With a part file, the whole file replaces it.
        let rig = Rig::new();
        rig.server.put_run("x86_64", V, NAME, &run);
        rig.server.ignore_range.store(true, Ordering::SeqCst);
        let dir = downloads_dir(rig.dir.path()).unwrap();
        fs::write(dir.join(format!("{NAME}.part")), &run[..1000]).unwrap();
        let fetched = rig.run().unwrap();
        assert_eq!(fs::read(&fetched.path).unwrap(), run);
    }

    #[test]
    fn other_hosts_are_refused() {
        let nvidia = Source::nvidia();
        for good in [
            "https://download.nvidia.com/XFree86/Linux-x86_64/595.112.07/x.run",
            "https://DOWNLOAD.nvidia.com/x",
        ] {
            assert!(nvidia.allows(good).is_ok(), "{good}");
        }
        for bad in [
            "http://download.nvidia.com/x",
            "https://download.nvidia.com.example.org/x",
            "https://example.org/download.nvidia.com",
            "https://download.nvidia.com@example.org/x",
            "https://download.nvidia.com:8443/x",
            "https://us.download.nvidia.com/x",
            "ftp://download.nvidia.com/x",
            "download.nvidia.com/x",
            "https:///x",
            "file:///etc/passwd",
        ] {
            assert!(nvidia.allows(bad).is_err(), "{bad}");
        }
        assert_eq!(
            nvidia.url(Arch::X86_64, "595.112.07", "a.run"),
            "https://download.nvidia.com/XFree86/Linux-x86_64/595.112.07/a.run"
        );
        assert_eq!(
            nvidia.license_url(Arch::Aarch64, "595.112.07"),
            "https://download.nvidia.com/XFree86/Linux-aarch64/595.112.07/license.txt"
        );

        // A redirect to another host (or port) is refused; one on the same
        // server is followed.
        let rig = Rig::new();
        let run = body(5000);
        rig.server.put_run("x86_64", V, NAME, &run);
        let sums = format!("/XFree86/Linux-x86_64/{V}/{NAME}.sha256sum");
        rig.server
            .redirect(&sums, &format!("http://localhost:{}/evil", rig.server.port));
        let error = rig.run().unwrap_err();
        assert!(error.contains("redirect was refused"), "{error}");
        rig.server.redirect(&sums, "http://127.0.0.1:9/evil");
        assert!(rig.run().unwrap_err().contains("redirect was refused"));
        rig.server
            .redirect(&sums, &format!("/XFree86/Linux-x86_64/{V}/same.sha256sum"));
        rig.server.put(
            "x86_64",
            V,
            "same.sha256sum",
            format!("{}  {NAME}\n", hex::encode(Sha256::digest(&run))).into_bytes(),
        );
        assert!(rig.run().is_ok());
        // A loop of redirects ends.
        let rig = Rig::new();
        rig.server.redirect(&sums, &sums);
        assert!(rig.run().unwrap_err().contains("too often"));
    }

    #[test]
    fn too_little_space_stops_before_downloading() {
        let mut rig = Rig::new();
        rig.server.put_run("x86_64", V, NAME, &body(100_000));
        rig.options.free_space = |_| Some(1000);
        let error = rig.run().unwrap_err();
        assert!(error.contains("MB free in RAST's data folder"), "{error}");
        // Only the checksum and one ranged request went out; nothing was written.
        assert_eq!(fs::read_dir(rig.downloads()).unwrap().count(), 1);
        assert_eq!(
            fs::metadata(rig.downloads().join(format!("{NAME}.part")))
                .unwrap()
                .len(),
            0
        );
        rig.options.free_space = |_| None;
        assert!(rig.run().unwrap_err().contains("unknown"));
        // The margin counts: the file's length plus 256 MiB.
        rig.options.free_space = |_| Some(100_000 + FREE_MARGIN - 1);
        assert!(rig.run().is_err());
        rig.options.free_space = |_| Some(100_000 + FREE_MARGIN);
        assert!(rig.run().is_ok());
    }

    #[test]
    fn the_libraries_to_unpack_count_in_the_space() {
        let mut rig = Rig::new();
        rig.server.put_run("x86_64", V, NAME, &body(100_000));
        let kept = kept_bytes(Want { cuda: false });
        assert!(kept < kept_bytes(Want { cuda: true }));
        rig.options.kept_bytes = kept;
        rig.options.free_space = |_| Some(100_000 + FREE_MARGIN + 144 * MIB - 1);
        assert!(rig.run().is_err());
        rig.options.free_space = |_| Some(100_000 + FREE_MARGIN + 144 * MIB);
        assert!(rig.run().is_ok());
        assert_eq!(kept, 144 * MIB);
    }

    #[test]
    fn leftovers_go_at_start() {
        let dir = tempfile::tempdir().unwrap();
        let downloads = downloads_dir(dir.path()).unwrap();
        let run = downloads.join("NVIDIA-Linux-x86_64-1.2.run");
        let fresh = downloads.join("NVIDIA-Linux-x86_64-1.3.run.part");
        let old = downloads.join("NVIDIA-Linux-x86_64-1.4.run.part");
        let other = downloads.join("notes.txt");
        for f in [&run, &fresh, &old, &other] {
            fs::write(f, "x").unwrap();
        }
        let day_ago = SystemTime::now() - Duration::from_secs(25 * 3600);
        fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(day_ago)
            .unwrap();
        clean_leftovers(dir.path());
        assert!(!run.exists() && !old.exists());
        assert!(fresh.exists() && other.exists());
        // No folder is fine.
        clean_leftovers(&dir.path().join("none"));
    }

    #[test]
    fn the_download_folder_is_rasts_own() {
        let dir = tempfile::tempdir().unwrap();
        let made = downloads_dir(dir.path()).unwrap();
        assert_eq!(
            fs::metadata(&made).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::set_permissions(&made, fs::Permissions::from_mode(0o777)).unwrap();
        downloads_dir(dir.path()).unwrap();
        assert_eq!(
            fs::metadata(&made).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // A link in its place is refused.
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), dir.path().join("link")).unwrap();
        fs::remove_dir(&made).unwrap();
        std::os::unix::fs::symlink(other.path(), &made).unwrap();
        assert!(downloads_dir(dir.path()).is_err());
    }

    #[test]
    fn megabytes_round_to_the_nearest() {
        assert_eq!(megabytes(316_359_348), 302);
        assert_eq!(megabytes(0), 0);
        assert_eq!(megabytes(MIB / 2), 1);
        assert_eq!(megabytes(MIB / 2 - 1), 0);
    }
}
