//! File Station's Server folders: the server's own files under `/server`,
//! read and changed as root through the root helper (`rast-terminal.service`,
//! [`crate::terminal::files`]).
//!
//! Administrators always have them; anyone else only once an administrator
//! allows "Server folders (root)" for the account or one of its groups
//! ([`access::SERVER_FILES`]). For everyone else `/server` stays an ordinary
//! folder name in their Home. The root helper answers only when its status
//! says `files` (RAST 0.11 helpers and later; an older one needs a restart).
//!
//! Places RAST and the system stand on stay put: the root folder, the top
//! folders (`/etc`, `/usr` …), RAST's data, storage and configuration
//! folders and the folders holding them cannot be deleted, moved or renamed
//! here, and `/proc`, `/sys` and `/dev` are read only. Deletes are for good
//! (the recycle bin keeps Home and shared folders only).

use std::{
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use crate::{
    access,
    auth::AuthUser,
    config::Config,
    error::{AppError, AppResult},
    jobs::JobContext,
    storage::{
        ops::{self, BreadcrumbDto, EntryDto, ListingDto, QuotaDto, ServerMeta},
        quota, safe_path, transfer, Access, LogicalPath, Storage,
    },
    terminal::{
        valid_server_path, FileAction, FileOwner, FileStat, TerminalClient, TerminalError,
        FILES_VERSION,
    },
};

/// Where Server folders begin in File Station's paths.
pub const PREFIX: &str = "/server";
/// Their name in File Station.
pub const NAME: &str = "Server";

/// The server path of a File Station path in Server folders (`/server` →
/// `/`, `/server/etc/` → `/etc`); `None` for every other path.
pub fn server_path(logical: &str) -> Option<String> {
    let rest = logical.strip_prefix(PREFIX)?;
    if !(rest.is_empty() || rest.starts_with('/')) {
        return None;
    }
    let trimmed = rest.trim_end_matches('/');
    Some(if trimmed.is_empty() {
        "/".to_string()
    } else {
        trimmed.to_string()
    })
}

/// The File Station path of a server path.
pub fn logical(server: &str) -> String {
    if server == "/" {
        PREFIX.to_string()
    } else {
        format!("{PREFIX}{server}")
    }
}

/// `folder`/`name` as a server path.
pub fn child(folder: &str, name: &str) -> AppResult<String> {
    safe_path::validate_new_name(name)?;
    Ok(if folder == "/" {
        format!("/{name}")
    } else {
        format!("{folder}/{name}")
    })
}

fn parent_of(server: &str) -> String {
    match server.rsplit_once('/') {
        Some(("", _)) | None => "/".to_string(),
        Some((parent, _)) => parent.to_string(),
    }
}

fn name_of(server: &str) -> &str {
    server.rsplit('/').next().unwrap_or("")
}

/// `/proc`, `/sys` and `/dev`: the kernel's state, read only.
fn pseudo(server: &str) -> bool {
    ["/proc", "/sys", "/dev"]
        .iter()
        .any(|top| Path::new(server).starts_with(top))
}

// ---------------------------------------------------------------------------
// Who may, and whether the root helper serves files

fn client() -> TerminalClient {
    TerminalClient::default()
}

/// Whether the root helper works on files: asked at most every half minute
/// (every few seconds while it does not).
pub async fn helper_serves_files() -> bool {
    static SEEN: OnceLock<Mutex<Option<(Instant, bool)>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(None));
    if let Some((at, serves)) = *seen.lock().unwrap_or_else(|e| e.into_inner()) {
        let fresh = if serves { 30 } else { 5 };
        if at.elapsed() < Duration::from_secs(fresh) {
            return serves;
        }
    }
    let serves = match client().status().await {
        Ok(status) => status
            .get("files")
            .and_then(Value::as_u64)
            .is_some_and(|version| version >= u64::from(FILES_VERSION)),
        Err(_) => false,
    };
    *seen.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), serves));
    serves
}

/// Whether the account has Server folders (administrators always do).
pub async fn allowed(pool: &sqlx::SqlitePool, user: &AuthUser) -> AppResult<bool> {
    Ok(access::app_access(pool, user, access::SERVER_FILES)
        .await?
        .allowed)
}

