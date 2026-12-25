//! Share links API.
//!
//! Signed-in routes (`/api/links`) create, list, change and delete links, and
//! administrators set the server's rules for them (`/api/links/rules`). Public
//! routes (`/api/public/links/{token}…`) are what someone who received a link
//! uses: no session, the link's secret is the check. See
//! [`crate::storage::links`] for the security rules.

use std::{
    sync::OnceLock,
    time::{Duration, UNIX_EPOCH},
};

use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, Method},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    api::files::{archive_name, plan_archive, serve_file, zip_response, Disposition},
    audit::{self, AuditLog},
    auth::{self, rate_limit::RateLimiter, AdminUser, AuthUser, ClientIp, PeerAddr},
    error::{AppError, AppResult},
    state::AppState,
    storage::{links, ops, safe_path, zipstream, TEMP_PREFIX},
};

/// Most entries a folder link lists at once.
const MAX_LISTED: usize = 2000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/links", get(list).post(create))
        .route("/api/links/rules", get(rules).put(set_rules))
        .route("/api/links/{id}", patch(change).delete(remove))
}

/// Tell the open windows of a link's owner and of administrators that the
/// links changed.
fn announce(state: &AppState, owner_id: i64, reason: &str) {
    state
        .events
        .publish_user_and_admin("links.changed", owner_id, json!({ "reason": reason }));
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/api/public/links/{token}", get(info))
        .route("/api/public/links/{token}/unlock", post(unlock))
        .route("/api/public/links/{token}/download", get(download))
}

// ---------------------------------------------------------------------------
// Signed-in routes
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub all: Option<bool>,
    /// Look whether each link listed still works.
    #[serde(default)]
    pub check: Option<bool>,
    /// Only links whose path or owner holds this text.
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub page: Option<i64>,
    /// All of them when left out.
    #[serde(default, rename = "perPage")]
    pub per_page: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateRequest {
    pub path: String,
    pub expires_in_hours: i64,
    #[serde(default)]
    pub password: Option<String>,
}

/// GET /api/links — your links (`?all=true`: every account's, administrators),
/// and what the server's rules let you do.
async fn list(
    State(state): State<AppState>,
    user: AuthUser,
    Query(query): Query<ListQuery>,
) -> AppResult<Json<Value>> {
    let mut items =
        links::list(&state.db, &state.secrets, &user, query.all.unwrap_or(false)).await?;
    if let Some(text) = query.q.map(|q| q.trim().to_lowercase()) {
        items.retain(|link| {
            link.path.to_lowercase().contains(&text) || link.owner.to_lowercase().contains(&text)
        });
    }
    let total = items.len();
    let per_page = query.per_page.map(|n| n.clamp(1, 200));
    let page = query.page.unwrap_or(1).max(1);
    if let Some(per_page) = per_page {
        let from = usize::try_from((page - 1).saturating_mul(per_page)).unwrap_or(usize::MAX);
        items = items
            .into_iter()
            .skip(from)
            .take(usize::try_from(per_page).unwrap_or(1))
            .collect();
    }
    if query.check.unwrap_or(false) {
        links::check_states(&state.db, &state.storage, &mut items).await?;
    }
    let rules = links::LinkRules::load(&state.db).await?;
    Ok(Json(json!({
        "items": items,
        "total": total,
        "page": page,
        "perPage": per_page,
        "allowed": rules.let_share(&user),
        "passwordRequired": rules.password_required,
        "onlyWritable": rules.only_writable,
        "maxHours": rules.max_hours,
    })))
}

/// GET /api/links/rules — who may share with links, and how.
async fn rules(State(state): State<AppState>, _admin: AdminUser) -> AppResult<Json<Value>> {
    let rules = links::LinkRules::load(&state.db).await?;
    Ok(Json(rules_view(&rules)))
}

fn rules_view(rules: &links::LinkRules) -> Value {
    json!({ "rules": rules, "longestHours": links::MAX_LINK_HOURS })
}

/// PUT /api/links/rules — set them. Who may share, and from where, holds for
/// the links there are at once; the rest for new and changed ones.
async fn set_rules(
    State(state): State<AppState>,
    admin: AdminUser,
    ip: ClientIp,
    Json(body): Json<links::LinkRules>,
) -> AppResult<Json<Value>> {
    body.save(&state.db).await?;
    // Everyone's File Station offers what the rules allow now.
    state
        .events
        .publish("links.changed", json!({ "reason": "rules" }));
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("settings.update")
            .actor(&admin.0)
            .object("settings", "shareLinks")
            .success()
            .detail(format!(
                "who may share: {}; longest {} hour(s){}{}",
                match body.who {
                    links::WhoShares::Everyone => "everyone with File Station",
                    links::WhoShares::Admins => "administrators",
                    links::WhoShares::Nobody => "nobody",
                },
                body.max_hours,
                if body.password_required {
                    "; password needed"
                } else {
                    ""
                },
                if body.only_writable {
                    "; only folders one may change"
                } else {
                    ""
                },
            ))
            .ip(ip.as_string()),
    )
    .await;
    Ok(Json(rules_view(&body)))
}

