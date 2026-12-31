import assert from "node:assert/strict";
import { test } from "node:test";
import { changedBy, countChanges, madeBy } from "../src/core/requests";
import { readKeys } from "../src/shell/hand/touch";

test("keys are read as they are written", () => {
  assert.deepEqual(readKeys("ctrl+shift+s"), { key: "s", code: "KeyS", ctrlKey: true, shiftKey: true, altKey: false, metaKey: false });
  assert.equal(readKeys("esc").key, "Escape");
  assert.equal(readKeys("enter").key, "Enter");
  assert.equal(readKeys("down").key, "ArrowDown");
  assert.equal(readKeys("space").key, " ");
  assert.equal(readKeys("f2").key, "F2");
  assert.equal(readKeys("+").key, "+");
  for (const wrong of ["", "hello", "fly+a", "ctrl+"]) assert.throws(() => readKeys(wrong), /is no key/, wrong);
});

test("a change made for somebody else says so, the person's own answers never do", async () => {
  const sent: Array<[string, string | null]> = [];
  const page = { fetch: (input: string, init?: RequestInit) => (sent.push([input, new Headers(init?.headers).get("x-rast-hand")]), Promise.resolve(new Response(""))) } as unknown as Window & typeof globalThis;
  countChanges(page);
  let who: string | null = "click%20Delete";
  let heard = 0;
  const end = changedBy({ by: () => who, sent: () => (heard += 1) });
  await page.fetch("/api/files/delete", { method: "POST", headers: { "Content-Type": "application/json" } });
  await page.fetch("/api/files?path=/", { method: "GET" });
  await page.fetch("/api/desktop/session/changes", { method: "POST" });
  await page.fetch("/api/cli/asks/x", { method: "POST" });
  who = null;
  await page.fetch("/api/files/delete", { method: "POST" });
  who = "again";
  end();
  await page.fetch("/api/files/delete", { method: "POST" });
  assert.deepEqual(sent.map(([, mark]) => mark), ["click%20Delete", null, null, null, null, null]);
  assert.equal(heard, 1);
  assert.deepEqual(madeBy("/api/files/upload"), {});
});
