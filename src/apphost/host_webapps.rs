//! Host API 14: the server's web apps, for an app package that asks for
//! them (`app.server.webApps` in its manifest) and that an administrator
//! allowed (Control Panel → Hardware → Apps → Web apps; `app_grants`
//! permission `webapps`, bound to the app id and the package id of the
//! signed install, like the sessions grant).
//!
//! With it a package sees the web apps and deploys them as their owners do
//! with Deploy: RAST deploys an app when someone asks, and a package (RAST
//! Pro does) may ask by itself, for instance when an app's folder changed.
//! Every web app belongs to an active administrator (Web Apps is for
//! administrators only); a deploy runs as the app's owner would start it,
//! and the release says which package asked.
//!
//! | Method | Path | Answer |
//! | --- | --- | --- |
//! | GET | `/v1/webapps?userId=` | `{apps:[app]}`: every web app, or the account's own with `userId` |
//! | GET | `/v1/webapps/{id}` | `{app, releases:[release]}` (the newest 20 releases first) |
//! | POST | `/v1/webapps/{id}/deploy` | → `{release}`: the number of the deploy that started, as with Deploy; 409 `busy` while one runs, 409 `owner_inactive` when its owner is no longer an active administrator, 409 `folder_gone` when its folder was removed |
//! | GET | `/v1/webapps/{id}/releases/{number}` | `{release}`: how that deploy goes (`state` `building`, `ready`, `staged` or `failed`; `stage`) |
//! | GET | `/v1/webapps/{id}/folder` | `{fingerprint}`: a hash of what the app's folder holds (names, sizes, times; what a build makes, such as `node_modules`, left out); the same folder gives the same hash, and it is worked out at most once in [`FOLDER_FRESH`]. Only apps from a folder in Home or a shared folder have one (409 `not_a_folder`) |
//!
//! An app is `{id, name, slug, ownerId, owner, source, folder, gitUrl,
//! gitBranch, onServer, deployed, deploying, stopped, liveRelease,
//! deployedAt, path, createdAt, updatedAt}`: `source` is `folder` or `git`;
//! `folder` the folder as File Station names it (`null` for Git); `path`
//! its address on RAST, `/app/<slug>/`. Its variables and database are not
//! part of it. A release is as the Web Apps window shows it (`number`,
//! `state`, `stage`, `kind`, `mode`, `error`, `createdBy`, `createdAt`,
//! `finishedAt`, `commit`, …).
//!
//! Any other app gets 403 `not_granted`; an app id that names no web app,
//! 404 `unknown_app`.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::App;
use crate::{
    audit::{self, AuditLog},
    error::AppError,
    hardware::grants,
    state::AppState,
    storage::server as server_folders,
    studio::{self, deploy, fingerprint, SandboxProject},
};

/// How many releases `GET /v1/webapps/{id}` lists.
const RELEASES_SHOWN: usize = 20;
/// A folder's fingerprint is worked out at most this often per app: asking
/// sooner gets the last one.
pub const FOLDER_FRESH: Duration = Duration::from_secs(10);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/webapps", get(list_apps))
        .route("/v1/webapps/{id}", get(get_app))
        .route("/v1/webapps/{id}/deploy", post(deploy_app))
        .route("/v1/webapps/{id}/releases/{number}", get(get_release))
        .route("/v1/webapps/{id}/folder", get(folder))
}

/// An error answer in RAST's shape with a code of this API's own.
fn fail(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({ "error": { "code": code, "message": message } })),
    )
        .into_response()
}

fn unknown_app() -> Response {
    fail(
        StatusCode::NOT_FOUND,
        "unknown_app",
        "no web app has this id",
    )
}

/// The answer for an app that may not use these routes: its manifest does
/// not ask for web apps, or no administrator allowed it. Every route asks
/// first, and nothing is cached, so taking the grant back takes effect at
/// the app's next request.
async fn refused(state: &AppState, app: &App) -> Option<Response> {
    if !crate::api::hardware::declares_webapps(app) {
        return Some(not_granted());
    }
    match grants::webapps_allowed(&state.db, &app.app_id, &app.package_id).await {
        Ok(true) => None,
        Ok(false) => Some(not_granted()),
        Err(error) => Some(error.into_response()),
    }
}

fn not_granted() -> Response {
    fail(
        StatusCode::FORBIDDEN,
        "not_granted",
        "an administrator allows web apps for this app in Control Panel → Hardware → Apps",
    )
}

async fn owner_names(state: &AppState) -> HashMap<i64, String> {
    sqlx::query_as::<_, (i64, String)>("SELECT id, username FROM users")
        .fetch_all(&state.db)
        .await
        .unwrap_or_default()
        .into_iter()
        .collect()
}

