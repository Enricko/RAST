// What one page changed on the desktop: the page's side of
// `src/together/changes.rs`.
//
// A page says what is different from what it last had from the server, piece
// by piece: a window opened, moved or closed, a folder entered, an area
// scrolled, a text typed. The server puts the pieces of all pages into the
// session, and the last one counts for each. Both sides follow the vectors
// in `tests/fixtures/together-changes.json`.

import type { SnapPlace, WindowRect, WindowState } from "../../core/wm";
import type { SavedDialog } from "../window-dialogs";
import type { FieldText, ScrollPosition } from "../window-view";
import type { SavedSession, SavedWindow } from "../window-session";

/** Where a window is: changed as a whole. */
export interface Placement {
  rect: WindowRect | null;
  state: WindowState;
  snap?: SnapPlace;
  minimized: boolean;
  hangs?: true;
}

export interface WindowChange {
  key: string;
  /** Given for a window that was opened: without it, a window closed elsewhere stays closed. */
  appId?: string;
  place?: Placement;
  /** `null`: nothing to keep. */
  params?: unknown;
  /** Areas scrolled; one back at 0, 0 is no longer kept. */
  scroll?: ScrollPosition[];
  /** Texts typed; `null`: no longer kept. */
  fields?: Array<{ field: string; value: string | null }>;
  /** The window's dialogs, all of them. */
  dialogs?: SavedDialog[];
}

export interface SessionChanges {
  windows?: WindowChange[];
  closed?: string[];
  /** All windows, bottom of the stack first. */
  order?: string[];
  focused?: string | null;
  stage?: { w: number; h: number };
  /** The desktop's own dialogs, all of them. */
  dialogs?: SavedDialog[];
}

const same = (a: unknown, b: unknown): boolean => a === b || JSON.stringify(a ?? null) === JSON.stringify(b ?? null);

function placeOf(window: SavedWindow): Placement {
  const place: Placement = { rect: window.rect, state: window.state, minimized: window.minimized };
  if (window.snap) place.snap = window.snap;
  if (window.hangs) place.hangs = true;
  return place;
}

function samePlacement(a: SavedWindow, b: SavedWindow): boolean {
  const [one, other] = [a.rect, b.rect];
  const rect = one === other || (one && other && one.x === other.x && one.y === other.y && one.w === other.w && one.h === other.h);
  const snapped = (snap: SnapPlace | undefined): string => (snap ? [snap.x, snap.y, snap.w, snap.h, snap.group ?? ""].join() : "");
  return Boolean(rect) && a.state === b.state && a.minimized === b.minimized && !a.hangs === !b.hangs && snapped(a.snap) === snapped(b.snap);
}

function viewDifference(was: SavedWindow, now: SavedWindow, change: WindowChange): void {
  const areas = new Map((was.view?.scroll ?? []).map((area) => [area.path, area]));
  const scroll: ScrollPosition[] = [];
  for (const area of now.view?.scroll ?? []) {
    if (!same(areas.get(area.path), area)) scroll.push(area);
    areas.delete(area.path);
  }
  for (const area of areas.values()) scroll.push({ ...area, x: 0, y: 0, ratio: 0 });
  if (scroll.length) change.scroll = scroll;
  const texts = new Map((was.view?.fields ?? []).map((text) => [text.field, text.value]));
  const fields: Array<{ field: string; value: string | null }> = [];
  for (const { field, value } of now.view?.fields ?? []) {
    if (texts.get(field) !== value) fields.push({ field, value });
    texts.delete(field);
  }
  for (const field of texts.keys()) fields.push({ field, value: null });
  if (fields.length) change.fields = fields;
}

/** What makes `to` of `from` (null: they are the same). */
export function difference(from: SavedSession, to: SavedSession): SessionChanges | null {
  const before = new Map(from.windows.map((window) => [window.key, window]));
  const open = new Set(to.windows.map((window) => window.key));
  const changes: SessionChanges = {};
  const windows: WindowChange[] = [];
  for (const window of to.windows) {
    const was = before.get(window.key);
    const change: WindowChange = { key: window.key };
    if (!was) {
      change.appId = window.appId;
      change.place = placeOf(window);
      if (window.params !== undefined && window.params !== null) change.params = window.params;
      if (window.view?.scroll?.length) change.scroll = window.view.scroll;
      if (window.view?.fields?.length) change.fields = window.view.fields;
      if (window.dialogs?.length) change.dialogs = window.dialogs;
      windows.push(change);
      continue;
    }
    if (!samePlacement(was, window)) change.place = placeOf(window);
    if (!same(was.params, window.params)) change.params = window.params ?? null;
    viewDifference(was, window, change);
    if (!same(was.dialogs ?? [], window.dialogs ?? [])) change.dialogs = window.dialogs ?? [];
    if (Object.keys(change).length > 1) windows.push(change);
  }
  if (windows.length) changes.windows = windows;
  const closed = from.windows.filter((window) => !open.has(window.key)).map((window) => window.key);
  if (closed.length) changes.closed = closed;
  // Windows that are new are on top anyway.
  const order = to.windows.map((window) => window.key);
  const expected = [...from.windows.map((window) => window.key).filter((key) => open.has(key)), ...order.filter((key) => !before.has(key))];
  if (expected.join() !== order.join()) changes.order = order;
  if ((from.focused ?? null) !== (to.focused ?? null)) changes.focused = to.focused ?? null;
  if (!same(from.dialogs ?? [], to.dialogs ?? [])) changes.dialogs = to.dialogs ?? [];
  if (Object.keys(changes).length === 0) return null;
  if (to.stage && !same(from.stage, to.stage)) changes.stage = to.stage;
  return changes;
}

