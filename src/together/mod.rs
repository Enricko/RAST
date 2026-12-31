//! People on one desktop at the same time.
//!
//! An account's desktop may be open on several devices, with a person at
//! each. While more than one of its pages is on a screen, they are connected
//! with each other ([`crate::api::together`]) and work on one desktop: every
//! page shows where the others point, windows move while somebody drags them,
//! and text appears as it is typed.
//!
//! * A [`Room`] holds the account's connected pages. What lasts a moment (a
//!   pointer, a window on its way) is passed on and never kept; only the
//!   newest of it waits for a page on a slow line ([`Outbox`]).
//! * The desktop session ([`Doc`]) has one copy here while it is used. Every
//!   change goes through it, from connected pages and from those that save
//!   over HTTP, and is put in property by property ([`changes`]). Changes of
//!   connected pages are written to the database at most every [`SAVE_AFTER`].
//! * Texts that several pages type in are kept in order here ([`text`]).
//!
//! A page alone on its desktop is not connected and costs nothing here.

pub mod changes;
pub mod closed;
pub mod shells;
pub mod text;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use axum::extract::ws::Utf8Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{Row, SqlitePool};
use tokio::sync::{Mutex as Turn, Notify};

use crate::{
    api::desktop::{DesktopSession, SESSION_EVENT},
    auth::visit::Scope,
    db,
    error::{AppError, AppResult},
    state::AppState,
};
use changes::SessionChanges;
use text::{Refused, SharedText, Splice};

/// Connected pages of one account.
pub const MAX_PEOPLE: usize = 24;
/// Pages whose words are known in a text; each time a page loads it is
/// another one.
const MAX_SEEN: usize = 48;
/// Names a page may say with its words: the first and the last number of each
/// page whose words it brings.
pub const MAX_BROUGHT: usize = 4 * MAX_SEEN;
/// Colors people are told apart by (`frontend/src/styles/together.css`).
pub const COLORS: u8 = 8;
/// How long changes of connected pages wait to be written.
pub const SAVE_AFTER: Duration = Duration::from_millis(700);
/// How long until the next try when that failed, and how often it is tried.
const SAVE_AGAIN: Duration = Duration::from_secs(4);
const SAVE_TRIES: u32 = 12;
/// Event that tells an account's pages how many of them are open.
pub const PAGES_EVENT: &str = "desktop.pages";
/// What may wait for one page before it counts as lost.
const MAX_WAITING: usize = 4096;
const MAX_WAITING_BYTES: usize = 16 * 1024 * 1024;
/// Texts kept for one room, together at most [`MAX_TEXTS_UNITS`] long.
const MAX_TEXTS: usize = 256;
const MAX_TEXTS_UNITS: usize = 8 * 1024 * 1024;

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

// ------------------------------------------------------------- the outbox

/// Of these only the newest counts: an older one still waiting is dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Slot {
    Pointer(u32),
    Hand(u32),
    Window(String),
    Field(u32),
}

/// What waits to be sent to one page, in order.
#[derive(Default)]
pub struct Outbox {
    queue: Mutex<Queue>,
    wake: Notify,
}

#[derive(Default)]
struct Queue {
    waiting: VecDeque<(Option<Slot>, Utf8Bytes)>,
    bytes: usize,
    closed: bool,
}

impl Outbox {
    fn push(&self, slot: Option<Slot>, message: Utf8Bytes) {
        let mut queue = lock(&self.queue);
        if queue.closed {
            return;
        }
        if slot.is_some() {
            if let Some(at) = queue.waiting.iter().position(|(kept, _)| *kept == slot) {
                if let Some((_, old)) = queue.waiting.remove(at) {
                    queue.bytes -= old.len();
                }
            }
        }
        queue.bytes += message.len();
        queue.waiting.push_back((slot, message));
        if queue.waiting.len() > MAX_WAITING || queue.bytes > MAX_WAITING_BYTES {
            // A page this far behind starts again from the whole.
            queue.waiting.clear();
            queue.bytes = 0;
            queue.closed = true;
        }
        drop(queue);
        self.wake.notify_one();
    }

    /// Say something to this page only.
    pub fn say(&self, message: &Value) {
        self.push(None, message.to_string().into());
    }

    /// Nothing more is sent: the connection ends.
    pub fn close(&self) {
        lock(&self.queue).closed = true;
        self.wake.notify_one();
    }

    /// What waits, once something does (`None`: the connection ends).
    pub async fn next(&self) -> Option<Vec<Utf8Bytes>> {
        loop {
            {
                let mut queue = lock(&self.queue);
                if !queue.waiting.is_empty() {
                    queue.bytes = 0;
                    return Some(queue.waiting.drain(..).map(|(_, m)| m).collect());
                }
                if queue.closed {
                    return None;
                }
            }
            self.wake.notified().await;
        }
    }
}

// --------------------------------------------------------------- the room

/// One connected page, as the others see it.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Who {
    pub p: u32,
    pub page: String,
    /// What the person at it is called there; empty: only the device is known.
    pub name: String,
    /// The device ("Windows", "iPhone").
    pub device: String,
    pub color: u8,
    /// On a screen now (not a tab in the background).
    pub visible: bool,
    /// The window it works in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    /// Whose steps it follows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow: Option<u32>,
    /// Pages of one browser have the same number.
    pub browser: u32,
    /// Somebody the account let in: their visit, which it can end.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub visit: Option<String>,
    /// How large its desktop is, in the desktop's pixels: a visitor's page
    /// shows it in that size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<Size>,
    /// Its windows as its taskbar has them, which a visitor's page follows too.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub bar: Vec<String>,
}

/// Width and height of a page's desktop.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(from = "[f64; 2]", into = "[f64; 2]")]
pub struct Size([f64; 2]);

impl From<[f64; 2]> for Size {
    fn from(size: [f64; 2]) -> Self {
        Self(size.map(|n| {
            if n.is_finite() {
                n.clamp(200.0, 20_000.0)
            } else {
                200.0
            }
        }))
    }
}

impl From<Size> for [f64; 2] {
    fn from(size: Size) -> Self {
        size.0
    }
}

/// What a page says about itself when it connects.
#[derive(Debug, Clone, Default)]
pub struct Arrival {
    pub page: String,
    /// The sign-in session, to know pages of one browser.
    pub session: String,
    pub name: String,
    pub device: String,
    /// The color it had before.
    pub color: Option<u8>,
    pub visible: bool,
    pub size: Option<Size>,
    /// Somebody who visits this desktop.
    pub visitor: Option<Scope>,
}

/// What a page changes about itself.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Update {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub visible: Option<bool>,
    #[serde(default, deserialize_with = "given")]
    pub focus: Option<Option<String>>,
    #[serde(default, deserialize_with = "given")]
    pub follow: Option<Option<u32>>,
    #[serde(default)]
    pub size: Option<Size>,
    #[serde(default)]
    pub bar: Option<Vec<String>>,
}

fn given<'de, T, D>(from: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(from).map(Some)
}

/// Where a pointer is: in a window (or on the desktop), at an element there.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Pointer {
    /// The window's key; none: the desktop itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<String>,
    /// The place in it: x, y, and the size x and y are for.
    pub i: [f64; 4],
    /// The element under the pointer, and the place in that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub e: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub o: Option<[f64; 4]>,
    /// A button is down, or a finger is on the screen.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub d: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub touch: bool,
}

const MAX_NAME: usize = 1024;

fn on_screen(values: &[f64]) -> bool {
    values.iter().all(|v| v.is_finite() && v.abs() <= 100_000.0)
}

impl Pointer {
    pub fn is_valid(&self) -> bool {
        on_screen(&self.i)
            && self.o.as_ref().is_none_or(|place| on_screen(place))
            && self.w.as_ref().is_none_or(|w| w.len() <= 64)
            && self.e.as_ref().is_none_or(|e| e.len() <= MAX_NAME)
    }
}

/// A window on its way: its place in pixels, or its slot in shares of the
/// desktop while a line between snapped windows moves.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Frame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r: Option<[f64; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub s: Option<[f64; 4]>,
}

impl Frame {
    pub fn is_valid(&self) -> bool {
        [self.r, self.s].iter().flatten().all(|v| on_screen(v))
    }
}

/// Words somebody typed, as their page says them.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Words {
    /// The page's number of them, which the answer has too.
    #[serde(default)]
    pub n: u64,
    /// The version of the text they were typed in (none: the page knows of
    /// no such text here).
    #[serde(default, rename = "b")]
    pub base: Option<u64>,
    /// What was typed, one splice after the other.
    pub edits: Vec<Splice>,
    /// Without a version: the text they were typed in, and which one that is
    /// (the time of the file, for a text an app keeps itself).
    #[serde(default)]
    pub start: Option<String>,
    #[serde(default)]
    pub of: i64,
    /// Whose words the text has with these, and maybe not before.
    #[serde(default)]
    pub has: Vec<(String, u64)>,
    /// The time of a file that the text has all of with them.
    #[serde(default)]
    pub file: u64,
}

