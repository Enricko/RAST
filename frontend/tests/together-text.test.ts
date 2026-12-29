// Shared text (src/shell/together/text.ts): both sides of the connection
// follow the same vectors, and pages that type at once end with one text.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { SharedText, applySplice, changesNothing, over, spliceBetween, type Splice, type TextWord } from "../src/shell/together/text";

interface Vector {
  name: string;
  text: string;
  first: Partial<Splice> & { at: number };
  second: Partial<Splice> & { at: number };
  both: string;
}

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
    assert.equal(applySplice(applySplice(v.text, first), over(second, first, false)), v.both, `${v.name}: in the server's order`);
    assert.equal(applySplice(applySplice(v.text, second), over(first, second, true)), v.both, `${v.name}: on the page that typed second`);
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
    assert.equal(
      applySplice(applySplice(text, first), over(second, first, false)),
      applySplice(applySplice(text, second), over(first, second, true)),
      JSON.stringify({ text, first, second }),
    );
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
  shared: SharedText | null = null;
  readonly inbox: Array<() => void> = [];
  constructor(start: string) {
    this.field = start;
  }
  open(start: string, version: number | null = null): SharedText {
    this.shared = new SharedText(
      () => this.field,
      (splice) => (this.field = applySplice(this.field, splice)),
      start,
      version,
    );
    return this.shared;
  }
}

/** The server's side, as `src/together/mod.rs` does it. */
class Server {
  text: string | null = null;
  version = 0;
  private log: Array<{ version: number; by: number; splice: Splice }> = [];
  constructor(private readonly pages: Page[]) {}
  say(by: number, word: TextWord): void {
    const page = this.pages[by] as Page;
    if (this.text === null) {
      this.text = word.start ?? "";
      this.version = 0;
      this.log = [];
    } else if (word.base === null) {
      const [version, text] = [this.version, this.text];
      page.inbox.push(() => page.shared?.whole(version, text));
      return;
    }
    let splice = word.splice;
    for (const past of this.log) if (past.version > (word.base ?? 0) && past.by !== by) splice = over(splice, past.splice, false);
    const start = this.text;
    this.text = applySplice(this.text, splice);
    this.version += 1;
    const version = this.version;
    this.log.push({ version, by, splice });
    for (const [index, other] of this.pages.entries()) {
      if (index === by) other.inbox.push(() => other.shared?.taken(version));
      else
        other.inbox.push(() => {
          if (!other.shared) {
            // Not typed in here yet: it was the text the first splice was for.
            other.open(version === 1 ? start : other.field);
          }
          if (other.shared?.heard(version, splice, version === 1 ? start : undefined) === false) other.shared.whole(this.version, this.text ?? "");
        });
    }
  }
}

test("pages that type at once end with one text", () => {
  for (let seed = 0; seed < 80; seed += 1) {
    const roll = dice(seed);
    const start = seed % 2 ? "one two three" : "";
    const pages = [new Page(start), new Page(start), new Page(start)];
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
    assert.deepEqual(shared.next(), { base: null, splice: { at: 14, del: 0, ins: ", eggs" }, start: "Shopping: milk" });
    assert.equal(shared.next(), null, "one at a time");
    shared.lost();
    page.field = "Shopping: milk, eggs, tea";
    assert.equal(shared.next(), null, "nothing before that is known");
    shared.whole(7, text, arrived);
    assert.equal(page.field, "My shopping: milk, eggs, tea");
    return [page, shared];
  };
  const [, late] = back(false, "My shopping: milk");
  assert.deepEqual(late.next(), { base: 7, splice: { at: 17, del: 0, ins: ", eggs, tea" } });
  const [page, shared] = back(true, "My shopping: milk, eggs");
  assert.deepEqual(shared.next(), { base: 7, splice: { at: 23, del: 0, ins: ", tea" } });
  assert.ok(shared.taken(8));
  assert.equal(shared.next(), null);
  // One that this page did not hear of is noticed.
  assert.equal(shared.heard(10, { at: 0, del: 0, ins: "x" }), false);
  assert.equal(shared.heard(9, { at: 0, del: 3, ins: "" }), true);
  assert.equal(page.field, "shopping: milk, eggs, tea");
  // Words that went into another text than this one: the whole is needed.
  page.field = "shopping: milk, eggs, tea!";
  assert.equal(shared.next()?.base, 9);
  assert.equal(shared.taken(14), false);
});
