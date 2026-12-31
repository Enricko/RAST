//! Server-side sessions: opaque tokens whose SHA-256 hash is stored in SQLite.

use std::time::Duration;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::RngCore;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};

use crate::{db, error::AppResult};

pub const SESSION_COOKIE: &str = "rast_session";
pub const SESSION_ID_COOKIE: &str = "rast_session_id";
pub const TOKEN_BYTES: usize = 32;
/// Sessions are extended on activity but never beyond this absolute lifetime.
pub const ABSOLUTE_MAX_AGE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// Minimum interval between last_seen updates to avoid a write per request.
pub const TOUCH_INTERVAL_MS: i64 = 60_000;
/// The user agent of a session an app's server opened for an account's
/// window of an app on the server (host API 3, RAST AI): the account's
/// Sessions list shows it by this name, and its page shows that one window.
pub const WINDOW_SESSION_AGENT: &str = "RAST app window on the server";
/// How long such a session lasts at most.
pub const WINDOW_SESSION_HOURS: i64 = 12;

pub struct NewSession {
    /// Token only exists in the `Set-Cookie` header, never in the database.
    pub token: String,
    pub session_id: String,
    pub expires_at: i64,
}

pub fn random_token() -> String {
    let mut bytes = [0u8; TOKEN_BYTES];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Hash a session token for storage. Tokens are high-entropy random values so a
/// fast hash is appropriate here (unlike passwords).
pub fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub fn new_session_id() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Create a session row for `user_id`.
pub async fn create(
    pool: &SqlitePool,
    user_id: i64,
    ttl_hours: i64,
    ip: &str,
    user_agent: &str,
) -> AppResult<NewSession> {
    let token = random_token();
    let session_id = new_session_id();
    let now = db::now_ms();
    let expires_at = now + ttl_hours.max(1) * 3_600_000;
    sqlx::query(
        "INSERT INTO sessions (id, user_id, token_hash, created_at, expires_at, last_seen_at, ip, user_agent)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&session_id)
    .bind(user_id)
    .bind(hash_token(&token))
    .bind(now)
    .bind(expires_at)
    .bind(now)
    .bind(truncate(ip, 64))
    .bind(truncate(user_agent, 400))
    .execute(pool)
    .await?;
    Ok(NewSession {
        token,
        session_id,
        expires_at,
    })
}

#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub session_id: String,
    pub user_id: i64,
    pub created_at: i64,
    pub expires_at: i64,
    pub last_seen_at: i64,
    pub ip: String,
    pub user_agent: String,
    /// For an app window's session (host API 8): what it is bound to.
    pub window: Option<super::window::WindowScope>,
    /// For a visitor's session: what it reaches.
    pub visit: Option<std::sync::Arc<super::visit::Scope>>,
}

/// Create a window session of `user_id` for `app`'s window, opened by
/// `caller` (see [`super::window`]): it lasts [`WINDOW_SESSION_HOURS`] from
/// now and is never extended.
pub async fn create_window(
    pool: &SqlitePool,
    user_id: i64,
    scope: &super::window::WindowScope,
) -> AppResult<NewSession> {
    let token = random_token();
    let session_id = new_session_id();
    let now = db::now_ms();
    let expires_at = now + WINDOW_SESSION_HOURS * 3_600_000;
    sqlx::query(
        "INSERT INTO sessions (id, user_id, token_hash, created_at, expires_at, last_seen_at, ip,
                               user_agent, window_app, window_caller, window_role)
         VALUES (?, ?, ?, ?, ?, ?, '127.0.0.1', ?, ?, ?, ?)",
    )
    .bind(&session_id)
    .bind(user_id)
    .bind(hash_token(&token))
    .bind(now)
    .bind(expires_at)
    .bind(now)
    .bind(WINDOW_SESSION_AGENT)
    .bind(&scope.app)
    .bind(&scope.caller)
    .bind(&scope.role)
    .execute(pool)
    .await?;
    Ok(NewSession {
        token,
        session_id,
        expires_at,
    })
}

/// Create a visitor's session of `user_id` (see [`super::visit`]): its page
/// keeps it, using it extends nothing.
pub async fn create_visit(
    pool: &SqlitePool,
    user_id: i64,
    ip: &str,
    user_agent: &str,
) -> AppResult<NewSession> {
    let made = create(pool, user_id, 1, ip, user_agent).await?;
    let expires_at = db::now_ms() + super::visit::KEPT.as_millis() as i64;
    sqlx::query("UPDATE sessions SET expires_at = ? WHERE id = ?")
        .bind(expires_at)
        .bind(&made.session_id)
        .execute(pool)
        .await?;
    Ok(NewSession { expires_at, ..made })
}

