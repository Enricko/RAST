//! TOTP (RFC 6238) two-factor authentication, Base32 encoding, SVG QR codes,
//! one-time recovery codes, and short-lived 2FA login challenges.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use qrcode::{render::svg, EcLevel, QrCode};
use rand::RngCore;
use ring::hmac;
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use subtle::ConstantTimeEq;

use crate::{
    db,
    error::{AppError, AppResult},
    secrets::Secrets,
};

pub const TOTP_PERIOD_SECS: u64 = 30;
pub const TOTP_DIGITS: u32 = 6;
/// Accept codes from one 30-second window before/after to tolerate mild clock skew.
pub const TOTP_SKEW_STEPS: i64 = 1;
pub const RECOVERY_CODE_COUNT: usize = 8;
pub const CHALLENGE_TTL_MS: i64 = 5 * 60 * 1000;
pub const CHALLENGE_MAX_ATTEMPTS: i64 = 5;

/// Server-wide two-factor enforcement policy stored in `settings` under
/// `requireTwoFactor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TwoFactorPolicy {
    /// 2FA is optional (users may still enable it themselves).
    Off,
    /// Administrators must have 2FA enabled before using RAST.
    Admins,
    /// Every account must have 2FA enabled before using RAST.
    All,
}

impl TwoFactorPolicy {
    pub const SETTING_KEY: &'static str = "requireTwoFactor";

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "false" | "0" => Some(Self::Off),
            "admins" | "admin" => Some(Self::Admins),
            "all" | "everyone" | "true" | "1" => Some(Self::All),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Admins => "admins",
            Self::All => "all",
        }
    }

    pub fn applies_to(self, role: crate::auth::Role) -> bool {
        match self {
            Self::Off => false,
            Self::Admins => role == crate::auth::Role::Admin,
            Self::All => true,
        }
    }
}

/// Read the active 2FA enforcement policy from the `settings` table.
pub async fn enforcement_policy(pool: &SqlitePool) -> TwoFactorPolicy {
    db::get_setting(pool, TwoFactorPolicy::SETTING_KEY)
        .await
        .and_then(|v| TwoFactorPolicy::parse(&v))
        .unwrap_or(TwoFactorPolicy::Off)
}

/// Returns `true` if `role` is required by server policy to have 2FA enabled.
pub async fn is_required_for(pool: &SqlitePool, role: crate::auth::Role) -> bool {
    enforcement_policy(pool).await.applies_to(role)
}

/// Whether server policy requires `role` to have 2FA and the account has
/// not finished enrolling: the state in which only enrollment endpoints are
/// open (`require_auth`), and open WebSockets close.
pub async fn enrollment_pending(
    pool: &SqlitePool,
    role: crate::auth::Role,
    user_id: i64,
) -> AppResult<bool> {
    Ok(is_required_for(pool, role).await && !is_enabled(pool, user_id).await?)
}

const BASE32_ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// RFC 4648 Base32 encode (uppercase, no padding) for authenticator apps.
pub fn base32_encode(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(input.len().div_ceil(5) * 8);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for &byte in input {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buffer >> bits) & 0x1f) as usize;
            out.push(BASE32_ALPHABET[idx] as char);
        }
    }
    if bits > 0 {
        let idx = ((buffer << (5 - bits)) & 0x1f) as usize;
        out.push(BASE32_ALPHABET[idx] as char);
    }
    out
}

/// RFC 4648 Base32 decode (case-insensitive, ignores whitespace, dashes, `=`).
pub fn base32_decode(input: &str) -> Result<Vec<u8>, AppError> {
    let mut out = Vec::with_capacity(input.len() * 5 / 8);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for b in input.bytes() {
        if b.is_ascii_whitespace() || b == b'-' || b == b'=' {
            continue;
        }
        let val = match b.to_ascii_uppercase() {
            b'A'..=b'Z' => b.to_ascii_uppercase() - b'A',
            b'2'..=b'7' => b - b'2' + 26,
            _ => return Err(AppError::bad_request("invalid base32 secret")),
        };
        buffer = (buffer << 5) | u32::from(val);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

/// Generate a fresh 160-bit TOTP secret as an unpadded Base32 string.
pub fn generate_secret() -> String {
    let mut bytes = [0u8; 20];
    rand::rng().fill_bytes(&mut bytes);
    base32_encode(&bytes)
}

/// Compute a 6-digit HOTP/TOTP code for a given time step (RFC 4226 / RFC 6238).
pub fn code_for_step(secret_bytes: &[u8], step: u64) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, secret_bytes);
    let msg = step.to_be_bytes();
    let tag = hmac::sign(&key, &msg);
    let bytes = tag.as_ref();
    let offset = (bytes[bytes.len() - 1] & 0x0f) as usize;
    let binary = ((u32::from(bytes[offset]) & 0x7f) << 24)
        | (u32::from(bytes[offset + 1]) << 16)
        | (u32::from(bytes[offset + 2]) << 8)
        | u32::from(bytes[offset + 3]);
    let modulo = 10u32.pow(TOTP_DIGITS);
    format!("{:06}", binary % modulo)
}

