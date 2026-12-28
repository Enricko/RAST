//! Bounded filesystem watcher for File Station realtime updates.
//!
//! Only folders in `<storage>/homes` and `<storage>/shared` are watched: on
//! Linux those someone looks at. File Station, the desktop and Notepad ask for a
//! folder before they show it, and that request starts the watch
//! ([`Folders::look`]). inotify can only watch one folder at a time, so watching
//! both trees whole means reading through every folder at each start: a home with
//! development caches has hundreds of thousands (minutes on a hard disk), one
//! folder RAST may not read ends it there, and the limit on watches counts for
//! every program of the account. Systems that watch a tree in one go do that.
//!
//! Raw `notify` events are debounced (~400 ms), deduplicated and rate-limited;
//! physical paths are mapped to logical File Station paths and scoped audiences
//! (home owner, or the shared folder's id — whose current readers are decided
//! per delivery by the folder evaluator) before anything is published. Host
//! paths never leave this module.
//!
//! Failures and bursts degrade to a broadcast `files.resync` (at most once per
//! two seconds) so clients refetch an authorized snapshot instead of receiving a
//! flood or a stale view.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use notify::{RecursiveMode, Watcher};
use sqlx::SqlitePool;
use tokio::sync::{mpsc, oneshot};

use crate::{
    config::Config,
    events::EventBus,
    realtime::{publish_file_changed, publish_resync, Audience},
    storage::{LogicalPath, TEMP_PREFIX},
};

/// Coalescing window for filesystem events.
pub const DEBOUNCE: Duration = Duration::from_millis(400);
/// How long username/share lookups are cached.
pub const CACHE_TTL: Duration = Duration::from_secs(30);
/// Minimum interval between two `files.resync` broadcasts.
pub const RESYNC_MIN_INTERVAL: Duration = Duration::from_secs(2);
/// Maximum published events per wall-clock second.
pub const MAX_EVENTS_PER_SECOND: usize = 200;
/// Maximum paths buffered before falling back to a resync.
pub const MAX_PENDING_PATHS: usize = 4096;
/// Bounded channel between the OS watcher callback and the async task.
pub const CHANNEL_CAPACITY: usize = 4096;
/// How often the async loop checks debounce/overflow state while changes come in.
const TICK: Duration = Duration::from_millis(100);
/// Paths per `file.changed` payload (keeps SSE frames bounded).
const MAX_PATHS_PER_EVENT: usize = 100;
/// How many folders stay watched. The ones looked at longest ago go first.
const MAX_FOLDERS: usize = 4096;
/// A listing waits at most this long for its folder to be watched.
const LOOK_WAIT: Duration = Duration::from_millis(250);

/// Where a request says which folders it is about to show.
#[derive(Debug, Clone)]
pub struct Folders(Option<mpsc::Sender<Look>>);

#[derive(Debug)]
struct Look {
    folders: Vec<PathBuf>,
    done: oneshot::Sender<()>,
}

impl Folders {
    /// Announces changes in these folders from now on. Wait for it before
    /// reading them: what changed before is read, what changes later is
    /// announced.
    pub async fn look(&self, folders: Vec<PathBuf>) {
        let Some(looks) = &self.0 else { return };
        let (done, watched) = oneshot::channel();
        let ask = async {
            if looks.send(Look { folders, done }).await.is_ok() {
                let _ = watched.await;
            }
        };
        if tokio::time::timeout(LOOK_WAIT, ask).await.is_err() {
            tracing::debug!("a folder is shown before it is watched");
        }
    }
}

/// Start the watcher task. Watches only the storage homes/shared directories.
pub fn spawn(cfg: &Config, db: SqlitePool, events: EventBus) -> Folders {
    let homes = cfg.homes_dir();
    let shared = cfg.shared_dir();
    let (tx, looks) = mpsc::channel(64);
    let one_by_one = notify::RecommendedWatcher::kind() == notify::WatcherKind::Inotify;
    tokio::spawn(async move {
        if let Err(error) = run(homes, shared, one_by_one, looks, db, events).await {
            tracing::warn!(error = %error, "filesystem watcher stopped");
        }
    });
    Folders(one_by_one.then_some(tx))
}

