//! What a command may do by itself, what the person is asked about first,
//! and what stays closed to the command line.
//!
//! A program in a workspace speaks with the account's rights, and it may be
//! an AI program that read a web page or a mail with instructions in it. So
//! the account's rights are not enough: [`decide`] looks at the request that
//! would really be made (not at the command's words) and errs on the side of
//! asking. What nobody thought of is asked about: only reads listed in
//! [`FREE_READS`] run by themselves.

use axum::http::Method;
use serde_json::Value;

/// What happens with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// It runs.
    Free,
    /// The person is asked, and may allow the same command for a while.
    Ask,
    /// The person is asked every time.
    Each,
    /// Not from here, whatever the person says.
    Never(&'static str),
}

const SIGN_IN: &str = "sign-ins and passwords stay in RAST's own windows";
const SHELL: &str = "shells and live connections are not for the command line";
const DESKTOP: &str = "the desktop's own state is not for the command line";
const APPROVALS: &str = "only the person can answer what they are asked";
const OTHER_AGENT: &str = "RAST AI's chats and approvals stay in RAST AI";

/// Closed, with everything below them.
const NEVER: &[(&str, &str)] = &[
    ("/api/cli", APPROVALS),
    ("/api/auth", SIGN_IN),
    ("/api/setup", SIGN_IN),
    ("/api/public", SIGN_IN),
    ("/api/terminal", SHELL),
    ("/api/host-terminal", SHELL),
    ("/api/events", SHELL),
    ("/api/rast-code/server", SHELL),
    ("/api/rast-code/webview", SHELL),
    ("/api/android/phone", SHELL),
    ("/code", SHELL),
    ("/phpmyadmin", SHELL),
    ("/guest", SHELL),
    ("/api/desktop", DESKTOP),
    ("/api/visit", DESKTOP),
    ("/api/visits", DESKTOP),
    ("/api/appguests", DESKTOP),
    ("/api/appweb", DESKTOP),
    ("/api/appfiles", DESKTOP),
    ("/api/webstorage", DESKTOP),
];
/// Parts of a path that stand for a connection that stays open or a page.
const LIVE: &[&str] = &["terminal", "stream", "ws", "live", "preview", "staging"];

/// What may be read without asking: no secrets, and nothing other people
/// wrote (mail), which an AI program should not take in unasked.
const FREE_READS: &[&str] = &[
    "/api/access/me",
    "/api/access/apps",
    "/api/android/status",
    "/api/apps",
    "/api/backups",
    "/api/code/status",
    "/api/docker",
    "/api/files",
    "/api/fonts",
    "/api/jobs",
    "/api/links",
    "/api/logs",
    "/api/monitor",
    "/api/mysql/status",
    "/api/notifications",
    "/api/packages",
    "/api/system/components",
    "/api/system/info",
    "/api/system/summary",
];
/// Reads below those that say more than the rest: a backup has every
/// password's hash in it, a container's details its environment.
fn guarded_read(path: &str) -> bool {
    let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
    matches!(parts.as_slice(), ["api", "backups", _, "download"])
        || matches!(parts.as_slice(), ["api", "docker", "containers", _])
        || matches!(parts.as_slice(), ["api", "docker", "images", "inspect"])
        || matches!(parts.as_slice(), ["api", "apps", id] if *id != "catalog")
}

/// Changes to these are asked about every time: who may do what, the
/// server's own settings and network, what other people get to see, and
/// software and containers, which run with more rights than the account's
/// workspace.
const EACH_CHANGE: &[&str] = &[
    "/api/access",
    "/api/alerts",
    "/api/appsites",
    "/api/backups",
    "/api/circuit-studio",
    "/api/dbstudio",
    "/api/deploy",
    "/api/db",
    "/api/docker/images",
    "/api/docker/import",
    "/api/docker/volumes",
    "/api/files/trash",
    "/api/groups",
    "/api/hardware",
    "/api/links",
    "/api/mail",
    "/api/mysql",
    "/api/network",
    "/api/overload",
    "/api/packages",
    "/api/security",
    "/api/settings",
    "/api/shares",
    "/api/studio",
    "/api/system",
    "/api/users",
];

