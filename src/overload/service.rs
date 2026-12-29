//! RAST's side: starts the guard, follows what it does, tells administrators
//! and passes on what they choose.
//!
//! The guard writes its state again every minute, so a file that is older
//! than a few minutes means that it is gone; RAST starts it again then.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use notify::Watcher;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Notify;

use super::{
    exempt,
    kernel::Kernel,
    names::{Containers, Program, Sort},
    types::{
        Event, Hold, Kind, Order, Orders, State, Way, What, Wish, FILE_CAP, FORMAT, MAX_NAMES,
        ORDERS_FILE, RUN_DIR, STATE_FILE,
    },
    unit::{self, Answer},
    words,
    world::World,
};
use crate::{
    alerts::{self, deliver},
    audit::{self, AuditLog},
    auth::AuthUser,
    db,
    docker::protocol::{WorkerOp, WorkerRequest},
    error::{AppError, AppResult},
    events::EventScope,
    notifications::{self, NewNotification},
    security::firewall::{run_as_root, RootError},
    state::AppState,
};

/// What administrators chose ([`Settings`]).
pub const SETTINGS_KEY: &str = "overload.settings";
/// What happened lately ([`Memory`]), kept over restarts of the server.
pub const MEMORY_KEY: &str = "overload.memory";

/// RAST's own start comes first.
const FIRST: Duration = Duration::from_secs(4);
const LOOK_EVERY: Duration = Duration::from_secs(60);
/// How soon Docker is asked again for the name of a container it did not
/// know.
const ASK_AGAIN: Duration = Duration::from_secs(15);
/// The guard writes a sign of life every minute.
const GONE_AFTER: Duration = Duration::from_secs(200);
/// "Let it go on" keeps a program free this long.
const FREE_MS: i64 = 3_600_000;
const MAX_CHOSEN: usize = 100;
const MAX_RECENT: usize = 30;
/// About the same program and the same shortage at most this often.
const TELL_EVERY_MS: i64 = 3_600_000;
/// What begins as a ceiling may be a pause a moment later: the message waits.
const SETTLES_MS: i64 = 3_000;
/// A slowed copy is worth a message when it lasts this long.
const DISK_LASTS_MS: i64 = 60_000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Free {
    pub program: Program,
    /// Unix milliseconds.
    pub until: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub enabled: bool,
    /// Programs that are never limited.
    pub never: Vec<Program>,
    /// Programs somebody let go on, for a while.
    pub free: Vec<Free>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            never: Vec::new(),
            free: Vec::new(),
        }
    }
}

/// How something ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Over {
    at: i64,
    what: What,
    /// The administrator who chose it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<String>,
}

/// Something that happened, from its beginning to its end.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Episode {
    at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hold: Option<Hold>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    program: Option<Program>,
    label: String,
    /// The biggest programs when memory was full and nobody stood out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    biggest: Vec<(String, u64)>,
    total: u64,
    #[serde(default)]
    told: bool,
    /// The administrator who asked for its end, until it is over.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    asked: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    over: Option<Over>,
}

/// What RAST remembers of the guard's reports.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Memory {
    /// The start of the server the guard's numbers belong to.
    boot: String,
    /// The last event taken in.
    seq: u64,
    episodes: VecDeque<Episode>,
    /// When administrators were told about a program and a shortage.
    told: HashMap<String, i64>,
}

/// How protection does.
#[derive(Debug, Clone, PartialEq, Default)]
enum Status {
    #[default]
    Starting,
    On,
    Off,
    /// The root helper is off.
    Helper,
    /// This server's kernel, or the way RAST runs, does not have what it
    /// takes.
    Unsupported(&'static str),
    Trouble(String),
}

/// What RAST can do on this server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Hands {
    /// Nothing: this RAST is not the server's own service.
    #[default]
    Tied,
    /// Scripts through the root helper.
    Root,
    /// Tests: the orders go straight to the folder.
    Folder,
}

#[derive(Debug, Default)]
struct Shared {
    place: Mutex<(PathBuf, Hands)>,
    status: Mutex<Status>,
    state: Mutex<Option<State>>,
    containers: Mutex<Containers>,
    /// When Docker was last asked for them.
    asked: Mutex<Option<Instant>>,
    /// Orders the guard has not carried out yet, and the last one's number.
    pending: Mutex<(Vec<Order>, u64)>,
    /// What the guard's file of orders says now.
    given: Mutex<Option<Orders>>,
    memory: tokio::sync::Mutex<Option<Memory>>,
    applying: tokio::sync::Mutex<Option<Instant>>,
    /// How often in a row the guard could not be started.
    failed: Mutex<u32>,
    /// Held while the settings are read, changed and saved.
    choosing: tokio::sync::Mutex<()>,
    wake: Notify,
}

