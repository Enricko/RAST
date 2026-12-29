//! Text that several pages type in at once.
//!
//! What a page typed goes to the server as splices ([`Splice`]) of the text
//! it last had from the server: all that it did not say yet, in one word. The
//! server puts the words of all pages in one order: one that was made before
//! the page had seen the others' is moved over them first ([`Span::over`]),
//! so nobody's words are lost and every page ends with the same text. A page
//! has at most one word on its way, so what it is based on is always a state
//! the server had.
//!
//! Positions count UTF-16 units, as a browser's strings do. The page's side
//! is `frontend/src/shell/together/text.ts`; both sides follow the vectors in
//! `tests/fixtures/together-text.json`.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// The longest text shared (UTF-16 units).
pub const MAX_TEXT: usize = 2 * 1024 * 1024;
/// Splices kept to move late ones over, and splices in one word.
const MAX_LOG: usize = 1_000;
const MAX_EDITS: usize = 1_000;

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
    /// Whether its numbers can be about a text at all (a page may say any).
    fn is_possible(&self) -> bool {
        self.at <= MAX_TEXT && self.del <= MAX_TEXT
    }

    fn span(&self) -> Span {
        Span {
            at: self.at,
            del: self.del,
            typed: units(&self.ins),
        }
    }
}

/// Where a splice is, and how much it types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Span {
    at: usize,
    del: usize,
    typed: usize,
}

impl Span {
    fn end(self) -> usize {
        self.at + self.del
    }

    /// This splice for a text that `other` changed already; both were made
    /// for the same text. `first`: this one comes first in the server's
    /// order, which decides whose words stand first where both typed at the
    /// same place. None of it may be left, or two pieces, one after the
    /// other: what the other one typed inside the words that this one takes
    /// out stays. (All that it types is in one piece.)
    fn over(self, other: Span, first: bool) -> impl Iterator<Item = Self> {
        let Self { at, del, typed } = self;
        let shifted = |at: usize| at + other.typed - other.del;
        let after_other = other.at + other.typed;
        let words = |at: usize| Self { at, del: 0, typed };
        let (one, more) = if at == other.at && del == other.del {
            // Both typed at one place, or replaced the same words.
            (words(if first { at } else { after_other }), None)
        } else if self.end() <= other.at {
            (self, None)
        } else if at >= other.end() {
            let at = shifted(at);
            (Self { at, ..self }, None)
        } else if at <= other.at && other.end() <= self.end() {
            if other.typed == 0 {
                let del = del - other.del;
                (Self { del, ..self }, None)
            } else {
                let rest = Self {
                    at: at + typed + other.typed,
                    del: self.end() - other.end(),
                    typed: 0,
                };
                let del = other.at - at;
                (Self { del, ..self }, Some(rest))
            }
        } else if other.at <= at && self.end() <= other.end() {
            (words(after_other), None)
        } else if at < other.at {
            let del = other.at - at;
            (Self { del, ..self }, None)
        } else {
            let del = self.end() - other.end();
            let at = after_other;
            (Self { at, del, typed }, None)
        };
        [Some(one), more]
            .into_iter()
            .flatten()
            .filter(|piece| piece.del > 0 || piece.typed > 0)
    }
}

/// `theirs` for a text that has `mine` already, and `mine` for one that has
/// `theirs`; each is one after the other, and both were made for the same
/// text. Whatever types something still does so in one piece, and in the same
/// order.
fn cross(theirs: &[Span], mine: &[Span]) -> (Vec<Span>, Vec<Span>) {
    let mut left = mine.to_vec();
    let mut moved = Vec::with_capacity(theirs.len());
    for one in theirs {
        let mut parts = vec![*one];
        let mut next = Vec::with_capacity(left.len() + 1);
        for own in left {
            match parts[..] {
                [] => next.push(own),
                [part] => {
                    next.extend(own.over(part, false));
                    parts.clear();
                    parts.extend(part.over(own, true));
                }
                _ => {
                    let (passed, after) = cross(&parts, &[own]);
                    parts = passed;
                    next.extend(after);
                }
            }
        }
        moved.extend(parts);
        left = next;
    }
    (moved, left)
}

/// `spans`, which `cross` made of splices that typed `words`.
fn with_words(spans: &[Span], words: impl IntoIterator<Item = String>) -> Vec<Splice> {
    let mut words = words.into_iter().filter(|words| !words.is_empty());
    let mut ins = |typed: usize| match typed {
        0 => String::new(),
        _ => words.next().unwrap_or_default(),
    };
    let splice = |Span { at, del, typed }: &Span| Splice {
        at: *at,
        del: *del,
        ins: ins(*typed),
    };
    spans.iter().map(splice).collect()
}

