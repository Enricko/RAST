// A web page window's storage: the window's codec and saves
// (`src/core/web-storage.ts`), and the page's localStorage and IndexedDB
// (`../src/apphost/web_storage.js`) running against them, with a server
// that keeps bundles as `src/api/webstorage.rs` does.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { WebBridge } from "../src/core/web-bridge";
import {
  decodeKey,
  decodeValue,
  encodeKey,
  encodeValue,
  frameName,
  readBundle,
  WebAppStorage,
  writeBundle,
  type StorageApi,
} from "../src/core/web-storage";

const pageScript = readFileSync(join(process.cwd(), "..", "src", "apphost", "web_storage.js"), "utf8");
const RAST = "https://rast.test";

test("values keep what structured clone keeps", async () => {
  const font = Uint8Array.from({ length: 1000 }, (_, i) => i % 251);
  const value = {
    font,
    nested: { when: new Date(5), list: [1, "two", null, undefined, Number.NaN, -0, Infinity] },
    map: new Map<unknown, unknown>([["a", new Set([1, 2])]]),
    big: 12345678901234567890n,
    floats: new Float32Array([1.5, -2]),
    raw: new Uint16Array([7, 8]).buffer,
    $t: "a plain field named like the tag",
    blob: new Blob(["hello"], { type: "text/plain" }),
  };
  const back = decodeValue(await encodeValue(value)) as typeof value;
  assert.deepEqual(back.font, font);
  assert.ok(back.font instanceof Uint8Array);
  assert.deepEqual(back.nested.when, new Date(5));
  assert.equal(back.nested.list.length, 7);
  assert.deepEqual(back.nested.list.slice(0, 4), [1, "two", null, undefined]);
  assert.ok(Number.isNaN(back.nested.list[4]));
  assert.ok(Object.is(back.nested.list[5], -0));
  assert.equal(back.nested.list[6], Infinity);
  assert.deepEqual([...(back.map.get("a") as Set<number>)], [1, 2]);
  assert.equal(back.big, 12345678901234567890n);
  assert.deepEqual([...back.floats], [1.5, -2]);
  assert.deepEqual([...new Uint16Array(back.raw)], [7, 8]);
  assert.equal(back.$t, "a plain field named like the tag");
  assert.equal(await back.blob.text(), "hello");
  assert.equal(back.blob.type, "text/plain");
  const loop: Record<string, unknown> = {};
  loop.self = loop;
  await assert.rejects(encodeValue(loop));
  await assert.rejects(encodeValue({ f: () => 1 }));
});

test("keys read back as the same keys", () => {
  for (const key of [0, -5.5, Infinity, "", "DejaVuSerif.ttf", new Date(9), [1, "a", [new Date(2)]]]) {
    assert.deepEqual(decodeKey(encodeKey(key)), key);
  }
  assert.deepEqual([...new Uint8Array(decodeKey(encodeKey(new Uint8Array([1, 2, 255]))) as ArrayBuffer)], [1, 2, 255]);
  assert.equal(encodeKey(-0), encodeKey(0));
  assert.throws(() => encodeKey(Number.NaN));
  assert.throws(() => encodeKey({}));
});

