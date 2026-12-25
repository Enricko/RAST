//! "Extract here" for zip and tar archives in File Station.
//!
//! An archive is unpacked into a hidden staging folder (a [`TEMP_PREFIX`]
//! name, so listings, searches and quota walks skip it) next to the archive,
//! then renamed into place in one step:
//!
//! * an archive holding exactly one top-level item gives that item (a folder
//!   or a file), under a free name;
//! * anything else lands in a new folder named after the archive.
//!
//! Storage never holds symbolic links, so the rules are stricter than App
//! Center's package extractor (`crate::packages::archive`):
//!
//! * only regular files and folders are written; links, devices and other
//!   special entries are left out and counted;
//! * absolute paths and `..` refuse the whole archive; every name must be a
//!   valid File Station name (no reserved temporary prefix, no control
//!   characters);
//! * files get mode 0644 (0755 when the archive marks them executable),
//!   folders 0755;
//! * the bytes actually written are counted against a budget (the free
//!   quota in a home, [`MAX_EXTRACT_BYTES`] in any case), so a lying header
//!   cannot expand past it; entries are bounded by [`MAX_EXTRACT_ENTRIES`].

use std::{
    collections::HashSet,
    fs,
    io::{self, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use serde_json::{json, Value};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    events::EventBus,
    jobs::JobContext,
    realtime,
    storage::{ops, quota, safe_path, transfer, Access, Storage, TEMP_PREFIX},
};

/// Most entries one archive may hold.
pub const MAX_EXTRACT_ENTRIES: u64 = 200_000;
/// Most bytes one archive may expand to, whatever the quota.
pub const MAX_EXTRACT_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Archive formats File Station can extract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveFormat {
    Zip,
    Tar,
    TarGz,
    TarXz,
}

/// The format of an archive, from its name.
pub fn detect_format(name: &str) -> Option<ArchiveFormat> {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".zip") {
        Some(ArchiveFormat::Zip)
    } else if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Some(ArchiveFormat::TarGz)
    } else if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        Some(ArchiveFormat::TarXz)
    } else if lower.ends_with(".tar") {
        Some(ArchiveFormat::Tar)
    } else {
        None
    }
}

/// The folder name for an archive's contents: its name without the archive
/// extension (`photos.tar.gz` → `photos`).
pub fn folder_name_for(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    for ext in [".tar.gz", ".tar.xz", ".tgz", ".txz", ".tar", ".zip"] {
        if lower.ends_with(ext) && name.len() > ext.len() {
            return name[..name.len() - ext.len()].to_string();
        }
    }
    format!("{name} contents")
}

/// What an extraction wrote.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ExtractStats {
    pub files: u64,
    pub dirs: u64,
    /// Links, devices and other entries left out.
    pub skipped: u64,
    pub bytes: u64,
}

/// Shared counters a running extraction updates (read by the job's progress
/// loop on another thread).
#[derive(Debug, Default)]
pub struct ExtractProgress {
    pub entries: AtomicU64,
    pub bytes: AtomicU64,
}

/// Limits for one extraction.
#[derive(Debug, Clone, Copy)]
pub struct ExtractLimits {
    pub max_bytes: u64,
    pub max_entries: u64,
    /// True when `max_bytes` comes from the user's free quota (for the
    /// error message).
    pub quota_bound: bool,
}

impl Default for ExtractLimits {
    fn default() -> Self {
        Self {
            max_bytes: MAX_EXTRACT_BYTES,
            max_entries: MAX_EXTRACT_ENTRIES,
            quota_bound: false,
        }
    }
}

/// Split an archive path into validated components. `None` for the archive
/// root itself (`./`). Backslashes count as separators in zip archives made
/// on Windows.
fn entry_parts(raw: &str, backslash_separates: bool) -> AppResult<Option<Vec<String>>> {
    let text = if backslash_separates {
        raw.replace('\\', "/")
    } else {
        raw.to_string()
    };
    if text.starts_with('/') {
        return Err(unsafe_path(raw));
    }
    let mut parts = Vec::new();
    for part in text.split('/') {
        match part {
            "" | "." => continue,
            ".." => return Err(unsafe_path(raw)),
            other => {
                safe_path::validate_new_name(other).map_err(|_| unsafe_path(raw))?;
                parts.push(other.to_string());
            }
        }
    }
    if parts.is_empty() {
        return Ok(None);
    }
    Ok(Some(parts))
}

