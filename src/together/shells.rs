//! One shell shown on several pages at once: a second device, somebody else
//! on the same desktop.
//!
//! The helper that runs the shells knows one viewer per shell. RAST is that
//! viewer: a hub per shell holds the connection and gives each page all of
//! its output, first what was shown lately. Every page may type. The shell
//! has the size of the page somebody typed in last (its lead); the others
//! are told that size and show it scaled.

use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
    },
    time::{Duration, Instant},
};

use axum::{body::Bytes, extract::ws::Message};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

use crate::{
    docker::exec::{read_frame, write_frame, Frame, MIN_ROWS},
    terminal::{HostSession, SessionInfo, TerminalError},
};

/// What a page that joins is shown of the output before.
const RECENT: usize = 256 * 1024;
/// Messages that may wait for one page, and keys for the shell.
const WAITING: usize = 64;
/// The page somebody types in may hold the shell's output up this long, as a
/// slow line does; the others get what they missed later.
const LEAD_WAITS: Duration = Duration::from_secs(10);
/// The same while others look at the shell too.
const LEAD_WAITS_BESIDE: Duration = Duration::from_secs(1);
/// How long a page on a slow line may take for what is left when a shell ends.
const LAST_WORDS: Duration = Duration::from_secs(30);
/// A page that joins sets the size when nobody typed for this long.
const LEAD_RESTS: Duration = Duration::from_secs(30);

/// Which shells a page is shown, and to whom they belong.
pub type ShellKey = (&'static str, i64, String);

/// Recent output, trimmed from the front.
#[derive(Default)]
struct Recent {
    bytes: VecDeque<u8>,
    trimmed: bool,
}

impl Recent {
    fn push(&mut self, data: &[u8]) {
        self.bytes.extend(data);
        if self.bytes.len() > RECENT {
            self.bytes.drain(..self.bytes.len() - RECENT);
            self.trimmed = true;
        }
    }

    /// From the first full line once trimmed: never from the middle of a
    /// character or an escape sequence.
    fn all(&mut self) -> Vec<u8> {
        let bytes = self.bytes.make_contiguous();
        let start = if self.trimmed {
            bytes.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1)
        } else {
            0
        };
        bytes[start..].to_vec()
    }
}

enum Word {
    /// (Answered once the page is in: a hub that ends meanwhile does not.)
    Join(Page, bool, oneshot::Sender<()>),
    Leave(u64),
    /// A page that fell behind took everything that waited for it.
    CaughtUp(u64),
}

/// What somebody does at a page: it waits when the shell does not take it.
pub enum Hand {
    Typed(Vec<u8>),
    Size((u16, u16)),
}

struct Page {
    p: u64,
    out: mpsc::Sender<Message>,
    /// The size its own window has room for.
    wants: (u16, u16),
    behind: Arc<AtomicBool>,
}

impl Page {
    fn say(&self, value: &Value) {
        let _ = self.out.try_send(Message::Text(value.to_string().into()));
    }
}

/// One page's part in a shell; the page leaves when this is dropped.
pub struct Viewer {
    p: u64,
    hub: Hub,
    out: mpsc::Receiver<Message>,
    behind: Arc<AtomicBool>,
}

impl Viewer {
    /// The next message for the page (none: the shell is over for it).
    pub async fn next(&mut self) -> Option<Message> {
        if self.out.is_empty() && self.behind.swap(false, Ordering::AcqRel) {
            let _ = self.hub.words.send(Word::CaughtUp(self.p));
        }
        self.out.recv().await
    }

    /// The page's hands, and the page: `next` goes on while one waits.
    pub fn hands(&self) -> (u64, mpsc::Sender<(u64, Hand)>) {
        (self.p, self.hub.hands.clone())
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        let _ = self.hub.words.send(Word::Leave(self.p));
    }
}

/// How a page looks at a shell when it joins.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub cols: u16,
    pub rows: u16,
    /// Somebody looks at the page now (not a tab in the background).
    pub visible: bool,
}

/// The way to the task that shows a shell.
#[derive(Clone)]
struct Hub {
    words: mpsc::UnboundedSender<Word>,
    hands: mpsc::Sender<(u64, Hand)>,
}

