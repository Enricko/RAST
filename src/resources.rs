//! How much memory and how many processor cores apps may use. By default
//! none: an app uses the server as a program uses a desktop computer.
//! Administrators can choose limits in Control Panel → Settings → App
//! resources, one for administrators and one for everyone else
//! ([`Settings`], one row in `settings`). They hold for every app:
//!
//! * what runs for one account gets its account's limits: VS Code, the
//!   Android phone, the browser sessions of App Center apps, and the
//!   Terminal sandboxes of accounts that are not administrators;
//! * an App Center app's own server is shared by everyone, so it gets the
//!   larger of the two ([`Settings::shared`]).
//!
//! What runs in Docker gets `--memory` and `--cpus`; what runs as a systemd
//! unit gets [`systemd_properties`]. Neither gets a limit on processes:
//! builds and coding agents start thousands of threads.

use serde::{Deserialize, Serialize};

use sqlx::SqlitePool;

use crate::{auth::Role, error::AppResult};

/// The least memory that can be chosen for a desktop app, in MiB.
pub const MIN_MEMORY_MB: u64 = 1024;
/// The least memory that can be chosen for a deployed web app, in MiB.
pub const MIN_WEB_APP_MEMORY_MB: u64 = 128;
/// Counted as the server's memory when it cannot be read: a choice is kept
/// as it is.
const UNKNOWN_MEMORY_MB: u64 = 64 * 1024;
/// The row in `settings` for [`Settings`] (named when VS Code was the only
/// app it held).
pub const SETTING: &str = "code.limits";

/// What one app may use; `None`: no limit, as on a desktop computer (all of
/// the server's memory and cores).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Limits {
    #[serde(default)]
    pub memory_mb: Option<u64>,
    #[serde(default)]
    pub cpus: Option<u32>,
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
    /// No limit on memory or cores: what an app has until an administrator
    /// chooses.
    pub const NONE: Self = Self {
        memory_mb: None,
        cpus: None,
    };

    pub fn is_none(&self) -> bool {
        *self == Self::NONE
    }

    /// These limits on this server: Docker refuses more cores than there are,
    /// and more memory than there is would be no limit.
    pub fn on(self, host: Host) -> Self {
        self.on_with_min(host, MIN_MEMORY_MB)
    }

    /// Same as [`Self::on`], with a caller-chosen floor (e.g. deployed web
    /// apps may run with 128 MiB).
    pub fn on_with_min(self, host: Host, min_memory_mb: u64) -> Self {
        Self {
            memory_mb: self.memory_mb.map(|memory| {
                memory
                    .min(host.memory_mb.max(min_memory_mb))
                    .max(min_memory_mb)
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

    /// Whether these can be chosen on this server (`who` names them in the
    /// message).
    pub fn check(self, who: &str, host: Host) -> Result<(), String> {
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

    /// `docker run` and `docker create` arguments: none for no limit.
    pub fn docker_args(self) -> Vec<String> {
        let mut args = Vec::new();
        if let Some(memory) = self.memory_mb {
            let size = format!("{memory}m");
            args.extend([
                "--memory".into(),
                size.clone(),
                "--memory-swap".into(),
                size,
            ]);
        }
        if let Some(cpus) = self.cpus {
            args.extend(["--cpus".into(), cpus.to_string()]);
        }
        args
    }
}

/// A systemd unit's properties for these limits. The kernel reclaims
/// memory from 90 % of a memory limit before it ends anything; no limit on
/// tasks (threads), since builds and agents start thousands.
pub fn systemd_properties(limits: Limits) -> Vec<String> {
    let mut properties = Vec::new();
    if let Some(memory) = limits.memory_mb {
        properties.push(format!("MemoryHigh={}M", memory * 9 / 10));
        properties.push(format!("MemoryMax={memory}M"));
    }
    if let Some(cpus) = limits.cpus {
        properties.push(format!("CPUQuota={}%", u64::from(cpus) * 100));
    }
    properties.push("TasksMax=infinity".into());
    properties
}

/// The limits administrators chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub admin: Limits,
    pub user: Limits,
}

impl Settings {
    /// What applies until someone chooses: no limit, as on a desktop
    /// computer. Administrators set one where a server is shared.
    pub const NONE: Self = Self {
        admin: Limits::NONE,
        user: Limits::NONE,
    };

    pub fn check(self, host: Host) -> Result<(), String> {
        self.admin.check("administrators", host)?;
        self.user.check("other users", host)
    }

    /// What an account's own apps get.
    pub fn of(&self, role: Role) -> Limits {
        if role == Role::Admin {
            self.admin
        } else {
            self.user
        }
    }

    /// What an app's own server gets: everyone uses it, so the larger of
    /// the two, and no limit where either has none.
    pub fn shared(&self) -> Limits {
        let (a, u) = (self.admin, self.user);
        Limits {
            memory_mb: a.memory_mb.zip(u.memory_mb).map(|(a, u)| a.max(u)),
            cpus: a.cpus.zip(u.cpus).map(|(a, u)| a.max(u)),
        }
    }

    /// These settings on this server ([`Limits::on`]).
    pub fn on(self, host: Host) -> Self {
        Self {
            admin: self.admin.on(host),
            user: self.user.on(host),
        }
    }
}

/// The limits in use on this server. A value that cannot be read counts as
/// none chosen.
pub async fn load(db: &SqlitePool, host: Host) -> AppResult<Settings> {
    let saved: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
        .bind(SETTING)
        .fetch_optional(db)
        .await?;
    Ok(saved
        .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
        // The server may have less than when they were chosen.
        .map_or(Settings::NONE, |saved| saved.on(host)))
}

pub async fn save(db: &SqlitePool, settings: Settings) -> AppResult<()> {
    let text = serde_json::json!(settings).to_string();
    crate::db::set_setting(db, SETTING, &text).await
}

/// [`load`] on this server; none when they cannot be read.
async fn settings(db: &SqlitePool) -> Settings {
    load(db, Host::read()).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "cannot read the apps' limits; using none");
        Settings::NONE
    })
}

