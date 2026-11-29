//! Control Panel → Update: RAST looks for a newer release on GitHub (a while
//! after it starts, then every [`CHECK_EVERY`], and when an administrator
//! asks), tells the administrators once per version (Notification Center),
//! and installs it when one of them clicks Update.
//!
//! RAST runs as an unprivileged account, so the install goes through the
//! root terminal helper (`rast-terminal.service`): it runs `rast update
//! --version <v>` as root — the same command as `sudo rast update`, which
//! verifies the download, backs the database up, replaces the binary,
//! restarts RAST and checks its health (rolling back when it is unhealthy).
//! The run is kept by the helper under an id, so the RAST that starts after
//! the restart reads how it ended ([`resume`]) and tells the administrators.

use std::{collections::BTreeMap, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
    events::EventScope,
    notifications::{self, NewNotification},
    state::AppState,
    terminal::{RunOutput, TerminalClient},
    update::{self, Release},
};

/// What the last look on GitHub found.
const LATEST: &str = "update.latest";
/// The newest version administrators were told about.
const NOTIFIED: &str = "update.notified";
/// The install that runs now (see [`Run`]).
const RUN: &str = "update.run";
/// How the last install ended (see [`Outcome`]).
const LAST: &str = "update.last";

const FIRST_CHECK: Duration = Duration::from_secs(90);
pub const CHECK_EVERY: Duration = Duration::from_secs(6 * 3600);
/// "Check now" within this long of the last look answers from it.
const RECHECK_AFTER_MS: i64 = 60_000;
/// How long `rast update` may take (download, backup, restart, health).
const RUN_SECS: u32 = crate::terminal::MAX_RUN_SECS;
/// An install older than this is taken as lost.
const RUN_STALE_MS: i64 = 30 * 60_000;
/// How much of the command's output an outcome keeps.
const OUTPUT_TAIL: usize = 6 * 1024;
const CONFIG_FILE: &str = "/etc/rast/rast.toml";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Checked {
    /// The latest release (kept from the last good look when GitHub fails).
    pub release: Option<Release>,
    pub checked_at: i64,
    /// Why the last look failed.
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub run_id: String,
    pub user_id: i64,
    pub username: String,
    pub from: String,
    pub to: String,
    pub started_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub from: String,
    pub to: String,
    pub ok: bool,
    /// One line: what happened.
    pub detail: String,
    /// The end of `rast update`'s output.
    pub output: String,
    pub username: String,
    pub finished_at: i64,
}

async fn load<T: for<'de> Deserialize<'de>>(state: &AppState, key: &str) -> Option<T> {
    db::get_setting(&state.db, key)
        .await
        .and_then(|raw| serde_json::from_str(&raw).ok())
}

async fn save<T: Serialize>(state: &AppState, key: &str, value: &T) -> AppResult<()> {
    let raw = serde_json::to_string(value).map_err(|e| AppError::internal(e.to_string()))?;
    db::set_setting(&state.db, key, &raw).await
}

async fn forget(state: &AppState, key: &str) {
    let _ = sqlx::query("DELETE FROM settings WHERE key = ?")
        .bind(key)
        .execute(&state.db)
        .await;
}

fn changed(state: &AppState, reason: &str) {
    state.events.publish_scoped(
        "system.update",
        EventScope::Admin,
        json!({ "reason": reason }),
    );
}

