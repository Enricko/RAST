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
