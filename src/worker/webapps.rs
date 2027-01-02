//! Web Apps, the worker's side (see [`crate::studio::containers`] for the
//! requests): a container per deployed app, made from the Terminal sandbox's
//! image with App Center's runtimes, and the one-off container that builds a
//! release.
//!
//! An app sees its own release (`/app`) and its data folder (`/data`),
//! nothing else of the server's files. It runs as the owner of its folder
//! (RAST's service account, never root) without capabilities, on a Docker
//! network of its own where apps do not reach each other, and answers on a
//! port of this server's loopback address, which RAST serves. What belongs to
//! the app whatever its release, such as its database, runs beside it
//! ([`services`]).

mod services;

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader},
    net::{
        unix::{pipe, OwnedReadHalf, OwnedWriteHalf},
        UnixListener, UnixStream,
    },
    sync::Semaphore,
};

use super::{
    apply_socket_permissions,
    builder::{send_built, Builder, Job, Look, Out},
    docker_command, prepare_socket_path,
    sandbox::{args, SandboxLauncher},
    stderr_summary,
    terminal::{self, Shell},
    CommandOutput, WorkerOptions,
};
use crate::{
    config::Config,
    docker::exec::{clamp_size, read_line_capped, MAX_EXEC_SESSIONS},
    resources::{Host, Limits, MIN_WEB_APP_MEMORY_MB},
    server_mysql::Place,
    studio::{
        containers::{
            app_dir, check_env, control_socket, exec_timeout, log_line, release_dir, valid_app,
            valid_part, ImageFrom, ImageOutput, Listed, Program, Request, APP_MOUNT, APP_PORT,
            BUILD_TIMEOUT, DATA_MOUNT, EXEC_TIMEOUT, MAX_COMMAND,
        },
        images, mysql,
        plan::{DOCKERFILE, LANGUAGE_IMAGES},
    },
    terminal::helper::Refusal,
};

const QUICK: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);
/// What an app gets to finish its requests before it is ended, in seconds.
const STOP_GRACE: u32 = 10;
/// A background program gets longer: the worker of a queue ends its job.
const PROGRAM_GRACE: u32 = 30;
pub(super) const NETWORK: &str = "rast-web";
const LABEL: &str = "rast.web";
const LABEL_APP: &str = "rast.web.app";
const LABEL_RELEASE: &str = "rast.web.release";
/// The background program that runs in it, beside the release's own.
const LABEL_PART: &str = "rast.web.part";
/// Whose app it is: two RASTs on one server leave each other's alone.
const LABEL_DATA: &str = "rast.web.data";
/// The longest request line.
const MAX_REQUEST: usize = 1024 * 1024;
/// What Railpack may be told besides a project's own files.
const MAX_PLAN_CONFIG: usize = 64 * 1024;
/// The most of what Railpack said about a project.
const MAX_SAID: usize = 16 * 1024;
/// The shell of an app's terminal: bash when its image has one, else sh.
/// RAST's account has no name in the image, so the prompt is where it is.
const APP_SHELL: &str = r"if command -v bash >/dev/null 2>&1; then PS1='\w\$ ' exec bash --norc; else PS1='$ ' exec sh; fi";

/// In front of every build: Composer is no runtime of App Center's, so it is
/// fetched once per app, checked against the sum its site publishes.
const BUILD_TOOLS: &str = r#"composer() {
  if [ ! -s /cache/composer.phar ]; then
    local from=https://getcomposer.org/download/latest-stable/composer.phar sum
    curl -fsSL -o /cache/composer.new "$from"
    sum=$(curl -fsSL "$from.sha256")
    echo "${sum%% *}  /cache/composer.new" | sha256sum --check --quiet
    mv /cache/composer.new /cache/composer.phar
  fi
  php /cache/composer.phar "$@"
}
"#;

pub(super) struct WebApps {
    sandbox: SandboxLauncher,
    options: Arc<WorkerOptions>,
    data_dir: PathBuf,
    listener: UnixListener,
    socket: PathBuf,
    allowed_uid: u32,
    /// The apps' terminals that are open.
    terminals: Arc<Semaphore>,
    builder: Arc<Builder>,
}

/// Bind the Web Apps socket next to the worker's.
pub(super) fn start(cfg: &Config, options: &Arc<WorkerOptions>) -> std::io::Result<WebApps> {
    let socket = control_socket(&options.socket_path);
    prepare_socket_path(&socket)?;
    let listener = UnixListener::bind(&socket)?;
    apply_socket_permissions(&socket)?;
    // SAFETY: geteuid never fails.
    let allowed_uid = options
        .allowed_peer_uid
        .unwrap_or_else(|| unsafe { libc::geteuid() });
    tracing::info!(socket = %socket.display(), "web apps listening");
    Ok(WebApps {
        sandbox: SandboxLauncher::new(cfg, options.clone()),
        options: options.clone(),
        data_dir: cfg.data_dir.clone(),
        listener,
        socket,
        allowed_uid,
        terminals: Arc::new(Semaphore::new(MAX_EXEC_SESSIONS)),
        builder: Arc::new(Builder::new(options.clone(), &cfg.data_dir)),
    })
}

/// A release's folders, checked, and who owns them.
#[derive(Debug)]
struct Folders {
    app: PathBuf,
    /// The release itself (its `build.log`).
    release: PathBuf,
    data: PathBuf,
    cache: PathBuf,
    uid: u32,
    gid: u32,
}

fn unavailable(message: impl Into<String>) -> Refusal {
    Refusal::new("unavailable", message.into())
}

/// The release's folders: real folders, not root's, at their fixed places.
fn folders(data_dir: &Path, app: &str, release: u32) -> Result<Folders, Refusal> {
    if !valid_app(app) || release == 0 {
        return Err(Refusal::new("invalid", "not a web app's release"));
    }
    if data_dir.to_string_lossy().contains(',') {
        return Err(unavailable("RAST's data folder has a comma in its path"));
    }
    let base = app_dir(data_dir, app);
    let release = release_dir(data_dir, app, release);
    let found = Folders {
        app: release.join("app"),
        data: base.join("data"),
        cache: base.join("cache"),
        release,
        uid: 0,
        gid: 0,
    };
    let mut owner = None;
    for dir in [&found.release, &found.app, &found.data, &found.cache] {
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|_| unavailable("the release's files are gone; deploy again"))?;
        if !meta.file_type().is_dir() || meta.uid() == 0 || meta.gid() == 0 {
            return Err(unavailable("the release's folder cannot be used"));
        }
        if *owner.get_or_insert((meta.uid(), meta.gid())) != (meta.uid(), meta.gid()) {
            return Err(unavailable("the release's folders have different owners"));
        }
    }
    let (uid, gid) = owner.unwrap_or_default();
    Ok(Folders { uid, gid, ..found })
}

/// A folder of a release's files: a real one inside them, whatever links lead
/// to it.
fn inside(app: &Path, root: &str) -> Result<PathBuf, Refusal> {
    let gone = || Refusal::new("invalid", "the project has no such folder");
    let base = std::fs::canonicalize(app).map_err(|_| gone())?;
    let real = std::fs::canonicalize(app.join(root)).map_err(|_| gone())?;
    let below = real.strip_prefix(&base).map_err(|_| gone())?;
    if !real.is_dir() || below.to_str().is_none_or(|path| path.contains(',')) {
        return Err(gone());
    }
    Ok(app.join(below))
}

/// The release's build log, as a build or its tests write it.
const BUILD_LOG: &str = "build.log";
/// Where a build or its tests find it.
const RELEASE_LOG: &str = "/release/build.log";

/// Whether the release's build log is as RAST readies it before a build,
/// its tests or its image: a file of the release's owner, not a link. It is
/// all a build gets of the release's folder, which the worker (RAST's group)
/// only reads.
fn log_ready(folders: &Folders, meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_file() && (meta.uid(), meta.gid()) == (folders.uid, folders.gid)
}

fn log_not_ready() -> Refusal {
    unavailable("the release's build log is not ready; deploy again")
}

/// The release's build log, checked before a build or its tests start.
fn build_log(folders: &Folders) -> Result<(), Refusal> {
    match std::fs::symlink_metadata(folders.release.join(BUILD_LOG)) {
        Ok(meta) if log_ready(folders, &meta) => Ok(()),
        _ => Err(log_not_ready()),
    }
}

/// The app's database socket folder: RAST's own, next to its releases.
fn database_dir(
    data_dir: &Path,
    app: &str,
    place: Place,
    folders: &Folders,
) -> Result<PathBuf, Refusal> {
    let dir = mysql::socket_dir(data_dir, app, place);
    let meta = std::fs::symlink_metadata(&dir)
        .map_err(|_| unavailable("the app's database is not ready; deploy again"))?;
    if !meta.file_type().is_dir() || (meta.uid(), meta.gid()) != (folders.uid, folders.gid) {
        return Err(unavailable("the app's database folder cannot be used"));
    }
    Ok(dir)
}

fn container(app: &str, release: u32) -> String {
    format!("rast-web-{app}-{release}")
}

/// Whether a container of an app is one of its background programs.
fn is_program(name: &str) -> bool {
    name.rsplit_once("-p-")
        .is_some_and(|(release, part)| valid_part(part) && !release.is_empty())
}

/// The container of a release's background program `part`; of the release
/// itself when that is empty.
fn container_of(app: &str, release: u32, part: &str) -> String {
    match part {
        "" => container(app, release),
        part => format!("{}-p-{part}", container(app, release)),
    }
}

/// The container that is asked for: of what runs beside the app (`service`),
/// of a background program of the release, or the release's own.
fn named(app: &str, release: u32, part: &str, service: &str) -> Result<String, Refusal> {
    if !valid_app(app)
        || ![part, service]
            .iter()
            .all(|one| one.is_empty() || valid_part(one))
    {
        return Err(Refusal::new("invalid", "not a web app"));
    }
    Ok(match service {
        "" => container_of(app, release, part),
        service => services::service_container(app, service),
    })
}