fn unsafe_path(raw: &str) -> AppError {
    let shown: String = raw.chars().filter(|c| !c.is_control()).take(120).collect();
    AppError::bad_request(format!(
        "the archive has an unsafe or invalid path and was not extracted: {shown}"
    ))
}

fn io_error(error: io::Error) -> AppError {
    match error.raw_os_error() {
        Some(28) => AppError::internal("not enough disk space on the server"),
        Some(122) => AppError::internal("storage quota exceeded on the server"),
        _ => error.into(),
    }
}

/// Create the folders above `parts` inside `root` (never through a file).
fn ensure_dirs(root: &Path, parts: &[String], stats: &mut ExtractStats) -> AppResult<PathBuf> {
    let mut current = root.to_path_buf();
    for part in parts {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return Err(AppError::bad_request(format!(
                    "the archive puts a folder where it already has a file: {}",
                    parts.join("/")
                )))
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current).map_err(io_error)?;
                fs::set_permissions(&current, fs::Permissions::from_mode(0o755)).ok();
                stats.dirs += 1;
            }
            Err(e) => return Err(io_error(e)),
        }
    }
    Ok(current)
}

struct Writer<'a> {
    root: &'a Path,
    limits: ExtractLimits,
    stats: ExtractStats,
    entries: u64,
    progress: &'a ExtractProgress,
    cancelled: &'a dyn Fn() -> bool,
}

impl Writer<'_> {
    fn count_entry(&mut self) -> AppResult<()> {
        self.entries += 1;
        self.progress.entries.store(self.entries, Ordering::Relaxed);
        if self.entries > self.limits.max_entries {
            return Err(AppError::bad_request(format!(
                "the archive has more than {} entries",
                self.limits.max_entries
            )));
        }
        if (self.cancelled)() {
            return Err(AppError::Cancelled);
        }
        Ok(())
    }

    fn dir(&mut self, parts: &[String]) -> AppResult<()> {
        ensure_dirs(self.root, parts, &mut self.stats)?;
        Ok(())
    }

    fn file(&mut self, parts: &[String], reader: &mut dyn Read, executable: bool) -> AppResult<()> {
        let (name, parents) = parts
            .split_last()
            .ok_or_else(|| AppError::bad_request("empty archive entry"))?;
        let dir = ensure_dirs(self.root, parents, &mut self.stats)?;
        let dest = dir.join(name);
        match fs::symlink_metadata(&dest) {
            // A later entry with the same name wins (tar semantics).
            Ok(meta) if meta.is_file() => {
                let len = meta.len();
                fs::remove_file(&dest).map_err(io_error)?;
                self.stats.bytes = self.stats.bytes.saturating_sub(len);
                self.stats.files = self.stats.files.saturating_sub(1);
            }
            Ok(_) => {
                return Err(AppError::bad_request(format!(
                    "the archive puts a file where it already has a folder: {}",
                    parts.join("/")
                )))
            }
            Err(_) => {}
        }
        let mut out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
            .map_err(io_error)?;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            if (self.cancelled)() {
                return Err(AppError::Cancelled);
            }
            let n = reader.read(&mut buffer).map_err(|e| {
                AppError::bad_request(format!(
                    "the archive is damaged at {}: {e}",
                    parts.join("/")
                ))
            })?;
            if n == 0 {
                break;
            }
            self.stats.bytes = self.stats.bytes.saturating_add(n as u64);
            self.progress
                .bytes
                .store(self.stats.bytes, Ordering::Relaxed);
            if self.stats.bytes > self.limits.max_bytes {
                return Err(if self.limits.quota_bound {
                    AppError::PayloadTooLarge(
                        "the archive is bigger than the space left in your quota",
                    )
                } else {
                    AppError::PayloadTooLarge("the archive expands beyond the size limit")
                });
            }
            out.write_all(&buffer[..n]).map_err(io_error)?;
        }
        out.flush().map_err(io_error)?;
        let mode = if executable { 0o755 } else { 0o644 };
        fs::set_permissions(&dest, fs::Permissions::from_mode(mode)).ok();
        self.stats.files += 1;
        Ok(())
    }
}

