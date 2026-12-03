//! The root helper's side of File Station's Server folders: the server's own
//! files, read and changed as root ([`super::Request::Files`]).
//!
//! The web server decides who may ask (administrators, and the accounts an
//! administrator allowed) and which places stay put
//! (`crate::storage::server`); this side checks paths, keeps owners sensible
//! and answers. New items are owned like the folder they land in; a replaced
//! file keeps its owner and mode; a link is written through to its target.

use std::{
    collections::HashMap,
    ffi::CStr,
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use rand::RngCore;
use serde_json::{json, Value};
use tokio::{io::AsyncReadExt, net::unix::OwnedWriteHalf};

use super::{
    helper::{refuse, respond, Refusal},
    valid_server_path, FileAction, FileOwner, FileStat,
};

/// The most entries one listing answers with.
pub const MAX_LIST: usize = 20_000;
/// Files that say they are empty (`/proc`, `/sys`) are read up to this.
const SMALL_READ: u64 = 1 << 20;
/// Temporary names while a file is written (File Station hides them).
const TEMP_PREFIX: &str = ".rast-tmp-";

/// Answer one [`FileAction`] on `writer`.
pub async fn serve(writer: &mut OwnedWriteHalf, action: FileAction) {
    if let FileAction::Read {
        path,
        offset,
        length,
    } = action
    {
        return read(writer, path, offset, length).await;
    }
    let answer = tokio::task::spawn_blocking(move || run(action)).await;
    match answer {
        Ok(Ok(mut value)) => {
            if let Some(object) = value.as_object_mut() {
                object.insert("ok".into(), Value::Bool(true));
            }
            let _ = respond(writer, value).await;
        }
        Ok(Err(refusal)) => refuse(writer, refusal).await,
        Err(_) => refuse(writer, Refusal::new("io", "the file work stopped")).await,
    }
}

fn run(action: FileAction) -> Result<Value, Refusal> {
    match action {
        FileAction::List { path } => list(&path),
        FileAction::Stat { path } => {
            checked(&path)?;
            Ok(json!({ "entry": stat_entry(Path::new(&path), &mut Names::default())? }))
        }
        FileAction::Read { .. } => Err(Refusal::new("invalid", "reads answer as a stream")),
        FileAction::Mkdir { path } => mkdir(&path),
        FileAction::Put {
            from,
            to,
            overwrite,
        } => put(&from, &to, overwrite),
        FileAction::Copy { from, to, owner } => copy(&from, &to, owner),
        FileAction::Move { from, to } => move_to(&from, &to),
        FileAction::Delete { path } => delete(&path),
        FileAction::Size { path } => size(&path),
    }
}

// ---------------------------------------------------------------------------
// Paths and errors

fn checked(path: &str) -> Result<&Path, Refusal> {
    if valid_server_path(path) {
        Ok(Path::new(path))
    } else {
        Err(Refusal::new("invalid", "an absolute server path is needed"))
    }
}

/// `/proc`, `/sys` and `/dev` show the kernel's state: read only.
fn pseudo(path: &Path) -> bool {
    ["/proc", "/sys", "/dev"]
        .iter()
        .any(|top| path.starts_with(top))
}

fn changeable(path: &str) -> Result<&Path, Refusal> {
    let path = checked(path)?;
    if path == Path::new("/") {
        return Err(Refusal::new(
            "protected",
            "the server's root folder stays as it is",
        ));
    }
    if pseudo(path) {
        return Err(Refusal::new(
            "protected",
            "/proc, /sys and /dev show the kernel's state and stay read only",
        ));
    }
    Ok(path)
}

fn io_refusal(path: &Path, error: io::Error) -> Refusal {
    let code = match error.kind() {
        io::ErrorKind::NotFound => "not_found",
        io::ErrorKind::AlreadyExists => "exists",
        io::ErrorKind::PermissionDenied => "denied",
        _ => match error.raw_os_error() {
            Some(libc::ENOSPC) => "no_space",
            Some(libc::EROFS) => "read_only",
            Some(libc::ENOTEMPTY) => "not_empty",
            Some(libc::EBUSY) => "busy",
            _ => "io",
        },
    };
    Refusal::new(code, format!("{}: {error}", path.display()))
}

fn io_at(path: &Path) -> impl Fn(io::Error) -> Refusal + '_ {
    move |error| io_refusal(path, error)
}

/// Nothing may be at `path` yet.
fn must_be_new(path: &Path) -> Result<(), Refusal> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(Refusal::new(
            "exists",
            format!("{} already exists", path.display()),
        )),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io_refusal(path, error)),
    }
}

