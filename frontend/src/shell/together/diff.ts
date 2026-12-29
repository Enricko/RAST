// What makes one text of another, in as few and small pieces as it takes:
// words typed at two places are two changes, so that what somebody else types
// between them at the same time stays.

import { applySplice, changesNothing, spliceBetween, type Splice } from "./text";

/** More differences than this, and the piece is taken as one. */
const MAX_LINES = 400;
const MAX_LETTERS = 160;
/** Longer pieces are not looked at letter by letter. */
const MAX_PIECE = 2_000;

interface Hunk {
  /** `from`..`to` of the one list give way to `start`..`end` of the other. */
  from: number;
  to: number;
  start: number;
  end: number;
}

/** The shortest way from `a` to `b` (Myers), or null when it is longer than `most`. */
function shortest(a: ArrayLike<unknown>, b: ArrayLike<unknown>, most: number): Hunk[] | null {
  const [n, m] = [a.length, b.length];
  const limit = Math.min(n + m, most);
  const mid = limit + 1;
  const reach = new Int32Array(2 * mid + 1);
  const trail: Int32Array[] = [];
  for (let d = 0; d <= limit; d += 1) {
    trail.push(reach.slice(mid - d - 1, mid + d + 2));
    for (let k = -d; k <= d; k += 2) {
      const down = k === -d || (k !== d && (reach[mid + k - 1] as number) < (reach[mid + k + 1] as number));
      let x = down ? (reach[mid + k + 1] as number) : (reach[mid + k - 1] as number) + 1;
      while (x < n && x - k < m && a[x] === b[x - k]) x += 1;
      reach[mid + k] = x;
      if (x >= n && x - k >= m) return walkBack(trail, n, m);
    }
  }
  return null;
}

/** The steps of the way that was found, from its end. */
function walkBack(trail: Int32Array[], n: number, m: number): Hunk[] {
  const hunks: Hunk[] = [];
  let [x, y] = [n, m];
  for (let d = trail.length - 1; d > 0; d -= 1) {
    const reach = trail[d] as Int32Array;
    const at = (k: number): number => reach[k + d + 1] as number;
    const k = x - y;
    const down = k === -d || (k !== d && at(k - 1) < at(k + 1));
    const before = down ? k + 1 : k - 1;
    const px = at(before);
    const py = px - before;
    // One element taken out or put in at (px, py); equal ones follow it.
    const step = down ? { from: px, to: px, start: py, end: py + 1 } : { from: px, to: px + 1, start: py, end: py };
    const next = hunks.at(-1);
    if (next && next.from === step.to && next.start === step.end) {
      next.from = step.from;
      next.start = step.start;
    } else hunks.push(step);
    [x, y] = [px, py];
  }
  return hunks;
}

/** Where each element of `parts` begins, and where the last one ends. */
function offsets(parts: readonly string[]): number[] {
  const all = [0];
  for (const part of parts) all.push((all.at(-1) as number) + part.length);
  return all;
}

function pieces(before: string, after: string, split: (text: string) => string[], most: number): Splice[] | null {
  const [a, b] = [split(before), split(after)];
  const hunks = shortest(a, b, most);
  if (!hunks) return null;
  const [ofA, ofB] = [offsets(a), offsets(b)];
  return hunks.map((hunk) => {
    const at = ofA[hunk.from] as number;
    return { at, del: (ofA[hunk.to] as number) - at, ins: after.slice(ofB[hunk.start], ofB[hunk.end]) };
  });
}

/** One changed piece, letter by letter if it is small. */
function letters(piece: Splice, before: string): Splice[] {
  const text = before.slice(piece.at, piece.at + piece.del);
  const all = spliceBetween(text, piece.ins);
  if (changesNothing(all)) return [];
  const moved = { ...all, at: piece.at + all.at };
  if (all.del === 0 || all.ins === "" || all.del > MAX_PIECE || all.ins.length > MAX_PIECE) return [moved];
  const old = text.slice(all.at, all.at + all.del);
  const small = pieces(old, all.ins, (part) => Array.from(part), MAX_LETTERS);
  return small ? small.map((splice) => ({ ...splice, at: moved.at + splice.at })) : [moved];
}

const lines = (text: string): string[] => text.match(/[^\n]*\n|[^\n]+$/g) ?? [];

/**
 * What makes `after` of `before`, one after the other: from the end to the
 * front, so that each one's place is that in `before`.
 */
export function splicesBetween(before: string, after: string): Splice[] {
  const all = spliceBetween(before, after);
  if (changesNothing(all)) return [];
  // Typed on, or taken out: one piece.
  if (all.del === 0 || all.ins === "") return [all];
  const old = before.slice(all.at, all.at + all.del);
  const whole = { ...all, at: 0 };
  const parts = old.includes("\n") || all.ins.includes("\n") ? pieces(old, all.ins, lines, MAX_LINES) : [whole];
  return (parts ?? [whole]).flatMap((piece) => letters(piece, old)).map((splice) => ({ ...splice, at: all.at + splice.at }));
}

/** Whether `after` is `text` with more in it, and lacks nothing of it. */
export function hasAll(after: string, text: string): boolean {
  return splicesBetween(text, after).every(({ del }) => del === 0);
}

/** Fewer letters than this between two changes are alike by chance. */
const MIN_SAME = 4;

/** Where two texts differ, from the end to the front: `splicesBetween`, but what is alike by chance is not told apart. */
export function placesBetween(text: string, after: string): Splice[] {
  const splices = splicesBetween(text, after);
  if (splices.every(({ del }) => !del)) return splices;
  const places: Splice[] = [];
  for (const { at, del, ins } of splices) {
    const last = places.at(-1);
    const end = at + del;
    if (last && last.at - end < MIN_SAME) places[places.length - 1] = { at, del: last.at + last.del - at, ins: ins + text.slice(end, last.at) + last.ins };
    else places.push({ at, del, ins });
  }
  return places;
}

/**
 * Both texts in one, when nobody knows which of them took something out:
 * whatever stands in one of them stays. (Null: they have little in common.)
 */
export function joined(one: string, other: string): string | null {
  const isAlike = (splices: Splice[], a: number, b: number): boolean => 2 * (a - splices.reduce((sum, { del }) => sum + del, 0)) >= Math.min(a, b);
  const all = placesBetween(one, other);
  if (!isAlike(all, one.length, other.length)) return null;
  let text = one;
  for (const piece of (one + other).includes("\n") ? (pieces(one, other, lines, MAX_LINES) ?? all) : all) {
    const old = one.slice(piece.at, piece.at + piece.del);
    const inside = placesBetween(old, piece.ins);
    if (isAlike(inside, old.length, piece.ins.length)) {
      for (const { at, del, ins } of inside) text = applySplice(text, { at: piece.at + at + del, del: 0, ins });
      continue;
    }
    // Lines that are not alike follow each other.
    const gap = old.includes("\n") || piece.ins.includes("\n") ? (old.endsWith("\n") ? "" : "\n") : "";
    text = applySplice(text, { at: piece.at + piece.del, del: 0, ins: gap + piece.ins });
  }
  return text;
}
