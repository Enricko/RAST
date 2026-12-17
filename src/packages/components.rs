//! Server components: parts of the operating system that RAST's apps use and
//! an administrator adds with one click, from App Center or the page that
//! needs them: LibreOffice (RAST AI shows Word, Excel and PowerPoint files
//! as pages), fail2ban and ufw (Control Panel → Security), and the CPU's
//! microcode (Security → Advanced).
//!
//! * Each component is a fixed list of Ubuntu packages, installed with apt
//!   from the server's own (signed) package sources; nothing else is ever
//!   passed to apt.
//! * The root terminal helper starts apt in a systemd unit of its own
//!   (`rast-component-<id>`), so a long download is not cut short and a
//!   restart of RAST does not stop it; a job follows the unit and shows
//!   apt's last line as its progress.
//! * Only administrators install them, and RAST never removes them.

use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    jobs::{JobContext, JobSpec},
    state::AppState,
    terminal::{TerminalClient, TerminalError},
};

/// How long an install may take (a slow mirror and a few hundred MB).
const INSTALL_LIMIT: Duration = Duration::from_secs(60 * 60);
const POLL_EVERY: Duration = Duration::from_secs(2);

/// One part of a component: what it is for, its package and how to tell it
/// is there.
struct Part {
    id: &'static str,
    label: &'static str,
    package: &'static str,
    /// The same part built without a desktop (`<package>-nogui`).
    headless: Option<&'static str>,
    /// There when the part is installed.
    marker: &'static str,
}

struct Component {
    id: &'static str,
    name: &'static str,
    summary: &'static str,
    about: &'static str,
    used_by: &'static str,
    parts: &'static [Part],
    /// The package that says which build is installed, and its headless one.
    core: (&'static str, &'static str),
    /// Fits this server (microcode: the CPU's maker).
    applies: fn() -> bool,
    /// The Control Panel → Security part that shows it (live while it
    /// installs).
    security_part: Option<&'static str>,
}

fn always() -> bool {
    true
}

fn cpu_vendor(vendor: &str) -> bool {
    std::fs::read_to_string("/proc/cpuinfo")
        .map(|info| {
            info.lines()
                .find(|line| line.starts_with("vendor_id"))
                .is_some_and(|line| line.contains(vendor))
        })
        .unwrap_or(false)
}

fn intel_cpu() -> bool {
    cpu_vendor("GenuineIntel")
}

fn amd_cpu() -> bool {
    cpu_vendor("AuthenticAMD")
}

