//! Persistent per-user notifications for all RAST activities and apps.
//!
//! Notifications are stored in SQLite (bounded to the latest 200 per account)
//! and streamed in real time over the SSE event bus (`notification.created` and
//! `notification.changed`) so every open tab/browser stays in sync.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};

use crate::{
    db,
    error::{AppError, AppResult},
    events::EventBus,
};

pub const MAX_NOTIFICATIONS_PER_USER: i64 = 200;
const MAX_TITLE_LEN: usize = 160;
const MAX_BODY_LEN: usize = 1000;
const MAX_APP_NAME_LEN: usize = 64;
const MAX_APP_ID_LEN: usize = 64;
const MAX_ACTION_PARAMS_LEN: usize = 2048;

pub const KINDS: &[&str] = &["info", "success", "warning", "error"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationDto {
    pub id: String,
    pub app_id: String,
    pub app_name: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub action_app: Option<String>,
    pub action_params: Option<Value>,
    pub read: bool,
    pub read_at: Option<i64>,
    pub created_at: i64,
}

#[derive(Debug, Clone)]
pub struct NewNotification {
    pub app_id: String,
    pub app_name: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub action_app: Option<String>,
    pub action_params: Option<Value>,
    /// Optional client session id so the originating tab can avoid showing a
    /// duplicate popup when it already displayed a local toast.
    pub origin_session_id: Option<String>,
    pub job_id: Option<String>,
}

impl NewNotification {
    pub fn new(
        app_id: impl Into<String>,
        app_name: impl Into<String>,
        kind: impl Into<String>,
        title: impl Into<String>,
    ) -> Self {
        Self {
            app_id: app_id.into(),
            app_name: app_name.into(),
            kind: kind.into(),
            title: title.into(),
            body: String::new(),
            action_app: None,
            action_params: None,
            origin_session_id: None,
            job_id: None,
        }
    }

    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = body.into();
        self
    }

    /// The background job it tells the outcome of.
    pub fn job(mut self, id: impl Into<String>) -> Self {
        self.job_id = Some(id.into());
        self
    }

    pub fn action(mut self, app_id: impl Into<String>, params: Option<Value>) -> Self {
        self.action_app = Some(app_id.into());
        self.action_params = params;
        self
    }
}

fn clean_text(raw: &str, max: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= max {
        return trimmed.to_string();
    }
    let mut cut = max;
    while cut > 0 && !trimmed.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}…", &trimmed[..cut])
}

fn clean_app_id(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(MAX_APP_ID_LEN)
        .collect();
    if cleaned.is_empty() {
        "system".to_string()
    } else {
        cleaned
    }
}

pub fn normalize_kind(raw: &str) -> AppResult<String> {
    let lowered = raw.trim().to_ascii_lowercase();
    if KINDS.contains(&lowered.as_str()) {
        Ok(lowered)
    } else {
        Err(AppError::bad_request(
            "notification kind must be info, success, warning or error",
        ))
    }
}

fn row_to_dto(row: &sqlx::sqlite::SqliteRow) -> NotificationDto {
    let read_at: Option<i64> = row.get("read_at");
    let raw_params: Option<String> = row.get("action_params");
    NotificationDto {
        id: row.get("id"),
        app_id: row.get("app_id"),
        app_name: row.get("app_name"),
        kind: row.get("kind"),
        title: row.get("title"),
        body: row.get("body"),
        action_app: row.get("action_app"),
        action_params: raw_params.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
        read: read_at.is_some(),
        read_at,
        created_at: row.get("created_at"),
    }
}

