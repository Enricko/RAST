// Where a pointer is, said so that another screen can show it at the same
// thing: the element under it and the place in that, and the place in the
// window for a page that has no such element (another layout, another list).

import type { Pointer } from "./line";
import { findByPath, pathOf } from "../window-view";

/** A box on the desktop, in its pixels. */
export interface Box {
  left: number;
  top: number;
  width: number;
  height: number;
}

export interface Spot {
  x: number;
  y: number;
}

const round1 = (value: number): number => Math.round(value * 10) / 10;

function inside(box: Box, spot: Spot): [number, number, number, number] {
  return [round1(spot.x - box.left), round1(spot.y - box.top), round1(box.width), round1(box.height)];
}

/** The same place in a box that may have another size. */
export function placeIn(box: Box, [x, y, w, h]: [number, number, number, number]): Spot {
  return {
    x: box.left + (w > 0 ? (x / w) * box.width : x),
    y: box.top + (h > 0 ? (y / h) * box.height : y),
  };
}

/** How long a found element is taken for the same without looking again. */
const FOUND_MS = 1_000;

/** Names elements for the others; most moves stay in the same one. */
export class SpotNames {
  private last: { el: Element; root: Element; path: string | null; at: number } | null = null;

  constructor(private readonly boxOf: (el: Element) => Box) {}

  /** The pointer at `spot`, over `el` in `root` (a window, or the desktop with `key` null). */
  say(key: string | null, root: Element, el: Element, spot: Spot): Pointer {
    const at: Pointer = { i: inside(this.boxOf(root), spot) };
    if (key !== null) at.w = key;
    const now = Date.now();
    if (!this.last || this.last.el !== el || this.last.root !== root || now - this.last.at > FOUND_MS) {
      const path = el === root ? null : pathOf(el, root);
      this.last = { el, root, path: path !== null && path.length <= 600 ? path : null, at: now };
    }
    if (this.last.path) {
      at.e = this.last.path;
      at.o = inside(this.boxOf(el), spot);
    }
    return at;
  }
}

/** Finds the place another page means. */
export class SpotFinder {
  private found: { path: string; root: Element; el: Element | null; at: number } | null = null;

  constructor(private readonly boxOf: (el: Element) => Box) {}

  spot(at: Pointer, root: Element): Spot {
    if (at.e !== undefined && at.o) {
      const el = this.element(root, at.e);
      if (el) {
        const box = this.boxOf(el);
        // An element that is not shown here has no size.
        if (box.width > 0 && box.height > 0) return placeIn(box, at.o);
      }
    }
    return placeIn(this.boxOf(root), at.i);
  }

  /** The element, as looked up lately. */
  element(root: Element, path: string): Element | null {
    const now = Date.now();
    const known = this.found;
    if (known && known.path === path && known.root === root && now - known.at < FOUND_MS && (known.el === null || known.el.isConnected)) {
      return known.el;
    }
    const el = findByPath(root, path);
    this.found = { path, root, el, at: now };
    return el;
  }
}

/** One step of a smooth way from `from` to `to`, `ms` after the last one. */
export function glide(from: number, to: number, ms: number, pace = 45): number {
  if (Math.abs(to - from) < 0.3) return to;
  return to + (from - to) * Math.exp(-ms / pace);
}
