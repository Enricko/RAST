import assert from "node:assert/strict";
import test from "node:test";

import { copiedText, TerminalCopies, type CopyingTerminal } from "../src/core/terminal-copy";

const base64 = (text: string): string => Buffer.from(text, "utf8").toString("base64");

test("a program's copy is read, also with accents and several lines", () => {
  assert.equal(copiedText(`c;${base64("flutter run -d emulator-5554")}`), "flutter run -d emulator-5554");
  assert.equal(copiedText(`;${base64("no place named")}`), "no place named");
  assert.equal(copiedText(`pc;${base64("two\nlines — é 截图")}`), "two\nlines — é 截图");
});

test("questions, the primary selection and broken copies are not for the clipboard", () => {
  for (const data of ["c;?", `p;${base64("x")}`, "c;", "c", "", "c;not base64!"]) assert.equal(copiedText(data), null, data);
});

function terminal() {
  const handlers: Array<(data: string) => boolean | Promise<boolean>> = [];
  const it: CopyingTerminal = { parser: { registerOscHandler: (ident, callback) => void (ident === 52 && handlers.push(callback)) } };
  return { it, handlers };
}

test("a copy soon after a key or a click reaches the clipboard, once", async () => {
  const written: string[] = [];
  let now = 0;
  const copies = new TerminalCopies(async (text) => Boolean(written.push(text)), () => assert.fail("not refused"), () => now);
  const { it, handlers } = terminal();
  copies.take(it);
  copies.take(it);
  assert.equal(handlers.length, 1);
  const copy = (text: string) => handlers[0]!(`c;${base64(text)}`);
  // Nobody touched anything: left to the terminal's own page.
  assert.equal(copy("printed by a file"), false);
  copies.act();
  now = 4_000;
  assert.equal(copy("selected"), true);
  now = 60_000;
  assert.equal(copy("much later"), false);
  assert.equal(handlers[0]!("c;?"), false);
  assert.deepEqual(written, ["selected"]);
});

test("a clipboard the browser keeps closed is said", async () => {
  let said = 0;
  const copies = new TerminalCopies(async () => false, () => (said += 1));
  const { it, handlers } = terminal();
  copies.take(it);
  copies.act();
  assert.equal(handlers[0]!(`c;${base64("x")}`), true);
  await Promise.resolve();
  assert.equal(said, 1);
});
