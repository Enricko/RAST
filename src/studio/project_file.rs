//! `rast.toml` in a project: how it is built, checked and run, written down
//! with the project. What an administrator set in Web Apps → Settings goes
//! before it, and it goes before what RAST finds in the folder.
//!
//! ```toml
//! build = "npm ci && npm run build"
//! start = "node server.js"
//! public_dir = "dist"
//! test = "npm test"
//! health = "/health"
//! before_live = "php artisan migrate --force"
//! persist = ["database/database.sqlite", "storage"]
//! dockerfile = false   # build it the usual way, though it has a Dockerfile
//! ```

use std::path::{Component, Path};

use serde::Deserialize;

use super::{clean_command, clean_health_path, clean_rel_dir};

pub const NAME: &str = "rast.toml";
pub const MAX_BYTES: u64 = 64 * 1024;
/// The most paths kept in `/data`.
pub const MAX_PERSIST: usize = 20;

/// What `rast.toml` says; an absent field leaves it to Settings or to RAST.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectFile {
    pub build: Option<String>,
    pub start: Option<String>,
    pub public_dir: Option<String>,
    pub test: Option<String>,
    pub health: Option<String>,
    pub before_live: Option<String>,
    pub persist: Option<Vec<String>>,
    /// `false`: the project's Dockerfile is not used.
    pub dockerfile: Option<bool>,
}

/// The project's `rast.toml`, checked; `Ok(None)` when it has none.
pub fn read(dir: &Path) -> Result<Option<ProjectFile>, String> {
    match text_of(dir, NAME)? {
        Some(text) => parse(&text).map(Some),
        None => Ok(None),
    }
}

/// The text of a file of the project's own; `Ok(None)` when it has none.
pub fn text_of(dir: &Path, name: &str) -> Result<Option<String>, String> {
    use std::{io::Read, os::unix::fs::OpenOptionsExt};
    // Opened without following a link, and looked at as opened: a link or
    // a pipe put in its place is never read.
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(name));
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(format!("{name} has to be a file of the project"))
        }
        Err(e) => return Err(format!("cannot read {name}: {e}")),
    };
    let meta = file
        .metadata()
        .map_err(|e| format!("cannot read {name}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{name} has to be a file of the project"));
    }
    let mut text = String::new();
    file.take(MAX_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot read {name}: {e}"))?;
    if text.len() as u64 > MAX_BYTES {
        return Err(format!("{name} is larger than 64 KB"));
    }
    Ok(Some(text))
}

pub fn parse(text: &str) -> Result<ProjectFile, String> {
    let mut file: ProjectFile =
        toml::from_str(text).map_err(|e| format!("{NAME} cannot be read: {}", e.message()))?;
    let command = |value: &mut Option<String>, what: &str| -> Result<(), String> {
        if let Some(text) = value {
            *text = clean_command(text).map_err(|_| format!("{NAME}: {what} cannot be used"))?;
        }
        Ok(())
    };
    command(&mut file.build, "build")?;
    command(&mut file.start, "start")?;
    command(&mut file.test, "test")?;
    command(&mut file.before_live, "before_live")?;
    if let Some(dir) = &mut file.public_dir {
        *dir = clean_rel_dir(dir)
            .map_err(|_| format!("{NAME}: public_dir is not a folder of the project"))?;
    }
    if let Some(path) = &mut file.health {
        *path = clean_health_path(path).map_err(|_| {
            format!("{NAME}: health starts with / and has no spaces, for example \"/health\"")
        })?;
    }
    if let Some(paths) = &file.persist {
        file.persist = Some(clean_persist(paths)?);
    }
    Ok(file)
}

/// Paths inside the project, without `..`, each once.
pub fn clean_persist(paths: &[String]) -> Result<Vec<String>, String> {
    if paths.len() > MAX_PERSIST {
        return Err(format!(
            "at most {MAX_PERSIST} paths can be kept between deploys"
        ));
    }
    let mut clean = Vec::new();
    for raw in paths {
        let text = raw.trim().trim_end_matches('/');
        let path = Path::new(text);
        let plain = !text.is_empty()
            && text.len() <= 256
            && !text.contains('\0')
            && !text.contains('\\')
            && text
                .split('/')
                .all(|part| !part.is_empty() && part != "." && part != "..")
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_)));
        if !plain {
            return Err(format!(
                "\"{}\" cannot be kept between deploys: give a path inside the project, such as storage",
                raw.trim()
            ));
        }
        if !clean.iter().any(|one: &String| one == text) {
            clean.push(text.to_string());
        }
    }
    // A path inside another one is kept with it.
    let all = clean.clone();
    clean.retain(|one| {
        !all.iter()
            .any(|other| other != one && one.starts_with(&format!("{other}/")))
    });
    Ok(clean)
}

