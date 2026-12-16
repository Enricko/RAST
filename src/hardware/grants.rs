//! What administrators allowed app packages to use: one `app_grants` row per
//! app and device, and the per-device slot settings (see
//! `docs/BROWSER-DESIGN.md` §17.7).
//!
//! A row applies only while the running app comes from the package that was
//! installed when the grant was made, as `PRIVILEGED_HOST_APPS` binds RAST AI
//! by app id and package id. Nothing here is cached: a change takes effect at
//! the next lease request.

use std::collections::BTreeMap;

use sqlx::{Row, SqlitePool};

use crate::{
    db::{get_setting, now_ms, set_setting},
    error::{AppError, AppResult},
};

/// The `settings` row with the slot numbers per device key.
pub const SLOTS_SETTING: &str = "hardware.slots";
/// The most slots an administrator can give a device.
pub const MAX_SLOTS: u32 = 32;
/// Every permission this module keeps starts with this prefix.
const PREFIX: &str = "hardware:";
/// The device key of the CPU.
pub const CPU_KEY: &str = "cpu";
/// The permission of the session launcher (`docs/BROWSER-DESIGN.md` §18.2):
/// one row per app, kept apart from the device grants above.
pub const SESSIONS_PERMISSION: &str = "sessions";
/// The permission of the host API's web apps routes (host API 14, see
/// `crate::apphost::host_webapps`): one row per app, like sessions.
pub const WEBAPPS_PERMISSION: &str = "webapps";
/// The permission of the app engine (host API 16, see
/// `crate::apphost::host_engine`): one row per app, like web apps.
pub const ENGINE_PERMISSION: &str = "engine";

/// One grant row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub app_id: String,
    pub package_id: String,
    /// The device key: a PCI address, a V4L2 node name or `cpu`.
    pub device: String,
    pub granted_by: Option<i64>,
    pub granted_at: i64,
}

/// True for a PCI address (`0000:01:00.0`), a V4L2 node name (`video11`) or
/// `cpu`.
pub fn valid_device_key(key: &str) -> bool {
    if key == CPU_KEY {
        return true;
    }
    if let Some(number) = key.strip_prefix("video") {
        return (1..=3).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit());
    }
    let parts: Vec<&str> = key.split([':', '.']).collect();
    let [domain, bus, device, function] = parts.as_slice() else {
        return false;
    };
    let hex = |s: &str, len: usize| {
        s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    hex(domain, 4)
        && hex(bus, 2)
        && hex(device, 2)
        && function.len() == 1
        && matches!(function.as_bytes()[0], b'0'..=b'7')
}

fn check_key(key: &str) -> AppResult<()> {
    if valid_device_key(key) {
        Ok(())
    } else {
        Err(AppError::bad_request("not a device key"))
    }
}

fn permission(key: &str) -> String {
    format!("{PREFIX}{key}")
}

fn grant_from(row: &sqlx::sqlite::SqliteRow) -> Option<Grant> {
    let permission: String = row.get("permission");
    let device = permission.strip_prefix(PREFIX)?.to_string();
    Some(Grant {
        app_id: row.get("app_id"),
        package_id: row.get("package_id"),
        device,
        granted_by: row.get("granted_by"),
        granted_at: row.get("granted_at"),
    })
}

/// Allows `app_id` (installed from `package_id`) to use the device. A row
/// left by another package under the same app id is replaced.
pub async fn allow(
    pool: &SqlitePool,
    app_id: &str,
    package_id: &str,
    key: &str,
    granted_by: Option<i64>,
) -> AppResult<()> {
    check_key(key)?;
    sqlx::query(
        "INSERT INTO app_grants (app_id, package_id, permission, granted_by, granted_at)
         VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(app_id, permission) DO UPDATE SET
             package_id = excluded.package_id,
             granted_by = excluded.granted_by,
             granted_at = excluded.granted_at",
    )
    .bind(app_id)
    .bind(package_id)
    .bind(permission(key))
    .bind(granted_by)
    .bind(now_ms())
    .execute(pool)
    .await?;
    Ok(())
}

