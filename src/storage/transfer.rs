//! Bulk filesystem transfers: copy, move and delete (recycle bin) jobs, plus
//! the low-level streaming primitives they share.
//!
//! All long operations run as background jobs through [`crate::jobs`] so HTTP
//! requests stay responsive. Jobs are cooperatively cancellable, report
//! progress through the event bus and re-validate every object server-side at
//! execution time — a revoked share ACL immediately invalidates the job.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use crate::{
    audit::{self, AuditLog},
    auth::{AuthUser, Role},
    error::{AppError, AppResult},
    events::EventBus,
    jobs::JobContext,
    realtime,
    storage::{
        extract, marks, quota, safe_path, trash, Access, LogicalPath, ResolvedPath, Storage,
        MAX_BATCH_PATHS, MAX_TREE_ENTRIES, TEMP_PREFIX,
    },
};

/// `EXDEV`: cross-device rename; falls back to stream copy + delete.
const EXDEV: i32 = 18;

/// One validated source of a copy/move batch.
#[derive(Debug, Clone)]
pub struct PlannedSource {
    pub logical: LogicalPath,
    pub physical: PathBuf,
    pub name: String,
    pub in_home: bool,
    pub is_dir: bool,
    /// Its name in the destination.
    pub target_name: String,
    /// Something has that name there, and gives way ([`OnConflict::Replace`]).
    pub replaces: bool,
}

/// What to do about an item whose name is taken where it goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OnConflict {
    /// Refuse the request (409).
    #[default]
    Fail,
    /// Keep both: the new one gets a number, "report (2).txt".
    Rename,
    /// The new file takes the place of the one there, which goes to the
    /// recycle bin. Two folders become one, file by file.
    Replace,
}

/// A validated copy/move request.
#[derive(Debug, Clone)]
pub struct BatchPlan {
    pub dest: ResolvedPath,
    pub sources: Vec<PlannedSource>,
}

impl BatchPlan {
    /// Where `source` goes.
    fn target(&self, source: &PlannedSource) -> AppResult<ResolvedPath> {
        Ok(ResolvedPath {
            logical: self.dest.logical.child(&source.target_name)?,
            physical: self.dest.physical.join(&source.target_name),
            ..self.dest.clone()
        })
    }
}

/// The item at `relative` in the folder `top`.
fn below(top: &ResolvedPath, relative: &Path) -> AppResult<ResolvedPath> {
    Ok(ResolvedPath {
        logical: inside(&top.logical, relative)?,
        physical: top.physical.join(relative),
        ..top.clone()
    })
}

/// The logical path of what is at `relative` inside `folder`.
fn inside(folder: &LogicalPath, relative: &Path) -> AppResult<LogicalPath> {
    let parts: Vec<String> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy().into_owned())
        .collect();
    folder.with_segments(&parts)
}

fn taken(name: &str) -> AppError {
    AppError::conflict(format!("\"{name}\" already exists in the destination"))
}

/// Whether something is at `path` already, which must then be of the same
/// kind as what goes there. Never through a symbolic link.
fn same_kind_there(root: &Path, path: &Path, is_dir: bool) -> AppResult<bool> {
    if !safe_path::verify_no_symlinks(root, path)? {
        return Ok(false);
    }
    if std::fs::symlink_metadata(path)?.is_dir() == is_dir {
        return Ok(true);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    Err(AppError::conflict(format!(
        "\"{name}\" is a folder in one place and a file in the other"
    )))
}

/// One entry of an enumerated source tree (relative to the tree root).
#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub relative: PathBuf,
    pub is_dir: bool,
    pub len: u64,
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

/// Validate a copy/move request before enqueueing the job. The job repeats the
/// same checks when it runs (authorisation must hold at execution time).
pub async fn plan_batch(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    paths: &[String],
    dest_dir: &str,
    moving: bool,
    on_conflict: OnConflict,
) -> AppResult<BatchPlan> {
    validate_batch(paths)?;
    let paths = if moving {
        outermost(paths)?
    } else {
        paths.iter().collect()
    };
    let dest = storage.resolve(pool, user, dest_dir, Access::Write).await?;
    if !dest.physical.is_dir() {
        return Err(AppError::bad_request("destination is not a directory"));
    }
    let mut sources = Vec::with_capacity(paths.len());
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut names: HashSet<String> = HashSet::new();
    let access = if moving { Access::Write } else { Access::Read };
    for raw in paths {
        let resolved = storage.resolve(pool, user, raw, access).await?;
        if resolved.is_storage_root() {
            return Err(AppError::bad_request(
                "storage roots cannot be copied, moved or deleted",
            ));
        }
        if !seen.insert(resolved.physical.clone()) {
            return Err(AppError::bad_request("duplicate paths in request"));
        }
        let name = resolved.name().to_string();
        let (_, target_physical, exists) = storage.child_target(&dest, &name)?;
        let onto_itself = target_physical == resolved.physical;
        if onto_itself && (moving || on_conflict == OnConflict::Replace) {
            return Err(AppError::conflict("source and destination are the same"));
        }
        // Search results can hold namesakes from different folders: the second
        // would take the first one's place.
        if names.contains(&name) && on_conflict != OnConflict::Rename {
            return Err(AppError::conflict(format!(
                "\"{name}\" is selected more than once, from different folders"
            )));
        }
        if exists && on_conflict == OnConflict::Fail {
            return Err(taken(&name));
        }
        let target_name = if on_conflict == OnConflict::Rename {
            extract::free_name_but(&dest.physical, &name, &names)?
        } else {
            name.clone()
        };
        names.insert(target_name.clone());
        let meta = tokio::fs::symlink_metadata(&resolved.physical).await?;
        let replaces = exists && on_conflict == OnConflict::Replace;
        if replaces {
            same_kind_there(&dest.root_physical, &target_physical, meta.is_dir())?;
            if resolved.physical.starts_with(&target_physical) {
                return Err(AppError::conflict(format!(
                    "\"{name}\" is inside the folder it would replace"
                )));
            }
        }
        if meta.is_dir() && !onto_itself && target_physical.starts_with(&resolved.physical) {
            return Err(AppError::bad_request(
                "a folder cannot be copied or moved into itself",
            ));
        }
        sources.push(PlannedSource {
            logical: resolved.logical,
            physical: resolved.physical,
            name,
            in_home: resolved.in_home,
            is_dir: meta.is_dir(),
            target_name,
            replaces,
        });
    }
    Ok(BatchPlan { dest, sources })
}

/// Validate a delete (recycle bin) request before enqueueing the job.
pub async fn plan_delete(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    paths: &[String],
) -> AppResult<Vec<LogicalPath>> {
    validate_batch(paths)?;
    let paths = outermost(paths)?;
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut out = Vec::with_capacity(paths.len());
    for raw in paths {
        let resolved = storage.resolve(pool, user, raw, Access::Write).await?;
        if resolved.is_storage_root() {
            return Err(AppError::bad_request("storage roots cannot be deleted"));
        }
        if !seen.insert(resolved.physical.clone()) {
            return Err(AppError::bad_request("duplicate paths in request"));
        }
        out.push(resolved.logical);
    }
    Ok(out)
}

/// The paths that are in no other folder of the list: search results can hold
/// a folder and what is in it, which moves or goes away with the folder.
fn outermost(paths: &[String]) -> AppResult<Vec<&String>> {
    let logical = paths
        .iter()
        .map(|path| LogicalPath::parse(path))
        .collect::<AppResult<Vec<_>>>()?;
    let chosen: HashSet<&[String]> = logical.iter().map(LogicalPath::segments).collect();
    Ok(paths
        .iter()
        .zip(&logical)
        .filter(|(_, path)| {
            let segments = path.segments();
            !(1..segments.len()).any(|depth| chosen.contains(&segments[..depth]))
        })
        .map(|(raw, _)| raw)
        .collect())
}

fn validate_batch(paths: &[String]) -> AppResult<()> {
    if paths.is_empty() {
        return Err(AppError::bad_request("at least one path is required"));
    }
    if paths.len() > MAX_BATCH_PATHS {
        return Err(AppError::bad_request("too many paths in one request"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Low-level filesystem primitives
// ---------------------------------------------------------------------------

fn walk_error(error: walkdir::Error) -> AppError {
    match error.io_error() {
        Some(io) if io.kind() == std::io::ErrorKind::NotFound => {
            AppError::NotFound("path not found")
        }
        Some(io) if io.kind() == std::io::ErrorKind::PermissionDenied => {
            AppError::Forbidden("permission denied")
        }
        Some(io) => {
            tracing::warn!(error = %io, "filesystem walk failed");
            AppError::internal("filesystem error")
        }
        None => AppError::internal("cannot traverse directory tree"),
    }
}

/// Enumerate a tree (excluding symlinks and temporary files) without following
/// links. Blocking; called from `spawn_blocking`.
fn enumerate_tree_blocking(root: &Path) -> AppResult<Vec<TreeEntry>> {
    if !root.is_dir() {
        let meta = std::fs::symlink_metadata(root)?;
        if meta.file_type().is_symlink() {
            return Err(AppError::Forbidden("symbolic links are not supported"));
        }
        return Ok(vec![TreeEntry {
            relative: PathBuf::new(),
            is_dir: false,
            len: meta.len(),
        }]);
    }
    let mut out = Vec::new();
    let walker = walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| !entry.file_type().is_symlink());
    for entry in walker {
        let entry = entry.map_err(walk_error)?;
        if entry.depth() == 0 {
            continue;
        }
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(TEMP_PREFIX))
        {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(root)
            .map_err(|_| AppError::internal("path escaped its tree root"))?
            .to_path_buf();
        if relative.as_os_str().is_empty() {
            continue;
        }
        if entry.file_type().is_dir() {
            out.push(TreeEntry {
                relative,
                is_dir: true,
                len: 0,
            });
        } else if entry.file_type().is_file() {
            out.push(TreeEntry {
                relative,
                is_dir: false,
                len: entry.metadata().map(|m| m.len()).unwrap_or(0),
            });
        }
        if out.len() > MAX_TREE_ENTRIES {
            return Err(AppError::bad_request(
                "folder is too large for a single copy or move operation",
            ));
        }
    }
    Ok(out)
}

async fn enumerate_tree(root: &Path) -> AppResult<Vec<TreeEntry>> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || enumerate_tree_blocking(&root))
        .await
        .map_err(AppError::from)?
}

/// Total size of a tree, ignoring symlinks and temporary files.
pub fn tree_size_blocking(root: &Path) -> u64 {
    let mut total: u64 = 0;
    for entry in walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| !entry.file_type().is_symlink())
    {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(TEMP_PREFIX))
        {
            continue;
        }
        total = total.saturating_add(entry.metadata().map(|m| m.len()).unwrap_or(0));
    }
    total
}

