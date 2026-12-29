// Documents an app keeps itself (Notepad), typed in on several pages at once:
// src/shell/together/texts.ts with pages on slow lines and a server that does
// what src/together/mod.rs does.
import { test } from "node:test";
import assert from "node:assert/strict";
import { applySplice, over, type Splice } from "../src/shell/together/text";
import { SharedTexts } from "../src/shell/together/texts";

type Word = Record<string, unknown>;

function dice(seed: number): (sides: number) => number {
  let state = seed + 0x6d2b79f5;
  return (sides) => {
    state = Math.imul(state ^ (state >>> 15), state | 1);
    state ^= state + Math.imul(state ^ (state >>> 7), state | 61);
    return (((state ^ (state >>> 14)) >>> 0) % 1_000_003) % sides;
  };
}

/** The file on the server's disk. */
interface Disk {
  text: string;
  at: number;
}

/** One page: its field, what the app knows of the file, and the line to the server. */
class Page {
  text: string;
  saved: string;
  at: number;
  readonly out: Word[] = [];
  readonly inbox: Array<() => void> = [];
  /** What the app hears another way than by the line: the file was saved. */
  readonly news: Array<() => void> = [];
  readonly later: Array<() => void> = [];
  /** Somebody types here right now: changes given up elsewhere stay. */
  typing = false;
  readonly instead: string[] = [];
  readonly texts: SharedTexts;
  open = true;

  constructor(readonly disk: Disk) {
    this.text = this.saved = disk.text;
    this.at = disk.at;
    const source = {
      start: () => this.saved,
      of: () => this.at,
      changed: () => this.text !== this.saved,
      theirs: () => undefined,
      taken: (of: number, instead: string | null) => {
        if (instead !== null) this.instead.push(instead);
        if (of > this.at) this.rebase(of);
      },
      givenUp: () => {
        if (this.typing) return false;
        this.text = this.saved;
        return true;
      },
    };
    this.texts = new SharedTexts(
      {
        read: () => (this.open ? this.text : null),
        write: (_window, _field, splice) => (this.text = applySplice(this.text, splice)),
        composing: () => false,
        source: () => (this.open ? source : null),
        *sources() {
          yield ["w", "+f"] as const;
        },
      },
      (word) => this.out.push(word),
      (act) => this.later.push(act),
    );
  }

  type(at: number, del: number, ins: string): void {
    this.text = applySplice(this.text, { at, del, ins });
    this.texts.typed("w", "+f", "");
  }

  save(): void {
    // Its words come first, and a save on another page a moment ago.
    if (!this.texts.sent("w", "+f") || this.at !== this.disk.at) return;
    this.disk.text = this.saved = this.text;
    this.disk.at += 1;
    this.at = this.disk.at;
    this.texts.settled("w", "+f");
  }

  /** The changes are given up here: this page shows the file. */
  giveUp(): void {
    this.text = this.saved;
    this.texts.dropped("w", "+f");
  }

  /** The line breaks and is back: what was on its way is lost, in both directions. */
  breaks(): void {
    this.out.length = this.inbox.length = 0;
    this.texts.connected();
  }

  /** The app hears that the file was saved at `at`. */
  rebase(at: number): void {
    if (this.disk.at !== at) return;
    // Its own words are on their way: the answer says what they are a change of.
    if (this.text !== this.saved && !this.texts.shares("w", "+f")) return;
    if (this.text === this.saved && this.text !== this.disk.text) {
      this.texts.fresh("w", "+f");
      this.text = this.saved = this.disk.text;
      this.at = at;
      // (Somebody may have typed since.)
      this.texts.shared("w", "+f");
      return;
    }
    this.saved = this.disk.text;
    this.at = at;
    this.texts.settled("w", "+f");
  }
}

class Server {
  private doc: { text: string; version: number; since: number; of: number; saved: boolean; log: Array<{ version: number; by: Page; splice: Splice }>; has: Map<Page, number> } | null = null;
  /** Versions go on when a text begins again: an older one is never taken for a new one. */
  private versions = 0;
  constructor(readonly pages: Page[]) {}

  /** There is nothing to save. */
  get settled(): boolean {
    return this.doc === null || this.doc.saved;
  }

