// RAST's storage for a web page window's page, inside its sandboxed frame
// (served in the page by `/api/appweb`, before `web_bridge.js`). The page's
// origin is opaque, so the browser keeps nothing for it: its localStorage
// and indexedDB throw. RAST keeps both for each account instead
// (`/api/webstorage`), through the window that frames the page
// (`frontend/src/core/web-storage.ts`):
// - the window names the frame `rast-storage:{"v":1,"local":{…}}` with the
//   account's localStorage of the app, so the page has it before its own
//   modules run; every change goes to the window, and into the frame's
//   name (the page reloaded in its frame keeps it);
// - indexedDB is a database in the page's memory, loaded from the window
//   when a database opens and saved through it when a transaction commits:
//   databases with versions, object stores with or without a key path and
//   key generator, put, add, get, getKey, getAll, getAllKeys, count, delete
//   and clear by key or key range, and transactions that commit or abort
//   whole, one at a time per database. Indexes and cursors throw
//   NotSupportedError.
// A page without that name (opened in a tab of its own) keeps the browser's
// stores.
(() => {
  "use strict";
  const PREFIX = "rast-storage:";
  const parent = window.parent;
  if (parent === window || typeof window.name !== "string" || !window.name.startsWith(PREFIX)) return;
  let snapshot;
  try {
    snapshot = JSON.parse(window.name.slice(PREFIX.length));
  } catch {
    return;
  }
  if (!snapshot || snapshot.v !== 1) return;
  const rast = location.origin;
  const post = (message) => parent.postMessage({ rastWeb: 1, ...message }, rast);
  const define = (name, value) =>
    Object.defineProperty(window, name, { configurable: true, enumerable: true, writable: true, value });
  const fail = (name, message) => new DOMException(message, name);

  // -------------------------------------------------------------------------
  // localStorage
  // -------------------------------------------------------------------------
  const LOCAL_MAX = 5 * 1024 * 1024;
  const items = new Map();
  for (const [key, value] of Object.entries(snapshot.local || {})) {
    if (typeof value === "string") items.set(key, value);
  }
  /** UTF-8 bytes of a string (as the server counts them). */
  const bytes = (text) => {
    let n = 0;
    for (let i = 0; i < text.length; i++) {
      const c = text.charCodeAt(i);
      if (c < 0x80) n += 1;
      else if (c < 0x800) n += 2;
      else if (c >= 0xd800 && c < 0xdc00 && i + 1 < text.length) {
        n += 4;
        i += 1;
      } else n += 3;
    }
    return n;
  };
  let used = 0;
  for (const [key, value] of items) used += bytes(key) + bytes(value);

  let changes = null;
  const remember = () => {
    try {
      // `files`: the window serves the app's own files (see `web_bridge.js`).
      const files = snapshot.files === 1 ? { files: 1 } : {};
      window.name = PREFIX + JSON.stringify({ v: 1, ...files, local: Object.fromEntries(items) });
    } catch {
      // The name only helps a reload in the frame.
    }
  };
  const send = () => {
    const sending = changes;
    changes = null;
    if (sending) post({ kind: "storage", op: "local", ...sending });
  };
  const change = (fn) => {
    if (!changes) {
      changes = { set: {}, remove: [], clear: false };
      setTimeout(send, 0);
    }
    fn(changes);
    remember();
  };
  addEventListener("pagehide", send);

  class RastStorage {
    get length() {
      return items.size;
    }
    key(index) {
      const at = Number(index) >>> 0;
      let i = 0;
      for (const key of items.keys()) if (i++ === at) return key;
      return null;
    }
    getItem(key) {
      const value = items.get(String(key));
      return value === undefined ? null : value;
    }
    setItem(key, value) {
      key = String(key);
      value = String(value);
      const before = items.get(key);
      if (before === value) return;
      const next = used - (before === undefined ? 0 : bytes(key) + bytes(before)) + bytes(key) + bytes(value);
      if (next > LOCAL_MAX) throw fail("QuotaExceededError", `Setting the value of '${key}' exceeded the quota.`);
      items.set(key, value);
      used = next;
      change((c) => {
        c.set[key] = value;
        c.remove = c.remove.filter((k) => k !== key);
      });
    }
    removeItem(key) {
      key = String(key);
      const before = items.get(key);
      if (before === undefined) return;
      items.delete(key);
      used -= bytes(key) + bytes(before);
      change((c) => {
        delete c.set[key];
        if (!c.clear) c.remove.push(key);
      });
    }
    clear() {
      if (!items.size) return;
      items.clear();
      used = 0;
      change((c) => {
        c.set = {};
        c.remove = [];
        c.clear = true;
      });
    }
  }
  if (typeof Storage === "function") Object.setPrototypeOf(RastStorage.prototype, Storage.prototype);
  const storage = new RastStorage();
  const local = new Proxy(storage, {
    get(target, name) {
      if (typeof name === "symbol" || name in target) return Reflect.get(target, name, target);
      return items.get(name);
    },
    set(target, name, value) {
      if (typeof name === "symbol" || name in target) return Reflect.set(target, name, value, target);
      target.setItem(name, value);
      return true;
    },
    deleteProperty(target, name) {
      if (typeof name !== "symbol") target.removeItem(name);
      return true;
    },
    has(target, name) {
      return name in target || (typeof name === "string" && items.has(name));
    },
    ownKeys() {
      return [...items.keys()];
    },
    getOwnPropertyDescriptor(target, name) {
      if (typeof name !== "string" || !items.has(name)) return undefined;
      return { value: items.get(name), writable: true, enumerable: true, configurable: true };
    },
  });
  Object.defineProperty(window, "localStorage", { configurable: true, enumerable: true, get: () => local });

  // -------------------------------------------------------------------------
  // The window: requests and their answers
  // -------------------------------------------------------------------------
  let nextId = 1;
  const waiting = new Map();
  const ask = (op, fields) =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      waiting.set(id, { resolve, reject });
      try {
        post({ kind: "storage", id, op, ...fields });
      } catch (error) {
        waiting.delete(id);
        reject(error);
      }
    });
  addEventListener("message", (event) => {
    if (event.source !== parent || event.origin !== rast) return;
    const message = event.data;
    if (!message || message.rastWeb !== 1 || message.kind !== "storage-reply") return;
    const pending = waiting.get(message.id);
    if (!pending) return;
    waiting.delete(message.id);
    if (message.ok) pending.resolve(message.result);
    else {
      const name = message.name === "QuotaExceededError" ? "QuotaExceededError" : "UnknownError";
      pending.reject(fail(name, String(message.error || "RAST could not keep it")));
    }
  });
  const nextTask = () => new Promise((resolve) => setTimeout(resolve, 0));

  // -------------------------------------------------------------------------
  // Keys
  // -------------------------------------------------------------------------
  /** A valid key, copied (undefined: not a key). */
  const toKey = (value, seen = []) => {
    if (typeof value === "number") return Number.isNaN(value) ? undefined : value;
    if (typeof value === "string") return value;
    if (value instanceof Date) {
      const time = value.getTime();
      return Number.isNaN(time) ? undefined : new Date(time);
    }
    if (value instanceof ArrayBuffer) return value.slice(0);
    if (ArrayBuffer.isView(value)) return value.buffer.slice(value.byteOffset, value.byteOffset + value.byteLength);
    if (Array.isArray(value)) {
      if (seen.includes(value)) return undefined;
      seen.push(value);
      const out = [];
      for (let i = 0; i < value.length; i++) {
        const key = i in value ? toKey(value[i], seen) : undefined;
        if (key === undefined) return undefined;
        out.push(key);
      }
      seen.pop();
      return out;
    }
    return undefined;
  };
  const mustKey = (value) => {
    const key = toKey(value);
    if (key === undefined) throw fail("DataError", "The parameter is not a valid key.");
    return key;
  };
  const rank = (key) =>
    typeof key === "number" ? 0 : key instanceof Date ? 1 : typeof key === "string" ? 2 : key instanceof ArrayBuffer ? 3 : 4;
  const order = (a, b) => (a === b ? 0 : a < b ? -1 : 1);
  const cmp = (a, b) => {
    const ra = rank(a);
    const rb = rank(b);
    if (ra !== rb) return order(ra, rb);
    if (ra === 0 || ra === 2) return order(a, b);
    if (ra === 1) return order(a.getTime(), b.getTime());
    const x = ra === 3 ? new Uint8Array(a) : a;
    const y = ra === 3 ? new Uint8Array(b) : b;
    for (let i = 0; i < Math.min(x.length, y.length); i++) {
      const c = ra === 3 ? order(x[i], y[i]) : cmp(x[i], y[i]);
      if (c) return c;
    }
    return order(x.length, y.length);
  };
  /** A query (a key or a key range) as a test of keys (null: every key). */
  const toQuery = (query, required) => {
    if (query === undefined || query === null) {
      if (required) throw fail("DataError", "The parameter is not a valid key or key range.");
      return null;
    }
    if (typeof query === "object" && "lower" in query && "upper" in query && "lowerOpen" in query) {
      const lower = query.lower === undefined ? undefined : mustKey(query.lower);
      const upper = query.upper === undefined ? undefined : mustKey(query.upper);
      return (key) => {
        if (lower !== undefined) {
          const c = cmp(lower, key);
          if (c > 0 || (c === 0 && query.lowerOpen)) return false;
        }
        if (upper !== undefined) {
          const c = cmp(key, upper);
          if (c > 0 || (c === 0 && query.upperOpen)) return false;
        }
        return true;
      };
    }
    const only = mustKey(query);
    return (key) => cmp(only, key) === 0;
  };
  /** Where a key is in sorted records: its index, and whether it is there. */
  const find = (records, key) => {
    let lo = 0;
    let hi = records.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      const c = cmp(records[mid].key, key);
      if (c === 0) return { at: mid, found: true };
      if (c < 0) lo = mid + 1;
      else hi = mid;
    }
    return { at: lo, found: false };
  };
  const pathValue = (value, path) => {
    if (Array.isArray(path)) {
      const out = [];
      for (const part of path) {
        const found = pathValue(value, part);
        if (found === undefined) return undefined;
        out.push(found);
      }
      return out;
    }
    if (path === "") return value;
    let at = value;
    for (const part of path.split(".")) {
      if (at === null || at === undefined || !(typeof at === "object" || typeof at === "string")) return undefined;
      if (!(part in Object(at))) return undefined;
      at = at[part];
    }
    return at;
  };
  const setPath = (value, path, key) => {
    const parts = path.split(".");
    let at = value;
    for (const part of parts.slice(0, -1)) {
      if (at[part] === undefined) at[part] = {};
      at = at[part];
      if (at === null || typeof at !== "object") throw fail("DataError", "The key path cannot take the generated key.");
    }
    at[parts[parts.length - 1]] = key;
  };
  const validPath = (path) => {
    const one = (p) => typeof p === "string" && (p === "" || p.split(".").every((part) => /^[\p{L}\p{Nl}$_][\p{L}\p{Nl}\p{Mn}\p{Mc}\p{Nd}\p{Pc}$_‌‍]*$/u.test(part)));
    return Array.isArray(path) ? path.length > 0 && path.every(one) : one(path);
  };

  // -------------------------------------------------------------------------
  // Events and lists
  // -------------------------------------------------------------------------
  const handlers = (proto, names) => {
    for (const name of names) {
      const slot = Symbol(name);
      Object.defineProperty(proto, `on${name}`, {
        configurable: true,
        enumerable: true,
        get() {
          return this[slot] ? this[slot].fn : null;
        },
        set(fn) {
          if (this[slot]) this.removeEventListener(name, this[slot].listener);
          this[slot] = null;
          if (typeof fn === "function") {
            const listener = (event) => fn.call(this, event);
            this[slot] = { fn, listener };
            this.addEventListener(name, listener);
          }
        },
      });
    }
  };
  const fire = (target, type, extra = {}) => {
    let event;
    if ((type === "upgradeneeded" || type === "versionchange" || type === "blocked") && typeof IDBVersionChangeEvent === "function") {
      event = new IDBVersionChangeEvent(type, extra);
    } else {
      event = new Event(type, { bubbles: type === "error", cancelable: type === "error" });
      for (const [name, value] of Object.entries(extra)) Object.defineProperty(event, name, { value });
    }
    target.dispatchEvent(event);
    return event;
  };
  const list = (names) => {
    const out = [...names].sort();
    Object.defineProperties(out, {
      item: { value: (i) => (i >= 0 && i < out.length ? out[i] : null) },
      contains: { value: (name) => out.includes(name) },
    });
    return out;
  };

  // -------------------------------------------------------------------------
  // Databases
  // -------------------------------------------------------------------------
  /** Databases the page opened: name -> Promise of its data. */
  const loaded = new Map();
  /**
   * A database's data: { name, version, stores: Map(name -> { keyPath,
   * autoIncrement, current, records: [{ key, value }] (sorted by key) }),
   * connections: Set, queue: Promise (its transactions run one at a time) }.
   */
  const database = (name) => {
    let data = loaded.get(name);
    if (!data) {
      data = ask("idb.load", { db: name }).then((found) => {
        const stores = new Map();
        const meta = (found && found.meta) || {};
        for (const [store, about] of Object.entries(meta.stores || {})) {
          stores.set(store, {
            keyPath: about.keyPath === undefined ? null : about.keyPath,
            autoIncrement: Boolean(about.autoIncrement),
            current: Number(about.current) || 1,
            records: [],
          });
        }
        for (const record of (found && found.records) || []) {
          const store = stores.get(record.store);
          const key = toKey(record.key);
          if (!store || key === undefined) continue;
          const { at, found: there } = find(store.records, key);
          if (!there) store.records.splice(at, 0, { key, value: record.value });
        }
        return { name, version: found ? Number(meta.version) || 1 : 0, stores, connections: new Set(), queue: Promise.resolve() };
      });
      data.catch(() => loaded.delete(name));
      loaded.set(name, data);
    }
    return data;
  };
  const metaOf = (data) => {
    const stores = {};
    for (const [name, store] of data.stores) {
      stores[name] = { keyPath: store.keyPath, autoIncrement: store.autoIncrement, current: store.current };
    }
    return { version: data.version, stores };
  };

  class RastIDBRequest extends EventTarget {
    constructor(source, transaction) {
      super();
      this.source = source;
      this.transaction = transaction;
      this.readyState = "pending";
      this._result = undefined;
      this._error = null;
    }
    get result() {
      if (this.readyState !== "done") throw fail("InvalidStateError", "The request has not finished.");
      return this._result;
    }
    get error() {
      if (this.readyState !== "done") throw fail("InvalidStateError", "The request has not finished.");
      return this._error;
    }
    /** Done: fire success or error (true: an error nobody prevented). */
    _finish(ok, value) {
      this.readyState = "done";
      if (ok) {
        this._result = value;
        fire(this, "success");
        return false;
      }
      this._result = undefined;
      this._error = value;
      return !fire(this, "error").defaultPrevented;
    }
  }
  handlers(RastIDBRequest.prototype, ["success", "error"]);
  class RastIDBOpenDBRequest extends RastIDBRequest {}
  handlers(RastIDBOpenDBRequest.prototype, ["blocked", "upgradeneeded"]);

  class RastIDBTransaction extends EventTarget {
    constructor(connection, names, mode, upgrade = false) {
      super();
      this.db = connection;
      this.mode = mode;
      this.error = null;
      this._names = names;
      this._upgrade = upgrade;
      this._pending = [];
      this._undo = [];
      this._ops = [];
      this._stores = new Map();
      this._state = "active";
      this._done = new Promise((resolve) => {
        this._resolve = resolve;
      });
      if (!upgrade) {
        const data = connection._data;
        data.queue = data.queue.then(() => this._run());
      }
    }
    get objectStoreNames() {
      return list(this._upgrade ? this.db._data.stores.keys() : this._names);
    }
    get durability() {
      return "default";
    }
    objectStore(name) {
      if (this._state === "finished") throw fail("InvalidStateError", "The transaction has finished.");
      name = String(name);
      const known = this._upgrade ? this.db._data.stores.has(name) : this._names.includes(name);
      if (!known) throw fail("NotFoundError", `No object store named '${name}' in this transaction.`);
      let store = this._stores.get(name);
      if (!store) {
        store = new RastIDBObjectStore(this, name);
        this._stores.set(name, store);
      }
      return store;
    }
    abort() {
      if (this._state === "committing" || this._state === "finished") {
        throw fail("InvalidStateError", "The transaction has finished.");
      }
      this._abort(fail("AbortError", "The transaction was aborted."), false);
    }
    commit() {
      if (this._state !== "active") throw fail("InvalidStateError", "The transaction has finished.");
    }
    /** A request: `work` runs when the transaction gets to it. */
    _request(source, work, request = new RastIDBRequest(source, this)) {
      if (this._state !== "active") throw fail("TransactionInactiveError", "The transaction has finished.");
      this._pending.push({ request, work });
      return request;
    }
    _writable() {
      if (this._state !== "active") throw fail("TransactionInactiveError", "The transaction has finished.");
      if (this.mode === "readonly") throw fail("ReadOnlyError", "The transaction is read-only.");
    }
    async _run() {
      for (;;) {
        while (this._pending.length && this._state === "active") {
          const { request, work } = this._pending.shift();
          let ok = true;
          let value;
          try {
            value = work();
          } catch (error) {
            ok = false;
            value = error;
          }
          if (request._finish(ok, value) && this._state === "active") {
            this.error = value;
            this._abort(value, true);
          }
          await null;
        }
        if (this._state !== "active") break;
        await nextTask();
        if (!this._pending.length) break;
      }
      if (this._state === "active") await this._commit();
      return this._done;
    }
    async _commit() {
      this._state = "committing";
      if (this.mode !== "readonly" && (this._ops.length || this._upgrade)) {
        const data = this.db._data;
        try {
          await ask("idb.commit", { db: data.name, meta: metaOf(data), ops: this._ops });
        } catch (error) {
          this._state = "active";
          this._abort(error, true);
          return;
        }
      }
      this._state = "finished";
      fire(this, "complete");
      this._resolve();
    }
    _abort(error, fromError) {
      this._state = "finished";
      if (!fromError || !this.error) this.error = error;
      for (const step of this._undo.reverse()) step();
      this._undo = [];
      for (const { request } of this._pending.splice(0)) {
        request._finish(false, fail("AbortError", "The transaction was aborted."));
      }
      fire(this, "abort");
      this._resolve();
    }
  }
  handlers(RastIDBTransaction.prototype, ["abort", "complete", "error"]);

  class RastIDBObjectStore {
    constructor(transaction, name) {
      this.transaction = transaction;
      this._name = name;
    }
    _store() {
      const store = this.transaction.db._data.stores.get(this._name);
      if (!store) throw fail("InvalidStateError", "The object store was deleted.");
      return store;
    }
    get name() {
      return this._name;
    }
    get keyPath() {
      const path = this._store().keyPath;
      return Array.isArray(path) ? [...path] : path;
    }
    get autoIncrement() {
      return this._store().autoIncrement;
    }
    get indexNames() {
      return list([]);
    }
    put(value, key) {
      return this._write(value, key, false);
    }
    add(value, key) {
      return this._write(value, key, true);
    }
    _write(value, key, add) {
      const tx = this.transaction;
      tx._writable();
      const store = this._store();
      const copy = structuredClone(value);
      let chosen;
      if (store.keyPath !== null) {
        if (key !== undefined) throw fail("DataError", "An object store with a key path takes no separate key.");
        const at = pathValue(copy, store.keyPath);
        if (at !== undefined) chosen = mustKey(at);
        else if (!store.autoIncrement || Array.isArray(store.keyPath)) {
          throw fail("DataError", "The value has no key at the object store's key path.");
        }
      } else if (key !== undefined) chosen = mustKey(key);
      else if (!store.autoIncrement) throw fail("DataError", "The object store needs a key for the value.");
      return tx._request(this, () => {
        const before = store.current;
        let generated = false;
        if (chosen === undefined) {
          if (store.current > 2 ** 53) throw fail("ConstraintError", "The key generator has run out of keys.");
          chosen = store.current;
          generated = true;
        }
        const { at, found } = find(store.records, chosen);
        if (found && add) throw fail("ConstraintError", "A record with that key is already in the object store.");
        if (generated && store.keyPath !== null) setPath(copy, store.keyPath, chosen);
        if (store.autoIncrement && typeof chosen === "number" && chosen >= store.current) {
          store.current = Math.floor(chosen) + 1;
        }
        const old = found ? store.records[at] : null;
        if (found) store.records[at] = { key: chosen, value: copy };
        else store.records.splice(at, 0, { key: chosen, value: copy });
        tx._undo.push(() => {
          store.current = before;
          const now = find(store.records, chosen);
          if (old) store.records[now.at] = old;
          else if (now.found) store.records.splice(now.at, 1);
        });
        tx._ops.push({ op: "put", store: this._name, key: chosen, value: copy });
        return Array.isArray(chosen) ? [...chosen] : chosen;
      });
    }
    _read(query, required, pick) {
      const tx = this.transaction;
      const store = this._store();
      const test = toQuery(query, required);
      return tx._request(this, () => pick(test ? store.records.filter((r) => test(r.key)) : store.records));
    }
    get(query) {
      return this._read(query, true, (records) => (records.length ? structuredClone(records[0].value) : undefined));
    }
    getKey(query) {
      return this._read(query, true, (records) => (records.length ? toKey(records[0].key) : undefined));
    }
    getAll(query, count) {
      const limit = count === undefined || count === 0 ? Infinity : Number(count) >>> 0 || Infinity;
      return this._read(query, false, (records) => records.slice(0, limit).map((r) => structuredClone(r.value)));
    }
    getAllKeys(query, count) {
      const limit = count === undefined || count === 0 ? Infinity : Number(count) >>> 0 || Infinity;
      return this._read(query, false, (records) => records.slice(0, limit).map((r) => toKey(r.key)));
    }
    count(query) {
      return this._read(query, false, (records) => records.length);
    }
    delete(query) {
      const tx = this.transaction;
      tx._writable();
      const store = this._store();
      const test = toQuery(query, true);
      return tx._request(this, () => {
        const gone = store.records.filter((r) => test(r.key));
        if (!gone.length) return undefined;
        store.records = store.records.filter((r) => !test(r.key));
        tx._undo.push(() => {
          for (const record of gone) {
            const { at, found } = find(store.records, record.key);
            if (!found) store.records.splice(at, 0, record);
          }
        });
        for (const record of gone) tx._ops.push({ op: "delete", store: this._name, key: record.key });
        return undefined;
      });
    }
    clear() {
      const tx = this.transaction;
      tx._writable();
      const store = this._store();
      return tx._request(this, () => {
        const before = store.records;
        store.records = [];
        tx._undo.push(() => {
          store.records = before;
        });
        tx._ops.push({ op: "clear", store: this._name });
        return undefined;
      });
    }
    createIndex() {
      throw fail("NotSupportedError", "Indexes are not available in RAST's storage.");
    }
    index() {
      throw fail("NotSupportedError", "Indexes are not available in RAST's storage.");
    }
    deleteIndex() {
      throw fail("NotSupportedError", "Indexes are not available in RAST's storage.");
    }
    openCursor() {
      throw fail("NotSupportedError", "Cursors are not available in RAST's storage.");
    }
    openKeyCursor() {
      throw fail("NotSupportedError", "Cursors are not available in RAST's storage.");
    }
  }

  class RastIDBDatabase extends EventTarget {
    constructor(data) {
      super();
      this._data = data;
      this._closed = false;
      this._upgrading = null;
      data.connections.add(this);
    }
    get name() {
      return this._data.name;
    }
    get version() {
      return this._data.version;
    }
    get objectStoreNames() {
      return list(this._data.stores.keys());
    }
    createObjectStore(name, options = {}) {
      const tx = this._upgrading;
      if (!tx || tx._state !== "active") throw fail("InvalidStateError", "Object stores are made only while the database upgrades.");
      name = String(name);
      const keyPath = options.keyPath === undefined || options.keyPath === null ? null : options.keyPath;
      const autoIncrement = Boolean(options.autoIncrement);
      if (keyPath !== null && !validPath(keyPath)) throw fail("SyntaxError", "The key path is not valid.");
      if (autoIncrement && (keyPath === "" || Array.isArray(keyPath))) {
        throw fail("InvalidAccessError", "A key generator needs a key path that names a property.");
      }
      if (this._data.stores.has(name)) throw fail("ConstraintError", `An object store named '${name}' is already there.`);
      this._data.stores.set(name, { keyPath: Array.isArray(keyPath) ? [...keyPath] : keyPath, autoIncrement, current: 1, records: [] });
      tx._undo.push(() => this._data.stores.delete(name));
      tx._ops.push({ op: "clear", store: name });
      return tx.objectStore(name);
    }
    deleteObjectStore(name) {
      const tx = this._upgrading;
      if (!tx || tx._state !== "active") throw fail("InvalidStateError", "Object stores are removed only while the database upgrades.");
      name = String(name);
      const store = this._data.stores.get(name);
      if (!store) throw fail("NotFoundError", `No object store named '${name}'.`);
      this._data.stores.delete(name);
      tx._stores.delete(name);
      tx._undo.push(() => this._data.stores.set(name, store));
      tx._ops.push({ op: "clear", store: name });
    }
    transaction(names, mode = "readonly") {
      if (this._closed) throw fail("InvalidStateError", "The database connection is closed.");
      if (this._upgrading && this._upgrading._state === "active") {
        throw fail("InvalidStateError", "The database is upgrading.");
      }
      if (mode !== "readonly" && mode !== "readwrite") throw new TypeError(`'${mode}' is not a transaction mode.`);
      const wanted = [...new Set(typeof names === "string" ? [names] : Array.from(names, String))];
      if (!wanted.length) throw fail("InvalidAccessError", "A transaction needs an object store.");
      for (const name of wanted) {
        if (!this._data.stores.has(name)) throw fail("NotFoundError", `No object store named '${name}'.`);
      }
      return new RastIDBTransaction(this, wanted.sort(), mode);
    }
    close() {
      this._closed = true;
      this._data.connections.delete(this);
    }
  }
  handlers(RastIDBDatabase.prototype, ["abort", "close", "error", "versionchange"]);

  /** Run `work` later, after the page's current task. */
  const later = (work) => setTimeout(work, 0);

  class RastIDBFactory {
    open(name, version) {
      name = String(name);
      if (version !== undefined) {
        version = Number(version);
        if (!Number.isInteger(version) || version < 1 || version > Number.MAX_SAFE_INTEGER) {
          throw new TypeError("The version must be a positive whole number.");
        }
      }
      const request = new RastIDBOpenDBRequest(null, null);
      later(async () => {
        let data;
        try {
          data = await database(name);
        } catch (error) {
          request._finish(false, error);
          return;
        }
        const turn = data.queue.then(() => this._open(request, data, version));
        data.queue = turn.catch(() => {});
      });
      return request;
    }
    async _open(request, data, version) {
      const wanted = version === undefined ? data.version || 1 : version;
      if (wanted < data.version) {
        request._finish(false, fail("VersionError", `The database is at version ${data.version}, past ${wanted}.`));
        return;
      }
      const connection = new RastIDBDatabase(data);
      if (wanted > data.version) {
        for (const other of data.connections) {
          if (other !== connection) fire(other, "versionchange", { oldVersion: data.version, newVersion: wanted });
        }
        const old = data.version;
        const tx = new RastIDBTransaction(connection, [], "versionchange", true);
        tx._undo.push(() => {
          data.version = old;
        });
        data.version = wanted;
        connection._upgrading = tx;
        request.transaction = tx;
        request.readyState = "done";
        request._result = connection;
        fire(request, "upgradeneeded", { oldVersion: old, newVersion: wanted });
        await tx._run();
        connection._upgrading = null;
        request.transaction = null;
        if (tx.error) {
          connection.close();
          request._finish(false, fail("AbortError", "The database's upgrade was aborted."));
          return;
        }
      }
      if (connection._closed) {
        request._finish(false, fail("AbortError", "The connection closed before it opened."));
        return;
      }
      request._finish(true, connection);
    }
    deleteDatabase(name) {
      name = String(name);
      const request = new RastIDBOpenDBRequest(null, null);
      later(async () => {
        let data;
        try {
          data = await database(name);
        } catch (error) {
          request._finish(false, error);
          return;
        }
        const turn = data.queue.then(async () => {
          const old = data.version;
          for (const connection of data.connections) fire(connection, "versionchange", { oldVersion: old, newVersion: null });
          if (old > 0) await ask("idb.delete", { db: name });
          loaded.delete(name);
          request.readyState = "done";
          request._result = undefined;
          fire(request, "success", { oldVersion: old, newVersion: null });
        });
        data.queue = turn.catch((error) => request._finish(false, error));
      });
      return request;
    }
    databases() {
      return ask("idb.list", {});
    }
    cmp(a, b) {
      return cmp(mustKey(a), mustKey(b));
    }
  }

  const factory = new RastIDBFactory();
  Object.defineProperty(window, "indexedDB", { configurable: true, enumerable: true, get: () => factory });
  define("IDBFactory", RastIDBFactory);
  define("IDBDatabase", RastIDBDatabase);
  define("IDBTransaction", RastIDBTransaction);
  define("IDBObjectStore", RastIDBObjectStore);
  define("IDBRequest", RastIDBRequest);
  define("IDBOpenDBRequest", RastIDBOpenDBRequest);
})();