/// One shell's hub, once a page shows it.
type Place = Arc<tokio::sync::Mutex<Option<Hub>>>;

/// The shells that are shown on pages now.
#[derive(Default)]
pub struct Shells {
    hubs: Mutex<HashMap<ShellKey, Place>>,
    /// Held while a new shell of a person starts: another page may hear of it
    /// before it has its hub, and waits.
    starting: Mutex<HashMap<(&'static str, i64), Arc<tokio::sync::Mutex<()>>>>,
    next: AtomicU64,
}

impl Shells {
    fn gate(&self, mode: &'static str, user_id: i64) -> Arc<tokio::sync::Mutex<()>> {
        let mut gates = self.starting.lock().unwrap_or_else(PoisonError::into_inner);
        gates.retain(|_, gate| Arc::strong_count(gate) > 1);
        gates.entry((mode, user_id)).or_default().clone()
    }

    fn place(&self, key: &ShellKey) -> Place {
        let mut hubs = self.hubs.lock().unwrap_or_else(PoisonError::into_inner);
        // Shells nobody looks at any more.
        hubs.retain(|other, place| {
            let shown = |hub: &Option<Hub>| hub.as_ref().is_some_and(|h| !h.words.is_closed());
            other == key
                || Arc::strong_count(place) > 1
                || place.try_lock().map_or(true, |hub| shown(&hub))
        });
        hubs.entry(key.clone()).or_default().clone()
    }

    fn page(&self, look: Look, hub: &Hub) -> (Page, Viewer) {
        let p = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, out) = mpsc::channel(WAITING);
        let behind = Arc::new(AtomicBool::new(false));
        let page = Page {
            p,
            out: tx,
            wants: (look.cols, look.rows),
            behind: behind.clone(),
        };
        let viewer = Viewer {
            p,
            hub: hub.clone(),
            out,
            behind,
        };
        (page, viewer)
    }

    /// Show a shell that is open on one more page; `attach` connects to it
    /// when no page shows it yet.
    pub async fn join<F>(
        &self,
        key: ShellKey,
        look: Look,
        attach: F,
        ended: impl Fn() + Send + Sync + 'static,
    ) -> Result<Viewer, TerminalError>
    where
        F: Future<Output = Result<HostSession, TerminalError>>,
    {
        let place = self.place(&key);
        if let Some(viewer) = self.enter(place.lock().await.as_ref(), look).await {
            return Ok(viewer);
        }
        drop(self.gate(key.0, key.1).lock().await);
        let mut hub = place.lock().await;
        if let Some(viewer) = self.enter(hub.as_ref(), look).await {
            return Ok(viewer);
        }
        let session = attach.await?;
        let (started, viewer) = self.start(session, look, false, ended);
        *hub = Some(started);
        Ok(viewer)
    }

    /// One more page for a shell that is shown (none: it is not any more).
    async fn enter(&self, hub: Option<&Hub>, look: Look) -> Option<Viewer> {
        let hub = hub?;
        let (page, viewer) = self.page(look, hub);
        let (inside, joined) = oneshot::channel();
        hub.words
            .send(Word::Join(page, look.visible, inside))
            .ok()?;
        joined.await.ok()?;
        Some(viewer)
    }

    /// Start a new shell with `open`, and show it on the page that did.
    pub async fn open<F>(
        &self,
        mode: &'static str,
        user_id: i64,
        look: Look,
        open: F,
        ended: impl Fn() + Send + Sync + 'static,
    ) -> Result<(String, Viewer), TerminalError>
    where
        F: Future<Output = Result<HostSession, TerminalError>>,
    {
        let gate = self.gate(mode, user_id);
        let _starting = gate.lock().await;
        let session = open.await?;
        let id = session.info.id.clone();
        let key = (mode, user_id, id.clone());
        Ok((id, self.opened(key, look, session, ended).await))
    }