pub async fn tree_size(root: &Path) -> AppResult<u64> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || tree_size_blocking(&root))
        .await
        .map_err(AppError::from)
}

/// Remove a file or directory tree. Blocking; called from `spawn_blocking`.
pub fn remove_path_blocking(path: &Path) -> std::io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

pub async fn remove_path(path: &Path) -> AppResult<()> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || remove_path_blocking(&path))
        .await
        .map_err(AppError::from)??;
    Ok(())
}

/// Copy one file through a temporary file + atomic rename, streaming with a
/// fixed-size buffer (never loads the file into memory).
async fn copy_file_raw(src: &Path, dst: &Path) -> AppResult<u64> {
    let expected = tokio::fs::symlink_metadata(src).await?;
    if expected.file_type().is_symlink() {
        return Err(AppError::Forbidden("symbolic links are not supported"));
    }
    let temp = dst.with_file_name(format!("{TEMP_PREFIX}{}", Uuid::new_v4()));
    let result: AppResult<u64> = async {
        let mut input = safe_path::open_read_no_follow_async(src).await?;
        let opened = input.metadata().await?;
        safe_path::verify_same_inode(&opened, &expected)?;
        let mut output = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .await?;
        let copied = tokio::io::copy(&mut input, &mut output).await?;
        tokio::io::AsyncWriteExt::flush(&mut output).await?;
        drop(output);
        tokio::fs::rename(&temp, dst).await?;
        Ok(copied)
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&temp).await;
    }
    result
}

/// Copy one file, enforcing the destination quota when it lands in a home.
async fn copy_one_file(
    pool: &SqlitePool,
    user_id: i64,
    src: &Path,
    dst: &Path,
    dest_in_home: bool,
) -> AppResult<u64> {
    let meta = tokio::fs::symlink_metadata(src).await?;
    if !meta.is_file() {
        return Ok(0);
    }
    let len = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    let reserved = if dest_in_home {
        if !quota::reserve(pool, user_id, len).await? {
            return Err(AppError::PayloadTooLarge("storage quota exceeded"));
        }
        len
    } else {
        0
    };
    match copy_file_raw(src, dst).await {
        Ok(copied) => {
            if dest_in_home {
                quota::commit(pool, user_id, reserved, copied as i64).await?;
            }
            Ok(copied)
        }
        Err(error) => {
            if dest_in_home {
                let _ = quota::rollback(pool, user_id, reserved).await;
            }
            Err(error)
        }
    }
}

/// Put a copy of the file `src` in the place of `old`, which goes to the
/// recycle bin once the copy is complete.
async fn copy_in_place_of(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    src: &Path,
    old: &ResolvedPath,
) -> AppResult<u64> {
    let staged = old
        .physical
        .with_file_name(format!("{TEMP_PREFIX}{}", Uuid::new_v4()));
    let copied = copy_one_file(pool, user.id, src, &staged, old.in_home).await?;
    let placed: AppResult<()> = async {
        let row = trash::move_to_trash(pool, storage, user, old).await?;
        if let Err(error) = tokio::fs::rename(&staged, &old.physical).await {
            put_back(pool, storage, user, &row.id).await;
            return Err(error.into());
        }
        Ok(())
    }
    .await;
    if let Err(error) = placed {
        let _ = remove_path(&staged).await;
        if old.in_home {
            let _ = quota::adjust_used(pool, user.id, -(copied as i64)).await;
        }
        return Err(error);
    }
    Ok(copied)
}

/// What gave way comes back: what should have taken its place did not.
async fn put_back(pool: &SqlitePool, storage: &Storage, user: &AuthUser, trash_id: &str) {
    let ids = [trash_id.to_string()];
    if let Err(error) = trash::restore(pool, storage, user, &ids, false).await {
        tracing::warn!(error = %error, "a replaced file stays in the recycle bin");
    }
}

/// Recursively copy a tree without quota accounting (used by cross-device move
/// fallbacks). The caller is responsible for the quota adjustment.
async fn copy_tree_raw(ctx: &JobContext, src: &Path, dst: &Path, is_dir: bool) -> AppResult<()> {
    if !is_dir {
        if let Some(parent) = dst.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        copy_file_raw(src, dst).await?;
        return Ok(());
    }
    tokio::fs::create_dir_all(dst).await?;
    for entry in enumerate_tree(src).await? {
        ctx.check_cancelled()?;
        let target = dst.join(&entry.relative);
        if entry.is_dir {
            tokio::fs::create_dir_all(&target).await?;
        } else {
            if let Some(parent) = target.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            copy_file_raw(&src.join(&entry.relative), &target).await?;
        }
    }
    Ok(())
}

/// Rename a file/directory, falling back to stream-copy + delete across
/// devices. `Some(error)`: the copy is complete, but the original could not be
/// deleted, or only a part of it. The copy stays then: it may be the only one.
async fn move_entry(
    ctx: &JobContext,
    src: &Path,
    dst: &Path,
    is_dir: bool,
) -> AppResult<Option<AppError>> {
    match tokio::fs::rename(src, dst).await {
        Ok(()) => Ok(None),
        Err(error) if error.raw_os_error() == Some(EXDEV) => {
            if let Err(error) = copy_tree_raw(ctx, src, dst, is_dir).await {
                let _ = remove_path(dst).await;
                return Err(error);
            }
            Ok(remove_path(src).await.err())
        }
        Err(error) => Err(error.into()),
    }
}

/// What a move says when it ended as a copy.
fn original_stays(path: &Path, error: &AppError) -> AppError {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    AppError::conflict(format!(
        "\"{name}\" was copied, but the original could not be deleted: {}",
        error.public_message()
    ))
}

/// Blocking recursive copy used by the trash fallback path.
pub fn copy_tree_blocking(src: &Path, dst: &Path) -> std::io::Result<()> {
    let meta = std::fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "symbolic links are not supported",
        ));
    }
    if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_tree_blocking(&entry.path(), &dst.join(entry.file_name()))?;
        }
        Ok(())
    } else if !meta.is_file() {
        // FIFOs, sockets (a Terminal sandbox can make them): copying a FIFO
        // would wait for a writer forever.
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "special files (pipes, sockets) cannot be copied",
        ))
    } else {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst)?;
        Ok(())
    }
}

