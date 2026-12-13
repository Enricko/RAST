//! Control-panel settings (admin), jobs and SSE endpoints.

use axum::{extract::State, routing::get, Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    audit::{self, AuditLog},
    auth::AdminUser,
    codeserver::{
        limits::{self, Host},
        workspaces::installed_version,
        CODE,
    },
    db,
    error::{AppError, AppResult},
    state::AppState,
};

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/settings", get(get_settings).patch(update_settings))
        .route("/api/settings/storage", get(storage_settings))
        .route(
            "/api/settings/vscode",
            get(vscode_limits).put(set_vscode_limits),
        )
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsDto {
    pub site_name: String,
    pub login_message: String,
    pub audit_retention_days: i64,
    pub trash_retention_days: i64,
    pub default_quota_bytes: i64,
    pub require_two_factor: String,
    pub config: Value,
}

async fn read_setting(pool: &sqlx::SqlitePool, key: &str, default: &str) -> String {
    db::get_setting(pool, key)
        .await
        .unwrap_or_else(|| default.to_string())
}

/// GET /api/settings
pub async fn get_settings(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<SettingsDto>> {
    let site_name = read_setting(&state.db, "siteName", crate::NAME).await;
    let login_message = read_setting(&state.db, "loginMessage", "").await;
    let audit_retention_days = read_setting(&state.db, "auditRetentionDays", "90")
        .await
        .parse()
        .unwrap_or(90);
    let trash_retention_days = read_setting(&state.db, "trashRetentionDays", "30")
        .await
        .parse()
        .unwrap_or(30);
    let default_quota_bytes = read_setting(
        &state.db,
        "defaultQuotaBytes",
        &state.config.default_quota_bytes.to_string(),
    )
    .await
    .parse()
    .unwrap_or(state.config.default_quota_bytes as i64);

    let require_two_factor = crate::auth::totp::enforcement_policy(&state.db)
        .await
        .as_str()
        .to_string();

    Ok(Json(SettingsDto {
        site_name,
        login_message,
        audit_retention_days,
        trash_retention_days,
        default_quota_bytes,
        require_two_factor,
        config: json!({
            "bind": state.config.bind.to_string(),
            "publicUrl": state.config.public_url,
            "dataDir": state.config.data_dir.display().to_string(),
            "storageDir": state.config.storage_dir.display().to_string(),
            "sessionTtlHours": state.config.session_ttl_hours,
            "monitorIntervalSecs": state.config.monitor_interval_secs,
            "maxUploadBytes": state.config.max_upload_bytes,
            "dockerEnabled": state.config.docker_enabled,
            "secureCookies": state.config.secure_cookies,
            "registrationEnabled": false,
            "readOnly": ["bind", "dataDir", "storageDir", "sessionTtlHours",
                         "monitorIntervalSecs", "maxUploadBytes", "dockerEnabled"],
        }),
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSettingsRequest {
    pub site_name: Option<String>,
    pub login_message: Option<String>,
    pub audit_retention_days: Option<i64>,
    pub trash_retention_days: Option<i64>,
    pub default_quota_bytes: Option<i64>,
    pub require_two_factor: Option<String>,
}

/// PATCH /api/settings
pub async fn update_settings(
    State(state): State<AppState>,
    admin: AdminUser,
    Json(body): Json<UpdateSettingsRequest>,
) -> AppResult<Json<SettingsDto>> {
    let mut changed: Vec<&str> = Vec::new();
    if let Some(name) = body.site_name {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 64 {
            return Err(AppError::bad_request("site name must be 1-64 characters"));
        }
        db::set_setting(&state.db, "siteName", name).await?;
        changed.push("siteName");
    }
    if let Some(msg) = body.login_message {
        if msg.chars().count() > 200 {
            return Err(AppError::bad_request(
                "login message must be at most 200 characters",
            ));
        }
        db::set_setting(&state.db, "loginMessage", msg.trim()).await?;
        changed.push("loginMessage");
    }
    if let Some(days) = body.audit_retention_days {
        if !(1..=3650).contains(&days) {
            return Err(AppError::bad_request(
                "audit retention must be between 1 and 3650 days",
            ));
        }
        db::set_setting(&state.db, "auditRetentionDays", &days.to_string()).await?;
        changed.push("auditRetentionDays");
    }
    if let Some(days) = body.trash_retention_days {
        if !(1..=3650).contains(&days) {
            return Err(AppError::bad_request(
                "trash retention must be between 1 and 3650 days",
            ));
        }
        db::set_setting(&state.db, "trashRetentionDays", &days.to_string()).await?;
        changed.push("trashRetentionDays");
    }
    if let Some(quota) = body.default_quota_bytes {
        if !(0..=1024i64.pow(4)).contains(&quota) {
            return Err(AppError::bad_request("invalid default quota"));
        }
        db::set_setting(&state.db, "defaultQuotaBytes", &quota.to_string()).await?;
        changed.push("defaultQuotaBytes");
    }
    if let Some(raw_policy) = body.require_two_factor {
        let policy = crate::auth::totp::TwoFactorPolicy::parse(&raw_policy).ok_or_else(|| {
            AppError::bad_request("requireTwoFactor must be one of: off, admins, all")
        })?;
        if policy.applies_to(admin.0.role)
            && !crate::auth::totp::is_enabled(&state.db, admin.0.id).await?
        {
            return Err(AppError::bad_request(
                "enable 2FA on your own administrator account first before enforcing 2FA",
            ));
        }
        db::set_setting(
            &state.db,
            crate::auth::totp::TwoFactorPolicy::SETTING_KEY,
            policy.as_str(),
        )
        .await?;
        changed.push("requireTwoFactor");
    }
    state
        .events
        .publish_admin("settings.changed", json!({"keys": changed}));
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("settings.update")
            .actor(&admin.0)
            .object("settings", changed.join(","))
            .success(),
    )
    .await;
    get_settings(State(state), admin).await
}

/// GET /api/settings/vscode — the memory and cores VS Code may use, the
/// defaults, what the server has, and whether VS Code is installed.
pub async fn vscode_limits(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<Value>> {
    let host = Host::read();
    let settings = limits::load(&state, host).await?;
    Ok(Json(vscode_view(&state, host, settings)))
}

fn vscode_view(state: &AppState, host: Host, settings: limits::Settings) -> Value {
    json!({
        "installed": installed_version(state, &CODE).is_some(),
        "admin": settings.admin,
        "user": settings.user,
        "defaults": limits::Settings::defaults(host),
        "minMemoryMb": limits::MIN_MEMORY_MB,
        "host": host,
    })
}

/// PUT /api/settings/vscode `{admin: {memoryMb, cpus}, user: {…}}` — choose
/// them; VS Codes that run get them at once, except less memory.
pub async fn set_vscode_limits(
    State(state): State<AppState>,
    admin: AdminUser,
    Json(body): Json<limits::Settings>,
) -> AppResult<Json<Value>> {
    let host = Host::read();
    body.check(host).map_err(AppError::bad_request)?;
    limits::save(&state, body).await?;
    state
        .events
        .publish_admin("settings.changed", json!({"keys": ["vscodeLimits"]}));
    let detail = format!(
        "administrators {} MB, {} cores; others {} MB, {} cores",
        body.admin.memory_mb, body.admin.cpus, body.user.memory_mb, body.user.cpus
    );
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("settings.update")
            .actor(&admin.0)
            .object("settings", "vscodeLimits")
            .detail(detail)
            .success(),
    )
    .await;
    let applied = state.code.apply_limits(&state).await.unwrap_or_default();
    let mut view = vscode_view(&state, host, body);
    view["applied"] = json!(applied);
    Ok(Json(view))
}

/// GET /api/settings/storage — storage locations and filesystem capacity.
pub async fn storage_settings(
    State(state): State<AppState>,
    _admin: AdminUser,
) -> AppResult<Json<Value>> {
    let cfg = &state.config;
    let homes: Vec<String> = std::fs::read_dir(cfg.homes_dir())
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .take(1000)
                .collect()
        })
        .unwrap_or_default();
    let shared: Vec<String> = std::fs::read_dir(cfg.shared_dir())
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .take(1000)
                .collect()
        })
        .unwrap_or_default();
    let mut total_size: u64 = 0;
    for entry in walkdir::WalkDir::new(cfg.storage_dir.clone())
        .max_depth(12)
        .into_iter()
        .flatten()
    {
        if entry.file_type().is_file() {
            total_size += entry.metadata().map(|m| m.len()).unwrap_or(0);
        }
    }
    Ok(Json(json!({
        "dataDir": cfg.data_dir.display().to_string(),
        "storageDir": cfg.storage_dir.display().to_string(),
        "homesDir": cfg.homes_dir().display().to_string(),
        "sharedDir": cfg.shared_dir().display().to_string(),
        "trashDir": cfg.trash_dir().display().to_string(),
        "homes": homes,
        "sharedFolders": shared,
        "usedBytes": total_size,
        "filesystem": filesystem_usage(&cfg.storage_dir),
    })))
}

/// Filesystem capacity for a path, resolved through the deepest matching mount.
pub fn filesystem_usage(path: &std::path::Path) -> Value {
    match sysinfo::Disks::new_with_refreshed_list() {
        Ok(disks) => {
            let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let mut best: Option<&sysinfo::Disk> = None;
            for disk in &disks {
                let mount = disk.mount_point();
                if canonical.starts_with(mount)
                    && best
                        .map(|b| mount.as_os_str().len() > b.mount_point().as_os_str().len())
                        .unwrap_or(true)
                {
                    best = Some(disk);
                }
            }
            match best {
                Some(d) => json!({
                    "available": true,
                    "mountPoint": d.mount_point().display().to_string(),
                    "filesystem": d.name().to_string_lossy(),
                    "totalBytes": d.total_space(),
                    "availableBytes": d.available_space(),
                    "usedBytes": d.total_space().saturating_sub(d.available_space()),
                }),
                None => json!({"available": false, "reason": "no matching mount"}),
            }
        }
        Err(e) => json!({"available": false, "reason": format!("{e}")}),
    }
}
