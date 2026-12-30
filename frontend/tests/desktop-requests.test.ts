// RAST AI working in the person's own app windows (host API 10): this page
// takes a request RAST hands it, runs it in the app's window (one method, or
// a batch), and answers.
import { test } from "node:test";
import assert from "node:assert/strict";
import { CodedError, conditionMet, readStep, runRequest, takeRequest, type WindowRequest } from "../src/shell/desktop-requests";
import { PAGE_ID } from "../src/core/page-id";
import { numberedName } from "../src/core/web-documents";
import { autosaveOf, fromBase64, readDocuments, savesDocument, toBase64, wantedFile } from "../src/core/web-window";

function windowOf(log: string[], fail: Record<string, Error> = {}): WindowRequest {
  return async (app, method, params, window) => {
    log.push(`${app} ${method} ${JSON.stringify(params)} ${window ?? "-"}`);
    const error = fail[method];
    if (error) throw error;
    return { result: { did: method }, window: "w-front" };
  };
}

test("a page's id is its own", () => {
  assert.match(PAGE_ID, /^p-[A-Za-z0-9]{8,}$/);
});

test("one method goes to the window as it came", async () => {
  const log: string[] = [];
  const answer = await runRequest(windowOf(log), { app: "wordcraft", method: "engine.execute", params: { command: "file.save" }, window: "w-1" });
  assert.deepEqual(answer, { result: { did: "engine.execute" }, window: "w-front" });
  assert.deepEqual(log, ['wordcraft engine.execute {"command":"file.save"} w-1']);
});

test("a batch runs before, its calls up to the first that fails, and after", async () => {
  const log: string[] = [];
  const request = windowOf(log, { "ui.click": new CodedError("window_closed", "WordCraft's window was closed") });
  const answer = await runRequest(request, {
    app: "wordcraft",
    method: "rast.batch",
    params: {
      before: { method: "rast.pause" },
      calls: [{ method: "engine.execute", params: { command: "text.insert", params: { text: "Hi" } } }, { method: "ui.click", params: { x: 1, y: 2 } }, { method: "ui.text", params: { text: "never" } }],
      after: { method: "rast.state" },
    },
    window: null,
  });
  assert.equal(answer.window, "w-front");
  const result = answer.result as { before: unknown; batch: unknown[]; after: unknown };
  assert.deepEqual(result.before, { ok: true, result: { did: "rast.pause" } });
  assert.deepEqual(result.batch, [
    { ok: true, result: { did: "engine.execute" } },
    { ok: false, error: "WordCraft's window was closed", code: "window_closed" },
  ]);
  assert.deepEqual(result.after, { ok: true, result: { did: "rast.state" } });
  // The first answer names the window the rest go to.
  assert.deepEqual(
    log.map((line) => line.split(" ").at(-1)),
    ["-", "w-front", "w-front", "w-front"],
  );
});

test("a batch's steps are methods", async () => {
  assert.equal(readStep({ method: "rast.batch" }), null);
  assert.equal(readStep({ method: "open" }), null);
  assert.equal(readStep("engine.execute"), null);
  assert.deepEqual(readStep({ method: "ui.key", params: { key: "Escape" } }), { method: "ui.key", params: { key: "Escape" } });
  await assert.rejects(
    runRequest(windowOf([]), { app: "wordcraft", method: "rast.batch", params: { calls: [{ method: 3 }] }, window: null }),
    /each call of a batch/,
  );
});