/// What a container has to be before a shell is opened in it: the one RAST
/// made, as RAST makes it. One of that name made otherwise could reach more
/// of the server than the app does.
struct Expected {
    name: String,
    /// Each of its labels that says what it is.
    labels: Vec<(&'static str, String)>,
    network: String,
    /// `uid:gid`: its folders' owner.
    user: String,
    /// The folders it may have, and whether it may write in them.
    mounts: Vec<(PathBuf, bool)>,
}

/// Whether `found`, Docker's inspection of a container, is `want`.
fn confined(found: &Value, want: &Expected) -> bool {
    let (config, host) = (&found["Config"], &found["HostConfig"]);
    let label = |name: &str| config["Labels"][name].as_str().unwrap_or_default();
    let words = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_ascii_lowercase)
            .collect()
    };
    let none = |value: &Value| value.as_array().is_none_or(Vec::is_empty);
    let options = words(&host["SecurityOpt"]);
    let ours = want.labels.iter().all(|(name, is)| label(name) == is);
    let alone = config["User"].as_str() == Some(want.user.as_str())
        && host["Privileged"] == Value::Bool(false)
        && words(&host["CapDrop"]).iter().any(|cap| cap == "all")
        && none(&host["CapAdd"])
        && options
            .iter()
            .any(|one| one == "no-new-privileges" || one == "no-new-privileges:true")
        && !options
            .iter()
            .any(|one| one.contains("unconfined") || one.contains("disable"))
        && host["NetworkMode"].as_str() == Some(want.network.as_str())
        && [
            "PidMode",
            "IpcMode",
            "UTSMode",
            "UsernsMode",
            "CgroupnsMode",
        ]
        .iter()
        .all(|mode| host[*mode].as_str() != Some("host"))
        && none(&host["Devices"])
        && none(&host["DeviceRequests"]);
    let fits = |mount: &Value| match mount["Type"].as_str() {
        // What its image keeps apart (VOLUME), and memory.
        Some("volume" | "tmpfs") => true,
        Some("bind") => {
            let source = Path::new(mount["Source"].as_str().unwrap_or_default());
            let writes = mount["RW"].as_bool() != Some(false);
            want.mounts
                .iter()
                .any(|(dir, writable)| dir == source && (*writable || !writes))
        }
        _ => false,
    };
    let mounts = found["Mounts"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    ours && alone && mounts.iter().all(fits)
}

fn mount(source: &Path, target: &Path, readonly: bool) -> OsString {
    let mut value = OsString::from("type=bind,source=");
    value.push(source);
    value.push(",target=");
    value.push(target);
    if readonly {
        value.push(",readonly");
    }
    value
}

/// What a container runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flavor {
    /// The Terminal sandbox's image, with App Center's runtimes.
    Shell,
    /// A language's official image ([`LANGUAGE_IMAGES`]), with its own
    /// tools on its own `PATH`.
    Language,
    /// The image the release's Dockerfile made: its own folder, its own
    /// command when it has no other, and the port its app answers on.
    Built { port: u16 },
}

impl Flavor {
    fn port(self) -> u16 {
        match self {
            Flavor::Built { port } => port,
            _ => APP_PORT,
        }
    }
}

/// The name of the image a release's Dockerfile made.
fn image_tag(app: &str, release: u32) -> String {
    format!("rast-web-{app}:{release}")
}

/// The one TCP port an image says it answers on, from
/// `docker image inspect --format '{{json .Config.ExposedPorts}}'`;
/// with none, or more than one, the app answers on `$PORT`.
fn exposed_port(text: &str) -> u16 {
    let Ok(Value::Object(ports)) = serde_json::from_str::<Value>(text.trim()) else {
        return APP_PORT;
    };
    let tcp: Vec<u16> = ports
        .keys()
        .filter_map(|key| key.strip_suffix("/tcp")?.parse().ok())
        .filter(|port| *port != 0)
        .collect();
    match tcp.as_slice() {
        [one] => *one,
        _ => APP_PORT,
    }
}

/// The port inside a container that RAST reaches it on, from its
/// `HostConfig.PortBindings`.
fn bound_port(text: &str) -> Option<u16> {
    let bindings: BTreeMap<String, Value> = serde_json::from_str(text.trim()).ok()?;
    bindings
        .keys()
        .find_map(|key| key.strip_suffix("/tcp")?.parse().ok())
}

/// What the layers in these histories take (when each was made, its size in
/// bytes and its command, with tabs between): images of one app share most.
fn layers_size(histories: &str) -> u64 {
    let layers: BTreeSet<&str> = histories.lines().collect();
    let size = |line: &&str| line.split('\t').nth(1)?.trim().parse::<u64>().ok();
    layers.iter().filter_map(size).sum()
}

struct Spec<'a> {
    name: &'a str,
    data_dir: &'a Path,
    app: &'a str,
    release: u32,
    /// The background program it is; empty: the release's own container.
    part: &'a str,
    folders: &'a Folders,
    runtimes: Option<(&'a Path, &'a Path)>,
    /// Names only: the values go to the Docker command's environment, so
    /// they are not in the server's process list.
    env: Vec<&'a str>,
    limits: Limits,
    image: &'a str,
    flavor: Flavor,
    command: &'a str,
    build: bool,
    /// A build that runs the tests: its output goes after the build's.
    tests: bool,
    /// The app's database socket folder, for [`mysql::SOCKET_DIR`].
    database: Option<&'a Path>,
    /// The port the app listens on, when that is not `$PORT`.
    port: Option<u16>,
    /// It joins another network before it starts: it is made only.
    joins: bool,
}

/// How a release's container is started.
#[derive(Default)]
struct How<'a> {
    build: bool,
    tests: bool,
    database: Option<Place>,
    port: Option<u16>,
    part: &'a str,
}

/// Fetch the branch's newest commit into the release: its files in
/// `source`, its name in `source.commit`.
const GIT_FETCH: &str = r#"exec >>/release/build.log 2>&1
set -eu
printf '%s
' '== RAST: source =='
rm -rf /release/.git-fetch /release/source /release/source.commit
git init -q --bare /release/.git-fetch
git -C /release/.git-fetch fetch --quiet --depth 1 --no-tags -- "$RAST_GIT_URL" "+refs/heads/$RAST_GIT_BRANCH:refs/rast/fetched"
commit=$(git -C /release/.git-fetch rev-parse --verify refs/rast/fetched)
mkdir /release/source
git -C /release/.git-fetch archive --format=tar refs/rast/fetched | tar -x --no-same-owner -C /release/source
rm -rf /release/.git-fetch
printf '%s
' "$commit" >/release/source.commit
printf '%s at %s
' "$RAST_GIT_BRANCH" "$commit"
"#;

/// What a release's build and its tests print first in its build log, after
/// where its files came from.
pub const BUILD_HEADER: &str = "== RAST: build ==";
pub const TESTS_HEADER: &str = "== RAST: tests ==";

/// `docker run …` for a release or its build.
fn run_args(spec: Spec<'_>) -> Vec<OsString> {
    let folders = spec.folders;
    let built = matches!(spec.flavor, Flavor::Built { .. });
    let port = spec.flavor.port();
    let mut run = args(&[
        if spec.joins { "create" } else { "run" },
        "--name",
        spec.name,
        "--label",
        &format!("{LABEL}={}", if spec.build { "build" } else { "1" }),
        "--label",
        &format!("{LABEL_APP}={}", spec.app),
        "--label",
        &format!("{LABEL_RELEASE}={}", spec.release),
        "--label",
        &format!("{LABEL_DATA}={}", spec.data_dir.display()),
        "--hostname",
        "app",
        "--user",
        &format!("{}:{}", folders.uid, folders.gid),
        "--tmpfs",
        "/tmp:rw,exec,nosuid,nodev,mode=1777",
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--network",
        NETWORK,
        "--init",
        "--restart",
        // A release proves itself first ([`Request::Keep`]).
        if spec.part.is_empty() {
            "no"
        } else {
            "unless-stopped"
        },
        "-e",
        "LANG=C.UTF-8",
        "-e",
        &format!("PORT={port}"),
        "-e",
        "HOST=0.0.0.0",
        "-e",
        &format!("DATA_DIR={DATA_MOUNT}"),
    ]);
    // An image of its own keeps its own folder, and may write in it: its
    // files are not the release's, which stay out of it.
    if !built {
        run.extend(args(&["--read-only", "--workdir", APP_MOUNT]));
    }
    if spec.build {
        run.extend(args(&[
            "--rm",
            "--log-driver",
            "none",
            "-e",
            "HOME=/cache",
            "-e",
            "CI=true",
            "-e",
            "NO_COLOR=1",
        ]));
    } else {
        if !spec.joins {
            run.push("--detach".into());
        }
        run.extend(args(&[
            "--log-driver",
            "local",
            "--log-opt",
            "max-size=5m",
            "--log-opt",
            "max-file=2",
            "-e",
            &format!("HOME={DATA_MOUNT}"),
        ]));
        if spec.part.is_empty() {
            let to = format!("127.0.0.1::{}", spec.port.unwrap_or(port));
            run.extend(args(&["--publish", &to]));
        } else {
            run.extend(args(&["--label", &format!("{LABEL_PART}={}", spec.part)]));
        }
        if !spec.env.contains(&"NODE_ENV") {
            run.extend(args(&["-e", "NODE_ENV=production"]));
        }
    }
    if let Some(memory) = spec.limits.memory_mb {
        let size = format!("{memory}m");
        run.extend(args(&["--memory", &size, "--memory-swap", &size]));
    }
    if let Some(cpus) = spec.limits.cpus {
        run.extend(args(&["--cpus", &cpus.to_string()]));
    }
    for name in &spec.env {
        run.extend(args(&["-e", name]));
    }
    let mut mounts = Vec::new();
    if !built {
        mounts.push(mount(&folders.app, Path::new(APP_MOUNT), false));
    }
    if spec.build {
        mounts.push(mount(&folders.cache, Path::new("/cache"), false));
        // Of the release's folder only its log: RAST reads that folder and
        // serves pages from it, so what a build runs has no say over it.
        mounts.push(mount(
            &folders.release.join(BUILD_LOG),
            Path::new(RELEASE_LOG),
            false,
        ));
    } else {
        mounts.push(mount(&folders.data, Path::new(DATA_MOUNT), false));
        if let Some(dir) = spec.database {
            mounts.push(mount(dir, Path::new(mysql::SOCKET_DIR), true));
        }
    }
    // Another image keeps its own PATH, where its tools are.
    if spec.flavor == Flavor::Shell {
        let mut path = OsString::from("PATH=");
        if let Some((bin, runtimes)) = spec.runtimes {
            mounts.push(mount(bin, bin, true));
            mounts.push(mount(runtimes, runtimes, true));
            if !bin.as_os_str().as_encoded_bytes().contains(&b':') {
                path.push(bin);
                path.push(":");
            }
        }
        path.push("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin");
        run.push("-e".into());
        run.push(path);
    }
    for value in mounts {
        run.push("--mount".into());
        run.push(value);
    }
    run.push(spec.image.into());
    // The image's own command, when the project names none.
    if built && !spec.build && spec.command.trim().is_empty() {
        return run;
    }
    run.extend(args(&[if built { "/bin/sh" } else { "/bin/bash" }, "-c"]));
    let tools = if spec.flavor == Flavor::Shell {
        BUILD_TOOLS
    } else {
        ""
    };
    run.push(if spec.build {
        // Its output goes where RAST reads it while it runs, after what the
        // log says already: where the files came from, the build's own.
        let header = if spec.tests {
            TESTS_HEADER
        } else {
            BUILD_HEADER
        };
        format!(
            "exec >>/release/build.log 2>&1\nprintf '\\n%s\\n' '{header}'\nset -e\n{tools}{}",
            spec.command
        )
        .into()
    } else {
        spec.command.into()
    });
    run
}

