// Documents an app keeps itself (Notepad), typed in on several pages at once:
// src/shell/together/texts.ts with pages on slow lines and a server that does
// what src/together/mod.rs does.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { TextOrigin } from "../src/core/app";
import { applySplice, cross, type Splice } from "../src/shell/together/text";
import { FILE, lastOf, union, type Seen } from "../src/shell/together/seen";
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

/** What one types in one go, unlike everything else, so that it can be counted. */
const wordOf = (i: number): string => [0, 1, 2, 3].map((k) => String.fromCharCode(0x4e00 + 4 * i + k)).join("");
const between = (roll: (sides: number) => number, text: string): number => 4 * roll(text.length / 4 + 1);

let pages = 0;
const newPage = (): string => `p-${(pages += 1)}`;

/** The file on the server's disk. */
interface Disk {
  text: string;
  at: number;
}

/** One page: its field, what the app knows of the file, and the line to the server. */
class Page {
  text: string;
  saved: string;
  /** The time of the file that `saved` is, and that of the one the next save may take the place of. */
  fileAt: number;
  at: number;
  readonly out: Word[] = [];
  readonly inbox: Array<() => void> = [];
  /** What the app hears another way than by the line: the file was saved. */
  readonly news: Array<() => void> = [];
  readonly later: Array<() => void> = [];
  /** Somebody types here right now, or a save runs: changes given up elsewhere stay. */
  typing = false;
  saves = 0;
  readonly instead: string[] = [];
  texts: SharedTexts;
  /** What the server knows it by: another one each time it loads. */
  id = newPage();
  /** What a text kept from before has of the others'. */
  origin: TextOrigin | null = null;
  /** What it was before it was saved here. */
  before: Array<{ of: number; text: string }> = [];
  open = true;
  /** No line: what is typed waits for it. */
  away = false;

  /** `plain`: a field like any other, whose text the app does not keep. */
  constructor(
    readonly disk: Disk,
    private readonly plain = false,
  ) {
    this.text = this.saved = disk.text;
    this.at = this.fileAt = disk.at;
    this.texts = this.share();
  }

  /** Its person did something in the window just now. */
  acted = true;

  private share(): SharedTexts {
    const { plain } = this;
    const source = {
      start: () => this.saved,
      of: () => this.fileAt,
      changed: () => this.text !== this.saved,
      origin: () => this.origin,
      before: () => this.before,
      theirs: () => undefined,
      taken: (of: number, instead: string | null) => {
        if (instead !== null) this.instead.push(instead);
        // (It reads the file first.)
        if (of !== this.fileAt || this.at < of) this.news.push(() => this.rebase(of, true));
      },
      givenUp: () => {
        if (this.typing || this.saves) return false;
        this.text = this.saved;
        return true;
      },
    };
    return new SharedTexts(
      this.id,
      {
        read: () => (this.open ? this.text : null),
        write: (_window, _field, splice) => (this.text = applySplice(this.text, splice)),
        composing: () => false,
        source: () => (this.open && !this.plain ? source : null),
        *sources() {
          if (!plain) yield ["w", "+f"] as const;
        },
        emptied: () => this.acted && this.text === "",
      },
      this,
      (act) => this.later.push(act),
    );
  }

  get connected(): boolean {
    return !this.away;
  }

  say(word: Word): void {
    this.out.push(word);
  }

  /** The file holds `text` since `at`. */
  private holds(text: string, at: number): void {
    if (at !== this.fileAt) this.before.push({ of: this.fileAt, text: this.saved });
    this.saved = text;
    this.fileAt = at;
  }

  type(at: number, del: number, ins: string): void {
    const before = this.text;
    this.text = applySplice(this.text, { at, del, ins });
    if (this.origin) this.origin = { ...this.origin, all: false };
    this.texts.typed("w", "+f", before);
  }

  /** `slow`: somebody may type before the page hears that the file is written. */
  save(slow = false): void {
    // Its words come first, and a save on another page a moment ago.
    if (!this.away && !this.texts.sent("w", "+f")) return;
    // (The file is not the one this text is a change of: somebody is asked.)
    if (this.at !== this.disk.at) return;
    const { text } = this;
    const over = this.texts.saving("w", "+f");
    this.saves += 1;
    const at = this.disk.at + 1;
    this.disk.text = text;
    this.disk.at = at;
    const wrote = (): void => {
      this.wrote(text, at);
      over();
    };
    if (slow) this.news.push(wrote);
    else wrote();
  }

  private wrote(text: string, at: number): void {
    this.saves -= 1;
    // (Another page saved it since, and that is known here.)
    if (at < this.fileAt) return;
    this.at = at;
    this.holds(text, at);
    this.texts.settled("w", "+f");
  }

