// Terminal app (apps/terminal): messages, shell lists, tab names, reconnects.
import assert from "node:assert/strict";
import test from "node:test";

import { countText, findAll, nearest, step, type FindBuffer, type FindRow } from "../src/apps/terminal/find";
import { shortcutFor } from "../src/apps/terminal/prefs";
import { isBusy, keySequence, parseNames, parseShellList, parseShellMessage, reconnectDelay, sandboxSummary, shellSocketUrl, tabLabel, withCtrl } from "../src/apps/terminal/shell";

const shell = { id: "0123456789abcdef", number: 2, createdAt: 1, attached: false, program: "htop" };

test("the socket is on the page's own host", () => {
  assert.equal(shellSocketUrl({ protocol: "https:", host: "desktop.example.com" }), "wss://desktop.example.com/api/terminal/ws");
  assert.equal(shellSocketUrl({ protocol: "http:", host: "127.0.0.1:8720" }), "ws://127.0.0.1:8720/api/terminal/ws");
});

test("server messages are parsed strictly", () => {
  assert.deepEqual(parseShellMessage(JSON.stringify({ type: "ready", session: shell, created: true })), { type: "ready", session: shell, created: true });
  assert.deepEqual(parseShellMessage('{"type":"exit","code":3}'), { type: "exit", code: 3 });
  assert.deepEqual(parseShellMessage('{"type":"exit"}'), { type: "exit", code: null });
  assert.deepEqual(parseShellMessage('{"type":"detached"}'), { type: "detached" });
  assert.deepEqual(parseShellMessage('{"type":"error"}'), { type: "error", message: "The terminal is not available." });
  for (const bad of ["", "nope", "[]", '{"type":"exec"}', JSON.stringify({ type: "ready", session: { ...shell, id: "../x" } })]) {
    assert.equal(parseShellMessage(bad), null, bad);
  }
});

test("only valid shells are listed", () => {
  assert.deepEqual(parseShellList([shell, { id: "short" }, null, "x"]), [shell]);
  assert.deepEqual(parseShellList(undefined), []);
});

test("tabs name the program that is running", () => {
  assert.equal(tabLabel({ number: 1, program: "bash" }), "1");
  assert.equal(tabLabel({ number: 2, program: "htop" }), "2 · htop");
  assert.equal(tabLabel({ number: 3, program: "" }), "3");
  assert.equal(isBusy("vim"), true);
  assert.equal(isBusy("zsh"), false);
});

test("reconnects back off, to every 15 seconds for as long as it takes", () => {
  assert.deepEqual([0, 1, 2, 3, 4, 9, 5000].map(reconnectDelay), [1000, 2000, 4000, 8000, 15000, 15000, 15000]);
});

test("a shell keeps the name it was given", () => {
  assert.equal(tabLabel({ number: 2, program: "bash" }, "Build"), "Build");
  assert.equal(tabLabel({ number: 2, program: "cargo" }, "Build"), "Build · cargo");
  assert.deepEqual(parseNames({ [shell.id]: "  Build ", "0123456789abcdee": 5, short: "x", "0123456789abcded": " " }), { [shell.id]: "Build" });
  assert.deepEqual(parseNames("x"), {});
});

test("the key row types what the program expects", () => {
  assert.equal(keySequence("up", false), "\x1b[A");
  assert.equal(keySequence("up", true), "\x1bOA", "vim and less ask for these");
  assert.equal(keySequence("tab", true), "\t");
  assert.equal(withCtrl("c"), "\x03");
  assert.equal(withCtrl("["), "\x1b");
  assert.equal(withCtrl(" "), "\0");
  assert.equal(withCtrl("5"), "5");
  assert.equal(withCtrl("ls\r"), "ls\r", "a paste stays whole");
});

/** Rows of a screen `cols` wide; a row that begins with ">" goes on from the one above. */
function screenOf(cols: number, rows: string[]): FindBuffer {
  const cells = (text: string) => [...text].flatMap((char) => (/[\u1100-\uffdc]/.test(char) ? [{ char, width: 2 }, { char: "", width: 0 }] : [{ char, width: 1 }]));
  const lines: FindRow[] = rows.map((raw) => {
    const isWrapped = raw.startsWith(">");
    const row = cells(isWrapped ? raw.slice(1) : raw);
    while (row.length < cols) row.push({ char: "", width: 1 });
    return {
      isWrapped,
      translateToString: () => row.filter((cell) => cell.width).map((cell) => cell.char || " ").join(""),
      getCell: (x) => (row[x] ? { getChars: () => row[x]!.char, getWidth: () => row[x]!.width } : undefined),
    };
  });
  return { length: lines.length, getLine: (row) => lines[row] };
}

test("text is found wherever it was printed", () => {
  const screen = screenOf(10, ["error: one", "ok", "an ERROR", "xx long er", ">ror here"]);
  assert.deepEqual(findAll(screen, 10, "error"), [
    { row: 0, col: 0, length: 5 },
    { row: 2, col: 3, length: 5 },
    { row: 3, col: 8, length: 5 },
  ]);
  assert.deepEqual(findAll(screen, 10, "here"), [{ row: 4, col: 4, length: 4 }]);
  assert.deepEqual(findAll(screen, 10, ""), []);
  assert.deepEqual(findAll(screenOf(10, ["漢字 done"]), 10, "done"), [{ row: 0, col: 5, length: 4 }], "wide letters take two cells");
  assert.deepEqual(findAll(screenOf(10, ["0123456789", ">abc"]), 10, "6789"), [{ row: 0, col: 6, length: 4 }], "a match that ends with the row");
});

test("the finder begins at what is seen and walks up", () => {
  const matches = [1, 5, 9].map((row) => ({ row, col: 0, length: 1 }));
  assert.equal(nearest(matches, 6), 1);
  assert.equal(nearest(matches, 0), 0);
  assert.equal(nearest([], 3), -1);
  assert.equal(step(0, 3, -1), 2);
  assert.equal(countText(2, 3), "1 of 3");
  assert.equal(countText(-1, 0), "Not found");
});

test("Ctrl+Shift+F and Cmd+F open the finder, Ctrl+F stays the shell's", () => {
  const key = { type: "keydown", ctrlKey: false, metaKey: false, shiftKey: false, altKey: false, code: "KeyF", key: "f" };
  assert.equal(shortcutFor({ ...key, ctrlKey: true, shiftKey: true }), "find");
  assert.equal(shortcutFor({ ...key, metaKey: true }), "find");
  assert.equal(shortcutFor({ ...key, ctrlKey: true }), null);
});

test("a sandbox badge says what the sandbox allows", () => {
  assert.equal(sandboxSummary({ memoryMb: 1024, cpus: "2", network: false }), "Your own sandbox: only your home folder, no network, 1 GB memory, 2 CPUs");
  assert.equal(sandboxSummary({ memoryMb: 512, cpus: "1" }), "Your own sandbox: only your home folder, 512 MB memory, 1 CPU");
  assert.equal(sandboxSummary(undefined), "Your own sandbox: only your home folder");
});