/// Takes the grant back; `true` when a row existed.
pub async fn take_back(pool: &SqlitePool, app_id: &str, key: &str) -> AppResult<bool> {
    check_key(key)?;
    let done = sqlx::query("DELETE FROM app_grants WHERE app_id = ? AND permission = ?")
        .bind(app_id)
        .bind(permission(key))
        .execute(pool)
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Removes every hardware grant of an app, for an uninstalled package. Returns
/// the device keys that were granted.
pub async fn remove_app(pool: &SqlitePool, app_id: &str) -> AppResult<Vec<String>> {
    let rows = sqlx::query(
        "DELETE FROM app_grants WHERE app_id = ? AND permission LIKE 'hardware:%'
         RETURNING app_id, package_id, permission, granted_by, granted_at",
    )
    .bind(app_id)
    .fetch_all(pool)
    .await?;
    let mut devices: Vec<String> = rows
        .iter()
        .filter_map(grant_from)
        .map(|g| g.device)
        .collect();
    devices.sort();
    Ok(devices)
}

/// The app ids that hold hardware grants made for `package_id`.
pub async fn apps_of_package(pool: &SqlitePool, package_id: &str) -> AppResult<Vec<String>> {
    let ids = sqlx::query_scalar(
        "SELECT DISTINCT app_id FROM app_grants WHERE package_id = ? AND permission LIKE 'hardware:%'",
    )
    .bind(package_id)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

/// Removes every hardware grant made for a package, whatever app id it
/// names (an earlier version may have had another). The number removed.
pub async fn remove_package(pool: &SqlitePool, package_id: &str) -> AppResult<u64> {
    let done =
        sqlx::query("DELETE FROM app_grants WHERE package_id = ? AND permission LIKE 'hardware:%'")
            .bind(package_id)
            .execute(pool)
            .await?;
    Ok(done.rows_affected())
}

/// Allows the app (installed from `package_id`) to start sessions.
pub async fn allow_sessions(
    pool: &SqlitePool,
    app_id: &str,
    package_id: &str,
    granted_by: Option<i64>,
) -> AppResult<()> {
    allow_named(pool, app_id, package_id, SESSIONS_PERMISSION, granted_by).await
}

/// Takes the sessions grant back; `true` when a row existed.
pub async fn take_back_sessions(pool: &SqlitePool, app_id: &str) -> AppResult<bool> {
    take_back_named(pool, app_id, SESSIONS_PERMISSION).await
}

/// Whether the running app (its app id, made for its package id) may start
/// sessions.
pub async fn sessions_allowed(
    pool: &SqlitePool,
    app_id: &str,
    package_id: &str,
) -> AppResult<bool> {
    named_allowed(pool, app_id, package_id, SESSIONS_PERMISSION).await
}

/// The app ids that hold a sessions grant made for `package_id`.
pub async fn sessions_apps_of_package(
    pool: &SqlitePool,
    package_id: &str,
) -> AppResult<Vec<String>> {
    named_apps_of_package(pool, package_id, SESSIONS_PERMISSION).await
}

/// Removes every sessions grant made for a package, whatever app id it
/// names. The number removed.
pub async fn remove_sessions_of_package(pool: &SqlitePool, package_id: &str) -> AppResult<u64> {
    remove_named_of_package(pool, package_id, SESSIONS_PERMISSION).await
}

/// Allows the app (installed from `package_id`) to use the web apps routes
/// of the host API (14): see and deploy the server's web apps.
pub async fn allow_webapps(
    pool: &SqlitePool,
    app_id: &str,
    package_id: &str,
    granted_by: Option<i64>,
) -> AppResult<()> {
    allow_named(pool, app_id, package_id, WEBAPPS_PERMISSION, granted_by).await
}

/// Takes the web apps grant back; `true` when a row existed.
pub async fn take_back_webapps(pool: &SqlitePool, app_id: &str) -> AppResult<bool> {
    take_back_named(pool, app_id, WEBAPPS_PERMISSION).await
}

/// Whether the running app (its app id, made for its package id) may use
/// the web apps routes.
pub async fn webapps_allowed(pool: &SqlitePool, app_id: &str, package_id: &str) -> AppResult<bool> {
    named_allowed(pool, app_id, package_id, WEBAPPS_PERMISSION).await
}

/// The app ids that hold a web apps grant made for `package_id`.
pub async fn webapps_apps_of_package(
    pool: &SqlitePool,
    package_id: &str,
) -> AppResult<Vec<String>> {
    named_apps_of_package(pool, package_id, WEBAPPS_PERMISSION).await
}

/// Removes every web apps grant made for a package, whatever app id it
/// names. The number removed.
pub async fn remove_webapps_of_package(pool: &SqlitePool, package_id: &str) -> AppResult<u64> {
    remove_named_of_package(pool, package_id, WEBAPPS_PERMISSION).await
}

/// Allows the app (installed from `package_id`) to run web apps through the
/// app engine (host API 16).
pub async fn allow_engine(
    pool: &SqlitePool,
    app_id: &str,
    package_id: &str,
    granted_by: Option<i64>,
) -> AppResult<()> {
    allow_named(pool, app_id, package_id, ENGINE_PERMISSION, granted_by).await
}

/// Takes the app engine grant back; `true` when a row existed.
pub async fn take_back_engine(pool: &SqlitePool, app_id: &str) -> AppResult<bool> {
    take_back_named(pool, app_id, ENGINE_PERMISSION).await
}

/// Whether the running app (its app id, made for its package id) may use
/// the app engine.
pub async fn engine_allowed(pool: &SqlitePool, app_id: &str, package_id: &str) -> AppResult<bool> {
    named_allowed(pool, app_id, package_id, ENGINE_PERMISSION).await
}

/// The app ids that hold an app engine grant made for `package_id`.
pub async fn engine_apps_of_package(pool: &SqlitePool, package_id: &str) -> AppResult<Vec<String>> {
    named_apps_of_package(pool, package_id, ENGINE_PERMISSION).await
}

/// Removes every app engine grant made for a package, whatever app id it
/// names. The number removed.
pub async fn remove_engine_of_package(pool: &SqlitePool, package_id: &str) -> AppResult<u64> {
    remove_named_of_package(pool, package_id, ENGINE_PERMISSION).await
}

/// One row per app for a permission that names no device.
async fn allow_named(
    pool: &SqlitePool,
    app_id: &str,
    package_id: &str,
    permission: &str,
    granted_by: Option<i64>,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO app_grants (app_id, package_id, permission, granted_by, granted_at)
         VALUES (?, ?, ?, ?, ?)
         ON CONFLICT(app_id, permission) DO UPDATE SET
             package_id = excluded.package_id,
             granted_by = excluded.granted_by,
             granted_at = excluded.granted_at",
    )
    .bind(app_id)
    .bind(package_id)
    .bind(permission)
    .bind(granted_by)
    .bind(now_ms())
    .execute(pool)
    .await?;
    Ok(())
}

async fn take_back_named(pool: &SqlitePool, app_id: &str, permission: &str) -> AppResult<bool> {
    let done = sqlx::query("DELETE FROM app_grants WHERE app_id = ? AND permission = ?")
        .bind(app_id)
        .bind(permission)
        .execute(pool)
        .await?;
    Ok(done.rows_affected() > 0)
}

async fn named_allowed(
    pool: &SqlitePool,
    app_id: &str,
    package_id: &str,
    permission: &str,
) -> AppResult<bool> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM app_grants WHERE app_id = ? AND package_id = ? AND permission = ?",
    )
    .bind(app_id)
    .bind(package_id)
    .bind(permission)
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

