// A web page window's storage: the window's side of the localStorage and
// IndexedDB that RAST's script gives a web page app's page (the page's side
// is `src/apphost/web_storage.js`). The page runs in an opaque origin, where
// the browser keeps nothing; the window keeps both for the account on the
// server (`/api/webstorage/{app}`), so an app's settings and what it keeps
// (WordCraft's added fonts) follow the account to every browser.
//
// - The frame's name carries the account's localStorage of the app into
//   the page before its modules run (`frameName`); the page sends its
//   changes (`local`), which the window gathers and saves a moment later.
// - IndexedDB: the page asks for a database when it opens one (`idb.load`)
//   and sends each transaction's changes (`idb.commit`) as it commits.
//   Keys and values travel as the server keeps them: a key as text
//   (`encodeKey`), a value as bytes (`encodeValue`).

import type { ApiClient } from "./api";

/** The frame's name: the account's localStorage of the app. */
export function frameName(items: Record<string, string>, files = false): string {
  return `rast-storage:${JSON.stringify({ v: 1, ...(files ? { files: 1 } : {}), local: items })}`;
}

/** How long the window waits after a change before saving (more may come). */
export const LOCAL_SAVE_MS = 400;

export interface LocalChanges {
  set: Record<string, string>;
  remove: string[];
  clear: boolean;
}

/** A refusal; the page sees it as a DOMException of `storageName`. */
export class StorageError extends Error {
  constructor(
    message: string,
    readonly storageName: "QuotaExceededError" | "UnknownError" = "UnknownError",
  ) {
    super(message);
  }
}

// ---------------------------------------------------------------------------
// Keys and values
// ---------------------------------------------------------------------------

function base64(bytes: Uint8Array): string {
  let text = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    text += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(text);
}

function unbase64(text: string): Uint8Array {
  const raw = atob(text);
  const out = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) out[i] = raw.charCodeAt(i);
  return out;
}

function copyBytes(view: ArrayBufferView | ArrayBuffer): Uint8Array {
  if (view instanceof ArrayBuffer) return new Uint8Array(view.slice(0));
  return new Uint8Array(view.buffer.slice(view.byteOffset, view.byteOffset + view.byteLength) as ArrayBuffer);
}

/** An IndexedDB key as text (numbers, strings, dates, binary and arrays of them). */
export function encodeKey(key: unknown): string {
  if (typeof key === "number" && !Number.isNaN(key)) return `n${Object.is(key, -0) ? 0 : key}`;
  if (typeof key === "string") return `s${key}`;
  if (key instanceof Date && !Number.isNaN(key.getTime())) return `d${key.getTime()}`;
  if (key instanceof ArrayBuffer || ArrayBuffer.isView(key)) return `b${base64(copyBytes(key))}`;
  if (Array.isArray(key)) return `a${JSON.stringify(key.map(encodeKey))}`;
  throw new StorageError("That is not a key.");
}

/** A key from its text ([`encodeKey`]). */
export function decodeKey(text: string): unknown {
  const rest = text.slice(1);
  switch (text[0]) {
    case "n":
      return Number(rest);
    case "s":
      return rest;
    case "d":
      return new Date(Number(rest));
    case "b":
      return unbase64(rest).buffer;
    case "a":
      return (JSON.parse(rest) as string[]).map(decodeKey);
    default:
      throw new StorageError("A stored key is not readable.");
  }
}

const TAG = "$t";
const VIEWS: Record<string, new (buffer: ArrayBuffer) => ArrayBufferView> = {
  Int8Array,
  Uint8Array,
  Uint8ClampedArray,
  Int16Array,
  Uint16Array,
  Int32Array,
  Uint32Array,
  Float32Array,
  Float64Array,
  BigInt64Array,
  BigUint64Array,
  DataView,
};

function viewName(view: ArrayBufferView): string {
  for (const [name, type] of Object.entries(VIEWS)) if (view instanceof type) return name;
  return "Uint8Array";
}

/**
 * A value the page stored, as bytes: 4-byte big-endian length, JSON, then
 * its binary parts (array buffers, typed arrays, blobs) back to back. JSON
 * values stay as they are; anything else is an object tagged `$t` (a part's
 * tag gives its index `i` and length `l`; a plain object with a `$t` of its
 * own is wrapped).
 */
