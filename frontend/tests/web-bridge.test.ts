// A web page window's bridge to an app in its frame (the Craft web host
// contract): documents in, saves out, requests answered, and an app without
// the contract recognised as such once its page ran.
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  appFileUrl,
  appFolder,
  cleanFileName,
  OFFER_GRACE_MS,
  WebBridge,
  type WebAppFile,
  type WebFont,
  type WebPick,
  type WebPickedFile,
  type WebSave,
} from "../src/core/web-bridge";
import { acceptLabel, accepts, typedNames } from "../src/apps/files/picker";

function harness() {
  const posted: Array<{ message: Record<string, unknown>; origin: string; transfer: unknown[] }> = [];
  const saves: WebSave[] = [];
  const dirty: boolean[] = [];
  const failed: string[] = [];
  let readies = 0;
  let clock = 1000;
  const bridge = new WebBridge(
    { postMessage: (message, origin, transfer) => posted.push({ message: message as Record<string, unknown>, origin, transfer: transfer ?? [] }) },
    {
      ready: () => (readies += 1),
      save: (save) => saves.push(save),
      dirty: (value) => dirty.push(value),
      failed: (error) => failed.push(error),
    },
    () => clock,
  );
  return {
    bridge,
    posted,
    saves,
    dirty,
    failed,
    readies: () => readies,
    advance: (ms: number) => (clock += ms),
  };
}

test("an app that says ready takes documents, and opening hands it the bytes", async () => {
  const h = harness();
  h.bridge.receive({ rastWeb: 1, kind: "ready", version: "1", appVersion: "0.19.1" });
  h.bridge.receive({ rastWeb: 1, kind: "ready" });
  assert.equal(h.readies(), 1);
  assert.equal(await h.bridge.takesDocuments(10), true);
  const bytes = new ArrayBuffer(4);
  h.bridge.open("Poem.docx", bytes);
  assert.deepEqual(h.posted.at(-1)?.message, { rastWeb: 1, kind: "open", name: "Poem.docx", bytes });
  assert.equal(h.posted.at(-1)?.origin, "*");
  assert.deepEqual(h.posted.at(-1)?.transfer, [bytes]);
});

test("a link in the page is the window's to open, when it leads to a website", () => {
  const followed: unknown[] = [];
  const bridge = new WebBridge({ postMessage() {} }, { link: (url, own) => followed.push([url, own]) });
  bridge.receive({ rastWeb: 1, kind: "link", url: "https://example.org/a", own: false });
  bridge.receive({ rastWeb: 1, kind: "link", url: "http://example.org/b", own: true });
  for (const url of ["javascript:alert(1)", "/api/files", "file:///etc/hosts", 7, undefined]) bridge.receive({ rastWeb: 1, kind: "link", url });
  assert.deepEqual(followed, [["https://example.org/a", false], ["http://example.org/b", true]]);
});

test("an app without the contract is known once its page ran a while", async () => {
  const h = harness();
  h.bridge.receive({ rastWeb: 1, kind: "hello", app: "photocraft", started: true, documents: false, commands: false });
  const pending = h.bridge.takesDocuments(5000);
  h.advance(OFFER_GRACE_MS);
  assert.equal(await pending, false);
  assert.equal(await h.bridge.takesCommands(10), false);
});

test("an app known to open files gets the whole limit to say so", async () => {
  const h = harness();
  h.bridge.receive({ rastWeb: 1, kind: "hello", app: "wordcraft", started: true, documents: false, commands: false });
  const pending = h.bridge.takesDocuments(5000, true);
  h.advance(OFFER_GRACE_MS * 3);
  await new Promise((resolve) => setTimeout(resolve, 300));
  h.bridge.receive({ rastWeb: 1, kind: "ready", version: "1", appVersion: "0.23.2" });
  assert.equal(await pending, true);
  const late = h.bridge.takesDocuments(20, true);
  assert.equal(await late, true);
});

test("before the page ran, nothing is decided until the limit", async () => {
  const h = harness();
  assert.equal(await h.bridge.takesCommands(30), false);
  const later = h.bridge.takesCommands(5000);
  h.bridge.receive({ rastWeb: 1, kind: "hello", started: true, documents: true, commands: true });
  assert.equal(await later, true);
});

