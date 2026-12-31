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
//! - **What the account chose** ([`Rights`]). Its files; or its own apps too:
//!   both are a list of what is open, not of what is closed ([`opens`]), and
//!   nobody has administrator rights with them, also on an administrator's
//!   desktop (`AuthUser::is_admin`).
//! - **Or the same as the account itself** ([`Rights::Same`]), as somebody at
//!   its keyboard: every app, and on an administrator's desktop the server.
//!   Only an app may bring somebody in with that, and only once the account
//!   said so with its password ([`window::SAME`]).
//! - **Never the account's sign-in, nor who else comes in** ([`allows`]): its
//!   password, second factor, sessions and consents, visits, and the app that
//!   let the visitor in. The visit ends when the account says so.
//! - **On its pages as well**: they show what a visitor opens, with the
//!   account's rights, so windows of closed apps are kept apart
//!   (`together::closed`).
//! - **Told apart**: Activity Logs name the visitor beside the account, and
//!   Control Panel → Profile lists the session by their name.
//!
//! Who visits is kept in memory only: a session of a visit nobody knows here
//! signs in nobody.

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use axum::http::Method;
use serde::Serialize;

use super::{
    session::{hash_token, new_session_id, random_token},
    window, AuthUser,
};
use crate::{access, error::AppResult};

/// How long a ticket works.
pub const TICKET: Duration = Duration::from_secs(60);
/// How long a visit goes on after its maker said so last.
pub const KEPT: Duration = Duration::from_secs(90);
/// The longest visit.
pub const LONGEST: Duration = Duration::from_secs(12 * 60 * 60);
/// A visitor whose browser asks for nothing this long is gone: their visit
/// ends. (Pages that are open ask every half minute.)
const ABSENT: Duration = Duration::from_secs(10 * 60);
/// Visits an account may have at once.
pub const MOST: usize = 6;
/// The cookie that keeps a visitor's own sign-in until they are back.
pub const HOME_COOKIE: &str = "rast_session_home";
/// How the user agent of a visit's session begins.
pub(super) const AGENT: &str = "RAST visit: ";

/// What a visitor has of the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rights {
    Files,
    /// The account's own apps too.
    Apps,
    /// All the account has itself.
    Same,
}

struct Visit {
    user_id: i64,
    by: Maker,
    name: String,
    device: String,
    rights: Rights,
    /// Came by an app's page for people without an account.
    guest: bool,
    /// It is an administrator's desktop.
    admin: bool,
    since: Instant,
    since_ms: i64,
    kept: Instant,
    /// Their browser asked for something last.
    seen: Instant,
    ticket: Option<(Vec<u8>, Instant)>,
    /// The visitor's session, once they entered.
    session: Option<String>,
}

/// Who made a visit, keeps it, and ends it. It never outlives them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Maker {
    /// A sign-in of the account: one of its pages.
    Session(String),
    /// An app's server, which the account allowed to let people in while no
    /// page of its own is open (host API 22, [`window::VISITS`]).
    App(String),
}

/// Whether whoever made a visit of this account still may (`same`: one with
/// all the account has).
pub async fn goes_on(
    pool: &sqlx::SqlitePool,
    user_id: i64,
    by: &Maker,
    same: bool,
) -> AppResult<bool> {
    match by {
        Maker::Session(session) => Ok(!same && super::session::goes_on(pool, session).await?),
        Maker::App(app) => Ok(window::consented(pool, user_id, app, window::VISITS).await?
            && (!same || window::consented(pool, user_id, app, window::SAME).await?)),
    }
}

impl Visit {
    fn lives(&self, now: Instant) -> bool {
        now.duration_since(self.kept) < KEPT
            && now.duration_since(self.since) < LONGEST
            && (self.session.is_none() || now.duration_since(self.seen) < ABSENT)
    }
}

/// What a session of a visit may do, and whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub visit: String,
    pub name: String,
    /// The account's own apps too, not only its files.
    pub full: bool,
    /// All the account has itself, also as an administrator.
    pub same: bool,
    /// It is an administrator's desktop.
    pub admin: bool,
}

/// A visit as the account's pages see it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct View {
    pub id: String,
    pub name: String,
    pub device: String,
    pub full: bool,
    pub same: bool,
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
pub fn open(
    user: &AuthUser,
    by: Maker,
    name: &str,
    device: &str,
    rights: Rights,
    guest: bool,
) -> Option<(String, String)> {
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
            by,
            name: name.to_string(),
            device: device.to_string(),
            rights,
            guest,
            admin: user.role == super::Role::Admin,
            since: now,
            since_ms: crate::db::now_ms(),
            kept: now,
            seen: now,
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
    visit.seen = Instant::now();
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
    end_where(|visit| {
        matches!(&visit.by, Maker::Session(by) if by == session)
            || visit.session.as_deref() == Some(session)
    })
}