const COMPONENTS: &[Component] = &[Component {
    id: "libreoffice",
    name: "LibreOffice",
    summary: "Shows Word, Excel and PowerPoint files as pages",
    about: "RAST AI turns Word, Excel, PowerPoint, OpenDocument and RTF files into pages with LibreOffice, in a locked unit without network or access to the server's files.",
    used_by: "RAST AI: documents as pages",
    parts: &[
        Part {
            id: "writer",
            label: "Writer: text documents (docx, doc, odt, rtf)",
            package: "libreoffice-writer",
            headless: Some("libreoffice-writer-nogui"),
            marker: "/usr/lib/libreoffice/share/registry/writer.xcd",
        },
        Part {
            id: "calc",
            label: "Calc: spreadsheets (xlsx, xls, ods)",
            package: "libreoffice-calc",
            headless: Some("libreoffice-calc-nogui"),
            marker: "/usr/lib/libreoffice/share/registry/calc.xcd",
        },
        Part {
            id: "impress",
            label: "Impress: slides (pptx, ppt, odp)",
            package: "libreoffice-impress",
            headless: Some("libreoffice-impress-nogui"),
            marker: "/usr/lib/libreoffice/share/registry/impress.xcd",
        },
    ],
    core: ("libreoffice-core", "libreoffice-core-nogui"),
    applies: always,
    security_part: None,
}, Component {
    id: "fail2ban",
    name: "fail2ban",
    summary: "Bans addresses that keep failing to sign in over SSH",
    about: "fail2ban watches the server's sign-in logs and bans an address at the firewall after too many failed sign-ins. It watches SSH from the start; Control Panel → Security → fail2ban sets how strict it is.",
    used_by: "Control Panel → Security → fail2ban",
    parts: &[Part {
        id: "fail2ban",
        label: "fail2ban: watches sign-in logs and bans at the firewall",
        package: "fail2ban",
        headless: None,
        marker: "/usr/bin/fail2ban-client",
    }],
    core: ("fail2ban", "fail2ban"),
    applies: always,
    security_part: Some("firewall"),
}, Component {
    id: "ufw",
    name: "ufw",
    summary: "The firewall Control Panel → Security turns on and edits",
    about: "ufw (Uncomplicated Firewall) filters incoming connections with rules. It arrives turned off; Control Panel → Security → Firewall turns it on and adds the rules.",
    used_by: "Control Panel → Security → Firewall",
    parts: &[Part {
        id: "ufw",
        label: "ufw: firewall rules for incoming connections",
        package: "ufw",
        headless: None,
        marker: "/usr/sbin/ufw",
    }],
    core: ("ufw", "ufw"),
    applies: always,
    security_part: Some("firewall"),
}, Component {
    id: "intel-microcode",
    name: "Intel CPU microcode",
    summary: "CPU fixes against Spectre, Meltdown and their kin",
    about: "Intel's microcode updates close CPU flaws the kernel cannot close alone. They take effect after the server restarts.",
    used_by: "Control Panel → Security → Advanced",
    parts: &[Part {
        id: "intel-microcode",
        label: "intel-microcode: Intel's CPU fixes",
        package: "intel-microcode",
        headless: None,
        marker: "/var/lib/dpkg/info/intel-microcode.list",
    }],
    core: ("intel-microcode", "intel-microcode"),
    applies: intel_cpu,
    security_part: Some("policy"),
}, Component {
    id: "amd64-microcode",
    name: "AMD CPU microcode",
    summary: "CPU fixes against Spectre, Meltdown and their kin",
    about: "AMD's microcode updates close CPU flaws the kernel cannot close alone. They take effect after the server restarts.",
    used_by: "Control Panel → Security → Advanced",
    parts: &[Part {
        id: "amd64-microcode",
        label: "amd64-microcode: AMD's CPU fixes",
        package: "amd64-microcode",
        headless: None,
        marker: "/var/lib/dpkg/info/amd64-microcode.list",
    }],
    core: ("amd64-microcode", "amd64-microcode"),
    applies: amd_cpu,
    security_part: Some("policy"),
}, Component {
    id: "postgresql",
    name: "PostgreSQL",
    summary: "Relational SQL database server for apps and services",
    about: "Installs the server's own PostgreSQL database server and client tools (psql, pg_dump, pg_restore) from the operating system's signed package sources, listening locally on port 5432. Browse tables and run SQL with RAST DB Studio.",
    used_by: "RAST DB Studio, web apps, and server services",
    parts: &[
        Part {
            id: "postgresql",
            label: "PostgreSQL server: relational SQL database engine",
            package: "postgresql",
            headless: None,
            marker: "/var/lib/dpkg/info/postgresql.list",
        },
        Part {
            id: "postgresql-client",
            label: "PostgreSQL client: psql, pg_dump and pg_restore tools",
            package: "postgresql-client",
            headless: None,
            marker: "/usr/bin/psql",
        },
    ],
    core: ("postgresql", "postgresql"),
    applies: always,
    security_part: None,
}];

/// The job installing component `id` right now.
pub fn running_job(id: &str) -> Option<String> {
    RUNNING
        .lock()
        .ok()?
        .as_ref()
        .filter(|(running, job)| running == id && !job.is_empty())
        .map(|(_, job)| job.clone())
}

/// Whether component `id` is all there (and fits this server).
pub fn installed(id: &str) -> bool {
    COMPONENTS
        .iter()
        .find(|c| c.id == id)
        .is_some_and(|c| c.parts.iter().all(|p| Path::new(p.marker).exists()))
}

/// The microcode component for this server's CPU, if there is one.
pub fn microcode() -> Option<&'static str> {
    COMPONENTS
        .iter()
        .find(|c| c.id.ends_with("-microcode") && (c.applies)())
        .map(|c| c.id)
}

