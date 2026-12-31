//! `rast desktop`: the account's own desktop, used the way somebody beside
//! the person would. An AI program opens and closes apps, reads what a
//! window shows, clicks and types, and the person sees its pointer do it.
//!
//! The words become one request to the account's open page
//! ([`crate::api::desktop_requests`], as [`APP`]); the page does it
//! (`frontend/src/shell/hand`) and answers in a few lines of text.
//!
//! A pointer that may click anywhere could walk around every question the
//! command line asks, so three things hold:
//!
//! * looking and clicking are asked about ([`KIND`]), for once or a while;
//! * what a click makes the page send is marked ([`MARK`]) and goes through
//!   the same [`gate`] as a command ([`check`]): deleting, sharing and
//!   settings are asked about each time, sign-ins and shells stay closed;
//! * the page keeps it away from the questions themselves, from passwords and
//!   from windows that are a shell or another AI program's chat.

use axum::{
    body::Body,
    extract::{Request, State},
    http::{header, HeaderMap},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{json, Value};

use super::{
    asks::{self, Question, Verdict},
    gate::{self, Level},
    shorten,
    table::Place,
    visible, EVENT,
};
use crate::{audit::AuditLog, auth::AuthUser, error::AppError, state::AppState};

/// Whom the page asks: the desktop itself. (No app's id has a dot, so no app
/// package can ask for it.)
pub const APP: &str = "rast.desktop";
/// What can be allowed for a while.
pub const KIND: &str = "using the desktop";
pub const ABOUT: &str = "It sees your windows, and clicks and types in them. \
    Deleting, sharing and settings are still asked about each time.";
/// Why a window is asked about each time although the desktop is allowed.
pub const GUARDED: &str = "This window shows the server's own files or a container's settings.";
/// On requests the page sends because of the hand: what it did.
pub const MARK: &str = "x-rast-hand";

/// After the person pressed Stop.
pub const STOPPED: std::time::Duration = std::time::Duration::from_secs(30);

/// A marked request waits this long for the person: a web server between the
/// browser and RAST may give up after 100 seconds.
const WAIT: std::time::Duration = std::time::Duration::from_secs(80);
const MAX_JSON: usize = 32 * 1024 * 1024;

pub const HELP: &str = "\
rast desktop — the person's desktop; they see what you do

rast desktop                         the windows that are open
  apps                               the apps that can be opened
  open <app> [file or folder]        open files /Downloads
  close <window>
  front|hide|full|left|right <window>
  look [window] [--find <words>]     what it shows; what can be used has a number
  click <number> [--double|--right]
  type <number> <text> [--add] [--enter]
  key <keys>                         Enter, Escape, ctrl+s, ArrowDown
  scroll <number|window> <up|down|top|bottom>
  drag <number> <number>

<window> is w1, w2, … or an app's name. Without one, look takes the window in front.
";

/// One thing to do on the desktop.
#[derive(Debug, PartialEq)]
pub struct Act {
    pub method: &'static str,
    pub params: Value,
    pub level: Level,
}

/// What was typed after `rast desktop`; none: the help.
pub fn read(words: &[String], place: &Place) -> Result<Option<Act>, String> {
    let mut plain: Vec<&str> = Vec::new();
    let mut switches: Vec<&str> = Vec::new();
    let mut find: Option<String> = None;
    let mut ended = false;
    let mut at = words.iter().map(String::as_str);
    while let Some(word) = at.next() {
        match word {
            "--" if !ended => ended = true,
            "--find" if !ended => {
                find = Some(at.next().ok_or("--find needs what to look for")?.into());
            }
            word if !ended && word.starts_with("--find=") => find = Some(word[7..].into()),
            word if !ended && word.starts_with("--") => switches.push(&word[2..]),
            word => plain.push(word),
        }
    }
    let Some((&verb, rest)) = plain.split_first() else {
        return act("hand.windows", json!({}), Level::Free);
    };
    let may: &[&str] = match verb {
        "click" => &["double", "right"],
        "type" => &["add", "enter"],
        _ => &[],
    };
    if let Some(other) = switches.iter().find(|one| !may.contains(one)) {
        return Err(format!("`rast desktop {verb}` knows no --{other}"));
    }
    if find.is_some() && verb != "look" {
        return Err("--find belongs to `rast desktop look`".into());
    }
    let has = |name: &str| switches.contains(&name);
    let number = |written: &str| {
        written
            .parse::<u32>()
            .map_err(|_| format!("`{written}` is no number that `rast desktop look` gave"))
    };
    match (verb, rest) {
        ("help", _) => Ok(None),
        ("apps", []) => act("hand.apps", json!({}), Level::Free),
        ("open", [app]) => act("hand.open", json!({"app": app}), Level::Free),
        ("open", [app, what]) => open(app, what, place),
        ("front" | "hide" | "full" | "left" | "right", [window]) => act(
            "hand.arrange",
            json!({"window": window, "how": verb}),
            Level::Free,
        ),
        ("close", [window]) => act("hand.close", json!({"window": window}), Level::Ask),
        ("look", []) => act("hand.look", json!({"find": find}), Level::Ask),
        ("look", [window]) => act(
            "hand.look",
            json!({"window": window, "find": find}),
            Level::Ask,
        ),
        ("click", [on]) => act(
            "hand.click",
            json!({"on": number(on)?, "double": has("double"), "right": has("right")}),
            Level::Ask,
        ),
        ("type", [on, text @ ..]) if !text.is_empty() => {
            let text = match text {
                ["-"] => String::from_utf8(place.input.clone().unwrap_or_default())
                    .map_err(|_| "what was piped in is not text".to_string())?,
                text => text.join(" "),
            };
            act(
                "hand.type",
                json!({"on": number(on)?, "text": text, "add": has("add"), "enter": has("enter")}),
                Level::Ask,
            )
        }
        ("key", [keys]) => act("hand.key", json!({"keys": keys}), Level::Ask),
        ("scroll", [on, way @ ("up" | "down" | "top" | "bottom")]) => {
            act("hand.scroll", json!({"on": on, "way": way}), Level::Ask)
        }
        ("drag", [from, to]) => act(
            "hand.drag",
            json!({"from": number(from)?, "to": number(to)?}),
            Level::Ask,
        ),
        _ => Err(format!(
            "this is not how `rast desktop {verb}` is written.\n{}",
            HELP.trim_end()
        )),
    }
}

fn act(method: &'static str, params: Value, level: Level) -> Result<Option<Act>, String> {
    Ok(Some(Act {
        method,
        params,
        level,
    }))
}

/// An app with something in it: a file or folder, or an address, which goes
/// out from the person's own browser.
fn open(app: &str, what: &str, place: &Place) -> Result<Option<Act>, String> {
    if what.contains("://") {
        let web = what.starts_with("https://") || what.starts_with("http://");
        if !web || what.len() > 2000 {
            return Err("an address begins with https:// or http://".into());
        }
        return act("hand.open", json!({"app": app, "url": what}), Level::Ask);
    }
    let path = place.file(what);
    let level = match path.strip_prefix("/server") {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => Level::Each,
        _ => Level::Free,
    };
    act("hand.open", json!({"app": app, "path": path}), level)
}

/// Whose pointer it is: the program says so itself, for its name only.
pub fn agent(headers: &HeaderMap) -> Option<&'static str> {
    match headers.get("x-agent")?.to_str().ok()? {
        "claude" => Some("Claude"),
        "codex" => Some("Codex"),
        _ => None,
    }
}