function withView(window: SavedWindow, scroll: ScrollPosition[], fields: FieldText[]): SavedWindow {
  const { view: _, ...rest } = window;
  if (!scroll.length && !fields.length) return rest;
  return { ...rest, view: { ...(scroll.length ? { scroll } : {}), ...(fields.length ? { fields } : {}) } };
}

function placed(window: SavedWindow, place: Placement): SavedWindow {
  const { snap: _, hangs: __, ...rest } = window;
  const next: SavedWindow = { ...rest, rect: place.rect, state: place.state, minimized: place.minimized };
  if (place.snap) next.snap = place.snap;
  if (place.hangs) next.hangs = true;
  return next;
}

function withParams(window: SavedWindow, params: unknown): SavedWindow {
  const { params: _, ...rest } = window;
  return params === null || params === undefined ? rest : { ...rest, params };
}

function withDialogs<T extends { dialogs?: SavedDialog[] }>(owner: T, dialogs: SavedDialog[]): T {
  const { dialogs: _, ...rest } = owner;
  return (dialogs.length ? { ...rest, dialogs } : rest) as T;
}

function changedWindow(window: SavedWindow, change: WindowChange): SavedWindow {
  let next = change.place ? placed(window, change.place) : window;
  if ("params" in change) next = withParams(next, change.params);
  if (change.dialogs) next = withDialogs(next, change.dialogs);
  if (change.scroll || change.fields) {
    const moved = new Set((change.scroll ?? []).map((area) => area.path));
    const typed = new Set((change.fields ?? []).map((text) => text.field));
    next = withView(
      next,
      [...(next.view?.scroll ?? []).filter((area) => !moved.has(area.path)), ...(change.scroll ?? []).filter((area) => area.x || area.y)],
      [
        ...(next.view?.fields ?? []).filter((text) => !typed.has(text.field)),
        ...(change.fields ?? []).filter((text): text is FieldText => text.value !== null),
      ],
    );
  }
  return next;
}

function newWindow(key: string, appId: string): SavedWindow {
  return { key, appId, rect: null, state: "normal", minimized: false };
}

/** The session with `changes` in it, as the server puts them in. */
export function merged(session: SavedSession, changes: SessionChanges): SavedSession {
  const closed = new Set(changes.closed ?? []);
  let windows = session.windows.filter((window) => !closed.has(window.key));
  for (const change of changes.windows ?? []) {
    const at = windows.findIndex((window) => window.key === change.key);
    const known = windows[at];
    if (known) windows[at] = changedWindow(known, change);
    else if (change.appId) windows.push(changedWindow(newWindow(change.key, change.appId), change));
  }
  if (changes.order) {
    const rank = new Map(changes.order.map((key, at) => [key, at]));
    const place = (window: SavedWindow): number => rank.get(window.key) ?? Number.MAX_SAFE_INTEGER;
    windows = windows.map((window, at) => ({ window, at })).sort((a, b) => place(a.window) - place(b.window) || a.at - b.at).map(({ window }) => window);
  }
  let focused = "focused" in changes ? (changes.focused ?? null) : session.focused;
  if (focused !== null && !windows.some((window) => window.key === focused)) focused = null;
  const next: SavedSession = { ...session, windows, focused };
  if (changes.stage) next.stage = changes.stage;
  return changes.dialogs ? withDialogs(next, changes.dialogs) : next;
}

/** The pieces some changes are about. */
export class Pieces {
  private readonly names = new Set<string>();

