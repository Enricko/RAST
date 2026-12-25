//! Firewall changes that undo themselves. A wrong rule can shut its author
//! out, so every change starts with a way back that needs neither RAST nor
//! the browser: the rules as they are now are copied to [`DIR`], and systemd
//! gets a timer that puts them back. The change runs only once that timer is
//! set. An administrator who still sees RAST answers "keep" within
//! [`ANSWER_SECS`]; without an answer the old rules return.
//!
//! Changes made before an answer belong together: "keep" keeps all of them,
//! no answer undoes all of them.

use std::{
    sync::{Mutex, OnceLock},
    time::Duration,
};

use serde::Serialize;
use serde_json::{json, Value};

use super::firewall::{run_root, RootRun};
use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
    notifications::{self, NewNotification},
    state::AppState,
};

/// How long the question "still connected?" waits.
pub const ANSWER_SECS: i64 = 60;
/// The timer waits a little longer than the page says.
const GRACE_SECS: i64 = 5;
/// Root's folder for the way back (gone after a restart of the server).
const DIR: &str = "/run/rast-firewall";
/// Changes shown in one question.
const MOST_CHANGES: usize = 20;

/// Which ports of Docker stay closed; see [`super::docker_ports`].
const DOCKER_PORTS: &str = super::docker_ports::FILE;
const DOCKER_UNIT: &str = super::docker_ports::UNIT;

/// A change that waits for its answer.
#[derive(Debug, Clone, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Pending {
    /// When the old rules return (ms).
    pub until: i64,
    /// What was changed, in words.
    pub changes: Vec<String>,
}

fn slot() -> &'static Mutex<Option<Pending>> {
    static SLOT: OnceLock<Mutex<Option<Pending>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

/// The change that waits for an answer now.
pub fn pending() -> Option<Pending> {
    let slot = slot().lock().unwrap_or_else(|e| e.into_inner());
    slot.clone().filter(|p| p.until > db::now_ms())
}

fn set(pending: Option<Pending>) {
    *slot().lock().unwrap_or_else(|e| e.into_inner()) = pending;
}

/// What pages show: how many seconds are left (clocks differ) and what for.
pub fn view() -> Value {
    match pending() {
        Some(p) => json!({
            "pending": {
                "secondsLeft": ((p.until - db::now_ms()) / 1000).max(0),
                "changes": p.changes,
            }
        }),
        None => json!({ "pending": null }),
    }
}

const PATHS: &str =
    "export LC_ALL=C\nPATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\n";

/// Puts the copied rules back. It runs from systemd's timer, so it relies on
/// nothing but the folder. A timer from an earlier change finds another
/// token and leaves things alone.
fn undo_script() -> String {
    let no_docker_ports = super::docker_ports::remove();
    format!(
        r#"#!/bin/sh
{PATHS}D={DIR}
exec 9>"$D/lock" || exit 1
flock -w 30 9 || exit 1
[ -n "$1" ] && [ "$(cat "$D/token" 2>/dev/null)" = "$1" ] || exit 0
[ -f "$D/before/ok" ] || exit 0
back() {{
  if [ -f "$D/before/$1" ]; then cp -p "$D/before/$1" "$2.rast-undo" && mv -f "$2.rast-undo" "$2"; fi
}}
if command -v ufw >/dev/null 2>&1; then
  back user.rules /etc/ufw/user.rules
  back user6.rules /etc/ufw/user6.rules
  if [ "$(cat "$D/before/state")" = on ]; then
    ufw --force enable && ufw reload
  else
    ufw disable
  fi
fi
if [ -f "$D/before/docker-ports.sh" ]; then
  back docker-ports.sh {DOCKER_PORTS} && sh {DOCKER_PORTS}
  back rast-docker-ports.service {DOCKER_UNIT}
  systemctl daemon-reload
  systemctl enable --quiet rast-docker-ports.service
else
{no_docker_ports}
fi
date +%s > "$D/undone"
rm -rf "$D/before" "$D/until" "$D/token"
"#
    )
}

