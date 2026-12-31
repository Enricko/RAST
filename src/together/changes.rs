//! What one page changed on the account's desktop.
//!
//! Pages save what *they* changed, not the whole desktop: a window opened,
//! moved, closed, a folder entered, a text typed. The server puts the
//! changes of all pages into the session one after the other, property by
//! property, and the last one counts for each. So a window one person opens
//! stays when another person moves theirs in the same moment.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::api::desktop::{
    DesktopSession, FieldText, Rect, SavedDialog, SavedWindow, ScrollPosition, Size, SnapSlot,
    WindowState, WindowView, MAX_VIEW_BYTES, MAX_VIEW_FIELDS, MAX_VIEW_SCROLLS, MAX_WINDOWS,
};

/// The changes of one page since it last had the server's session.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SessionChanges {
    /// Windows opened, or changed: only what is new about them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<WindowChange>,
    /// Keys of the windows closed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub closed: Vec<String>,
    /// The page's windows from the bottom of the stack to the top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Vec<String>>,
    /// The focused window's key (`null`: none).
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub focused: Option<Option<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<Size>,
    /// The desktop's own dialogs, all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialogs: Option<Vec<SavedDialog>>,
}

/// What is new about one window.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WindowChange {
    pub key: String,
    /// Given for a window this page opened: without it, a change of a window
    /// another page closed meanwhile does not bring it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub place: Option<Placement>,
    /// Where the app is (`null`: nothing to keep).
    #[serde(
        default,
        deserialize_with = "given",
        skip_serializing_if = "Option::is_none"
    )]
    pub params: Option<Option<Value>>,
    /// Areas scrolled (one at 0, 0 is no longer kept).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scroll: Vec<ScrollPosition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<FieldChange>,
    /// The window's dialogs, all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialogs: Option<Vec<SavedDialog>>,
}

/// Where a window is: changed as a whole.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Placement {
    #[serde(default)]
    pub rect: Option<Rect>,
    pub state: WindowState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap: Option<SnapSlot>,
    #[serde(default)]
    pub minimized: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hangs: bool,
}

/// Text typed into a field (`null`: no longer kept).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FieldChange {
    pub field: String,
    pub value: Option<String>,
}

/// Tells "`null`" from "not said".
fn given<'de, T, D>(from: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(from).map(Some)
}

impl SessionChanges {
    pub fn is_empty(&self) -> bool {
        self.windows.is_empty()
            && self.closed.is_empty()
            && self.order.is_none()
            && self.focused.is_none()
            && self.stage.is_none()
            && self.dialogs.is_none()
    }

    /// The session with these changes; an error when one of them is not
    /// valid, and then nothing changes.
    pub fn merged(&self, session: Option<&DesktopSession>) -> Result<DesktopSession, String> {
        let mut next = session.cloned().unwrap_or_else(DesktopSession::empty);
        if !self.closed.is_empty() {
            let closed: HashSet<&str> = self.closed.iter().map(String::as_str).collect();
            next.windows
                .retain(|window| !closed.contains(window.key.as_str()));
        }
        for change in &self.windows {
            let at = next.windows.iter().position(|w| w.key == change.key);
            match (at, &change.app_id) {
                (Some(at), _) => change.apply(&mut next.windows[at]),
                (None, Some(app_id)) => {
                    let mut window = SavedWindow::new(&change.key, app_id);
                    change.apply(&mut window);
                    next.windows.push(window);
                }
                // Closed on another page meanwhile.
                (None, None) => {}
            }
        }
        if let Some(order) = &self.order {
            let rank: HashMap<&str, usize> = order
                .iter()
                .enumerate()
                .map(|(at, key)| (key.as_str(), at))
                .collect();
            // Windows this page has not heard of yet stay on top.
            next.windows
                .sort_by_key(|window| rank.get(window.key.as_str()).copied().unwrap_or(usize::MAX));
        }
        // The windows at the bottom give way.
        if next.windows.len() > MAX_WINDOWS {
            next.windows.drain(..next.windows.len() - MAX_WINDOWS);
        }
        if let Some(focused) = &self.focused {
            next.focused = focused.clone();
        }
        if let Some(focused) = &next.focused {
            if !next.windows.iter().any(|window| &window.key == focused) {
                next.focused = None;
            }
        }
        if let Some(stage) = self.stage {
            next.stage = Some(stage);
        }
        if let Some(dialogs) = &self.dialogs {
            next.dialogs = dialogs.clone();
        }
        next.validate()?;
        Ok(next)
    }
}

