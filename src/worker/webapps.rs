//! Web Apps, the worker's side (see [`crate::studio::containers`] for the
//! requests): a container per deployed app, made from the Terminal sandbox's
//! image with App Center's runtimes, and the one-off container that builds a
//! release.
//!
//! An app sees its own release (`/app`) and its data folder (`/data`),
//! nothing else of the server's files. It runs as the owner of its folder
//! (RAST's service account, never root) without capabilities, on a Docker
//! network of its own where apps do not reach each other, and answers on a
//! port of this server's loopback address, which RAST serves.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};

use super::{
    apply_socket_permissions, docker_command, prepare_socket_path,
    sandbox::{args, SandboxLauncher},
    stderr_summary, WorkerOptions,
};
use crate::{
    config::Config,
    resources::{Host, Limits},
    studio::{
        containers::{
            app_dir, check_env, control_socket, release_dir, valid_app, Listed, Request, APP_MOUNT,
            APP_PORT, BUILD_TIMEOUT, DATA_MOUNT, EXEC_TIMEOUT, MAX_COMMAND,
        },
        mysql,
        plan::{DOCKERFILE, LANGUAGE_IMAGES},
    },
    terminal::helper::Refusal,
};

const QUICK: Duration = Duration::from_secs(30);
const START: Duration = Duration::from_secs(60);
/// What an app gets to finish its requests before it is ended.
const STOP_GRACE: u32 = 10;
const NETWORK: &str = "rast-web";
const LABEL: &str = "rast.web";
const LABEL_APP: &str = "rast.web.app";
const LABEL_RELEASE: &str = "rast.web.release";
/// Whose app it is: two RASTs on one server leave each other's alone.
const LABEL_DATA: &str = "rast.web.data";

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

/// The app's database socket folder: RAST's own, next to its releases.
fn database_dir(data_dir: &Path, app: &str, folders: &Folders) -> Result<PathBuf, Refusal> {
    let dir = mysql::socket_dir(data_dir, app);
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

struct Spec<'a> {
    name: &'a str,
    data_dir: &'a Path,
    app: &'a str,
    release: u32,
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
    mysql: Option<&'a Path>,
}

/// How Git reaches a repository over SSH: with the deploy key when there is
/// one, and the hosts it met before in the app's cache.
const GIT_SSH: &str = r#"ssh_options='-o BatchMode=yes -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile=/cache/.rast-known-hosts'
if [ -n "${RAST_GIT_KEY:-}" ]; then
  (umask 077; printf '%s' "$RAST_GIT_KEY" >/tmp/rast-key)
  export GIT_SSH_COMMAND="ssh -i /tmp/rast-key -o IdentitiesOnly=yes $ssh_options"
else
  export GIT_SSH_COMMAND="ssh $ssh_options"
fi
unset RAST_GIT_KEY
"#;

/// A branch, or a pull request's (`refs/pull/<n>/head`) or merge request's
/// (`refs/merge-requests/<n>/head`) own reference.
const GIT_REF: &str = r#"case "$RAST_GIT_BRANCH" in
  refs/pull/*/head|refs/merge-requests/*/head) ref="$RAST_GIT_BRANCH" ;;
  *) ref="refs/heads/$RAST_GIT_BRANCH" ;;
esac
"#;

/// Fetch the branch's newest commit into the release: its files in
/// `source`, its name in `source.commit`.
const GIT_FETCH: &str = r#"exec >>/release/build.log 2>&1
set -eu
printf '%s
' '== RAST: source =='
{SSH}{REF}rm -rf /release/.git-fetch /release/source /release/source.commit
git init -q --bare /release/.git-fetch
git -C /release/.git-fetch fetch --quiet --depth 1 --no-tags -- "$RAST_GIT_URL" "+$ref:refs/rast/fetched"
commit=$(git -C /release/.git-fetch rev-parse --verify refs/rast/fetched)
mkdir /release/source
git -C /release/.git-fetch archive --format=tar refs/rast/fetched | tar -x --no-same-owner -C /release/source
rm -rf /release/.git-fetch
printf '%s
' "$commit" >/release/source.commit
printf '%s at %s
' "$RAST_GIT_BRANCH" "$commit"
"#;

