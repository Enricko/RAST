// Desktop session: the account's open windows, saved on the server.
//
// Windows keep their app, place, size, state (minimized, maximized, snapped),
// stacking order and where the app was (`params`, reported by the app with
// `ctx.saveState`). The desktop saves the session shortly after every change
// and right away when the page is hidden or closed, and opens the same
// windows when it starts — after a reload, in another tab or on another
// device. Phones show every window full screen but save the desktop places.
//
// A page saves what *it* changed (shell/together/changes.ts), and the server
// puts the changes of all pages into one session, so two that work at the same
// time never undo each other.
//
// Live: every save reaches the account's other open pages (`desktop.session`
// event), which show it at once. Sessions carry the server's version
// (`updatedAt`, which only grows); a page shows a session only when it is
// newer than the one it has, and what it changed itself meanwhile stays.
// Pages that are open at the same time are connected with each other
// (shell/together/index.ts): then changes go that way, as they are made.

import type { ApiClient } from "../core/api";
import { PAGE_ID } from "../core/page-id";
import type { SnapPlace, WindowPlacement, WindowRect, WindowState } from "../core/wm";
import { Pieces, difference, leftOut, merged, putBack, without, type SessionChanges } from "./together/changes";
import type { SavedDialog } from "./window-dialogs";
import { isTyped, type WindowView } from "./window-view";

export const SESSION_PATH = "/api/desktop/session";
export const CHANGES_PATH = "/api/desktop/session/changes";
/** Header naming the page that saved, echoed in the realtime event. */
export const ORIGIN_HEADER = "X-RAST-Desktop";
/** Sessions larger than this are not sent with `keepalive` (browsers refuse). */
const KEEPALIVE_MAX_CHARS = 60_000;
/** Windows saved and restored (the most recent ones when there are more). */
export const MAX_SESSION_WINDOWS = 16;
const SAVE_DELAY_MS = 700;
/** Connected with other pages, a page tells its changes at most this often. */
const LIVE_DELAY_MS = 50;
/** While a window is being dragged, look again for a session to show. */
const BUSY_RETRY_MS = 1_000;

export interface SavedWindow {
  key: string;
  appId: string;
  params?: unknown;
  rect: WindowRect | null;
  state: WindowState;
  minimized: boolean;
  /** The snap layout slot when `state` is "snapped". */
  snap?: SnapPlace;
  /** Scroll positions and typed text inside the window. */
  view?: WindowView;
  /** Dialogs open in the window, with what was typed in them. */
  dialogs?: SavedDialog[];
}

export interface SavedSession {
  version: 1;
  /** Bottom of the stack first. */
  windows: SavedWindow[];
  /** Key of the focused window. */
  focused: string | null;
  stage: { w: number; h: number } | null;
  /** Dialogs of the desktop itself ("Sign out?"), not in a window. */
  dialogs?: SavedDialog[];
}

/** A saved session and its version, from a load or the realtime event. */
export interface SessionUpdate {
  session: SavedSession | null;
  updatedAt: number | null;
  /** The page that saved it (realtime event only). */
  origin?: string | null;
}

/**
 * Places are whole pixels. A window somebody put partly off the desktop is
 * saved half a pixel further to the right: that says it stays there on every
 * screen, and every version of RAST reads it as the same place.
 */
const HANGS = 0.5;

/** A place as it is saved. */
export function savedRect(rect: WindowRect, hangs: boolean): WindowRect {
  return { x: Math.round(rect.x) + (hangs ? HANGS : 0), y: Math.round(rect.y), w: Math.round(rect.w), h: Math.round(rect.h) };
}

export function placementOf(window: SavedWindow): WindowPlacement {
  const { rect } = window;
  const hangs = rect !== null && !Number.isInteger(rect.x);
  const placement: WindowPlacement = { rect: rect && { ...rect, x: Math.floor(rect.x) }, state: window.state, minimized: window.minimized };
  if (hangs) placement.hangs = true;
  if (window.state === "snapped" && window.snap) placement.snap = { ...window.snap };
  return placement;
}

function readableSession(value: unknown): SavedSession | null {
  const session = value as SavedSession | null | undefined;
  if (!session || session.version !== 1 || !Array.isArray(session.windows)) return null;
  return session;
}

