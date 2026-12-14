//! Pull request previews: an app from Git with previews on deploys each pull
//! request (merge request) to its branch, from the same repository, as an
//! app of its own at `pr-<n>--<name>` (`/app/pr-<n>--<name>/`, and under
//! the base domain). It has the app's settings, deploy key and Variables,
//! not its domains or its database, and goes when the request is closed or
//! merged, or when previews are turned off.

use std::time::Duration;

use sqlx::SqlitePool;

use super::{deploy, get_project, SandboxProject};
use crate::{
    db::now_ms,
    error::{AppError, AppResult},
    state::AppState,
};

/// The most previews one app has at once.
pub const MAX_PREVIEWS: i64 = 10;

/// A preview's name. An app's own name never has `--` in it
/// ([`super::clean_slug`]), so the two never meet. The number goes first:
/// a name such as `ab--…` is not a name a certificate is given for (its
/// third and fourth letters are hyphens), `pr-7--ab` is.
pub fn slug(app: &str, number: u64) -> String {
    format!("pr-{number}--{app}")
}

/// The app's previews.
pub async fn of_app(pool: &SqlitePool, id: &str) -> AppResult<Vec<SandboxProject>> {
    let rows = sqlx::query(
        "SELECT * FROM sandbox_projects WHERE preview_of = ? AND preview_of != ''
         ORDER BY preview_number",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    Ok(rows.iter().map(super::row_to_project).collect())
}

async fn find(pool: &SqlitePool, id: &str, number: u64) -> AppResult<Option<SandboxProject>> {
    let row =
        sqlx::query("SELECT * FROM sandbox_projects WHERE preview_of = ? AND preview_number = ?")
            .bind(id)
            .bind(i64::try_from(number).unwrap_or(i64::MAX))
            .fetch_optional(pool)
            .await?;
    Ok(row.as_ref().map(super::row_to_project))
}

/// The pull request's preview, made from the app when it has none yet:
/// its id.
pub async fn open(
    state: &AppState,
    app: &SandboxProject,
    number: u64,
    git_ref: &str,
) -> AppResult<String> {
    if let Some(preview) = find(&state.db, &app.id, number).await? {
        return Ok(preview.id);
    }
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM sandbox_projects WHERE preview_of = ?")
            .bind(&app.id)
            .fetch_one(&state.db)
            .await?;
    if count >= MAX_PREVIEWS {
        return Err(AppError::conflict(format!(
            "this app has {MAX_PREVIEWS} previews already; close a pull request first"
        )));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    let name: String = format!("{} · PR #{number}", app.name)
        .chars()
        .take(80)
        .collect();
    // Its settings, deploy key and Variables are the app's.
    sqlx::query(
        "INSERT INTO sandbox_projects
            (id, owner_id, name, slug, folder, mode, build_command, command, public_dir,
             test_command, health_path, before_live, persist, visibility, git_url, git_branch,
             git_key, git_public_key, env, preview_of, preview_number, deployed,
             created_at, updated_at)
         SELECT ?, owner_id, ?, ?, folder, mode, build_command, command, public_dir,
             test_command, health_path, before_live, persist, visibility, git_url, ?,
             git_key, git_public_key, env, id, ?, 0, ?, ?
         FROM sandbox_projects WHERE id = ?",
    )
    .bind(&id)
    .bind(&name)
    .bind(slug(&app.slug, number))
    .bind(git_ref)
    .bind(i64::try_from(number).unwrap_or(i64::MAX))
    .bind(now)
    .bind(now)
    .bind(&app.id)
    .execute(&state.db)
    .await?;
    if let Ok(Some(preview)) = get_project(&state.db, &id).await {
        super::changed(state, &preview, "created");
    }
    tracing::info!(app = %app.id, number, "a pull request's preview was made");
    Ok(id)
}

/// Remove the pull request's preview, once no deploy of it runs.
pub async fn close(state: &AppState, app: &SandboxProject, number: u64) -> AppResult<()> {
    let Some(preview) = find(&state.db, &app.id, number).await? else {
        return Ok(());
    };
    let state = state.clone();
    tokio::spawn(async move { remove_when_free(&state, &preview).await });
    Ok(())
}

/// Remove every preview of the app (previews turned off).
pub async fn close_all(state: &AppState, app: &SandboxProject) -> AppResult<()> {
    for preview in of_app(&state.db, &app.id).await? {
        let state = state.clone();
        tokio::spawn(async move { remove_when_free(&state, &preview).await });
    }
    Ok(())
}

async fn remove_when_free(state: &AppState, preview: &SandboxProject) {
    for _ in 0..(45 * 60 / 5) {
        if !state.studio.is_busy(&preview.id) {
            match deploy::remove(state, preview).await {
                Ok(()) => {
                    tracing::info!(preview = %preview.id, "a pull request's preview was removed");
                    return;
                }
                // It started a deploy in between: the next look.
                Err(AppError::Conflict(_)) => {}
                Err(error) => {
                    tracing::warn!(preview = %preview.id, %error, "cannot remove a preview");
                    return;
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_previews_name_is_never_an_apps_own() {
        let name = slug("shop", 12);
        assert_eq!(name, "pr-12--shop");
        assert_ne!(&slug("ab", 7)[2..4], "--");
        // What people type is cleaned to a name without `--`.
        assert_ne!(super::super::clean_slug(&name).unwrap(), name);
    }
}
