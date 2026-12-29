// What makes one text of another (src/shell/together/diff.ts).
import { test } from "node:test";
import assert from "node:assert/strict";
import { splicesBetween } from "../src/shell/together/diff";
import { across, applySplice, type Splice } from "../src/shell/together/text";

const all = (text: string, splices: Splice[]): string => splices.reduce(applySplice, text);

function dice(seed: number): (sides: number) => number {
  let state = seed + 0x6d2b79f5;
  return (sides) => {
    state = Math.imul(state ^ (state >>> 15), state | 1);
    state ^= state + Math.imul(state ^ (state >>> 7), state | 61);
    return (((state ^ (state >>> 14)) >>> 0) % 1_000_003) % sides;
  };
}

test("words typed at two places are two changes", () => {
  assert.deepEqual(splicesBetween("as", "dasc"), [
    { at: 2, del: 0, ins: "c" },
    { at: 0, del: 0, ins: "d" },
  ]);
  const before = "first\nsecond\nthird\nfourth\n";
  assert.deepEqual(splicesBetween(before, "first!\nsecond\nthird\nnew\nfourth\n"), [
    { at: 18, del: 0, ins: "\nnew" },
    { at: 5, del: 0, ins: "!" },
  ]);
  assert.deepEqual(splicesBetween("same", "same"), []);
  assert.deepEqual(splicesBetween("", "x"), [{ at: 0, del: 0, ins: "x" }]);
  assert.deepEqual(splicesBetween("gone", ""), [{ at: 0, del: 4, ins: "" }]);
});

test("never half a letter", () => {
  const before = "a😀b😀c";
  for (const splice of splicesBetween(before, "x😀b😁cy")) {
    for (const at of [splice.at, splice.at + splice.del]) {
      const unit = before.charCodeAt(at);
      assert.ok(!(unit >= 0xdc00 && unit < 0xe000), JSON.stringify(splice));
    }
  }
  assert.equal(all(before, splicesBetween(before, "x😀b😁cy")), "x😀b😁cy");
});

test("what is typed between them at the same time stays", () => {
  const start = "one\ntwo\nthree\n";
  const mine = splicesBetween(start, "ONE one\ntwo\nthree 3\n");
  const theirs = splicesBetween(start, "one\ntwo and more\nthree\n");
  assert.equal(all(all(start, mine), across(theirs, mine)), "ONE one\ntwo and more\nthree 3\n");
});

test("any two texts, and big ones in little time", () => {
  const roll = dice(5);
  for (let round = 0; round < 4_000; round += 1) {
    const make = (): string => Array.from({ length: roll(14) }, () => "ab\n😀"[roll(4)] ?? "").join("");
    const [before, after] = [make(), make()];
    assert.equal(all(before, splicesBetween(before, after)), after, JSON.stringify([before, after]));
  }
  const lines = Array.from({ length: 40_000 }, (_, i) => `line ${i} of a long text`);
  const before = lines.join("\n");
  lines[10] = "changed near the top";
  lines[39_990] = "and near the end";
  lines.splice(20_000, 3);
  const after = lines.join("\n");
  const began = performance.now();
  const splices = splicesBetween(before, after);
  assert.ok(performance.now() - began < 1_500);
  assert.equal(all(before, splices), after);
  assert.ok(splices.length >= 3 && splices.reduce((sum, splice) => sum + splice.del, 0) < 200, JSON.stringify(splices));
  // Nothing alike: one piece, at once.
  const other = Array.from({ length: 20_000 }, (_, i) => `${i * 7} quite another text ${i}`).join("\n");
  const again = performance.now();
  assert.equal(all(before, splicesBetween(before, other)), other);
  assert.ok(performance.now() - again < 1_500);
});