/// Overload protection in [`AppState`]. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct Runtime {
    shared: Arc<Shared>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Runtime {
    /// Tests: a folder where the test plays the guard.
    pub fn play(&self, dir: &Path) {
        *lock(&self.shared.place) = (dir.to_path_buf(), Hands::Folder);
        *lock(&self.shared.status) = Status::On;
    }

    fn hands(&self) -> Hands {
        lock(&self.shared.place).1
    }

    fn dir(&self) -> PathBuf {
        lock(&self.shared.place).0.clone()
    }

    fn status(&self) -> Status {
        lock(&self.shared.status).clone()
    }

    fn state(&self) -> Option<State> {
        lock(&self.shared.state).clone()
    }

    fn containers(&self) -> Containers {
        lock(&self.shared.containers).clone()
    }
}

// ------------------------------------------------------------- settings

pub async fn load(state: &AppState) -> Settings {
    let Some(raw) = db::get_setting(&state.db, SETTINGS_KEY).await else {
        return Settings::default();
    };
    serde_json::from_str(&raw).unwrap_or_else(|error| {
        tracing::warn!(%error, "the settings of overload protection cannot be read; using the defaults");
        Settings::default()
    })
}

async fn save(state: &AppState, settings: &Settings) -> AppResult<()> {
    let raw = serde_json::to_string(settings).map_err(|e| AppError::internal(e.to_string()))?;
    db::set_setting(&state.db, SETTINGS_KEY, &raw).await
}

/// Turns protection on or off, sets which programs are never limited, and
/// which of those that were let go on for an hour keep the rest of it.
pub async fn update(
    state: &AppState,
    admin: &AuthUser,
    ip: &str,
    enabled: bool,
    never: Vec<Program>,
    free: Option<Vec<Program>>,
) -> AppResult<()> {
    if never.len() > MAX_CHOSEN {
        return Err(AppError::bad_request(format!(
            "choose up to {MAX_CHOSEN} programs"
        )));
    }
    if !never.iter().all(Program::valid) {
        return Err(AppError::bad_request(
            "one of the programs has no valid name",
        ));
    }
    let one = state.overload.shared.choosing.lock().await;
    let mut settings = load(state).await;
    let mut chosen: Vec<Program> = Vec::new();
    for program in never {
        if !chosen.contains(&program) {
            chosen.push(program);
        }
    }
    let before = settings.free.len();
    if let Some(free) = free {
        settings.free.retain(|one| free.contains(&one.program));
    }
    let same =
        settings.enabled == enabled && settings.never == chosen && settings.free.len() == before;
    settings.enabled = enabled;
    settings.never = chosen;
    if !same {
        save(state, &settings).await?;
        let detail = format!(
            "{}; {} never limited",
            if enabled { "on" } else { "off" },
            settings.never.len()
        );
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("overload.update")
                .actor(admin)
                .ip(ip)
                .detail(detail)
                .success(),
        )
        .await;
    }
    drop(one);
    if state.overload.hands() == Hands::Tied {
        return Ok(());
    }
    apply(state).await;
    refresh(state).await;
    // A guard that starts takes a moment for its first look.
    for _ in 0..20 {
        if state.overload.status() != Status::On || state.overload.state().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        refresh(state).await;
    }
    changed(state);
    match state.overload.status() {
        Status::Trouble(why) => Err(AppError::unavailable(why)),
        _ => Ok(()),
    }
}

// ------------------------------------------------------------ the guard

/// Whether this RAST is the server's own service. A second one that somebody
/// tries out, or one in a container, leaves the server's limits alone.
fn is_the_service() -> bool {
    std::fs::read_to_string("/proc/self/cgroup")
        .is_ok_and(|text| crate::terminal::helper::cgroup_in_unit(&text, "rast.service"))
}

/// Starts protection and follows it (`rast serve` only).
pub fn spawn(state: AppState) {
    if !is_the_service() {
        *lock(&state.overload.shared.status) =
            Status::Unsupported("RAST protects the server when it runs as rast.service");
        return;
    }
    *lock(&state.overload.shared.place) = (PathBuf::from(RUN_DIR), Hands::Root);
    tokio::spawn(async move {
        tokio::select! {
            _ = tokio::time::sleep(FIRST) => {}
            _ = state.events.shutdown_signal() => return,
        }
        apply(&state).await;
        follow(&state).await;
    });
}

