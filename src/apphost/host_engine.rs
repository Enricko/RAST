//! Host API 16, 17, 19 and 24: the app engine. An app package that asks for it
//! (`app.server.engine` in its manifest) and that an administrator allowed
//! (Control Panel → Hardware → Apps → Run web apps; `app_grants` permission
//! `engine`, bound to the app id and the package id of the signed install)
//! runs web apps through RAST: it makes them, gives each release its files,
//! builds and starts them in containers, checks them, and puts one live at
//! the app's address and domains. RAST Pro's Web Apps runs on it.
//!
//! RAST keeps its own rules here and no others: the grant, an active
//! administrator as each app's owner, the images, limits and folders Web
//! Apps has, and what each release is made of. What to deploy and when, the
//! app's settings and its variables are the package's.
//!
//! An engine app is a web app (the same `sandbox_projects` row Web Apps
//! keeps) whose `runBy` names the package: the package made it, or adopted
//! one that Web Apps ran. From then on only that package changes it; Web
//! Apps shows it, and an administrator may take it back there. Taking the
//! grant back, or uninstalling the package, leaves its apps running as they
//! are: a package that comes later may adopt them.
//!
//! | Method | Path | Answer |
//! | --- | --- | --- |
//! | GET | `/v1/engine/apps` | `{apps:[app]}`: the apps this package runs |
//! | GET | `/v1/engine/adoptable` | `{apps:[app]}`: the apps it may adopt: those Web Apps runs, and those of a package that is no longer installed |
//! | POST | `/v1/engine/apps` | `{name, ownerId, slug?, visibility?, folder?, gitUrl?, gitBranch?}` → `{app}`: a new app of an active administrator, at `/app/<slug>/`; `folder` as File Station names it, one the owner may read |
//! | GET | `/v1/engine/apps/{id}` | `{app, releases:[release], domains:[domain], now}` (the newest 30 releases first). `now` (17) is what RAST knows of the app as it runs: `running` (whether the live release answers; null while nothing is live), `previewUrl` and `stagingUrl` (the live and the staged release for administrators, in a window of RAST's), `base` and `baseUrl` (its name under the server's base domain: `{domain, state, taken}`), `database` (the live release's: `{server, name, user}`), (25) `programs` (its background programs: `{name, running}`) |
//! | GET | `/v1/engine/apps/{id}/env` | (17) `{given, files}`: the variables RAST adds for the live release's database, and the `.env` files of its folder, or of the release its repository's files are in, as Web Apps shows them |
//! | GET | `/v1/engine/apps/{id}/disk` | (17) `{bytes}`: what its releases and data use; (24) `images`: what the images made for it take, each layer once (null while RAST cannot tell) |
//! | PATCH | `/v1/engine/apps/{id}` | `{name?, slug?, visibility?, folder?, gitUrl?, gitBranch?}` → `{app}` |
//! | DELETE | `/v1/engine/apps/{id}` | `{deleted: true}`: its containers, releases, images, data and domains go, and its database users; its databases stay |
//! | POST | `/v1/engine/apps/{id}/adopt` | `{by?}` → `{app, settings, variables}`: the package runs the app from now on; `settings` are those Web Apps kept (build, start, pages, tests, health check, before live, kept paths, promote, folder, repository, database) and `variables` its variables, for the package to keep. 409 `run_by_other` while another installed package runs it |
//! | POST | `/v1/engine/apps/{id}/stop` | `{app}`: its address says it is stopped and its containers stop; a release that is run and made live brings it back |
//! | POST | `/v1/engine/apps/{id}/live` | `{release, others?}` → `{app}`: the address serves this release from now on. A server's release runs first (`run`), pages say where they are (`pages`). `others`: `stop` (the default) stops the app's other releases but a staged one, `keep` leaves them running, as while a new release is watched |
//! | GET | `/v1/engine/apps/{id}/folder` | `{fingerprint}`, as host API 14 gives it |
//! | GET | `/v1/engine/runtimes` | (24) `{items: [{id, version}]}`: App Center's runtimes, which build and run an app without an image of its own (`nodejs`, `php`, …) |
//! | GET | `/v1/engine/mysql?ownerId=` | the MySQL servers and databases an app of this administrator may use, as Web Apps lists them |
//! | POST | `/v1/engine/apps/{id}/domains` | `{domain, record?}` → `{app, domains}`: as Add domain in Web Apps; `record: true` makes its record at Cloudflare too (`recordError` when that did not work) |
//! | POST | `/v1/engine/apps/{id}/domains/{domain}/check` | `{app, domains}`, after a check |
//! | POST | `/v1/engine/apps/{id}/domains/{domain}/record` | (17) `{app, domains, recordMade}`: its record at Cloudflare, for a domain the app has already; 409 `no_token` without a Cloudflare token |
//! | DELETE | `/v1/engine/apps/{id}/domains/{domain}` | `{app, domains}` |
//! | POST | `/v1/engine/apps/{id}/releases` | `{by?, commit?, kind?}` → `{release}`: a new release, `building`, with an empty folder; `by` is who it shows as made by (the package's name when left out) |
//! | GET | `/v1/engine/apps/{id}/releases/{n}` | `{release}` |
//! | DELETE | `/v1/engine/apps/{id}/releases/{n}` | `{release}`: its container stops and its files and images go; its log and its row stay. Not the live one |
//! | PUT | `/v1/engine/apps/{id}/releases/{n}/files?commit=` | a tar archive, gzip-compressed or not, at most [`host_webapps::MAX_UPLOAD`] → `{release}`: the release's files, unpacked inside it only |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/files` | `{from: "folder" \| "git", gitUrl?, gitBranch?}` → `{ok, release, error?}`: RAST copies the app's folder, or fetches a public repository (the app's own when left out), as Web Apps does |
//! | GET | `/v1/engine/apps/{id}/releases/{n}/files` | its files as a tar.gz, without what a build makes (such as `node_modules`), at most [`MAX_ARCHIVE`]. `?small=` (17): files larger than so many bytes come empty, for telling what a project is |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/plan` | (24) `{root?, config?, versions?}` → `{ok, release, plan, info, said, error?}`: what its files are and how they are built and started, as Railpack says it ([`crate::worker`]'s planner; nothing of the project runs). `root`: a folder of it; `config`: Railpack's configuration, instead of the project's `railpack.json`; `versions`: `name@version` of what the app was built with before, kept where the project asks for none |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/image` | `{ok, release, error?}`: its image from the Dockerfile in its files. (24) With `{dockerfile, ignore?, root?, target?, env?, database?, output?}` from that text: `env` and the database's variables reach the steps that ask for the secret `variables` and no layer; `output` is `image` (the default), `files` (what the last stage has is files for `pages`, in the folder `publicDir` of the answer) or `nothing` (its tests) |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/cancel` | (24) `{stopping}`: its build stops, and the step that waits for it answers so; `false` when none runs |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/build` | `{command, image?, env?, database?, tests?}` → `{ok, release, error?}`: runs `command` once in its folder; what it prints goes to its log |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/run` | `{command, image?, env?, database?, persist?, health?, port?}` → `{ok, release, error?, port?}`: starts it next to the live one, and waits until it answers (at `health`, or anything at `/`); `persist`: paths kept in `/data` between releases. (24) An app that listens on another port than `$PORT` is found there, and the answer names it in `port`: sent along with the next `run` of that release, it is asked there at once. (25) `background`: it has no pages, and is well when it keeps running; `pages: {dir, paths?, without?}`: pages that go before its server ([`deploy::Serving`]). At most [`MAX_RUNNING`] releases of an app run at once |
//! | GET, POST | `/v1/engine/apps/{id}/releases/{n}/programs` | (25) POST `{items: [{name, command}], env?, limits?}` → `{ok, release, error?, program?}`: these are the app's background programs from now on, in the place of any other release's; each runs in a container like the release's own, with its image and database, and has to stay up for a few seconds (`program` names the one that did not). GET `{items: [{name, running, restarts, code}]}` |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/pages` | `{publicDir?}` → `{ok, release, error?}`: it is pages, served from that folder of it (found as Web Apps finds it when left out) |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/check` | `{path?}` → `{running, healthy, status}`: asks it once, as the check after a start does |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/exec` | `{command, snapshot?, log?}` → `{ok, output, release}`: runs `command` in its running container; `snapshot`: a copy of `/data` is kept first; `log` (default `true`): the command and its output go to its log; (25) `apart`: the app may be deployed meanwhile, for a command at set times; `minutes`: how long it may take, 10 without it |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/stage` | `{release}`: it waits for promotion, at its staging address; the one staged before it stops |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/stop` | `{release}`: its container stops; not the live one |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/fail` | `{error}` → `{release}`: it failed, for that reason; its container stops |
//! | GET | `/v1/engine/apps/{id}/releases/{n}/log` | its log, as text |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/log` | `{text}` → `{release}`: lines of the package's own added to its log |
//! | GET | `/v1/engine/catalog` | (19) `{templates:[template]}`: curated Web App Catalog templates compiled into RAST (9Router, WordPress, Ghost, n8n, …), each with its fields, database requirement, memory recommendation and Dockerfile |
//! | GET | `/v1/engine/catalog/{id}` | (19) `{template}`: one Web App Catalog template by id (404 `unknown_template`) |
//! | POST | `/v1/engine/apps/{id}/releases/{n}/template` | (19) `{template, values?, baseUrl?}` → `{ok, release, template, image, env, secretKeys, database, healthPath, memoryMb, openPath, notes}`: validates `values`, generates server-side secrets, unpacks the template's `Dockerfile` and helper files into the release, and returns the rendered run config for the regular `image` → `run` → `live` steps |
//! | GET | `/v1/engine/apps/{id}/services` | (26) `{items: [{name, image, running, restarts, code, bytes}]}`: what runs beside the app as long as the app does, such as its database |
//! | PUT, DELETE | `/v1/engine/apps/{id}/services/{name}` | (26) PUT `{image, command?, env?, data?, ready?, limits?}` → `{ok, made?, error?}`: this runs beside the app from now on, where its containers find it by `name`; the same again changes nothing, something else takes its place and keeps its data. DELETE ends it, its data too with `?data=true` |
//! | GET, POST | `/v1/engine/apps/{id}/services/{name}/output`, `…/exec` | (26) what it printed last; `{command, minutes?}` → `{ok, output}`: a command in it |
//! | GET | `/v1/engine/apps/{id}/releases/{n}/output?lines=` | `{lines}`: what its container printed last; (25) `program=`: a background program of it |
//!
//! `env` is what the app gets, at most what Web Apps allows. With
//! `database: {server, name?}` (`account` or `server`; the name RAST gives
//! after the app when left out) RAST makes the database and a user for the
//! app that may use only it, gives the app its connection's variables after
//! the package's own (whose `${NAME}` it fills in with them), and the
//! release keeps it: making that release live again brings the same one.
//! `image` is RAST's own image with App Center's runtimes (empty), `dockerfile`
//! (made with `image`), or one of the language images Web Apps knows.
//!
//! A step that changes an app holds it while it runs: another one meanwhile
//! is 409 `busy`. A step that ran and did not work answers `ok: false` and
//! why; RAST does not mark the release failed by itself (`fail` does).
//! Asking and reading steps (`check`, `log`, `output`, the GET routes) hold
//! nothing. A step goes on to its end when the package stops waiting for its
//! answer; `GET …/releases/{n}` then tells how it went. Any other app gets 403 `not_granted`; an app this package does
//! not run, 403 `not_yours`; an unknown one, 404 `unknown_app`.

mod services;

use std::{
    collections::BTreeMap,
    ffi::{CString, OsStr, OsString},
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::ffi::{OsStrExt, OsStringExt},
    },
    path::{Path as FsPath, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Extension, Json, Router,
};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;

use super::{host_webapps, App};
use crate::{
    audit::{self, AuditLog},
    auth::AuthUser,
    db::now_ms,
    error::AppError,
    hardware::grants,
    resources::{Host, Limits, MIN_WEB_APP_MEMORY_MB},
    server_mysql::Place,
    state::AppState,
    storage::server as server_folders,
    studio::{
        self, catalog,
        containers::{self, ImageFrom, ImageOutput, Request},
        deploy, dotenv, git, images, mysql, plan, project_file, SandboxProject,
    },
};