/// The install that is running, by component (one at a time).
pub(crate) static RUNNING: Mutex<Option<(String, String)>> = Mutex::new(None);

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartView {
    pub id: &'static str,
    pub label: &'static str,
    pub installed: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentView {
    pub id: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
    pub about: &'static str,
    pub used_by: &'static str,
    pub parts: Vec<PartView>,
    /// `all`, `some` or `none`.
    pub installed: &'static str,
    /// The installed build's version, when there is one.
    pub version: Option<String>,
    /// What Install adds (apt package names).
    pub packages: Vec<&'static str>,
    pub can_install: bool,
    /// The running install's job, when there is one.
    pub job_id: Option<String>,
    /// Who makes it, when not Ubuntu (App Center's page shows it).
    pub publisher: Option<&'static str>,
    /// Where Install gets it from, when not Ubuntu's archive.
    pub from: Option<String>,
}

/// The components and what of them is installed.
pub async fn list(user: &AuthUser) -> Vec<ComponentView> {
    let running = RUNNING.lock().map(|r| r.clone()).unwrap_or(None);
    let mut views = Vec::new();
    for component in COMPONENTS.iter().filter(|c| (c.applies)()) {
        let parts: Vec<PartView> = component
            .parts
            .iter()
            .map(|part| PartView {
                id: part.id,
                label: part.label,
                installed: Path::new(part.marker).exists(),
            })
            .collect();
        let count = parts.iter().filter(|p| p.installed).count();
        let installed = if count == parts.len() {
            "all"
        } else if count > 0 {
            "some"
        } else {
            "none"
        };
        let version = if count > 0 {
            installed_version(component).await
        } else {
            None
        };
        views.push(ComponentView {
            id: component.id,
            name: component.name,
            summary: component.summary,
            about: component.about,
            used_by: component.used_by,
            packages: missing_packages(component, headless_build(component)),
            parts,
            installed,
            version,
            can_install: user.is_admin(),
            job_id: running
                .as_ref()
                .filter(|(id, _)| id == component.id)
                .map(|(_, job)| job.clone()),
            publisher: None,
            from: None,
        });
    }
    views
}

/// Whether to add the build without a desktop: when that build is the one
/// installed, or when there is none yet (a server needs no desktop). The
/// two builds replace each other's core, so a part always matches.
fn headless_build(component: &Component) -> bool {
    let (desktop, headless) = component.core;
    let has = |name: &str| Path::new(&format!("/var/lib/dpkg/info/{name}.list")).exists();
    has(headless) || !has(desktop)
}

fn missing_packages(component: &Component, headless: bool) -> Vec<&'static str> {
    component
        .parts
        .iter()
        .filter(|part| !Path::new(part.marker).exists())
        .map(|part| match (headless, part.headless) {
            (true, Some(name)) => name,
            _ => part.package,
        })
        .collect()
}

async fn installed_version(component: &Component) -> Option<String> {
    let (desktop, headless) = component.core;
    let output = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("dpkg-query")
            .args([
                "-W",
                "-f=${Package}\t${db:Status-Abbrev}\t${Version}\n",
                desktop,
                headless,
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            let mut fields = line.split('\t');
            let (_, status, version) = (fields.next()?, fields.next()?, fields.next()?);
            status.starts_with("ii").then(|| {
                version
                    .rsplit(':')
                    .next()
                    .unwrap_or(version)
                    .split('-')
                    .next()
                    .unwrap_or(version)
                    .to_string()
            })
        })
}

/// Start installing what a component is missing → the job's id.
pub async fn install(state: &AppState, user: &AuthUser, id: &str) -> AppResult<String> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "Server components are installed by administrators",
        ));
    }
    let component = COMPONENTS
        .iter()
        .find(|c| c.id == id && (c.applies)())
        .ok_or(AppError::NotFound("server component not found"))?;
    let packages = missing_packages(component, headless_build(component));
    if packages.is_empty() {
        return Err(AppError::conflict(format!(
            "{} is installed already",
            component.name
        )));
    }
    {
        let mut running = RUNNING
            .lock()
            .map_err(|_| AppError::internal("install state"))?;
        if running.is_some() {
            return Err(AppError::conflict(
                "Another server component is being installed; try again when it is done",
            ));
        }
        *running = Some((component.id.to_string(), String::new()));
    }
    let actor = user.clone();
    let name = component.name;
    let component_id = component.id;
    let security_part = component.security_part;
    let job_state = state.clone();
    let spec = JobSpec::new("package.component", move |ctx: JobContext| async move {
        let result = run_install(&ctx, &actor, component_id, name, &packages).await;
        if let Ok(mut running) = RUNNING.lock() {
            *running = None;
        }
        // Control Panel → Security shows the component from now on.
        if let Some(part) = security_part {
            if part == "firewall" {
                crate::security::firewall::report(&job_state, true).await;
            }
            crate::security::changed(
                &job_state,
                part,
                json!({ "component": component_id, "installed": result.is_ok() }),
            );
        }
        result
    })
    .actor(user)
    .message(format!("Installing {name}"));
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
        json!({"packageId": format!("component:{}", component.id), "reason": "queued", "jobId": job_id}),
    );
    if let Some(part) = component.security_part {
        crate::security::changed(
            state,
            part,
            json!({ "component": component.id, "installing": job_id }),
        );
    }
    Ok(job_id)
}