/// Verify a user-entered 6-digit TOTP code against `secret_base32` at `now_secs`.
/// Rejects steps `<= last_used_step` to prevent single-window replay.
/// Returns `Some(matched_step)` on success.
pub fn verify_totp_code(
    secret_base32: &str,
    code: &str,
    now_secs: u64,
    last_used_step: i64,
) -> Option<i64> {
    let normalized: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if normalized.len() != TOTP_DIGITS as usize {
        return None;
    }
    let secret_bytes = base32_decode(secret_base32).ok()?;
    let current_step = (now_secs / TOTP_PERIOD_SECS) as i64;
    let provided = normalized.as_bytes();

    for offset in -TOTP_SKEW_STEPS..=TOTP_SKEW_STEPS {
        let step = current_step + offset;
        if step < 0 || step <= last_used_step {
            continue;
        }
        let expected = code_for_step(&secret_bytes, step as u64);
        if bool::from(expected.as_bytes().ct_eq(provided)) {
            return Some(step);
        }
    }
    None
}

/// Build an `otpauth://totp/...` URI compatible with Google Authenticator,
/// 1Password, Authy, Bitwarden, and Apple Passwords.
pub fn otpauth_uri(issuer: &str, username: &str, secret_base32: &str) -> String {
    let enc_issuer = utf8_percent_encode(issuer, NON_ALPHANUMERIC).to_string();
    let enc_account = utf8_percent_encode(username, NON_ALPHANUMERIC).to_string();
    format!(
        "otpauth://totp/{enc_issuer}:{enc_account}?secret={secret_base32}&issuer={enc_issuer}&algorithm=SHA1&digits={TOTP_DIGITS}&period={TOTP_PERIOD_SECS}"
    )
}