async fn follow(state: &AppState) {
    let shared = state.overload.shared.clone();
    let mut watcher: Option<notify::RecommendedWatcher> = None;
    loop {
        let dir = state.overload.dir();
        if !dir.is_dir() {
            watcher = None;
        } else if watcher.is_none() {
            let shared = shared.clone();
            let told = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                let state_file = |event: notify::Event| {
                    event.kind.is_modify() || event.kind.is_create() || event.kind.is_remove()
                };
                if event.is_ok_and(state_file) {
                    shared.wake.notify_one();
                }
            });
            watcher = told.ok().and_then(|mut watcher| {
                let mode = notify::RecursiveMode::NonRecursive;
                watcher.watch(&dir, mode).ok().map(|()| watcher)
            });
        }
        let soon = refresh(state).await;
        tokio::select! {
            _ = shared.wake.notified() => {}
            _ = tokio::time::sleep(soon.unwrap_or(LOOK_EVERY).min(LOOK_EVERY)) => {}
            _ = state.events.shutdown_signal() => return,
        }
        // The guard writes two files at once.
        tokio::time::sleep(Duration::from_millis(100)).await;
        if needs_apply(state).await {
            apply(state).await;
        }
    }
}

/// The guard is gone, or a program it is to leave alone runs in another
/// container now.
async fn needs_apply(state: &AppState) -> bool {
    match state.overload.status() {
        Status::Off | Status::Unsupported(_) => return false,
        Status::On if state.overload.state().is_some() => {
            let settings = load(state).await;
            let by_name = |p: &Program| matches!(p.sort, Sort::Container | Sort::Webapp);
            let free = settings.free.iter().map(|free| &free.program);
            let asked = *lock(&state.overload.shared.asked);
            let lately = asked.is_some_and(|at| at.elapsed() < LOOK_EVERY);
            if !lately && settings.never.iter().chain(free).any(by_name) {
                learn_containers(state).await;
            }
            let orders = orders(state, &settings);
            return lock(&state.overload.shared.given).as_ref() != Some(&orders);
        }
        _ => {}
    }
    // A helper that is off answers at once, and may be on by now. What fails
    // again and again is tried less and less often.
    let failed = *lock(&state.overload.shared.failed);
    let every = match state.overload.status() {
        Status::Helper => LOOK_EVERY / 2,
        _ => LOOK_EVERY * 2u32.pow(failed.min(5)),
    };
    let last = *state.overload.shared.applying.lock().await;
    last.is_none_or(|at| at.elapsed() >= every)
}

/// What the guard is told.
fn orders(state: &AppState, settings: &Settings) -> Orders {
    let containers = state.overload.containers();
    let now = db::now_ms();
    let mut never: Vec<String> = settings
        .never
        .iter()
        .flat_map(|program| program.in_tree(&containers))
        .collect();
    never.truncate(MAX_NAMES);
    let mut free: Vec<(String, i64)> = settings
        .free
        .iter()
        .filter(|free| free.until > now)
        .flat_map(|free| {
            let names = free.program.in_tree(&containers);
            names.into_iter().map(|name| (name, free.until))
        })
        .collect();
    free.truncate(MAX_NAMES);
    Orders {
        format: FORMAT,
        never,
        free,
        orders: lock(&state.overload.shared.pending).0.clone(),
    }
}

/// Gives the guard its orders, and starts it where it does not run; ends it
/// when protection is off.
async fn apply(state: &AppState) {
    let runtime = &state.overload;
    let mut applying = runtime.shared.applying.lock().await;
    *applying = Some(Instant::now());
    let settings = {
        let _one = runtime.shared.choosing.lock().await;
        let mut settings = load(state).await;
        let before = settings.free.len();
        settings.free.retain(|free| free.until > db::now_ms());
        if settings.free.len() != before {
            let _ = save(state, &settings).await;
        }
        settings
    };
    let status = if settings.enabled {
        learn_containers(state).await;
        let orders = orders(state, &settings);
        let status = give(runtime, &orders).await;
        *lock(&runtime.shared.given) = (status == Status::On).then_some(orders);
        status
    } else {
        *lock(&runtime.shared.given) = None;
        *lock(&runtime.shared.pending) = Default::default();
        match runtime.hands() {
            Hands::Root => match run_as_root(&unit::stop_script(), 30).await {
                Ok(_) => Status::Off,
                // Without the helper a guard that runs goes on.
                Err(RootError::Off) if read_state(&runtime.dir()).is_some() => Status::Helper,
                Err(RootError::Off) => Status::Off,
                Err(RootError::Failed(why)) => Status::Trouble(why),
            },
            _ => Status::Off,
        }
    };
    {
        let mut failed = lock(&runtime.shared.failed);
        *failed = match status {
            Status::Trouble(_) => *failed + 1,
            _ => 0,
        };
    }
    let was = std::mem::replace(&mut *lock(&runtime.shared.status), status.clone());
    if was != status {
        match &status {
            Status::Trouble(why) => {
                tracing::warn!(error = %why, "overload protection could not be set up")
            }
            status => tracing::info!(?status, "overload protection"),
        }
        changed(state);
    }
}