/// The branch's newest commit, then a tab and `refs/heads/<branch>`.
const GIT_ASK: &str = r#"set -eu
{SSH}{REF}git ls-remote -- "$RAST_GIT_URL" "$ref"
"#;

/// What a release's tests print first in its build log.
pub const TESTS_HEADER: &str = "== RAST: tests ==";

/// `docker run …` for a release or its build.
fn run_args(spec: Spec<'_>) -> Vec<OsString> {
    let folders = spec.folders;
    let built = matches!(spec.flavor, Flavor::Built { .. });
    let port = spec.flavor.port();
    let mut run = args(&[
        "run",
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
        "no",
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
        run.extend(args(&[
            "--detach",
            "--log-driver",
            "local",
            "--log-opt",
            "max-size=5m",
            "--log-opt",
            "max-file=2",
            "--publish",
            &format!("127.0.0.1::{port}"),
            "-e",
            &format!("HOME={DATA_MOUNT}"),
        ]));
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
        mounts.push(mount(&folders.release, Path::new("/release"), false));
    } else {
        mounts.push(mount(&folders.data, Path::new(DATA_MOUNT), false));
        if let Some(dir) = spec.mysql {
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
    run.push(if spec.build && spec.tests {
        format!(
            "exec >>/release/build.log 2>&1\nprintf '\\n%s\\n' '{TESTS_HEADER}'\nset -e\n{tools}{}",
            spec.command
        )
        .into()
    } else if spec.build {
        // Its output goes where RAST reads it while it runs.
        format!(
            "exec >/release/build.log 2>&1\nset -e\n{tools}{}",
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
    valid_app(&app).then_some(Listed {
        app,
        release,
        running,
        port,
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
    async fn build_image(&self, app: &str, release: u32) -> Result<Value, Refusal> {
        let folders = folders(&self.data_dir, app, release)?;
        let dockerfile = folders.app.join("Dockerfile");
        match std::fs::symlink_metadata(&dockerfile) {
            Ok(meta) if meta.file_type().is_file() => {}
            _ => return Err(Refusal::new("invalid", "the release has no Dockerfile")),
        }
        // A new log, never a link someone left in its place; the release's
        // owner writes the tests' output after Docker's.
        let log_path = folders.release.join("build.log");
        let _ = std::fs::remove_file(&log_path);
        let log = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o664)
                .custom_flags(libc::O_NOFOLLOW)
                .open(&log_path)
                .map_err(|e| unavailable(format!("cannot write the build log: {e}")))?
        };
        let _ = std::os::unix::fs::fchown(&log, Some(folders.uid), Some(folders.gid));
        let out = log
            .try_clone()
            .map_err(|e| unavailable(format!("cannot write the build log: {e}")))?;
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
        let mut docker = docker_command(&self.options);
        docker
            .args(build)
            .env("DOCKER_BUILDKIT", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(log));
        let child = docker
            .spawn()
            .map_err(|e| unavailable(format!("cannot run Docker: {e}")))?;
        match tokio::time::timeout(BUILD_TIMEOUT, child.wait_with_output()).await {
            Ok(Ok(output)) => Ok(json!({
                "success": output.status.success(),
                "error": if output.status.success() { "" } else { "the Dockerfile did not build" },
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

    /// Remove the images a release's Dockerfile made, or all of the app's.
    async fn drop_images(&self, app: &str, release: Option<u32>) -> Result<Value, Refusal> {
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
        let mut ids: Vec<&str> = found.stdout.split_whitespace().collect();
        ids.sort_unstable();
        ids.dedup();
        if found.success && !ids.is_empty() {
            let mut remove = args(&["image", "rm", "--force"]);
            remove.extend(ids.iter().map(OsString::from));
            let _ = self.sandbox.docker(remove, QUICK).await;
        }
        Ok(json!({}))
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
        (build, tests, database): (bool, bool, bool),
    ) -> Result<(bool, String), Refusal> {
        // Only an image of its own may run without a command: its own.
        let own_command = image == DOCKERFILE && !build;
        if (command.trim().is_empty() && !own_command)
            || command.len() > MAX_COMMAND
            || command.contains('\0')
        {
            return Err(Refusal::new("invalid", "not a command"));
        }
        check_env(env).map_err(|why| Refusal::new("invalid", why))?;
        let folders = folders(&self.data_dir, app, release)?;
        let socket_dir = match database && !build {
            true => Some(database_dir(&self.data_dir, app, &folders)?),
            false => None,
        };
        let (image, flavor) = self.flavor(app, release, image).await?;
        self.network().await?;
        let name = match build {
            true => format!("{}-build", container(app, release)),
            false => container(app, release),
        };
        let _ = self.sandbox.docker(args(&["rm", "-f", &name]), QUICK).await;
        let runtimes = self.sandbox.runtimes();
        let run = run_args(Spec {
            name: &name,
            data_dir: &self.data_dir,
            app,
            release,
            folders: &folders,
            runtimes: runtimes
                .as_ref()
                .map(|(bin, runtimes)| (bin.as_path(), runtimes.as_path())),
            env: env.keys().map(String::as_str).collect(),
            limits: limits.on(Host::read()),
            image: &image,
            flavor,
            command,
            build,
            tests,
            mysql: socket_dir.as_deref(),
        });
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
        let limit = if build { BUILD_TIMEOUT } else { START };
        match tokio::time::timeout(limit, child.wait_with_output()).await {
            Ok(Ok(output)) => {
                let error = String::from_utf8_lossy(&output.stderr);
                let error: String = error.trim().chars().take(600).collect();
                Ok((output.status.success(), error))
            }
            Ok(Err(e)) => Err(unavailable(format!("cannot run Docker: {e}"))),
            Err(_) => {
                let _ = self.sandbox.docker(args(&["rm", "-f", &name]), QUICK).await;
                Err(Refusal::new(
                    "timeout",
                    format!(
                        "it took longer than {} minutes and was stopped",
                        limit.as_secs().div_ceil(60)
                    ),
                ))
            }
        }
    }

    /// Fetch a branch, or ask for its newest commit, in a container of the
    /// app ([`Request::Git`]).
    async fn git(
        &self,
        app: &str,
        release: Option<u32>,
        url: &str,
        branch: &str,
        key: &str,
    ) -> Result<Value, Refusal> {
        let url = crate::studio::git::clean_url(url)
            .map_err(|_| Refusal::new("invalid", "not a repository's address"))?;
        let branch = crate::studio::git::clean_branch(branch)
            .map_err(|_| Refusal::new("invalid", "not a branch"))?;
        if !key.is_empty()
            && (key.len() > 8192 || !key.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----\n"))
        {
            return Err(Refusal::new("invalid", "not a deploy key"));
        }
        if !valid_app(app) {
            return Err(Refusal::new("invalid", "not a web app"));
        }
        let base = app_dir(&self.data_dir, app);
        let (cache, release_dir, uid, gid) = match release {
            Some(number) => {
                let found = folders(&self.data_dir, app, number)?;
                (found.cache, Some(found.release), found.uid, found.gid)
            }
            None => {
                let cache = base.join("cache");
                let meta = std::fs::symlink_metadata(&cache)
                    .map_err(|_| unavailable("the app has not been deployed yet"))?;
                if !meta.file_type().is_dir() || meta.uid() == 0 || meta.gid() == 0 {
                    return Err(unavailable("the app's folder cannot be used"));
                }
                (cache, None, meta.uid(), meta.gid())
            }
        };
        self.image_ready().await?;
        self.network().await?;
        // ssh wants a name for the user it runs as.
        let passwd = base.join("git.passwd");
        let _ = std::fs::remove_file(&passwd);
        std::fs::write(
            &passwd,
            format!("root:x:0:0::/root:/bin/false\napp:x:{uid}:{gid}::/tmp:/bin/bash\n"),
        )
        .map_err(|e| unavailable(format!("cannot prepare Git: {e}")))?;
        let name = format!("{}-git", container(app, release.unwrap_or(0)));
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
            &format!("{LABEL_RELEASE}={}", release.unwrap_or(0)),
            "--label",
            &format!("{LABEL_DATA}={}", self.data_dir.display()),
            "--hostname",
            "app",
            "--user",
            &format!("{uid}:{gid}"),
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
            "GIT_ALLOW_PROTOCOL=https:ssh",
            "-e",
            "RAST_GIT_URL",
            "-e",
            "RAST_GIT_BRANCH",
            "-e",
            "RAST_GIT_KEY",
        ]);
        let mut mounts = vec![
            mount(&passwd, Path::new("/etc/passwd"), true),
            mount(&cache, Path::new("/cache"), false),
        ];
        if let Some(dir) = &release_dir {
            mounts.push(mount(dir, Path::new("/release"), false));
        }
        for value in mounts {
            run.push("--mount".into());
            run.push(value);
        }
        run.push(self.sandbox.image.clone().into());
        run.extend(args(&["/bin/bash", "-c"]));
        run.push(
            if release.is_some() {
                GIT_FETCH
            } else {
                GIT_ASK
            }
            .replace("{SSH}", GIT_SSH)
            .replace("{REF}", GIT_REF)
            .into(),
        );
        let mut docker = docker_command(&self.options);
        docker
            .args(run)
            .env("RAST_GIT_URL", &url)
            .env("RAST_GIT_BRANCH", &branch)
            .env("RAST_GIT_KEY", key)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let child = docker
            .spawn()
            .map_err(|e| unavailable(format!("cannot run Docker: {e}")))?;
        let waited = tokio::time::timeout(EXEC_TIMEOUT, child.wait_with_output()).await;
        let _ = std::fs::remove_file(&passwd);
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
        let stdout = String::from_utf8_lossy(&output.stdout);
        let commit = stdout
            .split_whitespace()
            .next()
            .filter(|word| crate::studio::git::is_commit(word))
            .unwrap_or_default();
        Ok(json!({"success": output.status.success(), "commit": commit, "error": error}))
    }

    async fn list(&self) -> Result<Vec<Listed>, Refusal> {
        let format = format!(
            "{{{{.Label \"{LABEL_APP}\"}}}}\t{{{{.Label \"{LABEL_RELEASE}\"}}}}\t{{{{.State}}}}\t{{{{.Ports}}}}"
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

    async fn end(&self, name: &str) {
        let grace = STOP_GRACE.to_string();
        let _ = self
            .sandbox
            .docker(args(&["stop", "-t", &grace, name]), QUICK)
            .await;
        let _ = self.sandbox.docker(args(&["rm", "-f", name]), QUICK).await;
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
                        (true, tests, false),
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
                mysql,
            } => {
                let (ok, error) = self
                    .start_container(
                        (&app, release, &image),
                        &command,
                        &env,
                        limits,
                        (false, false, mysql),
                    )
                    .await?;
                if !ok {
                    let _ = self
                        .sandbox
                        .docker(args(&["rm", "-f", &container(&app, release)]), QUICK)
                        .await;
                    return Err(unavailable(format!("could not start the app: {error}")));
                }
                let port = self
                    .list()
                    .await?
                    .into_iter()
                    .find(|listed| listed.app == app && listed.release == release)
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
                for other in self.list().await? {
                    if other.app == app && other.release != release && Some(other.release) != also {
                        self.end(&container(&app, other.release)).await;
                    }
                }
                tracing::info!(%app, release, "a web app's release is live");
                Ok(json!({}))
            }
            Request::Stop {
                app,
                release,
                except,
            } => {
                if !valid_app(&app) {
                    return Err(Refusal::new("invalid", "not a web app"));
                }
                for listed in self.list().await? {
                    if listed.app == app
                        && release.is_none_or(|only| only == listed.release)
                        && Some(listed.release) != except
                    {
                        self.end(&container(&app, listed.release)).await;
                    }
                }
                Ok(json!({}))
            }
            Request::Exec {
                app,
                release,
                command,
                image,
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
                let name = container(&app, release);
                let script = format!("exec 2>&1\n{command}");
                // An image of its own runs in its own folder, with sh.
                let exec = if image == DOCKERFILE {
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
                    .docker(exec, EXEC_TIMEOUT)
                    .await
                    .map_err(unavailable)?;
                let mut text = output.stdout;
                if !output.stderr.trim().is_empty() {
                    text.push_str(&output.stderr);
                }
                Ok(json!({"success": output.success, "output": text}))
            }
            Request::Image { app, release } => self.build_image(&app, release).await,
            Request::DropImages { app, release } => self.drop_images(&app, release).await,
            Request::Git {
                app,
                release,
                url,
                branch,
                key,
            } => self.git(&app, release, &url, &branch, &key).await,
            Request::Logs {
                app,
                release,
                lines,
            } => {
                if !valid_app(&app) {
                    return Err(Refusal::new("invalid", "not a web app"));
                }
                let lines = lines.clamp(1, 2000);
                let output = self
                    .sandbox
                    .docker(
                        args(&[
                            "logs",
                            "--timestamps",
                            "--tail",
                            &lines.to_string(),
                            &container(&app, release),
                        ]),
                        QUICK,
                    )
                    .await
                    .map_err(unavailable)?;
                if !output.success {
                    return Ok(json!({"lines": []}));
                }
                Ok(json!({"lines": in_order(&output.stdout, &output.stderr, lines as usize)}))
            }
            Request::List => Ok(json!({"containers": self.list().await?})),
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
    let mut line = String::new();
    let mut reader = BufReader::new(read.take(128 * 1024));
    let answer = match tokio::time::timeout(QUICK, reader.read_line(&mut line)).await {
        Ok(Ok(_)) => match serde_json::from_str::<Request>(line.trim()) {
            Ok(request) => apps.answer(request).await,
            Err(_) => Err(Refusal::new("invalid", "not a web apps request")),
        },
        _ => Err(Refusal::new("invalid", "no request")),
    };
    let mut value = match answer {
        Ok(Value::Object(mut map)) => {
            map.insert("ok".into(), Value::Bool(true));
            Value::Object(map)
        }
        Ok(_) => json!({"ok": true}),
        Err(refusal) => json!({"ok": false, "code": refusal.code, "message": refusal.message}),
    }
    .to_string();
    value.push('\n');
    let _ = write.write_all(value.as_bytes()).await;
}

#[cfg(test)]
mod tests {
    use super::*;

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
                folders: &found,
                runtimes: None,
                env: vec!["DB_PASSWORD"],
                limits: Limits::NONE,
                image: "rast-shell:1",
                flavor: Flavor::Shell,
                command: "npm start",
                build,
                tests,
                mysql: None,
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
            mysql: Some(&socket_dir),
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
        assert!(build.contains("--rm") && build.contains("exec >/release/build.log"));
        // Tests run like a build, after it in the same log, without the data.
        let tests = run(true, true);
        assert!(!tests.contains("--publish") && !tests.contains("target=/data"));
        assert!(tests.contains("exec >>/release/build.log") && tests.contains(TESTS_HEADER));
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
                folders: &found,
                runtimes: Some((Path::new("/rt/bin"), Path::new("/rt/runtimes"))),
                env: vec![],
                limits: Limits::NONE,
                image: "rast-web-x:2",
                flavor,
                command,
                build,
                tests,
                mysql: None,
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
        assert!(tests.contains("target=/release") && !tests.contains("target=/app"));
        assert!(tests.contains("/bin/sh -c exec >>/release/build.log"));
        // A language's image keeps its PATH and gets no Composer.
        let ruby = run(Flavor::Language, "bundle install", true, false);
        assert!(ruby.contains("--read-only") && ruby.contains("target=/app"));
        assert!(!ruby.contains("PATH=") && !ruby.contains("composer()"));
        assert!(!ruby.contains("--publish") && ruby.contains("/bin/bash -c"));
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
}
