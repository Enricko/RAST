//! The MySQL or MariaDB this server runs by itself (`mysql-server` from apt,
//! for one), for what runs in RAST: the databases of web apps
//! ([`crate::studio::mysql`]) and administrators' phpMyAdmin ([`phpmyadmin`]).
//!
//! RAST has no password of it. What needs its administrator goes through the
//! root helper ([`crate::terminal`]): one script (`root.sh`) signs in the way
//! root does and runs SQL that is made here, out of checked names only. An
//! app, and each administrator's phpMyAdmin, gets a MySQL account of its own
//! with a password RAST made; nobody else's account is touched.
//!
//! What runs in a container reaches the server through a socket of RAST's own
//! that passes each connection on ([`relay`]).

pub mod phpmyadmin;
pub mod relay;

use std::{collections::BTreeMap, io, path::PathBuf};

use serde::{Deserialize, Serialize};
use tokio::net::UnixStream;

use crate::{
    auth::AuthUser,
    state::AppState,
    terminal::{TerminalClient, TerminalError},
};

/// Where MySQL's and MariaDB's packages listen.
pub const SOCKETS: &[&str] = &["/run/mysqld/mysqld.sock", "/var/lib/mysql/mysql.sock"];
/// Names another socket, for a server that was installed by hand (and for
/// RAST's own tests).
const SOCKET_VARIABLE: &str = "RAST_SERVER_MYSQL_SOCKET";

const SCRIPT: &str = include_str!("root.sh");
const SQL_VARIABLE: &str = "RAST_SQL";
const SOCKET_FOR_SCRIPT: &str = "RAST_SOCKET";
/// `root.sh`'s own exit codes.
const NO_SQL: i32 = 64;
const NO_SIGN_IN: i32 = 65;
const NO_CLIENT: i32 = 66;
/// A slow disk makes a database in seconds.
const TIMEOUT_SECS: u32 = 60;

/// What MySQL keeps for itself.
const ITS_OWN: &[&str] = &["information_schema", "mysql", "performance_schema", "sys"];

/// Whose MySQL server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Place {
    /// The account's own: App Center's MySQL app ([`crate::codeserver::MYSQL`]).
    #[default]
    Account,
    /// The one this server runs for everybody.
    Server,
}

impl Place {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Server => "server",
        }
    }

    /// As the database keeps it.
    pub fn read(text: &str) -> Self {
        match text {
            "server" => Self::Server,
            _ => Self::Account,
        }
    }
}

/// For whom the root helper runs something; its log says so.
#[derive(Debug, Clone)]
pub struct Who {
    id: i64,
    name: String,
}

impl From<&AuthUser> for Who {
    fn from(user: &AuthUser) -> Self {
        Self {
            id: user.id,
            name: user.username.to_ascii_lowercase(),
        }
    }
}

impl Who {
    /// An account by its id, also one that was turned off.
    pub async fn of(state: &AppState, id: i64) -> Self {
        let name = crate::users::find_by_id(&state.db, id).await.ok().flatten();
        Self {
            id,
            name: name.map_or("rast".into(), |record| record.username.to_ascii_lowercase()),
        }
    }
}

