//! `rast overload guard`: the program of `rast-overload.service`.
//!
//! One small process that keeps running when nothing else on the server does:
//! its memory is locked, it starts no programs and waits for no disk. It
//! looks at the server ([`Kernel`]), lets [`Engine`] decide, and tells RAST
//! what it did in [`STATE_FILE`]. SIGHUP makes it read [`ORDERS_FILE`] again;
//! SIGTERM ends it, and with it every limit it set, unless a newer guard
//! takes over ([`HANDOVER_FILE`]).

use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{
    engine::{undo, Engine, Held},
    kernel::Kernel,
    types::{
        Able, Event, Hold, Orders, State, Way, What, FILE_CAP, FORMAT, HANDOVER_FILE, HOLDS_FILE,
        ORDERS_FILE, RUN_DIR, STARTS_FILE, STATE_FILE, STILL_FILE,
    },
    words,
};

/// The state is written again this often without news, so that RAST knows
/// the guard is there.
const SIGN_OF_LIFE: f64 = 60.0;
/// A handover counts this long.
const HANDOVER: Duration = Duration::from_secs(60);

/// The guard's notes name every process it paused.
const NOTES_CAP: u64 = 16 * 1024 * 1024;

static END: AtomicBool = AtomicBool::new(false);
static READ_ORDERS: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(signal: libc::c_int) {
    if signal == libc::SIGHUP {
        READ_ORDERS.store(true, Ordering::Relaxed);
    } else {
        END.store(true, Ordering::Relaxed);
    }
}

/// A line for the journal. It must never wait for the journal, which may be
/// one of the programs that wait for memory: what does not fit is left out.
fn log(line: &str) {
    let _ = std::io::stderr().write_all(format!("{line}\n").as_bytes());
}

fn never_wait_for_the_journal() {
    // SAFETY: plain flags of an open descriptor.
    unsafe {
        let flags = libc::fcntl(libc::STDERR_FILENO, libc::F_GETFL);
        if flags >= 0 {
            libc::fcntl(libc::STDERR_FILENO, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
    }
}

/// The processes of a paused program, for whoever wonders why it stands still.
fn number(hold: &Hold) -> String {
    match &hold.culprit {
        Some(it) if it.processes > 1 => {
            format!(" (process {} and {} more)", it.pid, it.processes - 1)
        }
        Some(it) => format!(" (process {})", it.pid),
        None => String::new(),
    }
}

/// An event as the journal tells it.
fn line(event: &Event) -> String {
    let who = event.hold.as_ref().map_or(String::new(), |hold| {
        words::who(&hold.path, hold.culprit.as_ref(), hold.apart)
    });
    match (event.what, &event.hold) {
        (What::Began, Some(hold)) => {
            let title = words::began(&hold.path, hold, event.total, false).0;
            format!("{title}{}", number(hold))
        }
        (What::Began, None) => String::new(),
        (What::Eased, _) => format!("{who} goes on without a limit"),
        (What::Gone, _) => format!("{who} is gone"),
        (What::Killed, _) => format!("the kernel ended a process of {who} at its limit"),
        (What::Freed, _) => format!("{who} goes on: an administrator let it"),
        (What::Ended, _) => format!("{who} was ended by an administrator"),
        (What::Crowded, _) => words::crowded(&event.biggest, event.total).1,
    }
}

fn listen_to_signals() {
    for signal in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only stores to an atomic. No SA_RESTART: the
        // sleep ends early.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_signal as *const () as libc::sighandler_t;
            libc::sigemptyset(&mut action.sa_mask);
            libc::sigaction(signal, &action, std::ptr::null_mut());
        }
    }
}

/// Keeps what the guard uses in memory, however short that gets: only pages
/// it touches, not the whole program.
fn stay_in_memory() {
    // SAFETY: mlockall takes flags only.
    let locked =
        unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE | libc::MCL_ONFAULT) };
    if locked != 0 {
        log("the guard's memory could not be locked");
    }
}

