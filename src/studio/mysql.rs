//! A MySQL database for a web app, on its owner's own MySQL server (App
//! Center's `mysql` package, [`crate::codeserver::MYSQL`]).
//!
//! That server listens on a socket in the owner's home folder and on no
//! port. The app never sees that folder: RAST makes the database and a user
//! that may use only it, and answers on a socket of the app's own
//! (`<data_dir>/webapps/<id>/mysql/mysqld.sock`, mounted read-only at
//! [`SOCKET_DIR`]), which passes each connection on to the owner's server.
//! The app signs in as its own user; root's password stays in the owner's
//! home folder. Turning the database off, or deleting the app, keeps the
//! database: phpMyAdmin drops it.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use sqlx::{
    mysql::{MySqlConnectOptions, MySqlConnection, MySqlSslMode},
    ConnectOptions, Connection,
};
use tokio::net::{UnixListener, UnixStream};

use super::{containers, SandboxProject};
use crate::{
    codeserver::{
        program::{MYSQL_CLIENT_FILE, MYSQL_SOCKET},
        workspaces::{account, installed_version, switch},
        MYSQL,
    },
    state::AppState,
};

/// Where an app finds its database's socket.
pub const SOCKET_DIR: &str = "/run/mysqld";
pub const SOCKET: &str = "/run/mysqld/mysqld.sock";
/// Connections one app may have open at once through its socket.
const MAX_CONNECTIONS: usize = 128;

/// The app has a database that was made: it gets the socket and the names.
pub fn in_use(project: &SandboxProject) -> bool {
    project.mysql && !project.mysql_password.is_empty()
}

/// The folder of an app's socket, mounted at [`SOCKET_DIR`].
pub fn socket_dir(data_dir: &Path, id: &str) -> PathBuf {
    containers::app_dir(data_dir, id).join("mysql")
}

/// The app's MySQL user: `web_` and the start of its id, which never
/// changes and fits MySQL's 32 characters.
pub fn user_name(id: &str) -> String {
    let hex: String = id
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(12)
        .collect::<String>()
        .to_ascii_lowercase();
    format!("web_{hex}")
}

/// The name a new database gets: `web_` and the app's address name.
pub fn database_name(slug: &str) -> String {
    let mut name: String = format!("web_{slug}")
        .chars()
        .map(|c| match c {
            'a'..='z' | '0'..='9' => c,
            'A'..='Z' => c.to_ascii_lowercase(),
            _ => '_',
        })
        .collect();
    name.truncate(64);
    name
}

/// A name RAST puts in SQL as it is: lower-case letters, digits and `_`.
fn plain_name(name: &str, longest: usize) -> bool {
    (1..=longest).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

fn plain_password(password: &str) -> bool {
    (16..=64).contains(&password.len()) && password.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn new_password() -> String {
    use ring::rand::SecureRandom;
    const LETTERS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    let mut bytes = [0u8; 32];
    let _ = ring::rand::SystemRandom::new().fill(&mut bytes);
    bytes
        .iter()
        .map(|b| LETTERS[usize::from(*b) % LETTERS.len()] as char)
        .collect()
}

/// What the app is given: Laravel's names, and `DATABASE_URL`. The app's own
/// Variables go before these.
pub fn env(database: &str, user: &str, password: &str) -> BTreeMap<String, String> {
    [
        ("DB_CONNECTION", "mysql".to_string()),
        ("DB_HOST", "localhost".to_string()),
        ("DB_PORT", "3306".to_string()),
        ("DB_SOCKET", SOCKET.to_string()),
        ("DB_DATABASE", database.to_string()),
        ("DB_USERNAME", user.to_string()),
        ("DB_PASSWORD", password.to_string()),
        (
            "DATABASE_URL",
            format!("mysql://{user}:{password}@localhost/{database}?socket={SOCKET}"),
        ),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value))
    .collect()
}

/// root's password, from the `[client]` file the owner's server wrote.
fn client_password(text: &str) -> Option<String> {
    let mut in_client = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_client = line == "[client]";
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if in_client && key.trim() == "password" {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(value);
            return Some(value.to_string());
        }
    }
    None
}