/// What an account's own apps get ([`Settings::of`]).
pub async fn for_role(db: &SqlitePool, role: Role) -> Limits {
    settings(db).await.of(role)
}

/// What an account's own apps get, by its id; none for an account that is
/// gone.
pub async fn for_account(db: &SqlitePool, account: i64) -> Limits {
    match crate::users::find_by_id(db, account).await {
        Ok(Some(user)) => for_role(db, user.role).await,
        _ => Limits::NONE,
    }
}

/// What an app's own server gets ([`Settings::shared`]).
pub async fn shared(db: &SqlitePool) -> Limits {
    settings(db).await.shared()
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
    fn no_limit_is_no_argument_and_no_property() {
        assert!(Limits::NONE.docker_args().is_empty());
        assert_eq!(systemd_properties(Limits::NONE), ["TasksMax=infinity"]);
        assert_eq!(
            limits(4 * GB, 2).docker_args(),
            ["--memory", "4096m", "--memory-swap", "4096m", "--cpus", "2"]
        );
        assert_eq!(
            systemd_properties(limits(2 * GB, 3)),
            [
                "MemoryHigh=1843M",
                "MemoryMax=2048M",
                "CPUQuota=300%",
                "TasksMax=infinity"
            ]
        );
        let memory_only = Limits {
            memory_mb: Some(GB),
            cpus: None,
        };
        assert_eq!(
            memory_only.docker_args(),
            ["--memory", "1024m", "--memory-swap", "1024m"]
        );
    }

    #[test]
    fn by_default_there_is_no_limit() {
        for server in [host(30, 12), host(1, 1)] {
            assert!(Settings::NONE.check(server).is_ok());
            assert_eq!(Settings::NONE.of(Role::Admin), Limits::NONE);
            assert_eq!(Settings::NONE.shared(), Limits::NONE);
        }
        assert_eq!(Limits::NONE.on(host(8, 4)), Limits::NONE);
        assert_eq!(Limits::NONE.describe(), "no memory limit, all cores");
        assert_eq!(limits(8 * GB, 2).describe(), "8192 MB, 2 cores");
    }

    #[test]
    fn each_account_gets_its_row_and_a_shared_server_the_larger() {
        let settings = Settings {
            admin: limits(8 * GB, 6),
            user: Limits {
                memory_mb: Some(4 * GB),
                cpus: None,
            },
        };
        assert_eq!(settings.of(Role::Admin), limits(8 * GB, 6));
        assert_eq!(settings.of(Role::User), settings.user);
        assert_eq!(
            settings.shared(),
            Limits {
                memory_mb: Some(8 * GB),
                cpus: None,
            }
        );
    }

    #[test]
    fn only_what_the_server_has_can_be_chosen() {
        let server = host(30, 12);
        let with = |user| Settings {
            user,
            ..Settings::NONE
        };
        assert!(with(limits(30 * GB, 12)).check(server).is_ok());
        assert!(with(limits(MIN_MEMORY_MB, 1)).check(server).is_ok());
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
