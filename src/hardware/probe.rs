//! The helper's side of the probe: device node checks, the `Runner` that
//! starts transient units with `systemd-run`, the budget, one probe at a
//! time, and the merged answer (`docs/BROWSER-DESIGN.md` §15.4, §15.5).
//!
//! The root helper opens no device and loads no vendor library: GStreamer,
//! NVML and the V4L2 ioctls run in units with `DynamicUser`, no network and
//! only their own device nodes (`video::unit_argv`). Stdout is never
//! logged; logs hold counts and durations.

use std::{
    fs,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Condvar, Mutex, OnceLock},
    thread::JoinHandle,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use super::{
    detect::{read_text, Inventory, READ_CAP},
    inspect::{merge_v4l2, NvmlReport, V4l2Answer, V4l2Info, INSPECT_FORMAT},
    nvidia_dir::{self, DataDir},
    video::{self, Api, Failure, Unit, UnitOutput, VideoResult, HEAD_CAP, STDERR_CAP},
    Memory, PROBE_FORMAT,
};

/// The whole probe gets this long; what is left after it is `skipped`.
pub const BUDGET: Duration = Duration::from_secs(120);
/// At most this many units per probe.
pub const MAX_UNITS: usize = 48;
/// The helper waits this long for `systemd-run`, then stops the unit.
pub const UNIT_WAIT: Duration = Duration::from_secs(20);
/// `systemctl stop` gets this long before it is killed.
const STOP_WAIT: Duration = Duration::from_secs(5);
const SYSTEMCTL: &str = "/usr/bin/systemctl";
const NO_TOOL: &str = "unconfirmed: no encoder tool installed (gstreamer1.0-tools)";

// ------------------------------------------------------ device nodes

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    Render(u32),
    Video(u32),
    Nvidia(u32),
    NvidiaCtl,
    NvidiaUvm,
}

fn parse_node(path: &str) -> Option<NodeKind> {
    if !video::valid_node(path) {
        return None;
    }
    let number = |prefix: &str| path.strip_prefix(prefix)?.parse::<u32>().ok();
    if let Some(n) = number("/dev/dri/renderD") {
        return Some(NodeKind::Render(n));
    }
    if let Some(n) = number("/dev/video") {
        return Some(NodeKind::Video(n));
    }
    match path {
        "/dev/nvidiactl" => Some(NodeKind::NvidiaCtl),
        "/dev/nvidia-uvm" => Some(NodeKind::NvidiaUvm),
        _ => number("/dev/nvidia").map(NodeKind::Nvidia),
    }
}

/// The major of a `st_rdev` (glibc's encoding).
pub(crate) fn dev_major(rdev: u64) -> u32 {
    (((rdev >> 8) & 0xfff) | ((rdev >> 32) & !0xfff)) as u32
}

/// The minor of a `st_rdev`.
pub(crate) fn dev_minor(rdev: u64) -> u32 {
    ((rdev & 0xff) | ((rdev >> 12) & !0xff)) as u32
}

const S_IFMT: u32 = 0o170000;
const S_IFCHR: u32 = 0o020000;

/// A character device with the expected major (and minor): DRM 226, V4L2
/// 81, NVIDIA 195 (`nvidia-uvm` may have any major). Render and video
/// nodes must also have the `rdev` their sysfs `dev` names.
fn verify(mode: u32, rdev: u64, kind: NodeKind, sysfs: Option<(u32, u32)>) -> Result<(), String> {
    if mode & S_IFMT != S_IFCHR {
        return Err("not a character device".to_string());
    }
    let (major, minor) = (dev_major(rdev), dev_minor(rdev));
    let (expect_major, expect_minor) = match kind {
        NodeKind::Render(_) => (Some(226), None),
        NodeKind::Video(_) => (Some(81), None),
        NodeKind::Nvidia(n) => (Some(195), Some(n)),
        NodeKind::NvidiaCtl => (Some(195), Some(255)),
        NodeKind::NvidiaUvm => (None, None),
    };
    if expect_major.is_some_and(|m| m != major) {
        return Err(format!(
            "major {major} is not the expected {}",
            expect_major.unwrap_or(0)
        ));
    }
    if expect_minor.is_some_and(|m| m != minor) {
        return Err("unexpected minor number".to_string());
    }
    if matches!(kind, NodeKind::Render(_) | NodeKind::Video(_)) {
        match sysfs {
            Some(pair) if pair == (major, minor) => {}
            Some(_) => return Err("sysfs names another device".to_string()),
            None => return Err("sysfs does not name the device".to_string()),
        }
    }
    Ok(())
}

/// `lstat` (links are refused) and `verify`.
fn check_path(path: &Path, kind: NodeKind, sysfs: Option<(u32, u32)>) -> Result<(), String> {
    let meta = fs::symlink_metadata(path).map_err(|_| "the node is missing".to_string())?;
    verify(meta.mode(), meta.rdev(), kind, sysfs)
}

/// The `dev` attribute of a render or video node: `226:128`.
fn sysfs_dev(root: &Path, kind: NodeKind) -> Option<(u32, u32)> {
    let file = match kind {
        NodeKind::Render(n) => root.join(format!("sys/class/drm/renderD{n}/dev")),
        NodeKind::Video(n) => root.join(format!("sys/class/video4linux/video{n}/dev")),
        _ => return None,
    };
    let text = read_text(&file, READ_CAP)?;
    let (major, minor) = text.trim().split_once(':')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// How `/dev` nodes are checked.
#[derive(Debug, Clone)]
pub enum DevCheck {
    /// Production: `lstat` on the real node.
    Real,
    /// Tests: an empty regular file at `<root>/dev/…` stands in for the node.
    #[cfg(test)]
    Fixture(PathBuf),
}

impl DevCheck {
    /// Whether `node` is one the probe may bind into a unit.
    pub fn check(&self, root: &Path, node: &str) -> Result<(), String> {
        let kind = parse_node(node).ok_or_else(|| "not a device node RAST probes".to_string())?;
        match self {
            DevCheck::Real => check_path(Path::new(node), kind, sysfs_dev(root, kind)),
            #[cfg(test)]
            DevCheck::Fixture(fixture) => {
                let path = fixture.join(node.trim_start_matches('/'));
                let meta =
                    fs::symlink_metadata(&path).map_err(|_| "the node is missing".to_string())?;
                if meta.is_file() {
                    Ok(())
                } else {
                    Err("not a fixture node".to_string())
                }
            }
        }
    }
}

// --------------------------------------------------------- own binary

/// Owned by root and not writable by group or others.
fn binary_ok(uid: u32, mode: u32) -> Result<(), String> {
    if uid != 0 {
        return Err("RAST's binary is not owned by root".to_string());
    }
    if mode & 0o022 != 0 {
        return Err("RAST's binary is writable by group or others".to_string());
    }
    Ok(())
}

/// Every folder above the binary: the (uid, mode) pairs from the binary's
/// parent up to `/` must all pass [`binary_ok`], or a user could swap the
/// binary by renaming a folder.
fn parents_ok(chain: &[(u32, u32)]) -> Result<(), String> {
    for &(uid, mode) in chain {
        if uid != 0 {
            return Err("a folder above RAST's binary is not owned by root".to_string());
        }
        if mode & 0o022 != 0 {
            return Err("a folder above RAST's binary is writable by group or others".to_string());
        }
    }
    Ok(())
}

/// `/proc/self/exe`'s target, when it is a regular file owned by root and
/// not writable by group or others, in folders that are too. The units that run RAST's own binary
/// use this path; anything else is refused.
///
/// A deploy replaces `/usr/local/bin/rast` while the root helper keeps
/// running the old file, so the link then reads `/usr/local/bin/rast
/// (deleted)`: the units use the file now at that path, after the same
/// checks.
pub fn own_binary() -> Result<PathBuf, String> {
    let path =
        fs::read_link("/proc/self/exe").map_err(|_| "RAST's binary path is unknown".to_string())?;
    checked_binary(&replaced_in_place(path))
}

/// `/proc/self/exe` of a replaced binary ends in " (deleted)".
pub(crate) fn replaced_in_place(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(stripped) => PathBuf::from(stripped),
        None => path,
    }
}

