//! Visits: somebody works on an account's own desktop from their browser, for
//! as long as the account's page lets them.
//!
//! A visit is made by the account itself (`POST /api/visits`, with its own
//! sign-in), never by an app. It comes with a ticket that works once, within
//! a minute. The browser that hands it in (`POST /api/visit/enter`) is signed
//! in to the account with a session of the visit:
//!
//! - **Kept, not extended**: the account's page says every half minute that
//!   it goes on ([`keep`]). Without that the visit ends after [`KEPT`], when
//!   the account ends it or the sign-in that made it at once, and after
//!   [`LONGEST`] in any case. Using it extends nothing, and a restart of RAST
//!   ends all of them.
//! - **Not the whole account** ([`allows`], [`opens`]): its sign-in, other
//!   accounts and the server's settings are closed to every visitor. What
//!   could leave something behind (a shell, containers, backups, installing
//!   software, the server's own files) is open only when the account said so.
//! - **Told apart**: Activity Logs name the visitor beside the account, and
//!   Control Panel → Profile lists the session by their name.
//!
//! Who visits is kept in memory only: a session of a visit nobody knows here
//! signs in nobody.

use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use axum::http::Method;
use serde::Serialize;

use super::{
    session::{hash_token, new_session_id, random_token},
    AuthUser,
};
use crate::access;

/// How long a ticket works.
pub const TICKET: Duration = Duration::from_secs(60);
/// How long a visit goes on after its account's page said so last.
pub const KEPT: Duration = Duration::from_secs(90);
/// The longest visit.
pub const LONGEST: Duration = Duration::from_secs(12 * 60 * 60);
/// Visits an account may have at once.
pub const MOST: usize = 6;
/// The cookie that keeps a visitor's own sign-in until they are back.
pub const HOME_COOKIE: &str = "rast_session_home";
/// How the user agent of a visit's session begins.
const AGENT: &str = "RAST visit: ";

struct Visit {
    user_id: i64,
    /// The sign-in of the account that made it: it ends with that one.
    by: String,
    name: String,
    device: String,
    /// Also what could leave something behind.
    full: bool,
    since: Instant,
    since_ms: i64,
    kept: Instant,
    ticket: Option<(Vec<u8>, Instant)>,
    /// The visitor's session, once they entered.
    session: Option<String>,
}

impl Visit {
    fn lives(&self, now: Instant) -> bool {
        now.duration_since(self.kept) < KEPT && now.duration_since(self.since) < LONGEST
    }
}

/// What a session of a visit may do, and whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub visit: String,
    pub name: String,
    pub full: bool,
}

/// A visit as the account's pages see it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub id: String,
    pub name: String,
    pub device: String,
    pub full: bool,
    pub since: i64,
    /// Their browser is signed in.
    pub entered: bool,
}

/// A visit that is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub id: String,
    pub user_id: i64,
    pub name: String,
    pub device: String,
    pub session: Option<String>,
}

static ALL: LazyLock<Mutex<HashMap<String, Visit>>> = LazyLock::new(Mutex::default);

fn all() -> MutexGuard<'static, HashMap<String, Visit>> {
    ALL.lock().unwrap_or_else(|broken| broken.into_inner())
}

fn ended(id: String, visit: Visit) -> Ended {
    Ended {
        id,
        user_id: visit.user_id,
        name: visit.name,
        device: visit.device,
        session: visit.session,
    }
}

/// A new visit and its ticket; `None`: the account has [`MOST`] already.
pub fn open(user: &AuthUser, name: &str, device: &str, full: bool) -> Option<(String, String)> {
    let mut all = all();
    let now = Instant::now();
    if all
        .values()
        .filter(|visit| visit.user_id == user.id && visit.lives(now))
        .count()
        >= MOST
    {
        return None;
    }
    let (id, ticket) = (new_session_id(), random_token());
    all.insert(
        id.clone(),
        Visit {
            user_id: user.id,
            by: user.session_id.clone(),
            name: name.to_string(),
            device: device.to_string(),
            full,
            since: now,
            since_ms: crate::db::now_ms(),
            kept: now,
            ticket: Some((hash_token(&ticket), now + TICKET)),
            session: None,
        },
    );
    Some((id, ticket))
}