/// The most releases of one app that run at once.
pub const MAX_RUNNING: usize = 4;
/// At most this many background programs run beside an app's server.
pub const MAX_PROGRAMS: usize = 8;
/// How many releases `GET /v1/engine/apps/{id}` lists.
const RELEASES_SHOWN: usize = 30;
/// The most a release's files weigh as RAST sends them.
pub const MAX_ARCHIVE: u64 = 512 << 20;
/// The most a package adds to a release's log at once.
const MAX_NOTE: usize = 16 * 1024;
/// The most lines `output` gives.
const MAX_LINES: u32 = 2000;
/// The most of a command's output an answer carries.
const MAX_OUTPUT: usize = 64 * 1024;
/// How long a domain's check may take before the answer goes without it.
const CHECK_WAIT: Duration = Duration::from_secs(8);

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/engine/apps", get(list_apps).post(create_app))
        .route("/v1/engine/adoptable", get(adoptable))
        .route("/v1/engine/runtimes", get(runtimes))
        .route("/v1/engine/mysql", get(mysql_servers))
        .route("/v1/engine/catalog", get(catalog_list))
        .route("/v1/engine/catalog/{id}", get(catalog_get))
        .route(
            "/v1/engine/apps/{id}",
            get(get_app).patch(change_app).delete(delete_app),
        )
        .route("/v1/engine/apps/{id}/adopt", post(adopt))
        .route("/v1/engine/apps/{id}/stop", post(stop_app))
        .route("/v1/engine/apps/{id}/live", post(make_live))
        .route("/v1/engine/apps/{id}/folder", get(folder))
        .route("/v1/engine/apps/{id}/env", get(env_files))
        .route("/v1/engine/apps/{id}/disk", get(disk))
        .route("/v1/engine/apps/{id}/limits", post(set_limits))
        .route("/v1/engine/apps/{id}/addresses", put(set_address_access))
        .route("/v1/engine/apps/{id}/domains", post(add_domain))
        .route(
            "/v1/engine/apps/{id}/domains/{domain}",
            axum::routing::delete(remove_domain),
        )
        .route(
            "/v1/engine/apps/{id}/domains/{domain}/check",
            post(check_domain),
        )
        .route(
            "/v1/engine/apps/{id}/domains/{domain}/record",
            post(domain_record),
        )
        .route("/v1/engine/apps/{id}/releases", post(new_release))
        .route(
            "/v1/engine/apps/{id}/releases/{number}",
            get(get_release).delete(delete_release),
        )
        .route(
            "/v1/engine/apps/{id}/releases/{number}/files",
            get(download_files).put(upload_files).post(copy_files),
        )
        .route(
            "/v1/engine/apps/{id}/releases/{number}/template",
            post(apply_template),
        )
        .route(
            "/v1/engine/apps/{id}/releases/{number}/image",
            post(build_image),
        )
        .route(
            "/v1/engine/apps/{id}/releases/{number}/cancel",
            post(cancel_build),
        )
        .route(
            "/v1/engine/apps/{id}/releases/{number}/plan",
            post(plan_release),
        )
        .route("/v1/engine/apps/{id}/releases/{number}/build", post(build))
        .route("/v1/engine/apps/{id}/releases/{number}/run", post(run))
        .route(
            "/v1/engine/apps/{id}/releases/{number}/programs",
            get(list_programs).post(run_programs),
        )
        .route("/v1/engine/apps/{id}/releases/{number}/pages", post(pages))
        .route("/v1/engine/apps/{id}/releases/{number}/check", post(check))
        .route("/v1/engine/apps/{id}/releases/{number}/exec", post(exec))
        .route("/v1/engine/apps/{id}/releases/{number}/stage", post(stage))
        .route(
            "/v1/engine/apps/{id}/releases/{number}/stop",
            post(stop_release),
        )
        .route(
            "/v1/engine/apps/{id}/releases/{number}/fail",
            post(fail_release),
        )
        .route(
            "/v1/engine/apps/{id}/releases/{number}/log",
            get(read_log).post(add_to_log),
        )
        .route("/v1/engine/apps/{id}/releases/{number}/output", get(output))
        .merge(services::routes())
        .route_layer(middleware::from_fn(to_the_end))
}

/// A step goes on to its end, holding the app, also when the package stops
/// waiting for the answer. Dropped with the request, it would let go of the
/// app while its build still runs in a container, and leave half a file.
async fn to_the_end(request: axum::extract::Request, next: Next) -> Response {
    match tokio::spawn(next.run(request)).await {
        Ok(response) => response,
        Err(_) => AppError::internal("the step stopped").into_response(),
    }
}

// ---------------------------------------------------------------- answers

/// Why a request was not done: the answer as it goes out.
pub struct Refusal(Box<Response>);

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        *self.0
    }
}

impl From<AppError> for Refusal {
    fn from(error: AppError) -> Self {
        Self(Box::new(error.into_response()))
    }
}

impl From<sqlx::Error> for Refusal {
    fn from(error: sqlx::Error) -> Self {
        AppError::from(error).into()
    }
}

type Answer = Result<Response, Refusal>;

fn refuse(status: StatusCode, code: &str, message: &str) -> Refusal {
    Refusal(Box::new(
        (
            status,
            Json(json!({ "error": { "code": code, "message": message } })),
        )
            .into_response(),
    ))
}

fn bad(code: &str, message: &str) -> Refusal {
    refuse(StatusCode::BAD_REQUEST, code, message)
}

fn conflict(code: &str, message: &str) -> Refusal {
    refuse(StatusCode::CONFLICT, code, message)
}

fn not_granted() -> Refusal {
    refuse(
        StatusCode::FORBIDDEN,
        "not_granted",
        "an administrator lets this app run web apps in Control Panel → Hardware → Apps",
    )
}

fn unknown_app() -> Refusal {
    refuse(
        StatusCode::NOT_FOUND,
        "unknown_app",
        "no web app has this id",
    )
}

fn not_yours() -> Refusal {
    refuse(
        StatusCode::FORBIDDEN,
        "not_yours",
        "an app package changes only the web apps it runs: make one, or adopt it",
    )
}

/// Server folders are read as root: an administrator makes an app of one
/// in Web Apps, and a package that adopts it keeps that folder. Refused
/// before any lookup, so the root helper is not asked about the path.
fn no_server_folder(folder: &str) -> Result<(), Refusal> {
    if server_folders::server_path(folder.trim()).is_some() {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "server_folder",
            "an app package makes web apps of folders in Home or a shared folder; an administrator makes one of a Server folder in Web Apps",
        ));
    }
    Ok(())
}

fn owner_inactive() -> Refusal {
    conflict(
        "owner_inactive",
        "the app's owner is no longer an active administrator",
    )
}

/// A web app as this API shows it (as host API 14 does).
async fn app_json(state: &AppState, project: &SandboxProject) -> Value {
    let names = host_webapps::owner_names(state).await;
    let owner = names.get(&project.owner_id).map(String::as_str);
    host_webapps::app_json(state, project, owner)
}

/// The answer of a step: whether it worked, and the release after it.
async fn step(
    state: &AppState,
    project: &SandboxProject,
    number: u32,
    result: Result<(), String>,
) -> Answer {
    step_with(state, project, number, result, []).await
}

/// The same, with what else the step found; nothing where that is null.
async fn step_with<const N: usize>(
    state: &AppState,
    project: &SandboxProject,
    number: u32,
    result: Result<(), String>,
    more: [(&str, Value); N],
) -> Answer {
    let release = release_of(state, project, number).await?;
    studio::changed(state, project, "engine");
    let mut answer = json!({ "ok": result.is_ok(), "release": release });
    if let Err(error) = result {
        answer["error"] = Value::String(error);
    }
    for (key, value) in more {
        if !value.is_null() {
            answer[key] = value;
        }
    }
    Ok(Json(answer).into_response())
}

// ---------------------------------------------------------------- checks

/// The app may use these routes: its manifest asks, and an administrator
/// allowed it. Asked at every request, so taking the grant back holds at
/// the next one.
async fn allowed(state: &AppState, app: &App) -> Result<(), Refusal> {
    if !crate::api::hardware::declares_engine(app) {
        return Err(not_granted());
    }
    match grants::engine_allowed(&state.db, &app.app_id, &app.package_id).await {
        Ok(true) => Ok(()),
        Ok(false) => Err(not_granted()),
        Err(error) => Err(error.into()),
    }
}

/// One of the apps this package runs.
async fn engine_app(state: &AppState, app: &App, id: &str) -> Result<SandboxProject, Refusal> {
    allowed(state, app).await?;
    let project = studio::get_project(&state.db, id)
        .await?
        .ok_or_else(unknown_app)?;
    if project.run_by != app.app_id {
        return Err(not_yours());
    }
    Ok(project)
}

/// The owner, while an active administrator.
async fn owner_of(state: &AppState, project: &SandboxProject) -> Result<AuthUser, Refusal> {
    active_admin(state, project.owner_id)
        .await?
        .ok_or_else(owner_inactive)
}

/// The account, when it is an active administrator.
async fn active_admin(state: &AppState, id: i64) -> Result<Option<AuthUser>, Refusal> {
    match studio::load_owner(&state.db, id).await {
        Ok(user) => Ok(Some(user)),
        Err(AppError::Forbidden(_) | AppError::NotFound(_)) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// Held while a step changes the app, which is still as it was looked up:
/// an administrator may have taken it back, or removed it, meanwhile.
async fn hold(state: &AppState, project: &SandboxProject) -> Result<deploy::Busy, Refusal> {
    let busy = state.studio.hold(&project.id).map_err(|_| {
        conflict(
            "busy",
            "the app is in the middle of another step; try again when it is done",
        )
    })?;
    match deploy::runs_it(&state.db, &project.id).await? {
        Some(by) if by == project.run_by => Ok(busy),
        Some(_) => Err(not_yours()),
        None => Err(unknown_app()),
    }
}

async fn release_of(
    state: &AppState,
    project: &SandboxProject,
    number: u32,
) -> Result<deploy::Release, Refusal> {
    deploy::release(&state.db, &project.id, number)
        .await?
        .ok_or_else(|| {
            refuse(
                StatusCode::NOT_FOUND,
                "unknown_release",
                "this web app has no release with this number",
            )
        })
}

/// The release's own folder, and the one with its files in it.
fn folders(state: &AppState, project: &SandboxProject, number: u32) -> (PathBuf, PathBuf) {
    let folder = containers::release_dir(&state.config.data_dir, &project.id, number);
    let files = folder.join("app");
    (folder, files)
}

fn has_files(files: &FsPath) -> bool {
    std::fs::read_dir(files).is_ok_and(|mut entries| entries.next().is_some())
}

/// A release that a step may still make or change: it has not failed and
/// its files are kept.
fn usable(release: &deploy::Release) -> Result<(), Refusal> {
    if release.state == "failed" {
        return Err(conflict("failed", "this release failed; make a new one"));
    }
    if !release.files {
        return Err(conflict(
            "no_files",
            "this release's files are no longer kept; make a new one",
        ));
    }
    Ok(())
}

/// Whether its pages were found since its files last changed. A release that
/// is being made counts as pages in the table before anyone said so: one
/// that is a server, and never ran, must not be served as files.
fn pages_found(release: &deploy::Release) -> bool {
    release.mode == "static" && (release.state != "building" || release.stage == "check")
}

/// A release that has its files, for a step that needs them.
fn with_files(state: &AppState, project: &SandboxProject, number: u32) -> Result<(), Refusal> {
    let (_, files) = folders(state, project, number);
    if has_files(&files) {
        Ok(())
    } else {
        Err(conflict(
            "no_files",
            "this release has no files yet: send them, or copy the app's folder",
        ))
    }
}

fn clean_image(image: &str) -> Result<String, Refusal> {
    let image = image.trim();
    if image.is_empty() || image == plan::DOCKERFILE || plan::LANGUAGE_IMAGES.contains(&image) {
        Ok(image.to_string())
    } else {
        Err(bad(
            "bad_image",
            "the image is RAST's own (empty), dockerfile, or one of the language images Web Apps knows",
        ))
    }
}

fn clean_command(command: &str, needed: bool) -> Result<String, Refusal> {
    let command = studio::clean_command(command)
        .map_err(|_| bad("bad_command", "this command cannot be used"))?;
    if needed && command.is_empty() {
        return Err(bad("bad_command", "say which command to run"));
    }
    Ok(command)
}

fn check_env(env: &BTreeMap<String, String>) -> Result<(), Refusal> {
    containers::check_env(env).map_err(|message| bad("bad_env", &message))
}

/// What the package says about a release's database.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DatabaseInput {
    server: Place,
    #[serde(default)]
    name: String,
}

fn database_name(project: &SandboxProject, input: &DatabaseInput) -> Result<String, Refusal> {
    let name = studio::clean_database(&input.name)
        .map_err(|error| bad("bad_database", &error.public_message()))?;
    Ok(if name.is_empty() {
        mysql::database_name(&project.slug)
    } else {
        name
    })
}

/// The database ready for the release, which keeps it.
async fn database_for(
    state: &AppState,
    project: &SandboxProject,
    number: u32,
    wanted: Option<(Place, String)>,
) -> Result<Option<mysql::Database>, String> {
    let Some((place, name)) = wanted else {
        return Ok(None);
    };
    deploy::set_stage(state, &project.id, number, "database").await;
    let ready = mysql::prepare(state, project, place, &name).await?;
    deploy::keep_database(state, project, number, &ready)
        .await
        .map_err(|error| error.public_message())?;
    Ok(Some(ready))
}

/// The package's variables, then the database's: its `${NAME}` filled in
/// from those, and their names given where it has none of its own.
fn with_database(
    state: &AppState,
    env: BTreeMap<String, String>,
    database: Option<&mysql::Database>,
) -> Result<BTreeMap<String, String>, String> {
    let Some(database) = database else {
        return Ok(env);
    };
    let given = mysql::given(state, database).map_err(|error| error.public_message())?;
    let mut env = if env.values().any(|value| value.contains("${")) {
        dotenv::filled(&env, &given, "")
    } else {
        env
    };
    for (name, value) in given {
        env.entry(name).or_insert(value);
    }
    Ok(env)
}

/// Note what a package did to an app in the audit log, as the owner's (or
/// as the administrator's it names).
async fn record(
    state: &AppState,
    project: &SandboxProject,
    actor: Option<&AuthUser>,
    action: &str,
    detail: String,
) {
    let mut entry = AuditLog::new(action)
        .object("webapp", project.name.clone())
        .detail(detail)
        .success();
    match actor {
        Some(actor) => entry = entry.actor(actor),
        None => {
            if let Ok(owner) = studio::load_owner(&state.db, project.owner_id).await {
                entry = entry.actor(&owner);
            }
        }
    }
    audit::record_with_events(&state.db, &state.events, entry).await;
}

/// Text from a package for RAST's own records: printable, newlines kept.
fn plain(text: &str, max: usize) -> String {
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].trim_end().to_string()
}

