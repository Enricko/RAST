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

/// What one workspace may use; `None`: no limit, as on a desktop computer
/// (all of the server's memory and cores).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    #[serde(default)]
    pub memory_mb: Option<u64>,
    #[serde(default)]
    pub cpus: Option<u32>,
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
    /// No limit on memory or cores: what a workspace has until an
    /// administrator chooses.
    pub const NONE: Self = Self {
        memory_mb: None,
        cpus: None,
    };

    /// These limits on this server: Docker refuses more cores than there are,
    /// and more memory than there is would be no limit.
    pub fn on(self, host: Host) -> Self {
        Self {
            memory_mb: self.memory_mb.map(|memory| {
                memory
                    .min(host.memory_mb.max(MIN_MEMORY_MB))
                    .max(MIN_MEMORY_MB)
            }),
            cpus: self.cpus.map(|cpus| cpus.clamp(1, host.cpus.max(1))),
        }
    }

    /// Memory and cores in a few words, for the audit log.
    pub fn describe(self) -> String {
        let memory = self
            .memory_mb
            .map_or_else(|| "no memory limit".to_string(), |mb| format!("{mb} MB"));
        let cpus = self
            .cpus
            .map_or_else(|| "all cores".to_string(), |cpus| format!("{cpus} cores"));
        format!("{memory}, {cpus}")
    }

    fn check(self, who: &str, host: Host) -> Result<(), String> {
        let most = host.memory_mb.max(MIN_MEMORY_MB);
        if let Some(memory) = self.memory_mb {
            if !(MIN_MEMORY_MB..=most).contains(&memory) {
                return Err(format!(
                    "memory for {who} must be between {} and {} GB, or no limit",
                    MIN_MEMORY_MB / 1024,
                    most / 1024
                ));
            }
        }
        if let Some(cpus) = self.cpus {
            if !(1..=host.cpus.max(1)).contains(&cpus) {
                return Err(format!(
                    "cores for {who} must be between 1 and {}, or no limit",
                    host.cpus.max(1)
                ));
            }
        }
        Ok(())
    }
}

impl Settings {
    /// What applies until someone chooses: no limit, as on a desktop
    /// computer. Administrators set one where a server is shared.
    pub fn defaults(_host: Host) -> Self {
        Self {
            admin: Limits::NONE,
            user: Limits::NONE,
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

    fn limits(memory_mb: u64, cpus: u32) -> Limits {
        Limits {
            memory_mb: Some(memory_mb),
            cpus: Some(cpus),
        }
    }

    #[test]
    fn by_default_there_is_no_limit() {
        for server in [host(30, 12), host(1, 1)] {
            let defaults = Settings::defaults(server);
            assert_eq!(defaults.admin, Limits::NONE);
            assert_eq!(defaults.user, Limits::NONE);
            assert!(defaults.check(server).is_ok());
        }
        assert_eq!(Limits::NONE.on(host(8, 4)), Limits::NONE);
        assert_eq!(Limits::NONE.describe(), "no memory limit, all cores");
        assert_eq!(limits(8 * GB, 2).describe(), "8192 MB, 2 cores");
    }

    #[test]
    fn only_what_the_server_has_can_be_chosen() {
        let server = host(30, 12);
        let with = |user| Settings {
            user,
            ..Settings::defaults(server)
        };
        assert!(with(limits(30 * GB, 12)).check(server).is_ok());
        assert!(with(limits(MIN_MEMORY_MB, 1)).check(server).is_ok());
        // No limit on one and a limit on the other.
        let memory_only = Limits {
            memory_mb: Some(4 * GB),
            cpus: None,
        };
        assert!(with(memory_only).check(server).is_ok());
        for (memory, cpus) in [(31 * GB, 2), (512, 2), (0, 2), (8 * GB, 0), (8 * GB, 13)] {
            let error = with(limits(memory, cpus)).check(server).unwrap_err();
            assert!(error.contains("other users"), "{error}");
        }
        // Moved to a smaller server: what was chosen is brought down to it.
        assert_eq!(limits(30 * GB, 12).on(host(8, 4)), limits(8 * GB, 4));
    }

    #[test]
    fn limits_chosen_before_no_limit_existed_are_read() {
        let saved: Settings = serde_json::from_str(
            r#"{"admin":{"memoryMb":8192,"cpus":4},"user":{"memoryMb":null,"cpus":null}}"#,
        )
        .unwrap();
        assert_eq!(saved.admin, limits(8 * GB, 4));
        assert_eq!(saved.user, Limits::NONE);
        let json = serde_json::json!(Limits::NONE);
        assert_eq!(json, serde_json::json!({"memoryMb": null, "cpus": null}));
    }

    #[test]
    fn the_server_is_read() {
        let host = Host::read();
        assert!(host.memory_mb > 0 && host.cpus > 0);
    }
}
