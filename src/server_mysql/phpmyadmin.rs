//! Administrators' phpMyAdmin on the server's own MySQL.
//!
//! Each administrator's phpMyAdmin gets a MySQL account of its own there
//! (`rast_admin_<account>`), which may do what root may. RAST makes its
//! password anew each time phpMyAdmin is opened there, keeps it, and adds it
//! to every request it passes on to that phpMyAdmin ([`HEADER`]); an
//! administrator who is none any more loses it with the next request. The way
//! to the server is a socket in a folder of RAST's ([`folder`]), which only
//! this phpMyAdmin's container sees ([`MOUNT`]). Neither is in the home
//! folder, where everything the administrator runs could get at it.
//!
//! Once phpMyAdmin stopped, RAST closes the socket, forgets the password and
//! locks the account. It stays, locked: a view or trigger made with it goes
//! on working.

use std::{
    collections::{HashMap, HashSet},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use axum::http::HeaderValue;

use super::{
    admin_statements, lock_statements, new_password,
    relay::{Relay, Target},
    Who,
};
use crate::{
    auth::AuthUser,
    codeserver::{workspaces::account as active_account, Listed},
    packages::version::Version,
    state::AppState,
};

/// `<account>:<password>`, from RAST to phpMyAdmin. The browser's own header
/// of that name never gets through ([`crate::codeserver::proxy`] drops every
/// `x-rast-…`).
pub const HEADER: &str = "x-rast-server-mysql";
/// Where phpMyAdmin's container sees [`folder`], read-only. Its settings
/// (`config.inc.php` in the package) name `mysqld.sock` there.
pub const MOUNT: &str = "/run/mysqld";
const SOCKET: &str = "mysqld.sock";
/// The first phpMyAdmin package that knows the second server.
const SINCE: &str = "5.2.3.1";
/// What was opened this short ago stays: phpMyAdmin may still be starting.
const NEW: Duration = Duration::from_secs(120);
/// An account that could not be locked (MySQL or the root helper was off) is
/// tried again after this long.
const AGAIN: Duration = Duration::from_secs(600);

/// The administrators whose phpMyAdmin reaches the server's MySQL now.
#[derive(Debug, Default)]
pub struct Doors {
    open: Mutex<HashMap<i64, Door>>,
    /// Closed, with the account still to be locked; when that was tried last.
    to_lock: Mutex<HashMap<i64, Instant>>,
    /// Opened and closed one at a time.
    busy: tokio::sync::Mutex<()>,
}

#[derive(Debug)]
struct Door {
    password: HeaderValue,
    relay: Relay,
    since: Instant,
}

/// The folder the socket is in while an administrator's phpMyAdmin is open on
/// the server's MySQL. The worker mounts it when the container starts.
pub fn folder(data_dir: &Path, owner: i64) -> PathBuf {
    data_dir.join("phpmyadmin").join(owner.to_string())
}

/// Make it, before `user`'s phpMyAdmin starts.
pub fn prepare(state: &AppState, user: &AuthUser) -> std::io::Result<()> {
    if !user.is_admin() {
        return Ok(());
    }
    let made = |dir: &Path, mode: u32| {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(mode)
            .create(dir)
    };
    // The worker, a user of its own in RAST's group, has to find it; what is
    // in it is for RAST and the container only.
    let dir = folder(state.data_dir(), user.id);
    made(dir.parent().unwrap_or(state.data_dir()), 0o750)?;
    made(&dir, 0o700)
}

/// Whether this version of the phpMyAdmin package knows the second server.
/// An older one would show the account's own instead.
pub fn knows_the_server(version: &str) -> bool {
    Version::parse(version) >= Version::parse(SINCE)
}

/// The MySQL account of an administrator's phpMyAdmin.
fn account_name(owner: i64) -> String {
    format!("rast_admin_{owner}")
}

/// The setting that keeps its password, encrypted, while it is open: RAST
/// may restart meanwhile.
fn key(owner: i64) -> String {
    format!("{KEY}{owner}")
}
const KEY: &str = "phpmyadmin.server.";

fn header_value(owner: i64, password: &str) -> Result<HeaderValue, String> {
    let mut value = HeaderValue::from_str(&format!("{}:{password}", account_name(owner)))
        .map_err(|e| e.to_string())?;
    value.set_sensitive(true);
    Ok(value)
}

impl Doors {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Door>> {
        self.open.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn to_lock(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Instant>> {
        self.to_lock.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What RAST adds to a request of `user`'s for phpMyAdmin.
    pub fn header(&self, user: &AuthUser) -> Option<HeaderValue> {
        if !user.is_admin() {
            return None;
        }
        self.lock().get(&user.id).map(|door| door.password.clone())
    }

    /// Open the server's MySQL for `user`'s phpMyAdmin, which runs already.
    /// Asked again, the same password is set again: whatever happened to the
    /// account meanwhile, phpMyAdmin gets in.
    pub async fn open(&self, state: &AppState, user: &AuthUser) -> Result<(), String> {
        if !user.is_admin() {
            return Err("only administrators may open the server's MySQL".into());
        }
        let _one = self.busy.lock().await;
        let password = match kept(state, user.id).await {
            Some(password) => password,
            None => new_password(),
        };
        let statements = admin_statements(&account_name(user.id), &password)?;
        super::run(&Who::from(user), &statements, &password).await?;
        let sealed = state
            .secrets
            .encrypt_str(&password)
            .map_err(|_| "cannot keep the password of the server's MySQL".to_string())?;
        crate::db::set_setting(&state.db, &key(user.id), &sealed)
            .await
            .map_err(|e| e.to_string())?;
        self.to_lock().remove(&user.id);
        self.hold(state, user, &password)
    }

    fn hold(&self, state: &AppState, user: &AuthUser, password: &str) -> Result<(), String> {
        let password = header_value(user.id, password)?;
        let mut open = self.lock();
        if let Some(door) = open.get_mut(&user.id).filter(|door| door.relay.is_open()) {
            door.password = password;
            door.since = Instant::now();
            return Ok(());
        }
        // The old socket goes before the new one takes its place.
        open.remove(&user.id);
        let socket = folder(state.data_dir(), user.id).join(SOCKET);
        let relay = Relay::open(&socket, 0o700, 0o600, Target::Server)
            .map_err(|e| format!("cannot open phpMyAdmin's way to the server's MySQL: {e}"))?;
        let since = Instant::now();
        open.insert(
            user.id,
            Door {
                password,
                relay,
                since,
            },
        );
        Ok(())
    }

    /// Close it for an account: no socket, no password, its MySQL account
    /// locked. Nothing happens when it is not open.
    pub async fn close(&self, state: &AppState, owner: i64) {
        let _one = self.busy.lock().await;
        let was = self.lock().remove(&owner).is_some();
        if !was && !opened(state).await.contains(&owner) {
            return;
        }
        // The password is forgotten at once; the setting stays, empty, until
        // the account is locked.
        if let Err(error) = crate::db::set_setting(&state.db, &key(owner), "").await {
            tracing::warn!(owner, %error, "cannot forget a password of the server's MySQL");
        }
        let locked = match lock_statements(&account_name(owner)) {
            Ok(statements) => super::run(&Who::of(state, owner).await, &statements, "").await,
            Err(error) => Err(error),
        };
        if let Err(error) = locked {
            if self.to_lock().insert(owner, Instant::now()).is_none() {
                tracing::warn!(owner, %error, "cannot lock phpMyAdmin's account on the server's MySQL now; RAST tries again");
            }
            return;
        }
        self.to_lock().remove(&owner);
        let _ = sqlx::query("DELETE FROM settings WHERE key = ?")
            .bind(key(owner))
            .execute(&state.db)
            .await;
    }

    /// Close it for everyone whose phpMyAdmin stopped.
    pub async fn close_unused(&self, state: &AppState, listed: &[Listed]) {
        let running: HashSet<i64> = listed
            .iter()
            .filter(|one| one.running)
            .map(|one| one.owner)
            .collect();
        for owner in opened(state).await {
            let new = self
                .lock()
                .get(&owner)
                .is_some_and(|door| door.since.elapsed() < NEW);
            let tried = self
                .to_lock()
                .get(&owner)
                .is_some_and(|tried| tried.elapsed() < AGAIN);
            if !new && !tried && !running.contains(&owner) {
                self.close(state, owner).await;
            }
        }
    }

    /// After RAST starts: phpMyAdmin went on meanwhile.
    pub async fn restore(&self, state: &AppState) {
        for owner in opened(state).await {
            let user = active_account(state, owner).await.ok().flatten();
            let held = match (user.filter(AuthUser::is_admin), kept(state, owner).await) {
                (Some(user), Some(password)) => self.hold(state, &user, &password).is_ok(),
                _ => false,
            };
            if !held {
                self.close(state, owner).await;
            }
        }
    }
}

/// The accounts it is open for, also those from before RAST restarted, and
/// those still to be locked.
async fn opened(state: &AppState) -> Vec<i64> {
    let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM settings WHERE key LIKE ? || '%'")
        .bind(KEY)
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();
    keys.iter()
        .filter_map(|key| key.strip_prefix(KEY)?.parse().ok())
        .collect()
}

async fn kept(state: &AppState, owner: i64) -> Option<String> {
    let sealed = crate::db::get_setting(&state.db, &key(owner)).await?;
    state.secrets.decrypt_string(&sealed).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_password_stays_out_of_logs() {
        let value = header_value(7, "abcdefgh-12345678").unwrap();
        assert_eq!(value, "rast_admin_7:abcdefgh-12345678");
        assert_eq!(format!("{value:?}"), "Sensitive");
        assert!(header_value(7, "a\nb").is_err());
    }

    #[test]
    fn only_a_package_with_both_servers_is_opened_on_the_servers() {
        for (version, knows) in [
            ("5.2.3", false),
            ("5.2.2.9", false),
            ("5.2.3.1", true),
            ("5.2.4", true),
            ("6.0.0", true),
            ("", false),
            ("new", false),
        ] {
            assert_eq!(knows_the_server(version), knows, "{version}");
        }
    }
}