struct Person {
    who: Who,
    session: String,
    out: Arc<Outbox>,
    /// Somebody who visits this desktop.
    visitor: Option<Scope>,
    /// For them: the windows closed to them, and those they see. (None until
    /// they have the session.)
    closed: HashSet<String>,
    seen: HashSet<String>,
}

impl Person {
    /// (A window nobody saved yet may be any app's: closed until it is there.)
    fn is_shut(&self, window: &str) -> bool {
        self.is_limited() && !self.seen.contains(window)
    }

    /// Somebody who visits, with less than the account has.
    fn is_limited(&self) -> bool {
        self.visitor.as_ref().is_some_and(|scope| !scope.same)
    }

    /// Which closed windows somebody has open, or works in, stays with them.
    fn hears_of(&self, who: &Who) -> Who {
        let mut who = who.clone();
        who.focus = who.focus.filter(|window| !self.is_shut(window));
        who.bar.retain(|window| !self.is_shut(window));
        who
    }
}

/// What a window is to a page: all are open to the account's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sight {
    Open,
    /// Nobody saved it yet: it may be one the visitor just opened.
    Unknown,
    Closed,
}

struct Shared {
    text: SharedText,
    /// What the text is a change of: the file as it was at this time (for a
    /// text an app keeps itself).
    of: i64,
    /// It is what was saved at that time. A page that has an older file, and
    /// words to put into it, still finds them here.
    saved: bool,
    touched: Instant,
    /// Whose words are in it.
    has: Seen,
}

/// By whom words are that came with a file (the number is its time), when
/// nobody told of them here.
const FILE: &str = "p-file";

/// Pages and the number of the last words of each that a text has, those that
/// typed last at the end. A page whose connection broke sees by it whether
/// its last words arrived, and one that comes back to a text which began
/// again meanwhile, what that lacks (`seen.ts` on the page).
type Seen = Vec<(String, u64)>;

fn add(seen: &mut Seen, page: &str, n: u64) {
    let known = seen.iter().position(|(one, _)| one == page);
    let before = known.map_or(0, |at| seen.remove(at).1);
    seen.push((page.to_string(), n.max(before)));
    if seen.len() > MAX_SEEN {
        seen.remove(0);
    }
}

#[derive(Default)]
struct Inside {
    people: Vec<Person>,
    next: u32,
    browsers: u32,
    /// Windows somebody drags or resizes: only that person moves them.
    held: HashMap<String, u32>,
    texts: HashMap<String, Shared>,
    /// The version of a text that begins now: higher than any there was.
    next_version: u64,
}

/// An account's connected pages.
pub struct Room {
    inside: Mutex<Inside>,
}

/// Who hears something.
#[derive(Clone, Copy, PartialEq, Eq)]
enum To {
    Everyone,
    /// Everyone but this page.
    Others(u32),
    /// The same, and only pages that are on a screen.
    Watching(u32),
}

impl Inside {
    fn tell(&self, to: To, slot: Option<Slot>, message: &Value) {
        let mut text: Option<Utf8Bytes> = None;
        let about = message
            .get("w")
            .or_else(|| message.get("k"))
            .or_else(|| message.pointer("/at/w"))
            .and_then(Value::as_str);
        // What is typed, or pointed at, in a window; not that it moves.
        let inside = matches!(
            message["t"].as_str(),
            Some("text" | "in" | "saved" | "forget" | "at" | "hand")
        );
        for person in &self.people {
            let hears = match to {
                To::Everyone => true,
                To::Others(from) => person.who.p != from,
                To::Watching(from) => person.who.p != from && person.who.visible,
            };
            let shut = about.is_some_and(|key| {
                let window = closed::window_of(key);
                person.is_shut(window)
                    || (inside && person.closed.contains(window))
                    || (person.is_limited() && closed::is_server_text(key))
            });
            if hears && !shut {
                let text = text.get_or_insert_with(|| message.to_string().into());
                person.out.push(slot.clone(), text.clone());
            }
        }
    }

    /// Somebody came, or tells something new about their page.
    fn tell_who(&self, to: To, who: &Who) {
        let all = |who: &Who| json!({"t": "who", "who": who}).to_string().into();
        let text: Utf8Bytes = all(who);
        for person in &self.people {
            if matches!(to, To::Others(from) | To::Watching(from) if person.who.p == from) {
                continue;
            }
            person.out.push(
                None,
                if person.is_limited() {
                    all(&person.hears_of(who))
                } else {
                    text.clone()
                },
            );
        }
    }

    /// The session changed: which windows are closed to those who visit.
    fn close_windows(&mut self, session: Option<&DesktopSession>) {
        for person in &mut self.people {
            if let Some(scope) = &person.visitor {
                person.closed = closed::keys(session, scope);
            }
        }
    }

    /// Every visitor gets the session: what they see is what is open.
    fn saw(&mut self, session: Option<&DesktopSession>) {
        for person in &mut self.people {
            person.seen = session
                .into_iter()
                .flat_map(|session| &session.windows)
                .filter(|window| !person.closed.contains(&window.key))
                .map(|window| window.key.clone())
                .collect();
        }
    }

    /// Tells about changes that made `session`: a visitor hears of the
    /// windows that are open to them.
    fn tell_changes(
        &mut self,
        to: To,
        mut message: Value,
        changes: &SessionChanges,
        session: &DesktopSession,
    ) {
        self.close_windows(Some(session));
        message["changes"] = json!(changes);
        let mut text: Option<Utf8Bytes> = None;
        for person in &mut self.people {
            let Some(scope) = &person.visitor else {
                if !matches!(to, To::Others(from) if person.who.p == from) {
                    let text = text.get_or_insert_with(|| message.to_string().into());
                    person.out.push(None, text.clone());
                }
                continue;
            };
            let closed = &person.closed;
            let sees: HashSet<String> = session
                .windows
                .iter()
                .filter(|window| !closed.contains(&window.key))
                .map(|window| window.key.clone())
                .collect();
            let opened = |key: &String| {
                let mut windows = changes.windows.iter();
                windows.any(|window| window.key == *key && window.app_id.is_some())
            };
            // A window went where they have no part, or came back from there.
            let turned = person.seen.iter().any(|key| closed.contains(key))
                || sees.difference(&person.seen).any(|key| !opened(key));
            person.seen = sees;
            if matches!(to, To::Others(from) if person.who.p == from) {
                continue;
            }
            let own = if turned {
                json!({"t": "all", "v": message["v"],
                       "session": closed::session_for(Some(session), scope)})
            } else {
                let mut own = message.clone();
                own["changes"] = json!(closed::changes_for(changes, closed, scope));
                own
            };
            person.out.push(None, own.to_string().into());
        }
    }

    fn out(&self, p: u32) -> Option<&Arc<Outbox>> {
        self.people
            .iter()
            .find(|person| person.who.p == p)
            .map(|person| &person.out)
    }

    /// The page behind a number.
    fn page(&self, p: u32) -> Option<String> {
        self.people
            .iter()
            .find(|person| person.who.p == p)
            .map(|person| person.who.page.clone())
    }

    fn let_go_of(&mut self, p: u32) {
        let windows: Vec<String> = self
            .held
            .iter()
            .filter(|(_, by)| **by == p)
            .map(|(w, _)| w.clone())
            .collect();
        for w in windows {
            self.held.remove(&w);
            self.tell(To::Others(p), None, &json!({"t": "drop", "p": p, "w": w}));
        }
    }

    /// Room for one more text: the ones touched longest ago give way.
    fn make_room(&mut self, units: usize) {
        let mut total: usize = self.texts.values().map(|s| s.text.len()).sum();
        while !self.texts.is_empty()
            && (self.texts.len() >= MAX_TEXTS || total + units > MAX_TEXTS_UNITS)
        {
            let oldest = self
                .texts
                .iter()
                // Those that are saved first.
                .min_by_key(|(_, shared)| (!shared.saved, shared.touched))
                .map(|(key, _)| key.clone());
            let Some(gone) = oldest.and_then(|key| self.texts.remove(&key)) else {
                break;
            };
            total -= gone.text.len();
        }
    }
}

impl Room {
    fn new() -> Self {
        Self {
            inside: Mutex::new(Inside::default()),
        }
    }

    pub fn people(&self) -> Vec<Who> {
        lock(&self.inside)
            .people
            .iter()
            .map(|person| person.who.clone())
            .collect()
    }

