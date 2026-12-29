// Text that several pages type in at once: the page's side of
// `src/together/text.rs`.
//
// What a person types here goes to the server as splices of the text the
// server last had, all in one word; the server puts the words of all pages in
// one order, and each page moves the others' over what it has not sent or not
// heard back about. So everybody's words stay, also those typed in a place
// that somebody else takes out, and all end with the same text. Both sides
// follow the vectors in `tests/fixtures/together-text.json`.

import type { TextOrigin } from "../../core/app";
import { joined, placesBetween, splicesBetween } from "./diff";
import { covers, FILE, lastOf, missing, union, type Seen } from "./seen";

/** `del` UTF-16 units at `at` give way to `ins`. */
export interface Splice {
  at: number;
  del: number;
  ins: string;
}

export const NOTHING: Splice = { at: 0, del: 0, ins: "" };

export function changesNothing(splice: Splice): boolean {
  return splice.del === 0 && splice.ins === "";
}

export function applySplice(text: string, splice: Splice): string {
  return text.slice(0, splice.at) + splice.ins + text.slice(splice.at + splice.del);
}

const isHigh = (unit: number): boolean => unit >= 0xd800 && unit < 0xdc00;
const isLow = (unit: number): boolean => unit >= 0xdc00 && unit < 0xe000;

/** The smallest splice that makes `after` of `before` (never half a letter). */
export function spliceBetween(before: string, after: string): Splice {
  if (before === after) return NOTHING;
  const least = Math.min(before.length, after.length);
  let head = 0;
  while (head < least && before.charCodeAt(head) === after.charCodeAt(head)) head += 1;
  if (head > 0 && isHigh(before.charCodeAt(head - 1))) head -= 1;
  let tail = 0;
  while (tail < least - head && before.charCodeAt(before.length - 1 - tail) === after.charCodeAt(after.length - 1 - tail)) tail += 1;
  if (tail > 0 && isLow(before.charCodeAt(before.length - tail))) tail -= 1;
  return { at: head, del: before.length - tail - head, ins: after.slice(head, after.length - tail) };
}

/**
 * `splice` for a text that `other` changed already; both were made for the
 * same text. `first`: this one comes first in the server's order, which
 * decides whose words stand first where both typed at the same place. (None
 * of it may be left, or two pieces, one after the other: what the other one
 * typed inside the words that this one takes out stays.)
 */
export function over(splice: Splice, other: Splice, first: boolean): Splice[] {
  const typed = other.ins.length;
  const end = splice.at + splice.del;
  const otherEnd = other.at + other.del;
  const some = (...pieces: Splice[]): Splice[] => pieces.filter((piece) => !changesNothing(piece));
  if (splice.at === other.at && splice.del === other.del) return some({ at: first ? splice.at : splice.at + typed, del: 0, ins: splice.ins });
  if (end <= other.at) return [splice];
  if (splice.at >= otherEnd) return [{ ...splice, at: splice.at + typed - other.del }];
  if (splice.at <= other.at && otherEnd <= end) {
    if (!typed) return some({ ...splice, del: splice.del - other.del });
    return some({ ...splice, del: other.at - splice.at }, { at: splice.at + splice.ins.length + typed, del: end - otherEnd, ins: "" });
  }
  if (other.at <= splice.at && end <= otherEnd) return some({ at: other.at + typed, del: 0, ins: splice.ins });
  if (splice.at < other.at) return [{ ...splice, del: other.at - splice.at }];
  return [{ at: other.at + typed, del: end - otherEnd, ins: splice.ins }];
}

/**
 * `theirs` for a text that has `mine` already, and `mine` for one that has
 * `theirs`; each is one after the other, and both were made for the same text.
 */
export function cross(theirs: Splice[], mine: Splice[]): [theirs: Splice[], mine: Splice[]] {
  let left = mine;
  const moved: Splice[] = [];
  for (const one of theirs) {
    let parts = [one];
    const next: Splice[] = [];
    for (const own of left) {
      const [part] = parts;
      if (!part) next.push(own);
      else if (parts.length === 1) {
        next.push(...over(own, part, false));
        parts = over(part, own, true);
      } else {
        const [passed, after] = cross(parts, [own]);
        parts = passed;
        next.push(...after);
      }
    }
    moved.push(...parts);
    left = next;
  }
  return [moved, left];
}