/// Look for updates in the background, and finish an install that was
/// running when RAST restarted (`rast serve` only).
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        resume(&state).await;
        tokio::time::sleep(FIRST_CHECK).await;
        loop {
            check(&state).await;
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

/// Ask GitHub for the latest release; tell the administrators about a newer
/// version once.
pub async fn check(state: &AppState) -> Checked {
    let found = tokio::task::spawn_blocking(update::latest_release_blocking)
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
    let mut checked: Checked = load(state, LATEST).await.unwrap_or_default();
    checked.checked_at = db::now_ms();
    match found {
        Ok(release) => {
            checked.release = Some(release);
            checked.error = None;
        }
        Err(error) => {
            tracing::warn!(%error, "looking for a RAST update failed");
            checked.error = Some(error);
        }
    }
    if let Err(error) = save(state, LATEST, &checked).await {
        tracing::warn!(%error, "keeping the update check failed");
    }
    if let Some(release) = &checked.release {
        notify_available(state, release).await;
    }
    changed(state, "checked");
    checked
}

async fn notify_available(state: &AppState, release: &Release) {
    if !update::is_newer(&release.version, crate::VERSION) {
        return;
    }
    let told = db::get_setting(&state.db, NOTIFIED)
        .await
        .unwrap_or_default();
    if !told.is_empty() && !update::is_newer(&release.version, &told) {
        return;
    }
    if db::set_setting(&state.db, NOTIFIED, &release.version)
        .await
        .is_err()
    {
        return;
    }
    let admins = notifications::active_admin_ids(&state.db)
        .await
        .unwrap_or_default();
    let note = NewNotification::new(
        "controlpanel",
        "Control Panel",
        "info",
        format!("RAST {} is available", release.version),
    )
    .body(format!(
        "You have {}. Control Panel → Update shows what is new and installs it.",
        crate::VERSION
    ))
    .action("controlpanel", Some(json!({ "tab": "update" })));
    notifications::create_for_users(&state.db, &state.events, admins, note).await;
}

/// What Control Panel → Update shows.
pub async fn view(state: &AppState) -> Value {
    let checked: Checked = load(state, LATEST).await.unwrap_or_default();
    let available = checked
        .release
        .as_ref()
        .is_some_and(|r| update::is_newer(&r.version, crate::VERSION));
    let running: Option<Run> = load(state, RUN).await;
    let last: Option<Outcome> = load(state, LAST).await;
    let helper = match TerminalClient::default().status().await {
        Ok(status) => json!({
            "on": true,
            "version": status.get("version").cloned().unwrap_or(Value::Null),
            "sessions": status.get("sessions").cloned().unwrap_or(json!(0)),
        }),
        Err(_) => json!({ "on": false }),
    };
    json!({
        "current": crate::VERSION,
        "latest": checked.release,
        "checkedAt": if checked.checked_at > 0 { json!(checked.checked_at) } else { Value::Null },
        "checkError": checked.error,
        "available": available,
        "running": running,
        "last": last,
        "helper": helper,
        "command": "sudo rast update",
        "checkEveryHours": CHECK_EVERY.as_secs() / 3600,
    })
}

/// "Check now": a fresh look unless one was just made.
pub async fn check_now(state: &AppState) -> Value {
    let checked: Checked = load(state, LATEST).await.unwrap_or_default();
    if db::now_ms() - checked.checked_at >= RECHECK_AFTER_MS || checked.error.is_some() {
        check(state).await;
    }
    view(state).await
}

/// Start installing the latest release (an administrator clicked Update).
pub async fn install(state: &AppState, admin: &AuthUser, ip: &str) -> AppResult<Value> {
    let checked: Checked = load(state, LATEST).await.unwrap_or_default();
    let release = checked
        .release
        .filter(|r| update::is_newer(&r.version, crate::VERSION))
        .ok_or_else(|| AppError::conflict("RAST is up to date"))?;
    if !update::valid_version(&release.version) {
        return Err(AppError::conflict(
            "the latest release has an unexpected version",
        ));
    }
    if let Some(run) = load::<Run>(state, RUN).await {
        if db::now_ms() - run.started_at < RUN_STALE_MS {
            return Err(AppError::conflict(format!(
                "{} is already installing RAST {}",
                run.username, run.to
            )));
        }
    }
    let client = TerminalClient::default();
    if client.status().await.is_err() {
        return Err(AppError::unavailable(
            "the root terminal helper is off, so RAST cannot install updates itself: run `sudo rast update` on the server",
        ));
    }
    let run = Run {
        run_id: uuid::Uuid::new_v4().simple().to_string(),
        user_id: admin.id,
        username: admin.username.clone(),
        from: crate::VERSION.to_string(),
        to: release.version.clone(),
        started_at: db::now_ms(),
    };
    save(state, RUN, &run).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("system.update")
            .actor(admin)
            .object("rast", run.to.clone())
            .success()
            .detail(format!("updating RAST {} → {}", run.from, run.to))
            .ip(ip.to_string()),
    )
    .await;
    changed(state, "started");
    let task_state = state.clone();
    let task_run = run.clone();
    tokio::spawn(async move {
        let answer = start(&task_state, &task_run).await;
        // RAST restarts during a good install, ending this task: the RAST
        // that starts after it reads the answer (see `resume`).
        finish(&task_state, &task_run, answer).await;
    });
    Ok(view(state).await)
}

/// `rast update --version <v>` as root, with RAST's own configuration (the
/// service's `RAST_CONFIG` and `/etc/rast/rast.env`).
fn script(version: &str) -> String {
    format!(
        "set -a; if [ -r /etc/rast/rast.env ]; then . /etc/rast/rast.env; fi; set +a\n\
         exec {} update --version {version}",
        update::BIN_PATH
    )
}

async fn start(state: &AppState, run: &Run) -> Result<RunOutput, String> {
    let mut env = BTreeMap::new();
    let config = state
        .config
        .loaded_from
        .as_ref()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| CONFIG_FILE.to_string());
    env.insert("RAST_CONFIG".to_string(), config);
    TerminalClient::default()
        .run_with(
            run.user_id,
            &run.username,
            &script(&run.to),
            RUN_SECS,
            Some(&run.run_id),
            &env,
        )
        .await
        .map_err(|e| e.to_string())
}

/// An install was running when RAST stopped: wait for its answer.
pub async fn resume(state: &AppState) {
    let Some(run) = load::<Run>(state, RUN).await else {
        return;
    };
    let client = TerminalClient::default();
    let deadline = run.started_at + RUN_STALE_MS;
    let answer = loop {
        match client.run_result(run.user_id, &run.run_id, 30).await {
            Ok(Some(output)) => break Ok(output),
            Ok(None) if db::now_ms() < deadline => continue,
            Ok(None) => break Err("the update took too long to finish".to_string()),
            Err(error) => break Err(error.to_string()),
        }
    };
    finish(state, &run, answer).await;
}

