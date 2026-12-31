// The line between a page and the account's other open pages
// (`GET /api/desktop/live`, src/api/together.rs): it stays while it is
// wanted, comes back by itself, and says when it is there and when it is gone.

import type { SavedSession } from "../window-session";
import type { SessionChanges } from "./changes";
import type { Seen } from "./seen";
import type { Splice } from "./text";

/** One connected page, as the others see it. */
export interface Who {
  p: number;
  page: string;
  /** What the person at it is called there; empty: only the device is known. */
  name: string;
  device: string;
  color: number;
  /** On a screen now (not a tab in the background). */
  visible: boolean;
  /** The window it works in. */
  focus?: string;
  /** Whose steps it follows. */
  follow?: number;
  /** Pages of one browser have the same number. */
  browser: number;
  /** Somebody who was let in: their visit. */
  visit?: string;
  /** How large its desktop is. */
  size?: [number, number];
  /** Its windows as its taskbar has them. */
  bar?: string[];
}

/** Where a pointer is: in a window (or on the desktop), at an element there. */
export interface Pointer {
  /** The window's key; none: the desktop itself. */
  w?: string;
  /** The place in it: x, y, and the size x and y are for. */
  i: [number, number, number, number];
  /** The element under the pointer, and the place in that. */
  e?: string;
  o?: [number, number, number, number];
  /** A button is down, or a finger is on the screen. */
  d?: boolean;
  touch?: boolean;
}

/** What a page hears. */
export type Heard =
  | { t: "hello"; you: number; people: Who[]; v: number | null; held: Array<[string, number]>; session?: SavedSession | null }
  | { t: "who"; who: Who }
  | { t: "gone"; p: number }
  | { t: "at"; p: number; at: Pointer }
  | { t: "off"; p: number }
  | { t: "hand"; p: number; name: string; at: Pointer | null }
  | { t: "grab" | "drop" | "held"; p: number; w: string }
  | { t: "move"; p: number; w: string; r?: [number, number, number, number] | null; s?: [number, number, number, number] | null }
  | { t: "set"; p?: number; page?: string | null; b: number | null; v: number; changes: SessionChanges }
  | { t: "ok"; id: number; b: number | null; v: number }
  | { t: "no"; id: number; error: string; v: number | null; session: SavedSession | null }
  | { t: "all"; v: number | null; session: SavedSession | null }
  | { t: "text"; p: number; page: string; n: number; k: string; v: number; edits: Array<Pick<Splice, "at"> & Partial<Splice>>; start?: string; of?: number; has?: Seen }
  | { t: "typed"; k: string; n: number; v: number; has?: Seen }
  | { t: "whole"; k: string; n: number; v: number | null; text?: string; of?: number; saved?: boolean; has?: Seen }
  | { t: "saved"; k: string; of: number }
  | { t: "forget"; p: number; k: string }
  | { t: "in"; p: number; k: string | null }
  | { t: "say"; p: number; text: string }
  | { t: "hi" }
  | { t: "bye"; why: string };

export interface LineOptions {
  /** The first word: who this page is. */
  start(): Record<string, unknown>;
  heard(word: Heard): void;
  /** The line is gone (it comes back by itself while it is wanted). */
  lost(): void;
  /** Opens the socket (tests have their own). */
  socket?: () => WebSocket;
}

const FIRST_RETRY_MS = 500;
const LAST_RETRY_MS = 20_000;
/** The server says something every 25 seconds: silent for longer, it is gone. */
const SILENCE_MS = 60_000;
const LOOK_MS = 10_000;
/** A line this busy gets no pointers: the newest place comes later. */
const BUSY_BYTES = 64 * 1024;
/** The room is full, or this page may not come in: not again so soon. */
const REFUSED_MS = 60_000;
/** Tries before it rests until it is asked for again (a proxy without WebSockets). */
const TRIES = 10;