fn under(path: &str, prefix: &str) -> bool {
    path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// A path as the router reads it: no part that means another one (`..`,
/// empty) and no plain character written as `%41`, with which one of the
/// lists above could be walked around.
pub fn plain_path(path: &str) -> bool {
    if !path.starts_with('/') || path.contains(['\\', '?', '#']) || !path.is_ascii() {
        return false;
    }
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    if trimmed
        .split('/')
        .skip(1)
        .any(|part| matches!(part, "" | "." | ".."))
    {
        return false;
    }
    let bytes = path.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] != b'%' {
            if bytes[at].is_ascii_control() || bytes[at] == b' ' {
                return false;
            }
            at += 1;
            continue;
        }
        let Some(code) = path
            .get(at + 1..at + 3)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        else {
            return false;
        };
        if code.is_ascii_alphanumeric()
            || code.is_ascii_control()
            || matches!(code, b'-' | b'.' | b'_' | b'~' | b'%' | b'/' | b'\\')
        {
            return false;
        }
        at += 3;
    }
    true
}

/// Whether a value names one of the server's own files (`/server/…`), which
/// File Station reaches with root rights.
fn names_server_file(value: &str) -> bool {
    value
        .split('/')
        .find(|part| !part.is_empty() && *part != ".")
        .is_some_and(|first| first == "server")
        || value.split('/').any(|part| part == "..")
}

fn any_text(value: &Value, test: &dyn Fn(&str) -> bool) -> bool {
    match value {
        Value::String(text) => test(text),
        Value::Array(all) => all.iter().any(|one| any_text(one, test)),
        Value::Object(all) => all.values().any(|one| any_text(one, test)),
        _ => false,
    }
}

