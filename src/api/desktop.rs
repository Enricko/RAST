//! Desktop session API: the windows an account has open on its desktop.
//!
//! The browser saves the session as windows open, move and close, and loads
//! it when the desktop starts, so a reload, another tab or another device
//! shows the same windows: which apps, where, how big, minimized, maximized
//! or snapped, their stacking order and where each app was (`params`, which
//! the app reads when it opens). Each account only ever reads and writes its
//! own session.
//!
//! A window may also keep what is inside it (`view`): where its scrollable
//! areas are scrolled to and what was typed into its text fields and not
//! saved yet (never password fields; the browser leaves them out), and the
//! dialogs open in it (`dialogs`: the app's name for each, what it is about,
//! and its own `view`), which the app opens again. Dialogs of the desktop
//! itself (outside any window, such as "Sign out?") are kept the same way in
//! the session's own `dialogs`.
//!
//! A page saves what it changed (`POST /api/desktop/session/changes`), and
//! the server puts it into the session property by property
//! ([`crate::together::changes`]), so two devices that work at the same time
//! never undo each other. Every save is published to the account's open pages
//! as a `desktop.session` event (`{session, updatedAt, origin}`), so the other
//! tabs and devices show the change live. `updatedAt` only ever grows for an
//! account: pages apply a session only when it is newer than the one they
//! have, and ignore their own saves by `origin` (the `X-RAST-Desktop` header
//! the page sent, a random id per page). Pages open at the same time are also
//! connected with each other ([`crate::together`]): then changes go that way,
//! and arrive while they are made.

use axum::{
    extract::State,
    http::HeaderMap,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{
    auth::AuthUser,
    error::{AppError, AppResult},
    state::AppState,
    together::{changes::SessionChanges, closed},
};

/// More windows than the desktop opens at once (it restores at most 8).
pub(crate) const MAX_WINDOWS: usize = 16;
/// What one app may keep about where it was (a folder path, a tab).
const MAX_PARAMS_BYTES: usize = 4 * 1024;
/// Far outside any screen: a window there is a bug, not a position.
const MAX_COORDINATE: f64 = 100_000.0;
/// Scroll positions and typed text of one window.
pub(crate) const MAX_VIEW_BYTES: usize = 192 * 1024;
pub(crate) const MAX_VIEW_SCROLLS: usize = 32;
pub(crate) const MAX_VIEW_FIELDS: usize = 64;
const MAX_FIELD_BYTES: usize = 64 * 1024;
/// A scroll area or a field is named by where it is in the window.
const MAX_VIEW_NAME: usize = 512;
/// Pixels scrolled: far more than any page.
const MAX_SCROLL: f64 = 10_000_000.0;
/// Dialogs open in one window (one may open another on top).
const MAX_DIALOGS: usize = 4;
/// Header naming the page that saved (echoed as the event's `origin`).
pub const ORIGIN_HEADER: &str = "x-rast-desktop";
/// Realtime event published to the account's pages after every save.
pub const SESSION_EVENT: &str = "desktop.session";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/desktop/session", get(get_session).put(put_session))
        .route("/api/desktop/session/changes", post(change_session))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DesktopSession {
    pub version: u32,
    pub windows: Vec<SavedWindow>,
    /// Key of the focused window.
    #[serde(default)]
    pub focused: Option<String>,
    /// Size of the desktop the session was saved on.
    #[serde(default)]
    pub stage: Option<Size>,
    /// Dialogs of the desktop itself (not in a window).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dialogs: Vec<SavedDialog>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedWindow {
    /// Stable id of the window within the session.
    pub key: String,
    pub app_id: String,
    #[serde(default)]
    pub params: Option<Value>,
    /// Position and size when neither maximized nor snapped (`None`: the
    /// default place, e.g. a window first opened on a phone).
    #[serde(default)]
    pub rect: Option<Rect>,
    pub state: WindowState,
    /// Where a snapped window sits (`state` is `snapped`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap: Option<SnapSlot>,
    #[serde(default)]
    pub minimized: bool,
    /// Somebody put it partly off the desktop: it stays there on every
    /// screen. (Any other window is moved to where all of it shows.)
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hangs: bool,
    /// Scroll positions and typed text inside the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<WindowView>,
    /// Dialogs open in the window.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dialogs: Vec<SavedDialog>,
}

/// A dialog the app opens again: its name, what it is about, what was typed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SavedDialog {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<WindowView>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WindowView {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scroll: Vec<ScrollPosition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldText>,
}

