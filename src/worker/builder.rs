//! The builder of web apps' images: a BuildKit container of RAST's own, with
//! a ceiling for processors, memory and what it keeps on the disk, so a build
//! leaves room for the apps that run. It is started for a build and stopped
//! once nothing was built for a while.
//!
//! Its container is privileged, as Docker's own builder is: what a project
//! runs while it is built runs in containers inside it, without those rights.
//! It sees the releases' files, read-only, and nothing else of the server.
//!
//! A build gets its Dockerfile on its standard input and its variables in one
//! secret file, so neither is in the server's process list, in the image's
//! layers or in the release's folder.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io,
    net::IpAddr,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{mpsc, Mutex, OwnedSemaphorePermit, Semaphore},
};

use super::{
    docker_command, run_docker, sandbox::args, stderr_summary, webapps::NETWORK, CommandOutput,
    WorkerOptions,
};
use crate::{
    resources::Host,
    studio::{
        containers::{data_line, log_line, root, BUILD_TIMEOUT},
        images::{listening, variables_file, Listening, BUILDKIT, PLANNER_BASE},
    },
    terminal::helper::Refusal,
};

const QUICK: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);
/// How long its container may take to go.
const LEAVE: Duration = Duration::from_secs(2 * 60);
/// How long RAST may take to fetch the builder itself.
const FETCH: Duration = Duration::from_secs(15 * 60);
/// How long a builder without work keeps running.
const REST_AFTER: Duration = Duration::from_secs(15 * 60);
/// How long the look at a project may take.
const LOOK: Duration = Duration::from_secs(3 * 60);

/// What made the builder's container: another RAST makes it anew.
const LABEL_SPEC: &str = "rast.builder";
const LABEL_DATA: &str = "rast.builder.data";
const LABEL_PLANNER: &str = "rast.planner";
/// Where the builder sees the releases.
const APPS: &str = "/apps";
/// Where a build has its Dockerfile, inside the builder.
const WORK: &str = "/run/rast-build";
/// The variable that brings a build its app's variables, by name only.
const VARIABLES: &str = "RAST_VARIABLES";
const PLAN_CONFIG: &str = "RAST_PLAN_CONFIG";
/// The most of a build's log in one line, cut inside a line of it if needed.
pub(super) const MAX_LOG_PART: usize = 64 * 1024;
/// The most of a build's files in one line.
const MAX_DATA_PART: usize = 192 * 1024;
/// The most a look at a project answers.
const MAX_PLAN: usize = 1024 * 1024;

/// The builder's program is told here what it may keep.
const BEGIN: &str = r#"mkdir -p /etc/buildkit
printf '%s' "$RAST_BUILDER" >/etc/buildkit/buildkitd.toml
exec buildkitd-entrypoint --config /etc/buildkit/buildkitd.toml"#;

/// One build, inside the builder: a tar archive with its Dockerfile comes
/// in, its log goes to the error output and what it makes to the output. Its
/// input stays open for as long as somebody waits for it: once that closes,
/// whoever waited is gone and the build stops.
const INSIDE: &str = r#"set -eu
dir=/run/rast-build/$1 size=$2
shift 2
rm -rf "$dir"
mkdir -p "$dir"
exec 3<&0
head -c "$size" <&3 | tar -x -C "$dir"
buildctl build --progress=plain --frontend dockerfile.v0 --local "dockerfile=$dir" "$@" </dev/null &
build=$!
{ cat >/dev/null; kill "$build"; } <&3 2>/dev/null &
watch=$!
trap 'kill "$watch" 2>/dev/null || true; rm -rf "$dir"' EXIT
code=0
wait "$build" || code=$?
exit $code"#;

/// One look at a project: what Railpack says goes to the error output, its
/// plan to the output. What RAST wants otherwise comes as a file of its own,
/// so the project's folder stays as it is.
const LOOK_INSIDE: &str = r#"set -u
set -- prepare /project --plan-out /tmp/plan.json --info-out /tmp/info.json "$@"
if [ -n "${RAST_PLAN_CONFIG:-}" ]; then
  printf '%s' "$RAST_PLAN_CONFIG" >/tmp/rast.json
  set -- "$@" --config-file ../tmp/rast.json
fi
/railpack "$@" 1>&2
code=$?
printf '{"code":%d' "$code"
if [ -s /tmp/plan.json ]; then printf ',"plan":'; cat /tmp/plan.json; fi
if [ -s /tmp/info.json ]; then printf ',"info":'; cat /tmp/info.json; fi
printf '}'"#;

/// What builds may take of the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Share {
    cpus: u32,
    memory_mb: u64,
    at_once: usize,
}

/// The apps that run come first: a build gets three of four processors and
/// half the memory, and never so little that nothing builds.
fn share(host: Host) -> Share {
    let large = host.cpus >= 8 && host.memory_mb >= 15 * 1024;
    Share {
        cpus: (host.cpus * 3 / 4).max(1),
        memory_mb: (host.memory_mb / 2).max(1536).min(host.memory_mb.max(1024)),
        at_once: if large { 2 } else { 1 },
    }
}

