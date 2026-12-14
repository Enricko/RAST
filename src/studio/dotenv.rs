//! The `.env` files a project brings along. They go into every deployment
//! with the project's folder, and the app reads them there by itself; RAST
//! shows them next to the app's own Variables, which go before them.

use std::{collections::BTreeMap, io, path::Path, time::UNIX_EPOCH};

use serde::Serialize;

use super::{containers, deploy, load_owner, project_file, resolve_project_dir, SandboxProject};
use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    state::AppState,
    storage::server as server_folders,
};

/// The one that apps read; the others belong to it (`.env.example`,
/// `.env.production`).
pub const MAIN: &str = ".env";
const MAX_FILES: usize = 12;
/// How many `${NAME}` are filled in for one deployment: names that use each
/// other many times over would never end.
const MAX_REFERENCES: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvFile {
    pub name: String,
    /// Unix milliseconds.
    pub modified_at: i64,
    pub text: Option<String>,
    /// Why there is no text.
    pub problem: Option<String>,
}

impl EnvFile {
    fn new(name: String, modified_at: i64, text: Result<String, String>) -> Self {
        let (text, problem) = match text {
            Ok(text) => (Some(text), None),
            Err(why) => (None, Some(why)),
        };
        Self {
            name,
            modified_at,
            text,
            problem,
        }
    }
}

/// An app's `.env` files, and where they were read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EnvFiles {
    /// `folder`: the project's, as its next deployment gets them.
    /// `deployment`: the copy in `release`, for an app from Git. Empty:
    /// there is nothing to read yet.
    pub from: &'static str,
    pub release: Option<u32>,
    pub items: Vec<EnvFile>,
    /// Why the folder cannot be read.
    pub problem: Option<String>,
    /// The `.env` changed after the live deployment got its copy.
    pub newer: bool,
}

/// `.env` and `.env.<something>`.
fn is_one(name: &str) -> bool {
    name == MAIN
        || name.strip_prefix(".env.").is_some_and(|rest| {
            (1..=60).contains(&rest.len())
                && !rest.ends_with("swp")
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
        })
}

/// The ones in a folder; never through a link.
pub fn look(dir: &Path) -> io::Result<Vec<EnvFile>> {
    let mut names: Vec<(String, i64)> = std::fs::read_dir(dir)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let kind = entry.file_type().ok()?;
            if !is_one(&name) || kind.is_dir() {
                return None;
            }
            let changed = entry.metadata().and_then(|meta| meta.modified()).ok();
            let changed = changed
                .and_then(|at| at.duration_since(UNIX_EPOCH).ok())
                .and_then(|since| i64::try_from(since.as_millis()).ok());
            Some((name, changed.unwrap_or_default()))
        })
        .collect();
    names.sort();
    names.truncate(MAX_FILES);
    Ok(names
        .into_iter()
        .filter_map(|(name, changed)| {
            let text = project_file::text_of(dir, &name).transpose()?;
            Some(EnvFile::new(name, changed, text))
        })
        .collect())
}

/// The ones in a Server folder, which only the root helper reads.
pub async fn on_server(user: &AuthUser, folder: &str) -> AppResult<Vec<EnvFile>> {
    let files =
        server_folders::small_files(user, folder, is_one, MAX_FILES, project_file::MAX_BYTES)
            .await?;
    Ok(files
        .into_iter()
        .map(|file| EnvFile::new(file.name, file.modified, file.text))
        .collect())
}

/// The text of the `.env`, else of its example.
pub fn text_or_example(files: &[EnvFile]) -> Option<&str> {
    [MAIN, ".env.example"].iter().find_map(|name| {
        let file = files.iter().find(|file| file.name == *name)?;
        file.text.as_deref()
    })
}

