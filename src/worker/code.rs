//! VS Code workspaces, the worker's side (see [`crate::codeserver`] for the
//! design): one container per account running the installed code-server
//! package, made like the account's Terminal sandbox
//! ([`super::sandbox`]) and from the same image.
//!
//! The web server asks over [`Program::control_socket`], one JSON
//! line per connection ([`crate::codeserver::Request`]). Nothing it sends
//! becomes a path or a Docker argument unchecked: the account name and the
//! package version are validated, the home folder is checked as for
//! Terminal, the package folder is `<packages>/runtimes/code-server/<version>`
//! and must be a real folder with code-server in it, and every other argument
//! is fixed.
//!
//! An Android phone ([`PHONE`]) runs the same way on a socket of its own
//! (`android.sock`), with `/dev/kvm` added.

use std::{
    ffi::OsString,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde_json::{json, Value};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
};

use super::{
    apply_socket_permissions, prepare_socket_path,
    sandbox::{args, Home, SandboxLauncher},
    stderr_summary, WorkerOptions,
};
use crate::{
    codeserver::{program::ADB_SOCKET, valid_version, Program, Request},
    config::Config,
    sandbox::valid_name,
    terminal::helper::Refusal,
};

const QUICK: Duration = Duration::from_secs(30);
const RUN: Duration = Duration::from_secs(60);
/// How long code-server gets to open its socket after the container starts.
const READY: Duration = Duration::from_secs(25);

pub(super) struct CodeLauncher {
    program: &'static Program,
    sandbox: Arc<SandboxLauncher>,
    /// `<run dir>/code`: one folder per account (passwd, group, `sock/`).
    run_dir: PathBuf,
    /// One start or stop at a time.
    busy: tokio::sync::Mutex<()>,
}

impl CodeLauncher {
    fn new(program: &'static Program, sandbox: Arc<SandboxLauncher>, worker_socket: &Path) -> Self {
        Self {
            program,
            sandbox,
            run_dir: worker_socket.with_file_name(program.id),
            busy: tokio::sync::Mutex::new(()),
        }
    }

    fn dir(&self, owner: i64) -> PathBuf {
        self.run_dir.join(owner.to_string())
    }

    /// The installed package's version folder: real, with code-server in it.
    fn package(&self, version: &str) -> Result<PathBuf, Refusal> {
        if !valid_version(version) {
            return Err(Refusal::new("invalid", "not a package version"));
        }
        let dir = self
            .sandbox
            .packages_dir
            .join("runtimes")
            .join(self.program.package_id)
            .join(version);
        let missing = || {
            Refusal::new(
                "unavailable",
                format!(
                    "{} {version} is not installed; install or update it in App Center",
                    self.program.name
                ),
            )
        };
        let meta = std::fs::symlink_metadata(&dir).map_err(|_| missing())?;
        if !meta.file_type().is_dir() || dir.to_string_lossy().contains(',') {
            return Err(missing());
        }
        let program = std::fs::metadata(dir.join(self.program.program)).map_err(|_| missing())?;
        if !program.is_file() {
            return Err(missing());
        }
        Ok(dir)
    }