    async fn opened(
        &self,
        key: ShellKey,
        look: Look,
        session: HostSession,
        ended: impl Fn() + Send + Sync + 'static,
    ) -> Viewer {
        let place = self.place(&key);
        let mut hub = place.lock().await;
        let (started, viewer) = self.start(session, look, true, ended);
        *hub = Some(started);
        viewer
    }

    fn start(
        &self,
        session: HostSession,
        look: Look,
        created: bool,
        ended: impl Fn() + Send + Sync + 'static,
    ) -> (Hub, Viewer) {
        let (words, heard) = mpsc::unbounded_channel();
        let (hands, moved) = mpsc::channel(WAITING);
        let hub = Hub { words, hands };
        let (page, viewer) = self.page(look, &hub);
        tokio::spawn(run(session, page, created, heard, moved, ended));
        (hub, viewer)
    }
}

/// What a terminal says by itself, in answer to a question of the program
/// (its colors, where the cursor is) or because its window got the focus.
/// Every page would answer; the shell hears the one somebody types in.
fn says_by_itself(bytes: &[u8]) -> bool {
    let mut rest = bytes;
    let mut found = false;
    while let [0x1b, kind, after @ ..] = rest {
        let end = match kind {
            // CSI: parameters, then the letter that ends it.
            b'[' => {
                let Some(at) = after.iter().position(|b| (0x40..=0x7e).contains(b)) else {
                    return false;
                };
                let private = matches!(after.first(), Some(b'?' | b'>'));
                let params = &after[..at];
                match after[at] {
                    b'c' | b'n' | b'y' | b't' => {}
                    b'R' if params.contains(&b';') => {}
                    b'I' | b'O' if params.is_empty() => {}
                    b'u' if private => {}
                    // The mouse moved with no button down.
                    b'M' if params.first() == Some(&b'<') && moved_only(params) => {}
                    _ => return false,
                }
                at + 1
            }
            // DCS, OSC, APC: up to ST or BEL.
            b'P' | b']' | b'_' => {
                let Some(at) = after.iter().position(|b| matches!(b, 0x07 | 0x1b)) else {
                    return false;
                };
                if after[at] == 0x07 {
                    at + 1
                } else {
                    at + 2
                }
            }
            _ => return false,
        };
        found = true;
        rest = after.get(end..).unwrap_or_default();
    }
    found && rest.is_empty()
}

/// `<35;10;4`: a move (32) with no button (3).
fn moved_only(params: &[u8]) -> bool {
    let button = params[1..].split(|b| *b == b';').next().unwrap_or_default();
    std::str::from_utf8(button)
        .ok()
        .and_then(|button| button.parse::<u32>().ok())
        .is_some_and(|button| button & 0b10_0011 == 0b10_0011)
}

struct Shown {
    info: SessionInfo,
    pages: Vec<Page>,
    recent: Recent,
    size: (u16, u16),
    /// The page whose size the shell has, and when somebody typed in it.
    lead: u64,
    typed: Option<Instant>,
}

impl Shown {
    fn wants(&self, p: u64) -> Option<(u16, u16)> {
        self.pages
            .iter()
            .find(|page| page.p == p)
            .map(|page| page.wants)
    }

    /// Tell everybody the size, and whose it is.
    fn tell_size(&self) {
        for page in &self.pages {
            page.say(
                &json!({"type": "size", "cols": self.size.0, "rows": self.size.1,
                             "mine": page.p == self.lead}),
            );
        }
    }

    /// The shell gets the size of its lead: what to tell it, if anything.
    fn follow_lead(&mut self) -> Vec<Frame> {
        let Some(wants) = self.wants(self.lead) else {
            return Vec::new();
        };
        let changed = wants != self.size;
        self.size = wants;
        self.tell_size();
        if changed {
            vec![resize(wants)]
        } else {
            Vec::new()
        }
    }

