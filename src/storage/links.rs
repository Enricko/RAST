//! Share links: an address that lets anyone who has it download one file or
//! folder without signing in, until it expires.
//!
//! Security rules:
//!
//! * The secret in the address is 32 random bytes. Only its SHA-256 is used
//!   for lookups; a copy encrypted with the server key lets the owner copy
//!   the link again.
//! * Every link expires ([`MAX_LINK_HOURS`] at most) and can be deleted at
//!   any time by its owner or an administrator. Expired links stop working
//!   at once and are swept from the table.
//! * A link is never a grant of its own: on every use the item is resolved
//!   again **as the owner**, through the normal ACL and symlink checks. A
//!   disabled owner, a revoked folder permission or a moved file makes the
//!   link answer 404.
//! * Links belong to File Station: only an account File Station's group
//!   policy allows (and not read-only) makes one, and a link stops working
//!   (404) as soon as its owner may no longer use File Station.
//! * An administrator decides who may share at all, how long links last and
//!   whether they need a password ([`LinkRules`]). Who may share, and from
//!   where, is asked again on every use; the rest holds for new and changed
//!   links.
//! * Links are read-only. A folder link lists and downloads what is inside
//!   that folder, never above it (`..` and absolute sub-paths are refused).
//! * An optional password is stored as an Argon2 hash. Unlocking gives a
//!   short-lived HMAC grant bound to the link and its password, so the
//!   password itself is never put in a download address and a changed one
//!   locks the link at once.

use std::collections::{hash_map::Entry, HashMap};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use uuid::Uuid;

use crate::{
    access::{self, AppAccess},
    auth::{password, AuthUser, Role},
    db,
    error::{AppError, AppResult},
    secrets::Secrets,
    storage::{safe_path, transfer, Access, LogicalPath, ResolvedPath, Storage},
};

/// Longest a link may live: 90 days.
pub const MAX_LINK_HOURS: i64 = 24 * 90;
/// How long an unlocked password-protected link stays open in one browser.
pub const GRANT_SECS: i64 = 60 * 60;
/// Most links one account may have at a time.
pub const MAX_LINKS_PER_USER: i64 = 500;
/// The address a link is opened at (`/s/<token>`).
pub const LINK_PREFIX: &str = "/s/";

const GRANT_PURPOSE: &str = "share-link-grant";

/// The application share links belong to (File Station).
pub const FILES_APP: &str = "files";

/// Whether a File Station decision lets an account use share links: `write`
/// is making a link, which a read-only grant may not do.
fn files_grant_allows(access: &AppAccess, write: bool) -> bool {
    access.allowed && !(write && access.read_only)
}

/// Whether `user` may use share links now: File Station is installed and
/// group policy allows it for the account (administrators always, unless it
/// is uninstalled). `write` asks about making a link.
pub async fn files_allowed(pool: &SqlitePool, user: &AuthUser, write: bool) -> AppResult<bool> {
    let decision = access::app_access(pool, user, FILES_APP).await?;
    Ok(files_grant_allows(&decision, write))
}

/// Who may share with links.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WhoShares {
    /// Every account that may use File Station.
    #[default]
    Everyone,
    Admins,
    Nobody,
}

/// The server's rules for share links (Control Panel → Share links → Rules).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkRules {
    pub who: WhoShares,
    /// A shared folder's files only by those who may change them.
    pub only_writable: bool,
    /// Every new link gets a password.
    pub password_required: bool,
    /// The longest a new link may last.
    pub max_hours: i64,
}

impl Default for LinkRules {
    fn default() -> Self {
        Self {
            who: WhoShares::Everyone,
            only_writable: false,
            password_required: false,
            max_hours: MAX_LINK_HOURS,
        }
    }
}

/// Where the rules are kept (`settings`).
const RULES_SETTING: &str = "shareLinks";

impl LinkRules {
    /// The rules now. A database that does not answer is an error here, not
    /// "no rules": they may be what keeps links closed.
    pub async fn load(pool: &SqlitePool) -> AppResult<Self> {
        let raw: Option<String> = sqlx::query_scalar("SELECT value FROM settings WHERE key = ?")
            .bind(RULES_SETTING)
            .fetch_optional(pool)
            .await?;
        let Some(raw) = raw else {
            return Ok(Self::default());
        };
        Ok(match serde_json::from_str::<Self>(&raw) {
            Ok(rules) if rules.checked().is_ok() => rules,
            // Nobody shares until an administrator sets them again.
            _ => {
                tracing::warn!("the share link rules cannot be read; share links are off");
                Self {
                    who: WhoShares::Nobody,
                    ..Self::default()
                }
            }
        })
    }

    pub async fn save(&self, pool: &SqlitePool) -> AppResult<()> {
        self.checked()?;
        let raw = serde_json::to_string(self)
            .map_err(|e| AppError::internal(format!("cannot keep the link rules: {e}")))?;
        db::set_setting(pool, RULES_SETTING, &raw).await
    }

    fn checked(&self) -> AppResult<()> {
        if (1..=MAX_LINK_HOURS).contains(&self.max_hours) {
            Ok(())
        } else {
            Err(AppError::bad_request(format!(
                "links can last from 1 hour to {} days",
                MAX_LINK_HOURS / 24
            )))
        }
    }