    /// A page connects (a page that was connected already starts anew).
    fn enter(&self, arrival: Arrival) -> Option<(u32, Arc<Outbox>)> {
        let mut inside = lock(&self.inside);
        let known = inside
            .people
            .iter()
            .find(|person| person.who.page == arrival.page)
            .map(|person| (person.who.p, person.session == arrival.session));
        match known {
            Some((p, true)) => self.remove(&mut inside, p),
            // A page is its own browser's: nobody else comes in its place.
            Some((_, false)) => return None,
            None => {}
        }
        if inside.people.len() >= MAX_PEOPLE {
            return None;
        }
        let taken = |color: u8| inside.people.iter().any(|person| person.who.color == color);
        let color = arrival
            .color
            .filter(|color| *color < COLORS && !taken(*color))
            .or_else(|| (0..COLORS).find(|color| !taken(*color)))
            .unwrap_or((inside.next % u32::from(COLORS)) as u8);
        let same_browser = inside
            .people
            .iter()
            .find(|person| person.session == arrival.session)
            .map(|person| person.who.browser);
        let browser = same_browser.unwrap_or_else(|| {
            inside.browsers += 1;
            inside.browsers
        });
        inside.next += 1;
        let who = Who {
            p: inside.next,
            page: arrival.page,
            name: arrival.name,
            device: arrival.device,
            color,
            visible: arrival.visible,
            focus: None,
            follow: None,
            browser,
            visit: arrival.visitor.as_ref().map(|scope| scope.visit.clone()),
            size: arrival.size,
            bar: Vec::new(),
        };
        let out = Arc::new(Outbox::default());
        inside.tell_who(To::Everyone, &who);
        inside.people.push(Person {
            who: who.clone(),
            session: arrival.session,
            out: out.clone(),
            visitor: arrival.visitor,
            closed: HashSet::new(),
            seen: HashSet::new(),
        });
        Some((who.p, out))
    }

    fn remove(&self, inside: &mut Inside, p: u32) {
        let Some(at) = inside.people.iter().position(|person| person.who.p == p) else {
            return;
        };
        inside.let_go_of(p);
        let person = inside.people.remove(at);
        person.out.close();
        inside.tell(To::Everyone, None, &json!({"t": "gone", "p": p}));
    }

    /// A page tells something new about itself.
    pub fn update(&self, p: u32, update: Update) {
        let mut inside = lock(&self.inside);
        let Some(person) = inside.people.iter_mut().find(|person| person.who.p == p) else {
            return;
        };
        let who = &mut person.who;
        if let Some(name) = update.name {
            who.name = name;
        }
        if let Some(visible) = update.visible {
            who.visible = visible;
        }
        if let Some(focus) = update.focus {
            who.focus = focus;
        }
        if let Some(follow) = update.follow {
            who.follow = follow;
        }
        if update.size.is_some() {
            who.size = update.size;
        }
        if let Some(bar) = update.bar {
            who.bar = bar;
        }
        let who = who.clone();
        if !who.visible {
            inside.let_go_of(p);
        }
        inside.tell_who(To::Others(p), &who);
    }

    pub fn point(&self, p: u32, at: &Pointer) {
        lock(&self.inside).tell(
            To::Watching(p),
            Some(Slot::Pointer(p)),
            &json!({"t": "at", "p": p, "at": at}),
        );
    }

    /// An AI program uses the page somebody has open: its own pointer.
    pub fn hand(&self, p: u32, name: &str, at: Option<&Pointer>) {
        lock(&self.inside).tell(
            To::Watching(p),
            Some(Slot::Hand(p)),
            &json!({"t": "hand", "p": p, "name": name, "at": at}),
        );
    }

    /// The pointer left the page.
    pub fn stop_pointing(&self, p: u32) {
        lock(&self.inside).tell(
            To::Watching(p),
            Some(Slot::Pointer(p)),
            &json!({"t": "off", "p": p}),
        );
    }

    /// Somebody starts to drag or resize a window: the first one has it.
    pub fn grab(&self, p: u32, w: String) {
        let mut inside = lock(&self.inside);
        match inside.held.get(&w).copied() {
            Some(by) if by != p => {
                if let Some(out) = inside.out(p) {
                    out.say(&json!({"t": "held", "p": by, "w": w}));
                }
            }
            _ => {
                if inside.held.len() < 64 {
                    inside.held.insert(w.clone(), p);
                }
                inside.tell(To::Others(p), None, &json!({"t": "grab", "p": p, "w": w}));
            }
        }
    }

    pub fn moving(&self, p: u32, w: &str, frame: &Frame) {
        let inside = lock(&self.inside);
        if inside.held.get(w) == Some(&p) {
            inside.tell(
                To::Watching(p),
                Some(Slot::Window(w.into())),
                &json!({"t": "move", "p": p, "w": w, "r": frame.r, "s": frame.s}),
            );
        }
    }

    pub fn let_go(&self, p: u32, w: &str) {
        let mut inside = lock(&self.inside);
        if inside.held.get(w) == Some(&p) {
            inside.held.remove(w);
            inside.tell(To::Others(p), None, &json!({"t": "drop", "p": p, "w": w}));
        }
    }

    /// The field somebody types in (none: no longer).
    pub fn typing(&self, p: u32, k: Option<&str>) {
        lock(&self.inside).tell(
            To::Watching(p),
            Some(Slot::Field(p)),
            &json!({"t": "in", "p": p, "k": k}),
        );
    }

    /// A few words beside somebody's pointer.
    pub fn speak(&self, p: u32, text: &str) {
        lock(&self.inside).tell(
            To::Watching(p),
            None,
            &json!({"t": "say", "p": p, "text": text}),
        );
    }

    /// Words typed in the text `k`.
    pub fn edit(&self, p: u32, k: &str, words: Words) {
        let mut guard = lock(&self.inside);
        let inside = &mut *guard;
        let Some(page) = inside.page(p) else { return };
        let Words {
            n,
            mut base,
            edits,
            start,
            of,
            has: brought,
            file,
        } = words;
        let mut fresh = None;
        if base.is_none() {
            let known = inside.texts.get(k);
            // (One that was a change of an older file gives way: the pages
            // that have words in it put them into this one.)
            let begins = known.is_none_or(|text| text.of < of);
            if begins {
                let version = inside.next_version;
                let text = start.as_deref().and_then(|s| SharedText::since(s, version));
                let Some(text) = text else {
                    Self::whole(inside, p, k, n);
                    return;
                };
                // What was saved of it is in the file that this one begins with.
                let old = inside.texts.remove(k).filter(|old| old.saved);
                let has = old.map(|old| old.has);
                inside.make_room(text.len());
                let shared = Shared {
                    text,
                    of,
                    saved: false,
                    touched: Instant::now(),
                    has: has.unwrap_or_default(),
                };
                inside.texts.insert(k.to_string(), shared);
            }
            // Somebody else began it: this page puts its words into that,
            // unless it is just what this page has.
            let same = begins
                || inside
                    .texts
                    .get(k)
                    .is_some_and(|text| text.saved && start == Some(text.text.text()));
            if !same {
                Self::whole(inside, p, k, n);
                return;
            }
            fresh = start;
            base = inside.texts.get(k).map(|text| text.text.version());
        } else if inside.texts.get(k).is_some_and(|text| {
            // Words of others that the text lacked, and has by now: another
            // page brought them first, or the file they are in.
            let known = |page: &str| {
                text.has
                    .iter()
                    .find(|(p, _)| p == page)
                    .map_or(0, |(_, n)| *n)
            };
            let last = known(FILE).max(u64::try_from(text.of).unwrap_or(0));
            let has = |(page, n): &(String, u64)| known(page) >= *n || (page == FILE && last >= *n);
            brought.iter().any(has) || (file > 0 && file <= last)
        }) {
            Self::whole(inside, p, k, n);
            return;
        }
        let (Some(shared), Some(base)) = (inside.texts.get_mut(k), base) else {
            Self::whole(inside, p, k, n);
            return;
        };
        shared.touched = Instant::now();
        match shared.text.edit(p, base, edits) {
            Ok((version, made)) => {
                shared.saved = false;
                for (other, n) in &brought {
                    add(&mut shared.has, other, *n);
                }
                if file > 0 {
                    add(&mut shared.has, FILE, file);
                }
                add(&mut shared.has, &page, n);
                let mut news = json!({"t": "text", "p": p, "page": page, "n": n, "k": k, "v": version,
                                      "edits": made});
                let mut typed = json!({"t": "typed", "k": k, "n": n, "v": version});
                if let Some(start) = &fresh {
                    news["start"] = json!(start);
                    news["of"] = json!(shared.of);
                    news["has"] = json!(shared.has);
                    typed["has"] = json!(shared.has);
                } else if !brought.is_empty() {
                    news["has"] = json!(brought);
                }
                inside.next_version = inside.next_version.max(version + 1);
                inside.tell(To::Others(p), None, &news);
                if let Some(out) = inside.out(p) {
                    out.say(&typed);
                }
            }
            Err(Refused::Stale | Refused::TooLong) => Self::whole(inside, p, k, n),
        }
    }

    /// Whether the page is still in the room by this number.
    pub fn is_here(&self, p: u32) -> bool {
        lock(&self.inside).out(p).is_some()
    }

    /// A page asks for the whole text `k`; `n` is its number of the question.
    pub fn read(&self, p: u32, k: &str, n: u64) {
        Self::whole(&lock(&self.inside), p, k, n);
    }

