//! What runs beside a web app as long as the app does ([`Service`]): its
//! database, say. Each is a container of a public image, run as RAST's own
//! user without capabilities, in a network of the app's own that leads
//! nowhere else: the app's containers find it there by its name, and nobody
//! else does. It has no way out to the internet, and its data is in the
//! app's folder.
//!
//! One made otherwise than it should be now is replaced, and its data
//! stays. The one before waits, stopped, until the new one is ready, and
//! comes back when it is not.

use super::*;
use crate::studio::containers::{service_dir, Beside, Service, SERVICE_TIMEOUT, SHARE_MOUNT};

/// Its name, as the app's containers find it.
const LABEL_SERVICE: &str = "rast.web.service";
/// What it was made with ([`Service::digest`]).
const LABEL_SPEC: &str = "rast.web.spec";
/// How long it gets to write down what it has, in seconds.
const GRACE: u32 = 60;
/// How often it is asked whether it is ready.
const STEP: Duration = Duration::from_millis(500);
/// How long one that nobody can ask has to run to count as ready.
const SETTLES: Duration = Duration::from_secs(3);
/// Shared memory: PostgreSQL's processes work together in it, and Docker's
/// 64 MB are too little for a large query.
const SHARED_MEMORY: &str = "256m";
/// How many lines of what one printed go with why it is not up.
const LAST_LINES: u32 = 80;

pub(super) fn service_container(app: &str, name: &str) -> String {
    format!("rast-web-{app}-s-{name}")
}

/// The network of an app's own.
fn app_network(app: &str) -> String {
    format!("rast-web-{app}")
}

/// Its folders, and who owns them: whoever owns the app's.
struct Kept {
    data: PathBuf,
    share: PathBuf,
    uid: u32,
    gid: u32,
}

fn kept(data_dir: &Path, app: &str, name: &str) -> Result<Kept, Refusal> {
    if !valid_app(app) || !valid_part(name) {
        return Err(Refusal::new("invalid", "not a web app's service"));
    }
    if data_dir.to_string_lossy().contains(',') {
        return Err(unavailable("RAST's data folder has a comma in its path"));
    }
    let of = |dir: &Path| {
        let meta = std::fs::symlink_metadata(dir).ok()?;
        let plain = meta.file_type().is_dir() && meta.uid() != 0 && meta.gid() != 0;
        plain.then(|| (meta.uid(), meta.gid()))
    };
    let base = service_dir(data_dir, app, name);
    let (data, share) = (base.join("data"), base.join("share"));
    let owner = of(&app_dir(data_dir, app).join("data"))
        .filter(|owner| of(&data) == Some(*owner) && of(&share) == Some(*owner));
    let (uid, gid) = owner.ok_or_else(|| unavailable("the service's folder cannot be used"))?;
    Ok(Kept {
        data,
        share,
        uid,
        gid,
    })
}

/// `docker run …` for a service.
fn service_args(
    (app, name, service): (&str, &str, &Service),
    data_dir: &Path,
    kept: &Kept,
    host: Host,
) -> Vec<OsString> {
    let mut run = args(&[
        "run",
        "--detach",
        "--name",
        &service_container(app, name),
        "--label",
        &format!("{LABEL}=service"),
        "--label",
        &format!("{LABEL_APP}={app}"),
        "--label",
        &format!("{LABEL_SERVICE}={name}"),
        "--label",
        &format!("{LABEL_SPEC}={}", service.digest()),
        "--label",
        &format!("{LABEL_DATA}={}", data_dir.display()),
        "--hostname",
        name,
        "--network",
        &app_network(app),
        "--network-alias",
        name,
        "--user",
        &format!("{}:{}", kept.uid, kept.gid),
        "--tmpfs",
        "/tmp:rw,exec,nosuid,nodev,mode=1777",
        "--shm-size",
        SHARED_MEMORY,
        "--cap-drop",
        "ALL",
        "--security-opt",
        "no-new-privileges",
        "--init",
        "--restart",
        "unless-stopped",
        "--log-driver",
        "local",
        "--log-opt",
        "max-size=5m",
        "--log-opt",
        "max-file=2",
        "-e",
        "HOME=/tmp",
    ]);
    let limits = service.limits.on_with_min(host, MIN_WEB_APP_MEMORY_MB);
    if let Some(memory) = limits.memory_mb {
        let size = format!("{memory}m");
        run.extend(args(&["--memory", &size, "--memory-swap", &size]));
    }
    if let Some(cpus) = limits.cpus {
        run.extend(args(&["--cpus", &cpus.to_string()]));
    }
    for name in service.env.keys() {
        run.extend(args(&["-e", name]));
    }
    let mut mounts = vec![mount(&kept.share, Path::new(SHARE_MOUNT), false)];
    if !service.data.is_empty() {
        mounts.push(mount(&kept.data, Path::new(&service.data), false));
    }
    for value in mounts {
        run.push("--mount".into());
        run.push(value);
    }
    run.push((&service.image).into());
    run.extend(service.command.iter().map(OsString::from));
    run
}

