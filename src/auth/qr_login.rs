//! QR device sign-in: an unauthenticated browser displays a short-lived QR code
//! and 6-digit verification code; a device already signed in to RAST scans the
//! QR (or enters the 6-digit code) and explicitly approves or denies it.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::RngCore;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use subtle::ConstantTimeEq;

use crate::{
    db,
    error::{AppError, AppResult},
};

/// QR login requests stay valid for 3 minutes.
pub const QR_TTL_MS: i64 = 3 * 60 * 1000;

fn hash_secret(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::rng().fill_bytes(&mut buf);
    URL_SAFE_NO_PAD.encode(&buf)
}

fn random_verification_code() -> String {
    let mut buf = [0u8; 4];
    rand::rng().fill_bytes(&mut buf);
    let n = u32::from_be_bytes(buf) % 1_000_000;
    format!("{n:06}")
}

#[derive(Debug, Clone)]
pub struct StartedQrLogin {
    pub id: String,
    pub approve_token: String,
    pub poll_secret: String,
    pub verification_code: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub struct QrLoginInfo {
    pub id: String,
    pub verification_code: String,
    pub status: String,
    pub requester_ip: String,
    pub requester_ua: String,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub enum PollOutcome {
    Pending { expires_at: i64 },
    Approved { user_id: i64 },
    Denied,
    Expired,
}

/// Start a new QR login request for an unauthenticated browser.
pub async fn start(
    pool: &SqlitePool,
    requester_ip: &str,
    requester_ua: &str,
) -> AppResult<StartedQrLogin> {
    let now = db::now_ms();
    let expires_at = now + QR_TTL_MS;
    let mut id_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut id_bytes);
    let id = hex::encode(id_bytes);
    let approve_token = random_token(24);
    let poll_secret = random_token(32);

    // Retry briefly if a random 6-digit code collides with an active pending request.
    let mut verification_code = random_verification_code();
    for _ in 0..5 {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM qr_login_requests
             WHERE verification_code = ? AND status = 'pending' AND expires_at > ?",
        )
        .bind(&verification_code)
        .bind(now)
        .fetch_one(pool)
        .await?;
        if exists == 0 {
            break;
        }
        verification_code = random_verification_code();
    }