/// What happens with this request. `query` is decoded; `body` is the JSON
/// body, if it has one.
pub fn decide(
    method: &Method,
    path: &str,
    query: &[(String, String)],
    body: Option<&Value>,
) -> Level {
    if !plain_path(path) {
        return Level::Never("this path is not written plainly");
    }
    if let Some((_, why)) = NEVER.iter().find(|(prefix, _)| under(path, prefix)) {
        return Level::Never(why);
    }
    if !under(path, "/api") {
        return Level::Never("only RAST's API is for the command line");
    }
    if path.split('/').any(|part| LIVE.contains(&part)) {
        return Level::Never(SHELL);
    }
    let read = *method == Method::GET || *method == Method::HEAD;
    if under(path, "/api/ai") {
        return if read {
            Level::Ask
        } else {
            Level::Never(OTHER_AGENT)
        };
    }
    let files = under(path, "/api/files") || under(path, "/api/links");
    if files
        && (query.iter().any(|(_, value)| names_server_file(value))
            || body.is_some_and(|body| any_text(body, &names_server_file)))
    {
        return Level::Each;
    }
    if read {
        return if guarded_read(path) {
            Level::Each
        } else if FREE_READS.iter().any(|prefix| under(path, prefix)) {
            Level::Free
        } else {
            Level::Ask
        };
    }
    // A new app, or another compose file, is a container with whatever
    // rights it asks for.
    let composes = path == "/api/apps"
        || under(path, "/api/apps/catalog")
        || (under(path, "/api/apps") && path.ends_with("/redeploy"));
    if *method == Method::DELETE || composes || EACH_CHANGE.iter().any(|prefix| under(path, prefix))
    {
        return Level::Each;
    }
    Level::Ask
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn level(method: &str, path: &str) -> Level {
        decide(&method.parse().unwrap(), path, &[], None)
    }
    fn closed(level: Level) -> bool {
        matches!(level, Level::Never(_))
    }

    #[test]
    fn quiet_reads_run_and_changes_are_asked_about() {
        for path in [
            "/api/files",
            "/api/files/text",
            "/api/monitor/snapshot",
            "/api/docker/containers",
            "/api/docker/containers/abc/logs",
            "/api/jobs/1",
            "/api/packages",
        ] {
            assert_eq!(level("GET", path), Level::Free, "{path}");
        }
        assert_eq!(level("POST", "/api/files/mkdir"), Level::Ask);
        assert_eq!(
            level("POST", "/api/docker/containers/a/restart"),
            Level::Ask
        );
        // What says more than the rest, and what nobody listed.
        assert_eq!(level("GET", "/api/backups/7/download"), Level::Each);
        assert_eq!(level("GET", "/api/docker/containers/abc"), Level::Each);
        assert_eq!(level("GET", "/api/apps/7"), Level::Each);
        assert_eq!(level("GET", "/api/apps/catalog"), Level::Free);
        assert_eq!(level("GET", "/api/mail/threads"), Level::Ask);
        assert_eq!(level("GET", "/api/something-new"), Level::Ask);
        assert_eq!(level("GET", "/api/filesystem"), Level::Ask);
    }

    #[test]
    fn what_reaches_further_is_asked_about_every_time() {
        for (method, path) in [
            ("POST", "/api/users"),
            ("PATCH", "/api/settings"),
            ("POST", "/api/security/firewall/rules"),
            ("POST", "/api/apps"),
            ("POST", "/api/apps/7/redeploy"),
            ("POST", "/api/apps/catalog/x/install"),
            ("POST", "/api/packages/go/install"),
            ("POST", "/api/mail/send"),
            ("POST", "/api/links"),
            ("DELETE", "/api/files/recents"),
            ("DELETE", "/api/docker/containers/abc"),
            ("POST", "/api/files/trash/delete"),
        ] {
            assert_eq!(level(method, path), Level::Each, "{method} {path}");
        }
    }

    #[test]
    fn sign_ins_shells_and_the_questions_themselves_stay_closed() {
        for (method, path) in [
            ("POST", "/api/cli/asks/abc"),
            ("GET", "/api/cli/asks"),
            ("GET", "/api/auth/me"),
            ("POST", "/api/auth/password"),
            ("GET", "/api/terminal/ws"),
            ("POST", "/api/terminal"),
            ("GET", "/api/events"),
            ("GET", "/api/docker/containers/abc/terminal"),
            ("GET", "/api/apps/7/logs/stream"),
            ("POST", "/api/desktop/requests/x/answer"),
            ("POST", "/api/visits"),
            ("POST", "/api/ai/conversations/x/messages"),
            ("GET", "/code/"),
            ("GET", "/healthz"),
        ] {
            assert!(closed(level(method, path)), "{method} {path}");
        }
    }

    #[test]
    fn a_path_written_another_way_goes_nowhere() {
        for path in [
            "/api/%63li/asks",
            "/api//cli/asks",
            "/api/./cli/asks",
            "/api/files/../cli/asks",
            "/api/files/%2e%2e/cli",
            "/api/files%2fx",
            "/api/files/%zz",
            "/api/files?path=/server",
            "api/files",
            "/api\\cli",
            "/api/fil\u{e9}s",
        ] {
            assert!(!plain_path(path), "{path}");
            assert!(closed(level("GET", path)), "{path}");
        }
        assert!(plain_path("/api/jobs/a%20b"));
        assert!(plain_path("/api/files/"));
    }

    #[test]
    fn the_servers_own_files_are_asked_about_every_time() {
        let query = |path: &str| vec![("path".to_string(), path.to_string())];
        let get = |path: &str| decide(&Method::GET, "/api/files/text", &query(path), None);
        assert_eq!(get("/Documents/a.txt"), Level::Free);
        assert_eq!(get("/shared/server/a.txt"), Level::Free);
        for path in [
            "/server/etc/shadow",
            "server/etc",
            "//server/etc",
            "/./server",
            "/Documents/../server/etc",
        ] {
            assert_eq!(get(path), Level::Each, "{path}");
        }
        let body = json!({"paths": ["/a.txt", "/server/etc/passwd"], "destDir": "/"});
        assert_eq!(
            decide(&Method::POST, "/api/files/copy", &[], Some(&body)),
            Level::Each
        );
    }
}
