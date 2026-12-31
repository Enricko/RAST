//! The person's own app windows for an app package (host API 10): RAST AI
//! works in the WordCraft window on the person's desktop, the one they see
//! and edit in, the way an agent drives a running app.
//!
//! * A desktop page says it is open with its event stream
//!   (`GET /api/events?page=<id>`, one random id per page):
//!   [`Desk::connect`] while the stream lasts. A window's session on the
//!   server (host API 8) is no page of the person's.
//! * The package asks (`POST /v1/users/{id}/desktop/requests`
//!   `{app, method, params, page?, window?, waitMs?}`). The account's pages
//!   hear `desktop.request` `{id, app, page}`, without the parameters (they
//!   may carry a document), and one claims it
//!   (`POST /api/desktop/requests/{id}/claim` `{page}` →
//!   `{app, method, params, window}`): the first page, or only the page the
//!   request names. Its desktop hands the request to its window of the app
//!   (`DesktopActions.request`) and answers
//!   (`POST /api/desktop/requests/{id}/answer`
//!   `{page, ok, result | error, code?, window?}`).
//! * The package gets that answer, `{ok, result | error, page, window}`, or
//!   `{ok: false, code, error}` from RAST: `no_page` (no page of the account
//!   is open, or none took the request in [`CLAIM_LIMIT`]), `page_gone` (the
//!   page named, or the page that took it, closed: its stream was gone for
//!   [`GONE_AFTER`]), `timeout` or `busy` (too many requests wait).

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use axum::{
    extract::{DefaultBodyLimit, Path, State},
    routing::post,
    Extension, Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::oneshot;

use crate::{
    auth::{window::WindowScope, AuthUser},
    error::{AppError, AppResult},
    events::EventBus,
    state::AppState,
};

/// The event the account's pages hear for a request.
pub const EVENT: &str = "desktop.request";
/// How long a request waits for a page to take it.
pub const CLAIM_LIMIT: Duration = Duration::from_secs(6);
/// How long a page whose stream closed still counts as open (a reconnect).
pub const GONE_AFTER: Duration = Duration::from_secs(8);
/// How long a request waits for its answer unless it says.
pub const DEFAULT_WAIT: Duration = Duration::from_secs(120);
/// The longest a request waits for its answer.
pub const MAX_WAIT: Duration = Duration::from_secs(30 * 60);
/// Requests waiting at once (all accounts).
const MAX_PENDING: usize = 256;
/// Pages known at once (all accounts).
const MAX_PAGES: usize = 4096;
/// The largest request or answer: a document goes in it as base64.
pub const MAX_BODY: usize = 48 * 1024 * 1024;
/// The longest error an answer carries.
const MAX_ERROR: usize = 2000;

/// The account's open desktop pages, and the requests waiting for them.
#[derive(Default)]
pub struct Desk {
    inner: Mutex<Inner>,
}

#[derive(Default)]
struct Inner {
    pages: HashMap<String, Page>,
    requests: HashMap<String, Pending>,
}

struct Page {
    user_id: i64,
    /// Its open event streams (a page reconnects with a new one).
    streams: u32,
    /// When its last stream closed.
    left: Option<Instant>,
}

impl Page {
    fn here(&self, now: Instant) -> bool {
        self.streams > 0
            || self
                .left
                .is_some_and(|at| now.duration_since(at) < GONE_AFTER)
    }
}

struct Pending {
    user_id: i64,
    app: String,
    method: String,
    params: Value,
    /// Only this page may take it.
    page: Option<String>,
    window: Option<String>,
    hand: Option<String>,
    claimed: Option<String>,
    on_claim: Option<oneshot::Sender<String>>,
    on_answer: Option<oneshot::Sender<Value>>,
}

/// What a package asks of the account's pages.
#[derive(Debug, Clone)]
pub struct Ask {
    pub app: String,
    pub method: String,
    pub params: Value,
    pub page: Option<String>,
    pub window: Option<String>,
    pub wait: Duration,
    /// Asked by the account's command line for somebody of this name
    /// ([`crate::cli::hand`]): only the account's own pages take it, and what
    /// it makes them send is marked.
    pub hand: Option<String>,
}

/// A page's stream is open while this lives.
pub struct PageGuard {
    desk: Arc<Desk>,
    page: String,
}

impl Drop for PageGuard {
    fn drop(&mut self) {
        let mut inner = self.desk.lock();
        if let Some(page) = inner.pages.get_mut(&self.page) {
            page.streams = page.streams.saturating_sub(1);
            if page.streams == 0 {
                page.left = Some(Instant::now());
            }
        }
    }
}

/// A request that no longer waits leaves the list.
struct Forget<'a> {
    desk: &'a Desk,
    id: String,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.desk.lock().requests.remove(&self.id);
    }
}

