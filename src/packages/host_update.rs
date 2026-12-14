//! Installing and updating the server's own MySQL (or MariaDB) from App
//! Center, so one click gives every account, every service and root the
//! newest version, as with the runtimes.
//!
//! * It comes from the server's own (signed) package sources with apt, so the
//!   server keeps one MySQL that its own updates look after, too. Nothing but
//!   the fixed package of [`super::host_service`] and the packages built from
//!   the same source is ever passed to apt.
//! * [`SCRIPT`] does the work (see the file). An update first saves every
//!   database in one file under [`BACKUP_DIR`] and changes nothing when that
//!   fails. RAST keeps those files; an administrator removes them.
//! * The root terminal helper writes the script to [`SETUP_DIR`] and starts it
//!   in a systemd unit of its own, like the server components (see
//!   [`super::components`]): a job follows the unit with its last line as
//!   progress, and a restart of RAST does not stop it.
//! * Only administrators can, one at a time with the server components. RAST
//!   never removes it.

use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{json, Value};

use super::{
    components::{helper_error, run_unit, RUNNING},
    host_service::HostResult,
};
use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    error::{AppError, AppResult},
    jobs::{JobContext, JobSpec},
    state::AppState,
    terminal::TerminalClient,
};

/// Where the helper puts the script and what came of it (root only).
pub const SETUP_DIR: &str = "/run/rast-mysql-setup";
/// Where an update saves the databases first (root only).
pub const BACKUP_DIR: &str = "/var/backups/rast-mysql";
/// What installs and updates (see the file).
pub const SCRIPT: &str = include_str!("host_service.sh");

const SCRIPT_END: &str = "RAST_MYSQL_SETUP_SCRIPT_END";

/// What App Center does with the server's own copy of a service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Put one on a server that has none.
    Install,
    /// Bring it to the newest version of the server's package sources.
    Update,
}

impl Action {
    fn word(self) -> &'static str {
        match self {
            Action::Install => "install",
            Action::Update => "update",
        }
    }
}

/// The unit the work runs in.
fn unit(package_id: &str) -> String {
    format!("rast-service-{package_id}")
}

/// Its id while it runs, among the server components (and `packageId` in the
/// events about it).
pub fn id(package_id: &str) -> String {
    format!("service:{package_id}")
}

/// The job that installs or updates the server's own copy of `package_id`.
pub fn running_job(package_id: &str) -> Option<String> {
    super::components::running_job(&id(package_id))
}

/// The root script: writes [`SCRIPT`] to [`SETUP_DIR`] and starts it in its
/// unit. A run that still goes on (RAST was restarted meanwhile) is left alone.
fn start_script(unit: &str, action: Action, package: &str) -> String {
    format!(
        "set -e\numask 077\n\
         if systemctl is-active --quiet {unit}.service; then echo 'an install or update from before still goes on' >&2; exit 3; fi\n\
         rm -rf {SETUP_DIR}\ninstall -d -m 0700 {SETUP_DIR}\n\
         cat > {SETUP_DIR}/setup.sh <<'{SCRIPT_END}'\n{SCRIPT}{nl}{SCRIPT_END}\n\
         exec systemd-run --quiet --collect --service-type=exec --unit={unit} \
         --description=\"RAST: {action} the server's MySQL\" --property=TimeoutStopSec=600 \
         -- /bin/bash {SETUP_DIR}/setup.sh {action} {package}\n",
        nl = if SCRIPT.ends_with('\n') { "" } else { "\n" },
        action = action.word(),
    )
}

/// What the script wrote to its `result` file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Outcome {
    ok: bool,
    message: String,
    version: Option<String>,
    backup: Option<String>,
}

fn parse_outcome(text: &str) -> Option<Outcome> {
    let mut lines = text.lines();
    let ok = match lines.next()?.trim() {
        "ok" => true,
        "error" => false,
        _ => return None,
    };
    let message = lines.next()?.trim().to_string();
    let mut rest = || {
        lines
            .next()
            .map(|line| line.trim().to_string())
            .filter(|line| !line.is_empty())
    };
    let (version, backup) = (rest(), rest());
    (!message.is_empty()).then_some(Outcome {
        ok,
        message,
        version,
        backup,
    })
}