/// What a framework keeps in its folder that has to outlive a deploy, when
/// neither Settings nor `rast.toml` say: Laravel's `storage` and SQLite
/// database (Laravel for Rust too), Django's SQLite database. A database file is kept whether or
/// not it is there yet, since the app makes it; `storage` when the project
/// or `data` (the app's `/data`) has it.
pub fn usual_persist(dir: &Path, data: &Path) -> Vec<String> {
    let mut paths = Vec::new();
    if dir.join("artisan").is_file() || super::plan::is_laravel_rust(dir) {
        let storage = [dir, data].iter().any(|root| {
            std::fs::symlink_metadata(root.join("storage")).is_ok_and(|meta| meta.is_dir())
        });
        if storage {
            paths.push("storage".to_string());
        }
        paths.push("database/database.sqlite".to_string());
    }
    if dir.join("manage.py").is_file() {
        paths.push("db.sqlite3".to_string());
    }
    paths
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_file_is_read_and_checked() {
        let file = parse(
            r#"
build = " npm run build "
start = "node server.js"
health = "/up"
before_live = "php artisan migrate --force"
persist = ["storage/", "database/database.sqlite", "storage/app", "storage"]
dockerfile = false
"#,
        )
        .unwrap();
        assert_eq!(file.dockerfile, Some(false));
        assert_eq!(file.build.as_deref(), Some("npm run build"));
        assert_eq!(file.health.as_deref(), Some("/up"));
        assert_eq!(
            file.persist.unwrap(),
            vec![
                "storage".to_string(),
                "database/database.sqlite".to_string()
            ]
        );
        assert_eq!(parse("").unwrap(), ProjectFile::default());
        for bad in [
            "health = \"up\"",
            "persist = [\"../etc\"]",
            "persist = [\"/\"]",
            "persist = [\"a/./b\"]",
            "public_dir = \"../x\"",
            "unknown = 1",
            "build = 2",
            "dockerfile = \"no\"",
            "start = \"a\\u0000b\"",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn frameworks_keep_their_data() {
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        assert!(usual_persist(dir.path(), data.path()).is_empty());
        std::fs::write(dir.path().join("artisan"), "").unwrap();
        std::fs::create_dir_all(dir.path().join("storage")).unwrap();
        std::fs::create_dir_all(dir.path().join("database")).unwrap();
        std::fs::write(dir.path().join("database/database.sqlite"), "").unwrap();
        assert_eq!(
            usual_persist(dir.path(), data.path()),
            vec![
                "storage".to_string(),
                "database/database.sqlite".to_string()
            ]
        );
        // Laravel for Rust has no artisan: its crate says what it is.
        let rust = tempfile::tempdir().unwrap();
        let manifest = |krate: &str| {
            let text = format!("[package]\nname = \"x\"\n[dependencies]\n{krate} = \"0.2\"");
            std::fs::write(rust.path().join("Cargo.toml"), text).unwrap();
        };
        std::fs::create_dir_all(rust.path().join("storage/app")).unwrap();
        manifest("axum");
        assert!(usual_persist(rust.path(), data.path()).is_empty());
        manifest("laravel-rust");
        assert_eq!(
            usual_persist(rust.path(), data.path()),
            ["storage", "database/database.sqlite"]
        );
        // Django makes its database when it first runs.
        let django = tempfile::tempdir().unwrap();
        std::fs::write(django.path().join("manage.py"), "").unwrap();
        assert_eq!(usual_persist(django.path(), data.path()), ["db.sqlite3"]);
    }

    #[test]
    fn a_project_file_that_links_out_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()).unwrap(), None);
        std::os::unix::fs::symlink("/etc/hostname", dir.path().join(NAME)).unwrap();
        assert!(read(dir.path()).is_err());
    }
}
