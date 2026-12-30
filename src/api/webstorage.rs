//! Web page apps' storage: what their pages keep in `localStorage` and
//! IndexedDB, kept by RAST for each account.
//!
//! A web page window's page runs in an opaque origin (see
//! `apphost::proxy::WEB_CSP`), where the browser keeps nothing. RAST's
//! script in the page (`web_bridge.js`) gives it both stores and keeps them
//! through the window (`frontend/src/core/web-storage.ts`), which reads and
//! writes them here: an app's settings and what it keeps (WordCraft's added
//! fonts) follow the account to every browser. Each account reads and
//! writes only its own storage, of web page apps it may open.
//!
//! - `GET /api/webstorage/{app}/local`: `{"items": {name: text}}`.
//! - `POST /api/webstorage/{app}/local` `{"set": {name: text}, "remove":
//!   [name], "clear": bool}`: clear first, then remove, then set.
//! - `GET /api/webstorage/{app}/idb`: `{"databases": [{"name", "version"}]}`.
//! - `GET /api/webstorage/{app}/idb/db?name=`: the database as a bundle
//!   (`{"meta", "records": [{"store", "key", "size"}]}`), 404 when the
//!   account has none of that name.
//! - `POST /api/webstorage/{app}/idb/db?name=`: a transaction's changes as a
//!   bundle (`{"meta"?, "ops": [{"op": "put", "store", "key", "size"} |
//!   {"op": "delete", "store", "key"} | {"op": "clear", "store"}]}`), all or
//!   nothing.
//! - `DELETE /api/webstorage/{app}/idb/db?name=`: the database and its
//!   records.
//!
//! A bundle is a 4-byte big-endian length, that many bytes of JSON, then
//! the records' values one after another (each `size` bytes, in the JSON's
//! order). Keys and values are the window's encodings: RAST keeps them as
//! they come. One app keeps at most 256 MiB for an account, 5 MiB of it in
//! `localStorage` (as browsers allow); past that a write is refused (413).
//!
//! An app's server reaches the same routes for an account through the host
//! API (`/v1/users/{id}/webstorage/{app}/…`, [`host_routes`]): RAST AI's
//! windows of an app on the server keep what the account's own do.

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderValue},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use sqlx::{Row, SqliteConnection, SqlitePool};
use std::collections::BTreeMap;

use crate::{
    auth::AuthUser,
    db,
    error::{AppError, AppResult},
    state::AppState,
};

/// All of one app's storage for one account.
pub const MAX_APP_BYTES: i64 = 256 * 1024 * 1024;
/// Its `localStorage` (what browsers give a site).
pub const MAX_LOCAL_BYTES: i64 = 5 * 1024 * 1024;
/// One transaction's changes.
pub const MAX_BUNDLE_BYTES: usize = 64 * 1024 * 1024;
/// A bundle's JSON (keys and the database's description).
const MAX_HEADER_BYTES: usize = 8 * 1024 * 1024;
/// A database's description (version and object stores).
const MAX_META_BYTES: usize = 256 * 1024;
/// A database's or object store's name.
const MAX_NAME: usize = 1024;
/// A record's key, as the window encodes it.
const MAX_KEY: usize = 16 * 1024;
/// Changes in one transaction.
const MAX_OPS: usize = 20_000;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/webstorage/{app_id}/local",
            get(get_local).post(post_local),
        )
        .route("/api/webstorage/{app_id}/idb", get(list_databases))
        .route(
            "/api/webstorage/{app_id}/idb/db",
            get(get_database)
                .post(post_database)
                .delete(delete_database)
                .layer(DefaultBodyLimit::max(MAX_BUNDLE_BYTES)),
        )
}

/// The same routes for the host API: the account by its id.
pub fn host_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/v1/users/{id}/webstorage/{app_id}/local",
            get(host_get_local).post(host_post_local),
        )
        .route(
            "/v1/users/{id}/webstorage/{app_id}/idb",
            get(host_list_databases),
        )
        .route(
            "/v1/users/{id}/webstorage/{app_id}/idb/db",
            get(host_get_database)
                .post(host_post_database)
                .delete(host_delete_database)
                .layer(DefaultBodyLimit::max(MAX_BUNDLE_BYTES)),
        )
}

