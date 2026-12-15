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
//! From host API 15, a package also hands over the files of apps from Git
//! that RAST cannot fetch by itself (a private repository it reads), and
//! makes previews of an app:
//!
//! | Method | Path | Answer |
//! | --- | --- | --- |
//! | PUT | `/v1/webapps/{id}/handover` | `{on, gitUrl?, branch?, folder?}` → `{app}`: while on, every deploy of the app (Deploy in Web Apps too) waits for this package's files instead of fetching the repository. With `gitUrl` (and `branch`, `main` when left out) the app comes from that repository from now on, an app from a folder too, whose folder is kept; `{on: false, folder: true}` takes it back to its folder. 409 `not_git` for a folder app without `gitUrl`, `claimed` when another package hands its files over, `is_preview`, `no_folder` |
//! | GET | `/v1/webapps/waiting` | `{waiting: [{app, release, since}]}`: the deploys that wait for this package's files, oldest first. One waits at most [`deploy::HANDOVER_WAIT`] |
//! | POST | `/v1/webapps/{id}/releases/{number}/files?commit=` | a tar archive, gzip-compressed or not, at most [`MAX_UPLOAD`], of the repository's files at `commit` (as Git names it) → `{release}`: the deploy goes on with them, as with fetched files. Or JSON `{error}`: the package cannot get them, and the deploy stops with that. 409 `not_waiting` once the release no longer waits for this package |
//! | POST | `/v1/webapps/{id}/previews` | `{key, name, branch?, variables?, visibility?}` → `{app}`: a preview of an app from Git, at `/app/<slug>-<key>/`, with the app's build, start and health check settings and its files handed over by this package; its variables only with `variables: true`, never its database, domains, tests or command before it goes live; open to people signed in to RAST unless `visibility` says otherwise. The same key again gives the same preview. 409 `not_git`, `is_preview`, `slug_taken`, `too_many` (at most [`MAX_PREVIEWS`]) |
//! | DELETE | `/v1/webapps/{id}` | `{deleted: true}`: removes a preview this package made, as Delete in Web Apps does; any other app is 403 `not_yours`; 409 `busy` while it is deployed |
//!
//! An app is `{id, name, slug, ownerId, owner, source, folder, gitUrl,
//! gitBranch, onServer, deployed, deploying, stopped, liveRelease,
//! deployedAt, path, visibility, filesFrom, previewOf, madeBy, createdAt,
//! updatedAt}`:
//! `source` is `folder` or `git`; `folder` the folder as File Station names
//! it (`null` for Git); `path` its address on RAST, `/app/<slug>/`;
//! `filesFrom` the app id of the package that hands over its files,
//! `previewOf` the app a preview previews and `madeBy` the package that
//! made it (`null` when none). Its variables and database are not part of
//! it. A release is as the Web Apps window shows it (`number`, `state`,
//! `stage`, `kind`, `mode`, `error`, `createdBy`, `createdAt`,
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
    body::Body,
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Extension, Json, Router,
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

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
/// The most an archive of an app's files weighs, as it is sent.
pub const MAX_UPLOAD: u64 = 1 << 30;
/// The most previews one app has.
pub const MAX_PREVIEWS: i64 = 10;
/// The most a JSON answer instead of the files weighs.
const MAX_JSON: usize = 64 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/webapps", get(list_apps))
        .route("/v1/webapps/waiting", get(waiting))
        .route("/v1/webapps/{id}", get(get_app).delete(remove_preview))
        .route("/v1/webapps/{id}/deploy", post(deploy_app))
        .route("/v1/webapps/{id}/releases/{number}", get(get_release))
        .route("/v1/webapps/{id}/folder", get(folder))
        .route("/v1/webapps/{id}/handover", put(set_handover))
        .route(
            "/v1/webapps/{id}/releases/{number}/files",
            // The body streams to disk and is counted against MAX_UPLOAD.
            post(hand_over_files),
        )
        .route("/v1/webapps/{id}/previews", post(make_preview))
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

