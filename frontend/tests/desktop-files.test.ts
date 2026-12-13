import assert from "node:assert/strict";
import { test } from "node:test";

import {
  cellsFrom,
  desktopOrder,
  moveFiles,
  parseCells,
  placeFiles,
  serializeCells,
  storageKey,
} from "../src/shell/desktop-file-layout";

const grid = { cols: 6, rows: 4 };
const none = new Set<string>();

test("files keep their saved cells and the rest fill free cells in order", () => {
  const blocked = new Set(["0,0", "0,1"]);
  const placed = placeFiles(["a", "b", "c"], { b: { col: 3, row: 2 } }, grid, "columns", blocked);
  assert.deepEqual(placed, [
    { id: "b", col: 3, row: 2 },
    { id: "a", col: 0, row: 2 },
    { id: "c", col: 0, row: 3 },
  ]);
});

test("a saved cell under an app icon, off the grid or already taken is not used", () => {
  const placed = placeFiles(
    ["a", "b", "c"],
    { a: { col: 0, row: 0 }, b: { col: 0, row: 0 }, c: { col: 9, row: 9 } },
    grid,
    "columns",
    new Set(["0,1"]),
  );
  assert.deepEqual(placed, [
    { id: "a", col: 0, row: 0 },
    { id: "b", col: 0, row: 2 },
    { id: "c", col: 0, row: 3 },
  ]);
  // Phones fill rows.
  assert.deepEqual(placeFiles(["x", "y"], {}, grid, "rows", new Set(["0,0"])), [
    { id: "x", col: 1, row: 0 },
    { id: "y", col: 2, row: 0 },
  ]);
});

test("dragged files move together around the one grabbed", () => {
  const layout = [
    { id: "a", col: 0, row: 0 },
    { id: "b", col: 0, row: 1 },
    { id: "c", col: 2, row: 2 },
  ];
  assert.deepEqual(moveFiles(layout, ["a", "b"], "b", { col: 3, row: 3 }, grid, none), {
    b: { col: 3, row: 3 },
    a: { col: 3, row: 2 },
  });
  // A taken cell: the nearest free one.
  assert.deepEqual(moveFiles(layout, ["a"], "a", { col: 2, row: 2 }, grid, none).a, { col: 1, row: 2 });
  // Off the grid: kept on it.
  assert.deepEqual(moveFiles(layout, ["a", "b"], "a", { col: 5, row: 3 }, grid, none), {
    a: { col: 5, row: 3 },
    b: { col: 4, row: 3 },
  });
});

test("dropped files land one under another from the drop", () => {
  const layout = [{ id: "a", col: 1, row: 1 }];
  assert.deepEqual(cellsFrom(layout, ["x", "y"], { col: 1, row: 0 }, grid, none), {
    x: { col: 1, row: 0 },
    y: { col: 1, row: 2 },
  });
  // At the end of the grid: the free cell nearest the drop.
  assert.deepEqual(cellsFrom([], ["x", "y"], { col: 5, row: 3 }, grid, none), {
    x: { col: 5, row: 3 },
    y: { col: 4, row: 3 },
  });
});

test("saved cells are read back carefully", () => {
  const saved = serializeCells({ "My notes.txt": { col: 2, row: 1 } });
  assert.deepEqual(parseCells(saved), { "My notes.txt": { col: 2, row: 1 } });
  assert.deepEqual(parseCells("not json"), {});
  assert.deepEqual(parseCells(JSON.stringify({ "a/b": [1, 1], c: [1], d: [-1, 0], e: ["1", 2], f: [1.5, 2] })), {});
  assert.deepEqual(parseCells(null), {});
  assert.equal(storageKey(7), "rast.desktop.files.7");
});

test("folders come first, then names in natural order", () => {
  const sorted = desktopOrder([
    { name: "file10.txt", kind: "file" },
    { name: "Projects", kind: "dir" },
    { name: "file2.txt", kind: "file" },
  ]);
  assert.deepEqual(
    sorted.map((entry) => entry.name),
    ["Projects", "file2.txt", "file10.txt"],
  );
});
