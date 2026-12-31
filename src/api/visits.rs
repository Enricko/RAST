//! Visits (see [`crate::auth::visit`]): the account's page makes, keeps and
//! ends them; a visitor's browser enters and leaves.
//!
//! | Route | Who | |
//! | --- | --- | --- |
//! | `GET /api/visits` | the account; a visitor | `{visits: [{id, name, device, full, since, entered}], apps}` (`apps`: those that may let people in while no page is open, `POST /api/auth/window-consents`); a visitor gets `{you: {name, host}}` instead |
//! | `POST /api/visits` | the account | `{name, device?, full?}` → `{id, ticket}` |
//! | `POST /api/visits/{id}/keep` | the account | every half minute, or the visit ends |
//! | `DELETE /api/visits/{id}` | the account | ends it at once |
//! | `POST /api/visit/enter` | whoever has the ticket | `{ticket}`: signs this browser in to the desktop, and keeps its own sign-in for later |
//! | `POST /api/visit/leave` | a visitor's browser | ends the visit; `{home}` says whether its own sign-in is back |
//!
//! `visits.changed` tells the account's pages that one began or ended.

use axum::{
    extract::{ConnectInfo, Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use std::net::SocketAddr;

use crate::{
    audit::{self, AuditLog},
    auth::{
        self,
        middleware::origin_allowed,
        session,
        visit::{self, Ended, Maker, Rights, HOME_COOKIE},
        window, AuthUser,
    },
    db,
    error::{AppError, AppResult},
    state::AppState,
    users,
};

/// Tells an account's pages that somebody came or left.
pub const EVENT: &str = "visits.changed";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/visits", get(list).post(open))
        .route("/api/visits/{id}", delete(end))
        .route("/api/visits/{id}/keep", post(keep))
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/api/visit/enter", post(enter))
        .route("/api/visit/leave", post(leave))
}

fn changed(state: &AppState, user_id: i64) {
    state.events.publish_user(EVENT, user_id, json!({}));
}

/// Signs visitors out whose visit is over.
pub(crate) async fn over(state: &AppState, visits: Vec<Ended>, why: &str) {
    for visit in visits {
        if let Some(session) = &visit.session {
            if let Err(error) = session::revoke(&state.db, session).await {
                tracing::warn!(%error, "could not end the session of a visit");
            }
            super::auth::sessions_changed(state, visit.user_id);
            let account = users::find_by_id(&state.db, visit.user_id)
                .await
                .ok()
                .flatten();
            let name = account.map(|user| user.username).unwrap_or_default();
            // What they started with files stops where it is.
            let actor = format!("{name} ({} visiting)", visit.name);
            if let Err(error) = state.jobs.cancel_of(visit.user_id, &actor).await {
                tracing::warn!(%error, "could not stop the jobs of a visit");
            }
            let log = AuditLog::new("visit.end")
                .object("user", visit.user_id.to_string())
                .anonymous(name)
                .success()
                .detail(format!("{} on {}: {why}", visit.name, visit.device));
            audit::record_with_events(&state.db, &state.events, log).await;
        }
        changed(state, visit.user_id);
    }
}

/// Whether whoever made visits to this account still may; an app also has to
/// be there, and open to the account.
async fn goes_on(state: &AppState, user_id: i64, by: &Maker, same: bool) -> AppResult<bool> {
    if let Maker::App(app) = by {
        let Some(app) = state.apps.get(app) else {
            return Ok(false);
        };
        let user = match crate::apphost::host_api::acting_user(state, user_id).await {
            Ok(user) => user,
            // The account is gone, or turned off.
            Err(AppError::NotFound(_) | AppError::Forbidden(_)) => return Ok(false),
            Err(error) => return Err(error),
        };
        if !crate::apphost::proxy::may_open(state, &user, &app).await? {
            return Ok(false);
        }
    }
    visit::goes_on(&state.db, user_id, by, same).await
}

/// Visits nobody keeps end by themselves.
pub fn watch(state: AppState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            over(&state, visit::lapsed(), "nobody kept it open").await;
            for (user_id, by, same) in visit::makers() {
                if matches!(goes_on(&state, user_id, &by, same).await, Ok(false)) {
                    let ended = visit::end_by(user_id, &by, same);
                    over(&state, ended, "the account's sign-in or consent ended").await;
                }
            }
        }
    });
}

