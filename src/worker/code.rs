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
//! and must be a real folder with code-server in it, shared folders are
//! `<shared>/<folder>` of a valid name and must be real folders, and every
//! other argument is fixed.
//!
//! An Android phone ([`PHONE`]) runs the same way on a socket of its own
//! (`android.sock`), with `/dev/kvm` added and no shared folders.

use std::{
    collections::HashSet,
    ffi::OsString,
    os::unix::fs::MetadataExt,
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
    codeserver::{
        decode_shares, encode_shares,
        limits::Host,
        program::{Launch, ADB_SOCKET},
        still_allowed, valid_share_name, valid_version, Limits, Program, Request, ShareMount,
        SHARED_MOUNT, WORKSPACE_FILE, WORKSPACE_MOUNT,
    },
    config::Config,
    sandbox::valid_name,
    terminal::helper::Refusal,
};

const QUICK: Duration = Duration::from_secs(30);
const RUN: Duration = Duration::from_secs(60);
/// A container that runs and does not answer yet is starting for this long:
/// MySQL's first start makes the data directory, a minute and a half on a
/// busy disk. What takes longer has gone wrong.
const STARTING_MINUTES: i64 = 10;

pub(super) struct CodeLauncher {
    program: &'static Program,
    sandbox: Arc<SandboxLauncher>,
    /// `<run dir>/code`: one folder per account (passwd, group, `sock/`,
    /// `workspace/`).
    run_dir: PathBuf,
    /// RAST's shared folders (`<storage>/shared`).
    shared_dir: PathBuf,
    data_dir: PathBuf,
    /// One start or stop at a time.
    busy: tokio::sync::Mutex<()>,
}

impl CodeLauncher {
    fn new(
        program: &'static Program,
        sandbox: Arc<SandboxLauncher>,
        worker_socket: &Path,
        (shared_dir, data_dir): (PathBuf, PathBuf),
    ) -> Self {
        Self {
            program,
            sandbox,
            shared_dir,
            data_dir,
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

    /// The shared folders of `shares` that can be mounted: a valid name and
    /// folder, a real folder (not a link, not root's), each name once. RAST
    /// decided which the account may use and how; the rest are left out.
    fn mountable(&self, shares: Vec<ShareMount>) -> Vec<(ShareMount, PathBuf)> {
        if !self.program.shares {
            return Vec::new();
        }
        let Ok(root) = std::fs::canonicalize(&self.shared_dir) else {
            return Vec::new();
        };
        if root.to_string_lossy().contains(',') {
            tracing::warn!(dir = %root.display(), "shared folders are not mounted in VS Code: their path contains a comma");
            return Vec::new();
        }
        let mut names = HashSet::new();
        shares
            .into_iter()
            .filter_map(|share| {
                if !valid_share_name(&share.name)
                    || !valid_share_name(&share.container)
                    || crate::storage::shares::validated_container(&share.container).is_err()
                    || !names.insert(share.name.to_lowercase())
                {
                    tracing::warn!(share = %share.name, "a shared folder is not mounted in VS Code: its name cannot be used");
                    return None;
                }
                let path = root.join(&share.container);
                let meta = std::fs::symlink_metadata(&path).ok()?;
                if !meta.file_type().is_dir() || meta.uid() == 0 || meta.gid() == 0 {
                    tracing::warn!(share = %share.name, "a shared folder is not mounted in VS Code: it is not a folder of RAST's");
                    return None;
                }
                Some((share, path))
            })
            .collect()
    }

    /// The folder in which RAST opens the server's own MySQL for this
    /// account's program: it made one for an administrator's only.
    fn server_mysql_dir(&self, owner: i64, home: &Home) -> Option<PathBuf> {
        if !self.program.server_mysql {
            return None;
        }
        let dir = crate::server_mysql::phpmyadmin::folder(&self.data_dir, owner);
        let meta = match std::fs::symlink_metadata(&dir) {
            Ok(meta) => meta,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!(dir = %dir.display(), %error, "phpMyAdmin starts without a way to the server's MySQL");
                }
                return None;
            }
        };
        (meta.file_type().is_dir()
            && (meta.uid(), meta.gid()) == (home.uid, home.gid)
            && !dir.to_string_lossy().contains(','))
        .then_some(dir)
    }