/// What a window says goes to a terminal: no signs that steer one.
pub fn printable(text: &str) -> String {
    text.chars()
        .map(|c| if c == '\n' { c } else { visible(c) })
        .collect()
}

/// Requests the desktop sends by itself, whoever clicked: how it looks and
/// what web apps keep in the browser.
fn housekeeping(path: &str) -> bool {
    ["/api/desktop", "/api/prefs", "/api/webstorage"]
        .iter()
        .any(|own| path == *own || path.starts_with(&format!("{own}/")))
}

/// A change the hand made the page send is asked about like a command that
/// does the same.
pub async fn check(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let Some(mark) = request.headers().get(MARK) else {
        return next.run(request).await;
    };
    let what = percent_encoding::percent_decode(mark.as_bytes()).decode_utf8_lossy();
    let what = shorten(what.chars().map(visible).collect(), 300);
    let Some(user) = request.extensions().get::<AuthUser>().cloned() else {
        return next.run(request).await;
    };
    let path = request.uri().path().to_string();
    if request.method().is_safe() || housekeeping(&path) {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let is_json = parts
        .headers
        .get(header::CONTENT_TYPE)
        .and_then(|kind| kind.to_str().ok())
        .is_some_and(|kind| kind.starts_with("application/json"));
    // A file on its way is passed on as it comes; where it goes is in the
    // address.
    let (body, read) = if is_json {
        match axum::body::to_bytes(body, MAX_JSON).await {
            Ok(bytes) => {
                let read = serde_json::from_slice::<Value>(&bytes).ok();
                (Body::from(bytes), read)
            }
            Err(_) => return AppError::bad_request("this request is too large").into_response(),
        }
    } else {
        (body, None)
    };
    let query: Vec<(String, String)> =
        form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
    let level = match gate::decide(&parts.method, &path, &query, read.as_ref()) {
        // A command may be allowed to move files to the recycle bin for a
        // while. Who allows the desktop is told that deleting is asked about.
        Level::Ask if path.starts_with("/api/files/delete") => Level::Each,
        level => level,
    };
    match level {
        Level::Free | Level::Ask => {}
        Level::Never(why) => {
            return AppError::Forbidden(why).into_response();
        }
        Level::Each => {
            let words = [
                parts.method.to_string(),
                parts.uri.to_string(),
                what.clone(),
                read.map(|body| body.to_string()).unwrap_or_default(),
            ];
            let question = Question {
                id: asks::id(user.id, "hand", "", &words, None),
                line: what.clone(),
                input: None,
                cwd: String::new(),
                from: state.cli.hand_of(user.id),
                kind: None,
                about: Some(format!("It sends {} {path}", parts.method)),
            };
            let tell = |_: &Question| {
                state.events.publish_user(EVENT, user.id, json!({}));
            };
            let verdict = state.cli.asks.ask(user.id, question, WAIT, tell).await;
            let refused = match verdict {
                Verdict::Go => None,
                Verdict::Refused => Some("you said no to this"),
                Verdict::Later => Some("this waited for your word on the desktop"),
                Verdict::TooMany => Some("too much waits for your word already"),
            };
            log(&state, &user, &what, refused).await;
            if let Some(why) = refused {
                return AppError::Forbidden(why).into_response();
            }
        }
    }
    next.run(Request::from_parts(parts, body)).await
}

async fn log(state: &AppState, user: &AuthUser, what: &str, refused: Option<&str>) {
    crate::audit::record_with_events(
        &state.db,
        &state.events,
        AuditLog {
            user_id: Some(user.id),
            username: user.known_as(),
            action: "cli.run".into(),
            object_type: "command".into(),
            object_id: "desktop".into(),
            object_path: what.into(),
            result: if refused.is_none() {
                "success"
            } else {
                "failure"
            }
            .into(),
            detail: refused.unwrap_or_default().into(),
            ip: String::new(),
        },
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(line: &str) -> Result<Option<Act>, String> {
        let words: Vec<String> = line.split_whitespace().map(String::from).collect();
        let place = Place {
            home: "/home/ann".into(),
            cwd: "/home/ann/work".into(),
            input: Some(b"piped in".to_vec()),
        };
        read(&words, &place)
    }
    fn done(line: &str) -> Act {
        typed(line).unwrap().unwrap()
    }

    #[test]
    fn words_become_one_thing_to_do() {
        assert_eq!(done("").method, "hand.windows");
        assert!(typed("help").unwrap().is_none());
        assert_eq!(
            done("open files ../Downloads").params,
            json!({"app": "files", "path": "/Downloads"})
        );
        assert_eq!(
            done("click 12 --double").params,
            json!({"on": 12, "double": true, "right": false})
        );
        assert_eq!(
            done("type 4 two words --enter").params,
            json!({"on": 4, "text": "two words", "add": false, "enter": true})
        );
        assert_eq!(done("type 4 -").params["text"], "piped in");
        assert_eq!(done("type 4 -- --enter").params["text"], "--enter");
        assert_eq!(
            done("look w2 --find report").params,
            json!({"window": "w2", "find": "report"})
        );
        for wrong in [
            "click",
            "click here",
            "click 1 --hard",
            "type 1",
            "look --find",
            "close",
            "fly",
            "scroll 3 sideways",
            "close w1 --find x",
            "open web-browser javascript://x",
        ] {
            assert!(typed(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn seeing_and_touching_are_asked_about_and_the_servers_files_each_time() {
        for free in ["", "apps", "open files", "open files /Downloads", "left w1"] {
            assert_eq!(done(free).level, Level::Free, "{free}");
        }
        for ask in [
            "look",
            "click 1",
            "type 1 x",
            "key Enter",
            "scroll w1 down",
            "drag 1 2",
            "close files",
            "open web-browser https://example.org/?q=secret",
        ] {
            assert_eq!(done(ask).level, Level::Ask, "{ask}");
        }
        for each in ["open files /server", "open notepad /server/etc/shadow"] {
            assert_eq!(done(each).level, Level::Each, "{each}");
        }
        assert_eq!(done("open files /servers").level, Level::Free);
    }

    #[test]
    fn a_name_is_one_of_two_and_text_steers_no_terminal() {
        let mut headers = HeaderMap::new();
        assert_eq!(agent(&headers), None);
        headers.insert("x-agent", "claude".parse().unwrap());
        assert_eq!(agent(&headers), Some("Claude"));
        headers.insert("x-agent", "The person".parse().unwrap());
        assert_eq!(agent(&headers), None);
        assert_eq!(printable("a\u{1b}[2J\nb"), "a\u{fffd}[2J\nb");
    }
}
