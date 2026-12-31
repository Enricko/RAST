// Commands that wait for the account's word: what the cards take from the
// server and which answers they offer.
import { test } from "node:test";
import assert from "node:assert/strict";
import { answersFor, readAsks } from "../src/shell/cli-asks";

const ask = { id: "a1", line: "rast docker restart web", input: null, cwd: "/home/a", from: "VS Code", kind: "docker restart", about: null };

test("asks come as the server sends them, anything else is left out", () => {
  assert.deepEqual(readAsks({ asks: [ask, null, { id: "x" }, { ...ask, id: 5 }] }), [ask]);
  assert.deepEqual(readAsks({ asks: [{ id: "b", line: "rast x" }] }), [{ id: "b", line: "rast x", input: null, cwd: "", from: "RAST", kind: null, about: null }]);
  for (const nothing of [null, undefined, {}, { asks: "x" }, []]) assert.deepEqual(readAsks(nothing), []);
});

test("only a kind of command can be allowed for a while", () => {
  assert.deepEqual(answersFor(ask).map((one) => one.answer), ["no", "awhile", "once"]);
  assert.match(answersFor(ask)[1]!.label, /docker restart/);
  assert.deepEqual(answersFor({ ...ask, kind: null }).map((one) => one.answer), ["no", "once"]);
});