    fn whole(inside: &Inside, p: u32, k: &str, n: u64) {
        let Some(out) = inside.out(p) else { return };
        match inside.texts.get(k) {
            Some(shared) => out.say(
                &json!({"t": "whole", "k": k, "n": n, "v": shared.text.version(),
                                            "text": shared.text.text(), "of": shared.of,
                                            "saved": shared.saved, "has": shared.has}),
            ),
            None => out.say(&json!({"t": "whole", "k": k, "n": n, "v": null})),
        }
    }

    /// The changes of the text `k` are given up: everybody goes back to what
    /// it was before them. (The page that says so hears it too: what others
    /// typed before that goes with them.)
    pub fn give_up(&self, p: u32, k: &str) {
        let mut inside = lock(&self.inside);
        inside.texts.remove(k);
        inside.tell(To::Everyone, None, &json!({"t": "forget", "p": p, "k": k}));
    }

    /// The text `k` was saved as it was at `version`, at the time `of`; when
    /// somebody typed since, the rest is a change of that. The others hear
    /// it: only here is it known that the file has their words. Without a
    /// version it goes on under another name.
    pub fn end(&self, p: u32, k: &str, version: Option<u64>, of: i64) {
        let mut inside = lock(&self.inside);
        let Some(version) = version else {
            inside.texts.remove(k);
            return;
        };
        let Some(shared) = inside.texts.get_mut(k) else {
            return;
        };
        if of < shared.of {
            return; // A page that is slow to hear of a later one.
        }
        let news = shared.of != of;
        shared.of = of;
        shared.saved = version == shared.text.version();
        if news {
            inside.tell(
                To::Others(p),
                None,
                &json!({"t": "saved", "k": k, "of": of}),
            );
        }
    }

    /// Texts of windows that are closed are gone.
    fn forget(&self, windows: &[String]) {
        if windows.is_empty() {
            return;
        }
        let mut inside = lock(&self.inside);
        inside.texts.retain(|k, _| {
            !windows.iter().any(|w| {
                k.strip_prefix(w.as_str())
                    .is_some_and(|k| k.starts_with('/'))
            })
        });
        for w in windows {
            inside.held.remove(w);
        }
    }

    /// Everybody gets the whole session.
    fn tell_session(&self, version: i64, session: &DesktopSession) {
        let mut inside = lock(&self.inside);
        inside.close_windows(Some(session));
        inside.saw(Some(session));
        for person in &inside.people {
            let own = person
                .visitor
                .as_ref()
                .and_then(|scope| closed::session_for(Some(session), scope));
            let session = own.as_ref().unwrap_or(session);
            let message = json!({"t": "all", "v": version, "session": session});
            person.out.push(None, message.to_string().into());
        }
    }

    /// What this window is to a page.
    pub fn sight(&self, p: u32, window: &str) -> Sight {
        let inside = lock(&self.inside);
        match inside.people.iter().find(|person| person.who.p == p) {
            Some(person) if !person.is_limited() && person.closed.contains(window) => Sight::Closed,
            Some(person) if !person.is_shut(window) => Sight::Open,
            Some(person) if !person.closed.contains(window) => Sight::Unknown,
            _ => Sight::Closed,
        }
    }
}

// ----------------------------------------------- the session, and all rooms

/// The account's desktop session while it is used.
#[derive(Default)]
struct Doc {
    loaded: bool,
    session: Option<DesktopSession>,
    /// `updatedAt` of the session (`None`: the account never saved one).
    version: Option<i64>,
    unsaved: bool,
    /// Somebody is on the way to write it.
    saving: bool,
}

impl Doc {
    async fn load(&mut self, db: &SqlitePool, user_id: i64) -> AppResult<()> {
        if self.loaded {
            return Ok(());
        }
        let row = sqlx::query("SELECT state, updated_at FROM desktop_sessions WHERE user_id = ?")
            .bind(user_id)
            .fetch_optional(db)
            .await?;
        if let Some(row) = row {
            // A session saved by another version that this one cannot read
            // starts the desktop empty instead of failing it.
            self.session = serde_json::from_str::<DesktopSession>(&row.get::<String, _>("state"))
                .ok()
                .filter(|session| session.validate().is_ok());
            self.version = Some(row.get("updated_at"));
        }
        self.loaded = true;
        Ok(())
    }

    /// The version only grows, even for two changes in the same millisecond,
    /// so pages can tell which of two sessions is newer.
    fn put(&mut self, session: DesktopSession) -> i64 {
        let version = db::now_ms().max(self.version.map_or(0, |v| v + 1));
        self.session = Some(session);
        self.version = Some(version);
        self.unsaved = true;
        version
    }

    /// What is to be written, if anything is.
    fn take_unsaved(&mut self) -> Option<(DesktopSession, i64)> {
        if !std::mem::take(&mut self.unsaved) {
            return None;
        }
        Some((self.session.clone()?, self.version?))
    }
}

async fn write(
    db: &SqlitePool,
    user_id: i64,
    session: &DesktopSession,
    version: i64,
) -> AppResult<()> {
    let raw = serde_json::to_string(session)
        .map_err(|e| AppError::internal(format!("cannot store the desktop session: {e}")))?;
    // Two writers may finish in either order: the newer session stays.
    sqlx::query(
        "INSERT INTO desktop_sessions (user_id, state, updated_at) VALUES (?, ?, ?)
         ON CONFLICT(user_id) DO UPDATE SET state = excluded.state,
             updated_at = excluded.updated_at
         WHERE excluded.updated_at > desktop_sessions.updated_at",
    )
    .bind(user_id)
    .bind(raw)
    .bind(version)
    .execute(db)
    .await?;
    Ok(())
}

/// What a page's changes led to.
#[derive(Debug, Clone)]
pub struct Changed {
    /// The session's version now, and before.
    pub version: i64,
    pub before: Option<i64>,
    pub session: DesktopSession,
}

type Shelf = Mutex<HashMap<i64, Arc<Turn<Doc>>>>;

/// The accounts' rooms and the sessions in use.
#[derive(Default)]
pub struct Together {
    rooms: Mutex<HashMap<i64, Arc<Room>>>,
    docs: Shelf,
    /// The Terminal's shells, each on all the pages that show it.
    pub shells: shells::Shells,
}

/// The session of an account, off the shelf while this lives.
struct Held<'a> {
    shelf: &'a Shelf,
    user_id: i64,
    doc: Arc<Turn<Doc>>,
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let mut shelf = lock(self.shelf);
        // Only the shelf and this one know it: nobody works on it now.
        if Arc::strong_count(&self.doc) <= 2 {
            shelf.remove(&self.user_id);
        }
    }
}

/// A page's place in its account's room, until this is dropped.
pub struct Seat {
    together: Arc<Together>,
    user_id: i64,
    pub room: Arc<Room>,
    /// The page's number in the room.
    pub p: u32,
    pub out: Arc<Outbox>,
    /// Somebody who visits this desktop.
    visitor: Option<Scope>,
    /// The session stays off the shelf while somebody is in the room.
    doc: Arc<Turn<Doc>>,
}

impl Drop for Seat {
    fn drop(&mut self) {
        {
            let mut rooms = lock(&self.together.rooms);
            let mut inside = lock(&self.room.inside);
            // A page that connected anew has another number.
            self.room.remove(&mut inside, self.p);
            if inside.people.is_empty() {
                rooms.remove(&self.user_id);
            }
        }
        let mut shelf = lock(&self.together.docs);
        if Arc::strong_count(&self.doc) <= 2 {
            shelf.remove(&self.user_id);
        }
    }
}