/// A service's container, as RAST makes it: what a shell may open in.
pub(super) fn expected(data_dir: &Path, app: &str, name: &str) -> Result<Expected, Refusal> {
    Ok(as_made(data_dir, app, name, kept(data_dir, app, name)?))
}

fn as_made(data_dir: &Path, app: &str, name: &str, kept: Kept) -> Expected {
    Expected {
        name: service_container(app, name),
        labels: vec![
            (LABEL, "service".into()),
            (LABEL_APP, app.into()),
            (LABEL_SERVICE, name.into()),
            (LABEL_DATA, data_dir.to_string_lossy().into_owned()),
        ],
        network: app_network(app),
        user: format!("{}:{}", kept.uid, kept.gid),
        mounts: vec![(kept.data, true), (kept.share, true)],
    }
}

/// How a service's container is, from [`STATE_FORMAT`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct State {
    running: bool,
    restarts: u32,
    spec: String,
}

const STATE_FORMAT: &str =
    "{{.State.Running}}\t{{.RestartCount}}\t{{index .Config.Labels \"rast.web.spec\"}}";

fn parse_state(text: &str) -> Option<State> {
    let mut parts = text.trim_end_matches('\n').split('\t');
    Some(State {
        running: parts.next()? == "true",
        restarts: parts.next()?.parse().ok()?,
        spec: parts.next()?.to_string(),
    })
}

/// A line of what runs beside apps: its container's name, and what RAST is
/// told of it.
fn parse_beside(line: &str) -> Option<(String, Beside)> {
    let mut parts = line.split('\t');
    let container = parts.next()?.trim_start_matches('/').to_string();
    let beside = Beside {
        app: parts.next().filter(|app| valid_app(app))?.to_string(),
        name: parts.next().filter(|name| valid_part(name))?.to_string(),
        image: parts.next()?.to_string(),
        running: parts.next()? == "true",
        restarts: parts.next()?.parse().ok()?,
        code: parts.next()?.trim().parse().ok()?,
    };
    Some((container, beside))
}

/// Small networks for when Docker has given away all it picks from itself:
/// none that overlaps one this server has a way to (`/proc/net/route`), and
/// another one first for each app.
fn spare_networks(app: &str, routes: &str) -> Vec<String> {
    const BASE: u32 = u32::from_be_bytes([10, 213, 0, 0]);
    const MASK: u32 = !15;
    let hex = |text: &str| u32::from_str_radix(text, 16).ok().map(u32::swap_bytes);
    let taken: Vec<(u32, u32)> = routes
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace().skip(1);
            let to = hex(words.next()?)?;
            let mask = hex(words.nth(5)?)?;
            // The way to everywhere else is no network of its own.
            (mask != 0).then_some((to, mask))
        })
        .collect();
    let first = app.bytes().fold(0u32, |sum, b| {
        sum.wrapping_mul(31).wrapping_add(u32::from(b))
    });
    (0..4096u32)
        .map(|n| BASE + (first.wrapping_add(n) % 4096) * 16)
        .filter(|net| {
            let clash = |(to, mask): &(u32, u32)| (net & mask) == *to || (to & MASK) == *net;
            !taken.iter().any(clash)
        })
        .take(20)
        .map(|net| format!("{}/28", std::net::Ipv4Addr::from(net)))
        .collect()
}

