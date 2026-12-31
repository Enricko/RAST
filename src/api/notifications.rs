//! Authenticated Notification Center HTTP endpoints (`/api/notifications`).

use axum::{
    extract::{Path, Query, State},
    routing::{delete, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    auth::AuthUser,
    error::AppResult,
    notifications::{self, NewNotification},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/notifications",
            get(list_notifications)
                .post(create_notification)
                .delete(clear_notifications),
        )
        .route("/api/notifications/read-all", post(read_all_notifications))
        .route("/api/notifications/{id}/read", post(read_notification))
        .route("/api/notifications/{id}", delete(delete_notification))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct ListQuery {
    limit: Option<i64>,
    unread_only: Option<bool>,
}

async fn list_notifications(
    State(state): State<AppState>,
    user: AuthUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<Value>> {
    // They are for the account itself, not for somebody with less than it has.
    if user.is_limited() {
        return Ok(Json(json!({ "items": [], "unreadCount": 0 })));
    }
    let limit = query.limit.unwrap_or(50);
    let unread_only = query.unread_only.unwrap_or(false);
    let (items, unread_count) = notifications::list(&state.db, user.id, limit, unread_only).await?;
    Ok(Json(json!({
        "items": items,
        "unreadCount": unread_count,
    })))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct CreateBody {
    app_id: Option<String>,
    app_name: Option<String>,
    kind: Option<String>,
    title: String,
    body: Option<String>,
    action_app: Option<String>,
    action_params: Option<Value>,
}

async fn create_notification(
    State(state): State<AppState>,
    user: AuthUser,
    Json(body): Json<CreateBody>,
) -> AppResult<Json<Value>> {
    let input = NewNotification {
        app_id: body.app_id.unwrap_or_else(|| "system".to_string()),
        app_name: body.app_name.unwrap_or_else(|| "RAST".to_string()),
        kind: body.kind.unwrap_or_else(|| "info".to_string()),
        title: body.title,
        body: body.body.unwrap_or_default(),
        action_app: body.action_app,
        action_params: body.action_params,
        origin_session_id: Some(user.session_id.clone()),
        job_id: None,
    };
    let created = notifications::create(&state.db, &state.events, user.id, input).await?;
    let unread_count = notifications::unread_count(&state.db, user.id).await?;
    Ok(Json(json!({
        "notification": created,
        "unreadCount": unread_count,
    })))
}

async fn read_notification(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let unread_count = notifications::mark_read(&state.db, &state.events, user.id, &id).await?;
    Ok(Json(json!({ "ok": true, "unreadCount": unread_count })))
}

async fn read_all_notifications(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Value>> {
    let unread_count = notifications::mark_all_read(&state.db, &state.events, user.id).await?;
    Ok(Json(json!({ "ok": true, "unreadCount": unread_count })))
}

async fn delete_notification(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let unread_count = notifications::delete(&state.db, &state.events, user.id, &id).await?;
    Ok(Json(json!({ "ok": true, "unreadCount": unread_count })))
}

async fn clear_notifications(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<Json<Value>> {
    let unread_count = notifications::clear_all(&state.db, &state.events, user.id).await?;
    Ok(Json(json!({ "ok": true, "unreadCount": unread_count })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::Role, db, events::EventBus, notifications::NewNotification};

    #[tokio::test]
    async fn notification_lifecycle_persists_and_prunes() {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::connect(&dir.path().join("notif.db"), 4).await.unwrap();
        let events = EventBus::new();

        let uid: i64 = sqlx::query_scalar(
            "INSERT INTO users (username, display_name, password_hash, role, active, created_at, updated_at)
             VALUES ('alice', 'Alice', 'hash', 'user', 1, 1, 1) RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();

        let n1 = notifications::create(
            &pool,
            &events,
            uid,
            NewNotification::new("notes", "Notes", "success", "Saved note.md")
                .body("Stored in /Documents")
                .action("notes", Some(json!({ "path": "/Documents/note.md" }))),
        )
        .await
        .unwrap();
        assert_eq!(n1.app_id, "notes");
        assert_eq!(n1.app_name, "Notes");
        assert!(!n1.read);

        let (items, unread) = notifications::list(&pool, uid, 20, false).await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(unread, 1);

        let unread = notifications::mark_read(&pool, &events, uid, &n1.id)
            .await
            .unwrap();
        assert_eq!(unread, 0);

        let unread = notifications::clear_all(&pool, &events, uid).await.unwrap();
        assert_eq!(unread, 0);
        let (items, _) = notifications::list(&pool, uid, 20, false).await.unwrap();
        assert!(items.is_empty());
        let _ = Role::User;
    }
}