/// Render any text/URI as a crisp, self-contained SVG QR code.
pub fn render_qr_svg(content: &str) -> AppResult<String> {
    let code = QrCode::with_error_correction_level(content.as_bytes(), EcLevel::M)
        .map_err(|e| AppError::internal(format!("QR code generation failed: {e}")))?;
    let image = code
        .render::<svg::Color>()
        .min_dimensions(220, 220)
        .quiet_zone(true)
        .dark_color(svg::Color("#0b1220"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Ok(image)
}

// ---------------------------------------------------------------------------
// Recovery codes
// ---------------------------------------------------------------------------

const RECOVERY_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

fn normalize_recovery_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

fn hash_recovery_code(normalized: &str) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(b"rast-recovery-v1:");
    h.update(normalized.as_bytes());
    h.finalize().to_vec()
}

/// Generate `RECOVERY_CODE_COUNT` human-readable codes formatted `XXXX-XXXX`.
pub fn generate_recovery_codes() -> Vec<String> {
    let mut out = Vec::with_capacity(RECOVERY_CODE_COUNT);
    let mut buf = [0u8; 8];
    for _ in 0..RECOVERY_CODE_COUNT {
        rand::rng().fill_bytes(&mut buf);
        let chars: String = buf
            .iter()
            .map(|b| RECOVERY_ALPHABET[(b & 0x1f) as usize] as char)
            .collect();
        out.push(format!("{}-{}", &chars[..4], &chars[4..]));
    }
    out
}

pub async fn replace_recovery_codes(pool: &SqlitePool, user_id: i64) -> AppResult<Vec<String>> {
    let codes = generate_recovery_codes();
    let now = db::now_ms();
    let mut tx = pool.begin().await?;
    sqlx::query("DELETE FROM user_recovery_codes WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    for code in &codes {
        let norm = normalize_recovery_code(code);
        sqlx::query(
            "INSERT INTO user_recovery_codes (user_id, code_hash, created_at) VALUES (?, ?, ?)",
        )
        .bind(user_id)
        .bind(hash_recovery_code(&norm))
        .bind(now)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(codes)
}

/// Consume a single unused recovery code for `user_id`. Returns `true` if valid.
pub async fn consume_recovery_code(pool: &SqlitePool, user_id: i64, code: &str) -> AppResult<bool> {
    let norm = normalize_recovery_code(code);
    if norm.len() < 8 {
        return Ok(false);
    }
    let digest = hash_recovery_code(&norm);
    let now = db::now_ms();
    let res = sqlx::query(
        "UPDATE user_recovery_codes SET used_at = ?
         WHERE user_id = ? AND code_hash = ? AND used_at IS NULL",
    )
    .bind(now)
    .bind(user_id)
    .bind(digest)
    .execute(pool)
    .await?;
    Ok(res.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// Database state for user 2FA
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct TwoFactorStatus {
    pub enabled: bool,
    pub confirmed_at: Option<i64>,
    pub recovery_codes_remaining: i64,
}

pub async fn status(pool: &SqlitePool, user_id: i64) -> AppResult<TwoFactorStatus> {
    let row = sqlx::query("SELECT enabled, confirmed_at FROM user_totp WHERE user_id = ?")
        .bind(user_id)
        .fetch_optional(pool)
        .await?;
    let (enabled, confirmed_at) = match row {
        Some(r) => (r.get::<i64, _>("enabled") != 0, r.get("confirmed_at")),
        None => (false, None),
    };
    let remaining: i64 = if enabled {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM user_recovery_codes WHERE user_id = ? AND used_at IS NULL",
        )
        .bind(user_id)
        .fetch_one(pool)
        .await?
    } else {
        0
    };
    Ok(TwoFactorStatus {
        enabled,
        confirmed_at,
        recovery_codes_remaining: remaining,
    })
}

pub async fn is_enabled(pool: &SqlitePool, user_id: i64) -> AppResult<bool> {
    let enabled: Option<i64> =
        sqlx::query_scalar("SELECT enabled FROM user_totp WHERE user_id = ?")
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    Ok(enabled.unwrap_or(0) != 0)
}

/// Start (or restart) 2FA enrollment for a user. Does not activate 2FA until confirmed.
pub async fn begin_enrollment(
    pool: &SqlitePool,
    secrets: &Secrets,
    user_id: i64,
) -> AppResult<String> {
    if is_enabled(pool, user_id).await? {
        return Err(AppError::conflict(
            "two-factor authentication is already enabled",
        ));
    }
    let secret = generate_secret();
    let secret_enc = secrets
        .encrypt_str(&secret)
        .map_err(|_| AppError::internal("failed to encrypt 2FA secret"))?;
    let now = db::now_ms();
    sqlx::query(
        "INSERT INTO user_totp (user_id, secret_enc, enabled, last_used_step, created_at, confirmed_at)
         VALUES (?, ?, 0, 0, ?, NULL)
         ON CONFLICT(user_id) DO UPDATE SET
           secret_enc = excluded.secret_enc,
           enabled = 0,
           last_used_step = 0,
           created_at = excluded.created_at,
           confirmed_at = NULL",
    )
    .bind(user_id)
    .bind(secret_enc)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(secret)
}

/// Confirm pending enrollment with one valid 6-digit code and return fresh recovery codes.
pub async fn confirm_enrollment(
    pool: &SqlitePool,
    secrets: &Secrets,
    user_id: i64,
    code: &str,
) -> AppResult<Vec<String>> {
    let row = sqlx::query("SELECT secret_enc, enabled FROM user_totp WHERE user_id = ?")
        .bind(user_id)
        .fetch_optional(pool)
        .await?
        .ok_or_else(|| AppError::bad_request("no pending 2FA setup found; start setup again"))?;
    if row.get::<i64, _>("enabled") != 0 {
        return Err(AppError::conflict(
            "two-factor authentication is already enabled",
        ));
    }
    let secret_enc: String = row.get("secret_enc");
    let secret = secrets
        .decrypt_string(&secret_enc)
        .map_err(|_| AppError::internal("failed to decrypt 2FA secret"))?;
    let now_secs = db::now_secs().max(0) as u64;
    let Some(step) = verify_totp_code(&secret, code, now_secs, 0) else {
        return Err(AppError::bad_request(
            "invalid 6-digit code; check your authenticator app and device clock",
        ));
    };
    let now = db::now_ms();
    sqlx::query(
        "UPDATE user_totp SET enabled = 1, last_used_step = ?, confirmed_at = ? WHERE user_id = ?",
    )
    .bind(step)
    .bind(now)
    .bind(user_id)
    .execute(pool)
    .await?;
    replace_recovery_codes(pool, user_id).await
}

/// Verify either a TOTP code or a one-time recovery code for an enabled user.
/// Returns `Ok(Some(used_recovery))` on success, `Ok(None)` on mismatch.
pub async fn verify_user_second_factor(
    pool: &SqlitePool,
    secrets: &Secrets,
    user_id: i64,
    code: &str,
) -> AppResult<Option<bool>> {
    let row =
        sqlx::query("SELECT secret_enc, enabled, last_used_step FROM user_totp WHERE user_id = ?")
            .bind(user_id)
            .fetch_optional(pool)
            .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    if row.get::<i64, _>("enabled") == 0 {
        return Ok(None);
    }
    let secret_enc: String = row.get("secret_enc");
    let last_used_step: i64 = row.get("last_used_step");
    let secret = secrets
        .decrypt_string(&secret_enc)
        .map_err(|_| AppError::internal("failed to decrypt 2FA secret"))?;
    let now_secs = db::now_secs().max(0) as u64;
    if let Some(step) = verify_totp_code(&secret, code, now_secs, last_used_step) {
        sqlx::query("UPDATE user_totp SET last_used_step = ? WHERE user_id = ?")
            .bind(step)
            .bind(user_id)
            .execute(pool)
            .await?;
        return Ok(Some(false));
    }
    if consume_recovery_code(pool, user_id, code).await? {
        return Ok(Some(true));
    }
    Ok(None)
}

/// Disable 2FA for `user_id` and delete recovery codes + open login challenges.
pub async fn disable(pool: &SqlitePool, user_id: i64) -> AppResult<bool> {
    let mut tx = pool.begin().await?;
    let res = sqlx::query("DELETE FROM user_totp WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM user_recovery_codes WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM login_challenges WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(res.rows_affected() > 0)
}

// ---------------------------------------------------------------------------
// Login challenges (between password check and 2FA completion)
// ---------------------------------------------------------------------------

pub struct LoginChallenge {
    pub token: String,
    pub expires_at: i64,
}

#[derive(Debug, Clone)]
pub struct ChallengeRow {
    pub id: String,
    pub user_id: i64,
    pub ip: String,
    pub user_agent: String,
    pub attempts: i64,
    pub expires_at: i64,
}

fn hash_opaque(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub async fn create_challenge(
    pool: &SqlitePool,
    user_id: i64,
    ip: &str,
    user_agent: &str,
) -> AppResult<LoginChallenge> {
    let mut raw = [0u8; 32];
    rand::rng().fill_bytes(&mut raw);
    let token = URL_SAFE_NO_PAD.encode(raw);
    let mut id_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut id_bytes);
    let id = hex::encode(id_bytes);
    let now = db::now_ms();
    let expires_at = now + CHALLENGE_TTL_MS;
    sqlx::query(
        "INSERT INTO login_challenges (id, token_hash, user_id, ip, user_agent, attempts, created_at, expires_at)
         VALUES (?, ?, ?, ?, ?, 0, ?, ?)",
    )
    .bind(&id)
    .bind(hash_opaque(&token))
    .bind(user_id)
    .bind(ip)
    .bind(user_agent)
    .bind(now)
    .bind(expires_at)
    .execute(pool)
    .await?;
    Ok(LoginChallenge { token, expires_at })
}

pub async fn lookup_challenge(pool: &SqlitePool, token: &str) -> AppResult<Option<ChallengeRow>> {
    let now = db::now_ms();
    let row = sqlx::query(
        "SELECT id, user_id, ip, user_agent, attempts, expires_at
         FROM login_challenges WHERE token_hash = ? AND expires_at > ?",
    )
    .bind(hash_opaque(token))
    .bind(now)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| ChallengeRow {
        id: r.get("id"),
        user_id: r.get("user_id"),
        ip: r.get("ip"),
        user_agent: r.get("user_agent"),
        attempts: r.get("attempts"),
        expires_at: r.get("expires_at"),
    }))
}

/// Increment attempt count; deletes the challenge when `CHALLENGE_MAX_ATTEMPTS` is reached.
pub async fn record_challenge_failure(pool: &SqlitePool, id: &str) -> AppResult<bool> {
    sqlx::query("UPDATE login_challenges SET attempts = attempts + 1 WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    let attempts: Option<i64> =
        sqlx::query_scalar("SELECT attempts FROM login_challenges WHERE id = ?")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    if attempts.unwrap_or(CHALLENGE_MAX_ATTEMPTS) >= CHALLENGE_MAX_ATTEMPTS {
        delete_challenge(pool, id).await?;
        return Ok(true);
    }
    Ok(false)
}

pub async fn delete_challenge(pool: &SqlitePool, id: &str) -> AppResult<()> {
    sqlx::query("DELETE FROM login_challenges WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}

pub async fn cleanup_expired(pool: &SqlitePool) -> AppResult<u64> {
    let res = sqlx::query("DELETE FROM login_challenges WHERE expires_at < ?")
        .bind(db::now_ms())
        .execute(pool)
        .await?;
    Ok(res.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base32_roundtrip_and_rfc6238_vector() {
        let secret = b"12345678901234567890";
        let b32 = base32_encode(secret);
        assert_eq!(b32, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(base32_decode(&b32).unwrap(), secret);
        // RFC 6238 Appendix B test vector for SHA-1 at t = 59 (step 1): 94287082 -> 6 digits = 287082
        assert_eq!(code_for_step(secret, 59 / 30), "287082");
        assert_eq!(code_for_step(secret, 1111111109 / 30), "081804");
        assert_eq!(code_for_step(secret, 1234567890 / 30), "005924");
    }

    #[test]
    fn verify_rejects_replay_and_accepts_skew() {
        let b32 = generate_secret();
        let bytes = base32_decode(&b32).unwrap();
        let now = 1_700_000_010u64;
        let step = now / 30;
        let code = code_for_step(&bytes, step);
        assert_eq!(verify_totp_code(&b32, &code, now, 0), Some(step as i64));
        // Same step cannot be replayed.
        assert_eq!(verify_totp_code(&b32, &code, now, step as i64), None);
        // Next step (+30s) accepted even with skew.
        let next_code = code_for_step(&bytes, step + 1);
        assert_eq!(
            verify_totp_code(&b32, &next_code, now, step as i64),
            Some((step + 1) as i64)
        );
    }

    #[test]
    fn qr_svg_renders() {
        let uri = otpauth_uri("RAST", "admin", "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        let svg = render_qr_svg(&uri).unwrap();
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
    }

    #[tokio::test]
    async fn enrollment_and_recovery_flow() {
        let dir = tempfile::tempdir().unwrap();
        let pool = db::connect(&dir.path().join("t.db"), 2).await.unwrap();
        let secrets = Secrets::load_or_create(&dir.path().join("secret.key")).unwrap();
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, created_at, updated_at)
             VALUES (1, 'alice', 'x', 'admin', 1, 1)",
        )
        .execute(&pool)
        .await
        .unwrap();

        let secret = begin_enrollment(&pool, &secrets, 1).await.unwrap();
        assert!(!is_enabled(&pool, 1).await.unwrap());

        let bytes = base32_decode(&secret).unwrap();
        let step = (db::now_secs() as u64) / 30;
        let code = code_for_step(&bytes, step);
        let recovery = confirm_enrollment(&pool, &secrets, 1, &code).await.unwrap();
        assert_eq!(recovery.len(), RECOVERY_CODE_COUNT);
        assert!(is_enabled(&pool, 1).await.unwrap());

        // Recovery code works once and cannot be reused.
        assert_eq!(
            verify_user_second_factor(&pool, &secrets, 1, &recovery[0])
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(
            verify_user_second_factor(&pool, &secrets, 1, &recovery[0])
                .await
                .unwrap(),
            None
        );
        let st = status(&pool, 1).await.unwrap();
        assert_eq!(
            st.recovery_codes_remaining,
            (RECOVERY_CODE_COUNT - 1) as i64
        );

        assert!(disable(&pool, 1).await.unwrap());
        assert!(!is_enabled(&pool, 1).await.unwrap());
    }
}
