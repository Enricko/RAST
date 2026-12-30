// The account's own small choices (core/prefs.ts): the first browsers bring
// what they have, later the server's count, and every page hears a change.
import assert from "node:assert/strict";
import { test } from "node:test";
import { AccountPrefs, joined } from "../src/core/prefs";
import { isChange } from "../src/core/requests";

function copy(kept: Record<string, string> = {}): Storage {
  const items = new Map(Object.entries(kept));
  return {
    getItem: (name: string) => items.get(name) ?? null,
    setItem: (name: string, value: string) => void items.set(name, value),
    removeItem: (name: string) => void items.delete(name),
    key: (index: number) => [...items.keys()][index] ?? null,
    get length() {
      return items.size;
    },
    clear: () => items.clear(),
  } as Storage;
}

function server(items: Record<string, string>) {
  const sent: Array<{ set: Record<string, string>; remove: string[] }> = [];
  const api = {
    get: () => Promise.resolve({ items: { ...items } }),
    request: (_method: string, _path: string, body: { set: Record<string, string>; remove: string[] }) => {
      sent.push(body);
      Object.assign(items, body.set);
      for (const name of body.remove) delete items[name];
      return Promise.resolve({});
    },
  };
  return { api: api as never, sent, items };
}

test("the server's choice counts, and a browser brings what the server lacks", async () => {
  const kept = copy({ "rast.files.view": "large", "rast.notepad.prefs": "{}" });
  const { api, sent } = server({ "rast.files.view": "details" });
  const prefs = new AccountPrefs(() => kept);
  await prefs.start(api, 7);
  assert.equal(prefs.getItem("rast.files.view"), "details");
  assert.equal(kept.getItem("rast.files.view"), "details");
  await prefs.send();
  assert.deepEqual(sent, [{ set: { "rast.notepad.prefs": "{}" }, remove: [] }]);
});

test("somebody else's choices in this browser are not the account's", async () => {
  const kept = copy({ "rast.files.view": "large", "rast.prefs.account": "3", "rast.theme": "dark" });
  const { api, sent } = server({});
  const prefs = new AccountPrefs(() => kept);
  await prefs.start(api, 7);
  await prefs.send();
  assert.equal(prefs.getItem("rast.files.view"), null);
  assert.equal(kept.getItem("rast.theme"), "dark");
  assert.deepEqual(sent, []);
});

test("another page's change is heard once, one's own newer choice stays", async () => {
  const { api } = server({ "rast.files.view": "details" });
  const prefs = new AccountPrefs(() => copy());
  await prefs.start(api, 7);
  const heard: Array<string | null> = [];
  const stop = prefs.on("rast.files.view", () => heard.push(prefs.getItem("rast.files.view")));
  prefs.heard({ set: { "rast.files.view": "tiles" }, remove: [], origin: "other" });
  prefs.heard({ set: { "rast.files.view": "tiles" }, remove: [], origin: "other" });
  prefs.setItem("rast.files.view", "large");
  prefs.heard({ set: { "rast.files.view": "list" }, remove: [], origin: "other" });
  assert.equal(prefs.getItem("rast.files.view"), "large");
  stop();
  await prefs.send();
  prefs.heard({ set: {}, remove: ["rast.files.view"], origin: "other" });
  assert.equal(prefs.getItem("rast.files.view"), null);
  assert.deepEqual(heard, ["tiles"]);
});

test("without the server's answer the browser's own copy goes on", async () => {
  const kept = copy({ "rast.files.view": "large" });
  const prefs = new AccountPrefs(() => kept);
  await prefs.start({ get: () => Promise.reject(new Error("404")) } as never, 7);
  prefs.setItem("rast.files.view", "tiles");
  assert.equal(prefs.getItem("rast.files.view"), "tiles");
  assert.equal(kept.getItem("rast.files.view"), "tiles");
});

test("pins of two browsers are joined", () => {
  assert.equal(joined('["/a","/b"]', '["/b","/c"]'), '["/a","/b","/c"]');
  assert.equal(joined("x", "[]"), null);
});

test("what counts as a change", () => {
  assert.equal(isChange(undefined, "/api/files"), false);
  assert.equal(isChange("POST", "/api/files/mkdir"), true);
  assert.equal(isChange("PUT", "/api/desktop/session"), false);
  assert.equal(isChange("POST", "https://x.example/api/prefs"), false);
});

test("what belongs to another account of this browser stays its own", async () => {
  const kept = copy({ "rast.files.quickAccess.7": '["/mine"]', "rast.files.quickAccess.70": '["/theirs"]', "rast.desktop.files.3": "{}", "rast.prefs.account": "3" });
  const { api, sent } = server({});
  const prefs = new AccountPrefs(() => kept);
  await prefs.start(api, 7);
  await prefs.send();
  assert.deepEqual(sent.map((body) => Object.keys(body.set)), [["rast.files.quickAccess.7"]]);
  assert.equal(kept.getItem("rast.files.quickAccess.70"), '["/theirs"]');
  assert.equal(kept.getItem("rast.desktop.files.3"), "{}");
});

test("a choice removed on another device stays removed", async () => {
  const kept = copy({ "rast.desktop.keybindings.v1": "{}", "rast.prefs.account": "7" });
  const { api, sent } = server({});
  const prefs = new AccountPrefs(() => kept);
  await prefs.start(api, 7);
  await prefs.send();
  assert.equal(prefs.getItem("rast.desktop.keybindings.v1"), null);
  assert.equal(kept.getItem("rast.desktop.keybindings.v1"), null);
  assert.deepEqual(sent, []);
});

test("what is chosen without a connection is sent later, also by the next start", async () => {
  const kept = copy({ "rast.prefs.account": "7" });
  const { api, items } = server({ "rast.files.view": "details" });
  let down = true;
  const shaky = { get: (api as unknown as { get(): unknown }).get, request: (...given: unknown[]) => (down ? Promise.reject(Object.assign(new Error("away"), { status: 503 })) : (api as unknown as { request(...all: unknown[]): unknown }).request(...given)) } as never;
  const first = new AccountPrefs(() => kept);
  await first.start(shaky, 7);
  first.setItem("rast.files.view", "large");
  await first.send();
  assert.equal(items["rast.files.view"], "details");
  first.stop();
  await new Promise((done) => setTimeout(done, 0));
  down = false;
  const next = new AccountPrefs(() => kept);
  await next.start(shaky, 7);
  await next.send();
  assert.equal(next.getItem("rast.files.view"), "large");
  assert.equal(items["rast.files.view"], "large");
  assert.equal(kept.getItem("rast.prefs.unsent"), null);
});

test("one that the server refuses takes no other with it", async () => {
  const items: Record<string, string> = {};
  const api = {
    get: () => Promise.resolve({ items: { ...items } }),
    request: (_method: string, _path: string, body: { set: Record<string, string> }) => {
      if (Object.values(body.set).some((value) => value.length > 10)) return Promise.reject(Object.assign(new Error("too large"), { status: 400 }));
      Object.assign(items, body.set);
      return Promise.resolve({});
    },
  } as never;
  const prefs = new AccountPrefs(() => copy());
  await prefs.start(api, 7);
  prefs.setItem("rast.desktop.files.7", "x".repeat(20));
  prefs.setItem("rast.notifications.dnd.v1", "1");
  await prefs.send();
  assert.deepEqual(items, { "rast.notifications.dnd.v1": "1" });
  assert.equal(prefs.getItem("rast.desktop.files.7"), "x".repeat(20));
});