/// A variable's value in `.env` text, as the last line with it says.
pub fn value_in(text: &str, name: &str) -> Option<String> {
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

/// An app's own Variables with each `${NAME}` filled in, as the reader of a
/// `.env` does (`MAIL_FROM_NAME="${APP_NAME}"`): the app gets them as its
/// environment, where nothing looks for them any more. The value is the one
/// among these Variables, else what RAST gives besides, else the project's
/// `.env`; a name that none of them has stays as it is written.
pub fn filled(
    own: &BTreeMap<String, String>,
    given: &BTreeMap<String, String>,
    file: &str,
) -> BTreeMap<String, String> {
    let value = |name: &str| {
        let kept = own.get(name).or_else(|| given.get(name)).cloned();
        kept.or_else(|| value_in(file, name))
    };
    let mut left = MAX_REFERENCES;
    own.iter()
        .map(|(name, text)| {
            (
                name.clone(),
                fill(text, &value, &[name.as_str()], &mut left),
            )
        })
        .collect()
}

/// `inside`: the names whose values this text is part of, which it cannot
/// use itself.
fn fill(
    text: &str,
    value: &dyn Fn(&str) -> Option<String>,
    inside: &[&str],
    left: &mut usize,
) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("${") {
        out.push_str(before);
        let name = after.split_once('}').map(|(name, _)| name);
        let found = name
            .filter(|name| *left > 0 && !inside.contains(name))
            .and_then(|name| Some((name, value(name)?)));
        match found {
            Some((name, text)) => {
                *left -= 1;
                out.push_str(&fill(&text, value, &[inside, &[name]].concat(), left));
                rest = &after[name.len() + 1..];
            }
            None => {
                out.push_str("${");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

async fn in_folder(state: &AppState, project: &SandboxProject) -> AppResult<Vec<EnvFile>> {
    if let Some(folder) = server_folders::server_path(&project.folder) {
        let owner = load_owner(&state.db, project.owner_id).await?;
        if !server_folders::allowed(&state.db, &owner).await? {
            return Err(AppError::Forbidden(
                "the project's owner may not use Server folders",
            ));
        }
        return on_server(&owner, &folder).await;
    }
    let dir = resolve_project_dir(state, project).await?;
    Ok(tokio::task::spawn_blocking(move || look(&dir))
        .await
        .map_err(io::Error::other)??)
}

/// An app's files as its next deployment gets them; what Git brings is read
/// in the newest copy of it.
pub async fn of_app(state: &AppState, project: &SandboxProject) -> AppResult<EnvFiles> {
    let releases = deploy::releases(&state.db, &project.id).await?;
    let live = releases
        .iter()
        .find(|one| project.deployed && one.files && project.live_release == Some(one.number));
    let copy = |number: u32| {
        containers::release_dir(&state.config.data_dir, &project.id, number).join("app")
    };
    if project.from_git() {
        let newest = releases
            .iter()
            .find(|one| one.files && one.state != "building");
        let Some(from) = live.or(newest) else {
            return Ok(EnvFiles::default());
        };
        let dir = copy(from.number);
        let items = tokio::task::spawn_blocking(move || look(&dir))
            .await
            .map_err(io::Error::other)?;
        return Ok(EnvFiles {
            from: "deployment",
            release: Some(from.number),
            items: items.unwrap_or_default(),
            ..EnvFiles::default()
        });
    }
    let mut found = EnvFiles {
        from: "folder",
        ..EnvFiles::default()
    };
    match in_folder(state, project).await {
        Ok(items) => found.items = items,
        Err(error) => found.problem = Some(error.public_message()),
    }
    let main = found.items.iter().find(|file| file.name == MAIN);
    if let (Some(main), Some(live)) = (main, live) {
        // A build may write to its copy, so a difference alone says little.
        if main.modified_at > live.created_at {
            let dir = copy(live.number);
            let there = tokio::task::spawn_blocking(move || project_file::text_of(&dir, MAIN))
                .await
                .map_err(io::Error::other)?;
            found.newer = there.is_ok_and(|there| there != main.text);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_env_files_of_a_folder_are_read_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write(".env", "APP_NAME=Shop\n");
        write(".env.example", "APP_NAME=\nMAIL_HOST=\n");
        write(".env.production", &"x".repeat(70 * 1024));
        for other in [
            ".envrc",
            "env",
            ".env~",
            ".env.swp",
            ".env.a b",
            "index.html",
        ] {
            write(other, "A=1");
        }
        std::fs::create_dir(dir.path().join(".env.d")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret"), "KEY=1").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), dir.path().join(".env.local"))
            .unwrap();

        let found = look(dir.path()).unwrap();
        let names: Vec<&str> = found.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(
            names,
            [".env", ".env.example", ".env.local", ".env.production"]
        );
        assert_eq!(found[0].text.as_deref(), Some("APP_NAME=Shop\n"));
        assert!(found[0].modified_at > 1_600_000_000_000);
        // A link out and a huge one say why they are not shown.
        for file in &found[2..] {
            assert!(file.text.is_none(), "{file:?}");
            assert!(file.problem.as_ref().unwrap().contains(&file.name));
        }
        assert_eq!(text_or_example(&found), Some("APP_NAME=Shop\n"));
        assert_eq!(
            text_or_example(&found[1..]),
            Some("APP_NAME=\nMAIL_HOST=\n")
        );
        assert_eq!(text_or_example(&[]), None);
        assert!(look(&dir.path().join("nowhere")).is_err());
    }

    #[test]
    fn a_variable_may_use_another() {
        let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect()
        };
        let given = map(&[("DB_HOST", "localhost"), ("DB_DATABASE", "web_shop")]);
        let file = "APP_NAME=\"From the file\"\nDOMAIN=example.com # ours\nDB_HOST=10.0.0.1\n";
        let fill = |pairs: &[(&str, &str)]| filled(&map(pairs), &given, file);

        let found = fill(&[
            ("APP_NAME", "Shop"),
            ("MAIL_FROM_NAME", "${APP_NAME}"),
            ("ADMIN", "admin@${DOMAIN}, ${APP_NAME} on ${DB_HOST}"),
            ("SITE", "https://${HOSTNAME_OF_IT}/"),
            ("HOSTNAME_OF_IT", "www.${DOMAIN}"),
        ]);
        assert_eq!(found["MAIL_FROM_NAME"], "Shop");
        assert_eq!(found["ADMIN"], "admin@example.com, Shop on localhost");
        assert_eq!(found["SITE"], "https://www.example.com/");
        assert_eq!(found.len(), 5, "only the app's own: {found:?}");

        // What is no reference to a variable there is stays as it is.
        for plain in [
            "",
            "p$ss${w}ord",
            "${",
            "${NOWHERE}",
            "${APP_NAME",
            "$APP_NAME",
            "${}",
            "$${}é${",
        ] {
            assert_eq!(fill(&[("KEY", plain)])["KEY"], plain, "{plain}");
        }
        assert_eq!(
            fill(&[("KEY", "${NOWHERE ${DOMAIN}")])["KEY"],
            "${NOWHERE example.com"
        );

        // Names that use each other, or themselves, end.
        let round = fill(&[("A", "a${B}"), ("B", "b${A}"), ("C", "${C}c")]);
        assert_eq!(round["A"], "ab${A}");
        assert_eq!(round["B"], "ba${B}");
        assert_eq!(round["C"], "${C}c");
        let many: Vec<(String, String)> = (0..60)
            .map(|n| (format!("N{n}"), format!("${{N{}}}${{N{}}}", n + 1, n + 1)))
            .collect();
        let many: Vec<(&str, &str)> = many.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        assert_eq!(fill(&many).len(), 60);
    }
}
