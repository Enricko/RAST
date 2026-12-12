//! Docker Engine as a server component: what the Docker app needs on the
//! server, added by an administrator with one click in App Center (its own
//! tile, the Docker app's page, or Install on the Docker app).
//!
//! * Three parts: Docker Engine, the Docker Compose v2 plugin (`docker
//!   compose`) and `rast-worker.service`, the only part of RAST that talks to
//!   Docker. Whatever is there already is kept; only what is missing is
//!   added.
//! * The root terminal helper writes [`SCRIPT`] and the worker's unit to
//!   [`SETUP_DIR`] and runs the script in a systemd unit of its own
//!   ([`UNIT`]), like the other components: a job follows the unit and
//!   shows its last line as progress.
//! * The script picks the source by distribution: Ubuntu's archive
//!   (`docker.io`, `docker-compose-v2`) when it has both, else Docker's own
//!   repository (Debian, Fedora, the RHEL family, Ubuntu without them);
//!   openSUSE and Arch use their own packages.
//! * The web server still never touches the Docker socket: the script adds
//!   `rast-worker` (not `rast`) to the `docker` group, writes the worker's
//!   unit and peer-uid drop-in as the installer does, and turns
//!   `docker_enabled` on in the configuration. RAST reads that setting at
//!   startup, so when it was off RAST restarts a few seconds after the job.

use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{json, Value};

use super::components::{
    helper_error, run_unit, unit_error_line, ComponentView, PartView, RUNNING,
};
use crate::{
    auth::AuthUser,
    config::Config,
    error::{AppError, AppResult},
    hardware::distro::{self, Flavor},
    jobs::{JobContext, JobSpec},
    state::AppState,
    terminal::TerminalClient,
};

/// The component's id (`component:docker` in App Center).
pub const ID: &str = "docker";
/// The unit the install runs in.
pub const UNIT: &str = "rast-component-docker";
/// Where the helper puts the script and the worker unit (root only).
pub const SETUP_DIR: &str = "/run/rast-docker-setup";
/// The install script (see the file for what it does).
pub const SCRIPT: &str = include_str!("docker_engine.sh");
/// The worker's unit, as the installer writes it.
pub const WORKER_UNIT: &str = include_str!("../../deploy/rast-worker.service");

const SCRIPT_END: &str = "RAST_DOCKER_SETUP_SCRIPT_END";
const UNIT_END: &str = "RAST_DOCKER_SETUP_UNIT_END";
/// RAST restarts this long after the job ends (the job's end is saved and
/// shown first).
const RESTART_AFTER_SECS: u32 = 8;

#[cfg(test)]
const DEFAULT_CONFIG: &str = "/etc/rast/rast.toml";
const BIN_DIRS: &[&str] = &[
    "/usr/bin",
    "/usr/sbin",
    "/usr/local/bin",
    "/usr/local/sbin",
    "/bin",
    "/sbin",
];
/// Where Docker CLI plugins live (distributions and Docker's packages).
const PLUGIN_DIRS: &[&str] = &[
    "/usr/libexec/docker/cli-plugins",
    "/usr/lib/docker/cli-plugins",
    "/usr/local/libexec/docker/cli-plugins",
    "/usr/local/lib/docker/cli-plugins",
];

/// What of Docker is on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parts {
    pub engine: bool,
    pub compose: bool,
    pub worker: bool,
}

impl Parts {
    pub fn read(cfg: &Config) -> Self {
        Self::read_in(cfg, Path::new("/"))
    }

    fn read_in(cfg: &Config, root: &Path) -> Self {
        let under = |path: &str| root.join(path.trim_start_matches('/'));
        let program = |name: &str| BIN_DIRS.iter().any(|dir| under(dir).join(name).is_file());
        Self {
            engine: program("docker") && program("dockerd"),
            compose: PLUGIN_DIRS
                .iter()
                .any(|dir| under(dir).join("docker-compose").is_file()),
            worker: cfg.docker_enabled && cfg.worker_socket.exists(),
        }
    }

    pub fn all(self) -> bool {
        self.engine && self.compose && self.worker
    }