impl WebApps {
    /// The network of the app's own, if it has one: its containers join it.
    pub(super) async fn joins(&self, app: &str) -> Option<String> {
        let name = app_network(app);
        let words = ["network", "inspect", "--format", "{{.Id}}", &name];
        let seen = self.quick(&words).await.ok()?;
        seen.success.then_some(name)
    }

    async fn make_app_network(&self, app: &str) -> Result<(), Refusal> {
        if self.joins(app).await.is_some() {
            return Ok(());
        }
        let name = app_network(app);
        let make = async |subnet: Option<&str>| {
            let (label, of) = (format!("{LABEL}=app"), format!("{LABEL_APP}={app}"));
            let whose = format!("{LABEL_DATA}={}", self.data_dir.display());
            let mut words = vec!["network", "create", "--driver", "bridge", "--internal"];
            words.extend(["--label", &label, "--label", &of, "--label", &whose]);
            if let Some(subnet) = subnet {
                words.extend(["--subnet", subnet]);
            }
            words.push(&name);
            self.quick(&words).await
        };
        let mut made = make(None).await?;
        if !made.success && made.stderr.contains("address pool") {
            let routes = std::fs::read_to_string("/proc/net/route").unwrap_or_default();
            for subnet in spare_networks(app, &routes) {
                made = make(Some(&subnet)).await?;
                if made.success || !made.stderr.to_lowercase().contains("overlap") {
                    break;
                }
            }
        }
        // Two at once: the other one made it.
        if made.success || made.stderr.contains("already exists") {
            return Ok(());
        }
        Err(unavailable(format!(
            "could not make the app's network: {}",
            stderr_summary(&made)
        )))
    }

    async fn state_of(&self, container: &str) -> Result<Option<State>, Refusal> {
        let words = ["container", "inspect", "--format", STATE_FORMAT, container];
        let seen = self.quick(&words).await?;
        Ok(seen.success.then(|| parse_state(&seen.stdout)).flatten())
    }

    /// Run `service` beside the app, unless it runs already as it should
    /// ([`Request::Service`]).
    pub(super) async fn service(
        &self,
        app: &str,
        name: &str,
        service: &Service,
    ) -> Result<Value, Refusal> {
        let kept = kept(&self.data_dir, app, name)?;
        let invalid = |why: String| Refusal::new("invalid", why);
        service.check().map_err(invalid)?;
        let container = service_container(app, name);
        let was = self.state_of(&container).await?;
        if was.as_ref().is_some_and(|was| was.spec == service.digest()) {
            self.resize_container(&container, service.limits, Host::read())
                .await?;
            if !was.is_some_and(|was| was.running) {
                let started = self.quick(&["start", &container]).await?;
                if !started.success {
                    return Err(unavailable(stderr_summary(&started)));
                }
            }
            let ready = self.ready(&container, &service.ready).await?;
            return Ok(match ready {
                Ok(()) => json!({ "made": false }),
                Err(why) => self.not_ready(&container, why).await,
            });
        }
        self.pull(&service.image).await?;
        self.make_app_network(app).await?;
        let before = format!("{container}-before");
        if was.is_some() {
            let _ = self.quick(&["rm", "-f", "-v", &before]).await;
            self.stop_service(std::slice::from_ref(&container)).await;
            let renamed = self.quick(&["rename", &container, &before]).await?;
            if !renamed.success {
                return Err(unavailable(stderr_summary(&renamed)));
            }
        }
        let run = service_args((app, name, service), &self.data_dir, &kept, Host::read());
        let started = match self.run_with(run, &service.env, START).await {
            Ok((true, _)) => self.ready(&container, &service.ready).await,
            Ok((false, why)) => Ok(Err(why)),
            Err(refusal) => Err(refusal),
        };
        let answer = match started {
            Ok(Ok(())) => {
                if was.is_some() {
                    let _ = self.quick(&["rm", "-f", "-v", &before]).await;
                }
                tracing::info!(%app, service = name, image = %service.image, "runs beside a web app");
                return Ok(json!({ "made": true }));
            }
            Ok(Err(why)) => Ok(self.not_ready(&container, why).await),
            Err(refusal) => Err(refusal),
        };
        let _ = self.quick(&["rm", "-f", "-v", &container]).await;
        if was.is_some() {
            let _ = self.quick(&["rename", &before, &container]).await;
            let _ = self.quick(&["start", &container]).await;
        }
        answer
    }

