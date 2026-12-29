// Shared text (src/shell/together/text.ts): both sides of the connection
// follow the same vectors, and pages that type at once end with one text.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { allOf, covers, ends, missing, union, type Seen } from "../src/shell/together/seen";
import { SharedText, applySplice, changesNothing, cross, over, spliceBetween, type Splice, type TextWord } from "../src/shell/together/text";

interface Vector {
  name: string;
  text: string;
  first: Partial<Splice> & { at: number };
  second: Partial<Splice> & { at: number };
  both: string;
}

const apply = (text: string, splices: Splice[]): string => splices.reduce(applySplice, text);
const full = (splice: Partial<Splice> & { at: number }): Splice => ({ del: 0, ins: "", ...splice });

/** Random numbers that are the same in every run. */
function dice(seed: number): (sides: number) => number {
  let state = seed + 0x6d2b79f5;
  return (sides) => {
    state = Math.imul(state ^ (state >>> 15), state | 1);
    state ^= state + Math.imul(state ^ (state >>> 7), state | 61);
    return (((state ^ (state >>> 14)) >>> 0) % 1_000_003) % sides;
  };
}

test("both sides follow the same vectors", () => {
  const vectors = JSON.parse(readFileSync(join(process.cwd(), "../tests/fixtures/together-text.json"), "utf8")) as Vector[];
  assert.ok(vectors.length >= 12);
  for (const v of vectors) {
    const [first, second] = [full(v.first), full(v.second)];
    assert.equal(apply(applySplice(v.text, first), over(second, first, false)), v.both, `${v.name}: in the server's order`);
    assert.equal(apply(applySplice(v.text, second), over(first, second, true)), v.both, `${v.name}: on the page that typed second`);
  }
});

test("two splices end the same in either order", () => {
  const roll = dice(1);
  for (let round = 0; round < 40_000; round += 1) {
    const text = "abcdefgh".slice(0, roll(9));
    const any = (mark: string): Splice => {
      const at = roll(text.length + 1);
      return { at, del: roll(text.length - at + 1), ins: mark.slice(0, roll(mark.length + 1)) };
    };
    const [first, second] = [any("XY"), any("123")];
    const both = apply(applySplice(text, first), over(second, first, false));
    assert.equal(both, apply(applySplice(text, second), over(first, second, true)), JSON.stringify({ text, first, second }));
    for (const typed of [first.ins, second.ins]) assert.ok(both.includes(typed), "what is typed stays");
  }
});

test("several splices end the same in either order, and all that is typed stays", () => {
  const roll = dice(2);
  for (let round = 0; round < 20_000; round += 1) {
    const text = "abcdefgh".slice(0, roll(9));
    const some = (letters: string): Splice[] => {
      let now = text;
      return Array.from({ length: roll(5) }, (_, i) => {
        const at = roll(now.length + 1);
        // (Only letters that were there before are taken out.)
        const most = /^[a-h]*/.exec(now.slice(at))?.[0].length ?? 0;
        const splice = { at, del: roll(most + 1), ins: roll(3) ? (letters[i] as string) : "" };
        now = applySplice(now, splice);
        return splice;
      });
    };
    const [theirs, mine] = [some("12345"), some("VWXYZ")];
    const [moved, own] = cross(theirs, mine);
    const both = apply(apply(text, theirs), own);
    assert.equal(both, apply(apply(text, mine), moved), JSON.stringify({ text, theirs, mine }));
    for (const { ins } of [...theirs, ...mine]) assert.ok(both.includes(ins), JSON.stringify({ text, theirs, mine }));
  }
});

test("a change becomes the smallest splice, never half a letter", () => {
  assert.deepEqual(spliceBetween("Hello", "Hello there"), { at: 5, del: 0, ins: " there" });
  assert.deepEqual(spliceBetween("aa", "aaa"), { at: 2, del: 0, ins: "a" });
  assert.deepEqual(spliceBetween("The 😀 cat", "The 😁 cat"), { at: 4, del: 2, ins: "😁" });
  assert.deepEqual(spliceBetween("x𝄞", "x𐄞"), { at: 1, del: 2, ins: "𐄞" });
  assert.deepEqual(spliceBetween("abc", ""), { at: 0, del: 3, ins: "" });
  assert.ok(changesNothing(spliceBetween("same", "same")));
});

