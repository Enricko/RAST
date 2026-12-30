//! WebSocket pass-through to an app's server (host API 12;
//! `docs/BROWSER-DESIGN.md` §17.3 and §17.9).
//!
//! An app lists exact paths below its `apiPrefix` in its signed manifest
//! (`app.server.webSockets`). A WebSocket upgrade to one of them is handled
//! here; every other request, upgrades to other paths included, goes through
//! the plain proxy (`proxy::send`), which drops `Upgrade` and `Connection`.
//!
//! Before the upgrade, RAST has run the sign-in and access layers of every
//! `/api/` route and [`super::proxy::may_open`]; [`open`] adds the
//! same-origin `Origin` check (as for terminals), "no query string", "the
//! server runs" and the socket limits. After it:
//!
//! 1. the page sends `{"type":"rast.start","csrf":"…"}` within 10 s; RAST
//!    verifies the token against the session and keeps the message;
//! 2. RAST connects to `app.sock` (the socket's owner is checked before a
//!    byte is written), sends the upgrade with `Host: rast-app` and the
//!    `X-Rast-*` identity headers, and takes 101 within 10 s;
//! 3. RAST sends `{"type":"rast.ready"}` and passes messages both ways
//!    unchanged (1 MiB from the page, 8 MiB from the app, at most 16 in
//!    flight each way), pings both sides every 30 s and closes after 90 s
//!    without an answer;
//! 4. every 60 s, and at once on `session.changed`, `user.changed`,
//!    `access.changed`, `package.changed`, `settings.changed` and
//!    `app.server`, the session and
//!    the account's access to the app are checked: 4401 (session gone) or
//!    4403 (access lost, or the account's role, name or display name no
//!    longer match what the app was told, or a password change or 2FA
//!    enrollment is pending), toward the page and the app alike; 1011 when
//!    a sync replaced the app. A send that takes longer than 15 s closes the
//!    socket with 1008 ("too slow"), so a page that stops reading frees the
//!    byte budgets it holds (16 MiB per direction and socket, 16 MiB per
//!    account and app, 64 MiB per app, 128 MiB per server).
//!
//! Messages, addresses and query strings are never logged.

