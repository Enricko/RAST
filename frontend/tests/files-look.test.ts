import assert from "node:assert/strict";
import test from "node:test";

import { columnPaths } from "../src/apps/files/columns";
import { EXPLORER_VIEWS, parseView, pickView, sameEntries } from "../src/apps/files/explorer";
import { isTagColor, readTags, wouldTag } from "../src/apps/files/marks";
import { isPlace, matchTabs, newTab, savedTabs } from "../src/apps/files/tabs";
import { clearUndo, inTurn, lastUndo, pushUndo, stepOfJob, takeUndo, undoLabel, waysBack } from "../src/apps/files/undo";
import { dragDownload, stopsDrags } from "../src/apps/files/drag-out";
import { refusal } from "../src/shell/file-bridge";
import type { FileEntry, FileRoot } from "../src/core/types";

const roots: FileRoot[] = [
  { name: "Home", path: "/", kind: "home" },
  { name: "team", path: "/shared/team", kind: "share", perms: "write" },
];

test("undo takes the last change first, and forgets the oldest", () => {
  clearUndo();
  assert.equal(takeUndo(), undefined);
  assert.equal(undoLabel(lastUndo()), "Undo");
  for (let n = 0; n < 35; n += 1) pushUndo({ kind: "create", path: `/${n}` });
  assert.deepEqual(takeUndo(), { kind: "create", path: "/34" });
  pushUndo({ kind: "rename", from: "/a", to: "/b" });
  assert.equal(undoLabel(lastUndo()), "Undo rename");
  let left = 0;
  while (takeUndo()) left += 1;
  assert.equal(left, 30);
});

test("a job leaves a step only for what can be taken back whole", () => {
  assert.deepEqual(stepOfJob("delete", { deleted: 2, trash: ["a", "b"] }), { kind: "delete", ids: ["a", "b"] });
  // Server folders skip the recycle bin.
  assert.equal(stepOfJob("delete", { deleted: 2 }), null);
  assert.deepEqual(stepOfJob("copy", { undo: true, items: ["/b/x"] }), { kind: "copy", paths: ["/b/x"] });
  const items = [{ from: "/a/x", to: "/b/x" }];
  assert.deepEqual(stepOfJob("move", { undo: true, items }), { kind: "move", items });
  // A folder that took another one in, links that stayed behind, an older server.
  assert.equal(stepOfJob("move", { undo: false, items }), null);
  assert.equal(stepOfJob("move", { undo: true, items, skipped: 1 }), null);
  for (const nothing of [null, {}, { undo: true }, { undo: true, items: [{ from: 1 }] }]) {
    assert.equal(stepOfJob("move", nothing), null);
  }
});

test("moves go back to each folder they came from, under their own names", () => {
  assert.deepEqual(
    waysBack([
      { from: "/a/x.txt", to: "/c/x.txt" },
      { from: "/b/x.txt", to: "/c/x (2).txt" },
      { from: "/a/y.txt", to: "/c/y.txt" },
    ]),
    [
      { dest: "/a", paths: ["/c/x.txt", "/c/y.txt"], rename: [] },
      { dest: "/b", paths: ["/c/x (2).txt"], rename: [{ path: "/b/x (2).txt", name: "x.txt" }] },
    ],
  );
});

test("tabs come back from what a window saved", () => {
  assert.deepEqual(savedTabs({ path: "/", tabs: ["/", "trash:", "tag:red"], tab: 2 }), { places: ["/", "trash:", "tag:red"], open: 2 });
  assert.deepEqual(savedTabs({ tabs: ["/", "/a"], tab: 7 }), { places: ["/", "/a"], open: 0 });
  for (const nothing of [null, {}, { tabs: ["/"] }, { tabs: ["/", 5] }, { tabs: ["/", "/a/../b"] }, { tabs: "x" }]) {
    assert.equal(savedTabs(nothing), null, JSON.stringify(nothing));
  }
  for (const place of ["/a", "quick:", "tag:gray"]) assert.ok(isPlace(place), place);
  for (const place of ["", "a", "tag:pink", "javascript:", `/${"x".repeat(3000)}`]) assert.ok(!isPlace(place), place);
});

test("tags are read as they are known, and one click brings items in line", () => {
  const tags = readTags({ tags: { "/a": ["red", "pink"], "/b": ["pink"], "/c": "red", "/d": ["blue"] } });
  assert.deepEqual([...tags], [["/a", ["red"]], ["/d", ["blue"]]]);
  assert.ok(isTagColor("gray") && !isTagColor("pink"));
  assert.equal(readTags(null).size, 0);
  // Some have it: all get it. All have it: it comes off.
  assert.equal(wouldTag(tags, ["/a", "/d"], "red"), true);
  assert.equal(wouldTag(tags, ["/a"], "red"), false);
});