pub(crate) fn checked_binary(path: &Path) -> Result<PathBuf, String> {
    if !path.is_absolute() {
        return Err("RAST's binary path is not absolute".to_string());
    }
    let meta = fs::symlink_metadata(path).map_err(|_| "RAST's binary is missing".to_string())?;
    if !meta.is_file() {
        return Err("RAST's binary is not a regular file".to_string());
    }
    binary_ok(meta.uid(), meta.mode())?;
    let real = fs::canonicalize(path).map_err(|_| "RAST's binary is missing".to_string())?;
    let mut chain = Vec::new();
    for dir in real.ancestors().skip(1) {
        let meta = fs::metadata(dir)
            .map_err(|_| "a folder above RAST's binary is unreadable".to_string())?;
        chain.push((meta.uid(), meta.mode()));
    }
    parents_ok(&chain)?;
    Ok(path.to_path_buf())
}

// ------------------------------------------------------------- Runner

/// Runs one transient unit and reports what it produced.
pub trait Runner: Send + Sync {
    fn run(&self, unit: &Unit) -> UnitOutput;
}

/// Starts units with `/usr/bin/systemd-run`, by absolute path, without a
/// shell. A unit that outlives its wait is killed and stopped, so no
/// `rast-hwprobe-*` unit is left behind.
pub struct SystemdRunner;

fn drain_head(mut reader: impl Read + Send + 'static) -> JoinHandle<(u64, Vec<u8>)> {
    std::thread::spawn(move || {
        let (mut total, mut head) = (0u64, Vec::new());
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            total += n as u64;
            if head.len() < HEAD_CAP {
                let take = n.min(HEAD_CAP - head.len());
                head.extend_from_slice(&buf[..take]);
            }
        }
        (total, head)
    })
}

fn drain_tail(mut reader: impl Read + Send + 'static) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut tail: Vec<u8> = Vec::new();
        let mut buf = [0u8; 16 * 1024];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            tail.extend_from_slice(&buf[..n]);
            if tail.len() > 2 * STDERR_CAP {
                tail.drain(..tail.len() - STDERR_CAP);
            }
        }
        if tail.len() > STDERR_CAP {
            tail.drain(..tail.len() - STDERR_CAP);
        }
        tail
    })
}

fn stop_unit(name: &str) {
    let _ = Command::new(SYSTEMCTL)
        .args(["stop", "--no-block", &format!("{name}.service")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let spawned = Command::new(SYSTEMCTL)
        .args(["stop", &format!("{name}.service")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(mut child) = spawned {
        // A stalled systemd must not hang the probe.
        let began = Instant::now();
        while matches!(child.try_wait(), Ok(None)) {
            if began.elapsed() >= STOP_WAIT {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Runner for SystemdRunner {
    fn run(&self, unit: &Unit) -> UnitOutput {
        let started = Instant::now();
        let failed = |message: &str| UnitOutput {
            stderr_tail: message.as_bytes().to_vec(),
            ms: started.elapsed().as_millis() as u64,
            ..UnitOutput::default()
        };
        let argv = match video::unit_argv(unit) {
            Ok(argv) => argv,
            Err(what) => return failed(&format!("refused: {what}")),
        };
        let spawned = Command::new(&argv[0])
            .args(&argv[1..])
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(_) => return failed("systemd-run could not start"),
        };
        let out = child.stdout.take().map(drain_head);
        let err = child.stderr.take().map(drain_tail);

        let mut timed_out = false;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if started.elapsed() >= UNIT_WAIT => {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    stop_unit(&unit.name);
                    break None;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    stop_unit(&unit.name);
                    break None;
                }
            }
        };
        let (bytes, head) = out.and_then(|h| h.join().ok()).unwrap_or_default();
        let stderr_tail = err.and_then(|h| h.join().ok()).unwrap_or_default();
        let ms = started.elapsed().as_millis() as u64;
        let exit = status.and_then(|s| s.code());
        // `RuntimeMaxSec` ends a unit with a signal or a failed result: a
        // run that nears its limit without success timed out.
        let limit = if unit.inspect {
            video::INSPECT_RUNTIME_SECS
        } else {
            video::TEST_RUNTIME_SECS
        };
        if status.is_some() && exit != Some(0) && ms + 500 >= limit * 1000 {
            timed_out = true;
        }
        UnitOutput {
            exit,
            bytes,
            head,
            stderr_tail,
            ms,
            timed_out,
        }
    }
}

// ------------------------------------------------------------- answer

/// The tools found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tools {
    pub gstreamer: Option<String>,
}

/// What the helper answers (the part after `"ok":true` of §15.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Answer {
    pub ok: bool,
    pub format: u32,
    /// `done`, `no-tool` or `failed`.
    pub state: String,
    pub message: Option<String>,
    pub started_at: u64,
    pub finished_at: u64,
    pub tools: Tools,
    pub nvml: Option<NvmlReport>,
    pub v4l2: Vec<V4l2Info>,
    pub video: Vec<VideoResult>,
    pub units: u32,
    pub skipped: u32,
}

/// A name part that two probes never share, even in the same second: the
/// second, the pid and a counter, in fixed-width hex (14 characters, within
/// `valid_unit_name`'s 16).
fn scan_id(started_ms: u64) -> String {
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!(
        "{:08x}{:04x}{:02x}",
        (started_ms / 1000) & 0xffff_ffff,
        std::process::id() & 0xffff,
        n & 0xff
    )
}

/// A string from inside a unit: no control characters, at most
/// `ERROR_CAP` characters.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(video::ERROR_CAP)
        .collect()
}

fn clean_opt(text: &mut Option<String>) {
    if let Some(t) = text {
        *t = clean(t);
    }
}

fn clean_nvml(mut report: NvmlReport) -> NvmlReport {
    clean_opt(&mut report.driver_version);
    clean_opt(&mut report.nvml_version);
    clean_opt(&mut report.cuda_version);
    clean_opt(&mut report.error);
    report.gpus.truncate(32);
    for gpu in &mut report.gpus {
        clean_opt(&mut gpu.pci_address);
        clean_opt(&mut gpu.name);
    }
    report
}

fn clean_v4l2(mut nodes: Vec<V4l2Info>) -> Vec<V4l2Info> {
    nodes.truncate(32);
    for info in &mut nodes {
        info.node = clean(&info.node);
        clean_opt(&mut info.card);
        clean_opt(&mut info.driver);
        info.encodes = info.encodes.iter().take(32).map(|c| clean(c)).collect();
        info.decodes = info.decodes.iter().take(32).map(|c| clean(c)).collect();
    }
    nodes
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl Answer {
    fn empty(state: &str, message: Option<String>, started_at: u64) -> Self {
        Self {
            ok: true,
            format: PROBE_FORMAT,
            state: state.to_string(),
            message,
            started_at,
            finished_at: now_ms(),
            tools: Tools::default(),
            nvml: None,
            v4l2: Vec::new(),
            video: Vec::new(),
            units: 0,
            skipped: 0,
        }
    }

    fn failed(message: &str) -> Self {
        Self::empty("failed", Some(message.to_string()), now_ms())
    }
}

/// `GStreamer 1.28.2` on the second line of `gst-launch-1.0 --version`.
fn gstreamer_version(stdout: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stdout);
    let mut lines = text.lines();
    let first = lines.next().unwrap_or_default();
    let version = lines
        .next()
        .and_then(|l| l.strip_prefix("GStreamer "))
        .map(str::trim)
        .or_else(|| first.rsplit(' ').next())?;
    let clean = !version.is_empty()
        && version.len() <= 32
        && version.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    clean.then(|| version.to_string())
}

// ------------------------------------------------------------- Prober

#[derive(Default)]
struct GateState {
    running: bool,
    /// The skip list of the probe that runs (sorted, without repeats).
    skip: Vec<String>,
    epoch: u64,
    /// Where the running probe puts its answer: a caller that waits for it
    /// keeps its own handle, so a later probe with another list that ends
    /// before the caller wakes cannot hand it the wrong answer.
    answer: Option<Arc<OnceLock<Arc<Answer>>>>,
    /// Callers waiting for the running probe; tests wait on it instead of
    /// sleeping.
    #[cfg(test)]
    waiting: usize,
}

/// Lets one probe run at a time; a caller that arrives during a probe
/// with the same skip list waits for it and gets its answer. A caller with
/// another list waits for the probe to end and runs its own, so a device in
/// use is never tested for it and a Rescan with nothing in use gets every
/// result.
#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    done: Condvar,
}

/// Ends a probe even when it panics.
struct Running<'a> {
    gate: &'a Gate,
    slot: Arc<OnceLock<Arc<Answer>>>,
    answer: Option<Arc<Answer>>,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        state.running = false;
        state.epoch += 1;
        state.answer = None;
        let _ = self.slot.set(
            self.answer
                .take()
                .unwrap_or_else(|| Arc::new(Answer::failed("the probe stopped unexpectedly"))),
        );
        self.gate.done.notify_all();
    }
}