/// Extract `archive` into the empty folder `root`. Blocking.
pub fn extract_blocking(
    archive: &Path,
    format: ArchiveFormat,
    root: &Path,
    limits: ExtractLimits,
    progress: &ExtractProgress,
    cancelled: &dyn Fn() -> bool,
) -> AppResult<ExtractStats> {
    let file = safe_path::open_read_no_follow(archive).map_err(io_error)?;
    let mut writer = Writer {
        root,
        limits,
        stats: ExtractStats::default(),
        entries: 0,
        progress,
        cancelled,
    };
    match format {
        ArchiveFormat::Zip => extract_zip(file, &mut writer)?,
        ArchiveFormat::Tar => extract_tar(file, &mut writer)?,
        ArchiveFormat::TarGz => extract_tar(flate2::read::GzDecoder::new(file), &mut writer)?,
        ArchiveFormat::TarXz => extract_tar(xz2::read::XzDecoder::new(file), &mut writer)?,
    }
    Ok(writer.stats)
}

fn damaged(error: impl std::fmt::Display) -> AppError {
    AppError::bad_request(format!("the archive could not be read: {error}"))
}

fn extract_zip(file: fs::File, writer: &mut Writer<'_>) -> AppResult<()> {
    let mut zip = zip::ZipArchive::new(file).map_err(damaged)?;
    if zip.len() as u64 > writer.limits.max_entries {
        return Err(AppError::bad_request(format!(
            "the archive has more than {} entries",
            writer.limits.max_entries
        )));
    }
    for index in 0..zip.len() {
        writer.count_entry()?;
        let mut entry = zip.by_index(index).map_err(damaged)?;
        if entry.encrypted() {
            return Err(AppError::bad_request(
                "password-protected archives are not supported",
            ));
        }
        let name = entry
            .name()
            .map_err(|_| AppError::bad_request("the archive has a name that is not UTF-8"))?
            .into_owned();
        let Some(parts) = entry_parts(&name, true)? else {
            continue;
        };
        let mode = entry.unix_mode();
        // Python's zipfile and other tools store the permissions alone: no
        // type is an ordinary file, as it is for unzip.
        let kind = mode.map(|mode| mode & 0o170000).filter(|kind| *kind != 0);
        if entry.is_dir() || kind == Some(0o040000) {
            writer.dir(&parts)?;
        } else if entry.is_symlink() || !matches!(kind, None | Some(0o100000)) {
            writer.stats.skipped += 1;
        } else {
            let executable = mode.is_some_and(|mode| mode & 0o111 != 0);
            writer.file(&parts, &mut entry, executable)?;
        }
    }
    Ok(())
}

fn extract_tar<R: Read>(reader: R, writer: &mut Writer<'_>) -> AppResult<()> {
    let mut archive = tar::Archive::new(reader);
    let entries = archive.entries().map_err(damaged)?;
    for entry in entries {
        writer.count_entry()?;
        let mut entry = entry.map_err(damaged)?;
        let raw = entry.path_bytes().into_owned();
        let name = String::from_utf8(raw)
            .map_err(|_| AppError::bad_request("the archive has a name that is not UTF-8"))?;
        let kind = entry.header().entry_type();
        if matches!(
            kind,
            tar::EntryType::XGlobalHeader | tar::EntryType::XHeader | tar::EntryType::GNULongName
        ) {
            continue;
        }
        let Some(parts) = entry_parts(&name, false)? else {
            continue;
        };
        match kind {
            tar::EntryType::Directory => writer.dir(&parts)?,
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let executable = entry.header().mode().is_ok_and(|mode| mode & 0o111 != 0);
                writer.file(&parts, &mut entry, executable)?;
            }
            _ => writer.stats.skipped += 1,
        }
    }
    Ok(())
}