    /// Whether these rules let `user` share at all.
    pub fn let_share(&self, user: &AuthUser) -> bool {
        match self.who {
            WhoShares::Everyone => true,
            WhoShares::Admins => user.is_admin(),
            WhoShares::Nobody => false,
        }
    }

    /// Whether `item`, which its owner may read, may be shared.
    fn let_out(&self, item: &ResolvedPath) -> bool {
        !self.only_writable || item.allows_write()
    }

    fn check_hours(&self, hours: i64) -> AppResult<()> {
        if (1..=self.max_hours).contains(&hours) {
            return Ok(());
        }
        let longest = match self.max_hours {
            1 => "1 hour".to_string(),
            hours if hours % 24 != 0 => format!("{hours} hours"),
            24 => "1 day".to_string(),
            hours => format!("{} days", hours / 24),
        };
        Err(AppError::bad_request(format!(
            "a link can last from 1 hour to {longest}"
        )))
    }
}

/// Whether a link works at the moment, for the lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkState {
    Ok,
    /// Its owner may not share now: the account is off, File Station is
    /// closed to it, or the rules say so. It works again once that changes.
    Paused,
    /// The item was moved, deleted or replaced, or its owner lost access.
    Missing,
}

/// What to change about a link; a field left out stays as it is.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LinkChange {
    /// Counted from now.
    #[serde(default)]
    pub expires_in_hours: Option<i64>,
    /// A new password; an empty one takes the password away.
    #[serde(default)]
    pub password: Option<String>,
}

/// A share link as its owner (or an administrator) sees it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LinkDto {
    pub id: String,
    /// `/s/<token>`; the client prefixes its own origin.
    pub url: String,
    pub path: String,
    pub name: String,
    pub kind: String,
    pub has_password: bool,
    pub expires_at: i64,
    pub created_at: i64,
    pub downloads: i64,
    pub last_used_at: Option<i64>,
    pub owner_id: i64,
    pub owner: String,
    /// Only in lists that ask for it ([`check_states`]).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<LinkState>,
}

/// A stored link, as the public routes need it.
#[derive(Debug, Clone)]
pub struct LinkRecord {
    pub id: String,
    pub owner_id: i64,
    pub path: String,
    pub kind: String,
    pub password_hash: Option<String>,
    pub expires_at: i64,
}

impl LinkRecord {
    pub fn needs_password(&self) -> bool {
        self.password_hash.is_some()
    }
}