test("saves, unsaved changes and failures reach the window; odd messages do not", () => {
  const h = harness();
  const bytes = new ArrayBuffer(2);
  h.bridge.receive({ rastWeb: 1, kind: "save", name: "Poem.docx", bytes, id: 7, saveAs: false });
  h.bridge.receive({ rastWeb: 1, kind: "save", name: "Poem.pdf", bytes });
  h.bridge.receive({ rastWeb: 1, kind: "save", name: "Poem.png", bytes, download: true });
  h.bridge.receive({ rastWeb: 1, kind: "save", name: "x", bytes: "not bytes" });
  h.bridge.receive({ kind: "save", name: "y", bytes });
  h.bridge.receive(null);
  h.bridge.receive({ rastWeb: 1, kind: "dirty", dirty: true });
  h.bridge.receive({ rastWeb: 1, kind: "failed", error: "no WebGL2" });
  assert.deepEqual(h.saves, [
    { name: "Poem.docx", bytes, id: 7, saveAs: false, download: false },
    { name: "Poem.pdf", bytes, saveAs: false, download: false },
    { name: "Poem.png", bytes, saveAs: false, download: true },
  ]);
  assert.deepEqual(h.dirty, [true]);
  assert.deepEqual(h.failed, ["no WebGL2"]);
  h.bridge.saved(7);
  assert.deepEqual(h.posted.at(-1)?.message, { rastWeb: 1, kind: "saved", id: 7 });
});

test("a request settles with the app's reply, an error, or the limit", async () => {
  const h = harness();
  const asked = h.bridge.request("document.inspect", { text: true }, 1000);
  const sent = h.posted.at(-1)?.message;
  assert.equal(sent?.kind, "request");
  assert.equal(sent?.method, "document.inspect");
  assert.deepEqual(sent?.params, { text: true });
  h.bridge.receive({ rastWeb: 1, kind: "reply", id: sent?.id, ok: true, result: { blocks: [] } });
  assert.deepEqual(await asked, { blocks: [] });

  const refused = h.bridge.request("engine.execute", {}, 1000);
  const second = h.posted.at(-1)?.message;
  h.bridge.receive({ rastWeb: 1, kind: "reply", id: second?.id, ok: false, error: "unknown command" });
  await assert.rejects(refused, /unknown command/);

  await assert.rejects(h.bridge.request("ui.inspect", {}, 20), /no answer in 0 seconds/);

  const open = h.bridge.request("ui.inspect", {}, 1000);
  h.bridge.dispose();
  await assert.rejects(open, /the window is closed/);
  await assert.rejects(h.bridge.request("ui.inspect", {}, 1000), /the window is closed/);
});

