//! What RAST's app engine (host API 16, [`super::host_engine`]) shares of
//! host API 14 and 15. Those let an app package see and deploy the apps of
//! RAST's former Web Apps, hand over their files and make previews (RAST Pro
//! 0.1 to 0.5); with Web Apps gone, RAST answers them no more, and a package
//! runs web apps through the engine. What is left: an app as the engine
//! shows it, its owners' names, and its folder's fingerprint.

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};

use crate::{
    error::AppError,
    state::AppState,
    storage::server as server_folders,
    studio::{self, fingerprint, SandboxProject},
};

/// A folder's fingerprint is worked out at most this often per app: asking
/// sooner gets the last one.
pub const FOLDER_FRESH: Duration = Duration::from_secs(10);

/// The most an archive of an app's files weighs, as it is sent.
pub const MAX_UPLOAD: u64 = 1 << 30;

pub(crate) async fn owner_names(state: &AppState) -> HashMap<i64, String> {
    sqlx::query_as::<_, (i64, String)>("SELECT id, username FROM users")
        .fetch_all(&state.db)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// An app as this API shows it: no variables, no database.
pub(crate) fn app_json(state: &AppState, project: &SandboxProject, owner: Option<&str>) -> Value {
    let from_git = project.from_git();
    let source = match (from_git, project.bare()) {
        (true, _) => "git",
        // Neither: the package that runs it sends its files.
        (_, true) => "package",
        _ => "folder",
    };
    json!({
        "id": project.id,
        "name": project.name,
        "slug": project.slug,
        "ownerId": project.owner_id,
        "owner": owner,
        "source": source,
        "folder": (source == "folder").then_some(project.folder.as_str()),
        "gitUrl": from_git.then_some(project.git_url.as_str()),
        "gitBranch": from_git.then_some(project.git_branch.as_str()),
        "onServer": !from_git && server_folders::server_path(&project.folder).is_some(),
        "deployed": project.deployed,
        "deploying": state.studio.is_busy(&project.id),
        "stopped": project.stopped,
        "liveRelease": project.live_release,
        "deployedAt": project.deployed_at,
        "path": format!("/app/{}/", project.slug),
        "visibility": project.visibility,
        "filesFrom": (!project.files_from.is_empty()).then_some(project.files_from.as_str()),
        "previewOf": (!project.preview_of.is_empty()).then_some(project.preview_of.as_str()),
        "madeBy": (!project.made_by.is_empty()).then_some(project.made_by.as_str()),
        "runBy": (!project.run_by.is_empty()).then_some(project.run_by.as_str()),
        "createdAt": project.created_at,
        "updatedAt": project.updated_at,
    })
}

/// The answer of `…/folder`: the fingerprint of the app's folder, worked out
/// at most once in [`FOLDER_FRESH`].
pub(crate) async fn fingerprint_answer(state: &AppState, project: &SandboxProject) -> Response {
    if project.from_git()
        || project.bare()
        || server_folders::server_path(&project.folder).is_some()
    {
        return fail(
            StatusCode::CONFLICT,
            "not_a_folder",
            "only an app from a folder in Home or a shared folder has a fingerprint",
        );
    }
    {
        let mut prints = fingerprints().lock().unwrap_or_else(|e| e.into_inner());
        prints.retain(|_, (at, _)| at.elapsed() < FOLDER_FRESH);
        if let Some((_, print)) = prints.get(&project.id) {
            return Json(json!({ "fingerprint": print })).into_response();
        }
    }
    let dir = match studio::resolve_project_dir(state, project).await {
        Ok(dir) => dir,
        Err(AppError::Forbidden(_)) => {
            return fail(
                StatusCode::CONFLICT,
                "owner_inactive",
                "the app's owner is no longer an active administrator",
            )
        }
        Err(AppError::NotFound(message)) => {
            return fail(StatusCode::CONFLICT, "folder_gone", message)
        }
        Err(error) => return error.into_response(),
    };
    let print = tokio::task::spawn_blocking(move || fingerprint::fingerprint(&dir))
        .await
        .ok()
        .flatten();
    let Some(print) = print else {
        return fail(
            StatusCode::CONFLICT,
            "folder_unreadable",
            &format!(
                "the folder holds more than {} files, or some of them cannot be read",
                fingerprint::MAX_FILES
            ),
        );
    };
    let print = hex::encode(print);
    fingerprints()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(project.id.clone(), (Instant::now(), print.clone()));
    Json(json!({ "fingerprint": print })).into_response()
}

/// An error answer in RAST's shape with a code of this API's own.
fn fail(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
        .into_response()
}

/// The last fingerprint of each app's folder, and when it was worked out.
fn fingerprints() -> &'static Mutex<HashMap<String, (Instant, String)>> {
    static PRINTS: OnceLock<Mutex<HashMap<String, (Instant, String)>>> = OnceLock::new();
    PRINTS.get_or_init(Default::default)
}
