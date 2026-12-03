// A live window reads an app package's stream: only what it can use, from
// the package's own service.
import { test } from "node:test";
import assert from "node:assert/strict";
import { fitRect, ownPath, readFrame, readPointer, readStatus, serviceOf, sourceOf } from "../src/apps/live/live-view";

const SOURCE = "/api/ai/live/12/wordcraft";

test("the stream is a plain path below /api/", () => {
  assert.equal(sourceOf({ source: SOURCE, app: "wordcraft" }), SOURCE);
  assert.equal(serviceOf(SOURCE), "/api/ai/");
  for (const bad of ["https://evil.example/api/ai/x", "/api/ai/../files", "//evil.example/api/x", "/assets/x", "/api/ai/x?y=1", "/api", 42, null]) {
    assert.equal(sourceOf({ source: bad }), null, String(bad));
  }
  assert.equal(sourceOf(null), null);
});

test("its buttons reach only the same service", () => {
  assert.equal(ownPath("/api/ai/conversations/12/stop", SOURCE), "/api/ai/conversations/12/stop");
  for (const bad of ["/api/files/delete", "/api/ai/../users/1", "/api/ai//x", "https://evil.example/api/ai/x", "/api/ai/x?y", "/api/aix/stop", 7]) {
    assert.equal(ownPath(bad, SOURCE), null, String(bad));
  }
});

test("a status says how the work stands, and where its buttons go", () => {
  const status = readStatus(
    {
      state: "working",
      text: "RAST AI is typing in Report.docx",
      by: "RAST AI",
      chat: { appId: "agent", params: { conversation: 12 } },
      stop: "/api/ai/conversations/12/stop",
      open: { appId: "wordcraft", params: { path: "/Docs/Report.docx" }, label: "Open Report.docx" },
    },
    SOURCE,
  );
  assert.deepEqual(status, {
    state: "working",
    text: "RAST AI is typing in Report.docx",
    by: "RAST AI",
    chat: { appId: "agent", params: { conversation: 12 } },
    stop: "/api/ai/conversations/12/stop",
    open: { appId: "wordcraft", params: { path: "/Docs/Report.docx" }, label: "Open Report.docx" },
    input: null,
  });
  const odd = readStatus({ state: "done", stop: "/api/files/x", chat: { appId: "../x" }, open: { appId: "files", params: { p: "x".repeat(5000) } } }, SOURCE);
  assert.deepEqual(odd, { state: "done", text: "", by: "", chat: null, stop: null, open: null, input: null });
  assert.equal(readStatus({ state: "exploded" }, SOURCE), null);
  assert.equal(readStatus("working", SOURCE), null);
  assert.equal(readStatus({ state: "idle", text: "x".repeat(500) }, SOURCE)?.text.length, 200);
});

test("pointer and frame events carry what the window draws", () => {
  assert.deepEqual(readPointer({ x: 10, y: 20, action: "click" }), { x: 10, y: 20, action: "click" });
  assert.deepEqual(readPointer({ x: 1, y: 2, action: "drag", toX: 30, toY: 40 }), { x: 1, y: 2, action: "drag", toX: 30, toY: 40 });
  assert.equal(readPointer({ x: 1, y: 2, action: "explode" }), null);
  assert.equal(readPointer({ x: Number.NaN, y: 2, action: "move" }), null);
  assert.deepEqual(readFrame({ jpeg: "/9j/4AAQ", w: 1440, h: 900 }), { jpeg: "/9j/4AAQ", w: 1440, h: 900 });
  assert.equal(readFrame({ jpeg: "<svg>", w: 1440, h: 900 }), null);
  assert.equal(readFrame({ jpeg: "/9j/", w: 0, h: 900 }), null);
});

test("the picture fits the window, centred", () => {
  assert.deepEqual(fitRect(1000, 900, 1440, 900), { x: 0, y: 137.5, w: 1000, h: 625 });
  assert.deepEqual(fitRect(1600, 500, 1440, 900), { x: 400, y: 0, w: 800, h: 500 });
  assert.deepEqual(fitRect(0, 500, 1440, 900), { x: 0, y: 0, w: 0, h: 0 });
});