async fn named_apps_of_package(
    pool: &SqlitePool,
    package_id: &str,
    permission: &str,
) -> AppResult<Vec<String>> {
    let ids = sqlx::query_scalar(
        "SELECT DISTINCT app_id FROM app_grants WHERE package_id = ? AND permission = ?",
    )
    .bind(package_id)
    .bind(permission)
    .fetch_all(pool)
    .await?;
    Ok(ids)
}

async fn remove_named_of_package(
    pool: &SqlitePool,
    package_id: &str,
    permission: &str,
) -> AppResult<u64> {
    let done = sqlx::query("DELETE FROM app_grants WHERE package_id = ? AND permission = ?")
        .bind(package_id)
        .bind(permission)
        .execute(pool)
        .await?;
    Ok(done.rows_affected())
}

/// The device keys granted to the running app: rows of its app id made for
/// its package id only. One indexed query.
pub async fn devices_for(
    pool: &SqlitePool,
    app_id: &str,
    package_id: &str,
) -> AppResult<Vec<String>> {
    let rows = sqlx::query(
        "SELECT app_id, package_id, permission, granted_by, granted_at FROM app_grants
         WHERE app_id = ? AND package_id = ? AND permission LIKE 'hardware:%'
         ORDER BY permission",
    )
    .bind(app_id)
    .bind(package_id)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .filter_map(grant_from)
        .map(|g| g.device)
        .collect())
}

