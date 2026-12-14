//! Deploys that start by themselves: an app's folder that changed.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use sha2::{Digest, Sha256};

use super::{deploy, get_project, resolve_project_dir};
use crate::state::AppState;

/// How often a watched folder is looked at.
const FOLDER_TICK: Duration = Duration::from_secs(15);
/// How long a folder has to stay as it is before it is deployed.
const FOLDER_QUIET: Duration = Duration::from_secs(20);
/// The most files looked at in a watched folder.
const FOLDER_FILES: usize = 50_000;

/// What a folder holds, in short: its files' names, sizes and times. The
/// folders a deploy makes anew are left out.
pub fn fingerprint(dir: &Path) -> Option<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut walk = walkdir::WalkDir::new(dir)
        .min_depth(1)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter();
    let mut count = 0usize;
    while let Some(entry) = walk.next() {
        let entry = entry.ok()?;
        let relative = entry.path().strip_prefix(dir).ok()?;
        if entry.file_type().is_dir() && deploy::left_behind(dir, relative) {
            walk.skip_current_dir();
            continue;
        }
        count += 1;
        if count > FOLDER_FILES {
            return None;
        }
        let meta = entry.metadata().ok()?;
        hash.update(relative.as_os_str().as_encoded_bytes());
        hash.update([0]);
        if !meta.is_dir() {
            hash.update(meta.len().to_le_bytes());
            if let Ok(modified) = meta.modified() {
                let since = modified
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                hash.update(since.as_nanos().to_le_bytes());
            }
        }
    }
    Some(hash.finalize().into())
}

#[derive(Default)]
struct Watched {
    dir: PathBuf,
    seen: Option<[u8; 32]>,
    changed: Option<Instant>,
}

/// Deploy the apps whose folders changed, once they stay as they are.
pub fn spawn_folder_watcher(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move {
        let mut watched: HashMap<String, Watched> = HashMap::new();
        let mut ticks = tokio::time::interval(FOLDER_TICK);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            ticks.tick().await;
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM sandbox_projects
                 WHERE watch_folder = 1 AND git_url = '' AND deployed = 1 AND stopped = 0",
            )
            .fetch_all(&state.db)
            .await
            .unwrap_or_default();
            watched.retain(|id, _| ids.contains(id));
            for id in ids {
                let Ok(Some(project)) = get_project(&state.db, &id).await else {
                    continue;
                };
                let Ok(dir) = resolve_project_dir(&state, &project).await else {
                    continue;
                };
                let one = watched.entry(id.clone()).or_default();
                if one.dir != dir {
                    *one = Watched {
                        dir: dir.clone(),
                        ..Watched::default()
                    };
                }
                let now = tokio::task::spawn_blocking(move || fingerprint(&dir))
                    .await
                    .ok()
                    .flatten();
                let Some(now) = now else {
                    continue;
                };
                match one.seen {
                    None => one.seen = Some(now),
                    Some(seen) if seen != now => {
                        one.seen = Some(now);
                        one.changed = Some(Instant::now());
                    }
                    Some(_) => {}
                }
                let quiet = one.changed.is_some_and(|at| at.elapsed() >= FOLDER_QUIET);
                if !quiet || state.studio.is_busy(&id) {
                    continue;
                }
                one.changed = None;
                let owner = match super::load_owner(&state.db, project.owner_id).await {
                    Ok(owner) => owner,
                    Err(_) => continue,
                };
                match deploy::begin(&state, &owner, &project).await {
                    Ok((number, _)) => {
                        tracing::info!(app = %id, number, "deploying a changed folder")
                    }
                    Err(error) => {
                        tracing::warn!(app = %id, %error, "cannot deploy a changed folder")
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_change_changes_its_fingerprint() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("package.json"), "{}").unwrap();
        std::fs::write(dir.path().join("index.js"), "one").unwrap();
        let first = fingerprint(dir.path()).unwrap();
        assert_eq!(fingerprint(dir.path()).unwrap(), first);
        // What a build makes there does not count.
        std::fs::create_dir_all(dir.path().join("node_modules/x")).unwrap();
        std::fs::write(dir.path().join("node_modules/x/a.js"), "a").unwrap();
        assert_eq!(fingerprint(dir.path()).unwrap(), first);
        std::fs::write(dir.path().join("index.js"), "two!").unwrap();
        assert_ne!(fingerprint(dir.path()).unwrap(), first);
    }
}
