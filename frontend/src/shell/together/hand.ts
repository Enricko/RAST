// This page's own pointer, told to the others while somebody looks: the
// mouse, a pen or a finger, over the page and over the frames in it (VS Code,
// a web page app), which the page itself hears nothing of.

import { clientToStage } from "../../core/display";
import { isProgram } from "../../core/dom";
import type { Pointer } from "./line";
import { SpotNames, type Box, type Spot } from "./place";

export interface HandHost {
  /** The layer of the windows (their frames are looked for there). */
  windows: HTMLElement;
  /** The window or the desktop an element is in. */
  rootOf(el: Element): { key: string | null; root: Element };
  box(el: Element): Box;
  /** Tell the others (null: the pointer left the page). */
  tell(at: Pointer | null): void;
  /** Somebody works in a frame of this window. */
  used(el: Element): void;
  /** A button or a finger went down in a frame. */
  pressed(frame: HTMLIFrameElement): void;
  /** The page in a frame took the focus. */
  took(frame: HTMLIFrameElement): void;
}

/** Places told in a second: smooth for the eye, light for the line. */
const EVERY_MS = 33;
/** A lifted finger stays this long. */
const LIFTED_MS = 900;
const WEB_PAGE = /^\/api\/appweb\//;

interface Move {
  spot: Spot;
  el: Element;
  down: boolean;
  touch: boolean;
}

export class Hand {
  private readonly names: SpotNames;
  private readonly cleanup: Array<() => void> = [];
  private readonly frames = new Map<HTMLIFrameElement, () => void>();
  private next: Move | null = null;
  private timer: number | undefined;
  private lifted: number | undefined;
  private toldAt = 0;
  private pointing = false;
  private running = false;

  constructor(private readonly host: HandHost) {
    this.names = new SpotNames(host.box);
  }

  start(): void {
    if (this.running) return;
    this.running = true;
    const listen = <T extends Event>(target: EventTarget, type: string, handler: (event: T) => void): void => {
      const options = { capture: true, passive: true };
      target.addEventListener(type, handler as EventListener, options);
      this.cleanup.push(() => target.removeEventListener(type, handler as EventListener, options));
    };
    const mouse = (event: PointerEvent): void => {
      if (event.pointerType === "touch" || isProgram(event)) return;
      const el = event.type === "pointermove" && event.buttons ? document.elementFromPoint(event.clientX, event.clientY) : event.target;
      if (el instanceof Element) this.move({ spot: clientToStage(event.clientX, event.clientY), el, down: (event.buttons & 1) === 1, touch: false });
    };
    for (const type of ["pointermove", "pointerdown", "pointerup"]) listen(window, type, mouse);
    // (Not when the pointer goes into a frame: `relatedTarget` is that frame.
    // A finger that is lifted leaves too: it stays for a moment, see `lift`.)
    listen<PointerEvent>(document.documentElement, "pointerleave", (event) => {
      if (event.target === document.documentElement && event.relatedTarget === null && event.pointerType !== "touch") this.leave();
    });
    const finger = (event: TouchEvent): void => {
      const touch = event.touches[0];
      if (!touch) {
        this.lift();
        return;
      }
      window.clearTimeout(this.lifted);
      const el = document.elementFromPoint(touch.clientX, touch.clientY) ?? event.target;
      if (el instanceof Element) this.move({ spot: clientToStage(touch.clientX, touch.clientY), el, down: true, touch: true });
    };
    for (const type of ["touchstart", "touchmove", "touchend", "touchcancel"]) listen(window, type, finger);
    // Frames: those that are there, and each one that loads.
    listen(this.host.windows, "load", (event) => {
      if (event.target instanceof HTMLIFrameElement) this.follow(event.target);
    });
    for (const frame of this.host.windows.querySelectorAll("iframe")) this.follow(frame);
    listen<MessageEvent>(window, "message", (event) => this.heard(event));
  }

  stop(): void {
    if (!this.running) return;
    this.running = false;
    for (const undo of this.cleanup.splice(0)) undo();
    for (const undo of this.frames.values()) undo();
    this.frames.clear();
    window.clearTimeout(this.timer);
    window.clearTimeout(this.lifted);
    this.timer = undefined;
    this.next = null;
    this.pointing = false;
  }

