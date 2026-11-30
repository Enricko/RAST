//! Control Panel → Security and Certificates: firewall, fail2ban and blocked
//! traffic ([`firewall`]), and the SSL/TLS certificates of the server's
//! domains ([`certs`]).
//!
//! Firewall data needs root (`ufw`, `iptables`, `fail2ban-client`, the kernel
//! log), so it comes from the root helper, `rast-terminal.service`, with one
//! fixed read-only script. Certificates are checked from here: a TLS
//! handshake with each domain reads the certificate its visitors get.
//!
//! Background work ([`spawn`]): the firewall every [`firewall::WATCH_EVERY`]
//! (administrators hear when the firewall or fail2ban stops) and the
//! certificates every [`certs::CHECK_EVERY`] (administrators hear before one
//! expires). Open pages follow `security.changed` (administrators only).

pub mod certs;
pub mod firewall;

use serde_json::{json, Value};

use crate::{events::EventScope, state::AppState};

/// Realtime event kind for both pages (`{part: "firewall" | "certificates"}`).
pub const EVENT: &str = "security.changed";

/// Tell open Security / Certificates pages that `part` changed.
pub fn changed(state: &AppState, part: &str, extra: Value) {
    let mut data = json!({ "part": part });
    if let (Some(object), Some(more)) = (data.as_object_mut(), extra.as_object()) {
        for (key, value) in more {
            object.insert(key.clone(), value.clone());
        }
    }
    state.events.publish_scoped(EVENT, EventScope::Admin, data);
}

/// Start the firewall watcher and the certificate checker (`rast serve`).
pub fn spawn(state: AppState) {
    firewall::spawn_watch(state.clone());
    certs::spawn_checks(state);
}
