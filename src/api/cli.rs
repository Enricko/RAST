//! What the commands of the account's workspaces ask it ([`crate::cli`]):
//!
//! * `GET /api/cli/asks` → `{asks:[{id, line, input, cwd, from, kind, about}]}`: the
//!   commands that wait for the person's word (`kind`: what can be allowed for
//!   a while, `docker restart`; null for one that is asked about every time);
//! * `POST /api/cli/asks/{id}` `{answer: "once" | "awhile" | "no"}` → `{}`;
//!   404 when it no longer waits;
//! * `DELETE /api/cli/asks` → `{}`: takes back what was allowed for a while,
//!   and every question, and keeps `rast desktop` away for 30 seconds (Stop).
//!
//! The event `cli.ask` (without data) says that the list changed. Somebody
//! who visits the desktop sees and answers none of them, whatever else they
//! may do: these are the account's own programs.

use axum::{
    extract::{Path, State},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    auth::AuthUser,
    cli::{asks::Answer, EVENT},
    error::{AppError, AppResult},
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/cli/asks", get(list).delete(forget))
        .route("/api/cli/asks/{id}", post(answer))
}

fn themselves(user: &AuthUser) -> AppResult<()> {
    match user.visit {
        Some(_) => Err(AppError::Forbidden(
            "only the account itself answers its commands",
        )),
        None => Ok(()),
    }
}

async fn list(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    themselves(&user)?;
    Ok(Json(json!({"asks": state.cli.asks.open(user.id)})))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Said {
    answer: String,
}

async fn answer(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
    Json(said): Json<Said>,
) -> AppResult<Json<Value>> {
    themselves(&user)?;
    let answer = match said.answer.as_str() {
        "once" => Answer::Once,
        "awhile" => Answer::Awhile,
        "no" => Answer::No,
        _ => return Err(AppError::bad_request("the answer is once, awhile or no")),
    };
    if !state.cli.asks.answer(user.id, &id, answer) {
        return Err(AppError::NotFound("this command no longer waits"));
    }
    state.events.publish_user(EVENT, user.id, json!({}));
    Ok(Json(json!({})))
}

async fn forget(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    themselves(&user)?;
    state.cli.stop(user.id);
    state.events.publish_user(EVENT, user.id, json!({}));
    Ok(Json(json!({})))
}
