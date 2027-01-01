import assert from "node:assert/strict";
import test from "node:test";

import {
  codePath,
  keptName,
  numbered,
  pasteKey,
  prefersFiles,
  rastPathsOf,
  readClipboard,
  shellQuote,
  typedPaths,
} from "../src/core/terminal-paste";

const at = new Date(2026, 11, 18, 9, 5, 7);

test("files from the computer are kept under a time and a shell-safe name", () => {
  assert.equal(keptName("image.png", "image/png", at), "20261218-090507-image.png");
  assert.equal(keptName("Q4 report (final).pdf", "application/pdf", at), "20261218-090507-Q4-report-final.pdf");
  assert.equal(keptName("Café ünïcode.txt", "text/plain", at), "20261218-090507-Cafe-unicode.txt");
  assert.equal(keptName("截图.png", "image/png", at), "20261218-090507-file.png");
  assert.equal(keptName("", "image/png", at), "20261218-090507-file.png");
  assert.equal(keptName("../../etc/passwd", "", at), "20261218-090507-etc-passwd");
  assert.equal(keptName(".bashrc", "", at), "20261218-090507-bashrc");
  assert.equal(keptName("clipboard", "image/jpeg", at), "20261218-090507-clipboard.jpg");
  assert.match(keptName(`${"x".repeat(200)}.png`, "image/png", at), /^20261218-090507-x{80}\.png$/);
});

test("a second file of the same name gets a number", () => {
  assert.equal(numbered("20261218-090507-image.png", 2), "20261218-090507-image-2.png");
  assert.equal(numbered("notes", 3), "notes-3");
});

test("paths are typed with a backslash before what a shell treats specially", () => {
  assert.equal(shellQuote("/home/alice/a.png"), "/home/alice/a.png");
  assert.equal(shellQuote("/shared/Team files/it's (1).txt"), "/shared/Team\\ files/it\\'s\\ \\(1\\).txt");
  assert.equal(shellQuote("/a/$HOME;`x`&|*?~!"), "/a/\\$HOME\\;\\`x\\`\\&\\|\\*\\?\\~\\!");
  assert.equal(shellQuote("/a/b\nc"), null);
  assert.equal(shellQuote(""), null);
  assert.equal(typedPaths(["/a b", "/c", "/bad\u0007"]), "/a\\ b /c ");
  assert.equal(typedPaths([]), "");
});

test("VS Code finds the home folder at /home/<name> and shared folders at /shared", () => {
  assert.equal(codePath("/notes.txt", "Alice"), "/home/alice/notes.txt");
  assert.equal(codePath("/", "alice"), "/home/alice");
  assert.equal(codePath("/.cache/rast-paste/x.png", "admin"), "/home/admin/.cache/rast-paste/x.png");
  assert.equal(codePath("/shared/Team files/a.txt", "alice"), "/shared/Team files/a.txt");
  assert.equal(codePath("/shared", "alice"), null);
  assert.equal(codePath("/server/etc/hosts", "alice"), null);
  assert.equal(codePath("/a/../../etc", "alice"), null);
});

function key(mods: { ctrl?: boolean; shift?: boolean; meta?: boolean; alt?: boolean; key?: string; code?: string; type?: string } = {}) {
  return {
    type: mods.type ?? "keydown",
    ctrlKey: mods.ctrl ?? false,
    metaKey: mods.meta ?? false,
    shiftKey: mods.shift ?? false,
    altKey: mods.alt ?? false,
    code: mods.code ?? "KeyV",
    key: mods.key ?? "v",
  };
}