/** RAST's web storage API, as `src/api/webstorage.rs` answers it. */
function fakeServer() {
  const local = new Map<string, string>();
  const dbs = new Map<string, { meta: unknown; records: Map<string, { store: string; key: string; value: Uint8Array }> }>();
  const posts: unknown[] = [];
  const api: StorageApi = {
    getCsrfToken: () => "csrf",
    get: (async (path: string) => {
      if (path.endsWith("/local")) return { items: Object.fromEntries(local) };
      if (path.endsWith("/idb")) {
        return { databases: [...dbs].map(([name, db]) => ({ name, version: (db.meta as { version: number }).version })) };
      }
      throw new Error(`no GET ${path}`);
    }) as StorageApi["get"],
    post: (async (path: string, body: { set: Record<string, string>; remove: string[]; clear: boolean }) => {
      posts.push(body);
      if (body.clear) local.clear();
      for (const key of body.remove) local.delete(key);
      for (const [key, value] of Object.entries(body.set)) local.set(key, value);
      return { bytes: 0 };
    }) as StorageApi["post"],
    del: (async (_path: string, query: { name: string }) => {
      dbs.delete(query.name);
      return { deleted: true };
    }) as StorageApi["del"],
  };
  const fetcher = (async (input: string, init?: RequestInit) => {
    const url = new URL(input, RAST);
    const name = url.searchParams.get("name") ?? "";
    if (!init?.method || init.method === "GET") {
      const db = dbs.get(name);
      if (!db) return new Response(JSON.stringify({ error: { message: "no such database" } }), { status: 404 });
      const records = [...db.records.values()].sort((a, b) => (a.store + a.key < b.store + b.key ? -1 : 1));
      const bundle = writeBundle(
        { meta: db.meta, records: records.map((r) => ({ store: r.store, key: r.key, size: r.value.length })) },
        records.map((r) => r.value),
      );
      return new Response(bundle);
    }
    assert.equal((init.headers as Record<string, string>)["X-CSRF-Token"], "csrf");
    const { header, rest } = readBundle(new Uint8Array(init.body as Uint8Array));
    const commit = header as { meta?: unknown; ops: { op: string; store: string; key?: string; size?: number }[] };
    const db = dbs.get(name) ?? { meta: null, records: new Map() };
    if (!dbs.has(name) && !commit.meta) return new Response("{}", { status: 404 });
    if (commit.meta) db.meta = commit.meta;
    let at = 0;
    for (const op of commit.ops) {
      if (op.op === "put") {
        db.records.set(`${op.store}\u0000${op.key}`, { store: op.store, key: op.key!, value: rest.slice(at, at + op.size!) });
        at += op.size!;
      } else if (op.op === "delete") db.records.delete(`${op.store}\u0000${op.key}`);
      else for (const id of [...db.records.keys()]) if (id.startsWith(`${op.store}\u0000`)) db.records.delete(id);
    }
    dbs.set(name, db);
    return new Response(JSON.stringify({ bytes: 1 }), { headers: { "content-type": "application/json" } });
  }) as typeof fetch;
  return { api, fetcher, local, dbs, posts };
}

test("the window saves localStorage changes together, a moment later", async () => {
  const server = fakeServer();
  const storage = new WebAppStorage(server.api, "wordcraft", undefined, server.fetcher);
  storage.changeLocal({ set: { a: "1", b: "2" } });
  storage.changeLocal({ remove: ["a"] });
  storage.changeLocal({ set: { c: "3" } });
  await storage.flush();
  assert.deepEqual(server.posts, [{ set: { b: "2", c: "3" }, remove: ["a"], clear: false }]);
  storage.changeLocal({ clear: true });
  storage.changeLocal({ set: { d: "4" } });
  await storage.flush();
  assert.deepEqual(Object.fromEntries(server.local), { d: "4" });
  assert.deepEqual(await storage.loadLocal(), { d: "4" });
});

/** A web page window: the page's script in a frame, the window's bridge and storage around it. */
function frameWith(server: ReturnType<typeof fakeServer>, items: Record<string, string>, files = false) {
  const listeners = new Map<string, ((event: unknown) => void)[]>();
  const on = (type: string, fn: (event: unknown) => void) => listeners.set(type, [...(listeners.get(type) ?? []), fn]);
  const storage = new WebAppStorage(server.api, "wordcraft", undefined, server.fetcher);
  const page: Record<string, unknown> = { name: frameName(items, files) };
  const parent = {
    // The browser copies what the page posts into the window.
    postMessage: (message: unknown, origin: string) => {
      assert.equal(origin, RAST);
      const copy = structuredClone(message);
      setTimeout(() => bridge.receive(copy), 0);
    },
  };
  page.parent = parent;
  const bridge = new WebBridge(
    {
      postMessage: (message) => {
        const copy = structuredClone(message);
        setTimeout(() => {
          for (const fn of listeners.get("message") ?? []) fn({ source: parent, origin: RAST, data: copy });
        }, 0);
      },
    },
    { storage: (request) => storage.handle(request) },
  );
  new Function("window", "location", "addEventListener", pageScript)(page, { origin: RAST }, on);
  return { page, storage, leave: () => (listeners.get("pagehide") ?? []).forEach((fn) => fn({})) };
}