use std::{
    collections::HashMap,
    net::IpAddr,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use axum::{
    extract::{
        ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade},
        FromRequestParts, Request,
    },
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use futures::{Sink, SinkExt, Stream, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::{
    net::UnixStream,
    sync::{mpsc, Notify, OwnedSemaphorePermit, Semaphore},
    task::JoinSet,
};
use tokio_tungstenite::{
    client_async_with_config,
    tungstenite::{
        self,
        client::IntoClientRequest,
        protocol::{frame::coding::CloseCode, frame::CloseFrame as AppCloseFrame, WebSocketConfig},
        Bytes, Message as AppMessage,
    },
    WebSocketStream,
};

use super::{proxy, App};
use crate::{
    api::terminal::same_origin,
    auth::{csrf, AuthUser, Role},
    db,
    error::AppError,
    state::AppState,
};

/// The page's first message comes within this time.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// The app's server takes the connection and answers 101 within this time.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest message from the page, and from the app.
const FROM_PAGE_MAX: usize = 1024 * 1024;
const FROM_APP_MAX: usize = 8 * 1024 * 1024;
/// Messages in flight in each direction.
const IN_FLIGHT: usize = 16;
/// Bytes in flight (queued or being written), counted per direction of a
/// socket, per account across its sockets of an app, per app and per
/// server, both directions together. A reader takes a message's length from
/// all four (in that order) before it forwards the message and reads the
/// next one; the writer gives it back after the message is written. A page
/// that stops reading therefore holds the app's sends back, and it holds at
/// most [`ACCOUNT_BYTES`] of what other accounts share. A writer that cannot
/// finish one send within [`WRITE_STALL`] closes its socket (1008) and gives
/// the bytes back.
///
/// What a server's sockets hold, at most: the server budget, 128 MiB; one
/// message per direction waiting for budget on each of the [`PER_SERVER`] =
/// 32 sockets, 32 × (1 MiB from the page + 8 MiB from the app) = 288 MiB;
/// and the write buffers the WebSocket library keeps at the size of the
/// largest message a socket sent, another 32 × 9 MiB = 288 MiB. 704 MiB
/// together, below rast.service's MemoryMax of 1 GiB. The last two parts are
/// reached only when every socket carries full-size messages at once.
const SOCKET_BYTES: usize = 16 * 1024 * 1024;
const ACCOUNT_BYTES: usize = 16 * 1024 * 1024;
const APP_BYTES: usize = 64 * 1024 * 1024;
const SERVER_BYTES: usize = 128 * 1024 * 1024;
/// One send to a side takes at most this long.
const WRITE_STALL: Duration = Duration::from_secs(15);
/// A reader that waits for budget shows the controller it is alive this often.
const WAIT_REFRESH: Duration = Duration::from_secs(5);
/// Both sides are pinged this often (Cloudflare Tunnel closes idle sockets)
/// and closed after [`DEAD_AFTER`] without a frame.
const PING_EVERY: Duration = Duration::from_secs(30);
const DEAD_AFTER: Duration = Duration::from_secs(90);
/// The session and the account's access are checked this often.
const RECHECK_EVERY: Duration = Duration::from_secs(60);
/// People without an account (`super::guests`) have places and bytes of their
/// own, so that they never take an account's. A connection is a stranger's
/// until the app says that it knows them ([`GUEST_KNOWN`]): within
/// [`STRANGER`], or it ends. Strangers have [`STRANGERS`]
/// places and never one of the [`GUESTS_INSIDE`] of those the app took in.
/// One address has [`GUESTS_PER_ADDRESS`] of both. Then the bytes in flight
/// for one socket, one address, and all of them; their pages send at most
/// [`GUEST_FROM_PAGE`] in one message, and get at most [`GUEST_FROM_APP`].
/// Counted as above, they hold 16 MiB + 16 x 2 x 1.5 MiB + 48 x 2 x 0.5 MiB =
/// 112 MiB at most.
const GUESTS_PER_ADDRESS: usize = 8;
const GUESTS_INSIDE: usize = 16;
const STRANGERS: usize = 48;
const STRANGER: Duration = Duration::from_secs(8);
const GUEST_SOCKET_BYTES: usize = 4 * 1024 * 1024;
const GUEST_ADDRESS_BYTES: usize = 8 * 1024 * 1024;
const GUEST_BYTES: usize = 16 * 1024 * 1024;
const GUEST_FROM_PAGE: usize = 512 * 1024;
const GUEST_FROM_APP: usize = 1024 * 1024;
/// How long a closing socket may take to finish its closing handshake.
const CLOSE_GRACE: Duration = Duration::from_secs(2);
/// Open sockets for one account and app, for one app and for the server.
const PER_ACCOUNT: usize = 8;
const PER_APP: usize = 32;
const PER_SERVER: usize = 32;

/// Events after which the session and the access are checked at once.
const RECHECK_KINDS: &[&str] = &[
    "session.changed",
    "user.changed",
    "access.changed",
    "package.changed",
    // An administrator allows an app's page for people without an account.
    super::guests::EVENT,
    // The mandatory 2FA policy is a setting.
    "settings.changed",
    // An app's server changed state: after a sync replaced the `App`, the
    // old one stops and publishes this, so the socket ends at once.
    super::SERVER_EVENT,
];

const SESSION_ENDED: (u16, &str) = (4401, "session ended");
const ACCESS_LOST: (u16, &str) = (4403, "access removed");
const APP_RESTARTED: (u16, &str) = (1011, "the app was restarted");
const TOO_SLOW: (u16, &str) = (1008, "too slow");
const TOO_MANY_GUESTS: (u16, &str) = (1013, "too many guests are here");

#[cfg(test)]
static START_TIMEOUT_MS_FOR_TESTS: AtomicU64 = AtomicU64::new(10_000);

fn start_timeout() -> Duration {
    #[cfg(test)]
    return Duration::from_millis(START_TIMEOUT_MS_FOR_TESTS.load(Ordering::SeqCst));
    #[cfg(not(test))]
    START_TIMEOUT
}

#[cfg(test)]
static STRANGER_MS_FOR_TESTS: AtomicU64 = AtomicU64::new(STRANGER.as_millis() as u64);

fn stranger() -> Duration {
    #[cfg(test)]
    return Duration::from_millis(STRANGER_MS_FOR_TESTS.load(Ordering::SeqCst));
    #[cfg(not(test))]
    STRANGER
}

// ---- socket counts ----------------------------------------------------------

/// What all apps' sockets share: their number and the server's byte budget
/// ([`SERVER_BYTES`]).
pub struct Shared {
    open: std::sync::atomic::AtomicUsize,
    most: usize,
    bytes: Arc<Semaphore>,
}

/// The same for people without an account.
#[derive(Clone)]
pub struct GuestShared {
    all: Arc<Shared>,
    /// Places of those the app does not know yet, and of those it does.
    strangers: Arc<Semaphore>,
    inside: Arc<Semaphore>,
}

impl Default for GuestShared {
    fn default() -> Self {
        Self {
            all: Arc::new(Shared {
                open: Default::default(),
                most: STRANGERS + GUESTS_INSIDE,
                bytes: Arc::new(Semaphore::new(GUEST_BYTES)),
            }),
            strangers: Arc::new(Semaphore::new(STRANGERS)),
            inside: Arc::new(Semaphore::new(GUESTS_INSIDE)),
        }
    }
}

impl Default for Shared {
    fn default() -> Self {
        Self {
            open: Default::default(),
            most: PER_SERVER,
            bytes: Arc::new(Semaphore::new(SERVER_BYTES)),
        }
    }
}

impl Shared {
    fn take(&self) -> bool {
        let mut now = self.open.load(Ordering::SeqCst);
        loop {
            if now >= self.most {
                return false;
            }
            match self
                .open
                .compare_exchange(now, now + 1, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return true,
                Err(actual) => now = actual,
            }
        }
    }

    fn release(&self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The WebSockets an app has open through the pass-through.
pub struct Sockets {
    counts: Mutex<Counts>,
    /// What is left of the app's byte budget ([`APP_BYTES`]).
    bytes: Arc<Semaphore>,
    /// One account's share of it ([`ACCOUNT_BYTES`]).
    share: usize,
    /// [`WRITE_STALL`], in milliseconds (a test shortens it).
    stall_ms: AtomicU64,
}

impl Default for Sockets {
    fn default() -> Self {
        Self {
            counts: Mutex::default(),
            bytes: Arc::new(Semaphore::new(APP_BYTES)),
            share: ACCOUNT_BYTES,
            stall_ms: AtomicU64::new(WRITE_STALL.as_millis() as u64),
        }
    }
}

#[derive(Default)]
struct Counts {
    total: usize,
    per_account: HashMap<i64, usize>,
    /// What is left of each account's share ([`ACCOUNT_BYTES`]) while it has
    /// sockets open.
    account_bytes: HashMap<i64, Arc<Semaphore>>,
}

/// One open socket in an app's count and the server's; the counts go down
/// when it drops.
struct SocketGuard {
    app: Arc<App>,
    shared: Arc<Shared>,
    account: i64,
    /// The place of somebody without an account; `account` is their address
    /// then.
    seat: Option<OwnedSemaphorePermit>,
}

impl SocketGuard {
    fn take(shared: &Arc<Shared>, app: &Arc<App>, account: i64) -> Option<Self> {
        if !shared.take() {
            return None;
        }
        if !app.sockets.take(account, PER_ACCOUNT, PER_APP) {
            shared.release();
            return None;
        }
        Some(Self {
            app: app.clone(),
            shared: shared.clone(),
            account,
            seat: None,
        })
    }

    fn take_guest(shared: &GuestShared, app: &Arc<App>, address: i64) -> Option<Self> {
        let seat = shared.strangers.clone().try_acquire_owned().ok()?;
        if !shared.all.take() {
            return None;
        }
        if !app
            .guest_sockets
            .take(address, GUESTS_PER_ADDRESS, STRANGERS + GUESTS_INSIDE)
        {
            shared.all.release();
            return None;
        }
        Some(Self {
            app: app.clone(),
            shared: shared.all.clone(),
            account: address,
            seat: Some(seat),
        })
    }

    /// The app knows this stranger: they give their place to the next one.
    fn come_in(&mut self, shared: &GuestShared) -> bool {
        match shared.inside.clone().try_acquire_owned() {
            Ok(seat) => {
                self.seat = Some(seat);
                true
            }
            Err(_) => false,
        }
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        let sockets = match self.seat.is_some() {
            true => &self.app.guest_sockets,
            false => &self.app.sockets,
        };
        sockets.release(self.account);
        self.shared.release();
    }
}

impl Sockets {
    /// Those of people without an account, counted by address.
    pub(super) fn for_guests() -> Self {
        Self {
            bytes: Arc::new(Semaphore::new(GUEST_BYTES)),
            share: GUEST_ADDRESS_BYTES,
            ..Self::default()
        }
    }

    /// Count one more socket for `account` unless a limit is reached.
    fn take(&self, account: i64, per_account: usize, per_app: usize) -> bool {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        let mine = counts.per_account.get(&account).copied().unwrap_or(0);
        if mine >= per_account || counts.total >= per_app {
            return false;
        }
        counts.per_account.insert(account, mine + 1);
        counts
            .account_bytes
            .entry(account)
            .or_insert_with(|| Arc::new(Semaphore::new(self.share)));
        counts.total += 1;
        true
    }

    fn write_stall(&self) -> Duration {
        Duration::from_millis(self.stall_ms.load(Ordering::Relaxed))
    }

    #[cfg(test)]
    fn set_write_stall(&self, stall: Duration) {
        self.stall_ms
            .store(stall.as_millis() as u64, Ordering::Relaxed);
    }

    /// The account's share of the byte budget (it has a socket open).
    fn account_bytes(&self, account: i64) -> Arc<Semaphore> {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        counts
            .account_bytes
            .entry(account)
            .or_insert_with(|| Arc::new(Semaphore::new(self.share)))
            .clone()
    }

    fn release(&self, account: i64) {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(mine) = counts.per_account.get_mut(&account) {
            *mine -= 1;
            if *mine == 0 {
                counts.per_account.remove(&account);
                counts.account_bytes.remove(&account);
            }
            counts.total = counts.total.saturating_sub(1);
        }
    }

    #[cfg(test)]
    fn open(&self) -> usize {
        self.counts.lock().unwrap().total
    }
}

// ---- before the upgrade -------------------------------------------------------

/// Whether `request` is a WebSocket upgrade for one of the paths the app's
/// signed manifest lists in `webSockets`.
pub(super) fn is_pass_through(app: &App, request: &Request) -> bool {
    let declared = app
        .spec
        .server
        .as_ref()
        .and_then(|server| server.web_sockets.as_ref())
        .is_some_and(|paths| paths.iter().any(|p| p == request.uri().path()));
    declared
        && request.method() == axum::http::Method::GET
        && has_token(request.headers(), header::UPGRADE, "websocket")
        && request.headers().contains_key(header::SEC_WEBSOCKET_KEY)
}

/// Whether a comma separated header holds `token` (ignoring case).
fn has_token(headers: &HeaderMap, name: header::HeaderName, token: &str) -> bool {
    headers
        .get_all(name)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|t| t.trim().eq_ignore_ascii_case(token))
}

/// The checks that come before the upgrade, then the upgrade itself.
pub(super) async fn open(
    state: &AppState,
    app: &Arc<App>,
    user: &AuthUser,
    ip: IpAddr,
    request: Request,
) -> Response {
    let (mut parts, _body) = request.into_parts();
    if !same_origin(&parts.headers, &state.config) {
        return AppError::Forbidden("WebSockets open only from the RAST page itself")
            .into_response();
    }
    if parts.uri.query().is_some() {
        return AppError::bad_request("a WebSocket address takes no query string").into_response();
    }
    if app.status().state != "running" {
        return AppError::unavailable(format!(
            "{} is not running; try again in a moment",
            app.name
        ))
        .into_response();
    }
    let Some(guard) = SocketGuard::take(&state.apps.ws, app, user.id) else {
        return too_many_sockets();
    };
    let upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, state).await {
        Ok(upgrade) => upgrade,
        Err(rejection) => return rejection.into_response(),
    };
    let ctx = Ctx {
        state: state.clone(),
        app: app.clone(),
        who: Who::Account(user.clone()),
        ip,
        path: parts.uri.path().to_string(),
    };
    upgrade
        .max_message_size(FROM_PAGE_MAX)
        .max_frame_size(FROM_PAGE_MAX)
        .on_upgrade(move |socket| run(socket, ctx, guard))
}

/// The same for the page of somebody without an account: no session, no CSRF
/// token and no name, on limits of their own. (The administrator's yes was
/// looked at before, see [`super::guests::live`].)
pub(super) async fn open_guest(
    state: &AppState,
    app: &Arc<App>,
    ip: IpAddr,
    since: i64,
    request: Request,
) -> Response {
    let Some(guests) = &app.spec.guests else {
        return AppError::NotFound("app not found").into_response();
    };
    let (mut parts, _body) = request.into_parts();
    if !same_origin(&parts.headers, &state.config) {
        return AppError::Forbidden("WebSockets open only from the page itself").into_response();
    }
    if parts.uri.query().is_some() {
        return AppError::bad_request("a WebSocket address takes no query string").into_response();
    }
    if app.status().state != "running" {
        return AppError::unavailable(format!(
            "{} is not running; try again in a moment",
            app.name
        ))
        .into_response();
    }
    let address = super::guests::neighborhood(ip);
    let Some(guard) = SocketGuard::take_guest(&state.apps.guest_ws, app, address) else {
        return too_many_sockets();
    };
    let upgrade = match WebSocketUpgrade::from_request_parts(&mut parts, state).await {
        Ok(upgrade) => upgrade,
        Err(rejection) => return rejection.into_response(),
    };
    let ctx = Ctx {
        state: state.clone(),
        app: app.clone(),
        who: Who::Guest { address, since },
        ip,
        path: guests.web_socket.clone(),
    };
    upgrade
        .max_message_size(GUEST_FROM_PAGE)
        .max_frame_size(GUEST_FROM_PAGE)
        .on_upgrade(move |socket| run(socket, ctx, guard))
}

fn too_many_sockets() -> Response {
    let mut response = Json(json!({
        "error": {
            "code": "too_many_sockets",
            "message": "too many connections are open to this app; close one and try again",
        }
    }))
    .into_response();
    *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

// ---- after the upgrade --------------------------------------------------------

/// Whose page it is.
enum Who {
    Account(AuthUser),
    /// Somebody without an account.
    Guest {
        /// As limits count it ([`super::guests::neighborhood`]).
        address: i64,
        /// When an administrator allowed guests.
        since: i64,
    },
}

struct Ctx {
    state: AppState,
    app: Arc<App>,
    who: Who,
    ip: IpAddr,
    /// The declared path (it has no query string).
    path: String,
}

impl Ctx {
    /// The account's id for the log; 0 for somebody without one.
    fn account(&self) -> i64 {
        match &self.who {
            Who::Account(user) => user.id,
            Who::Guest { .. } => 0,
        }
    }

    /// The byte budgets of one direction of this socket.
    fn budgets(&self) -> Budgets {
        let apps = &self.state.apps;
        let (sockets, who, own, server) = match &self.who {
            Who::Account(user) => (&self.app.sockets, user.id, SOCKET_BYTES, &apps.ws),
            Who::Guest { address, .. } => (
                &self.app.guest_sockets,
                *address,
                GUEST_SOCKET_BYTES,
                &apps.guest_ws.all,
            ),
        };
        Budgets {
            socket: Arc::new(Semaphore::new(own)),
            account: sockets.account_bytes(who),
            app: sockets.bytes.clone(),
            server: server.bytes.clone(),
        }
    }
}

/// Why a socket is refused before it is ready: the `rast.error` the page
/// reads, and the close code.
struct Refusal {
    close: u16,
    code: &'static str,
    message: &'static str,
}

const NO_START: Refusal = Refusal {
    close: 4408,
    code: "start_timeout",
    message: "The connection did not start in time. Reload the page.",
};
const BAD_START: Refusal = Refusal {
    close: 4403,
    code: "bad_start",
    message: "The connection did not start correctly. Reload the page.",
};
const BAD_CSRF: Refusal = Refusal {
    close: 4403,
    code: "forbidden",
    message: "Your session could not be verified. Reload the page.",
};
const UNREACHABLE: Refusal = Refusal {
    close: 1011,
    code: "unavailable",
    message: "The app did not take the connection. Try again in a moment.",
};
const TOO_BIG: Refusal = Refusal {
    close: 1009,
    code: "too_big",
    message: "The message is larger than the limit.",
};

async fn run(mut page: WebSocket, ctx: Ctx, mut guard: SocketGuard) {
    let started = Instant::now();
    // Subscribed before anything else, so no change is missed.
    let events = ctx.state.events.subscribe();
    let until = guard.seat.is_some().then(|| started + stranger());
    let prepared = match until {
        Some(until) => tokio::time::timeout_at(until.into(), prepare(&mut page, &ctx))
            .await
            .unwrap_or(Err(NO_START)),
        None => prepare(&mut page, &ctx).await,
    };
    let code = match prepared {
        Ok(app_socket) => relay(page, app_socket, &ctx, events, &mut guard, until).await,
        Err(refusal) => {
            let error = json!({
                "type": "rast.error", "code": refusal.code, "message": refusal.message
            });
            let _ = page.send(Message::Text(error.to_string().into())).await;
            let _ = page.send(close_message(refusal.close, "")).await;
            refusal.close
        }
    };
    tracing::info!(
        app = %ctx.app.app_id,
        account = ctx.account(),
        code,
        seconds = started.elapsed().as_secs(),
        "web socket closed"
    );
}

/// The start message, the connection to the app and `rast.ready`.
async fn prepare(page: &mut WebSocket, ctx: &Ctx) -> Result<WebSocketStream<UnixStream>, Refusal> {
    let first = tokio::time::timeout(start_timeout(), async {
        loop {
            match page.recv().await {
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                other => return other,
            }
        }
    })
    .await;
    let text = match first {
        Err(_) => return Err(NO_START),
        Ok(Some(Ok(Message::Text(text)))) => text,
        Ok(Some(Err(error))) if is_too_big(&error) => return Err(TOO_BIG),
        Ok(_) => return Err(BAD_START),
    };
    match &ctx.who {
        Who::Account(user) => {
            let Some(token) = parse_start(text.as_str()) else {
                return Err(BAD_START);
            };
            if !csrf::verify_token(&token, &ctx.state.secrets, &user.session_id) {
                return Err(BAD_CSRF);
            }
        }
        // There is no session to misuse.
        Who::Guest { .. } => {
            if text.as_str() != GUEST_START {
                return Err(BAD_START);
            }
        }
    }
    let app_socket = match tokio::time::timeout(CONNECT_TIMEOUT, connect_app(ctx)).await {
        Ok(Ok(socket)) => socket,
        _ => return Err(UNREACHABLE),
    };
    // A change during the connecting ends the socket before it is ready.
    if let Some((close, _)) = check(ctx).await {
        return Err(Refusal {
            close,
            code: if close == 4401 {
                "unauthorized"
            } else {
                "forbidden"
            },
            message: "You can no longer use this connection.",
        });
    }
    if page
        .send(Message::Text(r#"{"type":"rast.ready"}"#.into()))
        .await
        .is_err()
    {
        return Err(Refusal {
            close: 1006,
            code: "gone",
            message: "",
        });
    }
    Ok(app_socket)
}

/// The app knows the guest on this connection: their secret was right.
const GUEST_KNOWN: &str = r#"{"type":"rast.guest"}"#;
/// The first message of a page without an account.
const GUEST_START: &str = r#"{"type":"rast.start"}"#;

/// The page's first message: `{"type":"rast.start","csrf":"…"}`, nothing
/// else. The token it carries.
fn parse_start(text: &str) -> Option<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Start {
        #[serde(rename = "type")]
        kind: String,
        csrf: String,
    }
    let start: Start = serde_json::from_str(text).ok()?;
    (start.kind == "rast.start").then_some(start.csrf)
}

/// The upgrade to the app, as the app sees it: `GET <declared path>` with
/// `Host: rast-app` and RAST's identity headers, and none of the browser's
/// cookies, credentials, `Origin` or `X-Rast-*`.
async fn connect_app(ctx: &Ctx) -> Result<WebSocketStream<UnixStream>, ()> {
    let stream = proxy::connect(&ctx.app).await.map_err(|_| ())?;
    let mut request = format!("ws://rast-app{}", ctx.path)
        .into_client_request()
        .map_err(|_| ())?;
    let (headers, ip) = (request.headers_mut(), ctx.ip.to_string());
    let most = match &ctx.who {
        Who::Account(user) => {
            proxy::insert_identity(headers, &ctx.app, user, &ip);
            FROM_APP_MAX
        }
        Who::Guest { since, .. } => {
            proxy::insert_guest(headers, &ctx.app, &ip, *since);
            GUEST_FROM_APP
        }
    };
    let config = WebSocketConfig::default()
        .max_message_size(Some(most))
        .max_frame_size(Some(most));
    client_async_with_config(request, stream, Some(config))
        .await
        .map(|(socket, _response)| socket)
        .map_err(|_| ())
}

/// The session is still valid and the account still opens the app as the
/// person the app was told about: `None`, or the close code and reason. The
/// app holds the identity sent at the upgrade (name, display name, role), so
/// a change to any of them ends the socket too, as does a pending password
/// change or 2FA enrollment (`require_auth` refuses those accounts every
/// other route). A database error ends nothing.
async fn check(ctx: &Ctx) -> Option<(u16, &'static str)> {
    let user = match &ctx.who {
        Who::Account(user) => user,
        // (Closed and allowed again is another time.)
        Who::Guest { since, .. } => {
            return match super::guests::allowed_since(&ctx.state, &ctx.app).await {
                Ok(now) if now != Some(*since) => Some(ACCESS_LOST),
                // A database error ends nothing.
                _ => replaced(ctx),
            };
        }
    };
    let row = sqlx::query_as::<_, (String, String, String, i64, i64)>(
        "SELECT u.username, u.display_name, u.role, u.quota_bytes, u.must_change_password
         FROM sessions s JOIN users u ON u.id = s.user_id
         WHERE s.id = ? AND s.user_id = ? AND s.revoked_at IS NULL AND s.expires_at > ?
           AND u.active = 1",
    )
    .bind(&user.session_id)
    .bind(user.id)
    .bind(db::now_ms())
    .fetch_optional(&ctx.state.db)
    .await;
    let (username, display_name, role, quota_bytes, must_change) = match row {
        Ok(Some(row)) => row,
        Ok(None) => return Some(SESSION_ENDED),
        Err(_) => return None,
    };
    let current = AuthUser {
        id: user.id,
        username,
        display_name,
        role: Role::parse(&role).unwrap_or(Role::User),
        session_id: user.session_id.clone(),
        quota_bytes,
        must_change_password: must_change != 0,
        visit: user.visit.clone(),
    };
    if current.username != user.username
        || current.display_name != user.display_name
        || current.role != user.role
        || current.must_change_password
    {
        return Some(ACCESS_LOST);
    }
    // A database error ends nothing, and the rest of the check goes on.
    if let Ok(true) =
        crate::auth::totp::enrollment_pending(&ctx.state.db, current.role, current.id).await
    {
        return Some(ACCESS_LOST);
    }
    if let Ok(false) = proxy::may_open(&ctx.state, &current, &ctx.app).await {
        return Some(ACCESS_LOST);
    }
    replaced(ctx)
}

/// Whether another version of the app took this one's place.
fn replaced(ctx: &Ctx) -> Option<(u16, &'static str)> {
    let same = ctx
        .state
        .apps
        .get(&ctx.app.app_id)
        .is_some_and(|now| Arc::ptr_eq(&now, &ctx.app));
    (!same).then_some(APP_RESTARTED)
}

// ---- frames and queues ---------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Side {
    Page,
    App,
}

type Close = Option<(u16, String)>;

/// What a side's writer sends.
enum Out {
    Text(Bytes),
    Binary(Bytes),
    Ping,
    Close(Close),
}

impl Out {
    /// Bytes a message holds in the budgets.
    fn len(&self) -> usize {
        match self {
            Out::Text(bytes) | Out::Binary(bytes) => bytes.len(),
            Out::Ping | Out::Close(_) => 0,
        }
    }
}

/// What a data queue holds: the message and the byte budget it takes
/// (given back when the writer is done with it, or the queue is dropped).
struct Queued {
    out: Out,
    _held: Vec<OwnedSemaphorePermit>,
}

impl Queued {
    /// A frame that takes no budget.
    fn free(out: Out) -> Self {
        Self {
            out,
            _held: Vec::new(),
        }
    }
}

/// What a side's reader saw.
enum In {
    Data(Out),
    Alive,
    Close(Close),
    TooBig,
    End,
}

/// What a reader tells the controller (once).
enum Note {
    Closed(Side, Close),
    TooBig,
    End(Side),
    /// A writer could not finish a send in time.
    Slow,
}

/// Close codes that may travel on the wire (RFC 6455 §7.4).
fn forwardable(code: u16) -> bool {
    matches!(code, 1000..=1003 | 1007..=1014 | 3000..=4999)
}

fn close_message(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }))
}