test("a page's file picker gets the files the person chose, moved to the frame", async () => {
  const posted: Array<{ message: Record<string, unknown>; transfer: unknown[] }> = [];
  const asked: WebPick[] = [];
  let answer: Promise<WebPickedFile[]> = Promise.resolve([]);
  const bridge = new WebBridge(
    { postMessage: (message, _origin, transfer) => posted.push({ message: message as Record<string, unknown>, transfer: transfer ?? [] }) },
    {
      pick: (request) => {
        asked.push(request);
        return answer;
      },
    },
  );
  const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

  const bytes = new ArrayBuffer(3);
  answer = Promise.resolve([{ name: "Poem.docx", type: "application/msword", lastModified: 5, bytes }]);
  bridge.receive({ rastWeb: 1, kind: "pick", id: 1, accept: ".docx,.odt", multiple: false });
  await settle();
  assert.deepEqual(asked, [{ accept: ".docx,.odt", multiple: false }]);
  assert.deepEqual(posted[0]?.message, { rastWeb: 1, kind: "pick-open", id: 1 }, "said at once, before the person chooses");
  assert.deepEqual(posted.at(-1)?.message, {
    rastWeb: 1,
    kind: "picked",
    id: 1,
    files: [{ name: "Poem.docx", type: "application/msword", lastModified: 5, bytes }],
  });
  assert.deepEqual(posted.at(-1)?.transfer, [bytes]);

  // Closed without a choice, or the window could not get the files: none.
  answer = Promise.resolve([]);
  bridge.receive({ rastWeb: 1, kind: "pick", id: 2, multiple: true });
  answer = Promise.reject(new Error("the server answered 500"));
  bridge.receive({ rastWeb: 1, kind: "pick", id: 3, accept: 7 });
  await settle();
  assert.deepEqual(asked.slice(1), [
    { accept: "", multiple: true },
    { accept: "", multiple: false },
  ]);
  assert.deepEqual(
    posted.slice(2).map((p) => p.message),
    [
      { rastWeb: 1, kind: "pick-open", id: 2 },
      { rastWeb: 1, kind: "pick-open", id: 3 },
      { rastWeb: 1, kind: "picked", id: 2, files: [] },
      { rastWeb: 1, kind: "picked", id: 3, files: [] },
    ],
  );

  // A pick without a number to answer by, or from outside the bridge: nothing.
  bridge.receive({ rastWeb: 1, kind: "pick", id: "4" });
  bridge.receive({ kind: "pick", id: 5 });
  await settle();
  assert.equal(asked.length, 3);

  // A window without pickers answers with no files.
  const bare: unknown[] = [];
  const plain = new WebBridge({ postMessage: (message) => bare.push(message) }, {});
  plain.receive({ rastWeb: 1, kind: "pick", id: 9 });
  await settle();
  assert.deepEqual(bare, [
    { rastWeb: 1, kind: "pick-open", id: 9 },
    { rastWeb: 1, kind: "picked", id: 9, files: [] },
  ]);
});

test("the file picker shows what the app opens", () => {
  assert.ok(accepts("", { name: "anything.bin" }));
  assert.ok(accepts(".docx, .ODT", { name: "Letter.odt" }));
  assert.ok(accepts(".docx,.odt", { name: "REPORT.DOCX" }));
  assert.ok(!accepts(".docx,.odt", { name: "report.pdf" }));
  assert.ok(!accepts(".docx", { name: ".docx" }));
  assert.ok(accepts(".tar.gz", { name: "site.tar.gz" }));
  assert.ok(accepts("image/*", { name: "a.webp", mime: "image/webp" }));
  assert.ok(!accepts("image/*", { name: "a.txt", mime: "text/plain" }));
  assert.ok(accepts("application/pdf,.fdf", { name: "Form.pdf", mime: "application/pdf" }));
  assert.ok(accepts("*/*", { name: "x" }));
});

test("file names from the app come down to one safe name", () => {
  assert.equal(cleanFileName("Poem.docx"), "Poem.docx");
  assert.equal(cleanFileName("../../etc/passwd"), "passwd");
  assert.equal(cleanFileName("C:\\Users\\me\\Report.pdf"), "Report.pdf");
  assert.equal(cleanFileName(" a\u0000b\u001f.txt "), "ab.txt");
  assert.equal(cleanFileName(".."), "");
  assert.equal(cleanFileName("folder/"), "");
  assert.equal(cleanFileName("x".repeat(300)).length, 255);
});

test("the app's own files come from the window, moved to the frame", async () => {
  const posted: Array<{ message: Record<string, unknown>; transfer: unknown[] }> = [];
  const asked: string[] = [];
  const wasm = new ArrayBuffer(8);
  const bridge = new WebBridge(
    { postMessage: (message, _origin, transfer) => posted.push({ message: message as Record<string, unknown>, transfer: transfer ?? [] }) },
    {
      fetch: async (url) => {
        asked.push(url);
        if (url.endsWith("missing.bin")) throw new Error("the server answered 404");
        return { type: "application/wasm", bytes: wasm } satisfies WebAppFile;
      },
    },
  );
  bridge.receive({ rastWeb: 1, kind: "fetch", id: 1, url: "https://rast.example/api/appweb/k1/app_bg.wasm" });
  assert.deepEqual(posted[0]?.message, { rastWeb: 1, kind: "fetch-open", id: 1 }, "said at once");
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(posted[1]?.message, { rastWeb: 1, kind: "fetched", id: 1, ok: true, type: "application/wasm", bytes: wasm });
  assert.deepEqual(posted[1]?.transfer, [wasm]);
  bridge.receive({ rastWeb: 1, kind: "fetch", id: 2, url: "https://rast.example/api/appweb/k1/missing.bin" });
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(posted.at(-1)?.message, { rastWeb: 1, kind: "fetched", id: 2, ok: false });
  const before = posted.length;
  bridge.receive({ rastWeb: 1, kind: "fetch", id: "3", url: "x" });
  bridge.receive({ rastWeb: 1, kind: "fetch", id: 4 });
  assert.equal(posted.length, before, "odd requests get nothing");
  assert.deepEqual(asked, ["https://rast.example/api/appweb/k1/app_bg.wasm", "https://rast.example/api/appweb/k1/missing.bin"]);

  // A window without the hook says nothing: the page fetches the file itself.
  const quiet: unknown[] = [];
  new WebBridge({ postMessage: (message) => quiet.push(message) }, {}).receive({ rastWeb: 1, kind: "fetch", id: 1, url: "https://rast.example/api/appweb/k1/a.wasm" });
  assert.deepEqual(quiet, []);
});