/// A scrolled area: pixels (on a window as wide as `width`) and the share
/// of the way down (`ratio`, for windows of another width).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScrollPosition {
    pub path: String,
    pub x: f64,
    pub y: f64,
    pub ratio: f64,
    pub width: f64,
}

/// Text typed into a field of the window.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FieldText {
    pub field: String,
    pub value: String,
}

impl WindowView {
    fn validate(&self, app_id: &str) -> Result<(), String> {
        if self.scroll.len() > MAX_VIEW_SCROLLS || self.fields.len() > MAX_VIEW_FIELDS {
            return Err(format!(
                "{app_id} keeps too many scroll positions or fields"
            ));
        }
        for position in &self.scroll {
            let pixels = |v: f64| v.is_finite() && (0.0..=MAX_SCROLL).contains(&v);
            if position.path.len() > MAX_VIEW_NAME
                || !pixels(position.x)
                || !pixels(position.y)
                || !pixels(position.width)
                || !(position.ratio.is_finite() && (0.0..=1.0).contains(&position.ratio))
            {
                return Err(format!("a scroll position of {app_id} is not valid"));
            }
        }
        for field in &self.fields {
            if field.field.is_empty() || field.field.len() > MAX_VIEW_NAME {
                return Err(format!("a field name of {app_id} is not valid"));
            }
            if field.value.len() > MAX_FIELD_BYTES {
                return Err(format!(
                    "text typed in {app_id} is longer than {MAX_FIELD_BYTES} bytes"
                ));
            }
        }
        let size = serde_json::to_vec(self)
            .map(|b| b.len())
            .unwrap_or(usize::MAX);
        if size > MAX_VIEW_BYTES {
            return Err(format!(
                "what {app_id} keeps is larger than {MAX_VIEW_BYTES} bytes"
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Size {
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WindowState {
    Normal,
    Maximized,
    Left,
    Right,
    /// In a snap layout slot (`SavedWindow::snap`).
    Snapped,
}

/// A snap layout slot as shares of the desktop (0 to 1 from the top left),
/// and the snap group the window shares the screen with.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SnapSlot {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

impl SnapSlot {
    fn is_valid(&self) -> bool {
        let share = |v: f64| v.is_finite() && (0.0..=1.0).contains(&v);
        share(self.x)
            && share(self.y)
            && share(self.w)
            && share(self.h)
            && self.w > 0.0
            && self.h > 0.0
            && self.x + self.w <= 1.0 + SNAP_SLACK
            && self.y + self.h <= 1.0 + SNAP_SLACK
            && self.group.as_deref().is_none_or(|g| plain_id(g, 64))
    }
}

/// Rounding room for slots that end at the screen's edge (thirds).
const SNAP_SLACK: f64 = 0.001;

fn plain_id(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn coordinate(value: f64) -> bool {
    value.is_finite() && value.abs() <= MAX_COORDINATE
}

fn positive(value: f64) -> bool {
    coordinate(value) && value > 0.0
}

/// Dialogs kept in a window (`owner` is its app) or on the desktop.
fn validate_dialogs(dialogs: &[SavedDialog], owner: &str) -> Result<(), String> {
    if dialogs.len() > MAX_DIALOGS {
        return Err(format!(
            "at most {MAX_DIALOGS} dialogs per window can be saved"
        ));
    }
    for dialog in dialogs {
        if !plain_id(&dialog.name, 64) {
            return Err("a dialog name must be 1-64 letters, digits, '-' or '_'".into());
        }
        if let Some(params) = &dialog.params {
            let size = serde_json::to_vec(params)
                .map(|b| b.len())
                .unwrap_or(usize::MAX);
            if size > MAX_PARAMS_BYTES {
                return Err(format!(
                    "what the {} dialog is about is larger than {MAX_PARAMS_BYTES} bytes",
                    dialog.name
                ));
            }
        }
        if let Some(view) = &dialog.view {
            view.validate(owner)?;
        }
    }
    Ok(())
}

impl SavedWindow {
    /// A window of `app_id` in its default place.
    pub fn new(key: &str, app_id: &str) -> Self {
        Self {
            key: key.into(),
            app_id: app_id.into(),
            params: None,
            rect: None,
            state: WindowState::Normal,
            snap: None,
            minimized: false,
            hangs: false,
            view: None,
            dialogs: Vec::new(),
        }
    }
}

impl DesktopSession {
    /// A desktop without windows.
    pub fn empty() -> Self {
        Self {
            version: 1,
            windows: Vec::new(),
            focused: None,
            stage: None,
            dialogs: Vec::new(),
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        validate_dialogs(&self.dialogs, "desktop")?;
        if self.version != 1 {
            return Err(format!(
                "unsupported desktop session version {}",
                self.version
            ));
        }
        if self.windows.len() > MAX_WINDOWS {
            return Err(format!("at most {MAX_WINDOWS} windows can be saved"));
        }
        let mut keys = std::collections::HashSet::new();
        for window in &self.windows {
            if !plain_id(&window.key, 64) {
                return Err("a window key must be 1-64 letters, digits, '-' or '_'".into());
            }
            if !keys.insert(window.key.as_str()) {
                return Err(format!("window key {:?} appears twice", window.key));
            }
            if !plain_id(&window.app_id, 64) {
                return Err("an app id must be 1-64 letters, digits, '-' or '_'".into());
            }
            if let Some(params) = &window.params {
                let size = serde_json::to_vec(params)
                    .map(|b| b.len())
                    .unwrap_or(usize::MAX);
                if size > MAX_PARAMS_BYTES {
                    return Err(format!(
                        "the saved state of {} is larger than {MAX_PARAMS_BYTES} bytes",
                        window.app_id
                    ));
                }
            }
            if let Some(view) = &window.view {
                view.validate(&window.app_id)?;
            }
            validate_dialogs(&window.dialogs, &window.app_id)?;
            if let Some(r) = window.rect {
                if !(coordinate(r.x) && coordinate(r.y) && positive(r.w) && positive(r.h)) {
                    return Err(format!(
                        "the position of {} is not on a screen",
                        window.app_id
                    ));
                }
            }
            match (&window.snap, window.state) {
                (Some(slot), WindowState::Snapped) if slot.is_valid() => {}
                (None, state) if state != WindowState::Snapped => {}
                _ => {
                    return Err(format!("the snap place of {} is not valid", window.app_id));
                }
            }
        }
        if let Some(focused) = &self.focused {
            if !keys.contains(focused.as_str()) {
                return Err("the focused window is not in the session".into());
            }
        }
        if let Some(stage) = self.stage {
            if !(positive(stage.w) && positive(stage.h)) {
                return Err("the desktop size is not valid".into());
            }
        }
        Ok(())
    }
}

/// GET /api/desktop/session — `{session, updatedAt}`; `session` is null
/// until the account's desktop saved one.
pub async fn get_session(State(state): State<AppState>, user: AuthUser) -> AppResult<Json<Value>> {
    let (mut session, updated_at) = state.together.session(&state.db, user.id).await?;
    if let Some(visitor) = &user.visit {
        session = closed::session_for(session.as_ref(), visitor);
    }
    Ok(Json(json!({"session": session, "updatedAt": updated_at})))
}

/// The page that saves (`X-RAST-Desktop`), when it says a valid id.
pub(crate) fn origin(headers: &HeaderMap) -> Option<String> {
    headers
        .get(ORIGIN_HEADER)
        .and_then(|v| v.to_str().ok())
        .filter(|v| plain_id(v, 64))
        .map(str::to_string)
}

/// PUT /api/desktop/session — replace the account's session.
pub async fn put_session(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(session): Json<DesktopSession>,
) -> AppResult<Json<Value>> {
    session.validate().map_err(AppError::bad_request)?;
    let updated_at = state
        .together
        .replace(&state, user.id, origin(&headers).as_deref(), |_| {
            Some(session)
        })
        .await?;
    Ok(Json(json!({"updatedAt": updated_at})))
}

/// What a page changed since it last had the server's session.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChangeBody {
    /// The version (`updatedAt`) of the session the page had, if any.
    #[serde(default)]
    pub base: Option<i64>,
    pub changes: SessionChanges,
}

/// POST /api/desktop/session/changes — put a page's changes into the
/// session: `{updatedAt}`, with the whole `session` when other pages changed
/// it since `base`.
pub async fn change_session(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    Json(body): Json<ChangeBody>,
) -> AppResult<Json<Value>> {
    let visitor = user.visit.clone();
    // (A visitor's page speaks for itself, never for one of the account's.)
    let origin = origin(&headers).filter(|page| {
        visitor.is_none() || state.together.is_page_of(user.id, page, &user.session_id)
    });
    let changed = state
        .together
        .change(
            &state,
            user.id,
            origin.as_deref(),
            visitor.as_deref(),
            &body.changes,
        )
        .await?;
    let mut answer = json!({"updatedAt": changed.version});
    if body.base != changed.before {
        answer["session"] = match &visitor {
            Some(scope) => json!(closed::session_for(Some(&changed.session), scope)),
            None => json!(changed.session),
        };
    }
    Ok(Json(answer))
}

/// The built-in window that shows an app's window on the server live (an
/// app package's stream, `frontend/src/apps/live`).
pub const LIVE_APP: &str = "live";
/// Live windows a package may keep on one desktop at a time.
pub const MAX_LIVE_WINDOWS: usize = 4;

/// What a package asks to show: a live window of `app` from `source`.
#[derive(Debug, Clone)]
pub struct LiveWindow {
    /// The package's own name for it (one window per key).
    pub key: String,
    /// The app shown (its icon and name on the window).
    pub app: String,
    /// The package's stream (`text/event-stream`) under its API prefix.
    pub source: String,
}

impl LiveWindow {
    fn session_key(&self) -> String {
        format!("live-{}", self.key)
    }

    fn saved(&self) -> SavedWindow {
        SavedWindow {
            params: Some(json!({"source": self.source, "app": self.app, "key": self.key})),
            ..SavedWindow::new(&self.session_key(), LIVE_APP)
        }
    }
}

/// `session` with the live window `live` on top (when it has none of that
/// key yet): the oldest live windows give way past [`MAX_LIVE_WINDOWS`], and
/// the oldest of all past [`MAX_WINDOWS`]. None when it is there already.
pub fn with_live_window(
    session: Option<DesktopSession>,
    live: &LiveWindow,
) -> Option<DesktopSession> {
    let mut session = session.unwrap_or_else(DesktopSession::empty);
    let key = live.session_key();
    if session.windows.iter().any(|window| window.key == key) {
        return None;
    }
    let live_count = |s: &DesktopSession| s.windows.iter().filter(|w| w.app_id == LIVE_APP).count();
    while live_count(&session) >= MAX_LIVE_WINDOWS {
        let Some(at) = session.windows.iter().position(|w| w.app_id == LIVE_APP) else {
            break;
        };
        session.windows.remove(at);
    }
    while session.windows.len() >= MAX_WINDOWS {
        session.windows.remove(0);
    }
    session.windows.push(live.saved());
    if let Some(focused) = &session.focused {
        if !session.windows.iter().any(|w| &w.key == focused) {
            session.focused = None;
        }
    }
    Some(session)
}

/// Put the live window on the account's desktop: saved in its session (a
/// desktop that starts later shows it) and published to its open pages
/// (they show it now). False when it is there already.
pub async fn add_live_window(state: &AppState, user_id: i64, live: &LiveWindow) -> AppResult<bool> {
    let added = state
        .together
        .replace(state, user_id, Some("rast-host"), |session| {
            with_live_window(session.cloned(), live)
        })
        .await?;
    Ok(added.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_window_joins_the_session_once_and_on_top() {
        let live = |key: &str| LiveWindow {
            key: key.into(),
            app: "wordcraft".into(),
            source: format!("/api/ai/live/{key}"),
        };
        let first = with_live_window(None, &live("c1-wordcraft")).expect("a new session");
        assert!(first.validate().is_ok());
        assert_eq!(first.windows.len(), 1);
        assert_eq!(first.windows[0].key, "live-c1-wordcraft");
        assert_eq!(first.windows[0].app_id, LIVE_APP);
        assert_eq!(
            first.windows[0].params.as_ref().unwrap()["source"],
            "/api/ai/live/c1-wordcraft"
        );
        assert!(
            with_live_window(Some(first.clone()), &live("c1-wordcraft")).is_none(),
            "there already"
        );

        let mut desktop = session(vec![window("a"), window("b")]);
        desktop.focused = Some("a".into());
        let added = with_live_window(Some(desktop), &live("c2-pdfcraft")).unwrap();
        assert_eq!(
            added
                .windows
                .iter()
                .map(|w| w.key.as_str())
                .collect::<Vec<_>>(),
            ["a", "b", "live-c2-pdfcraft"]
        );
        assert_eq!(added.focused.as_deref(), Some("a"));

        // The oldest live windows give way; the others stay.
        let mut many = added;
        for i in 0..MAX_LIVE_WINDOWS + 2 {
            many = with_live_window(Some(many), &live(&format!("k{i}"))).unwrap();
        }
        let lives: Vec<&str> = many
            .windows
            .iter()
            .filter(|w| w.app_id == LIVE_APP)
            .map(|w| w.key.as_str())
            .collect();
        assert_eq!(lives.len(), MAX_LIVE_WINDOWS);
        assert_eq!(
            lives.last(),
            Some(&format!("live-k{}", MAX_LIVE_WINDOWS + 1).as_str())
        );
        assert!(many.windows.iter().any(|w| w.key == "a") && many.validate().is_ok());

        // A full desktop: the oldest window gives way.
        let full = session((0..MAX_WINDOWS).map(|i| window(&format!("w{i}"))).collect());
        let mut full_focused = full.clone();
        full_focused.focused = Some("w0".into());
        let added = with_live_window(Some(full_focused), &live("z")).unwrap();
        assert_eq!(added.windows.len(), MAX_WINDOWS);
        assert_eq!(added.windows[0].key, "w1");
        assert_eq!(added.focused, None, "the focused window gave way");
        assert!(added.validate().is_ok());
    }

    fn window(key: &str) -> SavedWindow {
        SavedWindow {
            key: key.into(),
            app_id: "files".into(),
            params: Some(json!({"path": "/Documents"})),
            rect: Some(Rect {
                x: 10.0,
                y: 20.0,
                w: 800.0,
                h: 500.0,
            }),
            state: WindowState::Normal,
            snap: None,
            minimized: false,
            hangs: false,
            view: None,
            dialogs: Vec::new(),
        }
    }

    fn session(windows: Vec<SavedWindow>) -> DesktopSession {
        DesktopSession {
            version: 1,
            windows,
            focused: None,
            stage: Some(Size {
                w: 1920.0,
                h: 1022.0,
            }),
            dialogs: Vec::new(),
        }
    }

    #[test]
    fn snapped_windows_keep_their_slot_and_group() {
        let snapped = |slot: SnapSlot| {
            let mut w = window("a");
            w.state = WindowState::Snapped;
            w.snap = Some(slot);
            w
        };
        let third = SnapSlot {
            x: 2.0 / 3.0,
            y: 0.0,
            w: 1.0 / 3.0,
            h: 1.0,
            group: Some("g-1a2b".into()),
        };
        let ok = session(vec![snapped(third.clone())]);
        assert!(ok.validate().is_ok());
        let text = serde_json::to_string(&ok).unwrap();
        assert!(text.contains(r#""state":"snapped""#), "{text}");
        let back: DesktopSession = serde_json::from_str(&text).unwrap();
        assert_eq!(back.windows[0].snap.as_ref(), Some(&third));

        // A slot past the screen, a bad group or a state without its slot.
        let mut wide = third.clone();
        wide.w = 0.5;
        assert!(session(vec![snapped(wide)]).validate().is_err());
        let mut odd = third.clone();
        odd.group = Some("../x".into());
        assert!(session(vec![snapped(odd)]).validate().is_err());
        let mut lone = window("a");
        lone.state = WindowState::Snapped;
        assert!(session(vec![lone]).validate().is_err());
        let mut stray = window("a");
        stray.snap = Some(third);
        assert!(session(vec![stray]).validate().is_err());
        // Older sessions (no slot) read as before.
        let old: SavedWindow = serde_json::from_value(json!({
            "key": "w-a", "appId": "files", "rect": null, "state": "left", "minimized": false
        }))
        .unwrap();
        assert!(old.snap.is_none());
        assert!(session(vec![old]).validate().is_ok());
    }

    #[test]
    fn sessions_are_validated() {
        assert!(session(vec![window("a"), window("b")]).validate().is_ok());
        let mut s = session(vec![window("a"), window("a")]);
        assert!(s.validate().unwrap_err().contains("twice"));
        s = session(vec![window("a")]);
        s.focused = Some("b".into());
        assert!(s.validate().is_err());
        s.focused = Some("a".into());
        assert!(s.validate().is_ok());
        s.version = 2;
        assert!(s.validate().is_err());
        let mut w = window("a");
        w.app_id = "../x".into();
        assert!(session(vec![w]).validate().is_err());
        let mut w = window("a");
        w.rect = Some(Rect {
            x: f64::NAN,
            y: 0.0,
            w: 10.0,
            h: 10.0,
        });
        assert!(session(vec![w]).validate().is_err());
        let mut w = window("a");
        w.rect.as_mut().unwrap().w = 0.0;
        assert!(session(vec![w]).validate().is_err());
        let mut w = window("a");
        w.params = Some(json!({"path": "x".repeat(MAX_PARAMS_BYTES)}));
        assert!(session(vec![w]).validate().unwrap_err().contains("larger"));
        let many: Vec<SavedWindow> = (0..=MAX_WINDOWS)
            .map(|i| window(&format!("w{i}")))
            .collect();
        assert!(session(many).validate().is_err());
        // What is inside a window: scroll positions and typed text.
        let mut w = window("a");
        w.view = Some(WindowView {
            scroll: vec![ScrollPosition {
                path: "div.app>div.fs-list".into(),
                x: 0.0,
                y: 1200.0,
                ratio: 0.4,
                width: 900.0,
            }],
            fields: vec![FieldText {
                field: "input|Search|0".into(),
                value: "draft".into(),
            }],
        });
        assert!(session(vec![w.clone()]).validate().is_ok());
        let mut bad = w.clone();
        bad.view.as_mut().unwrap().scroll[0].ratio = 1.5;
        assert!(session(vec![bad]).validate().is_err());
        let mut bad = w.clone();
        bad.view.as_mut().unwrap().scroll[0].y = -1.0;
        assert!(session(vec![bad]).validate().is_err());
        let mut bad = w.clone();
        bad.view.as_mut().unwrap().fields[0].value = "x".repeat(MAX_FIELD_BYTES + 1);
        assert!(session(vec![bad])
            .validate()
            .unwrap_err()
            .contains("longer"));
        let mut bad = w.clone();
        bad.view.as_mut().unwrap().fields = (0..=MAX_VIEW_FIELDS)
            .map(|i| FieldText {
                field: format!("f{i}"),
                value: String::new(),
            })
            .collect();
        assert!(session(vec![bad]).validate().is_err());
        let mut bad = w;
        bad.view.as_mut().unwrap().fields = (0..4)
            .map(|i| FieldText {
                field: format!("f{i}"),
                value: "x".repeat(MAX_FIELD_BYTES - 16),
            })
            .collect();
        assert!(session(vec![bad])
            .validate()
            .unwrap_err()
            .contains("larger"));
        assert!(serde_json::from_value::<DesktopSession>(json!({
            "version": 1,
            "windows": [{"key": "a", "appId": "files", "state": "normal",
                         "view": {"fields": [{"field": "f", "value": "v", "secret": 1}]}}]
        }))
        .is_err());
        // Dialogs open in a window, with what was typed in them.
        let mut w = window("a");
        w.dialogs = vec![SavedDialog {
            name: "new-folder".into(),
            params: Some(json!({"folder": "/Projects"})),
            view: Some(WindowView {
                scroll: Vec::new(),
                fields: vec![FieldText {
                    field: "input|Folder name|0".into(),
                    value: "Reports".into(),
                }],
            }),
        }];
        assert!(session(vec![w.clone()]).validate().is_ok());
        let mut bad = w.clone();
        bad.dialogs[0].name = "new folder".into();
        assert!(session(vec![bad]).validate().is_err());
        let mut bad = w.clone();
        bad.dialogs[0].params = Some(json!({"x": "y".repeat(MAX_PARAMS_BYTES)}));
        assert!(session(vec![bad]).validate().is_err());
        let mut bad = w.clone();
        bad.dialogs = vec![bad.dialogs[0].clone(); MAX_DIALOGS + 1];
        assert!(session(vec![bad]).validate().is_err());
        let mut bad = w;
        bad.dialogs[0].view.as_mut().unwrap().fields[0].value = "x".repeat(MAX_FIELD_BYTES + 1);
        assert!(session(vec![bad]).validate().is_err());
        // Dialogs of the desktop itself ("Sign out?").
        let mut desktop = session(vec![window("a")]);
        desktop.dialogs = vec![SavedDialog {
            name: "sign-out".into(),
            params: None,
            view: None,
        }];
        assert!(desktop.validate().is_ok());
        desktop.dialogs[0].name = "sign out".into();
        assert!(desktop.validate().is_err());
        let mut desktop = session(Vec::new());
        desktop.dialogs = vec![
            SavedDialog {
                name: "sign-out".into(),
                params: None,
                view: None,
            };
            MAX_DIALOGS + 1
        ];
        assert!(desktop.validate().is_err());
        // Unknown fields are refused rather than stored.
        assert!(serde_json::from_value::<DesktopSession>(json!({
            "version": 1, "windows": [], "extra": true
        }))
        .is_err());
        assert!(serde_json::from_value::<DesktopSession>(json!({
            "version": 1,
            "windows": [{"key": "a", "appId": "files", "state": "fullscreen"}]
        }))
        .is_err());
    }
}