/** Load the account's saved session (`session: null` when none or unreadable). */
export async function loadSession(api: ApiClient): Promise<SessionUpdate> {
  const response = await api.get<{ session: SavedSession | null; updatedAt: number | null }>(SESSION_PATH);
  const updatedAt = typeof response?.updatedAt === "number" ? response.updatedAt : null;
  return { session: readableSession(response?.session), updatedAt };
}

export function newWindowKey(): string {
  const random =
    typeof crypto !== "undefined" && "randomUUID" in crypto
      ? crypto.randomUUID().replace(/-/g, "").slice(0, 16)
      : Math.random().toString(36).slice(2, 18);
  return `w-${random}`;
}

/** The server keeps at most 4 KiB per window. */
const MAX_PARAMS_BYTES = 4000;

/** JSON-safe copy of an app's state, or `undefined` when it cannot be saved. */
export function storableParams(params: unknown): unknown {
  if (params === undefined || params === null) return undefined;
  try {
    const text = JSON.stringify(params);
    if (text === undefined || new TextEncoder().encode(text).length > MAX_PARAMS_BYTES) return undefined;
    return JSON.parse(text) as unknown;
  } catch {
    return undefined;
  }
}

export interface SessionSyncOptions {
  /**
   * Show what other pages changed (open, move and close windows); `session`
   * is the whole of it. What is newer on this page is left out already.
   * Returns the pieces the page did not take over, because somebody types
   * there right now: this page's words go to the others then.
   */
  apply?: (changes: SessionChanges, session: SavedSession) => SessionChanges | null | void;
  /** A window is being dragged or resized: show other pages' changes after. */
  busy?: () => boolean;
}

/** The connection with the account's other open pages. */
export interface SessionLink {
  /** Tell this page's changes; `took` or `refused` answers with the `id`. */
  set(id: number, changes: SessionChanges): void;
  /** Ask for the whole session (`whole` answers). */
  all(): void;
}

/** What the desktop starts with. */
export interface SessionStart {
  /** The session loaded from the server, and its version (null: none, or it could not be loaded). */
  session: SavedSession | null;
  version: number | null;
  /**
   * What the page last had in common with the server when it shows something
   * else already (windows from before a new sign-in): the difference is
   * saved. Absent: it shows the session as loaded.
   */
  agreed?: SavedSession;
}

export interface SessionSaver {
  /** Random id of this page, sent with every save. */
  readonly pageId: string;
  /** Version of the newest session this page has shown or saved. */
  readonly version: number;
  /**
   * Save soon (changes in the meantime are folded in). `text`: only something
   * typed changed; connected pages have it from each other already.
   */
  schedule(what?: "text"): void;
  /** Save now if anything changed. */
  flush(keepalive?: boolean): Promise<void>;
  /** The desktop shows its starting windows. Sessions from other pages are shown from now. */
  started(start: SessionStart): void;
  /** A session a page saved (realtime event, or a load after a gap). */
  receive(update: SessionUpdate): void;
  /** Changes go over this from now (null: the connection is gone). */
  connect(link: SessionLink | null): void;
  /** Over the connection: the session as it starts (`undefined`: at the version this page has). */
  hello(version: number | null, session: SavedSession | null | undefined): void;
  /** The server took this page's changes `id`, which came after version `before`. */
  took(id: number, before: number | null, version: number): void;
  /** The server could not take them: it has this. */
  refused(id: number, version: number | null, session: SavedSession | null): void;
  /** Another page changed this (`origin`: the page, when it saved over HTTP). */
  heard(before: number | null, version: number, changes: SessionChanges, origin?: string | null): void;
  /** The whole session. */
  whole(version: number | null, session: SavedSession | null): void;
  /** The words of a field as the server has them, or will in a moment (undefined: none). */
  saved(key: string, field: string): string | undefined;
  /** Words another page typed stand in this page's field: nothing to save back. */
  adopt(key: string, field: string, value: string): void;
  /** Save and show nothing more (before the desktop closes its windows). */
  stop(): void;
}

export const NO_SESSION: SavedSession = { version: 1, windows: [], focused: null, stage: null };

/** Changes on their way to the server. */
interface Flight {
  id: number;
  changes: SessionChanges;
  /** Over HTTP: `true` when the page may be gone before the answer. */
  request?: { keepalive: boolean };
}