async fn give(runtime: &Runtime, orders: &Orders) -> Status {
    let Ok(bytes) = serde_json::to_vec(orders) else {
        return Status::Trouble("the orders cannot be written".into());
    };
    let binary = crate::terminal::unit::binary();
    let build = format!("{} {}", crate::VERSION, env!("RAST_GIT_SHA"));
    // SAFETY: getegid has no preconditions.
    let gid = unsafe { libc::getegid() };
    match runtime.hands() {
        Hands::Tied => return Status::Unsupported("RAST does not run as rast.service"),
        Hands::Folder => {
            return match std::fs::write(runtime.dir().join(ORDERS_FILE), bytes) {
                Ok(()) => Status::On,
                Err(error) => Status::Trouble(error.to_string()),
            }
        }
        Hands::Root => {}
    }
    let script = unit::start_script(&binary.to_string_lossy(), &build, gid, &bytes);
    match run_as_root(&script, 30).await {
        Ok(run) => match unit::answer(&run.stdout).filter(|_| run.exit_code == Some(0)) {
            Some(Answer::Runs) => Status::On,
            Some(Answer::Unsupported) => {
                Status::Unsupported("this server's kernel counts no memory for its services")
            }
            None => {
                let why = run.stderr.trim().lines().last();
                let why = why.unwrap_or("the server did not start it in time");
                Status::Trouble(crate::audit::sanitize(why, 300))
            }
        },
        Err(RootError::Off) => Status::Helper,
        Err(RootError::Failed(why)) => Status::Trouble(why),
    }
}

/// Containers by id, asked for only when somebody needs them.
async fn learn_containers(state: &AppState) {
    if !state.docker.enabled {
        return;
    }
    *lock(&state.overload.shared.asked) = Some(Instant::now());
    let Ok(list) = state.docker.all_containers().await else {
        return;
    };
    let items = list.get("items").and_then(Value::as_array);
    let containers: Containers = items
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item.get("id")?.as_str()?;
            let name = item.get("name")?.as_str()?.trim_start_matches('/');
            Some((id.to_string(), name.to_string()))
        })
        .collect();
    if !containers.is_empty() {
        *lock(&state.overload.shared.containers) = containers;
    }
}

/// The containers by id, for programs at these places. Docker is asked when
/// there is one without a name, now and then.
pub async fn names_of<'a>(
    state: &AppState,
    mut paths: impl Iterator<Item = &'a str>,
) -> Containers {
    let known = state.overload.containers();
    let unnamed = |path: &str| {
        let program = Program::at(path, &known);
        program.sort == Sort::Container && !known.values().any(|name| *name == program.name)
    };
    let asked = *lock(&state.overload.shared.asked);
    if asked.is_none_or(|at| at.elapsed() > ASK_AGAIN) && paths.any(unnamed) {
        learn_containers(state).await;
        return state.overload.containers();
    }
    known
}

/// The programs that are held now.
pub fn held(state: &AppState, containers: &Containers) -> HashSet<Program> {
    let holds = state.overload.state().map_or(Vec::new(), |s| s.holds);
    holds
        .iter()
        .map(|hold| Program::at(&hold.path, containers))
        .collect()
}

// --------------------------------------------------------- what happens

/// The guard's file, while it is there and fresh.
fn read_state(dir: &Path) -> Option<State> {
    use std::io::Read;
    let file = std::fs::File::open(dir.join(STATE_FILE)).ok()?;
    let written = file.metadata().ok()?.modified().ok()?;
    if written.elapsed().unwrap_or_default() > GONE_AFTER {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(FILE_CAP + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > FILE_CAP {
        return None;
    }
    let state: State = serde_json::from_slice(&bytes).ok()?;
    (state.format == FORMAT).then_some(state)
}

fn changed(state: &AppState) {
    state.events.publish_scoped(
        "overload.changed",
        EventScope::Admin,
        json!({ "part": "overload" }),
    );
}

fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|id| id.trim().to_string())
        .unwrap_or_default()
}

/// Reads the guard's file and takes in what is new. Answers when to look
/// again, if that is sooner than usual.
async fn refresh(state: &AppState) -> Option<Duration> {
    let runtime = &state.overload;
    if runtime.hands() == Hands::Tied {
        return None;
    }
    let fresh = read_state(&runtime.dir());
    let same = *lock(&runtime.shared.state) == fresh;
    *lock(&runtime.shared.state) = fresh.clone();
    if let Some(fresh) = &fresh {
        {
            let mut pending = lock(&runtime.shared.pending);
            pending.0.retain(|order| order.seq > fresh.done);
            pending.1 = pending.1.max(fresh.done);
        }
        let known = runtime.containers();
        let unknown = |path: &str| {
            let program = Program::at(path, &known);
            program.sort == Sort::Container && !known.values().any(|name| *name == program.name)
        };
        if fresh.holds.iter().any(|hold| unknown(&hold.path)) {
            learn_containers(state).await;
        }
    }
    let soon = take_in(state, fresh.as_ref()).await;
    if !same {
        changed(state);
    }
    soon
}

