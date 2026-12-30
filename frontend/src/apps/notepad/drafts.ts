// Unsaved words, kept in this browser (IndexedDB) so that a reload, a
// crash or a closed window keeps what was typed; Notepad brings them back
// the next time it opens, as Windows Notepad does. Each draft carries its
// account, so accounts sharing a browser keep apart. The window itself
// keeps only which tabs are open (the desktop allows it 4 KiB).

import type { TextOrigin } from "../../core/app";
import type { Eol } from "./text";

export interface Draft {
  /** The tab's id: "f:<path>" for a file, "n:<id>" for a new document. */
  id: string;
  text: string;
  eol: Eol;
  bom: boolean;
  /** The file's modification time the changes were made on (0: new). */
  base: number;
  /** When the draft was written (ms). */
  at: number;
  /** A new document's number ("Untitled 2" is 2). */
  untitled?: number;
  /**
   * What it has of the words other pages typed. With all of it, another page
   * had the same text then: it may have gone on with it, or saved it.
   */
  origin?: TextOrigin;
}

export interface DraftStore {
  get(id: string): Promise<Draft | null>;
  /** Every draft of this account, newest first. */
  all(): Promise<Draft[]>;
  put(draft: Draft): Promise<void>;
  drop(id: string): Promise<void>;
}

interface Row extends Draft {
  key: string;
  owner: string;
}

const DB_NAME = "rast-notepad";
const STORE = "drafts";

/** Drafts nobody came back to for this long go. */
export const DRAFT_DAYS = 30;

/** How long the browser's database may take to open before memory stands in. */
const OPEN_WAIT_MS = 1500;

function openDb(): Promise<IDBDatabase> {
  return new Promise((resolve, reject) => {
    if (typeof indexedDB === "undefined") {
      reject(new Error("IndexedDB is not here"));
      return;
    }
    let settled = false;
    let request: IDBOpenDBRequest;
    try {
      request = indexedDB.open(DB_NAME, 1);
    } catch (error) {
      reject(error instanceof Error ? error : new Error("IndexedDB did not open"));
      return;
    }
    // Some browsers keep the request waiting (a private window): give up.
    const timer = setTimeout(() => {
      settled = true;
      reject(new Error("IndexedDB did not answer"));
    }, OPEN_WAIT_MS);
    request.onupgradeneeded = () => {
      const db = request.result;
      if (!db.objectStoreNames.contains(STORE)) {
        db.createObjectStore(STORE, { keyPath: "key" }).createIndex("owner", "owner");
      }
    };
    request.onsuccess = () => {
      clearTimeout(timer);
      if (settled) request.result.close();
      else resolve(request.result);
      settled = true;
    };
    request.onerror = () => {
      clearTimeout(timer);
      settled = true;
      reject(request.error ?? new Error("IndexedDB did not open"));
    };
    request.onblocked = () => {
      clearTimeout(timer);
      settled = true;
      reject(new Error("IndexedDB is busy"));
    };
  });
}

function done<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error ?? new Error("IndexedDB request failed"));
  });
}

function strip(row: Row): Draft {
  const { key: _key, owner: _owner, ...draft } = row;
  return draft;
}

/** Drafts of an account whose desktop somebody visited in this browser go with the visit. */
export async function forgetDrafts(owner: string): Promise<void> {
  const db = await openDb().catch(() => null);
  if (!db) return;
  try {
    const store = db.transaction(STORE, "readwrite").objectStore(STORE);
    for (const key of await done(store.index("owner").getAllKeys(owner))) await done(store.delete(key));
  } finally {
    db.close();
  }
}

/**
 * The drafts of account `owner`. Without IndexedDB (a private window that
 * refuses it) they live in memory, which still covers switching tabs.
 */
export function draftStore(owner: string): DraftStore {
  const memory = new Map<string, Draft>();
  let db: Promise<IDBDatabase | null> | null = null;
  const database = (): Promise<IDBDatabase | null> => {
    db ??= openDb().catch(() => null);
    return db;
  };
  const key = (id: string) => `${owner}\u0000${id}`;

  async function withStore<T>(mode: IDBTransactionMode, run: (store: IDBObjectStore) => Promise<T>, fallback: () => T): Promise<T> {
    const handle = await database();
    if (!handle) return fallback();
    try {
      return await run(handle.transaction(STORE, mode).objectStore(STORE));
    } catch {
      return fallback();
    }
  }

  return {
    get: (id) =>
      withStore(
        "readonly",
        async (store) => {
          const row = (await done(store.get(key(id)))) as Row | undefined;
          return row ? strip(row) : (memory.get(id) ?? null);
        },
        () => memory.get(id) ?? null,
      ),
    all: () =>
      withStore(
        "readonly",
        async (store) => {
          const rows = (await done(store.index("owner").getAll(owner))) as Row[];
          const found = new Map<string, Draft>(rows.map((row) => [row.id, strip(row)]));
          for (const [id, draft] of memory) found.set(id, draft);
          return [...found.values()].sort((a, b) => b.at - a.at);
        },
        () => [...memory.values()].sort((a, b) => b.at - a.at),
      ),
    put: (draft) => {
      memory.set(draft.id, draft);
      return withStore(
        "readwrite",
        async (store) => {
          await done(store.put({ ...draft, key: key(draft.id), owner } satisfies Row));
          memory.delete(draft.id);
        },
        () => undefined,
      );
    },
    drop: (id) => {
      memory.delete(id);
      return withStore(
        "readwrite",
        async (store) => {
          await done(store.delete(key(id)));
        },
        () => undefined,
      );
    },
  };
}