  /** The file was changed by somebody who did not have what is typed here: a person has to choose. */
  get conflict(): boolean {
    return this.at !== this.disk.at;
  }

  /** The changes are given up here: this page shows the file. (Not while they are saved.) */
  giveUp(): void {
    if (this.saves) return;
    this.text = this.saved;
    this.texts.dropped("w", "+f");
  }

  /** The line breaks and is back: what was on its way is lost, in both directions. */
  breaks(): void {
    this.leaves();
    this.comesBack();
  }

  leaves(): void {
    this.away = true;
    this.out.length = this.inbox.length = 0;
  }

  comesBack(): void {
    this.away = false;
    this.out.length = this.inbox.length = 0;
    this.texts.connected();
  }

  /** The page loads again: the app has a draft of what was not saved. (`beside`: others were there when it was kept.) */
  reloads(beside: boolean): void {
    const origin = this.texts.origin("w", "+f");
    const draft = this.text !== this.saved;
    // (A draft of another file than the one that is there now is only offered.)
    if (draft && this.conflict) this.instead.push(this.text);
    const goesOn = draft && !this.conflict;
    this.origin = goesOn && origin ? { text: this.text, ...origin, all: origin.all && beside } : null;
    this.before = [];
    this.saved = this.disk.text;
    this.at = this.fileAt = this.disk.at;
    if (!goesOn) this.text = this.saved;
    this.later.length = this.news.length = this.saves = 0;
    this.leaves();
    this.id = newPage();
    this.texts = this.share();
  }

  /** The app hears that the file was saved at `at` (`told`: with the words both have, says the server). */
  rebase(at: number, told = false): void {
    // Without that somebody may have saved a text that lacks what is typed here.
    if (this.text !== this.saved && !told) return;
    this.at = at;
    const clean = this.text === this.saved;
    // It changed again since: whoever has changes is asked.
    if (this.conflict && !clean) return;
    this.at = this.disk.at;
    this.holds(this.disk.text, this.disk.at);
    if (clean && this.text !== this.saved) {
      this.text = this.saved;
      this.texts.fresh("w", "+f");
    }
    this.texts.settled("w", "+f");
  }
}

class Server {
  private doc: { text: string; version: number; since: number; of: number; saved: boolean; log: Array<{ version: number; by: Page; edits: Splice[] }>; has: Seen } | null = null;
  /** Versions go on when a text begins again: an older one is never taken for a new one. */
  private versions = 0;
  constructor(readonly pages: Page[]) {}

  /** Nobody was there, or RAST started again: its texts are gone. */
  forgets(): void {
    this.doc = null;
    this.versions = 0;
  }

  /** There is nothing to save. */
  get settled(): boolean {
    return this.doc === null || this.doc.saved;
  }

  private whole(page: Page, n: number): void {
    const { version: v = null, text, of, saved, has } = this.doc ?? {};
    const word = { k: "w/+f", n, v, text, of, saved, has };
    page.inbox.push(() => page.texts.whole(word));
  }

  hear(page: Page, word: Word): void {
    const n = word.n as number;
    if (word.t === "whole") return this.whole(page, n);
    if (word.t === "forget") {
      this.doc = null;
      for (const other of this.pages) if (!other.away) other.inbox.push(() => other.texts.forgotten("w/+f", other === page));
      return;
    }
    if (word.t === "end") {
      if (word.v === undefined) this.doc = null;
      if (!this.doc) return;
      const of = word.of as number;
      if (of < this.doc.of) return;
      const news = this.doc.of !== of;
      this.doc.of = of;
      this.doc.saved = word.v === this.doc.version;
      for (const other of this.pages) if (news && other !== page && !other.away) other.inbox.push(() => other.texts.saved({ k: "w/+f", of }));
      return;
    }
    assert.equal(word.t, "text");
    let fresh: { start: string; of: number } | null = null;
    const start = word.b === null ? (word.start as string) : null;
    if (start !== null) {
      fresh = { start, of: word.of as number };
      if (!this.doc || this.doc.of < fresh.of) {
        const since = this.versions + 1;
        this.doc = { text: start, version: since, since, of: fresh.of, saved: false, log: [], has: this.doc?.saved ? this.doc.has : [] };
      } else if (!this.doc.saved || this.doc.text !== start) return this.whole(page, n);
    }
    const doc = this.doc;
    // Another page brought the same words of others first.
    const brought = word.has as Seen | undefined;
    const file = (word.file as number | undefined) ?? 0;
    const inIt = (m: number): boolean => m <= Math.max(doc?.of ?? 0, lastOf(doc?.has ?? [], FILE));
    if (doc && start === null && (brought?.some(([one, m]) => lastOf(doc.has, one) >= m || (one === FILE && inIt(m))) || (file && inIt(file)))) return this.whole(page, n);
    if (!doc || (start === null && ((word.b as number) > doc.version || (word.b as number) < doc.since))) return this.whole(page, n);
    doc.saved = false;
    const since = doc.log.filter((past) => start === null && past.version > (word.b as number) && past.by !== page);
    const [, edits] = cross(since.flatMap((past) => past.edits), word.edits as Splice[]);
    doc.text = edits.reduce(applySplice, doc.text);
    doc.version += 1;
    this.versions = doc.version;
    doc.log.push({ version: doc.version, by: page, edits });
    doc.has = union(doc.has, [...(brought ?? []), ...(file ? [[FILE, file] as const] : []), [page.id, n]]);
    const has = fresh ? doc.has : brought;
    const news = { k: "w/+f", n, v: doc.version, ...(has ? { has } : {}) };
    const text = { ...news, page: page.id, edits, ...fresh };
    for (const other of this.pages) {
      if (other.away) continue;
      if (other === page) other.inbox.push(() => other.texts.taken({ t: "typed", ...news }));
      else other.inbox.push(() => other.texts.heard(text));
    }
  }
}

