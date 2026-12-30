import assert from "node:assert/strict";
import { test } from "node:test";
import { byPerson, carryOut } from "../src/core/dom.ts";

test("what an app carries out for a visitor counts as a person's, a program's own event does not", () => {
  const target = new EventTarget();
  const seen: boolean[] = [];
  target.addEventListener("click", (event) => seen.push(byPerson(event)));
  target.dispatchEvent(new Event("click"));
  assert.equal(carryOut(target, new Event("click", { cancelable: true })), true);
  target.addEventListener("click", (event) => event.preventDefault());
  assert.equal(carryOut(target, new Event("click", { cancelable: true })), false);
  assert.deepEqual(seen, [false, true, true]);
});