fn is_too_big(error: &axum::Error) -> bool {
    std::error::Error::source(error)
        .and_then(|source| source.downcast_ref::<tungstenite::Error>())
        .is_some_and(|error| matches!(error, tungstenite::Error::Capacity(_)))
}

fn from_page(item: Result<Message, axum::Error>) -> In {
    match item {
        Ok(Message::Text(text)) => In::Data(Out::Text(text.into())),
        Ok(Message::Binary(bytes)) => In::Data(Out::Binary(bytes)),
        Ok(Message::Close(frame)) => In::Close(frame.map(|f| (f.code, f.reason.to_string()))),
        Ok(Message::Ping(_) | Message::Pong(_)) => In::Alive,
        Err(error) if is_too_big(&error) => In::TooBig,
        Err(_) => In::End,
    }
}

fn from_app(item: Result<AppMessage, tungstenite::Error>) -> In {
    match item {
        Ok(AppMessage::Text(text)) => In::Data(Out::Text(text.into())),
        Ok(AppMessage::Binary(bytes)) => In::Data(Out::Binary(bytes)),
        Ok(AppMessage::Close(frame)) => {
            In::Close(frame.map(|f| (u16::from(f.code), f.reason.to_string())))
        }
        Ok(_) => In::Alive,
        Err(tungstenite::Error::Capacity(_)) => In::TooBig,
        Err(_) => In::End,
    }
}

fn to_page(out: Out) -> Message {
    match out {
        Out::Text(bytes) => {
            Message::Text(Utf8Bytes::try_from(bytes).unwrap_or_else(|_| Utf8Bytes::from("")))
        }
        Out::Binary(bytes) => Message::Binary(bytes),
        Out::Ping => Message::Ping(Bytes::new()),
        Out::Close(Some((code, reason))) => close_message(code, &reason),
        Out::Close(None) => Message::Close(None),
    }
}

fn to_app(out: Out) -> AppMessage {
    match out {
        Out::Text(bytes) => AppMessage::Text(
            tungstenite::Utf8Bytes::try_from(bytes)
                .unwrap_or_else(|_| tungstenite::Utf8Bytes::from("")),
        ),
        Out::Binary(bytes) => AppMessage::Binary(bytes),
        Out::Ping => AppMessage::Ping(Bytes::new()),
        Out::Close(Some((code, reason))) => AppMessage::Close(Some(AppCloseFrame {
            code: CloseCode::from(code),
            reason: reason.into(),
        })),
        Out::Close(None) => AppMessage::Close(None),
    }
}

/// The byte budgets a reader takes from: the socket's, the account's, the
/// app's and the server's.
#[derive(Clone)]
struct Budgets {
    socket: Arc<Semaphore>,
    account: Arc<Semaphore>,
    app: Arc<Semaphore>,
    server: Arc<Semaphore>,
}

/// Takes `bytes` from every budget, in that order.
async fn take_bytes(budgets: &Budgets, bytes: usize) -> Option<Vec<OwnedSemaphorePermit>> {
    // A message is at most 8 MiB, below every budget.
    let bytes = u32::try_from(bytes).ok()?;
    let mut held = Vec::with_capacity(4);
    for budget in [
        &budgets.socket,
        &budgets.account,
        &budgets.app,
        &budgets.server,
    ] {
        held.push(budget.clone().acquire_many_owned(bytes).await.ok()?);
    }
    Some(held)
}

/// Waits for `wait`, marking the side as alive every `every`: a reader that
/// waits for budget has a peer that just sent it a message.
async fn alive_while<T>(
    wait: impl std::future::Future<Output = T>,
    seen: &AtomicU64,
    since: Instant,
    every: Duration,
) -> T {
    tokio::pin!(wait);
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            out = &mut wait => return out,
            _ = tick.tick() => seen.store(since.elapsed().as_millis() as u64, Ordering::Relaxed),
        }
    }
}

/// Where a reader's messages go: the other side's queue, and the byte
/// budgets they are taken from.
struct Lane {
    queue: mpsc::Sender<Queued>,
    budgets: Budgets,
    /// How often a reader that waits shows it is alive.
    refresh: Duration,
    /// Told when the app knows a guest. ([`GUEST_KNOWN`] is for RAST and goes
    /// no further.)
    known: Option<Arc<Notify>>,
}

/// Reads one side until it ends. Messages go to the other side's queue once
/// the byte budgets have room for them (a full queue or budget holds the
/// reading back, which slows the sender). A close frame is reported, then
/// reading goes on so the library can answer it.
async fn read_side<S, M, E>(
    mut stream: S,
    side: Side,
    mut to: Lane,
    notes: mpsc::UnboundedSender<Note>,
    seen: Arc<AtomicU64>,
    since: Instant,
    convert: fn(Result<M, E>) -> In,
) where
    S: Stream<Item = Result<M, E>> + Unpin,
{
    let other = match side {
        Side::Page => Side::App,
        Side::App => Side::Page,
    };
    let mut noted = false;
    let mut forwarding = true;
    while let Some(item) = stream.next().await {
        seen.store(since.elapsed().as_millis() as u64, Ordering::Relaxed);
        match convert(item) {
            In::Alive => {}
            In::Data(out) => {
                if !forwarding {
                    continue;
                }
                if to.known.is_some() && matches!(&out, Out::Text(text) if text == GUEST_KNOWN) {
                    if let Some(known) = to.known.take() {
                        known.notify_one();
                    }
                    continue;
                }
                let forwarded = alive_while(
                    async {
                        let held = take_bytes(&to.budgets, out.len()).await?;
                        to.queue.send(Queued { out, _held: held }).await.ok()
                    },
                    &seen,
                    since,
                    to.refresh,
                )
                .await;
                if forwarded.is_none() {
                    forwarding = false;
                    if !noted {
                        noted = true;
                        let _ = notes.send(Note::End(other));
                    }
                }
            }
            In::Close(frame) => {
                forwarding = false;
                if !noted {
                    noted = true;
                    let _ = notes.send(Note::Closed(side, frame));
                }
            }
            In::TooBig => {
                let _ = notes.send(Note::TooBig);
                return;
            }
            In::End => break,
        }
    }
    if !noted {
        let _ = notes.send(Note::End(side));
    }
}