fn given_socket() -> Option<PathBuf> {
    std::env::var_os(SOCKET_VARIABLE)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

/// The socket it listens on now; `None` when this server runs none.
pub fn socket() -> Option<PathBuf> {
    match given_socket() {
        Some(path) => path.exists().then_some(path),
        None => crate::packages::host_service::listening_socket("mysql").map(PathBuf::from),
    }
}

/// A connection to it.
async fn connect() -> io::Result<UnixStream> {
    let paths = match given_socket() {
        Some(path) => vec![path],
        None => SOCKETS.iter().map(PathBuf::from).collect(),
    };
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for path in paths {
        match UnixStream::connect(&path).await {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(last)
}

// ---------------------------------------------------------------- names

/// A MySQL account's name as RAST makes it: lower-case letters, digits, `_`.
pub fn plain_name(name: &str, longest: usize) -> bool {
    (1..=longest).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// A password as RAST makes them: it needs no quoting in SQL or an address.
pub fn plain_password(password: &str) -> bool {
    (16..=64).contains(&password.len())
        && password
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// A database a web app can be given: not MySQL's own, and a name that is
/// plain enough to go into SQL and an address as it is.
pub fn usable_database(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'$'))
        && !ITS_OWN.iter().any(|own| name.eq_ignore_ascii_case(own))
}

/// A new password: 32 random letters and digits in four groups. It has every
/// kind of character MySQL's password check can ask for.
pub fn new_password() -> String {
    use ring::rand::SecureRandom;
    const LETTERS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    loop {
        let mut bytes = [0u8; 32];
        if ring::rand::SystemRandom::new().fill(&mut bytes).is_err() {
            // The kernel's random numbers do not fail; never go on without.
            continue;
        }
        let letters: Vec<u8> = bytes
            .iter()
            .map(|b| LETTERS[usize::from(*b) % LETTERS.len()])
            .collect();
        let has = |kind: fn(&u8) -> bool| letters.iter().any(kind);
        if has(u8::is_ascii_uppercase) && has(u8::is_ascii_lowercase) && has(u8::is_ascii_digit) {
            return letters
                .chunks(8)
                .map(|group| String::from_utf8_lossy(group).into_owned())
                .collect::<Vec<_>>()
                .join("-");
        }
    }
}

// ------------------------------------------------------------------- SQL

/// Make `database` where there is none, and an account that may use all of
/// it and nothing else. Also right for a server of an account's own.
pub fn give_statements(
    database: &str,
    account: &str,
    password: &str,
) -> Result<Vec<String>, String> {
    if !usable_database(database) || !plain_name(account, 32) || !plain_password(password) {
        return Err("the database's name cannot be used".into());
    }
    // In a grant `_` stands for any letter: `web_shop` would also be `web1shop`.
    let only = database.replace('_', "\\_");
    Ok(vec![
        format!("CREATE DATABASE IF NOT EXISTS `{database}` CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_ci"),
        format!("CREATE USER IF NOT EXISTS '{account}'@'localhost' IDENTIFIED BY '{password}'"),
        format!("ALTER USER '{account}'@'localhost' IDENTIFIED BY '{password}' ACCOUNT UNLOCK"),
        format!("GRANT ALL PRIVILEGES ON `{only}`.* TO '{account}'@'localhost'"),
    ])
}

/// End an account: locked at once, and dropped unless a view, trigger,
/// routine or event in a database runs in its name (those would stop
/// working for everyone).
fn retire_statements(account: &str) -> Result<Vec<String>, String> {
    if !plain_name(account, 32) {
        return Err("not an account of RAST's".into());
    }
    let count = |table: &str| {
        format!("(SELECT COUNT(*) FROM information_schema.{table} WHERE definer = '{account}@localhost')")
    };
    let owned = ["views", "triggers", "routines", "events"]
        .map(count)
        .join(" + ");
    Ok(vec![
        format!("ALTER USER IF EXISTS '{account}'@'localhost' ACCOUNT LOCK"),
        format!("SET @rast_owned = {owned}"),
        format!("SET @rast_then = IF(@rast_owned = 0, 'DROP USER IF EXISTS ''{account}''@''localhost''', 'DO 0')"),
        "PREPARE rast_retire FROM @rast_then".into(),
        "EXECUTE rast_retire".into(),
        "DEALLOCATE PREPARE rast_retire".into(),
    ])
}

/// An account that may do everything, as root does: phpMyAdmin's.
fn admin_statements(account: &str, password: &str) -> Result<Vec<String>, String> {
    if !plain_name(account, 32) || !plain_password(password) {
        return Err("not an account of RAST's".into());
    }
    Ok(vec![
        format!("CREATE USER IF NOT EXISTS '{account}'@'localhost' IDENTIFIED BY '{password}'"),
        format!("ALTER USER '{account}'@'localhost' IDENTIFIED BY '{password}' ACCOUNT UNLOCK"),
        format!("GRANT ALL PRIVILEGES ON *.* TO '{account}'@'localhost' WITH GRANT OPTION"),
    ])
}

fn lock_statements(account: &str) -> Result<Vec<String>, String> {
    if !plain_name(account, 32) {
        return Err("not an account of RAST's".into());
    }
    Ok(vec![format!(
        "ALTER USER IF EXISTS '{account}'@'localhost' ACCOUNT LOCK"
    )])
}

// ------------------------------------------------------ as its administrator

/// Give a web app's `account` the database, made when it is not there.
pub async fn give(who: &Who, database: &str, account: &str, password: &str) -> Result<(), String> {
    let statements = give_statements(database, account, password)?;
    run(who, &statements, password).await.map(|_| ())
}

/// Take a web app's account back. Its database stays.
pub async fn retire(who: &Who, account: &str) -> Result<(), String> {
    run(who, &retire_statements(account)?, "").await.map(|_| ())
}

/// Provision a dedicated loopback administrator account (`rast_db_studio@127.0.0.1`)
/// for RAST DB Studio with a freshly generated password.
pub async fn provision_db_studio(who: &Who, password: &str) -> Result<(), String> {
    const ACCOUNT: &str = "rast_db_studio";
    if !plain_password(password) {
        return Err("invalid generated password".into());
    }
    let statements = vec![
        format!("CREATE USER IF NOT EXISTS '{ACCOUNT}'@'127.0.0.1' IDENTIFIED BY '{password}'"),
        format!("ALTER USER '{ACCOUNT}'@'127.0.0.1' IDENTIFIED BY '{password}' ACCOUNT UNLOCK"),
        format!("GRANT ALL PRIVILEGES ON *.* TO '{ACCOUNT}'@'127.0.0.1' WITH GRANT OPTION"),
        "FLUSH PRIVILEGES".to_string(),
    ];
    run(who, &statements, password).await.map(|_| ())
}

/// Provision a dedicated loopback superuser role (`rast_db_studio`) on this server's
/// PostgreSQL instance with a freshly generated password.
pub async fn provision_postgres_db_studio(who: &Who, password: &str) -> Result<(), String> {
    if !plain_password(password) {
        return Err("invalid generated password".into());
    }
    let script = r#"set -e
command -v psql >/dev/null 2>&1 || exit 66
[ -n "${RAST_PG_PASS:-}" ] || exit 64
# The distribution's socket folder: an official psql on PATH looks in /tmp.
socket_dir=
[ -d /var/run/postgresql ] && socket_dir="-h /var/run/postgresql"
runuser -u postgres -- psql $socket_dir -v ON_ERROR_STOP=1 -d postgres <<SQL
SELECT set_config('rast.pass', '${RAST_PG_PASS}', false);
DO \$\$
BEGIN
  IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = 'rast_db_studio') THEN
    EXECUTE format('CREATE ROLE rast_db_studio WITH LOGIN SUPERUSER PASSWORD %L', current_setting('rast.pass'));
  ELSE
    EXECUTE format('ALTER ROLE rast_db_studio WITH LOGIN SUPERUSER PASSWORD %L', current_setting('rast.pass'));
  END IF;
END \$\$;
SQL
"#;
    let env = BTreeMap::from([("RAST_PG_PASS".to_string(), password.to_string())]);
    let ran = TerminalClient::default()
        .run_with(who.id, &who.name, script, TIMEOUT_SECS, None, &env)
        .await
        .map_err(|error| match error {
            TerminalError::Off => "RAST sets up local PostgreSQL access through its root helper: turn Terminal on first".to_string(),
            other => format!("RAST's root helper could not be asked: {other}"),
        })?;
    if ran.timed_out {
        return Err("PostgreSQL took too long to answer; try again".into());
    }
    match ran.exit_code {
        Some(0) => Ok(()),
        Some(NO_CLIENT) => Err("psql is not installed on this server".into()),
        _ => Err(format!(
            "the server's PostgreSQL refused: {}",
            refusal(&ran.stderr, password)
        )),
    }
}

/// The databases it has, without MySQL's own.
pub async fn databases(who: &Who) -> Result<Vec<String>, String> {
    let list = ["SELECT schema_name FROM information_schema.schemata ORDER BY 1".to_string()];
    Ok(shown_databases(&run(who, &list, "").await?))
}

/// The usable names in a list of databases, one on each line.
pub fn shown_databases(rows: &str) -> Vec<String> {
    rows.lines()
        .map(str::trim)
        .filter(|name| usable_database(name))
        .map(str::to_string)
        .collect()
}

/// Run `statements` as the server's root, for `who`. `secret` never shows
/// in what went wrong.
async fn run(who: &Who, statements: &[String], secret: &str) -> Result<String, String> {
    let socket = socket()
        .ok_or("this server runs no MySQL of its own now: start it, or install it in App Center")?;
    let env = BTreeMap::from([
        (SQL_VARIABLE.to_string(), statements.join(";\n") + ";"),
        (SOCKET_FOR_SCRIPT.to_string(), socket.display().to_string()),
    ]);
    let ran = TerminalClient::default()
        .run_with(
            who.id,
            &who.name,
            SCRIPT,
            TIMEOUT_SECS,
            None,
            &env,
        )
        .await
        .map_err(|error| match error {
            TerminalError::Off => "RAST sets up the server's MySQL through its root helper: turn Terminal on first (sudo rast terminal enable)".to_string(),
            other => format!("RAST's root helper could not be asked: {other}"),
        })?;
    if ran.timed_out {
        return Err("the server's MySQL took too long to answer; try again".into());
    }
    match ran.exit_code {
        Some(0) => Ok(ran.stdout),
        Some(NO_SQL) => Err("RAST's root helper is older than RAST: restart it (sudo systemctl restart rast-terminal), then try again".into()),
        Some(NO_SIGN_IN) => Err("root cannot sign in to the server's MySQL by itself: put its password in /root/.my.cnf, then try again".into()),
        Some(NO_CLIENT) => Err("this server has no mysql program: install mysql-client, then try again".into()),
        _ => Err(format!(
            "the server's MySQL refused: {}",
            refusal(&ran.stderr, secret)
        )),
    }
}

/// The last thing the client said, without the password that was in the SQL.
fn refusal(stderr: &str, secret: &str) -> String {
    let said = stderr
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("it gave no reason");
    let said: String = said.chars().filter(|c| !c.is_control()).take(300).collect();
    if secret.is_empty() {
        said
    } else {
        said.replace(secret, "…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_go_into_sql_are_plain() {
        assert!(plain_name("web_shop_0a1b2c", 32) && plain_name("rast_admin_7", 32));
        for bad in ["", "Web", "a b", "a'b", "a`b", "a-b", &"a".repeat(33)] {
            assert!(!plain_name(bad, 32), "{bad}");
        }
        for good in ["orders", "old_shop_test", "Shop-2", "a$b", &"a".repeat(64)] {
            assert!(usable_database(good), "{good}");
        }
        for bad in [
            "",
            "mysql",
            "MySQL",
            "sys",
            "information_schema",
            "performance_schema",
            "a b",
            "a`b",
            "a\\b",
            "a%",
            "a.b",
            "ä",
            &"a".repeat(65),
        ] {
            assert!(!usable_database(bad), "{bad}");
        }
    }

    #[test]
    fn a_password_satisfies_mysqls_own_check() {
        for _ in 0..200 {
            let made = new_password();
            assert!(plain_password(&made) && made.len() == 35, "{made}");
            assert!(made.bytes().any(|b| b.is_ascii_uppercase()));
            assert!(made.bytes().any(|b| b.is_ascii_lowercase()));
            assert!(made.bytes().any(|b| b.is_ascii_digit()));
            assert!(made.contains('-'));
        }
        assert!(!plain_password("short") && !plain_password(&format!("{}'", "a".repeat(20))));
    }

    #[test]
    fn an_app_gets_one_database_and_nothing_else() {
        let password = new_password();
        let sql = give_statements("my_shop", "web_shop_0a1b2c", &password).unwrap();
        assert_eq!(sql.len(), 4);
        assert!(sql[0].starts_with("CREATE DATABASE IF NOT EXISTS `my_shop` "));
        // Its password holds again, and an account taken back works again.
        assert!(sql[2].ends_with("ACCOUNT UNLOCK"));
        // `_` is this letter only, not any.
        assert_eq!(
            sql[3],
            "GRANT ALL PRIVILEGES ON `my\\_shop`.* TO 'web_shop_0a1b2c'@'localhost'"
        );
        assert!(!sql.iter().any(|s| s.contains("*.*") || s.contains(';')));
        for (database, account, password) in [
            ("mysql", "web_a", password.as_str()),
            ("a`; DROP DATABASE b; -- ", "web_a", &password),
            ("shop", "web'a", &password),
            ("shop", "web_a", "it's"),
        ] {
            assert!(give_statements(database, account, password).is_err());
        }
    }

    #[test]
    fn an_account_is_locked_before_it_is_dropped() {
        let sql = retire_statements("web_shop_0a1b2c").unwrap();
        assert_eq!(
            sql[0],
            "ALTER USER IF EXISTS 'web_shop_0a1b2c'@'localhost' ACCOUNT LOCK"
        );
        // What runs in its name keeps it.
        for table in ["views", "triggers", "routines", "events"] {
            assert!(sql[1].contains(&format!("information_schema.{table} ")));
        }
        assert!(sql[2].contains("'DROP USER IF EXISTS ''web_shop_0a1b2c''@''localhost'''"));
        assert!(retire_statements("root'@'localhost").is_err());
        assert!(lock_statements("a b").is_err());
        assert!(admin_statements("rast_admin_1", "short").is_err());
    }

    #[test]
    fn what_went_wrong_never_shows_the_password() {
        let password = new_password();
        let said =
            format!("warning\nERROR 1064 (42000) at line 2: near '{password}' at line 1\n\n");
        let shown = refusal(&said, &password);
        assert!(shown.starts_with("ERROR 1064") && !shown.contains(&password));
        assert_eq!(refusal("\n", ""), "it gave no reason");
        // MySQL's own databases and names RAST cannot quote are left out.
        assert_eq!(
            shown_databases("orders\ninformation_schema\nmy shop\nmysql\nsys\nshop-2\n"),
            ["orders", "shop-2"]
        );
    }
}