/// The script around a change: copy the rules, set the timer, change. When
/// the change fails the old rules return at once.
pub fn guarded(change: &str) -> String {
    let undo = undo_script();
    let wait = ANSWER_SECS + GRACE_SECS;
    format!(
        r#"{PATHS}D={DIR}
umask 077
mkdir -p "$D" && chmod 700 "$D" || {{ echo '@@noguard'; exit 5; }}
command -v systemd-run >/dev/null 2>&1 && command -v flock >/dev/null 2>&1 || {{ echo '@@noguard'; exit 5; }}
exec 9>"$D/lock"
flock -w 30 9 || {{ echo '@@busy'; exit 6; }}
if [ ! -f "$D/before/ok" ]; then
  rm -rf "$D/before"
  mkdir "$D/before" || {{ echo '@@noguard'; exit 5; }}
  for f in /etc/ufw/user.rules /etc/ufw/user6.rules {DOCKER_PORTS} {DOCKER_UNIT}; do
    if [ -f "$f" ]; then cp -p "$f" "$D/before/" || {{ echo '@@noguard'; exit 5; }}; fi
  done
  if ufw status 2>/dev/null | grep -q '^Status: active'; then echo on; else echo off; fi > "$D/before/state"
  : > "$D/before/ok"
fi
cat > "$D/undo.sh" <<'RAST_UNDO'
{undo}RAST_UNDO
token=$(date +%s%N)-$$
if ! systemd-run --quiet --collect --unit="rast-firewall-undo-$token" --on-active={wait} --timer-property=AccuracySec=500ms /bin/sh "$D/undo.sh" "$token" >/dev/null 2>&1; then
  echo '@@noguard'
  exit 5
fi
# From here on the new timer counts, and an earlier one goes.
earlier=$(cat "$D/token" 2>/dev/null)
echo "$token" > "$D/token"
if [ -n "$earlier" ]; then systemctl stop "rast-firewall-undo-$earlier.timer" 2>/dev/null; fi
echo $(($(date +%s) + {ANSWER_SECS})) > "$D/until"
rm -f "$D/undone"
(
umask 022
{change}
)
rc=$?
if [ "$rc" -ne 0 ]; then
  exec 9>&-
  sh "$D/undo.sh" "$token" >/dev/null 2>&1
  exit "$rc"
fi
"#
    )
}

/// Keeps the change: the way back goes.
fn keep_script() -> String {
    format!(
        r#"{PATHS}D={DIR}
[ -f "$D/before/ok" ] || {{ echo '@@gone'; exit 3; }}
exec 9>"$D/lock"
flock -w 30 9 || exit 6
[ -f "$D/before/ok" ] || {{ echo '@@gone'; exit 3; }}
token=$(cat "$D/token")
rm -rf "$D/before" "$D/until" "$D/token"
systemctl stop "rast-firewall-undo-$token.timer" 2>/dev/null
exit 0
"#
    )
}

fn undo_now_script() -> String {
    format!(
        r#"{PATHS}D={DIR}
[ -f "$D/before/ok" ] || {{ echo '@@gone'; exit 3; }}
token=$(cat "$D/token")
sh "$D/undo.sh" "$token" 2>&1
systemctl stop "rast-firewall-undo-$token.timer" 2>/dev/null
[ ! -f "$D/before/ok" ]
"#
    )
}

