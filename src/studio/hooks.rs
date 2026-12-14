//! Deploys that start by themselves: a repository's webhook on a push
//! (GitHub, GitLab, Gitea and Forgejo), and a folder that changed.
//!
//! * `POST /api/studio/hooks/{id}`: a webhook call, signed with the app's
//!   secret (`X-Hub-Signature-256`, `X-Gitea-Signature`) or carrying it
//!   (`X-Gitlab-Token`). A push to the app's branch deploys its newest
//!   commit, through the same checks as any deploy.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use axum::http::HeaderMap;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::{deploy, get_project, resolve_project_dir, SandboxProject};
use crate::{
    error::{AppError, AppResult},
    state::AppState,
};

/// How often a watched folder is looked at.
const FOLDER_TICK: Duration = Duration::from_secs(15);
/// How long a folder has to stay as it is before it is deployed.
const FOLDER_QUIET: Duration = Duration::from_secs(20);
/// The most files looked at in a watched folder.
const FOLDER_FILES: usize = 50_000;
/// How long a push waits for a deploy that runs already.
const BUSY_WAIT: Duration = Duration::from_secs(45 * 60);

/// A new webhook secret, as the repository's settings take it.
pub fn new_secret() -> String {
    use ring::rand::SecureRandom;
    let mut bytes = [0u8; 24];
    let _ = ring::rand::SystemRandom::new().fill(&mut bytes);
    hex::encode(bytes)
}

/// What a webhook call asks for.
#[derive(Debug, PartialEq, Eq)]
pub enum Call {
    /// The repository checks that the hook works.
    Ping,
    /// A push to this branch.
    Push(String),
    /// Something else: nothing to do.
    Other,
}

/// Whether the call carries the secret, and what it asks for.
pub fn read_call(headers: &HeaderMap, body: &[u8], secret: &str) -> Result<Call, &'static str> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let signed = |given: &str| -> bool {
        let Ok(given) = hex::decode(given.trim()) else {
            return false;
        };
        let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
            return false;
        };
        mac.update(body);
        mac.finalize().into_bytes().as_slice().ct_eq(&given).into()
    };
    let trusted = if let Some(value) = header("x-hub-signature-256") {
        value.strip_prefix("sha256=").is_some_and(signed)
    } else if let Some(value) = header("x-gitea-signature") {
        signed(value)
    } else if let Some(value) = header("x-gitlab-token") {
        // Compared as hashes, so their lengths say nothing.
        let given = Sha256::digest(value.as_bytes());
        let wanted = Sha256::digest(secret.as_bytes());
        given.ct_eq(&wanted).into()
    } else {
        false
    };
    if secret.is_empty() || !trusted {
        return Err("the call is not signed with this app's webhook secret");
    }
    let event = header("x-github-event")
        .or_else(|| header("x-gitea-event"))
        .or_else(|| header("x-gitlab-event"))
        .unwrap_or_default();
    match event {
        "ping" => return Ok(Call::Ping),
        "push" | "Push Hook" => {}
        _ => return Ok(Call::Other),
    }
    let payload: serde_json::Value =
        serde_json::from_slice(body).map_err(|_| "the call's body is not JSON")?;
    // A deleted branch has no commit to deploy.
    if payload["deleted"] == serde_json::Value::Bool(true) {
        return Ok(Call::Other);
    }
    Ok(
        match payload["ref"]
            .as_str()
            .and_then(|r| r.strip_prefix("refs/heads/"))
        {
            Some(branch) => Call::Push(branch.to_string()),
            None => Call::Other,
        },
    )
}