/// The name servers in a resolv.conf that a container can ask.
fn nameservers(text: &str) -> Vec<String> {
    let servers = text.lines().filter_map(|line| {
        let mut words = line.split_whitespace();
        (words.next()? == "nameserver").then(|| words.next())?
    });
    servers
        .filter_map(|server| server.parse::<IpAddr>().ok())
        .filter(|server| !server.is_loopback() && !server.is_unspecified())
        .map(|server| server.to_string())
        .collect()
}

/// The server's own name servers. BuildKit cannot use Docker's, and would ask
/// Google's: many networks let nobody do that.
fn servers_names() -> Vec<String> {
    ["/etc/resolv.conf", "/run/systemd/resolve/resolv.conf"]
        .iter()
        .filter_map(|path| std::fs::read_to_string(path).ok())
        .map(|text| nameservers(&text))
        .find(|servers| !servers.is_empty())
        .unwrap_or_default()
}

/// What to do for the builder to run as this RAST runs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Next {
    Make,
    Start,
    Use,
}

impl Next {
    /// `same`: it is as this RAST runs it; `used`: another build is in it,
    /// which goes on with it as it is.
    fn of(found: bool, same: bool, running: bool, used: bool) -> Self {
        match (found, running) {
            (false, _) => Self::Make,
            (true, true) if same || used => Self::Use,
            (true, false) if same => Self::Start,
            _ => Self::Make,
        }
    }
}

/// The builder's settings: it clears what it kept by itself.
fn config(share: Share, nameservers: &[String]) -> String {
    let dns = match nameservers {
        [] => String::new(),
        servers => format!("[dns]\n  nameservers = {servers:?}\n"),
    };
    format!(
        r#"[worker.oci]
  enabled = true
  max-parallelism = {parallel}
  gc = true
  [[worker.oci.gcpolicy]]
    all = true
    maxUsedSpace = "10GB"
    minFreeSpace = "5GB"
[worker.containerd]
  enabled = false
{dns}"#,
        parallel = share.cpus.clamp(2, 6),
    )
}

/// The first eight letters of a text's SHA-256.
fn short_hash(text: &[u8]) -> String {
    hex::encode(Sha256::digest(text))[..8].to_string()
}

/// The builder's name: one for the server's RAST, and one of its own for any
/// other (a test's, with its data elsewhere).
fn name_of(data_dir: &Path) -> String {
    if data_dir == Path::new("/var/lib/rast") {
        return "rast-builder".into();
    }
    let own = short_hash(data_dir.as_os_str().as_encoded_bytes());
    format!("rast-builder-{own}")
}

/// `docker run` for the builder itself.
fn container_args(
    name: &str,
    data_dir: &Path,
    share: Share,
    nameservers: &[String],
) -> Vec<OsString> {
    let memory = format!("{}m", share.memory_mb);
    let mut source = OsString::from("type=bind,source=");
    source.push(root(data_dir));
    source.push(format!(",target={APPS},readonly"));
    let mut words = args(&[
        "--label",
        &format!("{LABEL_DATA}={}", data_dir.display()),
        "--init",
        "--privileged",
        "--userns",
        "host",
        "--restart",
        "no",
        "--network",
        NETWORK,
        "--cpus",
        &share.cpus.to_string(),
        "--cpu-shares",
        "256",
        "--memory",
        &memory,
        "--log-driver",
        "local",
        "--log-opt",
        "max-size=2m",
        "--log-opt",
        "max-file=2",
        "-e",
        &format!("RAST_BUILDER={}", config(share, nameservers)),
        "--mount",
        &format!("type=volume,source={name},target=/var/lib/buildkit"),
        "--mount",
    ]);
    words.push(source);
    words.extend(args(&["--entrypoint", "sh", BUILDKIT, "-c", BEGIN]));
    let mut run = args(&["run", "--detach", "--name", name, "--label"]);
    run.push(format!("{LABEL_SPEC}={}", spec(&words)).into());
    run.extend(words);
    run
}

/// Tells one way of running the builder from another.
fn spec(words: &[OsString]) -> String {
    let text: Vec<u8> = words
        .iter()
        .flat_map(|word| [word.as_encoded_bytes(), b"\0"].concat())
        .collect();
    short_hash(&text)
}

/// What a build makes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Out<'a> {
    /// An image, kept in Docker under this name.
    Image(&'a str),
    /// The files of its last stage, for RAST.
    Files,
    /// Nothing: that it works is all it is for.
    Nothing,
}

/// One build.
pub(super) struct Job<'a> {
    /// Names it among the builds that run.
    pub(super) id: String,
    /// Whose caches it uses: no app gets another's.
    pub(super) app: &'a str,
    /// Its files as the builder sees them ([`Builder::seen`]); none: it is
    /// its Dockerfile only.
    pub(super) context: Option<String>,
    pub(super) dockerfile: &'a str,
    /// What stays out of it; empty: what the project's own file says.
    pub(super) ignore: &'a str,
    /// The stage it stops at; empty: the last one.
    pub(super) target: &'a str,
    pub(super) variables: &'a BTreeMap<String, String>,
    /// Whose the app's files are in the image (`uid:gid`).
    pub(super) user: &'a str,
    pub(super) labels: Vec<(String, String)>,
    pub(super) out: Out<'a>,
}

