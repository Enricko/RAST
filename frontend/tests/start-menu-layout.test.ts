import assert from "node:assert/strict";
import test from "node:test";

import { START_ACTIONS, startAccount } from "../src/shell/start-menu-model";

test("the fixed footer keeps every account entry, sign out last", () => {
  assert.deepEqual(
    START_ACTIONS.map((action) => action.label),
    ["Personalize", "Display settings", "Keyboard shortcuts", "About RAST", "Sign out"],
  );
  const last = START_ACTIONS[START_ACTIONS.length - 1];
  assert.equal(last?.id, "signout");
  assert.equal(last?.danger, true);
  assert.equal(START_ACTIONS.filter((action) => action.danger).length, 1);
  assert.equal(new Set(START_ACTIONS.map((action) => action.id)).size, START_ACTIONS.length);
});

test("the account button shows the display name, else the user name", () => {
  assert.deepEqual(startAccount({ displayName: "enricko h", username: "enricko", role: "admin" }), {
    initial: "E",
    name: "enricko h",
    detail: "Administrator",
  });
  assert.deepEqual(startAccount({ displayName: "  ", username: "budi", role: "user" }), {
    initial: "B",
    name: "budi",
    detail: "User",
  });
  assert.deepEqual(startAccount(null), { initial: "A", name: "Account", detail: "" });
  assert.equal(startAccount({ displayName: "Ölaf", username: "o" }).initial, "Ö");
});
