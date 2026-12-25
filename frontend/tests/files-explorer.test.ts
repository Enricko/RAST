import assert from "node:assert/strict";
import test from "node:test";

import {
  NavHistory,
  dropEffect,
  fileCategory,
  findByPrefix,
  forgetClipboardPaths,
  getClipboard,
  isWithin,
  itemCount,
  moveFocus,
  normalizeTypedPath,
  onClipboardChange,
  pageBefore,
  parseView,
  placeName,
  readPins,
  renameSelectionEnd,
  rootOf,
  serverSortKey,
  setClipboard,
  sortExplorer,
  totalFileBytes,
  typeLabel,
  uniqueName,
  writePins,
} from "../src/apps/files/explorer";
import type { FileEntry, FileRoot } from "../src/core/types";

function entry(name: string, kind: "file" | "dir", size = 0, modifiedAt = 0, folder = "/"): FileEntry {
  return {
    name,
    path: folder === "/" ? `/${name}` : `${folder}/${name}`,
    kind,
    size,
    modifiedAt,
    mime: "",
    readable: true,
    writable: true,
  };
}

const ROOTS: FileRoot[] = [
  { name: "Home", path: "/", kind: "home" },
  { name: "Team", path: "/shared/team", kind: "share", perms: "write" },
  { name: "Server folders", path: "/server", kind: "server" },
];

test("parseView keeps known views and maps the old grid view", () => {
  assert.equal(parseView("large"), "large");
  assert.equal(parseView("list"), "list");
  assert.equal(parseView("grid"), "medium");
  assert.equal(parseView(null), "details");
  assert.equal(parseView("nonsense"), "details");
});

test("typeLabel and fileCategory describe files like Explorer", () => {
  assert.equal(typeLabel({ kind: "dir", name: "Docs" }), "File folder");
  assert.equal(typeLabel({ kind: "file", name: "notes.txt" }), "Text Document");
  assert.equal(typeLabel({ kind: "file", name: "Makefile" }), "File");
  assert.equal(typeLabel({ kind: "file", name: "data.zzq" }), "ZZQ File");
  assert.equal(fileCategory({ kind: "dir", name: "Docs" }), "folder");
  assert.equal(fileCategory({ kind: "file", name: "photo.JPG" }), "image");
});

test("a page that emptied leads to the last one that has something", () => {
  assert.equal(pageBefore(3, 50, 100), 2);
  assert.equal(pageBefore(3, 50, 99), 2);
  assert.equal(pageBefore(5, 50, 60), 2);
  assert.equal(pageBefore(2, 50, 0), 1);
  assert.equal(pageBefore(2, 0, 10), 1);
});

test("sortExplorer puts folders first and sorts each kind", () => {
  const items = [
    entry("b.txt", "file", 30, 3),
    entry("Zeta", "dir", 0, 1),
    entry("a10.txt", "file", 10, 2),
    entry("a2.txt", "file", 20, 5),
    entry("alpha", "dir", 0, 9),
  ];
  assert.deepEqual(
    sortExplorer(items, "name", "asc").map((e) => e.name),
    ["alpha", "Zeta", "a2.txt", "a10.txt", "b.txt"],
  );
  assert.deepEqual(
    sortExplorer(items, "name", "desc").map((e) => e.name),
    ["Zeta", "alpha", "b.txt", "a10.txt", "a2.txt"],
  );
  assert.deepEqual(
    sortExplorer(items, "size", "desc").map((e) => e.name),
    ["alpha", "Zeta", "b.txt", "a2.txt", "a10.txt"],
  );
  assert.deepEqual(
    sortExplorer(items, "modified", "asc").map((e) => e.name),
    ["Zeta", "alpha", "a10.txt", "b.txt", "a2.txt"],
  );
  // The input is left alone.
  assert.equal(items[0]?.name, "b.txt");
  assert.equal(serverSortKey("type"), "name");
  assert.equal(serverSortKey("size"), "size");
});

test("NavHistory goes back and forward, and a new visit drops forward", () => {
  const history = new NavHistory("/");
  assert.equal(history.canGoBack(), false);
  history.visit("/a");
  history.visit("/a/b");
  history.visit("/a/b");
  assert.deepEqual(history.backList(), ["/a", "/"]);
  assert.equal(history.goBack(), "/a");
  assert.equal(history.location, "/a");
  assert.equal(history.canGoForward(), true);
  assert.equal(history.goForward(), "/a/b");
  assert.equal(history.goForward(), null);
  history.goBack();
  history.visit("/c");
  assert.equal(history.canGoForward(), false);
  assert.deepEqual(history.backList(), ["/a", "/"]);
  history.replace("/d");
  assert.equal(history.location, "/d");
  assert.deepEqual(history.backList(), ["/a", "/"]);
});

test("the clipboard is shared, notifies, and forgets removed paths", () => {
  let calls = 0;
  const stop = onClipboardChange(() => {
    calls += 1;
  });
  setClipboard({ mode: "cut", paths: ["/a", "/b"], from: "/" });
  assert.equal(getClipboard()?.paths.length, 2);
  forgetClipboardPaths(["/a"]);
  assert.deepEqual(getClipboard()?.paths, ["/b"]);
  forgetClipboardPaths(["/b"]);
  assert.equal(getClipboard(), null);
  stop();
  setClipboard({ mode: "copy", paths: ["/x"], from: "/" });
  assert.equal(calls, 3);
  setClipboard(null);
});