/// `docker exec` for a build in the builder, whose archive has `size` bytes.
fn exec_args(name: &str, job: &Job<'_>, size: usize) -> Vec<OsString> {
    let mut run = args(&["exec", "-i"]);
    if !job.variables.is_empty() {
        run.extend(args(&["-e", VARIABLES]));
    }
    let size = size.to_string();
    run.extend(args(&[name, "sh", "-c", INSIDE, "rast", &job.id, &size]));
    let context = match &job.context {
        Some(seen) => seen.clone(),
        None => format!("{WORK}/{}", job.id),
    };
    run.extend(args(&["--local", &format!("context={context}")]));
    let mut options = vec![
        format!("build-arg:BUILDKIT_CACHE_MOUNT_NS={}", job.app),
        format!("build-arg:RAST_USER={}", job.user),
    ];
    if !job.target.is_empty() {
        options.push(format!("target={}", job.target));
    }
    for (label, value) in &job.labels {
        options.push(format!("label:{label}={value}"));
    }
    for option in &options {
        run.extend(args(&["--opt", option]));
    }
    if !job.variables.is_empty() {
        run.extend(args(&[
            "--secret",
            &format!("id=variables,env={VARIABLES}"),
        ]));
    }
    match job.out {
        Out::Image(tag) => run.extend(args(&["--output", &format!("type=docker,name={tag}")])),
        Out::Files => run.extend(args(&["--output", "type=tar"])),
        Out::Nothing => {}
    }
    run
}

/// A build's Dockerfile, and what stays out of it, as it goes in.
fn packed(job: &Job<'_>) -> io::Result<Vec<u8>> {
    let mut archive = tar::Builder::new(Vec::new());
    let mut add = |name: &str, text: &str| {
        let mut header = tar::Header::new_gnu();
        header.set_size(text.len() as u64);
        header.set_mode(0o644);
        archive.append_data(&mut header, name, text.as_bytes())
    };
    add("Dockerfile", job.dockerfile)?;
    if !job.ignore.is_empty() {
        add("Dockerfile.dockerignore", job.ignore)?;
    }
    archive.into_inner()
}

/// The image RAST looks at projects with: Railpack, which has fetched what it
/// looks versions up with, so a look takes a second and not half a minute.
fn planner_dockerfile() -> String {
    format!(
        "FROM {PLANNER_BASE}\n\
         RUN mkdir /warm && echo '<h1>RAST</h1>' >/warm/index.html \
         && /railpack prepare /warm --plan-out /warm/plan.json \
         && chmod -R a+rwX /tmp/railpack && rm -r /warm\n"
    )
}

fn planner_image() -> String {
    format!(
        "rast-planner:{}",
        short_hash(planner_dockerfile().as_bytes())
    )
}

/// Where a look runs, and at what.
pub(super) struct Look<'a> {
    /// Its container's name.
    pub(super) name: &'a str,
    pub(super) labels: Vec<(String, String)>,
    pub(super) folder: &'a Path,
    /// The releases' owner (`uid:gid`), who may read the folder.
    pub(super) user: &'a str,
    /// The versions the app had before.
    pub(super) versions: &'a [String],
}

/// `docker run` for a look: it reads the project's files and asks for
/// versions, and has no rights, no variables and none of the app's data.
fn look_args(look: &Look<'_>, image: &str) -> Vec<OsString> {
    let mut run = args(&["run", "--rm", "--name", look.name]);
    for (label, value) in &look.labels {
        run.extend(args(&["--label", &format!("{label}={value}")]));
    }
    run.extend(args(&[
        "--hostname",
        "app",
        "--user",
        look.user,
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--network",
        NETWORK,
        "--init",
        "--log-driver",
        "none",
        "--memory",
        "1024m",
        "--memory-swap",
        "1024m",
        "--pids-limit",
        "512",
        "-e",
        "HOME=/tmp",
        "-e",
        PLAN_CONFIG,
        "--mount",
    ]));
    let mut source = OsString::from("type=bind,source=");
    source.push(look.folder);
    source.push(",target=/project,readonly");
    run.push(source);
    run.extend(args(&[
        "--entrypoint",
        "/bin/sh",
        image,
        "-c",
        LOOK_INSIDE,
        "rast",
    ]));
    for version in look.versions {
        run.extend(args(&["--previous", version]));
    }
    run
}

/// What a look found.
pub(super) struct Looked {
    pub(super) plan: Value,
    pub(super) info: Value,
    /// Why there is no plan; empty when there is one.
    pub(super) error: String,
    /// What Railpack said, for whoever wants to read it.
    pub(super) said: String,
}

/// A look's answer, from what it printed.
fn looked(output: &str, said: &str) -> Result<Looked, String> {
    let mut answer: Value = serde_json::from_str(output)
        .map_err(|_| "the look at the project ended without an answer".to_string())?;
    let said: String = said
        .chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect();
    let error = match (answer["code"].as_i64(), answer["plan"].is_object()) {
        (Some(0), true) => String::new(),
        // Railpack's own word for "ask again": a service it needs is away.
        (Some(75), _) => "versions could not be looked up just now; try again in a minute".into(),
        _ => said
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .unwrap_or("the project could not be read")
            .to_string(),
    };
    Ok(Looked {
        plan: answer["plan"].take(),
        info: answer["info"].take(),
        error,
        said,
    })
}