/// The owner's MySQL server, switched on and running; where its socket is,
/// and root's password.
async fn owners_server(state: &AppState, owner: i64) -> Result<(PathBuf, String), String> {
    if installed_version(state, &MYSQL).is_none() {
        return Err(
            "this app uses a MySQL database: install MySQL in App Center first".to_string(),
        );
    }
    let user = account(state, owner)
        .await
        .map_err(|e| e.to_string())?
        .ok_or("the app's owner can no longer sign in, so their MySQL cannot start")?;
    switch(state, &MYSQL, owner, true)
        .await
        .map_err(|e| e.to_string())?;
    crate::sandbox::ready_home(&state.db, &state.storage, &user)
        .await
        .map_err(|e| e.to_string())?;
    let mut started = state.mysql.start(state, &user).await;
    if started.as_ref().is_err_and(|e| e.code == "unavailable") {
        // The first start makes the data directory and can outlast one wait
        // on a slow disk; it goes on meanwhile.
        started = state.mysql.start(state, &user).await;
    }
    if let Err(refused) = started {
        return Err(if refused.code == "preparing" {
            "MySQL is still being set up on this server; deploy again in a few minutes".into()
        } else {
            format!("MySQL could not start: {}", refused.message)
        });
    }
    let home = state.storage.home_dir(&user.username.to_ascii_lowercase());
    let file = home.join(MYSQL_CLIENT_FILE);
    let text = tokio::fs::read_to_string(&file)
        .await
        .map_err(|_| "MySQL has not made its root password yet; deploy again in a minute")?;
    let password = client_password(&text)
        .filter(|password| !password.is_empty())
        .ok_or("MySQL's client.cnf has no password for root: put it back to deploy")?;
    Ok((home.join(MYSQL_SOCKET), password))
}

/// Root on the owner's server, waiting a little for one that just started.
/// Over TLS although it is a socket: without it sqlx asks for the server's
/// RSA key, which MySQL does not give on a socket, and the first sign-in
/// after root's password was set is refused. MySQL made the certificate
/// itself, so it is not checked; the socket in the owner's home folder is
/// what says whose server it is.
async fn connect(socket: &Path, password: &str) -> Result<MySqlConnection, String> {
    let options = MySqlConnectOptions::new()
        .socket(socket)
        .username("root")
        .password(password)
        .ssl_mode(MySqlSslMode::Required)
        .disable_statement_logging();
    let mut last = String::new();
    for _ in 0..30 {
        match options.connect().await {
            Ok(connection) => return Ok(connection),
            Err(error) => last = error.to_string(),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    Err(format!("cannot reach MySQL: {last}"))
}

/// Make the app's database and its user (again: each deploy sets the
/// password RAST keeps), and open its socket. The project as it is now.
pub async fn prepare(state: &AppState, project: &SandboxProject) -> Result<SandboxProject, String> {
    let mut project = project.clone();
    let (socket, root) = owners_server(state, project.owner_id).await?;
    if project.mysql_database.is_empty() {
        project.mysql_database = database_name(&project.slug);
    }
    let password = match project.mysql_password.as_str() {
        "" => new_password(),
        sealed => state
            .secrets
            .decrypt_string(sealed)
            .map_err(|_| "cannot read the database's password".to_string())?,
    };
    let (database, user) = (project.mysql_database.clone(), user_name(&project.id));
    if !plain_name(&database, 64) || !plain_name(&user, 32) || !plain_password(&password) {
        return Err("the database's name cannot be used".into());
    }
    let mut connection = connect(&socket, &root).await?;
    // Names and password are letters, digits and `_` only (checked above).
    let statements = [
        format!(
            "CREATE DATABASE IF NOT EXISTS `{database}` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"
        ),
        format!("CREATE USER IF NOT EXISTS '{user}'@'localhost' IDENTIFIED BY '{password}'"),
        format!("ALTER USER '{user}'@'localhost' IDENTIFIED BY '{password}'"),
        format!("GRANT ALL PRIVILEGES ON `{database}`.* TO '{user}'@'localhost'"),
    ];
    for statement in statements {
        sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
            .execute(&mut connection)
            .await
            .map_err(|e| format!("MySQL refused to make the database: {e}"))?;
    }
    let _ = connection.close().await;
    let sealed = state
        .secrets
        .encrypt_str(&password)
        .map_err(|_| "cannot keep the database's password".to_string())?;
    sqlx::query("UPDATE sandbox_projects SET mysql_database = ?, mysql_password = ? WHERE id = ?")
        .bind(&database)
        .bind(&sealed)
        .bind(&project.id)
        .execute(&state.db)
        .await
        .map_err(|e| e.to_string())?;
    project.mysql_password = sealed;
    open_socket(state, &project.id, socket)
        .map_err(|e| format!("cannot open the app's database socket: {e}"))?;
    Ok(project)
}

// ------------------------------------------------------------- the socket

type Sockets = Mutex<HashMap<String, tokio::task::AbortHandle>>;

fn sockets() -> &'static Sockets {
    static SOCKETS: OnceLock<Sockets> = OnceLock::new();
    SOCKETS.get_or_init(Default::default)
}

/// Answer on the app's own socket, passing each connection on to `target`
/// (the owner's server). Nothing happens when it answers already.
pub fn open_socket(state: &AppState, id: &str, target: PathBuf) -> std::io::Result<()> {
    let mut open = sockets().lock().unwrap_or_else(|e| e.into_inner());
    if open.get(id).is_some_and(|task| !task.is_finished()) {
        return Ok(());
    }
    let dir = socket_dir(&state.config.data_dir, id);
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o750)
            .create(&dir)?;
        let meta = std::fs::symlink_metadata(&dir)?;
        if !meta.file_type().is_dir() {
            return Err(std::io::Error::other("its folder is not a folder"));
        }
        let path = dir.join("mysqld.sock");
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let listener = UnixListener::bind(&path)?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o660))?;
        let task = tokio::spawn(pass_on(listener, target)).abort_handle();
        open.insert(id.to_string(), task);
    }
    Ok(())
}