pub struct Prober {
    root: PathBuf,
    runner: Box<dyn Runner>,
    dev: DevCheck,
    own: Box<dyn Fn() -> Result<PathBuf, String> + Send + Sync>,
    budget_ms: u64,
    max_units: usize,
    gate: Gate,
    /// RAST's data folder, with the account that must own its NVIDIA library
    /// folders: where the probe looks for and cleans up the libraries RAST
    /// downloaded (`docs/BROWSER-DESIGN.md` §17.18.7).
    folder: Option<DataDir>,
}

/// The counters of one probe.
struct Session {
    scan: String,
    units: usize,
    spent_ms: u64,
    /// RAST's own binary, checked at the start of this probe.
    own: Result<PathBuf, String>,
    /// RAST's NVIDIA library folder for NVENC units, when its walk passed at
    /// the start of this probe and the system lacks a library it holds.
    library_dir: Option<String>,
}

impl Prober {
    /// The production prober: root `/`, `systemd-run`, real device checks
    /// and `/proc/self/exe` as RAST's own binary.
    pub fn system() -> Self {
        let folder = crate::config::Config::load(None)
            .ok()
            .map(|config| DataDir::production(config.data_dir));
        Self::with_own(
            PathBuf::from("/"),
            Box::new(SystemdRunner),
            DevCheck::Real,
            Box::new(own_binary),
        )
        .with_folder(folder)
    }

    /// Looks for RAST's NVIDIA library folder in this data folder.
    pub fn with_folder(mut self, folder: Option<DataDir>) -> Self {
        self.folder = folder;
        self
    }

    pub fn new(
        root: PathBuf,
        runner: Box<dyn Runner>,
        dev: DevCheck,
        own: Result<PathBuf, String>,
    ) -> Self {
        Self::with_own(root, runner, dev, Box::new(move || own.clone()))
    }

    /// `own` runs at the start of every probe, so a binary swapped while
    /// the helper runs is checked again.
    fn with_own(
        root: PathBuf,
        runner: Box<dyn Runner>,
        dev: DevCheck,
        own: Box<dyn Fn() -> Result<PathBuf, String> + Send + Sync>,
    ) -> Self {
        Self {
            root,
            runner,
            dev,
            own,
            budget_ms: BUDGET.as_millis() as u64,
            max_units: MAX_UNITS,
            gate: Gate::default(),
            folder: None,
        }
    }

    /// Runs one probe, or waits for the one that runs and returns its
    /// answer.
    pub fn run(&self) -> Arc<Answer> {
        self.run_skipping(&[])
    }

    /// [`Self::run`] without the test encodes of the devices in `skip`
    /// (PCI addresses and V4L2 node names). The listed devices still show
    /// in the inventory and the V4L2 query; only their tests are left out.
    pub fn run_skipping(&self, skip: &[String]) -> Arc<Answer> {
        let mut skip = skip.to_vec();
        skip.sort();
        skip.dedup();
        let mut state = self.gate.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.running {
            let epoch = state.epoch;
            let same = state.skip == skip;
            let slot = state.answer.clone();
            #[cfg(test)]
            {
                state.waiting += 1;
            }
            while state.running && state.epoch == epoch {
                state = self
                    .gate
                    .done
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
            #[cfg(test)]
            {
                state.waiting -= 1;
            }
            if same {
                return slot
                    .and_then(|slot| slot.get().cloned())
                    .unwrap_or_else(|| Arc::new(Answer::failed("the probe stopped unexpectedly")));
            }
        }
        let slot = Arc::new(OnceLock::new());
        state.running = true;
        state.skip = skip.clone();
        state.answer = Some(slot.clone());
        drop(state);

        let mut guard = Running {
            gate: &self.gate,
            slot,
            answer: None,
        };
        let answer = Arc::new(self.probe_once(&skip));
        guard.answer = Some(answer.clone());
        drop(guard);
        answer
    }

    /// Starts a unit unless the budget or the unit cap is spent.
    fn exec(
        &self,
        session: &mut Session,
        build: impl FnOnce(String) -> Unit,
    ) -> Option<UnitOutput> {
        let wait = UNIT_WAIT.as_millis() as u64;
        if session.units >= self.max_units || session.spent_ms.saturating_add(wait) > self.budget_ms
        {
            return None;
        }
        session.units += 1;
        let unit = build(format!(
            "rast-hwprobe-{}-{:02}",
            session.scan, session.units
        ));
        let out = self.runner.run(&unit);
        session.spent_ms = session.spent_ms.saturating_add(out.ms);
        Some(out)
    }

    fn limit_reason(&self, session: &Session) -> &'static str {
        if session.units >= self.max_units {
            "too many test units for one probe"
        } else {
            "the probe's time budget is spent"
        }
    }

    fn probe_once(&self, skip: &[String]) -> Answer {
        let started = now_ms();
        let began = Instant::now();
        let mut inv = self.read_inventory();
        let mut session = Session {
            scan: scan_id(started),
            units: 0,
            spent_ms: 0,
            own: (self.own)(),
            library_dir: None,
        };
        session.library_dir = self.library_dir(&inv);
        let mut answer = Answer::empty("done", None, started);

        let has_tool = inv
            .userspace
            .iter()
            .any(|f| f.path == "/usr/bin/gst-launch-1.0");
        let mut tool_ok = false;
        if has_tool {
            if let Some(out) = self.exec(&mut session, video::version_unit) {
                if out.exit == Some(0) {
                    tool_ok = true;
                    answer.tools.gstreamer = gstreamer_version(&out.head);
                } else {
                    answer.state = "failed".to_string();
                    answer.message = Some("gst-launch-1.0 --version failed".to_string());
                }
            }
        } else {
            answer.state = "no-tool".to_string();
            answer.message = Some(NO_TOOL.to_string());
        }

        answer.nvml = self.nvml(&inv, &mut session);
        answer.v4l2 = self.v4l2(&inv, &mut session);
        merge_v4l2(&mut inv.v4l2, &answer.v4l2);

        if tool_ok {
            answer.video = self.tests(&inv, &mut session, skip);
        }
        answer.skipped = answer
            .video
            .iter()
            .filter(|v| v.failure == Some(Failure::Skipped))
            .count() as u32;
        answer.units = session.units as u32;
        answer.finished_at = now_ms();
        tracing::info!(
            units = answer.units,
            skipped = answer.skipped,
            devices_in_use = skip.len(),
            tests = answer.video.len(),
            ms = began.elapsed().as_millis() as u64,
            "hardware probe finished"
        );
        answer
    }

    /// The inventory below the root, after the old library folders went:
    /// each probe removes the folders of drivers that are not the loaded one
    /// (and the loaded one's when the system has every library now), then
    /// reads again.
    fn read_inventory(&self) -> Inventory {
        let inv = Inventory::read_with(&self.root, Memory::default(), self.folder.as_ref());
        let Some(dd) = &self.folder else {
            return inv;
        };
        let nvidia = inv.gpus.iter().filter_map(|g| g.nvidia.as_ref());
        let module = nvidia
            .clone()
            .find_map(|n| n.kernel_module.as_deref())
            .map(str::to_string);
        let complete = nvidia.clone().any(|n| n.system_complete());
        if nvidia_dir::cleanup(dd, module.as_deref(), complete).is_empty() {
            return inv;
        }
        Inventory::read_with(&self.root, Memory::default(), self.folder.as_ref())
    }

    /// The folder NVENC test units get as `LD_LIBRARY_PATH`: the loaded
    /// module's, after a walk that passes, and only while the system lacks a
    /// library the folder holds (the system's own libraries win).
    fn library_dir(&self, inv: &Inventory) -> Option<String> {
        let dd = self.folder.as_ref()?;
        let nvidia = inv
            .gpus
            .iter()
            .filter_map(|g| g.nvidia.as_ref())
            .find(|n| n.rast_folder.is_some() && !n.system_complete())?;
        nvidia_dir::library_dir(dd, nvidia.kernel_module.as_deref()?)
    }