test("the page's local fonts are RAST's, their bytes moved to the frame", async () => {
  const posted: Array<{ message: Record<string, unknown>; transfer: unknown[] }> = [];
  const asked: string[] = [];
  const ttf = new ArrayBuffer(12);
  const tinos: WebFont & { size: number } = {
    file: "Tinos-Regular.ttf",
    family: "Tinos",
    style: "Regular",
    fullName: "Tinos Regular",
    postscriptName: "Tinos-Regular",
    size: 12,
  };
  const bridge = new WebBridge(
    { postMessage: (message, _origin, transfer) => posted.push({ message: message as Record<string, unknown>, transfer: transfer ?? [] }) },
    {
      fonts: async () => [tinos],
      font: async (file) => {
        asked.push(file);
        if (file !== "Tinos-Regular.ttf") throw new Error("no such font");
        return { type: "font/ttf", bytes: ttf } satisfies WebAppFile;
      },
    },
  );
  bridge.receive({ rastWeb: 1, kind: "fonts", id: 1 });
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(
    posted[0]?.message,
    {
      rastWeb: 1,
      kind: "fonts-list",
      id: 1,
      ok: true,
      fonts: [{ file: "Tinos-Regular.ttf", family: "Tinos", style: "Regular", fullName: "Tinos Regular", postscriptName: "Tinos-Regular" }],
    },
    "only what the page needs",
  );
  bridge.receive({ rastWeb: 1, kind: "font", id: 2, file: "Tinos-Regular.ttf" });
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(posted[1]?.message, { rastWeb: 1, kind: "font-bytes", id: 2, ok: true, type: "font/ttf", bytes: ttf });
  assert.deepEqual(posted[1]?.transfer, [ttf]);
  bridge.receive({ rastWeb: 1, kind: "font", id: 3, file: "../../etc/passwd" });
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(posted[2]?.message, { rastWeb: 1, kind: "font-bytes", id: 3, ok: false });
  const before = posted.length;
  bridge.receive({ rastWeb: 1, kind: "fonts", id: "4" });
  bridge.receive({ rastWeb: 1, kind: "font", id: 5 });
  assert.equal(posted.length, before, "odd requests get nothing");
  assert.deepEqual(asked, ["Tinos-Regular.ttf", "../../etc/passwd"], "the window checks the name with the server");

  // A window without fonts says so at once: the page keeps the browser's own.
  const quiet: Array<Record<string, unknown>> = [];
  const none = new WebBridge({ postMessage: (message) => quiet.push(message as Record<string, unknown>) }, {});
  none.receive({ rastWeb: 1, kind: "fonts", id: 1 });
  none.receive({ rastWeb: 1, kind: "font", id: 2, file: "Tinos-Regular.ttf" });
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(quiet, [
    { rastWeb: 1, kind: "fonts-list", id: 1, ok: false },
    { rastWeb: 1, kind: "font-bytes", id: 2, ok: false },
  ]);
});