/// Send what a build says and the files it makes to RAST, as they come, until
/// it ends. It goes on when RAST is gone: what it says is then read and
/// dropped.
pub(super) async fn send_built(
    said: impl AsyncRead + Unpin,
    files: Option<impl AsyncRead + Unpin>,
    rast: &mut (impl AsyncWrite + Unpin),
) {
    let (lines, mut all) = mpsc::channel::<String>(4);
    let data = lines.clone();
    let log = async move {
        let mut said = said;
        let mut chunk = vec![0; 8 * 1024];
        let mut kept = Vec::new();
        loop {
            let read = said.read(&mut chunk).await.unwrap_or(0);
            kept.extend_from_slice(&chunk[..read]);
            let line_end = kept.iter().rposition(|byte| *byte == b'\n');
            let whole = match line_end {
                _ if read == 0 => kept.len(),
                Some(at) => at + 1,
                None if kept.len() >= MAX_LOG_PART => kept.len(),
                None => 0,
            };
            if whole > 0 {
                let line = log_line(&String::from_utf8_lossy(&kept[..whole]));
                let _ = lines.send(line).await;
            }
            kept.drain(..whole);
            if read == 0 {
                return;
            }
        }
    };
    let made = async move {
        let Some(mut files) = files else { return };
        let mut part = Vec::with_capacity(MAX_DATA_PART);
        loop {
            part.clear();
            let read = (&mut files)
                .take(MAX_DATA_PART as u64)
                .read_to_end(&mut part)
                .await;
            if read.is_err() || part.is_empty() {
                return;
            }
            let _ = data.send(data_line(&part)).await;
        }
    };
    let send = async {
        let mut heard = true;
        while let Some(line) = all.recv().await {
            if heard {
                heard = rast.write_all(line.as_bytes()).await.is_ok();
            }
        }
    };
    tokio::join!(log, made, send);
}

/// The last words of a log in lines, for an error.
fn last_words(lines: &[u8]) -> String {
    let said: String = lines
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter_map(|line| line["log"].as_str().map(str::to_string))
        .collect();
    let last: Vec<&str> = said
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(3)
        .collect();
    last.into_iter().rev().collect::<Vec<_>>().join(" / ")
}

fn unavailable(message: impl Into<String>) -> Refusal {
    Refusal::new("unavailable", message.into())
}

pub(super) struct Builder {
    options: Arc<WorkerOptions>,
    data_dir: PathBuf,
    name: String,
    share: Share,
    turns: Arc<Semaphore>,
    /// Starting and stopping it, one at a time.
    setup: Mutex<()>,
    /// Making the planner's image, one at a time.
    planner: Mutex<()>,
    /// How many times it was needed: whether it was since a moment ago.
    needed: AtomicU64,
}

impl Builder {
    pub(super) fn new(options: Arc<WorkerOptions>, data_dir: &Path) -> Self {
        let share = share(Host::read());
        Self {
            options,
            data_dir: data_dir.to_path_buf(),
            name: name_of(data_dir),
            share,
            turns: Arc::new(Semaphore::new(share.at_once)),
            setup: Mutex::new(()),
            planner: Mutex::new(()),
            needed: AtomicU64::new(0),
        }
    }

    async fn docker(&self, args: Vec<OsString>, limit: Duration) -> Result<CommandOutput, Refusal> {
        run_docker(&self.options, args, None, limit, MAX_PLAN)
            .await
            .map_err(|error| unavailable(error.message))
    }

    /// A place among the builds that run; none while all are taken.
    pub(super) fn turn(&self) -> Option<OwnedSemaphorePermit> {
        self.turns.clone().try_acquire_owned().ok()
    }

    /// The next free place.
    pub(super) async fn wait_turn(&self) -> Result<OwnedSemaphorePermit, Refusal> {
        match tokio::time::timeout(BUILD_TIMEOUT, self.turns.clone().acquire_owned()).await {
            Ok(Ok(turn)) => Ok(turn),
            _ => Err(Refusal::new(
                "busy",
                "other builds on this server took too long; deploy again later",
            )),
        }
    }

    /// A release's folder as the builder sees it.
    pub(super) fn seen(&self, folder: &Path) -> Option<String> {
        let below = folder.strip_prefix(root(&self.data_dir)).ok()?;
        Some(format!("{APPS}/{}", below.to_str()?))
    }

    async fn fetched(&self, image: &str) -> Result<(), Refusal> {
        let seen = args(&["image", "inspect", "--format", "{{.Id}}", image]);
        if self.docker(seen, QUICK).await?.success {
            return Ok(());
        }
        let pulled = self
            .docker(args(&["pull", "--quiet", image]), FETCH)
            .await?;
        if pulled.success {
            return Ok(());
        }
        Err(unavailable(format!(
            "could not fetch RAST's builder: {}",
            stderr_summary(&pulled)
        )))
    }

