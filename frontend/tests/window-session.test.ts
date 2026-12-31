// Desktop session saving: what is sent, when, and what is never sent; and
// pages that work at the same time, over HTTP and connected with each other.
import { mock, test } from "node:test";
import assert from "node:assert/strict";
import { ApiError, type ApiClient } from "../src/core/api";
import { merged, type SessionChanges } from "../src/shell/together/changes";
import {
  NO_SESSION,
  agreedWithout,
  createSessionSaver,
  newWindowKey,
  placementOf,
  savedRect,
  storableParams,
  type SavedSession,
  type SavedWindow,
  type SessionSaver,
} from "../src/shell/window-session";

type Listener = () => void;

/** Just enough of `window` and `document` for the saver. */
function fakePage() {
  const listeners = new Map<string, Set<Listener>>();
  const on = (type: string, fn: Listener) => {
    if (!listeners.has(type)) listeners.set(type, new Set());
    listeners.get(type)?.add(fn);
  };
  const off = (type: string, fn: Listener) => listeners.get(type)?.delete(fn);
  const page = { visibilityState: "visible" };
  Object.assign(globalThis, {
    window: { setTimeout, clearTimeout, addEventListener: on, removeEventListener: off },
    document: Object.assign(page, { addEventListener: on, removeEventListener: off }),
  });
  return {
    fire(type: string) {
      for (const fn of listeners.get(type) ?? []) fn();
    },
    count: () => Array.from(listeners.values()).reduce((n, set) => n + set.size, 0),
    hide() {
      page.visibilityState = "hidden";
      this.fire("visibilitychange");
    },
  };
}

function session(apps: string[]): SavedSession {
  return {
    version: 1,
    windows: apps.map((appId, i) => ({
      key: `w-${i}`,
      appId,
      rect: { x: 10 * i, y: 10, w: 800, h: 500 },
      state: "normal",
      minimized: false,
    })),
    focused: apps.length ? `w-${apps.length - 1}` : null,
    stage: { w: 1920, h: 1022 },
  };
}

interface Sent {
  changes: SessionChanges;
  base: number | null;
  keepalive: boolean;
  origin: string | undefined;
}

function fakeApi() {
  const sent: Sent[] = [];
  let fail: Error | null = null;
  let hold: Promise<void> | null = null;
  /** What the server has. */
  const server = { version: 100, session: NO_SESSION };
  const api = {
    async request(
      method: string,
      path: string,
      body: { base: number | null; changes: SessionChanges },
      options: { keepalive?: boolean; headers?: Record<string, string> },
    ) {
      assert.equal(method, "POST");
      assert.equal(path, "/api/desktop/session/changes");
      const { base, changes } = JSON.parse(JSON.stringify(body)) as typeof body;
      sent.push({ base, changes, keepalive: Boolean(options.keepalive), origin: options.headers?.["X-RAST-Desktop"] });
      if (hold) await hold;
      if (fail) throw fail;
      const before = server.version;
      server.session = merged(server.session, changes);
      server.version += 1;
      return { updatedAt: server.version, ...(base === before ? {} : { session: server.session }) };
    },
  } as unknown as ApiClient;
  return {
    api,
    sent,
    server,
    failNext(value: Error | null) {
      fail = value;
    },
    holdRequests(promise: Promise<void> | null) {
      hold = promise;
    },
  };
}

const apps = (session: SavedSession): string[] => session.windows.map((window) => window.appId);

test("saves each change once and never repeats an unchanged session", async () => {
  fakePage();
  const { api, sent } = fakeApi();
  let current = session(["files"]);
  const saver = createSessionSaver(api, () => current);
  await saver.flush();
  await saver.flush();
  assert.equal(sent.length, 1);
  current = session(["files", "monitor"]);
  await saver.flush();
  assert.equal(sent.length, 2);
  // Only what is new goes over the line.
  assert.deepEqual(sent[1]?.changes, {
    windows: [{ key: "w-1", appId: "monitor", place: { rect: { x: 10, y: 10, w: 800, h: 500 }, state: "normal", minimized: false } }],
    focused: "w-1",
  });
  saver.stop();
});

