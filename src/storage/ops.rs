//! File Station read operations: listings, stat, search, usage, text preview
//! and the streaming upload finalisation helpers.
//!
//! Everything here re-authorises the caller through [`Storage::resolve`]
//! before touching the filesystem; entry DTOs are constructed from `lstat`
//! metadata so symlinks are never followed.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex as StdMutex, PoisonError, Weak},
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    storage::{
        marks, quota, safe_path, Access, LogicalPath, ResolvedPath, Storage,
        DEFAULT_TEXT_PREVIEW_BYTES, MAX_PAGE_SIZE, MAX_SEARCH_DEPTH, MAX_SEARCH_RESULTS,
        MAX_TEXT_PREVIEW_BYTES, MAX_TREE_ENTRIES, TEMP_PREFIX,
    },
};

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

/// A file or directory entry as exposed by the File Station API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EntryDto {
    pub name: String,
    pub path: String,
    pub kind: String,
    pub size: i64,
    pub modified_at: i64,
    pub mime: String,
    pub readable: bool,
    pub writable: bool,
    pub trashed: bool,
    /// Owner, mode and link of an entry in Server folders
    /// (`crate::storage::server`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerMeta>,
}

/// What Server folders show of an entry besides File Station's own fields.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ServerMeta {
    pub owner: String,
    pub group: String,
    /// Permission bits in octal (`644`, `2775` …).
    pub mode: String,
    /// A symbolic link's target.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    /// `socket`, `fifo`, `char`, `block`, or `broken` (a link to nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub special: Option<String>,
}

impl EntryDto {
    pub fn new(
        logical: &LogicalPath,
        name: &str,
        meta: &std::fs::Metadata,
        writable: bool,
    ) -> Self {
        Self::from_facts(logical, name, Facts::of(meta), writable)
    }

    fn from_facts(logical: &LogicalPath, name: &str, facts: Facts, writable: bool) -> Self {
        Self {
            name: name.to_string(),
            path: logical.as_string(),
            kind: if facts.is_dir { "dir" } else { "file" }.to_string(),
            size: facts.size,
            modified_at: facts.modified_at,
            mime: if facts.is_dir {
                String::new()
            } else {
                mime_for_name(name)
            },
            readable: true,
            writable,
            trashed: false,
            server: None,
        }
    }
}

/// What the disk says of an entry, as far as File Station shows it.
#[derive(Debug, Clone, Copy)]
struct Facts {
    is_dir: bool,
    /// 0 for a folder.
    size: i64,
    modified_at: i64,
}