export async function encodeValue(value: unknown): Promise<Uint8Array> {
  const parts: Uint8Array[] = [];
  const seen = new Set<object>();
  const part = (bytes: Uint8Array) => {
    parts.push(bytes);
    return { i: parts.length - 1, l: bytes.length };
  };
  const walk = async (node: unknown): Promise<unknown> => {
    switch (typeof node) {
      case "string":
      case "boolean":
        return node;
      case "number":
        if (Number.isFinite(node) && !Object.is(node, -0)) return node;
        return { [TAG]: "n", v: Object.is(node, -0) ? "-0" : String(node) };
      case "undefined":
        return { [TAG]: "u" };
      case "bigint":
        return { [TAG]: "i", v: node.toString() };
      case "object":
        break;
      default:
        throw new StorageError(`A ${typeof node} cannot be stored.`);
    }
    if (node === null) return null;
    if (seen.has(node)) throw new StorageError("A value that holds itself cannot be stored.");
    seen.add(node);
    try {
      if (node instanceof Date) return { [TAG]: "d", v: String(node.getTime()) };
      if (node instanceof RegExp) return { [TAG]: "r", s: node.source, f: node.flags };
      if (node instanceof ArrayBuffer) return { [TAG]: "ab", ...part(copyBytes(node)) };
      if (ArrayBuffer.isView(node)) return { [TAG]: "v", c: viewName(node), ...part(copyBytes(node)) };
      if (typeof Blob !== "undefined" && node instanceof Blob) {
        const bytes = new Uint8Array(await node.arrayBuffer());
        const file = typeof File !== "undefined" && node instanceof File ? { name: node.name, m: node.lastModified } : {};
        return { [TAG]: "b", type: node.type, ...part(bytes), ...file };
      }
      if (node instanceof Map) {
        const entries: unknown[] = [];
        for (const [k, v] of node) entries.push([await walk(k), await walk(v)]);
        return { [TAG]: "m", v: entries };
      }
      if (node instanceof Set) {
        const entries: unknown[] = [];
        for (const v of node) entries.push(await walk(v));
        return { [TAG]: "s", v: entries };
      }
      if (node instanceof Error) return { [TAG]: "e", n: node.name, m: node.message };
      if (node instanceof Boolean || node instanceof Number || node instanceof String) {
        return { [TAG]: "w", v: await walk(node.valueOf()) };
      }
      if (Array.isArray(node)) {
        const out: unknown[] = [];
        for (let i = 0; i < node.length; i++) out.push(await walk(node[i]));
        return out;
      }
      const out: Record<string, unknown> = {};
      for (const key of Object.keys(node)) out[key] = await walk((node as Record<string, unknown>)[key]);
      return TAG in out ? { [TAG]: "o", v: out } : out;
    } finally {
      seen.delete(node);
    }
  };
  const tree = new TextEncoder().encode(JSON.stringify(await walk(value)));
  const out = new Uint8Array(4 + tree.length + parts.reduce((sum, p) => sum + p.length, 0));
  new DataView(out.buffer).setUint32(0, tree.length);
  out.set(tree, 4);
  let at = 4 + tree.length;
  for (const p of parts) {
    out.set(p, at);
    at += p.length;
  }
  return out;
}

/** A value from its bytes ([`encodeValue`]). */
export function decodeValue(bytes: Uint8Array): unknown {
  const unreadable = () => new StorageError("A stored value is not readable.");
  if (bytes.length < 4) throw unreadable();
  const length = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(0);
  if (4 + length > bytes.length) throw unreadable();
  const tree: unknown = JSON.parse(new TextDecoder().decode(bytes.subarray(4, 4 + length)));

  // The parts follow back to back, in index order; their tags give lengths.
  const lengths = new Map<number, number>();
  const collect = (node: unknown): void => {
    if (node === null || typeof node !== "object") return;
    if (Array.isArray(node)) {
      node.forEach(collect);
      return;
    }
    const tagged = node as Record<string, unknown>;
    if (TAG in tagged && typeof tagged.i === "number" && typeof tagged.l === "number") lengths.set(tagged.i, tagged.l);
    for (const inner of Object.values(tagged)) collect(inner);
  };
  collect(tree);
  const parts: Uint8Array[] = [];
  let at = 4 + length;
  for (let index = 0; index < lengths.size; index++) {
    const size = lengths.get(index);
    if (size === undefined || at + size > bytes.length) throw unreadable();
    parts.push(bytes.slice(at, at + size));
    at += size;
  }
  if (at !== bytes.length) throw unreadable();
  const partAt = (index: unknown): Uint8Array => {
    const found = parts[Number(index)];
    if (!found) throw unreadable();
    return found;
  };

  const unwalk = (node: unknown): unknown => {
    if (node === null || typeof node !== "object") return node;
    if (Array.isArray(node)) return node.map(unwalk);
    const tagged = node as Record<string, unknown>;
    if (!(TAG in tagged)) {
      const out: Record<string, unknown> = {};
      for (const [key, inner] of Object.entries(tagged)) out[key] = unwalk(inner);
      return out;
    }
    switch (tagged[TAG]) {
      case "n":
        return tagged.v === "-0" ? -0 : Number(tagged.v);
      case "u":
        return undefined;
      case "i":
        return BigInt(String(tagged.v));
      case "d":
        return new Date(Number(tagged.v));
      case "r":
        return new RegExp(String(tagged.s), String(tagged.f));
      case "ab":
        return partAt(tagged.i).slice().buffer;
      case "v":
        return new (VIEWS[String(tagged.c)] ?? Uint8Array)(partAt(tagged.i).slice().buffer);
      case "b": {
        const blobPart = partAt(tagged.i).slice().buffer;
        const type = String(tagged.type ?? "");
        if (typeof tagged.name === "string" && typeof File !== "undefined") {
          return new File([blobPart], tagged.name, { type, lastModified: Number(tagged.m) || 0 });
        }
        return new Blob([blobPart], { type });
      }
      case "m":
        return new Map((tagged.v as unknown[][]).map(([k, v]) => [unwalk(k), unwalk(v)]));
      case "s":
        return new Set((tagged.v as unknown[]).map(unwalk));
      case "e": {
        const error = new Error(String(tagged.m ?? ""));
        error.name = String(tagged.n ?? "Error");
        return error;
      }
      case "w":
        return Object(unwalk(tagged.v));
      case "o": {
        const out: Record<string, unknown> = {};
        for (const [key, inner] of Object.entries(tagged.v as Record<string, unknown>)) out[key] = unwalk(inner);
        return out;
      }
      default:
        throw unreadable();
    }
  };
  return unwalk(tree);
}

