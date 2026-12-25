//! Pages that extensions show in RAST Code ("webviews"), out of the account's
//! own program ([`super::EDITOR`]).
//!
//! The window hands such a page to the program under a long name it made up,
//! and shows it in a frame from `/api/rast-code/webview/<key>/<name>/`; the
//! files of the page follow below that. Somebody else wrote the page, so it
//! runs in an origin of its own ([`POLICY`]): it has no session, reads nothing
//! of RAST's and keeps nothing in the browser. Its requests carry no session
//! either, so the key in the address stands for it: made for one session of
//! one account ([`address`]), it opens only that account's running program,
//! there only these pages, and it ends with the session.
//!
//! The account's terminals and extensions run beside the program and could
//! answer in its place. So nothing it answers counts as a page of RAST's: here
//! the policy is RAST's own, whatever the answer says, and everything else it
//! answers (`/api/rast-code/server/…`) is for the window to read, never for
//! the browser to run ([`as_data`]).

use axum::{
    extract::{Path, Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode, Uri},
    response::{IntoResponse, Response},
};

use super::{proxy::serve_from, workspaces::account};
use crate::{auth::AuthUser, state::AppState};

/// Where the pages are, followed by the key.
const PREFIX: &str = "/api/rast-code/webview/";
const PURPOSE: &str = "rast code webviews";

/// What a page may do: run its scripts and use the web, as it would in VS
/// Code, in an opaque origin (`sandbox` without `allow-same-origin`, also when
/// it is opened in a tab of its own).
const POLICY: &str = "sandbox allow-scripts allow-forms allow-modals allow-popups allow-downloads allow-pointer-lock; \
default-src 'none'; \
script-src 'self' 'unsafe-inline' 'unsafe-eval' 'wasm-unsafe-eval' blob: https:; \
style-src 'self' 'unsafe-inline' https:; img-src 'self' data: blob: https:; font-src 'self' data: https:; \
media-src 'self' data: blob: https:; connect-src 'self' data: blob: https: wss:; worker-src 'self' blob:; \
child-src 'self' blob:; frame-src https:; form-action 'none'; frame-ancestors 'self'; base-uri 'self'";

/// For every other answer of the program, should one be opened as a page.
const DATA_POLICY: &str =
    "sandbox; default-src 'none'; style-src 'unsafe-inline'; img-src data:; frame-ancestors 'self'";

/// What an answer may say about itself. Cookies, policies, where to go next
/// and all else stay here.
const KEPT: &[&str] = &[
    "content-type",
    "content-length",
    "content-encoding",
    "etag",
    "last-modified",
    "cache-control",
    "vary",
];

fn message(user: i64, session: &str) -> String {
    format!("{user}:{session}")
}

/// Where the window of `user` finds the pages of its extensions, for as long
/// as its session lasts.
pub fn address(state: &AppState, user: &AuthUser) -> String {
    let key = state
        .secrets
        .hmac_hex(PURPOSE, message(user.id, &user.session_id).as_bytes());
    format!("{PREFIX}{}-{key}/", user.id)
}

/// Whose key it is, while the session it was made for is signed in.
async fn owner(state: &AppState, key: &str) -> Option<AuthUser> {
    let (id, key) = key.split_once('-')?;
    let id: i64 = id.parse().ok()?;
    let sessions = sqlx::query_scalar::<_, String>(
        "SELECT id FROM sessions WHERE user_id = ? AND revoked_at IS NULL AND expires_at > ?",
    )
    .bind(id)
    .bind(crate::db::now_ms())
    .fetch_all(&state.db)
    .await
    .ok()?;
    let session = sessions.into_iter().find(|session| {
        state
            .secrets
            .verify_hmac_hex(PURPOSE, message(id, session).as_bytes(), key)
    })?;
    let mut user = account(state, id).await.ok()??;
    user.session_id = session;
    (!user.must_change_password).then_some(user)
}

/// `GET /api/rast-code/webview/{key}/{*path}`: a page of an extension, or a
/// file it shows.
pub async fn serve(
    State(state): State<AppState>,
    Path((key, _)): Path<(String, String)>,
    mut request: Request,
) -> Response {
    // Said again each time: it may be open a moment later.
    let refused = || {
        let keep = [(header::CACHE_CONTROL, "no-store")];
        (StatusCode::NOT_FOUND, keep).into_response()
    };
    let Some(user) = owner(&state, &key).await else {
        return refused();
    };
    if crate::api::editor::open_to(&state, &user).await.is_err() {
        return refused();
    }
    // As it came, still encoded: the program reads it like any address.
    let Some(target) = request
        .uri()
        .path()
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once('/'))
        .and_then(|(_, path)| format!("/webview/{path}").parse::<Uri>().ok())
    else {
        return refused();
    };
    *request.uri_mut() = target;
    for name in [header::COOKIE, header::UPGRADE] {
        request.headers_mut().remove(name);
    }
    let editor = state.editor.clone();
    as_page(serve_from(state, editor, user, request).await)
}

/// The answer with its body and what it may say about itself.
fn cleaned(mut response: Response, policy: &'static str) -> Response {
    let status = response.status();
    if status.is_informational() || (status.is_redirection() && status != StatusCode::NOT_MODIFIED)
    {
        return StatusCode::BAD_GATEWAY.into_response();
    }
    let mut headers = HeaderMap::new();
    for name in KEPT {
        if let Some(value) = response.headers().get(*name) {
            headers.insert(HeaderName::from_static(name), value.clone());
        }
    }
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, policy),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "SAMEORIGIN"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    *response.headers_mut() = headers;
    response
}

fn as_page(response: Response) -> Response {
    let mut response = cleaned(response, POLICY);
    let headers = response.headers_mut();
    // The origin is opaque: its fonts, modules and requests go with CORS.
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    // The address opens it, so nobody on the way keeps a copy.
    let cache = match headers.contains_key(header::ETAG) {
        true => "private, no-cache",
        false => "no-store",
    };
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
    response
}

/// An answer of the program that the window reads: at RAST's own address, so
/// it never runs there, neither as a page nor as a script or a style sheet.
pub(super) fn as_data(response: Response) -> Response {
    let mut response = cleaned(response, DATA_POLICY);
    let headers = response.headers_mut();
    let plain = headers
        .get(header::CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .is_none_or(|kind| {
            let kind = kind.to_ascii_lowercase();
            kind.contains("script") || kind.contains("css")
        });
    if plain {
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        );
    }
    response
}
