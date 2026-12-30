// Small choices that go with the account to every browser it uses: the
// folders pinned in File Station and how it shows files, Notepad's letters,
// where files lie on the desktop. They are read and written like the
// browser's own storage, which keeps a copy so that the next start has them
// at once; the server has them for all (`/api/prefs`), and a change made on
// another page is heard here (`prefs.changed`).
//
// What belongs to a device stays with it: how large its screen shows things,
// or what the device is called.

import type { ApiClient } from "./api";
import { PAGE_ID } from "./page-id";

/** What goes with the account, by how its name begins. */
const NAMES = [
  "rast.files.view",
  "rast.files.pickView",
  "rast.files.pane",
  "rast.files.checkboxes",
  "rast.files.sort",
  "rast.desktop.keybindings.",
  "rast.notepad.prefs",
  "rast.terminal.prefs",
  "rast.terminal.names",
  "rast.launcher.layout",
  "rast.recentApps",
  "rast.notifications.dnd.",
];
/** The same for names that say whose they are: the account's number comes next. */
const OWN_NAMES = ["rast.files.quickAccess.", "rast.desktop.files.", "rast.autosave."];
/** Whose the copy in this browser is. */
const OWNER = "rast.prefs.account";
/** The names of those that are not at the server yet, for the next start. */
const UNSENT = "rast.prefs.unsent";
const PATH = "/api/prefs";
const SEND_MS = 250;
/** Until it is tried again, twice as long each time. */
const AGAIN_MS = 4000;
const AGAIN_MOST_MS = 120_000;

/** Lists that two browsers may have added to before the account kept them: together they are the account's. */
const JOINED = "rast.files.quickAccess.";

type Changes = { set?: Record<string, string>; remove?: string[]; origin?: string | null };
interface Copy {
  getItem(name: string): string | null;
  setItem(name: string, value: string): void;
  removeItem(name: string): void;
  key(index: number): string | null;
  readonly length: number;
}

/** Whether `name` is a choice of `account`: another one that uses this browser keeps its own. */
function belongs(name: string, account: number): boolean {
  if (NAMES.some((start) => name.startsWith(start))) return true;
  return OWN_NAMES.some((start) => name === `${start}${account}` || name.startsWith(`${start}${account}.`));
}

function browserCopy(): Copy | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

/** Both lists' entries, the first one's first (null: not two lists). */
export function joined(one: string, other: string): string | null {
  try {
    const [a, b] = [JSON.parse(one) as unknown, JSON.parse(other) as unknown];
    return Array.isArray(a) && Array.isArray(b) ? JSON.stringify([...new Set([...a, ...b])]) : null;
  } catch {
    return null;
  }
}

export class AccountPrefs {
  /** The server's, once it said them. */
  private items: Map<string, string> | null = null;
  /** Changed here and not at the server yet. */
  private fresh = new Map<string, string | null>();
  private readonly listeners = new Map<string, Set<() => void>>();
  private api: ApiClient | null = null;
  private account = 0;
  private timer: ReturnType<typeof setTimeout> | undefined;
  private starts = 0;
  private wait = 0;

  constructor(private readonly copy: () => Copy | null = browserCopy) {}

  getItem(name: string): string | null {
    if (this.fresh.has(name)) return this.fresh.get(name) ?? null;
    if (this.items) return this.items.get(name) ?? null;
    return this.kept(name);
  }

  setItem(name: string, value: string): void {
    if (this.getItem(name) === value) return;
    this.change(name, value);
  }

  removeItem(name: string): void {
    if (this.getItem(name) !== null) this.change(name, null);
  }

  /** `heard` runs when `name` changed on another page; returns what ends it. */
  on(name: string, heard: () => void): () => void {
    const all = this.listeners.get(name) ?? new Set();
    this.listeners.set(name, all.add(heard));
    return () => void all.delete(heard);
  }

  /** The account signed in: have what it chose. A server without it leaves the browser's own. */
  async start(api: ApiClient, account: number): Promise<void> {
    this.starts += 1;
    this.api = api;
    this.account = account;
    this.items = null;
    this.fresh.clear();
    this.wait = 0;
    const copy = this.copy();
    try {
      // Somebody else's choices are not this account's.
      const owner = copy?.getItem(OWNER) ?? null;
      if (copy && owner !== null && owner !== String(account)) {
        for (const name of this.names(copy)) if (!OWN_NAMES.some((start) => name.startsWith(start))) copy.removeItem(name);
        copy.removeItem(UNSENT);
      }
      // Chosen here without a connection, the last time.
      const unsent = owner === String(account) ? (JSON.parse(copy?.getItem(UNSENT) ?? "[]") as unknown) : [];
      if (Array.isArray(unsent)) for (const name of unsent) if (typeof name === "string" && belongs(name, account)) this.fresh.set(name, this.kept(name));
    } catch {
      /* A browser that keeps nothing. */
    }
    await this.refresh();
  }