async fn run(
    homes: PathBuf,
    shared: PathBuf,
    one_by_one: bool,
    mut looks: mpsc::Receiver<Look>,
    db: SqlitePool,
    events: EventBus,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    // FSEvents (macOS) reports resolved paths (`/tmp` arrives as
    // `/private/tmp`); compare events against the resolved roots.
    let homes = std::fs::canonicalize(&homes).unwrap_or(homes);
    let shared = std::fs::canonicalize(&shared).unwrap_or(shared);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<notify::Event>(CHANNEL_CAPACITY);
    let overflow = Arc::new(AtomicBool::new(false));

    let mut watcher = notify::recommended_watcher({
        let tx = tx.clone();
        let overflow = overflow.clone();
        let homes = homes.clone();
        let shared = shared.clone();
        move |result: notify::Result<notify::Event>| match result {
            Ok(event) => {
                if !event_relevant(&event, &homes, &shared) {
                    return;
                }
                // Never block the OS watcher thread: on a full channel record
                // an overflow and let the async loop emit a resync.
                if tx.try_send(event).is_err() {
                    overflow.store(true, Ordering::Relaxed);
                }
            }
            Err(error) => tracing::debug!(error = %error, "filesystem watcher error"),
        }
    })?;

    if !one_by_one {
        if let Err(error) = watcher.watch(&homes, RecursiveMode::Recursive) {
            tracing::warn!(path = %homes.display(), error = %error, "cannot watch homes directory");
        }
        if let Err(error) = watcher.watch(&shared, RecursiveMode::Recursive) {
            tracing::warn!(path = %shared.display(), error = %error, "cannot watch shared directory");
        }
    }

    let mut looked = Looked::default();
    let mut full = false;
    let mut mapper = PathMapper::default();
    let mut debouncer = Debouncer::default();
    let mut rate = RateWindow::new(Instant::now());
    let mut resync = ResyncThrottle::default();
    let mut flush_at: Option<Instant> = None;
    let mut ticker = tokio::time::interval(TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            Some(look) = looks.recv() => {
                for folder in looked.note(&look.folders, [&homes, &shared]) {
                    // Watched folders are asked for again: one that was removed
                    // and made anew is another folder with the same name.
                    let Err(error) = watcher.watch(&folder, RecursiveMode::NonRecursive) else {
                        continue;
                    };
                    if matches!(error.kind, notify::ErrorKind::MaxFilesWatch) && !full {
                        full = true;
                        tracing::warn!(
                            "the server's limit on watched folders is reached \
                             (fs.inotify.max_user_watches): some changes show after a reload"
                        );
                    }
                    tracing::debug!(error = %error, "cannot watch a folder");
                }
                for folder in looked.surplus(MAX_FOLDERS) {
                    let _ = watcher.unwatch(&folder);
                }
                let _ = look.done.send(());
            }
            maybe_event = rx.recv() => {
                let Some(event) = maybe_event else { return Ok(()) };
                for path in event.paths {
                    debouncer.record(path);
                }
                flush_at = Some(Instant::now() + DEBOUNCE);
            }
            // Without a change there is nothing to check (an overflow comes with
            // changes too): an idle server is not woken ten times a second.
            _ = ticker.tick(), if flush_at.is_some() => {
                if overflow.swap(false, Ordering::Relaxed) || debouncer.overflowed() {
                    debouncer.clear();
                    flush_at = None;
                    if resync.allow(Instant::now()) {
                        publish_resync(&events, "overflow");
                    }
                    continue;
                }
                let due = flush_at.is_some_and(|deadline| Instant::now() >= deadline);
                if !due {
                    continue;
                }
                flush_at = None;
                let paths = debouncer.take();
                flush_batch(
                    paths,
                    &homes,
                    &shared,
                    &db,
                    &events,
                    &mut mapper,
                    &mut rate,
                    &mut resync,
                )
                .await;
            }
        }
    }
}

