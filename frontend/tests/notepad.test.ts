import assert from "node:assert/strict";
import test from "node:test";

import {
  askAbout,
  BOM,
  characterCount,
  countMatches,
  detectEol,
  detectIndent,
  fileText,
  findMatch,
  indentText,
  lineAndColumn,
  lineCount,
  lineStart,
  loadText,
  marksOf,
  MAX_COUNTED,
  MAX_PLACE_BYTES,
  nextUntitled,
  parentOf,
  placeHas,
  placeWithin,
  readPlace,
  replaceEvery,
  searchFor,
  tabKey,
  tabMark,
  untitledName,
} from "../src/apps/notepad/text";
import { maybeText, NOTEPAD_OPENS, recentTexts } from "../src/apps/notepad/kinds";
import { mainOpener, openersFor } from "../src/apps/files/types";
import type { AppDefinition } from "../src/core/app";
import type { FileEntry } from "../src/core/types";

test("line endings are found, shown as \\n and written back as they were", () => {
  assert.equal(detectEol("a\r\nb\r\nc"), "crlf");
  assert.equal(detectEol("a\nb\nc"), "lf");
  assert.equal(detectEol("a\rb\rc"), "cr");
  assert.equal(detectEol("one line"), "lf");
  // Mostly CRLF with a stray LF stays CRLF.
  assert.equal(detectEol("a\r\nb\r\nc\nd\r\n"), "crlf");

  const windows = loadText(`${BOM}first\r\nsecond\r\n`);
  assert.deepEqual(windows, { text: "first\nsecond\n", eol: "crlf", bom: true, lossy: false });
  assert.equal(fileText(windows.text, windows.eol, windows.bom), `${BOM}first\r\nsecond\r\n`);
  assert.equal(fileText("a\nb", "cr", false), "a\rb");
  assert.equal(loadText("caf\uFFFD").lossy, true);
});

test("the caret's line and column count characters, not UTF-16 units", () => {
  const text = "ab\n😀x\n";
  assert.deepEqual(lineAndColumn(text, 0), { line: 1, column: 1 });
  assert.deepEqual(lineAndColumn(text, 2), { line: 1, column: 3 });
  assert.deepEqual(lineAndColumn(text, 3), { line: 2, column: 1 });
  // After the emoji (two units): column 2.
  assert.deepEqual(lineAndColumn(text, 5), { line: 2, column: 2 });
  assert.deepEqual(lineAndColumn(text, 99), { line: 3, column: 1 });
  assert.equal(lineCount(""), 1);
  assert.equal(lineCount(text), 3);
  assert.equal(lineStart(text, 2), 3);
  assert.equal(lineStart(text, 50), 7, "past the end: the last line");
  assert.equal(characterCount(text), 6);
});

test("Tab follows the file's own indentation", () => {
  assert.deepEqual(detectIndent("a:\n  b:\n    c: 1\n", "x.yaml"), { tabs: false, size: 2 });
  assert.deepEqual(detectIndent("", "config.yml"), { tabs: false, size: 2 });
  assert.deepEqual(detectIndent("all:\n\tcc main.c\n", "Makefile"), { tabs: true, size: 8 });
  assert.deepEqual(detectIndent("def f():\n    return 1\n", "f.py"), { tabs: false, size: 4 });
  assert.deepEqual(detectIndent("", "f.py"), { tabs: false, size: 4 });
  assert.deepEqual(detectIndent("{\n\t\"a\": 1\n}\n", "x.json"), { tabs: true, size: 4 });
  assert.deepEqual(detectIndent("server {\n    listen 80;\n    location / {\n        root /srv;\n    }\n}\n", "site.conf"), { tabs: false, size: 4 });
  // A comment block's " * " lines are not an indent.
  assert.deepEqual(detectIndent("/**\n * note\n */\nint x;\n", "a.c"), { tabs: true, size: 4 });
  assert.deepEqual(detectIndent("notes\n", "notes.txt"), { tabs: true, size: 4 });

  assert.equal(indentText({ tabs: true, size: 4 }, 3), "\t");
  assert.equal(indentText({ tabs: false, size: 4 }, 1), "    ");
  assert.equal(indentText({ tabs: false, size: 4 }, 3), "  ", "to the next stop");
  assert.equal(indentText({ tabs: false, size: 2 }, 2), " ");
});