const deliver = (page: Page, server: Server): boolean => {
  const act = page.later.shift() ?? page.inbox.shift() ?? page.news.shift();
  if (act) act();
  if (page.away) page.out.length = 0;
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

test("a field that an app empties once its words are sent is empty for all", () => {
  const disk = { text: "", at: 1 };
  const all = [new Page(disk, true), new Page(disk, true)];
  const [a, b] = all as [Page, Page];
  const server = new Server(all);
  a.type(0, 0, "Send this");
  settle(all, server);
  assert.equal(b.text, "Send this");
  // It is sent, while the other one types on.
  a.text = "";
  b.type(9, 0, ", and more");
  assert.deepEqual(a.texts.look(), [["w", "+f"]]);
  assert.deepEqual(a.texts.look(), []);
  settle(all, server);
  assert.deepEqual([a.text, b.text], [", and more", ", and more"]);
  // Both send at once: it is empty, and stays so.
  a.text = b.text = "";
  for (const page of all) page.texts.look();
  settle(all, server);
  for (const page of all) assert.deepEqual(page.texts.look(), []);
  assert.deepEqual([a.text, b.text], ["", ""]);
  // One that is empty for another reason (the app built its page again) takes nothing from the other.
  a.type(0, 0, "Next");
  settle(all, server);
  b.acted = false;
  b.text = "";
  assert.deepEqual(b.texts.look(), []);
  settle(all, server);
  assert.equal(a.text, "Next");
});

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
  // Somebody types before the page hears that the file is written.
  a.save(true);
  a.type(3, 0, " two");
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
  for (const page of [a, b, c]) page.rebase(9);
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
  // Two who changed the file apart from each other: both changes are in.
  const [c, d] = [new Page(disk), new Page(disk)];
  const apart = new Server([c, d]);
  c.text = "file C";
  d.text = "D file";
  c.texts.connected();
  settle([c, d], apart);
  d.texts.connected();
  settle([c, d], apart);
  assert.deepEqual([c.text, d.text], ["D file C", "D file C"]);
  assert.deepEqual([c.instead, d.instead], [[], []]);
  // Also when it was not the same file: theirs are changes of the later one now.
  disk.text = "new file";
  disk.at = 9;
  const e = new Page(disk);
  apart.pages.push(e);
  e.text = "my new file";
  e.texts.connected();
  settle([c, d, e], apart);
  assert.deepEqual([c.text, d.text, e.text], Array(3).fill("my new D file C"));
  assert.deepEqual([c.instead, d.instead, e.instead], [[], [], []]);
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

test("words typed after the other device left are kept, though that one comes back first", () => {
  const disk = { text: "", at: 1 };
  const [phone, laptop] = [new Page(disk), new Page(disk)];
  const server = new Server([phone, laptop]);
  phone.type(0, 0, "Shopping: milk");
  settle([phone, laptop], server);
  // The phone is put away. The line of the laptop stays for a moment.
  phone.leaves();
  laptop.type(14, 0, ", eggs");
  laptop.type(0, 8, "To buy");
  settle([laptop], server);
  laptop.leaves();
  laptop.type(laptop.text.length, 0, ", tea");
  // Nobody is there: the server forgets. The phone comes first, with what it has.
  server.forgets();
  phone.comesBack();
  phone.type(14, 0, "!");
  settle([phone], server);
  assert.equal(phone.text, "Shopping: milk!");
  laptop.comesBack();
  settle([phone, laptop], server);
  assert.deepEqual([phone.text, laptop.text], ["To buy: milk!, eggs, tea", "To buy: milk!, eggs, tea"]);
  assert.deepEqual([phone.instead, laptop.instead], [[], []]);
  // A third one, away since the first words, finds it all: nothing doubles.
  const tablet = new Page(disk);
  server.pages.push(tablet);
  tablet.comesBack();
  settle([phone, laptop, tablet], server);
  assert.equal(tablet.text, laptop.text);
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
        page.save(roll(2) === 0);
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
  // (Up to four of them: a word may be there twice in rare cases, see above.)
  let [words, twice] = [0, 0];
  for (let seed = 0; seed < 600; seed += 1) {
    const roll = dice(seed);
    const disk = { text: seed % 3 ? "text" : "", at: 1 };
    const pages = [new Page(disk), new Page(disk)];
    const server = new Server(pages);
    const typed: string[] = [];
    for (let step = 0; step < 260; step += 1) {
      const page = pages[roll(pages.length)] as Page;
      const what = roll(12);
      if (what === 5 && seed >= 300) page.breaks();
      else if (what < 3 && step < 200) {
        const mark = wordOf(typed.length);
        typed.push(mark);
        page.type(between(roll, page.text), 0, mark);
      } else if (what === 3 && step < 200) {
        page.save(roll(2) === 0);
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
    words += typed.length;
    for (const mark of typed) {
      const times = first.text.split(mark).length - 1;
      assert.ok(times > 0, `seed ${seed}: ${mark} is gone`);
      if (times > 1) twice += 1;
    }
    for (const page of pages) assert.equal(page.saved, disk.text, `seed ${seed}`);
    assert.equal(server.settled, first.text === disk.text, `seed ${seed}: saved, or something to save`);
  }
  assert.ok(twice < words / 2_000, `${twice} of ${words}`);
});

test("devices that leave, sleep and load again keep every word once", () => {
  // Two devices always do. With three, words that several of them bring back
  // at once are there twice in rare cases, and never gone without a word.
  for (const devices of [2, 3]) {
    const counts = { words: 0, twice: 0, offered: 0 };
    for (let seed = 0; seed < 500; seed += 1) {
      const roll = dice(seed + 9_000);
      const disk = { text: seed % 3 ? "text" : "", at: 1 };
      const pages = Array.from({ length: devices }, () => new Page(disk));
      const server = new Server(pages);
      const typed: string[] = [];
      for (let step = 0; step < 220; step += 1) {
        const page = pages[roll(pages.length)] as Page;
        const what = roll(20);
        if (what < 5) {
          const mark = wordOf(typed.length);
          typed.push(mark);
          page.type(between(roll, page.text), 0, mark);
        } else if (what === 5) {
          if (page.away) page.comesBack();
          else page.leaves();
        } else if (what === 6 && roll(3) === 0) {
          // RAST starts again: what it said last still arrives.
          for (const one of pages) while (one.inbox.length) one.inbox.shift()?.();
          for (const one of pages) one.leaves();
        } else if (what === 7 && roll(4) === 0) {
          page.reloads(!page.away && pages.some((other) => other !== page && !other.away));
        } else deliver(page, server);
        if (pages.every((one) => one.away)) server.forgets();
      }
      for (const page of pages) if (page.away) page.comesBack();
      settle(pages, server);
      const first = pages[0] as Page;
      for (const other of pages) assert.equal(other.text, first.text, `seed ${seed}`);
      counts.words += typed.length;
      for (const mark of typed) {
        const times = first.text.split(mark).length - 1;
        if (times > 1) counts.twice += 1;
        if (times > 0) continue;
        counts.offered += 1;
        assert.ok(pages.some((page) => page.instead.some((words) => words.includes(mark))), `seed ${seed}, ${devices} devices: ${mark} is gone`);
      }
    }
    if (devices === 2) assert.deepEqual([counts.twice, counts.offered], [0, 0]);
    assert.ok(counts.twice < counts.words / 500 && counts.offered < counts.words / 50, JSON.stringify(counts));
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
        page.save(roll(2) === 0);
        for (const other of pages) if (other !== page) other.news.push(() => other.rebase(disk.at));
      } else deliver(page, server);
    }
    settle(pages, server);
    for (const page of pages) page.rebase(disk.at);
    settle(pages, server);
    for (const other of pages) assert.equal(other.text, pages[0]?.text, `seed ${seed}`);
  }
});