    /// Why a service is not up, with what it printed last.
    async fn not_ready(&self, container: &str, why: String) -> Value {
        let said = self.lines_of(container, LAST_LINES).await;
        json!({ "ready": false, "error": why, "said": said.unwrap_or_default() })
    }

    /// Until the service says that it is ready. The inner error is why it is
    /// not.
    async fn ready(&self, container: &str, ask: &str) -> Result<Result<(), String>, Refusal> {
        let since = tokio::time::Instant::now();
        let mut restarts = None;
        loop {
            let now = self.state_of(container).await?;
            let Some(now) = now else {
                return Ok(Err("it is gone".into()));
            };
            if !now.running || now.restarts > *restarts.get_or_insert(now.restarts) {
                return Ok(Err("it stopped right after it started".into()));
            }
            let well = match ask {
                "" => since.elapsed() >= SETTLES,
                ask => {
                    let words = args(&["exec", container, "/bin/sh", "-c", ask]);
                    let asked = self.sandbox.docker(words, QUICK).await;
                    asked.is_ok_and(|answer| answer.success)
                }
            };
            if well {
                return Ok(Ok(()));
            }
            if since.elapsed() >= SERVICE_TIMEOUT {
                let minutes = SERVICE_TIMEOUT.as_secs() / 60;
                return Ok(Err(format!("it was not ready after {minutes} minutes")));
            }
            tokio::time::sleep(STEP).await;
        }
    }

    /// The containers beside an app, or beside every app, by their names.
    async fn beside(&self, app: Option<&str>) -> Result<Vec<(String, Beside)>, Refusal> {
        let whose = format!("label={LABEL_DATA}={}", self.data_dir.display());
        let service = format!("label={LABEL}=service");
        let of = app.map(|app| format!("label={LABEL_APP}={app}"));
        let mut words = vec!["ps", "-a", "-q", "--filter", &whose, "--filter", &service];
        if let Some(of) = &of {
            words.extend(["--filter", of]);
        }
        let ids = self.quick(&words).await?;
        if !ids.success {
            return Err(unavailable(stderr_summary(&ids)));
        }
        let ids: Vec<&str> = ids.stdout.split_whitespace().collect();
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let label = |name: &str| format!("{{{{index .Config.Labels \"{name}\"}}}}");
        let format = [
            "{{.Name}}",
            &label(LABEL_APP),
            &label(LABEL_SERVICE),
            "{{.Config.Image}}",
            "{{.State.Running}}",
            "{{.RestartCount}}",
            "{{.State.ExitCode}}",
        ]
        .join("\t");
        let mut words = vec!["container", "inspect", "--format", &format];
        words.extend(ids);
        // One that is gone since is left out.
        let seen = self.quick(&words).await?;
        Ok(seen.stdout.lines().filter_map(parse_beside).collect())
    }

    /// The containers of what runs beside the app.
    pub(super) async fn beside_names(&self, app: &str) -> Result<Vec<String>, Refusal> {
        let all = self.beside(Some(app)).await?;
        Ok(all.into_iter().map(|(container, _)| container).collect())
    }