/** What a page says about a text (`base` null: it knows of none at the server). */
export interface TextWord {
  /** The page's number of it. */
  n: number;
  base: number | null;
  /** All that the server did not hear yet, one after the other. */
  edits: Splice[];
  /** With `base` null: the text they were made for. */
  start?: string;
  /** Whose words the text has with this, as far as the server may not know. */
  has?: Seen;
  /** It has all that was in the file of this time then. */
  file?: number;
}

/** Words that came into a text: whose they are, and the way from the text before them to the one with them. */
export interface Layer {
  seen: Seen;
  edits: Splice[];
}

/** The way from a text of the server back to the one before it. */
export interface Step {
  /** Whose words the one before has. */
  seen: Seen;
  back: Splice[];
}

/** A file that the text was, by its time, and whose words it had. */
export interface TextFile {
  of: number;
  seen: Seen;
}

const apply = (text: string, edits: Splice[]): string => edits.reduce(applySplice, text);
const flat = (layers: Layer[]): Splice[] => layers.flatMap(({ edits }) => edits);
const letters = (edits: Splice[]): number => edits.reduce((sum, { del, ins }) => sum + del + ins.length, 0);

/** What takes the splices back, the first of which was made for `text`. */
function backFrom(text: string, splices: Splice[]): Splice[] {
  let now = text;
  const back = splices.map((splice): Splice => {
    const { at, del, ins } = splice;
    const undo = { at, del: ins.length, ins: now.slice(at, at + del) };
    now = applySplice(now, splice);
    return undo;
  });
  return back.reverse();
}

/** The layers for a text that `theirs` changed already. */
function onTop(theirs: Splice[], layers: Layer[]): Layer[] {
  let now = theirs;
  return layers.map((layer) => {
    const [moved, edits] = cross(now, layer.edits);
    now = moved;
    return { ...layer, edits };
  });
}

/** How the words of two pages part: what both have, one after the other, then `common`, and on top of it what only this one has. */
interface Parted {
  both: Layer[];
  common: string;
  own: Layer[];
}

/**
 * Parts what came into `start` one after the other by whether somebody else
 * `has` it as well, who is asked for each, with what it changes in the text
 * that both have so far. (Null: one of them is not all of one kind.)
 */
function apart(start: string, layers: Layer[], has: (layer: Layer, common: string, edits: Splice[]) => boolean | null): Parted | null {
  let [text, common] = [start, start];
  const both: Layer[] = [];
  // Leads from the text to the one that both have, the newest first.
  let undo: Layer[] = [];
  for (const layer of layers) {
    let { edits } = layer;
    const after = undo.map((one) => {
      const [back, moved] = cross(one.edits, edits);
      edits = moved;
      return { ...one, edits: back };
    });
    const isTheirs = has(layer, common, edits);
    if (isTheirs === null) return null;
    if (isTheirs) {
      undo = after;
      both.push({ ...layer, edits });
      common = apply(common, edits);
    } else undo.unshift({ ...layer, edits: backFrom(text, layer.edits) });
    text = apply(text, layer.edits);
  }
  const own: Layer[] = [];
  for (const layer of undo) {
    own.unshift({ ...layer, edits: backFrom(text, layer.edits) });
    text = apply(text, layer.edits);
  }
  return { both, common, own };
}

/** One change of somebody's words, or a part of it. `isIn`: whether theirs has it (null: a change that takes letters out). */
interface Piece extends Layer {
  isIn: boolean | null;
}

/** More places where letters were taken out are not looked at one by one. */
const MAX_PIECES = 60;

/**
 * The changes of `layers` one by one, for the text `common`, and which of the
 * letters that they put into it stand in `theirs`, too.
 */
