import assert from "node:assert/strict";
import test from "node:test";

import {
  LAUNCHER_GROUPS,
  appCount,
  appsInView,
  gridMove,
  groupOf,
  groupedApps,
  isLauncherView,
  matchesQuery,
  searchApps,
} from "../src/apps/launcher/model";

const app = (id: string, name: string, description = "") => ({ id, name, description });

const APPS = [
  app("files", "File Station", "Browse and share files"),
  app("terminal", "Terminal", "Shells on the server"),
  app("controlpanel", "Control Panel", "Settings for the server"),
  app("vscode", "VS Code (code-server)", "Edit code in the browser"),
  app("code", "Code Editor", "A light editor"),
  app("agent", "RAST AI", "Ask the assistant"),
  app("acme-notes", "Notes", "Café notes"),
];

test("apps go in their groups, unknown apps in More apps", () => {
  assert.equal(groupOf({ id: "files" }), "everyday");
  assert.equal(groupOf({ id: "terminal" }), "developer");
  assert.equal(groupOf({ id: "applications" }), "system");
  assert.equal(groupOf({ id: "acme-notes" }), "more");
  const groups = groupedApps(APPS).map(({ group, apps }) => [group.id, apps.map((a) => a.id)]);
  assert.deepEqual(groups, [
    ["everyday", ["files", "agent"]],
    ["developer", ["code", "terminal", "vscode"]],
    ["system", ["controlpanel"]],
    ["more", ["acme-notes"]],
  ]);
  assert.deepEqual(groupedApps([app("files", "File Station")]).map((g) => g.group.id), ["everyday"]);
});

test("views list their apps alphabetically", () => {
  const state = { isPinned: (id: string) => id === "terminal" || id === "files", isOnDesktop: (id: string) => id === "agent" };
  assert.deepEqual(appsInView(APPS, "pinned", state).map((a) => a.id), ["files", "terminal"]);
  assert.deepEqual(appsInView(APPS, "desktop", state).map((a) => a.id), ["agent"]);
  assert.deepEqual(appsInView(APPS, "system", state).map((a) => a.id), ["controlpanel"]);
  assert.equal(appsInView(APPS, "all", state)[0]!.id, "code");
});

test("search matches every word, ignores case and accents, best names first", () => {
  assert.equal(matchesQuery(APPS[6]!, "cafe"), true);
  assert.equal(matchesQuery(APPS[0]!, "share FILES"), true);
  assert.equal(matchesQuery(APPS[0]!, "share mail"), false);
  assert.deepEqual(searchApps(APPS, "code").map((a) => a.id), ["code", "vscode"]);
  assert.deepEqual(searchApps(APPS, "server").map((a) => a.id), ["vscode", "controlpanel", "terminal"]);
  assert.deepEqual(searchApps(APPS, "zzz"), []);
  assert.equal(searchApps(APPS, "  ").length, APPS.length);
});

test("arrow keys move through the grid and stop at its ends", () => {
  assert.equal(gridMove("ArrowRight", 0, 10, 4), 1);
  assert.equal(gridMove("ArrowDown", 1, 10, 4), 5);
  assert.equal(gridMove("ArrowDown", 8, 10, 4), 9);
  assert.equal(gridMove("ArrowUp", 2, 10, 4), 0);
  assert.equal(gridMove("ArrowLeft", 0, 10, 4), 0);
  assert.equal(gridMove("Home", 6, 10, 4), 0);
  assert.equal(gridMove("End", 0, 10, 4), 9);
  assert.equal(gridMove("Enter", 0, 10, 4), null);
  assert.equal(gridMove("ArrowRight", 0, 0, 4), null);
});

test("saved views and counts", () => {
  assert.equal(isLauncherView("pinned"), true);
  assert.equal(isLauncherView("developer"), true);
  assert.equal(isLauncherView("bogus"), false);
  assert.equal(isLauncherView(undefined), false);
  assert.equal(LAUNCHER_GROUPS.length, 4);
  assert.equal(appCount(1), "1 app");
  assert.equal(appCount(15), "15 apps");
});