/// The root script that starts `inner` (a script without single quotes) in
/// a systemd unit of its own, so a long download is not cut short and a
/// restart of RAST does not stop it.
pub(crate) fn unit_script(unit: &str, description: &str, inner: &str) -> String {
    format!(
        "exec systemd-run --quiet --collect --service-type=exec --unit={unit} \
         --description='{description}' --setenv=DEBIAN_FRONTEND=noninteractive \
         --setenv=LC_ALL=C.UTF-8 --property=TimeoutStopSec=600 -- /bin/sh -c '{inner}'"
    )
}

/// The root script that starts apt in its own unit.
fn start_script(unit: &str, packages: &[&str]) -> String {
    let list = packages.join(" ");
    // Package names come from the fixed list above (letters, digits, '-').
    let inner = format!(
        "apt-get update -q || true; exec apt-get install -y -q --no-install-recommends \
         -o DPkg::Lock::Timeout=600 {list}"
    );
    unit_script(unit, "RAST: install a server component", &inner)
}

/// Whether `name` is made of lowercase letters, digits and '-' only.
pub(crate) fn plain_package_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

async fn run_install(
    ctx: &JobContext,
    user: &AuthUser,
    id: &str,
    name: &str,
    packages: &[&str],
) -> Result<Value, AppError> {
    if !packages.iter().all(|p| plain_package_name(p)) {
        return Err(AppError::internal("an unusual package name"));
    }
    let unit = format!("rast-component-{id}");
    let script = start_script(&unit, packages);
    run_unit(ctx, user, &unit, &script, packages.join(", "), name).await?;
    let component = COMPONENTS
        .iter()
        .find(|c| c.id == id)
        .expect("a listed component");
    let left = missing_packages(component, headless_build(component));
    if !left.is_empty() {
        let said = unit_error_line(user, &unit).await;
        return Err(AppError::unavailable(format!(
            "{name} was not installed ({} missing): {said}",
            left.join(", ")
        )));
    }
    ctx.progress(1, 1, &format!("{name} is installed")).await;
    Ok(json!({ "component": id, "installed": packages }))
}

/// Starts `script` (see [`unit_script`]) through the root helper and follows
/// the unit it created until it ends, with the unit's last journal line as
/// the job's progress. The unit is collected whether apt succeeded or not,
/// so the caller checks what is installed afterwards.
pub(crate) async fn run_unit(
    ctx: &JobContext,
    user: &AuthUser,
    unit: &str,
    script: &str,
    packages: String,
    name: &str,
) -> Result<(), AppError> {
    let client = TerminalClient::default();
    let account = user.username.to_ascii_lowercase();
    ctx.progress(0, 0, &format!("Starting apt for {packages}"))
        .await;
    let started = client
        .run(user.id, &account, script, 30)
        .await
        .map_err(helper_error)?;
    if started.exit_code != Some(0) {
        let said = last_line(&started.stderr)
            .or_else(|| last_line(&started.stdout))
            .unwrap_or_default();
        return Err(AppError::unavailable(format!(
            "apt could not be started: {said}"
        )));
    }
    let deadline = tokio::time::Instant::now() + INSTALL_LIMIT;
    let watch = format!(
        "systemctl show -p ActiveState --value {unit}; \
         journalctl -u {unit} -n 1 -o cat --no-pager 2>/dev/null | tail -n 1"
    );
    loop {
        tokio::time::sleep(POLL_EVERY).await;
        let seen = client
            .run(user.id, &account, &watch, 30)
            .await
            .map_err(helper_error)?;
        let mut lines = seen.stdout.lines();
        let active = lines.next().unwrap_or("").trim().to_string();
        let last = lines.next().unwrap_or("").trim().to_string();
        if !matches!(
            active.as_str(),
            "activating" | "active" | "deactivating" | "reloading"
        ) {
            return Ok(());
        }
        if !last.is_empty() {
            // RAST's own scripts sign their lines in the journal.
            ctx.progress(0, 0, last.strip_prefix("RAST: ").unwrap_or(&last))
                .await;
        }
        if tokio::time::Instant::now() > deadline {
            return Err(AppError::unavailable(format!(
                "{name} is still installing after an hour; `journalctl -u {unit}` shows how far it got"
            )));
        }
    }
}