/// A name for `wanted` inside `dir` that nothing uses yet (`a`, `a (2)`, …).
pub fn free_name(dir: &Path, wanted: &str) -> AppResult<String> {
    free_name_but(dir, wanted, &HashSet::new())
}

/// [`free_name`], and none of the names in `but` either.
pub fn free_name_but(dir: &Path, wanted: &str, but: &HashSet<String>) -> AppResult<String> {
    for n in 1..10_000 {
        let candidate = if n == 1 {
            wanted.to_string()
        } else {
            match wanted.rfind('.') {
                Some(dot) if dot > 0 => format!("{} ({n}){}", &wanted[..dot], &wanted[dot..]),
                _ => format!("{wanted} ({n})"),
            }
        };
        if candidate.len() > safe_path::MAX_NAME_BYTES {
            break;
        }
        if but.contains(&candidate) {
            continue;
        }
        match fs::symlink_metadata(dir.join(&candidate)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(e) => return Err(io_error(e)),
            Ok(_) => continue,
        }
    }
    Err(AppError::Conflict(format!("no free name for \"{wanted}\"")))
}

/// Move what was extracted into `staging` to its final place in `dest` and
/// return the new name. One top-level item keeps its own name; anything else
/// becomes a folder named after the archive.
pub fn place_blocking(staging: &Path, dest: &Path, archive_name: &str) -> AppResult<String> {
    let mut top = Vec::new();
    for entry in fs::read_dir(staging).map_err(io_error)? {
        top.push(entry.map_err(io_error)?.path());
        if top.len() > 1 {
            break;
        }
    }
    if top.len() == 1 {
        let only = &top[0];
        let wanted = only
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("extracted")
            .to_string();
        let name = free_name(dest, &wanted)?;
        fs::rename(only, dest.join(&name)).map_err(io_error)?;
        fs::remove_dir(staging).map_err(io_error)?;
        return Ok(name);
    }
    let name = free_name(dest, &folder_name_for(archive_name))?;
    fs::rename(staging, dest.join(&name)).map_err(io_error)?;
    fs::set_permissions(dest.join(&name), fs::Permissions::from_mode(0o755)).ok();
    Ok(name)
}

/// Background body of `POST /api/files/extract`.
pub async fn run_extract_job(
    ctx: JobContext,
    pool: SqlitePool,
    storage: Storage,
    events: EventBus,
    actor: AuthUser,
    path: String,
) -> AppResult<Value> {
    let mut affected = Vec::new();
    let outcome = extract_job_inner(&ctx, &pool, &storage, &actor, &path, &mut affected).await;
    realtime::publish_commit(&events, &pool, &actor, "extract", &affected, None, true).await;
    let (ok, detail) = match &outcome {
        Ok(value) => (true, value.to_string()),
        Err(error) => (false, error.public_message()),
    };
    transfer::audit_job(
        &pool,
        "file.extract",
        &actor,
        &ctx.id,
        std::slice::from_ref(&path),
        ok,
        detail,
    )
    .await;
    outcome
}

/// Check an extract request before the job is queued (and again when it runs).
pub async fn plan_extract(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
) -> AppResult<(
    crate::storage::ResolvedPath,
    crate::storage::ResolvedPath,
    ArchiveFormat,
)> {
    let archive = ops::require_file(pool, storage, user, path, Access::Read).await?;
    let format = detect_format(archive.name()).ok_or_else(|| {
        AppError::bad_request("only .zip, .tar, .tar.gz and .tar.xz archives can be extracted")
    })?;
    let parent = archive
        .logical
        .parent()
        .ok_or_else(|| AppError::bad_request("invalid archive path"))?;
    let dest = storage
        .resolve_logical(pool, user, &parent, Access::Write)
        .await?;
    if !dest.physical.is_dir() {
        return Err(AppError::bad_request("destination is not a folder"));
    }
    Ok((archive, dest, format))
}