function liveSocket(): WebSocket {
  const scheme = window.location.protocol === "https:" ? "wss:" : "ws:";
  return new WebSocket(`${scheme}//${window.location.host}/api/desktop/live`);
}

export class Line {
  private socket: WebSocket | null = null;
  private there = false;
  private wanted = false;
  private tries = 0;
  private notBefore = 0;
  private retry: number | undefined;
  private look: number | undefined;
  private heardAt = 0;

  constructor(private readonly options: LineOptions) {}

  /** The server let this page in, and it hears the others. */
  get connected(): boolean {
    return this.there;
  }

  open(): void {
    this.wanted = true;
    if (this.socket || this.retry !== undefined) return;
    this.tries = 0;
    this.connect();
  }

  close(): void {
    this.wanted = false;
    window.clearTimeout(this.retry);
    this.retry = undefined;
    this.drop();
  }

  /** Try again now (the browser is back on a network). */
  hurry(): void {
    this.tries = 0;
    if (!this.wanted || this.socket) return;
    window.clearTimeout(this.retry);
    this.retry = undefined;
    this.connect();
  }

  say(word: Record<string, unknown>): void {
    if (this.there && this.socket?.readyState === 1) this.socket.send(JSON.stringify(word));
  }

  /** Something the next word replaces (a pointer): not when the line is busy. */
  murmur(word: Record<string, unknown>): void {
    if ((this.socket?.bufferedAmount ?? 0) < BUSY_BYTES) this.say(word);
  }

  private connect(): void {
    const wait = this.notBefore - Date.now();
    if (wait > 0) {
      this.again(wait);
      return;
    }
    let socket: WebSocket;
    try {
      socket = (this.options.socket ?? liveSocket)();
    } catch {
      this.again();
      return;
    }
    this.socket = socket;
    this.heardAt = Date.now();
    this.look = window.setInterval(() => {
      if (Date.now() - this.heardAt > SILENCE_MS) this.gone(socket);
    }, LOOK_MS);
    socket.addEventListener("open", () => socket.send(JSON.stringify({ t: "start", ...this.options.start() })));
    socket.addEventListener("message", (event: MessageEvent) => {
      if (this.socket !== socket) return;
      this.heardAt = Date.now();
      this.take(event.data);
    });
    socket.addEventListener("close", () => this.gone(socket));
    socket.addEventListener("error", () => this.gone(socket));
  }

  private take(data: unknown): void {
    let word: Heard;
    try {
      word = JSON.parse(String(data)) as Heard;
    } catch {
      return;
    }
    if (word.t === "hi") {
      this.say({ t: "hi" });
      return;
    }
    if (word.t === "bye") {
      this.notBefore = Date.now() + REFUSED_MS;
      return;
    }
    if (word.t === "hello") {
      this.there = true;
      this.tries = 0;
    }
    // What is said before the hello is in the hello.
    if (!this.there) return;
    try {
      this.options.heard(word);
    } catch (error) {
      console.error("the live desktop could not take a word", word.t, error);
    }
  }

  private gone(socket: WebSocket): void {
    if (this.socket !== socket) return;
    this.drop();
    if (this.wanted) this.again();
  }

  private drop(): void {
    const socket = this.socket;
    const there = this.there;
    this.socket = null;
    this.there = false;
    window.clearInterval(this.look);
    this.look = undefined;
    try {
      socket?.close();
    } catch {
      /* closed already */
    }
    if (there) this.options.lost();
  }

  private again(wait?: number): void {
    if (this.tries >= TRIES) {
      this.wanted = false;
      return;
    }
    const backoff = Math.min(LAST_RETRY_MS, FIRST_RETRY_MS * 2 ** Math.min(this.tries, 8));
    this.tries += 1;
    window.clearTimeout(this.retry);
    this.retry = window.setTimeout(
      () => {
        this.retry = undefined;
        if (this.wanted && !this.socket) this.connect();
      },
      wait ?? backoff * (0.75 + Math.random() / 2),
    );
  }
}
