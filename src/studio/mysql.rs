//! A MySQL database for a web app, on one of two servers ([`Place`]): its
//! owner's own (App Center's `mysql` package, [`crate::codeserver::MYSQL`]),
//! or the one this server runs for everybody ([`crate::server_mysql`]).
//!
//! RAST makes the database, or takes one that is there, and gives the app a
//! MySQL user that may use only it. The app gets neither server's socket,
//! nor anyone else's password: it finds a socket of its own at [`SOCKET`]
//! (`<data_dir>/webapps/<id>/mysql…/mysqld.sock`, its folder mounted
//! read-only), which passes each connection on.
//!
//! A deployment keeps the database it was made with, also when the app's
//! settings name another one since; the next deployment gets that one. Once
//! no deployment that runs has a database on the server's MySQL, the app's
//! user there is taken back ([`settle`]). Databases always stay: phpMyAdmin
//! drops them.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Duration,
};

use serde::Serialize;
use sqlx::{
    mysql::{MySqlConnectOptions, MySqlConnection, MySqlSslMode},
    ConnectOptions, Connection, Row, SqlitePool,
};

use super::{containers, SandboxProject};
use crate::{
    codeserver::{
        program::{MYSQL_CLIENT_FILE, MYSQL_SOCKET},
        workspaces::{account, installed_version, switch},
        MYSQL,
    },
    db::now_ms,
    error::{AppError, AppResult},
    server_mysql::{
        self, give_statements, new_password,
        relay::{text_in_home, Address, Relay, Target},
        shown_databases, Place, Who,
    },
    state::AppState,
};

/// Where an app finds its database's socket.
pub const SOCKET_DIR: &str = "/run/mysqld";
pub const SOCKET: &str = "/run/mysqld/mysqld.sock";
const SOCKET_FILE: &str = "mysqld.sock";

/// A database an app was given, with its MySQL user there.
#[derive(Debug, Clone)]
pub struct Database {
    pub id: i64,
    pub place: Place,
    pub name: String,
    pub user: String,
    /// The user's password, encrypted; empty once the user was taken back.
    password: String,
}

/// What people see of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Shown {
    pub server: Place,
    pub name: String,
    /// The app's MySQL user, once there is one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

impl From<&Database> for Shown {
    fn from(database: &Database) -> Self {
        Self {
            server: database.place,
            name: database.name.clone(),
            user: Some(database.user.clone()),
        }
    }
}