fn tail(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    format!("…{}", &text[start..])
}

/// The last line of `rast update`'s errors (`Error: …`), else of its output.
fn last_line(output: &RunOutput) -> String {
    [&output.stderr, &output.stdout]
        .into_iter()
        .find_map(|text| {
            text.lines()
                .rev()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_string)
        })
        .unwrap_or_default()
}

async fn finish(state: &AppState, run: &Run, answer: Result<RunOutput, String>) {
    // Another RAST finished it already (or a newer install started).
    match load::<Run>(state, RUN).await {
        Some(current) if current.run_id == run.run_id => {}
        _ => return,
    }
    let (ok, detail, output) = match &answer {
        Ok(out) if out.exit_code == Some(0) && crate::VERSION == run.to => (
            true,
            format!("RAST {} is installed (it was {}).", run.to, run.from),
            out,
        ),
        Ok(out) if out.exit_code == Some(0) => (
            false,
            format!(
                "The update to {} ended, but RAST {} is running.",
                run.to,
                crate::VERSION
            ),
            out,
        ),
        Ok(out) if out.timed_out => (
            false,
            "The update took too long and was stopped.".to_string(),
            out,
        ),
        Ok(out) => (false, last_line(out), out),
        Err(error) => (
            false,
            format!("The update could not run: {error}"),
            &RunOutput {
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                truncated: false,
                timed_out: false,
                env_dropped: false,
            },
        ),
    };
    let detail = if detail.is_empty() {
        "The update failed.".to_string()
    } else {
        detail
    };
    let outcome = Outcome {
        from: run.from.clone(),
        to: run.to.clone(),
        ok,
        detail: detail.clone(),
        output: tail(
            &[output.stdout.as_str(), output.stderr.as_str()]
                .into_iter()
                .filter(|t| !t.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n"),
            OUTPUT_TAIL,
        ),
        username: run.username.clone(),
        finished_at: db::now_ms(),
    };
    if let Err(error) = save(state, LAST, &outcome).await {
        tracing::warn!(%error, "keeping the update's outcome failed");
    }
    forget(state, RUN).await;
    audit::record_with_events(&state.db, &state.events, {
        let log = AuditLog::new("system.update.finish")
            .anonymous(run.username.clone())
            .object("rast", run.to.clone())
            .detail(detail.clone());
        if ok {
            log.success()
        } else {
            log.failure()
        }
    })
    .await;
    let admins = notifications::active_admin_ids(&state.db)
        .await
        .unwrap_or_default();
    let note = if ok {
        NewNotification::new(
            "controlpanel",
            "Control Panel",
            "success",
            format!("RAST {} is installed", run.to),
        )
        .body("Reload the page to use the new version.")
    } else {
        NewNotification::new(
            "controlpanel",
            "Control Panel",
            "error",
            format!("Updating RAST to {} failed", run.to),
        )
        .body(detail)
    }
    .action("controlpanel", Some(json!({ "tab": "update" })));
    notifications::create_for_users(&state.db, &state.events, admins, note).await;
    changed(state, "finished");
}

/// Restart the root terminal helper so it runs this RAST (it keeps the
/// version it started with). Its open root shells close.
pub async fn restart_helper(state: &AppState, admin: &AuthUser, ip: &str) -> AppResult<Value> {
    let output = TerminalClient::default()
        .run(
            admin.id,
            &admin.username,
            "systemctl --no-block restart rast-terminal.service",
            30,
        )
        .await
        .map_err(|e| AppError::unavailable(e.to_string()))?;
    if output.exit_code != Some(0) {
        return Err(AppError::internal(format!(
            "restarting the helper failed: {}",
            last_line(&output)
        )));
    }
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("system.terminal_helper.restart")
            .actor(admin)
            .success()
            .ip(ip.to_string()),
    )
    .await;
    changed(state, "helper");
    Ok(json!({ "restarting": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_runs_rast_update_with_the_services_environment() {
        let text = script("0.9.24");
        assert!(text.contains(". /etc/rast/rast.env"), "{text}");
        assert!(
            text.ends_with("exec /usr/local/bin/rast update --version 0.9.24"),
            "{text}"
        );
    }

    #[test]
    fn an_outcome_keeps_the_end_of_the_output() {
        let long = "x".repeat(10) + &"é".repeat(OUTPUT_TAIL);
        let kept = tail(&long, OUTPUT_TAIL);
        assert!(kept.starts_with('…'));
        assert!(kept.len() <= OUTPUT_TAIL + '…'.len_utf8());
        let output = RunOutput {
            exit_code: Some(1),
            stdout: "downloading SHA256SUMS…\n".into(),
            stderr: "Error: checksum mismatch for rast-linux-x86_64\n\n".into(),
            truncated: false,
            timed_out: false,
            env_dropped: false,
        };
        assert_eq!(
            last_line(&output),
            "Error: checksum mismatch for rast-linux-x86_64"
        );
    }
}