async fn extract_job_inner(
    ctx: &JobContext,
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
    affected: &mut Vec<String>,
) -> AppResult<Value> {
    let actor = transfer::revalidate_actor(pool, user).await?;
    let (archive, dest, format) = plan_extract(pool, storage, &actor, path).await?;
    let mut limits = ExtractLimits::default();
    if dest.in_home {
        let info = quota::info(pool, actor.id).await?;
        if !info.is_unlimited() {
            limits.max_bytes = limits.max_bytes.min(info.free_bytes().max(0) as u64);
            limits.quota_bound = true;
        }
    }
    let staging = dest
        .physical
        .join(format!("{TEMP_PREFIX}extract-{}", Uuid::new_v4().simple()));
    tokio::fs::create_dir(&staging).await.map_err(io_error)?;

    let progress = Arc::new(ExtractProgress::default());
    let cancel: Arc<AtomicBool> = ctx.cancel_flag();
    let task = {
        let archive_path = archive.physical.clone();
        let staging = staging.clone();
        let progress = progress.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            extract_blocking(&archive_path, format, &staging, limits, &progress, &|| {
                cancel.load(Ordering::Relaxed)
            })
        })
    };
    tokio::pin!(task);
    let label = format!("Extracting {}", archive.name());
    let result = loop {
        tokio::select! {
            joined = &mut task => break joined.map_err(AppError::from).and_then(|r| r),
            _ = tokio::time::sleep(Duration::from_millis(500)) => {
                let entries = progress.entries.load(Ordering::Relaxed);
                ctx.progress(entries, 0, &format!("{label} ({entries} items)")).await;
            }
        }
    };
    let stats = match result {
        Ok(stats) => stats,
        Err(error) => {
            let _ = transfer::remove_path(&staging).await;
            return Err(error);
        }
    };

    // Count the new bytes against the quota before they become visible.
    let reserved = if dest.in_home {
        let bytes = i64::try_from(stats.bytes).unwrap_or(i64::MAX);
        if !quota::reserve(pool, actor.id, bytes).await? {
            let _ = transfer::remove_path(&staging).await;
            return Err(AppError::PayloadTooLarge("storage quota exceeded"));
        }
        Some(bytes)
    } else {
        None
    };
    let placed = {
        let staging = staging.clone();
        let dest_dir = dest.physical.clone();
        let archive_name = archive.name().to_string();
        tokio::task::spawn_blocking(move || place_blocking(&staging, &dest_dir, &archive_name))
            .await
            .map_err(AppError::from)
            .and_then(|r| r)
    };
    let name = match placed {
        Ok(name) => name,
        Err(error) => {
            if let Some(bytes) = reserved {
                let _ = quota::rollback(pool, actor.id, bytes).await;
            }
            let _ = transfer::remove_path(&staging).await;
            return Err(error);
        }
    };
    if let Some(bytes) = reserved {
        quota::commit(pool, actor.id, bytes, bytes).await?;
    }
    let target = dest.logical.child(&name)?.as_string();
    affected.push(target.clone());
    ctx.progress(1, 1, &format!("Extracted {}", archive.name()))
        .await;
    Ok(json!({
        "path": target,
        "files": stats.files,
        "folders": stats.dirs,
        "skipped": stats.skipped,
        "bytes": stats.bytes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> ExtractLimits {
        ExtractLimits::default()
    }

    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        use zip::write::{SimpleFileOptions, ZipWriter};
        let file = fs::File::create(path).unwrap();
        let mut zip = ZipWriter::new(file);
        for (name, data) in entries {
            if name.ends_with('/') {
                zip.add_directory(*name, SimpleFileOptions::default())
                    .unwrap();
            } else {
                zip.start_file(*name, SimpleFileOptions::default()).unwrap();
                zip.write_all(data).unwrap();
            }
        }
        zip.finish().unwrap();
    }

    fn make_tar_gz(
        path: &Path,
        build: impl FnOnce(&mut tar::Builder<flate2::write::GzEncoder<fs::File>>),
    ) {
        let file = fs::File::create(path).unwrap();
        let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
            file,
            flate2::Compression::fast(),
        ));
        build(&mut builder);
        builder.into_inner().unwrap().finish().unwrap();
    }

    fn extract(
        archive: &Path,
        format: ArchiveFormat,
        out: &Path,
        limits: ExtractLimits,
    ) -> AppResult<ExtractStats> {
        fs::create_dir_all(out).unwrap();
        extract_blocking(
            archive,
            format,
            out,
            limits,
            &ExtractProgress::default(),
            &|| false,
        )
    }

    #[test]
    fn formats_and_folder_names() {
        assert_eq!(detect_format("a.ZIP"), Some(ArchiveFormat::Zip));
        assert_eq!(detect_format("a.tar.gz"), Some(ArchiveFormat::TarGz));
        assert_eq!(detect_format("a.tgz"), Some(ArchiveFormat::TarGz));
        assert_eq!(detect_format("a.tar.xz"), Some(ArchiveFormat::TarXz));
        assert_eq!(detect_format("a.tar"), Some(ArchiveFormat::Tar));
        assert_eq!(detect_format("a.rar"), None);
        assert_eq!(folder_name_for("photos.tar.gz"), "photos");
        assert_eq!(folder_name_for("Photos.ZIP"), "Photos");
        assert_eq!(folder_name_for(".zip"), ".zip contents");
    }

    #[test]
    fn unsafe_paths_are_refused() {
        assert!(entry_parts("../x", false).is_err());
        assert!(entry_parts("a/../../x", false).is_err());
        assert!(entry_parts("/etc/passwd", false).is_err());
        assert!(entry_parts("..\\x", true).is_err());
        assert!(entry_parts(&format!("a/{TEMP_PREFIX}x"), false).is_err());
        assert!(entry_parts("a/b\u{7}c", false).is_err());
        assert_eq!(
            entry_parts("./a//b/", false).unwrap(),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert_eq!(entry_parts("./", false).unwrap(), None);
        // A backslash is part of the name in a tar archive, which File
        // Station names refuse.
        assert!(entry_parts("a\\b", false).is_err());
    }

    #[test]
    fn extracts_a_zip() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.zip");
        make_zip(
            &archive,
            &[
                ("docs/", b""),
                ("docs/a.txt", b"hello"),
                ("top.txt", b"top"),
                ("win\\b.txt", b"b"),
            ],
        );
        let out = dir.path().join("out");
        let stats = extract(&archive, ArchiveFormat::Zip, &out, limits()).unwrap();
        assert_eq!(stats.files, 3);
        assert_eq!(stats.bytes, 9);
        assert_eq!(fs::read(out.join("docs/a.txt")).unwrap(), b"hello");
        assert_eq!(fs::read(out.join("win/b.txt")).unwrap(), b"b");
    }

    #[test]
    fn a_zip_file_with_permissions_and_no_type_is_extracted() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("python.zip");
        make_zip(&archive, &[("a.txt", b"one"), ("b.txt", b"two")]);
        // `ZipFile.writestr` in Python writes 0600 without a file type, which
        // the writer above cannot, so the central directory is changed here:
        // its external attributes are 38 bytes into each entry.
        let mut bytes = fs::read(&archive).unwrap();
        let entries: Vec<usize> = (0..bytes.len() - 4)
            .filter(|at| bytes[*at..].starts_with(b"PK\x01\x02"))
            .collect();
        assert_eq!(entries.len(), 2);
        for (at, mode) in entries.into_iter().zip([0o600_u32, 0o120_777]) {
            bytes[at + 5] = 3; // made on Unix
            bytes[at + 38..at + 42].copy_from_slice(&(mode << 16).to_le_bytes());
        }
        fs::write(&archive, bytes).unwrap();
        let out = dir.path().join("out");
        let stats = extract(&archive, ArchiveFormat::Zip, &out, limits()).unwrap();
        assert_eq!((stats.files, stats.skipped), (1, 1));
        assert_eq!(fs::read(out.join("a.txt")).unwrap(), b"one");
        // A link stays out.
        assert!(fs::symlink_metadata(out.join("b.txt")).is_err());
    }

    #[test]
    fn a_zip_with_traversal_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("evil.zip");
        make_zip(&archive, &[("ok.txt", b"1"), ("../escape.txt", b"2")]);
        let out = dir.path().join("out");
        assert!(extract(&archive, ArchiveFormat::Zip, &out, limits()).is_err());
        assert!(!dir.path().join("escape.txt").exists());
    }

    #[test]
    fn tar_links_and_devices_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("a.tar.gz");
        make_tar_gz(&archive, |builder| {
            let mut header = tar::Header::new_gnu();
            header.set_size(3);
            header.set_mode(0o755);
            header.set_entry_type(tar::EntryType::Regular);
            builder
                .append_data(&mut header, "bin/run.sh", &b"abc"[..])
                .unwrap();
            let mut link = tar::Header::new_gnu();
            link.set_size(0);
            link.set_entry_type(tar::EntryType::Symlink);
            builder
                .append_link(&mut link, "bin/passwd", "/etc/passwd")
                .unwrap();
            let mut hard = tar::Header::new_gnu();
            hard.set_size(0);
            hard.set_entry_type(tar::EntryType::Link);
            builder
                .append_link(&mut hard, "bin/hard", "bin/run.sh")
                .unwrap();
        });
        let out = dir.path().join("out");
        let stats = extract(&archive, ArchiveFormat::TarGz, &out, limits()).unwrap();
        assert_eq!(stats.files, 1);
        assert_eq!(stats.skipped, 2);
        assert!(fs::symlink_metadata(out.join("bin/passwd")).is_err());
        let mode = fs::metadata(out.join("bin/run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[test]
    fn the_byte_budget_counts_what_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("big.zip");
        make_zip(
            &archive,
            &[("a.bin", &[0u8; 4096]), ("b.bin", &[0u8; 4096])],
        );
        let out = dir.path().join("out");
        let err = extract(
            &archive,
            ArchiveFormat::Zip,
            &out,
            ExtractLimits {
                max_bytes: 5000,
                quota_bound: true,
                ..limits()
            },
        )
        .unwrap_err();
        assert!(matches!(err, AppError::PayloadTooLarge(_)));
    }

    #[test]
    fn the_entry_limit_holds() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("many.zip");
        make_zip(&archive, &[("a", b"1"), ("b", b"2"), ("c", b"3")]);
        let out = dir.path().join("out");
        assert!(extract(
            &archive,
            ArchiveFormat::Zip,
            &out,
            ExtractLimits {
                max_entries: 2,
                ..limits()
            }
        )
        .is_err());
    }

    #[test]
    fn placing_keeps_a_single_top_folder_and_avoids_clashes() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path();
        // One top-level folder: it keeps its own name, numbered on a clash.
        fs::create_dir_all(dest.join("photos")).unwrap();
        let staging = dest.join(format!("{TEMP_PREFIX}s1"));
        fs::create_dir_all(staging.join("photos/2026")).unwrap();
        assert_eq!(
            place_blocking(&staging, dest, "x.zip").unwrap(),
            "photos (2)"
        );
        assert!(dest.join("photos (2)/2026").is_dir());
        assert!(!staging.exists());
        // Several items: a folder named after the archive.
        let staging = dest.join(format!("{TEMP_PREFIX}s2"));
        fs::create_dir_all(&staging).unwrap();
        fs::write(staging.join("a.txt"), b"a").unwrap();
        fs::write(staging.join("b.txt"), b"b").unwrap();
        assert_eq!(
            place_blocking(&staging, dest, "notes.tar.gz").unwrap(),
            "notes"
        );
        assert!(dest.join("notes/a.txt").is_file());
    }
}