/// The folder of an app's socket to the server at `place`, mounted at
/// [`SOCKET_DIR`]. One for each: while the app moves from one to the other,
/// the deployment before goes on with its own.
pub fn socket_dir(data_dir: &Path, id: &str, place: Place) -> PathBuf {
    containers::app_dir(data_dir, id).join(match place {
        Place::Account => "mysql",
        Place::Server => "mysql-server",
    })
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

/// The app's MySQL user for one database: its address name, so people know
/// it in a list of users, and what makes it this app's and this database's
/// only. It fits MySQL's 32 characters.
fn user_name(project: &SandboxProject, place: Place, database: &str) -> String {
    let whose = format!("{} {} {database}", project.id, place.as_str());
    let mark = ring::digest::digest(&ring::digest::SHA256, whose.as_bytes());
    let mark: String = mark.as_ref()[..3]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut name = database_name(&project.slug);
    name.truncate(25);
    format!("{name}_{mark}")
}

/// What the app's next deployment has: where, and the database's name.
pub fn wanted(project: &SandboxProject) -> Option<(Place, String)> {
    project.mysql.then(|| {
        let name = match project.mysql_database.as_str() {
            "" => database_name(&project.slug),
            name => name.to_string(),
        };
        (project.mysql_server, name)
    })
}

/// What an app with this database is given: Laravel's names, and
/// `DATABASE_URL`. The app's own Variables go before these.
fn names(database: &str, user: &str, password: &str) -> BTreeMap<String, String> {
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

/// The variables an app gets for `database`; none once its user was taken
/// back.
pub fn given(state: &AppState, database: &Database) -> AppResult<BTreeMap<String, String>> {
    if database.password.is_empty() {
        return Ok(BTreeMap::new());
    }
    let password = state
        .secrets
        .decrypt_string(&database.password)
        .map_err(|_| AppError::internal("cannot read the database's password"))?;
    Ok(names(&database.name, &database.user, &password))
}

// ------------------------------------------------------------ what RAST keeps

fn read(row: &sqlx::sqlite::SqliteRow) -> Database {
    Database {
        id: row.get("id"),
        place: Place::read(row.get("server")),
        name: row.get("name"),
        user: row.get("user_name"),
        password: row.get("password"),
    }
}

pub async fn find(pool: &SqlitePool, id: Option<i64>) -> AppResult<Option<Database>> {
    let row = sqlx::query("SELECT * FROM web_app_databases WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    Ok(row.as_ref().map(read))
}

async fn of_project(pool: &SqlitePool, id: &str) -> AppResult<Vec<Database>> {
    let rows = sqlx::query("SELECT * FROM web_app_databases WHERE project_id = ? ORDER BY id")
        .bind(id)
        .fetch_all(pool)
        .await?;
    Ok(rows.iter().map(read).collect())
}

/// The app's database `name` at `place`, as RAST keeps it, made now if it is
/// new to the app.
async fn kept(
    state: &AppState,
    project: &SandboxProject,
    place: Place,
    name: &str,
) -> AppResult<Database> {
    sqlx::query(
        "INSERT INTO web_app_databases (project_id, server, name, user_name, created_at)
         VALUES (?, ?, ?, ?, ?) ON CONFLICT (project_id, server, name) DO NOTHING",
    )
    .bind(&project.id)
    .bind(place.as_str())
    .bind(name)
    .bind(user_name(project, place, name))
    .bind(now_ms())
    .execute(&state.db)
    .await?;
    let row = sqlx::query(
        "SELECT * FROM web_app_databases WHERE project_id = ? AND server = ? AND name = ?",
    )
    .bind(&project.id)
    .bind(place.as_str())
    .bind(name)
    .fetch_one(&state.db)
    .await?;
    Ok(read(&row))
}

// ---------------------------------------------------------- the owner's server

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

/// The owner's MySQL server, switched on and running: the home folder its
/// socket is in, and root's password.
async fn owners_server(state: &AppState, owner: i64) -> Result<(PathBuf, String), String> {
    if installed_version(state, &MYSQL).is_none() {
        return Err(
            "this app uses a MySQL database: install MySQL in App Center first".to_string(),
        );
    }
    let user = account(state, owner)
        .await
        .map_err(|e| e.public_message())?
        .ok_or("the app's owner can no longer sign in, so their MySQL cannot start")?;
    switch(state, &MYSQL, owner, true)
        .await
        .map_err(|e| e.public_message())?;
    crate::sandbox::ready_home(&state.db, &state.storage, &user)
        .await
        .map_err(|e| e.public_message())?;
    let started = loop {
        match state.mysql.start(state, &user).await {
            // The first start makes the data directory and can outlast one
            // wait on a slow disk. The worker says when it took too long.
            Err(refused) if refused.code == "starting" => {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            answer => break answer,
        }
    };
    if let Err(refused) = started {
        return Err(if refused.code == "preparing" {
            "MySQL is still being set up on this server; deploy again in a few minutes".into()
        } else {
            format!("MySQL could not start: {}", refused.message)
        });
    }
    let home = state.storage.home_dir(&user.username.to_ascii_lowercase());
    let text = text_in_home(&home, MYSQL_CLIENT_FILE)
        .map_err(|_| "MySQL has not made its root password yet; deploy again in a minute")?;
    let password = client_password(&text)
        .filter(|password| !password.is_empty())
        .ok_or("MySQL's client.cnf has no password for root: put it back to deploy")?;
    Ok((home, password))
}

/// Sign in on a socket, asking again for `tries` seconds: the server may have
/// just started. Over TLS where the server has it, although it is a socket:
/// without it sqlx asks for the server's RSA key, which MySQL does not give
/// on a socket, and the first sign-in after a password was set is refused.
/// MySQL made the certificate itself, so it is not checked; the socket is
/// what says whose server it is.
async fn connect(
    socket: impl Fn() -> std::io::Result<Address>,
    user: &str,
    password: &str,
    database: Option<&str>,
    tries: u32,
) -> Result<MySqlConnection, String> {
    let mut options = MySqlConnectOptions::new()
        .username(user)
        .password(password)
        .ssl_mode(MySqlSslMode::Preferred)
        .disable_statement_logging();
    if let Some(database) = database {
        options = options.database(database);
    }
    let mut last = String::new();
    for left in (0..tries.max(1)).rev() {
        // Looked up each time: a server that starts makes its socket anew.
        match socket() {
            Ok(at) => {
                let signed_in = options.clone().socket(at.path());
                match tokio::time::timeout(Duration::from_secs(10), signed_in.connect()).await {
                    Ok(Ok(connection)) => return Ok(connection),
                    Ok(Err(error)) => last = error.to_string(),
                    Err(_) => last = "it does not answer".into(),
                }
            }
            Err(error) => last = error.to_string(),
        }
        if left > 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }
    Err(last)
}

/// The databases on the owner's own server, when it runs. It is not started
/// for this.
pub async fn owners_databases(state: &AppState, username: &str) -> Result<Vec<String>, String> {
    let home = state.storage.home_dir(&username.to_ascii_lowercase());
    let text = text_in_home(&home, MYSQL_CLIENT_FILE).unwrap_or_default();
    let Some(password) = client_password(&text).filter(|password| !password.is_empty()) else {
        return Ok(Vec::new());
    };
    let socket = || Address::in_home(&home, MYSQL_SOCKET);
    let mut connection = connect(socket, "root", &password, None, 1).await?;
    let rows: Vec<(String,)> = sqlx::query_as(
        "SELECT CAST(schema_name AS CHAR) FROM information_schema.schemata ORDER BY 1",
    )
    .fetch_all(&mut connection)
    .await
    .map_err(|e| e.to_string())?;
    let _ = connection.close().await;
    let listed: Vec<String> = rows.into_iter().map(|(name,)| name).collect();
    Ok(shown_databases(&listed.join("\n")))
}

/// Make `name` at `place` ready for the app: the database, and the app's user
/// with the password RAST keeps (set again each time, so it holds whatever
/// happened to it). Opens the app's socket, and signs in there as the app
/// will, so a deployment stops here when that fails.
pub async fn prepare(
    state: &AppState,
    project: &SandboxProject,
    place: Place,
    name: &str,
) -> Result<Database, String> {
    if !server_mysql::usable_database(name) {
        return Err(format!("{name:?} cannot be an app's database"));
    }
    let mut database = kept(state, project, place, name)
        .await
        .map_err(|e| e.to_string())?;
    let password = match database.password.as_str() {
        "" => new_password(),
        sealed => state
            .secrets
            .decrypt_string(sealed)
            .map_err(|_| "cannot read the database's password".to_string())?,
    };
    let target = match place {
        Place::Account => {
            let (home, root) = owners_server(state, project.owner_id).await?;
            let socket = || Address::in_home(&home, MYSQL_SOCKET);
            let mut connection = connect(socket, "root", &root, None, 30)
                .await
                .map_err(|e| format!("cannot reach MySQL: {e}"))?;
            for statement in give_statements(name, &database.user, &password)? {
                sqlx::raw_sql(sqlx::AssertSqlSafe(statement))
                    .execute(&mut connection)
                    .await
                    .map_err(|e| format!("MySQL refused to make the database: {e}"))?;
            }
            let _ = connection.close().await;
            Target::Account(home)
        }
        Place::Server => {
            let owner = Who::of(state, project.owner_id).await;
            server_mysql::give(&owner, name, &database.user, &password).await?;
            Target::Server
        }
    };
    database.password = state
        .secrets
        .encrypt_str(&password)
        .map_err(|_| "cannot keep the database's password".to_string())?;
    sqlx::query("UPDATE web_app_databases SET password = ? WHERE id = ?")
        .bind(&database.password)
        .bind(database.id)
        .execute(&state.db)
        .await
        .map_err(|e| e.to_string())?;
    open_socket(state, &project.id, place, target)
        .map_err(|e| format!("cannot open the app's database socket: {e}"))?;
    let socket = socket_dir(&state.config.data_dir, &project.id, place).join(SOCKET_FILE);
    let socket = || Address::of(&socket);
    match connect(socket, &database.user, &password, Some(name), 3).await {
        Ok(connection) => {
            let _ = connection.close().await;
        }
        Err(error) => {
            return Err(format!(
                "the app's user {} cannot sign in to the database {name}: {error}",
                database.user
            ))
        }
    }
    Ok(database)
}

/// The database a kept deployment was made with, ready again: the app's user
/// may have been taken back since, or the owner's server be off.
pub async fn ready_again(
    state: &AppState,
    project: &SandboxProject,
    id: Option<i64>,
) -> Result<Option<Database>, String> {
    let Some(database) = find(&state.db, id).await.map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    match prepare(state, project, database.place, &database.name).await {
        Ok(ready) => Ok(Some(ready)),
        // The app was given it before and may still get in: its own check
        // decides.
        Err(error) if !database.password.is_empty() => {
            tracing::warn!(project = %project.id, %error, "could not look after a web app's database");
            if let Some(target) = target_of(state, project.owner_id, database.place).await {
                let _ = open_socket(state, &project.id, database.place, target);
            }
            Ok(Some(database))
        }
        Err(error) => Err(error),
    }
}

async fn target_of(state: &AppState, owner: i64, place: Place) -> Option<Target> {
    match place {
        Place::Server => Some(Target::Server),
        Place::Account => {
            let record = crate::users::find_by_id(&state.db, owner).await.ok()??;
            Some(Target::Account(
                state
                    .storage
                    .home_dir(&record.username.to_ascii_lowercase()),
            ))
        }
    }
}

// -------------------------------------------------------- what is not needed

/// After the app's deployments changed: a database that none of those that
/// run has, and the settings do not name, is left.
pub async fn settle(state: &AppState, id: &str) {
    let Ok(Some(project)) = super::get_project(&state.db, id).await else {
        return;
    };
    let used: Result<Vec<i64>, _> = sqlx::query_scalar(
        "SELECT DISTINCT r.database_id FROM web_app_releases r
         JOIN sandbox_projects p ON p.id = r.project_id
         WHERE r.project_id = ? AND r.database_id IS NOT NULL
           AND (r.number = p.live_release OR (r.state = 'staged' AND r.files = 1))",
    )
    .bind(id)
    .fetch_all(&state.db)
    .await;
    let Ok(used) = used else { return };
    let used: HashSet<i64> = used.into_iter().collect();
    let next = wanted(&project);
    let stays = |one: &Database| {
        used.contains(&one.id)
            || next
                .as_ref()
                .is_some_and(|(place, name)| one.place == *place && one.name == *name)
    };
    leave(state, &project, stays).await;
}

/// The app has no way to any database any more: it is deleted, or its owner
/// may not run apps now.
pub async fn leave_all(state: &AppState, project: &SandboxProject) {
    leave(state, project, |_| false).await;
}

/// Close the app's way to every database but those that stay: its socket,
/// and its user on the server's MySQL. (On the owner's own server the user
/// stays, for what else the owner runs; the socket was the app's only way.)
async fn leave(state: &AppState, project: &SandboxProject, stays: impl Fn(&Database) -> bool) {
    let Ok(all) = of_project(&state.db, &project.id).await else {
        return;
    };
    for place in [Place::Account, Place::Server] {
        if !all.iter().any(|one| one.place == place && stays(one)) {
            close_socket(state, &project.id, place);
        }
    }
    let given = |one: &&Database| one.place == Place::Server && !one.password.is_empty();
    let left: Vec<&Database> = all.iter().filter(given).filter(|one| !stays(one)).collect();
    if left.is_empty() {
        return;
    }
    let owner = Who::of(state, project.owner_id).await;
    for one in left {
        if let Err(error) = server_mysql::retire(&owner, &one.user).await {
            tracing::warn!(project = %project.id, user = %one.user, %error, "cannot take a web app's MySQL user back");
            continue;
        }
        let _ = sqlx::query("UPDATE web_app_databases SET password = '' WHERE id = ?")
            .bind(one.id)
            .execute(&state.db)
            .await;
    }
}

// ------------------------------------------------------------- the sockets

type Sockets = Mutex<HashMap<(String, Place), Relay>>;

fn sockets() -> &'static Sockets {
    static SOCKETS: OnceLock<Sockets> = OnceLock::new();
    SOCKETS.get_or_init(Default::default)
}

/// Answer on the app's own socket for `place`. Nothing happens when it
/// answers already.
fn open_socket(state: &AppState, id: &str, place: Place, target: Target) -> std::io::Result<()> {
    let mut open = sockets().lock().unwrap_or_else(|e| e.into_inner());
    let key = (id.to_string(), place);
    if open.get(&key).is_some_and(Relay::is_open) {
        return Ok(());
    }
    open.remove(&key);
    let path = socket_dir(&state.config.data_dir, id, place).join(SOCKET_FILE);
    open.insert(key, Relay::open(&path, 0o750, 0o660, target)?);
    Ok(())
}

/// Stop answering there, for the connections that are open too.
fn close_socket(state: &AppState, id: &str, place: Place) {
    sockets()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(id.to_string(), place));
    // What an earlier run of RAST left.
    let _ = std::fs::remove_file(socket_dir(&state.config.data_dir, id, place).join(SOCKET_FILE));
}

/// The sockets the deployments that run have: app, where (`server`), owner.
async fn running_sockets(pool: &sqlx::SqlitePool) -> Vec<(String, String, i64)> {
    sqlx::query_as(
        "SELECT DISTINCT d.project_id, d.server, p.owner_id FROM web_app_databases d
         JOIN sandbox_projects p ON p.id = d.project_id
         JOIN web_app_releases r ON r.database_id = d.id
         WHERE d.password != ''
           AND (r.number = p.live_release OR (r.state = 'staged' AND r.files = 1))",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default()
}

/// `rast domains`: while RAST's server is down, the deployments' database
/// sockets answer here, so the apps keep their databases. When the server
/// starts again it opens its own in their place ([`spawn_sockets`]), and
/// these let go of them.
pub async fn stand_in(pool: sqlx::SqlitePool, config: std::sync::Arc<crate::config::Config>) {
    let mut mine: HashMap<std::path::PathBuf, Relay> = HashMap::new();
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        // Those the server opened again are the server's.
        mine.retain(|_, relay| relay.is_at_its_path() && relay.is_open());
        let server = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            tokio::net::TcpStream::connect(config.bind),
        );
        if matches!(server.await, Ok(Ok(_))) {
            continue;
        }
        for (id, server, owner) in running_sockets(&pool).await {
            let place = Place::read(&server);
            let path = socket_dir(&config.data_dir, &id, place).join(SOCKET_FILE);
            if mine.contains_key(&path) {
                continue;
            }
            // Still answered: the server's, while it stops.
            if tokio::net::UnixStream::connect(&path).await.is_ok() {
                continue;
            }
            let target = match place {
                Place::Server => Target::Server,
                Place::Account => {
                    let Ok(Some(record)) = crate::users::find_by_id(&pool, owner).await else {
                        continue;
                    };
                    let homes = std::fs::canonicalize(config.homes_dir())
                        .unwrap_or_else(|_| config.homes_dir());
                    Target::Account(homes.join(record.username.to_ascii_lowercase()))
                }
            };
            match Relay::open(&path, 0o750, 0o660, target) {
                Ok(relay) => {
                    tracing::info!(project = %id, "a web app's database socket answers here while RAST is stopped");
                    mine.insert(path, relay);
                }
                Err(error) => {
                    tracing::warn!(project = %id, %error, "cannot open a web app's database socket");
                }
            }
        }
    }
}

/// After RAST starts: open the sockets of the deployments that run.
pub fn spawn_sockets(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let rows = running_sockets(&state.db).await;
        for (id, server, owner) in rows {
            let place = Place::read(&server);
            let Some(target) = target_of(&state, owner, place).await else {
                continue;
            };
            if let Err(error) = open_socket(&state, &id, place, target) {
                tracing::warn!(project = %id, %error, "cannot open a web app's database socket");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server_mysql::{plain_name, usable_database};

    fn project(id: &str, slug: &str) -> SandboxProject {
        SandboxProject {
            id: id.into(),
            slug: slug.into(),
            mysql: true,
            ..SandboxProject::default()
        }
    }

    #[test]
    fn names_are_plain_and_fit_mysql() {
        assert_eq!(database_name("my-shop"), "web_my_shop");
        assert!(usable_database(&database_name(&"a".repeat(80))));

        let app = project("3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f", "my-shop");
        let user = user_name(&app, Place::Server, "orders");
        assert!(
            user.starts_with("web_my_shop_") && user.len() == 18,
            "{user}"
        );
        assert_eq!(user, user_name(&app, Place::Server, "orders"));
        // Another database, server or app: another user, so a password or a
        // grant never holds for two.
        let other = project("9f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f", "my-shop");
        for same in [
            user_name(&app, Place::Server, "web_my_shop"),
            user_name(&app, Place::Account, "orders"),
            user_name(&other, Place::Server, "orders"),
        ] {
            assert_ne!(user, same);
        }
        let long = project(&app.id, &"long-name-".repeat(5)[..48]);
        assert!(plain_name(&user_name(&long, Place::Server, "x"), 32));
    }

    /// On a slow disk the first start of the owner's server outlasts one
    /// wait: the worker says it goes on, and the deployment waits for it.
    #[tokio::test]
    async fn a_deployment_waits_for_the_owners_first_start() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let dir = tempfile::tempdir().unwrap();
        let file = crate::config::FileConfig {
            data_dir: Some(dir.path().join("data")),
            storage_dir: Some(dir.path().join("storage")),
            packages_check_interval_minutes: Some(0),
            worker_socket: Some(dir.path().join("run/worker.sock")),
            ..Default::default()
        };
        let cfg = crate::config::Config::from_parts(None, file, |_| None).unwrap();
        let state = AppState::new(cfg).await.unwrap();
        let password = format!("Pw-{}-A1!", uuid::Uuid::new_v4().simple());
        let role = crate::auth::Role::User;
        let owner = crate::users::create(
            &state.db,
            &state.config,
            "alice",
            &password,
            role,
            None,
            None,
        )
        .await
        .unwrap();
        let home = state.storage.home_dir("alice");
        let client = home.join(MYSQL_CLIENT_FILE);
        std::fs::create_dir_all(client.parent().unwrap()).unwrap();
        std::fs::write(&client, "[client]\nuser=root\npassword=made-here\n").unwrap();
        let spec = serde_json::from_value(serde_json::json!({
            "id": MYSQL.app_id, "window": {"entry": "ui/app.js", "sdk": 1}
        }))
        .unwrap();
        let app = crate::apphost::App::for_tests_in_package(
            MYSQL.app_id,
            MYSQL.package_id,
            spec,
            dir.path().join("mysql"),
        );
        state.apps.insert_for_tests(app);

        let socket = MYSQL.control_socket(&state.config.worker_socket);
        std::fs::create_dir_all(socket.parent().unwrap()).unwrap();
        let worker = tokio::net::UnixListener::bind(&socket).unwrap();
        tokio::spawn(async move {
            for answer in [
                r#"{"ok":false,"code":"starting","message":"MySQL is still starting."}"#,
                r#"{"ok":true,"state":"running"}"#,
                r#"{"ok":false,"code":"unavailable","message":"the disk is full"}"#,
            ] {
                let (asked, _) = worker.accept().await.unwrap();
                let mut asked = BufReader::new(asked);
                asked.read_line(&mut String::new()).await.unwrap();
                let line = format!("{answer}\n");
                asked.write_all(line.as_bytes()).await.unwrap();
            }
        });
        let started = owners_server(&state, owner.id).await.unwrap();
        assert_eq!(started, (home, "made-here".to_string()));
        let error = owners_server(&state, owner.id).await.unwrap_err();
        assert_eq!(error, "MySQL could not start: the disk is full");
    }

    #[test]
    fn the_next_deployments_database_follows_the_settings() {
        let mut app = project("3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f", "my-shop");
        assert_eq!(
            wanted(&app),
            Some((Place::Account, "web_my_shop".to_string()))
        );
        app.mysql_server = Place::Server;
        app.mysql_database = "orders".into();
        assert_eq!(wanted(&app), Some((Place::Server, "orders".to_string())));
        app.mysql = false;
        assert_eq!(wanted(&app), None);
    }

    #[test]
    fn each_server_has_a_socket_folder_of_its_own() {
        let data = Path::new("/d");
        let id = "3f2b8c1e-9a44-4c55-8f0e-0a1b2c3d4e5f";
        assert_eq!(
            socket_dir(data, id, Place::Account),
            Path::new("/d/webapps").join(id).join("mysql")
        );
        assert_ne!(
            socket_dir(data, id, Place::Account),
            socket_dir(data, id, Place::Server)
        );
    }

    #[test]
    fn the_app_gets_laravels_names_and_a_url() {
        let password = new_password();
        let env = names("web_shop", "web_abc", &password);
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