    fn welcome(&mut self, page: Page, visible: bool) -> Vec<Frame> {
        page.say(&json!({"type": "ready", "session": self.info, "created": false}));
        let (p, out) = (page.p, page.out.clone());
        self.pages.push(page);
        let rests = self.typed.is_none_or(|at| at.elapsed() >= LEAD_RESTS);
        if visible && rests {
            self.lead = p;
        }
        // Its size first: what was shown lately was made for that.
        let mut frames = self.follow_lead();
        let recent = self.recent.all();
        if !recent.is_empty() {
            let _ = out.try_send(Message::Binary(Bytes::from(recent)));
        }
        if frames.is_empty() {
            // The same size: nudge a full-screen program to draw it all.
            let (cols, rows) = self.size;
            frames = vec![
                resize((cols, rows.saturating_sub(1).max(MIN_ROWS))),
                resize((cols, rows)),
            ];
        }
        frames
    }

    fn leave(&mut self, p: u64) -> Vec<Frame> {
        self.pages.retain(|page| page.p != p);
        if self.lead != p {
            return Vec::new();
        }
        self.typed = None;
        self.lead = self.pages.last().map_or(0, |page| page.p);
        self.follow_lead()
    }

    fn hand(&mut self, p: u64, hand: Hand) -> Vec<Frame> {
        match hand {
            Hand::Size(size) => {
                if let Some(page) = self.pages.iter_mut().find(|page| page.p == p) {
                    page.wants = size;
                }
                if p == self.lead && size != self.size {
                    self.follow_lead()
                } else {
                    Vec::new()
                }
            }
            Hand::Typed(bytes) => {
                if p != self.lead && says_by_itself(&bytes) {
                    return Vec::new();
                }
                let mut frames = Vec::new();
                // (The last keys of a page that is gone go to the shell too.)
                if self.wants(p).is_some() {
                    self.typed = Some(Instant::now());
                    if p != self.lead {
                        self.lead = p;
                        frames = self.follow_lead();
                    }
                }
                frames.push(Frame::Data(bytes));
                frames
            }
        }
    }

    /// Output of the shell, for every page.
    async fn show(&mut self, bytes: Vec<u8>) {
        self.recent.push(&bytes);
        let data = Bytes::from(bytes);
        let patience = if self.pages.len() > 1 {
            LEAD_WAITS_BESIDE
        } else {
            LEAD_WAITS
        };
        for page in &self.pages {
            if page.behind.load(Ordering::Acquire) {
                continue;
            }
            let message = Message::Binary(data.clone());
            let Err(mpsc::error::TrySendError::Full(message)) = page.out.try_send(message) else {
                continue;
            };
            // The one somebody works at slows the shell down, as a terminal
            // on a slow line does. Others skip some, and get it later.
            let waited = page.p == self.lead
                && matches!(
                    tokio::time::timeout(patience, page.out.send(message)).await,
                    Ok(Ok(()))
                );
            if !waited {
                page.behind.store(true, Ordering::Release);
            }
        }
    }

    /// What was shown lately, for a page that starts again.
    fn afresh(&mut self) -> Message {
        let mut recent = b"\x1bc".to_vec();
        recent.extend(self.recent.all());
        Message::Binary(Bytes::from(recent))
    }

    /// A page that fell behind starts again with what is shown now.
    fn catch_up(&mut self, p: u64) {
        let recent = self.afresh();
        self.tell_size();
        if let Some(page) = self.pages.iter().find(|page| page.p == p) {
            if page.out.try_send(recent).is_err() {
                page.behind.store(true, Ordering::Release);
            }
        }
    }

    /// The last word: every page gets it, one on a slow line in its time and
    /// after the output it missed.
    fn farewell(&mut self, value: &Value) {
        let last = Message::Text(value.to_string().into());
        for page in std::mem::take(&mut self.pages) {
            let missed = page.behind.load(Ordering::Acquire);
            let missed = missed.then(|| self.afresh());
            let left = missed.into_iter().chain([last.clone()]);
            tokio::spawn(tokio::time::timeout(LAST_WORDS, async move {
                for message in left {
                    if page.out.send(message).await.is_err() {
                        break;
                    }
                }
            }));
        }
    }
}