    /// [`Request::Services`].
    pub(super) async fn services(&self, app: Option<&str>) -> Result<Value, Refusal> {
        let all = self.beside(app).await?;
        let shown = all
            .into_iter()
            .filter(|(container, one)| *container == service_container(&one.app, &one.name));
        let mut services: Vec<Beside> = shown.map(|(_, one)| one).collect();
        services.sort_by(|a, b| (&a.app, &a.name).cmp(&(&b.app, &b.name)));
        Ok(json!({ "services": services }))
    }

    async fn stop_service(&self, containers: &[String]) {
        let mut stop = args(&["stop", "-t", &GRACE.to_string()]);
        stop.extend(containers.iter().map(OsString::from));
        let wait = QUICK + Duration::from_secs(GRACE.into());
        let _ = self.sandbox.docker(stop, wait).await;
    }

    /// Stop and remove what runs beside the app, or one of it
    /// ([`Request::EndServices`]); with the last one goes their network.
    pub(super) async fn end_services(&self, app: &str, name: &str) -> Result<(), Refusal> {
        let all = self.beside(Some(app)).await?;
        let (ended, left): (Vec<_>, Vec<_>) = all
            .into_iter()
            .partition(|(_, one)| name.is_empty() || one.name == name);
        let ended: Vec<String> = ended.into_iter().map(|(container, _)| container).collect();
        if !ended.is_empty() {
            self.stop_service(&ended).await;
            let mut remove = args(&["rm", "-f", "-v"]);
            remove.extend(ended.iter().map(OsString::from));
            let _ = self.sandbox.docker(remove, QUICK).await;
            tracing::info!(%app, services = ended.len(), "ended what ran beside a web app");
        }
        // While a container of the app is in it, it stays; the next one that
        // ends takes it.
        if left.is_empty() && self.joins(app).await.is_some() {
            let _ = self.quick(&["network", "rm", &app_network(app)]).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "8b6a1f58-6a55-4f2b-9d5e-0a9a3f1f7c11";

    fn postgres() -> Service {
        Service {
            image: "postgres:18".into(),
            env: [("POSTGRES_PASSWORD".to_string(), "hunter2".to_string())].into(),
            data: "/var/lib/postgresql".into(),
            ready: "pg_isready -h 127.0.0.1".into(),
            limits: Limits {
                memory_mb: Some(1024),
                cpus: None,
            },
            ..Service::default()
        }
    }

    #[test]
    fn a_service_runs_apart_from_all_but_its_app() {
        let base = service_dir(Path::new("/d"), APP, "postgres");
        let kept = Kept {
            data: base.join("data"),
            share: base.join("share"),
            uid: 993,
            gid: 980,
        };
        let host = Host {
            memory_mb: 8192,
            cpus: 4,
        };
        let line = |service: &Service| {
            let of = (APP, "postgres", service);
            let run = service_args(of, Path::new("/d"), &kept, host);
            let words = run.into_iter().map(|a| a.to_string_lossy().into_owned());
            words.collect::<Vec<_>>().join(" ")
        };
        let run = line(&postgres());
        for part in [
            &format!("run --detach --name rast-web-{APP}-s-postgres"),
            "--label rast.web=service",
            "--label rast.web.service=postgres",
            "--label rast.web.data=/d",
            &format!("--network rast-web-{APP} --network-alias postgres"),
            "--user 993:980",
            "--cap-drop ALL",
            "--security-opt no-new-privileges",
            "--restart unless-stopped",
            "--memory 1024m",
            "-e POSTGRES_PASSWORD",
            &format!("type=bind,source=/d/webapps/{APP}/services/postgres/data,target=/var/lib/postgresql"),
            &format!("source=/d/webapps/{APP}/services/postgres/share,target=/rast"),
        ] {
            assert!(run.contains(part), "{part}: {run}");
        }
        assert!(run.ends_with(" postgres:18"), "{run}");
        // Neither reached from outside nor in the list of this server's
        // programs with its password.
        assert!(
            !run.contains("--publish") && !run.contains("hunter2"),
            "{run}"
        );
        let redis = Service {
            image: "redis:8-alpine".into(),
            command: vec!["redis-server".into(), "--appendonly".into(), "yes".into()],
            ..Service::default()
        };
        let run = line(&redis);
        assert!(run.ends_with("redis:8-alpine redis-server --appendonly yes"));
        assert!(!run.contains("/data,"), "it keeps nothing: {run}");
    }

    #[test]
    fn a_console_opens_only_in_a_service_rast_made() {
        let base = service_dir(Path::new("/d"), APP, "postgres");
        let kept = Kept {
            data: base.join("data"),
            share: base.join("share"),
            uid: 993,
            gid: 980,
        };
        let want = as_made(Path::new("/d"), APP, "postgres", kept);
        let mount = |name: &str| json!({"Type": "bind", "Source": base.join(name), "RW": true});
        let made = json!({
            "Config": {
                "User": "993:980",
                "Labels": {
                    "rast.web": "service", "rast.web.app": APP,
                    "rast.web.service": "postgres", "rast.web.data": "/d",
                },
            },
            "HostConfig": {
                "Privileged": false, "CapDrop": ["ALL"],
                "SecurityOpt": ["no-new-privileges"],
                "NetworkMode": format!("rast-web-{APP}"),
            },
            "Mounts": [mount("data"), mount("share")],
        });
        assert!(confined(&made, &want));
        for (pointer, value) in [
            ("/Config/Labels/rast.web.service", json!("redis")),
            ("/Config/Labels/rast.web", json!("1")),
            ("/HostConfig/NetworkMode", json!("rast-web")),
            ("/Mounts/0/Source", json!("/var/lib/rast")),
        ] {
            let mut found = made.clone();
            *found.pointer_mut(pointer).unwrap() = value.clone();
            assert!(!confined(&found, &want), "{pointer} = {value}");
        }
    }

    #[test]
    fn what_docker_says_of_a_service_is_read() {
        let state = parse_state("true\t2\tabc\n").unwrap();
        assert_eq!((state.running, state.restarts), (true, 2));
        assert_eq!(state.spec, "abc");
        assert_eq!(parse_state("").map(|_| ()), None);
        let line = format!("/rast-web-{APP}-s-redis\t{APP}\tredis\tredis:8-alpine\tfalse\t0\t137");
        let (container, one) = parse_beside(&line).unwrap();
        assert_eq!(container, service_container(APP, "redis"));
        assert_eq!((one.running, one.code), (false, 137));
        assert!(parse_beside("/x\tnot-an-app\tredis\ta\ttrue\t0\t0").is_none());
    }

    #[test]
    fn a_spare_network_overlaps_none_this_server_knows() {
        let none = spare_networks(APP, "Iface\tDestination\n");
        assert_eq!(none.len(), 20);
        assert!(none
            .iter()
            .all(|one| one.starts_with("10.213.") && one.ends_with("/28")));
        assert_ne!(none[0], spare_networks("another", "")[0]);
        // As /proc/net/route writes them: a VPN with all of 10.0.0.0/8, and
        // the way to everywhere.
        let all = "eth0\t00000000\t0100A8C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n";
        assert_eq!(spare_networks(APP, all).len(), 20);
        let vpn = "tun0\t0000000A\t00000000\t0001\t0\t0\t0\t000000FF\t0\t0\t0\n";
        assert!(spare_networks(APP, vpn).is_empty());
        // One of them alone.
        let first = none[0].trim_end_matches("/28");
        let first = u32::from(first.parse::<std::net::Ipv4Addr>().unwrap());
        let host = format!(
            "br-1\t{:08X}\t0\t1\t0\t0\t0\tF0FFFFFF\t0\t0\t0\n",
            first.swap_bytes()
        );
        assert!(!spare_networks(APP, &host).contains(&none[0]));
    }

    #[test]
    fn its_folders_are_the_apps() {
        let dir = tempfile::tempdir().unwrap();
        assert!(kept(dir.path(), APP, "../x").is_err());
        assert!(kept(dir.path(), "x", "postgres").is_err());
        // Nothing there yet.
        assert!(kept(dir.path(), APP, "postgres").is_err());
    }
}