  /** What the server has now: at the start, and after changes may have been missed. */
  async refresh(): Promise<void> {
    const { api, account } = this;
    if (!api) return;
    const start = this.starts;
    let items: Map<string, string>;
    try {
      const answer = await api.get<{ items?: Record<string, string> }>(PATH);
      items = new Map(Object.entries(answer?.items ?? {}).filter((entry): entry is [string, string] => typeof entry[1] === "string"));
    } catch {
      return; // An older server, or none for a moment: the browser's own copy counts.
    }
    if (start !== this.starts) return;
    const copy = this.copy();
    const known = this.items;
    const before = new Map<string, string | null>(known ?? (copy ? this.names(copy).map((name) => [name, this.kept(name)]) : []));
    this.items = items;
    if (!known) {
      const first = this.kept(OWNER) !== String(account);
      for (const [name, value] of before) {
        if (value === null) continue;
        const theirs = items.get(name);
        // Browsers bring what they have the first time. Later, what the server lacks was removed elsewhere.
        if (first && theirs === undefined) this.setItem(name, value);
        else if (first && theirs !== undefined && name.startsWith(JOINED)) this.setItem(name, joined(theirs, value) ?? theirs);
      }
      this.keep(OWNER, String(account));
    }
    for (const name of new Set([...before.keys(), ...items.keys()])) {
      const now = this.getItem(name);
      if (before.get(name) === now && known) continue;
      if (!this.fresh.has(name)) this.keep(name, now);
      if (before.get(name) !== now) this.tell(name);
    }
    if (this.fresh.size) void this.send();
  }

  stop(): void {
    this.starts += 1;
    void this.send(true);
    this.api = null;
  }

  /** Another page of the account changed something. */
  heard(changes: Changes | null | undefined): void {
    if (!changes || changes.origin === PAGE_ID || !this.items) return;
    const theirs: Array<[string, string | null]> = [...Object.entries(changes.set ?? {}), ...(changes.remove ?? []).map((name): [string, null] => [name, null])];
    for (const [name, value] of theirs) {
      // (What is changed here and not sent yet is newer.)
      if (this.fresh.has(name) || (this.items.get(name) ?? null) === value) continue;
      if (value === null) this.items.delete(name);
      else this.items.set(name, value);
      this.keep(name, value);
      this.tell(name);
    }
  }

  /** Send what is not at the server yet (`leaving`: the page is about to go). */
  async send(leaving = false): Promise<void> {
    clearTimeout(this.timer);
    this.timer = undefined;
    const { api } = this;
    if (!api || !this.items || this.fresh.size === 0) return;
    await this.post(api, new Map(this.fresh), leaving);
    this.keepUnsent();
    if (!this.fresh.size) this.wait = 0;
    else if (this.api === api && this.timer === undefined) {
      this.wait = Math.min(AGAIN_MOST_MS, this.wait ? this.wait * 2 : AGAIN_MS);
      this.timer = setTimeout(() => void this.send(), this.wait);
    }
  }

  private async post(api: ApiClient, sent: Map<string, string | null>, leaving: boolean): Promise<void> {
    const set = Object.fromEntries([...sent].filter((entry): entry is [string, string] => entry[1] !== null));
    const remove = [...sent].filter(([, value]) => value === null).map(([name]) => name);
    try {
      await api.request("POST", PATH, { set, remove }, { keepalive: leaving, headers: { "X-RAST-Desktop": PAGE_ID } });
    } catch (error) {
      // Offline for a moment, or signed out: they are sent again.
      const status = (error as { status?: number }).status ?? 0;
      if (status !== 400 && status !== 413) return;
      // One of them is not taken: that one stays in this browser, the others go.
      if (sent.size > 1) {
        for (const [name, value] of sent) if (!leaving) await this.post(api, new Map([[name, value]]), leaving);
        return;
      }
    }
    for (const [name, value] of sent) {
      if (this.fresh.get(name) !== value) continue;
      this.fresh.delete(name);
      if (value === null) this.items?.delete(name);
      else this.items?.set(name, value);
    }
  }

  private change(name: string, value: string | null): void {
    this.keep(name, value);
    this.fresh.set(name, value);
    this.keepUnsent();
    if (this.wait) {
      // (Something new is worth a try at once.)
      clearTimeout(this.timer);
      this.timer = undefined;
      this.wait = 0;
    }
    if (this.timer === undefined) this.timer = setTimeout(() => void this.send(), SEND_MS);
  }

  private tell(name: string): void {
    for (const heard of [...(this.listeners.get(name) ?? [])]) {
      try {
        heard();
      } catch (error) {
        console.error(error);
      }
    }
  }

  private names(copy: Copy): string[] {
    const names: string[] = [];
    for (let at = 0; at < copy.length; at += 1) {
      const name = copy.key(at);
      if (name && belongs(name, this.account)) names.push(name);
    }
    return names;
  }

  private keepUnsent(): void {
    this.keep(UNSENT, this.fresh.size ? JSON.stringify([...this.fresh.keys()]) : null);
  }

  private kept(name: string): string | null {
    try {
      return this.copy()?.getItem(name) ?? null;
    } catch {
      return null;
    }
  }

  private keep(name: string, value: string | null): void {
    try {
      if (value === null) this.copy()?.removeItem(name);
      else this.copy()?.setItem(name, value);
    } catch {
      /* A full or closed storage: the server has it. */
    }
  }
}

/** The signed-in account's. */
export const accountPrefs = new AccountPrefs();