test("isWithin and rootOf find the location that holds a path", () => {
  assert.equal(isWithin("/a/b", "/a"), true);
  assert.equal(isWithin("/ab", "/a"), false);
  assert.equal(isWithin("/a", "/a"), true);
  assert.equal(isWithin("/anything", "/"), true);
  assert.equal(rootOf("/shared/team/x", ROOTS)?.name, "Team");
  assert.equal(rootOf("/Documents", ROOTS)?.name, "Home");
  assert.equal(placeName("/shared/team", ROOTS), "Team");
  assert.equal(placeName("/", ROOTS), "Home");
  assert.equal(placeName("/shared/team/Reports", ROOTS), "Reports");
});

test("dropEffect moves within a location and copies between locations", () => {
  assert.equal(dropEffect(["/a.txt"], "/Docs", ROOTS), "move");
  assert.equal(dropEffect(["/a.txt"], "/shared/team", ROOTS), "copy");
  assert.equal(dropEffect(["/a.txt"], "/shared/team", ROOTS, { shift: true }), "move");
  assert.equal(dropEffect(["/a.txt"], "/Docs", ROOTS, { ctrl: true }), "copy");
  assert.equal(dropEffect(["/Docs"], "/Docs/inner", ROOTS), null);
  assert.equal(dropEffect(["/Docs"], "/Docs", ROOTS), null);
  assert.equal(dropEffect(["/a.txt"], "/", ROOTS), null);
  assert.equal(dropEffect([], "/Docs", ROOTS), null);
});

test("normalizeTypedPath tidies what was typed in the address bar", () => {
  assert.equal(normalizeTypedPath("/Docs//Work/", "/"), "/Docs/Work");
  assert.equal(normalizeTypedPath("Work", "/Docs"), "/Docs/Work");
  assert.equal(normalizeTypedPath("\\Docs\\Work", "/"), "/Docs/Work");
  assert.equal(normalizeTypedPath("home", "/Docs"), "/");
  assert.equal(normalizeTypedPath("/Docs/../etc", "/"), null);
  assert.equal(normalizeTypedPath("   ", "/"), null);
});

test("uniqueName and renameSelectionEnd behave like Explorer", () => {
  assert.equal(uniqueName("New folder", []), "New folder");
  assert.equal(uniqueName("New folder", ["new folder"]), "New folder (2)");
  assert.equal(uniqueName("New folder", ["New folder", "New folder (2)"]), "New folder (3)");
  assert.equal(renameSelectionEnd("report.final.pdf", false), 12);
  assert.equal(renameSelectionEnd(".env", false), 4);
  assert.equal(renameSelectionEnd("archive.d", true), 9);
});

test("moveFocus steps through rows and columns and stays in range", () => {
  assert.equal(moveFocus(-1, 5, "ArrowDown", 1), 0);
  assert.equal(moveFocus(0, 5, "ArrowDown", 1), 1);
  assert.equal(moveFocus(4, 5, "ArrowDown", 1), 4);
  assert.equal(moveFocus(1, 10, "ArrowDown", 4), 5);
  assert.equal(moveFocus(1, 10, "ArrowRight", 4), 2);
  assert.equal(moveFocus(1, 10, "ArrowRight", 1), 1);
  assert.equal(moveFocus(3, 10, "Home", 4), 0);
  assert.equal(moveFocus(3, 10, "End", 4), 9);
  assert.equal(moveFocus(0, 50, "PageDown", 1, 10), 10);
  assert.equal(moveFocus(2, 0, "ArrowDown", 1), -1);
});

test("findByPrefix cycles single letters and keeps longer prefixes", () => {
  const names = ["apple", "Banana", "avocado", "berry"];
  assert.equal(findByPrefix(names, "a", -1), 0);
  assert.equal(findByPrefix(names, "a", 0), 2);
  assert.equal(findByPrefix(names, "a", 2), 0);
  assert.equal(findByPrefix(names, "b", 0), 1);
  assert.equal(findByPrefix(names, "be", 1), 3);
  assert.equal(findByPrefix(names, "av", 2), 2);
  assert.equal(findByPrefix(names, "z", 0), -1);
});

test("Quick access pins are kept per account and cleaned on read", () => {
  const data = new Map<string, string>();
  const storage = {
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => void data.set(key, value),
  };
  writePins(7, ["/Docs", "/Docs", "/Photos"], storage);
  assert.deepEqual(readPins(7, storage), ["/Docs", "/Photos"]);
  assert.deepEqual(readPins(8, storage), []);
  data.set("rast.files.quickAccess.9", JSON.stringify(["/ok", 5, "relative", null]));
  assert.deepEqual(readPins(9, storage), ["/ok"]);
  data.set("rast.files.quickAccess.10", "{not json");
  assert.deepEqual(readPins(10, storage), []);
});

test("totals for the status bar", () => {
  assert.equal(totalFileBytes([entry("a", "file", 10), entry("b", "dir", 999), entry("c", "file", 5)]), 15);
  assert.equal(itemCount(1), "1 item");
  assert.equal(itemCount(3), "3 items");
});