/** The changes without what was typed (new windows keep theirs). */
function withoutTexts(changes: SessionChanges): SessionChanges | null {
  if (!changes.windows?.some((window) => !window.appId && window.fields?.some(({ field }) => isTyped(field)))) return changes;
  const windows = changes.windows
    .map((window) => {
      if (window.appId) return window;
      const { fields, ...rest } = window;
      const chosen = fields?.filter(({ field }) => !isTyped(field));
      return chosen?.length ? { ...rest, fields: chosen } : rest;
    })
    .filter((window) => Object.keys(window).length > 1);
  const { windows: _, ...rest } = changes;
  const left: SessionChanges = windows.length ? { ...rest, windows } : rest;
  return Object.keys(left).length ? left : null;
}

/** What a page agrees on with the server when it starts: all it shows, but for the windows opened here before that. */
export function agreedWithout(shown: SavedSession, early: string[], focused: string | null): SavedSession {
  if (!early.length) return shown;
  return { ...shown, windows: shown.windows.filter(({ key }) => !early.includes(key)), focused };
}

const keysOf = (session: SavedSession): string[] => session.windows.map((window) => window.key);

/** Whether the session's windows that `stack` names lie on each other in its order. */
function stacked(session: SavedSession, stack: string[]): boolean {
  const ranks = new Map(stack.map((key, at) => [key, at]));
  let last = -1;
  for (const key of keysOf(session)) {
    const rank = ranks.get(key);
    if (rank === undefined) continue;
    if (rank < last) return false;
    last = rank;
  }
  return true;
}