test("a window opened before the saved ones arrived is saved, and theirs are not sent again", async () => {
  fakePage();
  const fake = fakeApi();
  // "w-0" and "w-1" are the account's; somebody opened "w-2" while they were on their way.
  const current = session(["files", "monitor", "notepad"]);
  const saver = createSessionSaver(fake.api, () => current);
  const theirs = session(["files", "monitor"]);
  saver.started({ session: theirs, version: 7, agreed: agreedWithout(current, ["w-2"], theirs.focused) });
  await saver.flush();
  assert.equal(fake.sent.length, 1);
  const [sent] = fake.sent;
  assert.deepEqual(sent?.changes?.windows?.map(({ key, appId }) => [key, appId]), [["w-2", "notepad"]]);
  assert.equal(sent?.changes?.focused, "w-2");
  assert.equal(agreedWithout(current, [], null), current);
  saver.stop();
});

test("a failed save is tried again with the next change", async () => {
  fakePage();
  const fake = fakeApi();
  const current = session(["files"]);
  const saver = createSessionSaver(fake.api, () => current);
  fake.failNext(new Error("offline"));
  await saver.flush();
  fake.failNext(null);
  await saver.flush();
  assert.equal(fake.sent.length, 2);
  assert.deepEqual(fake.sent[1]?.changes, fake.sent[0]?.changes);
  await saver.flush();
  assert.equal(fake.sent.length, 2);
  saver.stop();
});

test("what the server refuses is not sent again and again", async () => {
  fakePage();
  const fake = fakeApi();
  const saver = createSessionSaver(fake.api, () => session(["files"]));
  fake.failNext(new ApiError(400, "bad_request", "no"));
  await saver.flush();
  await saver.flush();
  assert.equal(fake.sent.length, 1);
  saver.stop();
});

test("a RAST that went back to an older version gets the whole session", async () => {
  fakePage();
  const requests: Array<[string, string, unknown]> = [];
  const api = {
    async request(method: string, path: string, body: unknown) {
      requests.push([method, path, body]);
      if (method === "POST") throw new ApiError(404, "not_found", "endpoint not found");
      return { updatedAt: 7 };
    },
  } as unknown as ApiClient;
  let current = session(["files"]);
  const saver = createSessionSaver(api, () => current);
  saver.started({ session: session(["files"]), version: 5 });
  current = session(["files", "logs"]);
  await saver.flush();
  assert.deepEqual(
    requests.map(([method, path]) => `${method} ${path}`),
    ["POST /api/desktop/session/changes", "PUT /api/desktop/session"],
  );
  assert.deepEqual(apps(requests[1]?.[2] as SavedSession), ["files", "logs"]);
  assert.equal(saver.version, 7);
  saver.stop();
});

test("hiding or closing the page sends the latest session at once, kept alive", async () => {
  const page = fakePage();
  const fake = fakeApi();
  let current = session(["files"]);
  const saver = createSessionSaver(fake.api, () => current);
  // An ordinary save is still on its way when the page goes away.
  let release: () => void = () => undefined;
  fake.holdRequests(new Promise<void>((resolve) => (release = resolve)));
  const first = saver.flush();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(fake.sent.length, 1);
  current = session(["files", "logs"]);
  page.fire("pagehide");
  assert.equal(fake.sent.length, 2);
  assert.equal(fake.sent[1]?.keepalive, true);
  // All of it: the answer to the first may never come.
  assert.deepEqual(
    fake.sent[1]?.changes.windows?.map((w) => w.appId),
    ["files", "logs"],
  );
  release();
  fake.holdRequests(null);
  await first;
  // Hidden with nothing new: nothing more is sent.
  page.hide();
  await Promise.resolve();
  assert.equal(fake.sent.length, 2);
  saver.stop();
});

test("a stopped saver sends nothing (the desktop closing its windows is not a change)", async () => {
  const page = fakePage();
  const fake = fakeApi();
  let current = session(["files"]);
  const saver = createSessionSaver(fake.api, () => current);
  saver.stop();
  current = session([]);
  saver.schedule();
  await saver.flush();
  page.fire("pagehide");
  assert.equal(fake.sent.length, 0);
  assert.equal(page.count(), 0);
});

test("scheduled saves are folded into one", async () => {
  fakePage();
  const fake = fakeApi();
  let current = session(["files"]);
  const saver = createSessionSaver(fake.api, () => current);
  saver.schedule();
  current = session(["files", "monitor"]);
  saver.schedule();
  await new Promise((resolve) => setTimeout(resolve, 900));
  assert.equal(fake.sent.length, 1);
  assert.equal(fake.sent[0]?.changes.windows?.length, 2);
  saver.stop();
});

