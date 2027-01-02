//! What runs beside a web app as long as the app does, whichever release is
//! live (host API 26): its database, say. RAST knows none of them: the
//! package says which image, with what, where it keeps its data and how to
//! ask whether it is ready.

use super::*;
use crate::{
    apphost::host_api,
    storage::transfer,
    studio::{
        containers::{service_dir, Beside, Service},
        services,
    },
};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/v1/engine/apps/{id}/services", get(list))
        .route(
            "/v1/engine/apps/{id}/services/{name}",
            put(make).delete(end),
        )
        .route("/v1/engine/apps/{id}/services/{name}/output", get(said))
        .route("/v1/engine/apps/{id}/services/{name}/exec", post(ask))
        .route("/v1/engine/apps/{id}/services/{name}/save", post(save))
        .route("/v1/engine/apps/{id}/services/{name}/load", post(load))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceInput {
    image: String,
    #[serde(default)]
    command: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    data: String,
    #[serde(default)]
    ready: String,
    limits: Option<Limits>,
    /// The release that waits for it: it is at the step `database`.
    release: Option<u32>,
}

/// The app, when `name` can be the name of what runs beside it.
async fn beside(
    state: &AppState,
    app: &App,
    id: &str,
    name: &str,
) -> Result<SandboxProject, Refusal> {
    let project = engine_app(state, app, id).await?;
    if containers::valid_part(name) {
        return Ok(project);
    }
    Err(bad(
        "bad_service",
        "give it a name of lower-case letters, digits and hyphens, at most 24",
    ))
}

/// PUT …: this runs beside the app from now on, where the app's containers
/// find it by its name. The same again changes nothing; something else takes
/// its place, and its data stays. Answers once it is ready.
async fn make(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, name)): Path<(String, String)>,
    Json(input): Json<ServiceInput>,
) -> Answer {
    let project = beside(&state, &app, &id, &name).await?;
    check_env(&input.env)?;
    let limits = match input.limits {
        Some(chosen) => check_app_limits(chosen, Host::read())?,
        None => crate::resources::for_role(&state.db, crate::auth::Role::Admin).await,
    };
    let service = Service {
        image: input.image.trim().to_string(),
        command: input.command,
        env: input.env,
        data: input.data,
        ready: input.ready,
        limits,
    };
    service.check().map_err(|why| bad("bad_service", &why))?;
    let busy = hold(&state, &project).await?;
    owner_of(&state, &project).await?;
    if let Some(number) = input.release {
        deploy::set_stage(&state, &project.id, number, "database").await;
    }
    let made = services::start(&state, &project.id, &name, service).await;
    drop(busy);
    studio::changed(&state, &project, "engine");
    Ok(Json(match made {
        Ok(made) => json!({ "ok": true, "made": made }),
        Err(error) => json!({ "ok": false, "error": error }),
    })
    .into_response())
}

/// GET …/services: what runs beside the app, how it does, and what its data
/// takes.
async fn list(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path(id): Path<String>,
) -> Answer {
    let project = engine_app(&state, &app, &id).await?;
    let all = services::list(&state, Some(&project.id))
        .await
        .map_err(|why| conflict("unavailable", &why))?;
    let mut items = Vec::with_capacity(all.len());
    for Beside {
        name,
        image,
        running,
        restarts,
        code,
        ..
    } in all
    {
        let data = service_dir(&state.config.data_dir, &project.id, &name).join("data");
        let bytes = transfer::tree_size(&data).await.unwrap_or(0);
        items.push(json!({
            "name": name, "image": image, "running": running, "restarts": restarts,
            "code": code, "bytes": bytes,
        }));
    }
    Ok(Json(json!({ "items": items })).into_response())
}

#[derive(Debug, Deserialize)]
struct EndQuery {
    /// What it kept goes as well.
    #[serde(default)]
    data: bool,
}

async fn end(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, name)): Path<(String, String)>,
    Query(query): Query<EndQuery>,
) -> Answer {
    let project = beside(&state, &app, &id, &name).await?;
    let busy = hold(&state, &project).await?;
    services::end(&state, &project.id, &name)
        .await
        .map_err(|why| conflict("unavailable", &why))?;
    if query.data {
        let folder = service_dir(&state.config.data_dir, &project.id, &name);
        deploy::remove_tree(folder)
            .await
            .map_err(|error| AppError::internal(format!("cannot remove its data: {error}")))?;
    }
    drop(busy);
    studio::changed(&state, &project, "engine");
    Ok(Json(json!({ "ok": true })).into_response())
}

async fn said(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, name)): Path<(String, String)>,
    Query(query): Query<LinesQuery>,
) -> Answer {
    let project = beside(&state, &app, &id, &name).await?;
    let request = Request::Logs {
        app: project.id.clone(),
        release: 0,
        lines: query.lines.unwrap_or(200).clamp(1, MAX_LINES),
        part: String::new(),
        service: name,
    };
    let said = state.studio.client.call(&request).await;
    let said = said.map_or(json!([]), |mut answer| answer["lines"].take());
    Ok(Json(json!({ "lines": said })).into_response())
}

#[derive(Debug, Deserialize)]
struct AskInput {
    command: String,
    /// How long it may take ([`containers::MAX_EXEC_MINUTES`] at most).
    minutes: Option<u32>,
}

/// POST …/exec: a command in it.
async fn ask(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, name)): Path<(String, String)>,
    Json(input): Json<AskInput>,
) -> Answer {
    let project = beside(&state, &app, &id, &name).await?;
    let command = clean_command(&input.command, true)?;
    owner_of(&state, &project).await?;
    let (ok, output) = services::run(&state, &project.id, &name, command, input.minutes).await;
    Ok(Json(json!({ "ok": ok, "output": plain(&output, MAX_OUTPUT) })).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveInput {
    /// Whose files the copy goes into.
    user_id: i64,
    dir: String,
    name: String,
    command: String,
    minutes: Option<u32>,
}

/// POST …/save: a copy of what it has, as an account's file. `command`
/// writes it to `$RAST_FILE`.
async fn save(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, name)): Path<(String, String)>,
    Json(input): Json<SaveInput>,
) -> Answer {
    let project = beside(&state, &app, &id, &name).await?;
    let command = clean_command(&input.command, true)?;
    owner_of(&state, &project).await?;
    let user = host_api::acting_user(&state, input.user_id).await?;
    let (entry, output) = services::save(
        &state,
        (&project.id, &name),
        &user,
        (&input.dir, &input.name),
        (&command, input.minutes),
    )
    .await?;
    let output = plain(&output, MAX_OUTPUT);
    Ok(Json(json!({ "ok": entry.is_some(), "entry": entry, "output": output })).into_response())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LoadInput {
    /// Whose file it is.
    user_id: i64,
    path: String,
    command: String,
    minutes: Option<u32>,
}

/// POST …/load: an account's file for it. `command` reads it from
/// `$RAST_FILE`.
async fn load(
    State(state): State<AppState>,
    Extension(app): Extension<Arc<App>>,
    Path((id, name)): Path<(String, String)>,
    Json(input): Json<LoadInput>,
) -> Answer {
    let project = beside(&state, &app, &id, &name).await?;
    let command = clean_command(&input.command, true)?;
    owner_of(&state, &project).await?;
    let user = host_api::acting_user(&state, input.user_id).await?;
    let (ok, output) = services::load(
        &state,
        (&project.id, &name),
        &user,
        &input.path,
        (&command, input.minutes),
    )
    .await?;
    Ok(Json(json!({ "ok": ok, "output": plain(&output, MAX_OUTPUT) })).into_response())
}