// ---------------------------------------------------------------- apps

async fn list_apps(State(state): State<AppState>, Extension(app): Extension<Arc<App>>) -> Answer {
    allowed(&state, &app).await?;
    let rows = sqlx::query("SELECT * FROM sandbox_projects WHERE run_by = ? ORDER BY name, id")
        .bind(&app.app_id)
        .fetch_all(&state.db)
        .await?;
    let names = host_webapps::owner_names(&state).await;
    let apps: Vec<Value> = rows
        .iter()
        .map(studio::row_to_project)
        .map(|project| {
            let owner = names.get(&project.owner_id).map(String::as_str);
            host_webapps::app_json(&state, &project, owner)
        })
        .collect();
    Ok(Json(json!({ "apps": apps })).into_response())
}

/// GET /v1/engine/runtimes: what App Center brings to apps without an image
/// of their own.
async fn runtimes(State(state): State<AppState>, Extension(app): Extension<Arc<App>>) -> Answer {
    allowed(&state, &app).await?;
    let installed: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, default_version FROM packages
         WHERE type = 'runtime' AND default_version IS NOT NULL ORDER BY id",
    )
    .fetch_all(&state.db)
    .await?;
    let items: Vec<Value> = installed
        .into_iter()
        .map(|(id, version)| json!({ "id": id, "version": version }))
        .collect();
    Ok(Json(json!({ "items": items })).into_response())
}

/// Whether this package may adopt the app: Web Apps runs it, or a package
/// that is gone did.
fn adoptable_by(state: &AppState, project: &SandboxProject, app: &App) -> bool {
    project.run_by != app.app_id
        && (project.in_web_apps() || state.apps.get(&project.run_by).is_none())
}

async fn adoptable(State(state): State<AppState>, Extension(app): Extension<Arc<App>>) -> Answer {
    allowed(&state, &app).await?;
    let rows = sqlx::query("SELECT * FROM sandbox_projects ORDER BY name, id")
        .fetch_all(&state.db)
        .await?;
    let names = host_webapps::owner_names(&state).await;
    let apps: Vec<Value> = rows
        .iter()
        .map(studio::row_to_project)
        .filter(|project| adoptable_by(&state, project, &app))
        .map(|project| {
            let owner = names.get(&project.owner_id).map(String::as_str);
            host_webapps::app_json(&state, &project, owner)
        })
        .collect();
    Ok(Json(json!({ "apps": apps })).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateInput {
    name: String,
    owner_id: i64,
    slug: Option<String>,
    visibility: Option<String>,
    #[serde(default)]
    folder: String,
    git_url: Option<String>,
    git_branch: Option<String>,
}

async fn create_app(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Json(input): Json<CreateInput>,
) -> Answer {
    allowed(&state, &app).await?;
    no_server_folder(&input.folder)?;
    let owner = active_admin(&state, input.owner_id).await?.ok_or_else(|| {
        bad(
            "bad_owner",
            "a web app's owner is an active administrator: give their user id",
        )
    })?;
    let input = studio::CreateProjectInput {
        name: input.name,
        slug: input.slug,
        folder: input.folder,
        git_url: input.git_url,
        git_branch: input.git_branch,
        mode: None,
        build_command: None,
        command: None,
        public_dir: None,
        visibility: input.visibility,
        env: BTreeMap::new(),
        mysql: false,
        mysql_server: Place::default(),
        mysql_database: String::new(),
        // Without a folder and a repository, the package sends the files.
        bare: true,
    };
    // Its folder is one the owner may read, as when they make it in Web Apps.
    let project = studio::create_project(&state, &owner, input).await?;
    sqlx::query("UPDATE sandbox_projects SET run_by = ?, made_by = ? WHERE id = ?")
        .bind(&app.app_id)
        .bind(&app.app_id)
        .bind(&project.id)
        .execute(&state.db)
        .await?;
    let project = studio::get_project(&state.db, &project.id)
        .await?
        .ok_or_else(unknown_app)?;
    record(
        &state,
        &project,
        Some(&owner),
        "webapp.create",
        format!("made by the app {}", app.name),
    )
    .await;
    studio::changed(&state, &project, "created");
    Ok(Json(json!({ "app": app_json(&state, &project).await })).into_response())
}

async fn get_app(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let releases = deploy::releases(&state.db, &project.id).await?;
    let domains = studio::domains::of_project(&state.db, &project.id).await?;
    let now = as_it_runs(&state, &project, &releases).await?;
    Ok(Json(json!({
        "app": app_json(&state, &project).await,
        "releases": releases.into_iter().take(RELEASES_SHOWN).collect::<Vec<_>>(),
        "domains": domains,
        "now": now,
    }))
    .into_response())
}

/// What RAST alone knows of the app as it runs (`now` of `GET
/// /v1/engine/apps/{id}`).
async fn as_it_runs(
    state: &AppState,
    project: &SandboxProject,
    releases: &[deploy::Release],
) -> Result<Value, Refusal> {
    let live = releases
        .iter()
        .find(|one| project.deployed && project.live_release == Some(one.number));
    let running = match live {
        Some(_) if project.stopped => None,
        Some(one) if one.mode == "server" => {
            Some(state.studio.port(&project.id, one.number).await.is_some())
        }
        Some(_) => Some(true),
        None => None,
    };
    let programs: Vec<Value> = match live.filter(|_| !project.stopped) {
        Some(one) => state.studio.programs(&project.id, one.number).await,
        None => Vec::new(),
    }
    .into_iter()
    .map(|(name, running)| json!({ "name": name, "running": running }))
    .collect();
    let database = mysql::find(&state.db, live.and_then(|one| one.database_id)).await?;
    let base = studio::domains::base_name(state, &project.slug).await;
    let opens = base.as_ref().filter(|base| base.opens());
    let staging_url = releases.iter().find(|one| one.state == "staged").map(|_| {
        opens
            .and_then(studio::domains::BaseName::staging_url)
            .unwrap_or_else(|| format!("/api/studio/projects/{}/staging/", project.id))
    });
    Ok(json!({
        "running": running,
        "programs": programs,
        "previewUrl": format!("/api/studio/projects/{}/preview/", project.id),
        "stagingUrl": staging_url,
        "base": base,
        "baseUrl": opens.map(|base| format!("https://{}/", base.domain)),
        "database": database.as_ref().map(mysql::Shown::from),
        "host": Host::read(),
        "addressAccess": studio::domains::address_access(&state.db, &project.id).await,
    }))
}

/// GET …/env: what the app gets besides the package's variables.
async fn env_files(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let live = match project.live_release {
        Some(number) => deploy::release(&state.db, &project.id, number).await?,
        None => None,
    };
    let database = mysql::find(&state.db, live.and_then(|one| one.database_id)).await?;
    let given = match &database {
        Some(database) => mysql::given(&state, database)?,
        None => BTreeMap::new(),
    };
    let files = dotenv::of_app(&state, &project).await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "given": given, "files": files })),
    )
        .into_response())
}

/// GET …/disk: what its releases and data use, and its images.
async fn disk(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let request = Request::ImageSizes {
        app: project.id.clone(),
    };
    let (bytes, images) = tokio::join!(
        deploy::disk_used(&state, &project.id),
        state.studio.client.call(&request)
    );
    // A helper that is away says nothing about the images.
    let images = images.map_or(Value::Null, |mut sizes| sizes["bytes"].take());
    Ok(Json(json!({ "bytes": bytes, "images": images })).into_response())
}

fn check_app_limits(limits: Limits, host: Host) -> Result<Limits, Refusal> {
    let max_mb = host.memory_mb.max(MIN_WEB_APP_MEMORY_MB);
    if let Some(mb) = limits.memory_mb {
        if !(MIN_WEB_APP_MEMORY_MB..=max_mb).contains(&mb) {
            return Err(bad(
                "bad_limits",
                &format!(
                    "memory limit must be between {MIN_WEB_APP_MEMORY_MB} MB and {max_mb} MB, or no limit"
                ),
            ));
        }
    }
    let max_cpus = host.cpus.max(1);
    if let Some(cpus) = limits.cpus {
        if !(1..=max_cpus).contains(&cpus) {
            return Err(bad(
                "bad_limits",
                &format!("CPU limit must be between 1 and {max_cpus} cores, or no limit"),
            ));
        }
    }
    Ok(limits)
}

/// POST …/limits: apply memory and CPU limits to any running release
/// container(s) of this app right away (`{memoryMb, cpus}`; null = no limit).
async fn set_limits(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<Limits>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let host = Host::read();
    let limits = check_app_limits(input, host)?;
    owner_of(&state, &project).await?;
    let running = state.studio.running_releases(&project.id).await;
    let mut applied_running = false;
    let mut memory_mode = "now".to_string();
    for number in running {
        let request = Request::Resize {
            app: project.id.clone(),
            release: number,
            limits,
        };
        let reply = state
            .studio
            .client
            .call(&request)
            .await
            .map_err(|refused| refuse(StatusCode::BAD_GATEWAY, &refused.code, &refused.message))?;
        if reply["running"] == Value::Bool(true) {
            applied_running = true;
        }
        if reply["memory"].as_str() == Some("next-start") {
            memory_mode = "next-start".to_string();
        }
    }
    record(&state, &project, None, "webapp.limits", limits.describe()).await;
    studio::changed(&state, &project, "limits");
    Ok(Json(json!({
        "ok": true,
        "limits": limits,
        "host": host,
        "applied": {
            "running": applied_running,
            "memory": memory_mode,
        },
    }))
    .into_response())
}