    /// passwd and group files, and the socket folder the account's
    /// code-server opens its socket in (its group may write there).
    fn prepare_dir(
        &self,
        owner: i64,
        home: &Home,
        shares: &[(ShareMount, PathBuf)],
    ) -> Result<PathBuf, Refusal> {
        let dir = self.dir(owner);
        let sock = dir.join("sock");
        let workspace = dir.join("workspace");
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
            if !self.program.shares {
                return Ok(());
            }
            // The workspace file: read-only in the container, readable by
            // the account's group.
            std::fs::create_dir_all(&workspace)?;
            let file = workspace.join(WORKSPACE_FILE);
            std::fs::write(&file, workspace_file(home, shares))?;
            let _ = std::os::unix::fs::chown(&workspace, None, Some(home.gid));
            let _ = std::os::unix::fs::chown(&file, None, Some(home.gid));
            std::fs::set_permissions(&workspace, std::fs::Permissions::from_mode(0o750))?;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640))?;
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

    async fn running(&self) -> Vec<Container> {
        let filter = format!("label={}=1", self.program.label());
        // Tab separated: a label may be empty.
        let format = format!(
            "{{{{.Label \"{}\"}}}}\t{{{{.State}}}}\t{{{{.Label \"{}\"}}}}\t{{{{.Label \"{}\"}}}}",
            self.program.label_user(),
            self.program.label_version(),
            self.program.label_shares()
        );
        match self
            .sandbox
            .docker(
                args(&["ps", "-a", "--filter", &filter, "--format", &format]),
                QUICK,
            )
            .await
        {
            Ok(output) if output.success => {
                output.stdout.lines().filter_map(parse_listed).collect()
            }
            _ => Vec::new(),
        }
    }

    async fn start(
        &self,
        owner: i64,
        name: &str,
        version: &str,
        network: bool,
        shares: Vec<ShareMount>,
        limits: Option<Limits>,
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
        let shares = self.mountable(shares);
        let host = Host::read();
        let limits = limits.unwrap_or(self.program.limits).on(host);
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
                        "{{{{.State.Running}}}} {{{{.HostConfig.NetworkMode}}}} {{{{.Config.User}}}} {{{{index .Config.Labels \"{}\"}}}}\t{{{{index .Config.Labels \"{}\"}}}}",
                        self.program.label_version(),
                        self.program.label_shares()
                    ),
                    &container,
                ]),
                QUICK,
            )
            .await;
        // Whatever runs in it goes on: a workspace that runs is used as it
        // is, also when a new one would be made differently (other runtimes,
        // a RAST update, a shared folder the account was given since); that
        // waits until it next starts. Only another code-server, network or
        // user, or a shared folder the account may no longer use (or only
        // read), makes it start again at once.
        let wanted = format!(
            "true {} {}:{} {version}",
            network_mode(network),
            home.uid,
            home.gid
        );
        let (seen, mounted) = match &state {
            Ok(out) if out.success => {
                let text = out.stdout.trim_end_matches(['\n', '\r']);
                let (seen, label) = text.split_once('\t').unwrap_or((text, ""));
                (seen.trim() == wanted, decode_shares(label))
            }
            _ => (false, Vec::new()),
        };
        let wanted_shares: Vec<ShareMount> =
            shares.iter().map(|(share, _)| share.clone()).collect();
        let same = seen && still_allowed(&mounted, &wanted_shares);
        if same {
            // Its work matters more than its limits: they are tried again
            // the next time.
            if let Err(error) = self.resize(&container, limits, host).await {
                tracing::warn!(%container, error = %error.message, "could not change a workspace's limits");
            }
            let answer = json!({
                "state": "running",
                "version": version,
                "shares": shown(&mounted),
                "restartForShares": mounted != wanted_shares,
            });
            if socket.exists() {
                return Ok(answer);
            }
        }
        if !same {
            let others = self
                .running()
                .await
                .into_iter()
                .filter(|other| other.running && other.owner != owner)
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
            let dir = self.prepare_dir(owner, &home, &shares)?;
            let _ = std::fs::remove_file(&socket);
            let server_mysql = self.server_mysql_dir(owner, &home);
            let cli = crate::cli::mounts(&self.data_dir, self.program, owner);
            let run = run_args(RunSpec {
                program: self.program,
                kvm_group,
                container: &container,
                owner,
                version,
                home: &home,
                dir: &dir,
                package: &package,
                remote_storage: self.program.launch == Launch::CodeServer
                    && keeps_state_on_the_server(&package).await,
                adb_relay: self.program.launch == Launch::CodeServer && has_node(&package).await,
                runtimes: runtimes
                    .as_ref()
                    .map(|(bin, runtimes)| (bin.as_path(), runtimes.as_path())),
                network,
                limits,
                shares: &shares,
                cli: cli.as_ref().map_or(&[], |mounts| mounts.as_slice()),
                server_mysql: server_mysql.as_deref(),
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
            tracing::info!(user = owner, %container, version, network, shares = shares.len(), limits = %limits.describe(), "started a workspace");
        }
        // code-server opens its socket once it is ready.
        let waited = tokio::time::Instant::now();
        while !socket.exists() {
            if waited.elapsed() >= self.program.ready {
                return Err(self.not_ready(&container).await);
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        if same {
            return Ok(json!({
                "state": "running",
                "version": version,
                "shares": shown(&mounted),
                "restartForShares": mounted != wanted_shares,
            }));
        }
        Ok(json!({
            "state": "running",
            "version": version,
            "created": true,
            "shares": shown(&wanted_shares),
            "restartForShares": false,
        }))
    }

    /// Why a container does not answer after [`Program::ready`]: it is still
    /// starting, which goes on, or it ended.
    async fn not_ready(&self, container: &str) -> Refusal {
        let label = self.program.name;
        let state = self
            .sandbox
            .docker(
                args(&[
                    "container",
                    "inspect",
                    "--format",
                    "{{.State.Running}} {{.State.StartedAt}}",
                    container,
                ]),
                QUICK,
            )
            .await;
        if state.is_ok_and(|out| out.success && still_starting(&out.stdout)) {
            return Refusal::new(
                "starting",
                format!("{label} is still starting. The first time it can take a few minutes."),
            );
        }
        let logs = self
            .sandbox
            .docker(args(&["logs", "--tail", "5", container]), QUICK)
            .await
            .map(|out| stderr_summary(&out))
            .unwrap_or_default();
        Refusal::new("unavailable", format!("{label} did not start: {logs}"))
    }

    /// [`SandboxLauncher::resize`] for this program's container.
    async fn resize(&self, container: &str, limits: Limits, host: Host) -> Result<Value, Refusal> {
        self.sandbox
            .resize(container, self.program.name, limits, host)
            .await
    }

    async fn stop(&self, owner: i64) {
        let _one_at_a_time = self.busy.lock().await;
        let container = self.program.container(owner);
        if let Some(grace) = self.program.stop_grace {
            // Android and MySQL shut down first: what Android's apps saved in
            // the last seconds is lost otherwise, and MySQL writes out what
            // it holds.
            let _ = self
                .sandbox
                .docker(
                    args(&["stop", "-t", &grace.to_string(), &container]),
                    QUICK.max(Duration::from_secs(u64::from(grace) + 10)),
                )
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
                shares,
                limits,
            } => {
                self.start(owner, &name, &version, network, shares, limits)
                    .await
            }
            Request::Resize { owner, limits } => {
                let _one_at_a_time = self.busy.lock().await;
                let host = Host::read();
                self.resize(&self.program.container(owner), limits.on(host), host)
                    .await
            }
            Request::Stop { owner } => {
                self.stop(owner).await;
                Ok(json!({}))
            }
            Request::List => {
                let workspaces: Vec<Value> = self
                    .running()
                    .await
                    .into_iter()
                    .map(|listed| {
                        let version = valid_version(&listed.version).then_some(listed.version);
                        json!({
                            "owner": listed.owner,
                            "running": listed.running,
                            "version": version,
                            "shares": listed.shares,
                        })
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

/// A workspace container as `docker ps` lists it.
struct Container {
    owner: i64,
    running: bool,
    version: String,
    shares: Vec<ShareMount>,
}

/// One line of [`CodeLauncher::running`]'s `docker ps`.
fn parse_listed(line: &str) -> Option<Container> {
    let mut parts = line.split('\t');
    let owner = parts.next()?.trim().parse().ok()?;
    let state = parts.next()?.trim();
    let version = parts.next().unwrap_or_default().trim().to_string();
    let shares = decode_shares(parts.next().unwrap_or_default());
    Some(Container {
        owner,
        running: state == "running",
        version,
        shares,
    })
}

/// The mounted shared folders as the window sees them.
fn shown(shares: &[ShareMount]) -> Vec<Value> {
    shares
        .iter()
        .map(|share| json!({"name": share.name, "write": share.write}))
        .collect()
}

/// A glob that matches only this path (VS Code's globs), if one can be
/// written for it.
fn exact_glob(path: &str) -> Option<String> {
    (!path.contains(['*', '?', '[', ']', '{', '}', '!'])).then(|| path.to_string())
}

/// The workspace file: the home folder and every mounted shared folder side
/// by side, the read-only ones shown read-only (their mount enforces it).
fn workspace_file(home: &Home, shares: &[(ShareMount, PathBuf)]) -> String {
    let mut folders = vec![json!({"name": "Home", "path": format!("/home/{}", home.name)})];
    let mut readonly = serde_json::Map::new();
    for (share, _) in shares {
        let path = format!("{SHARED_MOUNT}/{}", share.name);
        folders.push(json!({"name": share.name, "path": path}));
        if !share.write {
            if let Some(glob) = exact_glob(&path) {
                readonly.insert(format!("{glob}/**"), Value::Bool(true));
            }
        }
    }
    let mut settings = serde_json::Map::new();
    if !readonly.is_empty() {
        settings.insert("files.readonlyInclude".into(), Value::Object(readonly));
    }
    let mut text = serde_json::to_string_pretty(&json!({
        "folders": folders,
        "settings": settings,
    }))
    .unwrap_or_default();
    text.push('\n');
    text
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
    /// VS Code keeps what it remembers of its window on the server
    /// ([`keeps_state_on_the_server`]).
    remote_storage: bool,
    /// adb's forwards reach VS Code ([`ADB_RELAY`], on code-server's Node).
    adb_relay: bool,
    runtimes: Option<(&'a Path, &'a Path)>,
    network: bool,
    limits: Limits,
    /// Shared folders and where they are on the server.
    shares: &'a [(ShareMount, PathBuf)],
    /// [`crate::cli::mounts`].
    cli: &'a [(PathBuf, &'static str)],
    /// [`CodeLauncher::server_mysql_dir`].
    server_mysql: Option<&'a Path>,
    image: &'a str,
}

/// Whether this code-server keeps VS Code's workbench state (open editors,
/// layout, recent folders, trusted folders, what extensions keep in the
/// window) in its user data folder in the person's home, rather than in each
/// browser: `--enable-remote-storage`, which older versions refuse as an
/// unknown option. Then every browser of the account shows the same VS Code.
async fn keeps_state_on_the_server(package: &Path) -> bool {
    tokio::fs::read_to_string(package.join("code-server/out/node/cli.js"))
        .await
        .is_ok_and(|cli| cli.contains("\"enable-remote-storage\""))
}

/// The Node that comes with code-server, in its package.
const CODE_SERVER_NODE: &str = "code-server/lib/node";

/// Whether this code-server's package has its own Node, for [`ADB_RELAY`].
async fn has_node(package: &Path) -> bool {
    tokio::fs::metadata(package.join(CODE_SERVER_NODE))
        .await
        .is_ok_and(|node| node.is_file())
}

/// adb's forwards, where VS Code is: the phone's adb server runs in the
/// Android Emulator's container, so `adb forward tcp:X …` (`flutter run`'s
/// connection to the app, a debugger) listens on 127.0.0.1:X there; this
/// listens on each such port in VS Code's container too and takes each
/// connection to the phone through adb's socket file in the home folder.
const ADB_RELAY: &str = include_str!("adb_relay.js");

/// `true 2026-12-14T18:06:51.68648012Z`: it runs, since not long ago.
fn still_starting(state: &str) -> bool {
    let Some(("true", since)) = state.trim().split_once(' ') else {
        return false;
    };
    chrono::DateTime::parse_from_rfc3339(since)
        .is_ok_and(|since| (chrono::Utc::now() - since.to_utc()).num_minutes() < STARTING_MINUTES)
}

/// What VS Code's container runs before code-server, with App Center's
/// command folder (or nothing), the Node that runs [`ADB_RELAY`] (or
/// nothing), the relay and then code-server's command line as arguments.
///
/// Each SDK that runs from a per-user mirror (Flutter) makes its mirror and links
/// its command in `~/.cache/rast-sdk/bin`, first on PATH
/// ([`crate::packages::install::SDK_BIN`]). The Dart and Flutter extensions
/// then find the SDK in the mirror, where it can write, rather than in the
/// shared read-only folder (they follow the command's links, and put that
/// SDK's `bin` first in every terminal). The links are made again at each
/// start, so they follow App Center's default versions.
///
/// The relay runs beside code-server for as long as the container does.
const CODE_START: &str = r#"packages=$1
node=$2
relay=$3
shift 3
if [ -n "$packages" ]; then
    links=${XDG_CACHE_HOME:-$HOME/.cache}/rast-sdk/bin
    rm -rf -- "$links"
    for command in "$packages"/*; do
        case $(readlink -- "$command") in
        */.rast-mirror/*)
            grep -q RAST_SDK_PREPARE -- "$command" 2>/dev/null || continue
            RAST_SDK_PREPARE=1 timeout 20 "$command" >/dev/null ||
                echo "RAST: ${command##*/} runs without its mirror in $links" >&2
            ;;
        esac
    done
fi
if [ -n "$node" ]; then
    "$node" -e "$relay" </dev/null &
fi
exec "$@"
"#;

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
        &match program.tmp_mb {
            Some(size) => format!("/tmp:rw,exec,nosuid,nodev,size={size}m,mode=1777"),
            None => "/tmp:rw,exec,nosuid,nodev,mode=1777".to_string(),
        },
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--network",
        network_mode(spec.network),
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
    if let Some(memory) = spec.limits.memory_mb {
        let size = format!("{memory}m");
        run.extend(args(&["--memory", &size, "--memory-swap", &size]));
    }
    if let Some(cpus) = spec.limits.cpus {
        run.extend(args(&["--cpus", &cpus.to_string()]));
    }
    if let Some(pids) = program.pids {
        run.extend(args(&["--pids-limit", &pids.to_string()]));
    }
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
    // RAST's command line: the socket's folder and the command, both read-only.
    for (source, target) in spec.cli {
        mounts.push(mount(source, Path::new(target), true));
    }
    if let Some(dir) = spec.server_mysql {
        let target = Path::new(crate::server_mysql::phpmyadmin::MOUNT);
        mounts.push(mount(dir, target, true));
    }
    if program.shares {
        run.push("--label".into());
        run.push(
            format!(
                "{}={}",
                program.label_shares(),
                encode_shares(
                    &spec
                        .shares
                        .iter()
                        .map(|(share, _)| share.clone())
                        .collect::<Vec<_>>()
                )
            )
            .into(),
        );
        mounts.push(mount(
            &spec.dir.join("workspace"),
            Path::new(WORKSPACE_MOUNT),
            true,
        ));
        // Shared folders at `/shared/<name>`, as RAST shows them: read-only
        // unless the account may write in them.
        for (share, source) in spec.shares {
            let target = Path::new(SHARED_MOUNT).join(&share.name);
            mounts.push(mount(source, &target, !share.write));
        }
    }
    // VS Code's terminals and tasks are not login shells, so the image's
    // profile script does not set PATH for them: App Center's runtimes come
    // first, the programs the person installed for themselves last. Nor is
    // RAST_PACKAGES_BIN set, with which that script would put App Center's
    // commands before the SDKs' mirrors in a login shell, and VS Code takes
    // its extensions' PATH from one: the Dart extension then followed
    // `flutter`'s link from App Center's commands to the shared, read-only
    // SDK and put that first in every terminal.
    let mut path = OsString::from("PATH=");
    // The SDKs' mirrors, made as code-server starts ([`CODE_START`]).
    let mut prepare_sdks = None;
    if let Some((bin, runtimes)) = spec.runtimes {
        mounts.push(mount(bin, bin, true));
        mounts.push(mount(runtimes, runtimes, true));
        if !bin.as_os_str().as_encoded_bytes().contains(&b':') {
            if program.launch == Launch::CodeServer {
                path.push(home_target.join(crate::packages::install::SDK_BIN));
                path.push(":");
                prepare_sdks = Some(bin);
            }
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
    if prepare_sdks.is_some() || spec.adb_relay {
        run.extend(args(&["/bin/sh", "-c", CODE_START, "rast-code"]));
        run.push(prepare_sdks.map(OsString::from).unwrap_or_default());
        if spec.adb_relay {
            run.push(
                Path::new(program.package_mount)
                    .join(CODE_SERVER_NODE)
                    .into(),
            );
            run.push(ADB_RELAY.into());
        } else {
            run.extend([OsString::new(), OsString::new()]);
        }
    }
    run.push(
        Path::new(program.package_mount)
            .join(program.program)
            .into(),
    );
    let mut program_args = program.args(&home_target.display().to_string());
    if spec.remote_storage {
        // Before the folder, the last argument.
        let at = program_args.len().saturating_sub(1);
        program_args.insert(at, "--enable-remote-storage".to_string());
    }
    run.extend(program_args.into_iter().map(OsString::from));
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
    let launcher = Arc::new(CodeLauncher::new(
        program,
        sandbox,
        &options.socket_path,
        (cfg.shared_dir(), cfg.data_dir.clone()),
    ));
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
    use crate::codeserver::{CODE, MYSQL, PHONE, PHPMYADMIN};

    fn launcher(dir: &Path) -> CodeLauncher {
        let cfg = crate::storage::tests::test_config(dir);
        std::fs::create_dir_all(cfg.homes_dir()).unwrap();
        let mut options = WorkerOptions::from_config(&cfg);
        options.socket_path = dir.join("run/worker.sock");
        let options = Arc::new(options);
        let sandbox = Arc::new(SandboxLauncher::new(&cfg, options.clone()));
        let dirs = (cfg.shared_dir(), cfg.data_dir.clone());
        CodeLauncher::new(&CODE, sandbox, &options.socket_path, dirs)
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

    #[tokio::test]
    async fn remote_storage_only_where_code_server_has_it() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!keeps_state_on_the_server(dir.path()).await, "no package");
        let cli = dir.path().join("code-server/out/node");
        std::fs::create_dir_all(&cli).unwrap();
        std::fs::write(cli.join("cli.js"), r#""disable-update-check": {"#).unwrap();
        assert!(!keeps_state_on_the_server(dir.path()).await, "older");
        std::fs::write(
            cli.join("cli.js"),
            r#""enable-remote-storage": { type: "boolean" },"#,
        )
        .unwrap();
        assert!(keeps_state_on_the_server(dir.path()).await);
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
        let made = code.prepare_dir(7, &home, &[]).unwrap();
        let passwd = std::fs::read_to_string(made.join("passwd")).unwrap();
        assert!(passwd.contains("\nalice:x:993:980:alice:/home/alice:/bin/bash\n"));
        let sock_mode = std::fs::metadata(made.join("sock"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(sock_mode & 0o777, 0o770);

        let chosen = Limits {
            memory_mb: Some(3072),
            cpus: Some(2),
        };
        let build = |network, runtimes, limits, remote_storage, adb_relay| {
            run_args(RunSpec {
                program: &CODE,
                kvm_group: None,
                container: "rast-code-7",
                owner: 7,
                version: "4.96.4",
                home: &home,
                dir: &made,
                package: Path::new("/data/packages/runtimes/code-server/4.96.4"),
                remote_storage,
                adb_relay,
                runtimes,
                network,
                limits,
                shares: &[],
                cli: &[],
                server_mysql: None,
                image: "rast-shell:123",
            })
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
        };
        let run = build(false, None, chosen, false, false);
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
        assert_eq!(after("--memory"), "3072m");
        assert_eq!(after("--memory-swap"), "3072m");
        assert_eq!(after("--cpus"), "2");
        // Builds and coding agents start thousands of threads and write to
        // /tmp: no limit on processes, nor a size for /tmp.
        assert!(!run.iter().any(|a| a == "--pids-limit"), "{run:?}");
        assert_eq!(after("--tmpfs"), "/tmp:rw,exec,nosuid,nodev,mode=1777");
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
        // No limit chosen: none on memory or cores either.
        let run = build(false, None, Limits::NONE, false, false);
        for flag in ["--memory", "--memory-swap", "--cpus", "--pids-limit"] {
            assert!(!run.iter().any(|a| a == flag), "{flag}: {run:?}");
        }
        // A code-server that can keeps VS Code's state on the server, the
        // same in every browser.
        let run = build(false, None, chosen, true, false);
        let end = &run[run.len() - 2..];
        assert_eq!(end, ["--enable-remote-storage", "/home/alice"]);
        // Administrators' workspaces reach the network (extensions).
        let run = build(true, None, chosen, false, false);
        let network = run.iter().position(|a| a == "--network").unwrap();
        assert_eq!(run[network + 1], "bridge");
        // App Center's runtimes come first on PATH (VS Code's terminals are
        // not login shells).
        let run = build(
            false,
            Some((
                Path::new("/data/packages/bin"),
                Path::new("/data/packages/runtimes"),
            )),
            chosen,
            false,
            false,
        );
        assert!(run.contains(
            &"PATH=/home/alice/.cache/rast-sdk/bin:/data/packages/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/home/alice/.local/bin:/home/alice/Android/Sdk/platform-tools"
                .to_string()
        ));
        // A login shell (where VS Code takes its extensions' PATH from) keeps
        // that order: the image's profile script would put App Center's
        // commands first again.
        assert!(
            !run.iter().any(|a| a.starts_with("RAST_PACKAGES_BIN=")),
            "{run:?}"
        );
        // The SDKs' mirrors are made before code-server starts.
        let image = run.iter().position(|a| a == "rast-shell:123").unwrap();
        assert_eq!(run[image + 1..image + 3], ["/bin/sh", "-c"]);
        assert_eq!(run[image + 3], CODE_START);
        assert_eq!(
            run[image + 4..image + 8],
            ["rast-code", "/data/packages/bin", "", "",]
        );
        assert_eq!(
            run[image + 8],
            "/opt/code-server/code-server/bin/code-server"
        );
        // adb's forwards reach VS Code: the relay starts on code-server's
        // Node, with or without App Center's runtimes.
        let image_of = |run: &[String]| run.iter().position(|a| a == "rast-shell:123").unwrap();
        let run = build(false, None, chosen, false, true);
        let image = image_of(&run);
        assert_eq!(run[image + 3], CODE_START);
        assert_eq!(run[image + 4..image + 6], ["rast-code", ""]);
        assert_eq!(run[image + 6], "/opt/code-server/code-server/lib/node");
        assert_eq!(run[image + 7], ADB_RELAY);
        assert_eq!(
            run[image + 8],
            "/opt/code-server/code-server/bin/code-server"
        );
        let run = build(
            false,
            Some((
                Path::new("/data/packages/bin"),
                Path::new("/data/packages/runtimes"),
            )),
            chosen,
            false,
            true,
        );
        let image = image_of(&run);
        assert_eq!(
            run[image + 4..image + 7],
            [
                "rast-code",
                "/data/packages/bin",
                "/opt/code-server/code-server/lib/node"
            ]
        );
        assert_eq!(run[image + 7], ADB_RELAY);
        assert_eq!(
            run[image + 8],
            "/opt/code-server/code-server/bin/code-server"
        );
    }

    /// code-server's Node is where [`ADB_RELAY`] runs; a package without one
    /// starts VS Code without it.
    #[tokio::test]
    async fn adb_relay_only_where_code_server_has_node() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!has_node(dir.path()).await);
        std::fs::create_dir_all(dir.path().join("code-server/lib")).unwrap();
        std::fs::write(dir.path().join(CODE_SERVER_NODE), "").unwrap();
        assert!(has_node(dir.path()).await);
        assert!(ADB_RELAY.contains("host:list-forward"));
    }

    /// With a script in place of `docker`.
    fn with_docker(dir: &Path, program: &'static Program, script: &str) -> CodeLauncher {
        let docker = dir.join("docker");
        std::fs::write(&docker, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        let cfg = crate::storage::tests::test_config(dir);
        let mut options = WorkerOptions::from_config(&cfg);
        options.socket_path = dir.join("run/worker.sock");
        options.docker_bin = docker;
        let options = Arc::new(options);
        let sandbox = Arc::new(SandboxLauncher::new(&cfg, options.clone()));
        let dirs = (cfg.shared_dir(), cfg.data_dir.clone());
        CodeLauncher::new(program, sandbox, &options.socket_path, dirs)
    }

    #[tokio::test]
    async fn what_does_not_answer_yet_is_starting_unless_it_ended() {
        let minutes_ago = |minutes: i64| {
            (chrono::Utc::now() - chrono::TimeDelta::minutes(minutes))
                .to_rfc3339_opts(chrono::SecondsFormat::Nanos, true)
        };
        for (state, code) in [
            (format!("true {}", minutes_ago(2)), "starting"),
            (format!("true {}", minutes_ago(12)), "unavailable"),
            (format!("false {}", minutes_ago(2)), "unavailable"),
            (String::new(), "unavailable"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let script = format!(
                "if [ \"$1\" = container ]; then echo '{state}'; else echo 'the disk is full' >&2; fi"
            );
            let mysql = with_docker(dir.path(), &MYSQL, &script);
            let refusal = mysql.not_ready("rast-mysql-7").await;
            assert_eq!(refusal.code, code, "{state}");
            let says = refusal.message.contains("the disk is full");
            assert_eq!(says, code == "unavailable", "{}", refusal.message);
        }
    }

    /// A container with 4 GB and 2 cores, as Docker says it, and what
    /// `docker update` was asked for.
    async fn resized(state: &str, memory_mb: Option<u64>, cpus: Option<u32>) -> (Value, String) {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = format!(
            "if [ \"$1\" = container ]; then echo '{state}'; else echo \"$*\" >> '{}'; fi",
            log.display()
        );
        let code = with_docker(dir.path(), &CODE, &script);
        let answer = code
            .resize(
                "rast-code-7",
                Limits { memory_mb, cpus },
                Host {
                    memory_mb: 32768,
                    cpus: 12,
                },
            )
            .await
            .unwrap_or_else(|refusal| panic!("{}", refusal.message));
        let asked = std::fs::read_to_string(log).unwrap_or_default();
        (answer, asked.trim().to_string())
    }

    #[tokio::test]
    async fn a_running_workspace_gets_more_at_once_and_less_memory_later() {
        let running = "true 4294967296 2000000000";
        let (answer, asked) = resized(running, Some(8192), Some(4)).await;
        assert_eq!(answer["memory"], "now");
        assert_eq!(
            asked,
            "update --memory 8192m --memory-swap 8192m --cpus 4 rast-code-7"
        );
        // The same: nothing to do.
        let (answer, asked) = resized(running, Some(4096), Some(2)).await;
        assert_eq!((&answer["memory"], asked.as_str()), (&json!("now"), ""));
        // Less memory could end what runs: only the cores change.
        let (answer, asked) = resized(running, Some(2048), Some(1)).await;
        assert_eq!(answer["memory"], "next-start");
        assert_eq!(asked, "update --cpus 1 rast-code-7");
        // Nothing runs: the next start has them.
        let (answer, asked) = resized("false 4294967296 2000000000", Some(8192), Some(4)).await;
        assert_eq!(
            (&answer["running"], &answer["memory"], asked.as_str()),
            (&json!(false), &json!("now"), "")
        );
    }

    #[tokio::test]
    async fn no_limit_gives_a_running_workspace_the_whole_server() {
        // Docker cannot take a limit away: all of the server's memory and
        // cores, at once.
        let (answer, asked) = resized("true 4294967296 2000000000", None, None).await;
        assert_eq!(answer["memory"], "now");
        assert_eq!(
            asked,
            "update --memory 32768m --memory-swap 32768m --cpus 12 rast-code-7"
        );
        // Started without limits: nothing to do.
        let (_, asked) = resized("true 0 0", None, None).await;
        assert_eq!(asked, "");
        // A limit again: more than "none" is never less, so memory waits.
        let (answer, asked) = resized("true 0 0", Some(8192), Some(4)).await;
        assert_eq!(answer["memory"], "next-start");
        assert_eq!(asked, "update --cpus 4 rast-code-7");
    }

    fn share(name: &str, container: &str, write: bool) -> ShareMount {
        ShareMount {
            name: name.into(),
            container: container.into(),
            write,
        }
    }

    #[test]
    fn only_real_shared_folders_with_usable_names_are_mounted() {
        let dir = tempfile::tempdir().unwrap();
        let code = launcher(dir.path());
        let shared = code.shared_dir.clone();
        std::fs::create_dir_all(shared.join("Team")).unwrap();
        std::fs::create_dir_all(shared.join("Docs")).unwrap();
        std::fs::create_dir_all(dir.path().join("elsewhere")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), shared.join("Link")).unwrap();
        std::fs::write(shared.join("File"), b"").unwrap();
        // RAST's own folders (tests may run as root, whose are refused).
        for folder in ["", "Team", "Docs"] {
            std::os::unix::fs::chown(shared.join(folder), Some(990), Some(990)).ok();
        }
        let mounted = code.mountable(vec![
            share("Team", "Team", true),
            share("Docs", "Docs", false),
            // Not a folder, a link, missing, outside, a name Docker's list
            // would split, the same name twice.
            share("File", "File", true),
            share("Link", "Link", true),
            share("Gone", "Gone", true),
            share("Up", "..", true),
            share("a,b", "Team", true),
            share("TEAM", "Docs", true),
        ]);
        let names: Vec<_> = mounted.iter().map(|(s, _)| s.name.as_str()).collect();
        assert_eq!(names, ["Team", "Docs"]);
        let root = std::fs::canonicalize(&shared).unwrap();
        assert_eq!(mounted[0].1, root.join("Team"));
        assert!(!mounted[1].0.write);
    }

    #[test]
    fn shared_folders_are_mounted_as_rast_shows_them() {
        let dir = tempfile::tempdir().unwrap();
        let code = launcher(dir.path());
        let home = Home {
            name: "alice".into(),
            path: dir.path().join("homes/alice"),
            uid: 993,
            gid: 980,
        };
        let shares = vec![
            (
                share("Team files", "Team files", true),
                PathBuf::from("/data/shared/Team files"),
            ),
            (
                share("Docs", "docs-2", false),
                PathBuf::from("/data/shared/docs-2"),
            ),
        ];
        let made = code.prepare_dir(7, &home, &shares).unwrap();
        let file: Value = serde_json::from_str(
            &std::fs::read_to_string(made.join("workspace").join(WORKSPACE_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            file,
            json!({
                "folders": [
                    {"name": "Home", "path": "/home/alice"},
                    {"name": "Team files", "path": "/shared/Team files"},
                    {"name": "Docs", "path": "/shared/Docs"},
                ],
                "settings": {"files.readonlyInclude": {"/shared/Docs/**": true}},
            })
        );
        let run: Vec<String> = run_args(RunSpec {
            program: &CODE,
            kvm_group: None,
            container: "rast-code-7",
            owner: 7,
            version: "4.96.4",
            home: &home,
            dir: &made,
            package: Path::new("/data/packages/runtimes/code-server/4.96.4"),
            remote_storage: false,
            adb_relay: false,
            runtimes: None,
            network: false,
            limits: Limits {
                memory_mb: Some(3072),
                cpus: Some(2),
            },
            shares: &shares,
            cli: &[],
            server_mysql: None,
            image: "rast-shell:123",
        })
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
        assert!(run.contains(
            &"type=bind,source=/data/shared/Team files,target=/shared/Team files".to_string()
        ));
        assert!(run.contains(
            &"type=bind,source=/data/shared/docs-2,target=/shared/Docs,readonly".to_string()
        ));
        assert!(run.contains(&format!(
            "type=bind,source={},target=/rast,readonly",
            made.join("workspace").display()
        )));
        let label = run
            .iter()
            .find_map(|a| a.strip_prefix("rast.code.shares="))
            .unwrap();
        assert_eq!(
            decode_shares(label),
            shares.iter().map(|(s, _)| s.clone()).collect::<Vec<_>>()
        );
        // Nothing else of the server: home, identity, package, socket,
        // workspace file and the shared folders.
        let sources: Vec<&String> = run
            .iter()
            .zip(run.iter().skip(1))
            .filter(|(flag, _)| *flag == "--mount")
            .map(|(_, value)| value)
            .collect();
        assert_eq!(sources.len(), 8);
    }

    #[test]
    fn listed_containers_keep_their_shared_folders() {
        let label = encode_shares(&[share("Team", "Team", true)]);
        let listed = parse_listed(&format!("7\trunning\t4.96.4\t{label}")).unwrap();
        assert_eq!((listed.owner, listed.running), (7, true));
        assert_eq!(listed.version, "4.96.4");
        assert_eq!(listed.shares, [share("Team", "Team", true)]);
        // Containers from before shared folders: no label.
        let old = parse_listed("8\texited\t4.96.4\t").unwrap();
        assert!(!old.running && old.shares.is_empty());
        assert!(parse_listed("nobody\trunning").is_none());
    }

    #[test]
    fn a_workspace_goes_on_only_with_the_shared_folders_it_may_use() {
        let team_rw = share("Team", "Team", true);
        let team_ro = share("Team", "Team", false);
        let docs = share("Docs", "Docs", false);
        assert!(still_allowed(&[], &[]));
        // Given more, or the same: it goes on.
        assert!(still_allowed(
            std::slice::from_ref(&team_ro),
            &[team_rw.clone(), docs.clone()]
        ));
        assert!(still_allowed(
            std::slice::from_ref(&team_rw),
            std::slice::from_ref(&team_rw)
        ));
        // Renamed: the same folder.
        assert!(still_allowed(
            std::slice::from_ref(&team_rw),
            &[share("New name", "Team", true)]
        ));
        // Lost, or read-only now: it stops.
        assert!(!still_allowed(
            &[team_rw.clone(), docs.clone()],
            std::slice::from_ref(&team_rw)
        ));
        assert!(!still_allowed(&[team_rw], &[team_ro]));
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
            remote_storage: false,
            adb_relay: false,
            runtimes: None,
            network: true,
            limits: Limits {
                memory_mb: Some(5120),
                cpus: Some(6),
            },
            shares: &[],
            cli: &[],
            server_mysql: None,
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
        // What administrators chose for it in Control Panel → Apps.
        assert_eq!(after("--memory"), "5120m");
        assert_eq!(after("--cpus"), "6");
        assert_eq!(after("--cap-drop"), "ALL");
        assert_eq!(after("--security-opt"), "no-new-privileges");
        assert_eq!(after("--user"), "993:980");
        // No limit on processes, nor a size for /tmp, as for VS Code.
        assert!(!run.iter().any(|a| a == "--pids-limit"), "{run:?}");
        assert_eq!(after("--tmpfs"), "/tmp:rw,exec,nosuid,nodev,mode=1777");
        assert_eq!(PHONE.limits, Limits::NONE);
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
    fn only_phpmyadmin_sees_the_way_to_the_servers_mysql() {
        let dir = tempfile::tempdir().unwrap();
        let mut code = launcher(dir.path());
        let made = crate::server_mysql::phpmyadmin::folder(&code.data_dir, 7);
        std::fs::create_dir_all(&made).unwrap();
        let meta = std::fs::metadata(&made).unwrap();
        let home = Home {
            name: "alice".into(),
            path: dir.path().join("homes/alice"),
            uid: meta.uid(),
            gid: meta.gid(),
        };
        assert_eq!(code.server_mysql_dir(7, &home), None);
        code.program = &PHPMYADMIN;
        assert_eq!(code.server_mysql_dir(7, &home), Some(made.clone()));
        // RAST made none: no administrator's.
        assert_eq!(code.server_mysql_dir(8, &home), None);
        // Someone else's folder, or a link in its place.
        let other = Home {
            uid: meta.uid() + 1,
            name: home.name.clone(),
            path: home.path.clone(),
            gid: home.gid,
        };
        assert_eq!(code.server_mysql_dir(7, &other), None);
        std::os::unix::fs::symlink(&made, made.with_file_name("9")).unwrap();
        assert_eq!(code.server_mysql_dir(9, &home), None);

        let run = run_args(RunSpec {
            program: &PHPMYADMIN,
            kvm_group: None,
            container: "rast-phpmyadmin-7",
            owner: 7,
            version: "5.2.3.1",
            home: &home,
            dir: Path::new("/run/rast/phpmyadmin/7"),
            package: Path::new("/data/packages/runtimes/phpmyadmin/5.2.3.1"),
            remote_storage: false,
            adb_relay: false,
            runtimes: None,
            network: true,
            limits: Limits::NONE,
            shares: &[],
            cli: &[],
            server_mysql: Some(&made),
            image: "rast-shell:123",
        });
        let wanted = format!(
            "type=bind,source={},target=/run/mysqld,readonly",
            made.display()
        );
        assert!(run.iter().any(|a| a.to_string_lossy() == wanted), "{run:?}");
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
