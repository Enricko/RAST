//! Compilation is a read-only operation until the worker produces a valid
//! workspace and the account's original session is confirmed a second time.
use std::{collections::HashSet, sync::Mutex as StdMutex};

use super::*;
use crate::auth::rate_limit::{Decision, RateLimiter};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OpenSource {
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SaveSource {
    path: String,
    source: String,
    revision: Option<String>,
}

#[derive(Serialize)]
pub(super) struct Source {
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<String>,
    revision: String,
}

pub(super) async fn open_source(
    State(state): State<AppState>,
    user: AuthUser,
    Json(OpenSource { path }): Json<OpenSource>,
) -> AppResult<Json<Source>> {
    let app = authorize(&state, &user).await?;
    let (source, revision) = files::load_source(&state, &user, &path).await?;
    recheck(&state, &user, &app).await?;
    Ok(Json(Source {
        path,
        source: Some(source),
        revision,
    }))
}

pub(super) async fn save_source(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<SaveSource>,
) -> AppResult<Json<Source>> {
    // Finish a staged File Station write (including quota rollback on error)
    // even if the tab closes while the file is being saved.
    let guard = state.circuit.lock(user.id).await;
    tokio::spawn(async move {
        let _guard = guard;
        authorize(&state, &user).await?;
        let revision = files::save_source(
            &state,
            &user,
            &req.path,
            req.revision.as_deref(),
            &req.source,
        )
        .await?;
        Ok(Json(Source {
            path: req.path,
            source: None,
            revision,
        }))
    })
    .await?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Compile {
    board: Board,
    source: String,
    generation: Option<String>,
}

pub(super) struct Builds {
    active: StdMutex<HashSet<i64>>,
    rate: RateLimiter,
}

impl Default for Builds {
    fn default() -> Self {
        Self {
            active: StdMutex::default(),
            rate: RateLimiter::new(20, Duration::from_secs(60)),
        }
    }
}

pub(super) struct Permit<'a>(&'a Builds, i64);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.1);
    }
}

impl Builds {
    pub(super) fn reserve(&self, owner: i64) -> AppResult<Permit<'_>> {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if active.len() >= 2 || active.contains(&owner) {
            return Err(AppError::TooManyRequests {
                retry_after_secs: 5,
                message: "Compiler is busy",
            });
        }
        if let Decision::Limited { retry_after_secs } = self.rate.check(&owner.to_string()) {
            return Err(AppError::TooManyRequests {
                retry_after_secs,
                message: "Too many builds",
            });
        }
        active.insert(owner);
        Ok(Permit(self, owner))
    }
}

// Called only while holding the account lock. Do not recover a pending open
// here: a rejected build must never stop a simulator or write its metadata.
pub(super) async fn snapshot(
    state: &AppState,
    user: &AuthUser,
    app: &App,
    generation: &Option<String>,
) -> AppResult<Option<Project>> {
    let project = Project::read(state, user.id).await?;
    if project.as_ref().is_some_and(|p| p.pending_open.is_some()) {
        return Err(changed());
    }
    let worker = Worker::new(state, user.id, &app.version, project.as_ref());
    // The request's board is the build target. The original board belongs to
    // the project snapshot compared after compilation and used for Stop.
    if generation.is_some()
        && (*generation != worker.generation || project.as_ref().is_none_or(|p| !p.matches(app)))
    {
        return Err(changed());
    }
    let current = worker.call(Op::Status, &[]).await?;
    if current.generation != *generation {
        return Err(changed());
    }
    Ok(project)
}

pub(super) async fn compile_run(
    State(state): State<AppState>,
    user: AuthUser,
    Json(req): Json<Compile>,
) -> AppResult<Json<Status>> {
    files::check_sketch(&req.source)?;
    if req.source.is_empty() {
        return Err(AppError::bad_request("Source is empty"));
    }
    let app = authorize(&state, &user).await?;
    // Keep ownership of the permit across client disconnects, like execute().
    tokio::spawn(async move {
        let _permit = state.circuit.builds.reserve(user.id)?;
        let before = {
            let _guard = state.circuit.lock(user.id).await;
            recheck(&state, &user, &app).await?;
            snapshot(&state, &user, &app, &req.generation).await?
        };
        // Never hold the simulator lock during the compiler RPC or ZIP scan:
        // Stop, Save, status, display attachment and revocation can all proceed.
        let mut compiler = Worker::new(&state, user.id, &app.version, None);
        compiler.board = req.board;
        let result = compiler.call(Op::Compile, req.source.as_bytes()).await;
        recheck(&state, &user, &app).await?;
        let bytes = files::compiled(result?.bytes, req.board).await?;
        let _guard = state.circuit.lock(user.id).await;
        recheck(&state, &user, &app).await?;
        if snapshot(&state, &user, &app, &req.generation).await? != before {
            return Err(changed());
        }
        let previous = req
            .generation
            .as_ref()
            .map(|_| Worker::new(&state, user.id, &app.version, before.as_ref()));
        boot(
            &state,
            &user,
            &app,
            previous.as_ref(),
            Workspace {
                bytes,
                board: req.board,
                path: None,
                revision: None,
                studio: false,
            },
        )
        .await
    })
    .await?
}

#[cfg(test)]
#[path = "compile_tests.rs"]
mod tests;