function piecesOf(common: string, layers: Layer[], theirs: string): Piece[] {
  // Which change each letter of the text is from (0: none of them), and where in it.
  let owners: Array<readonly [change: number, at: number]> = [{ length: common.length }].flatMap(({ length }) => Array.from({ length }, () => [0, 0] as const));
  let [here, changes] = [common, 0];
  for (const { at, del, ins } of flat(layers)) {
    changes += 1;
    const change = changes;
    owners = [...owners.slice(0, at), ...Array.from({ length: ins.length }, (_, k) => [change, k] as const), ...owners.slice(at + del)];
    here = applySplice(here, { at, del, ins });
  }
  const isIn = Array.from({ length: changes + 1 }, () => new Set<number>());
  const lacks = placesBetween(here, theirs);
  for (const [i, [change, at]] of owners.entries()) if (!lacks.some((place) => place.at <= i && i < place.at + place.del)) isIn[change]?.add(at);
  const pieces: Piece[] = [];
  changes = 0;
  for (const { seen, edits } of layers) {
    for (const { at, del, ins } of edits) {
      changes += 1;
      if (del) pieces.push({ seen, edits: [{ at, del, ins: "" }], isIn: null });
      for (let from = 0, to = 0; from < ins.length; from = to) {
        const same = isIn[changes]?.has(from) ?? false;
        while (to < ins.length && (isIn[changes]?.has(to) ?? false) === same) to += 1;
        pieces.push({ seen, edits: [{ at: at + from, del: 0, ins: ins.slice(from, to) }], isIn: same });
      }
    }
  }
  return pieces;
}

/** Words of `own` may be in `text` by other names, which came with a file. */
function inFile(parted: Parted, text: string): Parted {
  if (!parted.own.length) return parted;
  const pieces = piecesOf(parted.common, parted.own, text);
  if (pieces.filter((piece) => piece.isIn === null).length > MAX_PIECES) return parted;
  const way = (from: string): number => letters(splicesBetween(from, text));
  const nearer = apart(parted.common, pieces, (piece, common, edits) => {
    // (Letters that somebody took out there as well: it is so much nearer without them.)
    return (piece as Piece).isIn ?? way(apply(common, edits)) === way(common) - letters(edits);
  });
  if (!nearer) return parted;
  // (What came at once goes there at once.)
  const own: Layer[] = [];
  for (const { seen, edits } of nearer.own) {
    const last = own.at(-1);
    if (last?.seen === seen) last.edits.push(...edits);
    else own.push({ seen, edits: [...edits] });
  }
  return { ...nearer, own };
}

const sizeOf = ({ back }: Step): number => back.reduce((sum, { ins }) => sum + ins.length, 0);

/** So far back a page finds what it had in common with another one: this many changes, and letters they took away. */
const MAX_STEPS = 500;
const MAX_STEPS_LENGTH = 500_000;
/** So many texts back a file is looked for. */
const MAX_RECALL = 30;
/** Files known besides the first one. */
const MAX_FILES = 30;
/** Splices in one word: more become a single one. */
const MAX_EDITS = 400;

export interface TextHost {
  /** What the server knows this page by. */
  page: string;
  /** What stands in the field: the truth for what is typed here. */
  read(): string;
  /** What comes from the others, as a splice of that. */
  write(splice: Splice): void;
  /** The number of the next word this page says. */
  number(): number;
}

/** What a shared text begins with here. */
export interface TextStart {
  text: string;
  /** The server's text by this version is that (none: the server is asked, or has none). */
  version?: number;
  /** Whose words it has (none: it is the first of `files`). */
  seen?: Seen;
  unsure?: Layer[];
  past?: Step[];
  /** The file it began as, and those it became. */
  files?: TextFile[];
}

/** One text as this page has it. */
export class SharedText {
  /** The server's text, as of `version` (null: the text both had when it was last there). */
  private server: string;
  version: number | null;
  /** Whose words `server` has, and the way back from it: each text before has what the ones before that have. */
  private seen: Seen;
  private readonly past: Step[] = [];
  private pastLength = 0;
  private files: TextFile[];
  /** The time of the last file that `server` surely has all of. */
  private time = 0;
  /** On its way to the server, and the number of it. */
  private sent: Splice[] | null = null;
  private n = 0;
  /**
   * Older words that may be missing in the server's text, one after the other
   * on top of it: what was on its way when the line broke, and words of
   * others that a text lacks which began again on a page that had not heard
   * them. The server gets them with the next word, unless another page that
   * has them is faster.
   */
  private unsure: Layer[];
  /** The line broke, and what the server has is not known yet. */
  private away = false;

