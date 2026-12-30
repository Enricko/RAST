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
  "rast.files.quickAccess.",
  "rast.desktop.files.",
  "rast.desktop.keybindings.",
  "rast.notepad.prefs",
  "rast.terminal.prefs",
  "rast.terminal.names",
  "rast.launcher.layout",
  "rast.recentApps",
  "rast.notifications.dnd.",
  "rast.autosave.",
];
/** Whose the copy in this browser is. */
const OWNER = "rast.prefs.account";
const PATH = "/api/prefs";
const SEND_MS = 250;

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

const belongs = (name: string): boolean => NAMES.some((start) => name.startsWith(start));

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
    const copy = this.copy();
    try {
      // Somebody else's choices are not this account's.
      const owner = copy?.getItem(OWNER) ?? null;
      if (copy && owner !== null && owner !== String(account)) for (const name of this.names(copy)) copy.removeItem(name);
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
        // The first browsers bring what they have.
        if (theirs === undefined) this.setItem(name, value);
        else if (first && name.startsWith(JOINED)) this.setItem(name, joined(theirs, value) ?? theirs);
      }
      this.keep(OWNER, String(account));
    }
    for (const name of new Set([...before.keys(), ...items.keys()])) {
      const now = this.getItem(name);
      if (before.get(name) === now && known) continue;
      if (!this.fresh.has(name)) this.keep(name, now);
      if (before.get(name) !== now) this.tell(name);
    }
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
    const sent = new Map(this.fresh);
    const set = Object.fromEntries([...sent].filter((entry): entry is [string, string] => entry[1] !== null));
    const remove = [...sent].filter(([, value]) => value === null).map(([name]) => name);
    try {
      await api.request("POST", PATH, { set, remove }, { keepalive: leaving, headers: { "X-RAST-Desktop": PAGE_ID } });
    } catch (error) {
      // Offline for a moment: they go with the next one. What the server does not take stays here.
      const status = (error as { status?: number }).status ?? 0;
      if (status < 400 || status >= 500) return;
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
      if (name && belongs(name)) names.push(name);
    }
    return names;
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
