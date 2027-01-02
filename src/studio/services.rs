//! What runs beside a web app as long as the app does ([`Service`]), such as
//! its database: RAST readies its folder, the Docker worker runs it
//! (`worker/webapps/services.rs`), and it ends with its app. Its data stays
//! until the app is deleted, or somebody deletes the data.
//!
//! A copy of that data is a file both see for a while ([`Passed`]): a
//! command in the service writes it and RAST puts it into an account's
//! files, or the other way round.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use uuid::Uuid;

use super::{
    containers::{app_dir, service_dir, Beside, Request, Service, SHARE_MOUNT},
    deploy::{last_words, with_last_words},
};
use crate::{
    auth::AuthUser,
    codeserver::Refused,
    error::{AppError, AppResult},
    state::AppState,
    storage::{ops, safe_path, Access},
};

/// What was passed this long ago, nobody waits for: no command takes longer
/// ([`super::containers::MAX_EXEC_MINUTES`]).
const LEFT: Duration = Duration::from_secs(24 * 60 * 60);

fn ready_folder(data_dir: &Path, app: &str, name: &str) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let folder = service_dir(data_dir, app, name);
    let make = |dir: &Path, mode: u32| {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(mode)
            .create(dir)
    };
    // The Docker worker (RAST's group) looks at whose folders they are; what
    // is in them is for the service, which runs as RAST's account, alone.
    make(&app_dir(data_dir, app).join("data"), 0o750)?;
    make(&folder, 0o750)?;
    make(&folder.join("data"), 0o700)?;
    make(&folder.join("share"), 0o700)
}

fn why(refused: Refused) -> String {
    refused.message
}

/// Run `service` beside the app from now on and wait until it is ready:
/// whether it was made now, or why it is not up.
pub(crate) async fn start(
    state: &AppState,
    app: &str,
    name: &str,
    service: Service,
) -> Result<bool, String> {
    ready_folder(&state.config.data_dir, app, name)
        .map_err(|e| format!("cannot make the folder for its data: {e}"))?;
    let request = Request::Service {
        app: app.to_string(),
        name: name.to_string(),
        service: Box::new(service),
    };
    let answer = state.studio.client.call(&request).await.map_err(why)?;
    if answer["ready"] == false {
        let why = answer["error"].as_str().unwrap_or("it is not ready");
        let said: Vec<String> = serde_json::from_value(answer["said"].clone()).unwrap_or_default();
        return Err(with_last_words(why.to_string(), &last_words(&said)));
    }
    Ok(answer["made"] == true)
}

/// What runs beside the app, or beside every app.
pub(crate) async fn list(state: &AppState, app: Option<&str>) -> Result<Vec<Beside>, String> {
    let request = Request::Services {
        app: app.map(str::to_string),
    };
    let mut answer = state.studio.client.call(&request).await.map_err(why)?;
    Ok(serde_json::from_value(answer["services"].take()).unwrap_or_default())
}

/// End what runs beside the app under `name`, or all of it; its data stays.
pub(crate) async fn end(state: &AppState, app: &str, name: &str) -> Result<(), String> {
    let request = Request::EndServices {
        app: app.to_string(),
        name: name.to_string(),
    };
    state.studio.client.call(&request).await.map_err(why)?;
    Ok(())
}

/// A file that RAST and the service both see; it goes when this does.
struct Passed {
    at: PathBuf,
    /// Where the service has it.
    inside: String,
}

impl Passed {
    fn new(data_dir: &Path, app: &str, name: &str) -> Self {
        let share = service_dir(data_dir, app, name).join("share");
        sweep(&share);
        let file = Uuid::new_v4().simple().to_string();
        Self {
            inside: format!("{SHARE_MOUNT}/{file}"),
            at: share.join(file),
        }
    }
}

impl Drop for Passed {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.at);
    }
}