/// POST /api/links — share a file or folder.
async fn create(
    State(state): State<AppState>,
    user: AuthUser,
    ip: ClientIp,
    Json(body): Json<CreateRequest>,
) -> AppResult<Json<Value>> {
    let link = links::create(
        &state.db,
        &state.secrets,
        &state.storage,
        &user,
        &body.path,
        body.expires_in_hours,
        body.password.as_deref(),
    )
    .await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("share_link.create")
            .actor(&user)
            .object("share_link", link.id.clone())
            .path(link.path.clone())
            .success()
            .detail(format!(
                "expires in {} hour(s){}",
                body.expires_in_hours,
                if link.has_password { ", password" } else { "" }
            ))
            .ip(ip.as_string()),
    )
    .await;
    announce(&state, user.id, "created");
    Ok(Json(json!({ "link": link })))
}

/// PATCH /api/links/{id} — let your link last longer or shorter, or give it
/// another password (or none).
async fn change(
    State(state): State<AppState>,
    user: AuthUser,
    ip: ClientIp,
    Path(id): Path<String>,
    Json(body): Json<links::LinkChange>,
) -> AppResult<Json<Value>> {
    let mut done = Vec::new();
    if let Some(hours) = body.expires_in_hours {
        done.push(format!("expires in {hours} hour(s)"));
    }
    match body.password.as_deref().map(str::trim) {
        Some("") => done.push("password taken away".to_string()),
        Some(_) => done.push("new password".to_string()),
        None => {}
    }
    if done.is_empty() {
        return Err(AppError::bad_request("nothing to change"));
    }
    let path = links::change(&state.db, &user, &id, body).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("share_link.update")
            .actor(&user)
            .object("share_link", id.clone())
            .path(path)
            .success()
            .detail(done.join(", "))
            .ip(ip.as_string()),
    )
    .await;
    announce(&state, user.id, "changed");
    let link = links::list(&state.db, &state.secrets, &user, false)
        .await?
        .into_iter()
        .find(|link| link.id == id)
        .ok_or(AppError::NotFound("link not found"))?;
    Ok(Json(json!({ "link": link })))
}

/// DELETE /api/links/{id} — stop a link (its owner or an administrator).
async fn remove(
    State(state): State<AppState>,
    user: AuthUser,
    ip: ClientIp,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    let (owner_id, path) = links::delete(&state.db, &user, &id).await?;
    audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog::new("share_link.delete")
            .actor(&user)
            .object("share_link", id)
            .path(path)
            .success()
            .ip(ip.as_string()),
    )
    .await;
    announce(&state, owner_id, "stopped");
    Ok(Json(json!({ "deleted": true })))
}

