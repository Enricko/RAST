import { test } from "node:test";
import assert from "node:assert/strict";
import { SDK_MODULES, SDK_VERSION } from "../src/core/sdk";
import { pickedFiles } from "../src/core/ui";
import pinned from "../src/core/sdk-v1.json";
import { allApps, findApp, permissionsSignature, setPackageApps } from "../src/apps/registry";

test("SDK v1 keeps every export package apps were built against", () => {
  for (const [name, exports] of Object.entries(pinned as Record<string, string[]>)) {
    const module = (SDK_MODULES as Record<string, Record<string, unknown>>)[name];
    assert.ok(module, `SDK module ${name}`);
    for (const key of exports) assert.ok(key in module, `${name}.${key} is part of SDK v1`);
  }
});

test("SDK v1 offers ui.pickFiles, additively, with the answer {path, name, size}", () => {
  const list = (pinned as Record<string, string[]>).ui ?? [];
  assert.ok(list.includes("pickFiles"), "sdk-v1.json lists ui.pickFiles");
  assert.equal(typeof (SDK_MODULES.ui as Record<string, unknown>).pickFiles, "function");
  assert.equal(SDK_VERSION, 1);
  assert.deepEqual(
    pickedFiles([{ path: "/Docs/a.pdf", name: "a.pdf", size: 12, mime: "application/pdf", readable: true } as never]),
    [{ path: "/Docs/a.pdf", name: "a.pdf", size: 12 }],
  );
  assert.deepEqual(pickedFiles(null), [], "closing the picker gives no files");
});

test("a Package Center app takes the place of a built-in app with its id", () => {
  const builtIn = findApp("terminal");
  assert.ok(builtIn && !builtIn.packageVersion);
  const packaged = { id: "terminal", name: "Terminal", icon: "package", description: "", packageVersion: "1.0.0", mount() {} };
  const before = permissionsSignature(null, true);
  assert.equal(setPackageApps([packaged]), true);
  assert.equal(setPackageApps([{ ...packaged }]), false, "same versions: unchanged");
  assert.equal(findApp("terminal")?.packageVersion, "1.0.0");
  assert.equal(allApps().filter((app) => app.id === "terminal").length, 1);
  assert.notEqual(permissionsSignature(null, true), before, "an update shows in the signature");
  assert.equal(setPackageApps([]), true);
  assert.equal(findApp("terminal"), builtIn);
});

test("RAST AI comes from App Center only", () => {
  assert.equal(findApp("agent"), undefined);
  const agent = { id: "agent", name: "RAST AI", icon: "package", description: "", packageVersion: "1.4.0", mount() {} };
  assert.equal(setPackageApps([agent]), true);
  assert.equal(findApp("agent")?.packageVersion, "1.4.0");
  assert.equal(setPackageApps([]), true);
  assert.equal(findApp("agent"), undefined);
});