/// Ignore non-mutating access events (open/close/execute) — they would flood
/// the stream without changing any listing.
fn event_relevant(event: &notify::Event, homes: &Path, shared: &Path) -> bool {
    let touches_watched_root = event
        .paths
        .iter()
        .any(|path| path.starts_with(homes) || path.starts_with(shared));
    if !touches_watched_root {
        return false;
    }
    matches!(
        event.kind,
        notify::EventKind::Create(_)
            | notify::EventKind::Remove(_)
            | notify::EventKind::Modify(_)
            | notify::EventKind::Any
            | notify::EventKind::Other
    )
}

#[allow(clippy::too_many_arguments)]
async fn flush_batch(
    paths: Vec<PathBuf>,
    homes: &Path,
    shared: &Path,
    db: &SqlitePool,
    events: &EventBus,
    mapper: &mut PathMapper,
    rate: &mut RateWindow,
    resync: &mut ResyncThrottle,
) {
    {
        if paths.is_empty() {
            return;
        }
        mapper.ensure_fresh(db).await;
        let mut groups: BTreeMap<String, Group> = BTreeMap::new();
        let mut unmapped: Vec<PathBuf> = Vec::new();
        for path in &paths {
            collect_mapped(mapper, path, homes, shared, &mut groups, &mut unmapped);
        }
        if !unmapped.is_empty() {
            // A new user or share may have appeared after the last cache load:
            // refresh once before skipping the path ("skip unknown mappings").
            if mapper.refresh(db).await.is_ok() {
                let retry = std::mem::take(&mut unmapped);
                for path in retry {
                    collect_mapped(mapper, &path, homes, shared, &mut groups, &mut unmapped);
                }
            }
        }
        let event_count: usize = groups
            .values()
            .map(|group| group.paths.len().div_ceil(MAX_PATHS_PER_EVENT))
            .sum();
        if event_count == 0 {
            return;
        }
        if !rate.allow(Instant::now(), event_count) {
            if resync.allow(Instant::now()) {
                publish_resync(events, "overflow");
            }
            return;
        }
        for (_, mut group) in groups {
            group.paths.sort();
            group.paths.dedup();
            for chunk in group.paths.chunks(MAX_PATHS_PER_EVENT) {
                publish_file_changed(
                    events,
                    &group.audience,
                    None,
                    "changed",
                    chunk,
                    None,
                    "external",
                );
            }
        }
    }
}

struct Group {
    audience: Audience,
    paths: Vec<String>,
}

fn collect_mapped(
    mapper: &PathMapper,
    path: &Path,
    homes: &Path,
    shared: &Path,
    groups: &mut BTreeMap<String, Group>,
    unmapped: &mut Vec<PathBuf>,
) {
    match mapper.map(path, homes, shared) {
        Some(mapped) => {
            let group = groups.entry(mapped.group_key).or_insert_with(|| Group {
                audience: mapped.audience,
                paths: Vec::new(),
            });
            group.paths.push(mapped.logical);
        }
        None => unmapped.push(path.to_path_buf()),
    }
}

// ---------------------------------------------------------------------------
// Pure helpers (unit tested)
// ---------------------------------------------------------------------------

/// The watched folders, and in which turn someone last looked at each.
#[derive(Debug, Default)]
struct Looked {
    turn: u64,
    folders: HashMap<PathBuf, u64>,
}

impl Looked {
    /// Notes a look at `folders`. What to watch for them is they and the folders
    /// above them, up to an account's home or a shared folder: when one of those
    /// moves or goes, so do they.
    fn note(&mut self, folders: &[PathBuf], roots: [&Path; 2]) -> BTreeSet<PathBuf> {
        self.turn += 1;
        let mut watch = BTreeSet::new();
        for folder in folders {
            let Some(root) = roots.into_iter().find(|root| folder.starts_with(root)) else {
                continue;
            };
            for at in folder.ancestors().take_while(|at| *at != root) {
                self.folders.insert(at.to_path_buf(), self.turn);
                watch.insert(at.to_path_buf());
            }
        }
        watch
    }