/// What a finished unit said last: apt's `E:` line, else its last line.
pub(crate) async fn unit_error_line(user: &AuthUser, unit: &str) -> String {
    let client = TerminalClient::default();
    let account = user.username.to_ascii_lowercase();
    let tail = client
        .run(
            user.id,
            &account,
            &format!("journalctl -u {unit} -n 15 -o cat --no-pager 2>/dev/null"),
            30,
        )
        .await
        .map(|o| o.stdout)
        .unwrap_or_default();
    let line = tail
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with("E:"))
        .or_else(|| tail.lines().rev().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("apt stopped");
    strip_url_credentials(line)
}

/// `text` without the `user:password@` of any `scheme://user:password@host`
/// in it (package managers echo repository addresses).
pub(crate) fn strip_url_credentials(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| {
                c == '/' || c == '?' || c == '#' || c.is_whitespace() || c == '"' || c == '\''
            })
            .unwrap_or(tail.len());
        let authority = &tail[..end];
        match authority.rfind('@') {
            Some(i) => out.push_str(&authority[i + 1..]),
            None => out.push_str(authority),
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn helper_error(error: TerminalError) -> AppError {
    match error {
        TerminalError::Off => AppError::unavailable(
            "Installing server components needs Terminal turned on (sudo rast terminal enable)",
        ),
        other => AppError::unavailable(format!("the terminal helper could not run apt: {other}")),
    }
}

fn last_line(text: &str) -> Option<String> {
    text.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_credentials_are_not_echoed() {
        for (said, want) in [
            (
                "E: Failed to fetch https://bob:s3cret@repo.example/deb/Packages  404",
                "E: Failed to fetch https://repo.example/deb/Packages  404",
            ),
            (
                "Errors during downloading metadata for repository 'x': http://u:p%40ss@mirror.test:8080/a/b",
                "Errors during downloading metadata for repository 'x': http://mirror.test:8080/a/b",
            ),
            ("error: https://token@host.test", "error: https://host.test"),
            (
                "a https://u:p@one.test/x and ftp://v:q@two.test/y",
                "a https://one.test/x and ftp://two.test/y",
            ),
            ("E: no addresses here", "E: no addresses here"),
            ("see https://example.org/a@b", "see https://example.org/a@b"),
            ("E: bad ://", "E: bad ://"),
        ] {
            assert_eq!(strip_url_credentials(said), want);
        }
    }

    #[test]
    fn components_install_fixed_packages_only() {
        for component in COMPONENTS {
            for part in component.parts {
                for name in std::iter::once(part.package).chain(part.headless) {
                    assert!(
                        name.bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
                        "{name}"
                    );
                }
            }
        }
        let script = start_script(
            "rast-component-libreoffice",
            &["libreoffice-calc", "libreoffice-impress"],
        );
        assert!(script.starts_with("exec systemd-run "), "{script}");
        assert!(
            script.contains("--unit=rast-component-libreoffice"),
            "{script}"
        );
        assert!(
            script.contains("--no-install-recommends -o DPkg::Lock::Timeout=600 libreoffice-calc libreoffice-impress'"),
            "{script}"
        );
        assert!(
            script.contains("--setenv=DEBIAN_FRONTEND=noninteractive"),
            "{script}"
        );
    }

    #[test]
    fn a_missing_part_comes_in_the_build_that_is_there() {
        let office = &COMPONENTS[0];
        let all_headless: Vec<&str> = office.parts.iter().filter_map(|p| p.headless).collect();
        let all_desktop: Vec<&str> = office.parts.iter().map(|p| p.package).collect();
        let missing_headless = missing_packages(office, true);
        let missing_desktop = missing_packages(office, false);
        assert!(missing_headless.iter().all(|p| all_headless.contains(p)));
        assert!(missing_desktop.iter().all(|p| all_desktop.contains(p)));
    }
}