    /// The units that run RAST's own binary (`nvml`, `v4l2`).
    fn inspect_unit(
        &self,
        name: String,
        key: &str,
        nodes: Vec<String>,
        group: Option<video::Group>,
        args: &[&str],
        exe: &Path,
    ) -> Unit {
        let mut command = vec![exe.to_string_lossy().into_owned(), "hardware".to_string()];
        command.extend(args.iter().map(|a| a.to_string()));
        Unit {
            name,
            key: key.to_string(),
            inspect: true,
            nodes,
            group,
            command,
            library_dir: None,
        }
    }

    fn nvml(&self, inv: &Inventory, session: &mut Session) -> Option<NvmlReport> {
        let gpus: Vec<_> = inv
            .gpus
            .iter()
            .filter(|g| {
                g.driver.as_deref() == Some("nvidia")
                    && g.available
                    && g.nvidia.as_ref().is_some_and(|n| !n.mismatch)
            })
            .collect();
        if gpus.is_empty() {
            return None;
        }
        let exe = match &session.own {
            Ok(exe) => exe.clone(),
            Err(e) => return Some(NvmlReport::failed(e.clone())),
        };
        let mut nodes = vec!["/dev/nvidiactl".to_string()];
        for gpu in &gpus {
            if let Some(minor) = gpu.nvidia.as_ref().and_then(|n| n.device_minor) {
                nodes.push(format!("/dev/nvidia{minor}"));
            }
        }
        if let Some(bad) = nodes
            .iter()
            .find(|n| self.dev.check(&self.root, n).is_err())
        {
            return Some(NvmlReport::failed(format!("{bad} is not usable")));
        }
        let out = self.exec(session, |name| {
            self.inspect_unit(name, "nvml", nodes, None, &["nvml"], &exe)
        });
        let Some(out) = out else {
            return Some(NvmlReport::failed("skipped: the probe's budget is spent"));
        };
        if out.exit != Some(0) {
            return Some(NvmlReport::failed(
                video::last_line(&out.stderr_tail)
                    .unwrap_or_else(|| "the NVML unit failed".to_string()),
            ));
        }
        match serde_json::from_slice::<NvmlReport>(&out.head) {
            Ok(report) if report.format == INSPECT_FORMAT => Some(clean_nvml(report)),
            _ => Some(NvmlReport::failed(
                "the NVML unit gave an unreadable answer",
            )),
        }
    }