/// What an ended RAST left behind.
fn sweep(share: &Path) {
    let Ok(files) = std::fs::read_dir(share) else {
        return;
    };
    for file in files.flatten() {
        let meta = file.metadata();
        let changed = meta.and_then(|meta| meta.modified());
        let age = changed.map(|then| SystemTime::now().duration_since(then));
        if matches!(age, Ok(Ok(age)) if age > LEFT) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// What a command in the service came to: whether it worked, and what it
/// printed.
pub(crate) type Ran = (bool, String);

/// Run `command` in the service.
pub(crate) async fn run(
    state: &AppState,
    app: &str,
    name: &str,
    command: String,
    minutes: Option<u32>,
) -> Ran {
    let request = Request::Exec {
        app: app.to_string(),
        release: 0,
        command,
        image: String::new(),
        minutes,
        service: name.to_string(),
    };
    match state.studio.client.call(&request).await {
        Ok(ran) => (
            ran["success"] == true,
            ran["output"].as_str().unwrap_or_default().to_string(),
        ),
        Err(refused) => (false, refused.message),
    }
}

/// `command`, which finds the file both see in `$RAST_FILE`.
fn with_file(passed: &Passed, command: &str) -> String {
    format!("export RAST_FILE={}\n{command}", passed.inside)
}

/// `command` writes a copy to `$RAST_FILE`, which goes into the account's
/// files as `file` in `dir`, with a number when that name is taken. `None`:
/// the command did not work, or wrote none.
pub(crate) async fn save(
    state: &AppState,
    (app, name): (&str, &str),
    user: &AuthUser,
    (dir, file): (&str, &str),
    (command, minutes): (&str, Option<u32>),
) -> AppResult<(Option<ops::EntryDto>, String)> {
    // What stands in its way there is known before the work.
    safe_path::validate_new_name(file)?;
    let to = state
        .storage
        .resolve(&state.db, user, dir, Access::Write)
        .await?;
    if !to.physical.is_dir() {
        return Err(AppError::NotFound("that folder is not there"));
    }
    let passed = Passed::new(&state.config.data_dir, app, name);
    let (worked, said) = run(state, app, name, with_file(&passed, command), minutes).await;
    let there = std::fs::symlink_metadata(&passed.at).is_ok_and(|meta| meta.is_file());
    if !worked || !there {
        return Ok((None, said));
    }
    let entry = state
        .storage
        .keep_file(&state.db, user, dir, file, &passed.at)
        .await?;
    crate::realtime::publish_commit(
        &state.events,
        &state.db,
        user,
        "chunk_complete",
        std::slice::from_ref(&entry.path),
        Some(&entry),
        true,
    )
    .await;
    Ok((Some(entry), said))
}

/// `command` reads the account's file at `path` from `$RAST_FILE`.
pub(crate) async fn load(
    state: &AppState,
    (app, name): (&str, &str),
    user: &AuthUser,
    path: &str,
    (command, minutes): (&str, Option<u32>),
) -> AppResult<Ran> {
    let found = ops::require_file(&state.db, &state.storage, user, path, Access::Read).await?;
    // The file that was checked, as File Station reads it.
    let checked = tokio::fs::symlink_metadata(&found.physical).await?;
    let mut from = safe_path::open_read_no_follow_async(&found.physical).await?;
    safe_path::verify_same_inode(&from.metadata().await?, &checked)?;
    let passed = Passed::new(&state.config.data_dir, app, name);
    let mut to = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&passed.at)
        .await
        .map_err(|_| AppError::conflict("it does not run: start the app first"))?;
    tokio::io::copy(&mut from, &mut to).await?;
    tokio::io::AsyncWriteExt::flush(&mut to).await?;
    drop(to);
    Ok(run(state, app, name, with_file(&passed, command), minutes).await)
}

/// After RAST starts: what runs beside apps that do not run, or are gone,
/// ends.
pub(crate) async fn recover(state: &AppState, runs: impl Fn(&str) -> bool) {
    let all = list(state, None).await.unwrap_or_default();
    let apps: HashSet<String> = all.into_iter().map(|one| one.app).collect();
    for app in apps {
        if runs(&app) || state.studio.is_busy(&app) {
            continue;
        }
        if let Err(error) = end(state, &app, "").await {
            tracing::warn!(project = %app, %error, "cannot end what runs beside a web app");
        }
    }
}