    /// Takes out the folders looked at longest ago once there are more than
    /// `most`, some at a time.
    fn surplus(&mut self, most: usize) -> Vec<PathBuf> {
        if self.folders.len() <= most {
            return Vec::new();
        }
        let mut by_turn: Vec<(u64, PathBuf)> = self
            .folders
            .iter()
            .map(|(path, turn)| (*turn, path.clone()))
            .collect();
        by_turn.sort();
        by_turn.truncate(self.folders.len() - (most - most / 8));
        by_turn
            .into_iter()
            .map(|(_, path)| {
                self.folders.remove(&path);
                path
            })
            .collect()
    }
}

/// Debounces and deduplicates physical paths between flushes.
#[derive(Debug, Default)]
pub struct Debouncer {
    pending: BTreeSet<PathBuf>,
    overflow: bool,
}

impl Debouncer {
    pub fn record(&mut self, path: PathBuf) {
        if self.pending.len() >= MAX_PENDING_PATHS && !self.pending.contains(&path) {
            self.overflow = true;
            return;
        }
        self.pending.insert(path);
    }

    /// Returns (and clears) the overflow flag.
    pub fn overflowed(&mut self) -> bool {
        std::mem::take(&mut self.overflow)
    }

    pub fn take(&mut self) -> Vec<PathBuf> {
        self.overflow = false;
        std::mem::take(&mut self.pending).into_iter().collect()
    }

    pub fn clear(&mut self) {
        self.pending.clear();
        self.overflow = false;
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

/// Sliding one-second publish budget.
#[derive(Debug)]
pub struct RateWindow {
    window_start: Instant,
    published: usize,
}

impl RateWindow {
    pub fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            published: 0,
        }
    }

    pub fn allow(&mut self, now: Instant, count: usize) -> bool {
        if now.saturating_duration_since(self.window_start) >= Duration::from_secs(1) {
            self.window_start = now;
            self.published = 0;
        }
        if self.published.saturating_add(count) > MAX_EVENTS_PER_SECOND {
            return false;
        }
        self.published = self.published.saturating_add(count);
        true
    }
}

impl Default for RateWindow {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

/// At most one resync per [`RESYNC_MIN_INTERVAL`].
#[derive(Debug, Default)]
pub struct ResyncThrottle {
    last: Option<Instant>,
}

impl ResyncThrottle {
    pub fn allow(&mut self, now: Instant) -> bool {
        if let Some(last) = self.last {
            if now.saturating_duration_since(last) < RESYNC_MIN_INTERVAL {
                return false;
            }
        }
        self.last = Some(now);
        true
    }
}

/// Names that must never produce events (internal bookkeeping/temp files).
pub(crate) fn should_ignore_name(name: &str) -> bool {
    name == ".trash"
        || name.starts_with(TEMP_PREFIX)
        || name.starts_with(".rast-")
        || name.starts_with(".tmp-")
        || name.ends_with(".part")
}

#[derive(Debug, Clone)]
struct CachedShare {
    id: String,
    name: String,
}

#[derive(Debug)]
struct MappedPath {
    logical: String,
    audience: Audience,
    group_key: String,
}

/// Caches the (small) user and shared-folder tables so a burst of filesystem
/// events does not hammer SQLite.
#[derive(Debug, Default)]
struct PathMapper {
    /// lowercase username -> user id
    users: HashMap<String, i64>,
    /// `shares.container_path` -> cached share + audience
    shares: HashMap<String, CachedShare>,
    loaded_at: Option<Instant>,
}

impl PathMapper {
    async fn ensure_fresh(&mut self, pool: &SqlitePool) {
        let stale = self
            .loaded_at
            .is_none_or(|loaded| loaded.elapsed() >= CACHE_TTL);
        if stale {
            if let Err(error) = self.refresh(pool).await {
                tracing::warn!(error = %error, "cannot refresh filesystem watcher mapping cache");
            }
        }
    }

