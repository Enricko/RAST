//! What RAST sees in a project's folder: what it is and how it would run,
//! before it is an app too, and whether its settings have it show its errors
//! to visitors. It only reads, and never through a link.

use std::{collections::BTreeMap, path::Path};

use serde::Serialize;

use super::{
    dotenv::{self, EnvFile},
    plan, project_file, Detected,
};
use crate::server_mysql::usable_database;

/// A folder someone may make an app of.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    /// As RAST names it.
    pub folder: String,
    /// What it is; absent for Server folders, which are looked at when they
    /// are deployed.
    pub detected: Option<Detected>,
    /// It has pages, a build or a program RAST can start.
    pub ready: bool,
    /// It has a `rast.toml`.
    pub project_file: bool,
    /// Why that cannot be used: a deploy would stop there.
    pub problem: Option<String>,
    /// Its `.env` asks for MySQL: the database's name, empty when that is
    /// left open.
    pub mysql: Option<String>,
    /// Its `.env` files, which go along.
    pub env: Vec<EnvFile>,
}

/// What a deploy would make of the folder: the project's `rast.toml` goes
/// before what RAST finds. `pages`: it is served as pages, whatever its
/// Dockerfile says.
pub fn detected(dir: &Path, pages: bool) -> Detected {
    let file = project_file::read(dir).ok().flatten().unwrap_or_default();
    let mut plan = plan::detect_with(dir, !pages && file.dockerfile != Some(false));
    if let Some(build) = file.build {
        plan.build = build;
    }
    if let Some(start) = file.start {
        plan.command = start;
    }
    if let Some(public) = file.public_dir {
        plan.public_dir = public;
    }
    Detected {
        mode: if plan.is_server() { "server" } else { "static" },
        kind: plan.kind,
        build_command: plan.build,
        command: plan.command,
        public_dir: plan.public_dir,
    }
}

/// Look at a folder that is no app yet.
pub fn look(dir: &Path, folder: String) -> Found {
    let file = project_file::read(dir);
    let detected = detected(dir, false);
    let env = dotenv::look(dir).unwrap_or_default();
    let pages = Path::new(&detected.public_dir).join("index.html");
    let ready = detected.mode == "server"
        || !detected.build_command.is_empty()
        || dir.join(pages).is_file()
        || plan::built_dir(dir).is_some();
    Found {
        folder,
        ready,
        detected: Some(detected),
        project_file: !matches!(file, Ok(None)),
        problem: file.err(),
        mysql: mysql_wanted(&env),
        env,
    }
}

/// The MySQL database the project's own settings name. The example counts
/// only while there is no `.env`.
pub fn mysql_wanted(files: &[EnvFile]) -> Option<String> {
    let text = dotenv::text_or_example(files)?;
    let name = match env_value(text, "DB_CONNECTION").as_deref() {
        Some("mysql" | "mariadb") => env_value(text, "DB_DATABASE").unwrap_or_default(),
        Some(other) if !other.is_empty() => return None,
        _ => {
            let url = env_value(text, "DATABASE_URL")?;
            let rest = url
                .strip_prefix("mysql://")
                .or_else(|| url.strip_prefix("mariadb://"))?;
            let name = rest.split_once('/').map_or("", |(_, path)| path);
            name.split('?').next().unwrap_or_default().to_string()
        }
    };
    Some(if usable_database(&name) {
        name
    } else {
        String::new()
    })
}

/// A variable's value in `.env` text, as the last line with it says.
fn env_value(text: &str, name: &str) -> Option<String> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim();
            let (key, value) = line
                .strip_prefix("export ")
                .unwrap_or(line)
                .split_once('=')?;
            (key.trim() == name).then(|| unquoted(value.trim()))
        })
        .next_back()
}

fn unquoted(value: &str) -> String {
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote) {
            return rest.split(quote).next().unwrap_or_default().to_string();
        }
    }
    value
        .split(" #")
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

/// The variables that have a framework show its errors to visitors, with the
/// code and settings behind them: Laravel's, Flask's, Django's.
const SHOWS_ERRORS: &[&str] = &["APP_DEBUG", "FLASK_DEBUG", "DEBUG"];