    /// passwd and group files, and the socket folder the account's
    /// code-server opens its socket in (its group may write there).
    fn prepare_dir(&self, owner: i64, home: &Home) -> Result<PathBuf, Refusal> {
        let dir = self.dir(owner);
        let sock = dir.join("sock");
        let write = || -> std::io::Result<()> {
            std::fs::create_dir_all(&sock)?;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o750))?;
            let (name, uid, gid) = (&home.name, home.uid, home.gid);
            let passwd = format!(
                "root:x:0:0:root:/root:/usr/sbin/nologin\n\
                 nobody:x:65534:65534:nobody:/nonexistent:/usr/sbin/nologin\n\
                 {name}:x:{uid}:{gid}:{name}:/home/{name}:/bin/bash\n"
            );
            let mut group = "root:x:0:\nnogroup:x:65534:\n".to_string();
            if gid != 65534 {
                group.push_str(&format!("{name}:x:{gid}:\n"));
            }
            for (file, text) in [("passwd", passwd), ("group", group)] {
                let path = dir.join(file);
                std::fs::write(&path, text)?;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))?;
            }
            // The worker's group is the web server's (`rast`), as is the
            // account's: the account's code-server writes its socket here,
            // the web server connects to it, nobody else gets in.
            let _ = std::os::unix::fs::chown(&dir, None, Some(home.gid));
            let _ = std::os::unix::fs::chown(&sock, None, Some(home.gid));
            std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o770))?;
            Ok(())
        };
        write().map_err(|e| {
            Refusal::new(
                "unavailable",
                format!("cannot prepare the {} container: {e}", self.program.name),
            )
        })?;
        Ok(dir)
    }

    async fn running(&self) -> Vec<(i64, bool, String)> {
        let filter = format!("label={}=1", self.program.label());
        let format = format!(
            "{{{{.Label \"{}\"}}}} {{{{.State}}}} {{{{.Label \"{}\"}}}}",
            self.program.label_user(),
            self.program.label_version()
        );
        match self
            .sandbox
            .docker(
                args(&["ps", "-a", "--filter", &filter, "--format", &format]),
                QUICK,
            )
            .await
        {
            Ok(output) if output.success => output
                .stdout
                .lines()
                .filter_map(|line| {
                    let mut parts = line.split_whitespace();
                    let owner = parts.next()?.parse().ok()?;
                    let state = parts.next()?;
                    let version = parts.next().unwrap_or_default().to_string();
                    Some((owner, state == "running", version))
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    async fn start(
        &self,
        owner: i64,
        name: &str,
        version: &str,
        network: bool,
    ) -> Result<Value, Refusal> {
        let label = self.program.name;
        if !valid_name(name) {
            return Err(Refusal::new(
                "invalid",
                format!("{label} cannot be used with this account name"),
            ));
        }
        let package = self.package(version)?;
        let kvm_group = match self.program.kvm {
            true => Some(kvm_group(Path::new("/dev/kvm")).ok_or_else(|| {
                Refusal::new(
                    "unavailable",
                    format!("{label} needs hardware virtualization (KVM): turn on VT-x or AMD-V in this server's BIOS"),
                )
            })?),
            false => None,
        };
        if !self.sandbox.image_present().await {
            if !self.sandbox.building() {
                self.sandbox.start_build();
            }
            return Err(Refusal::new(
                "preparing",
                format!("{label} is still being set up on this server; try again in a few minutes"),
            ));
        }
        let home = self.sandbox.home(name)?;
        let _one_at_a_time = self.busy.lock().await;

        let container = self.program.container(owner);
        let runtimes = self.sandbox.runtimes();
        let dir = self.dir(owner);
        let socket = dir.join("sock").join(self.program.socket_name);

        let state = self
            .sandbox
            .docker(
                args(&[
                    "container",
                    "inspect",
                    "--format",
                    &format!(
                        "{{{{.State.Running}}}} {{{{.HostConfig.NetworkMode}}}} {{{{.Config.User}}}} {{{{index .Config.Labels \"{}\"}}}}",
                        self.program.label_version()
                    ),
                    &container,
                ]),
                QUICK,
            )
            .await;
        // Whatever runs in it goes on: a workspace that runs is used as it
        // is, also when a new one would be made differently (other runtimes,
        // a RAST update); that waits until it next starts. Only another
        // code-server, network or user makes it start again at once.
        let wanted = format!(
            "true {} {}:{} {version}",
            network_mode(network),
            home.uid,
            home.gid
        );
        let same = matches!(&state, Ok(out) if out.success && out.stdout.trim() == wanted);
        if same && socket.exists() {
            return Ok(json!({"state": "running", "version": version}));
        }
        if !same {
            let others = self
                .running()
                .await
                .into_iter()
                .filter(|(other, running, _)| *running && *other != owner)
                .count();
            if others >= self.program.max_running {
                return Err(Refusal::new(
                    "busy",
                    format!(
                        "{} people already have {label} open on this server; try again later",
                        self.program.max_running
                    ),
                ));
            }
            // Missing, stopped, or not the one wanted: start it afresh. The
            // home folder (settings, extensions) is what stays.
            let _ = self
                .sandbox
                .docker(args(&["rm", "-f", &container]), QUICK)
                .await;
            let dir = self.prepare_dir(owner, &home)?;
            let _ = std::fs::remove_file(&socket);
            let run = run_args(RunSpec {
                program: self.program,
                kvm_group,
                container: &container,
                owner,
                version,
                home: &home,
                dir: &dir,
                package: &package,
                runtimes: runtimes
                    .as_ref()
                    .map(|(bin, runtimes)| (bin.as_path(), runtimes.as_path())),
                network,
                image: &self.sandbox.image,
            });
            let output = self.sandbox.docker(run, RUN).await.map_err(|e| {
                Refusal::new("unavailable", format!("could not start {label}: {e}"))
            })?;
            if !output.success {
                return Err(Refusal::new(
                    "unavailable",
                    format!("could not start {label}: {}", stderr_summary(&output)),
                ));
            }
            tracing::info!(user = owner, %container, version, network, "started a workspace");
        }
        // code-server opens its socket once it is ready.
        let waited = tokio::time::Instant::now();
        while !socket.exists() {
            if waited.elapsed() >= READY {
                let logs = self
                    .sandbox
                    .docker(args(&["logs", "--tail", "5", &container]), QUICK)
                    .await
                    .map(|out| stderr_summary(&out))
                    .unwrap_or_default();
                return Err(Refusal::new(
                    "unavailable",
                    format!("{label} did not start: {logs}"),
                ));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        Ok(json!({"state": "running", "version": version, "created": true}))
    }

    async fn stop(&self, owner: i64) {
        let _one_at_a_time = self.busy.lock().await;
        let container = self.program.container(owner);
        if self.program.kvm {
            // Android shuts down first: what its apps saved in the last
            // seconds is lost otherwise.
            let _ = self
                .sandbox
                .docker(args(&["stop", "-t", "18", &container]), QUICK)
                .await;
        }
        if let Ok(output) = self
            .sandbox
            .docker(args(&["rm", "-f", &container]), QUICK)
            .await
        {
            if output.success {
                tracing::info!(user = owner, %container, "stopped a workspace");
            }
        }
        let _ = std::fs::remove_dir_all(self.dir(owner));
    }

    async fn answer(&self, request: Request) -> Result<Value, Refusal> {
        match request {
            Request::Start {
                owner,
                name,
                version,
                network,
            } => self.start(owner, &name, &version, network).await,
            Request::Stop { owner } => {
                self.stop(owner).await;
                Ok(json!({}))
            }
            Request::List => {
                let workspaces: Vec<Value> = self
                    .running()
                    .await
                    .into_iter()
                    .map(|(owner, running, version)| {
                        let version = valid_version(&version).then_some(version);
                        json!({"owner": owner, "running": running, "version": version})
                    })
                    .collect();
                Ok(json!({"workspaces": workspaces}))
            }
            Request::Status => {
                let (image, error) = self.sandbox.image_state().await;
                Ok(json!({"image": image, "imageError": error}))
            }
        }
    }
}

/// Docker's network of a workspace.
fn network_mode(network: bool) -> &'static str {
    if network {
        "bridge"
    } else {
        "none"
    }
}

/// The group that may use the server's `/dev/kvm`; None without one.
fn kvm_group(device: &Path) -> Option<u32> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let meta = std::fs::metadata(device).ok()?;
    meta.file_type().is_char_device().then(|| meta.gid())
}

/// What makes one workspace container.
struct RunSpec<'a> {
    program: &'static Program,
    /// `/dev/kvm` and the group that may use it.
    kvm_group: Option<u32>,
    container: &'a str,
    owner: i64,
    version: &'a str,
    home: &'a Home,
    /// The account's folder in the worker's run folder.
    dir: &'a Path,
    package: &'a Path,
    runtimes: Option<(&'a Path, &'a Path)>,
    network: bool,
    image: &'a str,
}

/// `docker run …` for a workspace: the Terminal sandbox's confinement, the
/// package read-only, code-server on a socket with its own sign-in off (RAST
/// signs the account in, see `crate::codeserver::proxy`).
fn run_args(spec: RunSpec<'_>) -> Vec<OsString> {
    let mount = |source: &Path, target: &Path, readonly: bool| -> OsString {
        let mut value = OsString::from("type=bind,source=");
        value.push(source);
        value.push(",target=");
        value.push(target);
        if readonly {
            value.push(",readonly");
        }
        value
    };
    let program = spec.program;
    let home = spec.home;
    let home_target = PathBuf::from(format!("/home/{}", home.name));
    let mut run = args(&[
        "run",
        "--detach",
        "--name",
        spec.container,
        "--label",
        &format!("{}=1", program.label()),
        "--label",
        &format!("{}={}", program.label_user(), spec.owner),
        "--label",
        &format!("{}={}", program.label_version(), spec.version),
        "--hostname",
        "rast",
        "--user",
        &format!("{}:{}", home.uid, home.gid),
        "--read-only",
        "--tmpfs",
        &format!(
            "/tmp:rw,exec,nosuid,nodev,size={}m,mode=1777",
            program.tmp_mb
        ),
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--network",
        network_mode(spec.network),
        "--memory",
        &format!("{}m", program.memory(spec.network)),
        "--memory-swap",
        &format!("{}m", program.memory(spec.network)),
        "--cpus",
        program.cpus,
        "--pids-limit",
        &program.pids.to_string(),
        "--init",
        "--restart",
        "no",
        "--log-driver",
        "local",
        "--log-opt",
        "max-size=1m",
        "--workdir",
        &home_target.display().to_string(),
        "-e",
        &format!("HOME={}", home_target.display()),
        "-e",
        &format!("USER={}", home.name),
        "-e",
        &format!("LOGNAME={}", home.name),
        "-e",
        &format!("RAST_USER={}", home.name),
        "-e",
        "SHELL=/bin/bash",
        "-e",
        "LANG=C.UTF-8",
        // The person's Android SDK, where Android Studio keeps it too, and
        // the adb server of their phone (a socket file in their home folder:
        // nothing listens on a port).
        "-e",
        &format!("ANDROID_HOME={}/Android/Sdk", home_target.display()),
        "-e",
        &format!(
            "ADB_SERVER_SOCKET=localfilesystem:{}/{ADB_SOCKET}",
            home_target.display()
        ),
    ]);
    if let Some(group) = spec.kvm_group {
        run.extend(args(&[
            "--device",
            "/dev/kvm",
            "--group-add",
            &group.to_string(),
        ]));
    }
    let mut mounts = vec![
        mount(&home.path, &home_target, false),
        mount(&spec.dir.join("passwd"), Path::new("/etc/passwd"), true),
        mount(&spec.dir.join("group"), Path::new("/etc/group"), true),
        mount(spec.package, Path::new(program.package_mount), true),
        mount(
            &spec.dir.join("sock"),
            Path::new(program.socket_mount),
            false,
        ),
    ];
    // VS Code's terminals and tasks are not login shells, so the image's
    // profile script does not set PATH for them: App Center's runtimes come
    // first, the programs the person installed for themselves last.
    let mut path = OsString::from("PATH=");
    if let Some((bin, runtimes)) = spec.runtimes {
        mounts.push(mount(bin, bin, true));
        mounts.push(mount(runtimes, runtimes, true));
        let mut env = OsString::from("RAST_PACKAGES_BIN=");
        env.push(bin);
        run.push("-e".into());
        run.push(env);
        if !bin.as_os_str().as_encoded_bytes().contains(&b':') {
            path.push(bin);
            path.push(":");
        }
    }
    path.push("/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:");
    path.push(home_target.join(".local/bin"));
    path.push(":");
    path.push(home_target.join("Android/Sdk/platform-tools"));
    run.push("-e".into());
    run.push(path);
    for value in mounts {
        run.push("--mount".into());
        run.push(value);
    }
    run.push(spec.image.into());
    run.push(
        Path::new(program.package_mount)
            .join(program.program)
            .into(),
    );
    run.extend(
        program
            .args(&home_target.display().to_string())
            .into_iter()
            .map(OsString::from),
    );
    run
}

/// The worker's VS Code workspaces, ready to serve.
pub(super) struct Workspaces {
    launcher: Arc<CodeLauncher>,
    listener: UnixListener,
    socket: PathBuf,
    allowed_uid: u32,
}

/// Bind the workspace socket next to the worker's.
pub(super) fn start(
    program: &'static Program,
    cfg: &Config,
    options: &Arc<WorkerOptions>,
) -> std::io::Result<Workspaces> {
    let socket = program.control_socket(&options.socket_path);
    prepare_socket_path(&socket)?;
    let listener = UnixListener::bind(&socket)?;
    apply_socket_permissions(&socket)?;
    let sandbox = Arc::new(SandboxLauncher::new(cfg, options.clone()));
    let launcher = Arc::new(CodeLauncher::new(program, sandbox, &options.socket_path));
    // SAFETY: geteuid never fails.
    let allowed_uid = options
        .allowed_peer_uid
        .unwrap_or_else(|| unsafe { libc::geteuid() });
    tracing::info!(socket = %socket.display(), program = program.name, "workspaces listening");
    Ok(Workspaces {
        launcher,
        listener,
        socket,
        allowed_uid,
    })
}

impl Workspaces {
    /// Serve until `shutdown`. Workspaces keep running; the web server
    /// stops them when they are idle.
    pub(super) async fn serve(self, shutdown: impl std::future::Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            let accepted = tokio::select! {
                _ = &mut shutdown => break,
                accepted = self.listener.accept() => accepted,
            };
            let Ok((stream, _)) = accepted else {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            };
            match stream.peer_cred() {
                Ok(cred) if cred.uid() == self.allowed_uid => {}
                _ => {
                    tracing::warn!("refused a workspace request from another user");
                    continue;
                }
            }
            let launcher = self.launcher.clone();
            tokio::spawn(async move { handle(launcher, stream).await });
        }
        let _ = std::fs::remove_file(&self.socket);
    }
}

async fn handle(launcher: Arc<CodeLauncher>, stream: UnixStream) {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read.take(64 * 1024));
    let mut line = String::new();
    let answer = match tokio::time::timeout(QUICK, reader.read_line(&mut line)).await {
        Ok(Ok(_)) => match serde_json::from_str::<Request>(line.trim()) {
            Ok(request) => launcher.answer(request).await,
            Err(_) => Err(Refusal::new("invalid", "not a workspace request")),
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
    use crate::codeserver::{CODE, PHONE};

    fn launcher(dir: &Path) -> CodeLauncher {
        let cfg = crate::storage::tests::test_config(dir);
        std::fs::create_dir_all(cfg.homes_dir()).unwrap();
        let mut options = WorkerOptions::from_config(&cfg);
        options.socket_path = dir.join("run/worker.sock");
        let options = Arc::new(options);
        let sandbox = Arc::new(SandboxLauncher::new(&cfg, options.clone()));
        CodeLauncher::new(&CODE, sandbox, &options.socket_path)
    }

    #[test]
    fn only_an_installed_package_folder_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let code = launcher(dir.path());
        let versions = code
            .sandbox
            .packages_dir
            .join("runtimes")
            .join(CODE.package_id);
        let good = versions.join("4.96.4");
        std::fs::create_dir_all(good.join("code-server/bin")).unwrap();
        std::fs::write(good.join(CODE.program), b"#!/bin/sh\n").unwrap();
        assert_eq!(code.package("4.96.4").unwrap(), good);

        // Not installed, no program, a symlink, a path: refused.
        assert!(code.package("4.97.0").is_err());
        std::fs::create_dir_all(versions.join("4.98.0")).unwrap();
        assert!(code.package("4.98.0").is_err());
        std::os::unix::fs::symlink(&good, versions.join("4.99.0")).unwrap();
        assert!(code.package("4.99.0").is_err());
        for bad in ["../code-editor/1.0.0", "", "4.96.4/..", "a,b"] {
            assert!(code.package(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_container_is_confined_and_runs_code_server_on_its_socket() {
        let dir = tempfile::tempdir().unwrap();
        let code = launcher(dir.path());
        assert!(code.dir(7).ends_with("run/code/7"));
        let home = Home {
            name: "alice".into(),
            path: dir.path().join("homes/alice"),
            uid: 993,
            gid: 980,
        };
        let made = code.prepare_dir(7, &home).unwrap();
        let passwd = std::fs::read_to_string(made.join("passwd")).unwrap();
        assert!(passwd.contains("\nalice:x:993:980:alice:/home/alice:/bin/bash\n"));
        let sock_mode = std::fs::metadata(made.join("sock"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(sock_mode & 0o777, 0o770);

        let build = |network, runtimes| {
            run_args(RunSpec {
                program: &CODE,
                kvm_group: None,
                container: "rast-code-7",
                owner: 7,
                version: "4.96.4",
                home: &home,
                dir: &made,
                package: Path::new("/data/packages/runtimes/code-server/4.96.4"),
                runtimes,
                network,
                image: "rast-shell:123",
            })
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
        };
        let run = build(false, None);
        // Programs the person installed for themselves are on PATH, last.
        assert!(run.contains(
            &"PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/home/alice/.local/bin:/home/alice/Android/Sdk/platform-tools"
                .to_string()
        ));
        let after = |flag: &str| {
            run.iter()
                .position(|a| a == flag)
                .map(|i| run[i + 1].clone())
                .unwrap()
        };
        assert_eq!(after("--network"), "none");
        assert_eq!(after("--memory"), "2048m");
        assert_eq!(after("--user"), "993:980");
        assert_eq!(after("--cap-drop"), "ALL");
        assert_eq!(after("--security-opt"), "no-new-privileges");
        assert!(run.contains(&"--read-only".to_string()));
        assert!(run.contains(&"rast.code.version=4.96.4".to_string()));
        assert!(run.contains(
            &"type=bind,source=/data/packages/runtimes/code-server/4.96.4,target=/opt/code-server,readonly"
                .to_string()
        ));
        let image = run.iter().position(|a| a == "rast-shell:123").unwrap();
        assert_eq!(
            run[image + 1..],
            [
                "/opt/code-server/code-server/bin/code-server",
                "--socket",
                "/run/rast-code/code.sock",
                "--socket-mode",
                "600",
                "--auth",
                "none",
                "--disable-telemetry",
                "--disable-update-check",
                "--disable-getting-started-override",
                "--reconnection-grace-time",
                "604800",
                "/home/alice",
            ]
        );
        // Administrators' workspaces reach the network (extensions).
        let run = build(true, None);
        let network = run.iter().position(|a| a == "--network").unwrap();
        assert_eq!(run[network + 1], "bridge");
        let memory = run.iter().position(|a| a == "--memory").unwrap();
        assert_eq!(run[memory + 1], "4096m");
        // App Center's runtimes come first on PATH (VS Code's terminals are
        // not login shells).
        let run = build(
            false,
            Some((
                Path::new("/data/packages/bin"),
                Path::new("/data/packages/runtimes"),
            )),
        );
        assert!(run.contains(
            &"PATH=/data/packages/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/home/alice/.local/bin:/home/alice/Android/Sdk/platform-tools"
                .to_string()
        ));
    }

    #[test]
    fn a_phone_gets_kvm_and_the_same_confinement() {
        let home = Home {
            name: "alice".into(),
            path: PathBuf::from("/storage/homes/alice"),
            uid: 993,
            gid: 980,
        };
        let run: Vec<String> = run_args(RunSpec {
            program: &PHONE,
            kvm_group: Some(992),
            container: "rast-android-7",
            owner: 7,
            version: "0.1.0",
            home: &home,
            dir: Path::new("/run/rast/android/7"),
            package: Path::new("/data/packages/runtimes/android-emulator/0.1.0"),
            runtimes: None,
            network: true,
            image: "rast-shell:123",
        })
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        let after = |flag: &str| {
            let at = run.iter().position(|a| a == flag).unwrap();
            run[at + 1].clone()
        };
        assert_eq!(after("--device"), "/dev/kvm");
        assert_eq!(run.iter().filter(|a| *a == "--device").count(), 1);
        assert_eq!(after("--group-add"), "992");
        assert_eq!(after("--cap-drop"), "ALL");
        assert_eq!(after("--security-opt"), "no-new-privileges");
        assert_eq!(after("--user"), "993:980");
        assert!(run.contains(&"--read-only".to_string()));
        assert!(!run
            .iter()
            .any(|a| a == "--privileged" || a == "-p" || a == "--publish"));
        let image = run.iter().position(|a| a == "rast-shell:123").unwrap();
        assert_eq!(
            run[image + 1..],
            [
                "/opt/rast-android/bin/rast-android",
                "serve",
                "/run/rast-android/phone.sock"
            ]
        );
    }

    #[test]
    fn kvm_is_a_device_not_any_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(kvm_group(&dir.path().join("kvm")).is_none());
        std::fs::write(dir.path().join("kvm"), b"").unwrap();
        assert!(kvm_group(&dir.path().join("kvm")).is_none());
        assert!(kvm_group(Path::new("/dev/null")).is_some());
    }

    #[tokio::test]
    async fn requests_are_answered_on_one_line() {
        let dir = tempfile::tempdir().unwrap();
        let code = Arc::new(launcher(dir.path()));
        let (client, server) = UnixStream::pair().unwrap();
        let task = tokio::spawn(handle(code, server));
        let (read, mut write) = client.into_split();
        write
            .write_all(b"{\"do\":\"start\",\"owner\":1,\"name\":\"Bad Name\",\"version\":\"1\",\"network\":false}\n")
            .await
            .unwrap();
        let mut answer = String::new();
        BufReader::new(read).read_line(&mut answer).await.unwrap();
        task.await.unwrap();
        let value: Value = serde_json::from_str(&answer).unwrap();
        assert_eq!(value["ok"], false);
        assert_eq!(value["code"], "invalid");
    }
}