/// The server path for `path` when it is in Server folders and the account
/// has them; `None` sends the path to Home and shared folders as before.
pub async fn target(
    pool: &sqlx::SqlitePool,
    user: &AuthUser,
    path: &str,
) -> AppResult<Option<String>> {
    let Some(server) = server_path(path) else {
        return Ok(None);
    };
    if !allowed(pool, user).await? {
        return Ok(None);
    }
    if !helper_serves_files().await {
        return Err(AppError::unavailable(
            "Server folders open once the root helper runs with file support: \
             `sudo systemctl restart rast-terminal` after updating RAST",
        ));
    }
    if !valid_server_path(&server) {
        return Err(AppError::bad_request("that is not a server path"));
    }
    Ok(Some(server))
}

/// Server folders as a File Station root, when the account has them.
pub async fn root(pool: &sqlx::SqlitePool, user: &AuthUser) -> AppResult<Option<Value>> {
    if !allowed(pool, user).await? || !helper_serves_files().await {
        return Ok(None);
    }
    Ok(Some(
        json!({"name": NAME, "path": PREFIX, "kind": "server", "perms": "root"}),
    ))
}

// ---------------------------------------------------------------------------
// Places that stay put

/// Folders RAST stands on: its data, storage and configuration folders and
/// the terminal helper's socket folder.
fn rast_places(config: &Config) -> Vec<PathBuf> {
    let mut places = vec![config.data_dir.clone(), config.storage_dir.clone()];
    if let Some(folder) = config.loaded_from.as_deref().and_then(Path::parent) {
        places.push(folder.to_path_buf());
    }
    places.push(PathBuf::from("/etc/rast"));
    if let Some(folder) = crate::terminal::socket_path().parent() {
        places.push(folder.to_path_buf());
    }
    // Their real places too, when a link leads there.
    let real: Vec<PathBuf> = places
        .iter()
        .filter_map(|place| std::fs::canonicalize(place).ok())
        .collect();
    places.extend(real);
    places
}

/// Why `server` cannot be deleted, moved or renamed, if it cannot.
pub fn fixed(config: &Config, server: &str) -> Option<&'static str> {
    if server == "/" || parent_of(server) == "/" {
        return Some("the server's top folders stay where they are");
    }
    if pseudo(server) {
        return Some("/proc, /sys and /dev show the kernel's state and stay read only");
    }
    let path = Path::new(server);
    if rast_places(config)
        .iter()
        .any(|place| place.starts_with(path))
    {
        return Some("RAST's own folders (and the folders holding them) stay where they are");
    }
    None
}

fn refuse_fixed(config: &Config, server: &str) -> AppResult<()> {
    match fixed(config, server) {
        Some(why) => Err(AppError::Forbidden(why)),
        None => Ok(()),
    }
}