/// A new random link secret (43 URL-safe characters).
pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The lookup key for a secret.
pub fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// Whether `token` has the shape of a link secret (cheap check before any
/// database lookup).
pub fn plausible_token(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn name_of(path: &str) -> String {
    path.rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or("Home")
        .to_string()
}

/// Delete links that have expired.
pub async fn sweep_expired(pool: &SqlitePool) -> AppResult<u64> {
    let done = sqlx::query("DELETE FROM share_links WHERE expires_at <= ?")
        .bind(db::now_ms())
        .execute(pool)
        .await?;
    Ok(done.rows_affected())
}

fn require_sharing(rules: &LinkRules, user: &AuthUser) -> AppResult<()> {
    if rules.let_share(user) {
        return Ok(());
    }
    Err(AppError::Forbidden(match rules.who {
        WhoShares::Admins => "only administrators share with links on this server",
        _ => "share links are turned off on this server",
    }))
}

/// The hash of a link's password, or none when the rules allow a link
/// without one.
async fn hash_link_password(rules: &LinkRules, value: Option<&str>) -> AppResult<Option<String>> {
    match value.map(str::trim).filter(|value| !value.is_empty()) {
        // Same rules as account passwords (length and character mix).
        Some(value) => Ok(Some(
            password::hash_password_async(value.to_string()).await?,
        )),
        None if rules.password_required => Err(AppError::bad_request(
            "links need a password on this server",
        )),
        None => Ok(None),
    }
}

/// Create a link to `path` for `user`. Returns the link with its address.
pub async fn create(
    pool: &SqlitePool,
    secrets: &Secrets,
    storage: &Storage,
    user: &AuthUser,
    path: &str,
    expires_in_hours: i64,
    link_password: Option<&str>,
) -> AppResult<LinkDto> {
    // The API's app policy already refuses this; checked here too so no
    // other caller can make a link File Station's policy would not allow.
    if !files_allowed(pool, user, true).await? {
        return Err(AppError::Forbidden("access denied by group policy"));
    }
    let rules = LinkRules::load(pool).await?;
    require_sharing(&rules, user)?;
    rules.check_hours(expires_in_hours)?;
    let resolved = storage.resolve(pool, user, path, Access::Read).await?;
    if resolved.logical.is_root() {
        return Err(AppError::bad_request(
            "share a file or folder inside Home, not all of Home",
        ));
    }
    let meta = tokio::fs::symlink_metadata(&resolved.physical).await?;
    let kind = if meta.is_dir() {
        "dir"
    } else if meta.is_file() {
        "file"
    } else {
        return Err(AppError::bad_request(
            "only files and folders can be shared",
        ));
    };
    if !rules.let_out(&resolved) {
        return Err(AppError::Forbidden(
            "only those who may change this folder may share from it",
        ));
    }
    let password_hash = hash_link_password(&rules, link_password).await?;
    sweep_expired(pool).await?;
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM share_links WHERE owner_id = ?")
        .bind(user.id)
        .fetch_one(pool)
        .await?;
    if count >= MAX_LINKS_PER_USER {
        return Err(AppError::Conflict(format!(
            "you already have {MAX_LINKS_PER_USER} share links; delete some first"
        )));
    }
    let token = new_token();
    let sealed = secrets
        .encrypt_str(&token)
        .map_err(|e| AppError::internal(format!("cannot seal link: {e}")))?;
    let id = Uuid::new_v4().to_string();
    let now = db::now_ms();
    let expires_at = now + expires_in_hours * 3_600_000;
    let logical = resolved.logical.as_string();
    sqlx::query(
        "INSERT INTO share_links
           (id, token_hash, token_sealed, owner_id, path, kind, password_hash, expires_at, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(token_hash(&token))
    .bind(&sealed)
    .bind(user.id)
    .bind(&logical)
    .bind(kind)
    .bind(&password_hash)
    .bind(expires_at)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(LinkDto {
        id,
        url: format!("{LINK_PREFIX}{token}"),
        name: name_of(&logical),
        path: logical,
        kind: kind.to_string(),
        has_password: password_hash.is_some(),
        expires_at,
        created_at: now,
        downloads: 0,
        last_used_at: None,
        owner_id: user.id,
        owner: user.username.clone(),
        state: None,
    })
}

/// The caller's links, or every account's for an administrator who asks.
pub async fn list(
    pool: &SqlitePool,
    secrets: &Secrets,
    user: &AuthUser,
    everyone: bool,
) -> AppResult<Vec<LinkDto>> {
    if everyone {
        user.require_admin()?;
    }
    sweep_expired(pool).await?;
    let rows = sqlx::query(
        "SELECT l.id, l.token_sealed, l.owner_id, l.path, l.kind,
                l.password_hash IS NOT NULL AS has_password,
                l.expires_at, l.created_at, l.downloads, l.last_used_at,
                u.username AS owner
         FROM share_links l JOIN users u ON u.id = l.owner_id
         WHERE ? OR l.owner_id = ?
         ORDER BY l.created_at DESC",
    )
    .bind(everyone)
    .bind(user.id)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let sealed: String = row.get("token_sealed");
        // A link sealed with another server key (restored database) can no
        // longer be shown; it still works for whoever has its address.
        let url = secrets
            .decrypt_string(&sealed)
            .map(|token| format!("{LINK_PREFIX}{token}"))
            .unwrap_or_default();
        let path: String = row.get("path");
        out.push(LinkDto {
            id: row.get("id"),
            url,
            name: name_of(&path),
            path,
            kind: row.get("kind"),
            has_password: row.get::<i64, _>("has_password") != 0,
            expires_at: row.get("expires_at"),
            created_at: row.get("created_at"),
            downloads: row.get("downloads"),
            last_used_at: row.get("last_used_at"),
            owner_id: row.get("owner_id"),
            owner: row.get("owner"),
            state: None,
        });
    }
    Ok(out)
}

/// Fill in whether each of `links` works now, as whoever opens it would find.
pub async fn check_states(
    pool: &SqlitePool,
    storage: &Storage,
    links: &mut [LinkDto],
) -> AppResult<()> {
    let rules = LinkRules::load(pool).await?;
    let mut owners: HashMap<i64, Option<AuthUser>> = HashMap::new();
    for link in links {
        let record = LinkRecord {
            id: link.id.clone(),
            owner_id: link.owner_id,
            path: link.path.clone(),
            kind: link.kind.clone(),
            password_hash: None,
            expires_at: link.expires_at,
        };
        if let Entry::Vacant(owner_of) = owners.entry(link.owner_id) {
            owner_of.insert(owner(pool, &record).await?);
        }
        link.state = Some(match owners.get(&link.owner_id).and_then(Option::as_ref) {
            None => LinkState::Paused,
            Some(owner) => match resolve(pool, storage, owner, &record, None).await {
                Ok(_) => LinkState::Ok,
                Err(_) if !may_leave(pool, storage, &rules, owner, &link.path).await => {
                    LinkState::Paused
                }
                Err(_) => LinkState::Missing,
            },
        });
    }
    Ok(())
}

/// Whether the rules let an item its owner still reads go out as a link.
async fn may_leave(
    pool: &SqlitePool,
    storage: &Storage,
    rules: &LinkRules,
    owner: &AuthUser,
    path: &str,
) -> bool {
    match storage.resolve(pool, owner, path, Access::Read).await {
        Ok(item) => rules.let_out(&item),
        // It is not the rules that stop this one.
        Err(_) => true,
    }
}

/// Change how long a link lasts, or its password. Its owner only: what an
/// administrator may do about somebody else's link is stop it.
pub async fn change(
    pool: &SqlitePool,
    user: &AuthUser,
    id: &str,
    change: LinkChange,
) -> AppResult<String> {
    if !files_allowed(pool, user, true).await? {
        return Err(AppError::Forbidden("access denied by group policy"));
    }
    let rules = LinkRules::load(pool).await?;
    require_sharing(&rules, user)?;
    if let Some(hours) = change.expires_in_hours {
        rules.check_hours(hours)?;
    }
    let now = db::now_ms();
    let path: String = sqlx::query_scalar(
        "SELECT path FROM share_links WHERE id = ? AND owner_id = ? AND expires_at > ?",
    )
    .bind(id)
    .bind(user.id)
    .bind(now)
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::NotFound("link not found"))?;
    let hash = match &change.password {
        Some(value) => Some(hash_link_password(&rules, Some(value)).await?),
        None => None,
    };
    sqlx::query(
        "UPDATE share_links
         SET expires_at = COALESCE(?, expires_at),
             password_hash = CASE WHEN ? THEN ? ELSE password_hash END
         WHERE id = ? AND owner_id = ?",
    )
    .bind(change.expires_in_hours.map(|hours| now + hours * 3_600_000))
    .bind(hash.is_some())
    .bind(hash.flatten())
    .bind(id)
    .bind(user.id)
    .execute(pool)
    .await?;
    Ok(path)
}

/// Delete a link (its owner or an administrator). Returns its owner and path.
pub async fn delete(pool: &SqlitePool, user: &AuthUser, id: &str) -> AppResult<(i64, String)> {
    let row = sqlx::query("SELECT owner_id, path FROM share_links WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(AppError::NotFound("link not found"))?;
    let owner: i64 = row.get("owner_id");
    if owner != user.id && !user.is_admin() {
        // Someone else's link looks like a missing one.
        return Err(AppError::NotFound("link not found"));
    }
    sqlx::query("DELETE FROM share_links WHERE id = ?")
        .bind(id)
        .execute(pool)
        .await?;
    Ok((owner, row.get("path")))
}

/// Look a link up by its secret. Unknown and expired links are both `None`.
pub async fn find(pool: &SqlitePool, token: &str) -> AppResult<Option<LinkRecord>> {
    if !plausible_token(token) {
        return Ok(None);
    }
    let row = sqlx::query(
        "SELECT id, owner_id, path, kind, password_hash, expires_at
         FROM share_links WHERE token_hash = ?",
    )
    .bind(token_hash(token))
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let record = LinkRecord {
        id: row.get("id"),
        owner_id: row.get("owner_id"),
        path: row.get("path"),
        kind: row.get("kind"),
        password_hash: row.get("password_hash"),
        expires_at: row.get("expires_at"),
    };
    if record.expires_at <= db::now_ms() {
        return Ok(None);
    }
    Ok(Some(record))
}

/// Check a link password.
pub async fn check_password(record: &LinkRecord, candidate: &str) -> AppResult<bool> {
    match &record.password_hash {
        None => Ok(true),
        Some(phc) => password::verify_password_async(candidate.to_string(), phc.clone()).await,
    }
}

fn grant_message(record: &LinkRecord, until: i64) -> Vec<u8> {
    // The hash is in it, so a changed password ends every grant given for the
    // one before.
    let password = record.password_hash.as_deref().unwrap_or("");
    format!("{}|{until}|{password}", record.id).into_bytes()
}

/// A short-lived proof that the link's password was given (`<until>.<mac>`).
pub fn issue_grant(secrets: &Secrets, record: &LinkRecord, now_secs: i64) -> String {
    let until = (now_secs + GRANT_SECS).min(record.expires_at / 1000);
    let mac = secrets.hmac_hex(GRANT_PURPOSE, &grant_message(record, until));
    format!("{until}.{mac}")
}

/// Whether the request may use the link: no password, or a valid grant.
pub fn grant_ok(
    secrets: &Secrets,
    record: &LinkRecord,
    grant: Option<&str>,
    now_secs: i64,
) -> bool {
    if !record.needs_password() {
        return true;
    }
    let Some((until, mac)) = grant.and_then(|g| g.split_once('.')) else {
        return false;
    };
    let Ok(until) = until.parse::<i64>() else {
        return false;
    };
    until > now_secs && secrets.verify_hmac_hex(GRANT_PURPOSE, &grant_message(record, until), mac)
}

/// The link's owner, if the account is still active, may still use File
/// Station and may share by the server's rules. The returned principal has
/// the owner's current role and folder access.
pub async fn owner(pool: &SqlitePool, record: &LinkRecord) -> AppResult<Option<AuthUser>> {
    let probe = AuthUser {
        id: record.owner_id,
        username: String::new(),
        display_name: String::new(),
        role: Role::User,
        session_id: format!("share-link:{}", record.id),
        quota_bytes: 0,
        must_change_password: false,
        visit: None,
    };
    match transfer::revalidate_actor(pool, &probe).await {
        Ok(user)
            if files_allowed(pool, &user, false).await?
                && LinkRules::load(pool).await?.let_share(&user) =>
        {
            Ok(Some(user))
        }
        Ok(_) => Ok(None),
        Err(AppError::Forbidden(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Join a sub-path (relative to a folder link) onto the link's path. Empty
/// means the link's own item.
pub fn target_path(record: &LinkRecord, sub: Option<&str>) -> AppResult<String> {
    let sub = sub.unwrap_or("").trim_matches('/');
    if sub.is_empty() {
        return Ok(record.path.clone());
    }
    if record.kind != "dir" {
        return Err(AppError::NotFound("path not found"));
    }
    let base = LogicalPath::parse(&record.path)?;
    let mut parts = Vec::new();
    for part in sub.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        safe_path::validate_component(part).map_err(|_| AppError::NotFound("path not found"))?;
        parts.push(part.to_string());
    }
    Ok(base.with_segments(&parts)?.as_string())
}

/// Resolve what a link points at (or a path inside a folder link) as the
/// owner, with read access. Anything that fails is a plain 404.
pub async fn resolve(
    pool: &SqlitePool,
    storage: &Storage,
    owner: &AuthUser,
    record: &LinkRecord,
    sub: Option<&str>,
) -> AppResult<ResolvedPath> {
    let path = target_path(record, sub)?;
    let resolved = storage
        .resolve(pool, owner, &path, Access::Read)
        .await
        .map_err(|_| AppError::NotFound("this link no longer works"))?;
    if !LinkRules::load(pool).await?.let_out(&resolved) {
        return Err(AppError::NotFound("this link no longer works"));
    }
    let meta = tokio::fs::symlink_metadata(&resolved.physical)
        .await
        .map_err(|_| AppError::NotFound("this link no longer works"))?;
    // The item must still be what the link was made for.
    if sub.unwrap_or("").trim_matches('/').is_empty() {
        let same =
            (record.kind == "dir" && meta.is_dir()) || (record.kind == "file" && meta.is_file());
        if !same {
            return Err(AppError::NotFound("this link no longer works"));
        }
    }
    Ok(resolved)
}

/// Count a download.
pub async fn record_use(pool: &SqlitePool, record: &LinkRecord) {
    let _ = sqlx::query(
        "UPDATE share_links SET downloads = downloads + 1, last_used_at = ? WHERE id = ?",
    )
    .bind(db::now_ms())
    .bind(&record.id)
    .execute(pool)
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Storage;

    struct Ctx {
        _dir: tempfile::TempDir,
        storage: Storage,
        pool: SqlitePool,
        secrets: Secrets,
        alice: AuthUser,
        bob: AuthUser,
    }

    fn user(id: i64, name: &str, role: Role) -> AuthUser {
        AuthUser {
            id,
            username: name.to_string(),
            display_name: name.to_string(),
            role,
            session_id: "test".into(),
            quota_bytes: 0,
            must_change_password: false,
            visit: None,
        }
    }

    async fn setup() -> Ctx {
        let dir = tempfile::tempdir().unwrap();
        let cfg = crate::storage::tests::test_config(dir.path());
        let storage = Storage::new(&cfg).unwrap();
        let pool = db::connect(&dir.path().join("links.db"), 4).await.unwrap();
        for (id, name, role) in [
            (1, "alice", "user"),
            (2, "bob", "user"),
            (3, "root", "admin"),
        ] {
            sqlx::query(
                "INSERT INTO users (id, username, password_hash, role, quota_bytes, created_at, updated_at)
                 VALUES (?, ?, 'x', ?, 0, 1, 1)",
            )
            .bind(id)
            .bind(name)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
            std::fs::create_dir_all(storage.home_dir(name)).unwrap();
        }
        let home = storage.home_dir("alice");
        std::fs::create_dir_all(home.join("trip/day1")).unwrap();
        std::fs::write(home.join("trip/day1/a.jpg"), b"jpg").unwrap();
        std::fs::write(home.join("report.pdf"), b"pdf").unwrap();
        let secrets = Secrets::load_or_create(&dir.path().join("secret.key")).unwrap();
        Ctx {
            _dir: dir,
            storage,
            pool,
            secrets,
            alice: user(1, "alice", Role::User),
            bob: user(2, "bob", Role::User),
        }
    }

    fn token_of(link: &LinkDto) -> &str {
        link.url.strip_prefix(LINK_PREFIX).unwrap()
    }

    #[tokio::test]
    async fn create_find_list_and_delete() {
        let ctx = setup().await;
        let link = create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/trip",
            24,
            None,
        )
        .await
        .unwrap();
        assert_eq!(link.kind, "dir");
        assert_eq!(link.name, "trip");
        assert!(plausible_token(token_of(&link)));

        let record = find(&ctx.pool, token_of(&link)).await.unwrap().unwrap();
        assert_eq!(record.path, "/trip");
        assert!(find(&ctx.pool, &new_token()).await.unwrap().is_none());
        assert!(find(&ctx.pool, "short").await.unwrap().is_none());

        // The owner sees the same address again; Bob sees nothing.
        let mine = list(&ctx.pool, &ctx.secrets, &ctx.alice, false)
            .await
            .unwrap();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].url, link.url);
        assert!(list(&ctx.pool, &ctx.secrets, &ctx.bob, false)
            .await
            .unwrap()
            .is_empty());
        assert!(list(&ctx.pool, &ctx.secrets, &ctx.bob, true).await.is_err());
        let admin = user(3, "root", Role::Admin);
        assert_eq!(
            list(&ctx.pool, &ctx.secrets, &admin, true)
                .await
                .unwrap()
                .len(),
            1
        );

        // Only the owner (or an administrator) can delete it.
        assert!(delete(&ctx.pool, &ctx.bob, &link.id).await.is_err());
        delete(&ctx.pool, &ctx.alice, &link.id).await.unwrap();
        assert!(find(&ctx.pool, token_of(&link)).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn create_checks_access_and_limits() {
        let ctx = setup().await;
        // Bob cannot share Alice's files: his "/report.pdf" is in his home.
        assert!(create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.bob,
            "/report.pdf",
            24,
            None
        )
        .await
        .is_err());
        assert!(create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/",
            24,
            None
        )
        .await
        .is_err());
        assert!(create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/report.pdf",
            0,
            None
        )
        .await
        .is_err());
        assert!(create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/report.pdf",
            MAX_LINK_HOURS + 1,
            None
        )
        .await
        .is_err());
        assert!(create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/report.pdf",
            1,
            Some("ab")
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn expired_links_stop_working_and_are_swept() {
        let ctx = setup().await;
        let link = create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/report.pdf",
            1,
            None,
        )
        .await
        .unwrap();
        sqlx::query("UPDATE share_links SET expires_at = ? WHERE id = ?")
            .bind(db::now_ms() - 1)
            .bind(&link.id)
            .execute(&ctx.pool)
            .await
            .unwrap();
        assert!(find(&ctx.pool, token_of(&link)).await.unwrap().is_none());
        assert_eq!(sweep_expired(&ctx.pool).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn passwords_and_grants() {
        let ctx = setup().await;
        let link = create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/report.pdf",
            24,
            Some("Open-sesame-42"),
        )
        .await
        .unwrap();
        assert!(link.has_password);
        let record = find(&ctx.pool, token_of(&link)).await.unwrap().unwrap();
        assert!(check_password(&record, "Open-sesame-42").await.unwrap());
        assert!(!check_password(&record, "wrong").await.unwrap());

        let now = db::now_ms() / 1000;
        assert!(!grant_ok(&ctx.secrets, &record, None, now));
        let grant = issue_grant(&ctx.secrets, &record, now);
        assert!(grant_ok(&ctx.secrets, &record, Some(&grant), now));
        // Expired, tampered and other links' grants are refused.
        assert!(!grant_ok(
            &ctx.secrets,
            &record,
            Some(&grant),
            now + GRANT_SECS + 1
        ));
        let (until, mac) = grant.split_once('.').unwrap();
        let later = format!("{}.{mac}", until.parse::<i64>().unwrap() + 3600);
        assert!(!grant_ok(&ctx.secrets, &record, Some(&later), now));
        let mut other = record.clone();
        other.id = "other".into();
        assert!(!grant_ok(&ctx.secrets, &other, Some(&grant), now));
    }

    #[tokio::test]
    async fn folder_links_stay_inside_their_folder() {
        let ctx = setup().await;
        let link = create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/trip",
            24,
            None,
        )
        .await
        .unwrap();
        let record = find(&ctx.pool, token_of(&link)).await.unwrap().unwrap();
        let owner = owner(&ctx.pool, &record).await.unwrap().unwrap();
        let file = resolve(&ctx.pool, &ctx.storage, &owner, &record, Some("day1/a.jpg"))
            .await
            .unwrap();
        assert_eq!(file.logical.as_string(), "/trip/day1/a.jpg");
        assert!(target_path(&record, Some("../report.pdf")).is_err());
        assert!(target_path(&record, Some("day1/../../report.pdf")).is_err());
        assert!(
            resolve(&ctx.pool, &ctx.storage, &owner, &record, Some("missing"))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn a_disabled_owner_or_a_changed_item_breaks_the_link() {
        let ctx = setup().await;
        let link = create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/report.pdf",
            24,
            None,
        )
        .await
        .unwrap();
        let record = find(&ctx.pool, token_of(&link)).await.unwrap().unwrap();

        // The file is replaced by a folder of the same name.
        let home = ctx.storage.home_dir("alice");
        std::fs::remove_file(home.join("report.pdf")).unwrap();
        std::fs::create_dir(home.join("report.pdf")).unwrap();
        let owner_user = owner(&ctx.pool, &record).await.unwrap().unwrap();
        assert!(resolve(&ctx.pool, &ctx.storage, &owner_user, &record, None)
            .await
            .is_err());

        sqlx::query("UPDATE users SET active = 0 WHERE id = 1")
            .execute(&ctx.pool)
            .await
            .unwrap();
        assert!(owner(&ctx.pool, &record).await.unwrap().is_none());
    }

    /// Deny File Station to an account, as Control Panel's rule editor does.
    async fn deny_files(pool: &SqlitePool, user_id: i64) {
        sqlx::query(
            "INSERT OR REPLACE INTO user_app_rules (user_id, app_id, rule, updated_at)
             VALUES (?, 'files', 'none', 1)",
        )
        .bind(user_id)
        .execute(pool)
        .await
        .unwrap();
        crate::access::bump_generation();
    }

    #[tokio::test]
    async fn file_station_policy_decides_who_makes_links() {
        let ctx = setup().await;
        deny_files(&ctx.pool, 1).await;
        let refused = create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/report.pdf",
            24,
            None,
        )
        .await;
        assert!(
            matches!(refused, Err(AppError::Forbidden(_))),
            "{refused:?}"
        );
        // Bob keeps File Station by default and may share his own files.
        std::fs::write(ctx.storage.home_dir("bob").join("notes.txt"), b"n").unwrap();
        create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.bob,
            "/notes.txt",
            24,
            None,
        )
        .await
        .unwrap();
    }

    async fn share(ctx: &Ctx, who: &AuthUser, path: &str, hours: i64) -> AppResult<LinkDto> {
        create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            who,
            path,
            hours,
            None,
        )
        .await
    }

    async fn state_of(ctx: &Ctx, who: &AuthUser, id: &str) -> LinkState {
        let mut links = list(&ctx.pool, &ctx.secrets, who, false).await.unwrap();
        links.retain(|link| link.id == id);
        check_states(&ctx.pool, &ctx.storage, &mut links)
            .await
            .unwrap();
        links[0].state.unwrap()
    }

    #[tokio::test]
    async fn the_rules_decide_who_shares_and_how() {
        let ctx = setup().await;
        let admin = user(3, "root", Role::Admin);
        std::fs::write(ctx.storage.home_dir("root").join("plan.txt"), b"p").unwrap();
        let link = share(&ctx, &ctx.alice, "/trip", 24).await.unwrap();
        let record = find(&ctx.pool, token_of(&link)).await.unwrap().unwrap();
        let set = async |rules: LinkRules| rules.save(&ctx.pool).await.unwrap();

        // Administrators only: Alice's link stops with her right to share.
        set(LinkRules {
            who: WhoShares::Admins,
            ..LinkRules::default()
        })
        .await;
        assert!(matches!(
            share(&ctx, &ctx.alice, "/report.pdf", 1).await,
            Err(AppError::Forbidden(_))
        ));
        let change_it = LinkChange {
            expires_in_hours: Some(48),
            password: None,
        };
        assert!(change(&ctx.pool, &ctx.alice, &link.id, change_it)
            .await
            .is_err());
        assert!(owner(&ctx.pool, &record).await.unwrap().is_none());
        assert_eq!(
            state_of(&ctx, &ctx.alice, &link.id).await,
            LinkState::Paused
        );
        share(&ctx, &admin, "/plan.txt", 24).await.unwrap();

        // Nobody, administrators included; and back again.
        set(LinkRules {
            who: WhoShares::Nobody,
            ..LinkRules::default()
        })
        .await;
        assert!(share(&ctx, &admin, "/plan.txt", 24).await.is_err());
        set(LinkRules::default()).await;
        assert!(owner(&ctx.pool, &record).await.unwrap().is_some());
        assert_eq!(state_of(&ctx, &ctx.alice, &link.id).await, LinkState::Ok);

        // A password and a shorter life for what is made from now on.
        set(LinkRules {
            password_required: true,
            max_hours: 48,
            ..LinkRules::default()
        })
        .await;
        assert!(share(&ctx, &ctx.alice, "/report.pdf", 24).await.is_err());
        let with_password = async |hours| {
            create(
                &ctx.pool,
                &ctx.secrets,
                &ctx.storage,
                &ctx.alice,
                "/report.pdf",
                hours,
                Some("Open-sesame-42"),
            )
            .await
        };
        let error = with_password(49).await.unwrap_err();
        assert!(error.public_message().contains("2 days"), "{error:?}");
        with_password(48).await.unwrap();
        assert!(owner(&ctx.pool, &record).await.unwrap().is_some());

        for hours in [0, MAX_LINK_HOURS + 1] {
            let rules = LinkRules {
                max_hours: hours,
                ..LinkRules::default()
            };
            assert!(rules.save(&ctx.pool).await.is_err());
        }
        // Rules that cannot be read close the links, not open them.
        for bad in ["{", r#"{"who":"friends"}"#, r#"{"who":"everyone"}"#] {
            db::set_setting(&ctx.pool, RULES_SETTING, bad)
                .await
                .unwrap();
            assert_eq!(
                LinkRules::load(&ctx.pool).await.unwrap().who,
                WhoShares::Nobody,
                "{bad}"
            );
            assert!(owner(&ctx.pool, &record).await.unwrap().is_none());
        }
    }

    #[tokio::test]
    async fn readers_of_a_shared_folder_share_from_it_unless_the_rules_say_no() {
        let ctx = setup().await;
        let admin = user(3, "root", Role::Admin);
        let input = serde_json::from_value(serde_json::json!({
            "name": "team",
            "members": [{"userId": 1, "perms": "read"}, {"userId": 2, "perms": "write"}],
        }))
        .unwrap();
        crate::storage::shares::create(&ctx.pool, &ctx.storage, &admin, input)
            .await
            .unwrap();
        let plan = ctx.storage.shared_container_dir("team").join("plan.txt");
        std::fs::write(plan, b"plan").unwrap();
        let reader = share(&ctx, &ctx.alice, "/shared/team/plan.txt", 24)
            .await
            .unwrap();
        let writer = share(&ctx, &ctx.bob, "/shared/team/plan.txt", 24)
            .await
            .unwrap();

        LinkRules {
            only_writable: true,
            ..LinkRules::default()
        }
        .save(&ctx.pool)
        .await
        .unwrap();
        assert!(matches!(
            share(&ctx, &ctx.alice, "/shared/team/plan.txt", 24).await,
            Err(AppError::Forbidden(_))
        ));
        // Her own files are hers to share.
        share(&ctx, &ctx.alice, "/report.pdf", 24).await.unwrap();
        for (who, link, state) in [
            (&ctx.alice, &reader, LinkState::Paused),
            (&ctx.bob, &writer, LinkState::Ok),
        ] {
            let record = find(&ctx.pool, token_of(link)).await.unwrap().unwrap();
            let owner = owner(&ctx.pool, &record).await.unwrap().unwrap();
            let opened = resolve(&ctx.pool, &ctx.storage, &owner, &record, None).await;
            assert_eq!(opened.is_ok(), state == LinkState::Ok, "{}", who.id);
            assert_eq!(state_of(&ctx, who, &link.id).await, state);
        }
    }

    #[tokio::test]
    async fn a_link_can_be_changed_by_its_owner_alone() {
        let ctx = setup().await;
        let link = share(&ctx, &ctx.alice, "/report.pdf", 1).await.unwrap();
        let record = async || find(&ctx.pool, token_of(&link)).await.unwrap().unwrap();
        let set = |hours, password: Option<&str>| LinkChange {
            expires_in_hours: hours,
            password: password.map(str::to_string),
        };
        for other in [&ctx.bob, &user(3, "root", Role::Admin)] {
            assert!(matches!(
                change(&ctx.pool, other, &link.id, set(Some(2), None)).await,
                Err(AppError::NotFound(_))
            ));
        }
        assert_eq!(record().await.expires_at, link.expires_at);

        change(&ctx.pool, &ctx.alice, &link.id, set(Some(72), None))
            .await
            .unwrap();
        assert!(record().await.expires_at > link.expires_at + 70 * 3_600_000);
        assert!(!record().await.needs_password());

        // A new password ends what the one before had opened.
        let now = db::now_ms() / 1000;
        let made_up = || format!("Pw-{}-A1!", uuid::Uuid::new_v4().simple());
        for password in [made_up(), made_up()] {
            let before = record().await;
            let grant = issue_grant(&ctx.secrets, &before, now);
            change(&ctx.pool, &ctx.alice, &link.id, set(None, Some(&password)))
                .await
                .unwrap();
            let after = record().await;
            assert!(check_password(&after, &password).await.unwrap());
            assert!(!grant_ok(&ctx.secrets, &after, Some(&grant), now));
        }
        assert!(record().await.expires_at > link.expires_at + 70 * 3_600_000);
        assert!(
            change(&ctx.pool, &ctx.alice, &link.id, set(None, Some("ab")))
                .await
                .is_err()
        );
        assert!(change(
            &ctx.pool,
            &ctx.alice,
            &link.id,
            set(Some(MAX_LINK_HOURS + 1), None)
        )
        .await
        .is_err());
        change(&ctx.pool, &ctx.alice, &link.id, set(None, Some("")))
            .await
            .unwrap();
        assert!(!record().await.needs_password());

        std::fs::remove_file(ctx.storage.home_dir("alice").join("report.pdf")).unwrap();
        assert_eq!(
            state_of(&ctx, &ctx.alice, &link.id).await,
            LinkState::Missing
        );
        deny_files(&ctx.pool, 1).await;
        assert_eq!(
            state_of(&ctx, &ctx.alice, &link.id).await,
            LinkState::Paused
        );
    }

    #[test]
    fn a_read_only_file_station_grant_opens_links_but_makes_none() {
        let decision = |allowed, read_only| AppAccess {
            app_id: FILES_APP.into(),
            allowed,
            read_only,
            sources: Vec::new(),
            fallback: "explicit".into(),
        };
        assert!(files_grant_allows(&decision(true, false), true));
        assert!(files_grant_allows(&decision(true, true), false));
        assert!(!files_grant_allows(&decision(true, true), true));
        assert!(!files_grant_allows(&decision(false, false), false));
        assert!(!files_grant_allows(&decision(false, false), true));
    }

    #[tokio::test]
    async fn a_link_stops_when_its_owner_loses_file_station() {
        let ctx = setup().await;
        let link = create(
            &ctx.pool,
            &ctx.secrets,
            &ctx.storage,
            &ctx.alice,
            "/trip",
            24,
            None,
        )
        .await
        .unwrap();
        let record = find(&ctx.pool, token_of(&link)).await.unwrap().unwrap();
        assert!(owner(&ctx.pool, &record).await.unwrap().is_some());

        deny_files(&ctx.pool, 1).await;
        assert!(owner(&ctx.pool, &record).await.unwrap().is_none());

        // Given back, the same link works again (it was never a grant).
        sqlx::query("DELETE FROM user_app_rules WHERE user_id = 1")
            .execute(&ctx.pool)
            .await
            .unwrap();
        crate::access::bump_generation();
        assert!(owner(&ctx.pool, &record).await.unwrap().is_some());
    }
}