    fn v4l2(&self, inv: &Inventory, session: &mut Session) -> Vec<V4l2Info> {
        let nodes: Vec<String> = inv
            .v4l2
            .iter()
            .filter(|n| !n.camera)
            .map(|n| n.node.clone())
            .filter(|n| self.dev.check(&self.root, n).is_ok())
            .take(16)
            .collect();
        if nodes.is_empty() {
            return Vec::new();
        }
        let Ok(exe) = session.own.clone() else {
            return Vec::new();
        };
        let names: Vec<String> = nodes
            .iter()
            .filter_map(|n| n.strip_prefix("/dev/").map(str::to_string))
            .collect();
        let out = self.exec(session, |name| {
            let mut args = vec!["v4l2"];
            args.extend(names.iter().map(String::as_str));
            self.inspect_unit(name, "v4l2", nodes, Some(video::Group::Video), &args, &exe)
        });
        match out {
            Some(out) if out.exit == Some(0) => serde_json::from_slice::<V4l2Answer>(&out.head)
                .ok()
                .filter(|a| a.format == INSPECT_FORMAT)
                .map(|a| clean_v4l2(a.nodes))
                .unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn tests(&self, inv: &Inventory, session: &mut Session, skip: &[String]) -> Vec<VideoResult> {
        let mut results = Vec::new();
        for test in video::plan_skipping(inv, skip) {
            if let Some((failure, message)) = &test.preset {
                results.push(video::not_run(&test, *failure, message));
                continue;
            }
            if let Some(why) = test
                .nodes
                .iter()
                .find_map(|n| self.dev.check(&self.root, n).err())
            {
                results.push(video::not_run(&test, Failure::NoDevice, &why));
                continue;
            }
            let mut attempts: Vec<video::Attempt> = Vec::new();
            let mut cut = false;
            for element in &test.elements {
                let library_dir = session.library_dir.clone();
                let out = self.exec(session, |name| {
                    let mut unit = video::test_unit(name, &test, element);
                    // Only NVENC units load the NVIDIA libraries by name.
                    if test.api == Api::Nvenc {
                        unit.library_dir = library_dir;
                    }
                    unit
                });
                let Some(out) = out else {
                    cut = true;
                    break;
                };
                let attempt = video::classify(&test, element, &out);
                let next = video::try_next(&attempt);
                attempts.push(attempt);
                if !next {
                    break;
                }
            }
            // A chain cut short by the limits stays unconfirmed.
            if cut {
                results.push(video::not_run(
                    &test,
                    Failure::Skipped,
                    self.limit_reason(session),
                ));
            } else {
                results.push(video::conclude(&test, &attempts, inv));
            }
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::symlink,
        sync::{
            atomic::{AtomicUsize, Ordering},
            mpsc,
        },
    };

    use super::*;
    use crate::hardware::{
        tests::{case_dir, fixture_root},
        video::{Api, Codec, Direction},
    };

    /// Answers like the fixture's `probe.json`.
    struct Fake {
        probe: serde_json::Value,
        calls: AtomicUsize,
        /// Added to every unit's reported time.
        extra_ms: u64,
        seen: Mutex<Vec<String>>,
        /// Every unit's key with the library folder it was given.
        dirs: Mutex<Vec<(String, Option<String>)>>,
    }

    impl Fake {
        fn new(case: &str) -> Self {
            let text = fs::read_to_string(case_dir(case).join("probe.json")).unwrap();
            Self {
                probe: serde_json::from_str(&text).unwrap(),
                calls: AtomicUsize::new(0),
                extra_ms: 0,
                seen: Mutex::new(Vec::new()),
                dirs: Mutex::new(Vec::new()),
            }
        }
    }

    fn header_for(element: &str) -> Vec<u8> {
        if element.contains("av1") {
            vec![0x12, 0x00, 0x0a, 0x01, 0x00]
        } else if element.contains("265") {
            vec![0, 0, 0, 1, 0x42, 0x01, 0xff]
        } else {
            vec![0, 0, 0, 1, 0x67, 0x42, 0xff]
        }
    }

    impl Runner for Fake {
        fn run(&self, unit: &Unit) -> UnitOutput {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.seen.lock().unwrap().push(unit.key.clone());
            self.dirs
                .lock()
                .unwrap()
                .push((unit.key.clone(), unit.library_dir.clone()));
            // Units start with the helper's templates, valid or not.
            assert!(video::unit_argv(unit).is_ok(), "{unit:?}");
            let mut out = match unit.key.as_str() {
                "version" => UnitOutput {
                    exit: Some(0),
                    head: format!(
                        "gst-launch-1.0 version {v}\nGStreamer {v}\nhttps://example.test\n",
                        v = self.probe["version"].as_str().unwrap_or("0")
                    )
                    .into_bytes(),
                    ms: 470,
                    ..UnitOutput::default()
                },
                "nvml" | "v4l2" => {
                    let answer = &self.probe[unit.key.as_str()];
                    UnitOutput {
                        exit: Some(if answer.is_null() { 1 } else { 0 }),
                        head: answer.to_string().into_bytes(),
                        ms: 300,
                        ..UnitOutput::default()
                    }
                }
                key => match self.probe["units"].get(key) {
                    Some(entry) => {
                        let element = key.rsplit(' ').next().unwrap();
                        let header = entry["header"].as_bool() == Some(true);
                        UnitOutput {
                            exit: entry["exit"].as_i64().map(|e| e as i32),
                            bytes: entry["bytes"].as_u64().unwrap_or(0),
                            head: if header {
                                header_for(element)
                            } else {
                                Vec::new()
                            },
                            stderr_tail: entry["stderr"].as_str().unwrap_or("").as_bytes().to_vec(),
                            ms: entry["ms"].as_u64().unwrap_or(0),
                            timed_out: false,
                        }
                    }
                    None => {
                        let element = key.rsplit(' ').next().unwrap();
                        UnitOutput {
                            exit: Some(1),
                            stderr_tail: format!(
                                "WARNING: erroneous pipeline: no element \"{element}\"\n"
                            )
                            .into_bytes(),
                            ms: 450,
                            ..UnitOutput::default()
                        }
                    }
                },
            };
            out.ms += self.extra_ms;
            out
        }
    }

    fn prober(case: &str, fake: Fake) -> Prober {
        let root = fixture_root(case);
        Prober::new(
            root.clone(),
            Box::new(fake),
            DevCheck::Fixture(root),
            Ok(PathBuf::from("/usr/local/bin/rast")),
        )
    }

    fn row<'a>(
        answer: &'a Answer,
        api: Api,
        codec: Codec,
        direction: Direction,
        device: &str,
    ) -> &'a VideoResult {
        answer
            .video
            .iter()
            .find(|v| {
                v.api == api && v.codec == codec && v.direction == direction && v.device == device
            })
            .unwrap_or_else(|| panic!("no row for {api:?} {codec:?} {direction:?} {device}"))
    }

    #[test]
    fn fake_probe_for_each_fixture() {
        // (case, rows, confirmed, units, h264 encoders)
        type Expect<'a> = (&'a str, usize, usize, u32, &'a [(Api, &'a str)]);
        let expect: [Expect; 5] = [
            ("no-gpu", 2, 2, 4, &[(Api::Software, "x264enc")]),
            (
                "intel-igpu",
                6,
                6,
                8,
                &[(Api::Vaapi, "vah264enc"), (Api::Software, "x264enc")],
            ),
            (
                "amd",
                10,
                9,
                13,
                &[
                    (Api::Vaapi, "vah264enc"),
                    (Api::Vaapi, "vah264enc"),
                    (Api::Software, "x264enc"),
                ],
            ),
            (
                "nvidia",
                10,
                5,
                17,
                &[(Api::Vaapi, "vah264enc"), (Api::Software, "x264enc")],
            ),
            (
                "rpi-v4l2",
                4,
                4,
                7,
                &[(Api::V4l2, "v4l2h264enc"), (Api::Software, "x264enc")],
            ),
        ];
        for (case, rows, confirmed, units, encoders) in expect {
            let answer = prober(case, Fake::new(case)).run();
            assert!(
                answer.ok && answer.state == "done",
                "{case}: {:?}",
                answer.message
            );
            assert_eq!(answer.video.len(), rows, "{case}");
            assert_eq!(answer.tools.gstreamer.as_deref(), Some("1.28.2"), "{case}");
            assert_eq!(
                answer.video.iter().filter(|v| v.confirmed).count(),
                confirmed,
                "{case}: {:?}",
                answer.video
            );
            assert_eq!(answer.units, units, "{case}");
            assert_eq!(answer.skipped, 0, "{case}");
            let summary = video::summary(&answer.video);
            let got: Vec<(Api, &str)> = summary
                .h264_encoders
                .iter()
                .map(|e| (e.api, e.element.as_str()))
                .collect();
            assert_eq!(got, encoders, "{case}");
        }

        // The server of §15.11: VA-API, NVENC, NVML and the software path.
        let answer = prober("nvidia", Fake::new("nvidia")).run();
        let va = "/dev/dri/renderD128";
        let nv = "/dev/dri/renderD129";
        assert!(row(&answer, Api::Vaapi, Codec::H264, Direction::Encode, va).confirmed);
        assert_eq!(
            row(&answer, Api::Vaapi, Codec::H264, Direction::Encode, va)
                .element
                .as_deref(),
            Some("vah264enc")
        );
        assert!(row(&answer, Api::Vaapi, Codec::Hevc, Direction::Encode, va).confirmed);
        let av1 = row(&answer, Api::Vaapi, Codec::Av1, Direction::Encode, va);
        assert_eq!(
            (av1.failure, av1.hint.as_deref()),
            (Some(Failure::MissingElement), None)
        );
        assert!(row(&answer, Api::Vaapi, Codec::H264, Direction::Decode, va).confirmed);
        let enc = row(&answer, Api::Nvenc, Codec::H264, Direction::Encode, nv);
        assert_eq!(enc.failure, Some(Failure::MissingElement));
        assert!(enc
            .hint
            .as_deref()
            .unwrap()
            .contains("NVIDIA video encoding library at 595.112.07"));
        assert!(row(&answer, Api::Nvenc, Codec::H264, Direction::Decode, nv)
            .hint
            .as_deref()
            .unwrap()
            .contains("NVIDIA video decoding library"));
        let dec = row(
            &answer,
            Api::Software,
            Codec::H264,
            Direction::Decode,
            "cpu",
        );
        assert_eq!(dec.element.as_deref(), Some("openh264dec"));
        let nvml = answer.nvml.as_ref().expect("nvml");
        assert_eq!(nvml.driver_version.as_deref(), Some("595.112.07"));
        assert_eq!(nvml.gpus[0].memory_total_bytes, Some(6_442_450_944));
        assert!(answer.v4l2.is_empty());

        // The Pi: the V4L2 unit's answer chooses the tests.
        let answer = prober("rpi-v4l2", Fake::new("rpi-v4l2")).run();
        assert_eq!(answer.v4l2.len(), 5);
        assert!(answer.nvml.is_none());
        assert!(answer.video.iter().all(|v| v.device != "/dev/video0"));

        // Nodes the fixture lacks are `no-device`; nothing runs for them.
        let (_dir, root) = crate::hardware::tests::copy_root("intel-igpu");
        fs::remove_file(root.join("dev/dri/renderD128")).unwrap();
        let fake = Fake::new("intel-igpu");
        let p = Prober::new(
            root.clone(),
            Box::new(fake),
            DevCheck::Fixture(root),
            Ok(PathBuf::from("/usr/local/bin/rast")),
        );
        let answer = p.run();
        assert_eq!(
            answer
                .video
                .iter()
                .filter(|v| v.failure == Some(Failure::NoDevice))
                .count(),
            4
        );
        assert_eq!(answer.units, 4);

        // A version mismatch: not run, NVML not asked.
        let (_dir, root) = crate::hardware::tests::copy_root("nvidia");
        fs::write(root.join("sys/module/nvidia/version"), "595.99.02\n").unwrap();
        let fake = Fake::new("nvidia");
        let p = Prober::new(
            root.clone(),
            Box::new(fake),
            DevCheck::Fixture(root),
            Ok(PathBuf::from("/usr/local/bin/rast")),
        );
        let answer = p.run();
        assert!(answer.nvml.is_none());
        let mismatched: Vec<_> = answer
            .video
            .iter()
            .filter(|v| v.failure == Some(Failure::DriverMismatch))
            .collect();
        assert_eq!(mismatched.len(), 4);
        assert!(mismatched[0]
            .hint
            .as_deref()
            .unwrap()
            .contains("Restart the server"));

        // Without gst-launch-1.0 the state is `no-tool` and no test runs.
        let (_dir, root) = crate::hardware::tests::copy_root("no-gpu");
        fs::remove_file(root.join("usr/bin/gst-launch-1.0")).unwrap();
        let p = Prober::new(
            root.clone(),
            Box::new(Fake::new("no-gpu")),
            DevCheck::Fixture(root),
            Ok(PathBuf::from("/usr/local/bin/rast")),
        );
        let answer = p.run();
        assert_eq!(answer.state, "no-tool");
        assert!(answer
            .message
            .as_deref()
            .unwrap()
            .contains("gstreamer1.0-tools"));
        assert!(answer.video.is_empty() && answer.units == 0);
    }

    /// Lends a [`Fake`] to a prober and keeps it for the test to read.
    struct Lent(Arc<Fake>);
    impl Runner for Lent {
        fn run(&self, unit: &Unit) -> UnitOutput {
            self.0.run(unit)
        }
    }

    fn lent_prober(case: &str) -> (Prober, Arc<Fake>) {
        let fake = Arc::new(Fake::new(case));
        let root = fixture_root(case);
        let prober = Prober::new(
            root.clone(),
            Box::new(Lent(fake.clone())),
            DevCheck::Fixture(root),
            Ok(PathBuf::from("/usr/local/bin/rast")),
        );
        (prober, fake)
    }

    /// The units of a probe on the NVIDIA fixture with RAST's folder for
    /// `folder`'s data folder: each unit's key and library folder.
    fn units_with_folder(root: &Path, folder: Option<DataDir>) -> Vec<(String, Option<String>)> {
        let fake = Arc::new(Fake::new("nvidia"));
        let prober = Prober::new(
            root.to_path_buf(),
            Box::new(Lent(fake.clone())),
            DevCheck::Fixture(root.to_path_buf()),
            Ok(PathBuf::from("/usr/local/bin/rast")),
        )
        .with_folder(folder);
        let answer = prober.run();
        assert!(answer.ok && answer.state == "done", "{:?}", answer.message);
        let dirs = fake.dirs.lock().unwrap().clone();
        dirs
    }

    #[test]
    fn the_probe_gives_the_library_folder_to_nvenc_units_only() {
        use crate::hardware::nvidia_dir::tests::{data, plant};
        let (_dir, root) = crate::hardware::tests::copy_root("nvidia");
        let data_dir = tempfile::tempdir().unwrap();
        let dd = data(data_dir.path());
        let wanted = |dirs: &[(String, Option<String>)], expected: Option<&str>| {
            let nvenc: Vec<_> = dirs
                .iter()
                .filter(|(k, _)| k.starts_with("nvenc "))
                .collect();
            assert!(!nvenc.is_empty());
            for (key, dir) in dirs {
                let want = if key.starts_with("nvenc ") {
                    expected
                } else {
                    None
                };
                assert_eq!(dir.as_deref(), want, "{key}");
            }
        };

        // No folder: no variable on any unit.
        wanted(&units_with_folder(&root, Some(dd.clone())), None);
        wanted(&units_with_folder(&root, None), None);

        // The module's folder: the NVENC units, nobody else.
        plant(&dd, "595.112.07");
        let folder = dd.version_dir("595.112.07");
        let expected = folder.to_str().unwrap();
        wanted(&units_with_folder(&root, Some(dd.clone())), Some(expected));
        // Without the data folder nothing is looked for.
        wanted(&units_with_folder(&root, None), None);
        // A folder that fails the walk is not handed out.
        let mut other_owner = dd.clone();
        other_owner.owner += 1;
        wanted(&units_with_folder(&root, Some(other_owner)), None);
        std::fs::write(folder.join("stray"), "x").unwrap();
        wanted(&units_with_folder(&root, Some(dd.clone())), None);
        std::fs::remove_file(folder.join("stray")).unwrap();
        wanted(&units_with_folder(&root, Some(dd.clone())), Some(expected));

        // The system's own libraries win: with every one of them there, the
        // probe removes the folder and sets nothing.
        let lib = root.join("usr/lib/x86_64-linux-gnu");
        for (name, target) in [
            ("libnvidia-encode.so.1", "libnvidia-encode.so.595.112.07"),
            ("libnvcuvid.so.1", "libnvcuvid.so.595.112.07"),
            ("libcuda.so.1", "libcuda.so.595.112.07"),
        ] {
            let _ = std::fs::remove_file(lib.join(name));
            std::os::unix::fs::symlink(target, lib.join(name)).unwrap();
        }
        wanted(&units_with_folder(&root, Some(dd.clone())), None);
        assert!(!folder.exists(), "the folder is not needed any more");
    }

    #[test]
    fn a_probe_removes_the_folders_of_other_drivers() {
        use crate::hardware::nvidia_dir::tests::{data, plant};
        let (_dir, root) = crate::hardware::tests::copy_root("nvidia");
        let data_dir = tempfile::tempdir().unwrap();
        let dd = data(data_dir.path());
        plant(&dd, "595.1.1");
        plant(&dd, "595.112.07");
        units_with_folder(&root, Some(dd.clone()));
        assert!(!dd.version_dir("595.1.1").exists());
        assert!(dd.version_dir("595.112.07").is_dir());
        // With no NVIDIA module loaded everything stays.
        let (_dir2, bare) = crate::hardware::tests::copy_root("nvidia");
        std::fs::remove_file(bare.join("sys/module/nvidia/version")).unwrap();
        plant(&dd, "595.2.2");
        let _ = units_with_folder(&bare, Some(dd.clone()));
        assert!(dd.version_dir("595.2.2").is_dir());
        assert!(dd.version_dir("595.112.07").is_dir());
    }

    #[test]
    fn skipped_devices_are_left_out_of_the_plan() {
        // The server of §15.11: an Intel iGPU (VA-API) and an NVIDIA card.
        let inv = Inventory::read(&fixture_root("nvidia"), Memory::default());
        let addresses: Vec<String> = inv.gpus.iter().map(|g| g.pci_address.clone()).collect();
        let full = video::plan(&inv);
        assert!(full.iter().any(|t| t.api == Api::Vaapi));
        assert!(full.iter().any(|t| t.api == Api::Nvenc));
        assert_eq!(video::plan_skipping(&inv, &[]), full);
        // An entry that names no device changes nothing.
        let unknown = ["0000:ff:00.0".to_string(), "video99".to_string()];
        assert_eq!(video::plan_skipping(&inv, &unknown), full);

        for gpu in &inv.gpus {
            let left = video::plan_skipping(&inv, std::slice::from_ref(&gpu.pci_address));
            assert!(left
                .iter()
                .all(|t| t.pci_address.as_deref() != Some(gpu.pci_address.as_str())));
            assert!(left.len() < full.len(), "{}", gpu.pci_address);
            // The CPU's tests always run.
            assert_eq!(left.iter().filter(|t| t.api == Api::Software).count(), 2);
        }
        let none = video::plan_skipping(&inv, &addresses);
        assert!(none.iter().all(|t| t.api == Api::Software), "{none:?}");

        // V4L2 nodes by name; `cpu` is not a skippable key.
        let pi = Inventory::read(&fixture_root("rpi-v4l2"), Memory::default());
        let mut pi_inspected = pi.clone();
        let answer = Fake::new("rpi-v4l2").probe["v4l2"].clone();
        let nodes: crate::hardware::inspect::V4l2Answer = serde_json::from_value(answer).unwrap();
        merge_v4l2(&mut pi_inspected.v4l2, &nodes.nodes);
        let full = video::plan(&pi_inspected);
        let node = full
            .iter()
            .find(|t| t.api == Api::V4l2)
            .expect("a V4L2 test")
            .device
            .clone();
        let name = node.trim_start_matches("/dev/").to_string();
        let left = video::plan_skipping(&pi_inspected, std::slice::from_ref(&name));
        assert!(left.iter().all(|t| t.device != node));
        assert!(left.iter().any(|t| t.api == Api::V4l2));
        let left = video::plan_skipping(&pi_inspected, &["cpu".to_string()]);
        assert_eq!(left, full);
    }

    #[test]
    fn a_skipping_probe_runs_no_test_on_the_listed_device() {
        let inv = Inventory::read(&fixture_root("nvidia"), Memory::default());
        let va = inv
            .gpus
            .iter()
            .find(|g| g.driver.as_deref() != Some("nvidia"))
            .expect("the iGPU")
            .pci_address
            .clone();
        let (prober, fake) = lent_prober("nvidia");
        let answer = prober.run_skipping(std::slice::from_ref(&va));
        assert_eq!(answer.state, "done");
        assert!(answer
            .video
            .iter()
            .all(|v| v.pci_address.as_deref() != Some(va.as_str())));
        assert!(answer.video.iter().any(|v| v.api == Api::Nvenc));
        assert!(answer
            .video
            .iter()
            .any(|v| v.api == Api::Software && v.confirmed));
        let seen = fake.seen.lock().unwrap().clone();
        assert!(
            seen.iter().all(|k| !k.starts_with("vaapi ")),
            "no VA-API unit ran: {seen:?}"
        );
        // The answer's unit count is what ran: fewer than the full probe.
        let (full, full_fake) = lent_prober("nvidia");
        let all = full.run();
        assert!(all.units > answer.units);
        assert!(full_fake
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|k| k.starts_with("vaapi ")));
    }

    #[test]
    fn a_probe_with_another_skip_list_does_not_join() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let gated = Arc::new(Gated {
            inner: Fake::new("no-gpu"),
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(release_rx),
        });
        let root = fixture_root("no-gpu");
        let prober = Arc::new(Prober::new(
            root.clone(),
            Box::new(Shared(gated.clone())),
            DevCheck::Fixture(root),
            Ok(PathBuf::from("/usr/local/bin/rast")),
        ));
        let first = {
            let p = prober.clone();
            std::thread::spawn(move || p.run())
        };
        started_rx
            .recv_timeout(Duration::from_secs(20))
            .expect("first probe started");
        let same = {
            let p = prober.clone();
            std::thread::spawn(move || p.run_skipping(&[]))
        };
        let other = {
            let p = prober.clone();
            std::thread::spawn(move || p.run_skipping(&["video11".to_string()]))
        };
        wait_for_waiters(&prober, 2);
        release_tx.send(()).unwrap();
        let a = first.join().unwrap();
        let b = same.join().unwrap();
        assert!(Arc::ptr_eq(&a, &b), "the same list joins");
        let c = other.join().unwrap();
        assert!(!Arc::ptr_eq(&a, &c), "another list runs its own probe");
    }

    #[test]
    fn a_waiter_gets_the_answer_of_the_probe_it_waited_for() {
        // A caller waits for a probe. Before it wakes, that probe ends and a
        // probe with another list runs and ends too: the caller still gets
        // the answer of the probe it waited for.
        let root = fixture_root("no-gpu");
        let prober = Arc::new(Prober::new(
            root.clone(),
            Box::new(Fake::new("no-gpu")),
            DevCheck::Fixture(root),
            Ok(PathBuf::from("/usr/local/bin/rast")),
        ));
        let waited = Arc::new(Answer::failed("the probe waited for"));
        let other = Arc::new(Answer::failed("another list's probe"));
        let first = Arc::new(OnceLock::new());
        {
            let mut state = prober.gate.state.lock().unwrap();
            state.running = true;
            state.skip = Vec::new();
            state.answer = Some(first.clone());
        }
        let caller = {
            let p = prober.clone();
            std::thread::spawn(move || p.run_skipping(&[]))
        };
        wait_for_waiters(&prober, 1);
        {
            // Both probes end under one hold of the lock, so the caller
            // cannot wake in between.
            let mut state = prober.gate.state.lock().unwrap();
            state.running = false;
            state.epoch += 1;
            state.answer = None;
            first.set(waited.clone()).unwrap();
            let second = Arc::new(OnceLock::new());
            state.running = true;
            state.skip = vec!["video11".to_string()];
            state.answer = Some(second.clone());
            state.running = false;
            state.epoch += 1;
            state.answer = None;
            second.set(other.clone()).unwrap();
        }
        prober.gate.done.notify_all();
        let got = caller.join().unwrap();
        assert!(Arc::ptr_eq(&got, &waited), "got {:?}", got.state);
    }

    #[test]
    fn budget_skips_the_rest() {
        // Every unit reports 40 s: version and NVML spend 80 s, one test
        // fits (80 + 20 <= 120) and spends the budget, the rest are skipped.
        let mut fake = Fake::new("nvidia");
        fake.extra_ms = 40_000;
        let p = prober("nvidia", fake);
        let answer = p.run();
        assert_eq!(answer.units, 3);
        assert_eq!(answer.video.len(), 10);
        assert_eq!(answer.skipped, 9);
        assert_ne!(answer.video[0].failure, Some(Failure::Skipped));
        assert!(answer.video[1..]
            .iter()
            .all(|v| v.failure == Some(Failure::Skipped) && v.ms.is_none()));
        assert_eq!(answer.state, "done");

        // A unit that would end past the budget is not started: two units
        // of 51 s leave 18 s, less than UNIT_WAIT.
        let mut fake = Fake::new("nvidia");
        fake.extra_ms = 51_000;
        let answer = prober("nvidia", fake).run();
        assert_eq!(answer.units, 2);
        assert_eq!(answer.skipped as usize, answer.video.len());

        // The unit cap cuts a chain in the middle: the test stays skipped.
        let mut p = prober("nvidia", Fake::new("nvidia"));
        p.max_units = 5;
        let answer = p.run();
        assert_eq!(answer.units, 5);
        let skipped: Vec<_> = answer
            .video
            .iter()
            .filter(|v| v.failure == Some(Failure::Skipped))
            .collect();
        assert!(!skipped.is_empty());
        assert!(skipped[0]
            .error
            .as_deref()
            .unwrap()
            .contains("too many test units"));
        assert_eq!(answer.skipped as usize, skipped.len());
    }

    fn mode_dev(major: u32, minor: u32) -> u64 {
        ((major as u64 & 0xfff) << 8)
            | ((major as u64 & !0xfff) << 32)
            | (minor as u64 & 0xff)
            | ((minor as u64 & !0xff) << 12)
    }

    #[test]
    fn unit_names_differ_within_one_second() {
        let (a, b) = (scan_id(1_700_000_000_123), scan_id(1_700_000_000_456));
        assert_ne!(a, b);
        for scan in [&a, &b] {
            let name = format!("rast-hwprobe-{scan}-01");
            assert!(video::valid_unit_name(&name), "{name}");
        }
    }

    #[test]
    fn strings_from_units_are_cleaned() {
        let long = "x".repeat(1000);
        let dirty = format!("Card\u{1b}[31m\n{long}");
        let report = clean_nvml(NvmlReport {
            format: INSPECT_FORMAT,
            driver_version: Some(dirty.clone()),
            nvml_version: None,
            cuda_version: None,
            gpus: vec![super::super::inspect::NvmlGpu {
                name: Some(dirty.clone()),
                ..Default::default()
            }],
            error: Some(dirty.clone()),
        });
        for text in [
            report.error.as_deref().unwrap(),
            report.gpus[0].name.as_deref().unwrap(),
            report.driver_version.as_deref().unwrap(),
        ] {
            assert!(text.starts_with("Card[31m"));
            assert!(!text.chars().any(char::is_control));
            assert_eq!(text.chars().count(), video::ERROR_CAP);
        }
        let nodes = clean_v4l2(vec![V4l2Info {
            node: "/dev/video0".into(),
            card: Some(dirty.clone()),
            driver: Some(dirty),
            encodes: vec!["H2\n64".into()],
            ..Default::default()
        }]);
        assert_eq!(nodes[0].card.as_ref().unwrap().chars().count(), 240);
        assert_eq!(nodes[0].driver.as_ref().unwrap().chars().count(), 240);
        assert_eq!(nodes[0].encodes, vec!["H264".to_string()]);
    }

    #[test]
    fn a_binary_replaced_by_a_deploy_resolves_to_its_path() {
        assert_eq!(
            replaced_in_place(PathBuf::from("/usr/local/bin/rast (deleted)")),
            PathBuf::from("/usr/local/bin/rast")
        );
        assert_eq!(
            replaced_in_place(PathBuf::from("/usr/local/bin/rast")),
            PathBuf::from("/usr/local/bin/rast")
        );
    }

    #[test]
    fn device_nodes_must_be_character_devices() {
        let render = NodeKind::Render(128);
        let chr = S_IFCHR | 0o660;
        assert_eq!(dev_major(mode_dev(226, 128)), 226);
        assert_eq!(dev_minor(mode_dev(226, 128)), 128);
        assert_eq!(dev_minor(mode_dev(195, 255)), 255);

        assert!(verify(chr, mode_dev(226, 128), render, Some((226, 128))).is_ok());
        // Regular file, block device, directory.
        for mode in [0o100644, 0o060660, 0o040755] {
            assert!(verify(mode, mode_dev(226, 128), render, Some((226, 128))).is_err());
        }
        // Wrong major, sysfs naming another device, no sysfs entry.
        assert!(verify(chr, mode_dev(1, 3), render, Some((1, 3))).is_err());
        assert!(verify(chr, mode_dev(226, 129), render, Some((226, 128))).is_err());
        assert!(verify(chr, mode_dev(226, 128), render, None).is_err());
        // Video nodes are 81; NVIDIA nodes 195 with their own minor.
        assert!(verify(chr, mode_dev(81, 11), NodeKind::Video(11), Some((81, 11))).is_ok());
        assert!(verify(chr, mode_dev(226, 11), NodeKind::Video(11), Some((226, 11))).is_err());
        assert!(verify(chr, mode_dev(195, 0), NodeKind::Nvidia(0), None).is_ok());
        assert!(verify(chr, mode_dev(195, 1), NodeKind::Nvidia(0), None).is_err());
        assert!(verify(chr, mode_dev(195, 255), NodeKind::NvidiaCtl, None).is_ok());
        assert!(verify(chr, mode_dev(511, 0), NodeKind::NvidiaUvm, None).is_ok());
        assert!(verify(0o100644, mode_dev(511, 0), NodeKind::NvidiaUvm, None).is_err());

        // On disk: regular files and links are refused, so is /dev/null as a render node.
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("renderD128");
        fs::write(&file, "").unwrap();
        assert!(check_path(&file, render, Some((226, 128))).is_err());
        let link = dir.path().join("link");
        symlink("/dev/null", &link).unwrap();
        assert!(check_path(&link, NodeKind::NvidiaUvm, None).is_err());
        assert!(check_path(Path::new("/dev/null"), NodeKind::NvidiaUvm, None).is_ok());
        assert!(check_path(Path::new("/dev/null"), render, Some((1, 3))).is_err());
        assert!(check_path(&dir.path().join("absent"), render, None).is_err());

        // The real check refuses names outside the fixed patterns and missing nodes.
        let root = fixture_root("intel-igpu");
        for node in [
            "/dev/null",
            "/dev/dri/renderD12",
            "/dev/dri/../null",
            "/dev/sda",
        ] {
            assert!(DevCheck::Real.check(&root, node).is_err(), "{node}");
        }
        assert!(DevCheck::Real.check(&root, "/dev/dri/renderD199").is_err());
        // The fixture check accepts the fixture's empty files only.
        let fixture = DevCheck::Fixture(root.clone());
        assert!(fixture.check(&root, "/dev/dri/renderD128").is_ok());
        assert!(fixture.check(&root, "/dev/dri/renderD130").is_err());
        assert!(fixture.check(&root, "/dev/dri").is_err());

        // RAST's own binary: root-owned and not writable by group or others.
        assert!(binary_ok(0, 0o755).is_ok());
        assert!(binary_ok(0, 0o775).is_err());
        assert!(binary_ok(0, 0o757).is_err());
        assert!(binary_ok(1000, 0o755).is_err());
        // Every folder above it too: root-owned, closed to group and others.
        assert!(parents_ok(&[(0, 0o40755), (0, 0o40755)]).is_ok());
        assert!(parents_ok(&[]).is_ok());
        assert!(parents_ok(&[(0, 0o40755), (1000, 0o40755)]).is_err());
        assert!(parents_ok(&[(0, 0o40775), (0, 0o40755)]).is_err());
        assert!(parents_ok(&[(0, 0o40755), (0, 0o41777)]).is_err());
        let loose = dir.path().join("rast");
        fs::write(&loose, "").unwrap();
        fs::set_permissions(&loose, std::os::unix::fs::PermissionsExt::from_mode(0o777)).unwrap();
        assert!(checked_binary(&loose).is_err());
        assert!(checked_binary(Path::new("rast")).is_err());
        assert!(checked_binary(dir.path()).is_err());
    }

    /// Blocks its first unit until released.
    /// Waits until `n` callers wait for the running probe.
    fn wait_for_waiters(prober: &Prober, n: usize) {
        let until = std::time::Instant::now() + Duration::from_secs(20);
        while prober.gate.state.lock().unwrap().waiting < n {
            assert!(std::time::Instant::now() < until, "{n} callers waiting");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    struct Gated {
        inner: Fake,
        started: Mutex<Option<mpsc::Sender<()>>>,
        release: Mutex<mpsc::Receiver<()>>,
    }

    impl Runner for Gated {
        fn run(&self, unit: &Unit) -> UnitOutput {
            if let Some(tx) = self.started.lock().unwrap().take() {
                tx.send(()).unwrap();
                self.release
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(20))
                    .expect("released");
            }
            self.inner.run(unit)
        }
    }

    struct Shared(Arc<Gated>);
    impl Runner for Shared {
        fn run(&self, unit: &Unit) -> UnitOutput {
            self.0.run(unit)
        }
    }

    #[test]
    fn one_probe_at_a_time() {
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let gated = Arc::new(Gated {
            inner: Fake::new("no-gpu"),
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(release_rx),
        });
        let root = fixture_root("no-gpu");
        let prober = Arc::new(Prober::new(
            root.clone(),
            Box::new(Shared(gated.clone())),
            DevCheck::Fixture(root),
            Ok(PathBuf::from("/usr/local/bin/rast")),
        ));

        let first = {
            let p = prober.clone();
            std::thread::spawn(move || p.run())
        };
        started_rx
            .recv_timeout(Duration::from_secs(20))
            .expect("first probe started");
        let second = {
            let p = prober.clone();
            std::thread::spawn(move || p.run())
        };
        // The second caller waits instead of starting units of its own.
        wait_for_waiters(&prober, 1);
        assert!(!second.is_finished());
        release_tx.send(()).unwrap();
        let a = first.join().unwrap();
        let b = second.join().unwrap();
        assert!(
            Arc::ptr_eq(&a, &b),
            "the waiting caller gets the running probe's answer"
        );
        // One probe: the version unit, x264enc, and avdec_h264 then openh264dec.
        assert_eq!(gated.inner.calls.load(Ordering::SeqCst), 4);

        // A later probe runs again, as a new one.
        let c = prober.run();
        assert!(!Arc::ptr_eq(&a, &c));
        assert_eq!(gated.inner.calls.load(Ordering::SeqCst), 8);
    }

    #[test]
    fn the_gstreamer_version_is_read_from_the_second_line() {
        let fake = Fake::new("no-gpu");
        let p = prober("no-gpu", fake);
        let answer = p.run();
        assert_eq!(answer.units, 4);
        assert_eq!(
            gstreamer_version(b"gst-launch-1.0 version 1.24.2\nGStreamer 1.24.2\nhttps://x\n")
                .as_deref(),
            Some("1.24.2")
        );
        assert_eq!(
            gstreamer_version(b"gst-launch-1.0 version 1.22.0\n").as_deref(),
            Some("1.22.0")
        );
        assert_eq!(gstreamer_version(b"garbage\nGStreamer $(id)\n"), None);
    }

    /// As root: a unit that outlives its limit is stopped and leaves no
    /// `rast-hwprobe-*` unit behind.
    #[test]
    #[ignore = "starts a transient unit that runs for 15 s; needs root and systemd"]
    fn live_timeout_leaves_no_unit() {
        assert_eq!(unsafe { libc::geteuid() }, 0, "run as root");
        let unit = Unit {
            name: "rast-hwprobe-live-99".to_string(),
            key: "sleep".to_string(),
            inspect: false,
            nodes: Vec::new(),
            group: None,
            command: vec!["/usr/bin/sleep".to_string(), "60".to_string()],
            library_dir: None,
        };
        let out = SystemdRunner.run(&unit);
        println!("{out:?}");
        assert!(out.timed_out || out.exit != Some(0));
        assert!(out.ms < 21_000);
        let listed = Command::new(SYSTEMCTL)
            .args(["list-units", "--all", "--no-legend", "rast-hwprobe-*"])
            .output()
            .expect("systemctl");
        assert!(listed.stdout.is_empty(), "a unit is left");
    }

    /// As root on a server with a GPU:
    /// `cargo test --lib hardware -- --ignored live_probe_on_this_server`.
    /// RAST's own binary for the NVML and V4L2 units comes from
    /// `RAST_HWPROBE_BIN` (a root-owned build outside /home); without it
    /// those two units are reported as refused.
    #[test]
    #[ignore = "starts transient units; needs root and systemd"]
    fn live_probe_on_this_server() {
        assert_eq!(unsafe { libc::geteuid() }, 0, "run as root");
        let own = match std::env::var_os("RAST_HWPROBE_BIN") {
            Some(path) => checked_binary(Path::new(&path)),
            None => Err("RAST_HWPROBE_BIN is not set".to_string()),
        };
        let prober = Prober::new(
            PathBuf::from("/"),
            Box::new(SystemdRunner),
            DevCheck::Real,
            own,
        );
        let started = Instant::now();
        let answer = prober.run();
        println!(
            "{} in {:?}: {}",
            answer.state,
            started.elapsed(),
            serde_json::to_string_pretty(&*answer).unwrap()
        );
        assert_eq!(answer.state, "done", "{:?}", answer.message);
        assert!(answer.tools.gstreamer.is_some());
        assert!(answer
            .video
            .iter()
            .any(|v| v.api == Api::Software && v.confirmed));
        assert!(started.elapsed() < BUDGET + Duration::from_secs(20));
    }
}
