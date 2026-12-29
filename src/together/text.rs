//! Text that several pages type in at once.
//!
//! What a page typed goes to the server as one [`Splice`] of the text it
//! last had from the server. The server puts the splices of all pages in one
//! order: one that was made before the page had seen the others' is moved
//! over them first ([`Splice::over`]), so nobody's words are lost and every
//! page ends with the same text. A page has at most one splice on its way,
//! so what it is based on is always a state the server had.
//!
//! Positions count UTF-16 units, as a browser's strings do. The page's side
//! is `frontend/src/shell/together/text.ts`; both sides follow the vectors in
//! `tests/fixtures/together-text.json`.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// The longest text shared (UTF-16 units).
pub const MAX_TEXT: usize = 2 * 1024 * 1024;
/// Splices kept to move a late one over.
const MAX_LOG: usize = 400;

/// `del` units at `at` give way to `ins`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Splice {
    pub at: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub del: usize,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ins: String,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

impl Splice {
    /// Whether it changes nothing.
    pub fn is_empty(&self) -> bool {
        self.del == 0 && self.ins.is_empty()
    }

    fn end(&self) -> usize {
        self.at + self.del
    }

    /// Whether its numbers can be about a text at all (a page may say any).
    fn is_possible(&self) -> bool {
        self.at <= MAX_TEXT && self.del <= MAX_TEXT
    }

    fn at(&self, at: usize, del: usize) -> Self {
        Self {
            at,
            del,
            ins: self.ins.clone(),
        }
    }

    /// This splice for a text that `other` changed already; both were made
    /// for the same text. `first`: this one comes first in the server's
    /// order, which decides whose words stand first where both typed at the
    /// same place.
    pub fn over(&self, other: &Splice, first: bool) -> Self {
        let typed = units(&other.ins);
        let shifted = |at: usize| at + typed - other.del;
        let same_place = self.at == other.at;
        if same_place && self.del == other.del {
            // Both typed at one place, or replaced the same words.
            return self.at(if first { self.at } else { self.at + typed }, 0);
        }
        if self.end() <= other.at {
            return self.clone();
        }
        if self.at >= other.end() {
            return self.at(shifted(self.at), self.del);
        }
        let holds_other = self.at <= other.at && other.end() <= self.end();
        if holds_other {
            // What the other did is inside the words this one replaces.
            return self.at(self.at, self.del + typed - other.del);
        }
        let within_other = other.at <= self.at && self.end() <= other.end();
        if within_other {
            return Self {
                at: other.at + typed,
                ..Self::default()
            };
        }
        if self.at < other.at {
            self.at(self.at, other.at - self.at)
        } else {
            self.at(other.at + typed, self.end() - other.end())
        }
    }
}

/// Why a splice was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// It is based on a text too old to follow, or on none the server had.
    Stale,
    /// The text would be longer than [`MAX_TEXT`].
    TooLong,
}

/// One text pages share.
#[derive(Debug)]
pub struct SharedText {
    text: Vec<u16>,
    version: u64,
    /// The last splices, oldest first: the version each made, and whose it is.
    log: VecDeque<(u64, u32, Splice)>,
}

impl SharedText {
    pub fn new(text: &str) -> Option<Self> {
        Self::since(text, 0)
    }

