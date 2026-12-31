//! The questions to the person: a command that changes something waits until
//! they allow it on their desktop.
//!
//! A command does not wait for ever, since the program that runs it does not
//! either: after [`WAIT`] it hears that nobody answered yet. The question
//! stays for [`KEPT`], and the same command, run again, takes up its answer.

use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard},
    time::Duration,
};

use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::{sync::watch, time::Instant};

/// How long one command waits for an answer: less than the two minutes AI
/// programs commonly give a command.
pub const WAIT: Duration = Duration::from_secs(100);
/// How long a question and its answer are kept.
pub const KEPT: Duration = Duration::from_secs(10 * 60);
/// How long "allow for a while" lasts.
pub const WHILE: Duration = Duration::from_secs(60 * 60);
/// Questions of one account at a time: more is noise nobody reads.
const AT_ONCE: usize = 5;

/// What the person may answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Once,
    /// This kind of command, for [`WHILE`].
    Awhile,
    No,
}

/// A question as the desktop shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: String,
    /// The command as it was typed.
    pub line: String,
    /// What was piped in: how much, and how it begins.
    pub input: Option<String>,
    pub cwd: String,
    /// The program whose workspace it comes from.
    pub from: String,
    /// The kind of command (`docker restart`) that can be allowed for a
    /// while; none for one that is asked about every time.
    pub kind: Option<String>,
    /// What it means, where the command does not say it.
    pub about: Option<String>,
}

struct Waiting {
    owner: i64,
    question: Question,
    asked: Instant,
    answer: watch::Sender<Option<Answer>>,
}

/// How a command goes on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Go,
    Refused,
    /// Nobody answered yet.
    Later,
    /// Too many questions wait already.
    TooMany,
}

#[derive(Default)]
struct Inner {
    waiting: HashMap<String, Waiting>,
    /// `(account, kind)` allowed until.
    allowed: HashMap<(i64, String), Instant>,
}

pub struct Asks {
    inner: Mutex<Inner>,
    /// [`KEPT`] and [`WHILE`].
    kept: Duration,
    awhile: Duration,
}

impl Default for Asks {
    fn default() -> Self {
        Self::lasting(KEPT, WHILE)
    }
}

impl Inner {
    fn tidy(&mut self, now: Instant, kept: Duration) {
        self.waiting
            .retain(|_, one| now.duration_since(one.asked) < kept);
        self.allowed.retain(|_, until| *until > now);
    }
}

/// The same command has the same id: the account, where it was typed, its
/// words and what was piped in. Nothing else can use its answer.
pub fn id(owner: i64, from: &str, cwd: &str, words: &[String], input: Option<&[u8]>) -> String {
    let mut hash = Sha256::new();
    let mut add = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    add(&owner.to_le_bytes());
    add(from.as_bytes());
    add(cwd.as_bytes());
    add(&(words.len() as u64).to_le_bytes());
    for word in words {
        add(word.as_bytes());
    }
    add(input.unwrap_or_default());
    add(&[u8::from(input.is_some())]);
    hex::encode(&hash.finalize()[..16])
}