  private whole(page: Page, n: number): void {
    const [k, version, text, of, saved, has] = ["w/+f", this.doc?.version ?? null, this.doc?.text ?? "", this.doc?.of, this.doc?.saved, this.doc?.has.get(page) ?? null];
    page.inbox.push(() => page.texts.whole(k, n, version, text, of, saved, has));
  }

  hear(page: Page, word: Word): void {
    const n = word.n as number;
    if (word.t === "whole") return this.whole(page, n);
    if (word.t === "forget") {
      this.doc = null;
      for (const other of this.pages) other.inbox.push(() => other.texts.forgotten("w/+f", other === page));
      return;
    }
    if (word.t === "end") {
      if (word.v === undefined) this.doc = null;
      if (!this.doc) return;
      this.doc.of = word.of as number;
      if (word.v === this.doc.version) this.doc.saved = true;
      return;
    }
    assert.equal(word.t, "text");
    let fresh: { start: string; of: number } | null = null;
    const start = word.b === null ? (word.start as string) : null;
    if (start !== null) {
      fresh = { start, of: word.of as number };
      if (!this.doc || (this.doc.saved && this.doc.of < fresh.of)) {
        const since = this.versions + 1;
        this.doc = { text: start, version: since, since, of: fresh.of, saved: false, log: [], has: this.doc?.has ?? new Map() };
      } else if (!this.doc.saved || this.doc.text !== start) return this.whole(page, n);
    }
    const doc = this.doc;
    if (!doc || (start === null && ((word.b as number) > doc.version || (word.b as number) < doc.since))) return this.whole(page, n);
    doc.saved = false;
    let splice: Splice = { at: word.at as number, del: word.del as number, ins: word.ins as string };
    for (const past of doc.log) if (start === null && past.version > (word.b as number) && past.by !== page) splice = over(splice, past.splice, false);
    doc.text = applySplice(doc.text, splice);
    doc.version += 1;
    this.versions = doc.version;
    doc.log.push({ version: doc.version, by: page, splice });
    doc.has.set(page, n);
    const version = doc.version;
    for (const other of this.pages) {
      if (other === page) other.inbox.push(() => other.texts.taken("w/+f", n, version));
      else other.inbox.push(() => other.texts.heard("w/+f", version, splice, fresh?.start, fresh?.of));
    }
  }
}

const deliver = (page: Page, server: Server): boolean => {
  const act = page.later.shift() ?? page.inbox.shift() ?? page.news.shift();
  if (act) act();
  const word = page.out.shift();
  if (word) server.hear(page, word);
  return Boolean(act || word);
};

const settle = (pages: Page[], server: Server): void => {
  let steps = 0;
  for (let quiet = 0; quiet < 2; ) {
    let any = false;
    for (const page of pages) {
      while (deliver(page, server)) {
        any = true;
        steps += 1;
        assert.ok(steps < 20_000, "they come to rest");
      }
    }
    quiet = any ? 0 : quiet + 1;
  }
};

test("a page that comes later gets the words that are not saved yet", () => {
  const disk = { text: "saved", at: 1 };
  const [a, b] = [new Page(disk), new Page(disk)];
  const server = new Server([a, b]);
  // Typed alone, before anybody else was there.
  a.text = "saved and more";
  a.texts.connected();
  b.texts.connected();
  settle([a, b], server);
  assert.equal(b.text, "saved and more");
  assert.deepEqual(b.instead, []);
  // Both type on.
  a.type(0, 0, "A ");
  b.type(b.text.length, 0, " B");
  settle([a, b], server);
  assert.equal(a.text, "A saved and more B");
  assert.equal(b.text, a.text);
});

test("a save on one page is a save for all", () => {
  const disk = { text: "", at: 1 };
  const [a, b] = [new Page(disk), new Page(disk)];
  const server = new Server([a, b]);
  a.type(0, 0, "hello");
  settle([a, b], server);
  a.save();
  settle([a, b], server);
  assert.ok(server.settled);
  // The other one types before it hears of the save.
  b.type(5, 0, "!");
  settle([a, b], server);
  b.rebase(disk.at);
  settle([a, b], server);
  assert.deepEqual([a.text, b.text], ["hello!", "hello!"]);
  assert.deepEqual([a.saved, b.saved], ["hello", "hello"]);
  // One who comes now gets the one change.
  const c = new Page(disk);
  server.pages.push(c);
  c.texts.shared("w", "+f");
  settle([a, b, c], server);
  assert.equal(c.text, "hello!");
});

