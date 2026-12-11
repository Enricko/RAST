import assert from "node:assert/strict";
import { test } from "node:test";

import { lines } from "../src/apps/controlpanel/alert-lists";

test("alert lists split on lines, commas and semicolons", () => {
  assert.deepEqual(lines("a@x.test\nb@x.test, c@x.test; d@x.test\n\n"), ["a@x.test", "b@x.test", "c@x.test", "d@x.test"]);
  assert.deepEqual(lines("  "), []);
});

test("a display name with a comma stays one address", () => {
  assert.deepEqual(lines('"Doe, Jane" <jane@x.test>, ops@x.test'), ['"Doe, Jane" <jane@x.test>', "ops@x.test"]);
  assert.deepEqual(lines("Ops <ops@x.test>; web"), ["Ops <ops@x.test>", "web"]);
});