test("a step runs only when an earlier answer meets its condition", async () => {
  const history = (top: string): WindowRequest => async (_app, method) => ({
    result: method === "edit.undoHistory" ? { depth: 2, undo: [top, "Typing"] } : { did: method },
    window: "w-1",
  });
  const batch = (top: string) =>
    runRequest(history(top), {
      app: "wordcraft",
      method: "rast.batch",
      params: {
        calls: [
          { method: "engine.execute", params: { command: "file.properties" } },
          { method: "edit.undoHistory" },
          { method: "edit.undo", when: { call: 1, path: "undo.0", equals: "Properties" } },
          { method: "ui.key", params: { key: "Escape" } },
        ],
      },
      window: "w-1",
    }).then((answer) => (answer.result as { batch: Array<{ ok: boolean; code?: string; result?: unknown }> }).batch);
  const met = await batch("Properties");
  assert.equal(met.length, 4);
  assert.deepEqual(met[2], { ok: true, result: { did: "edit.undo" } });
  // The person typed in between: the undo does not run, nor what follows.
  const unmet = await batch("Typing");
  assert.equal(unmet.length, 3);
  assert.deepEqual(unmet[2], { ok: false, error: "its condition (when) was not met", code: "skipped" });
  assert.equal(conditionMet({ call: 0, path: "a.b", equals: 1 }, [{ ok: true, result: { a: { b: 1 } } }]), true);
  assert.equal(conditionMet({ call: 0, path: "a.b", equals: 1 }, [{ ok: false, error: "no" }]), false);
  assert.equal(conditionMet({ call: 1, path: "a", equals: 1 }, [{ ok: true, result: { a: 1 } }]), false);
  assert.equal(conditionMet({ call: 0, path: "list.x", equals: 1 }, [{ ok: true, result: { list: [1] } }]), false);
  assert.equal(readStep({ method: "edit.undo", when: { call: 1, path: "undo.0", equals: { not: "plain" } } }), null);
  assert.equal(readStep({ method: "edit.undo", when: { call: -1, path: "undo.0", equals: "x" } }), null);
  assert.equal(readStep({ method: "edit.undo", when: { call: 1, path: "../x", equals: "x" } }), null);
});

test("the page claims a request for it, runs it and answers; another page's it leaves", async () => {
  const posts: Array<{ path: string; body: Record<string, unknown> }> = [];
  const api = {
    post: async <T,>(path: string, body?: unknown): Promise<T> => {
      posts.push({ path, body: body as Record<string, unknown> });
      if (path.endsWith("/claim")) return { app: "wordcraft", method: "rast.state", params: {}, window: null } as T;
      return undefined as T;
    },
  };
  await takeRequest(api, windowOf([]), { id: "r1", app: "wordcraft", page: "p-elsewhere" }, () => false);
  assert.equal(posts.length, 0);
  await takeRequest(api, windowOf([]), { id: "r1", app: "wordcraft", page: PAGE_ID }, () => false);
  assert.deepEqual(posts[0], { path: "/api/desktop/requests/r1/claim", body: { page: PAGE_ID } });
  assert.deepEqual(posts[1], {
    path: "/api/desktop/requests/r1/answer",
    body: { page: PAGE_ID, ok: true, result: { did: "rast.state" }, window: "w-front" },
  });
});

test("a failure goes back with its code", async () => {
  const posts: Array<{ path: string; body: Record<string, unknown> }> = [];
  const api = {
    post: async <T,>(path: string, body?: unknown): Promise<T> => {
      posts.push({ path, body: body as Record<string, unknown> });
      if (path.endsWith("/claim")) return { app: "wordcraft", method: "ui.text", params: {}, window: "w-gone" } as T;
      return undefined as T;
    },
  };
  await takeRequest(api, windowOf([], { "ui.text": new CodedError("window_closed", "WordCraft's window was closed") }), { id: "r2" }, () => false);
  assert.deepEqual(posts[1]?.body, { page: PAGE_ID, ok: false, error: "WordCraft's window was closed", code: "window_closed" });
});

test("a page that another took it from answers nothing", async () => {
  const posts: string[] = [];
  const api = {
    post: async <T,>(path: string): Promise<T> => {
      posts.push(path);
      throw new Error("409 another page took it");
    },
  };
  await takeRequest(api, windowOf([]), { id: "r3" }, () => false);
  assert.deepEqual(posts, ["/api/desktop/requests/r3/claim"]);
});