    fn missing(self) -> Vec<&'static str> {
        [
            (self.engine, "Docker Engine"),
            (self.compose, "Docker Compose v2"),
            (self.worker, "rast-worker.service"),
        ]
        .into_iter()
        .filter(|(there, _)| !there)
        .map(|(_, name)| name)
        .collect()
    }
}

/// Whether the Docker app has all it needs.
pub fn ready(cfg: &Config) -> bool {
    Parts::read(cfg).all()
}

/// The running install's job, if any.
pub fn running_job() -> Option<String> {
    super::components::running_job(ID)
}

/// Where Install gets Docker on this server, in App Center's words.
fn source(flavor: Option<Flavor>) -> String {
    match flavor {
        Some(Flavor::Ubuntu) => "Ubuntu's archive (docker.io, docker-compose-v2), or Docker's own apt repository when Ubuntu has no docker-compose-v2".into(),
        Some(Flavor::Debian) => "Docker's own apt repository (docker-ce, docker-compose-plugin), signed by Docker".into(),
        Some(Flavor::Fedora) | Some(Flavor::El) => "Docker's own dnf repository (docker-ce, docker-compose-plugin), signed by Docker".into(),
        Some(Flavor::Opensuse) => "openSUSE's repositories (docker, docker-compose), with zypper".into(),
        Some(Flavor::Arch) => "Arch's repositories (docker, docker-compose), with pacman".into(),
        None => "Not available on this distribution: install Docker Engine and its compose plugin by hand, then Install again to set up the worker".into(),
    }
}

fn flavor() -> (Option<Flavor>, Option<String>) {
    let os = distro::read_os_release(Path::new("/"));
    let flavor = distro::classify(&os.info()).map(|(_, flavor)| flavor);
    (flavor, os.id)
}

/// The Docker component for App Center's list.
pub async fn view(state: &AppState, user: &AuthUser) -> ComponentView {
    let parts = Parts::read(&state.config);
    let count = [parts.engine, parts.compose, parts.worker]
        .iter()
        .filter(|p| **p)
        .count();
    let version = if parts.engine {
        docker_version().await
    } else {
        None
    };
    ComponentView {
        id: ID,
        name: "Docker Engine",
        summary: "Runs the Docker app's containers and Compose apps",
        about: "Docker Engine runs containers, and the Compose v2 plugin (docker compose) runs the Docker app's Compose apps. Install adds whatever of them is missing and sets up rast-worker.service, the only part of RAST that talks to Docker; the web server itself never touches the Docker socket. RAST restarts once afterwards to turn the Docker app on.",
        used_by: "Docker app",
        parts: vec![
            PartView {
                id: "engine",
                label: "Docker Engine: runs containers (docker.service)",
                installed: parts.engine,
            },
            PartView {
                id: "compose",
                label: "Docker Compose v2: the docker compose plugin",
                installed: parts.compose,
            },
            PartView {
                id: "worker",
                label: "rast-worker.service: RAST's Docker worker",
                installed: parts.worker,
            },
        ],
        installed: match count {
            3 => "all",
            0 => "none",
            _ => "some",
        },
        version,
        packages: parts.missing(),
        can_install: user.is_admin(),
        job_id: running_job(),
        publisher: Some("Docker"),
        from: Some(source(flavor().0)),
    }
}

/// `docker --version` → `27.5.1`.
async fn docker_version() -> Option<String> {
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("docker")
            .arg("--version")
            .env("DOCKER_CONFIG", "/nonexistent")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    parse_version(&String::from_utf8_lossy(&output.stdout))
}

fn parse_version(text: &str) -> Option<String> {
    let rest = text.trim().strip_prefix("Docker version ")?;
    let version = rest.split([',', ' ']).next()?.trim();
    (!version.is_empty()).then(|| version.to_string())
}

/// A path that goes into the root script as it is: absolute, plain
/// characters, no `..`.
fn plain_path(path: &Path) -> Option<String> {
    let text = path.to_str()?;
    let plain = text.starts_with('/')
        && text.len() <= 200
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-".contains(&b))
        && !text.split('/').any(|part| part == "..");
    plain
        .then(|| text.trim_end_matches('/').to_string())
        .filter(|t| !t.is_empty())
}

fn plain_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 32
        && token
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
}

