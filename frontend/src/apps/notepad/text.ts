// Notepad's rules for text, apart from its window: line endings, what a
// file holds, where the caret is, finding and replacing, and what the window
// keeps of itself. Plain functions over strings, shared by the window and
// the tests.

import { fenced } from "../../core/ask-ai";

/** Line endings a file can have. */
export type Eol = "lf" | "crlf" | "cr";

export const EOL_LABEL: Record<Eol, string> = {
  crlf: "Windows (CRLF)",
  lf: "Unix (LF)",
  cr: "Macintosh (CR)",
};

const EOL_TEXT: Record<Eol, string> = { crlf: "\r\n", lf: "\n", cr: "\r" };

/** The byte-order mark some UTF-8 files start with. */
export const BOM = "﻿";

/** Largest file Notepad reads (RAST's text reads stop here). */
export const MAX_READ_BYTES = 4 * 1024 * 1024;

/** The line ending most lines of `raw` end with: LF when there are none. */
export function detectEol(raw: string): Eol {
  let crlf = 0;
  let lf = 0;
  let cr = 0;
  for (let i = raw.indexOf("\r"); i !== -1; i = raw.indexOf("\r", i + 1)) {
    if (raw.charCodeAt(i + 1) === 10) crlf++;
    else cr++;
  }
  for (let i = raw.indexOf("\n"); i !== -1; i = raw.indexOf("\n", i + 1)) lf++;
  lf -= crlf;
  if (crlf > 0 && crlf >= lf && crlf >= cr) return "crlf";
  if (cr > lf) return "cr";
  return "lf";
}

/** `raw` with every line ending as "\n" (what a text box holds). */
export function toLf(raw: string): string {
  return raw.indexOf("\r") === -1 ? raw : raw.replace(/\r\n?/g, "\n");
}

/** `text` ("\n" line endings) with the file's own line endings. */
export function withEol(text: string, eol: Eol): string {
  return eol === "lf" ? text : text.replace(/\n/g, EOL_TEXT[eol]);
}

/** What a file read as text holds, ready for the window. */
export interface Loaded {
  /** The text with "\n" line endings and without a byte-order mark. */
  text: string;
  eol: Eol;
  bom: boolean;
  /** Some bytes were not UTF-8: they show as U+FFFD, and saving writes that. */
  lossy: boolean;
}

export function loadText(content: string): Loaded {
  const bom = content.startsWith(BOM);
  const raw = bom ? content.slice(1) : content;
  return { text: toLf(raw), eol: detectEol(raw), bom, lossy: raw.includes("�") };
}

/** The bytes to write for `text`, in the file's line endings and mark. */
export function fileText(text: string, eol: Eol, bom: boolean): string {
  return (bom ? BOM : "") + withEol(text, eol);
}

/** Line and column (both from 1) of `offset`; a surrogate pair is one column. */
export function lineAndColumn(text: string, offset: number): { line: number; column: number } {
  const at = Math.max(0, Math.min(offset, text.length));
  let line = 1;
  let start = 0;
  for (let i = text.indexOf("\n"); i !== -1 && i < at; i = text.indexOf("\n", i + 1)) {
    line++;
    start = i + 1;
  }
  let column = 1;
  for (let i = start; i < at; i++) {
    const code = text.charCodeAt(i);
    if (code < 0xdc00 || code > 0xdfff) column++;
  }
  return { line, column };
}

/** How many lines `text` has (an empty text has one). */
export function lineCount(text: string): number {
  let lines = 1;
  for (let i = text.indexOf("\n"); i !== -1; i = text.indexOf("\n", i + 1)) lines++;
  return lines;
}

/** Where line `line` (from 1) starts; the last line for one past the end. */
export function lineStart(text: string, line: number): number {
  let start = 0;
  for (let n = 1; n < line; n++) {
    const next = text.indexOf("\n", start);
    if (next === -1) break;
    start = next + 1;
  }
  return start;
}

/** Characters in `text`: a surrogate pair counts once, a line break once. */
export function characterCount(text: string): number {
  let low = 0;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code >= 0xdc00 && code <= 0xdfff) low++;
  }
  return text.length - low;
}

/** What the Tab key puts in: a tab, or spaces to the next stop. */
export interface Indent {
  tabs: boolean;
  size: number;
}