/// Turns the guard's events into episodes and messages.
async fn take_in(state: &AppState, fresh: Option<&State>) -> Option<Duration> {
    let runtime = &state.overload;
    let mut slot = runtime.shared.memory.lock().await;
    let before = match slot.as_ref() {
        Some(memory) => memory.clone(),
        None => {
            let raw = db::get_setting(&state.db, MEMORY_KEY).await;
            raw.and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default()
        }
    };
    let mut memory = before.clone();
    let now = db::now_ms();
    let containers = runtime.containers();
    let boot = boot_id();
    if memory.boot != boot {
        // The limits went with the server's last run, and the numbers start
        // again.
        close_open(&mut memory, now, &[]);
        (memory.boot, memory.seq) = (boot, 0);
    }
    let mut soon = None;
    let mut news = Vec::new();
    let mut began = Vec::new();
    if let Some(fresh) = fresh {
        // A guard that lost its notes counts from the beginning.
        if fresh
            .events
            .last()
            .is_some_and(|last| last.seq < memory.seq)
        {
            memory.seq = 0;
        }
        let after = memory.seq;
        for event in fresh.events.iter().filter(|event| event.seq > after) {
            let hold = event.hold.as_ref().map(|then| {
                let now = fresh.holds.iter().find(|hold| hold.id == then.id);
                now.unwrap_or(then).clone()
            });
            let settling = event.what == What::Began
                && hold.as_ref().is_some_and(|h| h.way == Way::Ceiling)
                && (0..SETTLES_MS).contains(&(now - event.at));
            if settling {
                soon = Some(Duration::from_millis(SETTLES_MS as u64));
                break;
            }
            memory.seq = event.seq;
            if let Some(hold) = hold.as_ref().filter(|_| event.what == What::Began) {
                began.push((Program::at(&hold.path, &containers), event.at));
            }
            take_event(state, &mut memory, event, hold, &containers).await;
        }
        close_open(&mut memory, now, &fresh.holds);
    }
    for program in take_back(state, &began).await {
        // Somebody let it go on: that it is held again is news.
        let about = format!(":{}", program.name);
        memory.told.retain(|key, _| !key.ends_with(&about));
    }
    for episode in memory.episodes.iter_mut().filter(|e| !e.told) {
        let slow = episode.hold.as_ref().is_some_and(|h| h.kind == Kind::Disk);
        if slow && episode.over.is_none() {
            let left = episode.at + DISK_LASTS_MS - now;
            if left > 0 {
                let left = Duration::from_millis(left as u64);
                soon = Some(soon.map_or(left, |soon: Duration| soon.min(left)));
                continue;
            }
        }
        episode.told = true;
        if slow && episode.over.is_some() {
            continue;
        }
        let key = episode.key();
        let again = memory.told.get(&key);
        if again.is_none_or(|at| !(0..TELL_EVERY_MS).contains(&(now - at))) {
            memory.told.insert(key.clone(), now);
            news.push((key, episode.clone()));
        }
    }
    memory
        .told
        .retain(|_, at| (0..TELL_EVERY_MS).contains(&(now - *at)));
    while memory.episodes.len() > MAX_RECENT {
        memory.episodes.pop_front();
    }
    if memory != before {
        remember(state, &memory).await;
        changed(state);
    }
    *slot = Some(memory);
    drop(slot);
    for (key, episode) in news {
        tell(state, key, &episode).await;
    }
    soon
}

async fn remember(state: &AppState, memory: &Memory) {
    let Ok(raw) = serde_json::to_string(memory) else {
        return;
    };
    if let Err(error) = db::set_setting(&state.db, MEMORY_KEY, &raw).await {
        tracing::warn!(%error, "what overload protection did was not saved");
    }
}

/// Programs somebody let go on, and that took so much that the guard had to
/// hold them again: they are no longer free.
async fn take_back(state: &AppState, began: &[(Program, i64)]) -> Vec<Program> {
    if began.is_empty() {
        return Vec::new();
    }
    let _one = state.overload.shared.choosing.lock().await;
    let mut settings = load(state).await;
    let mut back = Vec::new();
    settings.free.retain(|free| {
        let since = free.until - FREE_MS;
        let held = began
            .iter()
            .any(|(p, at)| *p == free.program && *at > since);
        if held {
            back.push(free.program.clone());
        }
        !held
    });
    if !back.is_empty() {
        let _ = save(state, &settings).await;
    }
    back
}

/// Episodes whose limit is no longer there are over.
fn close_open(memory: &mut Memory, now: i64, holds: &[Hold]) {
    for episode in memory.episodes.iter_mut().filter(|e| e.over.is_none()) {
        let there = |id: u64| holds.iter().any(|hold| hold.id == id);
        if episode.hold.as_ref().is_some_and(|hold| !there(hold.id)) {
            episode.over = Some(Over {
                at: now,
                what: What::Gone,
                by: episode.asked.take(),
            });
        }
    }
}