/// Move a path to a name that is free, falling back to copy + delete when the
/// rename crosses devices. `Some(error)`: as in [`move_entry`], the copy is
/// complete and stays, and something of the original is left.
pub async fn move_path(src: &Path, dst: &Path) -> AppResult<Option<AppError>> {
    match tokio::fs::rename(src, dst).await {
        Ok(()) => Ok(None),
        Err(error) if error.raw_os_error() == Some(EXDEV) => {
            let (src, dst) = (src.to_path_buf(), dst.to_path_buf());
            tokio::task::spawn_blocking(move || {
                if let Err(error) = copy_tree_blocking(&src, &dst) {
                    let _ = remove_path_blocking(&dst);
                    return Err(AppError::from(error));
                }
                let left = remove_path_blocking(&src).err();
                Ok(left.map(|error| original_stays(&src, &error.into())))
            })
            .await
            .map_err(AppError::from)?
        }
        Err(error) => Err(error.into()),
    }
}

// ---------------------------------------------------------------------------
// Jobs
// ---------------------------------------------------------------------------

struct Progress {
    done: u64,
    total: u64,
    bytes: u64,
}

/// Re-load the job actor before doing any work: account state and role may have
/// changed since the job was queued (deactivated, demoted, or folder access
/// revoked). Jobs must never mutate with stale privileges.
pub(crate) async fn revalidate_actor(pool: &SqlitePool, actor: &AuthUser) -> AppResult<AuthUser> {
    // What a visitor started ends with the visit.
    if actor.visit.is_some() && crate::auth::visit::of(&actor.session_id).is_none() {
        return Err(AppError::Forbidden(
            "the visit is over; the operation was cancelled",
        ));
    }
    let row = sqlx::query(
        "SELECT username, display_name, role, active, quota_bytes, must_change_password
         FROM users WHERE id = ?",
    )
    .bind(actor.id)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::Forbidden(
        "your account is no longer available; the operation was cancelled",
    ))?;
    let active: bool = row.get("active");
    if !active {
        return Err(AppError::Forbidden(
            "your account is disabled; the operation was cancelled",
        ));
    }
    let role_raw: String = row.get("role");
    let role = Role::parse(&role_raw).ok_or(AppError::Forbidden(
        "your account role is invalid; the operation was cancelled",
    ))?;
    Ok(AuthUser {
        id: actor.id,
        username: row.get("username"),
        display_name: row.get("display_name"),
        role,
        session_id: actor.session_id.clone(),
        quota_bytes: row.get("quota_bytes"),
        must_change_password: row.get("must_change_password"),
        visit: actor.visit.clone(),
    })
}

pub(crate) async fn audit_job(
    pool: &SqlitePool,
    action: &str,
    user: &AuthUser,
    job_id: &str,
    paths: &[String],
    ok: bool,
    detail: String,
) {
    let mut log = AuditLog::new(action)
        .actor(user)
        .object("job", job_id.to_string())
        .path(paths.join(", "))
        .detail(detail);
    log = if ok { log.success() } else { log.failure() };
    audit::record(pool, log).await;
}

/// A job's result for the activity log, which has its paths already.
fn without_lists(result: &Value) -> String {
    let mut short = result.clone();
    if let Some(fields) = short.as_object_mut() {
        fields.retain(|_, value| !value.is_array());
        fields.remove("undo");
    }
    short.to_string()
}