/// `127.0.0.1:49153->8080/tcp` → 49153: an app publishes one port, on
/// this server's loopback address only.
fn published_port(text: &str) -> Option<u16> {
    text.split(',').find_map(|part| {
        let (from, to) = part.trim().split_once("->")?;
        to.ends_with("/tcp")
            .then(|| from.strip_prefix("127.0.0.1:")?.parse().ok())
            .flatten()
    })
}

fn parse_listed(line: &str) -> Option<Listed> {
    let mut parts = line.split('\t');
    let app = parts.next()?.to_string();
    let release = parts.next()?.parse().ok()?;
    let running = parts.next()? == "running";
    let port = parts.next().and_then(published_port);
    let part = parts.next().unwrap_or_default().to_string();
    valid_app(&app).then_some(Listed {
        app,
        release,
        running,
        port,
        part,
    })
}

/// A line of [`PROGRAM_FORMAT`].
fn parse_program(line: &str) -> Option<Program> {
    let mut parts = line.split('\t');
    Some(Program {
        name: parts.next().filter(|name| valid_part(name))?.to_string(),
        running: parts.next()? == "true",
        restarts: parts.next()?.parse().ok()?,
        code: parts.next()?.trim().parse().ok()?,
    })
}

/// Docker's two log streams in the order they were printed, without the
/// times Docker put in front.
fn in_order(out: &str, err: &str, lines: usize) -> Vec<String> {
    let mut all: Vec<(&str, &str)> = out
        .lines()
        .chain(err.lines())
        .map(|line| line.split_once(' ').unwrap_or((line, "")))
        .collect();
    all.sort_by_key(|(time, _)| *time);
    let skip = all.len().saturating_sub(lines);
    all.into_iter()
        .skip(skip)
        .map(|(_, text)| text.to_string())
        .collect()
}

impl WebApps {
    /// Ask Docker something it answers at once.
    async fn quick(&self, words: &[&str]) -> Result<CommandOutput, Refusal> {
        let output = self.sandbox.docker(args(words), QUICK).await;
        output.map_err(unavailable)
    }

    async fn image_ready(&self) -> Result<(), Refusal> {
        if self.sandbox.image_present().await {
            return Ok(());
        }
        if !self.sandbox.building() {
            self.sandbox.start_build();
        }
        Err(Refusal::new(
            "preparing",
            "Web Apps is still being set up on this server; deploy again in a few minutes",
        ))
    }

    /// What a release runs in: the image's name and how it is run.
    async fn flavor(
        &self,
        app: &str,
        release: u32,
        image: &str,
    ) -> Result<(String, Flavor), Refusal> {
        if image.is_empty() {
            self.image_ready().await?;
            return Ok((self.sandbox.image.clone(), Flavor::Shell));
        }
        if LANGUAGE_IMAGES.contains(&image) {
            self.pull(image).await?;
            return Ok((image.to_string(), Flavor::Language));
        }
        if image != DOCKERFILE {
            return Err(Refusal::new("invalid", "not an image Web Apps runs"));
        }
        let tag = image_tag(app, release);
        let seen = self
            .sandbox
            .docker(
                args(&[
                    "image",
                    "inspect",
                    "--format",
                    "{{json .Config.ExposedPorts}}",
                    &tag,
                ]),
                QUICK,
            )
            .await
            .map_err(unavailable)?;
        if !seen.success {
            return Err(unavailable(
                "the release's image is gone; deploy again to make it",
            ));
        }
        let port = exposed_port(&seen.stdout);
        Ok((tag, Flavor::Built { port }))
    }

    /// Fetch a language's official image the first time it is needed.
    async fn pull(&self, image: &str) -> Result<(), Refusal> {
        let seen = self
            .sandbox
            .docker(
                args(&["image", "inspect", "--format", "{{.Id}}", image]),
                QUICK,
            )
            .await;
        if seen.is_ok_and(|output| output.success) {
            return Ok(());
        }
        let pulled = self
            .sandbox
            .docker(args(&["pull", "--quiet", image]), BUILD_TIMEOUT)
            .await
            .map_err(unavailable)?;
        if pulled.success {
            Ok(())
        } else {
            Err(unavailable(format!(
                "could not fetch {image}: {}",
                stderr_summary(&pulled)
            )))
        }
    }

    /// Make the release's image from its Dockerfile ([`Request::Image`]).
    /// What Docker says goes to RAST, which adds it to the release's log: the
    /// worker's service may only read the releases.
    async fn build_image(
        &self,
        app: &str,
        release: u32,
        rast: &mut OwnedWriteHalf,
    ) -> Result<Value, Refusal> {
        let folders = folders(&self.data_dir, app, release)?;
        let dockerfile = folders.app.join("Dockerfile");
        match std::fs::symlink_metadata(&dockerfile) {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => return Err(Refusal::new("invalid", "the release has no Dockerfile")),
        }
        let tag = image_tag(app, release);
        let mut build = args(&[
            "build",
            "--progress=plain",
            "--tag",
            &tag,
            "--label",
            &format!("{LABEL_APP}={app}"),
            "--label",
            &format!("{LABEL_RELEASE}={release}"),
            "--label",
            &format!("{LABEL_DATA}={}", self.data_dir.display()),
            "--file",
        ]);
        build.push(dockerfile.into());
        build.push(folders.app.clone().into());
        // One pipe for both streams keeps their lines in order.
        let unread = |e: std::io::Error| unavailable(format!("cannot read what Docker says: {e}"));
        let (said, out) = std::io::pipe().map_err(unread)?;
        let said = pipe::Receiver::from_owned_fd(said.into()).map_err(unread)?;
        let mut docker = docker_command(&self.options);
        docker
            .args(build)
            .env("DOCKER_BUILDKIT", "1")
            .stdin(Stdio::null())
            .stderr(Stdio::from(out.try_clone().map_err(unread)?))
            .stdout(Stdio::from(out));
        let mut child = docker
            .spawn()
            .map_err(|e| unavailable(format!("cannot run Docker: {e}")))?;
        // The pipe ends when Docker does, not with RAST's own ends of it.
        drop(docker);
        let built = async {
            let _ = rast
                .write_all(log_line(&format!("\n{BUILD_HEADER}\n")).as_bytes())
                .await;
            send_log(said, rast).await;
            child.wait().await
        };
        match tokio::time::timeout(BUILD_TIMEOUT, built).await {
            Ok(Ok(status)) => Ok(json!({
                "success": status.success(),
                "error": if status.success() { "" } else { "the Dockerfile did not build" },
            })),
            Ok(Err(e)) => Err(unavailable(format!("cannot run Docker: {e}"))),
            Err(_) => Err(Refusal::new(
                "timeout",
                format!(
                    "it took longer than {} minutes and was stopped",
                    BUILD_TIMEOUT.as_secs().div_ceil(60)
                ),
            )),
        }
    }

    /// Build a release's image, or its files, from a text
    /// ([`Request::Image`] with `from`). It stops when this is dropped.
    async fn build_from(
        &self,
        app: &str,
        release: u32,
        from: &ImageFrom,
        rast: &mut OwnedWriteHalf,
    ) -> Result<Value, Refusal> {
        let invalid = |why: String| Refusal::new("invalid", why);
        images::clean_dockerfile(&from.dockerfile).map_err(invalid)?;
        let target = images::clean_target(&from.target).map_err(invalid)?;
        check_env(&from.variables).map_err(invalid)?;
        let folders = folders(&self.data_dir, app, release)?;
        let folder = inside(&folders.app, &from.root)?;
        let context = self
            .builder
            .seen(&folder)
            .ok_or_else(|| unavailable("the release's folder cannot be used"))?;
        self.network().await?;
        let (header, tag) = match from.output {
            ImageOutput::Nothing => (TESTS_HEADER, String::new()),
            _ => (BUILD_HEADER, image_tag(app, release)),
        };
        let mut say = format!("\n{header}\n");
        let turn = self.builder.turn();
        if turn.is_none() {
            say.push_str("Another build runs on this server. This one starts right after it.\n");
        }
        let _ = rast.write_all(log_line(&say).as_bytes()).await;
        let turn = match turn {
            Some(turn) => turn,
            None => self.builder.wait_turn().await?,
        };
        let job = Job {
            id: format!("{app}-{release}"),
            app,
            context: Some(context),
            dockerfile: &from.dockerfile,
            ignore: &from.ignore,
            target: &target,
            variables: &from.variables,
            user: &format!("{}:{}", folders.uid, folders.gid),
            labels: self.labels(app, release),
            out: match from.output {
                ImageOutput::Image => Out::Image(&tag),
                ImageOutput::Files => Out::Files,
                ImageOutput::Nothing => Out::Nothing,
            },
        };
        let built = self.builder.build(&job, rast).await;
        drop(turn);
        let built = built?;
        Ok(json!({
            "success": built,
            "error": if built { "" } else { "the build did not work" },
        }))
    }

    /// Say how to build and start a release's files ([`Request::Plan`]).
    async fn plan(
        &self,
        app: &str,
        release: u32,
        root: &str,
        (config, versions): (&str, &[String]),
    ) -> Result<Value, Refusal> {
        images::clean_versions(versions).map_err(|why| Refusal::new("invalid", why))?;
        if config.len() > MAX_PLAN_CONFIG || config.contains('\0') {
            return Err(Refusal::new("invalid", "not a plan's settings"));
        }
        let folders = folders(&self.data_dir, app, release)?;
        let folder = inside(&folders.app, root)?;
        self.network().await?;
        let mut labels = self.labels(app, release);
        labels.push((LABEL.into(), "build".into()));
        let look = Look {
            name: &format!("{}-plan", container(app, release)),
            labels,
            folder: &folder,
            user: &format!("{}:{}", folders.uid, folders.gid),
            versions,
        };
        let looked = self.builder.look(&look, config).await?;
        let said: String = looked.said.chars().take(MAX_SAID).collect();
        Ok(json!({
            "success": looked.error.is_empty(),
            "error": looked.error,
            "plan": looked.plan,
            "info": looked.info,
            "said": said,
        }))
    }

    /// Whose a container or an image is.
    fn labels(&self, app: &str, release: u32) -> Vec<(String, String)> {
        vec![
            (LABEL_APP.into(), app.into()),
            (LABEL_RELEASE.into(), release.to_string()),
            (LABEL_DATA.into(), self.data_dir.display().to_string()),
        ]
    }

