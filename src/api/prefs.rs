//! Small choices that go with an account to every browser: the folders
//! pinned in File Station and how it shows files, Notepad's letters, where
//! files lie on the desktop.
//!
//! - `GET /api/prefs`: `{"items": {name: text}}`.
//! - `POST /api/prefs` `{"set": {name: text}, "remove": [name]}`: the
//!   account's other open pages hear it as `prefs.changed` `{set, remove,
//!   origin}`, `origin` being the page that says so (`X-RAST-Desktop`).
//!
//! The desktop reads and writes them (`frontend/src/core/prefs.ts`); what an
//! app keeps of its work belongs elsewhere. They lie beside what web page
//! apps keep in their pages (`web_storage`), under a name no app can have.

use axum::response::IntoResponse;
use axum::{extract::State, http::HeaderMap, response::Response, routing::get, Json, Router};
use serde_json::{json, Value};

use super::webstorage::{change_local, local_items, no_store, LocalChanges};
use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    state::AppState,
};

/// Whose they are in `web_storage` (an app's id has no space).
const OWNER: &str = "the desktop";
pub const CHANGED: &str = "prefs.changed";

const MAX_NAME: usize = 128;
const MAX_VALUE: usize = 64 * 1024;
const MAX_ITEMS: usize = 256;
/// All of an account's.
const MAX_BYTES: i64 = 512 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/prefs", get(get_prefs).post(change_prefs))
}

async fn get_prefs(State(state): State<AppState>, user: AuthUser) -> AppResult<Response> {
    let items = local_items(&state.db, user.id, OWNER).await?;
    Ok(no_store(Json(json!({ "items": items })).into_response()))
}

async fn change_prefs(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(changes): Json<LocalChanges>,
) -> AppResult<Json<Value>> {
    checked(&changes).map_err(AppError::bad_request)?;
    change_local(&state.db, user.id, OWNER, &changes, MAX_BYTES).await?;
    state.events.publish_user(
        CHANGED,
        user.id,
        json!({
            "set": changes.set,
            "remove": changes.remove,
            "origin": super::desktop::origin(&headers),
        }),
    );
    Ok(Json(json!({ "ok": true })))
}

fn checked(changes: &LocalChanges) -> Result<(), String> {
    if changes.clear {
        return Err("choices are removed by their names".into());
    }
    if changes.set.len() + changes.remove.len() > MAX_ITEMS {
        return Err(format!("at most {MAX_ITEMS} choices at once"));
    }
    let named = |name: &String| {
        !name.is_empty() && name.len() <= MAX_NAME && !name.chars().any(char::is_control)
    };
    if let Some(name) = changes
        .set
        .keys()
        .chain(&changes.remove)
        .find(|n| !named(n))
    {
        return Err(format!("not a name of a choice: {name:?}"));
    }
    match changes
        .set
        .iter()
        .find(|(_, value)| value.len() > MAX_VALUE)
    {
        Some((name, _)) => Err(format!("{name} is longer than {MAX_VALUE} bytes")),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(name: &str, value: &str) -> LocalChanges {
        LocalChanges {
            set: [(name.to_string(), value.to_string())].into(),
            ..LocalChanges::default()
        }
    }

    #[test]
    fn choices_have_short_names_and_values() {
        assert!(checked(&set("rast.files.view", "large")).is_ok());
        assert!(checked(&set("", "x")).is_err());
        assert!(checked(&set("a\nb", "x")).is_err());
        assert!(checked(&set(&"n".repeat(MAX_NAME + 1), "x")).is_err());
        assert!(checked(&set("big", &"x".repeat(MAX_VALUE + 1))).is_err());
        assert!(checked(&LocalChanges {
            clear: true,
            ..LocalChanges::default()
        })
        .is_err());
        let many = LocalChanges {
            remove: (0..=MAX_ITEMS).map(|i| format!("n{i}")).collect(),
            ..LocalChanges::default()
        };
        assert!(checked(&many).is_err());
    }

    #[test]
    fn no_app_can_be_called_like_their_owner() {
        assert!(OWNER.contains(' '));
    }
}