/// The visit of this ticket, which works no second time: its ID, account,
/// and the user agent of the visitor's session.
pub fn take(ticket: &str) -> Option<(String, i64, String)> {
    let (hash, now) = (hash_token(ticket), Instant::now());
    let mut all = all();
    let (id, visit) = all.iter_mut().find(|(_, visit)| {
        visit
            .ticket
            .as_ref()
            .is_some_and(|(known, _)| *known == hash)
    })?;
    let (_, until) = visit.ticket.take()?;
    if now >= until || !visit.lives(now) {
        return None;
    }
    let agent = format!("{AGENT}{} ({})", visit.name, visit.device);
    Some((id.clone(), visit.user_id, agent))
}

/// The visitor's browser is signed in. False: the visit ended meanwhile.
pub fn entered(id: &str, session: &str) -> bool {
    let mut all = all();
    let Some(visit) = all
        .get_mut(id)
        .filter(|visit| visit.lives(Instant::now()) && visit.session.is_none())
    else {
        return false;
    };
    visit.session = Some(session.to_string());
    true
}

/// The account's page says that the visit goes on: its session, if the
/// visitor has one yet. `None`: it is over, or another account's.
pub fn keep(user_id: i64, id: &str) -> Option<Option<String>> {
    let mut all = all();
    let now = Instant::now();
    let visit = all
        .get_mut(id)
        .filter(|visit| visit.user_id == user_id && visit.lives(now))?;
    visit.kept = now;
    Some(visit.session.clone())
}

/// Ends a visit of this account.
pub fn end(user_id: i64, id: &str) -> Option<Ended> {
    let mut all = all();
    all.get(id).filter(|visit| visit.user_id == user_id)?;
    all.remove(id).map(|visit| ended(id.to_string(), visit))
}

fn end_where(over: impl Fn(&Visit) -> bool) -> Vec<Ended> {
    let mut all = all();
    let ids: Vec<String> = all
        .iter()
        .filter(|(_, visit)| over(visit))
        .map(|(id, _)| id.clone())
        .collect();
    ids.into_iter()
        .filter_map(|id| all.remove(&id).map(|visit| ended(id, visit)))
        .collect()
}

/// The visits this sign-in made, or is: it ended.
pub fn end_with(session: &str) -> Vec<Ended> {
    end_where(|visit| visit.by == session || visit.session.as_deref() == Some(session))
}

/// The sign-in that made the visit of this session.
pub fn made_by(session: &str) -> Option<String> {
    all()
        .values()
        .find(|visit| visit.session.as_deref() == Some(session))
        .map(|visit| visit.by.clone())
}

/// The sign-ins that made the visits there are.
pub fn makers() -> Vec<String> {
    let mut makers: Vec<String> = all().values().map(|visit| visit.by.clone()).collect();
    makers.sort();
    makers.dedup();
    makers
}

/// Visits nobody keeps any more.
pub fn lapsed() -> Vec<Ended> {
    let now = Instant::now();
    end_where(|visit| !visit.lives(now))
}

pub fn list(user_id: i64) -> Vec<View> {
    let now = Instant::now();
    let mut views: Vec<View> = all()
        .iter()
        .filter(|(_, visit)| visit.user_id == user_id && visit.lives(now))
        .map(|(id, visit)| View {
            id: id.clone(),
            name: visit.name.clone(),
            device: visit.device.clone(),
            full: visit.full,
            since: visit.since_ms,
            entered: visit.session.is_some(),
        })
        .collect();
    views.sort_by(|a, b| (a.since, &a.id).cmp(&(b.since, &b.id)));
    views
}

/// Whether a session's user agent says that it is a visit's. (One that only
/// says so belongs to no visit known here, and signs in nobody.)
pub fn is_agent(user_agent: &str) -> bool {
    user_agent.starts_with(AGENT)
}

/// The visit this session belongs to, while it goes on.
pub fn of(session: &str) -> Option<Scope> {
    let now = Instant::now();
    all()
        .iter()
        .find(|(_, visit)| visit.session.as_deref() == Some(session) && visit.lives(now))
        .map(|(id, visit)| Scope {
            visit: id.clone(),
            name: visit.name.clone(),
            full: visit.full,
        })
}

/// Apps closed to every visitor: the server's and the account's own settings,
/// letting others in, and licenses.
const NEVER: &[&str] = &["controlpanel", "remote", "pro"];
/// Apps that could leave something behind: shells, containers and web apps,
/// backups, installing software, an assistant that works for the account, the
/// server's own databases and files.
const LASTING: &[&str] = &[
    "terminal",
    "applications",
    "backup",
    "packages",
    "agent",
    "deploy",
    "mysql",
    "phpmyadmin",
    access::SERVER_FILES,
];