// ---------------------------------------------------------------------------
// Bundles (as `src/api/webstorage.rs` reads and writes them)
// ---------------------------------------------------------------------------

/** A bundle: 4-byte big-endian length, JSON, then the values back to back. */
export function writeBundle(header: unknown, values: Uint8Array[]): Uint8Array {
  const json = new TextEncoder().encode(JSON.stringify(header));
  const out = new Uint8Array(4 + json.length + values.reduce((sum, v) => sum + v.length, 0));
  new DataView(out.buffer).setUint32(0, json.length);
  out.set(json, 4);
  let at = 4 + json.length;
  for (const value of values) {
    out.set(value, at);
    at += value.length;
  }
  return out;
}

/** A bundle's JSON and the bytes after it. */
export function readBundle(bytes: Uint8Array): { header: unknown; rest: Uint8Array } {
  if (bytes.length < 4) throw new StorageError("RAST's answer is not readable.");
  const length = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength).getUint32(0);
  if (4 + length > bytes.length) throw new StorageError("RAST's answer is not readable.");
  const header: unknown = JSON.parse(new TextDecoder().decode(bytes.subarray(4, 4 + length)));
  return { header, rest: bytes.subarray(4 + length) };
}

// ---------------------------------------------------------------------------
// The window's storage of one app
// ---------------------------------------------------------------------------

/** One change of a page's transaction. */
export type PageOp =
  | { op: "put"; store: string; key: unknown; value: unknown }
  | { op: "delete"; store: string; key: unknown }
  | { op: "clear"; store: string };

export interface LoadedRecord {
  store: string;
  key: unknown;
  value: unknown;
}

export interface LoadedDatabase {
  meta: unknown;
  records: LoadedRecord[];
}

/** What the storage needs of RAST's API client. */
export type StorageApi = Pick<ApiClient, "get" | "post" | "del" | "getCsrfToken">;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function mergeLocal(into: LocalChanges, change: Partial<LocalChanges>): void {
  if (change.clear) {
    into.set = {};
    into.remove = [];
    into.clear = true;
  }
  for (const key of change.remove ?? []) {
    delete into.set[key];
    if (!into.remove.includes(key)) into.remove.push(key);
  }
  for (const [key, value] of Object.entries(change.set ?? {})) {
    into.set[key] = value;
    into.remove = into.remove.filter((k) => k !== key);
  }
}

export class WebAppStorage {
  private pending: LocalChanges | null = null;
  private timer: ReturnType<typeof setTimeout> | null = null;
  private saving: Promise<void> = Promise.resolve();
  private commits: Promise<unknown> = Promise.resolve();

  constructor(
    private readonly api: StorageApi,
    private readonly appId: string,
    /** A save the server refused (shown to the person once). */
    private readonly onFailure: (error: unknown) => void = () => {},
    private readonly fetcher: typeof fetch = (...args) => fetch(...args),
  ) {}

  private get base(): string {
    return `/api/webstorage/${encodeURIComponent(this.appId)}`;
  }

  /** The account's localStorage of the app. */
  async loadLocal(): Promise<Record<string, string>> {
    const answer = await this.api.get<{ items?: Record<string, unknown> }>(`${this.base}/local`);
    const items: Record<string, string> = {};
    for (const [key, value] of Object.entries(answer.items ?? {})) if (typeof value === "string") items[key] = value;
    return items;
  }