async fn run(
    session: HostSession,
    first: Page,
    created: bool,
    mut words: mpsc::UnboundedReceiver<Word>,
    mut hands: mpsc::Receiver<(u64, Hand)>,
    ended: impl Fn() + Send + Sync + 'static,
) {
    let HostSession {
        info,
        mut reader,
        mut writer,
    } = session;
    first.say(&json!({"type": "ready", "session": info, "created": created}));
    let mut shown = Shown {
        info,
        size: first.wants,
        lead: first.p,
        typed: None,
        pages: vec![first],
        recent: Recent::default(),
    };
    // Reading a frame is not cancel safe: a task of its own does it.
    let (frames, mut output) = mpsc::channel::<Option<Frame>>(16);
    let pump = tokio::spawn(async move {
        loop {
            let frame = read_frame(&mut reader).await.ok().flatten();
            let last = !matches!(frame, Some(Frame::Data(_)));
            if frames.send(frame).await.is_err() || last {
                break;
            }
        }
    });
    // Writing waits when the shell takes nothing: in a task of its own, so
    // that the output goes on meanwhile.
    let (to_shell, mut typed) = mpsc::channel::<Frame>(1);
    tokio::spawn(async move {
        while let Some(frame) = typed.recv().await {
            if write_frame(&mut writer, &frame).await.is_err() {
                break;
            }
        }
        // Ending the connection without a close frame detaches: the shell
        // runs on.
    });
    let mut waiting: VecDeque<Frame> = VecDeque::new();
    while !shown.pages.is_empty() {
        let frames = tokio::select! {
            word = words.recv() => match word {
                None => break,
                Some(Word::Join(page, visible, inside)) => {
                    let _ = inside.send(());
                    shown.welcome(page, visible)
                }
                Some(Word::Leave(p)) => shown.leave(p),
                Some(Word::CaughtUp(p)) => {
                    shown.catch_up(p);
                    Vec::new()
                }
            },
            Some((p, hand)) = hands.recv(), if waiting.len() < WAITING => shown.hand(p, hand),
            permit = to_shell.reserve(), if !waiting.is_empty() => {
                let Ok(permit) = permit else { break };
                if let Some(frame) = waiting.pop_front() {
                    permit.send(frame);
                }
                Vec::new()
            }
            frame = output.recv() => match frame.flatten() {
                Some(Frame::Data(bytes)) => {
                    shown.show(bytes).await;
                    Vec::new()
                }
                Some(Frame::Detached) => {
                    shown.farewell(&json!({"type": "detached"}));
                    break;
                }
                frame => {
                    let code = match frame {
                        Some(Frame::Exit(code)) => Some(code),
                        _ => None,
                    };
                    shown.farewell(&json!({"type": "exit", "code": code}));
                    ended();
                    break;
                }
            },
        };
        waiting.extend(frames);
    }
    pump.abort();
    // What was typed right before the last page left.
    while let Ok((p, hand)) = hands.try_recv() {
        waiting.extend(shown.hand(p, hand));
    }
    let _ = tokio::time::timeout(LEAD_WAITS_BESIDE, async {
        for frame in waiting {
            if to_shell.send(frame).await.is_err() {
                break;
            }
        }
    })
    .await;
}

