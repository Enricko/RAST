//! Control Panel → Security: the settings of its Security, Account,
//! Protection and Advanced tabs ([`policy`], [`autoblock`]), the firewall,
//! fail2ban and blocked traffic ([`firewall`]), and the SSL/TLS certificates
//! of the server's domains ([`certs`]).
//!
//! Firewall data needs root (`ufw`, `iptables`, `fail2ban-client`, the kernel
//! log), so it comes from the root helper, `rast-terminal.service`: one fixed
//! read-only script, and checked ufw commands for Edit Rules. Certificates are
//! checked from here: a TLS handshake with each domain reads the certificate
//! its visitors get.
//!
//! Background work ([`spawn`]): the firewall every [`firewall::WATCH_EVERY`]
//! (administrators hear when the firewall or fail2ban stops), the
//! certificates every [`certs::CHECK_EVERY`] (administrators hear before one
//! expires) and expired auto blocks. Open pages follow `security.changed`
//! (administrators only).

pub mod advisor;
pub mod autoblock;
pub mod certs;
pub mod docker_ports;
pub mod fail2ban;
pub mod firewall;
pub mod guard;
pub mod iptables;
pub mod policy;
pub mod ports;
pub mod reach;

use serde_json::{json, Value};
use sqlx::SqlitePool;

use crate::{events::EventScope, state::AppState};

/// Realtime event kind for the Security page
/// (`{part: "firewall" | "ports" | "guard" | "certificates" | "policy" |
/// "protection"}`).
pub const EVENT: &str = "security.changed";

/// Tell open Security pages that `part` changed.
pub fn changed(state: &AppState, part: &str, extra: Value) {
    let mut data = json!({ "part": part });
    if let (Some(object), Some(more)) = (data.as_object_mut(), extra.as_object()) {
        for (key, value) in more {
            object.insert(key.clone(), value.clone());
        }
    }
    state.events.publish_scoped(EVENT, EventScope::Admin, data);
}

/// Read the saved settings and lists into memory; sign everyone out when
/// the policy asks for it. Runs before RAST answers requests.
pub async fn load(pool: &SqlitePool) {
    policy::load(pool).await;
    autoblock::load(pool).await;
    policy::clear_sessions_if_asked(pool).await;
}

/// Start the firewall watcher, the certificate checker and the auto block
/// sweep (`rast serve`).
pub fn spawn(state: AppState) {
    firewall::spawn_watch(state.clone());
    tokio::spawn({
        let state = state.clone();
        async move { guard::resume(&state).await }
    });
    autoblock::spawn_sweep(state.clone());
    certs::spawn_checks(state);
}