    async fn refresh(&mut self, pool: &SqlitePool) -> Result<(), sqlx::Error> {
        use sqlx::Row;
        let user_rows = sqlx::query("SELECT id, username FROM users")
            .fetch_all(pool)
            .await?;
        let mut users = HashMap::with_capacity(user_rows.len());
        for row in user_rows {
            let username: String = row.get("username");
            users.insert(username.to_ascii_lowercase(), row.get("id"));
        }

        let share_rows = sqlx::query("SELECT id, name, container_path FROM shares")
            .fetch_all(pool)
            .await?;
        let mut shares = HashMap::with_capacity(share_rows.len());
        for row in share_rows {
            let id: String = row.get("id");
            let container_path: String = row.get("container_path");
            // No member list is cached: the audience is the share id, and the
            // SSE handler asks the folder evaluator who may read it when each
            // event is delivered (so new grants/revocations apply at once).
            shares.insert(
                container_path,
                CachedShare {
                    id,
                    name: row.get("name"),
                },
            );
        }

        self.users = users;
        self.shares = shares;
        self.loaded_at = Some(Instant::now());
        Ok(())
    }

    fn map(&self, physical: &Path, homes: &Path, shared: &Path) -> Option<MappedPath> {
        if let Ok(relative) = physical.strip_prefix(homes) {
            return self.map_home(relative);
        }
        if let Ok(relative) = physical.strip_prefix(shared) {
            return self.map_shared(relative);
        }
        None
    }

    fn map_home(&self, relative: &Path) -> Option<MappedPath> {
        let mut components = relative.components();
        let Component::Normal(first) = components.next()? else {
            return None;
        };
        let username = first.to_str()?.to_ascii_lowercase();
        let user_id = *self.users.get(&username)?;
        let rest = normal_components(components)?;
        if rest.is_empty() || rest.iter().any(|name| should_ignore_name(name)) {
            return None;
        }
        let raw = format!("/{}", rest.join("/"));
        let logical = LogicalPath::parse(&raw).ok()?.as_string();
        Some(MappedPath {
            logical,
            audience: Audience::User(user_id),
            group_key: format!("u:{user_id}"),
        })
    }