fn resize((cols, rows): (u16, u16)) -> Frame {
    Frame::Resize { cols, rows }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncWriteExt, BufReader},
        net::UnixStream,
    };

    /// The helper's side of a shell's connection.
    fn shell() -> (HostSession, UnixStream) {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let (reader, writer) = ours.into_split();
        let info = SessionInfo {
            id: "0123456789abcdef".into(),
            number: 1,
            created_at: 5,
            attached: true,
            program: "bash".into(),
        };
        let session = HostSession {
            info,
            reader: BufReader::new(reader),
            writer,
        };
        (session, theirs)
    }

    fn look(cols: u16, rows: u16) -> Look {
        Look {
            cols,
            rows,
            visible: true,
        }
    }

    fn key() -> ShellKey {
        ("root", 1, "0123456789abcdef".into())
    }

    async fn next(viewer: &mut Viewer) -> Message {
        tokio::time::timeout(Duration::from_secs(5), viewer.next())
            .await
            .expect("something to show")
            .expect("the shell runs")
    }

    async fn word(viewer: &mut Viewer) -> Value {
        match next(viewer).await {
            Message::Text(text) => serde_json::from_str(text.as_str()).unwrap(),
            other => panic!("not a word: {other:?}"),
        }
    }

    async fn bytes(viewer: &mut Viewer) -> Vec<u8> {
        match next(viewer).await {
            Message::Binary(bytes) => bytes.to_vec(),
            other => panic!("not output: {other:?}"),
        }
    }

    async fn types(viewer: &Viewer, bytes: Vec<u8>) {
        let (p, hands) = viewer.hands();
        assert!(hands.send((p, Hand::Typed(bytes))).await.is_ok());
    }

    async fn heard(helper: &mut UnixStream) -> Frame {
        tokio::time::timeout(Duration::from_secs(5), read_frame(helper))
            .await
            .expect("something for the shell")
            .unwrap()
            .expect("still connected")
    }

    async fn never() -> Result<HostSession, TerminalError> {
        panic!("the shell is shown already")
    }

    #[tokio::test]
    async fn two_pages_show_one_shell_and_both_type() {
        let shells = Shells::default();
        let (session, mut helper) = shell();
        let mut one = shells.opened(key(), look(120, 40), session, || {}).await;
        assert_eq!(word(&mut one).await["created"], true);
        write_frame(&mut helper, &Frame::Data(b"$ ls\r\na b\r\n$ ".to_vec()))
            .await
            .unwrap();
        assert_eq!(bytes(&mut one).await, b"$ ls\r\na b\r\n$ ");
        types(&one, b"x".to_vec()).await;
        assert_eq!(heard(&mut helper).await, Frame::Data(b"x".to_vec()));

        // A second page gets what was shown, and the size somebody types at.
        let mut two = shells
            .join(key(), look(50, 60), never(), || {})
            .await
            .unwrap();
        assert_eq!(word(&mut two).await["type"], "ready");
        let size = word(&mut two).await;
        assert_eq!((&size["cols"], &size["mine"]), (&json!(120), &json!(false)));
        assert_eq!(bytes(&mut two).await, b"$ ls\r\na b\r\n$ ");
        assert_eq!(word(&mut one).await["mine"], true);
        // (A full-screen program draws itself again.)
        assert_eq!(heard(&mut helper).await, resize((120, 39)));
        assert_eq!(heard(&mut helper).await, resize((120, 40)));

        // Both see all output.
        write_frame(&mut helper, &Frame::Data(b"hi".to_vec()))
            .await
            .unwrap();
        assert_eq!(bytes(&mut one).await, b"hi");
        assert_eq!(bytes(&mut two).await, b"hi");

        // What a terminal answers by itself comes from one page only.
        types(&two, b"\x1b[?1;2c".to_vec()).await;
        // Whoever types has the size.
        types(&two, b"y".to_vec()).await;
        assert_eq!(heard(&mut helper).await, resize((50, 60)));
        assert_eq!(heard(&mut helper).await, Frame::Data(b"y".to_vec()));
        assert_eq!(word(&mut one).await["mine"], false);
        assert_eq!(word(&mut two).await["cols"], 50);

        // The other leaves: its size goes with it.
        drop(two);
        assert_eq!(heard(&mut helper).await, resize((120, 40)));
        assert_eq!(word(&mut one).await["mine"], true);
        // The last one leaves: the helper hears that nobody looks.
        drop(one);
        let end = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut helper)).await;
        assert!(matches!(end, Ok(Ok(None) | Err(_))));
        let (again, _helper) = shell();
        shells
            .join(key(), look(80, 24), async { Ok(again) }, || {})
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_page_that_falls_behind_gets_the_rest_later() {
        let shells = Shells::default();
        let (session, mut helper) = shell();
        let mut one = shells.opened(key(), look(80, 24), session, || {}).await;
        types(&one, b"x".to_vec()).await;
        heard(&mut helper).await;
        let mut slow = shells
            .join(key(), look(80, 24), never(), || {})
            .await
            .unwrap();
        let mut all = Vec::new();
        for line in 0..(3 * WAITING) {
            let text = format!("line {line}\r\n");
            write_frame(&mut helper, &Frame::Data(text.clone().into_bytes()))
                .await
                .unwrap();
            all.extend(text.into_bytes());
            // The one somebody types in keeps up.
            while !matches!(next(&mut one).await, Message::Binary(_)) {}
        }
        // The slow one took nothing so far: it ends with the same screen.
        let mut screen = Vec::new();
        while !screen.ends_with(&all) {
            if let Message::Binary(bytes) = next(&mut slow).await {
                if bytes.starts_with(b"\x1bc") {
                    screen.clear();
                }
                screen.extend_from_slice(&bytes);
            }
        }
        assert_eq!(screen, [b"\x1bc".as_slice(), &all].concat());
    }

    #[tokio::test]
    async fn output_goes_on_while_the_shell_takes_nothing() {
        let shells = Shells::default();
        let (session, helper) = shell();
        let mut one = shells.opened(key(), look(80, 24), session, || {}).await;
        word(&mut one).await;
        // Nobody reads what is typed: more than the connection holds.
        let (mut taken, mut said) = tokio::io::split(helper);
        let (p, hands) = one.hands();
        let typing = tokio::spawn(async move {
            for _ in 0..200 {
                let word = (p, Hand::Typed(vec![b'x'; 32 * 1024]));
                assert!(hands.send(word).await.is_ok());
            }
        });
        for line in 0..20 {
            let text = format!("line {line}\r\n").into_bytes();
            write_frame(&mut said, &Frame::Data(text.clone()))
                .await
                .unwrap();
            assert_eq!(bytes(&mut one).await, text);
        }
        assert!(!typing.is_finished(), "it waits for the shell");
        // It takes all of it once it reads again.
        for _ in 0..200 {
            let frame = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut taken)).await;
            assert!(matches!(frame, Ok(Ok(Some(Frame::Data(_))))));
        }
        typing.await.unwrap();
    }

    #[tokio::test]
    async fn a_page_that_hears_of_a_new_shell_early_shows_it_too() {
        let shells = Shells::default();
        let (session, _helper) = shell();
        let (mode, user_id, id) = key();
        // The helper lists the shell already while it is still on its way here.
        let open = async {
            tokio::time::sleep(Duration::from_millis(60)).await;
            Ok(session)
        };
        let early = async {
            tokio::time::sleep(Duration::from_millis(10)).await;
            shells.join(key(), look(90, 30), never(), || {}).await
        };
        let started = shells.open(mode, user_id, look(80, 24), open, || {});
        let (one, two) = tokio::join!(started, early);
        let (found, mut one) = one.unwrap();
        assert_eq!(found, id);
        assert_eq!(word(&mut one).await["created"], true);
        assert_eq!(word(&mut two.unwrap()).await["created"], false);
        assert!(shells.starting.lock().unwrap().len() <= 1);
    }

    #[tokio::test]
    async fn a_shell_that_ends_after_much_output_says_so_on_a_slow_page() {
        for lines in [WAITING - 2, WAITING + 40] {
            let shells = Shells::default();
            let (session, mut helper) = shell();
            let mut one = shells.opened(key(), look(80, 24), session, || {}).await;
            let mut two = shells
                .join(key(), look(80, 24), never(), || {})
                .await
                .unwrap();
            // Nobody reads yet.
            for line in 0..lines {
                let text = format!("line {line}\r\n").into_bytes();
                write_frame(&mut helper, &Frame::Data(text)).await.unwrap();
            }
            write_frame(&mut helper, &Frame::Exit(3)).await.unwrap();
            tokio::time::sleep(Duration::from_millis(1200)).await;
            for viewer in [&mut one, &mut two] {
                let mut shown = Vec::new();
                let mut last = Value::Null;
                while let Some(message) = viewer.next().await {
                    match message {
                        Message::Binary(bytes) => shown.extend_from_slice(&bytes),
                        Message::Text(text) => last = serde_json::from_str(text.as_str()).unwrap(),
                        _ => {}
                    }
                }
                assert_eq!(last, json!({"type": "exit", "code": 3}));
                let shown = String::from_utf8(shown).unwrap();
                assert!(
                    shown.ends_with(&format!("line {}\r\n", lines - 1)),
                    "{lines}"
                );
            }
        }
    }

    #[tokio::test]
    async fn the_last_keys_arrive_when_the_page_is_closed_at_once() {
        for _ in 0..30 {
            let shells = Shells::default();
            let (session, mut helper) = shell();
            let mut one = shells.opened(key(), look(80, 24), session, || {}).await;
            word(&mut one).await;
            types(&one, b"make install".to_vec()).await;
            types(&one, b"\r".to_vec()).await;
            drop(one);
            assert_eq!(
                heard(&mut helper).await,
                Frame::Data(b"make install".to_vec())
            );
            assert_eq!(heard(&mut helper).await, Frame::Data(b"\r".to_vec()));
        }
    }

    #[tokio::test]
    async fn a_page_that_comes_when_the_last_one_goes_is_let_in() {
        let shells = Arc::new(Shells::default());
        let (session, first) = shell();
        let mut one = shells.opened(key(), look(80, 24), session, || {}).await;
        word(&mut one).await;
        let mut kept = vec![first];
        for _ in 0..40 {
            let (session, helper) = shell();
            kept.push(helper);
            let attach = async { Ok(session) };
            let (shells, old) = (shells.clone(), one);
            let (next, ()) = tokio::join!(
                shells.join(key(), look(80, 24), attach, || {}),
                async move { drop(old) }
            );
            one = next.unwrap();
            assert_eq!(word(&mut one).await["type"], "ready");
        }
    }

    #[tokio::test]
    async fn everybody_hears_that_the_shell_ended() {
        let shells = Shells::default();
        let (session, mut helper) = shell();
        let (tell, told) = std::sync::mpsc::channel();
        let ended = move || tell.send(()).unwrap();
        let mut one = shells.opened(key(), look(80, 24), session, ended).await;
        let mut two = shells
            .join(key(), look(80, 24), never(), || {})
            .await
            .unwrap();
        write_frame(&mut helper, &Frame::Exit(3)).await.unwrap();
        for viewer in [&mut one, &mut two] {
            loop {
                let word = word(viewer).await;
                if word["type"] == "exit" {
                    assert_eq!(word["code"], 3);
                    break;
                }
            }
            assert!(viewer.next().await.is_none());
        }
        assert!(told.try_recv().is_ok());
        assert!(told.try_recv().is_err(), "said once");
        helper.shutdown().await.ok();
    }

    #[test]
    fn answers_of_the_terminal_are_told_from_keys() {
        for answer in [
            "\x1b[?1;2c",
            "\x1b[>0;276;0c",
            "\x1b[24;80R",
            "\x1b[0n",
            "\x1b[?2026;2$y",
            "\x1b[I",
            "\x1b[O",
            "\x1b[<35;10;4M",
            "\x1b]11;rgb:1e1e/1e1e/1e1e\x1b\\",
            "\x1b]10;rgb:ffff/ffff/ffff\x07",
            "\x1bP>|xterm.js(6.0.0)\x1b\\",
            "\x1b[?1;2c\x1b[24;80R",
            "\x1b[?0u",
        ] {
            assert!(says_by_itself(answer.as_bytes()), "{answer:?}");
        }
        for key in [
            "a",
            "\r",
            "\x03",
            "\x1b",
            "\x1b[A",
            "\x1bOP",
            "\x1b[3~",
            "\x1b[1;5C",
            "\x1b[<0;10;4M",
            "\x1b[<0;10;4m",
            "\x1b[<64;10;4M",
            "\x1b[200~hello\x1b[201~",
            "\x1bb",
            "\x1b[?1;2cx",
        ] {
            assert!(!says_by_itself(key.as_bytes()), "{key:?}");
        }
    }

    #[test]
    fn what_was_shown_lately_starts_at_a_line() {
        let mut recent = Recent::default();
        recent.push(b"abc");
        assert_eq!(recent.all(), b"abc");
        recent.push(&vec![b'x'; RECENT]);
        recent.push(b"\r\nnext\r\n");
        assert_eq!(recent.all(), b"next\r\n");
    }
}