/**
 * How `text` indents its lines, from its first lines. YAML takes no tabs,
 * Python and YAML files without indented lines get spaces, Makefiles keep
 * tabs, and everything else gets a tab, as in Windows Notepad.
 */
export function detectIndent(text: string, name: string): Indent {
  const lower = name.toLowerCase();
  const ext = lower.includes(".") ? lower.slice(lower.lastIndexOf(".") + 1) : "";
  const yaml = ext === "yml" || ext === "yaml";
  if (lower === "makefile" || ext === "mk") return { tabs: true, size: 8 };
  let tabLines = 0;
  let spaceLines = 0;
  const steps = new Map<number, number>();
  let previous = 0;
  let line = 0;
  for (let start = 0; start < text.length && line < 2000; line++) {
    const end = text.indexOf("\n", start);
    const stop = end === -1 ? text.length : end;
    let spaces = 0;
    while (start + spaces < stop && text.charCodeAt(start + spaces) === 32) spaces++;
    const first = text.charCodeAt(start + spaces);
    const blank = start + spaces >= stop;
    if (!blank) {
      if (text.charCodeAt(start) === 9) tabLines++;
      else if (spaces > 0 && first !== 42) {
        // (a leading "*" is a comment block's, not an indent)
        spaceLines++;
        const step = Math.abs(spaces - previous);
        if (step >= 2 && step <= 8) steps.set(step, (steps.get(step) ?? 0) + 1);
      }
      if (text.charCodeAt(start) !== 9) previous = spaces;
    }
    if (end === -1) break;
    start = end + 1;
  }
  let size = 0;
  let best = 0;
  for (const [step, count] of steps) {
    if (count > best || (count === best && step < size)) {
      size = step;
      best = count;
    }
  }
  if (yaml) return { tabs: false, size: size || 2 };
  if (tabLines > spaceLines) return { tabs: true, size: 4 };
  if (spaceLines > 0) return { tabs: false, size: size || 4 };
  if (ext === "py" || ext === "pyi") return { tabs: false, size: 4 };
  return { tabs: true, size: 4 };
}

/** What the Tab key inserts at `column` (from 1). */
export function indentText(indent: Indent, column: number): string {
  if (indent.tabs) return "\t";
  const size = Math.max(1, indent.size);
  return " ".repeat(size - ((column - 1) % size));
}

// ---------------------------------------------------------------- finding

export interface FindOptions {
  matchCase: boolean;
  wholeWord: boolean;
}

export interface Match {
  start: number;
  end: number;
}

/** At most this many matches are counted ("10,000+" past it). */
export const MAX_COUNTED = 10_000;

/** `text` as a literal pattern (only escapes the "u" flag accepts). */
function escapeRegExp(text: string): string {
  return text.replace(/[\\^$.*+?()[\]{}|/]/g, "\\$&");
}

/** A global search for `query`, or null when there is nothing to look for. */
export function searchFor(query: string, options: FindOptions): RegExp | null {
  if (query === "") return null;
  const body = escapeRegExp(query);
  const word = options.wholeWord ? `(?<![\\p{L}\\p{N}_])${body}(?![\\p{L}\\p{N}_])` : body;
  return new RegExp(word, options.matchCase ? "gu" : "giu");
}

/**
 * The next match at or after `from` (`backwards`: the last one that starts
 * before `from`), going round the end when `wrap` is set.
 */
export function findMatch(text: string, search: RegExp, from: number, backwards: boolean, wrap: boolean): Match | null {
  if (!backwards) {
    search.lastIndex = Math.max(0, Math.min(from, text.length));
    let found = search.exec(text);
    if (!found && wrap && from > 0) {
      search.lastIndex = 0;
      found = search.exec(text);
    }
    return found ? { start: found.index, end: found.index + found[0].length } : null;
  }
  const before = lastBefore(text, search, from);
  if (before || !wrap) return before;
  return lastBefore(text, search, text.length + 1);
}

function lastBefore(text: string, search: RegExp, limit: number): Match | null {
  let last: Match | null = null;
  search.lastIndex = 0;
  for (let found = search.exec(text); found && found.index < limit; found = search.exec(text)) {
    last = { start: found.index, end: found.index + found[0].length };
    if (found[0].length === 0) search.lastIndex++;
  }
  return last;
}