  constructor(lists: Array<SessionChanges | null>) {
    for (const changes of lists) {
      if (!changes) continue;
      for (const key of changes.closed ?? []) this.names.add(`closed ${key}`);
      if (changes.order) this.names.add("order");
      if ("focused" in changes) this.names.add("focused");
      if (changes.dialogs) this.names.add("dialogs");
      for (const change of changes.windows ?? []) {
        for (const part of ["place", "params", "dialogs"] as const) if (part in change) this.names.add(`${part} ${change.key}`);
        for (const area of change.scroll ?? []) this.names.add(`scroll ${change.key} ${area.path}`);
        for (const text of change.fields ?? []) this.names.add(`field ${change.key} ${text.field}`);
      }
    }
  }

  has(name: string): boolean {
    return this.names.has(name);
  }
}

/** `changes` without the pieces `mine` is about: those are newer here (null: nothing is left). */
export function without(changes: SessionChanges, mine: Pieces): SessionChanges | null {
  const left: SessionChanges = {};
  const windows: WindowChange[] = [];
  for (const change of changes.windows ?? []) {
    if (mine.has(`closed ${change.key}`)) continue;
    const kept: WindowChange = { key: change.key };
    if (change.appId) kept.appId = change.appId;
    if (change.place && !mine.has(`place ${change.key}`)) kept.place = change.place;
    if ("params" in change && !mine.has(`params ${change.key}`)) kept.params = change.params;
    if (change.dialogs && !mine.has(`dialogs ${change.key}`)) kept.dialogs = change.dialogs;
    const scroll = change.scroll?.filter((area) => !mine.has(`scroll ${change.key} ${area.path}`));
    if (scroll?.length) kept.scroll = scroll;
    const fields = change.fields?.filter((text) => !mine.has(`field ${change.key} ${text.field}`));
    if (fields?.length) kept.fields = fields;
    if (Object.keys(kept).length > 1) windows.push(kept);
  }
  if (windows.length) left.windows = windows;
  if (changes.closed?.length) left.closed = changes.closed;
  if (changes.order && !mine.has("order")) left.order = changes.order;
  if ("focused" in changes && !mine.has("focused")) left.focused = changes.focused ?? null;
  if (changes.dialogs && !mine.has("dialogs")) left.dialogs = changes.dialogs;
  return Object.keys(left).length ? left : null;
}

/** What `without` left out of the windows of `changes` (`taken` is what it gave). */
export function leftOut(changes: SessionChanges, taken: SessionChanges | null): SessionChanges {
  const rest = without({ windows: changes.windows ?? [] }, new Pieces([taken]));
  return { windows: (rest?.windows ?? []).map(({ appId: _, ...pieces }) => pieces) };
}

/** `session` with the pieces `changes` is about as they were in `before`. */
export function putBack(session: SavedSession, changes: SessionChanges, before: SavedSession): SavedSession {
  const was = new Map(before.windows.map((window) => [window.key, window]));
  const back = new Map(session.windows.map((window) => [window.key, window]));
  let opened = false;
  for (const change of changes.windows ?? []) {
    const old = was.get(change.key);
    const now = back.get(change.key);
    if (!old) {
      opened = back.delete(change.key) || opened;
      continue;
    }
    if (!now) continue;
    let next = change.place ? placed(now, placeOf(old)) : now;
    if ("params" in change) next = withParams(next, old.params);
    if (change.dialogs) next = withDialogs(next, old.dialogs ?? []);
    if (change.scroll || change.fields) {
      const moved = new Set((change.scroll ?? []).map((area) => area.path));
      const typed = new Set((change.fields ?? []).map((text) => text.field));
      const restored = <T>(list: T[] | undefined, former: T[] | undefined, name: (one: T) => string, names: Set<string>): T[] =>
        [...(list ?? []).filter((one) => !names.has(name(one))), ...(former ?? []).filter((one) => names.has(name(one)))].sort((a, b) =>
          name(a) < name(b) ? -1 : 1,
        );
      next = withView(
        next,
        restored(next.view?.scroll, old.view?.scroll, (area) => area.path, moved),
        restored(next.view?.fields, old.view?.fields, (text) => text.field, typed),
      );
    }
    back.set(change.key, next);
  }
  let reopened = false;
  for (const key of changes.closed ?? []) {
    const old = was.get(key);
    if (!old || back.has(key)) continue;
    back.set(key, old);
    reopened = true;
  }
  let windows = [...back.values()];
  if (changes.order || opened || reopened) {
    const rank = new Map(before.windows.map((window, at) => [window.key, at]));
    const place = (window: SavedWindow): number => rank.get(window.key) ?? Number.MAX_SAFE_INTEGER;
    windows = windows.map((window, at) => ({ window, at })).sort((a, b) => place(a.window) - place(b.window) || a.at - b.at).map(({ window }) => window);
  }
  const next: SavedSession = { ...session, windows };
  if ("focused" in changes) next.focused = before.focused;
  if (changes.stage) next.stage = before.stage;
  return changes.dialogs ? withDialogs(next, before.dialogs ?? []) : next;
}