async fn host_user(state: &AppState, id: i64) -> AppResult<AuthUser> {
    crate::apphost::host_api::acting_user(state, id).await
}

async fn host_get_local(
    State(state): State<AppState>,
    Path((id, app_id)): Path<(i64, String)>,
) -> AppResult<Response> {
    let user = host_user(&state, id).await?;
    get_local(State(state), user, Path(app_id)).await
}

async fn host_post_local(
    State(state): State<AppState>,
    Path((id, app_id)): Path<(i64, String)>,
    changes: Json<LocalChanges>,
) -> AppResult<Json<Value>> {
    let user = host_user(&state, id).await?;
    post_local(State(state), user, Path(app_id), changes).await
}

async fn host_list_databases(
    State(state): State<AppState>,
    Path((id, app_id)): Path<(i64, String)>,
) -> AppResult<Response> {
    let user = host_user(&state, id).await?;
    list_databases(State(state), user, Path(app_id)).await
}

async fn host_get_database(
    State(state): State<AppState>,
    Path((id, app_id)): Path<(i64, String)>,
    name: Query<DatabaseName>,
) -> AppResult<Response> {
    let user = host_user(&state, id).await?;
    get_database(State(state), user, Path(app_id), name).await
}

async fn host_post_database(
    State(state): State<AppState>,
    Path((id, app_id)): Path<(i64, String)>,
    name: Query<DatabaseName>,
    body: Bytes,
) -> AppResult<Json<Value>> {
    let user = host_user(&state, id).await?;
    post_database(State(state), user, Path(app_id), name, body).await
}

async fn host_delete_database(
    State(state): State<AppState>,
    Path((id, app_id)): Path<(i64, String)>,
    name: Query<DatabaseName>,
) -> AppResult<Json<Value>> {
    let user = host_user(&state, id).await?;
    delete_database(State(state), user, Path(app_id), name).await
}