async fn pass_on(listener: UnixListener, target: PathBuf) {
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    loop {
        let Ok((mut app, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            continue;
        };
        let target = target.clone();
        tokio::spawn(async move {
            let _slot = slot;
            // MySQL off, or starting again: the app sees the connection end.
            if let Ok(mut server) = UnixStream::connect(&target).await {
                let _ = tokio::io::copy_bidirectional(&mut app, &mut server).await;
            }
        });
    }
}

/// Stop answering on the app's socket (its database stays).
pub fn close_socket(state: &AppState, id: &str) {
    let task = sockets()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(id);
    if let Some(task) = task {
        task.abort();
    }
    let _ = std::fs::remove_file(socket_dir(&state.config.data_dir, id).join("mysqld.sock"));
}

/// After RAST starts: open the sockets of the apps that use a database.
pub fn spawn_sockets(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let rows: Vec<(String, String)> = sqlx::query_as(
            "SELECT p.id, u.username FROM sandbox_projects p JOIN users u ON u.id = p.owner_id
             WHERE p.mysql = 1 AND p.mysql_password != ''",
        )
        .fetch_all(&state.db)
        .await
        .unwrap_or_default();
        for (id, username) in rows {
            let home = state.storage.home_dir(&username.to_ascii_lowercase());
            if let Err(error) = open_socket(&state, &id, home.join(MYSQL_SOCKET)) {
                tracing::warn!(project = %id, %error, "cannot open a web app's database socket");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_plain_and_fit_mysql() {
        let user = user_name("3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f");
        assert_eq!(user, "web_3f2b8c1e9a44");
        assert!(plain_name(&user, 32));
        assert_eq!(database_name("my-shop"), "web_my_shop");
        assert!(plain_name(&database_name(&"a".repeat(80)), 64));
        assert!(!plain_name("web`; DROP", 64) && !plain_name("", 64));
        let password = new_password();
        assert!(plain_password(&password));
        // Too short, or with a quote in it.
        assert!(!plain_password(&password[..5]));
        assert!(!plain_password(&format!("{}'", &password[1..])));
    }

    #[test]
    fn the_app_gets_laravels_names_and_a_url() {
        let password = new_password();
        let env = env("web_shop", "web_abc", &password);
        assert_eq!(env["DB_SOCKET"], SOCKET);
        assert_eq!(env["DB_DATABASE"], "web_shop");
        assert_eq!(
            env["DATABASE_URL"],
            format!("mysql://web_abc:{password}@localhost/web_shop?socket=/run/mysqld/mysqld.sock")
        );
        for name in env.keys() {
            assert!(containers::valid_env_name(name), "{name}");
        }
    }

    #[tokio::test]
    async fn the_apps_socket_passes_each_connection_on() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let dir = tempfile::tempdir().unwrap();
        let (front, back) = (dir.path().join("app.sock"), dir.path().join("server.sock"));
        // No server yet: the app's connection simply ends.
        tokio::spawn(pass_on(UnixListener::bind(&front).unwrap(), back.clone()));
        let mut early = UnixStream::connect(&front).await.unwrap();
        let mut nothing = Vec::new();
        early.read_to_end(&mut nothing).await.unwrap();
        assert!(nothing.is_empty());
        let server = UnixListener::bind(&back).unwrap();
        tokio::spawn(async move {
            let (mut one, _) = server.accept().await.unwrap();
            let mut asked = [0u8; 5];
            one.read_exact(&mut asked).await.unwrap();
            one.write_all(&asked).await.unwrap();
        });
        let mut app = UnixStream::connect(&front).await.unwrap();
        app.write_all(b"hello").await.unwrap();
        let mut answer = [0u8; 5];
        app.read_exact(&mut answer).await.unwrap();
        assert_eq!(&answer, b"hello");
    }

    #[test]
    fn roots_password_is_read_from_the_client_section() {
        // Made up here, so no file holds a password-like value.
        let made = new_password();
        let key = "password";
        let text =
            format!("[mysqld]\n{key}=no\n[client]\nsocket=/x\nuser=root\n{key} = \"{made}\"\n");
        assert_eq!(client_password(&text), Some(made));
        assert_eq!(client_password(&format!("[mysql]\n{key}=x\n")), None);
    }
}