const settle = (ms = 30) => new Promise((resolve) => setTimeout(resolve, ms));

test("the page has the account's localStorage, and its changes reach the server", async () => {
  const server = fakeServer();
  const { page, storage } = frameWith(server, { "wordcraft.ui": '{"theme":"dark"}' });
  const local = page.localStorage as Storage;
  assert.equal(local.getItem("wordcraft.ui"), '{"theme":"dark"}');
  assert.equal(local.length, 1);
  assert.equal(local.key(0), "wordcraft.ui");
  local.setItem("wordcraft_print_settings", "{}");
  (local as unknown as Record<string, string>).other = "x";
  assert.equal((local as unknown as Record<string, string>).other, "x");
  local.removeItem("wordcraft.ui");
  assert.deepEqual(Object.keys(local).sort(), ["other", "wordcraft_print_settings"]);
  // The frame's name keeps it for a reload of the page.
  assert.deepEqual(JSON.parse(String(page.name).slice("rast-storage:".length)).local, { wordcraft_print_settings: "{}", other: "x" });
  assert.throws(() => local.setItem("big", "x".repeat(5 * 1024 * 1024)), { name: "QuotaExceededError" });
  await settle();
  await storage.flush();
  assert.deepEqual(Object.fromEntries(server.local), { wordcraft_print_settings: "{}", other: "x" });
});

/** IndexedDB requests as promises. */
const done = <T>(request: IDBRequest<T>) =>
  new Promise<T>((resolve, reject) => {
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });

function openFonts(indexedDB: IDBFactory): Promise<IDBDatabase> {
  const request = indexedDB.open("wordcraft", 1);
  let upgraded = false;
  request.onupgradeneeded = (event) => {
    upgraded = true;
    assert.equal((event as IDBVersionChangeEvent).oldVersion, 0);
    request.result.createObjectStore("fonts");
  };
  return done(request).then((db) => Object.assign(db, { upgraded }));
}

test("a window that serves the app's files still says so after the page stores something", () => {
  const server = fakeServer();
  const name = (page: Record<string, unknown>) => JSON.parse(String(page.name).slice("rast-storage:".length));
  const serving = frameWith(server, {}, true).page;
  assert.equal(name(serving).files, 1);
  (serving.localStorage as Storage).setItem("a", "1");
  assert.deepEqual(name(serving), { v: 1, files: 1, local: { a: "1" } });
  const plain = frameWith(server, {}).page;
  (plain.localStorage as Storage).setItem("a", "1");
  assert.deepEqual(name(plain), { v: 1, local: { a: "1" } });
});

