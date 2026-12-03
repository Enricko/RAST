//! The fonts RAST gives the web page apps in its windows (see
//! [`crate::fonts`]), for every signed-in account.
//!
//! - `GET /api/fonts`: `{"fonts": [{"file", "family", "style", "fullName",
//!   "postscriptName", "size", "version"}], "getting": bool}` (`getting`:
//!   RAST is fetching fonts of its set now; more come).
//! - `GET /api/fonts/file/{file}?v=<version>`: the font file. With the
//!   listing's `version`, the browser keeps it for good (a changed file has
//!   another version).

use std::collections::HashMap;

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, HeaderValue, StatusCode},
    response::Response,
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};
use tokio_util::io::ReaderStream;

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    fonts,
    state::AppState,
    storage::safe_path,
};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/fonts", get(list_fonts))
        .route("/api/fonts/file/{file}", get(font_file))
}

/// GET /api/fonts — the fonts the apps get.
async fn list_fonts(State(state): State<AppState>, _user: AuthUser) -> AppResult<Json<Value>> {
    let folder = fonts::dir(&state.config);
    let listed = tokio::task::spawn_blocking(move || fonts::list(&folder))
        .await
        .map_err(AppError::from)?;
    Ok(Json(
        json!({ "fonts": listed, "getting": fonts::getting() }),
    ))
}

/// GET /api/fonts/file/{file} — one font file.
async fn font_file(
    State(state): State<AppState>,
    _user: AuthUser,
    Path(file): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Response> {
    let folder = fonts::dir(&state.config);
    let found = tokio::task::spawn_blocking(move || fonts::find(&folder, &file))
        .await
        .map_err(AppError::from)?;
    let Some((path, meta, media_type)) = found else {
        return Err(AppError::NotFound("no such font"));
    };
    let opened = safe_path::open_read_no_follow_async(&path).await?;
    let opened_meta = opened.metadata().await?;
    safe_path::verify_same_inode(&opened_meta, &meta)?;
    let length = opened_meta.len();
    let current = query
        .get("v")
        .is_some_and(|v| *v == fonts::version_of(&opened_meta));
    let mut response = Response::new(Body::from_stream(ReaderStream::new(
        tokio::io::AsyncReadExt::take(opened, length),
    )));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(media_type));
    if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
        headers.insert(header::CONTENT_LENGTH, value);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if current {
            "private, max-age=31536000, immutable"
        } else {
            "private, no-cache"
        }),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Ok(response)
}