  constructor(
    private readonly host: TextHost,
    { text, version, seen = [], unsure = [], past = [], files = [] }: TextStart,
  ) {
    this.server = text;
    this.version = version ?? null;
    this.seen = seen;
    this.unsure = unsure;
    this.files = files;
    for (const step of past) this.remember(step);
  }

  get known(): boolean {
    return this.version !== null;
  }

  /** Words are on their way to the server. */
  get sending(): boolean {
    return this.sent !== null;
  }

  /** Nothing typed here is on its way, or waits for it. */
  get still(): boolean {
    return this.sent === null && this.server === this.host.read();
  }

  /** What it takes to go on from a copy of the text as it stands here (null: it is a change of the file, and no more). */
  get origin(): TextOrigin | null {
    const { still, seen, server: text, past, files } = this;
    const unsure = this.doubts();
    if (!seen.length && !unsure.length && !past.length) return null;
    return { all: still && this.known, seen, unsure, past: [...past], files, ...(still ? {} : { text }) };
  }

  /** The server's text is `text` now, with the words of `seen`; `back` leads to the one before. */
  private step(text: string, seen: Seen, back = splicesBetween(text, this.server)): void {
    if (text !== this.server || !covers(this.seen, seen)) this.remember({ seen: this.seen, back });
    this.server = text;
    this.seen = seen;
  }

  /** The server has these too. */
  private add({ seen, edits }: Layer): void {
    this.step(apply(this.server, edits), union(this.seen, seen), backFrom(this.server, edits));
  }

  private remember(step: Step): void {
    this.past.push(step);
    this.pastLength += sizeOf(step);
    while (this.past.length > MAX_STEPS || this.pastLength > MAX_STEPS_LENGTH) this.pastLength -= sizeOf(this.past.shift() as Step);
  }

  /** Only the first `steps` of the way here are left, which lead to `text`. */
  private goBack(steps: number, text: string, seen: Seen): void {
    for (const step of this.past.splice(steps)) this.pastLength -= sizeOf(step);
    this.server = text;
    this.seen = seen;
  }

  /** The unsure words, and those sent last: they may not come through. */
  private doubts(): Layer[] {
    if (!this.sent) return this.unsure;
    const before = apply(this.server, flat(this.unsure));
    return [...this.unsure, { seen: [[this.host.page, this.n]], edits: splicesBetween(before, apply(this.server, this.sent)) }];
  }

  /** What was typed here and is not on its way yet, one after the other. */
  private unsent(): Splice[] {
    const [before, now] = [apply(this.server, this.sent ?? []), this.host.read()];
    const splices = splicesBetween(before, now);
    return splices.length > MAX_EDITS ? [spliceBetween(before, now)] : splices;
  }

  /** What to tell the server now, if anything (it is on its way then). */
  next(): TextWord | null {
    if (this.sent || this.away) return null;
    const edits = this.unsent();
    return edits.length ? this.word(edits) : null;
  }

  /** The text as it is here (nothing in it waits to be sent), for a server that has none. */
  offer(): TextWord {
    this.version = null;
    return this.word([]);
  }

  private word(edits: Splice[]): TextWord {
    this.sent = edits;
    this.n = this.host.number();
    const unsure = this.unsure.flatMap(({ seen }) => seen);
    const { n, server: start } = this;
    if (this.version === null) return { n, base: null, edits, start, ...(this.seen.length || unsure.length ? { has: union(this.seen, unsure) } : {}) };
    // (Each layer by itself, and the file: the server sees whether another
    // page brought one of them, by whatever names.)
    const file = this.files.reduce((last, { of }) => Math.max(last, of), 0);
    return { n, base: this.version, edits, ...(unsure.length ? { has: unsure, ...(file > this.time ? { file } : {}) } : {}) };
  }