impl Together {
    fn hold(&self, user_id: i64) -> Held<'_> {
        Held {
            shelf: &self.docs,
            user_id,
            doc: lock(&self.docs).entry(user_id).or_default().clone(),
        }
    }

    fn room(&self, user_id: i64) -> Option<Arc<Room>> {
        lock(&self.rooms).get(&user_id).cloned()
    }

    /// The account's session and its version.
    pub async fn session(
        &self,
        db: &SqlitePool,
        user_id: i64,
    ) -> AppResult<(Option<DesktopSession>, Option<i64>)> {
        let held = self.hold(user_id);
        let mut doc = held.doc.lock().await;
        doc.load(db, user_id).await?;
        Ok((doc.session.clone(), doc.version))
    }

    /// Put a page's changes into the account's session, and write it.
    pub async fn change(
        &self,
        state: &AppState,
        user_id: i64,
        origin: Option<&str>,
        visitor: Option<&Scope>,
        changes: &SessionChanges,
    ) -> AppResult<Changed> {
        let held = self.hold(user_id);
        let mut doc = held.doc.lock().await;
        doc.load(&state.db, user_id).await?;
        let own = visitor.map(|scope| closed::changes_from(changes, doc.session.as_ref(), scope));
        let changes = own.as_ref().unwrap_or(changes);
        let session = changes
            .merged(doc.session.as_ref())
            .map_err(AppError::bad_request)?;
        let before = doc.version;
        let version = doc.put(session.clone());
        write(&state.db, user_id, &session, version).await?;
        doc.unsaved = false;
        if let Some(room) = self.room(user_id) {
            room.forget(&changes.closed);
            let news = json!({"t": "set", "b": before, "v": version, "page": origin});
            lock(&room.inside).tell_changes(To::Everyone, news, changes, &session);
        }
        publish(state, user_id, &session, version, origin);
        Ok(Changed {
            version,
            before,
            session,
        })
    }

    /// Replace the account's session with what `next` makes of it (`None`:
    /// it stays), and write it: the new version.
    pub async fn replace(
        &self,
        state: &AppState,
        user_id: i64,
        origin: Option<&str>,
        next: impl FnOnce(Option<&DesktopSession>) -> Option<DesktopSession>,
    ) -> AppResult<Option<i64>> {
        let held = self.hold(user_id);
        let mut doc = held.doc.lock().await;
        doc.load(&state.db, user_id).await?;
        let Some(session) = next(doc.session.as_ref()) else {
            return Ok(None);
        };
        session.validate().map_err(AppError::bad_request)?;
        let version = doc.put(session.clone());
        write(&state.db, user_id, &session, version).await?;
        doc.unsaved = false;
        if let Some(room) = self.room(user_id) {
            room.tell_session(version, &session);
        }
        publish(state, user_id, &session, version, origin);
        Ok(Some(version))
    }

    /// A page of the account connects (`None`: the room is full).
    pub fn enter(self: &Arc<Self>, user_id: i64, arrival: Arrival) -> Option<Seat> {
        let doc = lock(&self.docs).entry(user_id).or_default().clone();
        let visitor = arrival.visitor.clone();
        let mut rooms = lock(&self.rooms);
        let room = rooms
            .entry(user_id)
            .or_insert_with(|| Arc::new(Room::new()))
            .clone();
        let entered = room.enter(arrival);
        drop(rooms);
        let (p, out) = entered?;
        Some(Seat {
            together: self.clone(),
            user_id,
            room,
            p,
            out,
            visitor,
            doc,
        })
    }

    /// Whether this page is in the room with this sign-in.
    pub fn is_page_of(&self, user_id: i64, page: &str, session: &str) -> bool {
        self.room(user_id).is_some_and(|room| {
            let inside = lock(&room.inside);
            let mut people = inside.people.iter();
            people.any(|person| person.who.page == page && person.session == session)
        })
    }

    /// Pages of the account in its room.
    pub fn connected(&self, user_id: i64) -> usize {
        self.room(user_id)
            .map_or(0, |room| lock(&room.inside).people.len())
    }

    /// Write every session that has changes (RAST stops).
    pub async fn flush(&self, db: &SqlitePool) {
        let docs: Vec<(i64, Arc<Turn<Doc>>)> = lock(&self.docs)
            .iter()
            .map(|(user_id, doc)| (*user_id, doc.clone()))
            .collect();
        for (user_id, doc) in docs {
            let unsaved = doc.lock().await.take_unsaved();
            if let Some((session, version)) = unsaved {
                if let Err(error) = write(db, user_id, &session, version).await {
                    tracing::warn!(user = user_id, %error, "could not keep the desktop session");
                }
            }
        }
    }
}

/// Tell the account's pages that are not connected.
fn publish(
    state: &AppState,
    user_id: i64,
    session: &DesktopSession,
    version: i64,
    origin: Option<&str>,
) {
    state.events.publish_user(
        SESSION_EVENT,
        user_id,
        json!({"session": session, "updatedAt": version, "origin": origin}),
    );
}

impl Seat {
    /// What this page needs to start: who is here, and the session when it
    /// is not at `version`.
    pub async fn hello(&self, db: &SqlitePool, version: Option<i64>) -> AppResult<()> {
        let mut doc = self.doc.lock().await;
        doc.load(db, self.user_id).await?;
        let mut hello = json!({"t": "hello", "you": self.p, "people": self.room.people(),
                               "v": doc.version});
        // (A visitor's page always gets it: what it had may be another's.)
        if doc.version != version || self.visitor.is_some() {
            hello["session"] = self.session_of(&doc);
        }
        if self.visitor.is_some() {
            let mut inside = lock(&self.room.inside);
            inside.close_windows(doc.session.as_ref());
            inside.saw(doc.session.as_ref());
            if let Some(me) = inside.people.iter().find(|person| person.who.p == self.p) {
                let people = inside.people.iter().map(|person| me.hears_of(&person.who));
                hello["people"] = json!(people.collect::<Vec<_>>());
            }
        }
        let held: Vec<(String, u32)> = {
            let inside = lock(&self.room.inside);
            let me = inside.people.iter().find(|person| person.who.p == self.p);
            let held = inside.held.iter();
            held.filter(|(w, _)| me.is_none_or(|me| !me.is_shut(w)))
                .map(|(w, p)| (w.clone(), *p))
                .collect()
        };
        hello["held"] = json!(held);
        // Said while the session is held: every change after it comes after.
        self.out.say(&hello);
        Ok(())
    }

    /// Put this page's changes into the session: the others see them at
    /// once, and they are written soon.
    pub async fn change(&self, state: &AppState, id: u32, changes: &SessionChanges) {
        let mut doc = self.doc.lock().await;
        let loaded = doc.load(&state.db, self.user_id).await;
        let own = self
            .visitor
            .as_ref()
            .map(|scope| closed::changes_from(changes, doc.session.as_ref(), scope));
        let left_out = own
            .as_ref()
            .is_some_and(|own| own.windows.len() < changes.windows.len());
        let changes = own.as_ref().unwrap_or(changes);
        let merged = match loaded {
            Ok(()) => changes.merged(doc.session.as_ref()),
            Err(error) => Err(error.public_message()),
        };
        let before = doc.version;
        match merged {
            Ok(session) => {
                let version = doc.put(session);
                self.room.forget(&changes.closed);
                if let Some(session) = &doc.session {
                    let news = json!({"t": "set", "p": self.p, "b": before, "v": version});
                    let mut inside = lock(&self.room.inside);
                    inside.tell_changes(To::Others(self.p), news, changes, session);
                }
                self.out
                    .say(&json!({"t": "ok", "id": id, "b": before, "v": version}));
                if left_out {
                    // The visitor's page shows windows that nobody else has.
                    let session = self.session_of(&doc);
                    self.out
                        .say(&json!({"t": "all", "v": version, "session": session}));
                }
                self.save_soon(state, &mut doc);
            }
            // The page goes back to what the others have.
            Err(error) => self.out.say(
                &json!({"t": "no", "id": id, "error": error, "v": before, "session": self.session_of(&doc)}),
            ),
        }
    }

    /// The session as this page gets it.
    fn session_of(&self, doc: &Doc) -> Value {
        match &self.visitor {
            Some(scope) => json!(closed::session_for(doc.session.as_ref(), scope)),
            None => json!(doc.session),
        }
    }

    /// Send this page the whole session (it missed something).
    pub async fn all(&self, db: &SqlitePool) {
        let mut doc = self.doc.lock().await;
        if doc.load(db, self.user_id).await.is_ok() {
            self.out
                .say(&json!({"t": "all", "v": doc.version, "session": self.session_of(&doc)}));
        }
    }

