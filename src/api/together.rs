//! `GET /api/desktop/live`: the connection between the pages an account has
//! open at the same time (see [`crate::together`] for what they share).
//!
//! A page connects once it hears that another page of the account is open
//! (`pages` in the event stream's `hello`, then `desktop.pages` events), and
//! leaves when it is alone again. Messages are JSON objects named by `t`.
//!
//! The page starts with `start {csrf, page, version, name, device, color,
//! visible}` and gets `hello {you, people, v, held, session?}`: `session` when
//! the page's `version` is not the newest. From then on:
//!
//! | The page says | The others hear |
//! | --- | --- |
//! | `at {at}`, `off` | the same with `p`, the page's number: where it points |
//! | `grab {w}`, `move {w, r\|s}`, `drop {w}` | the same with `p`: a window on its way (`held {w, p}` when somebody else has it) |
//! | `set {id, changes}` | `set {p, b, v, changes}`; the page gets `ok {id, b, v}`, or `no {id, error, v, session}` |
//! | `text {k, n, b, edits, start?, of?, has?, file?}` | `text {p, page, n, k, v, edits, start?, of?, has?}`; the page gets `typed {k, n, v, has?}`, or `whole {k, n, v, text, of, saved, has}` when it has to put its words into that first |
//! | `whole {k, n}` | nothing; the page gets `whole {k, n, v, text, of, saved, has}` (`v` null: no such text) |
//! | `end {k, v?, of}` | `saved {k, of}`: the text was saved as it was at `v`, as the file of the time `of` (nothing when they heard so already, or when it goes on under another name, without `v`) |
//! | `forget {k}` | `forget {p, k}`, and the page hears it too: the changes of the text are given up, for everybody |
//! | `in {k}` | `in {p, k}`: the field it types in |
//! | `me {name?, visible?, focus?, follow?}` | `who {who}` |
//! | `say {text}` | `say {p, text}` |
//! | `all` | nothing; the page gets `all {v, session}` |
//! | `hi` | nothing: the answer to the server's `hi` |
//!
//! `n` numbers a page's questions about texts, and the answer has it too.
//! `has` says whose words are in a text, `[[page, n], …]` with the number of
//! each page's last ones: by it a page knows after a broken line whether its
//! words arrived, and what a text lacks that began again while it was away.
//! `p-file` stands there for words that came with a file, with its time as the
//! number, and `file` says that a text has all of such a file. One that is a
//! change of a newer file (`start` with a later `of`) takes the place of an
//! older one; the pages that have words in that bring them along.
//!
//! `gone {p}` says that a page left. `b` is the version a change came after:
//! a page that is at another one missed something and asks for `all`.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    http::HeaderMap,
    response::Response,
    routing::get,
    Router,
};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use crate::{
    api::{
        desktop::MAX_WINDOWS, desktop_requests::page_id, host_terminal::session_valid,
        terminal::same_origin,
    },
    auth::{csrf, AuthUser},
    error::{AppError, AppResult},
    state::AppState,
    together::{
        changes::SessionChanges,
        closed::{is_server_text, window_of},
        Arrival, Frame, Pointer, Room, Seat, Sight, Size, Update, Words, MAX_BROUGHT, PAGES_EVENT,
    },
};

/// How long a connection may take to say who it is.
const START_LIMIT: Duration = Duration::from_secs(10);
/// How often the sign-in behind a connection is checked, as the event
/// stream's is. (At once when the account or its sessions change.)
const SESSION_CHECK: Duration = Duration::from_secs(20);
/// How often the server says `hi`, so that nothing on the way takes the
/// connection for idle; a page silent for longer than [`SILENCE`] is gone.
const HI_EVERY: Duration = Duration::from_secs(25);
const SILENCE: Duration = Duration::from_secs(80);
/// How long one message may take to go out.
const SEND_LIMIT: Duration = Duration::from_secs(20);
/// The largest message: a long text a page starts to share.
const MAX_MESSAGE: usize = 8 * 1024 * 1024;
/// Messages taken from one page in a second; more wait.
const MAX_A_SECOND: u32 = 400;
/// A name of a person, a device, a window, a text; a few words said.
const MAX_LABEL: usize = 40;
const MAX_WINDOW: usize = 64;
const MAX_TEXT_KEY: usize = 1200;
const MAX_WORDS: usize = 280;
/// What waits for its window, and how long.
const MAX_EARLY: usize = 64;
const EARLY: Duration = Duration::from_secs(30);

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/desktop/live", get(connect))
}