  /**
   * The server took what this page sent, and the text has the words of
   * `seen`, too. False: it went into another text than the one here, which
   * was given up meanwhile; this page needs the whole one.
   */
  taken(version: number, seen: Seen): boolean {
    if (this.version !== null && version !== this.version + 1) {
      this.version = null;
      return false;
    }
    this.arrived();
    this.seen = union(this.seen, seen);
    this.version = version;
    this.time = Math.max(this.time, ...this.files.map(({ of }) => of));
    return true;
  }

  /** The unsure words, and those sent last, are in the text. */
  private arrived(): void {
    for (const layer of this.doubts()) this.add(layer);
    this.sent = null;
    this.unsure = [];
  }

  private newName(): Seen {
    return [[this.host.page, this.host.number()]];
  }

  /** What stands here is about to be saved, and the server does not hear all of it: its words get a number all the same. */
  named(): void {
    this.arrived();
    this.becomes(this.newName());
  }

  /** The field shows the file as of `of`, read anew. */
  filed(of: number): void {
    this.arrived();
    this.becomes([[FILE, of]]);
    this.away = false;
    this.saved(of);
  }

  private becomes(seen: Seen): void {
    const text = this.host.read();
    if (text !== this.server) this.step(text, union(this.seen, seen));
    this.version = null;
  }

  /** The changes are given up: it is the file as of `of` again, `text`. */
  back(text: string, of: number): void {
    let at = this.past.length;
    let [now, seen] = [this.server, this.seen];
    while (now !== text && at > 0) {
      at -= 1;
      const step = this.past[at] as Step;
      [now, seen] = [apply(now, step.back), step.seen];
    }
    if (now !== text) [seen, this.files] = [[], []];
    this.goBack(at, text, seen);
    this.saved(of);
    this.version = null;
    this.sent = null;
    this.unsure = [];
    this.away = false;
  }

  /** The server's text was saved, as the file of the time `of`. */
  saved(of: number): void {
    this.isFile(of, this.seen);
  }

  private isFile(of: number, seen: Seen): void {
    const known = this.files.find((file) => file.of === of);
    const file = { of, seen: union(known?.seen ?? [], seen) };
    const [first, ...others] = known ? this.files.map((one) => (one === known ? file : one)) : [...this.files, file];
    this.files = first ? [first, ...others.slice(-MAX_FILES)] : [];
  }

  /** `text` is the file as of `of`. Is it one of the last texts here? */
  recall(text: string, of: number): void {
    let [now, seen] = [this.server, this.seen];
    for (const step of this.past.slice(-MAX_RECALL).reverse()) {
      if (now === text) break;
      [now, seen] = [apply(now, step.back), step.seen];
    }
    if (now === text) this.isFile(of, seen);
  }

  /** Whether the text here has all words of the file of that time. */
  knows(of: number): boolean {
    return this.files.some((file) => file.of === of);
  }

  /** Whether all of this began later than the file of the time `of`. */
  isAfter(of: number): boolean {
    return (this.files[0]?.of ?? 0) > of;
  }

  /**
   * Another page's word, in the server's order: `by` is its name, `start`
   * the text it begins with, and `has` whose words came with it as well.
   * False: it is about a text this page does not have, or older words that
   * are here too came with it. Then it takes the whole text to see which.
   */
  heard(version: number, edits: Splice[], start: string | undefined, by: Seen[number], has: Seen): boolean {
    const follows = start !== undefined ? start === this.server : this.version !== null && version === this.version + 1;
    const seen = union(has, [by]);
    if (!follows || this.unsure.some((layer) => missing(layer.seen, seen).length < layer.seen.length)) return false;
    const mine = this.unsent();
    // (It begins with the text here: whatever words that has, by which names ever.)
    if (start !== undefined) this.seen = union(this.seen, has.filter(([page]) => page !== by[0]));
    this.add({ seen, edits });
    this.version = version;
    this.away = false;
    this.unsure = onTop(edits, this.unsure);
    let theirs = edits;
    if (this.sent) [theirs, this.sent] = cross(theirs, this.sent);
    this.show(theirs, mine);
    return true;
  }

  /** Put what the others typed into the field, which has `mine` since. */
  private show(theirs: Splice[], mine: Splice[]): void {
    for (const splice of cross(theirs, mine)[0]) if (!changesNothing(splice)) this.host.write(splice);
  }