impl WindowChange {
    fn apply(&self, window: &mut SavedWindow) {
        if let Some(place) = &self.place {
            window.rect = place.rect;
            window.state = place.state;
            window.snap = place.snap.clone();
            window.minimized = place.minimized;
            window.hangs = place.hangs;
        }
        if let Some(params) = &self.params {
            window.params = params.clone();
        }
        if let Some(dialogs) = &self.dialogs {
            window.dialogs = dialogs.clone();
        }
        if self.scroll.is_empty() && self.fields.is_empty() {
            return;
        }
        let mut view = window.view.take().unwrap_or_default();
        for position in &self.scroll {
            view.scroll.retain(|kept| kept.path != position.path);
            if position.x != 0.0 || position.y != 0.0 {
                view.scroll.push(position.clone());
            }
        }
        for change in &self.fields {
            view.fields.retain(|kept| kept.field != change.field);
            if let Some(value) = &change.value {
                view.fields.push(FieldText {
                    field: change.field.clone(),
                    value: value.clone(),
                });
            }
        }
        bound(&mut view);
        let empty = view.scroll.is_empty() && view.fields.is_empty();
        window.view = (!empty).then_some(view);
    }
}

/// Areas and fields that are gone from the window stay listed until a page
/// says so: the ones changed longest ago (first in the lists) give way.
fn bound(view: &mut WindowView) {
    if view.scroll.len() > MAX_VIEW_SCROLLS {
        view.scroll.drain(..view.scroll.len() - MAX_VIEW_SCROLLS);
    }
    if view.fields.len() > MAX_VIEW_FIELDS {
        view.fields.drain(..view.fields.len() - MAX_VIEW_FIELDS);
    }
    let size = |view: &WindowView| serde_json::to_vec(view).map_or(usize::MAX, |json| json.len());
    while view.fields.len() > 1 && size(view) > MAX_VIEW_BYTES {
        view.fields.remove(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn changes(value: Value) -> SessionChanges {
        serde_json::from_value(value).expect("changes")
    }

    fn two_windows() -> DesktopSession {
        serde_json::from_value(json!({
            "version": 1,
            "windows": [
                {"key": "w-a", "appId": "files", "params": {"path": "/Documents"},
                 "rect": {"x": 40, "y": 30, "w": 900, "h": 600}, "state": "normal"},
                {"key": "w-b", "appId": "monitor", "rect": null, "state": "maximized"}
            ],
            "focused": "w-b"
        }))
        .unwrap()
    }

    fn keys(session: &DesktopSession) -> Vec<&str> {
        session.windows.iter().map(|w| w.key.as_str()).collect()
    }

    #[test]
    fn two_people_at_once_keep_what_each_did() {
        // One opens a window while the other moves theirs: neither knew.
        let opened = changes(json!({
            "windows": [{"key": "w-c", "appId": "logs", "params": {"q": "x"},
                         "place": {"rect": {"x": 1, "y": 2, "w": 300, "h": 200}, "state": "normal"}}],
            "order": ["w-a", "w-b", "w-c"],
            "focused": "w-c"
        }));
        let moved = changes(json!({
            "windows": [{"key": "w-a", "place": {"rect": {"x": 500, "y": 30, "w": 900, "h": 600}, "state": "normal"}}],
            "order": ["w-b", "w-a"],
            "focused": "w-a"
        }));
        let after = moved
            .merged(Some(&opened.merged(Some(&two_windows())).unwrap()))
            .unwrap();
        assert_eq!(keys(&after), ["w-b", "w-a", "w-c"], "the new window stays");
        assert_eq!(after.windows[1].rect.unwrap().x, 500.0);
        assert_eq!(
            after.windows[1].params.as_ref().unwrap()["path"],
            "/Documents",
            "what the move did not say stays"
        );
        assert_eq!(after.focused.as_deref(), Some("w-a"));
        // The other way round, nothing is lost either.
        let after = opened
            .merged(Some(&moved.merged(Some(&two_windows())).unwrap()))
            .unwrap();
        assert_eq!(after.windows.len(), 3);
        assert_eq!(after.windows[0].rect.unwrap().x, 500.0);
    }

    #[test]
    fn a_closed_window_stays_closed() {
        let closed = changes(json!({"closed": ["w-b"]}));
        let after = closed.merged(Some(&two_windows())).unwrap();
        assert_eq!(keys(&after), ["w-a"]);
        assert_eq!(after.focused, None, "the focused window is gone");
        // Another page still scrolls in it.
        let late = changes(json!({
            "windows": [{"key": "w-b", "scroll": [{"path": "div.app", "x": 0, "y": 80, "ratio": 0.2, "width": 700}]}],
            "focused": "w-b"
        }));
        let after = late.merged(Some(&after)).unwrap();
        assert_eq!(keys(&after), ["w-a"]);
        assert_eq!(after.focused, None);
        // Opened again on purpose, it is back.
        let again = changes(json!({
            "windows": [{"key": "w-b", "appId": "monitor", "place": {"state": "normal"}}]
        }));
        assert_eq!(keys(&again.merged(Some(&after)).unwrap()), ["w-a", "w-b"]);
    }

    #[test]
    fn properties_change_one_by_one() {
        let area =
            |path: &str, y: f64| json!({"path": path, "x": 0, "y": y, "ratio": 0.5, "width": 800});
        let first = changes(json!({"windows": [{"key": "w-a",
            "scroll": [area("div.b", 10.0), area("div.a", 20.0)],
            "fields": [{"field": "input|Search|0", "value": "draft"}]}]}));
        let second = changes(json!({"windows": [{"key": "w-a",
            "params": null,
            "scroll": [area("div.b", 0.0)],
            "fields": [{"field": "input|Name|0", "value": "Rico"}],
            "dialogs": [{"name": "new-folder"}]}]}));
        let one = first.merged(Some(&two_windows())).unwrap();
        assert_eq!(one.windows[0].view.as_ref().unwrap().scroll.len(), 2);
        let two = second.merged(Some(&one)).unwrap();
        let window = &two.windows[0];
        let view = window.view.as_ref().unwrap();
        assert!(window.params.is_none());
        assert_eq!(view.scroll.len(), 1, "back at the top: no longer kept");
        assert_eq!(view.fields.len(), 2);
        assert_eq!(window.dialogs.len(), 1);
        let cleared = changes(json!({"windows": [{"key": "w-a", "dialogs": [],
            "scroll": [area("div.a", 0.0)],
            "fields": [{"field": "input|Name|0", "value": null}, {"field": "input|Search|0", "value": null}]}]}));
        let three = cleared.merged(Some(&two)).unwrap();
        assert!(three.windows[0].view.is_none());
        assert!(three.windows[0].dialogs.is_empty());
    }

    #[test]
    fn the_first_changes_make_the_session() {
        let first = changes(json!({
            "windows": [{"key": "w-a", "appId": "files", "place": {"state": "normal"}}],
            "stage": {"w": 1600, "h": 900},
            "dialogs": [{"name": "sign-out"}]
        }));
        let session = first.merged(None).unwrap();
        assert_eq!(session.version, 1);
        assert_eq!(keys(&session), ["w-a"]);
        assert_eq!(session.stage.unwrap().w, 1600.0);
        assert_eq!(session.dialogs.len(), 1);
        assert!(SessionChanges::default().is_empty() && !first.is_empty());
    }

    #[test]
    fn what_is_not_valid_changes_nothing() {
        let session = two_windows();
        for bad in [
            json!({"windows": [{"key": "w a", "appId": "files", "place": {"state": "normal"}}]}),
            json!({"windows": [{"key": "w-a", "place": {"rect": {"x": 0, "y": 0, "w": 0, "h": 5}, "state": "normal"}}]}),
            json!({"windows": [{"key": "w-a", "place": {"state": "snapped"}}]}),
            json!({"windows": [{"key": "w-a", "params": {"x": "y".repeat(5000)}}]}),
            json!({"dialogs": [{"name": "not a name"}]}),
        ] {
            assert!(
                changes(bad.clone()).merged(Some(&session)).is_err(),
                "{bad}"
            );
        }
        assert!(serde_json::from_value::<SessionChanges>(json!({"extra": 1})).is_err());
    }

    #[test]
    fn lists_that_only_grow_have_an_end() {
        let mut session = two_windows();
        for i in 0..MAX_VIEW_SCROLLS + 9 {
            let next = changes(json!({"windows": [{"key": "w-a",
                "scroll": [{"path": format!("p{i}"), "x": 0, "y": 5, "ratio": 0.1, "width": 10}],
                "fields": [{"field": format!("f{i}"), "value": "x".repeat(8000)}]}]}));
            session = next.merged(Some(&session)).unwrap();
        }
        let view = session.windows[0].view.as_ref().unwrap();
        assert_eq!(view.scroll.len(), MAX_VIEW_SCROLLS);
        let last = format!("f{}", MAX_VIEW_SCROLLS + 8);
        assert!(
            view.fields.iter().any(|f| f.field == last),
            "the newest stays"
        );
        assert!(view.fields.len() <= 24, "{} fields", view.fields.len());
        // More windows than a desktop holds: the ones at the bottom go.
        for i in 0..MAX_WINDOWS {
            let next = changes(json!({"windows": [
                {"key": format!("n{i}"), "appId": "files", "place": {"state": "normal"}}]}));
            session = next.merged(Some(&session)).unwrap();
        }
        assert_eq!(session.windows.len(), MAX_WINDOWS);
        assert_eq!(session.windows[0].key, "n0");
    }

    /// The vectors the page's side follows too
    /// (`frontend/tests/together-changes.test.ts`).
    #[test]
    fn both_sides_merge_the_same() {
        #[derive(Deserialize)]
        struct Vector {
            name: String,
            session: DesktopSession,
            changes: SessionChanges,
            merged: DesktopSession,
        }
        let vectors: Vec<Vector> =
            serde_json::from_str(include_str!("../../tests/fixtures/together-changes.json"))
                .unwrap();
        for v in vectors {
            let merged = v.changes.merged(Some(&v.session)).unwrap();
            assert_eq!(
                serde_json::to_value(&merged).unwrap(),
                serde_json::to_value(&v.merged).unwrap(),
                "{}",
                v.name
            );
        }
    }

    #[test]
    fn changes_travel_as_they_came() {
        let raw = json!({
            "windows": [{"key": "w-a", "params": null, "fields": [{"field": "f", "value": null}]}],
            "focused": null
        });
        assert_eq!(serde_json::to_value(changes(raw.clone())).unwrap(), raw);
    }
}