test("names of their own and documents handed over", () => {
  assert.equal(numberedName("Report.docx", 2), "Report (2).docx");
  assert.equal(numberedName("Notes", 3), "Notes (3)");
  assert.equal(numberedName(".profile", 2), ".profile (2)");
  assert.equal(numberedName("Report.docx", "Drafts"), "Report (Drafts).docx");
  // As long as a disk takes, in whole letters.
  assert.equal(numberedName(`${"a".repeat(250)}.docx`, 2), `${"a".repeat(246)} (2).docx`);
  assert.equal(numberedName(`${"文".repeat(83)}.docx`, 2), `${"文".repeat(82)} (2).docx`);
  assert.deepEqual([...new Uint8Array(fromBase64("UEsDBA=="))], [0x50, 0x4b, 0x03, 0x04]);
  assert.equal(fromBase64("not base64!").byteLength, 0);
  assert.equal(toBase64(new Uint8Array([0x50, 0x4b, 0x03, 0x04]).buffer), "UEsDBA==");
  const big = new Uint8Array(70_000).map((_, i) => i % 251);
  assert.deepEqual(new Uint8Array(fromBase64(toBase64(big.buffer))), big);
});

test("a Save As path says where RAST AI's save goes", () => {
  const saveAs = (path: unknown) => ({ command: "file.saveAs", params: { path } });
  assert.deepEqual(wantedFile("engine.execute", saveAs("/Docs/Report.docx")), { name: "Report.docx", path: "/Docs/Report.docx" });
  assert.equal(wantedFile("engine.execute", saveAs("Report.docx")), null);
  assert.equal(wantedFile("engine.execute", saveAs("/Docs/../Report.docx")), null);
  assert.equal(wantedFile("engine.execute", saveAs("/Docs/")), null);
  assert.equal(wantedFile("engine.execute", saveAs(7)), null);
  assert.equal(wantedFile("ui.key", saveAs("/Docs/Report.docx")), null);
  assert.equal(wantedFile("engine.execute", { command: "file.save" }), null);
  assert.equal(savesDocument("engine.execute", { command: "file.save" }), true);
  assert.equal(savesDocument("engine.execute", saveAs("/Docs/Report.docx")), true);
  assert.equal(savesDocument("engine.execute", { command: "text.insert" }), false);
  assert.equal(savesDocument("ui.key", { command: "file.save" }), false);
});

test("the app's documents are read from WordCraft's and PdfCraft's lists", () => {
  // WordCraft's ui.inspect: a saved document has its file's name as `path`.
  assert.deepEqual(
    readDocuments({
      documents: [
        { active: false, dirty: true, id: 10, path: null, title: "Document1" },
        { active: true, dirty: true, id: 11, path: "Report.docx", title: "Report" },
      ],
    }),
    [
      { id: 10, name: null, dirty: true, active: false },
      { id: 11, name: "Report.docx", dirty: true, active: true },
    ],
  );
  // PdfCraft's ui.state: `doc` and `name`.
  assert.deepEqual(readDocuments({ documents: [{ active: true, dirty: false, doc: 1, name: "Sample.pdf", path: null }] }), [
    { id: 1, name: "Sample.pdf", dirty: false, active: true },
  ]);
  assert.deepEqual(readDocuments({ documents: "none" }), []);
  assert.deepEqual(readDocuments(null), []);
});

test("a window's AutoSave comes back with it", () => {
  assert.equal(autosaveOf({ path: "/Docs/Report.docx", autosave: false }), false);
  assert.equal(autosaveOf({ autosave: true }), true);
  assert.equal(autosaveOf({ path: "/Docs/Report.docx" }), null);
  assert.equal(autosaveOf(null), null);
  assert.equal(autosaveOf({ autosave: "no" }), null);
});