/// The visits an app made: all of them, one, or those of one account.
pub fn end_of_app(app: &str, id: Option<&str>, user_id: Option<i64>) -> Vec<Ended> {
    let mut all = all();
    let ids: Vec<String> = all
        .iter()
        .filter(|(of, visit)| {
            matches!(&visit.by, Maker::App(by) if by == app)
                && id.is_none_or(|id| id == of.as_str())
                && user_id.is_none_or(|user_id| user_id == visit.user_id)
        })
        .map(|(id, _)| id.clone())
        .collect();
    ids.into_iter()
        .filter_map(|id| all.remove(&id).map(|visit| ended(id, visit)))
        .collect()
}

/// Those that came by this app's page for people without an account: it is
/// closed now.
pub fn end_guests_of(app: &str) -> Vec<Ended> {
    end_where(|visit| visit.guest && matches!(&visit.by, Maker::App(by) if by == app))
}

/// Those with all the account has: it takes that back.
pub fn end_same_of(app: &str, user_id: i64) -> Vec<Ended> {
    end_where(|visit| {
        visit.user_id == user_id
            && visit.rights == Rights::Same
            && matches!(&visit.by, Maker::App(by) if by == app)
    })
}

/// A visit as the app that made it sees it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppView {
    pub id: String,
    pub user_id: i64,
    pub entered: bool,
    #[serde(skip)]
    pub session: Option<String>,
}

/// The app says that these go on: all visits it made that do, and the
/// sessions of those it named.
pub fn keep_of_app(app: &str, ids: &[String]) -> (Vec<AppView>, Vec<String>) {
    let (mut all, now) = (all(), Instant::now());
    let (mut views, mut sessions) = (Vec::new(), Vec::new());
    for (id, visit) in all.iter_mut() {
        if !matches!(&visit.by, Maker::App(by) if by == app) || !visit.lives(now) {
            continue;
        }
        if ids.contains(id) {
            visit.kept = now;
            sessions.extend(visit.session.clone());
        }
        views.push(AppView {
            id: id.clone(),
            user_id: visit.user_id,
            entered: visit.session.is_some(),
            session: visit.session.clone(),
        });
    }
    (views, sessions)
}

/// Who made the visits there are, by account, and whether with all it has.
pub fn makers() -> Vec<(i64, Maker, bool)> {
    let mut makers: Vec<(i64, Maker, bool)> = all()
        .values()
        .map(|visit| {
            (
                visit.user_id,
                visit.by.clone(),
                visit.rights == Rights::Same,
            )
        })
        .collect();
    makers.sort();
    makers.dedup();
    makers
}

/// Ends what this one made for the account: those with all it has, or the others.
pub fn end_by(user_id: i64, by: &Maker, same: bool) -> Vec<Ended> {
    end_where(|visit| {
        visit.user_id == user_id && visit.by == *by && (visit.rights == Rights::Same) == same
    })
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
            full: visit.rights != Rights::Files,
            same: visit.rights == Rights::Same,
            since: visit.since_ms,
            entered: visit.session.is_some(),
        })
        .collect();
    views.sort_by(|a, b| (a.since, &a.id).cmp(&(b.since, &b.id)));
    views
}

/// Whether somebody is on the account's desktop now with less than the
/// account has. They may reach a terminal of the account's, whose programs
/// speak for all of it ([`crate::cli`]).
pub fn limited_inside(user_id: i64) -> bool {
    all().values().any(|visit| {
        visit.user_id == user_id && visit.session.is_some() && visit.rights != Rights::Same
    })
}

/// Whether a session's user agent says that it is a visit's. (One that only
/// says so belongs to no visit known here, and signs in nobody.)
pub fn is_agent(user_agent: &str) -> bool {
    user_agent.starts_with(AGENT)
}

/// The visit this session belongs to, while it goes on, and who made it. Asked once for each request (`session::validate`): what a
/// request may do is decided then, also when the visit ends meanwhile.
pub fn of(session: &str) -> Option<(Arc<Scope>, Maker)> {
    let now = Instant::now();
    all()
        .iter_mut()
        .find(|(_, visit)| visit.session.as_deref() == Some(session) && visit.lives(now))
        .map(|(id, visit)| {
            visit.seen = now;
            let scope = Scope {
                visit: id.clone(),
                name: visit.name.clone(),
                full: visit.rights != Rights::Files,
                same: visit.rights == Rights::Same,
                admin: visit.admin,
            };
            (Arc::new(scope), visit.by.clone())
        })
}