  private move(move: Move): void {
    this.next = move;
    if (this.timer !== undefined) return;
    const wait = this.toldAt + EVERY_MS - Date.now();
    if (wait <= 0) this.tell();
    else this.timer = window.setTimeout(() => this.tell(), wait);
  }

  private tell(): void {
    this.timer = undefined;
    const move = this.next;
    this.next = null;
    if (!move?.el.isConnected) return;
    this.toldAt = Date.now();
    this.pointing = true;
    const { key, root } = this.host.rootOf(move.el);
    const at = this.names.say(key, root, root.contains(move.el) ? move.el : root, move.spot);
    if (move.down) at.d = true;
    if (move.touch) at.touch = true;
    this.host.tell(at);
  }

  private leave(): void {
    window.clearTimeout(this.timer);
    this.timer = undefined;
    this.next = null;
    if (!this.pointing) return;
    this.pointing = false;
    this.host.tell(null);
  }

  private lift(): void {
    window.clearTimeout(this.lifted);
    this.lifted = window.setTimeout(() => this.leave(), LIFTED_MS);
  }

  // ------------------------------------------------------ frames in windows

  /** A place in a frame (`w`×`h` large inside) is a place in its box here. */
  private inFrame(frame: HTMLIFrameElement, x: number, y: number, w: number, h: number, down: boolean, touch: boolean): void {
    if (!(w > 0 && h > 0)) return;
    const box = this.host.box(frame);
    this.host.used(frame);
    this.move({
      spot: { x: box.left + (Math.min(Math.max(x, 0), w) / w) * box.width, y: box.top + (Math.min(Math.max(y, 0), h) / h) * box.height },
      el: frame,
      down,
      touch,
    });
  }

  private follow(frame: HTMLIFrameElement): void {
    this.frames.get(frame)?.();
    this.frames.delete(frame);
    for (const [known, undo] of this.frames) {
      if (known.isConnected) continue;
      undo();
      this.frames.delete(known);
    }
    let inner: Window | null = null;
    try {
      inner = frame.contentWindow?.document ? frame.contentWindow : null;
    } catch {
      inner = null; // another origin
    }
    if (inner) {
      const page = inner;
      const mouse = (event: PointerEvent): void => {
        if (event.type === "pointerdown") this.host.pressed(frame);
        this.inFrame(frame, event.clientX, event.clientY, page.innerWidth, page.innerHeight, (event.buttons & 1) === 1, event.pointerType === "touch");
      };
      const key = (): void => this.host.used(frame);
      const took = (): void => this.host.took(frame);
      const options = { capture: true, passive: true };
      const types = ["pointermove", "pointerdown", "pointerup"];
      for (const type of types) page.addEventListener(type, mouse as EventListener, options);
      page.addEventListener("keydown", key, options);
      page.addEventListener("focus", took, options);
      this.frames.set(frame, () => {
        try {
          for (const type of types) page.removeEventListener(type, mouse as EventListener, options);
          page.removeEventListener("keydown", key, options);
          page.removeEventListener("focus", took, options);
        } catch {
          /* the frame went to another page */
        }
      });
      return;
    }
    let path = "";
    try {
      const url = new URL(frame.src, window.location.href);
      if (url.origin === window.location.origin) path = url.pathname;
    } catch {
      /* no address */
    }
    if (!WEB_PAGE.test(path)) return;
    // RAST's bridge in the page (src/apphost/web_bridge.js) tells the pointer there.
    const ask = (on: boolean): void => frame.contentWindow?.postMessage({ rastWeb: 1, kind: "pointers", on }, "*");
    ask(true);
    this.frames.set(frame, () => ask(false));
  }

  private heard(event: MessageEvent): void {
    const word = event.data as { rastWeb?: unknown; kind?: unknown; x?: unknown; y?: unknown; w?: unknown; h?: unknown; d?: unknown; touch?: unknown } | null;
    if (!word || typeof word !== "object" || word.rastWeb !== 1 || word.kind !== "pointer") return;
    for (const frame of this.frames.keys()) {
      if (frame.contentWindow !== event.source) continue;
      const [x, y, w, h] = [word.x, word.y, word.w, word.h].map(Number);
      if ([x, y, w, h].every(Number.isFinite)) this.inFrame(frame, x as number, y as number, w as number, h as number, word.d === true, word.touch === true);
      return;
    }
  }
}