/// Whether a visitor may use this app.
pub fn opens(scope: &Scope, app_id: &str) -> bool {
    !NEVER.contains(&app_id) && (scope.full || !LASTING.contains(&app_id))
}

/// What a visitor may ask of the routes under `/api/<name>`.
enum Gate {
    Open,
    /// Only to read.
    Read,
    /// To read; more when the account opened what lasts as well.
    ReadOrFull,
    Full,
    Never,
}

/// Every first part of RAST's own addresses. (An app package's are its
/// app's: [`opens`] decides.)
fn gate(name: &str) -> Option<Gate> {
    Some(match name {
        "access" | "android" | "appearance" | "appfiles" | "appweb" | "bootstrap"
        | "circuit-studio" | "code" | "dbstudio" | "desktop" | "domains" | "events" | "files"
        | "fonts" | "jobs" | "logs" | "mail" | "monitor" | "notifications" | "prefs" | "public"
        | "rast-code" | "webstorage" => Gate::Open,
        "appguests" | "appsites" | "hardware" | "system" => Gate::Read,
        // A link outlives the visit.
        "links" | "packages" => Gate::ReadOrFull,
        "ai" | "apps" | "backups" | "docker" | "mysql" | "phpmyadmin" | "studio" | "terminal" => {
            Gate::Full
        }
        "alerts" | "auth" | "groups" | "network" | "overload" | "security" | "settings"
        | "setup" | "shares" | "users" | "visit" | "visits" => Gate::Never,
        _ => return None,
    })
}

