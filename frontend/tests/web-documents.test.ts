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

test("two files of one name are not taken for each other", (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: 1_000_000 });
  const docs = new WebDocuments();
  const [a, again, b] = [doc("/a/Report.docx"), doc("/a/Report.docx"), doc("/b/Report.docx")];
  docs.is(1, a);
  // The person opens the first again, which the app only brings to the front, and then the other one.
  docs.hand(again, listed("Report.docx"));
  t.mock.timers.tick(1_000);
  docs.hand(b, listed("Report.docx"));
  docs.seen(listed("Report.docx", "Report.docx"));
  assert.equal(docs.of(2, "Report.docx"), undefined);
  t.mock.timers.tick(2_500);
  docs.seen(listed("Report.docx", "Report.docx"));
  assert.equal(docs.of(2), b);
  assert.equal(docs.of(1), a);
  assert.deepEqual(docs.all(), [a, b]);
});

test("one that the app did not open is forgotten after a while", (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: 1_000_000 });
  const docs = new WebDocuments();
  const [locked, other] = [doc("/a/Report.pdf"), doc("/b/Report.pdf")];
  docs.hand(locked, []);
  t.mock.timers.tick(30_000);
  assert.ok(docs.awaits("Report.pdf"));
  docs.hand(other, []);
  docs.seen(listed("Report.pdf"));
  assert.equal(docs.of(1), undefined);
  t.mock.timers.tick(31_000);
  docs.seen(listed("Report.pdf"));
  assert.equal(docs.of(1), other);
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
  // Of two of that name nobody can tell, whichever is in front.
  assert.deepEqual(saved(listed("a.txt", "b.txt", "a.txt", "c.txt"), "a.txt", a, b, a2), [undefined, undefined, 2]);
  assert.deepEqual(saved(listed("a.txt", "b.txt", "a.txt"), "a.txt", a, b, a2), [undefined, undefined, 2]);
  // A new one, and one that is saved as another kind of file.
  assert.deepEqual(saved(listed("a.txt", null), "A new letter.docx", a), [2, undefined, 0]);
  assert.deepEqual(saved(listed("a.txt", "old.doc"), "old.docx", a, doc("/old.doc")), [2, "/old.doc", 0]);
  // One that was asked to save itself, whatever is in front by then.
  const asked = (list: AppDocument[] | null, name: string, told: unknown, ...known: Doc[]): [unknown, string | null | undefined, number] => {
    const docs = new WebDocuments();
    known.forEach((one, index) => docs.is(index + 1, one));
    const { id, doc, among = [] } = docs.savedOne(list, name, told);
    return [id, doc?.file, among.length];
  };
  assert.deepEqual(asked(listed("a.txt", "b.txt"), "a.txt", 1, a, b), [1, "/a.txt", 0]);
  assert.deepEqual(asked(listed("old.doc", "b.txt"), "old.docx", 1, doc("/old.doc"), b), [1, "/old.doc", 0]);
  assert.deepEqual(asked(null, "a.txt", 1, a, b), [1, "/a.txt", 0]);
  // (Unless one of the same name is there: it may have been that one's turn.)
  assert.deepEqual(asked(listed("a.txt", "a.txt"), "a.txt", 1, a, a2), [undefined, undefined, 2]);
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