test("app state is stored only when it is plain, small JSON", () => {
  assert.deepEqual(storableParams({ path: "/Documents" }), { path: "/Documents" });
  assert.equal(storableParams(undefined), undefined);
  assert.equal(storableParams(null), undefined);
  assert.equal(storableParams({ big: "x".repeat(5000) }), undefined);
  assert.equal(storableParams({ big: "é".repeat(2500) }), undefined, "the server counts bytes");
  const cyclic: Record<string, unknown> = {};
  cyclic.self = cyclic;
  assert.equal(storableParams(cyclic), undefined);
  // Functions and other non-JSON values are dropped, not kept.
  assert.deepEqual(storableParams({ tab: "users", fn: () => 1 }), { tab: "users" });
});

test("window keys and placements", () => {
  const a = newWindowKey();
  assert.match(a, /^w-[A-Za-z0-9]{1,16}$/);
  assert.notEqual(a, newWindowKey());
  const saved = session(["files"]).windows[0];
  assert.ok(saved);
  assert.deepEqual(placementOf({ ...saved, state: "maximized", minimized: true }), {
    rect: saved.rect,
    state: "maximized",
    minimized: true,
  });
});

/** A desktop: what it shows, and the sessions it was asked to show. */
function fakeDesktop(apps: string[]) {
  const desktop = { current: session(apps), shown: [] as string[][], busy: false };
  return Object.assign(desktop, {
    capture: () => desktop.current,
    options: {
      apply: (changes: SessionChanges) => {
        desktop.current = merged(desktop.current, changes);
        desktop.shown.push(desktop.current.windows.map((w) => w.appId));
      },
      busy: () => desktop.busy,
    },
  });
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

test("another page's save is shown at once and not saved back", async () => {
  fakePage();
  const fake = fakeApi();
  const desk = fakeDesktop(["files"]);
  const saver = createSessionSaver(fake.api, desk.capture, desk.options);
  saver.started({ session: session(["files"]), version: 100 });
  saver.receive({ session: session(["files", "logs"]), updatedAt: 105, origin: "p-other" });
  assert.deepEqual(desk.shown, [["files", "logs"]]);
  assert.equal(saver.version, 105);
  // Showing it changed the windows; that is not this page's change.
  saver.schedule();
  await saver.flush();
  assert.equal(fake.sent.length, 0);
  // The same or an older session again: nothing.
  saver.receive({ session: session(["monitor"]), updatedAt: 105, origin: "p-other" });
  saver.receive({ session: session(["monitor"]), updatedAt: 103, origin: "p-other" });
  assert.equal(desk.shown.length, 1);
  saver.stop();
});

test("a page's own save coming back is not shown again", async () => {
  fakePage();
  const fake = fakeApi();
  const desk = fakeDesktop(["files"]);
  const saver = createSessionSaver(fake.api, desk.capture, desk.options);
  saver.started({ session: null, version: null });
  // The event comes before the answer: an own save never moves windows.
  saver.receive({ session: session(["logs"]), updatedAt: 150, origin: saver.pageId });
  await saver.flush();
  assert.equal(fake.sent.length, 1);
  assert.equal(fake.sent[0]?.origin, saver.pageId);
  assert.match(saver.pageId, /^p-[A-Za-z0-9]+$/);
  assert.equal(saver.version, 101);
  saver.receive({ session: session(["files"]), updatedAt: 101, origin: saver.pageId });
  assert.equal(desk.shown.length, 0);
  saver.stop();
});

test("what another page did in the same moment comes with the answer, and nothing is lost", async () => {
  fakePage();
  const fake = fakeApi();
  fake.server.session = session(["files"]);
  const desk = fakeDesktop(["files"]);
  const saver = createSessionSaver(fake.api, desk.capture, desk.options);
  saver.started({ session: session(["files"]), version: 100 });
  // Another page opened a window; its event waits while this page has a
  // change of its own to save.
  fake.server.session = merged(fake.server.session, {
    windows: [{ key: "w-other", appId: "logs", place: { rect: null, state: "normal", minimized: false } }],
  });
  fake.server.version = 101;
  desk.current = merged(desk.current, { windows: [{ key: "w-0", place: { rect: null, state: "maximized", minimized: false } }] });
  saver.schedule();
  saver.receive({ session: fake.server.session, updatedAt: 101, origin: "p-other" });
  assert.equal(desk.shown.length, 0, "not while this page has a change to save");
  await saver.flush();
  assert.equal(fake.sent.length, 1);
  assert.deepEqual(desk.shown, [["files", "logs"]]);
  assert.equal(desk.current.windows[0]?.state, "maximized", "this page's change stays");
  assert.equal(saver.version, 102);
  await saver.flush();
  assert.equal(fake.sent.length, 1, "nothing to save back");
  saver.stop();
});

test("a session saved after this page's save is shown once that save is answered", async () => {
  fakePage();
  const fake = fakeApi();
  const desk = fakeDesktop(["files"]);
  const saver = createSessionSaver(fake.api, desk.capture, desk.options);
  saver.started({ session: session(["files"]), version: 100 });
  fake.server.session = session(["files"]);
  let release: () => void = () => undefined;
  fake.holdRequests(new Promise<void>((resolve) => (release = resolve)));
  desk.current = session(["files", "monitor"]);
  const saving = saver.flush();
  await tick();
  // Saved on the server after this page's save (101): newer.
  saver.receive({ session: session(["files"]), updatedAt: 102, origin: "p-other" });
  assert.equal(desk.shown.length, 0);
  release();
  fake.holdRequests(null);
  await saving;
  assert.deepEqual(desk.shown, [["files"]]);
  saver.stop();
});

test("sessions from other pages wait while a window is dragged, and until the desktop started", async () => {
  fakePage();
  const fake = fakeApi();
  const desk = fakeDesktop(["files"]);
  const saver = createSessionSaver(fake.api, desk.capture, desk.options);
  // Before the desktop opened its saved windows: kept for later.
  saver.receive({ session: session(["files", "logs"]), updatedAt: 99, origin: "p-other" });
  saver.receive({ session: session(["files", "monitor"]), updatedAt: 104, origin: "p-other" });
  assert.equal(desk.shown.length, 0);
  desk.busy = true;
  saver.started({ session: session(["files"]), version: 100 });
  assert.equal(desk.shown.length, 0, "not during a drag");
  desk.busy = false;
  await new Promise((resolve) => setTimeout(resolve, 1_100));
  assert.deepEqual(desk.shown, [["files", "monitor"]], "only the newest, after the drag");
  assert.equal(fake.sent.length, 0);
  saver.stop();
});

test("windows this page may not open are left alone", async () => {
  fakePage();
  const fake = fakeApi();
  const loaded = session(["files", "deploy"]);
  // The page shows one of the two.
  let current: SavedSession = { ...loaded, windows: loaded.windows.slice(0, 1), focused: "w-0" };
  const saver = createSessionSaver(fake.api, () => current);
  saver.started({ session: loaded, version: 100 });
  await saver.flush();
  assert.equal(fake.sent.length, 0);
  current = { ...current, windows: [], focused: null };
  await saver.flush();
  assert.deepEqual(fake.sent[0]?.changes, { closed: ["w-0"], focused: null });
  saver.stop();
});

test("windows from before a new sign-in: what was changed since is saved", async () => {
  fakePage();
  const fake = fakeApi();
  const loaded = session(["files", "logs"]);
  const current = { ...session(["files", "logs", "monitor"]), focused: "w-1" };
  const saver = createSessionSaver(fake.api, () => current);
  saver.started({ session: loaded, version: 100, agreed: loaded });
  await saver.flush();
  assert.deepEqual(
    fake.sent[0]?.changes.windows?.map((window) => window.appId),
    ["monitor"],
  );
  assert.equal(fake.sent[0]?.changes.closed, undefined);
  saver.stop();
});

test("words somebody types here go out again when another page's came in between", async () => {
  fakePage();
  const fake = fakeApi();
  const typed = (value: string): SavedSession => {
    const one = session(["files"]);
    return { ...one, windows: one.windows.map((window) => ({ ...window, view: { fields: [{ field: "f", value }] } })) };
  };
  const current = typed("mine");
  const saver = createSessionSaver(fake.api, () => current, {
    // The field keeps what is being typed in it.
    apply: (changes) => ({ windows: [{ key: "w-0", fields: changes.windows?.[0]?.fields ?? [] }] }),
  });
  saver.started({ session: typed("mine"), version: 100 });
  fake.server.session = typed("theirs");
  saver.receive({ session: typed("theirs"), updatedAt: 101, origin: "p-other" });
  await saver.flush();
  assert.deepEqual(fake.sent[0]?.changes, { windows: [{ key: "w-0", fields: [{ field: "f", value: "mine" }] }] });
  saver.stop();
});

test("a stopped saver shows nothing more", () => {
  fakePage();
  const fake = fakeApi();
  const desk = fakeDesktop(["files"]);
  const saver = createSessionSaver(fake.api, desk.capture, desk.options);
  saver.started({ session: session(["files"]), version: 100 });
  saver.stop();
  saver.receive({ session: session(["logs"]), updatedAt: 110, origin: "p-other" });
  assert.equal(desk.shown.length, 0);
});

// ----------------------------------------------- connected with each other

function dice(seed: number): (sides: number) => number {
  let state = (seed + 1) * 0x9e3779b1;
  return (sides) => {
    state = Math.imul(state ^ (state >>> 16), 0x45d9f3b);
    state = (state ^ (state >>> 15)) + 0x9e3779b9;
    return ((state >>> 0) % 1_000_003) % sides;
  };
}

/** The server's side of the connection (`src/together/mod.rs`), with slow lines. */
class FakeRoom {
  session = NO_SESSION;
  version: number | null = null;
  readonly pages: LivePage[] = [];

  put(changes: SessionChanges): { before: number | null; version: number } {
    const before = this.version;
    this.session = merged(this.session, JSON.parse(JSON.stringify(changes)) as SessionChanges);
    this.version = (before ?? 1000) + 1;
    return { before, version: this.version };
  }
}

class LivePage {
  desktop = NO_SESSION;
  readonly saver: SessionSaver;
  /** What the server told this page, not heard yet; what it said, not arrived. */
  inbox: Array<() => void> = [];
  outbox: Array<() => void> = [];
  connected = false;
  readonly told: SessionChanges[] = [];

  constructor(
    readonly room: FakeRoom,
    readonly name: string,
  ) {
    room.pages.push(this);
    const api = {
      request: async (_method: string, _path: string, body: { base: number | null; changes: SessionChanges }) => {
        const { before, version } = room.put(body.changes);
        for (const page of room.pages) {
          if (page.connected) page.inbox.push(() => page.saver.heard(before, version, body.changes, this.name));
        }
        return { updatedAt: version, ...(before === body.base ? {} : { session: room.session }) };
      },
    } as unknown as ApiClient;
    this.saver = createSessionSaver(api, () => this.desktop, { apply: (changes) => void (this.desktop = merged(this.desktop, changes)) });
    this.saver.started({ session: null, version: null });
  }

  connect(): void {
    this.connected = true;
    this.saver.connect({
      set: (id, changes) => {
        this.told.push(changes);
        this.outbox.push(() => {
          const { before, version } = this.room.put(changes);
          for (const page of this.room.pages) {
            if (page === this) this.inbox.push(() => this.saver.took(id, before, version));
            else if (page.connected) page.inbox.push(() => page.saver.heard(before, version, changes));
          }
        });
      },
      all: () => {
        this.outbox.push(() => {
          const { version, session } = this.room;
          this.inbox.push(() => this.saver.whole(version, session));
        });
      },
    });
    const { version, session } = this.room;
    this.inbox.push(() => this.saver.hello(version, session));
  }

  cut(): void {
    this.connected = false;
    this.inbox = [];
    this.outbox = [];
    this.saver.connect(null);
  }

  change(roll: (sides: number) => number): void {
    const windows: SavedWindow[] = this.desktop.windows.map((window) => ({ ...window }));
    const window = windows[roll(Math.max(1, windows.length))];
    const what = roll(7);
    if (!window || (what === 0 && windows.length < 9)) {
      windows.push({ key: `${this.name}-${roll(100_000)}`, appId: "files", rect: null, state: "normal", minimized: false });
    } else if (what === 1) windows.splice(windows.indexOf(window), 1);
    else if (what === 2) window.rect = { x: roll(900), y: roll(500), w: 300, h: 200 };
    else if (what === 3) window.minimized = !window.minimized;
    else if (what === 4) window.params = { path: `/${this.name}/${roll(99)}` };
    else if (what === 5) window.view = { scroll: [{ path: "list", x: 0, y: 1 + roll(900), ratio: 0.5, width: 800 }] };
    else windows.push(...windows.splice(windows.indexOf(window), 1));
    this.desktop = { ...this.desktop, windows, focused: windows[windows.length - 1]?.key ?? null };
    this.saver.schedule();
  }
}

const settled = (session: SavedSession): unknown => ({ windows: session.windows, focused: undefined });

test("connected pages end with one desktop, whatever they do at once", () => {
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000 });
  try {
    fakePage();
    for (let seed = 0; seed < 150; seed += 1) {
      const roll = dice(seed);
      const room = new FakeRoom();
      const pages = ["a", "b", "c"].map((name) => new LivePage(room, name));
      for (const page of pages) page.connect();
      for (let step = 0; step < 400; step += 1) {
        const page = pages[roll(3)] as LivePage;
        const what = roll(12);
        if (what < 3 && step < 300) page.change(roll);
        else if (what < 6) page.outbox.shift()?.();
        else if (what < 10) page.inbox.shift()?.();
        else if (what === 10) mock.timers.tick(roll(40));
        else if (step < 300 && roll(6) === 0) {
          if (page.connected) page.cut();
          else page.connect();
        }
      }
      for (const page of pages) if (!page.connected) page.connect();
      for (let round = 0; round < 300; round += 1) {
        for (const page of pages) {
          page.outbox.shift()?.();
          page.inbox.shift()?.();
        }
        mock.timers.tick(10);
      }
      for (const page of pages) {
        assert.equal(page.inbox.length + page.outbox.length, 0);
        assert.deepEqual(settled(page.desktop), settled(room.session), `seed ${seed}, page ${page.name}`);
        const told = page.told.length;
        page.saver.schedule();
        mock.timers.tick(1000);
        assert.deepEqual(page.told.slice(told), [], `seed ${seed}, page ${page.name}: nothing to say once all agree`);
        page.saver.stop();
      }
    }
  } finally {
    mock.timers.reset();
  }
});