/// Apps open to every visitor: the account's files, and what shows them.
const FILES: &[&str] = &[
    "files",
    access::NOTEPAD_APP,
    access::LAUNCHER_APP,
    "monitor",
    "wordcraft",
    "pdfcraft",
];
/// Apps closed to every visitor: settings of the server and the account,
/// letting others in, licenses, and what only administrators have.
const NEVER: &[&str] = &[
    "controlpanel",
    "remote",
    "pro",
    "packages",
    "applications",
    "backup",
    "deploy",
    "studio",
    "phpmyadmin",
    access::SERVER_FILES,
];
/// With the account's own apps, on an administrator's desktop: these only.
/// The account's pages show what a visitor opens, and there an app works with
/// administrator rights.
const THERE: &[&str] = &[
    "mail",
    crate::codeserver::APP_ID,
    crate::codeserver::EDITOR.app_id,
    crate::circuit::APP_ID,
    BROWSER,
];
const BROWSER: &str = "web-browser";
/// The app that lets people in (`apphost::host_api::may_let_in`): nobody who
/// came in by it decides there.
pub const LETS_IN: &str = "remote";

/// Whether a visitor may use this app. An app nobody thought of here is one
/// of the account's own apps: open with those, and on nobody's desktop who is
/// an administrator.
pub fn opens(scope: &Scope, app_id: &str) -> bool {
    if scope.same {
        return app_id != LETS_IN;
    }
    if FILES.contains(&app_id) {
        return true;
    }
    let own = if scope.admin {
        THERE.contains(&app_id)
    } else {
        !NEVER.contains(&app_id)
    };
    scope.full && own
}

/// Whether a visitor hears an event of this kind: those of the desktop and of
/// files, and those of open apps, whose kinds begin with their name.
pub fn hears(user: &super::AuthUser, scope: &Scope, kind: &str, data: &serde_json::Value) -> bool {
    if scope.same {
        return kind.split('.').next() != Some(LETS_IN);
    }
    match kind {
        "hello" | "ping" | "resync" | "notice" | "monitor" | "access.changed"
        | "appearance.changed" | "prefs.changed" | "session.changed" | "session.revoked"
        | "desktop.session" | "desktop.pages" => return true,
        "links.changed" => return false,
        _ => {}
    }
    let (family, _) = kind.split_once('.').unwrap_or((kind, ""));
    match family {
        // Their own jobs. (Those of the account may be with files they do not
        // have.)
        "job" => data["username"].as_str() == Some(&user.known_as()),
        "file" | "files" => !crate::together::closed::names_server_in(Some(data)),
        "code" => opens(scope, crate::codeserver::APP_ID),
        "webbrowser" => opens(scope, BROWSER),
        family => match access::event_app(kind, data) {
            Some(app) => opens(scope, app),
            None => {
                access::is_app_id(family) && !access::app_admin_only(family) && opens(scope, family)
            }
        },
    }
}

/// What a visitor may ask of the routes under `/api/<name>`.
enum Gate {
    Open,
    /// Only to read.
    Read,
    /// With the account's own apps.
    Full,
    Never,
}

/// Every first part of RAST's own addresses. (An app package's are its
/// app's: [`opens`] decides.) What only administrators may do is closed to
/// visitors everywhere (`AuthUser::is_admin`).
fn gate(name: &str) -> Option<Gate> {
    Some(match name {
        "access" | "appearance" | "appfiles" | "appweb" | "bootstrap" | "desktop" | "events"
        | "files" | "fonts" | "jobs" | "monitor" | "prefs" | "public" | "webstorage" => Gate::Open,
        "appguests" | "appsites" | "notifications" | "system" => Gate::Read,
        "ai" | "android" | "circuit-studio" | "code" | "dbstudio" | "logs" | "mail" | "mysql"
        | "rast-code" | "terminal" => Gate::Full,
        "alerts" | "apps" | "auth" | "backups" | "cli" | "docker" | "domains" | "groups"
        | "hardware" | "links" | "network" | "overload" | "packages" | "phpmyadmin"
        | "security" | "settings" | "setup" | "shares" | "studio" | "users" | "visit"
        | "visits" => Gate::Never,
        _ => return None,
    })
}