test("a save waits for its words; what is typed meanwhile is a change of what was saved", () => {
  const disk = { text: "", at: 1 };
  const [a, b] = [new Page(disk), new Page(disk)];
  const server = new Server([a, b]);
  a.type(0, 0, "one");
  assert.ok(!a.texts.sent("w", "+f"), "still on their way");
  settle([a, b], server);
  assert.ok(a.texts.sent("w", "+f"));
  // The file is written; somebody types before the page hears so.
  disk.text = "one";
  disk.at = 2;
  a.type(3, 0, " two");
  a.saved = "one";
  a.at = 2;
  a.texts.settled("w", "+f");
  settle([a, b], server);
  assert.ok(!server.settled);
  b.rebase(2);
  settle([a, b], server);
  assert.deepEqual([b.text, b.saved], ["one two", "one"]);
  const c = new Page(disk);
  server.pages.push(c);
  c.texts.shared("w", "+f");
  settle([a, b, c], server);
  assert.equal(c.text, "one two");
  a.save();
  settle([a, b, c], server);
  assert.ok(server.settled);
  // The file is written by another program, and read anew by all.
  disk.text = "other";
  disk.at = 9;
  for (const page of [a, b, c]) {
    page.saved = page.text;
    page.rebase(9);
  }
  settle([a, b, c], server);
  assert.deepEqual([a.text, b.text, c.text], ["other", "other", "other"]);
  c.type(0, 0, "an");
  settle([a, b, c], server);
  assert.deepEqual([a.text, b.text], ["another", "another"]);
});

test("changes given up are gone for whoever comes next; own ones that gave way are told", () => {
  const disk = { text: "file", at: 1 };
  const [a, b] = [new Page(disk), new Page(disk)];
  const server = new Server([a, b]);
  a.type(4, 0, " x");
  settle([a, b], server);
  assert.equal(b.text, "file x");
  a.giveUp();
  settle([a, b], server);
  assert.ok(server.settled);
  assert.deepEqual([a.text, b.text], ["file", "file"], "for the others too");
  b.type(4, 0, "s");
  settle([a, b], server);
  assert.deepEqual([a.text, b.text], ["files", "files"], "and they do not come back");
  // Somebody who types in it goes on, and the others see that.
  b.typing = true;
  a.giveUp();
  b.type(5, 0, "!");
  settle([a, b], server);
  assert.deepEqual([a.text, b.text], ["files!", "files!"]);
  // Two who changed the file apart from each other: the first one's text shows.
  const [c, d] = [new Page(disk), new Page(disk)];
  const apart = new Server([c, d]);
  c.text = "file C";
  d.text = "D file";
  c.texts.connected();
  settle([c, d], apart);
  d.texts.connected();
  settle([c, d], apart);
  assert.deepEqual([c.text, d.text], ["file C", "file C"]);
  assert.deepEqual([c.instead, d.instead], [[], ["D file"]]);
});

test("words on their way when the line breaks arrive once, whether the server had them or not", () => {
  for (const arrived of [false, true]) {
    const disk = { text: "", at: 1 };
    const [a, b] = [new Page(disk), new Page(disk)];
    const server = new Server([a, b]);
    a.type(0, 0, "Hello ");
    settle([a, b], server);
    // A letter goes out, and nobody says that it came.
    a.type(6, 0, "abc");
    a.later.shift()?.();
    if (arrived) server.hear(a, a.out.shift() as Word);
    a.type(9, 0, " def");
    b.type(0, 0, "> ");
    a.breaks();
    settle([a, b], server);
    assert.deepEqual([a.text, b.text], ["> Hello abc def", "> Hello abc def"]);
    // The same with a whole text that this page hands in.
    const [c, d] = [new Page(disk), new Page(disk)];
    const other = new Server([c, d]);
    c.text = "typed alone";
    c.texts.connected();
    other.hear(c, c.out.shift() as Word);
    c.inbox.shift()?.();
    assert.equal(c.out[0]?.t, "text");
    if (arrived) other.hear(c, c.out.shift() as Word);
    c.type(0, 0, "! ");
    c.breaks();
    settle([c, d], other);
    assert.deepEqual([c.text, d.text], ["! typed alone", "! typed alone"]);
    assert.deepEqual([c.instead, d.instead], [[], []]);
  }
});