    sqlx::query(
        "INSERT INTO qr_login_requests
         (id, approve_token_hash, poll_secret_hash, verification_code, status,
          requester_ip, requester_ua, created_at, expires_at)
         VALUES (?, ?, ?, ?, 'pending', ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(hash_secret(&approve_token))
    .bind(hash_secret(&poll_secret))
    .bind(&verification_code)
    .bind(truncate(requester_ip, 64))
    .bind(truncate(requester_ua, 400))
    .bind(now)
    .bind(expires_at)
    .execute(pool)
    .await?;

    Ok(StartedQrLogin {
        id,
        approve_token,
        poll_secret,
        verification_code,
        expires_at,
    })
}

/// Inspect a pending QR login request by either its scanned `approve_token` or
/// its 6-digit `verification_code`.
pub async fn inspect(
    pool: &SqlitePool,
    token: Option<&str>,
    code: Option<&str>,
) -> AppResult<QrLoginInfo> {
    let now = db::now_ms();
    let row = if let Some(tok) = token.map(str::trim).filter(|s| !s.is_empty()) {
        sqlx::query(
            "SELECT id, verification_code, status, requester_ip, requester_ua, created_at, expires_at
             FROM qr_login_requests WHERE approve_token_hash = ?",
        )
        .bind(hash_secret(tok))
        .fetch_optional(pool)
        .await?
    } else if let Some(raw_code) = code {
        let digits: String = raw_code.chars().filter(|c| c.is_ascii_digit()).collect();
        if digits.len() != 6 {
            return Err(AppError::bad_request("enter the 6-digit verification code"));
        }
        sqlx::query(
            "SELECT id, verification_code, status, requester_ip, requester_ua, created_at, expires_at
             FROM qr_login_requests
             WHERE verification_code = ? AND status = 'pending' AND expires_at > ?
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(digits)
        .bind(now)
        .fetch_optional(pool)
        .await?
    } else {
        return Err(AppError::bad_request("token or verification code required"));
    };

    let Some(row) = row else {
        return Err(AppError::NotFound("QR sign-in request not found or expired"));
    };
    let expires_at: i64 = row.get("expires_at");
    let status: String = row.get("status");
    if expires_at <= now || status != "pending" {
        return Err(AppError::NotFound("QR sign-in request has expired or was already used"));
    }
    Ok(QrLoginInfo {
        id: row.get("id"),
        verification_code: row.get("verification_code"),
        status,
        requester_ip: row.get("requester_ip"),
        requester_ua: row.get("requester_ua"),
        created_at: row.get("created_at"),
        expires_at,
    })
}

/// Approve or deny a pending QR login request as `approver_user_id`.
pub async fn respond(
    pool: &SqlitePool,
    request_id: &str,
    approver_user_id: i64,
    approve: bool,
) -> AppResult<QrLoginInfo> {
    let now = db::now_ms();
    let row = sqlx::query(
        "SELECT id, verification_code, status, requester_ip, requester_ua, created_at, expires_at
         FROM qr_login_requests WHERE id = ?",
    )
    .bind(request_id)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound("QR sign-in request not found"))?;

    let expires_at: i64 = row.get("expires_at");
    let status: String = row.get("status");
    if expires_at <= now {
        return Err(AppError::NotFound("QR sign-in request has expired"));
    }
    if status != "pending" {
        return Err(AppError::conflict("QR sign-in request was already handled"));
    }
    let next_status = if approve { "approved" } else { "denied" };
    let res = sqlx::query(
        "UPDATE qr_login_requests
         SET status = ?, approved_user_id = ?, responded_at = ?
         WHERE id = ? AND status = 'pending' AND expires_at > ?",
    )
    .bind(next_status)
    .bind(if approve { Some(approver_user_id) } else { None })
    .bind(now)
    .bind(request_id)
    .bind(now)
    .execute(pool)
    .await?;
    if res.rows_affected() == 0 {
        return Err(AppError::conflict("QR sign-in request was already handled"));
    }
    Ok(QrLoginInfo {
        id: row.get("id"),
        verification_code: row.get("verification_code"),
        status: next_status.to_string(),
        requester_ip: row.get("requester_ip"),
        requester_ua: row.get("requester_ua"),
        created_at: row.get("created_at"),
        expires_at,
    })
}

/// Poll from the requesting browser. Atomically transitions `approved -> consumed`
/// so only one browser can claim the session.
pub async fn poll(
    pool: &SqlitePool,
    request_id: &str,
    poll_secret: &str,
) -> AppResult<PollOutcome> {
    let now = db::now_ms();
    let row = sqlx::query(
        "SELECT poll_secret_hash, status, approved_user_id, expires_at
         FROM qr_login_requests WHERE id = ?",
    )
    .bind(request_id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(PollOutcome::Expired);
    };
    let stored_hash: Vec<u8> = row.get("poll_secret_hash");
    let provided_hash = hash_secret(poll_secret);
    if stored_hash.len() != provided_hash.len()
        || !bool::from(stored_hash.ct_eq(&provided_hash))
    {
        return Err(AppError::Unauthorized("invalid poll secret"));
    }
    let expires_at: i64 = row.get("expires_at");
    let status: String = row.get("status");
    if expires_at <= now {
        return Ok(PollOutcome::Expired);
    }
    match status.as_str() {
        "pending" => Ok(PollOutcome::Pending { expires_at }),
        "denied" => Ok(PollOutcome::Denied),
        "approved" => {
            let Some(user_id) = row.get::<Option<i64>, _>("approved_user_id") else {
                return Ok(PollOutcome::Expired);
            };
            let claimed = sqlx::query(
                "UPDATE qr_login_requests SET status = 'consumed'
                 WHERE id = ? AND status = 'approved' AND expires_at > ?",
            )
            .bind(request_id)
            .bind(now)
            .execute(pool)
            .await?;
            if claimed.rows_affected() == 1 {
                Ok(PollOutcome::Approved { user_id })
            } else {
                Ok(PollOutcome::Expired)
            }
        }
        _ => Ok(PollOutcome::Expired),
    }
}

pub async fn cleanup_expired(pool: &SqlitePool) -> AppResult<u64> {
    let cutoff = db::now_ms() - 60_000;
    let res = sqlx::query("DELETE FROM qr_login_requests WHERE expires_at < ?")
        .bind(cutoff)
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn start_inspect_approve_and_consume_once() {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::connect(&dir.path().join("t.db"), 2).await.unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
             VALUES (1, 'alice', 'x', 'admin', 1, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let req = start(&pool, "10.0.0.5", "Chrome").await.unwrap();
        assert_eq!(req.verification_code.len(), 6);

        // Inspect by token and by code both work.
        let by_tok = inspect(&pool, Some(&req.approve_token), None).await.unwrap();
        assert_eq!(by_tok.id, req.id);
        let by_code = inspect(&pool, None, Some(&req.verification_code)).await.unwrap();
        assert_eq!(by_code.id, req.id);

        // Wrong poll secret rejected.
        assert!(poll(&pool, &req.id, "wrong").await.is_err());

        // Still pending.
        assert!(matches!(
            poll(&pool, &req.id, &req.poll_secret).await.unwrap(),
            PollOutcome::Pending { .. }
        ));

        // Approve on signed-in device.
        respond(&pool, &req.id, 1, true).await.unwrap();

        // First poll succeeds and claims the request; second poll sees Expired.
        match poll(&pool, &req.id, &req.poll_secret).await.unwrap() {
            PollOutcome::Approved { user_id } => assert_eq!(user_id, 1),
            other => panic!("expected Approved, got {other:?}"),
        }
        assert!(matches!(
            poll(&pool, &req.id, &req.poll_secret).await.unwrap(),
            PollOutcome::Expired
        ));
    }
}
