//! Docker's own change stream, turned into RAST's realtime events.
//!
//! The worker passes on `docker events` ([`super::DockerManager::watch_events`]),
//! so a container that crashes, stops or starts outside RAST (or an image or
//! volume another tool adds or removes) shows up in Applications at once,
//! instead of at the reconciler's next pass:
//!
//! * containers: `docker.inventory {kind: "containers"}` and an immediate
//!   reconciler pass (which publishes `app.changed` for apps whose status
//!   moved);
//! * images and volumes: `docker.inventory {kind: "images"|"volumes"}`.
//!
//! Changes arriving together (a compose project starting) are announced once
//! per [`COALESCE`]. While the stream is open the reconciler looks by itself
//! only once in a while; when it ends (Docker or the worker stopped) the
//! reconciler looks at once and every few seconds again. A missing worker or
//! Docker is tried again with a growing pause.

use std::{collections::BTreeSet, sync::Arc, time::Duration};

use serde_json::json;
use tokio::time::Instant;

use super::DockerManager;
use crate::{api::docker::INVENTORY_EVENT, events::EventBus};

/// Changes arriving within this window are announced together.
const COALESCE: Duration = Duration::from_millis(400);
/// The first and the longest pause before opening the stream again.
const RETRY_FIRST: Duration = Duration::from_secs(2);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// A stream that stayed open this long was healthy: the next pause starts
/// short again. (A stopped Docker ends `docker events` at once, so those
/// short streams keep the pause growing.)
const HEALTHY_AFTER: Duration = Duration::from_secs(30);

/// Start following Docker's changes (once, from `AppState::new`).
pub fn spawn(docker: Arc<DockerManager>, events: EventBus) {
    if !docker.enabled {
        return;
    }
    tokio::spawn(async move { follow(docker, events).await });
}

async fn follow(docker: Arc<DockerManager>, events: EventBus) {
    let mut pause = RETRY_FIRST;
    loop {
        match docker.watch_events().await {
            Ok(mut stream) => {
                tracing::debug!("following Docker's changes");
                let opened = Instant::now();
                docker.set_followed(true);
                // Whatever changed while nobody was listening.
                docker.request_reconcile();
                let mut pending: BTreeSet<&'static str> = BTreeSet::new();
                let mut flush_at: Option<Instant> = None;
                loop {
                    tokio::select! {
                        next = stream.next() => {
                            let Some((kind, _action)) = next else { break };
                            let Some(what) = inventory(&kind) else { continue };
                            pending.insert(what);
                            flush_at.get_or_insert_with(|| Instant::now() + COALESCE);
                        }
                        _ = tokio::time::sleep_until(flush_at.unwrap_or_else(Instant::now)), if flush_at.is_some() => {
                            announce(&docker, &events, &mut pending);
                            flush_at = None;
                        }
                        _ = events.shutdown_signal() => return,
                    }
                }
                docker.set_followed(false);
                announce(&docker, &events, &mut pending);
                // Docker may be gone: say so now.
                docker.request_reconcile();
                tracing::debug!("Docker's change stream ended");
                if opened.elapsed() >= HEALTHY_AFTER {
                    pause = RETRY_FIRST;
                }
            }
            Err(error) => tracing::debug!(%error, "cannot follow Docker's changes yet"),
        }
        if events.is_shutting_down() {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(pause) => {}
            _ = events.shutdown_signal() => return,
        }
        pause = (pause * 2).min(RETRY_MAX);
    }
}

/// Which Applications view a Docker change type belongs to.
fn inventory(kind: &str) -> Option<&'static str> {
    match kind {
        "container" => Some("containers"),
        "image" => Some("images"),
        "volume" => Some("volumes"),
        _ => None,
    }
}

fn announce(docker: &DockerManager, events: &EventBus, pending: &mut BTreeSet<&'static str>) {
    for what in std::mem::take(pending) {
        events.publish_admin(INVENTORY_EVENT, json!({ "kind": what, "source": "docker" }));
        if what == "containers" {
            docker.request_reconcile();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::inventory;

    #[test]
    fn docker_types_map_to_applications_views() {
        assert_eq!(inventory("container"), Some("containers"));
        assert_eq!(inventory("image"), Some("images"));
        assert_eq!(inventory("volume"), Some("volumes"));
        assert_eq!(inventory("network"), None);
    }
}