test("WordCraft's fonts database is kept for the account and opens again in a new window", async () => {
  const server = fakeServer();
  const first = frameWith(server, {});
  const indexedDB = first.page.indexedDB as IDBFactory;
  const db = await openFonts(indexedDB);
  assert.equal((db as IDBDatabase & { upgraded: boolean }).upgraded, true);
  assert.ok(db.objectStoreNames.contains("fonts"));
  const font = Uint8Array.from({ length: 380_660 }, (_, i) => i % 256);
  const tx = db.transaction("fonts", "readwrite");
  const store = tx.objectStore("fonts");
  await done(store.put(font, "DejaVuSerif.ttf"));
  await done(store.put(new Uint8Array([1]), "Other.ttf"));
  await done(store.delete("Other.ttf"));
  await new Promise((resolve) => (tx.oncomplete = resolve));
  assert.deepEqual([...server.dbs.get("wordcraft")!.records.keys()], ["fonts\u0000sDejaVuSerif.ttf"]);

  // Another window (another browser): the database comes from the server.
  const second = frameWith(server, {});
  const again = await openFonts(second.page.indexedDB as IDBFactory);
  assert.equal((again as IDBDatabase & { upgraded: boolean }).upgraded, false);
  assert.equal(again.version, 1);
  const read = again.transaction("fonts").objectStore("fonts");
  assert.deepEqual(await done(read.getAllKeys()), ["DejaVuSerif.ttf"]);
  const [kept] = (await done(read.getAll())) as Uint8Array[];
  assert.ok(kept instanceof Uint8Array);
  assert.deepEqual(kept, font);
  assert.equal(await done(read.count()), 1);
  assert.equal(await done(read.get("missing")), undefined);
  assert.deepEqual(await (second.page.indexedDB as IDBFactory).databases(), [{ name: "wordcraft", version: 1 }]);
});

test("a transaction with a failing request rolls back whole", async () => {
  const server = fakeServer();
  const { page } = frameWith(server, {});
  const indexedDB = page.indexedDB as IDBFactory;
  const open = indexedDB.open("notes", 2);
  open.onupgradeneeded = () => {
    open.result.createObjectStore("notes", { keyPath: "id", autoIncrement: true });
  };
  const db = await done(open);
  const tx = db.transaction(["notes"], "readwrite");
  const store = tx.objectStore("notes");
  assert.equal(await done(store.add({ text: "a" })), 1);
  assert.equal(await done(store.add({ text: "b", id: 10 })), 10);
  assert.equal(await done(store.add({ text: "c" })), 11);
  await new Promise((resolve) => (tx.oncomplete = resolve));

  const failing = db.transaction("notes", "readwrite");
  const notes = failing.objectStore("notes");
  notes.put({ id: 1, text: "changed" });
  const duplicate = notes.add({ id: 10, text: "again" });
  const aborted = new Promise((resolve) => (failing.onabort = resolve));
  await assert.rejects(done(duplicate), { name: "ConstraintError" });
  await aborted;
  assert.equal(failing.error?.name, "ConstraintError");

  const read = db.transaction("notes").objectStore("notes");
  assert.deepEqual(await done(read.getAll()), [
    { text: "a", id: 1 },
    { text: "b", id: 10 },
    { text: "c", id: 11 },
  ]);
  assert.deepEqual(await done(read.getAllKeys(IDBKeyRangeLike(2, 11, false, true))), [10]);
  assert.throws(() => read.put({ id: 3 }), { name: "ReadOnlyError" });
  assert.throws(() => read.createIndex("x", "x"), { name: "NotSupportedError" });
  assert.throws(() => db.transaction("nope"), { name: "NotFoundError" });

  // Opening an older version than the database's is refused.
  await assert.rejects(done(indexedDB.open("notes", 1)), { name: "VersionError" });
  await done(indexedDB.deleteDatabase("notes"));
  assert.equal(server.dbs.has("notes"), false);
});

/** A key range as the page's script reads one (Node has no IDBKeyRange). */
function IDBKeyRangeLike(lower: unknown, upper: unknown, lowerOpen: boolean, upperOpen: boolean): IDBKeyRange {
  return { lower, upper, lowerOpen, upperOpen } as unknown as IDBKeyRange;
}

test("a page without RAST's name keeps the browser's own stores", () => {
  const page: Record<string, unknown> = { name: "" };
  page.parent = { postMessage: () => assert.fail("nothing to post") };
  new Function("window", "location", "addEventListener", pageScript)(page, { origin: RAST }, () => {});
  assert.equal("localStorage" in page, false);
  assert.equal("indexedDB" in page, false);
});