/** A page with one field, and the server's word on its way to it. */
class Page {
  field: string;
  /** The number of what it said last. */
  n = 0;
  shared: SharedText | null = null;
  readonly inbox: Array<() => void> = [];
  constructor(
    start: string,
    readonly id = "me",
  ) {
    this.field = start;
  }
  open(text: string, version?: number, seen?: Seen): SharedText {
    const host = {
      page: this.id,
      read: () => this.field,
      write: (splice: Splice) => void (this.field = applySplice(this.field, splice)),
      number: () => (this.n += 1),
    };
    this.shared = new SharedText(host, { text, version, seen });
    return this.shared;
  }
}

/** The server's side, as `src/together/mod.rs` does it. */
class Server {
  text: string | null = null;
  version = 0;
  private has: Seen = [];
  private log: Array<{ version: number; by: number; edits: Splice[] }> = [];
  constructor(private readonly pages: Page[]) {}
  say(by: number, word: TextWord): void {
    const page = this.pages[by] as Page;
    const name = [page.id, word.n] as const;
    if (this.text === null) {
      this.text = word.start ?? "";
      this.version = 0;
      this.log = [];
    } else if (word.base === null) {
      const { version, text, has } = this;
      page.inbox.push(() => page.shared?.whole(version, text, has));
      return;
    }
    const since = this.log.filter((past) => past.version > (word.base ?? 0) && past.by !== by);
    const [, edits] = cross(since.flatMap((past) => past.edits), word.edits);
    const start = this.text;
    this.text = edits.reduce(applySplice, this.text);
    this.version += 1;
    this.has = union(this.has, [name]);
    const { version } = this;
    this.log.push({ version, by, edits });
    for (const [index, other] of this.pages.entries()) {
      if (index === by) other.inbox.push(() => other.shared?.taken(version, []));
      else
        other.inbox.push(() => {
          if (!other.shared) {
            // Not typed in here yet: it was the text the first splice was for.
            other.open(version === 1 ? start : other.field);
          }
          if (other.shared?.heard(version, edits, version === 1 ? start : undefined, name, []) === false) other.shared.whole(this.version, this.text ?? "", this.has);
        });
    }
  }
}

test("pages that type at once end with one text", () => {
  for (let seed = 0; seed < 80; seed += 1) {
    const roll = dice(seed);
    const start = seed % 2 ? "one two three" : "";
    const pages = ["a", "b", "c"].map((id) => new Page(start, id));
    const server = new Server(pages);
    const send = (index: number): void => {
      const page = pages[index] as Page;
      const word = page.shared?.next();
      if (word) server.say(index, word);
    };
    for (let step = 0; step < 500; step += 1) {
      const index = roll(pages.length);
      const page = pages[index] as Page;
      const what = roll(3);
      if (what === 0 && step < 400) {
        const before = page.field;
        const at = roll(before.length + 1);
        const del = roll(Math.min(3, before.length - at) + 1);
        page.field = applySplice(before, { at, del, ins: ["", "a", "bc", "😀"][roll(4)] ?? "" });
        if (!page.shared) page.open(before);
      } else if (what === 1) send(index);
      else page.inbox.shift()?.();
    }
    for (let round = 0; round < 400; round += 1) {
      for (const [index, page] of pages.entries()) {
        page.inbox.shift()?.();
        send(index);
      }
    }
    for (const [index, page] of pages.entries()) {
      assert.equal(page.inbox.length, 0);
      if (server.text !== null) assert.equal(page.field, server.text, `seed ${seed}, page ${index}`);
    }
  }
});

test("after the connection was lost, what was typed goes into the server's text once", () => {
  // The answer never came, and another page typed in front: did the server
  // have the words?
  const back = (arrived: boolean, text: string): [Page, SharedText] => {
    const page = new Page("Shopping: milk");
    const shared = page.open("Shopping: milk");
    page.field = "Shopping: milk, eggs";
    assert.deepEqual(shared.next(), { n: 1, base: null, edits: [{ at: 14, del: 0, ins: ", eggs" }], start: "Shopping: milk" });
    assert.equal(shared.next(), null, "one at a time");
    shared.lost();
    page.field = "Shopping: milk, eggs, tea";
    assert.equal(shared.next(), null, "nothing before that is known");
    shared.whole(7, text, arrived ? [["me", 1]] : []);
    assert.equal(page.field, "My shopping: milk, eggs, tea");
    return [page, shared];
  };
  const [, late] = back(false, "My shopping: milk");
  assert.deepEqual(late.next(), { n: 2, base: 7, edits: [{ at: 17, del: 0, ins: ", eggs, tea" }], has: [["me", 1]] });
  const [page, shared] = back(true, "My shopping: milk, eggs");
  assert.deepEqual(shared.next(), { n: 2, base: 7, edits: [{ at: 23, del: 0, ins: ", tea" }] });
  assert.ok(shared.taken(8, []));
  assert.equal(shared.next(), null);
  // One that this page did not hear of is noticed.
  assert.equal(shared.heard(10, [{ at: 0, del: 0, ins: "x" }], undefined, ["b", 2], []), false);
  assert.equal(shared.heard(9, [{ at: 0, del: 3, ins: "" }], undefined, ["b", 1], []), true);
  assert.equal(page.field, "shopping: milk, eggs, tea");
  // Words that went into another text than this one: the whole is needed.
  page.field = "shopping: milk, eggs, tea!";
  assert.equal(shared.next()?.base, 9);
  assert.equal(shared.taken(14, []), false);
});