/// Why a word was not taken.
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
    /// The last words, oldest first: the version each made, whose it is, and
    /// where it was; and how many splices all of them have.
    log: VecDeque<(u64, u32, Vec<Span>)>,
    logged: usize,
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
            logged: 0,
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

    /// Take what page `by` typed, one splice after the other, made for the
    /// text of version `base`: the splices as every page applies them, and
    /// the text's new version.
    pub fn edit(
        &mut self,
        by: u32,
        base: u64,
        edits: Vec<Splice>,
    ) -> Result<(u64, Vec<Splice>), Refused> {
        let oldest = self
            .log
            .front()
            .map_or(self.version, |(version, ..)| version - 1);
        let possible = edits.len() <= MAX_EDITS && edits.iter().all(Splice::is_possible);
        if base > self.version || base < oldest || !possible {
            return Err(Refused::Stale);
        }
        let since = self.log.iter().rev();
        let since = since.take_while(|(version, ..)| *version > base);
        let mut theirs: Vec<Span> = since
            .filter(|(_, whose, _)| *whose != by)
            .flat_map(|(_, _, spans)| spans.iter().rev().copied())
            .collect();
        theirs.reverse();
        let typed: Vec<Span> = edits.iter().map(Splice::span).collect();
        let (_, spans) = cross(&theirs, &typed);
        let mut length = self.text.len();
        for span in &spans {
            if span.end() > length {
                return Err(Refused::Stale);
            }
            length = length - span.del + span.typed;
            if length > MAX_TEXT {
                return Err(Refused::TooLong);
            }
        }
        let edits = with_words(&spans, edits.into_iter().map(|splice| splice.ins));
        for Splice { at, del, ins } in &edits {
            self.text.splice(*at..at + del, ins.encode_utf16());
        }
        self.version += 1;
        self.logged += spans.len();
        self.log.push_back((self.version, by, spans));
        // (Also many that change nothing.)
        while self.logged.max(self.log.len()) > MAX_LOG {
            let Some((_, _, gone)) = self.log.pop_front() else {
                break;
            };
            self.logged -= gone.len();
        }
        Ok((self.version, edits))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{rngs::StdRng, Rng, SeedableRng};
    use std::slice::from_ref;

    fn splice(at: usize, del: usize, ins: &str) -> Splice {
        Splice {
            at,
            del,
            ins: ins.into(),
        }
    }

    fn apply(text: &str, splice: &Splice) -> String {
        let mut units: Vec<u16> = text.encode_utf16().collect();
        let typed: Vec<u16> = splice.ins.encode_utf16().collect();
        units.splice(splice.at..splice.at + splice.del, typed);
        String::from_utf16(&units).unwrap()
    }

    fn all(text: &str, splices: &[Splice]) -> String {
        splices
            .iter()
            .fold(text.into(), |text, one| apply(&text, one))
    }

    /// `cross`, with the words.
    fn crossed(theirs: &[Splice], mine: &[Splice]) -> (Vec<Splice>, Vec<Splice>) {
        let spans = |of: &[Splice]| of.iter().map(Splice::span).collect::<Vec<_>>();
        let words = |of: &[Splice]| of.iter().map(|one| one.ins.clone()).collect::<Vec<_>>();
        let (moved, own) = cross(&spans(theirs), &spans(mine));
        let moved = with_words(&moved, words(theirs));
        (moved, with_words(&own, words(mine)))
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
            let (first, second) = crossed(from_ref(&v.first), from_ref(&v.second));
            let server = all(&apply(&v.text, &v.first), &second);
            let page = all(&apply(&v.text, &v.second), &first);
            assert_eq!(server, v.both, "{}: in the server's order", v.name);
            assert_eq!(page, v.both, "{}: on the page that typed second", v.name);
        }
    }

    /// Whatever two pages do to one text, both orders end the same, and all
    /// that either typed stays.
    #[test]
    fn splices_end_the_same_in_either_order() {
        let mut rng = StdRng::seed_from_u64(7);
        for _ in 0..40_000 {
            let len = rng.random_range(0..9usize);
            let text: String = "abcdefgh"[..len].into();
            let mut some = |letters: [&str; 4]| {
                let mut now = text.clone();
                let mut splices = Vec::new();
                for ins in &letters[..rng.random_range(0..=4)] {
                    let at = rng.random_range(0..=now.len());
                    // (Only letters that were there before are taken out.)
                    let old = |c: char| c.is_ascii_lowercase();
                    let most = now[at..].find(|c| !old(c)).unwrap_or(now.len() - at);
                    let ins = if rng.random_bool(0.7) { ins } else { "" };
                    let one = splice(at, rng.random_range(0..=most), ins);
                    now = apply(&now, &one);
                    splices.push(one);
                }
                splices
            };
            let (theirs, mine) = (some(["1", "2", "3", "4"]), some(["W", "X", "Y", "Z"]));
            let (moved, own) = crossed(&theirs, &mine);
            let one = all(&all(&text, &theirs), &own);
            let other = all(&all(&text, &mine), &moved);
            assert_eq!(one, other, "{text:?}: {theirs:?} and {mine:?}");
            for typed in theirs.iter().chain(&mine) {
                assert!(
                    one.contains(&typed.ins),
                    "{text:?}: {theirs:?} and {mine:?}"
                );
            }
        }
    }

    #[test]
    fn words_that_change_nothing_do_not_pile_up() {
        let mut shared = SharedText::new("abc").unwrap();
        for version in 0..MAX_LOG as u64 * 3 {
            shared.edit(1, version, Vec::new()).unwrap();
        }
        assert_eq!((shared.log.len(), shared.logged), (MAX_LOG, 0));
    }

    /// Many splices over many, as nobody types them: in no time all the same.
    #[test]
    fn a_long_word_over_a_long_log_takes_little_time() {
        let start = "x".repeat(4 * MAX_EDITS);
        let mut shared = SharedText::new(&start).unwrap();
        let apart = |ins: &str| {
            (0..MAX_EDITS)
                .rev()
                .map(|i| splice(3 * i, 1, ins))
                .collect()
        };
        shared.edit(1, 0, apart("a")).unwrap();
        let began = std::time::Instant::now();
        // One takes everything out, one letter after the other; what is new stays.
        let mut out: Vec<Splice> = apart("b");
        out[MAX_EDITS - 1] = splice(0, start.len(), "");
        shared.edit(2, 0, out).unwrap();
        assert!(began.elapsed() < std::time::Duration::from_secs(5));
        assert_eq!(shared.text(), "a".repeat(MAX_EDITS));
    }

    #[test]
    fn a_late_splice_is_moved_over_what_came_meanwhile() {
        let mut shared = SharedText::new("Hello world").unwrap();
        // Page 1 types at the end, page 2 at the start; neither saw the other.
        assert_eq!(
            shared.edit(1, 0, vec![splice(11, 0, "!")]).unwrap().0,
            1,
            "the first version"
        );
        let (version, moved) = shared.edit(2, 0, vec![splice(0, 5, "Goodbye")]).unwrap();
        assert_eq!((version, &moved[..]), (2, &[splice(0, 5, "Goodbye")][..]));
        // Page 1 has seen its own splice only.
        let (version, moved) = shared.edit(1, 1, vec![splice(12, 0, "?")]).unwrap();
        assert_eq!((version, &moved[..]), (3, &[splice(14, 0, "?")][..]));
        assert_eq!(shared.text(), "Goodbye world!?");
        // Several at once, one after the other, are moved together.
        let word = vec![splice(0, 5, "Hi"), splice(8, 0, " you"), splice(0, 2, "")];
        let (version, moved) = shared.edit(3, 0, word).unwrap();
        assert_eq!(
            (version, shared.text().as_str()),
            (4, "Goodbye world!? you")
        );
        assert_eq!(moved.len(), 3);
    }

    #[test]
    fn a_splice_for_no_text_the_server_had_is_refused() {
        let mut shared = SharedText::new("abc").unwrap();
        assert_eq!(
            shared.edit(1, 4, vec![splice(0, 0, "x")]),
            Err(Refused::Stale)
        );
        assert_eq!(
            shared.edit(1, 0, vec![splice(3, 1, "x")]),
            Err(Refused::Stale)
        );
        assert_eq!(
            shared.edit(1, 0, vec![splice(9, 0, "x")]),
            Err(Refused::Stale)
        );
        // Numbers whose sum is a small one again.
        for (at, del) in [(usize::MAX, 2), (2, usize::MAX), (usize::MAX, usize::MAX)] {
            assert_eq!(
                shared.edit(1, 0, vec![splice(at, del, "x")]),
                Err(Refused::Stale)
            );
        }
        let mut longer = SharedText::new("abc").unwrap();
        longer.edit(1, 0, vec![splice(0, 1, "long words")]).unwrap();
        for (at, del) in [(usize::MAX, 1), (1, usize::MAX)] {
            assert_eq!(
                longer.edit(2, 0, vec![splice(at, del, "x")]),
                Err(Refused::Stale)
            );
        }
        assert_eq!(shared.text(), "abc");
        let many = vec![splice(0, 0, "x"); MAX_EDITS + 1];
        assert_eq!(shared.edit(1, 0, many), Err(Refused::Stale));
        for i in 0..MAX_LOG as u64 + 5 {
            shared.edit(1, i, vec![splice(0, 0, "x")]).unwrap();
        }
        assert_eq!(
            shared.edit(2, 2, vec![splice(0, 0, "y")]),
            Err(Refused::Stale),
            "what came since is no longer known"
        );
        assert!(shared.edit(2, 5, vec![splice(0, 0, "y")]).is_ok());
        assert!(SharedText::new(&"x".repeat(MAX_TEXT + 1)).is_none());
        let mut full = SharedText::new(&"x".repeat(MAX_TEXT)).unwrap();
        assert_eq!(
            full.edit(1, 0, vec![splice(0, 0, "y")]),
            Err(Refused::TooLong)
        );
        assert!(full.edit(1, 0, vec![splice(0, 1, "y")]).is_ok());
    }

    /// A page that types, as `text.ts` does it.
    #[derive(Default)]
    struct Page {
        version: u64,
        /// On its way to the server, and typed since.
        sent: Option<Vec<Splice>>,
        typed: Vec<Splice>,
        shown: String,
        inbox: VecDeque<(u64, u32, Vec<Splice>)>,
    }

    impl Page {
        fn types(&mut self, rng: &mut StdRng) {
            let len = self.shown.len();
            let at = rng.random_range(0..=len);
            let del = rng.random_range(0..=(len - at).min(3));
            let typed = splice(at, del, ["", "a", "bc", "X"][rng.random_range(0..4usize)]);
            self.shown = apply(&self.shown, &typed);
            self.typed.push(typed);
        }

        fn hears(&mut self, me: u32) -> bool {
            let Some((version, by, theirs)) = self.inbox.pop_front() else {
                return false;
            };
            self.version = version;
            if by == me {
                self.sent = None;
                return true;
            }
            let (theirs, sent) = crossed(&theirs, self.sent.as_deref().unwrap_or_default());
            let (theirs, typed) = crossed(&theirs, &self.typed);
            self.sent = self.sent.is_some().then_some(sent);
            self.typed = typed;
            self.shown = all(&self.shown, &theirs);
            true
        }
    }

    fn sends(pages: &mut [Page], who: usize, shared: &mut SharedText) -> bool {
        let page = &mut pages[who];
        if page.sent.is_some() || page.typed.is_empty() {
            return false;
        }
        let word = std::mem::take(&mut page.typed);
        page.sent = Some(word.clone());
        let (version, made) = shared.edit(who as u32, page.version, word).unwrap();
        for page in pages {
            page.inbox.push_back((version, who as u32, made.clone()));
        }
        true
    }

    /// Several pages type at random, each with one word on its way; the
    /// server's travel at their own pace to each. All end with one text.
    #[test]
    fn pages_that_type_at_once_end_with_one_text() {
        for seed in 0..80 {
            let mut rng = StdRng::seed_from_u64(seed);
            let start = "one two three";
            let mut shared = SharedText::new(start).unwrap();
            let page = |_| Page {
                shown: start.into(),
                ..Page::default()
            };
            let mut pages: Vec<Page> = (0..3).map(page).collect();
            for _ in 0..600 {
                let who = rng.random_range(0..pages.len());
                match rng.random_range(0..4) {
                    0 | 1 => pages[who].types(&mut rng),
                    2 => drop(sends(&mut pages, who, &mut shared)),
                    _ => drop(pages[who].hears(who as u32)),
                }
            }
            // Everybody sends what is left, and hears everything.
            let mut quiet = false;
            while !quiet {
                quiet = true;
                for who in 0..pages.len() {
                    while pages[who].hears(who as u32) {
                        quiet = false;
                    }
                    quiet &= !sends(&mut pages, who, &mut shared);
                }
            }
            for (who, page) in pages.iter().enumerate() {
                assert_eq!(page.shown, shared.text(), "seed {seed}, page {who}");
            }
        }
    }
}
