import assert from "node:assert/strict";
import test from "node:test";
import { UndoSteps } from "../src/core/undo";
import { applySplice, spliceBetween, type Splice } from "../src/shell/together/text";

/** A text typed in here and by others, with its steps. */
class Pad {
  text = "";
  now = 0;
  readonly steps = new UndoSteps(() => this.now);
  type(next: string, pause = 0): this {
    this.now += pause;
    this.steps.mine(this.text, spliceBetween(this.text, next));
    this.text = next;
    return this;
  }
  theirs(splice: Splice): this {
    this.steps.theirs(splice);
    this.text = applySplice(this.text, splice);
    return this;
  }
  undo(): string {
    for (const splice of this.steps.undo(this.text) ?? []) this.text = applySplice(this.text, splice);
    return this.text;
  }
  redo(): string {
    for (const splice of this.steps.redo(this.text) ?? []) this.text = applySplice(this.text, splice);
    return this.text;
  }
}

test("undo takes back what was typed here, and leaves what others typed", () => {
  const pad = new Pad();
  pad.type("h").type("he").type("hey", 100).type("hey there", 2000);
  pad.theirs({ at: 0, del: 0, ins: "THEM " });
  assert.equal(pad.text, "THEM hey there");
  assert.equal(pad.undo(), "THEM hey");
  pad.theirs({ at: 5, del: 0, ins: "too " });
  assert.equal(pad.undo(), "THEM too ");
  assert.equal(pad.undo(), "THEM too ", "nothing is left");
  assert.equal(pad.redo(), "THEM too hey");
  assert.equal(pad.redo(), "THEM too hey there");
  assert.equal(pad.redo(), "THEM too hey there");
});

test("keys in one go are one step; a new line, a pause or another place begins one", () => {
  const pad = new Pad();
  for (const text of ["a", "ab", "abc"]) pad.type(text, 200);
  pad.type("abc\n", 200).type("abc\nd", 200).type("abc\nde", 200);
  pad.type("Xabc\nde", 200);
  assert.equal(pad.undo(), "abc\nde");
  assert.equal(pad.undo(), "abc");
  assert.equal(pad.undo(), "");
  // Backspaces, and Delete.
  const other = new Pad();
  other.type("hello", 0).type("hell", 2000).type("hel", 100).type("he", 100);
  assert.equal(other.undo(), "hello");
  other.type("ello", 2000).type("llo", 100);
  assert.equal(other.undo(), "hello");
});

test("typing after an undo ends what could be done again", () => {
  const pad = new Pad();
  pad.type("one").type("one two", 2000);
  assert.equal(pad.undo(), "one");
  pad.type("one three", 2000);
  assert.equal(pad.redo(), "one three");
  assert.equal(pad.undo(), "one");
});

test("what others typed inside one's words stays when they go", () => {
  const pad = new Pad();
  pad.type("abcdef").theirs({ at: 3, del: 0, ins: "XYZ" });
  assert.equal(pad.undo(), "XYZ");
  assert.equal(pad.redo(), "abcXYZdef");
  // They replaced a part of it.
  pad.theirs({ at: 0, del: 2, ins: "Q" });
  assert.equal(pad.text, "QcXYZdef");
  assert.equal(pad.undo(), "QXYZ");
  // Taking back a replacement: the old words come back beside theirs.
  const other = new Pad();
  other.type("old words").type("new", 2000).theirs({ at: 1, del: 0, ins: "!" });
  assert.equal(other.undo(), "old words!");
});

test("words somebody else deleted stay deleted", () => {
  const pad = new Pad();
  pad.type("mine").theirs({ at: 0, del: 4, ins: "" });
  assert.equal(pad.undo(), "");
  assert.equal(pad.text, "");
});

test("undoing everything leaves exactly the others' words, whatever the order", () => {
  let seed = 11;
  const random = (below: number): number => {
    seed = (seed * 1103515245 + 12345) % 2147483648;
    return Math.floor((seed / 2147483648) * below);
  };
  for (let round = 0; round < 400; round += 1) {
    const pad = new Pad();
    // Mine are small letters, theirs are capitals; both only insert.
    for (let i = 0; i < 12; i += 1) {
      const at = random(pad.text.length + 1);
      if (random(2)) pad.type(pad.text.slice(0, at) + "abc".slice(0, 1 + random(3)) + pad.text.slice(at), random(1500));
      else pad.theirs({ at, del: 0, ins: "XYZ".slice(0, 1 + random(3)) });
    }
    const theirs = pad.text.replace(/[a-z]/g, "");
    const all = pad.text;
    let undone = 0;
    for (let before = ""; before !== pad.text; undone += 1) {
      before = pad.text;
      pad.undo();
    }
    assert.equal(pad.text, theirs);
    for (let i = 0; i < undone; i += 1) pad.redo();
    assert.equal([...pad.text].sort().join(""), [...all].sort().join(""));
  }
});
