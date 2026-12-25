import assert from "node:assert/strict";
import test from "node:test";

import { gibText, gibToBytes, parseGib, validateGib } from "../src/core/forms";

test("quota fields accept 0 as unlimited", () => {
  assert.equal(validateGib("0", { allowZero: true }), null);
  assert.equal(validateGib("25", { allowZero: true }), null);
  assert.equal(validateGib("1,5", { allowZero: true }), null);
  assert.match(validateGib("", { allowZero: true }) ?? "", /0 = unlimited/);
  assert.notEqual(validateGib("-1", { allowZero: true }), null);
  assert.notEqual(validateGib("abc", { allowZero: true }), null);
  // Fields that require a size still reject zero.
  assert.notEqual(validateGib("0"), null);
});

test("a quota's box never says 0, no limit, for a small one", () => {
  const GIB = 1024 ** 3;
  assert.equal(gibText(0), "0");
  assert.equal(gibText(25 * GIB), "25");
  assert.equal(gibText(1_234_567_890), "1.15");
  const small = gibText(1024 * 1024);
  assert.ok(Number(small) > 0, small);
  assert.equal(gibToBytes(parseGib(small)), 1024 * 1024);
});