/// Every hardware grant, for the administrator's page. Rows are listed with
/// their package id; the caller marks those whose package is not the one
/// installed now.
pub async fn list(pool: &SqlitePool) -> AppResult<Vec<Grant>> {
    let rows = sqlx::query(
        "SELECT app_id, package_id, permission, granted_by, granted_at FROM app_grants
         WHERE permission LIKE 'hardware:%' ORDER BY app_id, permission",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().filter_map(grant_from).collect())
}

// --------------------------------------------------------------- slots

/// The slot settings: device key to a number of slots (0–32). A device
/// without an entry uses its default.
pub async fn slot_settings(pool: &SqlitePool) -> BTreeMap<String, u32> {
    let Some(text) = get_setting(pool, SLOTS_SETTING).await else {
        return BTreeMap::new();
    };
    let Ok(raw) = serde_json::from_str::<BTreeMap<String, u32>>(&text) else {
        return BTreeMap::new();
    };
    raw.into_iter()
        .filter(|(key, slots)| valid_device_key(key) && *slots <= MAX_SLOTS)
        .collect()
}

/// Sets the slots of one device (0–32), or `None` for the default.
pub async fn set_slots(pool: &SqlitePool, key: &str, slots: Option<u32>) -> AppResult<()> {
    check_key(key)?;
    if slots.is_some_and(|n| n > MAX_SLOTS) {
        return Err(AppError::bad_request("slots are 0 to 32"));
    }
    let mut all = slot_settings(pool).await;
    match slots {
        Some(n) => all.insert(key.to_string(), n),
        None => all.remove(key),
    };
    let text = serde_json::to_string(&all).map_err(|e| AppError::internal(e.to_string()))?;
    set_setting(pool, SLOTS_SETTING, &text).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db;

    async fn pool() -> (tempfile::TempDir, SqlitePool) {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::connect(&dir.path().join("grants.db"), 2).await.unwrap();
        (dir, pool)
    }

    #[test]
    fn device_keys_are_checked() {
        for good in ["cpu", "0000:00:02.0", "0000:01:00.7", "video11", "video0"] {
            assert!(valid_device_key(good), "{good}");
        }
        for bad in [
            "",
            "renderD128",
            "/dev/video11",
            "video",
            "video1234",
            "0000:00:02.8",
            "0000:00:02",
            "0000:0:02.0",
            "0000:00:0G.0",
            "0000:00:02.0 ",
            "CPU",
        ] {
            assert!(!valid_device_key(bad), "{bad}");
        }
    }

    #[tokio::test]
    async fn grants_round_trip() {
        let (_dir, pool) = pool().await;
        assert!(devices_for(&pool, "browser", "rast-browser")
            .await
            .unwrap()
            .is_empty());
        allow(&pool, "browser", "rast-browser", "cpu", None)
            .await
            .unwrap();
        allow(&pool, "browser", "rast-browser", "0000:00:02.0", None)
            .await
            .unwrap();
        // Allowing twice keeps one row.
        allow(&pool, "browser", "rast-browser", "cpu", None)
            .await
            .unwrap();
        allow(&pool, "agent", "ai-agent", "cpu", None)
            .await
            .unwrap();
        assert_eq!(
            devices_for(&pool, "browser", "rast-browser").await.unwrap(),
            vec!["0000:00:02.0".to_string(), "cpu".to_string()]
        );
        let all = list(&pool).await.unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].app_id, "agent");
        assert!(take_back(&pool, "browser", "cpu").await.unwrap());
        assert!(!take_back(&pool, "browser", "cpu").await.unwrap());
        assert_eq!(
            devices_for(&pool, "browser", "rast-browser").await.unwrap(),
            vec!["0000:00:02.0".to_string()]
        );
        // The other app keeps its grant.
        assert_eq!(
            devices_for(&pool, "agent", "ai-agent").await.unwrap(),
            vec!["cpu".to_string()]
        );
        assert!(allow(&pool, "browser", "rast-browser", "renderD128", None)
            .await
            .is_err());
        assert!(take_back(&pool, "browser", "/dev/video11").await.is_err());
    }

    #[tokio::test]
    async fn rows_bind_the_package_id() {
        let (_dir, pool) = pool().await;
        allow(&pool, "browser", "rast-browser", "cpu", None)
            .await
            .unwrap();
        // Another package under the same app id gets nothing from that row.
        assert!(devices_for(&pool, "browser", "other-package")
            .await
            .unwrap()
            .is_empty());
        // Granting it replaces the row and the first package loses it.
        allow(&pool, "browser", "other-package", "cpu", None)
            .await
            .unwrap();
        assert!(devices_for(&pool, "browser", "rast-browser")
            .await
            .unwrap()
            .is_empty());
        assert_eq!(
            devices_for(&pool, "browser", "other-package")
                .await
                .unwrap(),
            vec!["cpu".to_string()]
        );
        assert_eq!(list(&pool).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn uninstall_removes_the_rows() {
        let (_dir, pool) = pool().await;
        allow(&pool, "browser", "rast-browser", "cpu", None)
            .await
            .unwrap();
        allow(&pool, "browser", "rast-browser", "video11", None)
            .await
            .unwrap();
        allow(&pool, "agent", "ai-agent", "cpu", None)
            .await
            .unwrap();
        // A non-hardware permission of the same app stays.
        sqlx::query(
            "INSERT INTO app_grants (app_id, package_id, permission, granted_at)
             VALUES ('browser', 'rast-browser', 'sessions', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        let removed = remove_app(&pool, "browser").await.unwrap();
        assert_eq!(removed, vec!["cpu".to_string(), "video11".to_string()]);
        assert!(devices_for(&pool, "browser", "rast-browser")
            .await
            .unwrap()
            .is_empty());
        assert_eq!(list(&pool).await.unwrap().len(), 1);
        let kept: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM app_grants WHERE app_id = 'browser'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(kept, 1);
        assert!(remove_app(&pool, "browser").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_sessions_grant_is_its_own_row() {
        let (_dir, pool) = pool().await;
        assert!(!sessions_allowed(&pool, "browser", "rast-browser")
            .await
            .unwrap());
        allow_sessions(&pool, "browser", "rast-browser", None)
            .await
            .unwrap();
        assert!(sessions_allowed(&pool, "browser", "rast-browser")
            .await
            .unwrap());
        // Another package under the same app id does not hold it, and the
        // device list does not show it.
        assert!(!sessions_allowed(&pool, "browser", "other").await.unwrap());
        assert!(list(&pool).await.unwrap().is_empty());
        assert!(devices_for(&pool, "browser", "rast-browser")
            .await
            .unwrap()
            .is_empty());
        assert!(take_back_sessions(&pool, "browser").await.unwrap());
        assert!(!take_back_sessions(&pool, "browser").await.unwrap());
        allow_sessions(&pool, "browser", "rast-browser", None)
            .await
            .unwrap();
        assert_eq!(
            sessions_apps_of_package(&pool, "rast-browser")
                .await
                .unwrap(),
            vec!["browser".to_string()]
        );
        assert_eq!(
            remove_sessions_of_package(&pool, "rast-browser")
                .await
                .unwrap(),
            1
        );
        assert!(!sessions_allowed(&pool, "browser", "rast-browser")
            .await
            .unwrap());
    }

    #[tokio::test]
    async fn slot_settings_round_trip() {
        let (_dir, pool) = pool().await;
        assert!(slot_settings(&pool).await.is_empty());
        set_slots(&pool, "0000:00:02.0", Some(1)).await.unwrap();
        set_slots(&pool, "cpu", Some(0)).await.unwrap();
        set_slots(&pool, "video11", Some(32)).await.unwrap();
        let all = slot_settings(&pool).await;
        assert_eq!(all.get("0000:00:02.0"), Some(&1));
        assert_eq!(all.get("cpu"), Some(&0));
        assert_eq!(all.get("video11"), Some(&32));
        // `None` returns a device to its default.
        set_slots(&pool, "cpu", None).await.unwrap();
        assert!(!slot_settings(&pool).await.contains_key("cpu"));
        // Out of range and unknown keys are refused.
        assert!(set_slots(&pool, "cpu", Some(33)).await.is_err());
        assert!(set_slots(&pool, "gpu0", Some(1)).await.is_err());
        // Entries a hand edit made invalid are ignored.
        set_setting(
            &pool,
            SLOTS_SETTING,
            r#"{"cpu": 99, "gpu0": 2, "video11": 3}"#,
        )
        .await
        .unwrap();
        let all = slot_settings(&pool).await;
        assert_eq!(all.len(), 1);
        assert_eq!(all.get("video11"), Some(&3));
        set_setting(&pool, SLOTS_SETTING, "not json").await.unwrap();
        assert!(slot_settings(&pool).await.is_empty());
    }
}