  /** What the page asked (a `storage` message): its answer. */
  async handle(message: Record<string, unknown>): Promise<unknown> {
    switch (message.op) {
      case "local":
        this.changeLocal({
          set: isRecord(message.set) ? Object.fromEntries(Object.entries(message.set).map(([k, v]) => [k, String(v)])) : {},
          remove: Array.isArray(message.remove) ? message.remove.map(String) : [],
          clear: message.clear === true,
        });
        return null;
      case "idb.list":
        return this.list();
      case "idb.load":
        return this.load(String(message.db));
      case "idb.commit":
        return this.commit(String(message.db), message.meta, Array.isArray(message.ops) ? (message.ops as PageOp[]) : []);
      case "idb.delete":
        return this.remove(String(message.db));
      default:
        throw new StorageError("RAST does not know that storage request.");
    }
  }

  /** Changes to the localStorage: saved a moment later, together. */
  changeLocal(change: Partial<LocalChanges>): void {
    if (!this.pending) this.pending = { set: {}, remove: [], clear: false };
    mergeLocal(this.pending, change);
    if (this.timer) clearTimeout(this.timer);
    this.timer = setTimeout(() => void this.flush(), LOCAL_SAVE_MS);
  }

  /** Save the localStorage changes now (`leaving`: the page is closing). */
  flush(leaving = false): Promise<void> {
    if (this.timer) clearTimeout(this.timer);
    this.timer = null;
    const changes = this.pending;
    this.pending = null;
    if (!changes) return this.saving;
    const small = JSON.stringify(changes).length < 60_000;
    this.saving = this.saving
      .then(() => this.api.post(`${this.base}/local`, changes, leaving && small ? { keepalive: true } : {}))
      .then(
        () => undefined,
        (error: unknown) => this.onFailure(error),
      );
    return this.saving;
  }

  async list(): Promise<{ name: string; version: number }[]> {
    const answer = await this.api.get<{ databases?: { name: string; version: number }[] }>(`${this.base}/idb`);
    return answer.databases ?? [];
  }

  /** The account's database `name` (null: it has none). */
  async load(name: string): Promise<LoadedDatabase | null> {
    await this.commits;
    const response = await this.fetcher(`${this.base}/idb/db?name=${encodeURIComponent(name)}`, { credentials: "same-origin" });
    if (response.status === 404) return null;
    if (!response.ok) throw await refusal(response);
    const { header, rest } = readBundle(new Uint8Array(await response.arrayBuffer()));
    const about = isRecord(header) ? header : {};
    const records: LoadedRecord[] = [];
    let at = 0;
    for (const entry of Array.isArray(about.records) ? about.records : []) {
      if (!isRecord(entry)) continue;
      const size = Number(entry.size);
      const value = rest.subarray(at, at + size);
      at += size;
      records.push({ store: String(entry.store), key: decodeKey(String(entry.key)), value: decodeValue(value) });
    }
    return { meta: about.meta ?? null, records };
  }

  /** A transaction's changes, all or nothing (one after another). */
  commit(name: string, meta: unknown, ops: PageOp[]): Promise<null> {
    const run = async (): Promise<null> => {
      const listed: Record<string, unknown>[] = [];
      const values: Uint8Array[] = [];
      for (const op of ops) {
        if (op.op === "put") {
          const bytes = await encodeValue(op.value);
          listed.push({ op: "put", store: String(op.store), key: encodeKey(op.key), size: bytes.length });
          values.push(bytes);
        } else if (op.op === "delete") {
          listed.push({ op: "delete", store: String(op.store), key: encodeKey(op.key) });
        } else if (op.op === "clear") {
          listed.push({ op: "clear", store: String(op.store) });
        }
      }
      const body = writeBundle({ ...(meta === undefined || meta === null ? {} : { meta }), ops: listed }, values);
      const response = await this.fetcher(`${this.base}/idb/db?name=${encodeURIComponent(name)}`, {
        method: "POST",
        credentials: "same-origin",
        headers: { "Content-Type": "application/octet-stream", "X-CSRF-Token": this.api.getCsrfToken() },
        body: body as BodyInit,
      });
      if (!response.ok) throw await refusal(response);
      return null;
    };
    const done = this.commits.then(run, run);
    this.commits = done.catch(() => undefined);
    return done;
  }

  async remove(name: string): Promise<null> {
    await this.commits;
    await this.api.del(`${this.base}/idb/db`, { name });
    return null;
  }
}

/** The server's refusal as the page should see it. */
async function refusal(response: Response): Promise<StorageError> {
  const payload = (await response.json().catch(() => null)) as { error?: { message?: string } } | null;
  const message = payload?.error?.message ?? `RAST answered ${response.status}`;
  return new StorageError(message, response.status === 413 ? "QuotaExceededError" : "UnknownError");
}