/// Seconds since the server started, its sleep included.
fn since_boot() -> f64 {
    // SAFETY: clock_gettime fills the struct.
    let time = unsafe {
        let mut time: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut time);
        time
    };
    time.tv_sec as f64 + time.tv_nsec as f64 / 1e9
}

fn wall_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| i64::try_from(since.as_millis()).unwrap_or(0))
}

/// Sleeps, or less when a signal came.
fn sleep(seconds: f64) {
    if END.load(Ordering::Relaxed) || READ_ORDERS.load(Ordering::Relaxed) {
        return;
    }
    let time = Duration::from_secs_f64(seconds.clamp(0.05, 60.0));
    let time = libc::timespec {
        tv_sec: time.as_secs() as libc::time_t,
        tv_nsec: time.subsec_nanos() as libc::c_long,
    };
    // SAFETY: a valid time; the rest after a signal is not needed.
    unsafe {
        libc::nanosleep(&time, std::ptr::null_mut());
    }
}

/// The guard's own notes: what it needs to undo its limits.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Notes {
    format: u32,
    seq: u64,
    done: u64,
    held: Vec<Held>,
}

fn read(path: &Path, most: u64) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?
        .take(most + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= most).then_some(bytes)
}

/// Replaces a file in one step.
fn replace(dir: &Path, name: &str, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let temporary = dir.join(format!("{name}.new"));
    let _ = fs::remove_file(&temporary);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(mode)
        .open(&temporary)?;
    file.write_all(bytes)?;
    file.set_permissions(fs::Permissions::from_mode(mode))?;
    fs::rename(&temporary, dir.join(name))
}

/// So many starts in two minutes, and none of them ended as it should: what
/// the guard took over may be the reason.
const FAILS: usize = 4;

/// Counts the starts of the last two minutes, this one included.
fn starts(dir: &Path) -> usize {
    let now = since_boot();
    let before = read(&dir.join(STARTS_FILE), 64 * 1024).unwrap_or_default();
    let mut starts: Vec<f64> = String::from_utf8_lossy(&before)
        .lines()
        .filter_map(|line| line.parse().ok())
        .filter(|at| (0.0..120.0).contains(&(now - at)))
        .collect();
    starts.push(now);
    let lines: Vec<String> = starts.iter().map(f64::to_string).collect();
    let _ = replace(dir, STARTS_FILE, lines.join("\n").as_bytes(), 0o600);
    starts.len()
}

struct Guard {
    dir: PathBuf,
    build: String,
    able: Able,
    started_at: i64,
    engine: Engine,
    kernel: Kernel,
    written: f64,
    /// The last event in the journal.
    logged: u64,
    /// The limits whose program stands still, as the journal knows them.
    paused: HashSet<u64>,
}

impl Guard {
    fn start(dir: &Path, build: &str, mut kernel: Kernel) -> Self {
        kernel.note_still(dir.join(STILL_FILE));
        let bytes = read(&dir.join(HOLDS_FILE), NOTES_CAP).unwrap_or_default();
        let notes: Option<Notes> = serde_json::from_slice(&bytes)
            .ok()
            .filter(|notes: &Notes| notes.format == FORMAT);
        if let (None, Ok(notes)) = (&notes, serde_json::from_slice(&bytes)) {
            log("the notes of the guard before are not understood: its limits are lifted");
            undo(&mut kernel, &notes);
        }
        let events = read(&dir.join(STATE_FILE), FILE_CAP)
            .and_then(|bytes| serde_json::from_slice::<State>(&bytes).ok())
            .map(|state| state.events)
            .unwrap_or_default();
        let able = Able {
            memory: kernel.has_limits(),
            pressure: kernel.has_pressure(),
        };
        // Without notes the numbers start above every one given before, so
        // that RAST does not take new events for old ones.
        let seq = notes.as_ref().map_or(wall_ms().max(0) as u64, |n| n.seq);
        let mut engine = Engine::new(Orders::default(), seq);
        if let Some(notes) = notes {
            engine.done = notes.done;
            engine.adopt(&mut kernel, notes.held, events);
        }
        if starts(dir) >= FAILS {
            log("the guard ended again and again: it lifts every limit and starts afresh");
            engine.release(&mut kernel);
        }
        let paused = engine.held.iter().filter(|h| h.hold.way == Way::Paused);
        let paused = paused.map(|h| h.hold.id).collect();
        let mut guard = Self {
            dir: dir.to_path_buf(),
            build: build.to_string(),
            able,
            started_at: wall_ms(),
            engine,
            kernel,
            written: f64::MIN,
            logged: seq,
            paused,
        };
        let _ = fs::remove_file(dir.join(HANDOVER_FILE));
        guard.orders();
        guard
    }