async fn list(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<serde_json::Value>> {
    if let Some(scope) = &user.visit {
        let host = match user.display_name.trim() {
            "" => user.username.as_str(),
            name => name,
        };
        return Ok(Json(json!({ "you": { "name": scope.name, "host": host } })));
    }
    // Apps that may let people in while no page of the account is open.
    let apps: Vec<String> =
        sqlx::query_scalar("SELECT caller FROM window_consents WHERE user_id = ? AND app_id = ?")
            .bind(user.id)
            .bind(window::VISITS)
            .fetch_all(&state.db)
            .await?;
    Ok(Json(
        json!({ "visits": visit::list(user.id), "apps": apps }),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Open {
    name: String,
    #[serde(default)]
    device: String,
    #[serde(default)]
    full: bool,
    /// With all the account has ([`window::SAME`]).
    #[serde(default)]
    pub(crate) same: bool,
    /// Somebody without an account, who came by an app's page for them.
    #[serde(default)]
    pub(crate) guest: bool,
}

/// One line of ordinary letters: it stands in lists and logs.
fn words(text: &str, most: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control() && !matches!(*c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}'))
        .take(most)
        .collect::<String>()
        .trim()
        .to_string()
}

async fn open(
    State(state): State<AppState>,
    user: AuthUser,
    Json(asked): Json<Open>,
) -> AppResult<Response> {
    if asked.same {
        let message = "an app the account allowed to brings people in with all it has";
        return Err(AppError::bad_request(message));
    }
    let by = Maker::Session(user.session_id.clone());
    make(&state, &user, by, &asked)
}

/// Makes a visit to this account's desktop, for its page or for an app it
/// allowed to: the answer has the ticket.
pub(crate) fn make(
    state: &AppState,
    user: &AuthUser,
    by: Maker,
    asked: &Open,
) -> AppResult<Response> {
    let (name, device) = (words(&asked.name, 60), words(&asked.device, 60));
    if name.is_empty() {
        return Err(AppError::bad_request("a visitor needs a name"));
    }
    let rights = match asked {
        Open { same: true, .. } => Rights::Same,
        Open { full: true, .. } => Rights::Apps,
        _ => Rights::Files,
    };
    let (id, ticket) = visit::open(user, by, &name, &device, rights, asked.guest)
        .ok_or(AppError::conflict("too many visitors are here already"))?;
    let mut response = Json(json!({ "id": id, "ticket": ticket })).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    changed(state, user.id);
    Ok(response)
}

/// The sessions of visits that go on last a little longer.
pub(crate) async fn prolong(state: &AppState, sessions: &[String]) -> AppResult<()> {
    for session in sessions {
        sqlx::query("UPDATE sessions SET expires_at = ? WHERE id = ? AND revoked_at IS NULL")
            .bind(db::now_ms() + visit::KEPT.as_millis() as i64)
            .bind(session)
            .execute(&state.db)
            .await?;
    }
    Ok(())
}

async fn keep(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    let session = visit::keep(user.id, &id).ok_or(AppError::NotFound("this visit is over"))?;
    prolong(&state, session.as_slice()).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn end(
    State(state): State<AppState>,
    user: AuthUser,
    Path(id): Path<String>,
) -> AppResult<StatusCode> {
    let visit = visit::end(user.id, &id).ok_or(AppError::NotFound("this visit is over"))?;
    over(&state, vec![visit], "ended by the account").await;
    Ok(StatusCode::NO_CONTENT)
}

/// The browser's own sign-in, where the session it uses is none of a visit.
async fn own(
    state: &AppState,
    headers: &HeaderMap,
) -> AppResult<Option<(String, session::SessionRecord)>> {
    let Some(token) = auth::cookie_value(headers, session::SESSION_COOKIE) else {
        return Ok(None);
    };
    let record = session::validate(&state.db, &token, state.config.session_ttl_hours).await?;
    Ok(record.map(|record| (token, record)))
}

fn cookie(state: &AppState, name: &str, value: &str, path: &str, seconds: u64) -> HeaderValue {
    let secure = if state.config.secure_cookies {
        "; Secure"
    } else {
        ""
    };
    auth::cookie_header(format!(
        "{name}={value}; Path={path}; HttpOnly; SameSite=Lax; Max-Age={seconds}{secure}"
    ))
}

/// Only RAST's visit routes see a visitor's own sign-in meanwhile.
const HOME_PATH: &str = "/api/visit";

#[derive(Deserialize)]
struct Enter {
    ticket: String,
}

async fn enter(
    State(state): State<AppState>,
    peer: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    headers: HeaderMap,
    Json(asked): Json<Enter>,
) -> AppResult<Response> {
    if !origin_allowed(&headers, &state.config) {
        return Err(AppError::Forbidden("cross-origin request rejected"));
    }
    let own = own(&state, &headers).await?;
    let gone = || AppError::Forbidden("this visit is over; ask again");
    let (id, user_id, agent) = visit::take(&asked.ticket).ok_or_else(gone)?;
    let end = |why: &'static str| {
        let state = state.clone();
        let visit = visit::end(user_id, &id);
        async move { over(&state, visit.into_iter().collect(), why).await }
    };
    if own.as_ref().is_some_and(|(_, record)| {
        record.user_id == user_id && !visit::is_agent(&record.user_agent)
    }) {
        end("it is the visitor's own desktop").await;
        return Err(AppError::conflict("this is your own desktop"));
    }
    let Some(account) = users::find_by_id(&state.db, user_id)
        .await?
        .filter(|user| user.active)
    else {
        end("the account is closed").await;
        return Err(gone());
    };
    let peer = peer.map_or(
        std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
        |axum::Extension(ConnectInfo(at))| at.ip(),
    );
    let ip = auth::client_ip(&headers, peer, &state.config).to_string();
    let new = session::create_visit(&state.db, user_id, &ip, &agent).await?;
    let same = visit::list(user_id)
        .iter()
        .any(|visit| visit.id == id && visit.same);
    if !visit::entered(&id, &new.session_id) {
        session::revoke(&state.db, &new.session_id).await?;
        return Err(gone());
    }
    let host = match account.display_name.trim() {
        "" => account.username.clone(),
        name => name.to_string(),
    };
    let mut response = Json(json!({ "host": host })).into_response();
    let hours = visit::LONGEST.as_secs();
    let out = response.headers_mut();
    match own {
        // From one desktop to the next: the visitor's own sign-in stays put away.
        Some((_, record)) if visit::is_agent(&record.user_agent) => {
            over(
                &state,
                visit::end_with(&record.session_id),
                "went on to another desktop",
            )
            .await;
        }
        Some((token, record)) => {
            let until = db::now_ms() + (hours as i64 + 3600) * 1000;
            session::outlast(&state.db, &record, until).await?;
            out.append(
                header::SET_COOKIE,
                cookie(&state, HOME_COOKIE, &token, HOME_PATH, hours + 3600),
            );
        }
        // The last visit is over already: their own sign-in still waits.
        None if waiting(&state, &headers).await?.is_some() => {}
        None => {
            out.append(
                header::SET_COOKIE,
                cookie(&state, HOME_COOKIE, "", HOME_PATH, 0),
            );
        }
    }
    out.append(
        header::SET_COOKIE,
        cookie(&state, session::SESSION_COOKIE, &new.token, "/", hours),
    );
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    super::auth::sessions_changed(&state, user_id);
    let log = AuditLog::new("visit.enter")
        .object("user", user_id.to_string())
        .anonymous(account.username)
        .success()
        .ip(ip)
        .detail(format!(
            "{}{}",
            agent.trim_start_matches("RAST visit: "),
            if same {
                ", with the same access as the account"
            } else {
                ""
            }
        ));
    audit::record_with_events(&state.db, &state.events, log).await;
    changed(&state, user_id);
    Ok(response)
}

/// The visitor's own sign-in that waits in this browser, where it still counts.
async fn waiting(state: &AppState, headers: &HeaderMap) -> AppResult<Option<String>> {
    let Some(token) = auth::cookie_value(headers, HOME_COOKIE) else {
        return Ok(None);
    };
    let record = session::validate(&state.db, &token, state.config.session_ttl_hours).await?;
    Ok(record
        .filter(|record| record.visit.is_none())
        .map(|_| token))
}

/// The cookies of a browser whose visit is over: its own sign-in, where it
/// still counts, or none. (True: it is back.)
async fn homeward(state: &AppState, headers: &HeaderMap, out: &mut HeaderMap) -> AppResult<bool> {
    let hours = state.config.session_ttl_hours;
    let home = waiting(state, headers).await?;
    match &home {
        Some(token) => {
            out.append(
                header::SET_COOKIE,
                auth::cookie_header(auth::session_cookie(
                    token,
                    hours,
                    state.config.secure_cookies,
                )),
            );
        }
        None => {
            for value in auth::clear_cookies(state.config.secure_cookies) {
                out.append(header::SET_COOKIE, auth::cookie_header(value));
            }
        }
    }
    out.append(
        header::SET_COOKIE,
        cookie(state, HOME_COOKIE, "", HOME_PATH, 0),
    );
    Ok(home.is_some())
}

async fn leave(State(state): State<AppState>, headers: HeaderMap) -> AppResult<Response> {
    if !origin_allowed(&headers, &state.config) {
        return Err(AppError::Forbidden("cross-origin request rejected"));
    }
    if let Some((_, record)) = own(&state, &headers).await? {
        if !visit::is_agent(&record.user_agent) {
            // Nobody visits from here: nothing changes.
            return Ok(Json(json!({ "home": true })).into_response());
        }
        over(&state, visit::end_with(&record.session_id), "left").await;
    }
    let mut cookies = HeaderMap::new();
    let home = homeward(&state, &headers, &mut cookies).await?;
    let mut response = Json(json!({ "home": home })).into_response();
    response.headers_mut().extend(cookies);
    Ok(response)
}