/// PUT …/addresses: toggle public access independently per address
/// (`{path?, base?, domain?, public?}`).
async fn set_address_access(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
    Json(patch): Json<studio::domains::AddressAccessPatch>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    owner_of(&state, &project).await?;
    let updated = studio::domains::set_address_access(&state.db, &project.id, patch).await?;
    record(
        &state,
        &project,
        None,
        "webapp.addresses",
        format!(
            "path={}, base={}, disabled={}",
            updated.path,
            updated.base,
            updated.disabled_domains.join(",")
        ),
    )
    .await;
    studio::changed(&state, &project, "domains");
    Ok(Json(json!({ "addressAccess": updated })).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeInput {
    name: Option<String>,
    slug: Option<String>,
    visibility: Option<String>,
    folder: Option<String>,
    git_url: Option<String>,
    git_branch: Option<String>,
}

async fn change_app(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<ChangeInput>,
) -> Answer {
    let mut project = engine_app(&state, &app, &id).await?;
    let _busy = hold(&state, &project).await?;
    if let Some(name) = input.name {
        let name = name.trim();
        if name.is_empty() || name.len() > 80 {
            return Err(bad("bad_name", "a web app's name is 1-80 characters"));
        }
        project.name = name.to_string();
    }
    if let Some(slug) = input.slug {
        let slug = studio::clean_slug(&slug)?;
        if slug != project.slug {
            if studio::get_project_by_slug(&state.db, &slug)
                .await?
                .is_some()
            {
                return Err(conflict(
                    "slug_taken",
                    &format!("another web app has the address /app/{slug}/"),
                ));
            }
            project.slug = slug;
        }
    }
    if let Some(visibility) = input.visibility {
        project.visibility = studio::validate_visibility(&visibility)?.to_string();
    }
    if let Some(folder) = input.folder {
        // The same folder again stays, also a Server folder an
        // administrator chose before the package adopted the app.
        let folder = folder.trim();
        if folder != project.folder {
            project.folder = match folder {
                "" => String::new(),
                folder => {
                    no_server_folder(folder)?;
                    let owner = owner_of(&state, &project).await?;
                    studio::project_folder(&state, &owner, folder).await?
                }
            };
        }
    }
    if let Some(url) = input.git_url {
        project.git_url = match url.trim() {
            "" => String::new(),
            url => git::clean_url(url)?,
        };
    }
    if let Some(branch) = input.git_branch {
        project.git_branch = match branch.trim() {
            "" => String::new(),
            branch => git::clean_branch(branch)?,
        };
    }
    if !project.git_url.is_empty() && project.git_branch.is_empty() {
        project.git_branch = "main".to_string();
    }
    let changed = sqlx::query(
        "UPDATE sandbox_projects SET name = ?, slug = ?, visibility = ?, folder = ?, git_url = ?,
                git_branch = ?, updated_at = ?
         WHERE id = ?",
    )
    .bind(&project.name)
    .bind(&project.slug)
    .bind(&project.visibility)
    .bind(&project.folder)
    .bind(&project.git_url)
    .bind(&project.git_branch)
    .bind(now_ms())
    .bind(&project.id)
    .execute(&state.db)
    .await;
    if let Err(error) = changed {
        if error
            .as_database_error()
            .is_some_and(|e| e.is_unique_violation())
        {
            return Err(conflict(
                "slug_taken",
                &format!("another web app has the address /app/{}/", project.slug),
            ));
        }
        return Err(error.into());
    }
    let project = studio::get_project(&state.db, &project.id)
        .await?
        .ok_or_else(unknown_app)?;
    studio::changed(&state, &project, "updated");
    Ok(Json(json!({ "app": app_json(&state, &project).await })).into_response())
}

async fn delete_app(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    match deploy::remove(&state, &project).await {
        Ok(()) => {}
        Err(AppError::Conflict(message)) => return Err(conflict("busy", &message)),
        Err(error) => return Err(error.into()),
    }
    studio::domains::clear_address_access(&state.db, &project.id).await;
    record(
        &state,
        &project,
        None,
        "webapp.delete",
        format!("removed by the app {}", app.name),
    )
    .await;
    Ok(Json(json!({ "deleted": true })).into_response())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdoptInput {
    /// The administrator who asked for it.
    by: Option<i64>,
}

async fn adopt(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Answer {
    allowed(&state, &app).await?;
    let input: AdoptInput = if body.iter().all(u8::is_ascii_whitespace) {
        AdoptInput::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| bad("bad_request", "send {by?}"))?
    };
    let project = studio::get_project(&state.db, &id)
        .await?
        .ok_or_else(unknown_app)?;
    if project.run_by != app.app_id && !adoptable_by(&state, &project, &app) {
        let name = state
            .apps
            .get(&project.run_by)
            .map_or_else(|| project.run_by.clone(), |other| other.name.clone());
        return Err(conflict(
            "run_by_other",
            &format!("{name} runs this app; it is adopted once that package is uninstalled"),
        ));
    }
    let by = match input.by {
        Some(id) => Some(active_admin(&state, id).await?.ok_or_else(|| {
            bad(
                "bad_user",
                "an app is adopted for an active administrator: give their user id",
            )
        })?),
        None => None,
    };
    let busy = hold(&state, &project).await?;
    let was = project.run_by.clone();
    let taken = sqlx::query(
        "UPDATE sandbox_projects SET run_by = ?, files_from = '', updated_at = ?
         WHERE id = ? AND run_by = ?",
    )
    .bind(&app.app_id)
    .bind(now_ms())
    .bind(&project.id)
    .bind(&was)
    .execute(&state.db)
    .await?;
    if taken.rows_affected() == 0 {
        return Err(conflict(
            "busy",
            "the app changed meanwhile; look at it again",
        ));
    }
    if was != app.app_id {
        deploy::end_unfinished(
            &state,
            &project,
            &format!("{} took the app over before this was done", app.name),
        )
        .await;
    }
    drop(busy);
    let project = studio::get_project(&state.db, &project.id)
        .await?
        .ok_or_else(unknown_app)?;
    let variables = deploy::own_env(&state, &project)?;
    if was != app.app_id {
        let from = if was.is_empty() {
            "Web Apps".to_string()
        } else {
            was
        };
        record(
            &state,
            &project,
            by.as_ref(),
            "webapp.adopt",
            format!("{} runs it from now on, instead of {from}", app.name),
        )
        .await;
        studio::changed(&state, &project, "adopted");
    }
    let database = project
        .mysql
        .then(|| json!({ "server": project.mysql_server, "name": project.mysql_database }));
    Ok(Json(json!({
        "app": app_json(&state, &project).await,
        "settings": {
            "mode": project.mode,
            "buildCommand": project.build_command,
            "command": project.command,
            "publicDir": project.public_dir,
            "testCommand": project.test_command,
            "healthPath": project.health_path,
            "beforeLive": project.before_live,
            "persist": project.persist_paths(),
            "promote": project.promote,
            "folder": (!project.folder.is_empty()).then_some(project.folder.as_str()),
            "gitUrl": (!project.git_url.is_empty()).then_some(project.git_url.as_str()),
            "gitBranch": (!project.git_url.is_empty()).then_some(project.git_branch.as_str()),
            "database": database,
        },
        "variables": variables,
    }))
    .into_response())
}

async fn stop_app(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    match deploy::stop(&state, &project).await {
        Ok(()) => {}
        Err(AppError::Conflict(message)) => return Err(conflict("busy", &message)),
        Err(error) => return Err(error.into()),
    }
    record(
        &state,
        &project,
        None,
        "webapp.stop",
        format!("stopped by the app {}", app.name),
    )
    .await;
    let project = studio::get_project(&state.db, &project.id)
        .await?
        .ok_or_else(unknown_app)?;
    Ok(Json(json!({ "app": app_json(&state, &project).await })).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LiveInput {
    release: u32,
    others: Option<String>,
}

async fn make_live(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<LiveInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let keep = match input.others.as_deref() {
        None | Some("stop") => false,
        Some("keep") => true,
        Some(_) => return Err(bad("bad_others", "others is stop or keep")),
    };
    let busy = hold(&state, &project).await?;
    owner_of(&state, &project).await?;
    let number = input.release;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    with_files(&state, &project, number)?;
    let how = match release.mode.as_str() {
        "static" if pages_found(&release) => deploy::Live::Now,
        "server" => {
            if state.studio.port_again(&project.id, number).await.is_none() {
                return Err(conflict(
                    "not_running",
                    "this release is not running: run it first",
                ));
            }
            if keep {
                deploy::Live::Watched
            } else {
                deploy::Live::Server
            }
        }
        _ => {
            return Err(conflict(
                "not_ready",
                "run this release, or say where its pages are, before it goes live",
            ))
        }
    };
    deploy::go_live(&state, &project.id, number, how)
        .await
        .map_err(|error| conflict("not_live", &error))?;
    drop(busy);
    record(
        &state,
        &project,
        None,
        "webapp.deploy",
        format!("release {number} live, by the app {}", app.name),
    )
    .await;
    studio::changed(&state, &project, "deployed");
    let project = studio::get_project(&state.db, &project.id)
        .await?
        .ok_or_else(unknown_app)?;
    Ok(Json(json!({ "app": app_json(&state, &project).await })).into_response())
}

async fn folder(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    Ok(host_webapps::fingerprint_answer(&state, &project).await)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MysqlQuery {
    owner_id: i64,
}

async fn mysql_servers(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Query(query): Query<MysqlQuery>,
) -> Answer {
    allowed(&state, &app).await?;
    let owner = active_admin(&state, query.owner_id)
        .await?
        .ok_or_else(|| bad("bad_owner", "give the user id of an active administrator"))?;
    Ok(
        Json(crate::api::studio::mysql_choices(&state, &owner.username, &owner).await)
            .into_response(),
    )
}

// ---------------------------------------------------------------- domains

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DomainInput {
    domain: String,
    #[serde(default)]
    record: bool,
}

async fn domains_answer(state: &AppState, project: &SandboxProject, extra: Value) -> Answer {
    let project = studio::get_project(&state.db, &project.id)
        .await?
        .ok_or_else(unknown_app)?;
    let domains = studio::domains::of_project(&state.db, &project.id).await?;
    let mut answer = json!({
        "app": app_json(state, &project).await,
        "domains": domains,
    });
    if let (Some(answer), Value::Object(extra)) = (answer.as_object_mut(), extra) {
        answer.extend(extra);
    }
    Ok(Json(answer).into_response())
}

/// Check the domain now; a check that takes long goes on by itself.
async fn check_now(
    state: &AppState,
    project: &SandboxProject,
    domain: &str,
) -> Result<(), Refusal> {
    let check = {
        let (state, project, domain) = (state.clone(), project.clone(), domain.to_string());
        tokio::spawn(async move { studio::domains::check(&state, &project, &domain).await })
    };
    if let Ok(done) = tokio::time::timeout(CHECK_WAIT, check).await {
        done.map_err(|_| AppError::internal("the domain's check stopped"))??;
    }
    Ok(())
}

async fn add_domain(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
    Json(input): Json<DomainInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    owner_of(&state, &project).await?;
    let domain = studio::domains::add(&state, &project, &input.domain).await?;
    record(
        &state,
        &project,
        None,
        "webapp.domain.add",
        format!("{domain}, by the app {}", app.name),
    )
    .await;
    let mut extra = json!({});
    if input.record && studio::cloudflare::has_token(&state).await {
        // The domain is the app's either way; what went wrong is said.
        match studio::cloudflare::make_record(&state, &domain).await {
            Ok(made) => extra["recordMade"] = json!(made == studio::cloudflare::Made::Added),
            Err(error) => extra["recordError"] = json!(error.public_message()),
        }
    }
    studio::domains::check_soon(&state, &project, &domain);
    check_now(&state, &project, &domain).await?;
    studio::changed(&state, &project, "domain");
    domains_answer(&state, &project, extra).await
}

async fn check_domain(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, domain)): Path<(String, String)>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    check_now(&state, &project, &domain).await?;
    domains_answer(&state, &project, json!({})).await
}

/// POST …/domains/{domain}/record: its record at Cloudflare, also for a
/// domain added before RAST had a token.
async fn domain_record(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, domain)): Path<(String, String)>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    owner_of(&state, &project).await?;
    let its_own = studio::domains::of_project(&state.db, &project.id)
        .await?
        .iter()
        .any(|one| one.domain == domain);
    if !its_own {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            "unknown_domain",
            "this app has no such domain",
        ));
    }
    if !studio::cloudflare::has_token(&state).await {
        return Err(conflict(
            "no_token",
            "RAST has no Cloudflare API token yet: an administrator adds one under Domains",
        ));
    }
    let made = studio::cloudflare::make_record(&state, &domain).await?;
    record(
        &state,
        &project,
        None,
        "webapp.domain.cloudflare",
        format!("{domain}, by the app {}", app.name),
    )
    .await;
    studio::domains::check_soon(&state, &project, &domain);
    check_now(&state, &project, &domain).await?;
    studio::changed(&state, &project, "domain");
    let extra = json!({ "recordMade": made == studio::cloudflare::Made::Added });
    domains_answer(&state, &project, extra).await
}

async fn remove_domain(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, domain)): Path<(String, String)>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    studio::domains::remove(&state, &project, &domain).await?;
    record(
        &state,
        &project,
        None,
        "webapp.domain.remove",
        format!("{domain}, by the app {}", app.name),
    )
    .await;
    studio::changed(&state, &project, "domain");
    domains_answer(&state, &project, json!({})).await
}

// ---------------------------------------------------------------- releases

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseInput {
    by: Option<String>,
    commit: Option<String>,
    kind: Option<String>,
}

async fn new_release(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
    body: axum::body::Bytes,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let input: ReleaseInput = if body.iter().all(u8::is_ascii_whitespace) {
        ReleaseInput::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|_| bad("bad_request", "send {by?, commit?, kind?}"))?
    };
    let by = match input.by.as_deref().map(|by| plain(by, 80)) {
        Some(by) if !by.is_empty() => by.replace(['\n', '\t'], " "),
        _ => app.name.clone(),
    };
    let commit = match input.commit.as_deref().map(str::trim) {
        None | Some("") => String::new(),
        Some(commit) if git::is_commit(commit) => commit.to_string(),
        Some(_) => return Err(bad("bad_commit", "give the commit as Git names it")),
    };
    let kind = plain(input.kind.as_deref().unwrap_or_default(), 60).replace(['\n', '\t'], " ");
    let busy = hold(&state, &project).await?;
    owner_of(&state, &project).await?;
    let number: i64 = sqlx::query_scalar(
        "INSERT INTO web_app_releases (project_id, number, state, stage, created_by, created_at,
                git_commit, kind)
         SELECT ?1, COALESCE(MAX(number), 0) + 1, 'building', 'copy', ?2, ?3, ?4, ?5
         FROM web_app_releases WHERE project_id = ?1
         RETURNING number",
    )
    .bind(&project.id)
    .bind(&by)
    .bind(now_ms())
    .bind(&commit)
    .bind(&kind)
    .fetch_one(&state.db)
    .await?;
    let number = u32::try_from(number).map_err(|_| AppError::internal("too many releases"))?;
    let base = containers::app_dir(&state.config.data_dir, &project.id);
    let (folder, _) = folders(&state, &project, number);
    let made = tokio::task::spawn_blocking(move || -> io::Result<()> {
        use std::os::unix::fs::DirBuilderExt;
        for dir in [&folder, &base.join("data"), &base.join("cache")] {
            // The Docker worker (RAST's group) looks at them, no one else.
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o750)
                .create(dir)?;
        }
        Ok(())
    })
    .await
    .map_err(|e| AppError::internal(e.to_string()))?;
    if let Err(error) = made {
        let message = format!("cannot make the release's folder: {error}");
        let _ = sqlx::query(
            "UPDATE web_app_releases SET state = 'failed', error = ?, finished_at = ?
             WHERE project_id = ? AND number = ?",
        )
        .bind(&message)
        .bind(now_ms())
        .bind(&project.id)
        .bind(number)
        .execute(&state.db)
        .await;
        return Err(AppError::internal(message).into());
    }
    drop(busy);
    studio::changed(&state, &project, "deploying");
    let release = release_of(&state, &project, number).await?;
    Ok(Json(json!({ "release": release })).into_response())
}

