//! The Browser app's API (see `crate::browser`).
//!
//! | Method | Path | Notes |
//! | --- | --- | --- |
//! | GET | `/api/browser` | `{available, reason?, running, max, maxTabs}`: whether this server runs the Browser |
//! | POST | `/api/browser/clear` | Stop the account's browser and remove its sign-ins, cookies, history and cache |
//! | GET | `/api/browser/ws` | WebSocket: the first message is `{type: "start", csrf, private?, width, height, language?, timezone?}`; then pictures of the active tab (binary JPEG) and JSON messages (`tabs`, `dialog`, `chooser`, `downloads`, `notice`, `clipboard`, `stopped`, `error`) one way, mouse, keyboard and commands the other |
//!
//! Only from the RAST page itself (same origin, CSRF token in the first
//! message); the account's session and Browser access are checked again every
//! minute, and the window closes when either ends.

use std::time::Duration;

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::HeaderMap,
    response::Response,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};

use super::terminal::{refuse, same_origin};
use crate::{
    auth::{csrf, AuthUser, Role},
    browser::{self, Command, Input, StartOptions},
    db,
    error::{AppError, AppResult},
    state::AppState,
};

/// How long the first message may take.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// How often the account's session and access are checked again.
const ACCESS_CHECK: Duration = Duration::from_secs(60);
/// The largest message a window sends (pasted text).
const MAX_MESSAGE: usize = 256 * 1024;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/browser", get(overview))
        .route("/api/browser/clear", post(clear))
        .route("/api/browser/ws", get(socket))
}

/// GET /api/browser
async fn overview(State(state): State<AppState>, _user: AuthUser) -> AppResult<Json<Value>> {
    let available = state.browsers.available();
    Ok(Json(json!({
        "available": available.is_ok(),
        "reason": available.err(),
        "running": state.browsers.running(),
        "max": browser::MAX_BROWSERS,
        "maxTabs": browser::MAX_TABS,
    })))
}

/// POST /api/browser/clear
async fn clear(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    state
        .browsers
        .clear(&user)
        .await
        .map_err(AppError::Unavailable)?;
    Ok(Json(json!({"cleared": true})))
}

/// GET /api/browser/ws — WebSocket upgrade.
async fn socket(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> AppResult<Response> {
    if !same_origin(&headers, &state.config) {
        return Err(AppError::Forbidden(
            "the Browser opens only from the RAST page itself",
        ));
    }
    Ok(upgrade
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |socket| run(socket, state, user)))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum MouseKind {
    Down,
    Up,
    Move,
    Wheel,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum KeyKind {
    Down,
    Up,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum ClientMessage {
    #[serde(rename_all = "camelCase")]
    Start {
        csrf: String,
        #[serde(default)]
        private: bool,
        width: u32,
        height: u32,
        #[serde(default)]
        language: Option<String>,
        #[serde(default)]
        timezone: Option<String>,
    },
    Resize {
        width: u32,
        height: u32,
    },
    Mouse {
        kind: MouseKind,
        x: f64,
        y: f64,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        buttons: u32,
        #[serde(default)]
        clicks: u32,
        #[serde(default)]
        modifiers: u32,
        #[serde(default)]
        dx: f64,
        #[serde(default)]
        dy: f64,
    },
    #[serde(rename_all = "camelCase")]
    Key {
        kind: KeyKind,
        key: String,
        code: String,
        #[serde(default)]
        key_code: u32,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        modifiers: u32,
        #[serde(default)]
        repeat: bool,
        #[serde(default)]
        location: u32,
    },
    Text {
        text: String,
    },
    Navigate {
        url: String,
    },
    Back,
    Forward,
    Reload,
    StopLoading,
    NewTab {
        #[serde(default)]
        url: Option<String>,
    },
    CloseTab {
        id: String,
    },
    SwitchTab {
        id: String,
    },
    Dialog {
        accept: bool,
        #[serde(default)]
        text: Option<String>,
    },
    Files {
        paths: Vec<String>,
    },
    CancelFiles,
    Copy,
    Quit,
}

/// A coordinate inside the page.
fn coordinate(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(0.0, 10_000.0)
    } else {
        0.0
    }
}

fn wheel(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(-10_000.0, 10_000.0)
    } else {
        0.0
    }
}

fn short(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn tab_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric())
}