/// Answer a webhook call for app `id`: `Ok(true)` when a deploy will start.
pub async fn answer(
    state: &AppState,
    id: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> AppResult<bool> {
    let project = get_project(&state.db, id)
        .await?
        .filter(SandboxProject::from_git)
        .ok_or(AppError::NotFound("no such app"))?;
    let secret = match project.hook_secret.as_str() {
        "" => String::new(),
        kept => state
            .secrets
            .decrypt_string(kept)
            .map_err(|_| AppError::internal("cannot read the app's webhook secret"))?,
    };
    let call = read_call(headers, body, &secret).map_err(AppError::Unauthorized)?;
    let branch = match call {
        Call::Push(branch) => branch,
        Call::Ping | Call::Other => return Ok(false),
    };
    if branch != project.git_branch || project.stopped {
        return Ok(false);
    }
    let state = state.clone();
    tokio::spawn(async move { deploy_when_free(&state, &project.id).await });
    Ok(true)
}

/// Deploy the app's newest commit once no deploy of it runs.
async fn deploy_when_free(state: &AppState, id: &str) {
    let started = Instant::now();
    while state.studio.is_busy(id) {
        if started.elapsed() > BUSY_WAIT {
            return;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
    let Ok(Some(project)) = get_project(&state.db, id).await else {
        return;
    };
    if let Err(error) = deploy::deploy_if_new(state, &project).await {
        tracing::warn!(app = %id, %error, "a webhook's deploy did not start");
    }
}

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

    fn signed(secret: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(body);
        hex::encode(mac.finalize().into_bytes())
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(*name, value.parse().unwrap());
        }
        map
    }

    #[test]
    fn a_webhook_call_has_to_be_signed() {
        let body = br#"{"ref":"refs/heads/main","after":"abc"}"#;
        let good = format!("sha256={}", signed("s3cret", body));
        let call = read_call(
            &headers(&[("x-github-event", "push"), ("x-hub-signature-256", &good)]),
            body,
            "s3cret",
        );
        assert_eq!(call, Ok(Call::Push("main".into())));
        // Another secret, another body, no signature, no secret at all.
        let other = format!("sha256={}", signed("other", body));
        for (headers, secret) in [
            (
                headers(&[("x-github-event", "push"), ("x-hub-signature-256", &other)]),
                "s3cret",
            ),
            (headers(&[("x-github-event", "push")]), "s3cret"),
            (
                headers(&[("x-github-event", "push"), ("x-hub-signature-256", &good)]),
                "",
            ),
        ] {
            assert!(read_call(&headers, body, secret).is_err());
        }
        assert!(read_call(
            &headers(&[("x-github-event", "push"), ("x-hub-signature-256", &good)]),
            br#"{"ref":"refs/heads/evil"}"#,
            "s3cret"
        )
        .is_err());
    }

    #[test]
    fn gitlab_gitea_and_pings_are_read() {
        let body = br#"{"ref":"refs/heads/release/2","deleted":false}"#;
        let gitlab = headers(&[
            ("x-gitlab-event", "Push Hook"),
            ("x-gitlab-token", "s3cret"),
        ]);
        assert_eq!(
            read_call(&gitlab, body, "s3cret"),
            Ok(Call::Push("release/2".into()))
        );
        let wrong = headers(&[("x-gitlab-event", "Push Hook"), ("x-gitlab-token", "s3cre")]);
        assert!(read_call(&wrong, body, "s3cret").is_err());
        let gitea = headers(&[
            ("x-gitea-event", "push"),
            ("x-gitea-signature", &signed("s3cret", body)),
        ]);
        assert_eq!(
            read_call(&gitea, body, "s3cret"),
            Ok(Call::Push("release/2".into()))
        );
        let ping = br#"{"zen":"hi"}"#;
        let github = headers(&[
            ("x-github-event", "ping"),
            (
                "x-hub-signature-256",
                &format!("sha256={}", signed("s3cret", ping)),
            ),
        ]);
        assert_eq!(read_call(&github, ping, "s3cret"), Ok(Call::Ping));
        let deleted = br#"{"ref":"refs/heads/main","deleted":true}"#;
        let gone = headers(&[
            ("x-github-event", "push"),
            (
                "x-hub-signature-256",
                &format!("sha256={}", signed("s3cret", deleted)),
            ),
        ]);
        assert_eq!(read_call(&gone, deleted, "s3cret"), Ok(Call::Other));
        assert_eq!(new_secret().len(), 48);
        assert_ne!(new_secret(), new_secret());
    }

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