test("which keys paste, and where plain Ctrl+V is the program's", () => {
  // Linux and the like: Ctrl+Shift+V and Shift+Insert paste, Ctrl+V is ^V's.
  assert.equal(pasteKey(key({ ctrl: true, shift: true }), "other"), "paste");
  assert.equal(pasteKey(key({ ctrl: true }), "other"), "ctrl-v");
  assert.equal(pasteKey(key({ ctrl: true }), "other", true), "ctrl-v");
  assert.equal(pasteKey(key({ shift: true, key: "Insert", code: "Insert" }), "other"), "paste");
  // Windows: Ctrl+V is VS Code's paste key, the Terminal's ^V.
  assert.equal(pasteKey(key({ ctrl: true }), "windows", true), "paste");
  assert.equal(pasteKey(key({ ctrl: true }), "windows"), "ctrl-v");
  // Mac: Cmd+V pastes, Ctrl+V is ^V's (or a picture's).
  assert.equal(pasteKey(key({ meta: true }), "mac"), "paste");
  assert.equal(pasteKey(key({ ctrl: true }), "mac"), "ctrl-v");
  assert.equal(pasteKey(key({ ctrl: true, shift: true }), "mac"), null);
  // Others are not about pasting.
  assert.equal(pasteKey(key({}), "other"), null);
  assert.equal(pasteKey(key({ ctrl: true, alt: true }), "other"), null);
  assert.equal(pasteKey(key({ ctrl: true, code: "KeyC", key: "c" }), "other"), null);
  assert.equal(pasteKey(key({ ctrl: true, type: "keyup" }), "other"), null);
  assert.equal(pasteKey(key({ meta: true }), "other"), null);
});

const file = (name: string, type: string) => ({ name, type });

test("a paste is about its files unless it is text with a picture of it", () => {
  assert.equal(prefersFiles([], "text"), false);
  assert.equal(prefersFiles([file("image.png", "image/png")], ""), true);
  // A table copied from a spreadsheet: text and a picture of it.
  assert.equal(prefersFiles([file("image.png", "image/png")], "a\tb\n1\t2"), false);
  // Files copied in Finder or Explorer come with their names.
  assert.equal(prefersFiles([file("shot.png", "image/png")], "shot.png"), true);
  assert.equal(prefersFiles([file("shot.png", "image/png")], "/Users/me/Desktop/shot.png"), true);
  assert.equal(prefersFiles([file("a.pdf", "application/pdf")], "anything"), true);
});

test("File Station drags give their absolute paths only", () => {
  const data = (value: string) => ({ getData: (type: string) => (type === "application/x-rast-files" ? value : "") });
  assert.deepEqual(rastPathsOf(data(JSON.stringify(["/a.txt", "relative", 3, "/shared/T/b"]))), ["/a.txt", "/shared/T/b"]);
  assert.deepEqual(rastPathsOf(data("not json")), []);
  assert.deepEqual(rastPathsOf(data("")), []);
  assert.deepEqual(rastPathsOf(null), []);
});

test("the clipboard is asked for once: pictures, or the text beside them", async () => {
  let asked = 0;
  const item = (parts: Record<string, string>) => ({ types: Object.keys(parts), getType: async (type: string) => new Blob([parts[type] ?? ""], { type }) });
  const read = async (...items: unknown[]) => {
    const clipboard = { read: async () => ((asked += 1), items as ClipboardItems), readText: async () => ((asked += 1), "asked twice") };
    const { pictures, text, closed } = await readClipboard(clipboard);
    return [pictures.map((one) => one.name), text, closed];
  };
  assert.deepEqual(await read(item({ "image/png": "x" }), item({ "image/jpeg": "y" })), [["image.png", "image.jpg"], "", false]);
  assert.deepEqual(await read(item({ "text/plain": "a\tb", "image/png": "x" })), [[], "a\tb", false]);
  assert.deepEqual(await read(item({ "text/plain": "words" })), [[], "words", false]);
  assert.deepEqual(await read(), [[], "", false]);
  assert.equal(asked, 4);
  const refused = async () => Promise.reject(new DOMException("no", "NotAllowedError"));
  assert.deepEqual(await readClipboard({ read: refused, readText: async () => "never" }), { pictures: [], text: "", closed: true });
  // An older browser gives text only; a page without HTTPS nothing.
  assert.deepEqual(await readClipboard({ readText: async () => "words" }), { pictures: [], text: "words", closed: false });
  assert.deepEqual(await readClipboard(undefined), { pictures: [], text: "", closed: true });
});
