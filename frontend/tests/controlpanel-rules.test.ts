import assert from "node:assert/strict";
import test from "node:test";

import { fallbackLabel } from "../src/apps/controlpanel/access-ui";
import { allowNote, appRuleRows, fixedAppRule, matchesSearch } from "../src/apps/controlpanel/rules-editor";
import type { AppPolicy } from "../src/core/types";

function app(appId: string, patch: Partial<AppPolicy> = {}): AppPolicy {
  return {
    appId,
    label: appId,
    description: "",
    appCenter: false,
    installed: true,
    defaultAllowed: false,
    alwaysAllowed: false,
    adminOnly: false,
    allowReadOnly: false,
    ...patch,
  };
}

test("every app the server names gets a row, in its order", () => {
  const apps = [app("files"), app("mail"), app("studio"), app("vscode", { appCenter: true }), app("a-new-app", { appCenter: true })];
  assert.deepEqual(
    appRuleRows(apps, [{ appId: "mail", rule: "none" }]).map((row) => row.appId),
    ["files", "mail", "studio", "vscode", "a-new-app"],
  );
});

test("a stored rule for an app the server no longer names keeps its row", () => {
  const rows = appRuleRows([app("files")], [
    { appId: "gone-app", rule: "allow" },
    { appId: "never-set", rule: "inherit" },
  ]);
  assert.deepEqual(rows.map((row) => row.appId), ["files", "gone-app"]);
  assert.equal(rows[1]?.installed, false);
  assert.equal(rows[1]?.appCenter, true);
  // Nothing loaded at all: the rules that are set still show.
  assert.deepEqual(appRuleRows([], [{ appId: "mail", rule: "none" }]).map((row) => row.appId), ["mail"]);
});

test("only apps no rule can change have no choice", () => {
  assert.equal(fixedAppRule(app("files"), "inherit"), null);
  assert.equal(fixedAppRule(app("controlpanel", { alwaysAllowed: true }), "inherit"), "Always allowed");
  assert.equal(fixedAppRule(app("studio", { adminOnly: true }), "inherit"), "Administrators only");
  assert.equal(fixedAppRule(app("studio", { adminOnly: true }), "allow"), null, "a rule that is there can be cleared");
});

test("the apps where Allow hands over more say so", () => {
  for (const id of ["packages", "terminal", "server-files"]) assert.ok(allowNote(id), id);
  assert.equal(allowNote("mail"), null);
});

test("the search looks at names and descriptions, whatever the case", () => {
  assert.equal(matchesSearch("", "Docker"), true);
  assert.equal(matchesSearch("  dock ", "Docker"), true);
  assert.equal(matchesSearch("compose", "Docker", "Deploy containers and Compose apps."), true);
  assert.equal(matchesSearch("mail", "Docker", "Deploy containers."), false);
});

test("effective access says why an app is open or closed", () => {
  assert.equal(fallbackLabel("default", true), "Open by default");
  assert.equal(fallbackLabel("default", false), "Closed by default");
  assert.equal(fallbackLabel("admin-only", false), "Administrators only");
  assert.equal(fallbackLabel("explicit", true), "");
});