    fn orders(&mut self) {
        let Some(bytes) = read(&self.dir.join(ORDERS_FILE), FILE_CAP) else {
            return;
        };
        match Orders::parse(&bytes) {
            Ok(orders) => self.engine.follow(&mut self.kernel, orders),
            Err(why) => log(&format!("the guard's orders are not used: {why}")),
        }
    }

    fn write(&mut self, now: f64) {
        if !self.engine.take_changed() && now - self.written < SIGN_OF_LIFE {
            return;
        }
        self.written = now;
        for event in &self.engine.events {
            if event.seq > self.logged {
                self.logged = event.seq;
                log(&line(event));
                if let Some(hold) = &event.hold {
                    // Said with the event.
                    if event.what == What::Began && hold.way == Way::Paused {
                        self.paused.insert(hold.id);
                    } else if event.what != What::Began {
                        self.paused.remove(&hold.id);
                    }
                }
            }
        }
        self.log_pauses();
        let notes = Notes {
            format: FORMAT,
            seq: self.engine.seq,
            done: self.engine.done,
            held: self.engine.held.clone(),
        };
        let state = State {
            format: FORMAT,
            build: self.build.clone(),
            started_at: self.started_at,
            able: self.able,
            holds: self.engine.shown(),
            events: self.engine.events.iter().cloned().collect(),
            done: self.engine.done,
        };
        // The notes first: they are what undoes a limit.
        for (name, bytes, mode) in [
            (HOLDS_FILE, serde_json::to_vec(&notes), 0o600),
            (STATE_FILE, serde_json::to_vec(&state), 0o640),
        ] {
            let written = bytes
                .map_err(std::io::Error::other)
                .and_then(|bytes| replace(&self.dir, name, &bytes, mode));
            if let Err(error) = written {
                log(&format!("the guard could not write {name}: {error}"));
            }
        }
    }

    /// A program under its limit stands still from time to time.
    fn log_pauses(&mut self) {
        let mut paused = HashSet::new();
        for hold in self.engine.held.iter().map(|h| &h.hold) {
            let who = || words::who(&hold.path, hold.culprit.as_ref(), hold.apart);
            let (now, before) = (hold.way == Way::Paused, self.paused.contains(&hold.id));
            if now {
                paused.insert(hold.id);
            }
            if now && !before {
                log(&format!("RAST paused {}{}", who(), number(hold)));
            } else if before && !now && !hold.ending {
                log(&format!("{} runs again, under its limit", who()));
            }
        }
        self.paused = paused;
    }

    fn handed_over(&self) -> bool {
        fs::metadata(self.dir.join(HANDOVER_FILE))
            .and_then(|meta| meta.modified())
            .is_ok_and(|at| at.elapsed().unwrap_or_default() < HANDOVER)
    }

    fn run(mut self) {
        while !END.load(Ordering::Relaxed) {
            let now = since_boot();
            if READ_ORDERS.swap(false, Ordering::Relaxed) {
                self.orders();
            }
            let wait = if self.able.memory {
                self.engine.tick(&mut self.kernel, now, wall_ms())
            } else {
                SIGN_OF_LIFE
            };
            self.write(now);
            sleep(wait);
        }
        if !self.handed_over() {
            self.engine.release(&mut self.kernel);
        }
        self.write(f64::MAX);
        let _ = fs::remove_file(self.dir.join(STARTS_FILE));
    }
}