/// The app, when it is a web page app this account may open (a 404 for
/// any other, as for an app that is not there).
async fn web_app(state: &AppState, user: &AuthUser, app_id: &str) -> AppResult<()> {
    let app = state
        .apps
        .get(app_id)
        .filter(|app| app.spec.window.is_web())
        .ok_or(AppError::NotFound("no such web page app"))?;
    if !crate::apphost::proxy::may_open(state, user, &app).await? {
        return Err(AppError::NotFound("no such web page app"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// localStorage
// ---------------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalChanges {
    #[serde(default)]
    pub set: BTreeMap<String, String>,
    #[serde(default)]
    pub remove: Vec<String>,
    #[serde(default)]
    pub clear: bool,
}

async fn get_local(
    State(state): State<AppState>,
    user: AuthUser,
    Path(app_id): Path<String>,
) -> AppResult<Response> {
    web_app(&state, &user, &app_id).await?;
    let items = local_items(&state.db, user.id, &app_id).await?;
    Ok(no_store(Json(json!({ "items": items })).into_response()))
}

async fn post_local(
    State(state): State<AppState>,
    user: AuthUser,
    Path(app_id): Path<String>,
    Json(changes): Json<LocalChanges>,
) -> AppResult<Json<Value>> {
    web_app(&state, &user, &app_id).await?;
    let bytes = change_local(&state.db, user.id, &app_id, &changes, MAX_LOCAL_BYTES).await?;
    Ok(Json(json!({ "bytes": bytes })))
}

/// An account's `localStorage` of an app.
pub async fn local_items(
    pool: &SqlitePool,
    user_id: i64,
    app_id: &str,
) -> AppResult<Map<String, Value>> {
    let rows = sqlx::query(
        "SELECT key, value FROM web_storage WHERE user_id = ? AND app_id = ? AND kind = 'local'",
    )
    .bind(user_id)
    .bind(app_id)
    .fetch_all(pool)
    .await?;
    let mut items = Map::new();
    for row in rows {
        let key: String = row.get("key");
        let value: Vec<u8> = row.get("value");
        items.insert(
            key,
            Value::String(String::from_utf8_lossy(&value).into_owned()),
        );
    }
    Ok(items)
}

/// Apply changes to an account's `localStorage` of an app, which holds `most`
/// bytes, all or nothing; what it keeps there now, in bytes.
pub async fn change_local(
    pool: &SqlitePool,
    user_id: i64,
    app_id: &str,
    changes: &LocalChanges,
    most: i64,
) -> AppResult<i64> {
    if changes
        .set
        .keys()
        .chain(&changes.remove)
        .any(|k| k.len() > MAX_KEY)
    {
        return Err(AppError::BadRequest("a name is too long".into()));
    }
    let now = db::now_ms();
    let mut tx = pool.begin().await?;
    if changes.clear {
        sqlx::query("DELETE FROM web_storage WHERE user_id = ? AND app_id = ? AND kind = 'local'")
            .bind(user_id)
            .bind(app_id)
            .execute(&mut *tx)
            .await?;
    }
    for key in &changes.remove {
        sqlx::query(
            "DELETE FROM web_storage
             WHERE user_id = ? AND app_id = ? AND kind = 'local' AND db = '' AND store = '' AND key = ?",
        )
        .bind(user_id)
        .bind(app_id)
        .bind(key)
        .execute(&mut *tx)
        .await?;
    }
    for (key, value) in &changes.set {
        put_item(
            &mut tx,
            user_id,
            app_id,
            ("local", "", ""),
            key,
            value.as_bytes(),
            now,
        )
        .await?;
    }
    let local = kept_bytes(&mut tx, user_id, app_id, Some("local")).await?;
    if local > most {
        return Err(AppError::PayloadTooLarge("what is kept here is full"));
    }
    if kept_bytes(&mut tx, user_id, app_id, None).await? > MAX_APP_BYTES {
        return Err(AppError::PayloadTooLarge(
            "the app's storage is full (256 MB)",
        ));
    }
    tx.commit().await?;
    Ok(local)
}

// ---------------------------------------------------------------------------
// IndexedDB
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct DatabaseName {
    name: String,
}

impl DatabaseName {
    fn checked(&self) -> AppResult<&str> {
        if self.name.len() > MAX_NAME {
            return Err(AppError::BadRequest(
                "the database's name is too long".into(),
            ));
        }
        Ok(&self.name)
    }
}

async fn list_databases(
    State(state): State<AppState>,
    user: AuthUser,
    Path(app_id): Path<String>,
) -> AppResult<Response> {
    web_app(&state, &user, &app_id).await?;
    let rows = sqlx::query(
        "SELECT db, value FROM web_storage WHERE user_id = ? AND app_id = ? AND kind = 'meta' ORDER BY db",
    )
    .bind(user.id)
    .bind(&app_id)
    .fetch_all(&state.db)
    .await?;
    let databases: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let name: String = row.get("db");
            let meta: Vec<u8> = row.get("value");
            let version = serde_json::from_slice::<Value>(&meta)
                .ok()
                .and_then(|m| m.get("version").cloned())
                .unwrap_or(Value::from(1));
            json!({ "name": name, "version": version })
        })
        .collect();
    Ok(no_store(
        Json(json!({ "databases": databases })).into_response(),
    ))
}

async fn get_database(
    State(state): State<AppState>,
    user: AuthUser,
    Path(app_id): Path<String>,
    Query(name): Query<DatabaseName>,
) -> AppResult<Response> {
    web_app(&state, &user, &app_id).await?;
    let bundle = load_database(&state.db, user.id, &app_id, name.checked()?)
        .await?
        .ok_or(AppError::NotFound("no such database"))?;
    let mut response = bundle.into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    Ok(no_store(response))
}

async fn post_database(
    State(state): State<AppState>,
    user: AuthUser,
    Path(app_id): Path<String>,
    Query(name): Query<DatabaseName>,
    body: Bytes,
) -> AppResult<Json<Value>> {
    web_app(&state, &user, &app_id).await?;
    let bytes = commit_database(&state.db, user.id, &app_id, name.checked()?, &body).await?;
    Ok(Json(json!({ "bytes": bytes })))
}

async fn delete_database(
    State(state): State<AppState>,
    user: AuthUser,
    Path(app_id): Path<String>,
    Query(name): Query<DatabaseName>,
) -> AppResult<Json<Value>> {
    web_app(&state, &user, &app_id).await?;
    sqlx::query(
        "DELETE FROM web_storage WHERE user_id = ? AND app_id = ? AND kind IN ('meta', 'record') AND db = ?",
    )
    .bind(user.id)
    .bind(&app_id)
    .bind(name.checked()?)
    .execute(&state.db)
    .await?;
    Ok(Json(json!({ "deleted": true })))
}

/// An account's database of an app as a bundle (None: it has none).
pub async fn load_database(
    pool: &SqlitePool,
    user_id: i64,
    app_id: &str,
    name: &str,
) -> AppResult<Option<Vec<u8>>> {
    let meta: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT value FROM web_storage
         WHERE user_id = ? AND app_id = ? AND kind = 'meta' AND db = ? AND store = '' AND key = ''",
    )
    .bind(user_id)
    .bind(app_id)
    .bind(name)
    .fetch_optional(pool)
    .await?;
    let Some(meta) = meta else {
        return Ok(None);
    };
    let meta: Value = serde_json::from_slice(&meta).unwrap_or(Value::Null);
    let rows = sqlx::query(
        "SELECT store, key, value FROM web_storage
         WHERE user_id = ? AND app_id = ? AND kind = 'record' AND db = ? ORDER BY store, key",
    )
    .bind(user_id)
    .bind(app_id)
    .bind(name)
    .fetch_all(pool)
    .await?;
    let mut records = Vec::with_capacity(rows.len());
    let mut values = Vec::with_capacity(rows.len());
    for row in rows {
        let value: Vec<u8> = row.get("value");
        records.push(json!({
            "store": row.get::<String, _>("store"),
            "key": row.get::<String, _>("key"),
            "size": value.len(),
        }));
        values.push(value);
    }
    Ok(Some(write_bundle(
        &json!({ "meta": meta, "records": records }),
        &values,
    )))
}

