// A live window's input: the person's clicks and keys reach the app's
// window on the server in its pixels, in order, with a Mac's Command as Ctrl.
import { test } from "node:test";
import assert from "node:assert/strict";
import {
  enqueue,
  isPasteKey,
  keyInput,
  LiveSender,
  MAX_BATCH,
  MAX_PASTE,
  modifiers,
  onMac,
  pasteText,
  toPicture,
  wheelPixels,
  type LiveInput,
} from "../src/apps/live/live-input";
import { readStatus } from "../src/apps/live/live-view";

const key = (k: string, extra: Partial<{ code: string; keyCode: number; ctrlKey: boolean; metaKey: boolean; altKey: boolean; shiftKey: boolean; isComposing: boolean }> = {}) => ({
  key: k,
  code: extra.code ?? "",
  keyCode: extra.keyCode ?? 0,
  altKey: extra.altKey ?? false,
  ctrlKey: extra.ctrlKey ?? false,
  metaKey: extra.metaKey ?? false,
  shiftKey: extra.shiftKey ?? false,
  isComposing: extra.isComposing ?? false,
});

test("a point of the stage lands in the picture's pixels, outside the picture nowhere", () => {
  const rect = { x: 10, y: 20, w: 720, h: 450 };
  const size = { w: 1440, h: 900 };
  assert.deepEqual(toPicture(10, 20, rect, size), { x: 0, y: 0 });
  assert.deepEqual(toPicture(370, 245, rect, size), { x: 720, y: 450 });
  assert.deepEqual(toPicture(730, 470, rect, size), { x: 1440, y: 900 });
  assert.equal(toPicture(5, 100, rect, size), null);
  assert.equal(toPicture(100, 500, rect, size), null);
  assert.equal(toPicture(100, 100, { x: 0, y: 0, w: 0, h: 0 }, size), null);
});

test("a Mac's Command is the app's Ctrl on the server", () => {
  assert.equal(onMac("MacIntel"), true);
  assert.equal(onMac("Linux x86_64"), false);
  const save = key("s", { code: "KeyS", keyCode: 83, metaKey: true });
  assert.equal(modifiers(save, true), 2);
  assert.equal(modifiers(save, false), 4);
  assert.equal(modifiers(key("A", { shiftKey: true, altKey: true }), false), 9);
  assert.deepEqual(keyInput("kd", save, true), { t: "kd", key: "s", code: "KeyS", kc: 83, m: 2 });
});

test("a key that types a character types it; shortcuts and composing keys type nothing", () => {
  assert.deepEqual(keyInput("kd", key("a", { code: "KeyA", keyCode: 65 }), false), { t: "kd", key: "a", code: "KeyA", kc: 65, m: 0, text: "a" });
  assert.deepEqual(keyInput("kd", key("A", { code: "KeyA", keyCode: 65, shiftKey: true }), false)?.t === "kd" && "text" in (keyInput("kd", key("A", { shiftKey: true }), false) ?? {}), true);
  assert.equal("text" in (keyInput("kd", key("c", { ctrlKey: true }), false) ?? {}), false);
  assert.equal("text" in (keyInput("ku", key("a"), false) ?? {}), false);
  assert.equal("text" in (keyInput("kd", key("Enter", { keyCode: 13 }), false) ?? {}), false, "the server types Enter's line break");
  assert.equal(keyInput("kd", key("a", { isComposing: true }), false), null);
  assert.equal(keyInput("kd", key("Process", { keyCode: 229 }), false), null);
  assert.equal(keyInput("kd", key(""), false), null);
  assert.equal(isPasteKey(key("v", { metaKey: true }), true), true);
  assert.equal(isPasteKey(key("v", { ctrlKey: true }), false), true);
  assert.equal(isPasteKey(key("v", { ctrlKey: true }), true), false);
});

test("pastes type plain lines, cut to what one paste takes; wheel turns are pixels", () => {
  assert.deepEqual(pasteText("a\r\nb\rc"), { text: "a\nb\nc", cut: false });
  const long = pasteText("x".repeat(MAX_PASTE + 10));
  assert.equal(long.text.length, MAX_PASTE);
  assert.equal(long.cut, true);
  assert.equal(wheelPixels(3, 1), 120);
  assert.equal(wheelPixels(1, 2), 800);
  assert.equal(wheelPixels(1e9, 0), 10_000);
});

test("moves fold into the move before them, wheel turns add up, the rest keeps its order", () => {
  const queue: LiveInput[] = [];
  enqueue(queue, { t: "move", x: 1, y: 1, b: "none", n: 0, m: 0 });
  enqueue(queue, { t: "move", x: 2, y: 2, b: "none", n: 0, m: 0 });
  enqueue(queue, { t: "down", x: 2, y: 2, b: "left", n: 1, m: 0 });
  enqueue(queue, { t: "move", x: 3, y: 3, b: "left", n: 0, m: 0 });
  enqueue(queue, { t: "wheel", x: 3, y: 3, dx: 0, dy: 40, m: 0 });
  enqueue(queue, { t: "wheel", x: 4, y: 4, dx: 0, dy: 40, m: 0 });
  assert.deepEqual(
    queue.map((e) => e.t),
    ["move", "down", "move", "wheel"],
  );
  assert.deepEqual(queue[0], { t: "move", x: 2, y: 2, b: "none", n: 0, m: 0 });
  assert.equal(queue[3]?.t === "wheel" && queue[3].dy, 80);
});

test("events go out in order, one request at a time; a failure drops what builds on it", async () => {
  const sent: LiveInput[][] = [];
  const failures: unknown[] = [];
  let release: () => void = () => {};
  let fail = false;
  const sender = new LiveSender(
    (events) => {
      sent.push(events);
      if (fail) return Promise.reject(new Error("closed"));
      return new Promise<void>((resolve) => (release = resolve));
    },
    (error) => failures.push(error),
  );
  sender.push({ t: "kd", key: "a", code: "KeyA", kc: 65, m: 0, text: "a" });
  sender.push({ t: "ku", key: "a", code: "KeyA", kc: 65, m: 0 });
  sender.push({ t: "kd", key: "b", code: "KeyB", kc: 66, m: 0, text: "b" });
  assert.equal(sent.length, 1, "one request on its way");
  assert.equal(sender.waiting, 2);
  release();
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.deepEqual(sent[1]?.map((e) => (e.t === "kd" || e.t === "ku" ? `${e.t}:${e.key}` : e.t)), ["ku:a", "kd:b"]);
  release();
  await new Promise((resolve) => setTimeout(resolve, 0));
  fail = true;
  for (let i = 0; i < MAX_BATCH + 5; i++) sender.push({ t: "paste", text: `${i}` });
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(failures.length, 1);
  assert.equal(sender.waiting, 0, "what came after the failure is dropped");
});

test("the stream says where the person's input goes while its window is open", () => {
  const source = "/api/ai/live/c1/wordcraft";
  const open = readStatus({ state: "working", text: "x", by: "RAST AI", input: `${source}/input` }, source);
  assert.equal(open?.input, `${source}/input`);
  assert.equal(readStatus({ state: "closed", input: `${source}/input` }, source)?.input, null);
  assert.equal(readStatus({ state: "done", input: "/api/files/delete" }, source)?.input, null, "only a path of the stream's own service");
  assert.equal(readStatus({ state: "done", input: "https://elsewhere.example/x" }, source)?.input, null);
});