/** How many matches there are (up to MAX_COUNTED) and which one starts at `at`. */
export function countMatches(text: string, search: RegExp, at: number | null): { total: number; index: number; capped: boolean } {
  let total = 0;
  let index = 0;
  search.lastIndex = 0;
  for (let found = search.exec(text); found; found = search.exec(text)) {
    total++;
    if (at !== null && found.index === at) index = total;
    if (total >= MAX_COUNTED) return { total, index, capped: search.exec(text) !== null };
    if (found[0].length === 0) search.lastIndex++;
  }
  return { total, index, capped: false };
}

/** `text` with every match replaced by `replacement` (taken literally). */
export function replaceEvery(text: string, search: RegExp, replacement: string): { text: string; count: number } {
  let count = 0;
  search.lastIndex = 0;
  const next = text.replace(search, () => {
    count++;
    return replacement;
  });
  return { text: next, count };
}

// ----------------------------------------------------------------- naming

/** The last part of a RAST path. */
export function baseName(path: string): string {
  const trimmed = path.replace(/\/+$/, "");
  return trimmed.slice(trimmed.lastIndexOf("/") + 1) || "/";
}

/** The folder a RAST path is in ("/" for the home folder). */
export function parentOf(path: string): string {
  const trimmed = path.replace(/\/+$/, "");
  const at = trimmed.lastIndexOf("/");
  return at <= 0 ? "/" : trimmed.slice(0, at);
}

/** The lowest "Untitled" number that no open tab uses (1 is plain "Untitled"). */
export function nextUntitled(used: number[]): number {
  let n = 1;
  while (used.includes(n)) n++;
  return n;
}

export function untitledName(n: number): string {
  return n <= 1 ? "Untitled" : `Untitled ${n}`;
}

/** Time and date as Windows Notepad's F5 puts them in. */
export function timeAndDate(at: Date, locale?: string): string {
  const time = at.toLocaleTimeString(locale, { hour: "numeric", minute: "2-digit" });
  const date = at.toLocaleDateString(locale);
  return `${time} ${date}`;
}

// --------------------------------------------------------- the window's place

/** A tab as the window keeps it between reloads and devices. */
export interface SavedTab {
  /** A file's path. */
  path?: string;
  /** The file's time when this window saved it last. */
  at?: number;
  /** An unsaved new document: its draft's id in this browser. */
  draft?: string;
  /** Its number ("Untitled 2"), and the name it came with. */
  n?: number;
  name?: string;
}

/** What the window keeps (`ctx.saveState`) and accepts as `params`. */
export interface Place {
  tabs?: SavedTab[];
  /**
   * There are more than fit: a mark of each (`tabMark`), one after the
   * other. True: too many for that as well.
   */
  more?: string | true;
  /** Index of the tab in view. */
  active?: number;
  /** Open this file (File Station, RAST AI, other apps)… */
  path?: string;
  /** …at this line. */
  line?: number;
  /** Unsaved words that somebody gave up on another screen come back here: they are a draft in this browser. */
  back?: SavedTab;
}

/** The desktop keeps at most 4 KiB per window; this leaves room to spare. */
export const MAX_PLACE_BYTES = 3500;

/** Letters in a mark, and marks kept at most. */
const MARK = 6;
const MAX_MARKS = 150;

function bytes(value: unknown): number {
  return new TextEncoder().encode(JSON.stringify(value)).length;
}

/** What a tab is known by on every page: "f:<path>" for a file, "n:<id>" for a new document. */
export function tabKey(tab: SavedTab): string {
  return tab.path ? `f:${tab.path}` : `n:${tab.draft}`;
}

/** A tab's key in six letters: enough to say that it is open where its name does not fit. */
export function tabMark(key: string): string {
  let hash = 0x811c9dc5;
  for (let i = 0; i < key.length; i++) hash = Math.imul(hash ^ key.charCodeAt(i), 0x01000193) >>> 0;
  return hash.toString(36).padStart(MARK, "0").slice(-MARK);
}

/** The marks of a cut list (null: it does not say). */
export function marksOf({ more }: Place): string[] | null {
  return more === true ? null : (more?.match(new RegExp(`.{${MARK}}`, "g")) ?? []);
}