/// Revoke every visitor's session: visits end with the RAST they are in. (An
/// older one, started in its place, would take them for ordinary sign-ins.)
pub async fn end_visits(pool: &SqlitePool) -> AppResult<u64> {
    let ended = sqlx::query(
        "UPDATE sessions SET revoked_at = ?
         WHERE revoked_at IS NULL AND substr(user_agent, 1, ?) = ?",
    )
    .bind(db::now_ms())
    .bind(super::visit::AGENT.len() as i64)
    .bind(super::visit::AGENT)
    .execute(pool)
    .await?;
    Ok(ended.rows_affected())
}

/// A visitor's own sign-in is not used while they visit: it lasts at least
/// `until`, within its longest age.
pub async fn outlast(pool: &SqlitePool, record: &SessionRecord, until: i64) -> AppResult<()> {
    let until = until.min(record.created_at + ABSOLUTE_MAX_AGE_MS);
    sqlx::query("UPDATE sessions SET expires_at = MAX(expires_at, ?) WHERE id = ?")
        .bind(until)
        .bind(&record.session_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Validate a token and return its session, or `None` when expired/revoked.
pub async fn validate(
    pool: &SqlitePool,
    token: &str,
    ttl_hours: i64,
) -> AppResult<Option<SessionRecord>> {
    let now = db::now_ms();
    let row = sqlx::query(
        "SELECT id, user_id, created_at, expires_at, last_seen_at, ip, user_agent,
                window_app, window_caller, window_role
         FROM sessions
         WHERE token_hash = ? AND revoked_at IS NULL AND expires_at > ?",
    )
    .bind(hash_token(token))
    .bind(now)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let mut record = SessionRecord {
        session_id: row.get("id"),
        user_id: row.get("user_id"),
        created_at: row.get("created_at"),
        expires_at: row.get("expires_at"),
        last_seen_at: row.get("last_seen_at"),
        ip: row.get("ip"),
        user_agent: row.get("user_agent"),
        window: match (
            row.get::<Option<String>, _>("window_app"),
            row.get::<Option<String>, _>("window_caller"),
            row.get::<Option<String>, _>("window_role"),
        ) {
            (Some(app), Some(caller), Some(role)) => {
                Some(super::window::WindowScope { app, caller, role })
            }
            _ => None,
        },
        visit: None,
    };

    // An app window's session (host API 8) ends WINDOW_SESSION_HOURS after
    // it started and is never extended, however it is used (the calling app
    // opens a new one when it needs one). One without its scope is an older
    // window session, a full session of the account: it is over.
    if record.user_agent == WINDOW_SESSION_AGENT || record.window.is_some() {
        let deadline = record.created_at + WINDOW_SESSION_HOURS * 3_600_000;
        if record.window.is_none() || now >= deadline || now >= record.expires_at {
            return Ok(None);
        }
        record.expires_at = record.expires_at.min(deadline);
        if now - record.last_seen_at > TOUCH_INTERVAL_MS {
            sqlx::query("UPDATE sessions SET last_seen_at = ? WHERE id = ?")
                .bind(now)
                .bind(&record.session_id)
                .execute(pool)
                .await?;
            record.last_seen_at = now;
        }
        return Ok(Some(record));
    }

    // A visitor's session lives as long as its visit, however it is used.
    if super::visit::is_agent(&record.user_agent) {
        let Some((scope, by)) = super::visit::of(&record.session_id) else {
            return Ok(None);
        };
        let goes_on = super::visit::goes_on(pool, record.user_id, &by, scope.same).await?;
        record.visit = Some(scope);
        return Ok(goes_on.then_some(record));
    }

    // Sliding expiry: extend on activity, capped by the absolute lifetime.
    if now - record.last_seen_at > TOUCH_INTERVAL_MS {
        let max_expiry =
            record.created_at + ABSOLUTE_MAX_AGE_MS.min(ttl_hours.max(1) * 3_600_000 * 4);
        let new_expiry = (now + ttl_hours.max(1) * 3_600_000).min(max_expiry);
        sqlx::query("UPDATE sessions SET last_seen_at = ?, expires_at = ? WHERE id = ?")
            .bind(now)
            .bind(new_expiry)
            .bind(&record.session_id)
            .execute(pool)
            .await?;
        record.last_seen_at = now;
        record.expires_at = new_expiry;
    }
    Ok(Some(record))
}

/// Whether a session still signs in, asked by its id.
pub async fn goes_on(pool: &SqlitePool, session_id: &str) -> AppResult<bool> {
    let found: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM sessions WHERE id = ? AND revoked_at IS NULL AND expires_at > ?",
    )
    .bind(session_id)
    .bind(db::now_ms())
    .fetch_optional(pool)
    .await?;
    Ok(found.is_some())
}

/// Waits until an open connection should look at its sign-in again: with
/// `every`, and at once when a session of the account ended or began.
pub async fn check_due(
    every: &mut tokio::time::Interval,
    events: &mut tokio::sync::broadcast::Receiver<crate::events::Event>,
    user_id: i64,
) {
    use tokio::sync::broadcast::error::RecvError;
    loop {
        tokio::select! {
            _ = every.tick() => return,
            event = events.recv() => match event {
                Ok(event) if event.kind == "session.changed" && event.scope.allows(user_id, false) => return,
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => return,
                Err(RecvError::Closed) => {
                    every.tick().await;
                    return;
                }
            }
        }
    }
}

/// Revoke one session by id.
pub async fn revoke(pool: &SqlitePool, session_id: &str) -> AppResult<()> {
    sqlx::query("UPDATE sessions SET revoked_at = ? WHERE id = ? AND revoked_at IS NULL")
        .bind(db::now_ms())
        .bind(session_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// Revoke every session of a user, optionally keeping the current one.
pub async fn revoke_all_for_user(
    pool: &SqlitePool,
    user_id: i64,
    keep_session_id: Option<&str>,
) -> AppResult<u64> {
    let now = db::now_ms();
    let res = match keep_session_id {
        Some(keep) => {
            sqlx::query(
                "UPDATE sessions SET revoked_at = ? WHERE user_id = ? AND id != ? AND revoked_at IS NULL",
            )
            .bind(now)
            .bind(user_id)
            .bind(keep)
            .execute(pool)
            .await?
        }
        None => {
            sqlx::query(
                "UPDATE sessions SET revoked_at = ? WHERE user_id = ? AND revoked_at IS NULL",
            )
            .bind(now)
            .bind(user_id)
            .execute(pool)
            .await?
        }
    };
    Ok(res.rows_affected())
}

/// Delete expired/revoked sessions; called by the maintenance task.
pub async fn cleanup(pool: &SqlitePool) -> AppResult<u64> {
    let now = db::now_ms();
    let res = sqlx::query("DELETE FROM sessions WHERE expires_at < ? OR revoked_at IS NOT NULL")
        .bind(now)
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

/// Remove all sessions for a user (account deletion path).
pub async fn delete_for_user(pool: &SqlitePool, user_id: i64) -> AppResult<()> {
    sqlx::query("DELETE FROM sessions WHERE user_id = ?")
        .bind(user_id)
        .execute(pool)
        .await?;
    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut cut = max;
    while cut > 0 && !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s[..cut].to_string()
}

/// Duration helper used by cookie headers.
pub fn ttl_duration_hours(hours: i64) -> Duration {
    Duration::from_secs((hours.max(1) * 3600) as u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::db;

    async fn test_db() -> (tempfile::TempDir, SqlitePool) {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::from_parts(None, crate::config::FileConfig::default(), |_| None).unwrap();
        let _ = cfg;
        let pool = db::connect(&dir.path().join("t.db"), 4).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
             VALUES (1, 'alice', 'x', 'admin', 1, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        (dir, pool)
    }

    /// Audit: apphost/window-session-ttl-not-capped
    /// An app window's session lasts WINDOW_SESSION_HOURS from its start and
    /// is never extended by use; other sessions still slide. An older window
    /// session without a scope (a full session) no longer signs in.
    #[tokio::test]
    async fn window_sessions_never_outlive_their_hours() {
        let (_dir, pool) = test_db().await;
        let hour = 3_600_000;
        let scope = super::super::window::WindowScope {
            app: "files".into(),
            caller: "agent".into(),
            role: "admin".into(),
        };
        let window = create_window(&pool, 1, &scope).await.unwrap();
        let minted = window.expires_at;
        let browser = create(&pool, 1, 24 * 7, "127.0.0.1", "Firefox")
            .await
            .unwrap();
        let expires_in_db = |id: String| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT expires_at FROM sessions WHERE id = ?")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        // Both started 11 hours ago and were last used then; used now.
        let started = db::now_ms() - 11 * hour;
        sqlx::query("UPDATE sessions SET created_at = ?, last_seen_at = ?")
            .bind(started)
            .bind(started)
            .execute(&pool)
            .await
            .unwrap();
        let rec = validate(&pool, &window.token, 24 * 7)
            .await
            .unwrap()
            .expect("valid");
        assert_eq!(rec.window.as_ref(), Some(&scope));
        assert!(
            rec.expires_at <= started + WINDOW_SESSION_HOURS * hour,
            "extended to {} h after its start",
            (rec.expires_at - started) / hour
        );
        assert_eq!(
            expires_in_db(window.session_id.clone()).await,
            minted,
            "use never moves a window session's end"
        );
        let rec = validate(&pool, &browser.token, 24 * 7)
            .await
            .unwrap()
            .expect("valid");
        assert!(
            rec.expires_at > started + 24 * 7 * hour,
            "browser sessions slide"
        );
        // Past its hours the window session is gone, whatever expires_at says.
        sqlx::query("UPDATE sessions SET created_at = ?, last_seen_at = ? WHERE id = ?")
            .bind(started - 2 * hour)
            .bind(started - 2 * hour)
            .bind(&window.session_id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("UPDATE sessions SET expires_at = ? WHERE id = ?")
            .bind(db::now_ms() + hour)
            .bind(&window.session_id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(validate(&pool, &window.token, 24 * 7)
            .await
            .unwrap()
            .is_none());

        // A window session from before host API 8 (no scope): refused.
        let old = create(
            &pool,
            1,
            WINDOW_SESSION_HOURS,
            "127.0.0.1",
            WINDOW_SESSION_AGENT,
        )
        .await
        .unwrap();
        assert!(validate(&pool, &old.token, 24 * 7).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn create_validate_revoke() {
        let (_dir, pool) = test_db().await;
        let s = create(&pool, 1, 24, "127.0.0.1", "test-agent")
            .await
            .unwrap();
        let rec = validate(&pool, &s.token, 24).await.unwrap().expect("valid");
        assert_eq!(rec.session_id, s.session_id);
        assert_eq!(rec.user_id, 1);
        // Stored value is a hash, not the token.
        let stored: Vec<u8> = sqlx::query_scalar("SELECT token_hash FROM sessions WHERE id = ?")
            .bind(&s.session_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(stored, hash_token(&s.token));
        assert_ne!(stored, s.token.as_bytes());

        revoke(&pool, &s.session_id).await.unwrap();
        assert!(validate(&pool, &s.token, 24).await.unwrap().is_none());
    }

    /// Open connections hear at once that a sign-in of their account ended.
    #[tokio::test]
    async fn a_check_is_due_when_the_accounts_sessions_change() {
        let bus = crate::events::EventBus::new();
        let mut events = bus.subscribe();
        let mut hourly = tokio::time::interval(Duration::from_secs(3600));
        hourly.tick().await;
        let soon = Duration::from_millis(200);
        bus.publish_user_and_admin("session.changed", 8, serde_json::json!({}));
        bus.publish_user("prefs.changed", 7, serde_json::json!({}));
        let others = tokio::time::timeout(soon, check_due(&mut hourly, &mut events, 7)).await;
        assert!(others.is_err(), "another account's");
        bus.publish_user_and_admin("session.changed", 7, serde_json::json!({}));
        let own = tokio::time::timeout(soon, check_due(&mut hourly, &mut events, 7)).await;
        assert!(own.is_ok());
    }

    #[tokio::test]
    async fn unknown_token_rejected() {
        let (_dir, pool) = test_db().await;
        assert!(validate(&pool, "not-a-token", 24).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn revoke_all_keeps_current() {
        let (_dir, pool) = test_db().await;
        let a = create(&pool, 1, 24, "", "").await.unwrap();
        let b = create(&pool, 1, 24, "", "").await.unwrap();
        let n = revoke_all_for_user(&pool, 1, Some(&a.session_id))
            .await
            .unwrap();
        assert_eq!(n, 1);
        assert!(validate(&pool, &a.token, 24).await.unwrap().is_some());
        assert!(validate(&pool, &b.token, 24).await.unwrap().is_none());
    }
}