/// Whether a visitor's session may make this request.
pub fn allows(scope: &Scope, method: &Method, path: &str) -> bool {
    let read = matches!(*method, Method::GET | Method::HEAD);
    // Who is signed in here, leaving, and who else visits.
    if (read && matches!(path, "/api/auth/me" | "/api/visits"))
        || (*method == Method::POST && path == "/api/auth/logout")
    {
        return true;
    }
    // RAST's own update, mail's settings for the whole server, and what apps
    // ask of the account's own pages.
    if path.starts_with("/api/system/update")
        || path.starts_with("/api/mail/admin")
        || path.starts_with("/api/desktop/requests")
    {
        return false;
    }
    // The whole session at once: with it, windows a visitor does not see.
    if *method == Method::PUT && path == "/api/desktop/session" {
        return false;
    }
    if let Some(app) = access::middleware::app_for_path(path) {
        if !opens(scope, app) {
            return false;
        }
    }
    let Some(name) = path
        .strip_prefix("/api/")
        .and_then(|rest| rest.split('/').next())
    else {
        // Pages of the account's own programs (VS Code): the app decided.
        return true;
    };
    match gate(name) {
        Some(Gate::Open) => true,
        Some(Gate::Read) => read,
        Some(Gate::ReadOrFull) => read || scope.full,
        Some(Gate::Full) => scope.full,
        Some(Gate::Never) => false,
        None => opens(scope, name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(id: i64) -> AuthUser {
        AuthUser {
            id,
            username: "ani".into(),
            display_name: "Ani".into(),
            role: super::super::Role::Admin,
            session_id: format!("own-{id}"),
            quota_bytes: 0,
            must_change_password: false,
        }
    }

    fn scope(full: bool) -> Scope {
        Scope {
            visit: "v".into(),
            name: "Budi".into(),
            full,
        }
    }

    #[test]
    fn a_ticket_works_once_and_a_visit_as_long_as_it_is_kept() {
        let ani = user(9001);
        let (id, ticket) = open(&ani, "Budi", "Mac (M2)", false).unwrap();
        assert!(take("another").is_none());
        let (taken, user_id, agent) = take(&ticket).unwrap();
        assert_eq!((taken.as_str(), user_id), (id.as_str(), 9001));
        assert_eq!(agent, "RAST visit: Budi (Mac (M2))");
        assert!(is_agent(&agent));
        assert!(take(&ticket).is_none(), "a second time");
        assert!(of("s-9001").is_none());
        assert!(entered(&id, "s-9001"));
        assert!(!entered(&id, "s-other"), "one browser");
        assert_eq!(of("s-9001").unwrap().name, "Budi");
        assert!(keep(9002, &id).is_none(), "another account");
        assert_eq!(keep(9001, &id), Some(Some("s-9001".into())));
        assert!(end(9002, &id).is_none());
        // Nobody kept it for too long.
        all().get_mut(&id).unwrap().kept = Instant::now().checked_sub(KEPT).unwrap();
        assert!(of("s-9001").is_none());
        assert!(keep(9001, &id).is_none());
        assert_eq!(list(9001), []);
        assert_eq!(end(9001, &id).unwrap().session.as_deref(), Some("s-9001"));
    }

    #[test]
    fn a_late_ticket_and_a_seventh_visit_get_nowhere() {
        let ani = user(9003);
        let (id, ticket) = open(&ani, "Budi", "", false).unwrap();
        let late = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        all().get_mut(&id).unwrap().ticket.as_mut().unwrap().1 = late;
        assert!(take(&ticket).is_none());
        for _ in 1..MOST {
            assert!(open(&ani, "Budi", "", false).is_some());
        }
        assert!(open(&ani, "Budi", "", false).is_none());
        assert_eq!(list(9003).len(), MOST);
        // Signed out, the account's visits are over.
        assert_eq!(end_with("own-9003").len(), MOST);
        assert!(open(&ani, "Budi", "", false).is_some());
        end_with("own-9003");
    }

    #[test]
    fn the_account_and_the_server_stay_closed() {
        let (get, post) = (Method::GET, Method::POST);
        for full in [false, true] {
            let budi = scope(full);
            for path in [
                "/api/auth/password",
                "/api/auth/2fa",
                "/api/auth/sessions",
                "/api/auth/window-consents",
                "/api/users",
                "/api/users/1",
                "/api/groups",
                "/api/shares/team",
                "/api/settings",
                "/api/security/policy",
                "/api/network",
                "/api/system/update",
                "/api/system/update/install",
                "/api/mail/admin/dkim",
                "/api/visits/x",
                "/api/visit/enter",
                "/api/remote/live",
                "/api/pro/licenses",
                "/api/desktop/requests/1/claim",
            ] {
                assert!(!allows(&budi, &get, path), "GET {path}");
                assert!(!allows(&budi, &post, path), "POST {path}");
            }
            for path in ["/api/visits", "/api/auth/me", "/api/appguests/remote"] {
                assert!(allows(&budi, &get, path), "GET {path}");
                assert!(!allows(&budi, &post, path), "POST {path}");
            }
            for path in [
                "/api/files/mkdir",
                "/api/desktop/session",
                "/api/desktop/live",
                "/api/prefs",
                "/api/rast-code/x",
                "/api/web-browser/x",
                "/api/auth/logout",
            ] {
                assert!(allows(&budi, &post, path), "POST {path}");
            }
            for path in [
                "/api/terminal/sessions",
                "/api/docker/containers",
                "/api/apps/1/start",
                "/api/backups",
                "/api/ai/conversations",
                "/api/packages/install",
                "/api/studio/projects",
                "/api/deploy/projects",
                "/api/links",
            ] {
                assert_eq!(allows(&budi, &post, path), full, "POST {path}");
            }
            assert!(allows(&budi, &get, "/api/links"));
            assert_eq!(opens(&budi, access::SERVER_FILES), full);
            assert!(!opens(&budi, "controlpanel"));
            assert!(opens(&budi, "files"));
        }
    }

    /// A route family added later has to say what visitors may do with it.
    #[test]
    fn every_family_of_routes_says_what_visitors_may_do() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api");
        let mut seen = std::collections::BTreeSet::new();
        for file in std::fs::read_dir(folder).unwrap() {
            let source = std::fs::read_to_string(file.unwrap().path()).unwrap();
            let source = source.split("#[cfg(test)]").next().unwrap_or("");
            for call in source.split(".route(").skip(1) {
                let Some(path) = call
                    .trim_start()
                    .strip_prefix('"')
                    .and_then(|rest| rest.split('"').next())
                else {
                    continue;
                };
                if let Some(rest) = path.strip_prefix("/api/") {
                    seen.insert(rest.split('/').next().unwrap_or("").to_string());
                }
            }
        }
        seen.remove("{segment}");
        assert!(seen.len() > 35, "only {seen:?}");
        let missing: Vec<_> = seen.iter().filter(|name| gate(name).is_none()).collect();
        assert!(
            missing.is_empty(),
            "say in `gate` what visitors may do with {missing:?}"
        );
    }
}
