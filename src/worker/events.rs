//! `events`: Docker's own change stream (`docker events`), so RAST hears
//! about containers, images and volumes that change outside it (a crash, a
//! manual `docker stop`, another tool) the moment they do.
//!
//! The connection belongs to the stream: the first reply accepts it
//! (`{"watching": true}`), then one reply per change with only its type and
//! action (`{"type": "container", "action": "die"}`): no ids, names or
//! labels leave the worker. The stream ends when the client hangs up or
//! Docker's stream ends; the `docker events` process ends with it.

use std::process::Stdio;

use serde_json::{json, Value};
use tokio::{
    io::{AsyncReadExt, BufReader},
    net::unix::{OwnedReadHalf, OwnedWriteHalf},
    sync::Semaphore,
};

use super::{docker_command, write_response, WorkerOptions};
use crate::docker::{
    exec::read_line_capped,
    protocol::{validate_request, WorkerRequest, WorkerResponse},
};

/// Streams at most open at once (RAST keeps one).
static WATCHERS: Semaphore = Semaphore::const_new(4);

/// Longest line taken from `docker events` (an event is a few hundred bytes).
const MAX_EVENT_LINE: usize = 64 * 1024;

pub(super) async fn serve(
    request: WorkerRequest,
    mut reader: BufReader<OwnedReadHalf>,
    mut writer: OwnedWriteHalf,
    options: &WorkerOptions,
) {
    let id = request.id.clone();
    if let Err(message) = validate_request(&request, &options.apps_dir) {
        let response = WorkerResponse::failure(id, "invalid_request", message);
        let _ = write_response(&mut writer, &response).await;
        return;
    }
    let Ok(_permit) = WATCHERS.try_acquire() else {
        let response = WorkerResponse::failure(id, "busy", "too many Docker event streams");
        let _ = write_response(&mut writer, &response).await;
        return;
    };
    let mut command = docker_command(options);
    command
        .args([
            "events",
            "--format",
            "{{json .}}",
            "--filter",
            "type=container",
            "--filter",
            "type=image",
            "--filter",
            "type=volume",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let response = WorkerResponse::failure(
                id,
                "docker_unavailable",
                format!("cannot run docker events: {error}"),
            );
            let _ = write_response(&mut writer, &response).await;
            return;
        }
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill().await;
        return;
    };
    let accepted = WorkerResponse::success(id.clone(), json!({ "watching": true }));
    if write_response(&mut writer, &accepted).await.is_err() {
        let _ = child.kill().await;
        return;
    }
    let mut lines = BufReader::new(stdout);
    let mut sink = [0u8; 256];
    loop {
        tokio::select! {
            line = read_line_capped(&mut lines, MAX_EVENT_LINE) => {
                let Ok(Some(line)) = line else { break };
                let Some(data) = summary(&line) else { continue };
                let response = WorkerResponse::success(id.clone(), data);
                if write_response(&mut writer, &response).await.is_err() {
                    break;
                }
            }
            // The client sends nothing more; its end of the socket closing
            // (or anything it sends) ends the stream.
            read = reader.read(&mut sink) => {
                if matches!(read, Ok(0) | Err(_)) {
                    break;
                }
            }
        }
    }
    let _ = child.kill().await;
}

/// The type and action of one `docker events` line, or `None` for lines
/// that change nothing RAST shows (commands run inside containers, terminal
/// resizes, attaching) and for anything unreadable.
pub(super) fn summary(line: &[u8]) -> Option<Value> {
    let event: Value = serde_json::from_slice(line).ok()?;
    let kind = event.get("Type").and_then(Value::as_str)?;
    if !matches!(kind, "container" | "image" | "volume") {
        return None;
    }
    let action = event
        .get("Action")
        .or_else(|| event.get("status"))
        .and_then(Value::as_str)?;
    // `health_status: healthy` → `health_status`.
    let action = action.split(':').next().unwrap_or("").trim();
    if action.is_empty()
        || action.len() > 40
        || !action
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'_' || b == b'-')
        || action.starts_with("exec_")
        || matches!(action, "attach" | "detach" | "resize" | "top" | "export")
    {
        return None;
    }
    Some(json!({ "type": kind, "action": action }))
}

#[cfg(test)]
mod tests {
    use super::summary;
    use serde_json::json;

    #[test]
    fn only_changes_rast_shows_leave_the_worker() {
        let line = br#"{"Type":"container","Action":"die","Actor":{"ID":"abc","Attributes":{"name":"web","secret":"x"}}}"#;
        assert_eq!(
            summary(line),
            Some(json!({"type": "container", "action": "die"}))
        );
        let health = br#"{"Type":"container","Action":"health_status: unhealthy"}"#;
        assert_eq!(
            summary(health),
            Some(json!({"type": "container", "action": "health_status"}))
        );
        let image = br#"{"Type":"image","Action":"pull"}"#;
        assert_eq!(
            summary(image),
            Some(json!({"type": "image", "action": "pull"}))
        );
        for quiet in [
            &br#"{"Type":"container","Action":"exec_start: sh -c true"}"#[..],
            br#"{"Type":"container","Action":"resize"}"#,
            br#"{"Type":"network","Action":"connect"}"#,
            br#"{"Type":"container","Action":"Die With Spaces"}"#,
            b"not json",
        ] {
            assert_eq!(summary(quiet), None);
        }
    }
}
