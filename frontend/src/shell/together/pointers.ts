// The others' pointers on this screen: an arrow (or a dot for a finger) with
// a name, at the thing they point at, the words they say beside it, and a
// ring around the field they type in. They move smoothly between the places
// that arrive, and cost nothing while nobody moves.

import { stageSize, stageToClient } from "../../core/display";
import { h } from "../../core/dom";
import type { Pointer } from "./line";
import { SpotFinder, glide, type Box, type Spot } from "./place";

export interface PointerHost {
  /** Where they are drawn. */
  layer: HTMLElement;
  /** The window with this key, or the desktop (null: this page does not show it). */
  root(window: string | null): Element | null;
  /** An element's place on the desktop, in its pixels. */
  box(el: Element): Box;
  /** The window an element is in (null: none). */
  windowOf(el: Element): string | null;
  /** The field somebody types in. */
  field(window: string, field: string): Element | null;
  /** They move this window: the pointer sticks to it. */
  carries(p: number, window: string): boolean;
}

/** How often places are looked at again while pointers are shown (something scrolled or grew). */
const LOOK_MS = 300;
/** A pointer that stays where it is fades after this. */
const STILL_MS = 20_000;
/** Words stay beside a pointer this long, and longer for more of them. */
const SAID_MS = 5_000;
const SAID_PER_LETTER_MS = 60;
/** Room a name needs beside its pointer. */
const NAME_ROOM = 170;

const SVG = "http://www.w3.org/2000/svg";

function arrow(): SVGSVGElement {
  const svg = document.createElementNS(SVG, "svg");
  svg.setAttribute("viewBox", "0 0 20 22");
  svg.setAttribute("width", "20");
  svg.setAttribute("height", "22");
  svg.setAttribute("aria-hidden", "true");
  const path = document.createElementNS(SVG, "path");
  path.setAttribute("d", "M2 1.6 L17.4 11 L10.3 12.6 L6.6 19.2 Z");
  svg.appendChild(path);
  return svg;
}

interface Hand {
  p: number;
  el: HTMLElement;
  name: HTMLElement;
  said: HTMLElement;
  saidUntil: number;
  ring: HTMLElement;
  field: { window: string; field: string } | null;
  at: Pointer | null;
  finder: SpotFinder;
  x: number;
  y: number;
  shown: boolean;
  movedAt: number;
}

const calm = (): boolean => window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;

export class Pointers {
  private readonly hands = new Map<number, Hand>();
  private frame = 0;
  private last = 0;
  private timer: number | undefined;

  /** `pace`: how slowly they glide (a hand that jumps to things is hard to follow). */
  constructor(
    private readonly host: PointerHost,
    private readonly pace?: number,
  ) {}

  /** Somebody is here, by this name and color. */
  show(p: number, name: string, color: number | "ai"): void {
    let hand = this.hands.get(p);
    if (!hand) {
      const label = h("span", { class: "together-name" });
      const said = h("span", { class: "together-said", hidden: true });
      const el = h("div", { class: "together-pointer", ariaHidden: true }, h("span", { class: "together-dot" }), label, said);
      el.prepend(arrow());
      const ring = h("div", { class: "together-ring", ariaHidden: true, hidden: true });
      el.hidden = true;
      this.host.layer.append(ring, el);
      hand = { p, el, name: label, said, saidUntil: 0, ring, field: null, at: null, finder: new SpotFinder(this.host.box), x: 0, y: 0, shown: false, movedAt: 0 };
      this.hands.set(p, hand);
    }
    hand.name.textContent = name;
    for (const el of [hand.el, hand.ring]) el.dataset.color = String(color);
  }

  gone(p: number): void {
    const hand = this.hands.get(p);
    if (!hand) return;
    this.hands.delete(p);
    hand.el.remove();
    hand.ring.remove();
    this.rest();
  }

  /** They point at something. */
  at(p: number, at: Pointer): void {
    const hand = this.hands.get(p);
    if (!hand) return;
    if (at.d && !hand.at?.d && hand.shown && !calm()) this.press(hand);
    hand.at = at;
    hand.movedAt = Date.now();
    hand.el.classList.toggle("is-touch", at.touch === true);
    hand.el.classList.toggle("is-down", at.d === true);
    hand.el.classList.remove("is-still");
    this.kick();
  }

  /** Their pointer left the page. */
  off(p: number): void {
    const hand = this.hands.get(p);
    if (!hand) return;
    hand.at = null;
    this.kick();
  }

  /** The field they type in (null: none). */
  typing(p: number, field: { window: string; field: string } | null): void {
    const hand = this.hands.get(p);
    if (!hand) return;
    hand.field = field;
    this.kick();
  }

  /** Words beside their pointer (false: it is not on this screen). */
  say(p: number, text: string): boolean {
    const hand = this.hands.get(p);
    if (!hand?.shown) return false;
    hand.said.textContent = text;
    hand.said.hidden = false;
    hand.saidUntil = Date.now() + SAID_MS + text.length * SAID_PER_LETTER_MS;
    this.kick();
    return true;
  }