async fn get_release(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let release = release_of(&state, &project, number).await?;
    Ok(Json(json!({ "release": release })).into_response())
}

async fn delete_release(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let busy = hold(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    if project.live_release == Some(number) && project.deployed {
        return Err(conflict(
            "is_live",
            "this release is live: make another one live first",
        ));
    }
    stop_container(&state, &project, number).await;
    let (folder, files) = folders(&state, &project, number);
    let removed = tokio::task::spawn_blocking(move || -> io::Result<()> {
        for gone in [files, folder.join("source")] {
            match std::fs::remove_dir_all(&gone) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| AppError::internal(e.to_string()))?;
    removed.map_err(|error| AppError::internal(format!("cannot remove its files: {error}")))?;
    if release.image == plan::DOCKERFILE {
        deploy::drop_images(&state, &project.id, Some(number)).await;
    }
    sqlx::query(
        "UPDATE web_app_releases SET files = 0,
                state = CASE WHEN state = 'building' THEN 'failed' ELSE state END,
                error = CASE WHEN state = 'building' THEN 'removed before it was done' ELSE error END,
                finished_at = COALESCE(finished_at, ?)
         WHERE project_id = ? AND number = ?",
    )
    .bind(now_ms())
    .bind(&project.id)
    .bind(number)
    .execute(&state.db)
    .await?;
    drop(busy);
    studio::changed(&state, &project, "release");
    let release = release_of(&state, &project, number).await?;
    Ok(Json(json!({ "release": release })).into_response())
}

async fn stop_container(state: &AppState, project: &SandboxProject, number: u32) {
    let request = Request::Stop {
        app: project.id.clone(),
        release: Some(number),
        except: None,
        parts: false,
    };
    if let Err(error) = state.studio.client.call(&request).await {
        if error.code != "off" {
            tracing::warn!(project = %project.id, release = number, %error, "cannot stop a web app's release");
        }
    }
    state.studio.forget();
}

#[derive(Debug, Deserialize)]
struct CommitQuery {
    commit: Option<String>,
}

/// PUT …/files: the release's files from the package, as a tar archive.
async fn upload_files(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Query(query): Query<CommitQuery>,
    body: Body,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let commit = match query.commit.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(commit) if git::is_commit(commit) => Some(commit.to_string()),
        Some(_) => return Err(bad("bad_commit", "give the commit as Git names it")),
    };
    let busy = hold(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    if release.state != "building" {
        return Err(conflict(
            "not_building",
            "files go only to a release that is being made",
        ));
    }
    let (folder, files) = folders(&state, &project, number);
    if has_files(&files) {
        return Err(conflict("has_files", "this release has its files already"));
    }
    deploy::set_stage(&state, &project.id, number, "copy").await;
    let part = folder.join(format!(".upload.{}", uuid::Uuid::new_v4().simple()));
    let received = receive(body, &part).await;
    if let Err(refusal) = received {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(refusal);
    }
    let (source, into) = (folder.join("source"), files.clone());
    let tar = part.clone();
    let unpacked = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let _ = std::fs::remove_dir_all(&source);
        let unpacked = deploy::unpack_handover(&tar, &source);
        let _ = std::fs::remove_file(&tar);
        let copied = unpacked.and_then(|()| deploy::copy_tree(&source, &into));
        let _ = std::fs::remove_dir_all(&source);
        copied
    })
    .await
    .map_err(|e| AppError::internal(e.to_string()))?;
    let result = match unpacked {
        Ok(()) => {
            if let Some(commit) = &commit {
                sqlx::query(
                    "UPDATE web_app_releases SET git_commit = ? WHERE project_id = ? AND number = ?",
                )
                .bind(commit)
                .bind(&project.id)
                .bind(number)
                .execute(&state.db)
                .await?;
            }
            let at = commit.map(|c| format!(" at {c}")).unwrap_or_default();
            deploy::note(
                &folder,
                &format!("== RAST: source ==\nfiles{at}, sent by {}", app.name),
            );
            Ok(())
        }
        Err(error) => {
            let _ = tokio::fs::remove_dir_all(&files).await;
            Err(format!("cannot unpack the files: {error}"))
        }
    };
    drop(busy);
    if let Err(error) = &result {
        // A request the archive was wrong in: said as one.
        return Err(bad("bad_archive", error));
    }
    step(&state, &project, number, result).await
}

/// Keep the body in `part`, at most [`host_webapps::MAX_UPLOAD`].
async fn receive(body: Body, part: &FsPath) -> Result<(), Refusal> {
    let mut file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(part)
        .await
        .map_err(|error| AppError::internal(format!("cannot keep the files: {error}")))?;
    let mut size = 0u64;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|_| bad("upload_broken", "the upload stopped"))?;
        size += chunk.len() as u64;
        if size > host_webapps::MAX_UPLOAD {
            return Err(refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                "an app's files are at most 1 GiB as they are sent",
            ));
        }
        file.write_all(&chunk)
            .await
            .map_err(|error| AppError::internal(format!("cannot keep the files: {error}")))?;
    }
    file.flush()
        .await
        .map_err(|error| AppError::internal(format!("cannot keep the files: {error}")))?;
    if size == 0 {
        return Err(bad("empty", "the archive is empty"));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CopyInput {
    from: String,
    git_url: Option<String>,
    git_branch: Option<String>,
}

/// POST …/files: RAST copies the app's folder, or fetches a public
/// repository, as Web Apps does.
async fn copy_files(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Json(input): Json<CopyInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let mut source = project.clone();
    source.files_from.clear();
    match input.from.as_str() {
        "folder" => {
            if project.folder.is_empty() {
                return Err(conflict("no_folder", "the app has no folder"));
            }
            source.git_url.clear();
            source.git_branch.clear();
        }
        "git" => {
            if let Some(url) = input
                .git_url
                .as_deref()
                .filter(|url| !url.trim().is_empty())
            {
                source.git_url = git::clean_url(url.trim())?;
            }
            if let Some(branch) = input.git_branch.as_deref().filter(|b| !b.trim().is_empty()) {
                source.git_branch = git::clean_branch(branch.trim())?;
            }
            if source.git_url.is_empty() {
                return Err(conflict("no_repository", "the app has no repository"));
            }
            if source.git_branch.is_empty() {
                source.git_branch = "main".to_string();
            }
        }
        _ => return Err(bad("bad_from", "from is folder or git")),
    }
    let busy = hold(&state, &project).await?;
    owner_of(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    if release.state != "building" {
        return Err(conflict(
            "not_building",
            "files go only to a release that is being made",
        ));
    }
    let (folder, files) = folders(&state, &project, number);
    if has_files(&files) {
        return Err(conflict("has_files", "this release has its files already"));
    }
    deploy::set_stage(&state, &project.id, number, "copy").await;
    let result = deploy::copy_project(&state, &source, &files).await;
    if result.is_err() {
        let _ = tokio::fs::remove_dir_all(&files).await;
    } else if input.from == "folder" {
        deploy::note(
            &folder,
            &format!("== RAST: source ==\nthe folder {}", project.folder),
        );
    }
    drop(busy);
    step(&state, &project, number, result).await
}

#[derive(Debug, Deserialize)]
struct FilesQuery {
    /// Files larger than this come empty.
    small: Option<u64>,
}

/// GET …/files: the release's files as a tar.gz, without what a build
/// makes.
async fn download_files(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Query(query): Query<FilesQuery>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    release_of(&state, &project, number).await?;
    with_files(&state, &project, number)?;
    let (folder, files) = folders(&state, &project, number);
    let part = folder.join(format!(
        ".download.{}.tar.gz",
        uuid::Uuid::new_v4().simple()
    ));
    let packed = {
        let part = part.clone();
        let most = query.small.unwrap_or(u64::MAX);
        tokio::task::spawn_blocking(move || pack(&files, &part, most))
            .await
            .map_err(|e| AppError::internal(e.to_string()))?
    };
    let opened = match packed {
        Ok(()) => std::fs::File::open(&part),
        Err(error) => Err(error),
    };
    // Gone from its folder at once; the open file is read to its end.
    let _ = std::fs::remove_file(&part);
    let file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
            return Err(refuse(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                &format!(
                    "the release's files weigh more than {} MiB without what a build makes",
                    MAX_ARCHIVE >> 20
                ),
            ))
        }
        Err(error) => {
            return Err(AppError::internal(format!("cannot pack the files: {error}")).into())
        }
    };
    let length = file.metadata().map_err(AppError::from)?.len();
    Ok((
        [
            (header::CONTENT_TYPE, "application/gzip"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        crate::encoding::body_of(tokio::fs::File::from_std(file), length),
    )
        .into_response())
}

/// A tar.gz of `files` in `to`: links stay links, what a build makes is left
/// out, and files larger than `most` bytes are there but empty.
/// `FileTooLarge` past [`MAX_ARCHIVE`].
fn pack(files: &FsPath, to: &FsPath, most: u64) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt as _;
    let out = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(to)?;
    let counted = Capped {
        inner: out,
        left: MAX_ARCHIVE,
    };
    let gz = flate2::write::GzEncoder::new(counted, flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    let root = open_folder(None, files.as_os_str())?;
    pack_folder(&mut tar, files, most, root.as_raw_fd(), FsPath::new(""), 0)?;
    let gz = tar.into_inner()?;
    let mut counted = gz.finish()?;
    counted.flush()
}

/// How deep `pack` goes into a release's folders.
const MAX_DEPTH: usize = 64;

const FOLDER_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// A running release writes its files while RAST packs them, and may turn
/// a file or a folder into a link meanwhile. So every folder is opened
/// below the one before it and every file by its name in its folder, never
/// following a link: a link goes in as a link, and nothing outside the
/// release is read. What is gone or changed by the time it is opened is
/// left out.
fn pack_folder<W: Write>(
    tar: &mut tar::Builder<W>,
    files: &FsPath,
    most: u64,
    folder: RawFd,
    relative: &FsPath,
    depth: usize,
) -> io::Result<()> {
    if depth > MAX_DEPTH {
        return Err(io::Error::other(format!(
            "the release's folders go deeper than {MAX_DEPTH}"
        )));
    }
    let mut names: Vec<OsString> = Vec::new();
    for entry in std::fs::read_dir(format!("/proc/self/fd/{folder}"))? {
        names.push(entry?.file_name());
    }
    names.sort();
    for name in names {
        let path = relative.join(&name);
        let Some(meta) = gone_is_none(stat_at(folder, &name))? else {
            continue;
        };
        let mut header = tar::Header::new_gnu();
        header.set_mode(meta.st_mode & 0o777);
        header.set_mtime(meta.st_mtime.max(0) as u64);
        match meta.st_mode & libc::S_IFMT {
            libc::S_IFDIR => {
                if deploy::left_behind(files, &path) {
                    continue;
                }
                let Some(inner) = gone_is_none(open_folder(Some(folder), &name))? else {
                    continue;
                };
                header.set_entry_type(tar::EntryType::Directory);
                header.set_size(0);
                tar.append_data(&mut header, &path, io::empty())?;
                pack_folder(tar, files, most, inner.as_raw_fd(), &path, depth + 1)?;
            }
            libc::S_IFREG => {
                let Some(file) = gone_is_none(open_file(folder, &name))? else {
                    continue;
                };
                // What the name holds now, as opened.
                let meta = std::fs::File::metadata(&file)?;
                if !meta.is_file() {
                    continue;
                }
                let size = if meta.len() > most { 0 } else { meta.len() };
                header.set_entry_type(tar::EntryType::Regular);
                header.set_size(size);
                // Exactly `size` bytes, should the file change meanwhile.
                let body = (&file).take(size).chain(io::repeat(0)).take(size);
                tar.append_data(&mut header, &path, body)?;
            }
            libc::S_IFLNK => {
                let Some(target) = gone_is_none(link_at(folder, &name))? else {
                    continue;
                };
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_size(0);
                tar.append_link(&mut header, &path, &target)?;
            }
            // Pipes, sockets and devices are no files of an app.
            _ => {}
        }
    }
    Ok(())
}

/// `None` for what is gone, or became something else, by the time it is
/// opened.
fn gone_is_none<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error)
            if matches!(
                error.raw_os_error(),
                Some(libc::ENOENT | libc::ELOOP | libc::ENOTDIR | libc::ENXIO)
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| io::Error::from_raw_os_error(libc::EINVAL))
}