/// The folder `path` goes in, which must be one.
fn folder_of(path: &Path) -> Result<(PathBuf, Metadata), Refusal> {
    let parent = path
        .parent()
        .ok_or_else(|| Refusal::new("invalid", "the server's root has no folder"))?;
    let meta = fs::metadata(parent).map_err(io_at(parent))?;
    if !meta.is_dir() {
        return Err(Refusal::new(
            "not_dir",
            format!("{} is not a folder", parent.display()),
        ));
    }
    Ok((parent.to_path_buf(), meta))
}

fn temp_name(folder: &Path) -> PathBuf {
    let mut bytes = [0u8; 8];
    rand::rng().fill_bytes(&mut bytes);
    let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    folder.join(format!("{TEMP_PREFIX}{suffix}"))
}

// ---------------------------------------------------------------------------
// Owners

/// User and group names, looked up once per answer.
#[derive(Default)]
struct Names {
    users: HashMap<u32, String>,
    groups: HashMap<u32, String>,
}

impl Names {
    fn user(&mut self, uid: u32) -> String {
        self.users
            .entry(uid)
            .or_insert_with(|| {
                super::helper::passwd_by_uid(uid)
                    .map(|p| p.name)
                    .unwrap_or_else(|| uid.to_string())
            })
            .clone()
    }

    fn group(&mut self, gid: u32) -> String {
        self.groups
            .entry(gid)
            .or_insert_with(|| group_name(gid).unwrap_or_else(|| gid.to_string()))
            .clone()
    }
}

fn group_name(gid: u32) -> Option<String> {
    let mut buffer = vec![0 as libc::c_char; 16 * 1024];
    // SAFETY: zeroed is a valid `group` for getgrgid_r to fill.
    let mut entry: libc::group = unsafe { std::mem::zeroed() };
    let mut found: *mut libc::group = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call; `buffer` outlives `entry`.
    let rc = unsafe {
        libc::getgrgid_r(
            gid,
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        )
    };
    if rc != 0 || found.is_null() || entry.gr_name.is_null() {
        return None;
    }
    // SAFETY: getgrgid_r filled gr_name with a NUL terminated string in `buffer`.
    Some(
        unsafe { CStr::from_ptr(entry.gr_name) }
            .to_string_lossy()
            .into_owned(),
    )
}

fn set_owner(path: &Path, uid: u32, gid: u32) -> io::Result<()> {
    std::os::unix::fs::lchown(path, Some(uid), Some(gid))
}

// ---------------------------------------------------------------------------
// Entries

fn modified_ms(meta: &Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

fn special_of(meta: &Metadata) -> Option<String> {
    let kind = meta.file_type();
    let name = if kind.is_socket() {
        "socket"
    } else if kind.is_fifo() {
        "fifo"
    } else if kind.is_char_device() {
        "char"
    } else if kind.is_block_device() {
        "block"
    } else {
        return None;
    };
    Some(name.to_string())
}

fn stat_entry(path: &Path, names: &mut Names) -> Result<FileStat, Refusal> {
    let own = fs::symlink_metadata(path).map_err(io_at(path))?;
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".to_string());
    let (meta, link, broken) = if own.file_type().is_symlink() {
        let target = fs::read_link(path)
            .ok()
            .map(|target| target.to_string_lossy().into_owned());
        match fs::metadata(path) {
            Ok(meta) => (meta, target, false),
            Err(_) => (own.clone(), target, true),
        }
    } else {
        (own.clone(), None, false)
    };
    let is_dir = !broken && meta.is_dir();
    Ok(FileStat {
        name,
        kind: if is_dir { "dir" } else { "file" }.to_string(),
        size: if is_dir || broken || !meta.is_file() {
            0
        } else {
            meta.len()
        },
        modified: modified_ms(&own),
        mode: meta.mode() & 0o7777,
        owner: names.user(own.uid()),
        group: names.group(own.gid()),
        link,
        special: if broken {
            Some("broken".into())
        } else {
            special_of(&meta)
        },
    })
}

fn list(path: &str) -> Result<Value, Refusal> {
    let folder = checked(path)?;
    let meta = fs::metadata(folder).map_err(io_at(folder))?;
    if !meta.is_dir() {
        return Err(Refusal::new(
            "not_dir",
            format!("{} is not a folder", folder.display()),
        ));
    }
    let mut names = Names::default();
    let mut entries = Vec::new();
    let mut unnamed = 0u64;
    let mut truncated = false;
    for entry in fs::read_dir(folder).map_err(io_at(folder))? {
        let Ok(entry) = entry else { continue };
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            // Names that are not UTF-8 have no File Station path.
            unnamed += 1;
            continue;
        };
        if name.starts_with(TEMP_PREFIX) {
            continue;
        }
        if entries.len() >= MAX_LIST {
            truncated = true;
            break;
        }
        // Gone since the listing began: left out.
        if let Ok(stat) = stat_entry(&folder.join(name), &mut names) {
            entries.push(stat);
        }
    }
    Ok(json!({ "entries": entries, "truncated": truncated, "unnamed": unnamed }))
}