/// Tell the account's pages that several are open: those not connected yet
/// connect.
pub fn announce_pages(state: &AppState, user_id: i64) {
    let open = state.desk.open_pages(user_id);
    if open > 1 && open > state.together.connected(user_id) {
        state
            .events
            .publish_user(PAGES_EVENT, user_id, json!({ "open": open }));
    }
}

/// GET /api/desktop/live — WebSocket upgrade.
async fn connect(
    State(state): State<AppState>,
    user: AuthUser,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> AppResult<Response> {
    if !same_origin(&headers, &state.config) {
        return Err(AppError::Forbidden(
            "desktops connect only from the RAST page itself",
        ));
    }
    Ok(upgrade
        .max_message_size(MAX_MESSAGE)
        .on_upgrade(move |socket| run(socket, state, user)))
}

#[derive(Debug, Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
enum Word {
    Start(Start),
    At {
        at: Pointer,
    },
    Off,
    /// An AI program uses this page: its name and its pointer (none: done).
    Hand {
        name: String,
        #[serde(default)]
        at: Option<Pointer>,
    },
    Grab {
        w: String,
    },
    Move {
        w: String,
        #[serde(flatten)]
        frame: Frame,
    },
    Drop {
        w: String,
    },
    Set {
        id: u32,
        changes: Box<SessionChanges>,
    },
    Text {
        k: String,
        #[serde(flatten)]
        words: Words,
    },
    Whole {
        k: String,
        #[serde(default)]
        n: u64,
    },
    End {
        k: String,
        #[serde(default)]
        v: Option<u64>,
        #[serde(default)]
        of: i64,
    },
    Forget {
        k: String,
    },
    In {
        #[serde(default)]
        k: Option<String>,
    },
    Me(Update),
    Say {
        text: String,
    },
    All,
    Hi,
}

impl Word {
    /// What the window or the file this is about is to a visitor.
    fn sight(&self, room: &Room, p: u32, limited: bool) -> Sight {
        match self {
            Self::Text { k, .. }
            | Self::Whole { k, .. }
            | Self::End { k, .. }
            | Self::Forget { k }
                if limited && is_server_text(k) =>
            {
                Sight::Closed
            }
            _ => self.window().map_or(Sight::Open, |w| room.sight(p, w)),
        }
    }

    /// Whether it still counts when its window is known later: what was typed.
    fn keeps(&self) -> bool {
        matches!(
            self,
            Self::Text { .. } | Self::Whole { .. } | Self::End { .. } | Self::Forget { .. }
        )
    }

    /// The window this is about.
    fn window(&self) -> Option<&str> {
        match self {
            Self::Grab { w } | Self::Move { w, .. } | Self::Drop { w } => Some(w),
            Self::At { at } | Self::Hand { at: Some(at), .. } => at.w.as_deref(),
            Self::Text { k, .. }
            | Self::Whole { k, .. }
            | Self::End { k, .. }
            | Self::Forget { k }
            | Self::In { k: Some(k) } => Some(window_of(k)),
            _ => None,
        }
    }
}

/// What a visitor typed in a window the session does not have yet: their page
/// sends the window a moment later. (Until then it may be a closed one.)
#[derive(Default)]
struct Early {
    words: VecDeque<(Word, usize, Instant)>,
    size: usize,
}

impl Early {
    fn keep(&mut self, word: Word, size: usize) {
        while let Some((_, _, since)) = self.words.front() {
            if since.elapsed() < EARLY {
                break;
            }
            self.next();
        }
        if self.words.len() < MAX_EARLY && self.size + size <= MAX_MESSAGE {
            self.size += size;
            self.words.push_back((word, size, Instant::now()));
        }
    }

    fn next(&mut self) -> Option<Word> {
        let (word, size, _) = self.words.pop_front()?;
        self.size -= size;
        Some(word)
    }

    /// Those whose window is known now, in their order.
    fn known(&mut self, room: &Room, p: u32) -> Vec<Word> {
        let mut known = Vec::new();
        for (word, size, since) in std::mem::take(&mut self.words) {
            // (Only those who are limited wait for a window.)
            match word.sight(room, p, true) {
                Sight::Unknown => self.words.push_back((word, size, since)),
                sight => {
                    self.size -= size;
                    if sight == Sight::Open {
                        known.push(word);
                    }
                }
            }
        }
        known
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Start {
    csrf: String,
    page: String,
    #[serde(default)]
    version: Option<i64>,
    #[serde(default)]
    name: String,
    #[serde(default)]
    device: String,
    #[serde(default)]
    color: Option<u8>,
    #[serde(default)]
    visible: bool,
    #[serde(default)]
    size: Option<Size>,
}

/// Something a person wrote that others see: one line, at most `max` long.
fn label(text: &str, max: usize) -> String {
    let line: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    line.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect::<String>()
        .trim_end()
        .to_string()
}

async fn close(mut socket: WebSocket, why: &str) {
    let _ = socket
        .send(Message::Text(
            json!({"t": "bye", "why": why}).to_string().into(),
        ))
        .await;
    let _ = socket.send(Message::Close(None)).await;
}

async fn run(mut socket: WebSocket, state: AppState, user: AuthUser) {
    let first = tokio::time::timeout(START_LIMIT, socket.recv()).await;
    let start = match first {
        Ok(Some(Ok(Message::Text(text)))) => match serde_json::from_str(text.as_str()) {
            Ok(Word::Start(start)) => start,
            _ => return close(socket, "start").await,
        },
        _ => return close(socket, "start").await,
    };
    if !csrf::verify_token(&start.csrf, &state.secrets, &user.session_id) || !page_id(&start.page) {
        return close(socket, "session").await;
    }
    let visit = user.visit.as_deref().cloned();
    let visitor = visit.is_some();
    let limited = user.is_limited();
    let arrival = Arrival {
        page: start.page,
        session: user.session_id.clone(),
        // A visitor goes by the name the account let in.
        name: match &visit {
            Some(visit) => visit.name.clone(),
            None => label(&start.name, MAX_LABEL),
        },
        device: label(&start.device, MAX_LABEL),
        color: start.color,
        visible: start.visible,
        size: start.size,
        visitor: visit,
    };
    let Some(seat) = state.together.enter(user.id, arrival) else {
        return close(socket, "full").await;
    };
    if let Err(error) = seat.hello(&state.db, start.version).await {
        tracing::warn!(user = user.id, %error, "could not read the desktop session");
        return close(socket, "session").await;
    }
    announce_pages(&state, user.id);

    let (mut sink, mut stream) = socket.split();
    let out = seat.out.clone();
    let mut sending = tokio::spawn(async move {
        while let Some(messages) = out.next().await {
            for message in messages {
                let sent =
                    tokio::time::timeout(SEND_LIMIT, sink.send(Message::Text(message))).await;
                if !matches!(sent, Ok(Ok(()))) {
                    return;
                }
            }
        }
        let _ = tokio::time::timeout(SEND_LIMIT, sink.send(Message::Close(None))).await;
    });

    let mut stopping = state.events.shutdown_receiver();
    let mut events = state.events.subscribe();
    let mut session_check = tokio::time::interval(SESSION_CHECK);
    session_check.tick().await;
    let mut hi = tokio::time::interval(HI_EVERY);
    hi.tick().await;
    let mut heard = Instant::now();
    let mut early = Early::default();
    let (mut second, mut taken) = (Instant::now(), 0u32);
    loop {
        tokio::select! {
            incoming = stream.next() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    heard = Instant::now();
                    if second.elapsed() >= Duration::from_secs(1) {
                        (second, taken) = (Instant::now(), 0);
                    }
                    taken += 1;
                    if taken > MAX_A_SECOND {
                        tokio::time::sleep(Duration::from_secs(1).saturating_sub(second.elapsed())).await;
                    }
                    match serde_json::from_str(text.as_str()) {
                        Ok(word) if visitor => {
                            let size = text.len();
                            take_from_visitor(&state, &seat, limited, &mut early, word, size).await
                        }
                        Ok(word) => take(&state, &seat, visitor, word).await,
                        // A newer page's word, or none: the rest goes on.
                        Err(error) => tracing::debug!(user = user.id, %error, "not a word of the live desktop"),
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => heard = Instant::now(),
            },
            _ = &mut sending => break,
            _ = hi.tick() => {
                if heard.elapsed() > SILENCE {
                    break;
                }
                seat.out.say(&json!({"t": "hi"}));
            }
            event = events.recv() => {
                let about_sessions = match event {
                    Ok(event) => {
                        super::events::RECHECK_KINDS.contains(&event.kind.as_str())
                            && event.scope.allows(user.id, user.is_admin())
                    }
                    Err(RecvError::Lagged(_)) => true,
                    Err(RecvError::Closed) => break,
                };
                if about_sessions && !session_valid(&state, &user).await {
                    break;
                }
            }
            _ = session_check.tick() => {
                if !session_valid(&state, &user).await {
                    break;
                }
            }
            _ = stopping.changed() => break,
        }
    }
    // Out of the room first, so that nothing more is put in the outbox.
    drop(seat);
    settle(sending).await;
}

/// Let the last messages go out. (A task that is done was waited for already,
/// and may be only once.)
async fn settle(mut sending: tokio::task::JoinHandle<()>) {
    if sending.is_finished() {
        return;
    }
    if tokio::time::timeout(Duration::from_secs(2), &mut sending)
        .await
        .is_err()
    {
        sending.abort();
    }
}

/// The same from somebody who visits: what concerns a window that is closed to
/// them does not count, and what they typed in a new one waits for it.
async fn take_from_visitor(
    state: &AppState,
    seat: &Seat,
    limited: bool,
    early: &mut Early,
    word: Word,
    size: usize,
) {
    for word in early.known(&seat.room, seat.p) {
        take(state, seat, true, word).await;
    }
    match word.sight(&seat.room, seat.p, limited) {
        Sight::Open => take(state, seat, true, word).await,
        Sight::Unknown if word.keeps() => early.keep(word, size),
        Sight::Unknown | Sight::Closed => return,
    }
    for word in early.known(&seat.room, seat.p) {
        take(state, seat, true, word).await;
    }
}

/// `visitor`: somebody who visits the account's desktop (`auth::visit`).
async fn take(state: &AppState, seat: &Seat, visitor: bool, word: Word) {
    let room = &seat.room;
    let p = seat.p;
    if !room.is_here(p) {
        // The page connected anew: what it said here last does not count.
        return;
    }
    let window = |w: &str| !w.is_empty() && w.len() <= MAX_WINDOW;
    let key = |k: &str| !k.is_empty() && k.len() <= MAX_TEXT_KEY;
    match word {
        Word::At { at } if at.is_valid() => room.point(p, &at),
        Word::Off => room.stop_pointing(p),
        // (The account's own pages: a visitor's hand is their own.)
        Word::Hand { name, at } if !visitor && at.as_ref().is_none_or(Pointer::is_valid) => {
            room.hand(p, &label(&name, MAX_LABEL), at.as_ref());
        }
        Word::Grab { w } if window(&w) => room.grab(p, w),
        Word::Move { w, frame } if window(&w) && frame.is_valid() => room.moving(p, &w, &frame),
        Word::Drop { w } if window(&w) => room.let_go(p, &w),
        Word::Set { id, changes } => seat.change(state, id, &changes).await,
        Word::Text { k, mut words } if key(&k) => {
            words.has.retain(|(page, _)| page_id(page));
            words.has.truncate(MAX_BROUGHT);
            room.edit(p, &k, words);
        }
        Word::Whole { k, n } if key(&k) => room.read(p, &k, n),
        Word::End { k, v, of } if key(&k) => room.end(p, &k, v, of),
        Word::Forget { k } if key(&k) => room.give_up(p, &k),
        Word::In { k } if k.as_deref().is_none_or(key) => room.typing(p, k.as_deref()),
        Word::Me(mut update) => {
            // (A visitor keeps the name the account let in.)
            update.name = update
                .name
                .filter(|_| !visitor)
                .map(|name| label(&name, MAX_LABEL));
            update.focus = update.focus.map(|w| w.filter(|w| window(w)));
            if let Some(bar) = &mut update.bar {
                bar.retain(|w| window(w));
                bar.truncate(MAX_WINDOWS);
            }
            room.update(p, update);
        }
        Word::Say { text } => {
            let text = label(&text, MAX_WORDS);
            if !text.is_empty() {
                room.speak(p, &text);
            }
        }
        Word::All => seat.all(&state.db).await,
        // Said once, or not valid.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_connection_whose_sending_ended_first_ends_quietly() {
        let mut sending = tokio::spawn(async {});
        tokio::select! { _ = &mut sending => {} }
        settle(sending).await;
        settle(tokio::spawn(async {})).await;
        let start = Instant::now();
        settle(tokio::spawn(std::future::pending())).await;
        assert!(start.elapsed() >= Duration::from_secs(2));
    }

    #[test]
    fn what_a_visitor_types_early_waits_within_limits() {
        let word = |k: &str| -> Word {
            serde_json::from_value(json!({"t": "whole", "k": k, "n": 1})).unwrap()
        };
        assert!(word("w/f").keeps());
        let mut early = Early::default();
        for _ in 0..MAX_EARLY + 5 {
            early.keep(word("w/f"), 10);
        }
        assert_eq!((early.words.len(), early.size), (MAX_EARLY, MAX_EARLY * 10));
        while early.next().is_some() {}
        early.keep(word("w/f"), MAX_MESSAGE);
        early.keep(word("w/f"), 1);
        assert_eq!((early.words.len(), early.size), (1, MAX_MESSAGE));
    }

    #[test]
    fn labels_are_one_short_line() {
        assert_eq!(label("  Rico \n of  Lufria ", 40), "Rico of Lufria");
        assert_eq!(label("ab cd", 3), "ab");
        assert_eq!(label("\u{1b}[31mred", 40), "[31mred");
        assert_eq!(label("ééé", 2), "éé");
    }

    #[test]
    fn words_are_read_as_pages_say_them() {
        let read = |json: &str| serde_json::from_str::<Word>(json);
        assert!(matches!(
            read(r#"{"t":"at","at":{"w":"w-1","i":[1,2,300,200],"e":"div.app","o":[1,1,10,10],"d":true}}"#),
            Ok(Word::At { at }) if at.is_valid() && at.d && !at.touch
        ));
        assert!(matches!(read(r#"{"t":"off"}"#), Ok(Word::Off)));
        assert!(matches!(
            read(r#"{"t":"move","w":"w-1","r":[1,2,3,4]}"#),
            Ok(Word::Move { frame, .. }) if frame.r == Some([1.0, 2.0, 3.0, 4.0]) && frame.s.is_none()
        ));
        assert!(matches!(
            read(r#"{"t":"text","k":"w-1/x","n":9,"b":4,"edits":[{"at":2,"ins":"hi"}],"has":[["p-1",3]],"file":7}"#),
            Ok(Word::Text { words: Words { n: 9, base: Some(4), edits, start: None, of: 0, has, file: 7 }, .. })
                if edits.len() == 1 && edits[0].at == 2 && edits[0].del == 0 && has == [("p-1".to_string(), 3)]
        ));
        assert!(matches!(
            read(r#"{"t":"me","focus":null,"visible":false}"#),
            Ok(Word::Me(update)) if update.focus == Some(None) && update.visible == Some(false)
                && update.follow.is_none()
        ));
        assert!(matches!(
            read(r#"{"t":"set","id":3,"changes":{"closed":["w-1"]}}"#),
            Ok(Word::Set { id: 3, changes }) if changes.closed == ["w-1"]
        ));
        assert!(read(r#"{"t":"dance"}"#).is_err());
        let far = Pointer {
            i: [f64::INFINITY, 0.0, 1.0, 1.0],
            ..Pointer::default()
        };
        assert!(!far.is_valid());
    }
}