/// Background body of `POST /api/files/copy`.
#[allow(clippy::too_many_arguments)]
pub async fn run_copy_job(
    ctx: JobContext,
    pool: SqlitePool,
    storage: Storage,
    user: AuthUser,
    paths: Vec<String>,
    dest_dir: String,
    on_conflict: OnConflict,
    events: EventBus,
) -> AppResult<Value> {
    let mut affected: Vec<String> = Vec::new();
    let outcome = copy_job_inner(
        &ctx,
        &pool,
        &storage,
        &user,
        &paths,
        &dest_dir,
        on_conflict,
        &mut affected,
    )
    .await;
    // Publish whatever changed, also when the job failed or was cancelled
    // part-way: earlier items are already in the destination.
    realtime::publish_commit(&events, &pool, &user, "copy", &affected, None, true).await;
    match &outcome {
        Ok(value) => {
            audit_job(
                &pool,
                "file.copy",
                &user,
                &ctx.id,
                &paths,
                true,
                without_lists(value),
            )
            .await;
        }
        Err(error) => {
            audit_job(
                &pool,
                "file.copy",
                &user,
                &ctx.id,
                &paths,
                false,
                error.public_message(),
            )
            .await;
        }
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn copy_job_inner(
    ctx: &JobContext,
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    paths: &[String],
    dest_dir: &str,
    on_conflict: OnConflict,
    affected: &mut Vec<String>,
) -> AppResult<Value> {
    let actor = revalidate_actor(pool, user).await?;
    let user = &actor;
    let plan = plan_batch(pool, storage, user, paths, dest_dir, false, on_conflict).await?;
    // Enumerate sources first: gives an accurate progress total and keeps the
    // copy loop simple.
    let mut trees: Vec<(usize, Vec<TreeEntry>)> = Vec::with_capacity(plan.sources.len());
    let mut total: u64 = 0;
    for (index, source) in plan.sources.iter().enumerate() {
        ctx.check_cancelled()?;
        if source.is_dir {
            let entries = enumerate_tree(&source.physical).await?;
            total = total.saturating_add(entries.len() as u64);
            trees.push((index, entries));
        } else {
            total = total.saturating_add(1);
            trees.push((index, Vec::new()));
        }
    }
    let total = total.max(1);
    let mut progress = Progress {
        done: 0,
        total,
        bytes: 0,
    };
    let mut copied: u64 = 0;
    let mut replaced: u64 = 0;
    // What is new in the destination, and whether taking that away again
    // undoes all of it (a folder that took more in stays as it is).
    let mut items: Vec<String> = Vec::with_capacity(trees.len());
    let mut undo = true;
    let root = &plan.dest.root_physical;
    for (index, entries) in &trees {
        let source = &plan.sources[*index];
        ctx.check_cancelled()?;
        let target = plan.target(source)?;
        // Never overwrite what appeared after validation.
        let there = same_kind_there(root, &target.physical, source.is_dir)?;
        if there && !source.replaces {
            return Err(taken(&source.target_name));
        }
        // The destination entry exists from here on (possibly partial if the
        // job stops), so its listing must be refreshed either way.
        affected.push(target.logical.as_string());
        items.push(target.logical.as_string());
        undo &= !there;
        if source.is_dir {
            tokio::fs::create_dir_all(&target.physical).await?;
            let mut touched = Touched::default();
            for entry in entries {
                ctx.check_cancelled()?;
                let dst = target.physical.join(&entry.relative);
                // A folder that was there already can hold anything, a link
                // to somewhere else too: look before every step into it.
                let taken = there && same_kind_there(root, &dst, entry.is_dir)?;
                if there {
                    touched.note(&target, &entry.relative, affected);
                }
                if entry.is_dir {
                    tokio::fs::create_dir_all(&dst).await?;
                } else {
                    if let Some(parent) = dst.parent() {
                        tokio::fs::create_dir_all(parent).await?;
                    }
                    let src = source.physical.join(&entry.relative);
                    progress.bytes += if taken {
                        replaced += 1;
                        let old = below(&target, &entry.relative)?;
                        copy_in_place_of(pool, storage, user, &src, &old).await?
                    } else {
                        copy_one_file(pool, user.id, &src, &dst, plan.dest.in_home).await?
                    };
                    copied += 1;
                }
                progress.done += 1;
                ctx.progress(
                    progress.done,
                    progress.total,
                    &format!(
                        "Copying {} ({}/{})",
                        source.name, progress.done, progress.total
                    ),
                )
                .await;
            }
        } else {
            progress.bytes += if there {
                replaced += 1;
                copy_in_place_of(pool, storage, user, &source.physical, &target).await?
            } else {
                let to = &target.physical;
                copy_one_file(pool, user.id, &source.physical, to, plan.dest.in_home).await?
            };
            copied += 1;
            progress.done += 1;
            ctx.progress(
                progress.done,
                progress.total,
                &format!("Copying {}", source.name),
            )
            .await;
        }
    }
    Ok(json!({
        "copied": copied,
        "bytes": progress.bytes,
        "replaced": replaced,
        "destination": plan.dest.logical.as_string(),
        "items": items,
        "undo": undo,
    }))
}

/// The folders inside a merged one whose listings changed, for the open
/// windows: one path for each, and not for thousands of them.
#[derive(Default)]
struct Touched {
    parents: HashSet<PathBuf>,
}

impl Touched {
    const MOST: usize = 200;

    fn note(&mut self, top: &ResolvedPath, relative: &Path, affected: &mut Vec<String>) {
        let parent = relative.parent().unwrap_or(Path::new("")).to_path_buf();
        if self.parents.len() < Self::MOST && self.parents.insert(parent) {
            if let Ok(item) = below(top, relative) {
                affected.push(item.logical.as_string());
            }
        }
    }
}

/// Background body of `POST /api/files/move`.
#[allow(clippy::too_many_arguments)]
pub async fn run_move_job(
    ctx: JobContext,
    pool: SqlitePool,
    storage: Storage,
    user: AuthUser,
    paths: Vec<String>,
    dest_dir: String,
    on_conflict: OnConflict,
    events: EventBus,
) -> AppResult<Value> {
    let mut affected: Vec<String> = Vec::new();
    let outcome = move_job_inner(
        &ctx,
        &pool,
        &storage,
        &user,
        &paths,
        &dest_dir,
        on_conflict,
        &mut affected,
    )
    .await;
    // Source and destination listings of every item that moved, including
    // the ones before a failure or cancellation.
    realtime::publish_commit(&events, &pool, &user, "move", &affected, None, true).await;
    match &outcome {
        Ok(value) => {
            audit_job(
                &pool,
                "file.move",
                &user,
                &ctx.id,
                &paths,
                true,
                without_lists(value),
            )
            .await;
        }
        Err(error) => {
            audit_job(
                &pool,
                "file.move",
                &user,
                &ctx.id,
                &paths,
                false,
                error.public_message(),
            )
            .await;
        }
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn move_job_inner(
    ctx: &JobContext,
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    paths: &[String],
    dest_dir: &str,
    on_conflict: OnConflict,
    affected: &mut Vec<String>,
) -> AppResult<Value> {
    let actor = revalidate_actor(pool, user).await?;
    let user = &actor;
    let plan = plan_batch(pool, storage, user, paths, dest_dir, true, on_conflict).await?;
    let total = (plan.sources.len() as u64).max(1);
    let mut done: u64 = 0;
    let mut mover = Mover {
        ctx,
        pool,
        storage,
        user,
        bytes: 0,
        replaced: 0,
        left: 0,
    };
    let mut items: Vec<Value> = Vec::with_capacity(plan.sources.len());
    let mut undo = true;
    for source in &plan.sources {
        ctx.check_cancelled()?;
        let target = plan.target(source)?;
        // Never overwrite what appeared after validation.
        let there = same_kind_there(&plan.dest.root_physical, &target.physical, source.is_dir)?;
        if there && !source.replaces {
            return Err(taken(&source.target_name));
        }
        let (from, to) = (source.logical.as_string(), target.logical.as_string());
        items.push(json!({"from": from, "to": to}));
        undo &= !there;
        if there && source.is_dir {
            // Listings changed as soon as the first file went, also when a
            // later one fails.
            affected.push(source.logical.as_string());
            affected.push(target.logical.as_string());
            mover.merge(source, &target, affected).await?;
        } else {
            mover
                .one(
                    &source.physical,
                    source.in_home,
                    &target,
                    source.is_dir,
                    there,
                )
                .await?;
            marks::follow(pool, user.id, &from, &to).await;
            affected.push(from);
            affected.push(to);
        }
        done += 1;
        ctx.progress(done, total, &format!("Moving {}", source.name))
            .await;
    }
    Ok(json!({
        "moved": done,
        "bytes": mover.bytes,
        "replaced": mover.replaced,
        "skipped": mover.left,
        "destination": plan.dest.logical.as_string(),
        "items": items,
        "undo": undo,
    }))
}

/// Moves items with their quota, and counts them.
struct Mover<'a> {
    ctx: &'a JobContext,
    pool: &'a SqlitePool,
    storage: &'a Storage,
    user: &'a AuthUser,
    bytes: u64,
    replaced: u64,
    /// Links and special files that stayed where they were.
    left: u64,
}

impl Mover<'_> {
    /// Move one file or folder to `target`. What has its name there goes to
    /// the recycle bin first (`gives_way`), and comes back if this fails.
    async fn one(
        &mut self,
        src: &Path,
        from_home: bool,
        target: &ResolvedPath,
        is_dir: bool,
        gives_way: bool,
    ) -> AppResult<()> {
        let size = if is_dir {
            tree_size(src).await?
        } else {
            tokio::fs::symlink_metadata(src).await?.len()
        };
        let given_way = if gives_way {
            let row = trash::move_to_trash(self.pool, self.storage, self.user, target).await?;
            Some(row.id)
        } else {
            None
        };
        let outcome = self.carry(src, from_home, target, is_dir, size).await;
        match (&outcome, given_way) {
            (Ok(()), Some(_)) => self.replaced += 1,
            (Err(_), Some(id)) => put_back(self.pool, self.storage, self.user, &id).await,
            _ => {}
        }
        if outcome.is_ok() {
            self.bytes = self.bytes.saturating_add(size);
        }
        outcome
    }

    /// Move to a name that is free, with the quota it needs.
    async fn carry(
        &self,
        src: &Path,
        from_home: bool,
        target: &ResolvedPath,
        is_dir: bool,
        size: u64,
    ) -> AppResult<()> {
        let (pool, user_id) = (self.pool, self.user.id);
        let size = i64::try_from(size).unwrap_or(i64::MAX);
        let cross_root = from_home != target.in_home;
        let reserved = if cross_root && target.in_home {
            if !quota::reserve(pool, user_id, size).await? {
                return Err(AppError::PayloadTooLarge("storage quota exceeded"));
            }
            size
        } else {
            0
        };
        match move_entry(self.ctx, src, &target.physical, is_dir).await {
            Ok(left) => {
                if reserved > 0 {
                    quota::commit(pool, user_id, reserved, size).await?;
                } else if cross_root && from_home && left.is_none() {
                    quota::adjust_used(pool, user_id, -size).await?;
                }
                match left {
                    None => Ok(()),
                    Some(error) => Err(original_stays(src, &error)),
                }
            }
            Err(error) => {
                if reserved > 0 {
                    let _ = quota::rollback(pool, user_id, reserved).await;
                }
                Err(error)
            }
        }
    }

    /// Move what is in the folder `source` into the folder of the same name
    /// that is there. Folders it lacks go as a whole; files it has give way.
    async fn merge(
        &mut self,
        source: &PlannedSource,
        target: &ResolvedPath,
        affected: &mut Vec<String>,
    ) -> AppResult<()> {
        let mut touched = Touched::default();
        let mut gone: Option<PathBuf> = None;
        for entry in enumerate_tree(&source.physical).await? {
            self.ctx.check_cancelled()?;
            if gone
                .as_ref()
                .is_some_and(|folder| entry.relative.starts_with(folder))
            {
                continue;
            }
            let to = below(target, &entry.relative)?;
            let there = same_kind_there(&target.root_physical, &to.physical, entry.is_dir)?;
            if there && entry.is_dir {
                continue;
            }
            touched.note(target, &entry.relative, affected);
            let src = source.physical.join(&entry.relative);
            self.one(&src, source.in_home, &to, entry.is_dir, there)
                .await?;
            if let Ok(from) = inside(&source.logical, &entry.relative) {
                let to = to.logical.as_string();
                marks::follow(self.pool, self.user.id, &from.as_string(), &to).await;
            }
            if entry.is_dir {
                gone = Some(entry.relative);
            }
        }
        // Only empty folders are left, or links and special files, which stay.
        let folder = source.physical.clone();
        self.left += tokio::task::spawn_blocking(move || remove_empty_blocking(&folder))
            .await
            .map_err(AppError::from)?;
        Ok(())
    }
}

/// Remove `folder` with the empty folders in it. Returns how many other
/// things are left, whose folders stay.
fn remove_empty_blocking(folder: &Path) -> u64 {
    let mut left = 0;
    for entry in walkdir::WalkDir::new(folder)
        .follow_links(false)
        .contents_first(true)
        .into_iter()
        .flatten()
    {
        if entry.file_type().is_dir() {
            // Refused when something is still in it.
            let _ = std::fs::remove_dir(entry.path());
        } else {
            left += 1;
        }
    }
    left
}

/// Background body of `POST /api/files/delete` (moves to the recycle bin).
pub async fn run_delete_job(
    ctx: JobContext,
    pool: SqlitePool,
    storage: Storage,
    user: AuthUser,
    paths: Vec<String>,
    events: EventBus,
) -> AppResult<Value> {
    let mut affected: Vec<String> = Vec::new();
    let outcome = delete_job_inner(&ctx, &pool, &storage, &user, &paths, &mut affected).await;
    realtime::publish_commit(&events, &pool, &user, "delete", &affected, None, true).await;
    match &outcome {
        Ok(value) => {
            audit_job(
                &pool,
                "file.delete",
                &user,
                &ctx.id,
                &paths,
                true,
                without_lists(value),
            )
            .await;
        }
        Err(error) => {
            audit_job(
                &pool,
                "file.delete",
                &user,
                &ctx.id,
                &paths,
                false,
                error.public_message(),
            )
            .await;
        }
    }
    outcome
}

async fn delete_job_inner(
    ctx: &JobContext,
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    paths: &[String],
    affected: &mut Vec<String>,
) -> AppResult<Value> {
    // Re-validate the actor and every path at execution time: a revoked share
    // ACL or disabled account aborts the job before any mutation.
    let actor = revalidate_actor(pool, user).await?;
    let user = &actor;
    let logicals = plan_delete(pool, storage, user, paths).await?;
    let total = (logicals.len() as u64).max(1);
    let mut deleted: u64 = 0;
    let mut bytes: i64 = 0;
    let mut trash_ids: Vec<String> = Vec::with_capacity(logicals.len());
    for logical in &logicals {
        ctx.check_cancelled()?;
        let resolved = storage
            .resolve_logical(pool, user, logical, Access::Write)
            .await?;
        let row = trash::move_to_trash(pool, storage, user, &resolved).await?;
        affected.push(logical.as_string());
        trash_ids.push(row.id);
        deleted += 1;
        bytes = bytes.saturating_add(row.size_bytes);
        ctx.progress(
            deleted,
            total,
            &format!("Moving {} to the recycle bin", logical),
        )
        .await;
    }
    Ok(json!({"deleted": deleted, "bytes": bytes, "trashed": true, "trash": trash_ids}))
}

/// Run a copy/move/delete operation in the foreground (tests and maintenance).
#[allow(clippy::too_many_arguments)]
pub async fn run_blocking_transfer(
    ctx: &JobContext,
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    paths: &[String],
    dest_dir: &str,
    copy: bool,
    events: &EventBus,
) -> AppResult<Value> {
    let mut affected: Vec<String> = Vec::new();
    let (op, outcome) = if copy {
        (
            "copy",
            copy_job_inner(
                ctx,
                pool,
                storage,
                user,
                paths,
                dest_dir,
                OnConflict::Fail,
                &mut affected,
            )
            .await,
        )
    } else {
        (
            "move",
            move_job_inner(
                ctx,
                pool,
                storage,
                user,
                paths,
                dest_dir,
                OnConflict::Fail,
                &mut affected,
            )
            .await,
        )
    };
    realtime::publish_commit(events, pool, user, op, &affected, None, true).await;
    outcome
}

/// Small helper used by unit tests: map a job status poll loop.
pub async fn wait_for_job(pool: &SqlitePool, id: &str) -> AppResult<Value> {
    for _ in 0..300 {
        if let Some(job) = crate::jobs::job_json(pool, id).await? {
            let status = job
                .get("status")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            if status != "pending" && status != "running" {
                return Ok(job);
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    Err(AppError::internal("job did not finish in time"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        auth::Role,
        config::Config,
        db,
        jobs::{JobManager, JobSpec},
    };

    fn test_cfg(dir: &Path) -> Config {
        crate::storage::tests::test_config(dir)
    }

    fn auth_user(id: i64, username: &str) -> AuthUser {
        AuthUser {
            id,
            username: username.to_string(),
            display_name: username.to_string(),
            role: Role::User,
            session_id: "test".into(),
            quota_bytes: 0,
            must_change_password: false,
            visit: None,
        }
    }

    struct Ctx {
        _dir: tempfile::TempDir,
        storage: Storage,
        pool: SqlitePool,
        user: AuthUser,
    }

    async fn setup() -> Ctx {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_cfg(dir.path());
        let storage = Storage::new(&cfg).unwrap();
        let pool = db::connect(&dir.path().join("transfer.db"), 4)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, quota_bytes, created_at, updated_at)
             VALUES (1, 'alice', 'x', 'user', 100000, 1, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        std::fs::create_dir_all(storage.home_dir("alice")).unwrap();
        Ctx {
            _dir: dir,
            storage,
            pool,
            user: auth_user(1, "alice"),
        }
    }

    fn write(path: &Path, size: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![7u8; size]).unwrap();
    }

    async fn run_job(ctx: &Ctx, kind: &str, paths: Vec<String>, dest: &str) -> Value {
        run_job_as(ctx, kind, paths, dest, OnConflict::Fail).await
    }

    async fn run_job_as(
        ctx: &Ctx,
        kind: &str,
        paths: Vec<String>,
        dest: &str,
        mode: OnConflict,
    ) -> Value {
        let events = crate::events::EventBus::new();
        let manager = JobManager::new(ctx.pool.clone(), events.clone(), 2);
        let pool = ctx.pool.clone();
        let storage = ctx.storage.clone();
        let user = ctx.user.clone();
        let events = events.clone();
        let dest = dest.to_string();
        let kind_owned = kind.to_string();
        let id = manager
            .submit(JobSpec::new(
                kind_owned.clone(),
                move |job_ctx| async move {
                    match kind_owned.as_str() {
                        "file.copy" => {
                            run_copy_job(job_ctx, pool, storage, user, paths, dest, mode, events)
                                .await
                        }
                        "file.move" => {
                            run_move_job(job_ctx, pool, storage, user, paths, dest, mode, events)
                                .await
                        }
                        "file.delete" => {
                            run_delete_job(job_ctx, pool, storage, user, paths, events).await
                        }
                        _ => Err(AppError::internal("unknown job")),
                    }
                },
            ))
            .await
            .unwrap();
        wait_for_job(&ctx.pool, &id).await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn copy_job_copies_tree_and_updates_quota() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        write(&home.join("src/a.txt"), 100);
        write(&home.join("src/nested/b.txt"), 50);
        std::fs::create_dir_all(home.join("dest")).unwrap();
        let job = run_job(&ctx, "file.copy", vec!["/src".into()], "/dest").await;
        assert_eq!(job["status"], "done", "job failed: {job}");
        assert!(home.join("dest/src/a.txt").is_file());
        assert!(home.join("dest/src/nested/b.txt").is_file());
        assert_eq!(job["result"]["copied"], 2);
        assert_eq!(job["result"]["bytes"], 150);
        // Source still present; only the copy is new quota usage (the sources
        // were created directly on disk in this test).
        assert!(home.join("src/a.txt").is_file());
        let info = quota::info(&ctx.pool, 1).await.unwrap();
        assert_eq!(info.used_bytes, 150);
    }

    /// What the jobs say they did is what File Station's Undo goes by.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn jobs_say_what_would_undo_them() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        write(&home.join("a.txt"), 1);
        write(&home.join("dir/in.txt"), 1);
        write(&home.join("dest/a.txt"), 1);
        write(&home.join("dest/dir/other.txt"), 1);

        let both = || vec!["/a.txt".to_string(), "/dir".to_string()];
        let job = run_job_as(&ctx, "file.copy", both(), "/dest", OnConflict::Rename).await;
        let made = json!(["/dest/a (2).txt", "/dest/dir (2)"]);
        assert_eq!(job["result"]["items"], made, "{job}");
        assert_eq!(job["result"]["undo"], true);

        let one = vec!["/a.txt".to_string()];
        let job = run_job_as(&ctx, "file.move", one, "/dest", OnConflict::Rename).await;
        let went = json!([{"from": "/a.txt", "to": "/dest/a (3).txt"}]);
        assert_eq!(job["result"]["items"], went, "{job}");
        assert_eq!(job["result"]["undo"], true);

        // A folder that took another one in has no simple way back.
        let folder = vec!["/dir".to_string()];
        let job = run_job_as(&ctx, "file.move", folder, "/dest", OnConflict::Replace).await;
        assert_eq!(job["result"]["undo"], false, "{job}");

        let gone = vec!["/dest/dir".to_string()];
        let job = run_job(&ctx, "file.delete", gone, "").await;
        let ids: Vec<String> = serde_json::from_value(job["result"]["trash"].clone()).unwrap();
        trash::restore(&ctx.pool, &ctx.storage, &ctx.user, &ids, false)
            .await
            .unwrap();
        assert!(home.join("dest/dir/in.txt").is_file());

        // The activity log has the paths already: no lists in its detail.
        let details: Vec<String> = sqlx::query_scalar("SELECT detail FROM audit_logs")
            .fetch_all(&ctx.pool)
            .await
            .unwrap();
        assert!(
            details.iter().all(|detail| !detail.contains('[')),
            "{details:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn copy_job_rejects_conflicts_and_escapes() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        write(&home.join("a.txt"), 10);
        write(&home.join("dest/a.txt"), 10);
        let job = run_job(&ctx, "file.copy", vec!["/a.txt".into()], "/dest").await;
        assert_eq!(job["status"], "failed", "conflict must fail the job");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn namesakes_from_different_folders_never_overwrite_each_other() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        write(&home.join("a/x.txt"), 10);
        write(&home.join("b/x.txt"), 20);
        std::fs::create_dir_all(home.join("dest")).unwrap();
        for kind in ["file.copy", "file.move"] {
            let paths = vec!["/a/x.txt".into(), "/b/x.txt".into()];
            let job = run_job(&ctx, kind, paths, "/dest").await;
            assert_eq!(job["status"], "failed", "{kind}: {job}");
            assert!(!home.join("dest/x.txt").exists(), "{kind}");
            assert!(home.join("a/x.txt").is_file() && home.join("b/x.txt").is_file());
        }
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    fn put(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    async fn in_bin(ctx: &Ctx) -> Vec<String> {
        let mut paths: Vec<String> = trash::list(&ctx.pool, 1, 1, 100)
            .await
            .unwrap()
            .0
            .into_iter()
            .map(|row| row.original_path)
            .collect();
        paths.sort();
        paths
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn keeping_both_gives_the_new_one_a_number() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        put(&home.join("a/x.txt"), "a");
        put(&home.join("b/x.txt"), "b");
        put(&home.join("dest/x.txt"), "there");
        // Two namesakes, and one of the same name that is there already.
        let paths = || vec!["/a/x.txt".to_string(), "/b/x.txt".to_string()];
        let job = run_job_as(&ctx, "file.copy", paths(), "/dest", OnConflict::Rename).await;
        assert_eq!(job["status"], "done", "{job}");
        assert_eq!(read(&home.join("dest/x.txt")), "there");
        assert_eq!(read(&home.join("dest/x (2).txt")), "a");
        assert_eq!(read(&home.join("dest/x (3).txt")), "b");

        // Into its own folder: a copy beside it.
        let one = vec!["/a/x.txt".to_string()];
        let job = run_job_as(&ctx, "file.copy", one, "/a", OnConflict::Rename).await;
        assert_eq!(job["status"], "done", "{job}");
        assert_eq!(read(&home.join("a/x (2).txt")), "a");

        // Folders too.
        let folder = vec!["/a".to_string()];
        let job = run_job_as(&ctx, "file.copy", folder, "/", OnConflict::Rename).await;
        assert_eq!(job["status"], "done", "{job}");
        assert_eq!(read(&home.join("a (2)/x.txt")), "a");

        let job = run_job_as(&ctx, "file.move", paths(), "/dest", OnConflict::Rename).await;
        assert_eq!(job["status"], "done", "{job}");
        assert_eq!(read(&home.join("dest/x (4).txt")), "a");
        assert_eq!(read(&home.join("dest/x (5).txt")), "b");
        assert!(!home.join("a/x.txt").exists() && !home.join("b/x.txt").exists());
        assert!(in_bin(&ctx).await.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_replaced_file_goes_to_the_recycle_bin() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        for kind in ["file.copy", "file.move"] {
            put(&home.join("new/x.txt"), "the new one");
            put(&home.join("dest/x.txt"), "old");
            quota::recalculate(&ctx.pool, &ctx.storage, 1, &ctx.user.username)
                .await
                .unwrap();
            let paths = vec!["/new/x.txt".to_string()];
            let job = run_job_as(&ctx, kind, paths, "/dest", OnConflict::Replace).await;
            assert_eq!(job["status"], "done", "{kind}: {job}");
            assert_eq!(job["result"]["replaced"], 1, "{kind}");
            assert_eq!(read(&home.join("dest/x.txt")), "the new one");
            assert_eq!(home.join("new/x.txt").exists(), kind == "file.copy");
            // What it replaced can be had back.
            let (rows, _) = trash::list(&ctx.pool, 1, 1, 10).await.unwrap();
            assert_eq!(rows.len(), 1, "{kind}");
            assert_eq!(rows[0].original_path, "/dest/x.txt");
            let kept = ctx.storage.user_trash_dir(1).join(&rows[0].id);
            assert_eq!(read(&kept), "old");
            // The books match the disk.
            let booked = quota::info(&ctx.pool, 1).await.unwrap().used_bytes;
            assert_eq!(booked, tree_size_blocking(&home) as i64, "{kind}");
            trash::empty(&ctx.pool, &ctx.storage, &ctx.user)
                .await
                .unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn replacing_a_folder_makes_the_two_one() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        for kind in ["file.copy", "file.move"] {
            put(&home.join("new/Photos/a.jpg"), "new a");
            put(&home.join("new/Photos/2026/b.jpg"), "new b");
            put(&home.join("new/Photos/only new/deep/c.jpg"), "new c");
            put(&home.join("dest/Photos/a.jpg"), "old a");
            put(&home.join("dest/Photos/old.jpg"), "old");
            put(&home.join("dest/Photos/2026/kept.jpg"), "kept");
            quota::recalculate(&ctx.pool, &ctx.storage, 1, &ctx.user.username)
                .await
                .unwrap();
            let paths = vec!["/new/Photos".to_string()];
            let job = run_job_as(&ctx, kind, paths, "/dest", OnConflict::Replace).await;
            assert_eq!(job["status"], "done", "{kind}: {job}");
            let photos = home.join("dest/Photos");
            for (file, text) in [
                ("a.jpg", "new a"),
                ("2026/b.jpg", "new b"),
                ("only new/deep/c.jpg", "new c"),
                ("old.jpg", "old"),
                ("2026/kept.jpg", "kept"),
            ] {
                assert_eq!(read(&photos.join(file)), text, "{kind}: {file}");
            }
            assert_eq!(in_bin(&ctx).await, ["/dest/Photos/a.jpg"], "{kind}");
            assert_eq!(home.join("new/Photos").exists(), kind == "file.copy");
            let booked = quota::info(&ctx.pool, 1).await.unwrap().used_bytes;
            assert_eq!(booked, tree_size_blocking(&home) as i64, "{kind}");
            trash::empty(&ctx.pool, &ctx.storage, &ctx.user)
                .await
                .unwrap();
            std::fs::remove_dir_all(home.join("dest")).unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn what_cannot_be_replaced_stays() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        put(&home.join("a/x"), "a file");
        put(&home.join("dest/x/inside.txt"), "a folder");
        put(&home.join("deep/deep/deep.txt"), "deep");
        for (kind, path, dest) in [
            // A file for a folder.
            ("file.copy", "/a/x", "/dest"),
            ("file.move", "/a/x", "/dest"),
            // Itself, and the folder it is in.
            ("file.copy", "/a/x", "/a"),
            ("file.move", "/a/x", "/a"),
            ("file.move", "/deep/deep", "/"),
            ("file.copy", "/deep/deep", "/"),
        ] {
            let paths = vec![path.to_string()];
            let job = run_job_as(&ctx, kind, paths, dest, OnConflict::Replace).await;
            assert_eq!(job["status"], "failed", "{kind} {path} {dest}: {job}");
        }
        assert_eq!(read(&home.join("a/x")), "a file");
        assert_eq!(read(&home.join("dest/x/inside.txt")), "a folder");
        assert_eq!(read(&home.join("deep/deep/deep.txt")), "deep");
        assert!(in_bin(&ctx).await.is_empty());

        // The copy does not fit: the one there is not touched.
        sqlx::query("UPDATE users SET quota_bytes = 10 WHERE id = 1")
            .execute(&ctx.pool)
            .await
            .unwrap();
        put(&home.join("big/y.txt"), &"b".repeat(500));
        put(&home.join("dest/y.txt"), "small");
        let paths = vec!["/big/y.txt".to_string()];
        let job = run_job_as(&ctx, "file.copy", paths, "/dest", OnConflict::Replace).await;
        assert_eq!(job["status"], "failed", "{job}");
        assert_eq!(read(&home.join("dest/y.txt")), "small");
        assert!(in_bin(&ctx).await.is_empty());
        let names: Vec<_> = std::fs::read_dir(home.join("dest"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .filter(|name| name.starts_with(TEMP_PREFIX))
            .collect();
        assert!(names.is_empty(), "{names:?}");
    }

    /// [`move_entry`] in a job: whether something of the original is left,
    /// or None when the move failed.
    async fn move_in_job(ctx: &Ctx, from: &Path, to: &Path) -> Option<bool> {
        let manager = JobManager::new(ctx.pool.clone(), EventBus::new(), 1);
        let (from, to) = (from.to_path_buf(), to.to_path_buf());
        let id = manager
            .submit(JobSpec::new("file.move", move |job| async move {
                let left = move_entry(&job, &from, &to, true).await?;
                Ok(json!({ "left": left.is_some() }))
            }))
            .await
            .unwrap();
        let job = wait_for_job(&ctx.pool, &id).await.unwrap();
        job["result"]["left"].as_bool()
    }

    /// Homes and shared folders can be on two disks: a move is a copy and a
    /// delete then, and the delete can fail halfway.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_move_between_disks_never_deletes_the_only_copy() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let ctx = setup().await;
        let here = tempfile::tempdir().unwrap();
        let Ok(there) = tempfile::tempdir_in("/dev/shm") else {
            return;
        };
        let (one, two) = (here.path().metadata(), there.path().metadata());
        let (one, two) = (one.unwrap(), two.unwrap());
        // Root deletes from any folder, so there would be nothing to see.
        if one.dev() == two.dev() || one.uid() == 0 {
            return;
        }
        let mode = |path: PathBuf, bits| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
        };
        for in_job in [true, false] {
            let from = here.path().join(format!("from-{in_job}"));
            let run = async |to: &Path| {
                if in_job {
                    move_in_job(&ctx, &from, to).await
                } else {
                    let left = move_path(&from, to).await.ok()?;
                    Some(left.is_some())
                }
            };
            // A copy that fails leaves the original whole, and no half copy.
            put(&from.join("a/gone.txt"), "a");
            put(&from.join("locked/stays.txt"), "b");
            put(&from.join("secret.txt"), "c");
            mode(from.join("secret.txt"), 0o000);
            let to = there.path().join(format!("half-{in_job}"));
            assert_eq!(run(&to).await, None);
            assert!(!to.exists(), "half a copy is cleaned up");
            assert_eq!(read(&from.join("a/gone.txt")), "a");
            mode(from.join("secret.txt"), 0o644);

            // One that is complete stays when the original does too.
            mode(from.join("locked"), 0o555);
            let to = there.path().join(format!("whole-{in_job}"));
            assert_eq!(run(&to).await, Some(true));
            for (name, text) in [("a/gone.txt", "a"), ("locked/stays.txt", "b")] {
                assert_eq!(read(&to.join(name)), text, "{name}");
            }
            assert!(from.join("locked/stays.txt").exists());
            mode(from.join("locked"), 0o755);

            // And one where all goes well moves.
            let to = there.path().join(format!("moved-{in_job}"));
            assert_eq!(run(&to).await, Some(false));
            assert!(!from.exists() && to.join("locked/stays.txt").exists());
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn merging_never_follows_a_link_in_the_folder_that_was_there() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        let outside = ctx._dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("a.txt"), "untouched").unwrap();
        for kind in ["file.copy", "file.move"] {
            put(&home.join("new/Photos/sub/a.txt"), "planted");
            std::fs::create_dir_all(home.join("dest/Photos")).unwrap();
            let link = home.join("dest/Photos/sub");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&outside, &link).unwrap();
            let paths = vec!["/new/Photos".to_string()];
            let job = run_job_as(&ctx, kind, paths, "/dest", OnConflict::Replace).await;
            assert_eq!(job["status"], "failed", "{kind}: {job}");
            assert_eq!(read(&outside.join("a.txt")), "untouched", "{kind}");
            assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1, "{kind}");
            assert_eq!(read(&home.join("new/Photos/sub/a.txt")), "planted");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_folder_and_what_is_in_it_move_and_go_together() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        write(&home.join("report/report.txt"), 10);
        std::fs::create_dir_all(home.join("dest")).unwrap();
        // As a search for "report" lists them.
        let paths = || vec!["/report/report.txt".to_string(), "/report".to_string()];
        let job = run_job(&ctx, "file.move", paths(), "/dest").await;
        assert_eq!(job["status"], "done", "job failed: {job}");
        assert!(home.join("dest/report/report.txt").is_file());

        let paths = paths().iter().map(|path| format!("/dest{path}")).collect();
        let job = run_job(&ctx, "file.delete", paths, "/").await;
        assert_eq!(job["status"], "done", "job failed: {job}");
        let (rows, _) = trash::list(&ctx.pool, 1, 1, 10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].original_path, "/dest/report");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_whole_page_of_files_is_deleted_in_one_go() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        let count = usize::try_from(crate::storage::MAX_PAGE_SIZE).unwrap();
        let paths: Vec<String> = (0..count).map(|i| format!("/f{i}.txt")).collect();
        for path in &paths {
            write(&home.join(&path[1..]), 1);
        }
        let planned = plan_delete(&ctx.pool, &ctx.storage, &ctx.user, &paths)
            .await
            .unwrap();
        assert_eq!(planned.len(), count);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn move_job_renames_and_preserves_quota() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        write(&home.join("docs/x.bin"), 123);
        // Account the file as if it had been uploaded through the API.
        quota::adjust_used(&ctx.pool, 1, 123).await.unwrap();
        let job = run_job(&ctx, "file.move", vec!["/docs/x.bin".into()], "/").await;
        assert_eq!(job["status"], "done", "job failed: {job}");
        assert!(home.join("x.bin").is_file());
        assert!(!home.join("docs/x.bin").exists());
        let info = quota::info(&ctx.pool, 1).await.unwrap();
        assert_eq!(info.used_bytes, 123);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn delete_job_moves_to_trash() {
        let ctx = setup().await;
        let home = ctx.storage.home_dir("alice");
        write(&home.join("doomed/a.txt"), 42);
        let job = run_job(&ctx, "file.delete", vec!["/doomed".into()], "/").await;
        assert_eq!(job["status"], "done", "job failed: {job}");
        assert!(!home.join("doomed").exists());
        let rows = trash::list(&ctx.pool, 1, 1, 10).await.unwrap();
        assert_eq!(rows.0.len(), 1);
        assert_eq!(rows.0[0].original_path, "/doomed");
        assert_eq!(rows.0[0].size_bytes, 42);
        assert_eq!(quota::info(&ctx.pool, 1).await.unwrap().used_bytes, 0);
    }

    #[test]
    fn enumerate_tree_is_bounded_and_skips_temps() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        write(&root.join("a.txt"), 3);
        write(&root.join("sub/b.txt"), 4);
        write(&root.join(format!("{TEMP_PREFIX}zzz")), 9);
        let entries = enumerate_tree_blocking(&root).unwrap();
        assert_eq!(entries.len(), 3); // dir + 2 files
        assert_eq!(tree_size_blocking(&root), 7);
    }

    // ----------------------------------------- group policy (task-13)

    async fn add_user(pool: &SqlitePool, id: i64, username: &str) {
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, quota_bytes, created_at, updated_at)
             VALUES (?, ?, 'x', 'user', 0, 1, 1)",
        )
        .bind(id)
        .bind(username)
        .execute(pool)
        .await
        .unwrap();
        crate::access::bump_generation();
    }

    async fn add_share(pool: &SqlitePool, storage: &Storage, container: &str) -> String {
        let id = format!("share-{container}");
        sqlx::query(
            "INSERT INTO shares (id, name, description, container_path, created_by, created_at, updated_at)
             VALUES (?, ?, '', ?, NULL, 1, 1)",
        )
        .bind(&id)
        .bind(container)
        .bind(container)
        .execute(pool)
        .await
        .unwrap();
        std::fs::create_dir_all(storage.shared_container_dir(container)).unwrap();
        crate::access::bump_generation();
        id
    }

    async fn add_share_member(pool: &SqlitePool, share_id: &str, user_id: i64, perms: &str) {
        sqlx::query("INSERT INTO share_members (share_id, user_id, perms) VALUES (?, ?, ?)")
            .bind(share_id)
            .bind(user_id)
            .bind(perms)
            .execute(pool)
            .await
            .unwrap();
        crate::access::bump_generation();
    }

    async fn plan_for(
        ctx: &Ctx,
        who: &AuthUser,
        paths: &[String],
        dest: &str,
        moving: bool,
    ) -> AppResult<BatchPlan> {
        plan_batch(
            &ctx.pool,
            &ctx.storage,
            who,
            paths,
            dest,
            moving,
            OnConflict::Fail,
        )
        .await
    }

    async fn set_user_rule(pool: &SqlitePool, user_id: i64, share_name: &str, rule: &str) {
        let share_id: String =
            sqlx::query_scalar("SELECT id FROM shares WHERE name = ? COLLATE NOCASE")
                .bind(share_name)
                .fetch_one(pool)
                .await
                .unwrap();
        sqlx::query(
            "INSERT OR REPLACE INTO user_folder_rules (user_id, share_id, rule, updated_at)
             VALUES (?, ?, ?, 0)",
        )
        .bind(user_id)
        .bind(share_id)
        .bind(rule)
        .execute(pool)
        .await
        .unwrap();
        crate::access::bump_generation();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn copy_and_move_require_expected_folder_levels() {
        let ctx = setup().await;
        add_user(&ctx.pool, 2, "bob").await;
        let share_id = add_share(&ctx.pool, &ctx.storage, "team-xfer").await;
        // Legacy ACL: alice read-only, bob write.
        add_share_member(&ctx.pool, &share_id, 1, "read").await;
        add_share_member(&ctx.pool, &share_id, 2, "write").await;
        let alice_home = ctx.storage.home_dir("alice");
        let bob_home = ctx.storage.home_dir("bob");
        std::fs::create_dir_all(&bob_home).unwrap();
        let team_dir = ctx.storage.shared_container_dir("team-xfer");
        write(&alice_home.join("home.txt"), 5);
        write(&bob_home.join("bob-home.txt"), 5);
        write(&team_dir.join("shared.txt"), 5);

        let alice = &ctx.user;
        let bob = auth_user(2, "bob");
        // read-only alice: copy out of the share into her home is allowed...
        plan_for(
            &ctx,
            alice,
            &["/shared/team-xfer/shared.txt".into()],
            "/",
            false,
        )
        .await
        .unwrap();
        // ...but writing into the share is denied (copy dest needs write).
        let error = plan_for(
            &ctx,
            alice,
            &["/home.txt".into()],
            "/shared/team-xfer",
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(error.status(), axum::http::StatusCode::FORBIDDEN);
        // Move needs write on both sides: read-only source is denied.
        let error = plan_for(
            &ctx,
            alice,
            &["/shared/team-xfer/shared.txt".into()],
            "/",
            true,
        )
        .await
        .unwrap_err();
        assert_eq!(error.status(), axum::http::StatusCode::FORBIDDEN);
        let error = plan_for(
            &ctx,
            alice,
            &["/home.txt".into()],
            "/shared/team-xfer",
            true,
        )
        .await
        .unwrap_err();
        assert_eq!(error.status(), axum::http::StatusCode::FORBIDDEN);

        // Writer (legacy ACL) passes both the copy and the move matrix.
        plan_for(
            &ctx,
            &bob,
            &["/bob-home.txt".into()],
            "/shared/team-xfer",
            false,
        )
        .await
        .unwrap();
        plan_for(
            &ctx,
            &bob,
            &["/shared/team-xfer/shared.txt".into()],
            "/",
            true,
        )
        .await
        .unwrap();

        // A direct write rule upgrades alice to write on the share too.
        set_user_rule(&ctx.pool, 1, "team-xfer", "write").await;
        plan_for(
            &ctx,
            alice,
            &["/home.txt".into()],
            "/shared/team-xfer",
            false,
        )
        .await
        .unwrap();
        plan_for(
            &ctx,
            alice,
            &["/home.txt".into()],
            "/shared/team-xfer",
            true,
        )
        .await
        .unwrap();
        plan_for(
            &ctx,
            alice,
            &["/shared/team-xfer/shared.txt".into()],
            "/",
            true,
        )
        .await
        .unwrap();

        // A user with no grant cannot even see the share (404, not 403).
        add_user(&ctx.pool, 3, "carol").await;
        std::fs::create_dir_all(ctx.storage.home_dir("carol")).unwrap();
        let carol = auth_user(3, "carol");
        let error = plan_for(
            &ctx,
            &carol,
            &["/shared/team-xfer/shared.txt".into()],
            "/",
            false,
        )
        .await
        .unwrap_err();
        assert_eq!(error.status(), axum::http::StatusCode::NOT_FOUND);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn jobs_recheck_permissions_at_start() {
        let ctx = setup().await;
        let share_id = add_share(&ctx.pool, &ctx.storage, "team-job").await;
        add_share_member(&ctx.pool, &share_id, 1, "write").await;
        let team_dir = ctx.storage.shared_container_dir("team-job");
        write(&team_dir.join("doomed.txt"), 10);

        let events = crate::events::EventBus::new();
        let manager = JobManager::new(ctx.pool.clone(), events.clone(), 2);

        // Queue the job but hold it at the gate; revoke access while pending.
        let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
        let (pool, storage, user, events_for_job) = (
            ctx.pool.clone(),
            ctx.storage.clone(),
            ctx.user.clone(),
            events.clone(),
        );
        let id = manager
            .submit(JobSpec::new("file.delete", move |job_ctx| async move {
                let _ = gate_rx.await;
                run_delete_job(
                    job_ctx,
                    pool,
                    storage,
                    user,
                    vec!["/shared/team-job/doomed.txt".into()],
                    events_for_job,
                )
                .await
            }))
            .await
            .unwrap();
        sqlx::query("DELETE FROM share_members WHERE share_id = ? AND user_id = 1")
            .bind(&share_id)
            .execute(&ctx.pool)
            .await
            .unwrap();
        crate::access::bump_generation();
        gate_tx.send(()).unwrap();
        let job = wait_for_job(&ctx.pool, &id).await.unwrap();
        assert_eq!(
            job["status"], "failed",
            "job must fail after revocation: {job}"
        );
        let error = job["error"].as_str().unwrap_or("").to_string();
        assert!(
            error.contains("not found") || error.contains("forbidden"),
            "unexpected job error: {error}"
        );
        // No partial mutation: the file is still in the share, not in the bin.
        assert!(team_dir.join("doomed.txt").is_file());
        assert_eq!(trash::list(&ctx.pool, 1, 1, 10).await.unwrap().1, 0);

        // A disabled account aborts before touching the filesystem.
        write(&team_dir.join("second.txt"), 10);
        let (gate_tx, gate_rx) = tokio::sync::oneshot::channel::<()>();
        let (pool, storage, user, events_for_job) = (
            ctx.pool.clone(),
            ctx.storage.clone(),
            ctx.user.clone(),
            events.clone(),
        );
        let id = manager
            .submit(JobSpec::new("file.delete", move |job_ctx| async move {
                let _ = gate_rx.await;
                run_delete_job(
                    job_ctx,
                    pool,
                    storage,
                    user,
                    vec!["/shared/team-job/second.txt".into()],
                    events_for_job,
                )
                .await
            }))
            .await
            .unwrap();
        sqlx::query("UPDATE users SET active = 0 WHERE id = 1")
            .execute(&ctx.pool)
            .await
            .unwrap();
        gate_tx.send(()).unwrap();
        let job = wait_for_job(&ctx.pool, &id).await.unwrap();
        assert_eq!(
            job["status"], "failed",
            "disabled account must fail the job: {job}"
        );
        let error = job["error"].as_str().unwrap_or("").to_string();
        assert!(error.contains("disabled"), "unexpected job error: {error}");
        assert!(team_dir.join("second.txt").is_file());
    }
}