test("connected, changes go out at once and typed words after a pause", () => {
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1_000_000 });
  try {
    fakePage();
    const room = new FakeRoom();
    const page = new LivePage(room, "a");
    const heard: SessionChanges[] = [];
    page.connect();
    const put = room.put.bind(room);
    room.put = (changes) => {
      heard.push(changes);
      return put(changes);
    };
    const settle = (): void => {
      while (page.outbox.length || page.inbox.length) {
        page.outbox.shift()?.();
        page.inbox.shift()?.();
      }
    };
    settle();
    page.desktop = session(["files"]);
    page.saver.schedule();
    mock.timers.tick(1);
    settle();
    assert.equal(heard.length, 1);
    // Somebody types and moves the window: the move goes, the words wait.
    const type = (value: string, x: number): void => {
      const one = session(["files"]);
      page.desktop = {
        ...one,
        windows: one.windows.map((window) => ({ ...window, rect: { x, y: 0, w: 10, h: 10 }, view: { fields: [{ field: "f", value }] } })),
      };
    };
    type("h", 0);
    page.saver.schedule("text");
    page.saver.schedule();
    mock.timers.tick(60);
    settle();
    assert.deepEqual(heard[1], { windows: [{ key: "w-0", place: { rect: { x: 0, y: 0, w: 10, h: 10 }, state: "normal", minimized: false } }] });
    type("hello", 0);
    page.saver.schedule("text");
    mock.timers.tick(690);
    assert.equal(heard.length, 2);
    mock.timers.tick(20);
    settle();
    assert.deepEqual(heard[2], { windows: [{ key: "w-0", fields: [{ field: "f", value: "hello" }] }] });
    // Words another page typed into the same field are not this page's.
    type("hello you", 0);
    page.saver.adopt("w-0", "f", "hello you");
    page.saver.schedule();
    mock.timers.tick(800);
    settle();
    assert.equal(heard.length, 3);
    page.saver.stop();
  } finally {
    mock.timers.reset();
  }
});

test("a window over the edge is saved so that every version reads its place", () => {
  for (const x of [532, 0, -20]) {
    const at = (hangs: boolean): SavedWindow => ({ key: "w", appId: "files", rect: savedRect({ x: x + 0.2, y: 496, w: 900, h: 600 }, hangs), state: "normal", minimized: false });
    assert.deepEqual(placementOf(at(false)), { rect: { x, y: 496, w: 900, h: 600 }, state: "normal", minimized: false });
    assert.deepEqual(placementOf(at(true)), { rect: { x, y: 496, w: 900, h: 600 }, state: "normal", minimized: false, hangs: true });
    assert.ok(Math.abs((at(true).rect?.x ?? 0) - x) <= 0.5);
  }
  assert.equal(placementOf({ key: "w", appId: "files", rect: null, state: "normal", minimized: false }).hangs, undefined);
});