/// Let apt read the server's package sources again, so "Check for updates"
/// also finds a new version of the server's own services. App Center shows
/// what came of it by itself (see `watch_host` in [`super::service`]); without
/// the root helper the server's own daily check does it.
pub fn refresh_sources(state: &AppState, user: &AuthUser) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if !user.is_admin()
        || !state.packages.has_host_copies()
        || RUNNING.lock().is_ok_and(|running| running.is_some())
        || BUSY.swap(true, Ordering::SeqCst)
    {
        return;
    }
    let user = user.clone();
    tokio::spawn(async move {
        let _ = TerminalClient::default()
            .run(
                user.id,
                &user.username.to_ascii_lowercase(),
                "command -v apt-get >/dev/null && apt-get update -q -o DPkg::Lock::Timeout=60 >/dev/null 2>&1",
                180,
            )
            .await;
        BUSY.store(false, Ordering::SeqCst);
    });
}

/// Start installing or updating the server's own copy of `package_id`'s
/// service → the job's id.
pub async fn start(
    state: &AppState,
    user: &AuthUser,
    package_id: &str,
    action: Action,
) -> AppResult<String> {
    if !user.is_admin() {
        return Err(AppError::Forbidden(
            "The server's own MySQL is installed and updated by administrators",
        ));
    }
    let (service, offer) = state.packages.host_copy(package_id);
    let (name, package) = match action {
        Action::Update => {
            let service = service.ok_or(AppError::NotFound(
                "this server has no copy of its own to update",
            ))?;
            if service.source != "apt" {
                return Err(AppError::conflict(format!(
                    "This server's {} was not installed with apt, so App Center cannot update it; use what installed it",
                    service.name
                )));
            }
            let package = service
                .source_package
                .ok_or_else(|| AppError::conflict("dpkg does not say which package it is"))?;
            (service.name, package)
        }
        Action::Install => {
            if let Some(service) = service {
                return Err(AppError::conflict(format!(
                    "This server has {} already",
                    service.name
                )));
            }
            let offer = offer.ok_or_else(|| {
                AppError::conflict("This server's package sources do not have it")
            })?;
            (offer.name, offer.package)
        }
    };
    if !super::components::plain_package_name(&package) {
        return Err(AppError::internal("an unusual package name"));
    }
    let id = id(package_id);
    {
        let mut running = RUNNING
            .lock()
            .map_err(|_| AppError::internal("install state"))?;
        if running.is_some() {
            return Err(AppError::conflict(
                "Another part of the server is being installed; try again when it is done",
            ));
        }
        *running = Some((id.clone(), String::new()));
    }
    let message = match action {
        Action::Install => format!("Installing {name}"),
        Action::Update => format!("Updating {name}"),
    };
    let (actor, job_state, event_id) = (user.clone(), state.clone(), id.clone());
    let package_id = package_id.to_string();
    let spec = JobSpec::new("package.component", move |ctx: JobContext| async move {
        job_state.packages.set_host_result(&package_id, None);
        let result = run(&ctx, &actor, &package_id, &name, &package, action).await;
        job_state.packages.set_host_result(
            &package_id,
            Some(HostResult {
                ok: result.is_ok(),
                message: match &result {
                    Ok(done) => done["message"].as_str().unwrap_or_default().to_string(),
                    Err(error) => error.public_message(),
                },
                at: crate::db::now_ms(),
            }),
        );
        // App Center shows the version that runs now.
        job_state.packages.refresh_system().await;
        if let Ok(mut running) = RUNNING.lock() {
            *running = None;
        }
        let log = AuditLog::new(match action {
            Action::Install => "package.host_install",
            Action::Update => "package.host_update",
        })
        .actor(&actor)
        .object("package", package.clone());
        let log = match &result {
            Ok(done) => log
                .success()
                .detail(done["message"].as_str().unwrap_or_default().to_string()),
            Err(error) => log.failure().detail(error.public_message()),
        };
        audit::record_with_events(&job_state.db, &job_state.events, log).await;
        job_state.events.publish(
            "package.changed",
            json!({"packageId": event_id, "reason": if result.is_ok() { "installed" } else { "failed" }}),
        );
        result
    })
    .actor(user)
    .message(message);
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
        json!({"packageId": id, "reason": "queued", "jobId": job_id}),
    );
    Ok(job_id)
}