/// Why a change did not happen, in words.
pub fn failure(run: &RootRun) -> String {
    let output = [run.stdout.trim(), run.stderr.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    if output.contains("@@noguard") {
        "Nothing was changed: this server cannot set the timer that would undo a mistake (it needs systemd-run and flock).".into()
    } else if output.contains("@@busy") {
        "Another firewall change is still running. Try again in a moment.".into()
    } else if output.contains("@@gone") {
        "That rule changed meanwhile. The list now shows the current rules.".into()
    } else if output.is_empty() {
        "The firewall did not accept the change, so everything is as it was.".into()
    } else {
        let said: String = output.chars().take(400).collect();
        format!(
            "The firewall did not accept the change, so everything is as it was. It said: {said}"
        )
    }
}

/// Runs a change with its way back. `what` says it in words for the
/// question and the activity log.
pub async fn change(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    action: &str,
    what: String,
    script: &str,
) -> AppResult<()> {
    let run = run_root(&guarded(script), 90)
        .await
        .map_err(AppError::unavailable)?;
    let ok = run.exit_code == Some(0);
    audit::record_with_events(&state.db, &state.events, {
        let log = AuditLog::new(action)
            .actor(user)
            .ip(client_ip)
            .object("firewall", "ports")
            .detail(what.clone());
        if ok {
            log.success()
        } else {
            log.failure()
        }
    })
    .await;
    if !ok {
        // The old rules are back, those of earlier unanswered changes too;
        // unless the change never began.
        if !run.stdout.contains("@@noguard") && !run.stdout.contains("@@busy") {
            set(None);
            announce(state);
        }
        return Err(AppError::bad_request(failure(&run)));
    }
    let mut changes = pending().map(|p| p.changes).unwrap_or_default();
    changes.push(what);
    if changes.len() > MOST_CHANGES {
        changes.remove(0);
    }
    let until = db::now_ms() + ANSWER_SECS * 1000;
    set(Some(Pending { until, changes }));
    announce(state);
    watch(state.clone(), until);
    Ok(())
}

fn announce(state: &AppState) {
    super::changed(state, "guard", json!({}));
}

/// Tells administrators when a change went unanswered.
fn watch(state: AppState, until: i64) {
    tokio::spawn(async move {
        let left = (until - db::now_ms()).max(0) as u64;
        tokio::time::sleep(Duration::from_millis(left) + Duration::from_secs(8)).await;
        // Answered, or a later change set its own time.
        let mine = {
            let slot = slot().lock().unwrap_or_else(|e| e.into_inner());
            slot.as_ref().is_some_and(|p| p.until == until)
        };
        if !mine {
            return;
        }
        let changes = {
            let mut slot = slot().lock().unwrap_or_else(|e| e.into_inner());
            slot.take().map(|p| p.changes).unwrap_or_default()
        };
        audit::record_with_events(
            &state.db,
            &state.events,
            AuditLog::new("security.firewall.undo")
                .object("firewall", "ports")
                .detail(format!("nobody answered: undid {}", changes.join("; ")))
                .success(),
        )
        .await;
        let admins = notifications::active_admin_ids(&state.db)
            .await
            .unwrap_or_default();
        let note = NewNotification::new(
            "controlpanel",
            "Control Panel",
            "warning",
            "A firewall change was undone",
        )
        .body(format!(
            "Nobody answered \"Still connected?\" within a minute, so the rules are as before: {}.",
            changes.join("; ")
        ))
        .action(
            "controlpanel",
            Some(json!({ "tab": "security", "section": "ports" })),
        );
        notifications::create_for_users(&state.db, &state.events, admins, note).await;
        super::firewall::report(&state, true).await;
        announce(&state);
    });
}

/// "Keep": the change stays. A browser that was connected before the change
/// still gets through on its old connection, so the rules are asked whether
/// `peer` could connect again.
pub async fn keep(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    peer: Option<std::net::IpAddr>,
    anyway: bool,
) -> AppResult<Value> {
    if !anyway && super::ports::shut_out(state, peer).await {
        return Err(AppError::conflict(
            "This device could not open RAST again with the new rules.",
        ));
    }
    answer(state, user, client_ip, &keep_script(), "kept").await
}

/// "Undo now".
pub async fn undo(state: &AppState, user: &AuthUser, client_ip: &str) -> AppResult<Value> {
    answer(state, user, client_ip, &undo_now_script(), "undid").await
}

async fn answer(
    state: &AppState,
    user: &AuthUser,
    client_ip: &str,
    script: &str,
    did: &str,
) -> AppResult<Value> {
    let changes = pending().map(|p| p.changes).unwrap_or_default();
    let run = run_root(script, 90).await.map_err(AppError::unavailable)?;
    if run.stdout.contains("@@gone") {
        set(None);
        announce(state);
        return Err(AppError::conflict(
            "The time was up: the rules are as they were before.",
        ));
    }
    if run.exit_code != Some(0) {
        return Err(AppError::unavailable(
            "The firewall did not answer. Without an answer the old rules return by themselves.",
        ));
    }
    set(None);
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new(if did == "kept" {
            "security.firewall.keep"
        } else {
            "security.firewall.undo"
        })
        .actor(user)
        .ip(client_ip)
        .object("firewall", "ports")
        .detail(format!("{did} {}", changes.join("; ")))
        .success(),
    )
    .await;
    super::firewall::report(state, true).await;
    announce(state);
    Ok(view())
}

/// After RAST restarts: a change made just before still waits.
pub async fn resume(state: &AppState) {
    let script = format!("cat {DIR}/until 2>/dev/null");
    let Ok(run) = run_root(&script, 10).await else {
        return;
    };
    let Ok(until) = run.stdout.trim().parse::<i64>() else {
        return;
    };
    let until = until.saturating_mul(1000);
    if until <= db::now_ms() || pending().is_some() {
        return;
    }
    set(Some(Pending {
        until,
        changes: vec!["a change made before RAST restarted".into()],
    }));
    announce(state);
    watch(state.clone(), until);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_timer_is_set_before_anything_changes() {
        let script = guarded("ufw allow 80/tcp");
        let timer = script.find("systemd-run --quiet").unwrap();
        // An earlier timer keeps its token until the new one runs.
        assert!(timer < script.find("> \"$D/token\"").unwrap());
        let copy = script.find("cp -p \"$f\"").unwrap();
        let change = script.find("ufw allow 80/tcp").unwrap();
        assert!(copy < timer && timer < change);
        assert!(script.contains("--on-active=65 "));
    }

    #[test]
    fn scripts_are_valid_shell() {
        for script in [
            guarded("ufw allow 80/tcp comment 'it'\\''s'"),
            undo_script(),
            keep_script(),
            undo_now_script(),
        ] {
            let out = std::process::Command::new("sh")
                .args(["-n", "-c", &script])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}\n{script}",
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    #[test]
    fn failures_are_said_in_words() {
        let said = |stdout: &str| {
            failure(&RootRun {
                stdout: stdout.into(),
                ..RootRun::default()
            })
        };
        assert!(said("@@noguard").starts_with("Nothing was changed"));
        assert!(said("ERROR: Bad port").contains("ERROR: Bad port"));
        assert!(said("").contains("as it was"));
    }
}