    /// A text that begins with `version`: when one begins again, its versions
    /// go on, so that a page's word about the old one is told from the new.
    pub fn since(text: &str, version: u64) -> Option<Self> {
        let text: Vec<u16> = text.encode_utf16().collect();
        (text.len() <= MAX_TEXT).then_some(Self {
            text,
            version,
            log: VecDeque::new(),
        })
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// How long it is, in UTF-16 units.
    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn text(&self) -> String {
        String::from_utf16_lossy(&self.text)
    }

    /// Take a splice of page `by`, made for the text of version `base`: the
    /// splice as every page applies it, and the text's new version.
    pub fn edit(&mut self, by: u32, base: u64, splice: Splice) -> Result<(u64, Splice), Refused> {
        let oldest = self
            .log
            .front()
            .map_or(self.version, |(version, ..)| version - 1);
        if base > self.version || base < oldest || !splice.is_possible() {
            return Err(Refused::Stale);
        }
        let mut splice = splice;
        for (version, whose, before) in &self.log {
            if *version > base && *whose != by {
                splice = splice.over(before, false);
            }
        }
        if splice.end() > self.text.len() {
            return Err(Refused::Stale);
        }
        let typed: Vec<u16> = splice.ins.encode_utf16().collect();
        if self.text.len() - splice.del + typed.len() > MAX_TEXT {
            return Err(Refused::TooLong);
        }
        self.text.splice(splice.at..splice.end(), typed);
        self.version += 1;
        self.log.push_back((self.version, by, splice.clone()));
        if self.log.len() > MAX_LOG {
            self.log.pop_front();
        }
        Ok((self.version, splice))
    }

    /// The text as one page has it now replaces what the others see.
    pub fn replace(&mut self, by: u32, text: &str) -> Result<(u64, Splice), Refused> {
        let next: Vec<u16> = text.encode_utf16().collect();
        let same = |a: &[u16], b: &[u16]| a.iter().zip(b).take_while(|(x, y)| x == y).count();
        let mut head = same(&self.text, &next);
        if head > 0 && is_high(self.text[head - 1]) {
            head -= 1;
        }
        let (old, new) = (&self.text[head..], &next[head..]);
        let mut tail = old
            .iter()
            .rev()
            .zip(new.iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        if tail > 0 && is_low(old[old.len() - tail]) {
            tail -= 1;
        }
        let splice = Splice {
            at: head,
            del: old.len() - tail,
            ins: String::from_utf16_lossy(&new[..new.len() - tail]),
        };
        self.edit(by, self.version, splice)
    }
}

fn is_high(unit: u16) -> bool {
    (0xD800..0xDC00).contains(&unit)
}

fn is_low(unit: u16) -> bool {
    (0xDC00..0xE000).contains(&unit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{rngs::StdRng, Rng, SeedableRng};

    fn splice(at: usize, del: usize, ins: &str) -> Splice {
        Splice {
            at,
            del,
            ins: ins.into(),
        }
    }

    fn apply(text: &str, splice: &Splice) -> String {
        let mut units: Vec<u16> = text.encode_utf16().collect();
        units.splice(
            splice.at..splice.end(),
            splice.ins.encode_utf16().collect::<Vec<_>>(),
        );
        String::from_utf16(&units).unwrap()
    }

    /// The vectors the page's side follows too.
    #[test]
    fn both_sides_follow_the_same_vectors() {
        #[derive(Deserialize)]
        struct Vector {
            name: String,
            text: String,
            first: Splice,
            second: Splice,
            both: String,
        }
        let vectors: Vec<Vector> =
            serde_json::from_str(include_str!("../../tests/fixtures/together-text.json")).unwrap();
        assert!(vectors.len() >= 12);
        for v in vectors {
            let server = apply(&apply(&v.text, &v.first), &v.second.over(&v.first, false));
            let page = apply(&apply(&v.text, &v.second), &v.first.over(&v.second, true));
            assert_eq!(server, v.both, "{}: in the server's order", v.name);
            assert_eq!(page, v.both, "{}: on the page that typed second", v.name);
        }
    }

    /// Whatever two pages do to one text, both orders end the same.
    #[test]
    fn two_splices_end_the_same_in_either_order() {
        let mut rng = StdRng::seed_from_u64(7);
        for _ in 0..40_000 {
            let len = rng.random_range(0..8usize);
            let text: String = "abcdefgh"[..len].into();
            let mut any = |mark: &str| {
                let at = rng.random_range(0..=len);
                let del = rng.random_range(0..=len - at);
                splice(at, del, &mark[..rng.random_range(0..=mark.len())])
            };
            let (first, second) = (any("XY"), any("123"));
            let one = apply(&apply(&text, &first), &second.over(&first, false));
            let other = apply(&apply(&text, &second), &first.over(&second, true));
            assert_eq!(one, other, "{text:?}: {first:?} then {second:?}");
        }
    }

    #[test]
    fn a_late_splice_is_moved_over_what_came_meanwhile() {
        let mut shared = SharedText::new("Hello world").unwrap();
        // Page 1 types at the end, page 2 at the start; neither saw the other.
        assert_eq!(
            shared.edit(1, 0, splice(11, 0, "!")).unwrap().0,
            1,
            "the first version"
        );
        let (version, moved) = shared.edit(2, 0, splice(0, 5, "Goodbye")).unwrap();
        assert_eq!((version, &moved), (2, &splice(0, 5, "Goodbye")));
        // Page 1 has seen its own splice only.
        let (version, moved) = shared.edit(1, 1, splice(12, 0, "?")).unwrap();
        assert_eq!((version, moved), (3, splice(14, 0, "?")));
        assert_eq!(shared.text(), "Goodbye world!?");
    }

    #[test]
    fn a_splice_for_no_text_the_server_had_is_refused() {
        let mut shared = SharedText::new("abc").unwrap();
        assert_eq!(shared.edit(1, 4, splice(0, 0, "x")), Err(Refused::Stale));
        assert_eq!(shared.edit(1, 0, splice(3, 1, "x")), Err(Refused::Stale));
        assert_eq!(shared.edit(1, 0, splice(9, 0, "x")), Err(Refused::Stale));
        // Numbers whose sum is a small one again.
        for (at, del) in [(usize::MAX, 2), (2, usize::MAX), (usize::MAX, usize::MAX)] {
            assert_eq!(shared.edit(1, 0, splice(at, del, "x")), Err(Refused::Stale));
        }
        let mut longer = SharedText::new("abc").unwrap();
        longer.edit(1, 0, splice(0, 1, "long words")).unwrap();
        for (at, del) in [(usize::MAX, 1), (1, usize::MAX)] {
            assert_eq!(longer.edit(2, 0, splice(at, del, "x")), Err(Refused::Stale));
        }
        assert_eq!(shared.text(), "abc");
        for i in 0..MAX_LOG as u64 + 5 {
            shared.edit(1, i, splice(0, 0, "x")).unwrap();
        }
        assert_eq!(
            shared.edit(2, 2, splice(0, 0, "y")),
            Err(Refused::Stale),
            "what came since is no longer known"
        );
        assert!(shared.edit(2, 5, splice(0, 0, "y")).is_ok());
        assert!(SharedText::new(&"x".repeat(MAX_TEXT + 1)).is_none());
        let mut full = SharedText::new(&"x".repeat(MAX_TEXT)).unwrap();
        assert_eq!(full.edit(1, 0, splice(0, 0, "y")), Err(Refused::TooLong));
        assert!(full.edit(1, 0, splice(0, 1, "y")).is_ok());
    }

    #[test]
    fn a_whole_text_becomes_the_smallest_splice() {
        let mut shared = SharedText::new("The 😀 cat").unwrap();
        // The two faces share their first half: a face is never cut in two.
        let (_, made) = shared.replace(1, "The 😁 cat").unwrap();
        assert_eq!(made, splice(4, 2, "😁"));
        assert_eq!(shared.text(), "The 😁 cat");
        let (_, made) = shared.replace(1, "The 😁 cats").unwrap();
        assert_eq!(made, splice(10, 0, "s"));
        let (_, made) = shared.replace(1, "").unwrap();
        assert_eq!(made, splice(0, 11, ""));
        let (_, made) = shared.replace(1, "aa").unwrap();
        assert_eq!(made, splice(0, 0, "aa"));
        let (_, made) = shared.replace(1, "aaa").unwrap();
        assert_eq!(made, splice(2, 0, "a"));
    }

    /// Several pages type at random, each with one splice on its way; the
    /// server's word travels at its own pace to each. All end with one text.
    #[test]
    fn pages_that_type_at_once_end_with_one_text() {
        struct Page {
            /// The text of the server's `version`, as this page knows it.
            server: String,
            version: u64,
            /// Sent and not answered yet, for `server`.
            sent: Option<Splice>,
            shown: String,
            inbox: VecDeque<(u64, u32, Splice)>,
        }
        for seed in 0..60 {
            let mut rng = StdRng::seed_from_u64(seed);
            let start = "one two three";
            let mut shared = SharedText::new(start).unwrap();
            let mut pages: Vec<Page> = (0..3)
                .map(|_| Page {
                    server: start.into(),
                    version: 0,
                    sent: None,
                    shown: start.into(),
                    inbox: VecDeque::new(),
                })
                .collect();
            let unsent = |page: &Page| {
                let base = match &page.sent {
                    Some(sent) => apply(&page.server, sent),
                    None => page.server.clone(),
                };
                SharedText::new(&base)
                    .unwrap()
                    .replace(0, &page.shown)
                    .unwrap()
                    .1
            };
            for step in 0..600 {
                let who = rng.random_range(0..pages.len());
                match rng.random_range(0..3) {
                    0 if step < 450 => {
                        let len = pages[who].shown.len();
                        let at = rng.random_range(0..=len);
                        let del = rng.random_range(0..=(len - at).min(3));
                        let typed = ["", "a", "bc", "X"][rng.random_range(0..4usize)];
                        pages[who].shown = apply(&pages[who].shown, &splice(at, del, typed));
                    }
                    1 => {
                        let page = &pages[who];
                        let next = unsent(page);
                        if page.sent.is_none() && !next.is_empty() {
                            let base = page.version;
                            pages[who].sent = Some(next.clone());
                            let (version, made) = shared.edit(who as u32, base, next).unwrap();
                            for page in &mut pages {
                                page.inbox.push_back((version, who as u32, made.clone()));
                            }
                        }
                    }
                    _ => {
                        let mine = unsent(&pages[who]);
                        let page = &mut pages[who];
                        let Some((version, by, theirs)) = page.inbox.pop_front() else {
                            continue;
                        };
                        page.version = version;
                        if by == who as u32 {
                            page.server = apply(&page.server, &page.sent.take().unwrap());
                            continue;
                        }
                        page.server = apply(&page.server, &theirs);
                        let mut theirs = theirs;
                        if let Some(sent) = &mut page.sent {
                            let moved = theirs.over(sent, true);
                            *sent = sent.over(&theirs, false);
                            theirs = moved;
                        }
                        page.shown = apply(&page.shown, &theirs.over(&mine, true));
                    }
                }
            }
            // Everybody hears everything, and sends what is left.
            for _ in 0..200 {
                for who in 0..pages.len() {
                    while let Some((version, by, theirs)) = pages[who].inbox.pop_front() {
                        let mine = unsent(&pages[who]);
                        let page = &mut pages[who];
                        page.version = version;
                        if by == who as u32 {
                            page.server = apply(&page.server, &page.sent.take().unwrap());
                            continue;
                        }
                        page.server = apply(&page.server, &theirs);
                        let mut theirs = theirs;
                        if let Some(sent) = &mut page.sent {
                            let moved = theirs.over(sent, true);
                            *sent = sent.over(&theirs, false);
                            theirs = moved;
                        }
                        page.shown = apply(&page.shown, &theirs.over(&mine, true));
                    }
                    let next = unsent(&pages[who]);
                    if pages[who].sent.is_none() && !next.is_empty() {
                        pages[who].sent = Some(next.clone());
                        let base = pages[who].version;
                        let (version, made) = shared.edit(who as u32, base, next).unwrap();
                        for page in &mut pages {
                            page.inbox.push_back((version, who as u32, made.clone()));
                        }
                    }
                }
            }
            for (who, page) in pages.iter().enumerate() {
                assert_eq!(page.shown, shared.text(), "seed {seed}, page {who}");
                assert_eq!(page.server, shared.text(), "seed {seed}, page {who}");
            }
        }
    }
}