/// What stays the account's own while somebody has all else of it: how it
/// signs in, and who comes in.
fn own_only(user_id: i64, method: &Method, path: &str) -> bool {
    let read = matches!(*method, Method::GET | Method::HEAD);
    let mut parts = path.trim_matches('/').split('/').skip(1);
    match (parts.next().unwrap_or_default(), parts.next()) {
        ("visit" | "cli" | LETS_IN, _) => true,
        ("auth" | "setup" | "visits" | "appguests", _) => !read,
        // (Routes read `%31` as 1: only another account's plain number counts.)
        ("users", Some(id)) => !read && !id.parse().is_ok_and(|id: i64| id != user_id),
        _ => false,
    }
}

/// Whether a visitor's session may make this request, on the desktop of
/// account `user_id`.
pub fn allows(scope: &Scope, user_id: i64, method: &Method, path: &str) -> bool {
    let read = matches!(*method, Method::GET | Method::HEAD);
    // Who is signed in here, leaving, and who else visits.
    if (read && matches!(path, "/api/auth/me" | "/api/visits"))
        || (*method == Method::POST && path == "/api/auth/logout")
    {
        return true;
    }
    // The whole session at once: with it, windows a visitor does not see, and
    // what is in them.
    if *method == Method::PUT && path.starts_with("/api/desktop/session") {
        return false;
    }
    let app = access::middleware::app_for_path(path);
    if app.is_some_and(|app| !opens(scope, app)) {
        return false;
    }
    if scope.same {
        return !own_only(user_id, method, path);
    }
    // What apps ask of the account's own pages.
    if path.starts_with("/api/desktop/requests") {
        return false;
    }
    let Some(name) = path
        .strip_prefix("/api/")
        .and_then(|rest| rest.split('/').next())
    else {
        // Pages of the account's own programs (VS Code).
        return app.is_some();
    };
    match gate(name) {
        Some(Gate::Open) => true,
        Some(Gate::Read) => read,
        Some(Gate::Full) => scope.full,
        Some(Gate::Never) => false,
        None if name == "webbrowser" => opens(scope, BROWSER),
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
            visit: None,
        }
    }

    fn visitor(scope: &Scope) -> AuthUser {
        AuthUser {
            visit: Some(Arc::new(scope.clone())),
            ..user(1)
        }
    }

    fn scope(full: bool) -> Scope {
        Scope {
            visit: "v".into(),
            name: "Budi".into(),
            full,
            same: false,
            admin: true,
        }
    }

    fn make(user: &AuthUser, device: &str) -> Option<(String, String)> {
        let by = Maker::Session(user.session_id.clone());
        open(user, by, "Budi", device, Rights::Files, false)
    }

    /// A visitor whose browser is gone keeps nothing open, however long the
    /// app that let them in says so.
    #[test]
    fn a_visitor_who_is_gone_for_long_is_out() {
        let ani = user(9004);
        let by = Maker::App("some-app".into());
        let (id, ticket) = open(&ani, by, "Budi", "", Rights::Files, true).unwrap();
        assert!(take(&ticket).is_some() && entered(&id, "s-9004"));
        let ids = [id.clone()];
        let ago = |past: Duration| {
            all().get_mut(&id).unwrap().seen = Instant::now().checked_sub(past).unwrap();
        };
        ago(ABSENT / 2);
        assert_eq!(keep_of_app("some-app", &ids).0.len(), 1);
        assert_eq!(keep_of_app("another-app", &ids).0.len(), 0);
        assert!(of("s-9004").is_some(), "a request of theirs");
        ago(ABSENT);
        assert!(of("s-9004").is_none());
        assert_eq!(keep_of_app("some-app", &ids).0.len(), 0);
        assert!(lapsed().iter().any(|visit| visit.id == id));
        // Those by a link end together, and nobody else's.
        let by = |app: &str| Maker::App(app.into());
        open(&ani, by("some-app"), "Dewi", "", Rights::Files, true).unwrap();
        open(&ani, by("some-app"), "Budi", "", Rights::Same, false).unwrap();
        open(&ani, by("some-app"), "Fani", "", Rights::Apps, false).unwrap();
        open(&ani, by("another-app"), "Eko", "", Rights::Same, true).unwrap();
        // The account takes back that people have all it has.
        let same = end_same_of("some-app", 9004);
        assert_eq!((same.len(), same[0].name.as_str()), (1, "Budi"));
        let names: Vec<String> = end_guests_of("some-app")
            .into_iter()
            .map(|v| v.name)
            .collect();
        assert_eq!(names, ["Dewi"]);
        assert_eq!(end_of_app("some-app", None, Some(9004)).len(), 1);
        assert_eq!(end_by(9004, &by("another-app"), false).len(), 0);
        assert_eq!(end_by(9004, &by("another-app"), true).len(), 1);
    }

    #[test]
    fn a_ticket_works_once_and_a_visit_as_long_as_it_is_kept() {
        let ani = user(9001);
        let (id, ticket) = make(&ani, "Mac (M2)").unwrap();
        assert!(take("another").is_none());
        let (taken, user_id, agent) = take(&ticket).unwrap();
        assert_eq!((taken.as_str(), user_id), (id.as_str(), 9001));
        assert_eq!(agent, "RAST visit: Budi (Mac (M2))");
        assert!(is_agent(&agent));
        assert!(take(&ticket).is_none(), "a second time");
        assert!(of("s-9001").is_none());
        assert!(entered(&id, "s-9001"));
        assert!(!entered(&id, "s-other"), "one browser");
        assert_eq!(of("s-9001").unwrap().0.name, "Budi");
        assert_eq!(of("s-9001").unwrap().1, Maker::Session("own-9001".into()));
        assert!(of("s-9001").unwrap().0.admin);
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
        let (id, ticket) = make(&ani, "").unwrap();
        let late = Instant::now().checked_sub(Duration::from_secs(1)).unwrap();
        all().get_mut(&id).unwrap().ticket.as_mut().unwrap().1 = late;
        assert!(take(&ticket).is_none());
        for _ in 1..MOST {
            assert!(make(&ani, "").is_some());
        }
        assert!(make(&ani, "").is_none());
        assert_eq!(list(9003).len(), MOST);
        // Signed out, the account's visits are over.
        assert_eq!(end_with("own-9003").len(), MOST);
        assert!(make(&ani, "").is_some());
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
                "/api/hardware",
                "/api/visits/x",
                "/api/visit/enter",
                "/api/remote/live",
                "/api/pro/licenses",
                "/api/deploy/projects",
                "/api/studio/base-domain",
                "/api/docker/containers",
                "/api/apps/1/start",
                "/api/backups",
                "/api/packages/install",
                "/api/desktop/requests/1/claim",
                "/api/terminal/sessions",
                "/api/ai/conversations",
                "/api/db/servers",
                "/phpmyadmin/",
                "/somewhere/else",
            ] {
                assert!(!allows(&budi, 1, &get, path), "GET {path}");
                assert!(!allows(&budi, 1, &post, path), "POST {path}");
            }
            assert!(!allows(&budi, 1, &Method::PUT, "/api/desktop/session"));
            for path in [
                "/api/visits",
                "/api/auth/me",
                "/api/appguests/remote",
                "/api/system/info",
            ] {
                assert!(allows(&budi, 1, &get, path), "GET {path}");
                assert!(!allows(&budi, 1, &post, path), "POST {path}");
            }
            for path in [
                "/api/files/mkdir",
                "/api/desktop/session/changes",
                "/api/desktop/live",
                "/api/prefs",
                "/api/webstorage/wordcraft",
                "/api/auth/logout",
            ] {
                assert!(allows(&budi, 1, &post, path), "POST {path}");
            }
            for path in [
                "/code/",
                "/api/code/start",
                "/api/rast-code/x",
                "/api/webbrowser/x",
                "/api/mail/send",
            ] {
                assert_eq!(allows(&budi, 1, &get, path), full, "GET {path}");
                assert_eq!(allows(&budi, 1, &post, path), full, "POST {path}");
            }
            assert!(!opens(&budi, access::SERVER_FILES) && opens(&budi, "files"));
            // On the desktop of somebody who is no administrator, these are theirs.
            let theirs = Scope {
                admin: false,
                ..budi.clone()
            };
            for path in [
                "/api/terminal/sessions",
                "/api/ai/conversations",
                "/api/db/servers",
                "/api/logs",
                "/api/mysql/databases",
                "/api/some-app-of-later/x",
            ] {
                assert!(!allows(&budi, 1, &get, path), "GET {path}");
                assert_eq!(allows(&theirs, 1, &get, path), full, "GET {path}");
                assert_eq!(allows(&theirs, 1, &post, path), full, "POST {path}");
            }
            // What would be left behind: a link, a ticket to a domain.
            for path in ["/api/links", "/api/links/rules", "/api/domains/enter"] {
                assert!(!allows(&theirs, 1, &get, path), "GET {path}");
                assert!(!allows(&theirs, 1, &post, path), "POST {path}");
            }
            // An administrator's page would open these.
            for app in ["android", "mysql", "db", "logs", "terminal", "agent", "x"] {
                assert!(!opens(&budi, app), "{app}");
            }
        }
    }

    /// Somebody with all the account has does what it does, but for its
    /// sign-in and who else comes in.
    #[test]
    fn the_same_as_the_account_but_for_its_sign_in() {
        let same = Scope {
            same: true,
            ..scope(true)
        };
        let user = visitor(&same);
        assert!(user.is_admin() && user.acts_as() == "admin" && !user.is_limited());
        assert!(!visitor(&scope(true)).is_admin());
        let any = [Method::GET, Method::POST, Method::PUT, Method::DELETE];
        for path in [
            "/api/users",
            "/api/users/2",
            "/api/users/2/password",
            "/api/settings",
            "/api/docker/containers",
            "/api/terminal/sessions",
            "/api/ai/conversations",
            "/api/pro/licenses",
            "/api/packages/install",
            "/api/desktop/requests/1/claim",
            "/api/links",
            "/phpmyadmin/",
            "/code/",
        ] {
            for method in &any {
                assert!(allows(&same, 1, method, path), "{method} {path}");
            }
        }
        for path in ["/api/visit/enter", "/api/remote/doors", "/api/remote"] {
            for method in &any {
                assert!(!allows(&same, 1, method, path), "{method} {path}");
            }
        }
        // The account's own user, in every way a route reads its number.
        for path in [
            "/api/auth/password",
            "/api/auth/2fa",
            "/api/auth/2fa/disable",
            "/api/auth/sessions/x",
            "/api/auth/window-consents",
            "/api/setup",
            "/api/users/1",
            "/api/users/1/password",
            "/api/users/01/2fa",
            "/api/users/%31/password",
            "/api/users/+1/sessions",
            "/api/visits",
            "/api/visits/x/keep",
            "/api/appguests/remote",
            "/api/appguests/%72emote",
        ] {
            assert!(allows(&same, 1, &Method::GET, path), "GET {path}");
            for method in &any[1..] {
                assert!(!allows(&same, 1, method, path), "{method} {path}");
            }
        }
        for app in [
            "controlpanel",
            "terminal",
            "agent",
            "docker",
            "pro",
            access::SERVER_FILES,
        ] {
            assert!(opens(&same, app), "{app}");
        }
        assert!(!opens(&same, "remote"));
        assert!(!allows(&same, 1, &Method::PUT, "/api/desktop/session"));
        assert!(allows(
            &same,
            1,
            &Method::POST,
            "/api/desktop/session/changes"
        ));
        let hears = |kind: &str| hears(&user, &same, kind, &serde_json::Value::Null);
        assert!(hears("security.changed") && hears("notification.created") && hears("ai.message"));
        assert!(!hears("remote.live") && !hears("remote"));
    }

    #[test]
    fn a_visitor_hears_of_the_desktop_and_of_open_apps() {
        let none = serde_json::Value::Null;
        for (full, admin) in [(false, true), (true, true), (true, false)] {
            let budi = Scope {
                full,
                admin,
                ..scope(full)
            };
            let user = visitor(&budi);
            let hears = |kind: &str| hears(&user, &budi, kind, &none);
            for kind in ["desktop.session", "file.changed", "session.changed"] {
                assert!(hears(kind), "{kind}");
            }
            for kind in [
                "desktop.request",
                "notification.created",
                "pro.changed",
                "remote.live",
                "studio.changed",
                "security.changed",
                "docker.changed",
                "links.changed",
                "visits.changed",
                "something.new",
            ] {
                assert!(!hears(kind), "{kind}");
            }
            assert_eq!(hears("mail.changed"), full);
            assert_eq!(hears("webbrowser.tab"), full);
            assert_eq!(hears("ai.message"), full && !admin);
            let told = |kind: &str, data| super::hears(&user, &budi, kind, &data);
            let job = |who: &str| serde_json::json!({ "kind": "file.copy", "username": who });
            assert!(told("job.progress", job(&user.known_as())));
            assert!(!told("job.progress", job(&user.username)));
            let file = |path: &str| serde_json::json!({ "op": "delete", "paths": [path] });
            assert!(told("file.changed", file("/projects/a")));
            assert!(!told("file.changed", file("/server/etc/a")));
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