/// Writes one side's queue and gives each message's bytes back to the
/// budgets once it is written. Control frames (pings, a forced close) go first;
/// the writer ends after it sent a close, or after a send took longer than
/// [`WRITE_STALL`] (reported as [`Note::Slow`]).
async fn write_side<S, M>(
    side: Side,
    mut sink: S,
    mut data: mpsc::Receiver<Queued>,
    mut control: mpsc::UnboundedReceiver<Out>,
    notes: mpsc::UnboundedSender<Note>,
    stall: Duration,
    build: fn(Out) -> M,
) where
    S: Sink<M> + Unpin,
{
    loop {
        let (out, held) = tokio::select! {
            biased;
            Some(out) = control.recv() => (out, Vec::new()),
            queued = data.recv() => match queued {
                Some(Queued { out, _held }) => (out, _held),
                None => break,
            },
        };
        let last = matches!(out, Out::Close(_));
        // A side that takes nothing for this long is closed with its bytes.
        let sent = tokio::time::timeout(stall, sink.send(build(out))).await;
        drop(held);
        match sent {
            Ok(Ok(())) if !last => {}
            Ok(Ok(())) => break,
            // The side is gone: the controller closes the other one at once
            // instead of waiting for budget or the dead check.
            Ok(Err(_)) => {
                if !last {
                    let _ = notes.send(Note::End(side));
                }
                break;
            }
            Err(_) => {
                let _ = notes.send(Note::Slow);
                break;
            }
        }
    }
}

async fn until(when: Option<Instant>) {
    match when {
        Some(when) => tokio::time::sleep_until(when.into()).await,
        None => std::future::pending().await,
    }
}