/// One change of a transaction.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Op {
    Put {
        store: String,
        key: String,
        size: usize,
    },
    Delete {
        store: String,
        key: String,
    },
    Clear {
        store: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    #[serde(default)]
    meta: Option<Value>,
    #[serde(default)]
    ops: Vec<Op>,
}

/// Apply a transaction's changes (a bundle) to an account's database of an
/// app, all or nothing; what the app keeps for the account now, in bytes.
pub async fn commit_database(
    pool: &SqlitePool,
    user_id: i64,
    app_id: &str,
    name: &str,
    bundle: &[u8],
) -> AppResult<i64> {
    let (header, mut data) = read_bundle(bundle)?;
    let commit: Commit = serde_json::from_value(header)
        .map_err(|e| AppError::BadRequest(format!("the changes are not readable: {e}")))?;
    if commit.ops.len() > MAX_OPS {
        return Err(AppError::BadRequest("too many changes at once".into()));
    }
    let meta = match &commit.meta {
        Some(meta) if !meta.is_object() => {
            return Err(AppError::BadRequest(
                "the database's description is not an object".into(),
            ))
        }
        Some(meta) => {
            let bytes = serde_json::to_vec(meta).unwrap_or_default();
            if bytes.len() > MAX_META_BYTES {
                return Err(AppError::BadRequest(
                    "the database's description is too long".into(),
                ));
            }
            Some(bytes)
        }
        None => None,
    };
    let now = db::now_ms();
    let mut tx = db::begin_write(pool).await?;
    let known: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM web_storage
         WHERE user_id = ? AND app_id = ? AND kind = 'meta' AND db = ? AND store = '' AND key = ''",
    )
    .bind(user_id)
    .bind(app_id)
    .bind(name)
    .fetch_optional(&mut *tx)
    .await?;
    match &meta {
        Some(meta) => put_item(&mut tx, user_id, app_id, ("meta", name, ""), "", meta, now).await?,
        None if known.is_none() => {
            return Err(AppError::NotFound("no such database"));
        }
        None => {}
    }
    for op in &commit.ops {
        match op {
            Op::Put { store, key, size } => {
                check_record(store, key)?;
                if *size > data.len() {
                    return Err(AppError::BadRequest("the changes end early".into()));
                }
                let (value, rest) = data.split_at(*size);
                data = rest;
                put_item(
                    &mut tx,
                    user_id,
                    app_id,
                    ("record", name, store),
                    key,
                    value,
                    now,
                )
                .await?;
            }
            Op::Delete { store, key } => {
                check_record(store, key)?;
                sqlx::query(
                    "DELETE FROM web_storage
                     WHERE user_id = ? AND app_id = ? AND kind = 'record' AND db = ? AND store = ? AND key = ?",
                )
                .bind(user_id)
                .bind(app_id)
                .bind(name)
                .bind(store)
                .bind(key)
                .execute(&mut *tx)
                .await?;
            }
            Op::Clear { store } => {
                check_record(store, "")?;
                sqlx::query(
                    "DELETE FROM web_storage
                     WHERE user_id = ? AND app_id = ? AND kind = 'record' AND db = ? AND store = ?",
                )
                .bind(user_id)
                .bind(app_id)
                .bind(name)
                .bind(store)
                .execute(&mut *tx)
                .await?;
            }
        }
    }
    if !data.is_empty() {
        return Err(AppError::BadRequest(
            "the changes carry more than they list".into(),
        ));
    }
    let kept = kept_bytes(&mut tx, user_id, app_id, None).await?;
    if kept > MAX_APP_BYTES {
        return Err(AppError::PayloadTooLarge(
            "the app's storage is full (256 MB)",
        ));
    }
    tx.commit().await?;
    Ok(kept)
}