async fn take_event(
    state: &AppState,
    memory: &mut Memory,
    event: &Event,
    hold: Option<Hold>,
    containers: &Containers,
) {
    if event.what == What::Crowded {
        let mut biggest = Vec::new();
        for (path, bytes) in &event.biggest {
            let label = Program::at(path, containers).label(state).await;
            biggest.push((label, *bytes));
        }
        memory.episodes.push_back(Episode {
            at: event.at,
            hold: None,
            program: None,
            label: String::new(),
            biggest,
            total: event.total,
            told: false,
            asked: None,
            over: None,
        });
        return;
    }
    let Some(hold) = hold else { return };
    let open = memory
        .episodes
        .iter_mut()
        .rev()
        .find(|e| e.over.is_none() && e.hold.as_ref().is_some_and(|h| h.id == hold.id));
    match (event.what, open) {
        (What::Began, _) => {
            let program = Program::at(&hold.path, containers);
            memory.episodes.push_back(Episode {
                at: event.at,
                label: program.label(state).await,
                program: Some(program),
                hold: Some(hold),
                biggest: Vec::new(),
                total: event.total,
                told: false,
                asked: None,
                over: None,
            });
        }
        (what, Some(episode)) => {
            let ended = event.hold.as_ref();
            if let (Some(then), Some(ended)) = (episode.hold.as_mut(), ended) {
                // How it was held in the end, and the most it had.
                (then.way, then.apart) = (ended.way, ended.apart);
                then.culprit = ended.culprit.clone().or(then.culprit.take());
                then.used = then.used.max(ended.used);
            }
            let by = episode.asked.take();
            episode.over = Some(Over {
                at: event.at,
                what,
                by: by.filter(|_| matches!(what, What::Ended | What::Freed | What::Gone)),
            });
            if what == What::Killed {
                episode.told = false;
            }
        }
        _ => {}
    }
}

impl Episode {
    /// What a message is about: the same program and the same shortage.
    fn key(&self) -> String {
        match (&self.program, &self.hold) {
            (Some(program), Some(hold)) => {
                let killed = self.over.as_ref().is_some_and(|o| o.what == What::Killed);
                let what = if killed { "killed" } else { "held" };
                format!("overload:{what}:{:?}:{}", hold.kind, program.name)
            }
            _ => "overload:memory".into(),
        }
    }
}

/// Tells administrators, the ways they chose for alerts. The message in RAST
/// always comes: a program of theirs is held.
async fn tell(state: &AppState, key: String, episode: &Episode) {
    let killed = episode
        .over
        .as_ref()
        .is_some_and(|over| over.what == What::Killed);
    let (title, body) = match &episode.hold {
        None => words::crowded(&episode.biggest, episode.total),
        Some(hold) if killed => words::killed(&episode.label, hold),
        Some(hold) => words::began(&episode.label, hold, episode.total, episode.over.is_some()),
    };
    let object = episode
        .program
        .as_ref()
        .map_or("server", |program| program.name.as_str());
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("overload.limit")
            .anonymous("rast")
            .object("program", object)
            .detail(title.clone())
            .success(),
    )
    .await;
    let event = alerts::Event {
        key,
        kind: alerts::Kind::Firing,
        severity: "warning",
        title,
        body,
        app: deliver::OVERLOAD,
    };
    let mut settings = alerts::load(&state.db).await;
    if settings.enabled {
        state
            .alerts
            .record(std::slice::from_ref(&event), db::now_ms());
    } else {
        settings.email.enabled = false;
    }
    deliver::deliver(state, &settings, &[event], deliver::Audience::Admins).await;
    tell_owner(state, episode).await;
}

/// Somebody whose program stands still in their own terminal wonders why.
async fn tell_owner(state: &AppState, episode: &Episode) {
    let (Some(hold), None) = (&episode.hold, &episode.over) else {
        return;
    };
    let Some(owner) = episode.program.as_ref().and_then(Program::owner) else {
        return;
    };
    let admins = notifications::active_admin_ids(&state.db).await;
    if admins.is_ok_and(|admins| admins.contains(&owner.account)) {
        return;
    }
    let (title, body) = words::to_owner(owner.app, hold, episode.total);
    let note = NewNotification::new(owner.app_id, owner.app, "warning", title)
        .body(body)
        .action(owner.app_id, None);
    notifications::create_for_users(&state.db, &state.events, vec![owner.account], note).await;
}

// ------------------------------------------------------ what people want

/// What an administrator asks for a held program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    /// End the one program; its service goes on.
    End,
    /// Lift the limit and leave the program alone for an hour.
    Free,
    /// Lift the limit and never set one again.
    Never,
    /// Restart the service or the container.
    Restart,
}

