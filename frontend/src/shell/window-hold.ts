// While another page's click is done again in a window, that window changes
// nothing: it shows what the click showed there. Its app may ask the server
// something first and go on after that, so the hold lasts a little longer than
// the click, or until the person here does something in the window themselves.
// It begins only once they rest: what they wrote is saved by then.

import { byPerson } from "../core/dom";
import { standsFor } from "../core/api";
import { holdChanges, refusal } from "../core/requests";

/** What a click may still do after it. */
const HOLD_MS = 600;
/** The person here is at work in the window: writing (an app saves about 2 s after that), or with the mouse. */
const WRITES_MS = 2_500;
const BUSY_MS = 1_000;

/** What of `ApiClient` changes something on the server. */
const CHANGES = new Set<PropertyKey>(["post", "put", "patch", "del", "upload", "uploadRaw"]);

/** Answers with a container's environment in them (as `guarded_read` in src/cli/gate.rs). */
const SETTINGS = /^\/api\/(docker\/containers\/[^/?]+|docker\/images\/inspect|apps\/(?!catalog\b)[^/?]+)(\?|$)/;

export class WindowHold {
  private until = 0;
  private busyUntil = 0;
  private readonly stop: Array<() => void> = [];

  /** `prefix`: where the app's own server listens (`/api/ai`), for requests it sends by itself. */
  constructor(frame: HTMLElement, prefix?: string) {
    const used = (event: Event): void => {
      if (!byPerson(event)) return;
      this.busyUntil = Math.max(this.busyUntil, Date.now() + (event.type === "keydown" ? WRITES_MS : BUSY_MS));
      this.until = 0;
    };
    for (const type of ["pointerdown", "keydown"]) {
      frame.addEventListener(type, used, true);
      this.stop.push(() => frame.removeEventListener(type, used, true));
    }
    this.stop.push(holdChanges((path) => this.on && Boolean(prefix) && (path === prefix || path.startsWith(`${prefix}/`))));
  }

  get on(): boolean {
    return Date.now() < this.until;
  }

  /** Whether the person here is doing something in the window. */
  get busy(): boolean {
    return Date.now() < this.busyUntil;
  }

  begin(ms = HOLD_MS): void {
    this.until = Date.now() + ms;
  }

  /** Its dialog is open: what follows right after belongs to the click still. */
  ends(): void {
    if (this.on) this.until = Date.now() + HOLD_MS;
  }

  private shown = false;

  /** The window asked the server for what a container is run with: it stays in its sight. */
  get guarded(): boolean {
    return this.shown;
  }

  /** `api` for the window's app. */
  guard<T extends object>(api: T): T {
    const guarded = new Proxy(api, {
      get: (target, name) => {
        const value: unknown = Reflect.get(target, name, target);
        if (typeof value !== "function") return value;
        return (...all: unknown[]): unknown => {
          if (all.some((one) => typeof one === "string" && SETTINGS.test(one))) this.shown = true;
          const changes = CHANGES.has(name) || (name === "request" && !/^(GET|HEAD)$/i.test(String(all[0])));
          if (changes && this.on) return Promise.reject(refusal());
          return (value as (...all: unknown[]) => unknown).apply(target, all);
        };
      },
      set: (target, name, value) => Reflect.set(target, name, value, target),
    });
    standsFor(guarded, api);
    return guarded;
  }

  dispose(): void {
    for (const stop of this.stop.splice(0)) stop();
    this.until = 0;
  }
}