fn check_record(store: &str, key: &str) -> AppResult<()> {
    if store.len() > MAX_NAME {
        return Err(AppError::BadRequest(
            "an object store's name is too long".into(),
        ));
    }
    if key.len() > MAX_KEY {
        return Err(AppError::BadRequest("a key is too long".into()));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Rows and bundles
// ---------------------------------------------------------------------------

async fn put_item(
    tx: &mut SqliteConnection,
    user_id: i64,
    app_id: &str,
    (kind, db, store): (&str, &str, &str),
    key: &str,
    value: &[u8],
    now: i64,
) -> AppResult<()> {
    sqlx::query(
        "INSERT INTO web_storage (user_id, app_id, kind, db, store, key, value, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT (user_id, app_id, kind, db, store, key)
         DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
    )
    .bind(user_id)
    .bind(app_id)
    .bind(kind)
    .bind(db)
    .bind(store)
    .bind(key)
    .bind(value)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

/// What an app keeps for an account (of one kind, or all), in bytes.
async fn kept_bytes(
    tx: &mut SqliteConnection,
    user_id: i64,
    app_id: &str,
    kind: Option<&str>,
) -> AppResult<i64> {
    let total: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(length(CAST(key AS BLOB)) + length(value)), 0) FROM web_storage
         WHERE user_id = ? AND app_id = ? AND (? IS NULL OR kind = ?)",
    )
    .bind(user_id)
    .bind(app_id)
    .bind(kind)
    .bind(kind)
    .fetch_one(&mut *tx)
    .await?;
    Ok(total)
}

/// A bundle: the JSON's length, the JSON, then the values.
pub fn write_bundle(header: &Value, values: &[Vec<u8>]) -> Vec<u8> {
    let header = serde_json::to_vec(header).unwrap_or_default();
    let total = 4 + header.len() + values.iter().map(Vec::len).sum::<usize>();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(&(header.len() as u32).to_be_bytes());
    out.extend_from_slice(&header);
    for value in values {
        out.extend_from_slice(value);
    }
    out
}

/// A bundle's JSON and the bytes after it.
pub fn read_bundle(bundle: &[u8]) -> AppResult<(Value, &[u8])> {
    let unreadable = || AppError::BadRequest("the changes are not readable".into());
    let length: [u8; 4] = bundle
        .get(..4)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(unreadable)?;
    let length = u32::from_be_bytes(length) as usize;
    if length > MAX_HEADER_BYTES {
        return Err(unreadable());
    }
    let header = bundle.get(4..4 + length).ok_or_else(unreadable)?;
    let header = serde_json::from_slice(header).map_err(|_| unreadable())?;
    Ok((header, &bundle[4 + length..]))
}

pub(crate) fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, FileConfig};

    async fn pool_with_users() -> (tempfile::TempDir, SqlitePool) {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::from_parts(
            None,
            FileConfig {
                data_dir: Some(dir.path().join("data")),
                storage_dir: Some(dir.path().join("storage")),
                ..Default::default()
            },
            |_| None,
        )
        .expect("test config");
        let pool = db::init(&config).await.unwrap();
        for (id, name) in [(1_i64, "alice"), (2, "bob")] {
            sqlx::query(
                "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
                 VALUES (?, ?, 'x', 'user', 1, 1)",
            )
            .bind(id)
            .bind(name)
            .execute(&pool)
            .await
            .unwrap();
        }
        (dir, pool)
    }

    fn changes(set: &[(&str, &str)], remove: &[&str], clear: bool) -> LocalChanges {
        LocalChanges {
            set: set
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            remove: remove.iter().map(|k| k.to_string()).collect(),
            clear,
        }
    }

    #[tokio::test]
    async fn local_storage_is_kept_per_account_and_app() {
        let (_dir, pool) = pool_with_users().await;
        change_local(
            &pool,
            1,
            "wordcraft",
            &changes(
                &[("wordcraft.ui", "{\"theme\":\"dark\"}"), ("a", "1")],
                &[],
                false,
            ),
            MAX_LOCAL_BYTES,
        )
        .await
        .unwrap();
        change_local(
            &pool,
            2,
            "wordcraft",
            &changes(&[("wordcraft.ui", "{}")], &[], false),
            MAX_LOCAL_BYTES,
        )
        .await
        .unwrap();
        change_local(
            &pool,
            1,
            "pdfcraft",
            &changes(&[("p", "2")], &[], false),
            MAX_LOCAL_BYTES,
        )
        .await
        .unwrap();
        change_local(
            &pool,
            1,
            "wordcraft",
            &changes(&[("b", "3")], &["a"], false),
            MAX_LOCAL_BYTES,
        )
        .await
        .unwrap();
        let alice = local_items(&pool, 1, "wordcraft").await.unwrap();
        assert_eq!(
            Value::Object(alice),
            json!({ "wordcraft.ui": "{\"theme\":\"dark\"}", "b": "3" })
        );
        assert_eq!(
            Value::Object(local_items(&pool, 2, "wordcraft").await.unwrap()),
            json!({ "wordcraft.ui": "{}" })
        );
        // Clear goes first: what the same changes set stays.
        change_local(
            &pool,
            1,
            "wordcraft",
            &changes(&[("c", "4")], &[], true),
            MAX_LOCAL_BYTES,
        )
        .await
        .unwrap();
        assert_eq!(
            Value::Object(local_items(&pool, 1, "wordcraft").await.unwrap()),
            json!({ "c": "4" })
        );
        assert_eq!(
            Value::Object(local_items(&pool, 1, "pdfcraft").await.unwrap()),
            json!({ "p": "2" })
        );
    }

    #[tokio::test]
    async fn a_full_local_storage_refuses_the_write_and_keeps_what_it_had() {
        let (_dir, pool) = pool_with_users().await;
        change_local(
            &pool,
            1,
            "app",
            &changes(&[("keep", "x")], &[], false),
            MAX_LOCAL_BYTES,
        )
        .await
        .unwrap();
        let big = "y".repeat(MAX_LOCAL_BYTES as usize);
        let error = change_local(
            &pool,
            1,
            "app",
            &changes(&[("big", &big)], &["keep"], false),
            MAX_LOCAL_BYTES,
        )
        .await
        .unwrap_err();
        assert!(matches!(error, AppError::PayloadTooLarge(_)), "{error:?}");
        assert_eq!(
            Value::Object(local_items(&pool, 1, "app").await.unwrap()),
            json!({ "keep": "x" })
        );
    }

    fn commit(header: Value, values: &[&[u8]]) -> Vec<u8> {
        write_bundle(
            &header,
            &values.iter().map(|v| v.to_vec()).collect::<Vec<_>>(),
        )
    }

    #[tokio::test]
    async fn a_database_commits_all_or_nothing_and_loads_as_a_bundle() {
        let (_dir, pool) = pool_with_users().await;
        assert_eq!(
            load_database(&pool, 1, "wordcraft", "wordcraft")
                .await
                .unwrap(),
            None
        );
        // Changes to a database the account does not have, without its
        // description, are refused.
        let orphan = commit(json!({ "ops": [{ "op": "clear", "store": "fonts" }] }), &[]);
        assert!(matches!(
            commit_database(&pool, 1, "wordcraft", "wordcraft", &orphan).await,
            Err(AppError::NotFound(_))
        ));
        let meta = json!({ "version": 1, "stores": { "fonts": { "keyPath": null, "autoIncrement": false } } });
        let first = commit(
            json!({ "meta": meta, "ops": [
                { "op": "put", "store": "fonts", "key": "s:A.ttf", "size": 3 },
                { "op": "put", "store": "fonts", "key": "s:B.ttf", "size": 2 },
            ] }),
            &[b"aaa", b"bb"],
        );
        commit_database(&pool, 1, "wordcraft", "wordcraft", &first)
            .await
            .unwrap();
        let second = commit(
            json!({ "ops": [
                { "op": "delete", "store": "fonts", "key": "s:A.ttf" },
                { "op": "put", "store": "fonts", "key": "s:B.ttf", "size": 4 },
            ] }),
            &[b"BBBB"],
        );
        commit_database(&pool, 1, "wordcraft", "wordcraft", &second)
            .await
            .unwrap();
        // A bundle that lists less than it carries is refused whole.
        let bad = commit(
            json!({ "ops": [{ "op": "clear", "store": "fonts" }, { "op": "put", "store": "fonts", "key": "s:C", "size": 1 }] }),
            &[b"cc"],
        );
        assert!(commit_database(&pool, 1, "wordcraft", "wordcraft", &bad)
            .await
            .is_err());

        let bundle = load_database(&pool, 1, "wordcraft", "wordcraft")
            .await
            .unwrap()
            .unwrap();
        let (header, values) = read_bundle(&bundle).unwrap();
        assert_eq!(
            header,
            json!({ "meta": meta, "records": [{ "store": "fonts", "key": "s:B.ttf", "size": 4 }] })
        );
        assert_eq!(values, b"BBBB");
        // Another account has none of it.
        assert_eq!(
            load_database(&pool, 2, "wordcraft", "wordcraft")
                .await
                .unwrap(),
            None
        );
    }

    #[tokio::test]
    async fn an_apps_storage_has_a_limit() {
        let (_dir, pool) = pool_with_users().await;
        let meta = json!({ "version": 1, "stores": {} });
        let big = vec![7_u8; (MAX_APP_BYTES as usize) / 2 + 1];
        let put = |key: &str| {
            write_bundle(
                &json!({ "meta": meta, "ops": [{ "op": "put", "store": "s", "key": key, "size": big.len() }] }),
                std::slice::from_ref(&big),
            )
        };
        commit_database(&pool, 1, "app", "db", &put("one"))
            .await
            .unwrap();
        let error = commit_database(&pool, 1, "app", "db", &put("two"))
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::PayloadTooLarge(_)), "{error:?}");
        let (header, _) =
            read_bundle(&load_database(&pool, 1, "app", "db").await.unwrap().unwrap()).unwrap();
        assert_eq!(header["records"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn bundles_read_back_and_refuse_short_input() {
        let bundle = write_bundle(&json!({ "a": 1 }), &[b"xy".to_vec(), b"z".to_vec()]);
        let (header, rest) = read_bundle(&bundle).unwrap();
        assert_eq!(header, json!({ "a": 1 }));
        assert_eq!(rest, b"xyz");
        assert!(read_bundle(&bundle[..3]).is_err());
        assert!(read_bundle(&bundle[..8]).is_err());
        assert!(read_bundle(&[0xff, 0xff, 0xff, 0xff]).is_err());
    }
}