pub async fn act(
    state: &AppState,
    admin: &AuthUser,
    ip: &str,
    id: u64,
    action: Action,
) -> AppResult<()> {
    refresh(state).await;
    let hold = state
        .overload
        .state()
        .and_then(|s| s.holds.into_iter().find(|hold| hold.id == id))
        .ok_or(AppError::NotFound("this limit is over already"))?;
    let program = Program::at(&hold.path, &state.overload.containers());
    let label = program.label(state).await;
    let done = carry_out(state, &hold, &program, action).await;
    let name = match action {
        Action::End => "overload.end",
        Action::Free => "overload.free",
        Action::Never => "overload.never",
        Action::Restart => "overload.restart",
    };
    let log = AuditLog::new(name)
        .actor(admin)
        .ip(ip)
        .object("program", program.name.as_str())
        .detail(words::who(&label, hold.culprit.as_ref(), hold.apart));
    let log = match &done {
        Ok(()) => log.success(),
        Err(_) => log.failure(),
    };
    audit::record_with_events(&state.db, &state.events, log).await;
    done?;
    // The guard answers in a moment: the page then shows how it is.
    for _ in 0..25 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        refresh(state).await;
        let held = state.overload.state().map_or(Vec::new(), |s| s.holds);
        if held.iter().all(|h| h.id != id || h.ending) {
            break;
        }
    }
    if let Some(memory) = state.overload.shared.memory.lock().await.as_mut() {
        let episode = memory
            .episodes
            .iter_mut()
            .rev()
            .find(|e| e.hold.as_ref().is_some_and(|h| h.id == id));
        if let Some(episode) = episode {
            let by = Some(admin.username.clone());
            match &mut episode.over {
                Some(over) => over.by = by,
                // A big program takes a while to end.
                None => episode.asked = by,
            }
            remember(state, memory).await;
        }
    }
    changed(state);
    Ok(())
}

async fn carry_out(
    state: &AppState,
    hold: &Hold,
    program: &Program,
    action: Action,
) -> AppResult<()> {
    let order = |wish| {
        let mut pending = lock(&state.overload.shared.pending);
        pending.1 += 1;
        let seq = pending.1;
        pending.0.push(Order {
            seq,
            hold: hold.id,
            wish,
        });
    };
    match action {
        Action::End if !hold.apart => {
            return Err(AppError::bad_request(
                "this program is the service itself: restart it instead",
            ))
        }
        Action::End => order(Wish::End),
        Action::Free => {
            let _one = state.overload.shared.choosing.lock().await;
            let mut settings = load(state).await;
            settings.free.retain(|free| free.program != *program);
            settings.free.truncate(MAX_CHOSEN - 1);
            settings.free.push(Free {
                program: program.clone(),
                until: db::now_ms() + FREE_MS,
            });
            save(state, &settings).await?;
            order(Wish::Free);
        }
        Action::Never => {
            let _one = state.overload.shared.choosing.lock().await;
            let mut settings = load(state).await;
            if settings.never.len() >= MAX_CHOSEN {
                return Err(AppError::bad_request(format!(
                    "the list holds {MAX_CHOSEN} programs: take one off first"
                )));
            }
            if !settings.never.contains(program) {
                settings.never.push(program.clone());
                save(state, &settings).await?;
            }
        }
        Action::Restart => return restart(state, hold, program).await,
    }
    apply(state).await;
    match state.overload.status() {
        Status::On => Ok(()),
        Status::Helper => Err(AppError::unavailable(NEEDS_HELPER)),
        Status::Trouble(why) => Err(AppError::unavailable(why)),
        _ => Err(AppError::unavailable("overload protection is off")),
    }
}

const NEEDS_HELPER: &str =
    "this needs the root helper: turn it on with `sudo rast terminal enable`";

/// A service or a container. Not what somebody started by hand, and not the
/// service all terminals of RAST run in.
fn can_restart(program: &Program) -> bool {
    match program.sort {
        Sort::Container | Sort::Webapp => true,
        Sort::Service => program
            .unit()
            .is_some_and(|unit| unit != "rast-terminal.service"),
        Sort::Account => false,
    }
}

async fn restart(state: &AppState, hold: &Hold, program: &Program) -> AppResult<()> {
    if !can_restart(program) {
        return Err(AppError::bad_request(
            "programs that people started by hand are ended or let go on, not restarted",
        ));
    }
    if let Some(unit) = program.unit() {
        let script = format!(
            "PATH=/usr/sbin:/usr/bin:/sbin:/bin\nsystemctl restart {}\n",
            crate::security::firewall::sh_quote(unit)
        );
        return match run_as_root(&script, 90).await {
            Ok(run) if run.exit_code == Some(0) => Ok(()),
            Ok(run) => {
                let why = run.stderr.trim().lines().next().unwrap_or("").to_string();
                Err(AppError::unavailable(format!(
                    "the service did not restart: {why}"
                )))
            }
            Err(RootError::Off) => Err(AppError::unavailable(NEEDS_HELPER)),
            Err(RootError::Failed(why)) => Err(AppError::unavailable(why)),
        };
    }
    let containers = state.overload.containers();
    let id = containers.keys().find(|id| hold.path.contains(id.as_str()));
    match id {
        Some(id) => state
            .docker
            .call(WorkerRequest::new(WorkerOp::ContainerRestart).ids(vec![id.clone()]))
            .await
            .map(|_| ())
            .map_err(|error| AppError::unavailable(error.to_string())),
        None => Err(AppError::NotFound("this container is gone")),
    }
}

