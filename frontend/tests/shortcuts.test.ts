import assert from "node:assert/strict";
import { test } from "node:test";
import {
  isShortcutEntry,
  isShortcutName,
  parseShortcut,
  shortcutFileName,
  shortcutLabel,
  shortcutText,
  ShortcutResolver,
} from "../src/apps/files/shortcuts";

test("a shortcut file names its app and reads back", () => {
  const text = shortcutText({ id: "terminal", name: "Terminal" });
  assert.match(text, /^\[Desktop Entry\]\n/);
  assert.match(text, /\nName=Terminal\n/);
  assert.equal(parseShortcut(text), "terminal");
  assert.equal(parseShortcut(text.replace(/\n/g, "\r\n")), "terminal");
});

test("only the Desktop Entry group's app key counts, and only a plain id", () => {
  assert.equal(parseShortcut("[Other]\nX-RAST-App=files\n"), null);
  assert.equal(parseShortcut("[Desktop Entry]\nType=Application\nExec=/bin/sh\n"), null);
  assert.equal(parseShortcut("[Desktop Entry]\nX-RAST-App=../etc\n"), null);
  assert.equal(parseShortcut("[Desktop Entry]\nX-RAST-App=<b>x</b>\n"), null);
  assert.equal(parseShortcut("# note\n[Desktop Entry]\n  X-RAST-App = pkg.notes \n"), "pkg.notes");
  assert.equal(parseShortcut(""), null);
});

test("shortcut names: the app's name with .desktop, safe for a file", () => {
  assert.equal(shortcutFileName({ id: "files", name: "File Station" }), "File Station.desktop");
  assert.equal(shortcutFileName({ id: "odd", name: "a/b\\c" }), "a b c.desktop");
  assert.equal(shortcutFileName({ id: "dots", name: "..." }), "dots.desktop");
  assert.equal(shortcutLabel("File Station.desktop"), "File Station");
  assert.equal(shortcutLabel("notes.txt"), "notes.txt");
  assert.ok(isShortcutName("Docker.DESKTOP"));
  assert.ok(!isShortcutName(".desktop"));
  assert.ok(isShortcutEntry({ kind: "file", name: "Docker.desktop", size: 80 }));
  assert.ok(!isShortcutEntry({ kind: "dir", name: "Docker.desktop", size: 0 }));
  assert.ok(!isShortcutEntry({ kind: "file", name: "Docker.desktop", size: 1_000_000 }));
});

test("the resolver reads each version of a shortcut once", async () => {
  let reads = 0;
  const api = {
    get: async <T>(path: string, query?: Record<string, unknown>): Promise<T> => {
      reads += 1;
      assert.equal(path, "/api/files/text");
      const app = String(query?.path).includes("Docker") ? "docker" : "nope";
      return { content: app === "docker" ? shortcutText({ id: "docker", name: "Docker" }) : "hello" } as T;
    },
  };
  const resolver = new ShortcutResolver(api as never);
  const entry = {
    name: "Docker.desktop",
    path: "/Desktop/Docker.desktop",
    kind: "file" as const,
    size: 70,
    modifiedAt: 1,
    mime: "",
    readable: true,
    writable: true,
  };
  assert.equal(resolver.peek(entry), undefined);
  const [a, b] = await Promise.all([resolver.resolve(entry), resolver.resolve(entry)]);
  assert.equal(a, "docker");
  assert.equal(b, "docker");
  assert.equal(reads, 1);
  assert.equal(resolver.peek(entry), "docker");
  assert.equal(await resolver.resolve({ ...entry, modifiedAt: 2 }), "docker");
  assert.equal(reads, 2);
  const plain = { ...entry, name: "Notes.desktop", path: "/Desktop/Notes.desktop" };
  assert.equal(await resolver.resolve(plain), null);
  assert.equal(await resolver.resolve({ ...plain, name: "notes.txt" }), null);
  assert.equal(reads, 3);
  resolver.retain([plain.path]);
  assert.equal(resolver.peek(entry), undefined);
});