/// An app that a package runs through the app engine (host API 16) changes
/// through that package alone.
fn engine_app() -> Response {
    fail(
        StatusCode::CONFLICT,
        "engine_app",
        "an app package runs this web app through the app engine: it changes there",
    )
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
    if !project.in_web_apps() {
        return engine_app();
    }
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
    fingerprint_answer(&state, &project).await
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

/// Note what a package did to an app in the audit log, as its owner's.
async fn record(state: &AppState, project: &SandboxProject, action: &str, detail: String) {
    let mut entry = AuditLog::new(action)
        .object("webapp", project.name.clone())
        .detail(detail)
        .success();
    if let Ok(owner) = studio::load_owner(&state.db, project.owner_id).await {
        entry = entry.actor(&owner);
    }
    audit::record_with_events(&state.db, &state.events, entry).await;
}

fn not_git(what: &str) -> Response {
    fail(
        StatusCode::CONFLICT,
        "not_git",
        &format!("only an app from a Git repository {what}"),
    )
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct HandoverInput {
    on: bool,
    /// With `on`: the repository the app comes from from now on, its
    /// `https://` address (a folder app becomes an app from Git; its folder
    /// is kept for `folder`).
    #[serde(default)]
    git_url: Option<String>,
    #[serde(default)]
    branch: Option<String>,
    /// With `on: false`: the app comes from its folder again.
    #[serde(default)]
    folder: bool,
}

/// PUT /v1/webapps/{id}/handover: this package hands over the app's files
/// on every deploy, or no longer does.
async fn set_handover(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<HandoverInput>,
) -> Response {
    if let Some(refusal) = refused(&state, &app).await {
        return refusal;
    }
    let project = match project_or_404(&state, &id).await {
        Ok(project) => project,
        Err(response) => return *response,
    };
    if !project.in_web_apps() {
        return engine_app();
    }
    if !project.files_from.is_empty() && project.files_from != app.app_id {
        return fail(
            StatusCode::CONFLICT,
            "claimed",
            "another app package hands over this app's files",
        );
    }
    if !project.preview_of.is_empty() {
        return fail(
            StatusCode::CONFLICT,
            "is_preview",
            "a preview gets its files from the package that made it",
        );
    }
    let (mut git_url, mut git_branch) = (project.git_url.clone(), project.git_branch.clone());
    if input.on {
        if let Some(url) = &input.git_url {
            git_url = match studio::git::clean_url(url) {
                Ok(url) => url,
                Err(_) => return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_url",
                    "give the repository's https address, such as https://github.com/you/app.git",
                ),
            };
        }
        if let Some(branch) = &input.branch {
            git_branch = match studio::git::clean_branch(branch) {
                Ok(branch) => branch,
                Err(error) => {
                    return fail(
                        StatusCode::BAD_REQUEST,
                        "bad_branch",
                        &error.public_message(),
                    )
                }
            };
        }
        if git_url.is_empty() {
            return not_git("has its files handed over; give gitUrl to deploy it from one");
        }
        if git_branch.is_empty() {
            git_branch = "main".into();
        }
    } else if input.folder {
        if project.folder.is_empty() {
            return fail(
                StatusCode::CONFLICT,
                "no_folder",
                "this app was made from a repository and has no folder to go back to",
            );
        }
        git_url.clear();
        git_branch.clear();
    }
    let files_from = if input.on { app.app_id.as_str() } else { "" };
    let same = project.files_from == files_from
        && project.git_url == git_url
        && project.git_branch == git_branch;
    if !same {
        let set = sqlx::query(
            "UPDATE sandbox_projects SET files_from = ?, git_url = ?, git_branch = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(files_from)
        .bind(&git_url)
        .bind(&git_branch)
        .bind(crate::db::now_ms())
        .bind(&project.id)
        .execute(&state.db)
        .await;
        if let Err(error) = set {
            return AppError::from(error).into_response();
        }
        let detail = match (input.on, git_url.is_empty()) {
            (true, _) => format!(
                "the app {} hands over its files from now on, from {git_url} ({git_branch})",
                app.name
            ),
            (false, true) => format!(
                "the app {} no longer hands over its files; it comes from its folder again",
                app.name
            ),
            (false, false) => format!("the app {} no longer hands over its files", app.name),
        };
        record(&state, &project, "webapp.handover", detail).await;
        studio::changed(&state, &project, "updated");
    }
    let project = match project_or_404(&state, &id).await {
        Ok(project) => project,
        Err(response) => return *response,
    };
    let names = owner_names(&state).await;
    let owner = names.get(&project.owner_id).map(String::as_str);
    Json(json!({ "app": app_json(&state, &project, owner) })).into_response()
}

/// GET /v1/webapps/waiting: the deploys that wait for this package's files.
async fn waiting(State(state): State<AppState>, Extension(app): Extension<Arc<App>>) -> Response {
    if let Some(refusal) = refused(&state, &app).await {
        return refusal;
    }
    let waiting: Vec<Value> = state
        .studio
        .waiting_for(&app.app_id)
        .into_iter()
        .map(|(id, number, since)| json!({ "app": id, "release": number, "since": since }))
        .collect();
    Json(json!({ "waiting": waiting })).into_response()
}

/// An upload being received: removed when it is dropped, unless it was
/// moved to where the deploy finds it by then.
struct PartFile(std::path::PathBuf);

impl Drop for PartFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[derive(Debug, Deserialize)]
struct FilesQuery {
    commit: Option<String>,
}

fn not_waiting() -> Response {
    fail(
        StatusCode::CONFLICT,
        "not_waiting",
        "this deploy does not wait for this app's files (any more)",
    )
}

/// POST /v1/webapps/{id}/releases/{number}/files: the files a waiting deploy
/// goes on with, or why the package cannot get them.
async fn hand_over_files(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Query(query): Query<FilesQuery>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Some(refusal) = refused(&state, &app).await {
        return refusal;
    }
    let project = match project_or_404(&state, &id).await {
        Ok(project) => project,
        Err(response) => return *response,
    };
    // The waiting deploy's own folder: what the request names only finds it.
    let Some(folder) = state.studio.waits_for(&project.id, number, &app.app_id) else {
        return not_waiting();
    };
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("application/json"));
    if json {
        let mut bytes = Vec::new();
        let mut stream = body.into_data_stream();
        while let Some(chunk) = stream.next().await {
            let Ok(chunk) = chunk else {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "upload_broken",
                    "the request stopped",
                );
            };
            bytes.extend_from_slice(&chunk);
            if bytes.len() > MAX_JSON {
                return fail(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "too_large",
                    "say it in at most 64 KiB",
                );
            }
        }
        let said = serde_json::from_slice::<Value>(&bytes)
            .ok()
            .and_then(|value| value["error"].as_str().map(str::to_string))
            .map(|text| {
                let text: String = text.chars().filter(|c| !c.is_control()).take(400).collect();
                text.trim().to_string()
            })
            .filter(|text| !text.is_empty());
        let Some(said) = said else {
            return fail(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "send the files as a tar archive, or {\"error\": \"…\"}",
            );
        };
        let Some(answer) = state.studio.take_answer(&project.id, number, &app.app_id) else {
            return not_waiting();
        };
        if answer.send(deploy::Handed::Refused(said)).is_err() {
            return not_waiting();
        }
        return Json(json!({ "release": number })).into_response();
    }
    let Some(commit) = query.commit.filter(|commit| studio::git::is_commit(commit)) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_commit",
            "give the commit the files are at, as Git names it (?commit=)",
        );
    };
    let part = folder.join(format!(
        ".{}.{}",
        deploy::HANDOVER_FILE,
        uuid::Uuid::new_v4().simple()
    ));
    // Removed however this ends, a request cut off halfway included.
    let _part_goes = PartFile(part.clone());
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&part)
        .await;
    let mut file = match file {
        Ok(file) => file,
        Err(error) => {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "cannot_keep",
                &format!("RAST cannot keep the files: {error}"),
            )
        }
    };
    let mut size = 0u64;
    let mut stream = body.into_data_stream();
    let broken = loop {
        let Some(chunk) = stream.next().await else {
            break None;
        };
        let Ok(chunk) = chunk else {
            break Some(fail(
                StatusCode::BAD_REQUEST,
                "upload_broken",
                "the upload stopped",
            ));
        };
        size += chunk.len() as u64;
        if size > MAX_UPLOAD {
            break Some(fail(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "an app's files are at most 1 GiB as they are sent",
            ));
        }
        if let Err(error) = file.write_all(&chunk).await {
            break Some(fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "cannot_keep",
                &format!("RAST cannot keep the files: {error}"),
            ));
        }
    };
    let flushed = file.flush().await;
    drop(file);
    if let Some(response) = broken {
        let _ = tokio::fs::remove_file(&part).await;
        return response;
    }
    if flushed.is_err() || size == 0 {
        let _ = tokio::fs::remove_file(&part).await;
        return fail(StatusCode::BAD_REQUEST, "empty", "the archive is empty");
    }
    let Some(answer) = state.studio.take_answer(&project.id, number, &app.app_id) else {
        let _ = tokio::fs::remove_file(&part).await;
        return not_waiting();
    };
    let kept = folder.join(deploy::HANDOVER_FILE);
    if let Err(error) = tokio::fs::rename(&part, &kept).await {
        let _ = tokio::fs::remove_file(&part).await;
        let _ = answer.send(deploy::Handed::Refused(format!(
            "RAST could not keep the files: {error}"
        )));
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            "cannot_keep",
            "RAST cannot keep the files",
        );
    }
    if answer.send(deploy::Handed::Files { commit }).is_err() {
        let _ = tokio::fs::remove_file(&kept).await;
        return not_waiting();
    }
    Json(json!({ "release": number })).into_response()
}