// ----------------------------------------------------------- what it shows

/// What Control Panel → Overload protection shows.
pub async fn view(state: &AppState) -> Value {
    refresh(state).await;
    let settings = load(state).await;
    let runtime = &state.overload;
    let containers = runtime.containers();
    let fresh = runtime.state();
    let mut holds = Vec::new();
    for hold in fresh.iter().flat_map(|s| &s.holds) {
        let program = Program::at(&hold.path, &containers);
        let label = program.label(state).await;
        let mut view = hold_view(hold, &label);
        view["program"] = json!(program);
        view["canEnd"] = json!(hold.apart && !hold.ending);
        view["canRestart"] = json!(can_restart(&program));
        holds.push(view);
    }
    let recent: Vec<Value> = {
        let memory = runtime.shared.memory.lock().await;
        let episodes = memory.iter().flat_map(|m| m.episodes.iter().rev());
        episodes
            .filter(|episode| episode.hold.is_none() || episode.over.is_some())
            .map(|episode| {
                let mut view = match &episode.hold {
                    Some(hold) => hold_view(hold, &episode.label),
                    None => json!({
                        "kind": Kind::Memory,
                        "crowded": true,
                        "biggest": episode.biggest,
                    }),
                };
                view["at"] = json!(episode.at);
                view["total"] = json!(episode.total);
                view["over"] = json!(episode.over);
                view
            })
            .collect()
    };
    let mut never = Vec::new();
    for program in &settings.never {
        never.push(json!({"program": program, "label": program.label(state).await}));
    }
    let mut free = Vec::new();
    for entry in settings.free.iter().filter(|f| f.until > db::now_ms()) {
        let label = entry.program.label(state).await;
        free.push(json!({"program": entry.program, "label": label, "until": entry.until}));
    }
    let (status, detail) = match runtime.status() {
        Status::Helper => ("helper", NEEDS_HELPER.to_string()),
        _ if !settings.enabled => ("off", String::new()),
        // It was started and has not written yet, or has gone.
        Status::On if fresh.is_none() && runtime.hands() == Hands::Root => {
            ("starting", String::new())
        }
        Status::On => ("on", String::new()),
        Status::Starting | Status::Off => ("starting", String::new()),
        Status::Unsupported(why) => ("unsupported", why.to_string()),
        Status::Trouble(why) => ("trouble", why),
    };
    json!({
        "enabled": settings.enabled,
        "status": status,
        "detail": detail,
        // Without it the guard sees memory and processes run out, but not
        // that programs wait for a disk.
        "pressure": fresh.as_ref().is_none_or(|s| s.able.pressure),
        "holds": holds,
        "recent": recent,
        "never": never,
        "free": free,
    })
}

/// The programs of this server, the biggest first, to choose one that is
/// never limited. What is left alone anyway is not listed.
pub async fn programs(state: &AppState) -> Value {
    learn_containers(state).await;
    let containers = state.overload.containers();
    let found = tokio::task::spawn_blocking(|| {
        let mut kernel = Kernel::new("/proc", "/sys/fs/cgroup");
        let mut programs = World::programs(&mut kernel);
        programs.retain(|program| !exempt::always(&program.path));
        programs
    })
    .await
    .unwrap_or_default();
    let mut memory: HashMap<Program, u64> = HashMap::new();
    for one in found {
        *memory
            .entry(Program::at(&one.path, &containers))
            .or_default() += one.memory;
    }
    let mut programs: Vec<(Program, u64)> = memory.into_iter().collect();
    programs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.name.cmp(&b.0.name)));
    programs.truncate(MAX_CHOSEN);
    let mut items = Vec::new();
    for (program, memory) in programs {
        let label = program.label(state).await;
        items.push(json!({"program": program, "label": label, "memory": memory}));
    }
    json!({ "items": items })
}

fn hold_view(hold: &Hold, label: &str) -> Value {
    json!({
        "id": hold.id,
        "label": label,
        "who": words::who(label, hold.culprit.as_ref(), hold.apart),
        "kind": hold.kind,
        "way": hold.way,
        "since": hold.since,
        "used": hold.used,
        "limit": hold.limit,
        "processes": hold.culprit.as_ref().map_or(0, |c| c.processes),
        "ending": hold.ending,
    })
}