// ---------------------------------------------------------------------------
// Public routes
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct PublicQuery {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub grant: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct UnlockRequest {
    pub password: String,
}

/// Wrong-password tries per address and link.
fn unlock_limiter() -> &'static RateLimiter {
    static LIMITER: OnceLock<RateLimiter> = OnceLock::new();
    LIMITER.get_or_init(|| RateLimiter::new(10, Duration::from_secs(15 * 60)))
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn gone() -> AppError {
    AppError::NotFound("this link does not exist or has expired")
}

fn caller_ip(state: &AppState, headers: &HeaderMap, peer: PeerAddr) -> String {
    auth::client_ip(headers, peer.0.ip(), &state.config).to_string()
}

/// The link, its owner, and the grant check, shared by the public routes.
async fn open_link(
    state: &AppState,
    token: &str,
    grant: Option<&str>,
) -> AppResult<(links::LinkRecord, AuthUser)> {
    let record = links::find(&state.db, token).await?.ok_or_else(gone)?;
    let owner = links::owner(&state.db, &record).await?.ok_or_else(gone)?;
    if !links::grant_ok(&state.secrets, &record, grant, now_secs()) {
        return Err(AppError::Unauthorized("this link needs its password"));
    }
    Ok((record, owner))
}

/// One entry of a folder link's listing.
fn list_folder_blocking(dir: &std::path::Path, sub: &str) -> Vec<Value> {
    let Ok(read) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<(bool, String, Value)> = Vec::new();
    for entry in read.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if name.starts_with(TEMP_PREFIX) || safe_path::validate_component(&name).is_err() {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        let is_dir = meta.is_dir();
        if !is_dir && !meta.is_file() {
            continue;
        }
        let path = if sub.is_empty() {
            name.clone()
        } else {
            format!("{sub}/{name}")
        };
        entries.push((
            !is_dir,
            name.to_lowercase(),
            json!({
                "name": name,
                "path": path,
                "kind": if is_dir { "dir" } else { "file" },
                "size": if is_dir { 0 } else { meta.len() },
                "modified": ops::modified_ms(&meta),
            }),
        ));
        if entries.len() > MAX_LISTED {
            break;
        }
    }
    entries.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    entries.truncate(MAX_LISTED);
    entries.into_iter().map(|(_, _, value)| value).collect()
}

/// GET /api/public/links/{token}?path=&grant= — what a link holds. A link
/// with a password answers `{"locked": true}` until it is unlocked, and one
/// that leads nowhere is gone, with or without: nobody types a password for it.
async fn info(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(query): Query<PublicQuery>,
) -> AppResult<Json<Value>> {
    let record = links::find(&state.db, &token).await?.ok_or_else(gone)?;
    let owner = links::owner(&state.db, &record).await?.ok_or_else(gone)?;
    let root = links::resolve(&state.db, &state.storage, &owner, &record, None).await?;
    if !links::grant_ok(&state.secrets, &record, query.grant.as_deref(), now_secs()) {
        return Ok(Json(json!({ "locked": true })));
    }
    let sub = query
        .path
        .as_deref()
        .unwrap_or("")
        .trim_matches('/')
        .to_string();
    let target = links::resolve(&state.db, &state.storage, &owner, &record, Some(&sub)).await?;
    let meta = tokio::fs::symlink_metadata(&target.physical).await?;
    let mut body = json!({
        "locked": false,
        "name": archive_name(&root),
        "kind": record.kind,
        "path": sub,
        "expiresAt": record.expires_at,
        "hasPassword": record.needs_password(),
    });
    if meta.is_dir() {
        let dir = target.physical.clone();
        let sub_owned = sub.clone();
        let entries = tokio::task::spawn_blocking(move || list_folder_blocking(&dir, &sub_owned))
            .await
            .map_err(AppError::from)?;
        body["entries"] = Value::Array(entries);
    } else {
        body["size"] = json!(meta.len());
        body["modified"] = json!(ops::modified_ms(&meta));
    }
    Ok(Json(body))
}

/// POST /api/public/links/{token}/unlock — check a link's password and give
/// a grant for the next hour.
async fn unlock(
    State(state): State<AppState>,
    Path(token): Path<String>,
    peer: PeerAddr,
    headers: HeaderMap,
    Json(body): Json<UnlockRequest>,
) -> AppResult<Json<Value>> {
    if !crate::auth::middleware::origin_allowed(&headers, &state.config) {
        return Err(AppError::Forbidden("cross-origin request rejected"));
    }
    let record = links::find(&state.db, &token).await?.ok_or_else(gone)?;
    // A link whose owner is disabled or may no longer use File Station is
    // gone: it gives no grant either.
    links::owner(&state.db, &record).await?.ok_or_else(gone)?;
    let ip = caller_ip(&state, &headers, peer);
    let key = format!("{ip}|{}", record.id);
    if let auth::rate_limit::Decision::Limited { retry_after_secs } = unlock_limiter().check(&key) {
        return Err(AppError::TooManyRequests {
            retry_after_secs,
            message: "too many wrong passwords; try again later",
        });
    }
    if !links::check_password(&record, &body.password).await? {
        audit::record(
            &state.db,
            AuditLog::new("share_link.unlock")
                .anonymous("share link")
                .object("share_link", record.id.clone())
                .path(record.path.clone())
                .denied()
                .detail("wrong password")
                .ip(ip),
        )
        .await;
        return Err(AppError::Forbidden("wrong password"));
    }
    unlock_limiter().reset(&key);
    let grant = links::issue_grant(&state.secrets, &record, now_secs());
    Ok(Json(json!({ "grant": grant })))
}

/// GET /api/public/links/{token}/download?path=&grant= — the file, or a
/// folder (the link's or one inside it) as a zip.
async fn download(
    State(state): State<AppState>,
    Path(token): Path<String>,
    Query(query): Query<PublicQuery>,
    method: Method,
    peer: PeerAddr,
    headers: HeaderMap,
) -> AppResult<Response> {
    let (record, owner) = open_link(&state, &token, query.grant.as_deref()).await?;
    let sub = query.path.as_deref().unwrap_or("");
    let target = links::resolve(&state.db, &state.storage, &owner, &record, Some(sub)).await?;
    let meta = tokio::fs::symlink_metadata(&target.physical).await?;
    let head_only = method == Method::HEAD;
    if !head_only {
        links::record_use(&state.db, &record).await;
        announce(&state, record.owner_id, "used");
        audit::record(
            &state.db,
            AuditLog::new("share_link.download")
                .anonymous("share link")
                .object("share_link", record.id.clone())
                .path(target.logical.as_string())
                .success()
                .detail(format!("link owner {}", owner.username))
                .ip(caller_ip(&state, &headers, peer)),
        )
        .await;
    }
    if meta.is_dir() {
        let name = archive_name(&target);
        let plan = plan_archive(vec![zipstream::ArchiveSource {
            name: name.clone(),
            physical: target.physical.clone(),
            root: target.root_physical.clone(),
        }])
        .await?;
        return Ok(zip_response(plan, &format!("{name}.zip"), head_only));
    }
    let content_type = ops::mime_for_name(target.name());
    let mut response = serve_file(
        &target,
        &headers,
        &content_type,
        Disposition::Attachment,
        None,
    )
    .await?
    .into_response();
    if head_only {
        *response.body_mut() = axum::body::Body::empty();
    }
    Ok(response)
}