/// The DevTools mouse event of a window's message.
#[allow(clippy::too_many_arguments)]
pub fn mouse_event(
    kind: &str,
    x: f64,
    y: f64,
    button: Option<&str>,
    buttons: u32,
    clicks: u32,
    modifiers: u32,
    dx: f64,
    dy: f64,
) -> Value {
    let button = match button {
        Some("left") => "left",
        Some("middle") => "middle",
        Some("right") => "right",
        Some("back") => "back",
        Some("forward") => "forward",
        _ => "none",
    };
    let mut event = json!({
        "type": kind,
        "x": coordinate(x),
        "y": coordinate(y),
        "modifiers": modifiers & 0xf,
        "buttons": buttons & 0x1f,
        "button": button,
        "clickCount": clicks.min(3),
    });
    if kind == "mouseWheel" {
        event["deltaX"] = json!(wheel(dx));
        event["deltaY"] = json!(wheel(dy));
    }
    event
}

/// The DevTools key event of a window's message.
#[allow(clippy::too_many_arguments)]
pub fn key_event(
    down: bool,
    key: &str,
    code: &str,
    key_code: u32,
    text: Option<&str>,
    modifiers: u32,
    repeat: bool,
    location: u32,
) -> Value {
    let text = text.filter(|t| !t.is_empty() && t.chars().count() <= 4);
    let kind = match (down, text) {
        (false, _) => "keyUp",
        (true, Some(_)) => "keyDown",
        (true, None) => "rawKeyDown",
    };
    let mut event = json!({
        "type": kind,
        "key": short(key, 32),
        "code": short(code, 32),
        "windowsVirtualKeyCode": key_code.min(255),
        "nativeVirtualKeyCode": key_code.min(255),
        "modifiers": modifiers & 0xf,
        "autoRepeat": repeat,
        "location": location.min(3),
    });
    if let (true, Some(text)) = (down, text) {
        event["text"] = json!(text);
        event["unmodifiedText"] = json!(text);
    }
    event
}

/// Whether the window may go on.
#[derive(Debug, PartialEq, Eq)]
enum Standing {
    Allowed,
    /// This sign-in ended (signed out, expired): the browser stays for the
    /// account's other windows.
    SessionEnded,
    /// The account lost the Browser (disabled, rule removed, role changed).
    AccessEnded,
}

/// The account's session and Browser access, read again (its role too).
async fn standing(state: &AppState, user: &AuthUser) -> Standing {
    let account: Result<Option<(String, i64)>, _> =
        sqlx::query_as("SELECT role, active FROM users WHERE id = ?")
            .bind(user.id)
            .fetch_optional(&state.db)
            .await;
    let Ok(Some((role, active))) = account else {
        return Standing::AccessEnded;
    };
    let Some(role) = Role::parse(&role).filter(|_| active == 1) else {
        return Standing::AccessEnded;
    };
    let current = AuthUser {
        role,
        ..user.clone()
    };
    let allowed = crate::access::app_access(&state.db, &current, "browser")
        .await
        .is_ok_and(|access| access.allowed);
    if !allowed {
        return Standing::AccessEnded;
    }
    let session: Result<Option<i64>, _> = sqlx::query_scalar(
        "SELECT 1 FROM sessions WHERE id = ? AND user_id = ? AND revoked_at IS NULL AND expires_at > ?",
    )
    .bind(&user.session_id)
    .bind(user.id)
    .bind(db::now_ms())
    .fetch_optional(&state.db)
    .await;
    if matches!(session, Ok(Some(_))) {
        Standing::Allowed
    } else {
        Standing::SessionEnded
    }
}

async fn send_text(socket: &mut WebSocket, text: &str) -> bool {
    socket.send(Message::Text(text.into())).await.is_ok()
}

