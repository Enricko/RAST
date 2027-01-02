import { strict as assert } from "node:assert";
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join } from "node:path";
import { test } from "node:test";

import { PREVIEWS, previewsOf } from "../src/apps/packages/previews";

const FOLDER = join(process.cwd(), "src", "apps", "packages", "previews");
const files = readdirSync(FOLDER);
const shown = [...new Set(Object.values(PREVIEWS).flatMap((pictures) => pictures.map((picture) => picture.file)))];

/** Width and height from a WebP file's first bytes (lossy, as cwebp and Pillow write it). */
function size(name: string): [number, number] {
  const bytes = readFileSync(join(FOLDER, name));
  assert.equal(bytes.toString("latin1", 8, 16), "WEBPVP8 ", name);
  return [bytes.readUInt16LE(26) & 0x3fff, bytes.readUInt16LE(28) & 0x3fff];
}

test("every picture App Center names is there, in both sizes, and nothing else is shipped", () => {
  assert.deepEqual([...files].sort(), shown.flatMap((file) => [`${file}-s.webp`, `${file}.webp`]).sort());
});

test("pictures are 16:10 and small to load", () => {
  for (const file of shown) {
    assert.deepEqual(size(`${file}.webp`), [1440, 900], file);
    assert.deepEqual(size(`${file}-s.webp`), [560, 350], file);
    assert.ok(statSync(join(FOLDER, `${file}.webp`)).size < 160_000, file);
    assert.ok(statSync(join(FOLDER, `${file}-s.webp`)).size < 40_000, file);
  }
});

test("each picture says what it shows", () => {
  for (const [id, pictures] of Object.entries(PREVIEWS)) {
    assert.ok(pictures.length > 0, id);
    for (const { text } of pictures) assert.ok(text.length >= 12 && text.length <= 80 && !text.endsWith("."), `${id}: ${text}`);
  }
});

test("everything App Center has a page for shows a picture", () => {
  const source = readFileSync(join(process.cwd(), "..", "src", "packages", "components.rs"), "utf8");
  const components = [...source.matchAll(/^ {4}id: "([a-z0-9-]+)",$/gm)].map((match) => `component:${match[1]}`);
  assert.ok(components.length >= 6);
  const own = ["applications", "backup", "controlpanel", "files", "launcher", "logs", "mail", "monitor", "notepad", "packages", "terminal"];
  for (const id of ["component:docker", ...components, ...own, "agent"]) assert.ok(previewsOf(id).length > 0, id);
  assert.deepEqual(previewsOf("a-package-from-github"), []);
  assert.deepEqual(previewsOf(null), []);
});
