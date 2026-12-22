//! The circuit editor. Its project lives in the window and in a file; a run
//! carries the files and the diagram, and only the worker executes them.
use std::collections::BTreeMap;

use axum::http::StatusCode;

use super::*;

const MAX_DIAGRAM: usize = 512 * 1024;
const MAX_FILES: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Run {
    board: Board,
    files: BTreeMap<String, String>,
    diagram: serde_json::Map<String, serde_json::Value>,
    generation: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum Ran {
    /// Nothing changed: the person has to correct these first.
    Mistakes {
        mistakes: serde_json::Value,
    },
    Started(Status),
}

/// Has the worker get its containers ready. The window asks when it opens, so
/// that the first run does not wait for Docker.
pub(super) async fn prepare(
    State(state): State<AppState>,
    user: AuthUser,
) -> AppResult<StatusCode> {
    let app = authorize(&state, &user).await?;
    tokio::spawn(async move {
        let mut worker = Worker::new(&state, user.id, &app.version, None);
        worker.studio = true;
        if let Err(error) = worker.call(Op::Prepare, &[]).await {
            tracing::debug!(%error, "RAST Circuit Studio is not ready ahead of time");
        }
    });
    Ok(StatusCode::ACCEPTED)
}

pub(super) async fn run(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<Run>,
) -> AppResult<Json<Ran>> {
    let encode = |value: serde_json::Value| value.to_string().into_bytes();
    let files = encode(serde_json::json!({"board": req.board, "files": req.files}));
    let diagram = encode(req.diagram.into());
    if files.len() > MAX_FILES {
        return Err(AppError::PayloadTooLarge("The code is larger than 1 MiB"));
    }
    if diagram.len() > MAX_DIAGRAM {
        return Err(AppError::PayloadTooLarge(
            "The circuit is larger than 512 KiB",
        ));
    }
    let app = authorize(&state, &user).await?;
    let (board, generation) = (req.board, req.generation);
    // Goes on when the client leaves, like `compile_run`.
    tokio::spawn(async move {
        let _permit = state.circuit.builds.reserve(user.id)?;
        let before = {
            let _guard = state.circuit.lock(user.id).await;
            recheck(&state, &user, &app).await?;
            compile::snapshot(&state, &user, &app, &generation).await?
        };
        let mut compiler = Worker::new(&state, user.id, &app.version, None);
        compiler.board = board;
        compiler.studio = true;
        let built = compiler.call(Op::Compile, &files).await;
        recheck(&state, &user, &app).await?;
        let built = built?;
        if let Some(mistakes) = built.mistakes {
            return Ok(Json(Ran::Mistakes { mistakes }));
        }
        let mut bytes = (diagram.len() as u32).to_le_bytes().to_vec();
        bytes.extend(diagram);
        bytes.extend(built.bytes);

        let _guard = state.circuit.lock(user.id).await;
        recheck(&state, &user, &app).await?;
        if compile::snapshot(&state, &user, &app, &generation).await? != before {
            return Err(changed());
        }
        let previous = generation
            .as_ref()
            .map(|_| Worker::new(&state, user.id, &app.version, before.as_ref()));
        let started = boot(
            &state,
            &user,
            &app,
            previous.as_ref(),
            Workspace {
                bytes,
                studio: true,
                board,
                path: None,
                revision: None,
            },
        )
        .await?;
        Ok(Json(Ran::Started(started.0)))
    })
    .await?
}