test("whose words a text has, and which of them another one lacks", () => {
  const all = union([["a", 3], ["b", 9]], [["c", 1], ["a", 2]]);
  assert.deepEqual(all, [["b", 9], ["c", 1], ["a", 3]], "who typed last comes last");
  assert.deepEqual(missing([["a", 4], ["b", 9], ["d", 4]], all), [["a", 4], ["d", 4]]);
  assert.deepEqual(union(all, [["c", 5], ["c", 2]]), [["b", 9], ["a", 3], ["c", 5]]);
  assert.ok(covers(all, [["a", 3], ["c", 1]]) && covers([], []));
  assert.ok(!covers(all, [["a", 4]]) && !covers(all, [["d", 1]]));
  const many = Array.from({ length: 100 }, (_, n) => [`p-${n}`, n + 1] as const);
  assert.deepEqual([union(many, []).length, union([], many)[0]], [48, ["p-52", 53]]);
  // The first and the last of each page's, who typed last at the end.
  assert.deepEqual(ends([["a", 4], ["b", 2], ["a", 7], ["a", 5], ["c", 1]]), [["b", 2], ["a", 4], ["a", 7], ["c", 1]]);
  // A full list leaves out those who typed before all in it: their words are there all the same.
  const full = many.slice(-48);
  const mine: Seen = [["p-3", 4], ["p-9", 10], ["p-60", 61], ["p-new", 5]];
  assert.deepEqual(missing(mine, allOf(full, [], mine)), [["p-new", 5]]);
  assert.deepEqual(missing(mine, allOf(full.slice(1), [], mine)), [["p-3", 4], ["p-9", 10], ["p-new", 5]], "one that is not full says all");
  assert.deepEqual(missing(mine, allOf(full, [["p-new", 6]], mine)), [], "nor what was in its file");
  assert.equal(allOf(full, [["p-file", 7]], mine).length, 51, "and nothing of either is cut");
});

/** Somebody types `count` words here one after the other, and takes letters out again (`p-a` by name). */
function typedOn(text: SharedText, start: string, count: number, from = 1): string {
  let now = start;
  for (let i = 0; i < count; i += 1) {
    const word = `word${i} `;
    const edits = [{ at: now.length, del: 0, ins: `${word}wrng ` }, { at: now.length + word.length, del: 5, ins: "" }, { at: i, del: 1, ins: "" }];
    now = edits.reduce(applySplice, now);
    assert.ok(text.heard(i + 1, edits, i ? undefined : start, ["p-a", from + i], []));
  }
  return now;
}

test("a passage with many letters taken out that came with a file is there once", () => {
  const start = "x".repeat(400);
  const page = new Page(start);
  const text = page.open(start);
  text.saved(5);
  const passage = typedOn(text, start, 90);
  assert.equal(page.field, passage);
  page.field += "mine";
  text.lost();
  // Meanwhile the file was saved with all of that, and somebody who only knows the file types in it.
  assert.ok(text.whole(3, `new ${passage}`, [["p-c", 2]], 9));
  assert.equal(page.field, `new ${passage}mine`);
  const word = text.next();
  assert.deepEqual(word?.edits, [{ at: passage.length + 4, del: 0, ins: "mine" }]);
  assert.deepEqual(word?.has, [["p-a", 1], ["p-a", 90]], "and the server hears whose words it has");
});