    fn save_soon(&self, state: &AppState, doc: &mut Doc) {
        if std::mem::replace(&mut doc.saving, true) {
            return;
        }
        let (user_id, state) = (self.user_id, state.clone());
        let together = self.together.clone();
        let cell = self.doc.clone();
        tokio::spawn(async move {
            // (While this goes on, the session stays on the shelf.)
            let mut failed = 0;
            loop {
                let wait = if failed == 0 { SAVE_AFTER } else { SAVE_AGAIN };
                tokio::time::sleep(wait).await;
                let unsaved = {
                    let mut doc = cell.lock().await;
                    let unsaved = doc.take_unsaved();
                    doc.saving = unsaved.is_some();
                    unsaved
                };
                let Some((session, version)) = unsaved else {
                    break;
                };
                if let Err(error) = write(&state.db, user_id, &session, version).await {
                    failed += 1;
                    tracing::warn!(user = user_id, %error, failed, "could not keep the desktop session");
                    let mut doc = cell.lock().await;
                    doc.unsaved = true;
                    if failed == SAVE_TRIES {
                        doc.saving = false;
                        break;
                    }
                    continue;
                }
                failed = 0;
                if state.desk.open_pages(user_id) > together.connected(user_id) {
                    publish(&state, user_id, &session, version, None);
                }
            }
            let mut shelf = lock(&together.docs);
            if Arc::strong_count(&cell) <= 2 {
                shelf.remove(&user_id);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arrival(page: &str) -> Arrival {
        Arrival {
            page: page.into(),
            session: format!("s-{page}"),
            device: "Linux".into(),
            visible: true,
            ..Arrival::default()
        }
    }

    fn words(base: Option<u64>, splice: Splice, start: Option<&str>, of: i64) -> Words {
        Words {
            n: 1,
            base,
            edits: vec![splice],
            start: start.map(str::to_string),
            of,
            has: Vec::new(),
            file: 0,
        }
    }

    async fn heard(out: &Outbox) -> Vec<Value> {
        match tokio::time::timeout(Duration::from_millis(50), out.next()).await {
            Ok(Some(messages)) => messages
                .iter()
                .map(|m| serde_json::from_str(m.as_str()).unwrap())
                .collect(),
            _ => Vec::new(),
        }
    }

    fn kinds(messages: &[Value]) -> Vec<&str> {
        messages.iter().map(|m| m["t"].as_str().unwrap()).collect()
    }

    #[tokio::test]
    async fn only_the_newest_pointer_waits_for_a_slow_page() {
        let room = Room::new();
        let (a, _) = room.enter(arrival("p-a")).unwrap();
        let (_, slow) = room.enter(arrival("p-b")).unwrap();
        for x in 0..500 {
            room.point(
                a,
                &Pointer {
                    i: [f64::from(x), 1.0, 1600.0, 900.0],
                    ..Pointer::default()
                },
            );
            if x == 250 {
                room.speak(a, "here");
            }
        }
        let got = heard(&slow).await;
        assert_eq!(kinds(&got), ["say", "at"], "in the order they were made");
        assert_eq!(got[1]["at"]["i"][0], 499.0);
        assert_eq!(got[1]["p"], a);
        assert!(got[1]["at"].get("w").is_none());
    }

    #[tokio::test]
    async fn a_window_belongs_to_whoever_took_it_first() {
        let room = Room::new();
        let (a, out_a) = room.enter(arrival("p-a")).unwrap();
        let (b, out_b) = room.enter(arrival("p-b")).unwrap();
        heard(&out_a).await;
        room.grab(a, "w-1".into());
        room.grab(b, "w-1".into());
        let frame = |x: f64| Frame {
            r: Some([x, 0.0, 300.0, 200.0]),
            s: None,
        };
        room.moving(b, "w-1", &frame(9.0));
        room.moving(a, "w-1", &frame(5.0));
        room.moving(a, "w-1", &frame(6.0));
        let got = heard(&out_b).await;
        assert_eq!(kinds(&got), ["grab", "held", "move"]);
        assert_eq!(got[2]["r"][0], 6.0);
        assert!(
            heard(&out_a).await.is_empty(),
            "nothing from the second one"
        );
        room.let_go(b, "w-1");
        room.let_go(a, "w-1");
        assert_eq!(kinds(&heard(&out_b).await), ["drop"]);
        room.grab(b, "w-1".into());
        assert_eq!(kinds(&heard(&out_a).await), ["grab"]);
        // Going away lets go of it.
        room.update(
            b,
            Update {
                visible: Some(false),
                ..Update::default()
            },
        );
        assert_eq!(kinds(&heard(&out_a).await), ["drop", "who"]);
    }

    #[tokio::test]
    async fn colors_and_browsers_tell_pages_apart() {
        let room = Room::new();
        let (a, _out_a) = room.enter(arrival("p-a")).unwrap();
        let mut same = arrival("p-b");
        same.session = "s-p-a".into();
        room.enter(same).unwrap();
        let mut wish = arrival("p-c");
        wish.color = Some(5);
        room.enter(wish).unwrap();
        let people = room.people();
        assert_eq!(
            people.iter().map(|w| w.color).collect::<Vec<_>>(),
            [0, 1, 5]
        );
        assert_eq!(people[0].browser, people[1].browser);
        assert_ne!(people[0].browser, people[2].browser);
        // The same page connects again: it is there once, with its color.
        let mut again = arrival("p-a");
        again.color = Some(0);
        let (second, _) = room.enter(again).unwrap();
        assert_ne!(second, a);
        let people = room.people();
        assert_eq!(people.len(), 3);
        assert_eq!(people[2].color, 0);
        // A full room says so.
        for i in 0..MAX_PEOPLE {
            room.enter(arrival(&format!("p-{i}")));
        }
        assert_eq!(room.people().len(), MAX_PEOPLE);
        assert!(room.enter(arrival("p-more")).is_none());
    }

    /// Somebody who visits hears nothing of a window that is closed to them.
    #[tokio::test]
    async fn a_visitor_hears_nothing_of_closed_windows() {
        let room = Room::new();
        let (a, _) = room.enter(arrival("p-a")).unwrap();
        let mut visits = arrival("p-b");
        visits.visitor = Some(Scope {
            visit: "v".into(),
            name: "Budi".into(),
            full: false,
            same: false,
            admin: true,
        });
        let (b, out) = room.enter(visits).unwrap();
        let window = |key: &str, app: &str| json!({"key": key, "appId": app, "state": "normal"});
        let session: DesktopSession = serde_json::from_value(json!({
            "version": 1, "windows": [window("w-cp", "controlpanel"), window("w-fs", "files")],
        }))
        .unwrap();
        room.tell_session(1, &session);
        assert_eq!(room.sight(b, "w-cp"), Sight::Closed);
        assert_eq!(room.sight(b, "w-fs"), Sight::Open);
        assert_eq!(room.sight(b, "w-new"), Sight::Unknown);
        assert_eq!(room.sight(a, "w-cp"), Sight::Open);
        let typed = Splice {
            at: 0,
            del: 0,
            ins: "R".into(),
        };
        for key in ["w-cp/input|Name|0", "w-fs/input|Name|0"] {
            room.edit(a, key, words(None, typed.clone(), Some(""), 0));
            room.typing(a, Some(key));
        }
        room.grab(a, "w-cp".into());
        let bar = json!({"focus": "w-cp", "bar": ["w-cp", "w-fs"], "size": [1512, 860.0]});
        room.update(a, serde_json::from_value(bar).unwrap());
        let got = heard(&out).await;
        assert_eq!(kinds(&got), ["all", "text", "in", "who"]);
        assert_eq!(got[0]["session"]["windows"].as_array().unwrap().len(), 1);
        assert_eq!(got[1]["k"], "w-fs/input|Name|0");
        let who = &got[3]["who"];
        assert!(who.get("focus").is_none());
        assert_eq!(
            (&who["bar"], &who["size"]),
            (&json!(["w-fs"]), &json!([1512.0, 860.0]))
        );
    }

    /// With all the account has, they see it all, and nothing of what they do
    /// in the window of the app that let them in counts.
    #[tokio::test]
    async fn a_visitor_with_all_the_account_has_hears_it_all() {
        let room = Room::new();
        let (a, _) = room.enter(arrival("p-a")).unwrap();
        let mut visits = arrival("p-b");
        visits.visitor = Some(Scope {
            visit: "v".into(),
            name: "Budi".into(),
            full: true,
            same: true,
            admin: true,
        });
        let (b, out) = room.enter(visits).unwrap();
        let window = |key: &str, app: &str| json!({"key": key, "appId": app, "state": "normal"});
        let session: DesktopSession = serde_json::from_value(json!({
            "version": 1, "windows": [window("w-rr", "remote"), window("w-cp", "controlpanel")],
        }))
        .unwrap();
        room.tell_session(1, &session);
        assert_eq!(room.sight(b, "w-rr"), Sight::Closed);
        assert_eq!(room.sight(b, "w-cp"), Sight::Open);
        assert_eq!(room.sight(b, "w-new"), Sight::Open);
        room.grab(a, "w-rr".into());
        room.typing(a, Some("w-rr/input|Password|0"));
        room.typing(a, Some("w-cp/path|/server/etc|0"));
        let got = heard(&out).await;
        assert_eq!(kinds(&got), ["all", "grab", "in"]);
        assert_eq!(got[0]["session"]["windows"].as_array().unwrap().len(), 2);
    }

    #[tokio::test]
    async fn hidden_pages_hear_what_lasts_only() {
        let room = Room::new();
        let (a, _) = room.enter(arrival("p-a")).unwrap();
        let mut hidden = arrival("p-b");
        hidden.visible = false;
        let (_, out) = room.enter(hidden).unwrap();
        room.point(a, &Pointer::default());
        room.typing(a, Some("w-1/input|Name|0"));
        room.edit(
            a,
            "w-1/input|Name|0",
            words(
                None,
                Splice {
                    at: 0,
                    del: 0,
                    ins: "R".into(),
                },
                Some(""),
                0,
            ),
        );
        let got = heard(&out).await;
        assert_eq!(kinds(&got), ["text"]);
        assert_eq!(got[0]["start"], "");
        assert_eq!(got[0]["edits"][0]["ins"], "R");
    }

    #[tokio::test]
    async fn two_who_start_one_text_share_it() {
        let room = Room::new();
        let (a, out_a) = room.enter(arrival("p-a")).unwrap();
        let (b, out_b) = room.enter(arrival("p-b")).unwrap();
        heard(&out_a).await;
        let typed = |at: usize, ins: &str| Splice {
            at,
            del: 0,
            ins: ins.into(),
        };
        let k = "w-1/textarea|Note|0";
        room.edit(a, k, words(None, typed(5, " there"), Some("Hello"), 0));
        // The other started at the same moment, without having heard.
        room.edit(b, k, words(None, typed(0, "> "), Some("Hello"), 0));
        let got = heard(&out_b).await;
        assert_eq!(kinds(&got), ["text", "whole"]);
        assert_eq!(got[1]["text"], "Hello there");
        assert_eq!(got[1]["v"], 1);
        room.edit(b, k, words(Some(1), typed(0, "> "), None, 0));
        let got = heard(&out_a).await;
        assert_eq!(kinds(&got), ["typed", "text"]);
        assert_eq!(got[1]["v"], 2);
        room.read(a, k, 3);
        assert_eq!(heard(&out_a).await[0]["text"], "> Hello there");
        // The window is closed: its texts are gone, others stay.
        room.edit(a, "w-10/x", words(None, typed(0, "stays"), Some(""), 0));
        room.forget(&["w-1".into()]);
        heard(&out_a).await;
        room.read(a, k, 3);
        room.read(a, "w-10/x", 3);
        let got = heard(&out_a).await;
        assert!(got[0]["v"].is_null());
        assert_eq!(got[1]["text"], "stays");
    }

    #[tokio::test]
    async fn a_saved_text_waits_for_who_has_an_older_file() {
        let room = Room::new();
        let (a, out_a) = room.enter(arrival("p-a")).unwrap();
        let (b, out_b) = room.enter(arrival("p-b")).unwrap();
        heard(&out_a).await;
        let typed = |ins: &str| Splice {
            at: 0,
            del: 0,
            ins: ins.into(),
        };
        let k = "w-1/+f:/a.txt";
        room.edit(a, k, words(None, typed("x"), Some("old"), 5));
        let got = heard(&out_b).await;
        assert_eq!(
            (&got[0]["start"], &got[0]["of"]),
            (&json!("old"), &json!(5))
        );
        // Saved as it is.
        room.end(a, k, Some(1), 6);
        assert_eq!(kinds(&heard(&out_b).await), ["saved"]);
        room.read(b, k, 3);
        let got = heard(&out_b).await;
        assert_eq!((&got[0]["saved"], &got[0]["of"]), (&json!(true), &json!(6)));
        // Words made for the file as it was before go into what was saved.
        room.edit(b, k, words(None, typed("b"), Some("old"), 5));
        let got = heard(&out_b).await;
        assert_eq!(kinds(&got), ["whole"]);
        assert_eq!(got[0]["text"], "xold");
        // It goes on, for a page that knows it and for one that has the file.
        room.edit(b, k, words(Some(1), typed("y"), None, 0));
        heard(&out_a).await;
        room.read(a, k, 3);
        assert_eq!(heard(&out_a).await[0]["saved"], false);
        room.end(a, k, Some(2), 7);
        room.edit(a, k, words(None, typed("z"), Some("yxold"), 7));
        let got = heard(&out_b).await;
        let last = got.last().unwrap();
        assert_eq!((&last["start"], &last["v"]), (&json!("yxold"), &json!(3)));
        // Saved while somebody typed: the rest is a change of that.
        room.end(a, k, Some(2), 8);
        heard(&out_b).await;
        room.read(b, k, 3);
        let got = heard(&out_b).await;
        assert_eq!(
            (&got[0]["text"], &got[0]["of"], &got[0]["saved"]),
            (&json!("zyxold"), &json!(8), &json!(false))
        );
        // A later file is another text, with versions of its own. Whose words
        // were saved is known in it too.
        room.end(a, k, Some(3), 9);
        heard(&out_b).await;
        room.edit(a, k, words(None, typed("n"), Some("new"), 10));
        let got = heard(&out_b).await;
        let has = got[0]["has"].as_array().unwrap();
        assert!(has.iter().any(|who| who[0] == "p-b"), "{has:?}");
        assert_eq!((&got[0]["start"], &got[0]["v"]), (&json!("new"), &json!(5)));
        room.edit(b, k, words(Some(3), typed("late"), None, 0));
        assert_eq!(kinds(&heard(&out_b).await), ["whole"]);
        // It goes on under another name: gone, and nobody has to do anything.
        room.end(a, k, None, 0);
        room.read(b, k, 3);
        assert!(heard(&out_b).await[0]["v"].is_null());
        room.end(a, k, Some(9), 9);
        // Given up: the others go back to the file too.
        room.edit(a, k, words(None, typed("z"), Some("yxold"), 7));
        heard(&out_a).await;
        heard(&out_b).await;
        room.give_up(a, k);
        let forget = json!({"t": "forget", "p": a, "k": k});
        assert_eq!(heard(&out_b).await, std::slice::from_ref(&forget));
        room.read(a, k, 8);
        let none = json!({"t": "whole", "k": k, "n": 8, "v": null});
        assert_eq!(heard(&out_a).await, [forget, none]);
    }

    #[tokio::test]
    async fn a_page_that_comes_back_hears_which_of_its_words_arrived() {
        let room = Room::new();
        let (a, out_a) = room.enter(arrival("p-a")).unwrap();
        let (b, out_b) = room.enter(arrival("p-b")).unwrap();
        let k = "w-1/textarea|Note|0";
        let mut one = words(None, Splice::default(), Some("Hello"), 0);
        one.n = 41;
        room.edit(a, k, one);
        heard(&out_a).await;
        // Its line breaks. What it said there last is not taken any more.
        let (again, out) = room.enter(arrival("p-a")).unwrap();
        assert!(!room.is_here(a) && room.is_here(again));
        room.edit(a, k, words(Some(1), Splice::default(), None, 0));
        room.read(again, k, 3);
        room.read(b, k, 3);
        let got = heard(&out).await;
        assert_eq!((&got[0]["v"], &got[0]["n"]), (&json!(1), &json!(3)));
        assert_eq!(got[0]["has"], json!([["p-a", 41]]));
        assert_eq!(heard(&out_b).await.last().unwrap()["has"], got[0]["has"]);
        // Pages that are gone for good are forgotten sometime.
        for i in 0..200 {
            let (p, _) = room.enter(arrival(&format!("p-{i}"))).unwrap();
            room.edit(p, k, words(Some(1), Splice::default(), None, 0));
            let mut inside = lock(&room.inside);
            room.remove(&mut inside, p);
        }
        let inside = lock(&room.inside);
        let has = &inside.texts[k].has;
        assert_eq!((has.len(), &*has[MAX_SEEN - 1].0), (MAX_SEEN, "p-199"));
    }

    /// A text begins again on a page that had heard less than others: they
    /// learn whose words it has, and bring theirs.
    #[tokio::test]
    async fn a_text_says_whose_words_it_has() {
        let typed = |ins: &str| Splice {
            at: 0,
            del: 0,
            ins: ins.into(),
        };
        let room = Room::new();
        let (a, out_a) = room.enter(arrival("p-a")).unwrap();
        let (b, out_b) = room.enter(arrival("p-b")).unwrap();
        let k = "w-1/+f:/a.txt";
        let mut again = words(None, typed("x"), Some("Hello"), 5);
        again.has = vec![("p-b".into(), 7), ("p-gone".into(), 3)];
        room.edit(a, k, again);
        let has = json!([["p-b", 7], ["p-gone", 3], ["p-a", 1]]);
        assert_eq!(heard(&out_a).await.last().unwrap()["has"], has);
        let news = heard(&out_b).await.pop().unwrap();
        assert_eq!(
            (&news["has"], &news["page"], &news["n"]),
            (&has, &json!("p-a"), &json!(1))
        );
        // Words that come later say whose they are, and no more.
        room.edit(
            b,
            k,
            Words {
                n: 8,
                ..words(Some(1), typed("y"), None, 5)
            },
        );
        let news = heard(&out_a).await.pop().unwrap();
        assert_eq!((&news["page"], &news["n"]), (&json!("p-b"), &json!(8)));
        assert!(news.get("has").is_none());
        assert!(heard(&out_b).await[0].get("has").is_none());
        // Words of a page that knew more; the same ones come in once.
        let mut more = words(Some(2), typed("z"), None, 5);
        more.has = vec![("p-gone".into(), 9)];
        room.edit(
            b,
            k,
            Words {
                n: 9,
                ..more.clone()
            },
        );
        let has = json!([["p-a", 1], ["p-gone", 9], ["p-b", 9]]);
        assert_eq!(heard(&out_a).await[0]["has"], json!([["p-gone", 9]]));
        room.edit(a, k, more);
        let whole = heard(&out_a).await.pop().unwrap();
        assert_eq!(
            (&whole["t"], &whole["text"]),
            (&json!("whole"), &json!("zyxHello"))
        );
        heard(&out_b).await;
        room.read(b, k, 9);
        assert_eq!(heard(&out_b).await[0]["has"], has);
        // Saved, and changed on: all of that is in the file, too.
        room.end(a, k, Some(3), 6);
        room.edit(
            a,
            k,
            Words {
                n: 4,
                ..words(None, typed("n"), Some("file"), 7)
            },
        );
        let has = json!([["p-gone", 9], ["p-b", 9], ["p-a", 4]]);
        assert_eq!(heard(&out_b).await.last().unwrap()["has"], has);
    }

    /// A page may say any numbers: nothing of that ends the server.
    #[tokio::test]
    async fn a_save_is_told_to_the_others_once_and_an_older_one_changes_nothing() {
        let typed = |ins: &str| Splice {
            at: 0,
            del: 0,
            ins: ins.into(),
        };
        let room = Room::new();
        let (a, out_a) = room.enter(arrival("p-a")).unwrap();
        let (b, out_b) = room.enter(arrival("p-b")).unwrap();
        let k = "w-1/+f:/notes.txt";
        room.edit(a, k, words(None, typed("new "), Some("old"), 5));
        heard(&out_a).await;
        heard(&out_b).await;
        room.end(a, k, Some(1), 6);
        // The other one read the file by then, and says the same.
        room.end(b, k, Some(1), 6);
        assert_eq!(
            heard(&out_b).await,
            [json!({"t": "saved", "k": k, "of": 6})]
        );
        // One that is slow to hear of it does not take it back.
        room.end(b, k, Some(0), 5);
        room.read(a, k, 1);
        let got = heard(&out_a).await;
        assert_eq!(kinds(&got), ["whole"]);
        assert_eq!((&got[0]["of"], &got[0]["saved"]), (&json!(6), &json!(true)));
    }

    #[tokio::test]
    async fn a_change_of_a_newer_file_takes_the_place_of_an_older_text() {
        let typed = |ins: &str| Splice {
            at: 0,
            del: 0,
            ins: ins.into(),
        };
        let room = Room::new();
        let (a, out_a) = room.enter(arrival("p-a")).unwrap();
        let (b, out_b) = room.enter(arrival("p-b")).unwrap();
        let k = "w-1/+f:/notes.txt";
        heard(&out_a).await;
        room.edit(a, k, words(None, typed("mine "), Some("file"), 5));
        heard(&out_b).await;
        // The other one was away, saved the file by itself, and typed on.
        room.edit(b, k, words(None, typed("on "), Some("later file"), 7));
        let got = heard(&out_a).await;
        assert_eq!(kinds(&got), ["typed", "text"]);
        assert_eq!(
            (&got[1]["start"], &got[1]["of"], &got[1]["has"]),
            (&json!("later file"), &json!(7), &json!([["p-b", 1]]))
        );
        // The first page puts its words into that. An older file changes nothing.
        let mut mine = words(got[1]["v"].as_u64(), typed("mine "), None, 0);
        mine.has = vec![("p-a".into(), 9)];
        room.edit(a, k, mine);
        room.edit(b, k, words(None, typed("x"), Some("file"), 6));
        let got = heard(&out_b).await;
        assert_eq!(kinds(&got[1..]), ["text", "whole"]);
        assert_eq!(got[2]["text"], "mine on later file");
    }

    #[tokio::test]
    async fn words_that_came_with_a_file_are_in_it_once() {
        let typed = |ins: &str| Splice {
            at: 0,
            del: 0,
            ins: ins.into(),
        };
        let room = Room::new();
        let (a, out_a) = room.enter(arrival("p-a")).unwrap();
        let k = "w-1/+f:/notes.txt";
        room.edit(a, k, words(None, typed("x"), Some("file"), 5));
        room.end(a, k, Some(1), 7);
        heard(&out_a).await;
        // By the file's name, or with all that was in it: it is a change of that already.
        for (has, file) in [
            (vec![("p-file".into(), 7)], 0),
            (vec![("p-c".into(), 3)], 7),
        ] {
            let mut again = words(Some(1), typed("x"), None, 0);
            (again.has, again.file) = (has, file);
            room.edit(a, k, again);
            let got = heard(&out_a).await;
            assert_eq!(
                (kinds(&got), &got[0]["text"]),
                (vec!["whole"], &json!("xfile"))
            );
        }
        // A later one is not: and it is known from then on.
        let mut more = words(Some(1), typed("y"), None, 0);
        (more.has, more.file) = (vec![("p-c".into(), 3)], 8);
        room.edit(a, k, more.clone());
        assert_eq!(kinds(&heard(&out_a).await), ["typed"]);
        (more.base, more.has) = (Some(2), vec![("p-file".into(), 8)]);
        room.edit(a, k, more);
        let got = heard(&out_a).await;
        assert_eq!(
            (kinds(&got), &got[0]["text"]),
            (vec!["whole"], &json!("yxfile"))
        );
    }

    /// A page brings a long stretch of somebody else's words, each with its
    /// number: the last one is known, however many there are.
    #[tokio::test]
    async fn the_last_number_of_a_long_stretch_is_kept() {
        let room = Room::new();
        let (a, out_a) = room.enter(arrival("p-a")).unwrap();
        let k = "w-1/+f:/notes.txt";
        let one = |at| Splice {
            at,
            del: 0,
            ins: "x".into(),
        };
        room.edit(a, k, words(None, one(0), Some(""), 5));
        let mut long = words(Some(1), one(1), None, 0);
        long.has = (1..=100).map(|n| ("p-old".into(), n)).collect();
        room.edit(a, k, long);
        room.read(a, k, 1);
        let got = heard(&out_a).await;
        assert_eq!(
            got.last().unwrap()["has"],
            json!([["p-old", 100], ["p-a", 1]])
        );
    }

    #[tokio::test]
    async fn no_numbers_a_page_says_stop_the_room() {
        use rand::{rngs::StdRng, Rng, SeedableRng};
        let mut rng = StdRng::seed_from_u64(11);
        let room = Room::new();
        let (a, _out_a) = room.enter(arrival("p-a")).unwrap();
        let (b, _out_b) = room.enter(arrival("p-b")).unwrap();
        let odd = [0, 1, 2, 5, 6, 1 << 20, 1 << 21, 1 << 31, 1 << 32, 1 << 63];
        for _ in 0..30_000 {
            let mut any = || match rng.random_range(0..4) {
                0 => u64::MAX - rng.random_range(0..4u64),
                1 => rng.random_range(0..12u64),
                _ => odd[rng.random_range(0..odd.len())],
            };
            let edits: Vec<_> = (0..any() % 3)
                .map(|_| {
                    json!({"at": any(), "del": any(),
                "ins": "a\u{1F600}b".repeat((any() % 3) as usize)})
                })
                .collect();
            let word = json!({"n": any(), "b": (any() % 3 > 0).then(&mut any), "edits": edits, "start": (any() % 2 > 0).then_some("Hello"),
                "has": vec![(["p-a", "p-x", ""][(any() % 3) as usize], any()); (any() % 60) as usize],
                "of": any() as i64});
            let (p, v, of) = (if any() % 2 > 0 { a } else { b }, any(), any() as i64);
            let words: Words = serde_json::from_value(word).unwrap();
            room.edit(p, "w/x", words);
            if v % 7 == 0 {
                room.end(a, "w/x", Some(v), of);
            }
        }
        room.read(a, "w/x", 3);
    }

    #[tokio::test]
    async fn texts_have_an_end_together() {
        let room = Room::new();
        let (a, out) = room.enter(arrival("p-a")).unwrap();
        let big = "x".repeat(MAX_TEXTS_UNITS / 4);
        for i in 0..6 {
            room.edit(
                a,
                &format!("w-1/{i}"),
                words(None, Splice::default(), Some(&big), 0),
            );
        }
        assert!(lock(&room.inside).texts.len() <= 4);
        assert!(
            lock(&room.inside).texts.contains_key("w-1/5"),
            "the newest stays"
        );
        drop(out);
    }

    #[tokio::test]
    async fn a_page_far_behind_starts_again() {
        let out = Outbox::default();
        for i in 0..MAX_WAITING + 2 {
            out.say(&json!({"t": "say", "n": i}));
        }
        assert!(out.next().await.is_none());
    }

    #[tokio::test]
    async fn the_last_one_out_turns_off_the_light() {
        let together = Arc::new(Together::default());
        let a = together.enter(7, arrival("p-a")).unwrap();
        let b = together.enter(7, arrival("p-b")).unwrap();
        assert_eq!(together.connected(7), 2);
        assert_eq!(lock(&together.docs).len(), 1);
        drop(a);
        assert_eq!(together.connected(7), 1);
        assert_eq!(kinds(&heard(&b.out).await), ["gone"]);
        drop(b);
        assert_eq!(together.connected(7), 0);
        assert!(lock(&together.rooms).is_empty());
        assert!(lock(&together.docs).is_empty());
    }
}
