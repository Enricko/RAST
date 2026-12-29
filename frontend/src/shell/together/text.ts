// Text that several pages type in at once: the page's side of
// `src/together/text.rs`.
//
// What a person types here goes to the server as one splice of the text the
// server last had; the server puts the splices of all pages in one order, and
// each page moves the others' over what it has not sent or not heard back
// about. So everybody's words stay, and all end with the same text. Both sides
// follow the vectors in `tests/fixtures/together-text.json`.

import { splicesBetween } from "./diff";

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
 * decides whose words stand first where both typed at the same place.
 */
export function over(splice: Splice, other: Splice, first: boolean): Splice {
  const typed = other.ins.length;
  const end = splice.at + splice.del;
  const otherEnd = other.at + other.del;
  if (splice.at === other.at && splice.del === other.del) {
    return { at: first ? splice.at : splice.at + typed, del: 0, ins: splice.ins };
  }
  if (end <= other.at) return splice;
  if (splice.at >= otherEnd) return { ...splice, at: splice.at + typed - other.del };
  // What the other did is inside the words this one replaces.
  if (splice.at <= other.at && otherEnd <= end) return { ...splice, del: splice.del + typed - other.del };
  if (other.at <= splice.at && end <= otherEnd) return { at: other.at + typed, del: 0, ins: "" };
  if (splice.at < other.at) return { ...splice, del: other.at - splice.at };
  return { at: other.at + typed, del: end - otherEnd, ins: splice.ins };
}

/**
 * `theirs` for a text that has `mine` already; each is one after the other,
 * and both were made for the same text.
 */
export function across(theirs: Splice[], mine: Splice[]): Splice[] {
  let own = mine;
  const moved: Splice[] = [];
  for (const splice of theirs) {
    let one = splice;
    own = own.map((before) => {
      const after = over(before, one, false);
      one = over(one, before, true);
      return after;
    });
    if (!changesNothing(one)) moved.push(one);
  }
  return moved;
}

/** What a page says about a text (`base` null: it knows of none at the server). */
export interface TextWord {
  base: number | null;
  splice: Splice;
  /** With `base` null: the text the splice was made for. */
  start?: string;
}

/**
 * One text as this page has it. The field on the page is the truth for what
 * is typed here: `read` says what stands in it, and what comes from the
 * others is handed to `write` as a splice of that.
 */
export class SharedText {
  /** The server's text, as of `version` (null: the text both had when it was last there). */
  private server: string;
  version: number | null;
  /** On its way to the server, made for `server`. */
  private sent: Splice | null = null;

  constructor(
    private readonly read: () => string,
    private readonly write: (splice: Splice) => void,
    /** What the text was before anybody typed here. */
    start: string,
    version: number | null = null,
  ) {
    this.server = start;
    this.version = version;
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
    return this.sent === null && this.server === this.read();
  }

  private expected(): string {
    return this.sent ? applySplice(this.server, this.sent) : this.server;
  }

  /** What was typed here and is not on its way yet, one after the other. */
  private unsent(): Splice[] {
    return splicesBetween(this.expected(), this.read());
  }

  /** What to tell the server now, if anything (it is on its way then). */
  next(): TextWord | null {
    if (this.sent) return null;
    const splice = this.unsent()[0];
    if (!splice) return null;
    this.sent = splice;
    return this.version === null ? { base: null, splice, start: this.server } : { base: this.version, splice };
  }

  /** The text as it is here, for a server that has none. */
  offer(): TextWord {
    this.server = this.read();
    this.version = null;
    this.sent = NOTHING;
    return { base: null, splice: NOTHING, start: this.server };
  }

  /**
   * The server took what this page sent. False: into another text than the
   * one here, which was given up meanwhile; this page needs the whole one.
   */
  taken(version: number): boolean {
    if (this.version !== null && version !== this.version + 1) {
      this.version = null;
      return false;
    }
    this.server = this.expected();
    this.sent = null;
    this.version = version;
    return true;
  }

  /**
   * Another page's splice, in the server's order, `start` being the text it
   * begins with (false: it is about a text this page does not have).
   */
  heard(version: number, splice: Splice, start?: string): boolean {
    const follows = start !== undefined ? start === this.server : this.version !== null && version === this.version + 1;
    if (!follows) return false;
    const mine = this.unsent();
    this.server = applySplice(this.server, splice);
    this.version = version;
    let theirs = splice;
    if (this.sent) {
      const moved = over(theirs, this.sent, true);
      this.sent = over(this.sent, theirs, false);
      theirs = moved;
    }
    for (const shown of across([theirs], mine)) this.write(shown);
    return true;
  }

  /**
   * The server's whole text: this page missed something, or somebody else
   * started the text first. What was typed here goes into it. `arrived`: what
   * this page sent last is in it (it was not told so: the line broke).
   */
  whole(version: number, text: string, arrived = false): void {
    if (arrived) this.server = this.expected();
    const mine = splicesBetween(this.server, this.read());
    const theirs = splicesBetween(this.server, text);
    this.server = text;
    this.version = version;
    this.sent = null;
    for (const shown of across(theirs, mine)) this.write(shown);
  }

  /** The server has no such text any more, and did not take what this page sent. */
  refused(): void {
    this.sent = null;
    this.version = null;
  }

  /** This page connected anew. Whether what it sent last came through, the whole text will tell. */
  lost(): void {
    this.version = null;
  }
}