    fn map_shared(&self, relative: &Path) -> Option<MappedPath> {
        let mut components = relative.components();
        let Component::Normal(first) = components.next()? else {
            return None;
        };
        let container = first.to_str()?;
        let share = self.shares.get(container)?;
        let rest = normal_components(components)?;
        if rest.is_empty() || rest.iter().any(|name| should_ignore_name(name)) {
            return None;
        }
        let raw = format!("/shared/{}/{}", share.name, rest.join("/"));
        let logical = LogicalPath::parse(&raw).ok()?.as_string();
        Some(MappedPath {
            logical,
            audience: Audience::Share(share.id.clone()),
            group_key: format!("s:{}", share.id),
        })
    }
}

fn normal_components<'a>(components: impl Iterator<Item = Component<'a>>) -> Option<Vec<&'a str>> {
    let mut parts = Vec::new();
    for component in components {
        match component {
            Component::Normal(part) => parts.push(part.to_str()?),
            _ => return None,
        }
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::EventScope;

    fn mapper() -> PathMapper {
        let mut users = HashMap::new();
        users.insert("alice".to_string(), 1_i64);
        users.insert("bob".to_string(), 2);
        let mut shares = HashMap::new();
        shares.insert(
            "team".to_string(),
            CachedShare {
                id: "share-team".to_string(),
                name: "Team Files".to_string(),
            },
        );
        PathMapper {
            users,
            shares,
            loaded_at: Some(Instant::now()),
        }
    }

    #[test]
    fn maps_home_paths_to_private_audiences() {
        let mapper = mapper();
        let homes = Path::new("/srv/rast/homes");
        let shared = Path::new("/srv/rast/shared");
        let mapped = mapper
            .map(&homes.join("alice/docs/report.txt"), homes, shared)
            .unwrap();
        assert_eq!(mapped.logical, "/docs/report.txt");
        assert_eq!(mapped.audience, Audience::User(1));
        assert_eq!(mapped.group_key, "u:1");

        // Home root itself, unknown users and ignored names are skipped.
        assert!(mapper.map(&homes.join("alice"), homes, shared).is_none());
        assert!(mapper
            .map(&homes.join("nobody/docs/a.txt"), homes, shared)
            .is_none());
        assert!(mapper
            .map(&homes.join("alice/.rast-tmp-part"), homes, shared)
            .is_none());
        assert!(mapper
            .map(&homes.join("alice/.trash/old.txt"), homes, shared)
            .is_none());
        assert!(mapper
            .map(&homes.join("alice/docs/file.part"), homes, shared)
            .is_none());
        // A path outside both roots is never mapped.
        assert!(mapper
            .map(Path::new("/etc/passwd"), homes, shared)
            .is_none());
    }

    #[test]
    fn maps_shared_paths_to_member_audiences() {
        let mapper = mapper();
        let homes = Path::new("/srv/rast/homes");
        let shared = Path::new("/srv/rast/shared");
        let mapped = mapper
            .map(&shared.join("team/docs/budget.xlsx"), homes, shared)
            .unwrap();
        assert_eq!(mapped.logical, "/shared/Team Files/docs/budget.xlsx");
        assert_eq!(mapped.audience, Audience::Share("share-team".into()));
        assert_eq!(mapped.group_key, "s:share-team");
        assert!(mapper.map(&shared.join("team"), homes, shared).is_none());
        assert!(mapper
            .map(&shared.join("unknown-container/x.txt"), homes, shared)
            .is_none());
        assert!(mapper
            .map(&shared.join("team/.tmp-123"), homes, shared)
            .is_none());
    }

    #[test]
    fn trigger_names_are_ignored() {
        for name in [
            ".trash",
            ".rast-tmp-abc",
            ".rast-upload",
            ".tmp-file",
            "download.part",
        ] {
            assert!(should_ignore_name(name), "{name} should be ignored");
        }
        for name in ["report.txt", "Photos", ".hidden-but-real"] {
            assert!(!should_ignore_name(name), "{name} should be watched");
        }
    }

    #[test]
    fn debouncer_coalesces_and_bounds() {
        let mut debouncer = Debouncer::default();
        debouncer.record(PathBuf::from("/srv/rast/homes/alice/a.txt"));
        debouncer.record(PathBuf::from("/srv/rast/homes/alice/a.txt"));
        debouncer.record(PathBuf::from("/srv/rast/homes/alice/b.txt"));
        assert_eq!(debouncer.len(), 2);
        assert!(!debouncer.overflowed());
        let batch = debouncer.take();
        assert_eq!(batch.len(), 2);
        assert!(debouncer.is_empty());
        assert!(!debouncer.overflowed());

        // Exceeding the pending cap flags an overflow instead of growing.
        let mut debouncer = Debouncer::default();
        for index in 0..=MAX_PENDING_PATHS {
            debouncer.record(PathBuf::from(format!("/srv/rast/homes/alice/f{index}")));
        }
        assert!(debouncer.overflowed());
        assert_eq!(debouncer.len(), MAX_PENDING_PATHS);
        debouncer.clear();
        assert!(debouncer.is_empty());
        assert!(!debouncer.overflowed());
    }

    #[test]
    fn rate_window_limits_and_resets() {
        let start = Instant::now();
        let mut rate = RateWindow::new(start);
        assert!(rate.allow(start, MAX_EVENTS_PER_SECOND));
        assert!(!rate.allow(start, 1));
        assert!(rate.allow(start + Duration::from_millis(900), 0));
        assert!(!rate.allow(start + Duration::from_millis(900), 1));
        // A new one-second window opens again.
        assert!(rate.allow(start + Duration::from_millis(1_100), MAX_EVENTS_PER_SECOND));
    }

    #[test]
    fn resync_is_throttled_to_one_per_two_seconds() {
        let start = Instant::now();
        let mut throttle = ResyncThrottle::default();
        assert!(throttle.allow(start));
        assert!(!throttle.allow(start + Duration::from_millis(500)));
        assert!(!throttle.allow(start + Duration::from_millis(1_999)));
        assert!(throttle.allow(start + Duration::from_millis(2_000)));
    }

    fn test_config(dir: &Path) -> Config {
        crate::config::Config::from_parts(
            None,
            crate::config::FileConfig {
                data_dir: Some(dir.join("data")),
                storage_dir: Some(dir.join("storage")),
                monitor_interval_secs: Some(300),
                ..Default::default()
            },
            |_| None,
        )
        .expect("test config")
    }

    async fn wait_for_event(
        rx: &mut tokio::sync::broadcast::Receiver<crate::events::Event>,
        file: &Path,
        content: &[u8],
        expected_path: &str,
    ) -> Option<crate::events::Event> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let _ = tokio::fs::write(file, content).await;
            let caught = tokio::time::timeout(Duration::from_millis(500), async {
                loop {
                    match rx.recv().await {
                        Ok(event)
                            if event.kind == crate::realtime::FILE_CHANGED
                                && event.data["source"] == "external"
                                && event.data["path"] == expected_path =>
                        {
                            return Some(event);
                        }
                        Ok(_) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => return None,
                    }
                }
            })
            .await;
            if let Ok(Some(event)) = caught {
                return Some(event);
            }
            if Instant::now() >= deadline {
                return None;
            }
        }
    }

    #[test]
    fn a_look_covers_the_way_down_and_the_oldest_go_first() {
        let (homes, shared) = (Path::new("/data/homes"), Path::new("/data/shared"));
        let paths = |all: &[&str]| -> Vec<PathBuf> { all.iter().map(PathBuf::from).collect() };
        let mut looked = Looked::default();
        let mut note = |all: &[&str]| -> Vec<PathBuf> {
            looked
                .note(&paths(all), [homes, shared])
                .into_iter()
                .collect()
        };
        assert_eq!(
            note(&["/data/homes/alice/a/b"]),
            paths(&[
                "/data/homes/alice",
                "/data/homes/alice/a",
                "/data/homes/alice/a/b"
            ])
        );
        assert_eq!(note(&["/data/shared/team"]), paths(&["/data/shared/team"]));
        // Neither the roots themselves nor anything outside them.
        assert!(note(&["/data/homes", "/data/shared", "/data/homesick/a", "/etc"]).is_empty());

        let mut looked = Looked::default();
        for n in 0..16 {
            looked.note(&paths(&[&format!("/data/homes/user{n}")]), [homes, shared]);
        }
        assert!(looked.surplus(16).is_empty());
        looked.note(&paths(&["/data/homes/user0"]), [homes, shared]);
        looked.note(&paths(&["/data/homes/new"]), [homes, shared]);
        // user0 was looked at again, so user1 is the oldest; some room is made.
        assert_eq!(
            looked.surplus(16),
            paths(&[
                "/data/homes/user1",
                "/data/homes/user2",
                "/data/homes/user3"
            ])
        );
        assert_eq!(looked.folders.len(), 14);
        assert!(looked.surplus(16).is_empty());
    }

    /// The logical paths announced as changed from outside within `time`.
    async fn announced(
        rx: &mut tokio::sync::broadcast::Receiver<crate::events::Event>,
        time: Duration,
    ) -> Vec<String> {
        let mut all = Vec::new();
        let end = tokio::time::Instant::now() + time;
        while let Ok(got) = tokio::time::timeout_at(end, rx.recv()).await {
            let Ok(event) = got else { continue };
            if event.kind == crate::realtime::FILE_CHANGED {
                assert_eq!(event.data["source"], "external");
                all.push(event.data["path"].as_str().unwrap_or_default().to_string());
            }
        }
        all
    }

    /// inotify only: other systems watch both trees whole.
    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_folders_someone_looks_at_are_watched_and_no_others() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(dir.path());
        cfg.ensure_dirs().unwrap();
        let pool = crate::db::connect(&dir.path().join("watch.db"), 4)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
             VALUES (1, 'alice', 'x', 'user', 1, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let home = std::fs::canonicalize(cfg.homes_dir())
            .unwrap()
            .join("alice");
        for folder in ["docs/2026", "locked", "music", "work/app/src"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        // A folder RAST may not read once ended the watch for all after it.
        let mode = |mode| std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(home.join("locked"), mode(0o000)).unwrap();
        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let folders = spawn(&cfg, pool, bus);
        let soon = DEBOUNCE + Duration::from_millis(500);

        folders.look(vec![home.join("music")]).await;
        std::fs::write(home.join("docs/2026/quiet.txt"), b"x").unwrap();
        std::fs::write(home.join("music/song.txt"), b"x").unwrap();
        assert_eq!(announced(&mut rx, soon).await, ["/music/song.txt"]);

        // Asking for a folder RAST may not read harms nobody.
        folders
            .look(vec![home.join("locked"), home.join("docs/2026")])
            .await;
        std::fs::write(home.join("docs/2026/heard.txt"), b"x").unwrap();
        assert_eq!(announced(&mut rx, soon).await, ["/docs/2026/heard.txt"]);

        // Removed and made anew it is another folder: the next look finds it.
        std::fs::remove_dir_all(home.join("music")).unwrap();
        std::fs::create_dir(home.join("music")).unwrap();
        assert!(!announced(&mut rx, soon).await.is_empty());
        folders.look(vec![home.join("music")]).await;
        std::fs::write(home.join("music/again.txt"), b"x").unwrap();
        assert_eq!(announced(&mut rx, soon).await, ["/music/again.txt"]);

        // Whoever looks at a folder hears when one above it moves.
        folders.look(vec![home.join("work/app/src")]).await;
        std::fs::rename(home.join("work"), home.join("old-work")).unwrap();
        let heard = announced(&mut rx, soon).await;
        assert!(!heard.is_empty(), "{heard:?}");
        std::fs::set_permissions(home.join("locked"), mode(0o755)).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn watcher_publishes_scoped_external_events() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(dir.path());
        cfg.ensure_dirs().expect("storage directories");
        let pool = crate::db::connect(&dir.path().join("watch.db"), 4)
            .await
            .unwrap();
        for (id, username) in [(1_i64, "alice"), (2, "bob")] {
            sqlx::query(
                "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
                 VALUES (?, ?, 'x', 'user', 1, 1)",
            )
            .bind(id)
            .bind(username)
            .execute(&pool)
            .await
            .unwrap();
            std::fs::create_dir_all(cfg.homes_dir().join(username)).unwrap();
        }
        std::fs::create_dir_all(cfg.shared_dir().join("team")).unwrap();
        sqlx::query(
            "INSERT INTO shares (id, name, description, container_path, created_by, created_at, updated_at)
             VALUES ('share-team', 'team', '', 'team', 1, 1, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO share_members (share_id, user_id, perms) VALUES ('share-team', 2, 'write')")
            .execute(&pool)
            .await
            .unwrap();

        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let folders = spawn(&cfg, pool.clone(), bus.clone());
        // The cache starts empty; the watcher refreshes it on the first flush.
        let root = |dir: PathBuf| std::fs::canonicalize(dir).unwrap();
        folders
            .look(vec![
                root(cfg.homes_dir().join("alice")),
                root(cfg.shared_dir().join("team")),
            ])
            .await;

        // Home change -> private event for alice only.
        let home_file = cfg.homes_dir().join("alice/note.txt");
        let event = wait_for_event(&mut rx, &home_file, b"hello", "/note.txt")
            .await
            .expect("watcher did not publish a home event");
        assert_eq!(event.scope, EventScope::User(1));
        assert_eq!(event.data["op"], "changed");
        assert_eq!(event.data["paths"], serde_json::json!(["/"]));
        assert_eq!(event.data["userId"], 1);
        assert!(!event.scope.allows(2, false));
        assert!(!event.scope.allows(9, true));

        // Shared change -> share-scoped event (readers decided per delivery).
        let shared_file = cfg.shared_dir().join("team/doc.txt");
        let event = wait_for_event(&mut rx, &shared_file, b"shared", "/shared/team/doc.txt")
            .await
            .expect("watcher did not publish a shared event");
        assert_eq!(event.scope, EventScope::Share("share-team".into()));
        assert_eq!(event.data["shareId"], "share-team");
        assert!(event.data.get("userIds").is_none());
        assert_eq!(event.data["userId"], serde_json::Value::Null);
        assert_eq!(event.data["source"], "external");
        assert_eq!(event.data["paths"], serde_json::json!(["/shared/team"]));
        assert!(event.data.get("entry").is_none());
        // Only logical paths, never host paths.
        let serialized = event.data.to_string();
        assert!(!serialized.contains(dir.path().to_str().unwrap()));
    }
}