/// The script's arguments (see `docker_engine.sh`).
fn script_args(
    cfg: &Config,
    flavor: Option<Flavor>,
    os_id: Option<&str>,
    server_uid: u32,
) -> AppResult<Vec<String>> {
    let config = cfg.loaded_from.as_deref().ok_or_else(|| {
        AppError::unavailable(
            "RAST runs without a configuration file, so App Center cannot turn the Docker app on; create /etc/rast/rast.toml (see docs/CONFIGURATION.md), restart RAST and Install again",
        )
    })?;
    let unusual = |what: &str| {
        AppError::unavailable(format!(
            "{what} has characters App Center does not pass to a root script; set up Docker by hand (docs/INSTALL.md)"
        ))
    };
    let config = plain_path(config).ok_or_else(|| unusual("The configuration file's path"))?;
    let data_dir = plain_path(&cfg.data_dir).ok_or_else(|| unusual("The data directory's path"))?;
    let socket =
        plain_path(&cfg.worker_socket).ok_or_else(|| unusual("The worker socket's path"))?;
    let os_id = os_id.filter(|id| plain_token(id)).unwrap_or("linux");
    Ok(vec![
        flavor.map_or("unknown", Flavor::as_str).to_string(),
        os_id.to_string(),
        server_uid.to_string(),
        config,
        data_dir,
        socket,
    ])
}

/// The root script: writes the install script and the worker unit, then
/// starts the script in [`UNIT`].
fn start_script(args: &[String]) -> String {
    format!(
        "set -e\numask 077\nrm -rf {SETUP_DIR}\ninstall -d -m 0700 {SETUP_DIR}\n\
         cat > {SETUP_DIR}/setup.sh <<'{SCRIPT_END}'\n{SCRIPT}{script_nl}{SCRIPT_END}\n\
         cat > {SETUP_DIR}/rast-worker.service <<'{UNIT_END}'\n{WORKER_UNIT}{unit_nl}{UNIT_END}\n\
         exec systemd-run --quiet --collect --service-type=exec --unit={UNIT} \
         --description='RAST: install Docker' --setenv=DEBIAN_FRONTEND=noninteractive \
         --setenv=LC_ALL=C.UTF-8 --property=TimeoutStopSec=600 -- /bin/sh {SETUP_DIR}/setup.sh {args}\n",
        script_nl = if SCRIPT.ends_with('\n') { "" } else { "\n" },
        unit_nl = if WORKER_UNIT.ends_with('\n') { "" } else { "\n" },
        args = args.join(" "),
    )
}

/// The root command that restarts RAST a few seconds from now.
fn restart_script() -> String {
    format!(
        "exec systemd-run --quiet --collect --on-active={RESTART_AFTER_SECS} \
         --description='RAST: restart to turn on the Docker app' /bin/systemctl restart rast.service"
    )
}

/// Whether the environment turns the Docker app off (it wins over the file).
fn env_turns_docker_off() -> bool {
    std::env::var("RAST_DOCKER_ENABLED").is_ok_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        )
    })
}

/// Start adding what Docker is missing → the job's id.
pub async fn install(state: &AppState, user: &AuthUser) -> AppResult<String> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "Docker Engine is installed by administrators",
        ));
    }
    if Parts::read(&state.config).all() {
        return Err(AppError::conflict("Docker is installed already"));
    }
    if env_turns_docker_off() {
        return Err(AppError::unavailable(
            "RAST_DOCKER_ENABLED=false in RAST's environment (/etc/rast/rast.env) turns the Docker app off; remove it, restart RAST and Install again",
        ));
    }
    let (flavor, os_id) = flavor();
    // SAFETY: geteuid never fails.
    let server_uid = unsafe { libc::geteuid() };
    let args = script_args(&state.config, flavor, os_id.as_deref(), server_uid)?;
    {
        let mut running = RUNNING
            .lock()
            .map_err(|_| AppError::internal("install state"))?;
        if running.is_some() {
            return Err(AppError::conflict(
                "Another server component is being installed; try again when it is done",
            ));
        }
        *running = Some((ID.to_string(), String::new()));
    }
    let actor = user.clone();
    let restart = !state.config.docker_enabled;
    let job_state = state.clone();
    let spec = JobSpec::new("package.component", move |ctx: JobContext| async move {
        let result = run_install(&ctx, &actor, &job_state, &args, restart).await;
        if let Ok(mut running) = RUNNING.lock() {
            *running = None;
        }
        job_state.docker.request_reconcile();
        job_state.events.publish(
            "package.changed",
            json!({"packageId": format!("component:{ID}"), "reason": if result.is_ok() { "installed" } else { "failed" }}),
        );
        result
    })
    .actor(user)
    .message("Installing Docker");
    let job_id = match state.jobs.submit(spec).await {
        Ok(job_id) => job_id,
        Err(error) => {
            if let Ok(mut running) = RUNNING.lock() {
                *running = None;
            }
            return Err(error);
        }
    };
    if let Ok(mut running) = RUNNING.lock() {
        if let Some((_, job)) = running.as_mut() {
            if job.is_empty() {
                job.clone_from(&job_id);
            }
        }
    }
    state.events.publish(
        "package.changed",
        json!({"packageId": format!("component:{ID}"), "reason": "queued", "jobId": job_id}),
    );
    Ok(job_id)
}