/// A page's id as pages make them (`p-` and letters, digits, `-`, `_`).
pub fn page_id(value: &str) -> bool {
    value.starts_with("p-") && plain(value, 64)
}

fn plain(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// A method a window may be asked for (`engine.execute`, `rast.open`, …).
pub fn method_name(value: &str) -> bool {
    (3..=64).contains(&value.len())
        && value.contains('.')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn failed(code: &str, error: &str) -> Value {
    json!({"ok": false, "code": code, "error": error})
}

impl Inner {
    fn page_here(&self, user_id: i64, page: &str, now: Instant) -> bool {
        self.pages
            .get(page)
            .is_some_and(|p| p.user_id == user_id && p.here(now))
    }
}

impl Desk {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A page of the account opened its event stream (none for an id that
    /// is not a page's, or one another account uses).
    pub fn connect(self: &Arc<Self>, user_id: i64, page: &str) -> Option<PageGuard> {
        if !page_id(page) {
            return None;
        }
        let mut inner = self.lock();
        let now = Instant::now();
        if inner.pages.len() >= MAX_PAGES {
            inner.pages.retain(|_, p| p.here(now));
            if inner.pages.len() >= MAX_PAGES && !inner.pages.contains_key(page) {
                return None;
            }
        }
        let entry = inner.pages.entry(page.to_string()).or_insert(Page {
            user_id,
            streams: 0,
            left: None,
        });
        if entry.user_id != user_id {
            return None;
        }
        entry.streams += 1;
        entry.left = None;
        Some(PageGuard {
            desk: self.clone(),
            page: page.to_string(),
        })
    }

    /// The account's open desktop pages.
    pub fn open_pages(&self, user_id: i64) -> usize {
        let now = Instant::now();
        self.lock()
            .pages
            .values()
            .filter(|p| p.user_id == user_id && p.here(now))
            .count()
    }

    fn page_here(&self, user_id: i64, page: &str) -> bool {
        self.lock().page_here(user_id, page, Instant::now())
    }

    /// Ask one of the account's pages, and wait for its answer.
    pub async fn ask(&self, events: &EventBus, user_id: i64, ask: Ask) -> Value {
        match &ask.page {
            Some(page) if !self.page_here(user_id, page) => {
                return failed("page_gone", "that page of the account is closed")
            }
            None if self.open_pages(user_id) == 0 => {
                return failed("no_page", "no desktop page of the account is open")
            }
            _ => {}
        }
        let mut bytes = [0u8; 18];
        rand::rng().fill_bytes(&mut bytes);
        let id = URL_SAFE_NO_PAD.encode(bytes);
        let (claim_tx, claim_rx) = oneshot::channel();
        let (answer_tx, mut answer_rx) = oneshot::channel();
        {
            let mut inner = self.lock();
            if inner.requests.len() >= MAX_PENDING {
                return failed("busy", "too many requests wait for the account's pages");
            }
            inner.requests.insert(
                id.clone(),
                Pending {
                    user_id,
                    app: ask.app.clone(),
                    method: ask.method,
                    params: ask.params,
                    page: ask.page.clone(),
                    window: ask.window,
                    hand: ask.hand,
                    claimed: None,
                    on_claim: Some(claim_tx),
                    on_answer: Some(answer_tx),
                },
            );
        }
        let _forget = Forget {
            desk: self,
            id: id.clone(),
        };
        events.publish_user(
            EVENT,
            user_id,
            json!({"id": id, "app": ask.app, "page": ask.page}),
        );
        let page = match tokio::time::timeout(CLAIM_LIMIT, claim_rx).await {
            Ok(Ok(page)) => page,
            _ if ask.page.is_some() => {
                return failed("page_gone", "that page of the account did not take it")
            }
            _ => return failed("no_page", "no desktop page of the account took it"),
        };
        let gone = |code: &str, error: String| json!({"ok": false, "code": code, "error": error, "page": page});
        let deadline = Instant::now() + ask.wait;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                answer = &mut answer_rx => {
                    return answer.unwrap_or_else(|_| gone("page_gone", "the page that took it closed".into()));
                }
                _ = tick.tick() => {
                    if !self.page_here(user_id, &page) {
                        return gone("page_gone", "the page that took it closed".into());
                    }
                    if Instant::now() >= deadline {
                        return gone("timeout", format!("the page did not answer in {} seconds", ask.wait.as_secs()));
                    }
                }
            }
        }
    }

    /// A page takes a request: what it asks (none when another page took
    /// it, it names another page, or it no longer waits).
    /// `visitor`: the page is somebody's who visits the account's desktop.
    pub fn claim(&self, user_id: i64, id: &str, page: &str, visitor: bool) -> Option<Value> {
        let mut inner = self.lock();
        if !inner.page_here(user_id, page, Instant::now()) {
            return None;
        }
        let pending = inner.requests.get_mut(id)?;
        if pending.user_id != user_id
            || pending.claimed.is_some()
            || (visitor && pending.hand.is_some())
            || pending.page.as_deref().is_some_and(|only| only != page)
        {
            return None;
        }
        pending.on_claim.take()?.send(page.to_string()).ok()?;
        pending.claimed = Some(page.to_string());
        Some(json!({
            "app": pending.app,
            "method": pending.method,
            "params": std::mem::take(&mut pending.params),
            "window": pending.window,
            "hand": pending.hand,
        }))
    }

    /// The page that took a request answers it (false: it did not take
    /// it, or the request no longer waits).
    pub fn answer(&self, user_id: i64, id: &str, page: &str, answer: Value) -> bool {
        let mut inner = self.lock();
        let ours = inner
            .requests
            .get(id)
            .is_some_and(|p| p.user_id == user_id && p.claimed.as_deref() == Some(page));
        if !ours {
            return false;
        }
        let Some(mut pending) = inner.requests.remove(id) else {
            return false;
        };
        pending
            .on_answer
            .take()
            .is_some_and(|tx| tx.send(answer).is_ok())
    }
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/desktop/requests/{id}/claim", post(claim))
        .route(
            "/api/desktop/requests/{id}/answer",
            post(answer).layer(DefaultBodyLimit::max(MAX_BODY)),
        )
}

#[derive(Deserialize)]
struct ClaimBody {
    page: String,
}

/// POST /api/desktop/requests/{id}/claim — this page takes the request.
async fn claim(
    State(state): State<AppState>,
    user: AuthUser,
    window: Option<Extension<WindowScope>>,
    Path(id): Path<String>,
    Json(body): Json<ClaimBody>,
) -> AppResult<Json<Value>> {
    if window.is_some() {
        return Err(AppError::Forbidden(
            "a window's session on the server takes no requests for the desktop",
        ));
    }
    if !plain(&id, 64) || !page_id(&body.page) {
        return Err(AppError::bad_request(
            "give the request's id and the page's",
        ));
    }
    state
        .desk
        .claim(user.id, &id, &body.page, user.visit.is_some())
        .map(Json)
        .ok_or_else(|| AppError::conflict("another page took it, or it no longer waits"))
}

#[derive(Deserialize)]
struct AnswerBody {
    page: String,
    ok: bool,
    #[serde(default)]
    result: Value,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    window: Option<String>,
}

/// The answer as the package gets it.
fn answer_value(body: AnswerBody) -> Value {
    let mut answer = json!({"ok": body.ok, "page": body.page});
    if body.ok {
        answer["result"] = body.result;
    } else {
        let error = body.error.as_deref().map(str::trim).unwrap_or("");
        answer["error"] = json!(if error.is_empty() {
            "the app could not do it".to_string()
        } else {
            error.chars().take(MAX_ERROR).collect()
        });
        if let Some(code) = body.code.filter(|c| plain(c, 32)) {
            answer["code"] = json!(code);
        }
    }
    if let Some(window) = body.window.filter(|w| plain(w, 64)) {
        answer["window"] = json!(window);
    }
    answer
}

/// POST /api/desktop/requests/{id}/answer — the window's answer.
async fn answer(
    State(state): State<AppState>,
    user: AuthUser,
    window: Option<Extension<WindowScope>>,
    Path(id): Path<String>,
    Json(body): Json<AnswerBody>,
) -> AppResult<axum::http::StatusCode> {
    if window.is_some() {
        return Err(AppError::Forbidden(
            "a window's session on the server takes no requests for the desktop",
        ));
    }
    if !plain(&id, 64) || !page_id(&body.page) {
        return Err(AppError::bad_request(
            "give the request's id and the page's",
        ));
    }
    let page = body.page.clone();
    if state.desk.answer(user.id, &id, &page, answer_value(body)) {
        Ok(axum::http::StatusCode::NO_CONTENT)
    } else {
        Err(AppError::conflict(
            "this page did not take it, or it no longer waits",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(page: Option<&str>) -> Ask {
        Ask {
            app: "wordcraft".into(),
            method: "engine.execute".into(),
            params: json!({"command": "file.save"}),
            page: page.map(str::to_string),
            window: Some("w-1".into()),
            wait: Duration::from_secs(5),
            hand: None,
        }
    }

    /// The request's id, from the event the account's pages hear.
    async fn heard(rx: &mut tokio::sync::broadcast::Receiver<crate::events::Event>) -> String {
        let event = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.kind, EVENT);
        assert!(event.data.get("params").is_none(), "{}", event.data);
        event.data["id"].as_str().unwrap().to_string()
    }

    #[test]
    fn pages_are_open_while_their_stream_is() {
        let desk = Arc::new(Desk::default());
        assert_eq!(desk.open_pages(7), 0);
        assert!(desk.connect(7, "not-a-page").is_none());
        let first = desk.connect(7, "p-one").unwrap();
        let again = desk.connect(7, "p-one").unwrap();
        // Another account never takes a page's id.
        assert!(desk.connect(8, "p-one").is_none());
        assert_eq!(desk.open_pages(7), 1);
        assert_eq!(desk.open_pages(8), 0);
        drop(first);
        assert_eq!(desk.open_pages(7), 1);
        drop(again);
        // Closed, but a reconnect is still on its way for a while.
        assert_eq!(desk.open_pages(7), 1);
        desk.lock().pages.get_mut("p-one").unwrap().left =
            Some(Instant::now() - GONE_AFTER - Duration::from_secs(1));
        assert_eq!(desk.open_pages(7), 0);
    }

    #[tokio::test]
    async fn a_page_takes_a_request_and_answers_it() {
        let desk = Arc::new(Desk::default());
        let events = EventBus::new();
        let mut rx = events.subscribe();
        let _page = desk.connect(7, "p-one").unwrap();
        let _other = desk.connect(7, "p-two").unwrap();
        let asking = {
            let (desk, events) = (desk.clone(), events.clone());
            tokio::spawn(async move { desk.ask(&events, 7, ask(None)).await })
        };
        let id = heard(&mut rx).await;
        // Not another account's page.
        let _stranger = desk.connect(8, "p-three").unwrap();
        assert!(desk.claim(8, &id, "p-three", false).is_none());
        let taken = desk.claim(7, &id, "p-one", false).unwrap();
        assert_eq!(taken["method"], "engine.execute");
        assert_eq!(taken["params"]["command"], "file.save");
        assert_eq!(taken["window"], "w-1");
        // The first page has it.
        assert!(desk.claim(7, &id, "p-two", false).is_none());
        assert!(!desk.answer(7, &id, "p-two", json!({"ok": true})));
        let body = AnswerBody {
            page: "p-one".into(),
            ok: true,
            result: json!({"saved": true}),
            error: None,
            code: None,
            window: Some("w-1".into()),
        };
        assert!(desk.answer(7, &id, "p-one", answer_value(body)));
        let answer = asking.await.unwrap();
        assert_eq!(
            answer,
            json!({"ok": true, "page": "p-one", "result": {"saved": true}, "window": "w-1"})
        );
        assert!(desk.lock().requests.is_empty());
    }

    #[tokio::test]
    async fn only_the_page_named_takes_it() {
        let desk = Arc::new(Desk::default());
        let events = EventBus::new();
        let mut rx = events.subscribe();
        let _one = desk.connect(7, "p-one").unwrap();
        let _two = desk.connect(7, "p-two").unwrap();
        let asking = {
            let (desk, events) = (desk.clone(), events.clone());
            tokio::spawn(async move { desk.ask(&events, 7, ask(Some("p-two"))).await })
        };
        let id = heard(&mut rx).await;
        assert!(desk.claim(7, &id, "p-one", false).is_none());
        assert!(desk.claim(7, &id, "p-two", false).is_some());
        let body = AnswerBody {
            page: "p-two".into(),
            ok: false,
            result: Value::Null,
            error: Some("  ".into()),
            code: Some("window_closed".into()),
            window: None,
        };
        assert!(desk.answer(7, &id, "p-two", answer_value(body)));
        let answer = asking.await.unwrap();
        assert_eq!(answer["ok"], false);
        assert_eq!(answer["code"], "window_closed");
        assert_eq!(answer["error"], "the app could not do it");
    }

    #[tokio::test]
    async fn without_a_page_it_says_so_at_once() {
        let desk = Arc::new(Desk::default());
        let events = EventBus::new();
        let answer = desk.ask(&events, 7, ask(None)).await;
        assert_eq!(answer["code"], "no_page");
        let _page = desk.connect(7, "p-one").unwrap();
        let answer = desk.ask(&events, 7, ask(Some("p-gone"))).await;
        assert_eq!(answer["code"], "page_gone");
    }

    #[tokio::test]
    async fn a_page_that_closes_while_it_works_ends_the_wait() {
        let desk = Arc::new(Desk::default());
        let events = EventBus::new();
        let mut rx = events.subscribe();
        let page = desk.connect(7, "p-one").unwrap();
        let asking = {
            let (desk, events) = (desk.clone(), events.clone());
            tokio::spawn(async move { desk.ask(&events, 7, ask(None)).await })
        };
        let id = heard(&mut rx).await;
        assert!(desk.claim(7, &id, "p-one", false).is_some());
        drop(page);
        desk.lock().pages.get_mut("p-one").unwrap().left =
            Some(Instant::now() - GONE_AFTER - Duration::from_secs(1));
        let answer = tokio::time::timeout(Duration::from_secs(4), asking)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answer["code"], "page_gone");
        assert_eq!(answer["page"], "p-one");
        assert!(desk.lock().requests.is_empty());
    }

    #[test]
    fn method_names_are_plain() {
        assert!(method_name("engine.execute"));
        assert!(method_name("rast.open"));
        assert!(!method_name("open"));
        assert!(!method_name("engine.execute()"));
        assert!(!method_name(&"a.".repeat(40)));
    }
}