  /**
   * The server's whole text, which is a change of the file as of `of` and has
   * the words of `has`: this page missed something, or somebody else started
   * the text first. What was typed here goes into it.
   *
   * A text that began again may come from a page that had heard less than
   * this one: then it is put together from what both have, and what either
   * has more. False: it is quite another text, and what was here is gone.
   */
  whole(version: number, text: string, has: Seen, of = 0): boolean {
    const doubts = this.doubts();
    const names = doubts.reduce((all: Seen, { seen }) => union(all, seen), this.seen);
    if (text === this.host.read()) {
      // Just what stands here: the same words, by whatever names.
      this.arrived();
      this.step(text, union(this.seen, has));
      this.version = version;
      this.away = false;
      return true;
    }
    // Later files have what was in the earlier ones.
    const time = Math.max(of, lastOf(has, FILE));
    this.time = time;
    const file = this.files.reduce((last: TextFile | null, one) => (one.of <= time && one.of >= (last?.of ?? 0) ? one : last), null);
    const seen = union(file?.seen ?? [], has);
    const known = time ? union(seen, [[FILE, time]]) : seen;
    const parted = this.parted(known, doubts);
    this.sent = null;
    this.version = version;
    this.away = false;
    if (!parted) return this.joins(text, seen, apply(this.server, flat(doubts)), missing(names, known));
    // Words that came with a file may be in theirs by other names.
    const byFile = time > 0 && (file?.of !== time || parted.own.some((layer) => lastOf(layer.seen, FILE) > 0));
    const { common, own } = byFile ? inFile(parted, text) : parted;
    const lacks = own.flatMap((layer) => layer.seen.map(([page]) => page));
    this.goBack(parted.steps, parted.start, parted.had);
    for (const layer of parted.both) this.add(layer);
    this.step(text, union(seen, names.filter(([page]) => !lacks.includes(page))));
    const theirs = splicesBetween(common, text);
    const mine = splicesBetween(common, this.host.read());
    this.unsure = onTop(theirs, own);
    this.show(theirs, mine);
    return true;
  }

  /**
   * How this page and one with the words of `seen` part: from the newest of
   * the texts here that has nothing which it lacks (`start`, so many `steps`
   * from the first one, with the words of `had`). Null: that is not known.
   */
  private parted(seen: Seen, doubts: Layer[]): (Parted & { start: string; steps: number; had: Seen }) | null {
    const layers = [...doubts];
    let [start, had, steps] = [this.server, this.seen, this.past.length];
    while (!covers(seen, had)) {
      steps -= 1;
      const step = this.past[steps];
      if (!step) return null;
      layers.unshift({ seen: missing(had, step.seen), edits: backFrom(start, step.back) });
      start = apply(start, step.back);
      had = step.seen;
    }
    const parted = apart(start, layers, (layer) => {
      const lacks = missing(layer.seen, seen).length;
      // (Words of several people came at once, and it has some of them.)
      return lacks > 0 && lacks < layer.seen.length ? null : lacks === 0;
    });
    return parted && { ...parted, start, steps, had };
  }

  /**
   * Nobody knows what theirs and the text `here`, which has the words of
   * `lacks` too, had in common: what stands in one of them stays (false: they
   * are too different).
   */
  private joins(text: string, seen: Seen, here: string, lacks: Seen): boolean {
    const both = joined(here, text);
    const theirs = splicesBetween(here, both ?? text);
    const mine = splicesBetween(here, this.host.read());
    this.unsure = both === null || both === text ? [] : [{ seen: lacks.length ? lacks : this.newName(), edits: splicesBetween(text, both) }];
    this.goBack(0, text, seen);
    this.show(theirs, mine);
    return both !== null;
  }

  /** The server has no such text any more, and did not take what this page sent. */
  refused(): void {
    this.sent = null;
    this.version = null;
    this.away = false;
  }

  /** This page connected anew. Whether what it sent last came through, the whole text will tell. */
  lost(): void {
    this.unsure = this.doubts();
    this.sent = null;
    this.version = null;
    this.away = true;
  }
}