/// An app as this API shows it: no variables, no database.
fn app_json(state: &AppState, project: &SandboxProject, owner: Option<&str>) -> Value {
    let from_git = project.from_git();
    json!({
        "id": project.id,
        "name": project.name,
        "slug": project.slug,
        "ownerId": project.owner_id,
        "owner": owner,
        "source": if from_git { "git" } else { "folder" },
        "folder": (!from_git).then_some(project.folder.as_str()),
        "gitUrl": from_git.then_some(project.git_url.as_str()),
        "gitBranch": from_git.then_some(project.git_branch.as_str()),
        "onServer": !from_git && server_folders::server_path(&project.folder).is_some(),
        "deployed": project.deployed,
        "deploying": state.studio.is_busy(&project.id),
        "stopped": project.stopped,
        "liveRelease": project.live_release,
        "deployedAt": project.deployed_at,
        "path": format!("/app/{}/", project.slug),
        "createdAt": project.created_at,
        "updatedAt": project.updated_at,
    })
}

async fn project_or_404(state: &AppState, id: &str) -> Result<SandboxProject, Box<Response>> {
    match studio::get_project(&state.db, id).await {
        Ok(Some(project)) => Ok(project),
        Ok(None) => Err(Box::new(unknown_app())),
        Err(error) => Err(Box::new(error.into_response())),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    user_id: Option<i64>,
}

async fn list_apps(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Query(query): Query<ListQuery>,
) -> Response {
    if let Some(refusal) = refused(&state, &app).await {
        return refusal;
    }
    let rows = match query.user_id {
        Some(user_id) => {
            sqlx::query("SELECT * FROM sandbox_projects WHERE owner_id = ? ORDER BY name, id")
                .bind(user_id)
                .fetch_all(&state.db)
                .await
        }
        None => {
            sqlx::query("SELECT * FROM sandbox_projects ORDER BY name, id")
                .fetch_all(&state.db)
                .await
        }
    };
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return AppError::from(error).into_response(),
    };
    let names = owner_names(&state).await;
    let apps: Vec<Value> = rows
        .iter()
        .map(studio::row_to_project)
        .map(|project| {
            let owner = names.get(&project.owner_id).map(String::as_str);
            app_json(&state, &project, owner)
        })
        .collect();
    Json(json!({ "apps": apps })).into_response()
}

async fn get_app(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = refused(&state, &app).await {
        return refusal;
    }
    let project = match project_or_404(&state, &id).await {
        Ok(project) => project,
        Err(response) => return *response,
    };
    let releases = match deploy::releases(&state.db, &project.id).await {
        Ok(releases) => releases,
        Err(error) => return error.into_response(),
    };
    let names = owner_names(&state).await;
    let owner = names.get(&project.owner_id).map(String::as_str);
    Json(json!({
        "app": app_json(&state, &project, owner),
        "releases": releases.into_iter().take(RELEASES_SHOWN).collect::<Vec<_>>(),
    }))
    .into_response()
}

async fn deploy_app(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = refused(&state, &app).await {
        return refusal;
    }
    let project = match project_or_404(&state, &id).await {
        Ok(project) => project,
        Err(response) => return *response,
    };
    let owner = match studio::load_owner(&state.db, project.owner_id).await {
        Ok(owner) => owner,
        Err(AppError::Forbidden(_) | AppError::NotFound(_)) => {
            return fail(
                StatusCode::CONFLICT,
                "owner_inactive",
                "the app's owner is no longer an active administrator",
            )
        }
        Err(error) => return error.into_response(),
    };
    let number = match deploy::begin_by(&state, &app.name, &project).await {
        Ok((number, _task)) => number,
        Err(AppError::Conflict(message)) => {
            return fail(StatusCode::CONFLICT, "busy", &message);
        }
        Err(AppError::NotFound(message)) => {
            return fail(StatusCode::CONFLICT, "folder_gone", message);
        }
        Err(AppError::Forbidden(_)) => {
            return fail(
                StatusCode::CONFLICT,
                "owner_inactive",
                "the app's owner is no longer an active administrator",
            )
        }
        Err(error) => return error.into_response(),
    };
    let entry = AuditLog::new("webapp.deploy")
        .actor(&owner)
        .object("webapp", project.name.clone())
        .detail(format!("release {number}, asked by the app {}", app.name))
        .success();
    audit::record_with_events(&state.db, &state.events, entry).await;
    Json(json!({ "release": number })).into_response()
}

async fn get_release(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
) -> Response {
    if let Some(refusal) = refused(&state, &app).await {
        return refusal;
    }
    let project = match project_or_404(&state, &id).await {
        Ok(project) => project,
        Err(response) => return *response,
    };
    match deploy::release(&state.db, &project.id, number).await {
        Ok(Some(release)) => Json(json!({ "release": release })).into_response(),
        Ok(None) => fail(
            StatusCode::NOT_FOUND,
            "unknown_release",
            "this web app has no release with this number",
        ),
        Err(error) => error.into_response(),
    }
}

/// The last fingerprint of each app's folder, and when it was worked out.
fn fingerprints() -> &'static Mutex<HashMap<String, (Instant, String)>> {
    static PRINTS: OnceLock<Mutex<HashMap<String, (Instant, String)>>> = OnceLock::new();
    PRINTS.get_or_init(Default::default)
}

async fn folder(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Response {
    if let Some(refusal) = refused(&state, &app).await {
        return refusal;
    }
    let project = match project_or_404(&state, &id).await {
        Ok(project) => project,
        Err(response) => return *response,
    };
    if project.from_git() || server_folders::server_path(&project.folder).is_some() {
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
    let dir = match studio::resolve_project_dir(&state, &project).await {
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
