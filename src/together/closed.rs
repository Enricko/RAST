//! What a visitor of the desktop ([`crate::auth::visit`]) has no part in:
//! windows of the apps that are closed to them, and the desktop's own dialogs.
//!
//! The account's pages do again what another one did (a window opens, a text
//! is typed, a click opens its dialog), with the account's own rights. So
//! what concerns such a window is neither taken from a visitor nor told to
//! them; the versions go on as for everybody.

use std::collections::HashSet;

use serde_json::Value;

use super::changes::SessionChanges;
use crate::{
    api::desktop::DesktopSession,
    auth::visit::{opens, Scope},
};

/// The keys of the windows that are closed to a visitor.
pub fn keys(session: Option<&DesktopSession>, scope: &Scope) -> HashSet<String> {
    session.map_or_else(HashSet::new, |session| {
        session
            .windows
            .iter()
            .filter(|window| !opens(scope, &window.app_id))
            .map(|window| window.key.clone())
            .collect()
    })
}

/// The session as a visitor gets it.
pub fn session_for(session: Option<&DesktopSession>, scope: &Scope) -> Option<DesktopSession> {
    let mut session = session?.clone();
    session
        .windows
        .retain(|window| opens(scope, &window.app_id));
    session.dialogs.clear();
    if let Some(focused) = &session.focused {
        if !session.windows.iter().any(|window| window.key == *focused) {
            session.focused = None;
        }
    }
    Some(session)
}

/// The same for a session on its way as JSON.
pub fn cut(session: &mut Value, scope: &Scope) {
    let read = serde_json::from_value::<DesktopSession>(session.take()).ok();
    *session = session_for(read.as_ref(), scope).map_or(Value::Null, |session| {
        serde_json::to_value(session).unwrap_or(Value::Null)
    });
}

/// What of these changes a visitor may make, or hears.
pub fn changes_for(
    changes: &SessionChanges,
    closed: &HashSet<String>,
    scope: &Scope,
) -> SessionChanges {
    let mut changes = changes.clone();
    // (A window opened in these very changes is in `closed` once it is there.)
    let opened: HashSet<String> = changes
        .windows
        .iter()
        .filter(|window| {
            window
                .app_id
                .as_deref()
                .is_some_and(|app| !opens(scope, app))
        })
        .map(|window| window.key.clone())
        .collect();
    let shut = |key: &String| closed.contains(key) || opened.contains(key);
    changes.windows.retain(|window| !shut(&window.key));
    changes.closed.retain(|key| !shut(key));
    if let Some(order) = &mut changes.order {
        order.retain(|key| !shut(key));
    }
    if matches!(&changes.focused, Some(Some(key)) if shut(key)) {
        changes.focused = None;
    }
    changes.dialogs = None;
    changes
}

/// The window a text or a field belongs to.
pub fn window_of(key: &str) -> &str {
    key.split_once('/').map_or(key, |(window, _)| window)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scope(full: bool) -> Scope {
        Scope {
            visit: "v".into(),
            name: "Budi".into(),
            full,
        }
    }

    fn session() -> DesktopSession {
        let window = |key: &str, app: &str| {
            json!({"key": key, "appId": app, "state": "normal", "minimized": false,
                   "view": {"fields": [{"field": "name", "value": "typed"}]}})
        };
        serde_json::from_value(json!({
            "version": 1, "focused": "cp", "dialogs": [{"name": "sign-out"}],
            "windows": [window("fs", "files"), window("cp", "controlpanel"), window("sh", "terminal")],
        }))
        .unwrap()
    }

    #[test]
    fn a_visitor_gets_the_windows_that_are_open_to_them() {
        let session = session();
        let seen = |full| {
            let seen = session_for(Some(&session), &scope(full)).unwrap();
            assert!(seen.focused.is_none() && seen.dialogs.is_empty());
            let mut json = serde_json::to_value(&session).unwrap();
            cut(&mut json, &scope(full));
            assert_eq!(json, serde_json::to_value(&seen).unwrap());
            seen.windows
                .into_iter()
                .map(|window| window.key)
                .collect::<Vec<_>>()
        };
        assert_eq!(seen(false), ["fs"]);
        assert_eq!(seen(true), ["fs", "sh"]);
        assert!(session_for(None, &scope(true)).is_none());
    }

    #[test]
    fn a_visitor_changes_nothing_of_the_others() {
        let closed = keys(Some(&session()), &scope(false));
        let asked: SessionChanges = serde_json::from_value(json!({
            "windows": [
                {"key": "fs", "params": {"path": "/a"}},
                {"key": "cp", "dialogs": [{"name": "by-click"}]},
                {"key": "new", "appId": "controlpanel", "params": {"tab": "users"}},
                {"key": "note", "appId": "notepad"},
            ],
            "closed": ["sh", "fs"], "order": ["cp", "fs", "new", "note"], "focused": "cp",
            "dialogs": [{"name": "sign-out"}],
        }))
        .unwrap();
        let taken = serde_json::to_value(changes_for(&asked, &closed, &scope(false))).unwrap();
        let windows = taken["windows"].as_array().unwrap();
        let named: Vec<_> = windows.iter().map(|window| &window["key"]).collect();
        assert_eq!(named, ["fs", "note"]);
        assert_eq!(
            (&taken["closed"], &taken["order"]),
            (&json!(["fs"]), &json!(["fs", "note"]))
        );
        assert!(taken.get("focused").is_none() && taken.get("dialogs").is_none());
        assert_eq!(window_of("cp/new-password"), "cp");
    }
}