test("only the files of the window's own page folder are the app's", () => {
  const origin = "https://rast.example";
  const page = "/api/appweb/k_1-x/index.html?control";
  assert.equal(appFolder(page, origin), "https://rast.example/api/appweb/k_1-x/");
  assert.equal(appFolder("/api/appfiles/x", origin), null);
  assert.equal(appFolder("https://other.example/api/appweb/k/index.html", origin), null);
  const ok = (url: string) => appFileUrl(url, page, origin);
  assert.equal(ok("https://rast.example/api/appweb/k_1-x/app_bg.wasm"), "https://rast.example/api/appweb/k_1-x/app_bg.wasm");
  assert.equal(ok("https://rast.example/api/appweb/k_1-x/fonts/a.ttf"), "https://rast.example/api/appweb/k_1-x/fonts/a.ttf");
  for (const bad of [
    "https://rast.example/api/appweb/other/app_bg.wasm",
    "https://rast.example/api/appweb/k_1-x/../other/app_bg.wasm",
    "https://rast.example/api/appweb/k_1-x/%2e%2e/other/a.wasm",
    "https://rast.example/api/appweb/k_1-x/a%2fb.wasm",
    "https://rast.example/api/appweb/k_1-x/index.html",
    "https://rast.example/api/appweb/k_1-x/",
    "https://rast.example/api/appweb/k_1-x/a.wasm?x=1",
    "https://rast.example/api/appweb/k_1-x/a.wasm#x",
    "https://evil.example/api/appweb/k_1-x/a.wasm",
    "https://user:pw@rast.example/api/appweb/k_1-x/a.wasm",
    "https://rast.example/api/files/download?path=/secret",
    "not a url",
  ]) {
    assert.equal(ok(bad), null, bad);
  }
});

test("the window hears a Craft page at once; documents are known as they come", async () => {
  const h = harness();
  assert.equal(await h.bridge.heardFrom(10), false, "a page that never speaks");
  assert.equal(h.bridge.takesDocumentsNow, false);
  h.bridge.receive({ rastWeb: 1, kind: "hello", app: "wordcraft", started: false, documents: false, commands: false });
  assert.equal(await h.bridge.heardFrom(10), true);
  h.bridge.receive({ rastWeb: 1, kind: "ready" });
  assert.equal(h.bridge.takesDocumentsNow, true);
});

test("the person's clicks and keys in the page reach the window", () => {
  let activity = 0;
  const bridge = new WebBridge({ postMessage: () => undefined }, { activity: () => (activity += 1) });
  bridge.receive({ rastWeb: 1, kind: "activity" });
  bridge.receive({ rastWeb: 1, kind: "activity" });
  assert.equal(activity, 2);
});

test("the app's own AutoSave switch and the window's say the same", () => {
  const posted: Array<Record<string, unknown>> = [];
  const chosen: boolean[] = [];
  const placed: boolean[] = [];
  const bridge = new WebBridge(
    { postMessage: (message) => posted.push(message as Record<string, unknown>) },
    { autosaveSet: (on) => chosen.push(on), autosavePlaced: (found) => placed.push(found) },
  );
  bridge.autosave(true, false);
  assert.deepEqual(posted, [{ rastWeb: 1, kind: "autosave", offered: true, on: false }]);
  bridge.receive({ rastWeb: 1, kind: "autosave-placed", placed: true });
  bridge.receive({ rastWeb: 1, kind: "autosave-set", on: true });
  bridge.receive({ rastWeb: 1, kind: "autosave-set", on: "yes" });
  bridge.receive({ rastWeb: 1, kind: "autosave-placed" });
  assert.deepEqual(placed, [true, false], "only a plain true places the switch in the app");
  assert.deepEqual(chosen, [true, false], "only a plain true turns AutoSave on");
});

test("the file dialog names the kinds it lists and reads typed names", () => {
  assert.equal(acceptLabel("image/*"), "Pictures");
  assert.equal(acceptLabel("image/jpeg,image/png"), "Pictures (*.jpeg, *.png)");
  assert.equal(acceptLabel(".md, .docx"), "Supported files (*.md, *.docx)");
  assert.deepEqual(typedNames(' "a b.txt" "c.txt" '), ["a b.txt", "c.txt"]);
  assert.deepEqual(typedNames("a b.txt"), ["a b.txt"]);
  assert.deepEqual(typedNames("  "), []);
});