impl Facts {
    fn of(meta: &std::fs::Metadata) -> Self {
        let is_dir = meta.is_dir();
        Self {
            is_dir,
            size: if is_dir {
                0
            } else {
                i64::try_from(meta.len()).unwrap_or(i64::MAX)
            },
            modified_at: modified_ms(meta),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BreadcrumbDto {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaDto {
    pub quota_bytes: i64,
    pub used_bytes: i64,
    pub free_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListingDto {
    pub path: String,
    pub breadcrumbs: Vec<BreadcrumbDto>,
    pub items: Vec<EntryDto>,
    pub page: i64,
    pub per_page: i64,
    pub total: i64,
    pub quota: QuotaDto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchDto {
    pub items: Vec<EntryDto>,
    pub page: i64,
    pub per_page: i64,
    pub total: i64,
    pub truncated: bool,
    pub scanned: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDto {
    pub quota_bytes: i64,
    pub used_bytes: i64,
    pub trash_bytes: i64,
    pub by_type: ByType,
}

/// Bytes by type of file ([`classify_file`]).
pub type ByType = BTreeMap<&'static str, i64>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextPreviewDto {
    pub content: String,
    pub truncated: bool,
    pub encoding: String,
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub fn modified_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

pub fn mime_for_name(name: &str) -> String {
    mime_guess::from_path(name)
        .first_or_octet_stream()
        .to_string()
}

/// Coarse category used by usage statistics and search type filters.
pub fn classify_file(name: &str) -> &'static str {
    let extension = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "avif" | "ico" | "svg" | "tiff" => {
            "images"
        }
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "wmv" | "flv" => "videos",
        "mp3" | "flac" | "ogg" | "wav" | "m4a" | "aac" | "opus" | "wma" => "audio",
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp"
        | "txt" | "md" | "rtf" | "csv" | "tsv" | "epub" => "documents",
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst" | "lz4" => "archives",
        "rs" | "js" | "mjs" | "ts" | "tsx" | "jsx" | "py" | "go" | "java" | "c" | "h" | "cpp"
        | "hpp" | "sh" | "bash" | "zsh" | "css" | "html" | "htm" | "json" | "toml" | "yaml"
        | "yml" | "xml" | "sql" | "lua" | "rb" | "php" | "dockerfile" | "conf" | "ini" => "code",
        _ => "other",
    }
}

fn extension_of(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// What kind of inline preview a file supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    Image,
    Pdf,
    Text,
    Video,
    Audio,
}

/// Decide whether a file may be previewed inline. Anything else (including
/// unknown binaries) is rejected with 415.
pub fn preview_kind(name: &str) -> Option<PreviewKind> {
    let extension = Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "avif" | "ico" | "svg" => {
            Some(PreviewKind::Image)
        }
        "pdf" => Some(PreviewKind::Pdf),
        "mp4" | "m4v" | "webm" | "mov" | "ogv" | "mkv" => Some(PreviewKind::Video),
        "mp3" | "m4a" | "aac" | "ogg" | "oga" | "opus" | "wav" | "flac" => Some(PreviewKind::Audio),
        "txt" | "log" | "md" | "markdown" | "json" | "xml" | "yaml" | "yml" | "toml" | "csv"
        | "tsv" | "ini" | "conf" | "cfg" | "sh" | "bash" | "rs" | "py" | "js" | "ts" | "css"
        | "html" | "htm" | "sql" | "env" | "properties" => Some(PreviewKind::Text),
        _ => None,
    }
}

/// Content type used when serving a preview. Text-ish content is always
/// served as `text/plain` so HTML/JS/SVG can never execute in the app origin.
pub fn preview_content_type(name: &str, kind: PreviewKind) -> String {
    match kind {
        PreviewKind::Pdf => "application/pdf".to_string(),
        PreviewKind::Text => "text/plain; charset=utf-8".to_string(),
        // Only ever types a browser plays, whatever the file holds.
        PreviewKind::Video => match extension_of(name).as_str() {
            "webm" => "video/webm",
            "ogv" => "video/ogg",
            "mov" => "video/quicktime",
            "mkv" => "video/x-matroska",
            _ => "video/mp4",
        }
        .to_string(),
        PreviewKind::Audio => match extension_of(name).as_str() {
            "mp3" => "audio/mpeg",
            "wav" => "audio/wav",
            "flac" => "audio/flac",
            "ogg" | "oga" | "opus" => "audio/ogg",
            "aac" => "audio/aac",
            _ => "audio/mp4",
        }
        .to_string(),
        PreviewKind::Image => {
            let mime = mime_for_name(name);
            if mime.starts_with("image/") {
                mime
            } else {
                "application/octet-stream".to_string()
            }
        }
    }
}

/// Build the breadcrumb trail. Home paths include the `Home` root crumb
/// (`/`); shared paths start at the shared folder.
pub fn breadcrumbs_for(resolved: &ResolvedPath) -> Vec<BreadcrumbDto> {
    let mut out = Vec::new();
    if resolved.in_home {
        out.push(BreadcrumbDto {
            name: "Home".to_string(),
            path: "/".to_string(),
        });
        let mut current = String::new();
        for segment in resolved.logical.segments() {
            current.push('/');
            current.push_str(segment);
            out.push(BreadcrumbDto {
                name: segment.clone(),
                path: current.clone(),
            });
        }
    } else if let Some(share_name) = &resolved.share_name {
        let mut current = format!("/shared/{share_name}");
        out.push(BreadcrumbDto {
            name: share_name.clone(),
            path: current.clone(),
        });
        for segment in resolved.logical.segments().iter().skip(2) {
            current.push('/');
            current.push_str(segment);
            out.push(BreadcrumbDto {
                name: segment.clone(),
                path: current.clone(),
            });
        }
    }
    out
}

/// File Station's order, page by page: folders first whatever the order, then
/// by the key; ties by name.
pub(crate) fn sort_entries(items: &mut [EntryDto], sort: &str, order: &str) {
    sort_by_place(items, sort, order, |entry| {
        let facts = Facts {
            is_dir: entry.kind == "dir",
            size: entry.size,
            modified_at: entry.modified_at,
        };
        (entry.name.as_str(), facts)
    });
}

/// The same for whatever has a name and [`Facts`]. Where an entry goes is
/// worked out once for each, not again at every comparison: a folder of 5000
/// files takes 60,000 of them.
fn sort_by_place<T>(items: &mut [T], sort: &str, order: &str, look: impl Fn(&T) -> (&str, Facts)) {
    let descending = order.eq_ignore_ascii_case("desc");
    let sort = sort.to_ascii_lowercase();
    items.sort_by_cached_key(|item| {
        let (name, facts) = look(item);
        let (value, by_name) = match sort.as_str() {
            "size" if !facts.is_dir => (facts.size, false),
            "modified" | "modifiedat" | "mtime" | "date" => (facts.modified_at, false),
            "size" | "kind" => (0, false),
            _ => (0, true),
        };
        Place {
            is_file: !facts.is_dir,
            value,
            name: NameKey::new(name),
            values_down: descending,
            names_down: descending && by_name,
        }
    });
}

/// Where an entry goes in its folder.
#[derive(PartialEq, Eq)]
struct Place {
    is_file: bool,
    value: i64,
    name: NameKey,
    values_down: bool,
    names_down: bool,
}

impl Ord for Place {
    fn cmp(&self, other: &Self) -> Ordering {
        let directed = |cmp: Ordering, down: bool| if down { cmp.reverse() } else { cmp };
        (self.is_file.cmp(&other.is_file))
            .then_with(|| directed(self.value.cmp(&other.value), self.values_down))
            .then_with(|| directed(self.name.cmp(&other.name), self.names_down))
    }
}

impl PartialOrd for Place {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// A name the way people order them: no difference between capital and small
/// letters, and numbers by their value ("file 2" before "file 10").
#[derive(PartialEq, Eq)]
struct NameKey {
    low: String,
    /// The name itself, when it has capitals.
    exact: Option<String>,
}

impl NameKey {
    fn new(name: &str) -> Self {
        let low = name.to_lowercase();
        let exact = (low != name).then(|| name.to_string());
        Self { low, exact }
    }

    fn exact(&self) -> &str {
        self.exact.as_deref().unwrap_or(&self.low)
    }
}

impl Ord for NameKey {
    fn cmp(&self, other: &Self) -> Ordering {
        let from = same_start(&self.low, &other.low);
        let (mut rest_a, mut rest_b) = (&self.low[from..], &other.low[from..]);
        loop {
            let (digits_a, after_a) = split_digits(rest_a);
            let (digits_b, after_b) = split_digits(rest_b);
            if !digits_a.is_empty() && !digits_b.is_empty() {
                let (value_a, value_b) = (
                    digits_a.trim_start_matches('0'),
                    digits_b.trim_start_matches('0'),
                );
                let cmp = value_a
                    .len()
                    .cmp(&value_b.len())
                    .then_with(|| value_a.cmp(value_b));
                if cmp != Ordering::Equal {
                    return cmp;
                }
                (rest_a, rest_b) = (after_a, after_b);
                continue;
            }
            let (mut chars_a, mut chars_b) = (rest_a.chars(), rest_b.chars());
            match (chars_a.next(), chars_b.next()) {
                // The same but for capitals or zeros in front: one fixed
                // order, or a name could be on two pages, or on none.
                (None, None) => return self.exact().cmp(other.exact()),
                (left, right) if left == right => {
                    (rest_a, rest_b) = (chars_a.as_str(), chars_b.as_str());
                }
                (left, right) => return left.cmp(&right),
            }
        }
    }
}

impl PartialOrd for NameKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// How far two names are the same, up to the start of a number that both are
/// in the middle of ("photo-10" and "photo-12": up to the 1) and never inside
/// a letter.
fn same_start(a: &str, b: &str) -> usize {
    let same = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
    let number = a.as_bytes()[..same]
        .iter()
        .rev()
        .take_while(|byte| byte.is_ascii_digit())
        .count();
    (0..=same - number)
        .rev()
        .find(|at| a.is_char_boundary(*at) && b.is_char_boundary(*at))
        .unwrap_or(0)
}

fn split_digits(text: &str) -> (&str, &str) {
    let end = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    text.split_at(end)
}

pub(crate) fn paginate<T>(mut items: Vec<T>, page: i64, per_page: i64) -> (Vec<T>, i64, i64, i64) {
    let page = page.max(1);
    let per_page = per_page.clamp(1, MAX_PAGE_SIZE);
    let total = items.len() as i64;
    let start = ((page - 1).saturating_mul(per_page)) as usize;
    let page_items: Vec<T> = if start >= items.len() {
        Vec::new()
    } else {
        items.drain(start..).take(per_page as usize).collect()
    };
    (page_items, page, per_page, total)
}

// ---------------------------------------------------------------------------
// Listing / stat
// ---------------------------------------------------------------------------

/// What File Station shows of a folder, read in one go: a trip to the thread
/// that reads and back for each file took far longer than the reading.
fn read_folder(folder: &Path) -> std::io::Result<Vec<(String, Facts)>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        // Names that are not UTF-8 are not addressable over the API.
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if safe_path::validate_new_name(&name).is_err() {
            continue;
        }
        // One that is gone meanwhile was renamed or removed by somebody.
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !(file_type.is_file() || file_type.is_dir()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        found.push((name, Facts::of(&meta)));
    }
    Ok(found)
}

#[allow(clippy::too_many_arguments)]
pub async fn list(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
    q: Option<&str>,
    sort: &str,
    order: &str,
    page: i64,
    per_page: i64,
) -> AppResult<ListingDto> {
    let resolved = storage.resolve(pool, user, path, Access::Read).await?;
    if !resolved.physical.is_dir() {
        return Err(AppError::bad_request("path is not a directory"));
    }
    storage.look(vec![resolved.physical.clone()]).await;
    let folder = resolved.physical.clone();
    let needle = q
        .map(str::trim)
        .filter(|query| !query.is_empty())
        .map(str::to_lowercase);
    let (sort, order) = (sort.to_string(), order.to_string());
    let (found, page, per_page, total) = tokio::task::spawn_blocking(move || {
        let mut found = read_folder(&folder)?;
        if let Some(needle) = needle {
            found.retain(|(name, _)| name.to_lowercase().contains(&needle));
        }
        sort_by_place(&mut found, &sort, &order, |(name, facts)| (name, *facts));
        Ok::<_, std::io::Error>(paginate(found, page, per_page))
    })
    .await
    .map_err(AppError::from)??;
    // Only what goes out is described.
    let writable = resolved.perm.allows_write();
    let items = found
        .iter()
        .map(|(name, facts)| {
            let logical = resolved.logical.child(name)?;
            Ok(EntryDto::from_facts(&logical, name, *facts, writable))
        })
        .collect::<AppResult<Vec<_>>>()?;
    let quota = quota::info(pool, user.id).await?;
    Ok(ListingDto {
        path: resolved.logical.as_string(),
        breadcrumbs: breadcrumbs_for(&resolved),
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

pub async fn stat(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
) -> AppResult<EntryDto> {
    let resolved = storage.resolve(pool, user, path, Access::Read).await?;
    storage.look(vec![folder_of(&resolved)]).await;
    entry_for_resolved(&resolved).await
}

/// The folder in which a change to this file or folder shows.
fn folder_of(resolved: &ResolvedPath) -> PathBuf {
    match resolved.physical.parent() {
        Some(folder) if resolved.physical != resolved.root_physical => folder.to_path_buf(),
        _ => resolved.physical.clone(),
    }
}

/// Build an entry DTO for an already resolved path.
pub async fn entry_for_resolved(resolved: &ResolvedPath) -> AppResult<EntryDto> {
    let meta = tokio::fs::symlink_metadata(&resolved.physical).await?;
    let name = if resolved.logical.is_root() {
        "Home".to_string()
    } else if resolved.kind == crate::storage::RootKind::Share
        && resolved.logical.segments().len() == 2
    {
        resolved
            .share_name
            .clone()
            .unwrap_or_else(|| resolved.name().to_string())
    } else {
        resolved.name().to_string()
    };
    Ok(EntryDto::new(
        &resolved.logical,
        &name,
        &meta,
        resolved.perm.allows_write(),
    ))
}

/// Build an entry DTO for a logical path known to be inside `physical`.
pub async fn entry_for_path(
    logical: &LogicalPath,
    physical: &Path,
    writable: bool,
) -> AppResult<EntryDto> {
    let meta = tokio::fs::symlink_metadata(physical).await?;
    let name = if logical.is_root() {
        "Home".to_string()
    } else {
        logical.name().unwrap_or("").to_string()
    };
    Ok(EntryDto::new(logical, &name, &meta, writable))
}

// ---------------------------------------------------------------------------
// Mutations (single-object, synchronous)
// ---------------------------------------------------------------------------

pub async fn mkdir(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
) -> AppResult<EntryDto> {
    let logical = LogicalPath::parse(path)?;
    if logical.is_root() {
        return Err(AppError::bad_request("cannot create the storage root"));
    }
    let parent_logical = logical
        .parent()
        .ok_or_else(|| AppError::bad_request("invalid path"))?;
    let parent = storage
        .resolve_logical(pool, user, &parent_logical, Access::Write)
        .await?;
    if !parent.physical.is_dir() {
        return Err(AppError::bad_request("parent is not a directory"));
    }
    let name = logical
        .name()
        .ok_or_else(|| AppError::bad_request("invalid path"))?;
    let (target_logical, physical, exists) = storage.child_target(&parent, name)?;
    if exists {
        return Err(AppError::conflict(
            "a file or folder with that name already exists",
        ));
    }
    tokio::fs::create_dir(&physical).await?;
    entry_for_path(&target_logical, &physical, true).await
}

pub async fn rename(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
    new_name: &str,
) -> AppResult<EntryDto> {
    let resolved = storage.resolve(pool, user, path, Access::Write).await?;
    if resolved.is_storage_root() {
        return Err(AppError::bad_request("cannot rename a storage root"));
    }
    let new_name = new_name.trim();
    safe_path::validate_new_name(new_name)?;
    if new_name == resolved.name() {
        return entry_for_resolved(&resolved).await;
    }
    let parent_logical = resolved
        .logical
        .parent()
        .ok_or_else(|| AppError::bad_request("invalid path"))?;
    let parent = storage
        .resolve_logical(pool, user, &parent_logical, Access::Write)
        .await?;
    let (target_logical, target, exists) = storage.child_target(&parent, new_name)?;
    if exists {
        return Err(AppError::conflict(
            "a file or folder with that name already exists",
        ));
    }
    tokio::fs::rename(&resolved.physical, &target).await?;
    let (from, to) = (resolved.logical.as_string(), target_logical.as_string());
    marks::follow(pool, user.id, &from, &to).await;
    entry_for_path(&target_logical, &target, true).await
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

fn relative_components(path: &Path) -> Option<Vec<String>> {
    let mut out = Vec::new();
    for component in path.components() {
        match component {
            std::path::Component::Normal(part) => out.push(part.to_str()?.to_string()),
            _ => return None,
        }
    }
    Some(out)
}

fn kind_matches(filter: &str, is_dir: bool, name: &str) -> bool {
    match filter {
        "file" | "files" => !is_dir,
        "dir" | "dirs" | "folder" | "folders" => is_dir,
        other => !is_dir && classify_file(name) == other,
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn search(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
    query: &str,
    kind: Option<&str>,
    page: i64,
    per_page: i64,
) -> AppResult<SearchDto> {
    let query = query.trim();
    if query.is_empty() {
        return Err(AppError::bad_request("search query is required"));
    }
    if query.chars().count() > 128 {
        return Err(AppError::bad_request("search query is too long"));
    }
    let base = storage.resolve(pool, user, path, Access::Read).await?;
    if !base.physical.is_dir() {
        return Err(AppError::bad_request("search path is not a directory"));
    }
    let needle = query.to_lowercase();
    let kind = kind.map(|k| k.trim().to_ascii_lowercase());
    let base_physical = base.physical.clone();
    let base_logical = base.logical.clone();
    let writable = base.perm.allows_write();
    let (hits, truncated, scanned) =
        tokio::task::spawn_blocking(move || -> (Vec<EntryDto>, bool, usize) {
            let mut hits: Vec<EntryDto> = Vec::new();
            let mut scanned = 0usize;
            let walker = walkdir::WalkDir::new(&base_physical)
                .max_depth(MAX_SEARCH_DEPTH)
                .follow_links(false)
                .into_iter()
                .filter_entry(|entry| !entry.file_type().is_symlink());
            for entry in walker {
                let Ok(entry) = entry else { continue };
                if entry.depth() == 0 {
                    continue;
                }
                scanned += 1;
                if scanned > MAX_TREE_ENTRIES {
                    break;
                }
                let file_type = entry.file_type();
                if file_type.is_symlink() || !(file_type.is_file() || file_type.is_dir()) {
                    continue;
                }
                let Some(name) = entry.file_name().to_str() else {
                    continue;
                };
                if name.starts_with(TEMP_PREFIX) {
                    continue;
                }
                if !name.to_lowercase().contains(&needle) {
                    continue;
                }
                if let Some(filter) = &kind {
                    if !kind_matches(filter, file_type.is_dir(), name) {
                        continue;
                    }
                }
                let Ok(relative) = entry.path().strip_prefix(&base_physical) else {
                    continue;
                };
                let Some(components) = relative_components(relative) else {
                    continue;
                };
                let Ok(logical) = base_logical.with_segments(&components) else {
                    continue;
                };
                let Ok(meta) = entry.metadata() else { continue };
                hits.push(EntryDto::new(&logical, name, &meta, writable));
                if hits.len() > MAX_SEARCH_RESULTS {
                    break;
                }
            }
            let truncated = hits.len() > MAX_SEARCH_RESULTS;
            hits.truncate(MAX_SEARCH_RESULTS);
            (hits, truncated, scanned)
        })
        .await
        .map_err(AppError::from)?;

    let mut hits = hits;
    sort_entries(&mut hits, "name", "asc");
    let (items, page, per_page, total) = paginate(hits, page, per_page);
    // What was found stays right while it is shown.
    let folders: BTreeSet<PathBuf> = items
        .iter()
        .filter_map(|hit| {
            let folder = LogicalPath::parse(&hit.path).ok()?.parent()?;
            safe_path::physical_path(&base.root_physical, folder.relative_segments()).ok()
        })
        .collect();
    storage.look(folders.into_iter().collect()).await;
    Ok(SearchDto {
        items,
        page,
        per_page,
        total,
        truncated,
        scanned,
    })
}

// ---------------------------------------------------------------------------
// Usage statistics
// ---------------------------------------------------------------------------

/// What an account uses: its quota's books, the recycle bin, and the files by
/// type, which are counted now and then ([`counted`](super::counted)).
pub async fn usage(pool: &SqlitePool, storage: &Storage, user: &AuthUser) -> AppResult<UsageDto> {
    let home = storage.resolve(pool, user, "/", Access::Read).await?;
    let physical = home.physical.clone();
    let quota = quota::info(pool, user.id).await?;
    let count = move || -> ByType {
        let mut by_type = ByType::new();
        let mut counted = 0usize;
        for entry in walkdir::WalkDir::new(&physical)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| !entry.file_type().is_symlink())
        {
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str() else {
                continue;
            };
            if name.starts_with(TEMP_PREFIX) {
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            let category = classify_file(name);
            let bucket = by_type.entry(category).or_insert(0);
            *bucket = bucket.saturating_add(i64::try_from(size).unwrap_or(i64::MAX));
            counted += 1;
            if counted >= MAX_TREE_ENTRIES {
                break;
            }
        }
        by_type
    };
    let by_type = storage
        .by_type_of(user.id)
        .get(quota.used_bytes, count)
        .await?;
    let trash_bytes = crate::storage::trash::total_bytes(pool, user.id).await?;
    Ok(UsageDto {
        quota_bytes: quota.quota_bytes,
        used_bytes: quota.used_bytes,
        trash_bytes,
        by_type,
    })
}

// ---------------------------------------------------------------------------
// Text preview
// ---------------------------------------------------------------------------

/// Read at most `max_bytes` of a text file. Returns `(content, truncated, encoding)`.
pub async fn text_preview(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
    max_bytes: Option<u64>,
) -> AppResult<TextPreviewDto> {
    let resolved = require_file(pool, storage, user, path, Access::Read).await?;
    storage.look(vec![folder_of(&resolved)]).await;
    let meta = tokio::fs::symlink_metadata(&resolved.physical).await?;
    let limit = max_bytes
        .unwrap_or(DEFAULT_TEXT_PREVIEW_BYTES)
        .clamp(1, MAX_TEXT_PREVIEW_BYTES);
    let to_read = meta.len().min(limit);
    let file = safe_path::open_read_no_follow_async(&resolved.physical).await?;
    let opened_meta = file.metadata().await?;
    safe_path::verify_same_inode(&opened_meta, &meta)?;
    let mut buffer = Vec::with_capacity(to_read.min(1024 * 1024) as usize);
    file.take(to_read).read_to_end(&mut buffer).await?;
    let truncated = meta.len() > to_read;
    if buffer.contains(&0) {
        return Ok(TextPreviewDto {
            content: String::new(),
            truncated: true,
            encoding: "binary".to_string(),
        });
    }
    Ok(TextPreviewDto {
        content: String::from_utf8_lossy(&buffer).into_owned(),
        truncated,
        encoding: "utf-8".to_string(),
    })
}

/// Resolve a path and require it to be a regular file.
pub async fn require_file(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
    access: Access,
) -> AppResult<ResolvedPath> {
    let resolved = storage.resolve(pool, user, path, access).await?;
    let meta = tokio::fs::symlink_metadata(&resolved.physical).await?;
    if meta.is_dir() {
        return Err(AppError::bad_request("path is a directory"));
    }
    if !meta.is_file() {
        return Err(AppError::bad_request("path is not a regular file"));
    }
    Ok(resolved)
}

// ---------------------------------------------------------------------------
// Streaming upload (single request)
// ---------------------------------------------------------------------------

/// Everything needed to stream one upload into a temporary file and commit it
/// atomically once the whole body has been received.
#[derive(Debug)]
pub struct UploadPlan {
    /// Temporary file opened for writing (`create_new`), in the target dir.
    pub file: tokio::fs::File,
    pub temp_path: PathBuf,
    pub target_path: PathBuf,
    pub logical: LogicalPath,
    pub in_home: bool,
    /// Bytes reserved in `storage_usage` (home uploads only).
    pub reserved: i64,
    /// Size of the file being replaced, if any.
    pub old_size: i64,
    pub expected: u64,
    /// A file of that name gives way; otherwise the upload is refused, also
    /// when it came while the bytes were sent.
    pub overwrite: bool,
    /// The file being replaced has to be the one of this time
    /// (`modifiedAt`), else the upload is refused; none: any.
    pub was: Option<i64>,
}

/// The files that uploads put in place right now.
static REPLACING: LazyLock<StdMutex<HashMap<PathBuf, Weak<tokio::sync::Mutex<()>>>>> =
    LazyLock::new(Default::default);

/// The turn to put a file at `target`: nothing comes between the look at what
/// is there and the new one in its place (see `UploadPlan::was`).
pub async fn replacing(target: &Path) -> tokio::sync::OwnedMutexGuard<()> {
    let turn = {
        let mut all = REPLACING.lock().unwrap_or_else(PoisonError::into_inner);
        all.retain(|_, turn| turn.strong_count() > 0);
        all.get(target).and_then(Weak::upgrade).unwrap_or_else(|| {
            let turn = Arc::new(tokio::sync::Mutex::new(()));
            all.insert(target.to_path_buf(), Arc::downgrade(&turn));
            turn
        })
    };
    turn.lock_owned().await
}

/// Refuse when there is a file at `target` and none may be replaced.
pub async fn free_or(overwrite: bool, target: &Path) -> AppResult<()> {
    if !overwrite && tokio::fs::symlink_metadata(target).await.is_ok() {
        return Err(AppError::conflict("a file with that name already exists"));
    }
    Ok(())
}

/// Refuse when `target` is no longer the file of the time `was`. One that is
/// gone may be written again.
pub async fn unchanged_since(target: &Path, was: i64) -> AppResult<()> {
    match tokio::fs::symlink_metadata(target).await {
        Ok(meta) if modified_ms(&meta) == was => Ok(()),
        Ok(_) => Err(AppError::Changed),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Put an uploaded file in its place, with `was` only in the one of the file
/// of that time. Its time is returned: somebody else may be next.
async fn put_in_place(
    temp: &Path,
    target: &Path,
    overwrite: bool,
    was: Option<i64>,
) -> AppResult<i64> {
    let modified = modified_ms(&tokio::fs::metadata(temp).await?);
    let _turn = replacing(target).await;
    free_or(overwrite, target).await?;
    if let Some(was) = was {
        unchanged_since(target, was).await?;
    }
    tokio::fs::rename(temp, target).await?;
    Ok(modified)
}

/// Validate an upload target and reserve the quota needed for it.
pub async fn plan_upload(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    dir: &str,
    name: &str,
    overwrite: bool,
    content_length: u64,
) -> AppResult<UploadPlan> {
    safe_path::validate_new_name(name)?;
    let parent = storage.resolve(pool, user, dir, Access::Write).await?;
    if !parent.physical.is_dir() {
        return Err(AppError::bad_request(
            "upload destination is not a directory",
        ));
    }
    let (logical, target, exists) = storage.child_target(&parent, name)?;
    let mut old_size = 0i64;
    if exists {
        let meta = tokio::fs::symlink_metadata(&target).await?;
        if meta.is_dir() {
            return Err(AppError::conflict("a folder with that name already exists"));
        }
        if !overwrite {
            return Err(AppError::conflict("a file with that name already exists"));
        }
        old_size = i64::try_from(meta.len()).unwrap_or(i64::MAX);
    }
    let length = i64::try_from(content_length).unwrap_or(i64::MAX);
    let reserved = if parent.in_home {
        length.saturating_sub(old_size).max(0)
    } else {
        0
    };
    if reserved > 0 && !quota::reserve(pool, user.id, reserved).await? {
        return Err(AppError::PayloadTooLarge("storage quota exceeded"));
    }
    let temp_path = parent
        .physical
        .join(format!("{TEMP_PREFIX}{}", Uuid::new_v4()));
    let file = match tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_path)
        .await
    {
        Ok(file) => file,
        Err(error) => {
            if reserved > 0 {
                let _ = quota::rollback(pool, user.id, reserved).await;
            }
            return Err(error.into());
        }
    };
    Ok(UploadPlan {
        file,
        temp_path,
        target_path: target,
        logical,
        in_home: parent.in_home,
        reserved,
        old_size,
        expected: content_length,
        overwrite,
        was: None,
    })
}

/// Finalise an upload: flush, atomically move the temporary file into place and
/// commit the quota reservation.
pub async fn commit_upload(
    pool: &SqlitePool,
    storage: &Storage,
    user: &AuthUser,
    plan: UploadPlan,
    written: u64,
) -> AppResult<EntryDto> {
    let UploadPlan {
        mut file,
        temp_path,
        target_path,
        logical,
        in_home,
        reserved,
        old_size,
        expected,
        overwrite,
        was,
    } = plan;
    if written != expected {
        let _ = tokio::fs::remove_file(&temp_path).await;
        if reserved > 0 {
            let _ = quota::rollback(pool, user.id, reserved).await;
        }
        return Err(AppError::bad_request("upload was incomplete"));
    }
    if let Err(error) = file.flush().await {
        let _ = tokio::fs::remove_file(&temp_path).await;
        if reserved > 0 {
            let _ = quota::rollback(pool, user.id, reserved).await;
        }
        return Err(error.into());
    }
    drop(file);
    let modified_at = match put_in_place(&temp_path, &target_path, overwrite, was).await {
        Ok(modified_at) => modified_at,
        Err(error) => {
            let _ = tokio::fs::remove_file(&temp_path).await;
            if reserved > 0 {
                let _ = quota::rollback(pool, user.id, reserved).await;
            }
            return Err(error);
        }
    };
    if in_home {
        let used_delta = written as i64 - old_size;
        quota::commit(pool, user.id, reserved, used_delta).await?;
    }
    let writable = true;
    let _ = storage;
    let entry = entry_for_path(&logical, &target_path, writable).await?;
    Ok(EntryDto {
        modified_at,
        ..entry
    })
}

/// Abort an upload, removing the temporary file and releasing the reservation.
pub async fn abort_upload(pool: &SqlitePool, user: &AuthUser, plan: UploadPlan) {
    drop(plan.file);
    let _ = tokio::fs::remove_file(&plan.temp_path).await;
    if plan.in_home && plan.reserved > 0 {
        let _ = quota::rollback(pool, user.id, plan.reserved).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::Role, config::Config, db, storage::DEFAULT_PAGE_SIZE};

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
        let storage = Storage::new(&test_cfg(dir.path())).unwrap();
        let pool = db::connect(&dir.path().join("ops.db"), 4).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, quota_bytes, created_at, updated_at)
             VALUES (1, 'alice', 'x', 'user', 1000000, 1, 1)",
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

    async fn upload_bytes(ctx: &Ctx, dir: &str, name: &str, data: &[u8]) -> EntryDto {
        let plan = plan_upload(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            dir,
            name,
            false,
            data.len() as u64,
        )
        .await
        .unwrap();
        let mut file = plan.file;
        file.write_all(data).await.unwrap();
        commit_upload(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            UploadPlan { file, ..plan },
            data.len() as u64,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn upload_list_download_roundtrip() {
        let ctx = setup().await;
        let entry = upload_bytes(&ctx, "/", "hello.txt", b"hello world").await;
        assert_eq!(entry.name, "hello.txt");
        assert_eq!(entry.path, "/hello.txt");
        assert_eq!(entry.kind, "file");
        assert_eq!(entry.size, 11);
        assert_eq!(entry.mime, "text/plain");

        let listing = list(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            None,
            "name",
            "asc",
            1,
            DEFAULT_PAGE_SIZE,
        )
        .await
        .unwrap();
        assert_eq!(listing.total, 1);
        assert_eq!(listing.breadcrumbs.len(), 1);
        assert_eq!(listing.breadcrumbs[0].name, "Home");
        assert_eq!(listing.breadcrumbs[0].path, "/");

        let file = require_file(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/hello.txt",
            Access::Read,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read(&file.physical).unwrap(),
            b"hello world".to_vec()
        );
        assert_eq!(quota::info(&ctx.pool, 1).await.unwrap().used_bytes, 11);
    }

    #[test]
    fn names_sort_like_people_order_them() {
        let mut names = vec![
            "file 10.txt",
            "File 9.txt",
            "file 1.txt",
            "a.txt",
            "B.txt",
            "file 010.txt",
            "file.txt",
            "file 99999999999999999999999.txt",
            "2024-01-10",
            "2024-01-9",
        ];
        names.sort_by_cached_key(|name| NameKey::new(name));
        assert_eq!(
            names,
            vec![
                "2024-01-9",
                "2024-01-10",
                "a.txt",
                "B.txt",
                "file 1.txt",
                "File 9.txt",
                "file 010.txt",
                "file 10.txt",
                "file 99999999999999999999999.txt",
                "file.txt",
            ]
        );
        let cmp = |a: &str, b: &str| NameKey::new(a).cmp(&NameKey::new(b));
        assert_eq!(cmp("a", "a"), Ordering::Equal);
        assert_ne!(cmp("a", "A"), Ordering::Equal);
    }

    /// The order as RAST first had it: both names from their start, at every
    /// comparison. The keys must say the same.
    fn one_by_one(a: &str, b: &str) -> Ordering {
        let (low_a, low_b) = (a.to_lowercase(), b.to_lowercase());
        let (mut rest_a, mut rest_b) = (low_a.as_str(), low_b.as_str());
        loop {
            let (digits_a, after_a) = split_digits(rest_a);
            let (digits_b, after_b) = split_digits(rest_b);
            if !digits_a.is_empty() && !digits_b.is_empty() {
                let (value_a, value_b) = (
                    digits_a.trim_start_matches('0'),
                    digits_b.trim_start_matches('0'),
                );
                let cmp = value_a
                    .len()
                    .cmp(&value_b.len())
                    .then_with(|| value_a.cmp(value_b));
                if cmp != Ordering::Equal {
                    return cmp;
                }
                (rest_a, rest_b) = (after_a, after_b);
                continue;
            }
            let (mut chars_a, mut chars_b) = (rest_a.chars(), rest_b.chars());
            match (chars_a.next(), chars_b.next()) {
                // The same but for capitals or zeros in front: one fixed order,
                // or a name could be on two pages, or on none.
                (None, None) => return a.cmp(b),
                (left, right) if left == right => {
                    (rest_a, rest_b) = (chars_a.as_str(), chars_b.as_str());
                }
                (left, right) => return left.cmp(&right),
            }
        }
    }

    #[test]
    fn keys_order_names_as_comparing_them_one_by_one_did() {
        use rand::Rng;
        let letters = [
            "a", "A", "b", "0", "0", "1", "9", "10", "é", "É", "İ", "ß", "-", " ",
        ];
        let mut random = rand::rng();
        let mut name = || -> String {
            let length = random.random_range(0..7);
            (0..length)
                .map(|_| letters[random.random_range(0..letters.len())])
                .collect()
        };
        for _ in 0..30_000 {
            let (a, b) = (name(), name());
            let keys = NameKey::new(&a).cmp(&NameKey::new(&b));
            assert_eq!(keys, one_by_one(&a, &b), "{a:?} and {b:?}");
        }
    }

    #[test]
    fn folders_come_first_and_ties_go_by_name() {
        let entry = |name: &'static str, is_dir, size, modified_at| {
            let facts = Facts {
                is_dir,
                size,
                modified_at,
            };
            (name, facts)
        };
        let folder = [
            entry("b.txt", false, 5, 30),
            entry("a10.txt", false, 5, 10),
            entry("a9.txt", false, 7, 20),
            entry("old", true, 0, 5),
            entry("New", true, 0, 40),
        ];
        for (sort, order, expected) in [
            ("name", "asc", "New old a9.txt a10.txt b.txt"),
            ("name", "desc", "old New b.txt a10.txt a9.txt"),
            ("size", "asc", "New old a10.txt b.txt a9.txt"),
            ("size", "desc", "New old a9.txt a10.txt b.txt"),
            ("modified", "asc", "old New a10.txt a9.txt b.txt"),
            ("modified", "desc", "New old b.txt a9.txt a10.txt"),
            ("kind", "desc", "New old a9.txt a10.txt b.txt"),
        ] {
            let mut items = folder;
            sort_by_place(&mut items, sort, order, |(name, facts)| (name, *facts));
            let names: Vec<&str> = items.iter().map(|(name, _)| *name).collect();
            assert_eq!(names.join(" "), expected, "{sort} {order}");
        }
    }

    #[tokio::test]
    async fn folders_are_on_the_first_page_whatever_their_names() {
        let ctx = setup().await;
        for (name, size) in [("a 1.txt", 3), ("a 10.txt", 1), ("a 2.txt", 2)] {
            upload_bytes(&ctx, "/", name, &vec![b'x'; size]).await;
        }
        for name in ["/zz", "/yy"] {
            mkdir(&ctx.pool, &ctx.storage, &ctx.user, name)
                .await
                .unwrap();
        }
        let names = async |sort: &str, order: &str, page: i64| -> Vec<String> {
            list(
                &ctx.pool,
                &ctx.storage,
                &ctx.user,
                "/",
                None,
                sort,
                order,
                page,
                3,
            )
            .await
            .unwrap()
            .items
            .into_iter()
            .map(|entry| entry.name)
            .collect()
        };
        assert_eq!(names("name", "asc", 1).await, ["yy", "zz", "a 1.txt"]);
        assert_eq!(names("name", "asc", 2).await, ["a 2.txt", "a 10.txt"]);
        assert_eq!(names("name", "desc", 1).await, ["zz", "yy", "a 10.txt"]);
        assert_eq!(names("size", "desc", 1).await, ["yy", "zz", "a 1.txt"]);
        assert_eq!(names("size", "asc", 2).await, ["a 2.txt", "a 1.txt"]);
    }

    #[tokio::test]
    async fn listing_paginates_sorts_and_filters() {
        let ctx = setup().await;
        for (name, data) in [
            ("c.txt", b"c".as_slice()),
            ("a.txt", b"aa".as_slice()),
            ("b.bin", b"bbb".as_slice()),
            ("d.txt", b"dddd".as_slice()),
            ("e.txt", b"eeeee".as_slice()),
        ] {
            upload_bytes(&ctx, "/", name, data).await;
        }
        let page1 = list(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            None,
            "name",
            "asc",
            1,
            2,
        )
        .await
        .unwrap();
        assert_eq!(page1.total, 5);
        assert_eq!(page1.items.len(), 2);
        assert_eq!(page1.items[0].name, "a.txt");
        assert_eq!(page1.items[1].name, "b.bin");
        let page2 = list(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            None,
            "name",
            "asc",
            2,
            2,
        )
        .await
        .unwrap();
        assert_eq!(page2.items[0].name, "c.txt");
        let page3 = list(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            None,
            "name",
            "asc",
            3,
            2,
        )
        .await
        .unwrap();
        assert_eq!(page3.items.len(), 1);
        assert_eq!(page3.items[0].name, "e.txt");

        // Sorting by size (descending) and name filtering.
        let by_size = list(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            None,
            "size",
            "desc",
            1,
            10,
        )
        .await
        .unwrap();
        assert_eq!(by_size.items[0].name, "e.txt");
        let filtered = list(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            Some("B."),
            "name",
            "asc",
            1,
            10,
        )
        .await
        .unwrap();
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.items[0].name, "b.bin");
    }

    #[tokio::test]
    async fn mkdir_and_rename() {
        let ctx = setup().await;
        let dir = mkdir(&ctx.pool, &ctx.storage, &ctx.user, "/docs")
            .await
            .unwrap();
        assert_eq!(dir.kind, "dir");
        let nested = mkdir(&ctx.pool, &ctx.storage, &ctx.user, "/docs/sub")
            .await
            .unwrap();
        assert_eq!(nested.path, "/docs/sub");
        let err = mkdir(&ctx.pool, &ctx.storage, &ctx.user, "/docs")
            .await
            .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::CONFLICT);

        upload_bytes(&ctx, "/docs", "a.txt", b"abc").await;
        let renamed = rename(&ctx.pool, &ctx.storage, &ctx.user, "/docs/a.txt", "b.txt")
            .await
            .unwrap();
        assert_eq!(renamed.path, "/docs/b.txt");
        assert!(!ctx.storage.home_dir("alice").join("docs/a.txt").exists());
        // Collision with existing entry is rejected.
        upload_bytes(&ctx, "/docs", "c.txt", b"c").await;
        let err = rename(&ctx.pool, &ctx.storage, &ctx.user, "/docs/b.txt", "c.txt")
            .await
            .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn search_is_bounded_and_respects_filters() {
        let ctx = setup().await;
        mkdir(&ctx.pool, &ctx.storage, &ctx.user, "/a")
            .await
            .unwrap();
        mkdir(&ctx.pool, &ctx.storage, &ctx.user, "/a/b")
            .await
            .unwrap();
        upload_bytes(&ctx, "/a", "report.pdf", b"pdf").await;
        upload_bytes(&ctx, "/a/b", "report.txt", b"txt").await;
        upload_bytes(&ctx, "/", "photo.png", b"png").await;
        let found = search(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            "report",
            None,
            1,
            10,
        )
        .await
        .unwrap();
        assert_eq!(found.total, 2);
        assert!(found.items.iter().all(|item| item.name.contains("report")));
        // Both files classify as documents.
        let documents = search(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            "report",
            Some("documents"),
            1,
            10,
        )
        .await
        .unwrap();
        assert_eq!(documents.total, 2);
        assert!(documents
            .items
            .iter()
            .all(|item| item.kind == "file" && item.name.starts_with("report")));
        // Filtering by kind narrows the result set.
        let files = search(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            "photo",
            Some("file"),
            1,
            10,
        )
        .await
        .unwrap();
        assert_eq!(files.total, 1);
        assert_eq!(files.items[0].name, "photo.png");
        let dirs = search(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            "b",
            Some("dir"),
            1,
            10,
        )
        .await
        .unwrap();
        assert!(dirs.items.iter().all(|item| item.kind == "dir"));
        let empty = search(&ctx.pool, &ctx.storage, &ctx.user, "/", "  ", None, 1, 10).await;
        assert!(empty.is_err());
    }

    #[tokio::test]
    async fn usage_counts_by_type_and_trash() {
        let ctx = setup().await;
        upload_bytes(&ctx, "/", "a.png", &[0u8; 10]).await;
        upload_bytes(&ctx, "/", "b.mp4", &[0u8; 20]).await;
        upload_bytes(&ctx, "/", "c.bin", &[0u8; 5]).await;
        let usage = usage(&ctx.pool, &ctx.storage, &ctx.user).await.unwrap();
        assert_eq!(usage.used_bytes, 35);
        assert_eq!(usage.trash_bytes, 0);
        assert_eq!(usage.by_type.get("images"), Some(&10));
        assert_eq!(usage.by_type.get("videos"), Some(&20));
        assert_eq!(usage.by_type.get("other"), Some(&5));
    }

    #[tokio::test]
    async fn text_preview_is_capped_and_detects_binary() {
        let ctx = setup().await;
        upload_bytes(&ctx, "/", "note.txt", b"hello").await;
        let preview = text_preview(&ctx.pool, &ctx.storage, &ctx.user, "/note.txt", Some(3))
            .await
            .unwrap();
        assert_eq!(preview.content, "hel");
        assert!(preview.truncated);
        assert_eq!(preview.encoding, "utf-8");

        upload_bytes(&ctx, "/", "blob.bin", &[0u8, 1, 2, 3]).await;
        let preview = text_preview(&ctx.pool, &ctx.storage, &ctx.user, "/blob.bin", None)
            .await
            .unwrap();
        assert_eq!(preview.encoding, "binary");
        assert!(preview.content.is_empty());
    }

    #[tokio::test]
    async fn upload_conflicts_and_quota() {
        let ctx = setup().await;
        upload_bytes(&ctx, "/", "a.txt", b"one").await;
        let err = plan_upload(&ctx.pool, &ctx.storage, &ctx.user, "/", "a.txt", false, 3)
            .await
            .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::CONFLICT);

        // Overwrite reuses quota: replacing 3 bytes with 4 only adds 1.
        let plan = plan_upload(&ctx.pool, &ctx.storage, &ctx.user, "/", "a.txt", true, 4)
            .await
            .unwrap();
        let mut file = plan.file;
        file.write_all(b"four").await.unwrap();
        commit_upload(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            UploadPlan { file, ..plan },
            4,
        )
        .await
        .unwrap();
        assert_eq!(quota::info(&ctx.pool, 1).await.unwrap().used_bytes, 4);

        // Exceeding the quota is rejected before writing.
        let err = plan_upload(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            "huge.bin",
            false,
            10_000_000,
        )
        .await
        .unwrap_err();
        assert_eq!(err.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
    }

    #[tokio::test]
    async fn a_new_file_takes_the_place_of_none_that_came_meanwhile() {
        let ctx = setup().await;
        let save = |words: &'static [u8]| {
            let ctx = &ctx;
            async move {
                let size = words.len() as u64;
                let mut plan = plan_upload(
                    &ctx.pool,
                    &ctx.storage,
                    &ctx.user,
                    "/",
                    "a (2).txt",
                    false,
                    size,
                )
                .await
                .unwrap();
                plan.file.write_all(words).await.unwrap();
                plan
            }
        };
        // Neither is there when both begin.
        let (one, two) = (save(b"the first").await, save(b"the second").await);
        commit_upload(&ctx.pool, &ctx.storage, &ctx.user, one, 9)
            .await
            .unwrap();
        let refused = commit_upload(&ctx.pool, &ctx.storage, &ctx.user, two, 10)
            .await
            .unwrap_err();
        assert_eq!(refused.code(), "conflict");
        let home = ctx.storage.home_dir("alice");
        assert_eq!(std::fs::read(home.join("a (2).txt")).unwrap(), b"the first");
        assert_eq!(std::fs::read_dir(&home).unwrap().count(), 1);
        let turns = REPLACING.lock().unwrap();
        let turn = turns.get(&home.join("a (2).txt"));
        assert!(turn.is_none_or(|turn| turn.strong_count() == 0));
    }

    #[tokio::test]
    async fn a_save_takes_the_place_of_the_file_it_began_from_only() {
        let ctx = setup().await;
        upload_bytes(&ctx, "/", "a.txt", b"as it was").await;
        let path = ctx.storage.home_dir("alice").join("a.txt");
        // (The disk may give two writes in a row the same time.)
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        let was = modified_ms(&std::fs::metadata(&path).unwrap());
        let save = |words: &'static [u8]| {
            let ctx = &ctx;
            async move {
                let mut plan = plan_upload(
                    &ctx.pool,
                    &ctx.storage,
                    &ctx.user,
                    "/",
                    "a.txt",
                    true,
                    words.len() as u64,
                )
                .await
                .unwrap();
                plan.was = Some(was);
                plan.file.write_all(words).await.unwrap();
                let size = words.len() as u64;
                commit_upload(&ctx.pool, &ctx.storage, &ctx.user, plan, size).await
            }
        };
        // Both began from the same file, and both are ready: one is first.
        let (one, two) = tokio::join!(save(b"the first one's words"), save(b"the second's"));
        let refused = [&one, &two]
            .into_iter()
            .filter_map(|saved| saved.as_ref().err())
            .collect::<Vec<_>>();
        assert_eq!(refused.len(), 1);
        assert_eq!(refused[0].code(), "changed");
        assert_eq!(refused[0].status(), axum::http::StatusCode::CONFLICT);
        let kept = std::fs::read(&path).unwrap();
        let words: &[u8] = if one.is_ok() {
            b"the first one's words"
        } else {
            b"the second's"
        };
        assert_eq!(kept, words);
        // Nothing of the other stays: its file is gone, its quota given back.
        let left = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with(TEMP_PREFIX)
            })
            .count();
        assert_eq!(left, 0);
        let used = quota::info(&ctx.pool, 1).await.unwrap();
        assert_eq!(used.used_bytes, i64::try_from(kept.len()).unwrap());
        assert_eq!(used.reserved_bytes, 0);

        // A file that is gone is written again.
        std::fs::remove_file(&path).unwrap();
        assert!(save(b"written again").await.is_ok());
    }

    #[tokio::test]
    async fn abort_releases_reservation() {
        let ctx = setup().await;
        let plan = plan_upload(
            &ctx.pool,
            &ctx.storage,
            &ctx.user,
            "/",
            "x.bin",
            false,
            1000,
        )
        .await
        .unwrap();
        let mut file = plan.file;
        file.write_all(&[1u8; 100]).await.unwrap();
        abort_upload(&ctx.pool, &ctx.user, UploadPlan { file, ..plan }).await;
        let info = quota::info(&ctx.pool, 1).await.unwrap();
        assert_eq!(info.reserved_bytes, 0);
        assert_eq!(info.used_bytes, 0);
        assert!(!ctx.storage.home_dir("alice").join("x.bin").exists());
    }

    #[test]
    fn preview_classification_is_safe() {
        assert_eq!(preview_kind("a.png"), Some(PreviewKind::Image));
        assert_eq!(preview_kind("a.pdf"), Some(PreviewKind::Pdf));
        assert_eq!(preview_kind("a.txt"), Some(PreviewKind::Text));
        assert_eq!(preview_kind("a.html"), Some(PreviewKind::Text));
        assert_eq!(preview_kind("a.svg"), Some(PreviewKind::Image));
        assert_eq!(preview_kind("a.exe"), None);
        // HTML/JS/XML previews must be served as inert text, never as markup.
        assert!(preview_content_type("a.html", PreviewKind::Text).starts_with("text/plain"));
        assert!(preview_content_type("a.svg", PreviewKind::Image).starts_with("image/svg"));
        assert_eq!(
            preview_content_type("a.pdf", PreviewKind::Pdf),
            "application/pdf"
        );
    }
}