    /// The images made for a release, or for all of the app's.
    async fn images_of(&self, app: &str, release: Option<u32>) -> Result<Vec<String>, Refusal> {
        if !valid_app(app) {
            return Err(Refusal::new("invalid", "not a web app"));
        }
        let mut list = args(&[
            "image",
            "ls",
            "--quiet",
            "--no-trunc",
            "--filter",
            &format!("label={LABEL_APP}={app}"),
            "--filter",
            &format!("label={LABEL_DATA}={}", self.data_dir.display()),
        ]);
        if let Some(number) = release {
            list.extend(args(&[
                "--filter",
                &format!("label={LABEL_RELEASE}={number}"),
            ]));
        }
        let found = self
            .sandbox
            .docker(list, QUICK)
            .await
            .map_err(unavailable)?;
        if !found.success {
            return Ok(Vec::new());
        }
        let mut ids: Vec<String> = found
            .stdout
            .split_whitespace()
            .map(str::to_string)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    /// Remove the images a release's Dockerfile made, or all of the app's.
    async fn drop_images(&self, app: &str, release: Option<u32>) -> Result<Value, Refusal> {
        let ids = self.images_of(app, release).await?;
        if !ids.is_empty() {
            let mut remove = args(&["image", "rm", "--force"]);
            remove.extend(ids.iter().map(OsString::from));
            let _ = self.sandbox.docker(remove, QUICK).await;
        }
        Ok(json!({}))
    }

    /// What the app's images take on the disk, each layer once.
    async fn image_sizes(&self, app: &str) -> Result<Value, Refusal> {
        let mut layers = String::new();
        for id in self.images_of(app, None).await? {
            let format = "{{.CreatedAt}}\t{{.Size}}\t{{.CreatedBy}}";
            let history = args(&[
                "image",
                "history",
                "--no-trunc",
                "--human=false",
                "--format",
                format,
                &id,
            ]);
            let said = self.sandbox.docker(history, QUICK).await;
            layers.push_str(&said.map_err(unavailable)?.stdout);
        }
        Ok(json!({ "bytes": layers_size(&layers) }))
    }

    /// The apps' own network, where containers do not reach each other.
    async fn network(&self) -> Result<(), Refusal> {
        let seen = self
            .sandbox
            .docker(args(&["network", "inspect", NETWORK]), QUICK)
            .await;
        if seen.is_ok_and(|output| output.success) {
            return Ok(());
        }
        let made = self
            .sandbox
            .docker(
                args(&[
                    "network",
                    "create",
                    "--driver",
                    "bridge",
                    "--opt",
                    "com.docker.network.bridge.enable_icc=false",
                    "--label",
                    &format!("{LABEL}=1"),
                    NETWORK,
                ]),
                QUICK,
            )
            .await
            .map_err(unavailable)?;
        // Two deploys at once: the other one made it.
        if made.success || made.stderr.contains("already exists") {
            return Ok(());
        }
        Err(unavailable(format!(
            "could not make the apps' network: {}",
            stderr_summary(&made)
        )))
    }

    async fn start_container(
        &self,
        (app, release, image): (&str, u32, &str),
        command: &str,
        env: &BTreeMap<String, String>,
        limits: Limits,
        how: How<'_>,
    ) -> Result<(bool, String), Refusal> {
        let How {
            build,
            tests,
            database,
            port,
            part,
        } = how;
        if !part.is_empty() && !valid_part(part) {
            return Err(Refusal::new("invalid", "not a program's name"));
        }
        // Only an image of its own may run without a command: its own.
        let own_command = image == DOCKERFILE && !build && part.is_empty();
        if (command.trim().is_empty() && !own_command)
            || command.len() > MAX_COMMAND
            || command.contains('\0')
        {
            return Err(Refusal::new("invalid", "not a command"));
        }
        check_env(env).map_err(|why| Refusal::new("invalid", why))?;
        let folders = folders(&self.data_dir, app, release)?;
        if build {
            build_log(&folders)?;
        }
        let socket_dir = database
            .filter(|_| !build)
            .map(|place| database_dir(&self.data_dir, app, place, &folders))
            .transpose()?;
        let (image, flavor) = self.flavor(app, release, image).await?;
        self.network().await?;
        let joins = match build {
            true => None,
            false => self.joins(app).await,
        };
        let name = match build {
            true => format!("{}-build", container(app, release)),
            false => container_of(app, release, part),
        };
        let _ = self.quick(&["rm", "-f", "-v", &name]).await;
        let runtimes = self.sandbox.runtimes();
        let run = run_args(Spec {
            name: &name,
            data_dir: &self.data_dir,
            app,
            release,
            part,
            folders: &folders,
            runtimes: runtimes
                .as_ref()
                .map(|(bin, runtimes)| (bin.as_path(), runtimes.as_path())),
            env: env.keys().map(String::as_str).collect(),
            limits: limits.on_with_min(Host::read(), MIN_WEB_APP_MEMORY_MB),
            image: &image,
            flavor,
            command,
            build,
            tests,
            database: socket_dir.as_deref(),
            port,
            joins: joins.is_some(),
        });
        let limit = if build { BUILD_TIMEOUT } else { START };
        let made = self.run_with(run, env, limit).await;
        let made = match (made, joins) {
            (Ok((true, _)), Some(network)) => self.start_in(&network, &name).await,
            (made, _) => made,
        };
        if made.is_err() {
            let _ = self.quick(&["rm", "-f", "-v", &name]).await;
        }
        made
    }

    /// Start a container that was made, once it is in the app's own network
    /// too: it finds what runs beside the app from the first moment.
    async fn start_in(&self, network: &str, name: &str) -> Result<(bool, String), Refusal> {
        for step in [
            &["network", "connect", network, name][..],
            &["start", name][..],
        ] {
            let done = self.quick(step).await?;
            if !done.success {
                return Ok((false, stderr_summary(&done)));
            }
        }
        Ok((true, String::new()))
    }

    /// Run Docker with these variables, which its arguments name only:
    /// whether it worked, and what it says when it did not.
    async fn run_with(
        &self,
        run: Vec<OsString>,
        env: &BTreeMap<String, String>,
        limit: Duration,
    ) -> Result<(bool, String), Refusal> {
        let mut docker = docker_command(&self.options);
        docker
            .args(run)
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let child = docker
            .spawn()
            .map_err(|e| unavailable(format!("cannot run Docker: {e}")))?;
        match tokio::time::timeout(limit, child.wait_with_output()).await {
            Ok(Ok(output)) => {
                let error = String::from_utf8_lossy(&output.stderr);
                let error: String = error.trim().chars().take(600).collect();
                Ok((output.status.success(), error))
            }
            Ok(Err(e)) => Err(unavailable(format!("cannot run Docker: {e}"))),
            Err(_) => Err(Refusal::new(
                "timeout",
                format!(
                    "it took longer than {} minutes and was stopped",
                    limit.as_secs().div_ceil(60)
                ),
            )),
        }
    }

    /// Fetch a public repository's branch in a container of the app
    /// ([`Request::Git`]).
    async fn git(
        &self,
        app: &str,
        release: u32,
        url: &str,
        branch: &str,
    ) -> Result<Value, Refusal> {
        let url = crate::studio::git::clean_url(url)
            .map_err(|_| Refusal::new("invalid", "not a public repository's address"))?;
        let branch = crate::studio::git::clean_branch(branch)
            .map_err(|_| Refusal::new("invalid", "not a branch"))?;
        let found = folders(&self.data_dir, app, release)?;
        self.image_ready().await?;
        self.network().await?;
        let name = format!("{}-git", container(app, release));
        let _ = self.sandbox.docker(args(&["rm", "-f", &name]), QUICK).await;
        let mut run = args(&[
            "run",
            "--rm",
            "--name",
            &name,
            "--label",
            &format!("{LABEL}=build"),
            "--label",
            &format!("{LABEL_APP}={app}"),
            "--label",
            &format!("{LABEL_RELEASE}={release}"),
            "--label",
            &format!("{LABEL_DATA}={}", self.data_dir.display()),
            "--hostname",
            "app",
            "--user",
            &format!("{}:{}", found.uid, found.gid),
            "--read-only",
            "--tmpfs",
            "/tmp:rw,nosuid,nodev,mode=1777",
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
            "--workdir",
            "/tmp",
            "-e",
            "LANG=C.UTF-8",
            "-e",
            "HOME=/tmp",
            "-e",
            "GIT_TERMINAL_PROMPT=0",
            "-e",
            "GIT_CONFIG_NOSYSTEM=1",
            "-e",
            "GIT_CONFIG_GLOBAL=/dev/null",
            "-e",
            "GIT_ALLOW_PROTOCOL=https",
            "-e",
            "RAST_GIT_URL",
            "-e",
            "RAST_GIT_BRANCH",
        ]);
        run.push("--mount".into());
        run.push(mount(&found.release, Path::new("/release"), false));
        run.push(self.sandbox.image.clone().into());
        run.extend(args(&["/bin/bash", "-c"]));
        run.push(GIT_FETCH.into());
        let mut docker = docker_command(&self.options);
        docker
            .args(run)
            .env("RAST_GIT_URL", &url)
            .env("RAST_GIT_BRANCH", &branch)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let child = docker
            .spawn()
            .map_err(|e| unavailable(format!("cannot run Docker: {e}")))?;
        let waited = tokio::time::timeout(EXEC_TIMEOUT, child.wait_with_output()).await;
        let output = match waited {
            Ok(Ok(output)) => output,
            Ok(Err(e)) => return Err(unavailable(format!("cannot run Docker: {e}"))),
            Err(_) => {
                let _ = self.sandbox.docker(args(&["rm", "-f", &name]), QUICK).await;
                return Err(Refusal::new(
                    "timeout",
                    "Git took longer than 10 minutes and was stopped",
                ));
            }
        };
        let error = String::from_utf8_lossy(&output.stderr);
        let error: String = error.trim().chars().take(600).collect();
        Ok(json!({"success": output.status.success(), "error": error}))
    }

    /// Open a shell in a release's running container, or in what runs beside
    /// the app ([`Request::Terminal`]), and carry its frames until it ends.
    async fn terminal(
        &self,
        (app, release, image, service): (&str, u32, &str, &str),
        size: (u16, u16),
        reader: BufReader<OwnedReadHalf>,
        mut writer: OwnedWriteHalf,
    ) {
        let want = match service {
            "" => self.expected(app, release),
            service => services::expected(&self.data_dir, app, service),
        };
        // An image of its own runs in its own folder.
        let inside = service.is_empty() && image != DOCKERFILE;
        let opened = match want {
            Ok(want) => {
                let shell = self.shell(&want, inside.then_some(APP_MOUNT), size).await;
                shell.map(|shell| (want.name, shell))
            }
            Err(refusal) => Err(refusal),
        };
        let (container, shell) = match opened {
            Ok(opened) => opened,
            Err(refusal) => {
                tracing::info!(%app, release, service, code = refusal.code, "a web app's terminal was refused: {}", refusal.message);
                let _ = writer.write_all(answer_line(Err(refusal)).as_bytes()).await;
                return;
            }
        };
        let opened = answer_line(Ok(json!({ "container": container })));
        if writer.write_all(opened.as_bytes()).await.is_err() {
            shell.hang_up().await;
            return;
        }
        tracing::info!(%app, release, service, "a web app's terminal opened");
        let end = terminal::attach(shell, reader, &mut writer).await;
        tracing::info!(%app, release, service, ?end, "a web app's terminal closed");
    }

    /// The release's container, as RAST makes it.
    fn expected(&self, app: &str, release: u32) -> Result<Expected, Refusal> {
        let folders = folders(&self.data_dir, app, release)?;
        let mut mounts = vec![(folders.app.clone(), true), (folders.data.clone(), true)];
        for place in [Place::Account, Place::Server] {
            mounts.push((mysql::socket_dir(&self.data_dir, app, place), false));
        }
        if let Some((bin, runtimes)) = self.sandbox.runtimes() {
            mounts.extend([(bin, false), (runtimes, false)]);
        }
        Ok(Expected {
            name: container(app, release),
            labels: vec![
                (LABEL, "1".into()),
                (LABEL_APP, app.into()),
                (LABEL_RELEASE, release.to_string()),
                (LABEL_DATA, self.data_dir.to_string_lossy().into_owned()),
            ],
            network: NETWORK.into(),
            user: format!("{}:{}", folders.uid, folders.gid),
            mounts,
        })
    }

    /// The shell, as what is in the container runs: its user, its folder,
    /// its variables.
    async fn shell(
        &self,
        want: &Expected,
        folder: Option<&str>,
        (cols, rows): (u16, u16),
    ) -> Result<Shell, Refusal> {
        let permit = self.terminals.clone().try_acquire_owned().map_err(|_| {
            Refusal::new(
                "busy",
                format!("{MAX_EXEC_SESSIONS} terminals of web apps are open. Close one, then try again."),
            )
        })?;
        let not_running = || {
            Refusal::new(
                "not_running",
                "It does not run. Start the app to open a terminal in it.",
            )
        };
        let inspect = self
            .sandbox
            .docker(args(&["container", "inspect", &want.name]), QUICK)
            .await
            .map_err(unavailable)?;
        if !inspect.success {
            return Err(not_running());
        }
        let found: Value = serde_json::from_str(&inspect.stdout)
            .map_err(|_| unavailable("Docker's answer about the app cannot be read"))?;
        if !confined(&found[0], want) {
            return Err(Refusal::new(
                "forbidden",
                "This is not the container RAST made for the app, so no terminal opens in it. Deploy the app again.",
            ));
        }
        if found[0]["State"]["Running"] != Value::Bool(true) {
            return Err(not_running());
        }
        let mut extra = vec!["--user", want.user.as_str()];
        if let Some(folder) = folder {
            extra.extend(["--workdir", folder]);
        }
        let size = clamp_size(Some(cols), Some(rows));
        terminal::open_shell(&self.options, &extra, &want.name, APP_SHELL, size, permit)
            .map_err(|error| Refusal::new(error.code, error.message))
    }

    async fn list(&self) -> Result<Vec<Listed>, Refusal> {
        let format = format!(
            "{{{{.Label \"{LABEL_APP}\"}}}}\t{{{{.Label \"{LABEL_RELEASE}\"}}}}\t{{{{.State}}}}\t{{{{.Ports}}}}\t{{{{.Label \"{LABEL_PART}\"}}}}"
        );
        let output = self
            .sandbox
            .docker(
                args(&[
                    "ps",
                    "-a",
                    "--filter",
                    &format!("label={LABEL}=1"),
                    "--filter",
                    &format!("label={LABEL_DATA}={}", self.data_dir.display()),
                    "--format",
                    &format,
                ]),
                QUICK,
            )
            .await
            .map_err(unavailable)?;
        if !output.success {
            return Err(unavailable(stderr_summary(&output)));
        }
        Ok(output.stdout.lines().filter_map(parse_listed).collect())
    }

    /// Apply updated memory and CPU limits to a running release container in
    /// place (`docker update`). If lowering memory fails while the container is
    /// running, CPU changes are still applied and `"memory": "next-start"` is
    /// reported.
    async fn resize_release(
        &self,
        app: &str,
        release: u32,
        limits: Limits,
    ) -> Result<Value, Refusal> {
        if !valid_app(app) {
            return Err(Refusal::new("invalid", "not a web app"));
        }
        let host = Host::read();
        let limits = limits.on_with_min(host, MIN_WEB_APP_MEMORY_MB);
        let mut answer = self
            .resize_container(&container(app, release), limits, host)
            .await?;
        // Its background programs and what runs beside it have the same
        // limits, each for itself.
        let listed = self.list().await?;
        let programs = listed
            .iter()
            .filter(|one| one.app == app && one.release == release && !one.part.is_empty())
            .map(|one| container_of(app, release, &one.part));
        for name in programs.chain(self.beside_names(app).await?) {
            let program = self.resize_container(&name, limits, host).await?;
            if program["memory"] == "next-start" {
                answer["memory"] = "next-start".into();
            }
        }
        tracing::info!(%app, release, limits = %limits.describe(), "changed a web app's limits");
        Ok(answer)
    }

    async fn resize_container(
        &self,
        name: &str,
        limits: Limits,
        host: Host,
    ) -> Result<Value, Refusal> {
        let failed = |why: String| {
            Refusal::new(
                "unavailable",
                format!("could not change the web app's limits: {why}"),
            )
        };
        let format = "{{.State.Running}} {{.HostConfig.Memory}} {{.HostConfig.NanoCpus}}";
        let seen = self
            .sandbox
            .docker(
                args(&["container", "inspect", "--format", format, name]),
                QUICK,
            )
            .await
            .map_err(|e| failed(e.to_string()))?;
        let mut parts = seen.stdout.split_whitespace();
        if !seen.success || parts.next() != Some("true") {
            return Ok(json!({"running": false, "memory": "now"}));
        }
        let mut number = || parts.next().and_then(|text| text.parse::<u64>().ok());
        let (Some(current_memory), Some(current_cpus)) = (number(), number()) else {
            return Err(failed("Docker's answer cannot be read".into()));
        };

        let mut mem_args: Vec<OsString> = Vec::new();
        let mut lowering_mem = false;
        match limits.memory_mb {
            Some(mb) => {
                let wanted = mb * 1024 * 1024;
                if wanted != current_memory {
                    lowering_mem = current_memory == 0 || wanted < current_memory;
                    let size = format!("{mb}m");
                    mem_args.extend(args(&["--memory", &size, "--memory-swap", &size]));
                }
            }
            None => {
                // Docker refuses `--memory 0` on a running container; raise to
                // the host's full RAM now and omit `--memory` on the next start.
                let wanted = host.memory_mb * 1024 * 1024;
                if current_memory != 0 && current_memory < wanted {
                    let size = format!("{}m", host.memory_mb);
                    mem_args.extend(args(&["--memory", &size, "--memory-swap", &size]));
                }
            }
        }

        let mut cpu_args: Vec<OsString> = Vec::new();
        if let Some(cores) = cores_to_set(limits.cpus, current_cpus, host) {
            cpu_args.extend(args(&["--cpus", &cores.to_string()]));
        }

        let mut memory_mode = "now";
        if !mem_args.is_empty() || !cpu_args.is_empty() {
            let mut update = args(&["update"]);
            update.extend(mem_args.iter().cloned());
            update.extend(cpu_args.iter().cloned());
            update.push(name.into());
            let output = self
                .sandbox
                .docker(update, QUICK)
                .await
                .map_err(|e| failed(e.to_string()))?;
            if !output.success {
                if lowering_mem {
                    memory_mode = "next-start";
                    if !cpu_args.is_empty() {
                        let mut cpu_only = args(&["update"]);
                        cpu_only.extend(cpu_args);
                        cpu_only.push(name.into());
                        let retry = self
                            .sandbox
                            .docker(cpu_only, QUICK)
                            .await
                            .map_err(|e| failed(e.to_string()))?;
                        if !retry.success {
                            return Err(failed(stderr_summary(&retry)));
                        }
                    }
                } else {
                    return Err(failed(stderr_summary(&output)));
                }
            }
        }
        Ok(json!({
            "running": true,
            "memory": memory_mode,
        }))
    }

    /// Docker stops all of them at the same time, and a background program
    /// gets longer than a server.
    async fn end(&self, names: &[String]) {
        if names.is_empty() {
            return;
        }
        let words = |first: &[&str], names: &[String]| {
            let mut words = args(first);
            words.extend(names.iter().map(OsString::from));
            words
        };
        let stop = async |names: Vec<String>, grace: u32| {
            if !names.is_empty() {
                let words = words(&["stop", "-t", &grace.to_string()], &names);
                let wait = QUICK + Duration::from_secs(grace.into());
                let _ = self.sandbox.docker(words, wait).await;
            }
        };
        let (programs, servers) = names.iter().cloned().partition(|name| is_program(name));
        tokio::join!(stop(servers, STOP_GRACE), stop(programs, PROGRAM_GRACE));
        // With what an image keeps apart (VOLUME), which nobody finds again.
        let _ = self
            .sandbox
            .docker(words(&["rm", "-f", "-v"], names), QUICK)
            .await;
    }

    /// The last lines a container printed, oldest first; none without it.
    async fn lines_of(&self, container: &str, lines: u32) -> Result<Vec<String>, Refusal> {
        let lines = lines.clamp(1, 2000);
        let tail = lines.to_string();
        let said = self
            .quick(&["logs", "--timestamps", "--tail", &tail, container])
            .await?;
        Ok(match said.success {
            true => in_order(&said.stdout, &said.stderr, lines as usize),
            false => Vec::new(),
        })
    }

    /// The background programs of a release, and how they do.
    async fn programs(&self, app: &str, release: u32) -> Result<Vec<Program>, Refusal> {
        let listed = self.list().await?;
        let names: Vec<String> = listed
            .iter()
            .filter(|one| one.app == app && one.release == release && !one.part.is_empty())
            .map(|one| container_of(app, release, &one.part))
            .collect();
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let format = format!(
            "{{{{index .Config.Labels \"{LABEL_PART}\"}}}}\t{{{{.State.Running}}}}\t{{{{.RestartCount}}}}\t{{{{.State.ExitCode}}}}"
        );
        let mut inspect = args(&["container", "inspect", "--format", &format]);
        inspect.extend(names.iter().map(OsString::from));
        let output = self
            .sandbox
            .docker(inspect, QUICK)
            .await
            .map_err(unavailable)?;
        // One that is gone since is left out.
        Ok(output.stdout.lines().filter_map(parse_program).collect())
    }

    async fn answer(&self, request: Request) -> Result<Value, Refusal> {
        match request {
            Request::Build {
                app,
                release,
                command,
                env,
                limits,
                tests,
                image,
            } => {
                let (ok, error) = self
                    .start_container(
                        (&app, release, &image),
                        &command,
                        &env,
                        limits,
                        How {
                            build: true,
                            tests,
                            ..How::default()
                        },
                    )
                    .await?;
                Ok(json!({"success": ok, "error": error}))
            }
            Request::Run {
                app,
                release,
                command,
                env,
                limits,
                image,
                database,
                port,
                part,
            } => {
                let (ok, error) = self
                    .start_container(
                        (&app, release, &image),
                        &command,
                        &env,
                        limits,
                        How {
                            database,
                            port,
                            part: &part,
                            ..How::default()
                        },
                    )
                    .await?;
                if !ok {
                    let name = container_of(&app, release, &part);
                    let _ = self.quick(&["rm", "-f", "-v", &name]).await;
                    return Err(unavailable(format!("could not start the app: {error}")));
                }
                if !part.is_empty() {
                    return Ok(json!({}));
                }
                let port = self
                    .list()
                    .await?
                    .into_iter()
                    .find(|one| one.app == app && one.release == release && one.part.is_empty())
                    .and_then(|listed| listed.port);
                Ok(json!({ "port": port }))
            }
            Request::Keep { app, release, also } => {
                if !valid_app(&app) {
                    return Err(Refusal::new("invalid", "not a web app"));
                }
                let name = container(&app, release);
                let kept = self
                    .sandbox
                    .docker(
                        args(&["update", "--restart", "unless-stopped", &name]),
                        QUICK,
                    )
                    .await
                    .map_err(unavailable)?;
                if !kept.success {
                    return Err(unavailable(stderr_summary(&kept)));
                }
                let others: Vec<String> = self
                    .list()
                    .await?
                    .iter()
                    .filter(|one| {
                        one.app == app && one.release != release && Some(one.release) != also
                    })
                    .map(|one| container_of(&app, one.release, &one.part))
                    .collect();
                self.end(&others).await;
                tracing::info!(%app, release, "a web app's release is live");
                Ok(json!({}))
            }
            Request::Stop {
                app,
                release,
                except,
                parts,
            } => {
                if !valid_app(&app) {
                    return Err(Refusal::new("invalid", "not a web app"));
                }
                let all: Vec<String> = self
                    .list()
                    .await?
                    .iter()
                    .filter(|one| {
                        one.app == app
                            && release.is_none_or(|only| only == one.release)
                            && Some(one.release) != except
                            && (!parts || !one.part.is_empty())
                    })
                    .map(|one| container_of(&app, one.release, &one.part))
                    .collect();
                self.end(&all).await;
                // All of it: the last to go is its database.
                if release.is_none() && except.is_none() && !parts {
                    self.end_services(&app, "").await?;
                }
                Ok(json!({}))
            }
            Request::Exec {
                app,
                release,
                command,
                image,
                minutes,
                service,
            } => {
                if !valid_app(&app) {
                    return Err(Refusal::new("invalid", "not a web app"));
                }
                if command.trim().is_empty()
                    || command.len() > MAX_COMMAND
                    || command.contains('\0')
                {
                    return Err(Refusal::new("invalid", "not a command"));
                }
                let name = named(&app, release, "", &service)?;
                let script = format!("exec 2>&1\n{command}");
                // An image of its own runs in its own folder, with sh.
                let exec = if image == DOCKERFILE || !service.is_empty() {
                    args(&["exec", &name, "/bin/sh", "-c", &script])
                } else {
                    args(&[
                        "exec",
                        "--workdir",
                        APP_MOUNT,
                        &name,
                        "/bin/bash",
                        "-c",
                        &script,
                    ])
                };
                let output = self
                    .sandbox
                    .docker(exec, exec_timeout(minutes))
                    .await
                    .map_err(unavailable)?;
                let mut text = output.stdout;
                if !output.stderr.trim().is_empty() {
                    text.push_str(&output.stderr);
                }
                Ok(json!({"success": output.success, "output": text}))
            }
            Request::Image { .. } | Request::Plan { .. } => Err(Refusal::new(
                "invalid",
                "a build needs a connection of its own",
            )),
            Request::Ports { app, release } => {
                if !valid_app(&app) {
                    return Err(Refusal::new("invalid", "not a web app"));
                }
                let name = container(&app, release);
                let format = "{{json .HostConfig.PortBindings}}";
                let bound = self
                    .sandbox
                    .docker(
                        args(&["container", "inspect", "--format", format, &name]),
                        QUICK,
                    )
                    .await
                    .map_err(unavailable)?;
                let ports = self.builder.ports(&name).await?;
                Ok(json!({"published": bound_port(&bound.stdout), "ports": ports}))
            }
            Request::DropImages { app, release } => self.drop_images(&app, release).await,
            Request::ImageSizes { app } => self.image_sizes(&app).await,
            Request::Git {
                app,
                release,
                url,
                branch,
            } => self.git(&app, release, &url, &branch).await,
            Request::Programs { app, release } => {
                if !valid_app(&app) {
                    return Err(Refusal::new("invalid", "not a web app"));
                }
                Ok(json!({"programs": self.programs(&app, release).await?}))
            }
            Request::Service { app, name, service } => self.service(&app, &name, &service).await,
            Request::Services { app } => self.services(app.as_deref()).await,
            Request::EndServices { app, name } => {
                if !valid_app(&app) || !(name.is_empty() || valid_part(&name)) {
                    return Err(Refusal::new("invalid", "not a web app"));
                }
                self.end_services(&app, &name).await?;
                Ok(json!({}))
            }
            Request::Logs {
                app,
                release,
                lines,
                part,
                service,
            } => {
                let name = named(&app, release, &part, &service)?;
                Ok(json!({"lines": self.lines_of(&name, lines).await?}))
            }
            Request::Resize {
                app,
                release,
                limits,
            } => self.resize_release(&app, release, limits).await,
            Request::List => Ok(json!({"containers": self.list().await?})),
            Request::Terminal { .. } => Err(Refusal::new(
                "invalid",
                "a terminal needs a connection of its own",
            )),
        }
    }

    /// Serve until `shutdown`. The apps keep running.
    pub(super) async fn serve(self, shutdown: impl std::future::Future<Output = ()>) {
        let this = Arc::new(self);
        tokio::pin!(shutdown);
        loop {
            let accepted = tokio::select! {
                _ = &mut shutdown => break,
                accepted = this.listener.accept() => accepted,
            };
            let Ok((stream, _)) = accepted else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            match stream.peer_cred() {
                Ok(cred) if cred.uid() == this.allowed_uid => {}
                _ => {
                    tracing::warn!("refused a web apps request from another user");
                    continue;
                }
            }
            let apps = this.clone();
            tokio::spawn(async move { handle(apps, stream).await });
        }
        let _ = std::fs::remove_file(&this.socket);
    }
}

async fn handle(apps: Arc<WebApps>, stream: UnixStream) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read);
    let asked = tokio::time::timeout(QUICK, read_line_capped(&mut reader, MAX_REQUEST)).await;
    let request = match asked {
        Ok(Ok(Some(line))) => serde_json::from_slice::<Request>(&line)
            .map_err(|_| Refusal::new("invalid", "not a web apps request")),
        _ => Err(Refusal::new("invalid", "no request")),
    };
    // A terminal goes on, on the same connection.
    if let Ok(Request::Terminal {
        app,
        release,
        image,
        service,
        cols,
        rows,
    }) = request
    {
        let of = (app.as_str(), release, image.as_str(), service.as_str());
        apps.terminal(of, (cols, rows), reader, write).await;
        return;
    }
    let answer = match request {
        Ok(Request::Image {
            app,
            release,
            from: None,
        }) => apps.build_image(&app, release, &mut write).await,
        // Nobody waits for these once RAST is gone: they stop.
        Ok(Request::Image {
            app,
            release,
            from: Some(from),
        }) => {
            let built = tokio::select! {
                built = apps.build_from(&app, release, &from, &mut write) => Some(built),
                () = gone(&mut reader) => None,
            };
            apps.builder.rest_later();
            let Some(built) = built else {
                tracing::info!(%app, release, "a web app's build was stopped");
                return;
            };
            built
        }
        Ok(Request::Plan {
            app,
            release,
            root,
            config,
            versions,
        }) => {
            let planned = tokio::select! {
                planned = apps.plan(&app, release, &root, (&config, &versions)) => Some(planned),
                () = gone(&mut reader) => None,
            };
            apps.builder.rest_later();
            let Some(planned) = planned else { return };
            planned
        }
        Ok(request) => apps.answer(request).await,
        Err(refusal) => Err(refusal),
    };
    let _ = write.write_all(answer_line(answer).as_bytes()).await;
}