/// Insert a notification for `user_id`, prune older items beyond the per-user
/// cap, and broadcast `notification.created` over SSE.
pub async fn create(
    pool: &SqlitePool,
    events: &EventBus,
    user_id: i64,
    input: NewNotification,
) -> AppResult<NotificationDto> {
    let title = clean_text(&input.title, MAX_TITLE_LEN);
    if title.is_empty() {
        return Err(AppError::bad_request("notification title is required"));
    }
    let body = clean_text(&input.body, MAX_BODY_LEN);
    let kind = normalize_kind(if input.kind.trim().is_empty() {
        "info"
    } else {
        &input.kind
    })?;
    let app_id = clean_app_id(&input.app_id);
    let app_name = {
        let name = clean_text(&input.app_name, MAX_APP_NAME_LEN);
        if name.is_empty() {
            "RAST".to_string()
        } else {
            name
        }
    };
    let action_app = input
        .action_app
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(clean_app_id);
    let action_params_str = match input.action_params {
        Some(ref v) if !v.is_null() => {
            let encoded = serde_json::to_string(v).unwrap_or_default();
            if encoded.len() > MAX_ACTION_PARAMS_LEN {
                return Err(AppError::bad_request("actionParams is too large"));
            }
            Some(encoded)
        }
        _ => None,
    };

    let id = uuid::Uuid::new_v4().to_string();
    let now = db::now_ms();
    sqlx::query(
        "INSERT INTO notifications
            (id, user_id, app_id, app_name, kind, title, body, action_app, action_params, read_at, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?)",
    )
    .bind(&id)
    .bind(user_id)
    .bind(&app_id)
    .bind(&app_name)
    .bind(&kind)
    .bind(&title)
    .bind(&body)
    .bind(&action_app)
    .bind(&action_params_str)
    .bind(now)
    .execute(pool)
    .await?;

    // Keep storage bounded per user.
    let _ = sqlx::query(
        "DELETE FROM notifications
         WHERE user_id = ?
           AND id NOT IN (
             SELECT id FROM notifications
             WHERE user_id = ?
             ORDER BY created_at DESC, id DESC
             LIMIT ?
           )",
    )
    .bind(user_id)
    .bind(user_id)
    .bind(MAX_NOTIFICATIONS_PER_USER)
    .execute(pool)
    .await;

    let dto = NotificationDto {
        id,
        app_id,
        app_name,
        kind,
        title,
        body,
        action_app,
        action_params: action_params_str.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
        read: false,
        read_at: None,
        created_at: now,
    };

    let unread = unread_count(pool, user_id).await.unwrap_or(1);
    events.publish_user(
        "notification.created",
        user_id,
        json!({
            "notification": dto,
            "unreadCount": unread,
            "originSessionId": input.origin_session_id,
            "jobId": input.job_id,
        }),
    );
    Ok(dto)
}

/// Resolve recipient user ids for admin-only notifications.
pub async fn active_admin_ids(pool: &SqlitePool) -> AppResult<Vec<i64>> {
    let ids: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM users WHERE role = 'admin' AND active = 1")
            .fetch_all(pool)
            .await?;
    Ok(ids)
}

/// Resolve all active user ids (for broadcast notifications).
pub async fn active_user_ids(pool: &SqlitePool) -> AppResult<Vec<i64>> {
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM users WHERE active = 1")
        .fetch_all(pool)
        .await?;
    Ok(ids)
}

/// Create the same notification for multiple users (best-effort, deduplicated).
pub async fn create_for_users(
    pool: &SqlitePool,
    events: &EventBus,
    user_ids: Vec<i64>,
    input: NewNotification,
) -> usize {
    let mut seen = std::collections::HashSet::new();
    let mut delivered = 0usize;
    for uid in user_ids {
        if !seen.insert(uid) {
            continue;
        }
        if create(pool, events, uid, input.clone()).await.is_ok() {
            delivered += 1;
        }
    }
    delivered
}

pub async fn unread_count(pool: &SqlitePool, user_id: i64) -> AppResult<i64> {
    let count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM notifications WHERE user_id = ? AND read_at IS NULL",
    )
    .bind(user_id)
    .fetch_one(pool)
    .await?;
    Ok(count)
}