async fn run_install(
    ctx: &JobContext,
    user: &AuthUser,
    state: &AppState,
    args: &[String],
    restart: bool,
) -> Result<Value, AppError> {
    let script = start_script(args);
    run_unit(
        ctx,
        user,
        UNIT,
        &script,
        "Docker Engine, Compose and rast-worker".into(),
        "Docker",
    )
    .await?;
    let parts = Parts::read(&state.config);
    // The configuration is read again when RAST restarts; the socket shows
    // the worker is up now.
    let worker_up = state.config.worker_socket.exists();
    if !(parts.engine && parts.compose && worker_up) {
        let said = unit_error_line(user, UNIT).await;
        let mut missing = parts.missing();
        if worker_up {
            missing.retain(|m| *m != "rast-worker.service");
        }
        return Err(AppError::unavailable(format!(
            "Docker is not ready ({} missing): {said}",
            missing.join(", ")
        )));
    }
    let message = if restart {
        let client = TerminalClient::default();
        let account = user.username.to_ascii_lowercase();
        let scheduled = client
            .run(user.id, &account, &restart_script(), 30)
            .await
            .map_err(helper_error)?;
        if scheduled.exit_code != Some(0) {
            return Err(AppError::unavailable(
                "Docker is installed, but RAST could not restart itself; run `sudo systemctl restart rast.service` to turn the Docker app on",
            ));
        }
        "Docker is installed. RAST restarts in a few seconds to turn the Docker app on."
    } else {
        "Docker is installed and the Docker app is ready."
    };
    ctx.progress(1, 1, message).await;
    Ok(json!({ "component": ID, "message": message, "restarting": restart }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config(dir: &Path) -> Config {
        let mut cfg =
            Config::from_parts(None, crate::config::FileConfig::default(), |_| None).unwrap();
        cfg.data_dir = dir.join("data");
        cfg.worker_socket = dir.join("run/worker.sock");
        cfg.loaded_from = Some(PathBuf::from(DEFAULT_CONFIG));
        cfg
    }

    #[test]
    fn versions_come_out_of_docker_version() {
        assert_eq!(
            parse_version("Docker version 27.5.1, build 9f9e405\n").as_deref(),
            Some("27.5.1")
        );
        assert_eq!(
            parse_version("Docker version 26.1.3+dfsg1, build b72abbb").as_deref(),
            Some("26.1.3+dfsg1")
        );
        assert_eq!(parse_version("podman version 5"), None);
    }

    #[test]
    fn only_plain_paths_reach_the_root_script() {
        assert_eq!(
            plain_path(Path::new("/etc/rast/rast.toml")).as_deref(),
            Some("/etc/rast/rast.toml")
        );
        assert_eq!(
            plain_path(Path::new("/var/lib/rast/")).as_deref(),
            Some("/var/lib/rast")
        );
        for bad in [
            "relative/rast.toml",
            "/etc/rast/$(id).toml",
            "/etc/rast/a b.toml",
            "/etc/rast/../shadow",
            "/etc/rast/'x'",
            "/",
        ] {
            assert_eq!(plain_path(Path::new(bad)), None, "{bad}");
        }
    }

    #[test]
    fn the_script_gets_six_plain_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = test_config(dir.path());
        let args = script_args(&cfg, Some(Flavor::Ubuntu), Some("ubuntu"), 998).unwrap();
        assert_eq!(args.len(), 6);
        assert_eq!(args[0], "ubuntu");
        assert_eq!(args[1], "ubuntu");
        assert_eq!(args[2], "998");
        assert_eq!(args[3], DEFAULT_CONFIG);
        // An odd os-release ID is not passed on.
        let args = script_args(&cfg, None, Some("x;reboot"), 1).unwrap();
        assert_eq!((args[0].as_str(), args[1].as_str()), ("unknown", "linux"));
        // Without a configuration file there is nothing to turn on.
        let mut bare = cfg.clone();
        bare.loaded_from = None;
        assert!(script_args(&bare, None, None, 1).is_err());
    }

    #[test]
    fn the_start_script_writes_both_files_whole_and_starts_the_unit() {
        let args: Vec<String> = [
            "debian",
            "debian",
            "998",
            "/etc/rast/rast.toml",
            "/var/lib/rast",
            "/run/rast/worker.sock",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let script = start_script(&args);
        // The heredoc ends cannot appear inside what they wrap.
        for end in [SCRIPT_END, UNIT_END] {
            assert!(!SCRIPT.contains(end) && !WORKER_UNIT.contains(end));
            assert_eq!(script.matches(&format!("\n{end}\n")).count(), 1, "{end}");
        }
        assert!(script.contains(&format!("<<'{SCRIPT_END}'\n{SCRIPT}")));
        assert!(script.contains("ConditionPathExists=/var/run/docker.sock"));
        assert!(script.ends_with(
            "-- /bin/sh /run/rast-docker-setup/setup.sh debian debian 998 /etc/rast/rast.toml /var/lib/rast /run/rast/worker.sock\n"
        ));
        assert!(script.contains("--unit=rast-component-docker"));
        // It fits the helper's request line with room to spare.
        assert!(
            script.len() < crate::terminal::MAX_LINE / 2,
            "{}",
            script.len()
        );
    }

    #[test]
    fn the_install_script_keeps_the_security_model() {
        // The worker, never the web server, joins the docker group.
        assert!(SCRIPT.contains("usermod -aG docker rast-worker"));
        assert!(!SCRIPT.contains("usermod -aG docker rast\n"));
        assert!(!SCRIPT.contains("-aG docker rast "));
        // Packages only from the distribution or Docker's own repositories.
        for line in SCRIPT.lines().filter(|l| l.contains("https://")) {
            assert!(
                line.contains("https://download.docker.com/linux/")
                    || line.trim_start().starts_with('#'),
                "{line}"
            );
        }
        // Nothing is removed.
        for word in [
            "apt-get remove",
            "apt-get purge",
            "dnf remove",
            "zypper remove",
            "pacman -R",
        ] {
            assert!(!SCRIPT.contains(word), "{word}");
        }
        // The restart only restarts RAST.
        assert!(restart_script().ends_with("/bin/systemctl restart rast.service"));
    }

    #[test]
    fn parts_are_read_from_the_files_docker_installs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let mut cfg = test_config(dir.path());
        let parts = Parts::read_in(&cfg, &root);
        assert_eq!(
            parts.missing(),
            ["Docker Engine", "Docker Compose v2", "rast-worker.service"]
        );
        for file in [
            "usr/bin/docker",
            "usr/bin/dockerd",
            "usr/libexec/docker/cli-plugins/docker-compose",
        ] {
            let path = root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"").unwrap();
        }
        let parts = Parts::read_in(&cfg, &root);
        assert!(parts.engine && parts.compose && !parts.worker);
        std::fs::create_dir_all(cfg.worker_socket.parent().unwrap()).unwrap();
        std::fs::write(&cfg.worker_socket, b"").unwrap();
        // The worker counts once the Docker app is turned on.
        cfg.docker_enabled = false;
        assert!(!Parts::read_in(&cfg, &root).worker);
        cfg.docker_enabled = true;
        assert!(Parts::read_in(&cfg, &root).all());
    }
}