    /// Take the builder's container away; what it keeps stays in its volume.
    /// It lets go of many mounts, which takes a busy server a while.
    async fn gone(&self) -> Result<(), Refusal> {
        let _ = self
            .docker(args(&["stop", "--time", "10", &self.name]), START)
            .await;
        let gone = self.docker(args(&["rm", "-f", &self.name]), LEAVE).await?;
        match gone.success {
            true => Ok(()),
            false => Err(unavailable(format!(
                "RAST's builder is still being replaced; deploy again in a minute ({})",
                stderr_summary(&gone)
            ))),
        }
    }

    /// Have the builder running, as this RAST runs it.
    async fn ready(&self) -> Result<(), Refusal> {
        let _one = self.setup.lock().await;
        self.needed.fetch_add(1, Ordering::Relaxed);
        let run = container_args(&self.name, &self.data_dir, self.share, &servers_names());
        let label = run[5].to_string_lossy().into_owned();
        let format = format!(
            "{{{{.State.Running}}}} {LABEL_SPEC}={{{{index .Config.Labels \"{LABEL_SPEC}\"}}}}"
        );
        let found = self
            .docker(
                args(&["container", "inspect", "--format", &format, &self.name]),
                QUICK,
            )
            .await?;
        let (running, made) = found.stdout.trim().split_once(' ').unwrap_or_default();
        let failed = |output: &CommandOutput| {
            unavailable(format!(
                "RAST's builder could not start: {}",
                stderr_summary(output)
            ))
        };
        // Whoever asks has a turn of their own.
        let used = self.turns.available_permits() + 1 < self.share.at_once;
        let started = match Next::of(found.success, made == label, running == "true", used) {
            Next::Make => {
                self.fetched(BUILDKIT).await?;
                if found.success {
                    self.gone().await?;
                }
                Some(self.docker(run, START).await?)
            }
            Next::Start => Some(self.docker(args(&["start", &self.name]), START).await?),
            Next::Use => None,
        };
        if let Some(started) = started.filter(|started| !started.success) {
            return Err(failed(&started));
        }
        // Its program answers a moment after its container runs.
        let since = Instant::now();
        loop {
            let asked = args(&["exec", &self.name, "buildctl", "debug", "workers"]);
            let answer = self.docker(asked, QUICK).await?;
            if answer.success {
                return Ok(());
            }
            if since.elapsed() > START {
                return Err(failed(&answer));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// Build `job`, with what it says and makes going to `rast`: whether it
    /// worked. The caller has a turn. The build stops when this is dropped:
    /// its `docker exec` ends, and with it its input.
    pub(super) async fn build(
        &self,
        job: &Job<'_>,
        rast: &mut (impl AsyncWrite + Unpin),
    ) -> Result<bool, Refusal> {
        self.ready().await?;
        let packed = packed(job).map_err(|e| unavailable(format!("cannot pack a build: {e}")))?;
        let broken = |e: io::Error| unavailable(format!("cannot run Docker: {e}"));
        let mut exec = docker_command(&self.options);
        exec.args(exec_args(&self.name, job, packed.len()))
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .stdout(match job.out {
                Out::Nothing => Stdio::null(),
                Out::Image(_) | Out::Files => Stdio::piped(),
            });
        if !job.variables.is_empty() {
            exec.env(VARIABLES, variables_file(job.variables));
        }
        let mut exec = exec.spawn().map_err(broken)?;
        let (stdin, said, mut made) = (exec.stdin.take(), exec.stderr.take(), exec.stdout.take());
        let keep = match (job.out, made.take_if(|_| matches!(job.out, Out::Image(_)))) {
            (Out::Image(_), Some(image)) => {
                let image = image.into_owned_fd().map_err(broken)?;
                let mut load = docker_command(&self.options);
                load.args(["load", "--quiet"])
                    .stdin(Stdio::from(image))
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped());
                Some(load.spawn().map_err(broken)?)
            }
            _ => None,
        };
        let work = async {
            // Its input stays open until it ends.
            let mut stdin = stdin;
            let send = async {
                if let Some(stdin) = &mut stdin {
                    let _ = stdin.write_all(&packed).await;
                    let _ = stdin.flush().await;
                }
            };
            let hear = async {
                if let Some(said) = said {
                    send_built(said, made, rast).await;
                }
            };
            tokio::join!(send, hear);
            let built = exec.wait().await?;
            let kept = match keep {
                Some(load) => Some(load.wait_with_output().await?),
                None => None,
            };
            io::Result::Ok((built, kept))
        };
        match tokio::time::timeout(BUILD_TIMEOUT, work).await {
            Ok(Ok((built, _))) if !built.success() => Ok(false),
            Ok(Ok((_, Some(kept)))) if !kept.status.success() => {
                let why = String::from_utf8_lossy(&kept.stderr);
                let why: String = why.trim().chars().take(600).collect();
                Err(unavailable(format!(
                    "Docker could not keep the image: {why}"
                )))
            }
            Ok(Ok(_)) => Ok(true),
            Ok(Err(e)) => Err(broken(e)),
            Err(_) => Err(Refusal::new(
                "timeout",
                format!(
                    "it took longer than {} minutes and was stopped",
                    BUILD_TIMEOUT.as_secs().div_ceil(60)
                ),
            )),
        }
    }

    /// Stop the builder once nothing was built for a while. A build that
    /// comes starts it again.
    pub(super) fn rest_later(self: &Arc<Self>) {
        let (this, since) = (self.clone(), self.needed.load(Ordering::Relaxed));
        tokio::spawn(async move {
            tokio::time::sleep(REST_AFTER).await;
            this.rest(since).await;
        });
    }

    async fn rest(&self, since: u64) {
        let _one = self.setup.lock().await;
        let idle = self.turns.available_permits() == self.share.at_once;
        if idle && self.needed.load(Ordering::Relaxed) == since {
            let _ = self.docker(args(&["stop", &self.name]), START).await;
        }
    }

    /// The image RAST looks at projects with, made when it is missing.
    async fn planner(&self) -> Result<String, Refusal> {
        let _one = self.planner.lock().await;
        let image = planner_image();
        let seen = args(&["image", "inspect", "--format", "{{.Id}}", &image]);
        if self.docker(seen, QUICK).await?.success {
            return Ok(image);
        }
        tracing::info!(%image, "preparing the program that looks at projects");
        let _turn = self.wait_turn().await?;
        let none = BTreeMap::new();
        let job = Job {
            id: "planner".into(),
            app: "planner",
            context: None,
            dockerfile: &planner_dockerfile(),
            ignore: "",
            target: "",
            variables: &none,
            user: "0:0",
            labels: vec![(LABEL_PLANNER.into(), "1".into())],
            out: Out::Image(&image),
        };
        let mut said = Vec::new();
        if !self.build(&job, &mut said).await? {
            return Err(unavailable(format!(
                "RAST could not prepare the program that looks at projects: {}",
                last_words(&said)
            )));
        }
        // Those of RAST's versions before.
        let filter = format!("label={LABEL_PLANNER}=1");
        let format = "{{.Repository}}:{{.Tag}}";
        let all = args(&["image", "ls", "--filter", &filter, "--format", format]);
        for old in self.docker(all, QUICK).await?.stdout.lines() {
            if old.starts_with("rast-planner:") && old != image {
                let _ = self.docker(args(&["image", "rm", old]), QUICK).await;
            }
        }
        Ok(image)
    }

    /// Look at a project: how to build and start it, as Railpack says.
    pub(super) async fn look(&self, look: &Look<'_>, config: &str) -> Result<Looked, Refusal> {
        let image = self.planner().await?;
        let _ = self.docker(args(&["rm", "-f", look.name]), QUICK).await;
        let mut docker = docker_command(&self.options);
        docker
            .args(look_args(look, &image))
            .env(PLAN_CONFIG, config)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = docker
            .spawn()
            .map_err(|e| unavailable(format!("cannot run Docker: {e}")))?;
        let output = match tokio::time::timeout(LOOK, child.wait_with_output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => return Err(unavailable(format!("cannot run Docker: {e}"))),
            Err(_) => {
                let _ = self.docker(args(&["rm", "-f", look.name]), QUICK).await;
                return Err(Refusal::new(
                    "timeout",
                    "looking at the project took longer than 3 minutes and was stopped",
                ));
            }
        };
        if output.stdout.len() > MAX_PLAN {
            return Err(unavailable("the project's plan is too long"));
        }
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        let said = text(&output.stderr);
        looked(&text(&output.stdout), &said).map_err(|why| {
            let end: String = said.trim().chars().rev().take(300).collect();
            let end: String = end.chars().rev().collect();
            unavailable(format!("{why}: {end}"))
        })
    }

    /// The ports the program in a container listens on, read from beside it:
    /// its image may have no program that could.
    pub(super) async fn ports(&self, container: &str) -> Result<Vec<Listening>, Refusal> {
        self.fetched(BUILDKIT).await?;
        let read = args(&[
            "run",
            "--rm",
            "--network",
            &format!("container:{container}"),
            "--user",
            "65534:65534",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--log-driver",
            "none",
            "--entrypoint",
            "cat",
            BUILDKIT,
            "/proc/net/tcp",
            "/proc/net/tcp6",
        ]);
        Ok(listening(&self.docker(read, START).await?.stdout))
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, ffi::OsString, path::Path};

    use super::*;
    use crate::{resources::Host, studio::images::BUILDKIT};

    const APP: &str = "3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f";

    fn words(args: &[OsString]) -> String {
        args.iter()
            .map(|arg| arg.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn job<'a>(variables: &'a BTreeMap<String, String>, out: Out<'a>) -> Job<'a> {
        Job {
            id: format!("{APP}-2"),
            app: APP,
            context: Some("/apps/a/releases/2/app".into()),
            dockerfile: "FROM scratch\n",
            ignore: "node_modules\n",
            target: "",
            variables,
            user: "993:980",
            labels: vec![("rast.web.app".into(), APP.into())],
            out,
        }
    }

    #[test]
    fn the_builder_leaves_room_for_the_apps() {
        let at = |cpus, memory_mb| share(Host { cpus, memory_mb });
        let want = |cpus, memory_mb, at_once| Share {
            cpus,
            memory_mb,
            at_once,
        };
        // Never less than a processor and a gigabyte, or nothing builds.
        assert_eq!(at(1, 1024), want(1, 1024, 1));
        assert_eq!(at(2, 2048), want(1, 1536, 1));
        assert_eq!(at(4, 8192), want(3, 4096, 1));
        assert_eq!(at(12, 30720), want(9, 15360, 2));
        assert_eq!(at(16, 8192), want(12, 4096, 1));
        // What is sold as 16 GB says a little less.
        assert_eq!(at(8, 15_990), want(6, 7995, 2));
    }

    #[test]
    fn its_container_has_limits_and_sees_only_releases() {
        let data = Path::new("/var/lib/rast");
        let share = share(Host {
            cpus: 4,
            memory_mb: 8192,
        });
        let args = words(&container_args(&name_of(data), data, share, &[]));
        for part in [
            "--name rast-builder ",
            // What a build's commands leave behind ends with them.
            " --init ",
            "--privileged",
            "--restart no",
            "--cpus 3",
            "--cpu-shares 256",
            "--memory 4096m",
            "type=bind,source=/var/lib/rast/webapps,target=/apps,readonly",
            "type=volume,source=rast-builder,target=/var/lib/buildkit",
            "--label rast.builder.data=/var/lib/rast",
            "--network rast-web",
            BUILDKIT,
        ] {
            assert!(args.contains(part), "{part}: {args}");
        }
        assert_eq!(args.matches("type=bind").count(), 1, "{args}");
        assert!(!args.contains("--publish"), "{args}");
        let config = config(share, &[]);
        for part in [
            "maxUsedSpace = \"10GB\"",
            "minFreeSpace = \"5GB\"",
            "gc = true",
        ] {
            assert!(config.contains(part), "{config}");
        }
    }

    #[test]
    fn a_build_finds_names_where_the_server_does() {
        // systemd-resolved is the server's own: a container cannot ask it.
        let stub = "# made by systemd\nnameserver 127.0.0.53\noptions edns0\nsearch lan\n";
        assert!(nameservers(stub).is_empty());
        let real = "nameserver 192.168.1.1\n nameserver  2001:db8::53 # two\nnameserver fe80::1%eth0\nnameserver ::1\nnameserver x\n";
        let found = nameservers(real);
        assert_eq!(found, ["192.168.1.1", "2001:db8::53"]);
        let share = share(Host {
            cpus: 4,
            memory_mb: 8192,
        });
        let text = config(share, &found);
        assert!(
            text.contains("[dns]\n  nameservers = [\"192.168.1.1\", \"2001:db8::53\"]\n"),
            "{text}"
        );
        // None it can use: BuildKit's own choice.
        assert!(!config(share, &[]).contains("dns"));
    }

    #[test]
    fn a_builder_is_made_again_while_nobody_uses_it() {
        // (found, as this RAST runs it, running, used by another build)
        for (state, next) in [
            ((false, false, false, false), Next::Make),
            ((true, false, true, false), Next::Make),
            ((true, false, true, true), Next::Use),
            ((true, false, false, true), Next::Make),
            ((true, true, false, false), Next::Start),
            ((true, true, true, false), Next::Use),
            ((true, true, true, true), Next::Use),
        ] {
            let (found, same, running, used) = state;
            assert_eq!(Next::of(found, same, running, used), next, "{state:?}");
        }
    }

    #[test]
    fn another_rast_on_the_server_has_a_builder_of_its_own() {
        let one = name_of(Path::new("/var/lib/rast"));
        let two = name_of(Path::new("/home/me/rast/data"));
        assert_eq!(one, "rast-builder");
        assert!(two.starts_with("rast-builder-") && two.len() == "rast-builder-".len() + 8);
        assert_ne!(two, name_of(Path::new("/home/me/other/data")));
    }

    #[test]
    fn a_build_names_its_variables_and_hides_their_values() {
        let variables = BTreeMap::from([("SECRET".to_string(), "hunter2".to_string())]);
        let args = words(&exec_args(
            "rast-builder",
            &job(&variables, Out::Image("t:2")),
            2048,
        ));
        for part in [
            "exec -i -e RAST_VARIABLES rast-builder sh -c",
            "--local context=/apps/a/releases/2/app",
            "--secret id=variables,env=RAST_VARIABLES",
            "--opt build-arg:BUILDKIT_CACHE_MOUNT_NS=3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f",
            "--opt build-arg:RAST_USER=993:980",
            "--opt label:rast.web.app=3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f",
            "--output type=docker,name=t:2",
        ] {
            assert!(args.contains(part), "{part}: {args}");
        }
        assert!(!args.contains("hunter2"), "{args}");
        assert!(!args.contains("target="), "{args}");
        // Without variables there is no secret to ask for.
        let none = BTreeMap::new();
        let args = words(&exec_args("rast-builder", &job(&none, Out::Files), 2048));
        assert!(!args.contains("RAST_VARIABLES"), "{args}");
        assert!(args.contains("--output type=tar"), "{args}");
        let mut tests = job(&none, Out::Nothing);
        tests.target = "rast-tests";
        let args = words(&exec_args("rast-builder", &tests, 2048));
        assert!(args.contains("--opt target=rast-tests"), "{args}");
        assert!(!args.contains("--output"), "{args}");
    }

    #[test]
    fn a_build_gets_its_dockerfile_beside_what_stays_out() {
        let none = BTreeMap::new();
        let packed = packed(&job(&none, Out::Nothing)).unwrap();
        let mut found = BTreeMap::new();
        for entry in tar::Archive::new(packed.as_slice()).entries().unwrap() {
            let mut entry = entry.unwrap();
            let mut text = String::new();
            std::io::Read::read_to_string(&mut entry, &mut text).unwrap();
            let name = entry.path().unwrap().display().to_string();
            found.insert(name, text);
        }
        let want = [
            ("Dockerfile".to_string(), "FROM scratch\n".to_string()),
            (
                "Dockerfile.dockerignore".to_string(),
                "node_modules\n".to_string(),
            ),
        ];
        assert_eq!(found, BTreeMap::from(want));
    }

    #[test]
    fn the_planner_knows_its_tools_before_it_looks() {
        let text = planner_dockerfile();
        assert!(text.contains(crate::studio::images::PLANNER_BASE), "{text}");
        assert!(text.contains("/railpack prepare"), "{text}");
        assert!(planner_image().starts_with("rast-planner:"));
        assert_eq!(planner_image(), planner_image());
    }

    #[test]
    fn a_look_reads_the_project_and_has_no_rights() {
        let look = Look {
            name: "rast-web-x-2-plan",
            labels: vec![("rast.web".into(), "build".into())],
            folder: Path::new("/var/lib/rast/webapps/a/releases/2/app/web"),
            user: "993:980",
            versions: &["node@22.11.0".into()],
        };
        let args = words(&look_args(&look, "rast-planner:1"));
        assert!(args.ends_with(" rast --previous node@22.11.0"), "{args}");
        for part in [
            "--user 993:980",
            "--cap-drop ALL",
            "--security-opt no-new-privileges",
            "--network rast-web",
            "--label rast.web=build",
            "source=/var/lib/rast/webapps/a/releases/2/app/web,target=/project,readonly",
            "-e RAST_PLAN_CONFIG ",
        ] {
            assert!(args.contains(part), "{part}: {args}");
        }
        assert_eq!(args.matches("type=bind").count(), 1, "{args}");
        assert!(!args.contains("/data") && !args.contains("--privileged"));
    }

    #[test]
    fn a_looks_answer_is_read() {
        let found = looked(
            r#"{"code":0,"plan":{"steps":[]},"info":{"detectedProviders":["node"]}}"#,
            "Detected Node\u{1b}[0m\n",
        )
        .unwrap();
        assert_eq!(found.error, "");
        assert_eq!(found.info["detectedProviders"][0], "node");
        assert_eq!(found.said, "Detected Node[0m\n");
        let none = looked(r#"{"code":1}"#, "I looked\nno provider fits\n\n").unwrap();
        assert_eq!(none.error, "no provider fits");
        assert!(none.plan.is_null());
        let away = looked(r#"{"code":75}"#, "timeout").unwrap();
        assert!(away.error.contains("try again"), "{}", away.error);
        assert!(looked("", "killed").is_err());
    }

    #[tokio::test]
    async fn a_builds_log_and_files_reach_rast_side_by_side() {
        let (mut log, said) = tokio::io::duplex(64);
        let (mut made, files) = tokio::io::duplex(64);
        let sent: Vec<u8> = (0..=255u8).cycle().take(MAX_DATA_PART + 5000).collect();
        let bytes = sent.clone();
        let build = tokio::spawn(async move {
            log.write_all(b"#1 one\n").await.unwrap();
            made.write_all(&bytes).await.unwrap();
            log.write_all(b"#2 two\n").await.unwrap();
        });
        let mut heard = Vec::new();
        send_built(said, Some(files), &mut heard).await;
        build.await.unwrap();
        let (mut text, mut got) = (String::new(), Vec::new());
        for line in heard.split(|byte| *byte == b'\n') {
            let Ok(part) = serde_json::from_slice::<serde_json::Value>(line) else {
                continue;
            };
            text.push_str(part["log"].as_str().unwrap_or_default());
            if let Some(data) = part["data"].as_str() {
                use base64::Engine as _;
                let engine = base64::engine::general_purpose::STANDARD;
                got.extend(engine.decode(data).unwrap());
            }
        }
        assert_eq!(text, "#1 one\n#2 two\n");
        assert!(got == sent, "{} of {} bytes", got.len(), sent.len());
    }

    #[test]
    fn a_failed_builds_last_words_are_kept() {
        let said = [
            log_line("#1 a\n#2 b\n"),
            log_line("\n#3 c\n"),
            log_line("ERROR: d\n"),
        ]
        .concat();
        assert_eq!(last_words(said.as_bytes()), "#2 b / #3 c / ERROR: d");
    }
}