impl Asks {
    fn lasting(kept: Duration, awhile: Duration) -> Self {
        Self {
            inner: Mutex::default(),
            kept,
            awhile,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether this kind of command is allowed now without a question.
    pub fn allowed(&self, owner: i64, kind: &str) -> bool {
        let mut inner = self.lock();
        inner.tidy(Instant::now(), self.kept);
        inner.allowed.contains_key(&(owner, kind.to_string()))
    }

    /// Ask, or take up the answer to the same command. `tell` shows a new
    /// question on the desktop.
    pub async fn ask(
        &self,
        owner: i64,
        question: Question,
        wait: Duration,
        tell: impl FnOnce(&Question),
    ) -> Verdict {
        let id = question.id.clone();
        let mut answer = {
            let mut inner = self.lock();
            inner.tidy(Instant::now(), self.kept);
            if let Some(waiting) = inner.waiting.get(&id) {
                waiting.answer.subscribe()
            } else {
                let mine = inner.waiting.values().filter(|one| one.owner == owner);
                if mine.filter(|one| one.answer.borrow().is_none()).count() >= AT_ONCE {
                    return Verdict::TooMany;
                }
                let (sender, receiver) = watch::channel(None);
                tell(&question);
                inner.waiting.insert(
                    id.clone(),
                    Waiting {
                        owner,
                        question,
                        asked: Instant::now(),
                        answer: sender,
                    },
                );
                receiver
            }
        };
        let answered = tokio::time::timeout(wait, answer.wait_for(Option::is_some)).await;
        let answered = match answered {
            Ok(Ok(answer)) => *answer,
            _ => None,
        };
        let Some(answered) = answered else {
            return Verdict::Later;
        };
        // An answer counts for one run: whoever takes the question away.
        if self.lock().waiting.remove(&id).is_none() {
            return Verdict::Later;
        }
        match answered {
            Answer::Once | Answer::Awhile => Verdict::Go,
            Answer::No => Verdict::Refused,
        }
    }

    /// The account's questions without an answer, the oldest first.
    pub fn open(&self, owner: i64) -> Vec<Question> {
        let mut inner = self.lock();
        inner.tidy(Instant::now(), self.kept);
        let mut open: Vec<_> = inner
            .waiting
            .values()
            .filter(|one| one.owner == owner && one.answer.borrow().is_none())
            .map(|one| (one.asked, one.question.clone()))
            .collect();
        open.sort_by_key(|(asked, _)| *asked);
        open.into_iter().map(|(_, question)| question).collect()
    }

    /// The person's answer; false when the question is gone, is somebody
    /// else's or has an answer.
    pub fn answer(&self, owner: i64, id: &str, answer: Answer) -> bool {
        let mut inner = self.lock();
        let now = Instant::now();
        inner.tidy(now, self.kept);
        let Some(waiting) = inner.waiting.get(id).filter(|one| one.owner == owner) else {
            return false;
        };
        if waiting.answer.borrow().is_some() {
            return false;
        }
        let kind = waiting.question.kind.clone();
        waiting.answer.send_replace(Some(answer));
        if let (Answer::Awhile, Some(kind)) = (answer, kind) {
            inner.allowed.insert((owner, kind), now + self.awhile);
        }
        true
    }

    /// Nothing is allowed for a while any more (the person took it back, or
    /// the account changed).
    pub fn forget(&self, owner: i64) {
        let mut inner = self.lock();
        inner.allowed.retain(|(account, _), _| *account != owner);
        inner.waiting.retain(|_, one| one.owner != owner);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Long enough for a command to ask, short enough for a test.
    const WAIT: Duration = Duration::from_millis(60);
    const LONG: Duration = Duration::from_secs(20);

    fn question(line: &str, kind: Option<&str>) -> Question {
        let words: Vec<String> = line.split(' ').map(String::from).collect();
        Question {
            id: id(1, "code", "/", &words, None),
            line: line.into(),
            input: None,
            cwd: "/".into(),
            from: "code".into(),
            kind: kind.map(String::from),
            about: None,
        }
    }

    #[tokio::test]
    async fn a_command_waits_for_its_answer_and_uses_it_once() {
        let asks = Arc::new(Asks::default());
        let one = question("docker stop web", Some("docker stop"));
        let waiting = tokio::spawn({
            let (asks, one) = (asks.clone(), one.clone());
            async move { asks.ask(1, one, LONG, |_| {}).await }
        });
        while asks.open(1).is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(asks.open(1), std::slice::from_ref(&one));
        assert!(asks.open(2).is_empty());
        assert!(!asks.answer(2, &one.id, Answer::Once), "another account");
        assert!(asks.answer(1, &one.id, Answer::Once));
        assert!(!asks.answer(1, &one.id, Answer::No), "it has its answer");
        assert_eq!(waiting.await.unwrap(), Verdict::Go);
        // The next run is a new question.
        assert!(!asks.allowed(1, "docker stop"));
        assert_eq!(asks.ask(1, one, WAIT, |_| {}).await, Verdict::Later);
    }

    #[tokio::test]
    async fn an_answer_that_comes_late_counts_for_the_same_command_only() {
        let kept = Duration::from_millis(900);
        let asks = Asks::lasting(kept, LONG);
        let one = question("docker stop web", None);
        assert_eq!(asks.ask(1, one.clone(), WAIT, |_| {}).await, Verdict::Later);
        assert!(asks.answer(1, &one.id, Answer::Once));
        let other = question("docker stop db", None);
        assert_eq!(asks.ask(1, other, WAIT, |_| {}).await, Verdict::Later);
        assert_eq!(
            asks.ask(1, one.clone(), WAIT, |_| panic!("asked again"))
                .await,
            Verdict::Go
        );
        // Kept for a time, not for ever.
        assert_eq!(asks.ask(1, one.clone(), WAIT, |_| {}).await, Verdict::Later);
        assert!(asks.answer(1, &one.id, Answer::Once));
        tokio::time::sleep(kept).await;
        assert_eq!(asks.ask(1, one, WAIT, |_| {}).await, Verdict::Later);
    }

    #[tokio::test]
    async fn allowed_for_a_while_is_one_kind_for_one_account() {
        let awhile = Duration::from_millis(400);
        let asks = Asks::lasting(LONG, awhile);
        let one = question("docker stop web", Some("docker stop"));
        asks.ask(1, one.clone(), WAIT, |_| {}).await;
        asks.answer(1, &one.id, Answer::Awhile);
        assert!(asks.allowed(1, "docker stop"));
        assert!(!asks.allowed(1, "docker restart"));
        assert!(!asks.allowed(2, "docker stop"));
        tokio::time::sleep(awhile).await;
        assert!(!asks.allowed(1, "docker stop"));
        // One that is asked about every time is never allowed for a while.
        let each = question("users add x", None);
        asks.ask(1, each.clone(), WAIT, |_| {}).await;
        asks.answer(1, &each.id, Answer::Awhile);
        assert!(asks.lock().allowed.is_empty());
    }

    #[tokio::test]
    async fn a_flood_of_questions_stops() {
        let asks = Asks::default();
        for n in 0..AT_ONCE {
            asks.ask(1, question(&format!("x {n}"), None), Duration::ZERO, |_| {})
                .await;
        }
        let next = question("one more", None);
        assert_eq!(
            asks.ask(1, next.clone(), Duration::ZERO, |_| {}).await,
            Verdict::TooMany
        );
        assert_eq!(
            asks.ask(2, next, Duration::ZERO, |_| {}).await,
            Verdict::Later
        );
        asks.forget(1);
        assert!(asks.open(1).is_empty());
    }

    #[test]
    fn different_commands_never_share_an_id() {
        let words = |all: &[&str]| all.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let base = id(1, "code", "/a", &words(&["x", "y"]), None);
        for other in [
            id(2, "code", "/a", &words(&["x", "y"]), None),
            id(1, "ai", "/a", &words(&["x", "y"]), None),
            id(1, "code", "/b", &words(&["x", "y"]), None),
            id(1, "code", "/a", &words(&["xy"]), None),
            id(1, "code", "/a", &words(&["x y"]), None),
            id(1, "code", "/a", &words(&["x", "y", ""]), None),
            id(1, "code", "/a", &words(&["x", "y"]), Some(b"")),
        ] {
            assert_ne!(base, other);
        }
    }
}