#[derive(Debug, Deserialize)]
struct PreviewInput {
    key: String,
    name: String,
    #[serde(default)]
    branch: String,
    #[serde(default)]
    variables: bool,
    /// Who may open it: `public`, `auth` (the default: people signed in to
    /// RAST, as its address is easy to guess) or `private`.
    #[serde(default)]
    visibility: Option<String>,
}

/// POST /v1/webapps/{id}/previews: a preview of the app, which this package
/// hands the files of.
async fn make_preview(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<PreviewInput>,
) -> Response {
    if let Some(refusal) = refused(&state, &app).await {
        return refusal;
    }
    let parent = match project_or_404(&state, &id).await {
        Ok(project) => project,
        Err(response) => return *response,
    };
    if !parent.in_web_apps() {
        return engine_app();
    }
    if !parent.preview_of.is_empty() {
        return fail(
            StatusCode::CONFLICT,
            "is_preview",
            "a preview has no previews of its own",
        );
    }
    if !parent.from_git() {
        return not_git("has previews");
    }
    let key = input.key.trim();
    let key_ok = (1..=24).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !key.starts_with('-')
        && !key.ends_with('-');
    if !key_ok {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_key",
            "a preview's key is 1-24 lowercase letters, digits or hyphens, such as pr-12",
        );
    }
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_name",
            "a preview's name is 1-80 characters",
        );
    }
    let branch = if input.branch.trim().is_empty() {
        parent.git_branch.clone()
    } else {
        match studio::git::clean_branch(&input.branch) {
            Ok(branch) => branch,
            Err(error) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_branch",
                    &error.public_message(),
                )
            }
        }
    };
    let Ok(slug) = studio::clean_slug(&format!("{}-{key}", parent.slug)) else {
        return fail(
            StatusCode::BAD_REQUEST,
            "bad_key",
            "the app's address and the key are too long together (48 characters at most)",
        );
    };
    match studio::get_project_by_slug(&state.db, &slug).await {
        Ok(Some(there)) if there.preview_of == parent.id && there.made_by == app.app_id => {
            let names = owner_names(&state).await;
            let owner = names.get(&there.owner_id).map(String::as_str);
            return Json(json!({ "app": app_json(&state, &there, owner) })).into_response();
        }
        Ok(Some(_)) => {
            return fail(
                StatusCode::CONFLICT,
                "slug_taken",
                &format!("another web app has the address /app/{slug}/"),
            )
        }
        Ok(None) => {}
        Err(error) => return error.into_response(),
    }
    let count: Result<i64, _> =
        sqlx::query_scalar("SELECT COUNT(*) FROM sandbox_projects WHERE preview_of = ?")
            .bind(&parent.id)
            .fetch_one(&state.db)
            .await;
    match count {
        Ok(count) if count >= MAX_PREVIEWS => {
            return fail(
                StatusCode::CONFLICT,
                "too_many",
                &format!("an app has at most {MAX_PREVIEWS} previews"),
            )
        }
        Ok(_) => {}
        Err(error) => return AppError::from(error).into_response(),
    }
    match studio::load_owner(&state.db, parent.owner_id).await {
        Ok(_) => {}
        Err(AppError::Forbidden(_) | AppError::NotFound(_)) => {
            return fail(
                StatusCode::CONFLICT,
                "owner_inactive",
                "the app's owner is no longer an active administrator",
            )
        }
        Err(error) => return error.into_response(),
    }
    let visibility = match input.visibility.as_deref().map(str::trim) {
        None | Some("") => "auth",
        Some(asked) => match studio::validate_visibility(asked) {
            Ok(visibility) => visibility,
            Err(_) => {
                return fail(
                    StatusCode::BAD_REQUEST,
                    "bad_visibility",
                    "visibility is public, auth or private",
                )
            }
        },
    };
    let preview_id = uuid::Uuid::new_v4().to_string();
    let now = crate::db::now_ms();
    let env = if input.variables {
        parent.env.as_str()
    } else {
        ""
    };
    let made = sqlx::query(
        "INSERT INTO sandbox_projects (id, owner_id, name, slug, folder, mode, build_command, command,
             public_dir, visibility, git_url, git_branch, env, mysql, mysql_server, mysql_database,
             deployed, test_command, health_path, before_live, persist, promote, files_from,
             preview_of, made_by, created_at, updated_at)
         VALUES (?, ?, ?, ?, '', ?, ?, ?, ?, ?, ?, ?, ?, 0, 'account', '', 0, '', ?, '', ?, 'auto', ?, ?, ?, ?, ?)",
    )
    .bind(&preview_id)
    .bind(parent.owner_id)
    .bind(name)
    .bind(&slug)
    .bind(&parent.mode)
    .bind(&parent.build_command)
    .bind(&parent.command)
    .bind(&parent.public_dir)
    .bind(visibility)
    .bind(&parent.git_url)
    .bind(&branch)
    .bind(env)
    // Neither the tests nor the command before it goes live: with the app's
    // variables they would reach its database with unmerged code.
    .bind(&parent.health_path)
    .bind(&parent.persist)
    .bind(&app.app_id)
    .bind(&parent.id)
    .bind(&app.app_id)
    .bind(now)
    .bind(now)
    .execute(&state.db)
    .await;
    if let Err(error) = made {
        if error
            .as_database_error()
            .is_some_and(|e| e.is_unique_violation())
        {
            return fail(
                StatusCode::CONFLICT,
                "slug_taken",
                &format!("another web app has the address /app/{slug}/"),
            );
        }
        return AppError::from(error).into_response();
    }
    let preview = match project_or_404(&state, &preview_id).await {
        Ok(project) => project,
        Err(response) => return *response,
    };
    let with = if input.variables {
        ", with its variables"
    } else {
        ""
    };
    record(
        &state,
        &preview,
        "webapp.preview",
        format!(
            "a preview of {}{with}, made by the app {}",
            parent.name, app.name
        ),
    )
    .await;
    studio::changed(&state, &preview, "created");
    let names = owner_names(&state).await;
    let owner = names.get(&preview.owner_id).map(String::as_str);
    Json(json!({ "app": app_json(&state, &preview, owner) })).into_response()
}

/// DELETE /v1/webapps/{id}: a preview this package made goes, as Delete in
/// Web Apps does it.
async fn remove_preview(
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
    if project.preview_of.is_empty() || project.made_by != app.app_id {
        return fail(
            StatusCode::FORBIDDEN,
            "not_yours",
            "an app package removes only the previews it made",
        );
    }
    match deploy::remove(&state, &project).await {
        Ok(()) => {}
        Err(AppError::Conflict(message)) => return fail(StatusCode::CONFLICT, "busy", &message),
        Err(error) => return error.into_response(),
    }
    record(
        &state,
        &project,
        "webapp.delete",
        format!("a preview, removed by the app {}", app.name),
    )
    .await;
    Json(json!({ "deleted": true })).into_response()
}
