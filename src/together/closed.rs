//! What a visitor of the desktop ([`crate::auth::visit`]) has no part in:
//! windows of the apps that are closed to them, and the desktop's own dialogs.
//!
//! The account's pages do again what another one did (a window opens, a text
//! is typed, a click opens its dialog), with the account's own rights. So
//! what concerns such a window is neither taken from a visitor nor told to
//! them; the versions go on as for everybody.
//!
//! Somebody with all the account has (`Scope::same`) sees its desktop as it is.
//! Only the window of the app that let them in stays the account's: they see
//! and move it, and what is in it is not told to them, nor taken from them.

use std::collections::HashSet;

use serde_json::Value;

use super::changes::SessionChanges;
use crate::{
    api::desktop::{DesktopSession, SavedDialog, MAX_WINDOWS},
    auth::visit::{opens, Scope},
};

/// Whether this names a place in the server's own files, however it is
/// written: no visitor has those, and the account's page would open them.
fn names_server(text: &str) -> bool {
    let Some(at) = text.find('/') else {
        return false;
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in text[at..].split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts
        .first()
        .is_some_and(|first| first.eq_ignore_ascii_case("server"))
}

pub fn names_server_in(value: Option<&Value>) -> bool {
    match value {
        Some(Value::String(text)) => names_server(text),
        Some(Value::Array(all)) => all.iter().any(|one| names_server_in(Some(one))),
        Some(Value::Object(all)) => all
            .iter()
            .any(|(name, one)| names_server(name) || names_server_in(Some(one))),
        _ => false,
    }
}

fn shows_server(params: Option<&Value>, dialogs: &[SavedDialog]) -> bool {
    names_server_in(params)
        || dialogs
            .iter()
            .any(|dialog| names_server_in(dialog.params.as_ref()))
}

/// The keys of the windows that are closed to a visitor (with all the account
/// has: only what is in them).
pub fn keys(session: Option<&DesktopSession>, scope: &Scope) -> HashSet<String> {
    session.map_or_else(HashSet::new, |session| {
        session
            .windows
            .iter()
            .filter(|window| {
                !opens(scope, &window.app_id)
                    || (!scope.same && shows_server(window.params.as_ref(), &window.dialogs))
            })
            .map(|window| window.key.clone())
            .collect()
    })
}

/// The session as a visitor gets it.
pub fn session_for(session: Option<&DesktopSession>, scope: &Scope) -> Option<DesktopSession> {
    let mut session = session?.clone();
    let closed = keys(Some(&session), scope);
    if scope.same {
        for window in &mut session.windows {
            if closed.contains(&window.key) {
                window.params = None;
                window.view = None;
                window.dialogs.clear();
            }
        }
        return Some(session);
    }
    session
        .windows
        .retain(|window| !closed.contains(&window.key));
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
    if scope.same {
        // (A key may be there more than once: what one of them opens counts for all.)
        let theirs: HashSet<String> = changes
            .windows
            .iter()
            .filter(|window| {
                let app = window.app_id.as_deref();
                closed.contains(&window.key) || app.is_some_and(|app| !opens(scope, app))
            })
            .map(|window| window.key.clone())
            .collect();
        for window in &mut changes.windows {
            if theirs.contains(&window.key) {
                window.params = None;
                window.scroll.clear();
                window.fields.clear();
                window.dialogs = None;
            }
        }
        return changes;
    }
    let shut: HashSet<String> = changes
        .windows
        .iter()
        .filter(|window| {
            let app = window.app_id.as_deref();
            app.is_some_and(|app| !opens(scope, app))
                || shows_server(
                    window.params.as_ref().and_then(Option::as_ref),
                    window.dialogs.as_deref().unwrap_or_default(),
                )
                || window.fields.iter().any(|field| names_server(&field.field))
        })
        .map(|window| window.key.clone())
        .collect();
    let shut = |key: &String| closed.contains(key) || shut.contains(key);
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

/// A visitor's changes of `session`: windows they do not see stay where they
/// are in the stack.
pub fn changes_from(
    changes: &SessionChanges,
    session: Option<&DesktopSession>,
    scope: &Scope,
) -> SessionChanges {
    let closed = keys(session, scope);
    let mut taken = changes_for(changes, &closed, scope);
    if scope.same {
        return taken;
    }
    // New windows take free places: those at the bottom would give way.
    let there = |key: &str| {
        let mut windows = session.iter().flat_map(|session| &session.windows);
        windows.any(|window| window.key == key)
    };
    let count = session
        .iter()
        .flat_map(|session| &session.windows)
        .filter(|window| !taken.closed.contains(&window.key))
        .count();
    let mut free = MAX_WINDOWS.saturating_sub(count);
    taken.windows.retain(|window| {
        there(&window.key) || {
            let fits = free > 0;
            free = free.saturating_sub(1);
            fits
        }
    });
    if let (Some(order), Some(session)) = (&mut taken.order, session) {
        let (known, new): (Vec<String>, Vec<String>) = order.drain(..).partition(|key| there(key));
        let mut known = known.into_iter();
        // The places of open windows get them in the visitor's order.
        for window in &session.windows {
            if closed.contains(&window.key) {
                order.push(window.key.clone());
            } else if let Some(next) = known.next() {
                order.push(next);
            }
        }
        order.extend(known.chain(new));
    }
    taken
}

/// The window a text or a field belongs to.
pub fn window_of(key: &str) -> &str {
    key.split_once('/').map_or(key, |(window, _)| window)
}

/// Whether a text is one of the server's own files.
pub fn is_server_text(key: &str) -> bool {
    key.split_once('/')
        .is_some_and(|(_, field)| names_server(field))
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
            same: false,
            admin: false,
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
        // With all the account has: its desktop as it is.
        let same = Scope {
            same: true,
            ..scope(true)
        };
        let as_json = |session: &DesktopSession| serde_json::to_value(session).unwrap();
        let seen = |session| as_json(&session_for(Some(session), &same).unwrap());
        assert_eq!(seen(&session), as_json(&session));
        assert!(keys(Some(&session), &same).is_empty());
        let asked: SessionChanges = serde_json::from_value(json!({
            "windows": [{"key": "cp", "params": {"path": "/server/etc"}}], "closed": ["sh"],
            "order": ["cp", "fs"], "dialogs": [{"name": "sign-out"}],
        }))
        .unwrap();
        let taken = changes_from(&asked, Some(&session), &same);
        assert_eq!(
            serde_json::to_value(&taken).unwrap(),
            serde_json::to_value(&asked).unwrap()
        );
        // But what is in the window of the app that let them in.
        let mut session = session.clone();
        session.windows[1].app_id = "remote".into();
        assert!(seen(&session)["windows"][1].get("view").is_none());
        assert_eq!(seen(&session)["windows"][1]["appId"], "remote");
        let asked: SessionChanges = serde_json::from_value(json!({
            "windows": [
                {"key": "cp", "params": {"n": 1}, "dialogs": [{"name": "by-click"}],
                 "fields": [{"field": "name", "value": "x"}],
                 "place": {"rect": null, "state": "maximized", "minimized": false}},
                {"key": "new", "appId": "remote", "params": {"n": 1}},
                {"key": "new", "params": {"n": 2}, "fields": [{"field": "name", "value": "y"}]},
            ],
        }))
        .unwrap();
        let taken = changes_from(&asked, Some(&session), &same);
        assert_eq!(
            serde_json::to_value(&taken).unwrap(),
            json!({"windows": [
                {"key": "cp", "place": {"rect": null, "state": "maximized", "minimized": false}},
                {"key": "new", "appId": "remote"},
                {"key": "new"},
            ]})
        );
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

    #[test]
    fn windows_a_visitor_does_not_see_stay_where_they_are() {
        let asked = |order: Value| -> SessionChanges {
            serde_json::from_value(json!({ "order": order })).unwrap()
        };
        let order = |order: Value| {
            changes_from(&asked(order), Some(&session()), &scope(false))
                .order
                .unwrap()
        };
        assert_eq!(order(json!(["fs"])), ["fs", "cp", "sh"]);
        assert_eq!(order(json!(["note", "fs"])), ["fs", "cp", "sh", "note"]);
        assert_eq!(order(json!(["sh", "cp"])), ["cp", "sh"]);
    }

    #[test]
    fn a_visitor_pushes_no_window_out() {
        let windows: Vec<Value> = (0..MAX_WINDOWS)
            .map(|i| json!({"key": format!("n{i}"), "appId": "notepad"}))
            .collect();
        let asked: SessionChanges = serde_json::from_value(json!({ "windows": windows })).unwrap();
        let there = session();
        let taken = changes_from(&asked, Some(&there), &scope(false));
        assert_eq!(taken.windows.len(), MAX_WINDOWS - there.windows.len());
        // One they close makes room.
        let mut asked = asked;
        asked.closed = vec!["fs".into()];
        let taken = changes_from(&asked, Some(&there), &scope(false));
        assert_eq!(taken.windows.len(), MAX_WINDOWS - there.windows.len() + 1);
    }

    #[test]
    fn no_window_shows_a_visitor_the_servers_own_files() {
        for path in [
            "/server",
            "/server/etc/shadow",
            "//server/etc",
            "/a/../server/x",
            "f:/server/x",
            "/./Server",
        ] {
            assert!(names_server(path), "{path}");
        }
        for path in [
            "",
            "server",
            "/",
            "/servers/x",
            "/projects/server/x",
            "/server/../a",
            "text",
        ] {
            assert!(!names_server(path), "{path}");
        }
        assert!(is_server_text("w-x/f:/server/etc/shadow") && !is_server_text("w-x/f:/a/server"));
        let asked: SessionChanges = serde_json::from_value(json!({"windows": [
            {"key": "a", "appId": "notepad", "params": {"tabs": [{"path": "/server/etc/shadow"}]}},
            {"key": "fs", "params": {"path": "/server/etc"}},
            {"key": "b", "appId": "files", "dialogs": [{"name": "open", "params": {"path": "/server"}}]},
            {"key": "c", "appId": "files", "params": {"path": "/projects"}},
        ]}))
        .unwrap();
        let taken = changes_from(&asked, Some(&session()), &scope(true)).windows;
        assert_eq!(
            taken
                .iter()
                .map(|window| window.key.as_str())
                .collect::<Vec<_>>(),
            ["c"]
        );
        let mut there = session();
        there.windows[0].params = Some(json!({"path": "/server/etc"}));
        assert!(keys(Some(&there), &scope(true)).contains("fs"));
        let seen = session_for(Some(&there), &scope(true)).unwrap();
        assert!(seen.windows.iter().all(|window| window.key != "fs"));
    }
}