/// Which of them is on in the release in `app`: the app's Variables go
/// before the project's own `.env`.
pub fn shows_errors(env: &BTreeMap<String, String>, app: &Path) -> Option<&'static str> {
    let own = project_file::text_of(app, ".env")
        .ok()
        .flatten()
        .unwrap_or_default();
    SHOWS_ERRORS.iter().copied().find(|name| {
        let value = env.get(*name).cloned().or_else(|| env_value(&own, name));
        value.is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "(true)" | "on" | "yes"
            )
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        dir
    }

    fn looked(files: &[(&str, &str)]) -> Found {
        look(project(files).path(), "/shop".into())
    }

    #[test]
    fn a_folder_says_what_it_would_be() {
        let pages = looked(&[("index.html", "<p>hi</p>")]);
        assert!(pages.ready);
        assert_eq!(pages.folder, "/shop");
        assert_eq!(pages.detected.unwrap().mode, "static");
        let built = looked(&[("dist/index.html", "<p>hi</p>")]);
        assert!(built.ready);
        assert_eq!(built.detected.unwrap().public_dir, "dist");
        let laravel = looked(&[("artisan", ""), ("composer.json", "{}")]);
        assert!(laravel.ready);
        assert_eq!(laravel.detected.as_ref().unwrap().kind, "Laravel");
        assert_eq!(laravel.detected.unwrap().mode, "server");
        assert!(looked(&[("Dockerfile", "FROM scratch")]).ready);
        // Nothing to serve and nothing to start.
        assert!(!looked(&[("notes.txt", "x")]).ready);
        assert!(!looked(&[]).ready);
    }

    #[test]
    fn the_projects_own_file_goes_first() {
        let found = looked(&[
            ("index.html", ""),
            ("rast.toml", "build = \"make\"\nstart = \"./serve\"\n"),
        ]);
        assert!(found.project_file);
        assert_eq!(found.problem, None);
        let detected = found.detected.unwrap();
        assert_eq!(
            (detected.mode, detected.command.as_str()),
            ("server", "./serve")
        );
        assert_eq!(detected.build_command, "make");
        let usual = [
            ("Dockerfile", "FROM scratch"),
            ("index.php", ""),
            ("rast.toml", "dockerfile = false"),
        ];
        assert_eq!(looked(&usual).detected.unwrap().kind, "PHP");
        // One that stops a deploy says so before there is one.
        let broken = looked(&[("index.html", ""), ("rast.toml", "strat = \"x\"")]);
        assert!(broken.project_file && broken.problem.unwrap().contains("rast.toml"));
        // Served as pages: the Dockerfile is not what runs.
        let both = project(&[("Dockerfile", "FROM scratch"), ("index.html", "")]);
        assert_eq!(detected_kind(both.path(), true), "Static site");
        assert_eq!(detected_kind(both.path(), false), "Dockerfile");
    }

    fn detected_kind(dir: &Path, pages: bool) -> String {
        super::detected(dir, pages).kind
    }

    #[test]
    fn the_projects_settings_may_ask_for_mysql() {
        let env = |text: &str| looked(&[("index.php", ""), (".env", text)]).mysql;
        assert_eq!(
            env("DB_CONNECTION=mysql\nDB_DATABASE=orders\n").as_deref(),
            Some("orders")
        );
        assert_eq!(
            env("export DB_CONNECTION=\"mariadb\" # ours\nDB_DATABASE='shop_1' # kept\n")
                .as_deref(),
            Some("shop_1")
        );
        assert_eq!(
            env("DATABASE_URL=mysql://u:p@127.0.0.1:3306/orders?ssl=1").as_deref(),
            Some("orders")
        );
        // A name RAST would not use is left open.
        assert_eq!(
            env("DB_CONNECTION=mysql\nDB_DATABASE=mysql\n").as_deref(),
            Some("")
        );
        assert_eq!(env("DB_CONNECTION=mysql\n").as_deref(), Some(""));
        assert_eq!(
            env("DB_CONNECTION=sqlite\nDATABASE_URL=mysql://h/x\n"),
            None
        );
        assert_eq!(env("DATABASE_URL=postgres://h/x\n"), None);
        assert_eq!(env("APP_NAME=x\n"), None);
        // The example speaks only while there is no `.env`.
        let asks = "DB_CONNECTION=mysql\nDB_DATABASE=orders\n";
        assert_eq!(
            looked(&[("index.php", ""), (".env.example", asks)])
                .mysql
                .as_deref(),
            Some("orders")
        );
        let both = [
            ("index.php", ""),
            (".env", "DB_CONNECTION=sqlite"),
            (".env.example", asks),
        ];
        assert_eq!(looked(&both).mysql, None);
    }

    #[test]
    fn an_env_file_that_links_out_is_left_alone() {
        let out = project(&[("secret", "DB_CONNECTION=mysql\nDB_DATABASE=orders\n")]);
        let dir = project(&[("index.php", "")]);
        std::os::unix::fs::symlink(out.path().join("secret"), dir.path().join(".env")).unwrap();
        assert_eq!(look(dir.path(), "/shop".into()).mysql, None);
    }

    #[test]
    fn a_release_that_shows_its_errors_is_told() {
        let dir = project(&[(".env", "APP_ENV=local\nAPP_DEBUG=true\n")]);
        let mut env = BTreeMap::new();
        assert_eq!(shows_errors(&env, dir.path()), Some("APP_DEBUG"));
        // The app's Variables go first.
        env.insert("APP_DEBUG".to_string(), "false".to_string());
        assert_eq!(shows_errors(&env, dir.path()), None);
        let quiet = project(&[(".env", "APP_DEBUG=false\n# DEBUG=1\nDEBUG=app:*\n")]);
        env.clear();
        assert_eq!(shows_errors(&env, quiet.path()), None);
        env.insert("DEBUG".to_string(), "True".to_string());
        assert_eq!(shows_errors(&env, quiet.path()), Some("DEBUG"));
    }
}
