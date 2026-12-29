// Which of a web app's documents is which file: by the app's ids where it
// gives them, by name where it does not.
import { test } from "node:test";
import assert from "node:assert/strict";
import { sumOf, WebDocuments, type AppDocument, type Doc } from "../src/core/web-documents";

const doc = (file: string, was = 1): Doc => ({ name: file.slice(file.lastIndexOf("/") + 1), file, was });
const listed = (...names: (string | null)[]): AppDocument[] => names.map((name, index) => ({ id: index + 1, name, dirty: false, active: index === names.length - 1 }));

test("a document handed over is the next one of its name", () => {
  const docs = new WebDocuments();
  const first = doc("/a/Report.docx");
  docs.hand(first);
  docs.seen(listed(null));
  assert.equal(docs.of(1), undefined);
  docs.seen(listed(null, "Report.docx"));
  assert.equal(docs.of(2), first);
  // Another one of that name, from another folder.
  const second = doc("/b/Report.docx");
  docs.hand(second, listed(null, "Report.docx"));
  docs.seen(listed(null, "Report.docx"));
  assert.equal(docs.of(2, "Report.docx"), first);
  docs.seen(listed(null, "Report.docx", "Report.docx"));
  assert.equal(docs.of(3), second);
  assert.equal(docs.of(2), first);
  assert.deepEqual(docs.all(), [first, second]);
});

test("one that was there before is not the one handed over", () => {
  const docs = new WebDocuments();
  docs.hand(doc("/Report.docx"), listed("Report.docx"));
  docs.seen(listed("Report.docx"));
  assert.equal(docs.of(1, "Report.docx"), undefined);
});

test("two of a name that come late are what they were handed as, in turn", () => {
  const docs = new WebDocuments();
  const [first, second] = [doc("/Report.pdf", 1), doc("/Report.pdf", 2)];
  docs.is(1, doc("/Report.pdf", 0));
  docs.hand(first, listed("Report.pdf"));
  docs.hand(second, listed("Report.pdf"));
  assert.ok(docs.awaits("Report.pdf"));
  docs.seen(listed("Report.pdf", "Report.pdf"));
  assert.equal(docs.of(2), first);
  assert.ok(docs.awaits("Report.pdf"));
  docs.seen(listed("Report.pdf", "Report.pdf", "Report.pdf"));
  assert.equal(docs.of(3), second);
  assert.ok(!docs.awaits("Report.pdf"));
});

test("closed ones are forgotten, and their ids", () => {
  const docs = new WebDocuments();
  docs.is(1, { ...doc("/a.txt"), unsaved: true });
  docs.is(2, doc("/b.txt"));
  docs.seen([{ id: 2, name: "b.txt", dirty: false, active: true }]);
  assert.deepEqual(docs.all().map((one) => one.file), ["/b.txt"]);
});

test("an app without ids goes by the names", () => {
  const docs = new WebDocuments();
  const notes = doc("/notes.txt");
  docs.is(undefined, notes);
  assert.equal(docs.of(undefined, "notes.txt"), notes);
  assert.equal(docs.of(undefined, "notes.txt"), notes);
  assert.equal(docs.of(undefined, "other.txt"), undefined);
});

test("when the app does not say which one it is, a known one of that name is not taken for it", () => {
  const docs = new WebDocuments();
  docs.is(4, doc("/a/Report.docx"));
  assert.equal(docs.of(undefined, "Report.docx"), undefined);
  // What it gets then is found by the next of its name.
  const other = doc("/b/Report.docx");
  docs.is(undefined, other);
  docs.seen([4, 5].map((id) => ({ id, name: "Report.docx", dirty: false, active: id === 5 })));
  assert.equal(docs.of(5), other);
});

test("a save is the front document's, or that of the name", () => {
  const saved = (list: AppDocument[] | null, name: string, ...known: Doc[]): [unknown, string | null | undefined, number] => {
    const docs = new WebDocuments();
    known.forEach((one, index) => docs.is(index + 1, one));
    const { id, doc, among = [] } = docs.savedOne(list, name);
    return [id, doc?.file, among.length];
  };
  const [a, b, a2] = [doc("/a.txt"), doc("/b.txt"), doc("/2/a.txt")];
  assert.deepEqual(saved(listed("a.txt", "b.txt"), "b.txt", a, b), [2, "/b.txt", 0]);
  // They went to another one just then.
  assert.deepEqual(saved(listed("a.txt", "b.txt"), "a.txt", a, b), [1, "/a.txt", 0]);
  assert.deepEqual(saved(listed(null, "b.txt"), "A new letter.docx"), [undefined, undefined, 0]);
  // Or closed it: another one of that name is not sure to be it.
  assert.deepEqual(saved([], "a.txt", a), [1, "/a.txt", 0]);
  assert.deepEqual(saved([{ id: 2, name: "b.txt", dirty: false, active: true }], "a.txt", a, b), [1, "/a.txt", 0]);
  assert.deepEqual(saved([{ id: 3, name: "a.txt", dirty: false, active: true }], "a.txt", a, b, a2), [undefined, undefined, 2]);
  assert.deepEqual(saved(listed("a.txt", "b.txt", "a.txt", "c.txt"), "a.txt", a, b, a2), [undefined, undefined, 2]);
  // A new one, and one that is saved as another kind of file.
  assert.deepEqual(saved(listed("a.txt", null), "A new letter.docx", a), [2, undefined, 0]);
  assert.deepEqual(saved(listed("a.txt", "old.doc"), "old.docx", a, doc("/old.doc")), [2, "/old.doc", 0]);
  // An app that does not say.
  assert.deepEqual(saved(null, "a.txt", a, b), [undefined, "/a.txt", 0]);
  assert.deepEqual(saved(null, "a.txt", a, b, a2), [undefined, undefined, 0]);
});

test("the sum tells files apart", () => {
  const sum = (text: string): string => sumOf(new TextEncoder().encode(text).buffer);
  assert.equal(sum("one"), sum("one"));
  const all = ["", "a", "b", "ab", "ba", "aab", "aba", "\0", "\0\0", "one, two", "two, one"].map(sum);
  assert.equal(new Set(all).size, all.length);
});