/** Whether the window has a tab by this key (null: its list was cut, and does not say). */
export function placeHas(place: Place, key: string): boolean | null {
  if (place.tabs?.some((tab) => tabKey(tab) === key)) return true;
  return marksOf(place)?.includes(tabMark(key)) ?? null;
}

/**
 * The window's place within `limit` bytes: the tab in view always, then as
 * many of the others as fit, in their order, and marks of the rest.
 * `others`: marks of tabs that only another page has by name (null: it may
 * have some).
 */
export function placeWithin(tabs: SavedTab[], active: number, others: string[] | null = [], limit = MAX_PLACE_BYTES): Place {
  const kept = tabs.map((tab, index) => ({ tab, index }));
  const marks = [...(others ?? [])];
  const place = (): Place => ({
    tabs: kept.map((k) => k.tab),
    ...(others === null || marks.length > MAX_MARKS ? { more: true } : marks.length ? { more: marks.join("") } : {}),
    active: Math.max(0, kept.findIndex((k) => k.index === active)),
  });
  let now = place();
  while (bytes(now) > limit && kept.length > 0) {
    let drop = kept.length - 1;
    if (drop > 0 && kept[drop]?.index === active) drop--;
    for (const { tab } of kept.splice(drop, 1)) marks.push(tabMark(tabKey(tab)));
    now = place();
  }
  return now;
}

function readTab(tab: unknown): SavedTab | null {
  if (!tab || typeof tab !== "object") return null;
  const t = tab as Record<string, unknown>;
  if (typeof t.path === "string" && t.path !== "") {
    return { path: t.path, ...(typeof t.at === "number" && t.at > 0 ? { at: t.at } : {}) };
  }
  if (typeof t.draft !== "string" || !/^[A-Za-z0-9-]{1,64}$/.test(t.draft)) return null;
  return {
    draft: t.draft,
    ...(typeof t.n === "number" && Number.isInteger(t.n) && t.n > 0 && t.n < 1000 ? { n: t.n } : {}),
    ...(typeof t.name === "string" && t.name.trim() !== "" ? { name: t.name.slice(0, 120) } : {}),
  };
}

/** `params` as a place: only the fields Notepad knows, of the right types. */
export function readPlace(params: unknown): Place {
  if (!params || typeof params !== "object") return {};
  const raw = params as Record<string, unknown>;
  const place: Place = {};
  if (typeof raw.path === "string" && raw.path.trim() !== "") place.path = raw.path;
  if (typeof raw.line === "number" && Number.isInteger(raw.line) && raw.line > 0) place.line = raw.line;
  const back = readTab(raw.back);
  if (back) place.back = back;
  if (Array.isArray(raw.tabs)) {
    place.tabs = raw.tabs.map(readTab).filter((tab): tab is SavedTab => tab !== null);
    if (raw.more === true || (typeof raw.more === "string" && /^[0-9a-z]+$/.test(raw.more) && raw.more.length <= MARK * MAX_MARKS)) place.more = raw.more;
    if (typeof raw.active === "number" && Number.isInteger(raw.active)) place.active = raw.active;
  }
  return place;
}

// ------------------------------------------------------------ RAST AI

/** A code block's language tag for `path` ("py", "yaml"), or none for plain text. */
function fenceTag(path: string): string {
  const name = baseName(path).toLowerCase();
  const dot = name.lastIndexOf(".");
  const ext = dot > 0 ? name.slice(dot + 1) : "";
  if (!/^[a-z0-9+#-]{1,12}$/.test(ext) || ["txt", "text", "log", "out", "err"].includes(ext)) return "";
  return ext;
}

/**
 * What RAST AI's message box starts with: the file, or the selected lines
 * as a code block (at most `max` characters of them). A new document has no
 * file RAST AI could read, so its words go along.
 */
export function askAbout(path: string | null, selection?: { text: string; from: number; to: number }, max = 12_000): string {
  if (!selection || !selection.text.trim()) return path ? `About my file ${path}: ` : "";
  const text = selection.text.length > max ? `${selection.text.slice(0, max)}\n…` : selection.text;
  const lines = selection.from === selection.to ? `line ${selection.from}` : `lines ${selection.from}–${selection.to}`;
  const where = path ? `my file ${path}` : "my unsaved document";
  return `About ${lines} of ${where}:\n${fenced(text, path ? fenceTag(path) : "")}\n\n`;
}