fn owned_fd(fd: libc::c_int) -> io::Result<OwnedFd> {
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new descriptor nobody else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// The folder `name` in `folder` (or the path `name`); a link is refused.
fn open_folder(folder: Option<RawFd>, name: &OsStr) -> io::Result<OwnedFd> {
    let name = c_name(name)?;
    // SAFETY: a NUL terminated name, below a descriptor or a path.
    owned_fd(unsafe {
        match folder {
            Some(folder) => libc::openat(folder, name.as_ptr(), FOLDER_FLAGS),
            None => libc::open(name.as_ptr(), FOLDER_FLAGS),
        }
    })
}

/// The file `name` in `folder`, for reading; a link is refused, and a pipe
/// does not keep it waiting.
fn open_file(folder: RawFd, name: &OsStr) -> io::Result<std::fs::File> {
    let name = c_name(name)?;
    // SAFETY: a NUL terminated name below a descriptor.
    let fd = owned_fd(unsafe {
        libc::openat(
            folder,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    })?;
    Ok(std::fs::File::from(fd))
}

fn stat_at(folder: RawFd, name: &OsStr) -> io::Result<libc::stat> {
    let name = c_name(name)?;
    // SAFETY: a zeroed stat is a valid out-parameter.
    let mut meta: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: fstatat fills it from a NUL terminated name below a descriptor.
    if unsafe { libc::fstatat(folder, name.as_ptr(), &mut meta, libc::AT_SYMLINK_NOFOLLOW) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(meta)
}

/// Where the link `name` in `folder` leads, as it says.
fn link_at(folder: RawFd, name: &OsStr) -> io::Result<PathBuf> {
    let name = c_name(name)?;
    let mut buffer = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: readlinkat writes at most the buffer's length.
    let length = unsafe {
        libc::readlinkat(
            folder,
            name.as_ptr(),
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if length < 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(length as usize);
    Ok(PathBuf::from(OsString::from_vec(buffer)))
}

/// A writer that stops at a size.
struct Capped<W> {
    inner: W,
    left: u64,
}

impl<W: Write> Write for Capped<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let size = buf.len() as u64;
        if size > self.left {
            return Err(io::Error::from(io::ErrorKind::FileTooLarge));
        }
        let written = self.inner.write(buf)?;
        self.left -= written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Where pages that a build makes go, among the release's files.
const MADE_PAGES: &str = ".rast-pages";

/// A folder of the release's files, as a request names it.
fn clean_root(root: &str) -> Result<String, Refusal> {
    studio::clean_rel_dir(root)
        .map_err(|_| bad("bad_root", "give a folder inside the release, such as web"))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlanInput {
    #[serde(default)]
    root: String,
    /// What Railpack is told besides, as its `railpack.json`.
    #[serde(default)]
    config: Value,
    /// The versions it had before, as `name@version`.
    #[serde(default)]
    versions: Vec<String>,
}

/// POST …/plan: what the release's files are, and how to build and start
/// them.
async fn plan_release(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Json(input): Json<PlanInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let root = clean_root(&input.root)?;
    let config = match &input.config {
        Value::Null => String::new(),
        Value::Object(_) => input.config.to_string(),
        _ => return Err(bad("bad_config", "the config is an object")),
    };
    images::clean_versions(&input.versions).map_err(|why| bad("bad_versions", &why))?;
    let busy = hold(&state, &project).await?;
    owner_of(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    with_files(&state, &project, number)?;
    deploy::set_stage(&state, &project.id, number, "look").await;
    let request = Request::Plan {
        app: project.id.clone(),
        release: number,
        root,
        config,
        versions: input.versions,
    };
    let stop = state.studio.stoppable(&project.id, number);
    let planned = tokio::select! {
        planned = state.studio.client.call(&request) => planned.map_err(|refused| refused.message),
        () = stop.asked() => Err(STOPPED.to_string()),
    };
    drop((busy, stop));
    let mut planned = planned.unwrap_or_else(|error| json!({ "error": error }));
    let error = match planned["success"] == Value::Bool(true) {
        true => Ok(()),
        false => Err(planned["error"]
            .as_str()
            .unwrap_or("the project could not be looked at")
            .to_string()),
    };
    let more = ["plan", "info", "said"].map(|key| (key, planned[key].take()));
    step_with(&state, &project, number, error, more).await
}

/// What a step says whose build somebody stopped.
const STOPPED: &str = "the build was stopped";

/// POST …/cancel: stop the release's build, whose step then answers.
async fn cancel_build(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let stopping = state.studio.stop_build(&project.id, number);
    Ok(Json(json!({ "stopping": stopping })).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ImageInput {
    dockerfile: String,
    /// What stays out of the build, a path in each.
    #[serde(default)]
    ignore: Vec<String>,
    #[serde(default)]
    root: String,
    #[serde(default)]
    target: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
    database: Option<DatabaseInput>,
    #[serde(default)]
    output: ImageOutput,
}

/// POST …/image: the release's image, from the Dockerfile in its files, or
/// from the text that is sent.
async fn build_image(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    body: axum::body::Bytes,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let wrong =
        |error: serde_json::Error| bad("bad_request", &format!("send {{dockerfile, …}}: {error}"));
    // A package from before host API 24 sends nothing, or `{}`.
    let asked: Value = match body.iter().all(u8::is_ascii_whitespace) {
        true => Value::Null,
        false => serde_json::from_slice(&body).map_err(wrong)?,
    };
    if asked.as_object().is_some_and(|asked| !asked.is_empty()) {
        let input = serde_json::from_value(asked).map_err(wrong)?;
        return build_from_text(&state, &project, number, input).await;
    }
    let busy = hold(&state, &project).await?;
    owner_of(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    with_files(&state, &project, number)?;
    let (folder, files) = folders(&state, &project, number);
    if !files.join("Dockerfile").is_file() {
        return Err(conflict("no_dockerfile", "the release has no Dockerfile"));
    }
    deploy::set_stage(&state, &project.id, number, "build").await;
    let result = async {
        ready_image(&folder, &files).await?;
        let built = state
            .studio
            .client
            .image(&project.id, number, &folder)
            .await
            .map_err(|refused| refused.message)?;
        if built["success"] != Value::Bool(true) {
            return Err("the Dockerfile did not build; its log says why".to_string());
        }
        keep_image(&state, &project, number).await
    }
    .await;
    drop(busy);
    step(&state, &project, number, result).await
}

/// A release's files and log, ready for a build of its image.
async fn ready_image(folder: &FsPath, files: &FsPath) -> Result<(), String> {
    let opened = files.to_path_buf();
    tokio::task::spawn_blocking(move || deploy::open_to_image(&opened))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("cannot prepare the release's files: {e}"))?;
    deploy::ready_log(folder).map_err(|e| format!("cannot ready the build log: {e}"))
}

/// The release runs in its own image from now on.
async fn keep_image(state: &AppState, project: &SandboxProject, number: u32) -> Result<(), String> {
    sqlx::query("UPDATE web_app_releases SET image = ? WHERE project_id = ? AND number = ?")
        .bind(plan::DOCKERFILE)
        .bind(&project.id)
        .bind(number)
        .execute(&state.db)
        .await
        .map_err(|e| e.to_string())?;
    Ok(())
}

async fn build_from_text(
    state: &AppState,
    project: &SandboxProject,
    number: u32,
    input: ImageInput,
) -> Answer {
    let output = input.output;
    let dockerfile =
        images::clean_dockerfile(&input.dockerfile).map_err(|why| bad("bad_dockerfile", &why))?;
    let target = images::clean_target(&input.target).map_err(|why| bad("bad_target", &why))?;
    let ignore = images::ignore_file(&input.ignore).map_err(|why| bad("bad_ignore", &why))?;
    let root = clean_root(&input.root)?;
    check_env(&input.env)?;
    let wanted = match &input.database {
        Some(database) => Some((database.server, database_name(project, database)?)),
        None => None,
    };
    let busy = hold(state, project).await?;
    owner_of(state, project).await?;
    let release = release_of(state, project, number).await?;
    usable(&release)?;
    with_files(state, project, number)?;
    let (folder, files) = folders(state, project, number);
    let made = folder.join("pages.tar");
    let result = async {
        let database = database_for(state, project, number, wanted).await?;
        let variables = with_database(state, input.env, database.as_ref())?;
        let stage = match output {
            ImageOutput::Nothing => "test",
            _ => "build",
        };
        deploy::set_stage(state, &project.id, number, stage).await;
        ready_image(&folder, &files).await?;
        let _ = tokio::fs::remove_file(&made).await;
        let from = ImageFrom {
            dockerfile,
            ignore,
            root,
            target,
            variables,
            output,
        };
        let pages = (output == ImageOutput::Files).then_some(made.as_path());
        let stop = state.studio.stoppable(&project.id, number);
        let client = &state.studio.client;
        let built = tokio::select! {
            built = client.image_from(&project.id, number, &folder, from, pages) => {
                built.map_err(|refused| refused.message)?
            }
            () = stop.asked() => return Err(STOPPED.to_string()),
        };
        if built["success"] != Value::Bool(true) {
            return Err(match output {
                ImageOutput::Nothing => "the tests failed; the log says why",
                _ => "the build did not work; its log says why",
            }
            .to_string());
        }
        match output {
            ImageOutput::Image => keep_image(state, project, number).await,
            ImageOutput::Files => {
                let (tar, into) = (made.clone(), files.join(MADE_PAGES));
                tokio::task::spawn_blocking(move || {
                    match std::fs::remove_dir_all(&into) {
                        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                        _ => {}
                    }
                    deploy::unpack_handover(&tar, &into)
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("cannot keep the pages the build made: {e}"))
            }
            ImageOutput::Nothing => Ok(()),
        }
    }
    .await;
    let _ = tokio::fs::remove_file(&made).await;
    drop(busy);
    let pages = match output {
        ImageOutput::Files if result.is_ok() => Value::from(MADE_PAGES),
        _ => Value::Null,
    };
    step_with(state, project, number, result, [("publicDir", pages)]).await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildInput {
    command: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
    database: Option<DatabaseInput>,
    #[serde(default)]
    tests: bool,
    #[serde(default)]
    limits: Option<Limits>,
}

/// POST …/build: a command once in the release's folder.
async fn build(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Json(input): Json<BuildInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let command = clean_command(&input.command, true)?;
    let image = clean_image(&input.image)?;
    check_env(&input.env)?;
    let limits = match input.limits {
        Some(chosen) => check_app_limits(chosen, Host::read())?,
        None => crate::resources::for_role(&state.db, crate::auth::Role::Admin).await,
    };
    let wanted = match &input.database {
        Some(database) => Some((database.server, database_name(&project, database)?)),
        None => None,
    };
    let busy = hold(&state, &project).await?;
    owner_of(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    with_files(&state, &project, number)?;
    let result = async {
        let database = database_for(&state, &project, number, wanted).await?;
        let env = with_database(&state, input.env, database.as_ref())?;
        let stage = if input.tests { "test" } else { "build" };
        deploy::set_stage(&state, &project.id, number, stage).await;
        let (folder, _) = folders(&state, &project, number);
        deploy::ready_log(&folder).map_err(|e| format!("cannot ready the build log: {e}"))?;
        let request = Request::Build {
            app: project.id.clone(),
            release: number,
            command,
            env,
            limits,
            tests: input.tests,
            image,
        };
        let built = state
            .studio
            .client
            .call(&request)
            .await
            .map_err(|refused| refused.message)?;
        if built["success"] == Value::Bool(true) {
            return Ok(());
        }
        let why = built["error"].as_str().unwrap_or_default().trim();
        let what = if input.tests {
            "the tests"
        } else {
            "the build"
        };
        Err(if why.is_empty() {
            format!("{what} failed; the log says why")
        } else {
            format!("{what} failed: {why}")
        })
    }
    .await;
    drop(busy);
    step(&state, &project, number, result).await
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunInput {
    #[serde(default)]
    command: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    env: BTreeMap<String, String>,
    database: Option<DatabaseInput>,
    #[serde(default)]
    persist: Vec<String>,
    #[serde(default)]
    health: String,
    #[serde(default)]
    limits: Option<Limits>,
    /// Where it listens, when that is known not to be `$PORT`.
    port: Option<u16>,
    /// It has no pages: it is well when it keeps running.
    #[serde(default)]
    background: bool,
    pages: Option<BesideInput>,
}

/// Pages that go before the release's server.
#[derive(Debug, Deserialize)]
struct BesideInput {
    /// Their folder in the release's files.
    dir: String,
    /// What the server answers whatever the pages have.
    #[serde(default)]
    paths: Vec<String>,
    /// Those of `paths` that are taken off before the server is asked.
    #[serde(default)]
    without: Vec<String>,
}

/// At most this many paths are a server's beside pages.
const MAX_PATHS: usize = 20;

fn serving_of(input: &RunInput) -> Result<deploy::Serving, Refusal> {
    if input.background {
        if input.pages.is_some() || input.port.is_some() || !input.health.is_empty() {
            return Err(bad(
                "bad_background",
                "an app that works in the background has no pages, no port and no health check",
            ));
        }
        return Ok(deploy::Serving {
            background: true,
            ..Default::default()
        });
    }
    let Some(beside) = &input.pages else {
        return Ok(deploy::Serving::default());
    };
    let dir = studio::clean_rel_dir(&beside.dir).map_err(|_| {
        bad(
            "bad_public_dir",
            "give a folder inside the release, such as dist",
        )
    })?;
    let clean = |path: &String| {
        let path = path.trim().trim_end_matches('/');
        let fits = path.starts_with('/')
            && path.len() <= 200
            && path[1..]
                .split('/')
                .all(|part| !matches!(part, "" | "." | ".."))
            && path
                .bytes()
                .all(|b| b.is_ascii_graphic() && !b"?#\\\"<>".contains(&b));
        fits.then(|| path.to_string())
    };
    let paths: Option<Vec<String>> = beside.paths.iter().map(clean).collect();
    let paths = paths.filter(|paths| paths.len() <= MAX_PATHS);
    let paths = paths.ok_or_else(|| {
        bad(
            "bad_paths",
            "give the server's paths as they begin, such as /api",
        )
    })?;
    let without: Option<Vec<String>> = beside.without.iter().map(clean).collect();
    let without = without.filter(|some| some.iter().all(|path| paths.contains(path)));
    Ok(deploy::Serving {
        background: false,
        pages: Some(dir),
        paths,
        without: without.ok_or_else(|| {
            bad(
                "bad_paths",
                "what is taken off is one of the server's paths",
            )
        })?,
    })
}

/// POST …/run: start the release next to the live one, and wait for its
/// first answer.
async fn run(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Json(input): Json<RunInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let image = clean_image(&input.image)?;
    let command = clean_command(&input.command, image != plan::DOCKERFILE)?;
    check_env(&input.env)?;
    let limits = match input.limits {
        Some(chosen) => check_app_limits(chosen, Host::read())?,
        None => crate::resources::for_role(&state.db, crate::auth::Role::Admin).await,
    };
    let persist = project_file::clean_persist(&input.persist)
        .map_err(|message| bad("bad_persist", &message))?;
    let health = studio::clean_health_path(&input.health)
        .map_err(|error| bad("bad_health", &error.public_message()))?;
    if input.port == Some(0) {
        return Err(bad("bad_port", "a port is a number from 1 to 65535"));
    }
    let mut serving = serving_of(&input)?;
    let wanted = match &input.database {
        Some(database) => Some((database.server, database_name(&project, database)?)),
        None => None,
    };
    let busy = hold(&state, &project).await?;
    owner_of(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    with_files(&state, &project, number)?;
    let running = state.studio.running_releases(&project.id).await;
    if running.contains(&number) {
        // Started again, with what it is given now.
        stop_container(&state, &project, number).await;
    } else if running.len() >= MAX_RUNNING {
        return Err(conflict(
            "too_many_running",
            &format!(
                "at most {MAX_RUNNING} releases of an app run at once: stop one, or make one live"
            ),
        ));
    }
    let (folder, files) = folders(&state, &project, number);
    let result = async {
        let database = database_for(&state, &project, number, wanted).await?;
        let env = with_database(&state, input.env, database.as_ref())?;
        if !persist.is_empty() {
            if image == plan::DOCKERFILE {
                deploy::note(
                    &folder,
                    &format!(
                        "RAST: an app from a Dockerfile keeps its files in $DATA_DIR ({}), so these were not linked there: {}",
                        containers::DATA_MOUNT,
                        persist.join(", ")
                    ),
                );
            } else {
                let data = containers::app_dir(&state.config.data_dir, &project.id).join("data");
                let (release_files, kept) = (files.clone(), persist.clone());
                tokio::task::spawn_blocking(move || {
                    deploy::keep_in_data(&release_files, &data, &kept)
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("cannot keep the paths in /data: {e}"))?;
                deploy::note(
                    &folder,
                    &format!(
                        "RAST: kept in /data between releases: {}",
                        persist.join(", ")
                    ),
                );
            }
        }
        if let Some(dir) = serving.pages.take() {
            let files = files.clone();
            let found = tokio::task::spawn_blocking(move || deploy::public_dir(&files, &dir))
                .await
                .map_err(|e| e.to_string())??;
            serving.pages = Some(found);
        }
        sqlx::query(
            "UPDATE web_app_releases
             SET mode = 'server', command = ?, image = ?, public_dir = '', serving = ?
             WHERE project_id = ? AND number = ?",
        )
        .bind(&command)
        .bind(&image)
        .bind(serving.kept())
        .bind(&project.id)
        .bind(number)
        .execute(&state.db)
        .await
        .map_err(|e| e.to_string())?;
        let request = Request::Run {
            app: project.id.clone(),
            release: number,
            command,
            env,
            limits,
            image,
            database: database.as_ref().map(|one| one.place),
            port: input.port,
            part: String::new(),
        };
        deploy::set_stage(&state, &project.id, number, "start").await;
        let id = &project.id;
        let started = match serving.background {
            true => deploy::start_and_stay(&state, id, number, &request)
                .await
                .map(|()| None),
            false => deploy::start_and_check(&state, id, number, &request, &health).await,
        };
        if started.is_err() {
            stop_container(&state, &project, number).await;
        }
        started
    }
    .await;
    drop(busy);
    let port = result.as_ref().ok().copied().flatten();
    let port = port.map_or(Value::Null, Value::from);
    step_with(
        &state,
        &project,
        number,
        result.map(|_| ()),
        [("port", port)],
    )
    .await
}

#[derive(Debug, Deserialize)]
struct ProgramInput {
    name: String,
    command: String,
}

#[derive(Debug, Deserialize)]
struct ProgramsInput {
    items: Vec<ProgramInput>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    limits: Option<Limits>,
}

/// POST …/programs: these are the app's background programs from now on, in
/// the place of any other release's: each in a container like the release's
/// own, which nobody reaches from outside and which starts again when it
/// ends.
async fn run_programs(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Json(input): Json<ProgramsInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    if input.items.len() > MAX_PROGRAMS {
        return Err(bad(
            "too_many_programs",
            &format!("at most {MAX_PROGRAMS} background programs run beside an app"),
        ));
    }
    let mut commands: BTreeMap<&str, String> = BTreeMap::new();
    for one in &input.items {
        if !containers::valid_part(&one.name) || commands.contains_key(one.name.as_str()) {
            return Err(bad(
                "bad_program",
                "give each program a name of its own: lower-case letters, digits and hyphens, at most 24",
            ));
        }
        commands.insert(&one.name, clean_command(&one.command, true)?);
    }
    check_env(&input.env)?;
    let limits = match input.limits {
        Some(chosen) => check_app_limits(chosen, Host::read())?,
        None => crate::resources::for_role(&state.db, crate::auth::Role::Admin).await,
    };
    let busy = hold(&state, &project).await?;
    owner_of(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    let running = state.studio.running_releases(&project.id).await;
    if !running.contains(&number) {
        return Err(conflict(
            "not_running",
            "programs run beside a release's server: run that first",
        ));
    }
    // What the server was given: the same image, the same database.
    let database = mysql::find(&state.db, release.database_id).await?;
    let started = async {
        let none = |why: String| (String::new(), why);
        let env = with_database(&state, input.env, database.as_ref()).map_err(none)?;
        let programs: Vec<(&str, Request)> = commands
            .into_iter()
            .map(|(name, command)| {
                let request = Request::Run {
                    app: project.id.clone(),
                    release: number,
                    command,
                    env: env.clone(),
                    limits,
                    image: release.image.clone(),
                    database: database.as_ref().map(|one| one.place),
                    port: None,
                    part: name.to_string(),
                };
                (name, request)
            })
            .collect();
        deploy::start_programs(&state, &project.id, number, &programs).await
    }
    .await;
    drop(busy);
    let (program, result) = match started {
        Ok(()) => (Value::Null, Ok(())),
        Err((name, why)) if name.is_empty() => (Value::Null, Err(why)),
        Err((name, why)) => (name.into(), Err(why)),
    };
    step_with(&state, &project, number, result, [("program", program)]).await
}

/// GET …/programs: the release's background programs, and how they do.
async fn list_programs(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    release_of(&state, &project, number).await?;
    let items = deploy::programs(&state, &project.id, number)
        .await
        .map_err(|why| conflict("unavailable", &why))?;
    Ok(Json(json!({ "items": items })).into_response())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PagesInput {
    public_dir: Option<String>,
}

/// POST …/pages: the release is pages, served as they are.
async fn pages(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    body: axum::body::Bytes,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let input: PagesInput = if body.iter().all(u8::is_ascii_whitespace) {
        PagesInput::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| bad("bad_request", "send {publicDir?}"))?
    };
    let chosen =
        studio::clean_rel_dir(input.public_dir.as_deref().unwrap_or_default()).map_err(|_| {
            bad(
                "bad_public_dir",
                "give a folder inside the release, such as dist",
            )
        })?;
    let busy = hold(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    with_files(&state, &project, number)?;
    let (_, files) = folders(&state, &project, number);
    let found = tokio::task::spawn_blocking(move || deploy::public_dir(&files, &chosen))
        .await
        .map_err(|e| AppError::internal(e.to_string()))?;
    let result = match found {
        Ok(public) => {
            if state.studio.port(&project.id, number).await.is_some() {
                stop_container(&state, &project, number).await;
            }
            sqlx::query(
                "UPDATE web_app_releases SET mode = 'static', command = '', image = '', public_dir = ?
                 WHERE project_id = ? AND number = ?",
            )
            .bind(&public)
            .bind(&project.id)
            .bind(number)
            .execute(&state.db)
            .await?;
            if release.state == "building" {
                deploy::set_stage(&state, &project.id, number, "check").await;
            }
            Ok(())
        }
        Err(error) => Err(error),
    };
    drop(busy);
    step(&state, &project, number, result).await
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckInput {
    path: Option<String>,
}

/// POST …/check: ask the running release once.
async fn check(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    body: axum::body::Bytes,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let input: CheckInput = if body.iter().all(u8::is_ascii_whitespace) {
        CheckInput::default()
    } else {
        serde_json::from_slice(&body).map_err(|_| bad("bad_request", "send {path?}"))?
    };
    let path = studio::clean_health_path(input.path.as_deref().unwrap_or_default())
        .map_err(|error| bad("bad_health", &error.public_message()))?;
    let release = release_of(&state, &project, number).await?;
    if release.serving.background {
        let running = state.studio.running_releases(&project.id).await;
        let runs = running.contains(&number);
        return Ok(
            Json(json!({ "running": runs, "healthy": runs, "status": null })).into_response(),
        );
    }
    let Some(port) = state.studio.port(&project.id, number).await else {
        return Ok(
            Json(json!({ "running": false, "healthy": false, "status": null })).into_response(),
        );
    };
    let (healthy, status) = match deploy::healthy(port, &path).await {
        deploy::Health::Good => (true, None),
        deploy::Health::Bad(status) => (false, Some(status)),
        deploy::Health::Silent => (false, None),
    };
    Ok(Json(json!({ "running": true, "healthy": healthy, "status": status })).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecInput {
    command: String,
    #[serde(default)]
    snapshot: bool,
    log: Option<bool>,
    /// Beside everything else: the app may be deployed meanwhile.
    #[serde(default)]
    apart: bool,
    /// How long it may take ([`containers::MAX_EXEC_MINUTES`] at most).
    minutes: Option<u32>,
}

/// POST …/exec: a command in the release's running container.
async fn exec(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Json(input): Json<ExecInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let command = clean_command(&input.command, true)?;
    let log = input.log.unwrap_or(true);
    let busy = match input.apart {
        true => None,
        false => Some(hold(&state, &project).await?),
    };
    owner_of(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    if state.studio.port_again(&project.id, number).await.is_none() {
        return Err(conflict(
            "not_running",
            "this release is not running: run it first",
        ));
    }
    let (folder, _) = folders(&state, &project, number);
    if input.snapshot {
        let base = containers::app_dir(&state.config.data_dir, &project.id);
        let (data, snapshots) = (base.join("data"), base.join("snapshots"));
        tokio::task::spawn_blocking(move || deploy::snapshot(&data, &snapshots, number))
            .await
            .map_err(|e| AppError::internal(e.to_string()))?
            .map_err(|error| {
                conflict(
                    "no_snapshot",
                    &format!("cannot keep a copy of /data first: {error}"),
                )
            })?;
    }
    if log {
        deploy::note(&folder, &format!("== {} ==\n$ {command}", app.name));
    }
    let request = Request::Exec {
        app: project.id.clone(),
        release: number,
        command,
        image: release.image.clone(),
        minutes: input.minutes,
        service: String::new(),
    };
    let ran = state.studio.client.call(&request).await;
    drop(busy);
    let (ok, output) = match ran {
        Ok(ran) => (
            ran["success"] == Value::Bool(true),
            ran["output"].as_str().unwrap_or_default().to_string(),
        ),
        Err(refused) => (false, refused.message),
    };
    if log {
        deploy::note(&folder, output.trim_end());
    }
    let output = plain(&output, MAX_OUTPUT);
    let release = release_of(&state, &project, number).await?;
    Ok(Json(json!({ "ok": ok, "output": output, "release": release })).into_response())
}

/// POST …/stage: the release waits for promotion at its staging address.
async fn stage(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let busy = hold(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    match release.mode.as_str() {
        "static" if pages_found(&release) => {}
        "server" if state.studio.port_again(&project.id, number).await.is_some() => {}
        "server" => {
            return Err(conflict(
                "not_running",
                "this release is not running: run it first",
            ))
        }
        _ => {
            return Err(conflict(
                "not_ready",
                "run this release, or say where its pages are, before it is staged",
            ))
        }
    }
    // The one staged before it will not be promoted any more.
    for older in deploy::releases(&state.db, &project.id)
        .await?
        .iter()
        .filter(|one| one.state == "staged" && one.number != number)
    {
        stop_container(&state, &project, older.number).await;
        sqlx::query(
            "UPDATE web_app_releases SET state = 'ready', stage = 'live'
             WHERE project_id = ? AND number = ? AND state = 'staged'",
        )
        .bind(&project.id)
        .bind(older.number)
        .execute(&state.db)
        .await?;
    }
    sqlx::query(
        "UPDATE web_app_releases SET state = 'staged', stage = 'staged', error = NULL,
                finished_at = ?
         WHERE project_id = ? AND number = ?",
    )
    .bind(now_ms())
    .bind(&project.id)
    .bind(number)
    .execute(&state.db)
    .await?;
    drop(busy);
    studio::changed(&state, &project, "staged");
    let release = release_of(&state, &project, number).await?;
    Ok(Json(json!({ "release": release })).into_response())
}

/// POST …/stop: the release's container stops; the live one keeps running.
async fn stop_release(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let busy = hold(&state, &project).await?;
    release_of(&state, &project, number).await?;
    if project.live_release == Some(number) && project.deployed && !project.stopped {
        return Err(conflict(
            "is_live",
            "this release is live: stop the app, or make another one live",
        ));
    }
    stop_container(&state, &project, number).await;
    drop(busy);
    studio::changed(&state, &project, "release");
    let release = release_of(&state, &project, number).await?;
    Ok(Json(json!({ "release": release })).into_response())
}

#[derive(Debug, Deserialize)]
struct FailInput {
    error: String,
}

/// POST …/fail: the release failed, for the package's reason.
async fn fail_release(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Json(input): Json<FailInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let error = plain(&input.error, 2000);
    if error.is_empty() {
        return Err(bad("bad_error", "say why it failed"));
    }
    let busy = hold(&state, &project).await?;
    release_of(&state, &project, number).await?;
    if project.live_release == Some(number) && project.deployed {
        return Err(conflict(
            "is_live",
            "this release is live: make another one live first",
        ));
    }
    stop_container(&state, &project, number).await;
    sqlx::query(
        "UPDATE web_app_releases SET state = 'failed', error = ?, finished_at = ?
         WHERE project_id = ? AND number = ?",
    )
    .bind(&error)
    .bind(now_ms())
    .bind(&project.id)
    .bind(number)
    .execute(&state.db)
    .await?;
    drop(busy);
    studio::changed(&state, &project, "failed");
    let release = release_of(&state, &project, number).await?;
    Ok(Json(json!({ "release": release })).into_response())
}

async fn read_log(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    release_of(&state, &project, number).await?;
    let log = deploy::build_log(&state, &project.id, number).await?;
    Ok((
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        log,
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
struct NoteInput {
    text: String,
}

async fn add_to_log(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Json(input): Json<NoteInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let release = release_of(&state, &project, number).await?;
    let text = plain(&input.text, MAX_NOTE);
    if !text.is_empty() {
        let (folder, _) = folders(&state, &project, number);
        if folder.is_dir() {
            deploy::note(&folder, &text);
        }
    }
    Ok(Json(json!({ "release": release })).into_response())
}

#[derive(Debug, Deserialize)]
struct LinesQuery {
    lines: Option<u32>,
    /// A background program; without it the release's own output.
    #[serde(default)]
    program: String,
}

async fn output(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Query(query): Query<LinesQuery>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    release_of(&state, &project, number).await?;
    let lines = query.lines.unwrap_or(200).clamp(1, MAX_LINES);
    let of = &query.program;
    let lines = state.studio.logs_of(&project.id, number, of, lines).await;
    Ok(Json(json!({ "lines": lines })).into_response())
}

// --------------------------------------------------------- Web App Catalog (19)

async fn catalog_list(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
) -> Answer {
    allowed(&state, &app).await?;
    let templates: Vec<Value> = catalog::templates().iter().map(|t| t.to_json()).collect();
    Ok(Json(json!({ "templates": templates })).into_response())
}

async fn catalog_get(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Answer {
    allowed(&state, &app).await?;
    let Some(template) = catalog::find(&id) else {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            "unknown_template",
            "no catalog template has this id",
        ));
    };
    Ok(Json(json!({ "template": template.to_json() })).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TemplateInput {
    template: String,
    #[serde(default)]
    values: BTreeMap<String, String>,
    #[serde(default)]
    base_url: Option<String>,
}

/// POST /v1/engine/apps/{id}/releases/{number}/template: validate form values,
/// generate secrets, unpack the template's Dockerfile and helper files into the
/// release, and return the rendered environment and run metadata for the
/// package's `image` → `run` → `live` steps.
async fn apply_template(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, number)): Path<(String, u32)>,
    Json(input): Json<TemplateInput>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let Some(template) = catalog::find(input.template.trim()) else {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            "unknown_template",
            "no catalog template has this id",
        ));
    };
    let raw_base = match input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(given) => given.to_string(),
        None => {
            let root = state
                .config
                .public_url
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| super::host_api::local_url(state.config.bind));
            format!("{}/app/{}", root.trim_end_matches('/'), project.slug)
        }
    };
    let base = catalog::BaseUrl::parse(&raw_base).map_err(|msg| bad("bad_base_url", &msg))?;
    let rendered = catalog::render(template, &input.values, &base, &project.slug)
        .map_err(|msg| bad("bad_values", &msg))?;

    let busy = hold(&state, &project).await?;
    owner_of(&state, &project).await?;
    let release = release_of(&state, &project, number).await?;
    usable(&release)?;
    if release.state != "building" {
        return Err(conflict(
            "not_building",
            "template files go only to a release that is being made",
        ));
    }
    let (folder, files) = folders(&state, &project, number);
    if has_files(&files) {
        return Err(conflict("has_files", "this release has its files already"));
    }
    deploy::set_stage(&state, &project.id, number, "copy").await;
    let staged = {
        let dest = files.clone();
        tokio::task::spawn_blocking(move || catalog::stage_into(template, &dest))
            .await
            .map_err(|e| AppError::internal(e.to_string()))?
    };
    if let Err(error) = staged {
        let _ = tokio::fs::remove_dir_all(&files).await;
        drop(busy);
        return Err(AppError::internal(error).into());
    }
    deploy::note(
        &folder,
        &format!(
            "== RAST: source ==\ntemplate {} ({}), staged by {}",
            template.name, template.id, app.name
        ),
    );
    drop(busy);
    let release = release_of(&state, &project, number).await?;
    studio::changed(&state, &project, "engine");
    Ok(Json(json!({
        "ok": true,
        "release": release,
        "template": {
            "id": template.id,
            "name": template.name,
            "image": template.image,
        },
        "image": plan::DOCKERFILE,
        "env": rendered.env,
        "secretKeys": rendered.secret_keys,
        "database": template.database.map(catalog::DatabaseKind::as_str),
        "healthPath": template.health_path,
        "memoryMb": template.memory_mb,
        "openPath": template.open_path,
        "notes": template.notes,
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_keeps_lines_and_drops_controls() {
        assert_eq!(plain("a\u{1b}[31mb\nc\t\u{7}", 100), "a[31mb\nc");
        assert_eq!(plain("ééé", 3), "é");
        assert_eq!(plain("  ", 10), "");
    }

    #[test]
    fn only_known_images_run() {
        assert_eq!(clean_image("").ok().as_deref(), Some(""));
        assert_eq!(
            clean_image(" dockerfile ").ok().as_deref(),
            Some("dockerfile")
        );
        assert!(clean_image(plan::LANGUAGE_IMAGES[0]).is_ok());
        assert!(clean_image("alpine:latest").is_err());
        assert!(clean_image("../x").is_err());
    }

    #[test]
    fn large_files_come_empty_when_only_small_ones_are_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("app");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("package.json"), "{}").unwrap();
        std::fs::write(files.join("video.mp4"), "x".repeat(5000)).unwrap();
        let to = dir.path().join("out.tar.gz");
        pack(&files, &to, 1000).unwrap();
        let gz = flate2::read::GzDecoder::new(std::fs::File::open(&to).unwrap());
        let mut sizes = BTreeMap::new();
        for entry in tar::Archive::new(gz).entries().unwrap() {
            let entry = entry.unwrap();
            let name = entry.path().unwrap().to_string_lossy().to_string();
            sizes.insert(name, entry.size());
        }
        assert_eq!(sizes["package.json"], 2);
        assert_eq!(sizes["video.mp4"], 0);
    }

    #[test]
    fn a_release_is_packed_without_what_a_build_makes() {
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("app");
        std::fs::create_dir_all(files.join("src")).unwrap();
        std::fs::create_dir_all(files.join("node_modules/left")).unwrap();
        std::fs::write(files.join("package.json"), "{}").unwrap();
        std::fs::write(files.join("src/index.js"), "x").unwrap();
        std::fs::write(files.join("node_modules/left/big.js"), "y").unwrap();
        std::os::unix::fs::symlink("/etc/passwd", files.join("link")).unwrap();
        let to = dir.path().join("out.tar.gz");
        pack(&files, &to, u64::MAX).unwrap();
        let mut names = Vec::new();
        let gz = flate2::read::GzDecoder::new(std::fs::File::open(&to).unwrap());
        let mut archive = tar::Archive::new(gz);
        for entry in archive.entries().unwrap() {
            let entry = entry.unwrap();
            let kind = entry.header().entry_type();
            let name = entry.path().unwrap().to_string_lossy().to_string();
            if name == "link" {
                // Kept as a link, not as what it names.
                assert!(kind.is_symlink(), "{kind:?}");
                let mut text = String::new();
                let mut entry = entry;
                entry.read_to_string(&mut text).unwrap();
                assert!(text.is_empty());
            }
            names.push(name);
        }
        names.sort();
        assert!(names.contains(&"package.json".to_string()), "{names:?}");
        assert!(names.contains(&"src/index.js".to_string()), "{names:?}");
        assert!(names.contains(&"link".to_string()), "{names:?}");
        assert!(
            !names.iter().any(|name| name.starts_with("node_modules")),
            "{names:?}"
        );
    }

    #[test]
    fn packing_follows_no_link_a_running_release_makes() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret"), "not the package's").unwrap();
        let files = dir.path().join("app");
        std::fs::create_dir_all(files.join("deep/er")).unwrap();
        std::fs::write(files.join("deep/er/file.txt"), "inside").unwrap();
        std::fs::write(files.join("run.sh"), "#!/bin/sh").unwrap();
        std::fs::set_permissions(
            files.join("run.sh"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        // A folder and a file the release turned into links.
        std::os::unix::fs::symlink(&outside, files.join("folder-link")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), files.join("file-link")).unwrap();
        // A pipe would keep a reader waiting.
        let pipe = CString::new(files.join("pipe").as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL terminated path.
        assert_eq!(unsafe { libc::mkfifo(pipe.as_ptr(), 0o644) }, 0);
        let to = dir.path().join("out.tar.gz");
        pack(&files, &to, u64::MAX).unwrap();
        let gz = flate2::read::GzDecoder::new(std::fs::File::open(&to).unwrap());
        let mut archive = tar::Archive::new(gz);
        let mut found = Vec::new();
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let name = entry
                .path()
                .unwrap()
                .to_string_lossy()
                .trim_end_matches('/')
                .to_string();
            let kind = entry.header().entry_type();
            let mode = entry.header().mode().unwrap();
            let link = entry.link_name().unwrap().map(|to| to.to_path_buf());
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            assert!(
                !text.contains("package's"),
                "{name} carries what is outside"
            );
            found.push((name, kind, mode, link, text));
        }
        let names: Vec<&str> = found.iter().map(|one| one.0.as_str()).collect();
        assert_eq!(
            names,
            [
                "deep",
                "deep/er",
                "deep/er/file.txt",
                "file-link",
                "folder-link",
                "run.sh"
            ]
        );
        let file = &found[2];
        assert!(file.1.is_file());
        assert_eq!(file.4, "inside");
        for (at, to) in [(3, outside.join("secret")), (4, outside.clone())] {
            assert!(found[at].1.is_symlink(), "{:?}", found[at]);
            assert_eq!(found[at].3.as_deref(), Some(to.as_path()));
        }
        assert_eq!(found[5].2 & 0o777, 0o755);
        // A release's folder that is itself a link is not packed.
        let linked = dir.path().join("linked");
        std::os::unix::fs::symlink(&files, &linked).unwrap();
        assert!(pack(&linked, &dir.path().join("other.tar.gz"), u64::MAX).is_err());
    }

    #[test]
    fn a_package_names_no_server_folder() {
        for folder in [
            "/server",
            "/server/",
            " /server/etc ",
            "/server/var/lib/rast",
        ] {
            assert!(no_server_folder(folder).is_err(), "{folder}");
        }
        for folder in ["", "/home/projects/site", "/servers/x", "/shared/server"] {
            assert!(no_server_folder(folder).is_ok(), "{folder}");
        }
    }

    #[test]
    fn a_capped_writer_stops_at_its_size() {
        let mut capped = Capped {
            inner: Vec::new(),
            left: 4,
        };
        assert!(capped.write_all(b"abcd").is_ok());
        let error = capped.write_all(b"e").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::FileTooLarge);
    }
}
