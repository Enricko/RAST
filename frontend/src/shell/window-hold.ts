// While another page's click is done again in a window, that window changes
// nothing: it shows what the click showed there. Its app may ask the server
// something first and go on after that, so the hold lasts for a while, or
// until the person here does something in the window themselves.

import { byPerson } from "../core/dom";
import { holdChanges, refusal } from "../core/requests";

/** What a click may still do after it: later it is no longer the click's. */
const HOLD_MS = 3_000;
/** The person here is at work in the window. */
const BUSY_MS = 1_000;

/** What of `ApiClient` changes something on the server. */
const CHANGES = new Set<PropertyKey>(["post", "put", "patch", "del", "uploadRaw"]);

export class WindowHold {
  private until = 0;
  private usedAt = 0;
  private readonly stop: Array<() => void> = [];

  /** `prefix`: where the app's own server listens (`/api/ai`), for requests it sends by itself. */
  constructor(frame: HTMLElement, prefix?: string) {
    const used = (event: Event): void => {
      if (!byPerson(event)) return;
      this.usedAt = Date.now();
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
    return Date.now() - this.usedAt < BUSY_MS;
  }

  begin(): void {
    this.until = Date.now() + HOLD_MS;
  }

  /** `api` for the window's app. */
  guard<T extends object>(api: T): T {
    return new Proxy(api, {
      get: (target, name) => {
        const value: unknown = Reflect.get(target, name, target);
        if (typeof value !== "function") return value;
        return (...all: unknown[]): unknown => {
          const changes = CHANGES.has(name) || (name === "request" && !/^(GET|HEAD)$/i.test(String(all[0])));
          if (changes && this.on) return Promise.reject(refusal());
          return (value as (...all: unknown[]) => unknown).apply(target, all);
        };
      },
      set: (target, name, value) => Reflect.set(target, name, value, target),
    });
  }

  dispose(): void {
    for (const stop of this.stop.splice(0)) stop();
    this.until = 0;
  }
}