fn refuse_read_only(server: &str) -> AppResult<()> {
    if pseudo(server) {
        Err(AppError::Forbidden(
            "/proc, /sys and /dev show the kernel's state and stay read only",
        ))
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Answers

/// A helper refusal or failure as an API error.
pub fn error(error: TerminalError) -> AppError {
    match error {
        TerminalError::Off => AppError::unavailable(
            "Server folders need the root helper: `sudo rast terminal enable`",
        ),
        TerminalError::Refused { code, message } => match code.as_str() {
            "not_found" => AppError::NotFound("path not found"),
            "exists" => AppError::conflict(message),
            "protected" | "denied" => AppError::bad_request(message),
            "not_dir" | "not_file" | "invalid" | "not_empty" | "busy" | "read_only" => {
                AppError::bad_request(message)
            }
            "no_space" => AppError::internal("not enough disk space on the server"),
            _ => AppError::internal(message),
        },
        TerminalError::Io(message) => AppError::internal(format!("root helper: {message}")),
    }
}

async fn ask(user: &AuthUser, action: FileAction) -> AppResult<Value> {
    client().files(user.id, action).await.map_err(error)
}

fn stat_from(value: &Value, key: &str) -> AppResult<FileStat> {
    serde_json::from_value(value.get(key).cloned().unwrap_or(Value::Null))
        .map_err(|e| AppError::internal(format!("root helper answer: {e}")))
}

/// A File Station entry for a server entry in `folder`.
pub fn entry(folder: &str, stat: FileStat) -> EntryDto {
    let server = if stat.name == "/" {
        "/".to_string()
    } else if folder == "/" {
        format!("/{}", stat.name)
    } else {
        format!("{folder}/{}", stat.name)
    };
    let is_dir = stat.kind == "dir";
    EntryDto {
        name: if server == "/" {
            NAME.to_string()
        } else {
            stat.name.clone()
        },
        path: logical(&server),
        kind: if is_dir { "dir" } else { "file" }.to_string(),
        size: i64::try_from(stat.size).unwrap_or(i64::MAX),
        modified_at: stat.modified,
        mime: if is_dir {
            String::new()
        } else {
            ops::mime_for_name(&stat.name)
        },
        readable: is_dir || stat.special.is_none(),
        writable: !pseudo(&server),
        trashed: false,
        server: Some(ServerMeta {
            owner: stat.owner,
            group: stat.group,
            mode: format!("{:o}", stat.mode),
            link: stat.link,
            special: stat.special,
        }),
    }
}

/// One server entry. A link to a file has the time of that one, since a save
/// goes through it.
pub async fn stat(user: &AuthUser, server: &str) -> AppResult<EntryDto> {
    let entry = own_stat(user, server).await?;
    let to_a_file = leads(&entry).is_some() && entry.kind == "file" && entry.readable;
    if !to_a_file {
        return Ok(entry);
    }
    let there = match real_path(user, server).await? {
        Some(real) => own_stat(user, &real).await,
        None => return Ok(entry),
    };
    Ok(EntryDto {
        modified_at: there?.modified_at,
        ..entry
    })
}

/// How many links are followed on one way, as Linux does.
const MAX_LINKS: usize = 40;

fn leads(entry: &EntryDto) -> Option<String> {
    entry.server.as_ref().and_then(|meta| meta.link.clone())
}

/// `server` without links, as the kernel goes: `..` leads up from where a
/// link led to (None: to nothing).
async fn real_path(user: &AuthUser, server: &str) -> AppResult<Option<String>> {
    let mut way = Way::new(server);
    while let Some(next) = way.next() {
        match own_stat(user, &next).await {
            Ok(entry) => way.went(next, leads(&entry)),
            Err(AppError::NotFound(_)) => return Ok(None),
            Err(error) => return Err(error),
        }
    }
    Ok((way.links <= MAX_LINKS).then_some(way.real()))
}

/// A path that is followed step by step.
struct Way {
    /// So far, without links.
    done: Vec<String>,
    /// What is left, the next step last.
    rest: Vec<String>,
    links: usize,
}

impl Way {
    fn new(path: &str) -> Self {
        Way {
            done: Vec::new(),
            rest: path.split('/').rev().map(str::to_string).collect(),
            links: 0,
        }
    }

    fn real(&self) -> String {
        format!("/{}", self.done.join("/"))
    }

    /// The next place to look at (None: there, or lost in a circle).
    fn next(&mut self) -> Option<String> {
        while self.links <= MAX_LINKS {
            match self.rest.pop()?.as_str() {
                "" | "." => {}
                ".." => {
                    self.done.pop();
                }
                step => {
                    let so_far = self.real();
                    return Some(format!("{}/{step}", so_far.trim_end_matches('/')));
                }
            }
        }
        None
    }

    /// `place` is what it is, or a link that leads elsewhere.
    fn went(&mut self, place: String, link: Option<String>) {
        let Some(link) = link else {
            let step = place.rsplit('/').next().unwrap_or_default();
            self.done.push(step.to_string());
            return;
        };
        self.links += 1;
        if link.starts_with('/') {
            self.done.clear();
        }
        self.rest.extend(link.split('/').rev().map(str::to_string));
    }
}

/// The entry at `server` itself, as the root helper says.
async fn own_stat(user: &AuthUser, server: &str) -> AppResult<EntryDto> {
    let answer = ask(
        user,
        FileAction::Stat {
            path: server.to_string(),
        },
    )
    .await?;
    Ok(entry(&parent_of(server), stat_from(&answer, "entry")?))
}

fn breadcrumbs(server: &str) -> Vec<BreadcrumbDto> {
    let mut out = vec![BreadcrumbDto {
        name: NAME.to_string(),
        path: PREFIX.to_string(),
    }];
    let mut current = String::new();
    for part in server.split('/').filter(|part| !part.is_empty()) {
        current.push('/');
        current.push_str(part);
        out.push(BreadcrumbDto {
            name: part.to_string(),
            path: logical(&current),
        });
    }
    out
}

/// What is in a server folder.
async fn entries(user: &AuthUser, folder: &str) -> AppResult<Vec<FileStat>> {
    let answer = ask(
        user,
        FileAction::List {
            path: folder.to_string(),
        },
    )
    .await?;
    serde_json::from_value(answer.get("entries").cloned().unwrap_or(Value::Null))
        .map_err(|e| AppError::internal(format!("root helper answer: {e}")))
}

/// A server folder as a File Station listing.
#[allow(clippy::too_many_arguments)]
pub async fn list(
    pool: &sqlx::SqlitePool,
    user: &AuthUser,
    server: &str,
    q: Option<&str>,
    sort: &str,
    order: &str,
    page: i64,
    per_page: i64,
) -> AppResult<ListingDto> {
    let stats = entries(user, server).await?;
    let mut entries: Vec<EntryDto> = stats.into_iter().map(|stat| entry(server, stat)).collect();
    if let Some(query) = q.map(str::trim).filter(|query| !query.is_empty()) {
        let needle = query.to_lowercase();
        entries.retain(|entry| entry.name.to_lowercase().contains(&needle));
    }
    ops::sort_entries(&mut entries, sort, order);
    let (items, page, per_page, total) = ops::paginate(entries, page, per_page);
    let quota = quota::info(pool, user.id).await?;
    Ok(ListingDto {
        path: logical(server),
        breadcrumbs: breadcrumbs(server),
        items,
        page,
        per_page,
        total,
        quota: QuotaDto {
            quota_bytes: quota.quota_bytes,
            used_bytes: quota.used_bytes,
            free_bytes: quota.free_bytes(),
        },
    })
}

pub async fn mkdir(user: &AuthUser, server: &str) -> AppResult<EntryDto> {
    refuse_read_only(server)?;
    if server == "/" {
        return Err(AppError::conflict(
            "the server's root folder already exists",
        ));
    }
    let answer = ask(
        user,
        FileAction::Mkdir {
            path: server.to_string(),
        },
    )
    .await?;
    Ok(entry(&parent_of(server), stat_from(&answer, "entry")?))
}

pub async fn rename(
    config: &Config,
    user: &AuthUser,
    server: &str,
    new_name: &str,
) -> AppResult<EntryDto> {
    refuse_fixed(config, server)?;
    let to = child(&parent_of(server), new_name)?;
    let answer = ask(
        user,
        FileAction::Move {
            from: server.to_string(),
            to: to.clone(),
        },
    )
    .await?;
    Ok(entry(&parent_of(&to), stat_from(&answer, "entry")?))
}

/// The uploaded file `temp` becomes `folder`/`name`.
pub async fn put(
    user: &AuthUser,
    temp: &Path,
    folder: &str,
    name: &str,
    overwrite: bool,
) -> AppResult<EntryDto> {
    let to = child(folder, name)?;
    refuse_read_only(&to)?;
    let answer = ask(
        user,
        FileAction::Put {
            from: temp.to_string_lossy().into_owned(),
            to: to.clone(),
            overwrite,
        },
    )
    .await;
    // Written: the helper took the file. Refused: it is still ours.
    let _ = tokio::fs::remove_file(temp).await;
    let answer = answer?;
    // A link was written through: the listing shows the link's own name.
    match stat(user, &to).await {
        Ok(entry) => Ok(entry),
        Err(_) => Ok(entry(folder, stat_from(&answer, "entry")?)),
    }
}

/// Before an upload to `folder`/`name`: the folder is there, and a file of
/// that name only when `overwrite`.
pub async fn check_upload(
    user: &AuthUser,
    folder: &str,
    name: &str,
    overwrite: bool,
) -> AppResult<()> {
    let to = child(folder, name)?;
    refuse_read_only(&to)?;
    let folder_entry = stat(user, folder).await?;
    if folder_entry.kind != "dir" {
        return Err(AppError::bad_request(
            "upload destination is not a directory",
        ));
    }
    match stat(user, &to).await {
        Ok(existing) if existing.kind == "dir" => {
            Err(AppError::conflict("a folder with that name already exists"))
        }
        Ok(_) if !overwrite => Err(AppError::conflict("a file with that name already exists")),
        Ok(_) => Ok(()),
        Err(AppError::NotFound(_)) => Ok(()),
        Err(error) => Err(error),
    }
}

/// Refuse when `folder`/`name` is no longer the file of the time `was` (see
/// `ops::unchanged_since`).
pub async fn unchanged_since(user: &AuthUser, folder: &str, name: &str, was: i64) -> AppResult<()> {
    match stat(user, &child(folder, name)?).await {
        Ok(entry) if entry.modified_at == was => Ok(()),
        Ok(_) => Err(AppError::Changed),
        Err(AppError::NotFound(_)) => Ok(()),
        Err(error) => Err(error),
    }
}

// ---------------------------------------------------------------------------
// Copy, move and delete (File Station jobs)

/// The uid and gid RAST's storage belongs to (this process' own).
fn storage_owner() -> FileOwner {
    // SAFETY: geteuid and getegid never fail.
    unsafe {
        FileOwner {
            uid: libc::geteuid(),
            gid: libc::getegid(),
        }
    }
}

/// Copy a server folder to the new path `to` in RAST's data folder, owned by
/// RAST's account (a web app's release). Links and special files stay behind.
pub async fn copy_for_rast(user: &AuthUser, from: &str, to: &Path) -> AppResult<()> {
    ask(
        user,
        FileAction::Copy {
            from: from.to_string(),
            to: to.to_string_lossy().into_owned(),
            owner: Some(storage_owner()),
        },
    )
    .await
    .map(|_| ())
}

/// A small file's text, or why it is not read.
pub struct SmallFile {
    pub name: String,
    /// Unix milliseconds.
    pub modified: i64,
    pub text: Result<String, String>,
}

/// The files of a server folder that `wanted` names: at most `most` of
/// them, with at most `limit` bytes each. What a link leads to is not one
/// of the folder's files.
pub async fn small_files(
    user: &AuthUser,
    folder: &str,
    wanted: impl Fn(&str) -> bool,
    most: usize,
    limit: u64,
) -> AppResult<Vec<SmallFile>> {
    let mut stats = entries(user, folder).await?;
    stats.retain(|stat| stat.kind != "dir" && wanted(&stat.name));
    stats.sort_by(|a, b| a.name.cmp(&b.name));
    stats.truncate(most);
    let mut files = Vec::with_capacity(stats.len());
    for stat in stats {
        let name = stat.name;
        let text = if stat.link.is_some() || stat.special.is_some() {
            Err(format!("{name} has to be a file of the project"))
        } else if stat.size > limit {
            Err(format!("{name} is larger than {} KB", limit / 1024))
        } else {
            let bytes = read_small(user, &child(folder, &name)?, limit).await?;
            String::from_utf8(bytes).map_err(|_| format!("{name} is not text"))
        };
        files.push(SmallFile {
            name,
            modified: stat.modified,
            text,
        });
    }
    Ok(files)
}

async fn read_small(user: &AuthUser, path: &str, limit: u64) -> AppResult<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let (answer, reader) = client()
        .read_file(user.id, path, 0, limit)
        .await
        .map_err(error)?;
    let length = answer.get("length").and_then(Value::as_u64).unwrap_or(0);
    let mut bytes = Vec::new();
    reader
        .take(length.min(limit))
        .read_to_end(&mut bytes)
        .await?;
    Ok(bytes)
}

/// Whether a copy or move touches Server folders.
pub fn involved(paths: &[String], dest_dir: Option<&str>) -> bool {
    paths
        .iter()
        .map(String::as_str)
        .chain(dest_dir)
        .any(|path| server_path(path).is_some())
}

/// Check a copy or move before its job starts: each side resolves for the
/// account, and the sources sit on one side.
pub async fn plan_transfer(
    pool: &sqlx::SqlitePool,
    storage: &Storage,
    config: &Config,
    user: &AuthUser,
    paths: &[String],
    dest_dir: &str,
    moving: bool,
) -> AppResult<()> {
    if paths.is_empty() {
        return Err(AppError::bad_request("at least one path is required"));
    }
    let dest = target(pool, user, dest_dir).await?;
    let mut from_server = None;
    for path in paths {
        let source = target(pool, user, path).await?;
        if from_server.is_some_and(|server| server != source.is_some()) {
            return Err(AppError::bad_request(
                "copy or move Server items and Home items one side at a time",
            ));
        }
        from_server = Some(source.is_some());
        match &source {
            Some(server) => {
                if moving {
                    refuse_fixed(config, server)?;
                }
            }
            None => {
                let access = if moving { Access::Write } else { Access::Read };
                let resolved = storage.resolve(pool, user, path, access).await?;
                if resolved.is_storage_root() {
                    return Err(AppError::bad_request(
                        "storage roots cannot be copied, moved or deleted",
                    ));
                }
            }
        }
    }
    match &dest {
        Some(server) => refuse_read_only(server)?,
        None => {
            let resolved = storage.resolve(pool, user, dest_dir, Access::Write).await?;
            if !resolved.physical.is_dir() {
                return Err(AppError::bad_request("destination is not a directory"));
            }
        }
    }
    Ok(())
}

/// Background body of a copy or move that touches Server folders.
#[allow(clippy::too_many_arguments)]
pub async fn run_transfer(
    ctx: &JobContext,
    pool: &sqlx::SqlitePool,
    storage: &Storage,
    config: &Config,
    user: &AuthUser,
    paths: &[String],
    dest_dir: &str,
    moving: bool,
    affected: &mut Vec<String>,
) -> AppResult<Value> {
    plan_transfer(pool, storage, config, user, paths, dest_dir, moving).await?;
    let dest = target(pool, user, dest_dir).await?;
    let total = paths.len() as u64;
    let verb = if moving { "Moving" } else { "Copying" };
    let mut done = 0u64;
    let mut skipped = 0u64;
    for path in paths {
        ctx.check_cancelled()?;
        let source = target(pool, user, path).await?;
        let name = match &source {
            Some(server) => name_of(server).to_string(),
            None => LogicalPath::parse(path)?
                .name()
                .unwrap_or_default()
                .to_string(),
        };
        ctx.progress(done, total.max(1), &format!("{verb} {name}"))
            .await;
        match (&source, &dest) {
            // Within the server.
            (Some(from), Some(folder)) => {
                let to = child(folder, &name)?;
                let action = if moving {
                    FileAction::Move {
                        from: from.clone(),
                        to: to.clone(),
                    }
                } else {
                    FileAction::Copy {
                        from: from.clone(),
                        to: to.clone(),
                        owner: None,
                    }
                };
                ask(user, action).await?;
                affected.push(logical(&to));
                if moving {
                    affected.push(logical(from));
                }
            }
            // From Home or a shared folder into the server.
            (None, Some(folder)) => {
                let access = if moving { Access::Write } else { Access::Read };
                let resolved = storage.resolve(pool, user, path, access).await?;
                let to = child(folder, &name)?;
                ask(
                    user,
                    FileAction::Copy {
                        from: resolved.physical.to_string_lossy().into_owned(),
                        to: to.clone(),
                        owner: None,
                    },
                )
                .await?;
                affected.push(logical(&to));
                if moving {
                    let size = transfer::tree_size(&resolved.physical).await?;
                    transfer::remove_path(&resolved.physical).await?;
                    if resolved.in_home {
                        quota::adjust_used(pool, user.id, -(size as i64)).await?;
                    }
                    affected.push(resolved.logical.as_string());
                }
            }
            // From the server into Home or a shared folder.
            (Some(from), None) => {
                let folder = storage.resolve(pool, user, dest_dir, Access::Write).await?;
                let (logical_to, physical_to, exists) = storage.child_target(&folder, &name)?;
                if exists {
                    return Err(AppError::conflict(format!(
                        "\"{name}\" already exists in the destination"
                    )));
                }
                let size = ask(user, FileAction::Size { path: from.clone() })
                    .await?
                    .get("bytes")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let reserved = if folder.in_home {
                    let bytes = i64::try_from(size).unwrap_or(i64::MAX);
                    if !quota::reserve(pool, user.id, bytes).await? {
                        return Err(AppError::PayloadTooLarge("storage quota exceeded"));
                    }
                    bytes
                } else {
                    0
                };
                let copied = ask(
                    user,
                    FileAction::Copy {
                        from: from.clone(),
                        to: physical_to.to_string_lossy().into_owned(),
                        owner: Some(storage_owner()),
                    },
                )
                .await;
                let copied = match copied {
                    Ok(copied) => copied,
                    Err(error) => {
                        if reserved > 0 {
                            let _ = quota::rollback(pool, user.id, reserved).await;
                        }
                        return Err(error);
                    }
                };
                if reserved > 0 {
                    let used = transfer::tree_size(&physical_to).await.unwrap_or(size);
                    quota::commit(pool, user.id, reserved, used as i64).await?;
                }
                skipped += copied.get("skipped").and_then(Value::as_u64).unwrap_or(0);
                affected.push(logical_to.as_string());
                if moving {
                    refuse_fixed(config, from)?;
                    ask(user, FileAction::Delete { path: from.clone() }).await?;
                    affected.push(logical(from));
                }
            }
            (None, None) => {
                return Err(AppError::bad_request(
                    "this copy or move has no Server folder in it",
                ))
            }
        }
        done += 1;
        ctx.progress(done, total.max(1), &format!("{verb} {name}"))
            .await;
    }
    let mut answer = json!({ "skipped": skipped, "destination": dest_dir });
    answer[if moving { "moved" } else { "copied" }] = json!(done);
    Ok(answer)
}

/// Check a delete in Server folders before its job starts.
pub async fn plan_delete(
    pool: &sqlx::SqlitePool,
    config: &Config,
    user: &AuthUser,
    paths: &[String],
) -> AppResult<Vec<String>> {
    if paths.is_empty() {
        return Err(AppError::bad_request("at least one path is required"));
    }
    let mut out = Vec::with_capacity(paths.len());
    for path in paths {
        let server = target(pool, user, path)
            .await?
            .ok_or_else(|| AppError::bad_request("delete Server items and Home items apart"))?;
        refuse_fixed(config, &server)?;
        out.push(server);
    }
    Ok(out)
}

/// Background body of a delete in Server folders: for good.
pub async fn run_delete(
    ctx: &JobContext,
    pool: &sqlx::SqlitePool,
    config: &Config,
    user: &AuthUser,
    paths: &[String],
    affected: &mut Vec<String>,
) -> AppResult<Value> {
    let servers = plan_delete(pool, config, user, paths).await?;
    let total = servers.len() as u64;
    for (done, server) in servers.iter().enumerate() {
        ctx.check_cancelled()?;
        ctx.progress(done as u64, total, &format!("Deleting {}", name_of(server)))
            .await;
        ask(
            user,
            FileAction::Delete {
                path: server.clone(),
            },
        )
        .await?;
        affected.push(logical(server));
    }
    ctx.progress(total, total, "Deleted").await;
    Ok(json!({ "deleted": total }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_paths_map_both_ways() {
        assert_eq!(server_path("/server").as_deref(), Some("/"));
        assert_eq!(server_path("/server/").as_deref(), Some("/"));
        assert_eq!(
            server_path("/server/etc/nginx/").as_deref(),
            Some("/etc/nginx")
        );
        assert_eq!(server_path("/servers/etc"), None);
        assert_eq!(server_path("/Docs/server"), None);
        assert_eq!(server_path("/"), None);
        assert_eq!(logical("/"), "/server");
        assert_eq!(logical("/etc/hosts"), "/server/etc/hosts");
        assert_eq!(child("/", "etc").unwrap(), "/etc");
        assert_eq!(child("/etc", "hosts").unwrap(), "/etc/hosts");
        assert!(child("/etc", "..").is_err());
        assert!(child("/etc", "a/b").is_err());
        assert_eq!(parent_of("/etc/hosts"), "/etc");
        assert_eq!(parent_of("/etc"), "/");
        assert!(involved(&["/server/etc/hosts".into()], Some("/Docs")));
        assert!(involved(&["/Docs/a".into()], Some("/server/tmp")));
        assert!(!involved(&["/Docs/a".into()], Some("/Music")));
    }

    #[test]
    fn links_lead_where_the_kernel_goes() {
        let links = [
            ("/srv/docs", "/mnt/x/docs"),
            ("/mnt/x/docs/plan", "../data/./plan"),
            ("/mnt/x/again", "docs/plan"),
            ("/round", "about"),
            ("/about", "/round"),
            ("/up", "../../etc"),
        ];
        let real = |path: &str| {
            let mut way = Way::new(path);
            while let Some(next) = way.next() {
                let link = links.iter().find(|(from, _)| *from == next);
                way.went(next, link.map(|(_, to)| to.to_string()));
            }
            (way.links <= MAX_LINKS).then_some(way.real())
        };
        assert_eq!(real("/etc/hosts").as_deref(), Some("/etc/hosts"));
        // (Not /srv/data/plan: `..` leads up from where the first link led.)
        assert_eq!(real("/srv/docs/plan").as_deref(), Some("/mnt/x/data/plan"));
        assert_eq!(real("/mnt/x/again").as_deref(), Some("/mnt/x/data/plan"));
        assert_eq!(real("/up/hosts").as_deref(), Some("/etc/hosts"));
        assert_eq!(real("/round"), None);
        assert_eq!(real("/").as_deref(), Some("/"));
    }

    #[test]
    fn rast_and_the_systems_places_stay_put() {
        let dir = tempfile::tempdir().unwrap();
        let config = crate::storage::tests::test_config(dir.path());
        let data = config.data_dir.to_string_lossy().into_owned();
        assert!(fixed(&config, "/").is_some());
        assert!(fixed(&config, "/etc").is_some());
        assert!(fixed(&config, "/proc/1").is_some());
        assert!(fixed(&config, "/etc/rast").is_some());
        assert!(fixed(&config, &data).is_some());
        // The folders holding RAST's data stay too; what is inside may go.
        assert!(fixed(&config, &parent_of(&data)).is_some());
        assert!(fixed(&config, &format!("{data}/notes")).is_none());
        assert!(fixed(&config, "/etc/nginx/sites-enabled").is_none());
        assert!(fixed(&config, "/home/lufria/old").is_none());
    }

    #[test]
    fn entries_carry_owner_mode_and_links() {
        let stat = FileStat {
            name: "resolv.conf".into(),
            kind: "file".into(),
            size: 120,
            modified: 5,
            mode: 0o644,
            owner: "root".into(),
            group: "root".into(),
            link: Some("../run/systemd/resolve/stub-resolv.conf".into()),
            special: None,
        };
        let entry = entry("/etc", stat);
        assert_eq!(entry.path, "/server/etc/resolv.conf");
        assert!(entry.writable && entry.readable);
        let meta = entry.server.unwrap();
        assert_eq!(meta.mode, "644");
        assert!(meta.link.is_some());
        let root = super::entry(
            "/",
            FileStat {
                name: "/".into(),
                kind: "dir".into(),
                size: 0,
                modified: 0,
                mode: 0o755,
                owner: "root".into(),
                group: "root".into(),
                link: None,
                special: None,
            },
        );
        assert_eq!(
            (root.name.as_str(), root.path.as_str()),
            ("Server", "/server")
        );
        let breadcrumbs = breadcrumbs("/etc/nginx");
        assert_eq!(breadcrumbs.len(), 3);
        assert_eq!(breadcrumbs[2].path, "/server/etc/nginx");
    }
}