export function createSessionSaver(
  api: ApiClient,
  capture: () => SavedSession,
  options: SessionSyncOptions = {},
): SessionSaver {
  const pageId = PAGE_ID;
  let timer: number | undefined;
  let retry: number | undefined;
  /** When changes are sent next, and when what was typed is. */
  let due = Number.POSITIVE_INFINITY;
  let textDue = Number.POSITIVE_INFINITY;
  let lastTold = 0;
  let stopped = false;
  let ready = false;
  let applying = false;
  /** The server's session, as of `version`. */
  let known = NO_SESSION;
  let version: number | null = null;
  /**
   * What this page showed when it last agreed with the server: what differs
   * from it was changed here. (Not `known`: a window this page may not open
   * and an area it does not show are no changes.)
   */
  let agreed = NO_SESSION;
  let flying: Flight[] = [];
  let flights = 0;
  let queue: Promise<void> = Promise.resolve();
  /** The newest session from another page, waiting for this page's own save. */
  let pending: { session: SavedSession; version: number } | null = null;
  let link: SessionLink | null = null;
  /** A change of the others was missed: the whole session is on its way. */
  let missed = false;
  /** RAST went back to a version that takes whole sessions only. */
  let wholeOnly = false;

  /** What the server has once everything on its way arrived. */
  const expected = (): SavedSession => flying.reduce((session, flight) => merged(session, flight.changes), agreed);
  const unsent = (): SessionChanges | null => difference(expected(), capture());

  // ------------------------------------------------------- from the others

  /** Show what other pages changed, except for what is newer here. */
  const follow = (changes: SessionChanges): void => {
    const before = expected();
    const shown = capture();
    const mine = difference(before, shown);
    const own = [...flying.map((flight) => flight.changes), mine];
    let theirs = without(changes, new Pieces(own));
    const passedOver = leftOut(changes, theirs);
    // How the windows lie on each other once this page's own changes have
    // arrived too: of two windows opened at once, one was first.
    const stack = keysOf(own.reduce<SavedSession>((session, one) => (one ? merged(session, one) : session), known));
    if (!stacked(theirs ? merged(shown, theirs) : shown, stack)) theirs = { ...theirs, order: stack };
    let kept: SessionChanges | null = null;
    if (theirs) {
      applying = true;
      try {
        kept = options.apply?.(theirs, known) ?? null;
      } catch (error) {
        console.error("could not show the desktop session", error);
      } finally {
        applying = false;
      }
    }
    // What the page shows now is what the server has: nothing to save back,
    // but for what was changed here and is not saved yet.
    const after = capture();
    let now = after;
    if (mine) now = putBack(now, mine, before);
    for (const flight of flying) now = putBack(now, flight.changes, agreed);
    // (And what the server has where this page's is newer: going back to how
    // it was before is a change too.)
    now = merged(now, passedOver);
    // A window opened here that the server turns out to have (its answer was
    // lost): closing it is a change again.
    const open = new Set(keysOf(after));
    const had = new Set(keysOf(now));
    const found = known.windows.filter((window) => open.has(window.key) && !had.has(window.key));
    if (found.length) now = { ...now, windows: [...now.windows, ...found] };
    // (A page may keep the window somebody works in on top.)
    if (stacked(after, stack)) now = merged(now, { order: keysOf(known) });
    agreed = kept ? merged(now, kept) : now;
    if (kept) schedule("text");
  };

  const whole = (next: number | null, session: SavedSession | null): void => {
    const changes = difference(known, session ?? NO_SESSION);
    known = session ?? NO_SESSION;
    version = next;
    missed = false;
    if (changes) follow(changes);
  };

  /** Show the waiting session once this page has nothing of its own on the way. */
  const settle = (): void => {
    if (stopped || !ready || !pending || link) return;
    if (version !== null && pending.version <= version) {
      pending = null; // this page's save came after it, and brought it along
      return;
    }
    if (timer !== undefined || flying.length) return; // the save (or its answer) settles again
    if (options.busy?.()) {
      if (retry === undefined) {
        retry = window.setTimeout(() => {
          retry = undefined;
          settle();
        }, BUSY_RETRY_MS);
      }
      return;
    }
    const next = pending;
    pending = null;
    whole(next.version, next.session);
  };

  // --------------------------------------------------------- to the others

  const post = async (changes: SessionChanges, keepalive: boolean): Promise<void> => {
    const flight: Flight = { id: (flights += 1), changes, request: { keepalive } };
    flying.push(flight);
    const small = JSON.stringify(changes).length <= KEEPALIVE_MAX_CHARS;
    const send = (): Promise<{ updatedAt?: unknown; session?: unknown } | undefined> => {
      const how = { keepalive: keepalive && small, headers: { [ORIGIN_HEADER]: pageId } };
      return wholeOnly
        ? api.request("PUT", SESSION_PATH, merged(known, changes), how)
        : api.request("POST", CHANGES_PATH, { base: version, changes }, how);
    };
    let answer: { updatedAt?: unknown; session?: unknown } | undefined;
    let outcome: "saved" | "refused" | "later" = "saved";
    try {
      try {
        answer = await send();
      } catch (error) {
        const status = (error as { status?: unknown }).status;
        if (wholeOnly || (status !== 404 && status !== 405)) throw error;
        wholeOnly = true;
        answer = await send();
      }
    } catch (error) {
      const status = (error as { status?: unknown }).status;
      outcome = status === 400 || status === 413 || status === 422 ? "refused" : "later";
    }
    flying = flying.filter((one) => one !== flight);
    // Offline or signed out: the next change tries again.
    if (outcome === "later") return;
    agreed = merged(agreed, changes);
    // Something the server does not keep stays on this page only. And over
    // the connection the same comes in its order.
    if (outcome === "refused" || link) return;
    known = merged(known, changes);
    const saved = typeof answer?.updatedAt === "number" && Number.isFinite(answer.updatedAt) ? answer.updatedAt : null;
    const others = readableSession(answer?.session);
    if (others && saved !== null) whole(saved, others);
    else if (saved !== null) version = Math.max(version ?? 0, saved);
  };

  /** Tell the connected pages what changed here. */
  const tell = (texts: boolean): void => {
    let changes = unsent();
    if (changes && !texts) {
      // Words reach the others as they are typed (shell/together/text.ts);
      // the session has them after a pause.
      const rest = withoutTexts(changes);
      if (rest !== changes && textDue === Number.POSITIVE_INFINITY) textDue = Date.now() + SAVE_DELAY_MS;
      changes = rest;
    }
    if (!changes || !link) return;
    lastTold = Date.now();
    const flight: Flight = { id: (flights += 1), changes };
    flying.push(flight);
    link.set(flight.id, changes);
  };

  const arm = (): void => {
    if (timer !== undefined) window.clearTimeout(timer);
    timer = undefined;
    const next = Math.min(due, textDue);
    if (next === Number.POSITIVE_INFINITY) return;
    timer = window.setTimeout(
      () => {
        timer = undefined;
        if (!link) {
          void flush();
          return;
        }
        const texts = textDue <= Date.now() + 5;
        due = Number.POSITIVE_INFINITY;
        if (texts) textDue = Number.POSITIVE_INFINITY;
        tell(texts);
        arm();
      },
      Math.max(0, next - Date.now()),
    );
  };

  function schedule(what?: "text"): void {
    // Showing another page's session is not a change of this page's.
    if (stopped || applying) return;
    const now = Date.now();
    if (!link) due = textDue = now + SAVE_DELAY_MS;
    else if (what === "text") textDue = now + SAVE_DELAY_MS;
    else due = Math.min(due, Math.max(now, lastTold + LIVE_DELAY_MS));
    arm();
  }

  const nothingDue = (): void => {
    due = textDue = Number.POSITIVE_INFINITY;
    arm();
  };

  function flush(keepalive = false): Promise<void> {
    if (keepalive) {
      // The page is going away: send now, along with what is still on its
      // way (it may never arrive), unless that went out the same way.
      if (stopped) return Promise.resolve();
      nothingDue();
      const again = flying.some((flight) => !flight.request?.keepalive);
      const changes = again ? difference(agreed, capture()) : unsent();
      return changes ? post(changes, true) : Promise.resolve();
    }
    queue = queue.then(async () => {
      if (stopped) return;
      nothingDue();
      const changes = unsent();
      if (changes) await post(changes, false);
      settle();
    });
    return queue;
  }

  const onHidden = (): void => {
    if (document.visibilityState === "hidden") void flush(true);
  };
  const onPageHide = (): void => void flush(true);
  document.addEventListener("visibilitychange", onHidden);
  window.addEventListener("pagehide", onPageHide);

  return {
    pageId,
    get version() {
      return version ?? 0;
    },
    schedule,
    flush,
    started(start) {
      if (stopped) return;
      ready = true;
      known = start.session ?? NO_SESSION;
      if (typeof start.version === "number" && Number.isFinite(start.version)) version = start.version;
      agreed = start.agreed ?? (start.version === null ? NO_SESSION : capture());
      settle();
    },
    receive(update) {
      // Connected, the page has it already, in the server's order.
      if (stopped || link) return;
      const next = update?.updatedAt;
      if (typeof next !== "number" || !Number.isFinite(next)) return;
      // This page's own save: its answer says more.
      if (update.origin === pageId) return;
      if (version !== null && next <= version) return;
      const session = readableSession(update.session);
      if (!session) return;
      if (!pending || next > pending.version) pending = { session, version: next };
      settle();
    },
    connect(next) {
      if (stopped || next === link) return;
      link = next;
      missed = false;
      pending = null;
      if (next) return;
      // The answers to what went over it will not come: it goes again.
      flying = flying.filter((flight) => flight.request);
      if (unsent()) schedule();
    },
    hello(next, session) {
      if (stopped || !link) return;
      if (session !== undefined) whole(next, session);
      else if (next !== version) {
        missed = true;
        link.all();
      }
      schedule();
    },
    took(id, before, next) {
      const flight = flying.find((one) => one.id === id);
      if (stopped || !flight) return;
      flying = flying.filter((one) => one !== flight);
      agreed = merged(agreed, flight.changes);
      if (missed) return;
      if (before !== version) {
        missed = true;
        link?.all();
        return;
      }
      known = merged(known, flight.changes);
      version = next;
    },
    refused(id, next, session) {
      if (stopped) return;
      // Kept on this page only; the rest is as the server has it.
      const flight = flying.find((one) => one.id === id);
      flying = flying.filter((one) => one !== flight);
      if (flight) agreed = merged(agreed, flight.changes);
      if (next === null || version === null || next >= version) whole(next, session);
    },
    heard(before, next, changes, origin) {
      if (stopped || missed || (version !== null && next <= version)) return;
      if (before !== version) {
        missed = true;
        link?.all();
        return;
      }
      known = merged(known, changes);
      version = next;
      if (origin !== pageId) follow(changes);
    },
    whole(next, session) {
      if (stopped || (next !== null && version !== null && next < version)) return;
      whole(next, session);
    },
    saved: (key, field) =>
      expected()
        .windows.find((window) => window.key === key)
        ?.view?.fields?.find((text) => text.field === field)?.value,
    adopt(key, field, value) {
      agreed = merged(agreed, { windows: [{ key, fields: [{ field, value }] }] });
    },
    stop() {
      stopped = true;
      pending = null;
      link = null;
      nothingDue();
      if (retry !== undefined) window.clearTimeout(retry);
      retry = undefined;
      document.removeEventListener("visibilitychange", onHidden);
      window.removeEventListener("pagehide", onPageHide);
    },
  };
}