/// Until RAST's end of a connection closes: it sends one line and then waits.
async fn gone(rast: &mut (impl AsyncRead + Unpin)) {
    let mut more = [0u8; 64];
    while matches!(rast.read(&mut more).await, Ok(read) if read > 0) {}
}

/// Send what a build says to RAST, whole lines at a time, until it ends. A
/// build goes on when RAST is gone: what it says is then read and dropped.
async fn send_log(said: impl AsyncRead + Unpin, rast: &mut (impl AsyncWrite + Unpin)) {
    send_built(said, None::<tokio::io::Empty>, rast).await;
}

/// The answer's line: `{ok: true, …}` or `{ok: false, code, message}`.
fn answer_line(answer: Result<Value, Refusal>) -> String {
    let mut line = match answer {
        Ok(Value::Object(mut map)) => {
            map.insert("ok".into(), Value::Bool(true));
            Value::Object(map)
        }
        Ok(_) => json!({"ok": true}),
        Err(refusal) => json!({"ok": false, "code": refusal.code, "message": refusal.message}),
    }
    .to_string();
    line.push('\n');
    line
}

/// The cores `docker update` is told when `now` (in billionths of one) is not
/// what is wanted. No limit is all there are: it takes 0 as "as it is".
fn cores_to_set(wanted: Option<u32>, now: u64, host: Host) -> Option<u32> {
    let cores = wanted.unwrap_or(host.cpus);
    let as_it_is = now == u64::from(cores) * 1_000_000_000 || wanted.is_none() && now == 0;
    (!as_it_is).then_some(cores)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::builder::MAX_LOG_PART;

    const APP: &str = "3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f";

    #[test]
    fn only_a_releases_real_folders_are_used() {
        let dir = tempfile::tempdir().unwrap();
        let release = release_dir(dir.path(), APP, 1);
        assert!(folders(dir.path(), APP, 1).is_err());
        for sub in [
            release.join("app"),
            app_dir(dir.path(), APP).join("data"),
            app_dir(dir.path(), APP).join("cache"),
        ] {
            std::fs::create_dir_all(sub).unwrap();
        }
        let root = std::fs::metadata(dir.path()).unwrap().uid() == 0;
        assert_eq!(folders(dir.path(), APP, 1).is_err(), root);
        assert!(folders(dir.path(), "../x", 1).is_err());
        assert!(folders(dir.path(), APP, 0).is_err());
        // A link in the release's place is refused.
        std::fs::remove_dir(release.join("app")).unwrap();
        std::os::unix::fs::symlink("/etc", release.join("app")).unwrap();
        assert!(folders(dir.path(), APP, 1).is_err());
    }

    #[test]
    fn no_limit_is_all_the_cores_there_are() {
        let host = Host {
            memory_mb: 8192,
            cpus: 12,
        };
        let now = |cores: u64| cores * 1_000_000_000;
        assert_eq!(cores_to_set(Some(2), now(0), host), Some(2));
        assert_eq!(cores_to_set(Some(2), now(2), host), None);
        // `docker update --cpus 0` changes nothing.
        assert_eq!(cores_to_set(None, now(2), host), Some(12));
        assert_eq!(cores_to_set(None, now(0), host), None);
        assert_eq!(cores_to_set(None, now(12), host), None);
    }

    #[test]
    fn an_app_is_confined_and_its_secrets_stay_off_the_command_line() {
        let base = Path::new("/d/webapps/x");
        let found = Folders {
            app: base.join("releases/2/app"),
            release: base.join("releases/2"),
            data: base.join("data"),
            cache: base.join("cache"),
            uid: 993,
            gid: 980,
        };
        let run = |build, tests| {
            run_args(Spec {
                name: "rast-web-x-2",
                data_dir: Path::new("/d"),
                app: APP,
                release: 2,
                part: "",
                folders: &found,
                runtimes: None,
                env: vec!["DB_PASSWORD"],
                limits: Limits::NONE,
                image: "rast-shell:1",
                flavor: Flavor::Shell,
                command: "npm start",
                build,
                tests,
                database: None,
                port: None,
                joins: false,
            })
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
        };
        let live = run(false, false);
        for part in [
            "--user 993:980",
            "--read-only",
            "--cap-drop ALL",
            "--security-opt no-new-privileges",
            "--network rast-web",
            "--publish 127.0.0.1::8080",
            "-e DB_PASSWORD ",
            "source=/d/webapps/x/data,target=/data",
        ] {
            assert!(live.contains(part), "{part}: {live}");
        }
        assert!(!live.contains("docker.sock") && !live.contains("target=/release"));
        assert!(!live.contains("/run/mysqld"));
        let socket_dir = base.join("mysql");
        let with_database = run_args(Spec {
            name: "rast-web-x-2",
            data_dir: Path::new("/d"),
            app: APP,
            release: 2,
            folders: &found,
            runtimes: None,
            env: vec![],
            limits: Limits::NONE,
            image: "rast-shell:1",
            flavor: Flavor::Shell,
            command: "npm start",
            build: false,
            tests: false,
            database: Some(&socket_dir),
            port: None,
            part: "",
            joins: false,
        })
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
        assert!(
            with_database.contains("source=/d/webapps/x/mysql,target=/run/mysqld,readonly"),
            "{with_database}"
        );
        assert!(live.ends_with("/bin/bash -c npm start"));
        // A build reaches neither the app's data nor a port.
        let build = run(true, false);
        assert!(!build.contains("--publish") && !build.contains("target=/data"));
        assert!(build.contains("--rm"));
        // After what the log says already: where the files came from.
        assert!(build.contains("exec >>/release/build.log") && build.contains(BUILD_HEADER));
        // Of the release's folder only its log, which RAST reads and serves.
        assert!(
            build.contains("source=/d/webapps/x/releases/2/build.log,target=/release/build.log ")
                && !build.contains("target=/release "),
            "{build}"
        );
        // Tests run like a build, after it in the same log, without the data.
        let tests = run(true, true);
        assert!(!tests.contains("--publish") && !tests.contains("target=/data"));
        assert!(tests.contains("exec >>/release/build.log") && tests.contains(TESTS_HEADER));
        assert!(!tests.contains(BUILD_HEADER));
    }

    #[test]
    fn an_app_is_reached_on_the_port_it_listens_on() {
        let base = Path::new("/d/webapps/x");
        let found = Folders {
            app: base.join("releases/2/app"),
            release: base.join("releases/2"),
            data: base.join("data"),
            cache: base.join("cache"),
            uid: 993,
            gid: 980,
        };
        let run = |port| {
            let words = run_args(Spec {
                name: "rast-web-x-2",
                data_dir: Path::new("/d"),
                app: APP,
                release: 2,
                part: "",
                folders: &found,
                runtimes: None,
                env: vec![],
                limits: Limits::NONE,
                image: "rast-web-x:2",
                flavor: Flavor::Built { port: APP_PORT },
                command: "",
                build: false,
                tests: false,
                database: None,
                port,
                joins: false,
            });
            let words: Vec<_> = words.iter().map(|word| word.to_string_lossy()).collect();
            words.join(" ")
        };
        assert!(run(None).contains("--publish 127.0.0.1::8080 "));
        let own = run(Some(8000));
        assert!(own.contains("--publish 127.0.0.1::8000 "), "{own}");
        // What the app is told stays as it was.
        assert!(own.contains("-e PORT=8080 "), "{own}");
        let bound = r#"{"8000/tcp":[{"HostIp":"127.0.0.1","HostPort":""}]}"#;
        assert_eq!(bound_port(bound), Some(8000));
        assert_eq!(bound_port("null"), None);
    }

    #[test]
    fn a_layer_that_two_images_share_counts_once() {
        let base = "2027-01-01T00:00:00Z\t100\tFROM base\n";
        let (one, two) = (
            format!("2027-01-02T00:00:00Z\t7\tCOPY . /app\n{base}"),
            format!("2027-01-03T00:00:00Z\t7\tCOPY . /app\n{base}"),
        );
        assert_eq!(layers_size(&one), 107);
        assert_eq!(layers_size(&(one + &two)), 114);
        assert_eq!(layers_size("Error: no such image"), 0);
    }

    #[test]
    fn a_projects_folder_is_a_real_one_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        let app = dir.path().join("releases/1/app");
        std::fs::create_dir_all(app.join("apps/web")).unwrap();
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        std::fs::write(app.join("file"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("other"), app.join("away")).unwrap();
        std::os::unix::fs::symlink("apps/web", app.join("site")).unwrap();
        assert_eq!(inside(&app, "").unwrap(), app.join(""));
        assert_eq!(inside(&app, "apps/web").unwrap(), app.join("apps/web"));
        // A link inside is followed to where it leads, so the builder, which
        // sees these folders elsewhere, follows none.
        assert_eq!(inside(&app, "site").unwrap(), app.join("apps/web"));
        for bad in ["away", "..", "../../../other", "/etc", "file", "none"] {
            assert!(inside(&app, bad).is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn rast_is_gone_when_its_end_closes() {
        let (rast, mut heard) = tokio::io::duplex(64);
        let waited = tokio::time::timeout(Duration::from_millis(50), gone(&mut heard)).await;
        assert!(waited.is_err(), "RAST is still there");
        drop(rast);
        let waited = tokio::time::timeout(Duration::from_secs(5), gone(&mut heard)).await;
        assert!(waited.is_ok());
    }

    #[tokio::test]
    async fn a_build_s_log_reaches_rast_in_whole_lines() {
        let (mut docker, said) = tokio::io::duplex(64);
        let (mut rast, heard) = tokio::io::duplex(1024 * 1024);
        let build = tokio::spawn(async move {
            // A character cut in two by the pipe stays whole.
            docker.write_all(b"#1 FROM\n#2 \xe2\x9c").await.unwrap();
            tokio::task::yield_now().await;
            docker.write_all(b"\x93 copied\nno end").await.unwrap();
            docker.write_all(&vec![b'x'; MAX_LOG_PART]).await.unwrap();
        });
        send_log(said, &mut rast).await;
        build.await.unwrap();
        drop(rast);
        let mut text = String::new();
        let mut heard = BufReader::new(heard);
        while let Some(line) = read_line_capped(&mut heard, MAX_REQUEST).await.unwrap() {
            let part: Value = serde_json::from_slice(&line).unwrap();
            text.push_str(part["log"].as_str().unwrap());
        }
        let end = "x".repeat(MAX_LOG_PART);
        assert!(text == format!("#1 FROM\n#2 \u{2713} copied\nno end{end}"));
    }

    #[tokio::test]
    async fn a_build_goes_on_when_rast_is_gone() {
        let (mut docker, said) = tokio::io::duplex(16);
        let (mut rast, heard) = tokio::io::duplex(16);
        drop(heard);
        let build = tokio::spawn(async move {
            for _ in 0..100 {
                docker.write_all(b"one more line of the build\n").await?;
            }
            std::io::Result::Ok(())
        });
        send_log(said, &mut rast).await;
        build.await.unwrap().unwrap();
    }

    #[test]
    fn a_build_starts_only_with_the_log_rast_readied() {
        let dir = tempfile::tempdir().unwrap();
        let release = release_dir(dir.path(), APP, 1);
        std::fs::create_dir_all(release.join("app")).unwrap();
        let me = std::fs::metadata(dir.path()).unwrap();
        let found = Folders {
            app: release.join("app"),
            release: release.clone(),
            data: dir.path().join("data"),
            cache: dir.path().join("cache"),
            uid: me.uid(),
            gid: me.gid(),
        };
        let log = release.join(BUILD_LOG);
        // None yet: RAST readies it, the worker makes nothing there.
        assert!(build_log(&found).is_err());
        assert!(std::fs::symlink_metadata(&log).is_err());
        // A link in its place is refused, and what it leads to is untouched.
        let away = dir.path().join("away");
        std::fs::write(&away, "not the log").unwrap();
        std::os::unix::fs::symlink(&away, &log).unwrap();
        assert!(build_log(&found).is_err());
        std::fs::remove_file(&log).unwrap();
        std::fs::create_dir(&log).unwrap();
        assert!(build_log(&found).is_err());
        std::fs::remove_dir(&log).unwrap();
        std::fs::write(&log, "").unwrap();
        assert!(build_log(&found).is_ok());
        // Someone else's file is no log of the release.
        let other = Folders {
            uid: me.uid() + 1,
            ..found
        };
        assert!(build_log(&other).is_err());
        assert_eq!(std::fs::read_to_string(&away).unwrap(), "not the log");
    }

    #[test]
    fn an_image_of_its_own_keeps_its_folder_command_and_port() {
        let base = Path::new("/d/webapps/x");
        let found = Folders {
            app: base.join("releases/2/app"),
            release: base.join("releases/2"),
            data: base.join("data"),
            cache: base.join("cache"),
            uid: 993,
            gid: 980,
        };
        let run = |flavor, command, build, tests| {
            run_args(Spec {
                name: "rast-web-x-2",
                data_dir: Path::new("/d"),
                app: APP,
                release: 2,
                part: "",
                folders: &found,
                runtimes: Some((Path::new("/rt/bin"), Path::new("/rt/runtimes"))),
                env: vec![],
                limits: Limits::NONE,
                image: "rast-web-x:2",
                flavor,
                command,
                build,
                tests,
                database: None,
                port: None,
                joins: false,
            })
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join(" ")
        };
        let built = Flavor::Built { port: 3000 };
        let live = run(built, "", false, false);
        for part in [
            "--user 993:980",
            "--cap-drop ALL",
            "--security-opt no-new-privileges",
            "--publish 127.0.0.1::3000",
            "-e PORT=3000",
        ] {
            assert!(live.contains(part), "{part}: {live}");
        }
        assert!(live.ends_with("rast-web-x:2"), "{live}");
        assert!(!live.contains("target=/app") && !live.contains("--workdir"));
        assert!(!live.contains("/rt/") && !live.contains("PATH="));
        let named = run(built, "node server.js", false, false);
        assert!(named.ends_with("rast-web-x:2 /bin/sh -c node server.js"));
        let tests = run(built, "npm test", true, true);
        assert!(tests.contains("target=/release/build.log") && !tests.contains("target=/app"));
        assert!(
            !tests.contains("target=/release "),
            "the release's folder: {tests}"
        );
        assert!(tests.contains("/bin/sh -c exec >>/release/build.log"));
        // A language's image keeps its PATH and gets no Composer.
        let ruby = run(Flavor::Language, "bundle install", true, false);
        assert!(ruby.contains("--read-only") && ruby.contains("target=/app"));
        assert!(!ruby.contains("PATH=") && !ruby.contains("composer()"));
        assert!(!ruby.contains("--publish") && ruby.contains("/bin/bash -c"));
    }

    #[test]
    fn a_program_runs_beside_its_release() {
        let base = Path::new("/d/webapps/x");
        let found = Folders {
            app: base.join("releases/2/app"),
            release: base.join("releases/2"),
            data: base.join("data"),
            cache: base.join("cache"),
            uid: 993,
            gid: 980,
        };
        let args: Vec<String> = run_args(Spec {
            name: &container_of(APP, 2, "queue"),
            data_dir: Path::new("/d"),
            app: APP,
            release: 2,
            part: "queue",
            folders: &found,
            runtimes: None,
            env: vec!["API_KEY"],
            limits: Limits::NONE,
            image: "rast-web-x:2",
            flavor: Flavor::Built { port: 3000 },
            command: "php artisan queue:work",
            build: false,
            tests: false,
            database: None,
            port: None,
            joins: false,
        })
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        let line = args.join(" ");
        for part in [
            &format!("--name rast-web-{APP}-2-p-queue"),
            "--label rast.web.part=queue",
            "--label rast.web.release=2",
            "--detach",
            "--restart unless-stopped",
            "--user 993:980",
            "--cap-drop ALL",
            "-e API_KEY",
            "target=/data",
        ] {
            assert!(line.contains(part), "{part}: {line}");
        }
        // Nobody reaches it from outside.
        assert!(!line.contains("--publish"), "{line}");
        assert!(line.ends_with("rast-web-x:2 /bin/sh -c php artisan queue:work"));

        for name in ["queue", "mail-2", "a"] {
            assert!(valid_part(name), "{name}");
            assert!(is_program(&container_of(APP, 2, name)), "{name}");
        }
        assert!(!is_program(&container(APP, 2)));
        for name in ["", "-a", "a b", "Queue", "../x", "a_b", &"a".repeat(25)] {
            assert!(!valid_part(name), "{name}");
        }
        let read = |line: &str| parse_listed(&format!("{APP}\t{line}")).unwrap();
        let queue = read("3\trunning\t\tqueue");
        assert_eq!((queue.part.as_str(), queue.running), ("queue", true));
        assert!(!read("3\trestarting\t\tqueue").running);
        assert_eq!(read("3\trunning\t127.0.0.1:5000->8080/tcp\t").part, "");
        assert_eq!(
            parse_program("queue\ttrue\t2\t1"),
            Some(Program {
                name: "queue".into(),
                running: true,
                restarts: 2,
                code: 1
            })
        );
    }

    #[test]
    fn an_images_one_port_is_used() {
        assert_eq!(exposed_port(r#"{"3000/tcp":{}}"#), 3000);
        assert_eq!(exposed_port(r#"{"3000/tcp":{},"9229/tcp":{}}"#), APP_PORT);
        assert_eq!(exposed_port(r#"{"53/udp":{}}"#), APP_PORT);
        assert_eq!(exposed_port("null"), APP_PORT);
        assert_eq!(exposed_port(""), APP_PORT);
        assert_eq!(published_port("127.0.0.1:49200->3000/tcp"), Some(49200));
    }

    #[test]
    fn dockers_answers_are_read() {
        assert_eq!(published_port("127.0.0.1:49153->8080/tcp"), Some(49153));
        assert_eq!(published_port("0.0.0.0:80->8080/tcp"), None);
        assert_eq!(published_port(""), None);
        let listed = parse_listed(&format!("{APP}\t3\trunning\t127.0.0.1:5000->8080/tcp"));
        assert_eq!(listed.unwrap().port, Some(5000));
        assert!(parse_listed("other\t3\trunning\t").is_none());
        assert_eq!(
            in_order(
                "2026-01-01T00:00:02Z two\n",
                "2026-01-01T00:00:01Z one\n2026-01-01T00:00:03Z three\n",
                2
            ),
            ["two", "three"]
        );
    }

    /// Docker's inspection of the container RAST made for release 4.
    fn made(data: &Path) -> Value {
        let app = app_dir(data, APP);
        json!({
            "Config": {
                "User": "993:980",
                "Labels": {
                    LABEL: "1",
                    LABEL_APP: APP,
                    LABEL_RELEASE: "4",
                    LABEL_DATA: data.to_string_lossy(),
                },
            },
            "HostConfig": {
                "Privileged": false,
                "CapDrop": ["ALL"],
                "CapAdd": null,
                "SecurityOpt": ["no-new-privileges"],
                "NetworkMode": NETWORK,
                "PidMode": "",
                "IpcMode": "private",
                "Devices": [],
                "DeviceRequests": null,
            },
            "Mounts": [
                {"Type": "bind", "Source": release_dir(data, APP, 4).join("app"), "Destination": "/app", "RW": true},
                {"Type": "bind", "Source": app.join("data"), "Destination": "/data", "RW": true},
                {"Type": "bind", "Source": app.join("mysql"), "Destination": "/run/mysqld", "RW": false},
                {"Type": "tmpfs", "Destination": "/tmp"},
            ],
        })
    }

    #[test]
    fn a_terminal_opens_only_in_the_container_rast_made() {
        let data = Path::new("/var/lib/rast");
        let app = app_dir(data, APP);
        let mounts = [
            (release_dir(data, APP, 4).join("app"), true),
            (app.join("data"), true),
            (app.join("mysql"), false),
            (app.join("mysql-server"), false),
        ];
        let labels = [
            (LABEL, "1"),
            (LABEL_APP, APP),
            (LABEL_RELEASE, "4"),
            (LABEL_DATA, "/var/lib/rast"),
        ];
        let want = Expected {
            name: container(APP, 4),
            labels: labels.map(|(name, is)| (name, is.to_string())).into(),
            network: NETWORK.into(),
            user: "993:980".into(),
            mounts: mounts.into(),
        };
        assert!(confined(&made(data), &want));
        // An image of its own: no /app folder, and a volume of the image's.
        let mut built = made(data);
        built["Mounts"].as_array_mut().unwrap().remove(0);
        built["Mounts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"Type": "volume", "Destination": "/var/cache"}));
        assert!(confined(&built, &want));

        let changed: [(&str, Value); 17] = [
            ("/Config/Labels/rast.web", json!("build")),
            ("/Config/Labels/rast.web.app", json!("another")),
            ("/Config/Labels/rast.web.release", json!("3")),
            ("/Config/Labels/rast.web.data", json!("/srv/other-rast")),
            ("/Config/User", json!("0:0")),
            ("/Config/User", json!("")),
            ("/HostConfig/Privileged", json!(true)),
            ("/HostConfig/CapDrop", json!([])),
            ("/HostConfig/CapAdd", json!(["SYS_ADMIN"])),
            ("/HostConfig/SecurityOpt", json!([])),
            (
                "/HostConfig/SecurityOpt",
                json!(["no-new-privileges", "seccomp=unconfined"]),
            ),
            ("/HostConfig/NetworkMode", json!("host")),
            ("/HostConfig/PidMode", json!("host")),
            ("/HostConfig/Devices", json!([{"PathOnHost": "/dev/sda"}])),
            ("/Mounts/0/Source", json!("/")),
            ("/Mounts/2/RW", json!(true)),
            ("/Mounts/3/Type", json!("npipe")),
        ];
        for (pointer, value) in changed {
            let mut found = made(data);
            *found.pointer_mut(pointer).unwrap() = value.clone();
            assert!(!confined(&found, &want), "{pointer} = {value}");
        }
        let mut socket = made(data);
        socket["Mounts"].as_array_mut().unwrap().push(json!({
            "Type": "bind", "Source": "/var/run/docker.sock", "Destination": "/var/run/docker.sock", "RW": false,
        }));
        assert!(!confined(&socket, &want));
        assert!(!confined(&json!({}), &want));
    }

    #[test]
    fn a_terminal_request_reads_back() {
        let line = r#"{"do":"terminal","app":"a","release":2,"cols":80,"rows":24}"#;
        let request: Request = serde_json::from_str(line).unwrap();
        assert_eq!(
            request,
            Request::Terminal {
                app: "a".into(),
                release: 2,
                image: String::new(),
                service: String::new(),
                cols: 80,
                rows: 24,
            }
        );
        assert_eq!(serde_json::to_string(&request).unwrap(), line);
        let line =
            r#"{"do":"terminal","app":"a","release":0,"service":"postgres","cols":80,"rows":24}"#;
        let request: Request = serde_json::from_str(line).unwrap();
        assert!(matches!(&request, Request::Terminal { service, .. } if service == "postgres"));
        assert_eq!(serde_json::to_string(&request).unwrap(), line);
        // Nothing else rides along.
        let more = r#"{"do":"terminal","app":"a","release":2,"cols":80,"rows":24,"command":"id"}"#;
        assert!(serde_json::from_str::<Request>(more).is_err());
    }
}
