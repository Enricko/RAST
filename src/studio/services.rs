//! What runs beside a web app as long as the app does ([`Service`]), such as
//! its database: RAST readies its folder, the Docker worker runs it
//! (`worker/webapps/services.rs`), and it ends with its app. Its data stays
//! until the app is deleted, or somebody deletes the data.

use std::{collections::HashSet, io, path::Path};

use super::{
    containers::{app_dir, service_dir, Beside, Request, Service},
    deploy::{last_words, with_last_words},
};
use crate::{codeserver::Refused, state::AppState};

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