test("a device comes back to a large document in little time", () => {
  const start = Array.from({ length: 30_000 }, (_, i) => `line ${i} of a long document\n`).join("");
  const page = new Page(start);
  const text = page.open(start);
  text.saved(5);
  const passage = typedOn(text, start, 300);
  text.lost();
  const began = performance.now();
  assert.ok(text.whole(3, `new ${passage}`, [["p-c", 2]], 9));
  assert.ok(performance.now() - began < 2_500, `${performance.now() - began} ms`);
  assert.equal(page.field, `new ${passage}`);
});

test("after many pages a returning one asks once, and brings back nothing that was taken out", () => {
  const page = new Page("start");
  const text = page.open("start", 1);
  const has: Seen = Array.from({ length: 49 }, (_, i) => [`p-${i}`, i + 1] as const);
  for (const [i, by] of has.entries()) assert.ok(text.heard(i + 2, [{ at: 0, del: i ? 1 : 0, ins: "abc"[i % 3] as string }], undefined, by, []));
  text.lost();
  // The first of them is not in the server's list any more; somebody took a letter out since.
  assert.ok(text.whole(60, "start", has.slice(1)));
  assert.equal(page.field, "start");
  page.field = "start!";
  assert.deepEqual(text.next(), { n: 1, base: 60, edits: [{ at: 5, del: 0, ins: "!" }] });
});

test("a text that began again on a page that had heard less takes nothing away", () => {
  const page = new Page("a");
  const text = page.open("a", 10);
  for (const [n, letter] of [..."bcdef"].entries()) assert.ok(text.heard(11 + n, [{ at: 1 + n, del: 0, ins: letter }], undefined, ["b", n + 1], []));
  assert.equal(page.field, "abcdef");
  assert.deepEqual([text.origin?.all, text.origin?.seen], [true, [["b", 5]]]);
  text.lost();
  page.field = "abcdef, more";
  // The other one had heard up to "abc", and typed on by itself: "> abc".
  assert.ok(text.whole(2, "> abc", [["b", 2], ["c", 7]]));
  assert.equal(page.field, "> abcdef, more");
  // What the server's text lacks goes there, and says whose it is.
  assert.deepEqual(text.next(), { n: 1, base: 2, edits: [{ at: 5, del: 0, ins: "def, more" }], has: [["b", 3], ["b", 5]] });
  assert.ok(text.taken(3, []));
  assert.deepEqual([text.origin?.all, text.origin?.seen], [true, [["c", 7], ["b", 5], ["me", 1]]]);
  assert.equal(text.next(), null);
  // It began again with the first one, and somebody replaced that: what was typed here stays all the same.
  text.lost();
  assert.ok(text.whole(1, "other", [["d", 1]]));
  assert.equal(page.field, "> otherbcdef, more");
});

test("a text of which this page knows nothing", () => {
  const start = "My shopping list: milk, bread";
  // Much of it is the same: what stands in one of them stays.
  const page = new Page(start);
  const text = page.open(start, 4, [["x", 3]]);
  page.field = `${start}!`;
  text.lost();
  assert.ok(text.whole(2, "My shopping list: milk, eggs, bread", [["d", 1]]));
  assert.equal(page.field, "My shopping list: milk, eggs, bread!");
  // Quite another one takes its place, and the app hears that words are gone. (The last ones were on no way yet: they stay.)
  text.lost();
  assert.equal(text.whole(1, "0123456789", [["e", 1]]), false);
  assert.equal(page.field, "0123456789!");
  assert.deepEqual(text.next(), { n: 1, base: 1, edits: [{ at: 10, del: 0, ins: "!" }] });
});

test("files are known by their time, and changes that are given up are gone", () => {
  const page = new Page("one");
  const text = page.open("one");
  text.saved(5);
  assert.deepEqual([text.knows(5), text.knows(6), text.isAfter(4), text.isAfter(5)], [true, false, true, false]);
  assert.equal(text.origin, null, "just the file");
  page.field = "one, two";
  assert.ok(text.next());
  assert.ok(text.taken(1, [["me", 1]]));
  text.saved(6);
  page.field = "one, two, three";
  assert.ok(text.next());
  assert.ok(text.taken(2, [["me", 2]]));
  assert.deepEqual(text.origin?.seen, [["me", 2]]);
  // Back to the file as it was saved: its words are still known, later ones are not.
  page.field = "one, two";
  text.back("one, two", 6);
  assert.deepEqual([text.origin?.seen, text.knows(6), text.known], [[["me", 1]], true, false]);
  // A file this page never had, read anew: its words have the file's name.
  page.field = "one, two, and more";
  text.filed(8);
  assert.deepEqual(text.origin?.seen, [["me", 1], ["p-file", 8]]);
});