async fn run(mut socket: WebSocket, state: AppState, user: AuthUser) {
    let start = match tokio::time::timeout(START_TIMEOUT, socket.recv()).await {
        Ok(Some(Ok(Message::Text(text)))) => {
            serde_json::from_str::<ClientMessage>(text.as_str()).ok()
        }
        _ => None,
    };
    let Some(ClientMessage::Start {
        csrf,
        private,
        width,
        height,
        language,
        timezone,
    }) = start
    else {
        refuse(
            &mut socket,
            "The Browser did not start correctly. Try again.",
        )
        .await;
        return;
    };
    if !csrf::verify_token(&csrf, &state.secrets, &user.session_id) {
        refuse(
            &mut socket,
            "Your session could not be verified. Reload the page.",
        )
        .await;
        return;
    }
    let _ = send_text(&mut socket, &json!({"type": "starting"}).to_string()).await;
    let options = StartOptions {
        width,
        height,
        language,
        timezone,
    };
    let session = match state.browsers.open(&user, private, &options).await {
        Ok(session) => session,
        Err(message) => {
            refuse(&mut socket, &message).await;
            return;
        }
    };
    // The newest window decides the page's size.
    session.command(Command::Resize { width, height });
    let mut viewer = session.join();
    for text in session.snapshot() {
        if !send_text(&mut socket, &text).await {
            return;
        }
    }
    let first = viewer.frames.borrow_and_update().clone();
    if let Some(frame) = first {
        if socket.send(Message::Binary(frame)).await.is_err() {
            return;
        }
    }
    let mut check = tokio::time::interval(ACCESS_CHECK);
    check.tick().await;
    loop {
        tokio::select! {
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    let Ok(message) = serde_json::from_str::<ClientMessage>(text.as_str()) else {
                        continue;
                    };
                    if !handle(&mut socket, &state, &user, &viewer.session, message).await {
                        break;
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => {}
            },
            update = viewer.updates.recv() => match update {
                Ok(text) => {
                    if !send_text(&mut socket, &text).await {
                        break;
                    }
                    if viewer.session.is_stopped() && text.contains("\"type\":\"stopped\"") {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    for text in viewer.session.snapshot() {
                        if !send_text(&mut socket, &text).await {
                            break;
                        }
                    }
                }
                Err(_) => break,
            },
            changed = viewer.frames.changed() => {
                if changed.is_err() {
                    break;
                }
                let frame = viewer.frames.borrow_and_update().clone();
                if let Some(frame) = frame {
                    if socket.send(Message::Binary(frame)).await.is_err() {
                        break;
                    }
                }
            },
            _ = check.tick() => {
                match standing(&state, &user).await {
                    Standing::Allowed => {}
                    Standing::SessionEnded => {
                        refuse(&mut socket, "You are signed out. Sign in again to go on.").await;
                        break;
                    }
                    Standing::AccessEnded => {
                        // Nothing goes on for an account without the Browser.
                        for private in [false, true] {
                            state.browsers.stop(browser::Key { user: user.id, private }, "closed");
                        }
                        refuse(&mut socket, "Your access to the Browser ended. An administrator can give it back.").await;
                        break;
                    }
                }
            },
        }
    }
    drop(viewer);
    let _ = socket.send(Message::Close(None)).await;
}

/// One message from the window; `false` ends the connection.
async fn handle(
    socket: &mut WebSocket,
    state: &AppState,
    user: &AuthUser,
    session: &std::sync::Arc<browser::Session>,
    message: ClientMessage,
) -> bool {
    match message {
        ClientMessage::Start { .. } => {}
        ClientMessage::Resize { width, height } => {
            session.command(Command::Resize { width, height })
        }
        ClientMessage::Mouse {
            kind,
            x,
            y,
            button,
            buttons,
            clicks,
            modifiers,
            dx,
            dy,
        } => {
            let kind = match kind {
                MouseKind::Down => "mousePressed",
                MouseKind::Up => "mouseReleased",
                MouseKind::Move => "mouseMoved",
                MouseKind::Wheel => "mouseWheel",
            };
            session.input(Input::Mouse(mouse_event(
                kind,
                x,
                y,
                button.as_deref(),
                buttons,
                clicks,
                modifiers,
                dx,
                dy,
            )));
        }
        ClientMessage::Key {
            kind,
            key,
            code,
            key_code,
            text,
            modifiers,
            repeat,
            location,
        } => session.input(Input::Key(key_event(
            matches!(kind, KeyKind::Down),
            &key,
            &code,
            key_code,
            text.as_deref(),
            modifiers,
            repeat,
            location,
        ))),
        ClientMessage::Text { text } => {
            if !text.is_empty() {
                session.input(Input::Text(short(&text, 200_000)));
            }
        }
        ClientMessage::Navigate { url } => session.command(Command::Navigate(url)),
        ClientMessage::Back => session.command(Command::Back),
        ClientMessage::Forward => session.command(Command::Forward),
        ClientMessage::Reload => session.command(Command::Reload),
        ClientMessage::StopLoading => session.command(Command::StopLoading),
        ClientMessage::NewTab { url } => session.command(Command::NewTab(url)),
        ClientMessage::CloseTab { id } if tab_id(&id) => session.command(Command::CloseTab(id)),
        ClientMessage::SwitchTab { id } if tab_id(&id) => session.command(Command::SwitchTab(id)),
        ClientMessage::CloseTab { .. } | ClientMessage::SwitchTab { .. } => {}
        ClientMessage::Dialog { accept, text } => session.command(Command::Dialog { accept, text }),
        ClientMessage::Files { paths } => {
            match state.browsers.stage_uploads(session, user, &paths).await {
                Ok(files) => session.command(Command::Files(files)),
                Err(message) => {
                    session.command(Command::CancelFiles);
                    return send_text(
                        socket,
                        &json!({"type": "notice", "text": message}).to_string(),
                    )
                    .await;
                }
            }
        }
        ClientMessage::CancelFiles => session.command(Command::CancelFiles),
        ClientMessage::Copy => {
            let (tx, rx) = tokio::sync::oneshot::channel();
            session.command(Command::Copy(tx));
            if let Ok(Ok(text)) = tokio::time::timeout(Duration::from_secs(5), rx).await {
                return send_text(
                    socket,
                    &json!({"type": "clipboard", "text": text}).to_string(),
                )
                .await;
            }
        }
        ClientMessage::Quit => {
            state.browsers.stop(session.key, "closed");
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mouse_and_keys_are_bounded() {
        let event = mouse_event(
            "mousePressed",
            -5.0,
            f64::NAN,
            Some("left"),
            0xff,
            9,
            0xff,
            0.0,
            0.0,
        );
        assert_eq!(event["x"], 0.0);
        assert_eq!(event["y"], 0.0);
        assert_eq!(event["clickCount"], 3);
        assert_eq!(event["modifiers"], 0xf);
        assert_eq!(event["button"], "left");
        assert!(event.get("deltaY").is_none());
        let wheel = mouse_event("mouseWheel", 10.0, 10.0, None, 0, 0, 0, 0.0, 1e9);
        assert_eq!(wheel["deltaY"], 10_000.0);
        assert_eq!(wheel["button"], "none");

        let a = key_event(true, "a", "KeyA", 65, Some("a"), 0, false, 0);
        assert_eq!(a["type"], "keyDown");
        assert_eq!(a["text"], "a");
        let enter = key_event(true, "Enter", "Enter", 13, Some("\r"), 0, false, 0);
        assert_eq!(enter["text"], "\r");
        let ctrl_a = key_event(true, "a", "KeyA", 65, None, 2, false, 0);
        assert_eq!(ctrl_a["type"], "rawKeyDown");
        assert!(ctrl_a.get("text").is_none());
        let up = key_event(false, "a", "KeyA", 65, Some("a"), 0, false, 0);
        assert_eq!(up["type"], "keyUp");
        assert!(up.get("text").is_none());
        assert_eq!(
            key_event(true, &"k".repeat(100), "c", 999, None, 0, false, 9)["windowsVirtualKeyCode"],
            255
        );
    }

    #[test]
    fn window_messages_parse() {
        let start: ClientMessage = serde_json::from_str(
            r#"{"type":"start","csrf":"x","private":true,"width":800,"height":600,"language":"id-ID","timezone":"Asia/Jakarta"}"#,
        )
        .unwrap();
        assert!(matches!(start, ClientMessage::Start { private: true, .. }));
        let key: ClientMessage = serde_json::from_str(
            r#"{"type":"key","kind":"down","key":"a","code":"KeyA","keyCode":65,"text":"a"}"#,
        )
        .unwrap();
        assert!(matches!(key, ClientMessage::Key { key_code: 65, .. }));
        let tab: ClientMessage =
            serde_json::from_str(r#"{"type":"switchTab","id":"ABC123"}"#).unwrap();
        assert!(matches!(tab, ClientMessage::SwitchTab { .. }));
        assert!(serde_json::from_str::<ClientMessage>(r#"{"type":"stopLoading"}"#).is_ok());
        assert!(serde_json::from_str::<ClientMessage>(r#"{"type":"eval","code":"1"}"#).is_err());
        assert!(tab_id("8F3A") && !tab_id("../x") && !tab_id(""));
    }
}