test("a save that the server did not hear of is told again", () => {
  const disk = { text: "", at: 1 };
  const [a, b] = [new Page(disk), new Page(disk)];
  const server = new Server([a, b]);
  a.type(0, 0, "x");
  settle([a, b], server);
  a.save();
  a.breaks();
  settle([a, b], server);
  assert.ok(server.settled);
});

test("pages on lines that break, that give changes up, end with one text", () => {
  for (let seed = 0; seed < 250; seed += 1) {
    const roll = dice(seed + 5_000);
    const disk = { text: "one two\nthree four\nfive", at: 1 };
    const pages = [new Page(disk), new Page(disk), new Page(disk)];
    const server = new Server(pages);
    for (let step = 0; step < 300; step += 1) {
      const page = pages[roll(pages.length)] as Page;
      const what = roll(16);
      if (what < 4 && step < 240) {
        const at = roll(page.text.length + 1);
        page.type(at, roll(Math.min(4, page.text.length - at) + 1), "xyz\n".slice(0, roll(5)));
      } else if (what === 4 && step < 240) {
        page.save();
        for (const other of pages) if (other !== page) other.news.push(() => other.rebase(disk.at));
      } else if (what === 5) page.breaks();
      else if (what === 6 && step < 240 && roll(4) === 0) {
        page.typing = false;
        page.giveUp();
      } else if (what === 7) page.typing = !page.typing;
      else deliver(page, server);
    }
    settle(pages, server);
    for (const page of pages) page.rebase(disk.at);
    settle(pages, server);
    for (const other of pages) assert.equal(other.text, pages[0]?.text, `seed ${seed}`);
  }
});

test("pages that type, save and come late all end with every word, also when lines break", () => {
  for (let seed = 0; seed < 600; seed += 1) {
    const roll = dice(seed);
    const disk = { text: seed % 3 ? "start" : "", at: 1 };
    const pages = [new Page(disk), new Page(disk)];
    const server = new Server(pages);
    const typed: string[] = [];
    for (let step = 0; step < 260; step += 1) {
      const page = pages[roll(pages.length)] as Page;
      const what = roll(12);
      if (what === 5 && seed >= 300) page.breaks();
      else if (what < 3 && step < 200) {
        const mark = String.fromCharCode(0x4e00 + typed.length);
        typed.push(mark);
        page.type(roll(page.text.length + 1), 0, mark);
      } else if (what === 3 && step < 200) {
        page.save();
        for (const other of pages) if (other !== page) other.news.push(() => other.rebase(disk.at));
      } else if (what === 4 && pages.length < 4 && step < 200) {
        const late = new Page(disk);
        pages.push(late);
        late.texts.shared("w", "+f");
      } else deliver(page, server);
    }
    settle(pages, server);
    for (const page of pages) page.rebase(disk.at);
    settle(pages, server);
    const [first, ...others] = pages as [Page, ...Page[]];
    for (const other of others) assert.equal(other.text, first.text, `seed ${seed}`);
    for (const mark of typed) assert.equal(first.text.split(mark).length, 2, `seed ${seed}: each word once`);
    for (const page of pages) assert.equal(page.saved, disk.text, `seed ${seed}`);
    assert.equal(server.settled, first.text === disk.text, `seed ${seed}: saved, or something to save`);
  }
});

test("pages that also delete and replace words end with one text", () => {
  for (let seed = 0; seed < 200; seed += 1) {
    const roll = dice(seed + 1_000);
    const disk = { text: "one two\nthree four\nfive", at: 1 };
    const pages = [new Page(disk), new Page(disk), new Page(disk)];
    const server = new Server(pages);
    for (let step = 0; step < 300; step += 1) {
      const page = pages[roll(pages.length)] as Page;
      const what = roll(9);
      if (what < 3 && step < 240) {
        const at = roll(page.text.length + 1);
        page.type(at, roll(Math.min(4, page.text.length - at) + 1), "xyz\n".slice(0, roll(5)));
      } else if (what === 3 && step < 240) {
        page.save();
        for (const other of pages) if (other !== page) other.news.push(() => other.rebase(disk.at));
      } else deliver(page, server);
    }
    settle(pages, server);
    for (const page of pages) page.rebase(disk.at);
    settle(pages, server);
    for (const other of pages) assert.equal(other.text, pages[0]?.text, `seed ${seed}`);
  }
});