test("find goes forward, backward and round the end", () => {
  const text = "cat Cat concat cat";
  const any = searchFor("cat", { matchCase: false, wholeWord: false })!;
  assert.deepEqual(findMatch(text, any, 0, false, true), { start: 0, end: 3 });
  assert.deepEqual(findMatch(text, any, 1, false, true), { start: 4, end: 7 });
  assert.deepEqual(findMatch(text, any, 16, false, true), { start: 0, end: 3 }, "wraps");
  assert.equal(findMatch(text, any, 16, false, false), null);
  assert.deepEqual(findMatch(text, any, 4, true, true), { start: 0, end: 3 });
  assert.deepEqual(findMatch(text, any, 0, true, true), { start: 15, end: 18 }, "wraps backwards");
  assert.equal(findMatch(text, any, 0, true, false), null);

  const cased = searchFor("cat", { matchCase: true, wholeWord: false })!;
  assert.equal(countMatches(text, cased, null).total, 3);
  const words = searchFor("cat", { matchCase: false, wholeWord: true })!;
  assert.deepEqual(countMatches(text, words, 4), { total: 3, index: 2, capped: false });
  assert.equal(searchFor("", { matchCase: false, wholeWord: false }), null);

  // What people type is looked for as it is, regular expression signs too.
  const signs = searchFor("a.b-(c)/[d]", { matchCase: true, wholeWord: false })!;
  assert.deepEqual(findMatch("xa.b-(c)/[d]", signs, 0, false, false), { start: 1, end: 12 });
  assert.equal(countMatches("aXb", searchFor("a.b", { matchCase: true, wholeWord: false })!, null).total, 0);
  // Whole words know letters beyond ASCII.
  assert.equal(countMatches("café cafés", searchFor("café", { matchCase: false, wholeWord: true })!, null).total, 1);
});

test("counting stops at its cap and replacing takes the words literally", () => {
  const many = "x".repeat(MAX_COUNTED + 5);
  const x = searchFor("x", { matchCase: true, wholeWord: false })!;
  assert.deepEqual(countMatches(many, x, null), { total: MAX_COUNTED, index: 0, capped: true });

  const dollars = replaceEvery("a-a-a", searchFor("a", { matchCase: true, wholeWord: false })!, "$&$1");
  assert.deepEqual(dollars, { text: "$&$1-$&$1-$&$1", count: 3 });
  assert.equal(replaceEvery("abc", searchFor("z", { matchCase: true, wholeWord: false })!, "y").count, 0);
});

test("new documents are numbered as in Windows Notepad", () => {
  assert.equal(nextUntitled([]), 1);
  assert.equal(nextUntitled([1, 2, 4]), 3);
  assert.equal(untitledName(1), "Untitled");
  assert.equal(untitledName(3), "Untitled 3");
  assert.equal(parentOf("/notes/todo.txt"), "/notes");
  assert.equal(parentOf("/todo.txt"), "/");
});

test("the window keeps its tabs within the desktop's limit, the one in view first", () => {
  const tabs = Array.from({ length: 80 }, (_, i) => ({ path: `/projects/some-long-folder-name/file-${i}.txt` }));
  const place = placeWithin(tabs, 70);
  assert.ok(new TextEncoder().encode(JSON.stringify(place)).length <= MAX_PLACE_BYTES);
  assert.ok(place.tabs!.length < 80);
  assert.deepEqual(place.tabs![place.active!], { path: "/projects/some-long-folder-name/file-70.txt" });
  assert.deepEqual(place.tabs![0], tabs[0], "the first tabs stay");
  // Those that did not fit have a mark: another page sees which of its own are still open.
  const back = readPlace(JSON.parse(JSON.stringify(place)));
  assert.deepEqual(back, place);
  for (const tab of tabs) assert.equal(placeHas(back, tabKey(tab)), true, tab.path);
  assert.equal(placeHas(back, "f:/projects/some-long-folder-name/file-80.txt"), false);
  assert.equal(marksOf(back)?.length, 80 - place.tabs!.length);
  assert.deepEqual(placeWithin([{ path: "/a" }, { draft: "d-1" }], 1), { tabs: [{ path: "/a" }, { draft: "d-1" }], active: 1 });
  const long = { path: `/${"x".repeat(4000)}` };
  assert.deepEqual(placeWithin([long], 0), { tabs: [], more: tabMark(tabKey(long)), active: 0 });
});

test("a list of tabs that only another page knows by name goes on with their marks", () => {
  const away = [tabMark("f:/only/there.txt"), tabMark("n:d-7")];
  const place = placeWithin([{ path: "/a" }], 0, away);
  assert.deepEqual(marksOf(place), away);
  assert.deepEqual([placeHas(place, "f:/only/there.txt"), placeHas(place, "f:/a"), placeHas(place, "f:/closed.txt")], [true, true, false]);
  // Too many of them, or a page that does not know: nothing is said about the rest.
  const many = placeWithin([{ path: "/a" }], 0, Array.from({ length: 151 }, (_, i) => tabMark(`n:${i}`)));
  for (const cut of [many, placeWithin([{ path: "/a" }], 0, null)]) {
    assert.deepEqual([cut.more, marksOf(cut), placeHas(cut, "f:/a"), placeHas(cut, "f:/b")], [true, null, true, null]);
    assert.equal(readPlace(cut).more, true);
  }
  // Marks keep their length, and nothing else is read as marks.
  assert.deepEqual([tabMark("f:/a").length, tabMark("").length], [6, 6]);
  for (const more of [7, "", "ABCDEF", "a b", "x".repeat(6_000)]) assert.equal(readPlace({ tabs: [], more }).more, undefined);
});