/// Passes messages both ways until a side closes or a check fails. The close
/// code that ended it.
async fn relay(
    page: WebSocket,
    app_socket: WebSocketStream<UnixStream>,
    ctx: &Ctx,
    mut events: tokio::sync::broadcast::Receiver<crate::events::Event>,
    guard: &mut SocketGuard,
    mut stranger_until: Option<Instant>,
) -> u16 {
    tracing::info!(app = %ctx.app.app_id, account = ctx.account(), "web socket open");
    let (page_sink, page_stream) = page.split();
    let (app_sink, app_stream) = app_socket.split();
    let (to_app_queue, app_data) = mpsc::channel(IN_FLIGHT);
    let (to_page_queue, page_data) = mpsc::channel(IN_FLIGHT);
    let stall = ctx.app.sockets.write_stall();
    let (page_budgets, app_budgets) = (ctx.budgets(), ctx.budgets());
    let (app_control, app_control_rx) = mpsc::unbounded_channel();
    let (page_control, page_control_rx) = mpsc::unbounded_channel();
    let (notes_tx, mut notes) = mpsc::unbounded_channel();
    let since = Instant::now();
    let seen_page = Arc::new(AtomicU64::new(0));
    let seen_app = Arc::new(AtomicU64::new(0));

    let known = Arc::new(Notify::new());

    let mut tasks = JoinSet::new();
    tasks.spawn(write_side(
        Side::Page,
        page_sink,
        page_data,
        page_control_rx,
        notes_tx.clone(),
        stall,
        to_page,
    ));
    tasks.spawn(write_side(
        Side::App,
        app_sink,
        app_data,
        app_control_rx,
        notes_tx.clone(),
        stall,
        to_app,
    ));
    tasks.spawn(read_side(
        page_stream,
        Side::Page,
        Lane {
            queue: to_app_queue.clone(),
            budgets: page_budgets,
            refresh: WAIT_REFRESH,
            known: None,
        },
        notes_tx.clone(),
        seen_page.clone(),
        since,
        from_page,
    ));
    tasks.spawn(read_side(
        app_stream,
        Side::App,
        Lane {
            queue: to_page_queue.clone(),
            budgets: app_budgets,
            refresh: WAIT_REFRESH,
            known: stranger_until.map(|_| known.clone()),
        },
        notes_tx,
        seen_app.clone(),
        since,
        from_app,
    ));

    let both = |code: u16, reason: &str| {
        let _ = page_control.send(Out::Close(Some((code, reason.to_string()))));
        let _ = app_control.send(Out::Close(Some((code, reason.to_string()))));
    };
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.tick().await;
    let mut recheck = tokio::time::interval(RECHECK_EVERY);
    recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    recheck.tick().await;
    let shutdown = ctx.state.events.shutdown_signal();
    tokio::pin!(shutdown);

    let code = loop {
        tokio::select! {
            note = notes.recv() => match note {
                Some(Note::Closed(side, frame)) => {
                    // The close follows the messages queued before it.
                    let code = frame.as_ref().map_or(1005, |(code, _)| *code);
                    let frame = frame.filter(|(code, _)| forwardable(*code));
                    let queue = match side {
                        Side::Page => &to_app_queue,
                        Side::App => &to_page_queue,
                    };
                    let _ = tokio::time::timeout(CLOSE_GRACE, queue.send(Queued::free(Out::Close(frame)))).await;
                    break code;
                }
                Some(Note::TooBig) => {
                    both(1009, "message too big");
                    break 1009;
                }
                Some(Note::Slow) => {
                    both(TOO_SLOW.0, TOO_SLOW.1);
                    break TOO_SLOW.0;
                }
                Some(Note::End(Side::Page)) => {
                    let _ = app_control.send(Out::Close(Some((1001, "going away".into()))));
                    break 1006;
                }
                Some(Note::End(Side::App)) => {
                    let _ = page_control.send(Out::Close(Some((
                        1011,
                        "the app closed the connection".into(),
                    ))));
                    break 1011;
                }
                None => break 1006,
            },
            _ = ping.tick() => {
                let now = since.elapsed().as_millis() as u64;
                let quiet = |seen: &AtomicU64| {
                    now.saturating_sub(seen.load(Ordering::Relaxed)) > DEAD_AFTER.as_millis() as u64
                };
                if quiet(&seen_page) || quiet(&seen_app) {
                    both(1011, "no answer");
                    break 1011;
                }
                let _ = page_control.send(Out::Ping);
                let _ = app_control.send(Out::Ping);
            }
            () = known.notified(), if stranger_until.is_some() => {
                stranger_until = None;
                if !guard.come_in(&ctx.state.apps.guest_ws) {
                    both(TOO_MANY_GUESTS.0, TOO_MANY_GUESTS.1);
                    break TOO_MANY_GUESTS.0;
                }
            }
            () = until(stranger_until), if stranger_until.is_some() => {
                both(NO_START.close, "no answer");
                break NO_START.close;
            }
            _ = recheck.tick() => {
                if let Some((code, reason)) = check(ctx).await {
                    both(code, reason);
                    break code;
                }
            }
            event = events.recv() => {
                let relevant = match &event {
                    Ok(event) => RECHECK_KINDS.contains(&event.kind.as_str()),
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => true,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        both(1001, "RAST is stopping");
                        break 1001;
                    }
                };
                if relevant {
                    if let Some((code, reason)) = check(ctx).await {
                        both(code, reason);
                        break code;
                    }
                }
            }
            () = &mut shutdown => {
                both(1001, "RAST is restarting");
                break 1001;
            }
        }
    };
    drop((page_control, app_control, to_app_queue, to_page_queue));
    // The closing handshakes get a moment; whatever is left stops with the set.
    let _ = tokio::time::timeout(CLOSE_GRACE, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    code
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use axum::{
        body::Body,
        http::{header, Request as HttpRequest},
    };
    use futures::{SinkExt, StreamExt};
    use http_body_util::BodyExt;
    use serde_json::Value;
    use tokio::net::{TcpStream, UnixListener};
    use tokio_tungstenite::tungstenite::{
        client::IntoClientRequest, protocol::frame::coding::CloseCode, protocol::CloseFrame,
        Message as Msg,
    };
    use tower::ServiceExt;

    use super::*;
    use crate::{
        api,
        config::{Config, FileConfig},
    };

    type Client = WebSocketStream<TcpStream>;

    /// What the fake app saw.
    #[derive(Default)]
    struct Seen {
        /// The head of every request (before any upgrade).
        heads: Vec<String>,
        /// Text messages as they are, binary ones as `bin:<length>`.
        messages: Vec<String>,
        /// Close codes from RAST.
        closes: Vec<u16>,
    }

    struct Rig {
        state: AppState,
        addr: SocketAddr,
        app: Arc<App>,
        seen: Arc<Mutex<Seen>>,
        admin: (String, String),
        _dir: tempfile::TempDir,
        _app_dir: tempfile::TempDir,
    }

    fn me() -> u32 {
        // SAFETY: geteuid has no preconditions and cannot fail.
        unsafe { libc::geteuid() }
    }

    const PASSWORD: &str = "Test-Password-123!";
    const WS: &str = "/api/ai/ws";

    impl Rig {
        async fn start() -> Rig {
            let dir = tempfile::tempdir().unwrap();
            let app_dir = tempfile::tempdir().unwrap();
            let cfg = Config::from_parts(
                None,
                FileConfig {
                    data_dir: Some(dir.path().join("data")),
                    storage_dir: Some(dir.path().join("storage")),
                    public_url: Some("https://rast.test".into()),
                    secure_cookies: Some(false),
                    packages_check_interval_minutes: Some(0),
                    ..Default::default()
                },
                |_| None,
            )
            .unwrap();
            let state = AppState::new(cfg).await.unwrap();
            crate::users::create(
                &state.db,
                &state.config,
                "boss",
                PASSWORD,
                Role::Admin,
                None,
                None,
            )
            .await
            .unwrap();
            crate::access::set_app_installed(&state.db, "agent", true)
                .await
                .unwrap();

            // The app: RAST AI's id, with the pass-through on `/api/ai/ws`.
            let spec = serde_json::from_value(json!({
                "id": "agent", "window": {"entry": "index.js", "sdk": 1},
                "server": {"executable": "bin/x", "hostApi": 1, "apiPrefix": "/api/ai",
                           "eventPrefix": "ai.", "webSockets": [WS]},
                "guests": {"entry": "guest/page.js", "styles": ["guest/page.css"],
                           "webSocket": "/api/ai/guest"}
            }))
            .unwrap();
            let app = App::for_tests("agent", spec, app_dir.path().to_path_buf());
            std::fs::create_dir_all(app_dir.path().join("app")).unwrap();
            app.trust_peer(me(), false);
            app.set_state_for_tests("running");
            state.apps.insert_for_tests(app.clone());
            let seen = Arc::new(Mutex::new(Seen::default()));
            fake_app(&app, seen.clone());

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let router = api::router(state.clone());
            tokio::spawn(async move {
                let _ = axum::serve(
                    listener,
                    router.into_make_service_with_connect_info::<SocketAddr>(),
                )
                .await;
            });
            let mut rig = Rig {
                state,
                addr,
                app,
                seen,
                admin: (String::new(), String::new()),
                _dir: dir,
                _app_dir: app_dir,
            };
            rig.admin = rig.login("boss").await;
            rig
        }

        /// The session cookie and the CSRF token.
        async fn login(&self, username: &str) -> (String, String) {
            let request = HttpRequest::builder()
                .method("POST")
                .uri("/api/auth/login")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    json!({"username": username, "password": PASSWORD}).to_string(),
                ))
                .unwrap();
            let response = api::router(self.state.clone())
                .oneshot(request)
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let cookie = response
                .headers()
                .get(header::SET_COOKIE)
                .unwrap()
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_string();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            (cookie, body["csrfToken"].as_str().unwrap().to_string())
        }

        /// Open a WebSocket as `session` from `origin`.
        async fn connect(
            &self,
            path: &str,
            session: Option<&(String, String)>,
            origin: Option<&str>,
        ) -> Result<Client, tungstenite::Error> {
            let mut request = format!("ws://{}{path}", self.addr)
                .into_client_request()
                .unwrap();
            if let Some((cookie, _)) = session {
                request
                    .headers_mut()
                    .insert(header::COOKIE, cookie.parse().unwrap());
            }
            if let Some(origin) = origin {
                request
                    .headers_mut()
                    .insert(header::ORIGIN, origin.parse().unwrap());
            }
            let stream = TcpStream::connect(self.addr).await.unwrap();
            tokio_tungstenite::client_async(request, stream)
                .await
                .map(|(socket, _)| socket)
        }

        /// An upgraded, started and ready socket of the administrator.
        async fn ready(&self) -> Client {
            let mut socket = self
                .connect(WS, Some(&self.admin), Some("https://rast.test"))
                .await
                .expect("upgrade");
            send_start(&mut socket, &self.admin.1).await;
            assert_eq!(next_text(&mut socket).await, r#"{"type":"rast.ready"}"#);
            socket
        }

        fn seen(&self) -> std::sync::MutexGuard<'_, Seen> {
            self.seen.lock().unwrap()
        }
    }

    // ---- people without an account (`super::super::guests`)

    /// A plain request, as the administrator or as nobody.
    async fn ask(rig: &Rig, method: &str, path: &str, admin: bool, body: Value) -> (u16, String) {
        let mut request = HttpRequest::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json");
        if admin {
            request = request
                .header(header::COOKIE, &rig.admin.0)
                .header("x-csrf-token", &rig.admin.1);
        }
        let response = api::router(rig.state.clone())
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let policy = response
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .map(|policy| policy.to_str().unwrap().to_string())
            .unwrap_or_default();
        let body = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            format!("{policy}\n{}", String::from_utf8_lossy(&body)),
        )
    }

    async fn let_guests_in(rig: &Rig, allowed: bool) {
        let (status, said) = ask(
            rig,
            "PUT",
            "/api/appguests/agent",
            true,
            json!({ "allowed": allowed }),
        )
        .await;
        assert_eq!(status, 200, "{said}");
    }

    async fn guest(rig: &Rig) -> Client {
        let mut socket = rig
            .connect("/guest/agent/live", None, Some("https://rast.test"))
            .await
            .expect("upgrade");
        socket.send(Msg::Text(GUEST_START.into())).await.unwrap();
        assert_eq!(next_text(&mut socket).await, r#"{"type":"rast.ready"}"#);
        socket
    }

    /// One the app knows: it answered.
    async fn known_guest(rig: &Rig) -> Client {
        let mut socket = guest(rig).await;
        // (The app in these tests says what it hears.)
        for said in [GUEST_KNOWN, "hello"] {
            socket.send(Msg::Text(said.into())).await.unwrap();
        }
        assert_eq!(next_text(&mut socket).await, "hello");
        socket
    }

    #[tokio::test]
    async fn an_apps_page_opens_for_people_without_an_account_once_allowed() {
        let rig = Rig::start().await;
        let (status, said) = ask(&rig, "GET", "/guest/agent", false, json!({})).await;
        assert!(status == 404 && !said.contains("page.js"), "{said}");
        let refused = rig
            .connect("/guest/agent/live", None, Some("https://rast.test"))
            .await;
        assert_eq!(status_of(refused).0, StatusCode::NOT_FOUND);
        // Nobody but an administrator says yes.
        let yes = json!({"allowed": true});
        let (status, _) = ask(&rig, "PUT", "/api/appguests/agent", false, yes).await;
        assert_eq!(status, 401);

        let_guests_in(&rig, true).await;
        let (_, said) = ask(&rig, "GET", "/api/appguests/agent", true, json!({})).await;
        assert!(
            said.contains(r#""allowed":true"#) && said.contains("https://rast.test"),
            "{said}"
        );
        let (status, said) = ask(&rig, "GET", "/guest/agent", false, json!({})).await;
        assert_eq!(status, 200);
        assert!(said.contains(r#"src="/guest/agent/files/1.0.0/1/guest/page.js""#));
        assert!(said.contains(r#"href="/guest/agent/files/1.0.0/1/guest/page.css""#));
        assert!(said.contains("frame-ancestors 'none'") && said.contains("script-src 'self';"));
        // Files outside its folder, and other apps, are not there.
        for path in [
            "/guest/agent/files/1.0.0/1/index.js",
            "/guest/agent/files/1.0.0/1/guest/../index.js",
            "/guest/docker",
        ] {
            let (status, _) = ask(&rig, "GET", path, false, json!({})).await;
            assert_eq!(status, 404, "{path}");
        }
    }

    #[tokio::test]
    async fn a_guests_connection_has_no_account_and_ends_when_it_is_closed() {
        let rig = Rig::start().await;
        let_guests_in(&rig, true).await;
        let foreign = rig
            .connect("/guest/agent/live", None, Some("https://evil.test"))
            .await;
        assert_eq!(status_of(foreign).0, StatusCode::FORBIDDEN);

        // Signed in or not makes no difference: the app hears of a guest.
        let mut socket = rig
            .connect(
                "/guest/agent/live",
                Some(&rig.admin),
                Some("https://rast.test"),
            )
            .await
            .expect("upgrade");
        socket.send(Msg::Text(GUEST_START.into())).await.unwrap();
        assert_eq!(next_text(&mut socket).await, r#"{"type":"rast.ready"}"#);
        socket.send(Msg::Text("hello".into())).await.unwrap();
        assert_eq!(next_text(&mut socket).await, "hello");
        let head = rig.seen().heads.last().unwrap().to_lowercase();
        assert!(head.starts_with("get /api/ai/guest "), "{head}");
        assert!(head.contains("x-rast-guest: 1") && head.contains("x-rast-token: "));
        let since = head.split("x-rast-guests-since: ").nth(1).unwrap();
        let since: i64 = since.lines().next().unwrap().trim().parse().unwrap();
        assert!((db::now_ms() - since).abs() < 60_000, "{since}");
        for never in ["x-rast-user", "cookie", "boss"] {
            assert!(!head.contains(never), "{never}: {head}");
        }

        let_guests_in(&rig, false).await;
        assert_eq!(close_code(&mut socket).await, 4403);
        // An account's start message is none for a guest.
        let_guests_in(&rig, true).await;
        let mut socket = rig
            .connect("/guest/agent/live", None, Some("https://rast.test"))
            .await
            .expect("upgrade");
        send_start(&mut socket, "x").await;
        assert_eq!(close_code(&mut socket).await, 4403);
    }

    #[tokio::test]
    async fn guests_never_take_an_accounts_place() {
        let rig = Rig::start().await;
        let_guests_in(&rig, true).await;
        let mut inside = Vec::new();
        for _ in 0..GUESTS_PER_ADDRESS {
            inside.push(known_guest(&rig).await);
        }
        let more = rig
            .connect("/guest/agent/live", None, Some("https://rast.test"))
            .await;
        assert_eq!(status_of(more).0, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(rig.app.sockets.open(), 0);
        let mut account = rig.ready().await;
        account.send(Msg::Text("still".into())).await.unwrap();
        assert_eq!(next_text(&mut account).await, "still");
        // Larger than a guest may send.
        let big = vec![1u8; GUEST_FROM_PAGE + 1];
        inside[0].send(Msg::Binary(big.into())).await.unwrap();
        assert_eq!(close_code(&mut inside[0]).await, 1009);
        drop(inside);
        tokio::time::timeout(Duration::from_secs(10), async {
            while rig.app.guest_sockets.open() != 0
                || rig.app.guest_sockets.bytes.available_permits() != GUEST_BYTES
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("every place and byte comes back");
    }

    #[tokio::test]
    async fn strangers_have_seconds_and_never_a_guests_place() {
        let rig = Rig::start().await;
        let_guests_in(&rig, true).await;
        let shared = &rig.state.apps.guest_ws;
        let places = || {
            (
                shared.strangers.available_permits(),
                shared.inside.available_permits(),
            )
        };
        // Whatever the app says to a stranger, their time runs out.
        STRANGER_MS_FOR_TESTS.store(400, Ordering::SeqCst);
        let mut silent = guest(&rig).await;
        silent.send(Msg::Text("wrong".into())).await.unwrap();
        assert_eq!(next_text(&mut silent).await, "wrong");
        assert_eq!(places(), (STRANGERS - 1, GUESTS_INSIDE));
        let from = Instant::now();
        assert_eq!(close_code(&mut silent).await, 4408);
        assert!(from.elapsed() < Duration::from_secs(3));
        // Neither does one who never starts wait longer.
        let mut mute = rig
            .connect("/guest/agent/live", None, Some("https://rast.test"))
            .await
            .expect("upgrade");
        assert_eq!(close_code(&mut mute).await, 4408);
        // One the app knows stays, on a place of the other kind.
        let mut known = known_guest(&rig).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while places() != (STRANGERS, GUESTS_INSIDE - 1) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a place inside");
        tokio::time::sleep(Duration::from_millis(700)).await;
        known.send(Msg::Text("still".into())).await.unwrap();
        assert_eq!(next_text(&mut known).await, "still");
        STRANGER_MS_FOR_TESTS.store(8_000, Ordering::SeqCst);
        // Every place of a stranger taken: the guest who is inside stays, and
        // every place inside taken: a stranger the app knows is told.
        let all = shared.inside.clone();
        let taken = all
            .try_acquire_many_owned(GUESTS_INSIDE as u32 - 1)
            .unwrap();
        let mut late = guest(&rig).await;
        late.send(Msg::Text(GUEST_KNOWN.into())).await.unwrap();
        assert_eq!(close_code(&mut late).await, 1013);
        drop(taken);
        drop(known);
        tokio::time::timeout(Duration::from_secs(10), async {
            while places() != (STRANGERS, GUESTS_INSIDE) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("every place comes back");
    }

    #[tokio::test]
    async fn allowing_guests_again_is_another_time() {
        let rig = Rig::start().await;
        let_guests_in(&rig, true).await;
        let since = || super::super::guests::allowed_since(&rig.state, &rig.app);
        let first = since().await.unwrap().unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let_guests_in(&rig, true).await;
        assert_eq!(since().await.unwrap(), Some(first), "said twice");
        let mut socket = known_guest(&rig).await;
        // Closed and allowed again before anybody looked.
        db::set_setting(&rig.state.db, "apps.guests.agent", &(first + 1).to_string())
            .await
            .unwrap();
        rig.state
            .events
            .publish(super::super::guests::EVENT, json!({}));
        assert_eq!(close_code(&mut socket).await, 4403);
        super::super::guests::forget(&rig.state.db, "agent").await;
        assert_eq!(since().await.unwrap(), None, "removed with its app");

        // A database that does not answer sends nobody away, and lets nobody in.
        let_guests_in(&rig, true).await;
        let mut inside = known_guest(&rig).await;
        rig.state.db.close().await;
        rig.state
            .events
            .publish(super::super::guests::EVENT, json!({}));
        tokio::time::sleep(Duration::from_millis(200)).await;
        inside.send(Msg::Text("still".into())).await.unwrap();
        assert_eq!(next_text(&mut inside).await, "still");
        let new = rig
            .connect("/guest/agent/live", None, Some("https://rast.test"))
            .await;
        assert_eq!(status_of(new).0, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[test]
    fn guests_are_counted_by_household() {
        let at = |ip: &str| super::super::guests::neighborhood(ip.parse().unwrap());
        assert_eq!(at("2001:db8:1:2::1"), at("2001:db8:1:2:ffff::9"));
        assert_ne!(at("2001:db8:1:2::1"), at("2001:db8:1:3::1"));
        assert_eq!(at("::ffff:192.0.2.7"), at("192.0.2.7"));
        assert_ne!(at("192.0.2.7"), at("192.0.2.8"));
    }

    async fn send_start(socket: &mut Client, csrf: &str) {
        let start = json!({"type": "rast.start", "csrf": csrf}).to_string();
        socket.send(Msg::Text(start.into())).await.unwrap();
    }

    async fn next_text(socket: &mut Client) -> String {
        match tokio::time::timeout(Duration::from_secs(5), socket.next()).await {
            Ok(Some(Ok(Msg::Text(text)))) => text.as_str().to_string(),
            other => panic!("expected text, got {other:?}"),
        }
    }

    /// The close code the socket ends with (skipping `rast.error` and data).
    async fn close_code(socket: &mut Client) -> u16 {
        loop {
            match tokio::time::timeout(Duration::from_secs(5), socket.next()).await {
                Ok(Some(Ok(Msg::Close(Some(frame))))) => return u16::from(frame.code),
                Ok(Some(Ok(Msg::Close(None)))) => return 1005,
                Ok(Some(Ok(_))) => continue,
                other => panic!("expected a close, got {other:?}"),
            }
        }
    }

    /// The fake app: a WebSocket server on the app's socket that records
    /// what it gets and echoes text and binary. Text `BIG` makes it send 8
    /// MiB and one byte; `CLOSE` makes it close with 4123. Requests that
    /// are not WebSocket upgrades get a plain answer.
    fn fake_app(app: &App, seen: Arc<Mutex<Seen>>) {
        let listener = UnixListener::bind(app.app_socket()).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut head = vec![0u8; 8192];
                    let mut text = String::new();
                    for _ in 0..100 {
                        use std::os::fd::AsRawFd;
                        if stream.readable().await.is_err() {
                            return;
                        }
                        let peeked = stream.try_io(tokio::io::Interest::READABLE, || {
                            // SAFETY: `head` is valid for `head.len()` bytes;
                            // MSG_PEEK leaves the data for the WebSocket handshake.
                            let read = unsafe {
                                libc::recv(
                                    stream.as_raw_fd(),
                                    head.as_mut_ptr().cast(),
                                    head.len(),
                                    libc::MSG_PEEK,
                                )
                            };
                            if read < 0 {
                                Err(std::io::Error::last_os_error())
                            } else {
                                Ok(read as usize)
                            }
                        });
                        let read = match peeked {
                            Ok(0) | Err(_) if !matches!(&peeked, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock) => {
                                return
                            }
                            Ok(read) => read,
                            Err(_) => continue,
                        };
                        text = String::from_utf8_lossy(&head[..read]).to_string();
                        if text.contains("\r\n\r\n") {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    seen.lock().unwrap().heads.push(text.clone());
                    if !text.to_ascii_lowercase().contains("upgrade: websocket") {
                        use tokio::io::{AsyncReadExt, AsyncWriteExt};
                        let mut stream = stream;
                        let _ = stream.read(&mut head).await;
                        let _ = stream
                            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 5\r\n\r\nplain")
                            .await;
                        // Keep-alive: the connection ends when RAST closes it.
                        while matches!(stream.read(&mut head).await, Ok(n) if n > 0) {}
                        return;
                    }
                    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
                        return;
                    };
                    while let Some(Ok(message)) = socket.next().await {
                        match message {
                            Msg::Text(text) if text.as_str() == "BIG" => {
                                let big = vec![7u8; FROM_APP_MAX + 1];
                                let _ = socket.send(Msg::Binary(big.into())).await;
                            }
                            Msg::Text(text) if text.as_str() == "CLOSE" => {
                                let _ = socket
                                    .send(Msg::Close(Some(CloseFrame {
                                        code: CloseCode::from(4123),
                                        reason: "from the app".into(),
                                    })))
                                    .await;
                            }
                            Msg::Text(text) => {
                                seen.lock()
                                    .unwrap()
                                    .messages
                                    .push(text.as_str().to_string());
                                let _ = socket.send(Msg::Text(text)).await;
                            }
                            Msg::Binary(bytes) => {
                                seen.lock()
                                    .unwrap()
                                    .messages
                                    .push(format!("bin:{}", bytes.len()));
                                let _ = socket.send(Msg::Binary(bytes)).await;
                            }
                            Msg::Close(frame) => {
                                if let Some(frame) = frame {
                                    seen.lock().unwrap().closes.push(u16::from(frame.code));
                                }
                                break;
                            }
                            _ => {}
                        }
                    }
                });
            }
        });
    }

    fn status_of(result: Result<Client, tungstenite::Error>) -> (StatusCode, String) {
        match result {
            Err(tungstenite::Error::Http(response)) => (
                response.status(),
                response
                    .body()
                    .as_ref()
                    .map(|b| String::from_utf8_lossy(b).to_string())
                    .unwrap_or_default(),
            ),
            Ok(_) => panic!("the upgrade went through"),
            Err(other) => panic!("not an HTTP answer: {other:?}"),
        }
    }

    #[tokio::test]
    async fn text_and_binary_pass_both_ways() {
        let rig = Rig::start().await;
        let mut socket = rig.ready().await;
        socket.send(Msg::Text("hello".into())).await.unwrap();
        assert_eq!(next_text(&mut socket).await, "hello");
        let bytes: Vec<u8> = (0..=255u8).collect();
        socket
            .send(Msg::Binary(bytes.clone().into()))
            .await
            .unwrap();
        match tokio::time::timeout(Duration::from_secs(5), socket.next()).await {
            Ok(Some(Ok(Msg::Binary(echo)))) => assert_eq!(echo.as_ref(), bytes.as_slice()),
            other => panic!("expected binary, got {other:?}"),
        }
        // A close frame from the app passes through with its code.
        socket.send(Msg::Text("CLOSE".into())).await.unwrap();
        assert_eq!(close_code(&mut socket).await, 4123);
        // A close frame from the page reaches the app with its code.
        let mut other = rig.ready().await;
        other
            .send(Msg::Close(Some(CloseFrame {
                code: CloseCode::from(4000),
                reason: "bye".into(),
            })))
            .await
            .unwrap();
        let _ = close_code(&mut other).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while !rig.seen().closes.contains(&4000) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the app saw 4000");
    }

    #[tokio::test]
    async fn the_start_message_never_reaches_the_app() {
        let rig = Rig::start().await;
        let mut socket = rig.ready().await;
        socket.send(Msg::Text("first".into())).await.unwrap();
        assert_eq!(next_text(&mut socket).await, "first");
        assert_eq!(rig.seen().messages, ["first"]);
    }

    #[tokio::test]
    async fn identity_headers_reach_the_app() {
        let rig = Rig::start().await;
        let mut request = format!("ws://{}{WS}", rig.addr)
            .into_client_request()
            .unwrap();
        let headers = request.headers_mut();
        headers.insert(header::COOKIE, rig.admin.0.parse().unwrap());
        headers.insert(header::ORIGIN, "https://rast.test".parse().unwrap());
        headers.insert(header::AUTHORIZATION, "Bearer secret".parse().unwrap());
        headers.insert("x-rast-user", "{\"admin\":false}".parse().unwrap());
        headers.insert("x-rast-token", "forged".parse().unwrap());
        let stream = TcpStream::connect(rig.addr).await.unwrap();
        let (mut socket, _) = tokio_tungstenite::client_async(request, stream)
            .await
            .unwrap();
        send_start(&mut socket, &rig.admin.1).await;
        assert_eq!(next_text(&mut socket).await, r#"{"type":"rast.ready"}"#);

        let head = rig
            .seen()
            .heads
            .last()
            .cloned()
            .unwrap()
            .to_ascii_lowercase();
        assert!(head.starts_with("get /api/ai/ws http/1.1\r\n"), "{head}");
        assert!(head.contains("host: rast-app\r\n"), "{head}");
        assert!(
            head.contains(&format!("x-rast-token: {}\r\n", rig.app.token)),
            "{head}"
        );
        assert_eq!(head.matches("x-rast-token").count(), 1, "{head}");
        assert_eq!(head.matches("x-rast-user").count(), 1, "{head}");
        assert!(head.contains("\"username\":\"boss\""), "{head}");
        assert!(head.contains("\"admin\":true"), "{head}");
        assert!(head.contains("x-rast-client-ip: 127.0.0.1\r\n"), "{head}");
        for left_out in ["cookie", "authorization", "origin", "secret", "forged"] {
            assert!(!head.contains(left_out), "{left_out}: {head}");
        }
    }

    #[tokio::test]
    async fn undeclared_paths_keep_the_plain_proxy() {
        let rig = Rig::start().await;
        let result = rig
            .connect("/api/ai/other", Some(&rig.admin), Some("https://rast.test"))
            .await;
        // The app answered a plain request: no upgrade.
        let (status, body) = status_of(result);
        assert_eq!((status, body.as_str()), (StatusCode::OK, "plain"));
        let head = rig
            .seen()
            .heads
            .last()
            .cloned()
            .unwrap()
            .to_ascii_lowercase();
        assert!(head.starts_with("get /api/ai/other http/1.1"), "{head}");
        // As before: `Upgrade` and `Connection` are dropped, the rest passes.
        assert!(!head.contains("upgrade:"), "{head}");
        assert!(!head.contains("connection:"), "{head}");
        assert!(head.contains("x-rast-token"), "{head}");
    }

    #[tokio::test]
    async fn another_sites_origin_is_refused() {
        let rig = Rig::start().await;
        for origin in [Some("https://evil.example"), Some("null"), None] {
            let (status, body) = status_of(rig.connect(WS, Some(&rig.admin), origin).await);
            assert_eq!(status, StatusCode::FORBIDDEN, "{origin:?}");
            assert!(body.contains("\"forbidden\""), "{body}");
        }
        assert!(rig.seen().heads.is_empty(), "the app saw nothing");
    }

    #[tokio::test]
    async fn the_upgrade_has_its_own_answers_before_it() {
        let rig = Rig::start().await;
        let origin = Some("https://rast.test");
        // Not signed in.
        let (status, body) = status_of(rig.connect(WS, None, origin).await);
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(body.contains("\"unauthorized\""), "{body}");
        // A query string.
        let (status, body) = status_of(
            rig.connect(&format!("{WS}?token=1"), Some(&rig.admin), origin)
                .await,
        );
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        // The server is not running.
        rig.app.set_state_for_tests("stopped");
        let (status, body) = status_of(rig.connect(WS, Some(&rig.admin), origin).await);
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("\"unavailable\""), "{body}");
        rig.app.set_state_for_tests("running");
        assert!(rig.seen().heads.is_empty(), "the app saw nothing");
    }

    #[tokio::test]
    async fn an_account_without_the_app_is_refused() {
        let rig = Rig::start().await;
        crate::users::create(
            &rig.state.db,
            &rig.state.config,
            "sari",
            PASSWORD,
            Role::User,
            None,
            None,
        )
        .await
        .unwrap();
        let sari = rig.login("sari").await;
        let (status, _) = status_of(
            rig.connect(WS, Some(&sari), Some("https://rast.test"))
                .await,
        );
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn the_start_message_needs_csrf_within_ten_seconds() {
        let rig = Rig::start().await;
        // A wrong token.
        let mut socket = rig
            .connect(WS, Some(&rig.admin), Some("https://rast.test"))
            .await
            .unwrap();
        send_start(&mut socket, "not-the-token").await;
        let error = next_text(&mut socket).await;
        assert!(error.contains("rast.error"), "{error}");
        assert_eq!(close_code(&mut socket).await, 4403);
        // Another shape.
        let mut socket = rig
            .connect(WS, Some(&rig.admin), Some("https://rast.test"))
            .await
            .unwrap();
        socket.send(Msg::Text("hello".into())).await.unwrap();
        assert_eq!(close_code(&mut socket).await, 4403);
        // No start message at all.
        START_TIMEOUT_MS_FOR_TESTS.store(1_000, Ordering::SeqCst);
        let mut socket = rig
            .connect(WS, Some(&rig.admin), Some("https://rast.test"))
            .await
            .unwrap();
        START_TIMEOUT_MS_FOR_TESTS.store(10_000, Ordering::SeqCst);
        assert_eq!(close_code(&mut socket).await, 4408);
        assert!(rig.seen().heads.is_empty(), "the app was never contacted");
        assert_eq!(rig.app.sockets.open(), 0);
    }

    #[tokio::test]
    async fn oversized_messages_close_with_1009() {
        let rig = Rig::start().await;
        // From the page: over 1 MiB.
        let mut socket = rig.ready().await;
        let big = vec![1u8; FROM_PAGE_MAX + 1];
        let _ = socket.send(Msg::Binary(big.into())).await;
        assert_eq!(close_code(&mut socket).await, 1009);
        // From the app: over 8 MiB.
        let mut socket = rig.ready().await;
        socket.send(Msg::Text("BIG".into())).await.unwrap();
        assert_eq!(close_code(&mut socket).await, 1009);
        // Messages at the limit pass.
        let mut socket = rig.ready().await;
        let exact = vec![2u8; FROM_PAGE_MAX];
        socket.send(Msg::Binary(exact.into())).await.unwrap();
        match tokio::time::timeout(Duration::from_secs(5), socket.next()).await {
            Ok(Some(Ok(Msg::Binary(echo)))) => assert_eq!(echo.len(), FROM_PAGE_MAX),
            other => panic!("expected the echo, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn sign_out_closes_with_4401() {
        let rig = Rig::start().await;
        let mut socket = rig.ready().await;
        let logout = HttpRequest::builder()
            .method("POST")
            .uri("/api/auth/logout")
            .header(header::COOKIE, &rig.admin.0)
            .header("x-csrf-token", &rig.admin.1)
            .body(Body::empty())
            .unwrap();
        let response = api::router(rig.state.clone())
            .oneshot(logout)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(close_code(&mut socket).await, 4401);
        tokio::time::timeout(Duration::from_secs(5), async {
            while !rig.seen().closes.contains(&4401) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the app saw 4401");
    }

    #[tokio::test]
    async fn lost_access_closes_with_4403_at_once() {
        let rig = Rig::start().await;
        crate::users::create(
            &rig.state.db,
            &rig.state.config,
            "sari",
            PASSWORD,
            Role::User,
            None,
            None,
        )
        .await
        .unwrap();
        let sari_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'sari'")
            .fetch_one(&rig.state.db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT OR REPLACE INTO user_app_rules (user_id, app_id, rule, updated_at)
             VALUES (?, 'agent', 'allow', 0)",
        )
        .bind(sari_id)
        .execute(&rig.state.db)
        .await
        .unwrap();
        crate::access::bump_generation();
        let sari = rig.login("sari").await;
        let mut socket = rig
            .connect(WS, Some(&sari), Some("https://rast.test"))
            .await
            .expect("sari may open the app");
        send_start(&mut socket, &sari.1).await;
        assert_eq!(next_text(&mut socket).await, r#"{"type":"rast.ready"}"#);
        socket.send(Msg::Text("still here".into())).await.unwrap();
        assert_eq!(next_text(&mut socket).await, "still here");

        // The rule goes; the account is told through the event bus.
        sqlx::query("DELETE FROM user_app_rules WHERE user_id = ?")
            .bind(sari_id)
            .execute(&rig.state.db)
            .await
            .unwrap();
        crate::access::bump_generation();
        let told = std::time::Instant::now();
        rig.state
            .events
            .publish_user("access.changed", sari_id, json!({"reason": "test"}));
        assert_eq!(close_code(&mut socket).await, 4403);
        assert!(
            told.elapsed() < Duration::from_secs(3),
            "{:?}",
            told.elapsed()
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while !rig.seen().closes.contains(&4403) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the app saw 4403");
    }

    /// The account's row changes under an open socket; the account is told
    /// through the event bus.
    async fn change_account(rig: &Rig, sql: &'static str, bind: &str) {
        let id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'boss'")
            .fetch_one(&rig.state.db)
            .await
            .unwrap();
        sqlx::query(sql)
            .bind(bind)
            .bind(id)
            .execute(&rig.state.db)
            .await
            .unwrap();
        crate::access::bump_generation();
        rig.state
            .events
            .publish_user("user.changed", id, json!({"reason": "test"}));
    }

    async fn closes_with_4403_on_both_sides(rig: &Rig, mut socket: Client) {
        let told = std::time::Instant::now();
        assert_eq!(close_code(&mut socket).await, 4403);
        assert!(told.elapsed() < Duration::from_secs(3));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !rig.seen().closes.contains(&4403) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the app saw 4403");
    }

    #[tokio::test]
    async fn a_role_change_closes_with_4403() {
        let rig = Rig::start().await;
        // The role the account is demoted to may still open the app.
        let id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'boss'")
            .fetch_one(&rig.state.db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT OR REPLACE INTO user_app_rules (user_id, app_id, rule, updated_at)
             VALUES (?, 'agent', 'allow', 0)",
        )
        .bind(id)
        .execute(&rig.state.db)
        .await
        .unwrap();
        let mut socket = rig.ready().await;
        socket.send(Msg::Text("still here".into())).await.unwrap();
        assert_eq!(next_text(&mut socket).await, "still here");
        change_account(&rig, "UPDATE users SET role = ? WHERE id = ?", "user").await;
        closes_with_4403_on_both_sides(&rig, socket).await;
    }

    #[tokio::test]
    async fn a_new_name_or_display_name_closes_with_4403() {
        for (sql, value) in [
            ("UPDATE users SET username = ? WHERE id = ?", "chief"),
            ("UPDATE users SET display_name = ? WHERE id = ?", "The Boss"),
        ] {
            let rig = Rig::start().await;
            let socket = rig.ready().await;
            change_account(&rig, sql, value).await;
            closes_with_4403_on_both_sides(&rig, socket).await;
        }
    }

    #[tokio::test]
    async fn a_pending_password_change_closes_with_4403() {
        let rig = Rig::start().await;
        let socket = rig.ready().await;
        change_account(
            &rig,
            "UPDATE users SET must_change_password = CAST(? AS INTEGER) WHERE id = ?",
            "1",
        )
        .await;
        closes_with_4403_on_both_sides(&rig, socket).await;
    }

    #[tokio::test]
    async fn mandatory_2fa_without_enrollment_closes_with_4403() {
        let rig = Rig::start().await;
        let socket = rig.ready().await;
        crate::db::set_setting(
            &rig.state.db,
            crate::auth::totp::TwoFactorPolicy::SETTING_KEY,
            "admins",
        )
        .await
        .unwrap();
        // The setting alone tells the sockets: no account row changes.
        rig.state
            .events
            .publish_admin("settings.changed", json!({"keys": ["requireTwoFactor"]}));
        closes_with_4403_on_both_sides(&rig, socket).await;
    }

    #[tokio::test]
    async fn a_replaced_app_closes_with_1011_on_its_status_event() {
        let rig = Rig::start().await;
        let mut socket = rig.ready().await;
        // A sync replaced the App; the old one's stop is published.
        let spec = serde_json::from_value(json!({
            "id": "agent", "window": {"entry": "index.js", "sdk": 1},
            "server": {"executable": "bin/x", "hostApi": 1, "apiPrefix": "/api/ai",
                       "eventPrefix": "ai.", "webSockets": [WS]}
        }))
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let newer = App::for_tests("agent", spec, dir.path().to_path_buf());
        rig.state.apps.insert_for_tests(newer);
        rig.state.events.publish_scoped(
            crate::apphost::SERVER_EVENT,
            crate::events::EventScope::Admin,
            json!({"app": "agent"}),
        );
        assert_eq!(close_code(&mut socket).await, 1011);
    }

    // ---- byte budgets ---------------------------------------------------------

    fn bytes_of(n: usize) -> Result<Vec<u8>, ()> {
        Ok(vec![0u8; n])
    }

    fn data_of(item: Result<Vec<u8>, ()>) -> In {
        In::Data(Out::Binary(Bytes::from(item.unwrap())))
    }

    /// Runs `read_side` over `sizes` into a queue nobody empties yet.
    fn reader(
        sizes: &[usize],
        budgets: Budgets,
    ) -> (
        tokio::task::JoinHandle<()>,
        mpsc::Receiver<Queued>,
        mpsc::UnboundedReceiver<Note>,
    ) {
        let (to, rx) = mpsc::channel(IN_FLIGHT);
        let (notes, notes_rx) = mpsc::unbounded_channel();
        let stream = futures::stream::iter(sizes.iter().map(|n| bytes_of(*n)).collect::<Vec<_>>());
        let task = tokio::spawn(read_side(
            stream,
            Side::App,
            Lane {
                queue: to,
                budgets,
                refresh: WAIT_REFRESH,
                known: None,
            },
            notes,
            Arc::new(AtomicU64::new(0)),
            Instant::now(),
            data_of,
        ));
        (task, rx, notes_rx)
    }

    /// Budgets with the given socket and app semaphores; the account's and
    /// the server's have room.
    fn budgets(socket: &Arc<Semaphore>, app: &Arc<Semaphore>) -> Budgets {
        Budgets {
            socket: socket.clone(),
            account: Arc::new(Semaphore::new(1000)),
            app: app.clone(),
            server: Arc::new(Semaphore::new(1000)),
        }
    }

    /// Lets the spawned tasks run until they wait.
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn a_reader_waits_for_the_budget_and_goes_on_when_it_is_written() {
        // A page that does not read: the first two messages fill the
        // socket's 8 bytes, the third waits.
        let socket = Arc::new(Semaphore::new(8));
        let app = Arc::new(Semaphore::new(100));
        let (task, mut rx, _notes) = reader(&[4, 4, 4], budgets(&socket, &app));
        settle().await;
        assert_eq!(socket.available_permits(), 0);
        assert_eq!(app.available_permits(), 92);
        assert!(!task.is_finished());
        // The writer is done with the first message: the third passes.
        drop(rx.recv().await.unwrap());
        settle().await;
        assert_eq!(socket.available_permits(), 0);
        assert!(rx.recv().await.is_some() && rx.recv().await.is_some());
        settle().await;
        assert!(task.is_finished());
        assert_eq!(
            (socket.available_permits(), app.available_permits()),
            (8, 100)
        );
    }

    #[tokio::test]
    async fn the_app_budget_is_shared_by_sockets_and_comes_back_on_close() {
        let app = Arc::new(Semaphore::new(10));
        let one = Arc::new(Semaphore::new(100));
        let two = Arc::new(Semaphore::new(100));
        let (first, rx1, _n1) = reader(&[6], budgets(&one, &app));
        settle().await;
        let (second, mut rx2, _n2) = reader(&[6], budgets(&two, &app));
        settle().await;
        // The second socket waits for the first one's share.
        assert!(first.is_finished() && !second.is_finished());
        // (The waiter holds the 4 bytes that were left, as the semaphore queues them.)
        assert_eq!(app.available_permits(), 0);
        // The socket ends: its queue is dropped and the bytes come back.
        drop(rx1);
        settle().await;
        assert!(rx2.recv().await.is_some());
        drop(rx2);
        settle().await;
        assert_eq!(app.available_permits(), 10);
        assert_eq!(one.available_permits(), 100);
    }

    #[tokio::test]
    async fn every_byte_comes_back_after_a_socket_closes() {
        let rig = Rig::start().await;
        let mut socket = rig.ready().await;
        socket
            .send(Msg::Binary(vec![1u8; 100_000].into()))
            .await
            .unwrap();
        assert!(matches!(socket.next().await, Some(Ok(Msg::Binary(_)))));
        socket.send(Msg::Close(None)).await.unwrap();
        let _ = close_code(&mut socket).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while rig.app.sockets.bytes.available_permits() != APP_BYTES
                || rig.app.sockets.open() != 0
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the budget is whole again");
    }

    #[test]
    fn the_server_takes_32_sockets_across_all_apps() {
        let shared = Arc::new(Shared::default());
        for _ in 0..PER_SERVER {
            assert!(shared.take());
        }
        assert!(!shared.take(), "one more than the server takes");
        shared.release();
        assert!(shared.take());
        assert_eq!(shared.bytes.available_permits(), SERVER_BYTES);
    }

    #[tokio::test]
    async fn a_full_app_gives_the_servers_place_back() {
        let rig = Rig::start().await;
        let shared = Arc::new(Shared::default());
        let guards: Vec<_> = (0..PER_ACCOUNT)
            .map(|_| SocketGuard::take(&shared, &rig.app, 1).expect("a place"))
            .collect();
        // The ninth socket of the account is refused and leaves no count.
        assert!(SocketGuard::take(&shared, &rig.app, 1).is_none());
        assert_eq!(shared.open.load(Ordering::SeqCst), PER_ACCOUNT);
        drop(guards);
        assert_eq!(shared.open.load(Ordering::SeqCst), 0);
        assert_eq!(rig.app.sockets.open(), 0);
    }

    #[tokio::test]
    async fn a_stalled_writer_reports_slow_and_gives_its_bytes_back() {
        // A side that never takes a message.
        let sink = Box::pin(futures::sink::unfold((), |(), _: u8| {
            futures::future::pending::<Result<(), ()>>()
        }));
        let (queue, data) = mpsc::channel(IN_FLIGHT);
        let (_control, control_rx) = mpsc::unbounded_channel();
        let (notes, mut notes_rx) = mpsc::unbounded_channel();
        let budget = Arc::new(Semaphore::new(10));
        let held = vec![budget.clone().acquire_many_owned(10).await.unwrap()];
        queue
            .send(Queued {
                out: Out::Ping,
                _held: held,
            })
            .await
            .unwrap();
        let writer = tokio::spawn(write_side(
            Side::Page,
            sink,
            data,
            control_rx,
            notes,
            Duration::from_millis(50),
            |_| 0u8,
        ));
        let note = tokio::time::timeout(Duration::from_secs(5), notes_rx.recv())
            .await
            .expect("within the timeout");
        assert!(matches!(note, Some(Note::Slow)));
        tokio::time::timeout(Duration::from_secs(5), writer)
            .await
            .expect("the writer ends")
            .unwrap();
        assert_eq!(budget.available_permits(), 10);
    }

    #[tokio::test]
    async fn a_reader_that_waits_for_budget_is_still_alive() {
        let socket = Arc::new(Semaphore::new(4));
        let app = Arc::new(Semaphore::new(100));
        let (to, _rx) = mpsc::channel(IN_FLIGHT);
        let (notes, _notes_rx) = mpsc::unbounded_channel();
        let seen = Arc::new(AtomicU64::new(0));
        let since = Instant::now() - Duration::from_secs(1000);
        // The second message waits for budget nobody gives back.
        let stream = futures::stream::iter(vec![bytes_of(4), bytes_of(4)]);
        let task = tokio::spawn(read_side(
            stream,
            Side::App,
            Lane {
                queue: to,
                budgets: budgets(&socket, &app),
                refresh: Duration::from_millis(10),
                known: None,
            },
            notes,
            seen.clone(),
            since,
            data_of,
        ));
        settle().await;
        let first = seen.load(Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!task.is_finished());
        assert!(
            seen.load(Ordering::Relaxed) >= first + 50,
            "{first} -> {}",
            seen.load(Ordering::Relaxed)
        );
        task.abort();
    }

    /// Another account, allowed to open the app.
    async fn second_account(rig: &Rig) -> (String, String) {
        crate::users::create(
            &rig.state.db,
            &rig.state.config,
            "sari",
            PASSWORD,
            Role::User,
            None,
            None,
        )
        .await
        .unwrap();
        let id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'sari'")
            .fetch_one(&rig.state.db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT OR REPLACE INTO user_app_rules (user_id, app_id, rule, updated_at)
             VALUES (?, 'agent', 'allow', 0)",
        )
        .bind(id)
        .execute(&rig.state.db)
        .await
        .unwrap();
        crate::access::bump_generation();
        rig.login("sari").await
    }

    /// Pages that send and never read, so the app's echoes pile up: the
    /// halves are kept, the senders run on their own.
    async fn stalled_pages(
        rig: &Rig,
        count: usize,
        messages: usize,
    ) -> (Vec<tokio::task::JoinHandle<()>>, Vec<impl Sized>) {
        let mut senders = Vec::new();
        let mut kept = Vec::new();
        for _ in 0..count {
            let (mut sink, stream) = rig.ready().await.split();
            senders.push(tokio::spawn(async move {
                for _ in 0..messages {
                    let big = Msg::Binary(vec![9u8; FROM_PAGE_MAX].into());
                    if sink.send(big).await.is_err() {
                        break;
                    }
                }
                std::future::pending::<()>().await;
            }));
            kept.push(stream);
        }
        (senders, kept)
    }

    #[tokio::test]
    async fn a_stalled_account_leaves_another_accounts_socket_alone() {
        let rig = Rig::start().await;
        let sari = second_account(&rig).await;
        let mut mine = rig
            .connect(WS, Some(&sari), Some("https://rast.test"))
            .await
            .expect("upgrade");
        send_start(&mut mine, &sari.1).await;
        assert_eq!(next_text(&mut mine).await, r#"{"type":"rast.ready"}"#);

        // The administrator's pages stop reading. Together they hold at
        // most one account's share, however many there are.
        let (senders, _pages) = stalled_pages(&rig, 4, 24).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while APP_BYTES - rig.app.sockets.bytes.available_permits() < 4 << 20 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the stalled pages hold bytes");
        tokio::time::sleep(Duration::from_millis(300)).await;
        let held = APP_BYTES - rig.app.sockets.bytes.available_permits();
        assert!(held <= ACCOUNT_BYTES, "{held} bytes held");

        // The other account's socket still works, and is still open.
        for round in 0..3 {
            let text = format!("hello {round}");
            mine.send(Msg::Text(text.clone().into())).await.unwrap();
            assert_eq!(next_text(&mut mine).await, text);
        }
        assert_eq!(rig.app.sockets.open(), 5);
        for sender in senders {
            sender.abort();
        }
    }

    #[tokio::test]
    async fn a_page_that_stops_reading_is_closed_when_its_send_stalls() {
        let rig = Rig::start().await;
        rig.app.sockets.set_write_stall(Duration::from_millis(300));
        let (senders, _pages) = stalled_pages(&rig, 1, 40).await;
        tokio::time::timeout(Duration::from_secs(10), async {
            while rig.app.sockets.bytes.available_permits() != APP_BYTES
                || rig.app.sockets.open() != 0
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the socket is closed and the budget whole again");
        assert_eq!(
            rig.state.apps.ws.bytes.available_permits(),
            SERVER_BYTES,
            "the server's budget too"
        );
        for sender in senders {
            sender.abort();
        }
    }

    #[tokio::test]
    async fn socket_limits() {
        let rig = Rig::start().await;
        let mut open = Vec::new();
        for _ in 0..PER_ACCOUNT {
            open.push(rig.ready().await);
        }
        assert_eq!(rig.app.sockets.open(), PER_ACCOUNT);
        let (status, body) = status_of(
            rig.connect(WS, Some(&rig.admin), Some("https://rast.test"))
                .await,
        );
        assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
        assert!(body.contains("\"too_many_sockets\""), "{body}");
        // A socket that ends gives its place back.
        let mut first = open.remove(0);
        first.send(Msg::Close(None)).await.unwrap();
        let _ = close_code(&mut first).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while rig.app.sockets.open() >= PER_ACCOUNT {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the place is free again");
        let _again = rig.ready().await;
    }

    #[test]
    fn counts_are_per_account_and_per_app() {
        let sockets = Sockets::default();
        for _ in 0..PER_ACCOUNT {
            assert!(sockets.take(1, PER_ACCOUNT, PER_APP));
        }
        assert!(
            !sockets.take(1, PER_ACCOUNT, PER_APP),
            "9th for one account"
        );
        // Other accounts fill the app up to its limit.
        for account in 2..=(PER_APP / PER_ACCOUNT) as i64 {
            for _ in 0..PER_ACCOUNT {
                assert!(sockets.take(account, PER_ACCOUNT, PER_APP));
            }
        }
        assert_eq!(sockets.open(), PER_APP);
        assert!(
            !sockets.take(9, PER_ACCOUNT, PER_APP),
            "one more than the app takes"
        );
        sockets.release(1);
        assert!(sockets.take(9, PER_ACCOUNT, PER_APP));
    }

    #[test]
    fn the_start_message_is_strict() {
        assert_eq!(
            parse_start(r#"{"type":"rast.start","csrf":"abc"}"#).as_deref(),
            Some("abc")
        );
        for bad in [
            r#"{"type":"start","csrf":"abc"}"#,
            r#"{"type":"rast.start"}"#,
            r#"{"type":"rast.start","csrf":"abc","extra":1}"#,
            r#"{"type":"rast.start","csrf":7}"#,
            r#"{"csrf":"abc"}"#,
            "rast.start",
            "",
        ] {
            assert!(parse_start(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn limits_and_close_codes_follow_the_contract() {
        assert_eq!(FROM_PAGE_MAX, 1 << 20);
        assert_eq!(FROM_APP_MAX, 8 << 20);
        assert_eq!(IN_FLIGHT, 16);
        assert_eq!((PER_ACCOUNT, PER_APP, PER_SERVER), (8, 32, 32));
        assert_eq!(
            (SOCKET_BYTES, ACCOUNT_BYTES, APP_BYTES, SERVER_BYTES),
            (16 << 20, 16 << 20, 64 << 20, 128 << 20)
        );
        assert_eq!(WRITE_STALL, Duration::from_secs(15));
        assert_eq!(TOO_SLOW, (1008, "too slow"));
        assert_eq!(PING_EVERY, Duration::from_secs(30));
        assert_eq!(DEAD_AFTER, Duration::from_secs(90));
        assert_eq!(RECHECK_EVERY, Duration::from_secs(60));
        assert_eq!(START_TIMEOUT, Duration::from_secs(10));
        assert_eq!(CONNECT_TIMEOUT, Duration::from_secs(10));
        assert_eq!(
            (
                NO_START.close,
                BAD_CSRF.close,
                UNREACHABLE.close,
                TOO_BIG.close
            ),
            (4408, 4403, 1011, 1009)
        );
        assert_eq!((SESSION_ENDED.0, ACCESS_LOST.0), (4401, 4403));
        for code in [1000, 1001, 1011, 3000, 4401, 4999] {
            assert!(forwardable(code), "{code}");
        }
        for code in [999, 1004, 1005, 1006, 1015, 2999, 5000] {
            assert!(!forwardable(code), "{code}");
        }
    }

    #[test]
    fn only_websocket_upgrades_to_declared_paths_qualify() {
        let spec = |sockets: serde_json::Value| {
            serde_json::from_value(json!({
                "id": "agent", "window": {"entry": "index.js", "sdk": 1},
                "server": {"executable": "bin/x", "hostApi": 1, "apiPrefix": "/api/ai",
                           "eventPrefix": "ai.", "webSockets": sockets}
            }))
            .unwrap()
        };
        let dir = std::path::PathBuf::from("/nonexistent");
        let declared = App::for_tests("agent", spec(json!([WS])), dir.clone());
        let none = App::for_tests("agent", spec(json!(null)), dir);
        let upgrade = |path: &str, method: &str, key: bool| {
            let mut builder = HttpRequest::builder()
                .method(method)
                .uri(path)
                .header(header::CONNECTION, "keep-alive, Upgrade")
                .header(header::UPGRADE, "WebSocket");
            if key {
                builder = builder.header(header::SEC_WEBSOCKET_KEY, "x");
            }
            builder.body(Body::empty()).unwrap()
        };
        assert!(is_pass_through(&declared, &upgrade(WS, "GET", true)));
        assert!(!is_pass_through(&declared, &upgrade(WS, "POST", true)));
        assert!(!is_pass_through(&declared, &upgrade(WS, "GET", false)));
        assert!(!is_pass_through(
            &declared,
            &upgrade("/api/ai/ws/", "GET", true)
        ));
        assert!(!is_pass_through(
            &declared,
            &upgrade("/api/ai/other", "GET", true)
        ));
        assert!(!is_pass_through(&none, &upgrade(WS, "GET", true)));
        let plain = HttpRequest::builder().uri(WS).body(Body::empty()).unwrap();
        assert!(!is_pass_through(&declared, &plain));
    }
}
