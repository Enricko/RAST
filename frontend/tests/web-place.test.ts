// Where a person is in a web app's document, when others add lines to it.
import { test } from "node:test";
import assert from "node:assert/strict";
import { candidates, moved, placeInPdf, placeInWord } from "../src/core/web-place";

test("a paragraph is looked for where the lines went", () => {
  const before = ["a", "b", "c", "d"];
  // A line above the caret's paragraph, below it, none, one less.
  assert.deepEqual(candidates(2, moved(before, ["a", "new", "b", "c", "d"])), [3, 2]);
  assert.deepEqual(candidates(1, moved(before, ["a", "b", "c", "new", "d"])), [1, 2]);
  assert.deepEqual(candidates(2, moved(before, before)), [2]);
  assert.deepEqual(candidates(3, moved(before, ["b", "c", "d"])), [2, 3]);
  // Never above the first.
  assert.deepEqual(candidates(0, moved(before, ["d"])), [0]);
});

/** WordCraft's answers: lines of 20 pixels, a caret, and what is asked. */
function word(lines: string[], line: number, scroll: number) {
  const doc = { lines, line, off: 2, scroll, scale: 1 };
  const asked: string[] = [];
  const ask = async (method: string, params: Record<string, unknown>): Promise<unknown> => {
    const command = String(params.command ?? "");
    const given = (params.params ?? {}) as { path?: number[]; focus?: { path: number[]; off: number }; value?: number };
    asked.push(command || method);
    const spot = { off: doc.off, path: [doc.line], story: "body" };
    if (method === "ui.inspect") return { caret: { y: 20 * doc.line - doc.scroll }, scale: doc.scale, canvasRect: [0, 100, 400, 300] };
    if (method === "ui.wheel") return void (doc.scroll -= Number(params.dy));
    if (command === "document.selection") return { anchor: spot, focus: spot };
    if (command === "document.text") return { text: doc.lines.join("\n") };
    if (command === "document.paragraph") return { paragraph: { text: doc.lines[given.path?.[0] ?? 0] } };
    if (command === "view.zoom") return void (doc.scale = Number(given.value) / 100);
    if (command === "select.range") [doc.line, doc.off] = [given.focus!.path[0]!, given.focus!.off];
    return null;
  };
  return { doc, ask, asked };
}

test("the caret stays in its words, and they where they stood", async () => {
  const lines = Array.from({ length: 50 }, (_, index) => `line ${index}`);
  const { doc, ask, asked } = word(lines, 30, 450);
  doc.scale = 1.25;
  const place = await placeInWord(ask);
  // It is read again: at its top, in its own size, with two lines more above.
  Object.assign(doc, { lines: ["one", "two", ...lines], line: 0, off: 0, scroll: 0, scale: 1 });
  asked.length = 0;
  await place.near();
  assert.deepEqual(asked, ["view.zoom", "select.range"]);
  assert.equal(doc.line, 30);
  await place.exact();
  assert.equal(doc.lines[doc.line], "line 30");
  assert.equal(doc.off, 2);
  assert.equal(20 * doc.line - doc.scroll, 20 * 30 - 450);
  assert.equal(doc.scale, 1.25);
});

test("a paragraph that was rewritten keeps the caret's place", async () => {
  const { doc, ask } = word(["a", "b", "c"], 1, 0);
  const place = await placeInWord(ask);
  Object.assign(doc, { lines: ["a", "other words", "c"], line: 0, off: 0 });
  await place.near();
  await place.exact();
  assert.equal(doc.line, 1);
});

test("the page on the screen comes back to its height", async () => {
  const doc = { scroll: 3_210 };
  const ask = async (method: string, params: Record<string, unknown>): Promise<unknown> => {
    if (method === "ui.wheel") return void (doc.scroll = Math.max(0, doc.scroll - Number(params.dy)));
    const first = Math.floor(doc.scroll / 520);
    // (Pages with a gap between them, which the way there does not know.)
    return { active: { viewport: [0, 0, 400, 600], pages_on_screen: [first, first + 1].map((page) => ({ page: page + 1, rect: [0, page * 520 - doc.scroll, 400, page * 520 + 500 - doc.scroll] })) } };
  };
  const place = await placeInPdf(ask);
  doc.scroll = 0;
  await place.near();
  await place.exact();
  assert.ok(Math.abs(doc.scroll - 3_210) <= 2, String(doc.scroll));
});

test("an app that says nothing of its place is left as it is", async () => {
  const place = await placeInPdf(async () => ({ active: null }));
  await place.exact();
  await assert.rejects(placeInWord(async () => Promise.reject(new Error("the window is closed"))));
});