/// Runs until the unit stops.
pub fn run(build: &str) -> i32 {
    let dir = Path::new(RUN_DIR);
    if !dir.is_dir() {
        log(&format!(
            "{RUN_DIR} is missing: RAST starts the guard itself"
        ));
        return 1;
    }
    never_wait_for_the_journal();
    listen_to_signals();
    stay_in_memory();
    let mut kernel = Kernel::new("/proc", "/sys/fs/cgroup");
    if let Err(error) = kernel.write_aside() {
        log(&format!("the guard cannot start a thread: {error}"));
        return 1;
    }
    Guard::start(dir, build, kernel).run();
    // The last limits are written by the other thread.
    std::thread::sleep(Duration::from_millis(200));
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overload::kernel::tests::server;

    const NGINX: &str = "system.slice/nginx.service";

    /// What a guard of today notes about a ceiling, a pause and a slowed disk.
    const TODAY: &str = r#"{"format":1,"seq":7,"done":2,"held":[{
        "hold":{"id":7,"path":"system.slice/nginx.service","kind":"memory","way":"paused",
            "since":1798477750282,"culprit":{"name":"hog","pid":41,"processes":1},"apart":true,
            "used":3000,"limit":4000,"ending":false},
        "cgroup":CGROUP,"shown":true,"before":{"memory.high":"9000"},
        "ours":{"memory.high":{"value":"4000","at":1.5,"earlier":[]}},
        "stage":{"paused":{"since":1.0,"until":9000000000.0}},
        "family":[{"pid":41,"started":4100}],"niceness":0,"calm":null,
        "memory":{"room":0,"pressed":true},
        "disk":{"measured":[],"share":0.0,"others":0.0,"tries":0,"faster":false,"idle":null}}]}"#;

    /// The notes of a guard before, and what the next one makes of them.
    fn started(notes: &str, starts: usize) -> (tempfile::TempDir, Guard) {
        use std::os::unix::fs::MetadataExt;
        let (dir, _) = server();
        let unit = dir.path().join("cg").join(NGINX);
        fs::write(unit.join("memory.high"), "4000").unwrap();
        let id = fs::metadata(&unit).unwrap().ino().to_string();
        let run = dir.path().join("run");
        fs::create_dir(&run).unwrap();
        fs::write(run.join(HOLDS_FILE), notes.replace("CGROUP", &id)).unwrap();
        let mut guard = None;
        for _ in 0..starts {
            let kernel = Kernel::new(dir.path().join("proc"), dir.path().join("cg"));
            guard = Some(Guard::start(&run, "test", kernel));
        }
        (dir, guard.unwrap())
    }

    fn high(dir: &tempfile::TempDir) -> String {
        fs::read_to_string(dir.path().join("cg").join(NGINX).join("memory.high")).unwrap()
    }

    #[test]
    fn the_next_guard_takes_todays_notes_over() {
        // A guard that no longer reads this would forget a paused program:
        // add fields with a default.
        let (dir, guard) = started(TODAY, 1);
        assert_eq!(guard.engine.held.len(), 1);
        assert_eq!(guard.engine.shown()[0].id, 7);
        assert_eq!(guard.paused, HashSet::from([7]));
        assert_eq!(high(&dir), "4000");
    }

    #[test]
    fn notes_that_are_not_understood_are_undone() {
        for notes in [
            TODAY.replace("\"format\":1", "\"format\":2"),
            TODAY.replace("\"stage\":{", "\"stage\":{\"later\":1,"),
        ] {
            let (dir, guard) = started(&notes, 1);
            assert!(guard.engine.held.is_empty());
            assert_eq!(high(&dir), "9000", "as before the limit");
        }
        let (dir, guard) = started("{", 1);
        assert!(guard.engine.held.is_empty());
        assert!(guard.engine.seq > 1_700_000_000_000, "above all before");
        assert_eq!(high(&dir), "4000");
    }

    #[test]
    fn a_guard_that_fails_again_and_again_lets_go() {
        let (dir, guard) = started(TODAY, FAILS - 1);
        assert_eq!(guard.engine.held.len(), 1);
        assert_eq!(high(&dir), "4000");
        let (dir, guard) = started(TODAY, FAILS);
        assert!(guard.engine.held.is_empty());
        assert_eq!(high(&dir), "9000");
    }
}