async fn run(
    ctx: &JobContext,
    user: &AuthUser,
    package_id: &str,
    name: &str,
    package: &str,
    action: Action,
) -> Result<Value, AppError> {
    let unit = unit(package_id);
    let script = start_script(&unit, action, package);
    run_unit(ctx, user, &unit, &script, package.to_string(), name).await?;
    let read = TerminalClient::default()
        .run(
            user.id,
            &user.username.to_ascii_lowercase(),
            &format!("cat {SETUP_DIR}/result"),
            30,
        )
        .await
        .map_err(helper_error)?;
    let outcome = parse_outcome(&read.stdout).ok_or_else(|| {
        AppError::unavailable(format!(
            "{name} stopped halfway; journalctl -u {unit} shows how far it got"
        ))
    })?;
    if !outcome.ok {
        return Err(AppError::unavailable(
            super::components::strip_url_credentials(&outcome.message),
        ));
    }
    ctx.progress(1, 1, &outcome.message).await;
    Ok(json!({
        "service": package_id,
        "message": outcome.message,
        "version": outcome.version,
        "backup": outcome.backup,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_goes_in_whole_and_gets_two_plain_arguments() {
        let script = start_script("rast-service-mysql", Action::Update, "mysql-server-core");
        assert!(!SCRIPT.contains(SCRIPT_END));
        assert_eq!(script.matches(&format!("\n{SCRIPT_END}\n")).count(), 1);
        assert!(script.contains(&format!("<<'{SCRIPT_END}'\n{SCRIPT}")));
        assert!(
            script.ends_with(
                "-- /bin/bash /run/rast-mysql-setup/setup.sh update mysql-server-core\n"
            ),
            "{script}"
        );
        assert!(script.contains("--unit=rast-service-mysql "));
        // The check comes before the folder of a run that still goes on is
        // emptied.
        assert!(script.find("is-active").unwrap() < script.find("rm -rf").unwrap());
        // It fits the helper's request line with room to spare.
        assert!(
            script.len() < crate::terminal::MAX_LINE / 2,
            "{}",
            script.len()
        );
        assert!(
            start_script("rast-service-mysql", Action::Install, "mysql-server")
                .ends_with("setup.sh install mysql-server\n")
        );
    }

    #[test]
    fn the_script_saves_first_and_removes_nothing() {
        for word in [
            "apt-get remove",
            "apt-get purge",
            "apt-get autoremove",
            "DROP ",
            "systemctl stop",
            "systemctl restart",
        ] {
            assert!(!SCRIPT.contains(word), "{word}");
        }
        assert!(SCRIPT.contains(&format!("BACKUPS={BACKUP_DIR}\n")));
        // The only call of apt that changes packages at an update comes after
        // the backup.
        let update = &SCRIPT[SCRIPT.find("\nupdate() {").unwrap()..];
        let backup = update.find("back_up \"$before\"").unwrap();
        let change = update
            .find("apt_install --only-upgrade \"${packages[@]}\"")
            .unwrap();
        assert!(backup < change);
        assert!(update.find("--download-only").unwrap() < backup);
    }

    #[test]
    fn the_script_trusts_no_answer_of_the_database_server() {
        // The server runs as `mysql`, the script as root: a folder it names
        // has to be a path before `find` gets it, not `-delete`.
        let asked = SCRIPT.find("data=$(ask 'SELECT @@datadir')").unwrap();
        let checked = SCRIPT.find("*) data=/var/lib/mysql ;;").unwrap();
        let used = SCRIPT.find("find \"$data\"").unwrap();
        assert!(asked < checked && checked < used);
        assert_eq!(SCRIPT.matches("@@datadir").count(), 1);
        // No server program runs as root, and root's client gives no files.
        assert_eq!(SCRIPT.matches("--validate-config").count(), 1);
        assert!(SCRIPT.contains("setpriv --reuid=mysql --regid=mysql --init-groups"));
        assert!(SCRIPT.contains("--local-infile=0"));
    }

    #[test]
    fn what_came_of_it_is_read_from_the_result_file() {
        let done = parse_outcome(
            "ok\nMySQL 8.4.14 runs.\n8.4.14\n/var/backups/rast-mysql/20261214-120000-8.4.13.sql.gz\n",
        )
        .unwrap();
        assert!(done.ok);
        assert_eq!(done.message, "MySQL 8.4.14 runs.");
        assert_eq!(done.version.as_deref(), Some("8.4.14"));
        assert!(done.backup.unwrap().ends_with("8.4.13.sql.gz"));
        let failed = parse_outcome("error\nMySQL is stopped\n\n\n").unwrap();
        assert!(!failed.ok);
        assert_eq!((failed.version, failed.backup), (None, None));
        for broken in ["", "ok", "ok\n\n", "maybe\nx\n"] {
            assert_eq!(parse_outcome(broken), None, "{broken:?}");
        }
    }
}