pub async fn list(
    pool: &SqlitePool,
    user_id: i64,
    limit: i64,
    unread_only: bool,
) -> AppResult<(Vec<NotificationDto>, i64)> {
    let limit = limit.clamp(1, MAX_NOTIFICATIONS_PER_USER);
    let rows = if unread_only {
        sqlx::query(
            "SELECT id, app_id, app_name, kind, title, body, action_app, action_params, read_at, created_at
             FROM notifications
             WHERE user_id = ? AND read_at IS NULL
             ORDER BY created_at DESC, id DESC
             LIMIT ?",
        )
        .bind(user_id)
        .bind(limit)
        .fetch_all(pool)
        .await?
    } else {
        sqlx::query(
            "SELECT id, app_id, app_name, kind, title, body, action_app, action_params, read_at, created_at
             FROM notifications
             WHERE user_id = ?
             ORDER BY created_at DESC, id DESC
             LIMIT ?",
        )
        .bind(user_id)
        .bind(limit)
        .fetch_all(pool)
        .await?
    };
    let items = rows.iter().map(row_to_dto).collect();
    let unread = unread_count(pool, user_id).await?;
    Ok((items, unread))
}

pub async fn mark_read(
    pool: &SqlitePool,
    events: &EventBus,
    user_id: i64,
    id: &str,
) -> AppResult<i64> {
    let now = db::now_ms();
    sqlx::query(
        "UPDATE notifications SET read_at = COALESCE(read_at, ?) WHERE id = ? AND user_id = ?",
    )
    .bind(now)
    .bind(id)
    .bind(user_id)
    .execute(pool)
    .await?;
    let unread = unread_count(pool, user_id).await?;
    events.publish_user(
        "notification.changed",
        user_id,
        json!({ "reason": "read", "id": id, "unreadCount": unread }),
    );
    Ok(unread)
}

pub async fn mark_all_read(pool: &SqlitePool, events: &EventBus, user_id: i64) -> AppResult<i64> {
    let now = db::now_ms();
    sqlx::query("UPDATE notifications SET read_at = ? WHERE user_id = ? AND read_at IS NULL")
        .bind(now)
        .bind(user_id)
        .execute(pool)
        .await?;
    events.publish_user(
        "notification.changed",
        user_id,
        json!({ "reason": "read_all", "unreadCount": 0 }),
    );
    Ok(0)
}

pub async fn delete(
    pool: &SqlitePool,
    events: &EventBus,
    user_id: i64,
    id: &str,
) -> AppResult<i64> {
    sqlx::query("DELETE FROM notifications WHERE id = ? AND user_id = ?")
        .bind(id)
        .bind(user_id)
        .execute(pool)
        .await?;
    let unread = unread_count(pool, user_id).await?;
    events.publish_user(
        "notification.changed",
        user_id,
        json!({ "reason": "delete", "id": id, "unreadCount": unread }),
    );
    Ok(unread)
}

pub async fn clear_all(pool: &SqlitePool, events: &EventBus, user_id: i64) -> AppResult<i64> {
    sqlx::query("DELETE FROM notifications WHERE user_id = ?")
        .bind(user_id)
        .execute(pool)
        .await?;
    events.publish_user(
        "notification.changed",
        user_id,
        json!({ "reason": "clear", "unreadCount": 0 }),
    );
    Ok(0)
}

/// Map a completed/failed background job to a friendly user notification.
pub async fn notify_job_outcome(
    pool: &SqlitePool,
    events: &EventBus,
    (job_id, job_kind): (&str, &str),
    owner: Option<i64>,
    success: bool,
    detail: &str,
) {
    let (app_id, app_name, action_label) = match job_kind {
        k if k.starts_with("package") => ("packages", "App Center", "Package task"),
        k if k.starts_with("backup") => ("backup", "Backup Center", "Backup"),
        k if k.starts_with("file") => ("files", "File Station", "File operation"),
        k if k.starts_with("docker") || k.starts_with("app.") => {
            ("applications", "Docker", "Application task")
        }
        _ => ("system", "RAST", "Background task"),
    };

    let title = if success {
        format!("{action_label} completed")
    } else {
        format!("{action_label} failed")
    };
    let kind = if success { "success" } else { "error" };
    let mut notif = NewNotification::new(app_id, app_name, kind, title)
        .body(detail)
        .job(job_id);
    if app_id != "system" {
        notif = notif.action(app_id, None);
    }

    let recipients = match owner {
        Some(uid) => vec![uid],
        None => active_admin_ids(pool).await.unwrap_or_default(),
    };
    if !recipients.is_empty() {
        create_for_users(pool, events, recipients, notif).await;
    }
}
