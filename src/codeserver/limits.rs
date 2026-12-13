//! How much memory and how many processor cores one person's VS Code may use.
//! Administrators choose it in Control Panel → Settings → VS Code, for
//! themselves and for everyone else ([`Settings`], one row in `settings`).
//!
//! The worker applies it when a workspace starts, and to the ones that run
//! ([`super::Request::Resize`]): more memory and any number of cores at once.
//! Less memory waits until the workspace starts again: the kernel would end
//! programs of one that uses more than it may have now.

use serde::{Deserialize, Serialize};

use crate::{auth::Role, error::AppResult, state::AppState};

/// The row in `settings`.
pub const SETTING: &str = "code.limits";
/// The least memory VS Code's server starts and works with, in MiB.
pub const MIN_MEMORY_MB: u64 = 1024;
/// Counted as the server's memory when it cannot be read: a choice is kept
/// as it is.
const UNKNOWN_MEMORY_MB: u64 = 64 * 1024;
/// What a workspace gets until an administrator chooses, in MiB.
pub const DEFAULT_MEMORY_MB: u64 = 8192;
/// The same for cores: administrators' workspaces build and run agents.
pub const DEFAULT_ADMIN_CPUS: u32 = 4;
pub const DEFAULT_CPUS: u32 = 2;

/// What one workspace may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    pub memory_mb: u64,
    pub cpus: u32,
}

/// The limits administrators chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub admin: Limits,
    pub user: Limits,
}

/// What the server has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub memory_mb: u64,
    pub cpus: u32,
}

impl Host {
    pub fn read() -> Self {
        let system = sysinfo::System::new_with_specifics(
            sysinfo::RefreshKind::nothing()
                .with_memory(sysinfo::MemoryRefreshKind::nothing().with_ram()),
        );
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        Self {
            memory_mb: system
                .map(|system| system.total_memory() / (1024 * 1024))
                .ok()
                .filter(|memory| *memory > 0)
                .unwrap_or(UNKNOWN_MEMORY_MB),
            cpus: u32::try_from(cpus).unwrap_or(u32::MAX),
        }
    }
}

impl Limits {
    /// These limits on this server: Docker refuses more cores than there are,
    /// and more memory than there is would be no limit.
    pub fn on(self, host: Host) -> Self {
        Self {
            memory_mb: self
                .memory_mb
                .min(host.memory_mb.max(MIN_MEMORY_MB))
                .max(MIN_MEMORY_MB),
            cpus: self.cpus.clamp(1, host.cpus.max(1)),
        }
    }

    fn check(self, who: &str, host: Host) -> Result<(), String> {
        let most = host.memory_mb.max(MIN_MEMORY_MB);
        if !(MIN_MEMORY_MB..=most).contains(&self.memory_mb) {
            return Err(format!(
                "memory for {who} must be between {} and {} GB",
                MIN_MEMORY_MB / 1024,
                most / 1024
            ));
        }
        if !(1..=host.cpus.max(1)).contains(&self.cpus) {
            return Err(format!(
                "cores for {who} must be between 1 and {}",
                host.cpus.max(1)
            ));
        }
        Ok(())
    }
}

impl Settings {
    /// What applies until someone chooses: [`DEFAULT_MEMORY_MB`], on a small
    /// server three quarters of its memory.
    pub fn defaults(host: Host) -> Self {
        let memory_mb = DEFAULT_MEMORY_MB.min(host.memory_mb / 4 * 3);
        let limits = |cpus| Limits { memory_mb, cpus }.on(host);
        Self {
            admin: limits(DEFAULT_ADMIN_CPUS),
            user: limits(DEFAULT_CPUS),
        }
    }

    pub fn check(self, host: Host) -> Result<(), String> {
        self.admin.check("administrators", host)?;
        self.user.check("other users", host)
    }

    pub fn of(&self, role: Role) -> Limits {
        if role == Role::Admin {
            self.admin
        } else {
            self.user
        }
    }
}

/// The limits in use. A value that cannot be read counts as none chosen.
pub async fn load(state: &AppState, host: Host) -> AppResult<Settings> {
    let saved: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(SETTING)
        .fetch_optional(&state.db)
        .await?;
    Ok(saved
        .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
        .map_or_else(
            || Settings::defaults(host),
            // The server may have less than when they were chosen.
            |saved| Settings {
                admin: saved.admin.on(host),
                user: saved.user.on(host),
            },
        ))
}

pub async fn save(state: &AppState, settings: Settings) -> AppResult<()> {
    let text = serde_json::json!(settings).to_string();
    crate::db::set_setting(&state.db, SETTING, &text).await
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1024;

    fn host(gb: u64, cpus: u32) -> Host {
        Host {
            memory_mb: gb * GB,
            cpus,
        }
    }

    #[test]
    fn defaults_fit_the_server() {
        let big = Settings::defaults(host(30, 12));
        assert_eq!((big.admin.memory_mb, big.admin.cpus), (8 * GB, 4));
        assert_eq!((big.user.memory_mb, big.user.cpus), (8 * GB, 2));
        // A small server keeps some memory for itself.
        let small = Settings::defaults(host(4, 1));
        assert_eq!((small.admin.memory_mb, small.admin.cpus), (3 * GB, 1));
        assert!(small.check(host(4, 1)).is_ok());
        let tiny = Settings::defaults(host(1, 1));
        assert_eq!(tiny.user.memory_mb, MIN_MEMORY_MB);
        assert!(tiny.check(host(1, 1)).is_ok());
    }

    #[test]
    fn only_what_the_server_has_can_be_chosen() {
        let server = host(30, 12);
        let with = |memory_mb, cpus| Settings {
            user: Limits { memory_mb, cpus },
            ..Settings::defaults(server)
        };
        assert!(with(30 * GB, 12).check(server).is_ok());
        assert!(with(MIN_MEMORY_MB, 1).check(server).is_ok());
        for (memory, cpus) in [(31 * GB, 2), (512, 2), (0, 2), (8 * GB, 0), (8 * GB, 13)] {
            let error = with(memory, cpus).check(server).unwrap_err();
            assert!(error.contains("other users"), "{error}");
        }
        // Moved to a smaller server: what was chosen is brought down to it.
        assert_eq!(
            with(30 * GB, 12).user.on(host(8, 4)),
            Limits {
                memory_mb: 8 * GB,
                cpus: 4
            }
        );
    }

    #[test]
    fn the_server_is_read() {
        let host = Host::read();
        assert!(host.memory_mb > 0 && host.cpus > 0);
    }
}