test("only what Notepad knows is read back from a window's place", () => {
  assert.deepEqual(readPlace(null), {});
  assert.deepEqual(readPlace({ path: "/a.txt", line: 12 }), { path: "/a.txt", line: 12 });
  assert.deepEqual(readPlace({ path: "", line: -2 }), {});
  assert.deepEqual(readPlace({ back: { draft: "d-1", n: 2 } }), { back: { draft: "d-1", n: 2 } });
  assert.deepEqual(readPlace({ back: { draft: "../bad" } }), {});
  assert.deepEqual(
    readPlace({ tabs: [{ path: "/a" }, { draft: "ok-1" }, { draft: "../bad" }, 7, { path: 3 }], active: 1, extra: true }),
    { tabs: [{ path: "/a" }, { draft: "ok-1" }], active: 1 },
  );
});

test("RAST AI gets the file, or the selected lines as a code block", () => {
  assert.equal(askAbout("/etc/hosts"), "About my file /etc/hosts: ");
  assert.equal(
    askAbout("/srv/app.py", { text: "print('hi')\n", from: 3, to: 3 }),
    "About line 3 of my file /srv/app.py:\n```py\nprint('hi')\n```\n\n",
  );
  assert.equal(
    askAbout("/var/log/syslog.log", { text: "a\nb", from: 1, to: 2 }),
    "About lines 1–2 of my file /var/log/syslog.log:\n```\na\nb\n```\n\n",
  );
  assert.equal(askAbout(null, { text: "draft", from: 1, to: 1 }), "About line 1 of my unsaved document:\n```\ndraft\n```\n\n");
  assert.equal(askAbout(null), "");
  assert.ok(askAbout("/a.md", { text: "x".repeat(20), from: 1, to: 1 }, 5).includes("xxxxx\n…"));
});

test("files of no known kind may be text; archives, pictures and binaries are not", () => {
  for (const name of ["hosts", "Dockerfile", ".env", "LICENSE", "nginx.conf.bak", "app.service", "notes.weird"]) {
    assert.equal(maybeText(name, "application/octet-stream"), true, name);
  }
  for (const name of ["backup.tar", "photo.jpeg", "song.mp3", "report.docx", "data.sqlite", "app.exe", "font.woff2"]) {
    assert.equal(maybeText(name, "application/octet-stream"), false, name);
  }
  assert.equal(maybeText("noext", "image/png"), false);
  assert.equal(maybeText("bundle", "application/zip"), false);
  assert.ok(NOTEPAD_OPENS.includes("text") && NOTEPAD_OPENS.includes(".log"));
});

test("text opens in Notepad first; pictures and PDFs keep the preview", () => {
  const app = (id: string, opens: string[]): AppDefinition => ({ id, name: id, icon: "file", description: "", opens, mount: () => undefined });
  const notepad = app("notepad", NOTEPAD_OPENS);
  const vscode = app("vscode", ["text", ".php"]);
  const pdfcraft = app("pdfcraft", [".pdf"]);
  const drawio = app("drawio", [".drawio"]);
  const apps = [notepad, vscode, pdfcraft, drawio];
  const file = (name: string, mime: string): FileEntry => ({ name, path: `/${name}`, kind: "file", size: 1, modifiedAt: 0, mime, readable: true, writable: true });

  assert.deepEqual(openersFor(apps, file("notes.txt", "text/plain")).map((a) => a.id), ["notepad", "vscode"]);
  assert.equal(mainOpener(apps, file("notes.txt", "text/plain"))?.id, "notepad");
  assert.equal(mainOpener(apps, file("hosts", "application/octet-stream"))?.id, "notepad", "no extension");
  // An app named for the extension comes before Notepad's catch-all.
  assert.deepEqual(openersFor(apps, file("chart.drawio", "application/octet-stream")).map((a) => a.id), ["drawio", "notepad"]);
  assert.equal(mainOpener(apps, file("doc.pdf", "application/pdf")), undefined, "the preview");
  assert.equal(mainOpener(apps, file("pic.png", "image/png")), undefined, "the preview");
  assert.deepEqual(openersFor(apps, file("archive.zip", "application/zip")), []);
  assert.deepEqual(openersFor(apps, file("README", "")).map((a) => a.id), ["notepad"]);
  assert.deepEqual(openersFor(apps, { ...file("dir", ""), kind: "dir" }), []);
});

test("Open recent lists texts only, newest first, as many as a look takes in", () => {
  const file = (name: string, mime = "text/plain", kind = "file") => ({ name, mime, kind });
  const files = [file("notes.txt"), file("photo.jpg", "image/jpeg"), file("report.pdf", "application/pdf"), file("Dockerfile", "application/octet-stream"), file("src", "", "dir")];
  assert.deepEqual(recentTexts(files).map((one) => one.name), ["notes.txt", "Dockerfile"]);
  assert.equal(recentTexts(Array.from({ length: 40 }, (_, n) => file(`${n}.md`))).length, 12);
});
