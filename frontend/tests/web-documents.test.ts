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

test("each file has a name of its own in the app", () => {
  const docs = new WebDocuments();
  assert.equal(docs.nameFor("Report.docx", "/a/Report.docx"), "Report.docx");
  docs.hand(doc("/a/Report.docx"), []);
  assert.equal(docs.nameFor("Report.docx", "/a/Report.docx"), "Report.docx");
  // Another file of that name has its folder beside it.
  assert.equal(docs.nameFor("Report.docx", "/b/Report.docx"), "Report (b).docx");
  assert.equal(docs.nameFor("Report.docx", "/Report.docx"), "Report (Home).docx");
  docs.hand({ ...doc("/b/Report.docx"), name: "Report (b).docx" }, []);
  assert.equal(docs.nameFor("Report.docx", "/2/b/Report.docx"), "Report (b 2).docx");
  // One without a file is counted, and what the window knows nothing of has a name, too.
  assert.equal(docs.nameFor("Report.docx", null), "Report (2).docx");
  docs.seen(listed("Notes.txt"));
  assert.equal(docs.nameFor("Notes.txt", "/a/Notes.txt"), "Notes (a).txt");
  assert.equal(docs.nameFor("Notes.txt", null), "Notes (2).txt");
});

test("one that the app did not open is forgotten after a while", (t) => {
  t.mock.timers.enable({ apis: ["Date"], now: 1_000_000 });
  const docs = new WebDocuments();
  const [locked, newer] = [doc("/Report.pdf", 1), doc("/Report.pdf", 2)];
  docs.hand(locked, []);
  t.mock.timers.tick(30_000);
  assert.ok(docs.awaits("Report.pdf"));
  docs.hand(newer, []);
  t.mock.timers.tick(31_000);
  docs.seen(listed("Report.pdf"));
  assert.equal(docs.of(1), newer);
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

test("a save is the document's of that name", () => {
  /** What `known` (ids from 1) and the app's `list` say of a save: `front` was in front when it came (`dropped`: the window knew only its name). */
  const saved = (list: AppDocument[] | null, name: string, known: Doc[], { told, front, dropped }: { told?: unknown; front?: number; dropped?: string } = {}): [unknown, string | null | undefined, number] => {
    const docs = new WebDocuments();
    known.forEach((one, index) => docs.is(index + 1, one));
    docs.seen(listed(...known.map((one) => one.name), ...(dropped ? [dropped] : [])).map((one) => ({ ...one, active: one.id === front })));
    const then = docs.now();
    // (Another answer of the app may have come before this one.)
    docs.seen(list ?? []);
    const { id, doc, among = [] } = docs.savedOne(list, name, told, then);
    return [id, doc?.file, among.length];
  };
  const [a, b, a2] = [doc("/a.txt"), doc("/b.txt"), doc("/2/a.txt")];
  assert.deepEqual(saved(listed("a.txt", "b.txt"), "b.txt", [a, b]), [2, "/b.txt", 0]);
  // They went to another one just then, or closed it with its save.
  assert.deepEqual(saved(listed("a.txt", "b.txt"), "a.txt", [a, b]), [1, "/a.txt", 0]);
  assert.deepEqual(saved([{ id: 2, name: "b.txt", dirty: false, active: true }], "a.txt", [a, b]), [1, "/a.txt", 0]);
  assert.deepEqual(saved([], "a.txt", [a], { front: 1 }), [1, "/a.txt", 0]);

  // The app has two of that name (one was dropped on its page): the one in front, as long as nobody moved.
  const two = listed("a.txt", "b.txt", "a.txt");
  assert.deepEqual(saved(two, "a.txt", [a, b], { dropped: "a.txt", front: 3 }), [3, undefined, 0]);
  assert.deepEqual(saved(two, "a.txt", [a, b, a2], { front: 3 }), [3, "/2/a.txt", 0]);
  assert.deepEqual(saved(two, "a.txt", [a, b, a2], { front: 1 }), [undefined, undefined, 2]);
  assert.deepEqual(saved(two, "a.txt", [a, b]), [undefined, undefined, 2]);
  const other = [{ id: 3, name: "a.txt", dirty: false, active: true }];
  assert.deepEqual(saved(other, "a.txt", [a, b, a2], { front: 1 }), [1, "/a.txt", 0]);
  assert.deepEqual(saved(other, "a.txt", [a, b, a2], { front: 2 }), [undefined, undefined, 2]);

  // Saved and closed in one go, and never a file of this window.
  assert.deepEqual(saved([{ id: 1, name: "a.txt", dirty: false, active: true }], "a.txt", [a], { dropped: "a.txt", front: 2 }), [2, undefined, 0]);
  // (The one in front may have been left for that one and be back.)
  assert.deepEqual(saved([{ id: 1, name: "a.txt", dirty: false, active: true }], "a.txt", [a], { dropped: "a.txt", front: 1 }), [undefined, undefined, 2]);

  // A new one has no name yet: it is not the one that was closed before.
  assert.deepEqual(saved(listed("a.txt", null), "A new letter.docx", [a]), [2, undefined, 0]);
  assert.deepEqual(saved(listed(null, "b.txt"), "A new letter.docx", []), [undefined, undefined, 0]);
  assert.deepEqual(saved([{ id: 5, name: null, dirty: false, active: true }], "a.txt", [a], { front: 1 }), [1, "/a.txt", 0]);
  assert.deepEqual(saved([{ id: 5, name: null, dirty: false, active: true }], "a.txt", [a]), [undefined, undefined, 1]);
  // One that is saved as another kind of file. (One of another name is not the one in front.)
  assert.deepEqual(saved(listed("a.txt", "old.doc"), "old.docx", [a, doc("/old.doc")]), [2, "/old.doc", 0]);
  assert.deepEqual(saved(listed("a.txt", "old.doc"), "new.docx", [a, doc("/old.doc")]), [undefined, undefined, 0]);

  // One that was asked to save itself, whatever is in front by then.
  assert.deepEqual(saved(listed("a.txt", "b.txt"), "a.txt", [a, b], { told: 1 }), [1, "/a.txt", 0]);
  assert.deepEqual(saved(listed("a.txt", "a.txt"), "a.txt", [a, a2], { told: 1, front: 2 }), [1, "/a.txt", 0]);
  assert.deepEqual(saved(listed("old.doc", "b.txt"), "old.docx", [doc("/old.doc"), b], { told: 1 }), [1, "/old.doc", 0]);
  assert.deepEqual(saved(null, "a.txt", [a, b], { told: 1 }), [1, "/a.txt", 0]);
});

test("what the window itself brought forward or closed counts at once", () => {
  const docs = new WebDocuments();
  const [mine, theirs] = [doc("/a (2).txt"), doc("/a.txt")].map((one) => ({ ...one, name: "a.txt" })) as [Doc, Doc];
  docs.is(1, mine);
  docs.seen(listed("a.txt"));
  docs.is(2, theirs);
  docs.moved(2, "a.txt");
  // Their person saves and closes it before the app was asked again.
  assert.equal(docs.savedOne(listed("a.txt"), "a.txt").doc, theirs);
  // (A second save before the app answered may be the other one's.)
  assert.equal(docs.savedOne(listed("a.txt"), "a.txt", undefined, docs.now(false)).among?.length, 2);
  docs.moved(1);
  assert.equal(docs.savedOne([1, 2].map((id) => ({ id, name: "a.txt", dirty: false, active: id === 1 })), "a.txt").doc, mine);
  docs.moved(1, null, false);
  assert.equal(docs.savedOne([1, 2].map((id) => ({ id, name: "a.txt", dirty: false, active: id === 2 })), "a.txt").among?.length, 2);
});

test("without a list a save is known by its name", () => {
  const docs = new WebDocuments();
  for (const file of ["/a.txt", "/b.txt"]) docs.is(undefined, doc(file));
  assert.equal(docs.savedOne(null, "a.txt").doc?.file, "/a.txt");
  assert.deepEqual(docs.savedOne(null, "c.txt"), {});
});

test("the sum tells files apart", () => {
  const sum = (text: string): string => sumOf(new TextEncoder().encode(text).buffer);
  assert.equal(sum("one"), sum("one"));
  const all = ["", "a", "b", "ab", "ba", "aab", "aba", "\0", "\0\0", "one, two", "two, one"].map(sum);
  assert.equal(new Set(all).size, all.length);
});