test("the column view starts at the location's top", () => {
  assert.deepEqual(columnPaths("/", roots), ["/"]);
  assert.deepEqual(columnPaths("/a/b", roots), ["/", "/a", "/a/b"]);
  assert.deepEqual(columnPaths("/shared/team", roots), ["/shared/team"]);
  assert.deepEqual(columnPaths("/shared/team/x", roots), ["/shared/team", "/shared/team/x"]);
});

test("a file dialog keeps to lists and icons", () => {
  assert.equal(parseView("gallery"), "gallery");
  assert.equal(parseView("grid"), "medium");
  assert.deepEqual(
    EXPLORER_VIEWS.map((view) => pickView(view.id)),
    ["large", "medium", "list", "details", "details", "details"],
  );
});

test("a list that came again counts as new only when something in it changed", () => {
  const file = (name: string, size = 1): FileEntry => ({ name, path: `/${name}`, kind: "file", size, modifiedAt: 5, mime: "", readable: true, writable: true });
  assert.ok(sameEntries([file("a"), file("b")], [file("b"), file("a")]));
  assert.ok(!sameEntries([file("a")], [file("a", 2)]));
  assert.ok(!sameEntries([file("a")], [file("a"), file("b")]));
  assert.ok(!sameEntries([file("a")], [{ ...file("a"), writable: false }]));
});

test("tabs that changed on another device keep their way back here", () => {
  const [a, b] = [newTab<null>("/a"), newTab<null>("/b")];
  a.history.visit("/a/in");
  // The open tab went on: it is the same tab still.
  const on = matchTabs([a, b], a, ["/a/in/deeper", "/b"], 0);
  assert.ok(on.went && on.tabs[0] === a && on.tabs[1] === b);
  // Another tab opened there.
  const more = matchTabs([a, b], a, ["/a/in", "/b", "/c"], 2);
  assert.ok(!more.went);
  assert.deepEqual([more.tabs[0] === a, more.tabs[1] === b, more.tabs[2]?.history.location], [true, true, "/c"]);
  // The open one was closed there.
  const less = matchTabs([a, b], a, ["/b"], 0);
  assert.ok(!less.went && less.tabs.length === 1 && less.tabs[0] === b);
});

test("undos wait for each other, also after one that failed", async () => {
  const order: string[] = [];
  const slow = inTurn(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
    order.push("first");
    throw new Error("no");
  });
  const next = inTurn(async () => void order.push("second"));
  await assert.rejects(slow);
  await next;
  assert.deepEqual(order, ["first", "second"]);
});

const dragged = (path: string, kind: "file" | "dir" = "file", mime = "text/plain; charset=utf-8", size = 10) => ({ path, name: path.split("/").pop() ?? "", kind, size, mime });

test("a dragged file, folder or selection has a download for the computer", () => {
  assert.deepEqual(dragDownload([dragged("/Docs/a b.txt")], "/Docs"), { type: "text/plain", name: "a b.txt", address: "/api/files/download?path=%2FDocs%2Fa%20b.txt" });
  // The browser splits what a drag carries at colons.
  const picture = dragDownload([dragged("/10:30.png", "file", "")], "/");
  assert.deepEqual([picture?.type, picture?.name], ["application/octet-stream", "10-30.png"]);
  assert.deepEqual(dragDownload([dragged("/Docs", "dir", "")], "/"), { type: "application/zip", name: "Docs.zip", address: "/api/files/archive?path=%2FDocs" });
  assert.deepEqual(dragDownload([dragged("/Docs/a"), dragged("/Docs/b")], "/Docs"), { type: "application/zip", name: "Docs.zip", address: "/api/files/archive?path=%2FDocs%2Fa&path=%2FDocs%2Fb" });
  assert.equal(dragDownload([dragged("/a"), dragged("/b")], "/")?.name, "Home.zip");
  // Server folders have single files only, and a zip has its most.
  assert.ok(dragDownload([dragged("/server/etc/hosts")], "/server/etc"));
  assert.equal(dragDownload([dragged("/server/etc", "dir")], "/server"), null);
  assert.equal(dragDownload(Array.from({ length: 101 }, (_, n) => dragged(`/${n}`)), "/"), null);
  assert.equal(dragDownload([], "/"), null);
});

test("a browser that stopped a drag gets another chance after a month", () => {
  const now = Date.UTC(2027, 0, 31);
  assert.equal(stopsDrags(null, now), false);
  assert.equal(stopsDrags("nonsense", now), false);
  assert.equal(stopsDrags(String(now - 5 * 86_400_000), now), true);
  assert.equal(stopsDrags(String(now - 31 * 86_400_000), now), false);
});

test("apps get files, up to what a browser holds", () => {
  assert.equal(refusal([dragged("/a")]), null);
  assert.match(refusal([dragged("/a"), dragged("/d", "dir")]) ?? "", /folder/);
  assert.match(refusal(Array.from({ length: 51 }, (_, n) => dragged(`/${n}`))) ?? "", /50 files/);
  assert.match(refusal([dragged("/big", "file", "", 600 * 1024 * 1024)]) ?? "", /500/);
});