// ---------------------------------------------------------------------------
// Reading

async fn read(writer: &mut OwnedWriteHalf, path: String, offset: u64, length: u64) {
    let opened = tokio::task::spawn_blocking(move || open_for_read(&path, offset, length)).await;
    let (source, size, length) = match opened {
        Ok(Ok(opened)) => opened,
        Ok(Err(refusal)) => return refuse(writer, refusal).await,
        Err(_) => return refuse(writer, Refusal::new("io", "the read stopped")).await,
    };
    if respond(writer, json!({"ok": true, "size": size, "length": length}))
        .await
        .is_err()
    {
        return;
    }
    match source {
        Source::File(file) => {
            let mut file = tokio::fs::File::from_std(file).take(length);
            let _ = tokio::io::copy(&mut file, writer).await;
        }
        Source::Bytes(bytes) => {
            let _ = tokio::io::AsyncWriteExt::write_all(writer, &bytes).await;
        }
    }
    let _ = tokio::io::AsyncWriteExt::flush(writer).await;
}

enum Source {
    File(File),
    Bytes(Vec<u8>),
}

/// The file at `path` from `offset`, its size and how much of it comes.
fn open_for_read(path: &str, offset: u64, length: u64) -> Result<(Source, u64, u64), Refusal> {
    let path = checked(path)?;
    // Only regular files: a FIFO or device would wait or never end.
    let meta = fs::metadata(path).map_err(io_at(path))?;
    if !meta.is_file() {
        return Err(Refusal::new("not_file", "only files can be opened"));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .map_err(io_at(path))?;
    let opened = file.metadata().map_err(io_at(path))?;
    if !opened.is_file() {
        return Err(Refusal::new("not_file", "only files can be opened"));
    }
    let size = opened.len();
    if size == 0 {
        // /proc and /sys files say they are empty and still have text.
        let mut bytes = Vec::new();
        (&mut file)
            .take(SMALL_READ)
            .read_to_end(&mut bytes)
            .map_err(io_at(path))?;
        let start = (offset as usize).min(bytes.len());
        let end = start.saturating_add(length as usize).min(bytes.len());
        let total = bytes.len() as u64;
        let part = bytes[start..end].to_vec();
        let length = part.len() as u64;
        return Ok((Source::Bytes(part), total, length));
    }
    let start = offset.min(size);
    let length = length.min(size - start);
    file.seek(SeekFrom::Start(start)).map_err(io_at(path))?;
    Ok((Source::File(file), size, length))
}

// ---------------------------------------------------------------------------
// Changes

fn mkdir(path: &str) -> Result<Value, Refusal> {
    let path = changeable(path)?;
    let (_, folder) = folder_of(path)?;
    fs::create_dir(path).map_err(io_at(path))?;
    let settle = || -> io::Result<()> {
        set_owner(path, folder.uid(), folder.gid())?;
        fs::set_permissions(path, Permissions::from_mode(0o755))
    };
    if let Err(error) = settle() {
        let _ = fs::remove_dir(path);
        return Err(io_refusal(path, error));
    }
    Ok(json!({ "entry": stat_entry(path, &mut Names::default())? }))
}

fn put(from: &str, to: &str, overwrite: bool) -> Result<Value, Refusal> {
    let from = Path::new(from);
    let upload = fs::symlink_metadata(from).map_err(io_at(from))?;
    if !upload.is_file() {
        return Err(Refusal::new("invalid", "the upload is not a file"));
    }
    let to = changeable(to)?;
    // A link (such as /etc/resolv.conf) stays a link: its target changes.
    let target = match fs::symlink_metadata(to) {
        Ok(meta) if meta.file_type().is_symlink() => {
            let target = fs::canonicalize(to).map_err(io_at(to))?;
            if pseudo(&target) || target == Path::new("/") {
                return Err(Refusal::new(
                    "protected",
                    "that link leads to a read-only place",
                ));
            }
            target
        }
        Ok(_) => to.to_path_buf(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => to.to_path_buf(),
        Err(error) => return Err(io_refusal(to, error)),
    };
    let existing = match fs::symlink_metadata(&target) {
        Ok(meta) => Some(meta),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(io_refusal(&target, error)),
    };
    let (folder_path, folder) = folder_of(&target)?;
    let (uid, gid, mode) = match &existing {
        Some(_) if !overwrite => {
            return Err(Refusal::new(
                "exists",
                format!("{} already exists", target.display()),
            ))
        }
        Some(meta) if !meta.is_file() => {
            return Err(Refusal::new(
                "not_file",
                format!("{} is not a file", target.display()),
            ))
        }
        Some(meta) => (meta.uid(), meta.gid(), meta.mode() & 0o7777),
        None => (folder.uid(), folder.gid(), 0o644),
    };
    let temp = temp_name(&folder_path);
    match fs::rename(from, &temp) {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
            if let Err(error) = fs::copy(from, &temp) {
                let _ = fs::remove_file(&temp);
                return Err(io_refusal(&target, error));
            }
            let _ = fs::remove_file(from);
        }
        Err(error) => return Err(io_refusal(&target, error)),
    }
    let settle = || -> io::Result<()> {
        // chown clears set-id bits: the mode goes on after it.
        set_owner(&temp, uid, gid)?;
        fs::set_permissions(&temp, Permissions::from_mode(mode))?;
        File::open(&temp)?.sync_all()?;
        fs::rename(&temp, &target)
    };
    if let Err(error) = settle() {
        let _ = fs::remove_file(&temp);
        return Err(io_refusal(&target, error));
    }
    Ok(json!({ "entry": stat_entry(&target, &mut Names::default())? }))
}

/// Who new copies belong to.
#[derive(Clone, Copy)]
enum Owners {
    /// Each copy keeps its original's owner (moves across file systems).
    Kept,
    /// Everything belongs to this account.
    To(u32, u32),
}

struct Copier {
    owners: Owners,
    /// Links are made again as links (else they stay behind).
    links: bool,
    /// Normalise modes for RAST's storage (owner can read and write).
    storage: bool,
    skipped: u64,
}

impl Copier {
    fn copy(&mut self, from: &Path, to: &Path, top: bool) -> io::Result<()> {
        // Into storage the item picked is followed when it is a link; links
        // inside it stay behind.
        let meta = if top && !self.links {
            fs::metadata(from)?
        } else {
            fs::symlink_metadata(from)?
        };
        let (uid, gid) = match self.owners {
            Owners::Kept => (meta.uid(), meta.gid()),
            Owners::To(uid, gid) => (uid, gid),
        };
        let kind = meta.file_type();
        if kind.is_dir() {
            fs::create_dir(to)?;
            for entry in fs::read_dir(from)? {
                let entry = entry?;
                self.copy(&entry.path(), &to.join(entry.file_name()), false)?;
            }
            set_owner(to, uid, gid)?;
            let mode = if self.storage {
                (meta.mode() & 0o777) | 0o700
            } else {
                meta.mode() & 0o7777
            };
            fs::set_permissions(to, Permissions::from_mode(mode))?;
        } else if kind.is_file() {
            fs::copy(from, to)?;
            set_owner(to, uid, gid)?;
            let mode = if self.storage {
                (meta.mode() & 0o777) | 0o600
            } else {
                meta.mode() & 0o7777
            };
            fs::set_permissions(to, Permissions::from_mode(mode))?;
            if let Ok(modified) = meta.modified() {
                let _ = File::options()
                    .write(true)
                    .open(to)
                    .and_then(|file| file.set_modified(modified));
            }
        } else if kind.is_symlink() && self.links {
            std::os::unix::fs::symlink(fs::read_link(from)?, to)?;
            set_owner(to, uid, gid)?;
        } else {
            self.skipped += 1;
        }
        Ok(())
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// `from` and `to` for a copy or move: `to` new, not inside `from`.
fn pair<'a>(from: &'a str, to: &'a str) -> Result<(&'a Path, &'a Path), Refusal> {
    let from = checked(from)?;
    let to = changeable(to)?;
    if from == Path::new("/") || pseudo(from) {
        return Err(Refusal::new(
            "protected",
            "the server's root, /proc, /sys and /dev are copied file by file",
        ));
    }
    if to.starts_with(from) {
        return Err(Refusal::new("invalid", "a folder cannot go into itself"));
    }
    fs::symlink_metadata(from).map_err(io_at(from))?;
    must_be_new(to)?;
    Ok((from, to))
}

fn copy(from: &str, to: &str, owner: Option<FileOwner>) -> Result<Value, Refusal> {
    // Copies into RAST's storage come from the server; those within the
    // server may also come from RAST's storage (paths the web server gave).
    let (from, to) = pair(from, to)?;
    let (_, folder) = folder_of(to)?;
    let mut copier = match owner {
        Some(FileOwner { uid, gid }) => Copier {
            owners: Owners::To(uid, gid),
            links: false,
            storage: true,
            skipped: 0,
        },
        None => Copier {
            owners: Owners::To(folder.uid(), folder.gid()),
            links: true,
            storage: false,
            skipped: 0,
        },
    };
    if let Err(error) = copier.copy(from, to, true) {
        let _ = remove(to);
        return Err(io_refusal(from, error));
    }
    Ok(json!({
        "entry": stat_entry(to, &mut Names::default())?,
        "skipped": copier.skipped,
    }))
}

/// The server's top folders (`/etc`, `/usr` …) stay where they are.
fn top_folder(path: &Path) -> Result<(), Refusal> {
    if path.parent().is_none_or(|parent| parent == Path::new("/")) {
        return Err(Refusal::new(
            "protected",
            "the server's top folders stay where they are",
        ));
    }
    Ok(())
}

fn move_to(from: &str, to: &str) -> Result<Value, Refusal> {
    top_folder(checked(from)?)?;
    let (from, to) = pair(from, to)?;
    folder_of(to)?;
    match fs::rename(from, to) {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == Some(libc::EXDEV) => {
            let mut copier = Copier {
                owners: Owners::Kept,
                links: true,
                storage: false,
                skipped: 0,
            };
            if let Err(error) = copier.copy(from, to, true) {
                let _ = remove(to);
                return Err(io_refusal(from, error));
            }
            remove(from).map_err(io_at(from))?;
        }
        Err(error) => return Err(io_refusal(from, error)),
    }
    Ok(json!({ "entry": stat_entry(to, &mut Names::default())? }))
}

fn delete(path: &str) -> Result<Value, Refusal> {
    let path = changeable(path)?;
    top_folder(path)?;
    fs::symlink_metadata(path).map_err(io_at(path))?;
    remove(path).map_err(io_at(path))?;
    Ok(json!({}))
}

fn size(path: &str) -> Result<Value, Refusal> {
    let path = checked(path)?;
    let mut bytes = 0u64;
    let mut entries = 0u64;
    for entry in walkdir::WalkDir::new(path)
        .follow_root_links(true)
        .follow_links(false)
        .same_file_system(true)
    {
        let Ok(entry) = entry else { continue };
        entries += 1;
        if entry.file_type().is_file() {
            if let Ok(meta) = entry.metadata() {
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }
    Ok(json!({ "bytes": bytes, "entries": entries }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    fn s(path: &Path) -> String {
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn lists_with_kinds_links_and_owners() {
        let root = dir();
        fs::create_dir(root.path().join("folder")).unwrap();
        fs::write(root.path().join("notes.txt"), b"hello").unwrap();
        std::os::unix::fs::symlink("folder", root.path().join("to-folder")).unwrap();
        std::os::unix::fs::symlink("missing", root.path().join("broken")).unwrap();
        fs::write(root.path().join(".rast-tmp-abc"), b"partial").unwrap();
        let answer = list(&s(root.path())).unwrap();
        let entries: Vec<FileStat> = serde_json::from_value(answer["entries"].clone()).unwrap();
        let find = |name: &str| entries.iter().find(|e| e.name == name).cloned().unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(find("folder").kind, "dir");
        assert_eq!(find("notes.txt").size, 5);
        assert_eq!(find("to-folder").kind, "dir");
        assert_eq!(find("to-folder").link.as_deref(), Some("folder"));
        assert_eq!(find("broken").special.as_deref(), Some("broken"));
        assert!(!find("notes.txt").owner.is_empty());
    }

    #[test]
    fn reads_a_part_and_refuses_folders() {
        let root = dir();
        let file = root.path().join("data.bin");
        fs::write(&file, b"0123456789").unwrap();
        let (source, size, length) = open_for_read(&s(&file), 3, 4).unwrap();
        assert_eq!((size, length), (10, 4));
        let Source::File(mut file) = source else {
            panic!("a file")
        };
        let mut part = vec![0u8; 4];
        file.read_exact(&mut part).unwrap();
        assert_eq!(&part, b"3456");
        assert_eq!(
            open_for_read(&s(root.path()), 0, 1).err().unwrap().code,
            "not_file"
        );
    }

    #[test]
    fn put_replaces_through_a_link_and_keeps_the_mode() {
        let root = dir();
        let real = root.path().join("real.conf");
        fs::write(&real, b"old").unwrap();
        fs::set_permissions(&real, Permissions::from_mode(0o600)).unwrap();
        let link = root.path().join("link.conf");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let upload = root.path().join("upload");
        fs::write(&upload, b"new").unwrap();
        assert_eq!(
            put(&s(&upload), &s(&link), false).err().unwrap().code,
            "exists"
        );
        put(&s(&upload), &s(&link), true).unwrap();
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"new");
        assert_eq!(fs::metadata(&real).unwrap().mode() & 0o777, 0o600);
        assert!(!upload.exists());
    }

    #[test]
    fn copies_folders_with_links_and_moves_them() {
        let root = dir();
        let from = root.path().join("site");
        fs::create_dir_all(from.join("inner")).unwrap();
        fs::write(from.join("inner/index.html"), b"<p>hi</p>").unwrap();
        std::os::unix::fs::symlink("inner/index.html", from.join("home.html")).unwrap();
        let copied = root.path().join("site copy");
        copy(&s(&from), &s(&copied), None).unwrap();
        assert_eq!(
            fs::read(copied.join("inner/index.html")).unwrap(),
            b"<p>hi</p>"
        );
        assert!(fs::symlink_metadata(copied.join("home.html"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            copy(&s(&from), &s(&copied), None).err().unwrap().code,
            "exists"
        );
        assert_eq!(
            copy(&s(&from), &s(&from.join("inner/again")), None)
                .err()
                .unwrap()
                .code,
            "invalid"
        );

        // Into RAST's storage: links stay behind, the owner is the one given.
        let me = FileOwner {
            uid: unsafe { libc::geteuid() },
            gid: unsafe { libc::getegid() },
        };
        let stored = root.path().join("stored");
        let answer = copy(&s(&from), &s(&stored), Some(me)).unwrap();
        assert_eq!(answer["skipped"], 1);
        assert!(!stored.join("home.html").exists());

        let moved = root.path().join("moved");
        move_to(&s(&copied), &s(&moved)).unwrap();
        assert!(!copied.exists());
        assert!(moved.join("inner/index.html").is_file());
        delete(&s(&moved)).unwrap();
        assert!(!moved.exists());
    }

    /// Tests may run as root: the guards are checked with paths that do
    /// nothing even if a guard let them through.
    #[test]
    fn the_root_top_folders_and_kernel_places_stay_put() {
        assert_eq!(changeable("/").err().unwrap().code, "protected");
        assert_eq!(
            changeable("/proc/rast-test").err().unwrap().code,
            "protected"
        );
        assert_eq!(changeable("/sys").err().unwrap().code, "protected");
        assert!(changeable("/etc/rast-test").is_ok());
        assert_eq!(
            top_folder(Path::new("/etc")).err().unwrap().code,
            "protected"
        );
        assert!(top_folder(Path::new("/etc/nginx")).is_ok());
        assert_eq!(
            delete("/rast-test-missing").err().unwrap().code,
            "protected"
        );
        assert_eq!(
            move_to("/rast-test-missing", "/tmp/rast-test-missing")
                .err()
                .unwrap()
                .code,
            "protected"
        );
        assert_eq!(mkdir("/proc/rast-test").err().unwrap().code, "protected");
        // Copying the whole server: the target is in /proc, refused either way.
        assert_eq!(
            copy("/", "/proc/rast-test", None).err().unwrap().code,
            "protected"
        );
        assert_eq!(list("relative").err().unwrap().code, "invalid");
        assert_eq!(list("/a/../b").err().unwrap().code, "invalid");
    }

    #[test]
    fn mkdir_and_size() {
        let root = dir();
        let folder = root.path().join("new");
        mkdir(&s(&folder)).unwrap();
        assert_eq!(fs::metadata(&folder).unwrap().mode() & 0o777, 0o755);
        fs::write(folder.join("a"), b"12345").unwrap();
        let answer = size(&s(&folder)).unwrap();
        assert_eq!(answer["bytes"], 5);
        assert_eq!(answer["entries"], 2);
    }
}