  /** Something moved on this screen: the pointers stay at their things. */
  kick(): void {
    if (this.frame || this.hands.size === 0) return;
    this.last = 0;
    this.frame = window.requestAnimationFrame((now) => this.step(now));
  }

  /** Whether their pointer is on this screen. */
  sees(p: number): boolean {
    return this.hands.get(p)?.shown ?? false;
  }

  clear(): void {
    for (const p of [...this.hands.keys()]) this.gone(p);
  }

  private step(now: number): void {
    this.frame = 0;
    const ms = this.last ? Math.min(100, now - this.last) : 16;
    this.last = now;
    let moving = false;
    for (const hand of this.hands.values()) if (this.place(hand, ms)) moving = true;
    if (moving) this.frame = window.requestAnimationFrame((next) => this.step(next));
    this.rest();
  }

  /** Look again now and then while something is shown. */
  private rest(): void {
    const shown = [...this.hands.values()].some((hand) => hand.shown || hand.field);
    if (shown && this.timer === undefined) this.timer = window.setInterval(() => this.look(), LOOK_MS);
    if (!shown && this.timer !== undefined) {
      window.clearInterval(this.timer);
      this.timer = undefined;
    }
  }

  private look(): void {
    const now = Date.now();
    for (const hand of this.hands.values()) {
      if (!hand.said.hidden && now > hand.saidUntil) hand.said.hidden = true;
      if (hand.shown) {
        hand.el.classList.toggle("is-still", hand.said.hidden && now - hand.movedAt > STILL_MS);
        hand.el.classList.toggle("is-behind", this.behind(hand));
      }
    }
    if (document.visibilityState === "visible") this.kick();
  }

  /** A window of this screen lies over what they point at. */
  private behind(hand: Hand): boolean {
    const { x, y } = stageToClient(hand.x, hand.y);
    const top = document.elementFromPoint(x, y);
    return top !== null && this.host.windowOf(top) !== (hand.at?.w ?? null);
  }

  /** Move a pointer on its way; true while it is not there yet. */
  private place(hand: Hand, ms: number): boolean {
    this.placeRing(hand);
    const root = hand.at && this.host.root(hand.at.w ?? null);
    if (!hand.at || !root) {
      if (hand.shown) {
        hand.shown = false;
        hand.el.hidden = true;
      }
      return false;
    }
    const stage = stageSize();
    const spot = hand.finder.spot(hand.at, root);
    const target: Spot = {
      x: Math.min(Math.max(spot.x, 0), stage.width - 4),
      y: Math.min(Math.max(spot.y, 0), stage.height - 4),
    };
    const jump = !hand.shown || calm() || (hand.at.w !== undefined && this.host.carries(hand.p, hand.at.w));
    const [x, y] = jump ? [target.x, target.y] : [glide(hand.x, target.x, ms, this.pace), glide(hand.y, target.y, ms, this.pace)];
    if (!hand.shown) {
      hand.shown = true;
      hand.el.hidden = false;
    } else if (x === hand.x && y === hand.y) {
      return false;
    }
    hand.x = x;
    hand.y = y;
    hand.el.style.transform = `translate(${x.toFixed(1)}px, ${y.toFixed(1)}px)`;
    hand.el.classList.toggle("is-left", x > stage.width - NAME_ROOM);
    hand.el.classList.toggle("is-up", y > stage.height - 60);
    return x !== target.x || y !== target.y;
  }

  private placeRing(hand: Hand): void {
    const el = hand.field && this.host.field(hand.field.window, hand.field.field);
    const root = hand.field && this.host.root(hand.field.window);
    const box = el && root ? this.host.box(el) : null;
    const seen = box !== null && box.width > 0 && box.height > 0 && this.host.windowOf(el as Element) !== null;
    hand.ring.hidden = !seen;
    if (!seen || !box) return;
    // The part of the field its window shows.
    const frame = this.host.box(root as Element);
    const left = Math.max(box.left, frame.left);
    const top = Math.max(box.top, frame.top);
    const right = Math.min(box.left + box.width, frame.left + frame.width);
    const bottom = Math.min(box.top + box.height, frame.top + frame.height);
    hand.ring.hidden = right - left < 4 || bottom - top < 4;
    hand.ring.style.transform = `translate(${left.toFixed(1)}px, ${top.toFixed(1)}px)`;
    hand.ring.style.width = `${(right - left).toFixed(1)}px`;
    hand.ring.style.height = `${(bottom - top).toFixed(1)}px`;
  }

  private press(hand: Hand): void {
    const ripple = h("div", { class: "together-press", ariaHidden: true });
    ripple.dataset.color = hand.el.dataset.color ?? "0";
    ripple.style.left = `${hand.x.toFixed(1)}px`;
    ripple.style.top = `${hand.y.toFixed(1)}px`;
    this.host.layer.append(ripple);
    window.setTimeout(() => ripple.remove(), 500);
  }

  dispose(): void {
    this.clear();
    if (this.frame) window.cancelAnimationFrame(this.frame);
    this.frame = 0;
    window.clearInterval(this.timer);
    this.timer = undefined;
  }
}
