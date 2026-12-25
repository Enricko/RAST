// Folders dropped on File Station, walked with stand-ins for the browser's
// entries: it hands out a folder's items a hundred at a time.
import assert from "node:assert/strict";
import test from "node:test";

import { nameList } from "../src/apps/files/conflicts";
import { droppedEntries, isLeftBehind, readDropped } from "../src/apps/files/folders";
import { uniqueFileName } from "../src/apps/files/explorer";
import { previewKind } from "../src/apps/files/types";
import type { FileEntry } from "../src/core/types";

const file = (name: string, readable = true): FileSystemEntry =>
  ({
    name,
    isDirectory: false,
    isFile: true,
    file: (ok: (file: File) => void, failed: (error: unknown) => void) =>
      readable ? ok(new File(["x"], name)) : failed(new Error("gone")),
  }) as unknown as FileSystemEntry;

const folder = (name: string, children: FileSystemEntry[]): FileSystemEntry =>
  ({
    name,
    isDirectory: true,
    isFile: false,
    createReader: () => {
      let at = 0;
      return {
        readEntries: (ok: (entries: FileSystemEntry[]) => void) => {
          const batch = children.slice(at, at + 100);
          at += 100;
          setImmediate(() => ok(batch));
        },
      };
    },
  }) as unknown as FileSystemEntry;

test("a dropped folder is read to the bottom, whatever its size", async () => {
  const many = Array.from({ length: 250 }, (_, i) => file(`${i}.jpg`));
  const tree = await readDropped([
    folder("Photos", [folder("2026", many), folder("empty", []), file(".DS_Store"), file("a.txt")]),
    file("loose.txt"),
  ]);
  assert.equal(tree.files.length, 252);
  assert.deepEqual(tree.folders, ["Photos", "Photos/2026", "Photos/empty"]);
  assert.ok(tree.files.some((item) => item.path === "Photos/2026/249.jpg"));
  assert.ok(tree.files.some((item) => item.path === "loose.txt"));
  assert.equal(tree.unread, 0);
});

test("what the browser cannot read is counted and the rest goes on", async () => {
  const tree = await readDropped([folder("Work", [file("locked.txt", false), file("fine.txt")])]);
  assert.deepEqual(tree.files.map((item) => item.path), ["Work/fine.txt"]);
  assert.equal(tree.unread, 1);
});

test("only files and folders of a drop count", () => {
  const entry = file("a.txt");
  const items = [
    { kind: "string", webkitGetAsEntry: () => null },
    { kind: "file", webkitGetAsEntry: () => entry },
    { kind: "file", webkitGetAsEntry: () => null },
  ];
  assert.deepEqual(droppedEntries({ items } as unknown as DataTransfer), [entry]);
  assert.deepEqual(droppedEntries(null), []);
  assert.ok(isLeftBehind("Thumbs.db") && isLeftBehind(".DS_Store") && !isLeftBehind("thumbs.jpg"));
});

test("a free name for a file keeps its ending", () => {
  assert.equal(uniqueFileName("a.jpg", []), "a.jpg");
  assert.equal(uniqueFileName("a.jpg", ["A.JPG"]), "a (2).jpg");
  assert.equal(uniqueFileName("a.jpg", ["a.jpg", "a (2).jpg"]), "a (3).jpg");
  assert.equal(uniqueFileName(".env", [".env"]), ".env (2)");
  assert.equal(uniqueFileName("notes", ["notes"]), "notes (2)");
});

test("taken names in a sentence", () => {
  assert.equal(nameList(["a"]), "“a”");
  assert.equal(nameList(["a", "b"]), "“a” and “b”");
  assert.equal(nameList(["a", "b", "c"]), "“a”, “b” and “c”");
  assert.equal(nameList(["a", "b", "c", "d", "e", "f"]), "“a”, “b”, “c”, “d” and 2 more");
});

test("videos and music have a preview", () => {
  const entry = (name: string, mime = "") => ({ name, mime, kind: "file" }) as unknown as FileEntry;
  assert.equal(previewKind(entry("a.MP4", "video/mp4")), "video");
  assert.equal(previewKind(entry("a.webm")), "video");
  assert.equal(previewKind(entry("a.mp3", "audio/mpeg")), "audio");
  assert.equal(previewKind(entry("a.avi", "video/x-msvideo")), null);
  assert.equal(previewKind(entry("main.ts", "video/mp2t")), "text");
  assert.equal(previewKind({ ...entry("a.mp4"), kind: "dir" } as FileEntry), null);
});
