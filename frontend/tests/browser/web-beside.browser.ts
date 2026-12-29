// One document of a web app (WordCraft, PdfCraft) open on two screens, in a
// real browser: each follows what the other saves where its person is in it,
// and what both write at once is all kept. (Virtual time: 900000 ms)
import { ApiError } from "../../src/core/api";
import { check, finish } from "./harness";
import { pair, until, wait, wm } from "./web-app";

async function run(): Promise<void> {
  for (const engine of [true, false]) {
    const name = engine ? "WordCraft's way" : "PdfCraft's way";
    const { files, one, other, done } = await pair(engine);
    // The other one reads further down, and zoomed in.
    other.look(engine ? 40 : 0, engine ? 700 : 1_230, engine ? 1.5 : 1);
    await wait(50);
    one.type("written here\n");
    check(`${name}: what is written on one screen is saved`, await until(() => files.all.get("/letter.txt")!.text.startsWith("written here\n"), 4_000), files.all.get("/letter.txt")!.text.slice(0, 40));
    check(`${name}: and shows on the other`, await other.shows("written here"));
    await wait(1_200);
    const { documents, front } = await other.app();
    check(`${name}: in the same place of the app, as one document`, documents.length === 1, JSON.stringify(documents.map((doc) => doc.id)));
    if (engine) {
      check("the caret is in the same words", front.line === 41, front.line);
      check("they stand where they stood on the screen, as large as before", 20 * front.line - front.scroll === 20 * 40 - 700 && front.scale === 1.5, `${front.scroll} at ${front.scale}`);
    } else {
      check("the same page stands where it stood", Math.abs(front.scroll - 1_230) <= 2, front.scroll);
    }
    const mine = await one.app();
    check(`${name}: the one who wrote it goes on in their document`, mine.documents.length === 1 && mine.front.id === 1, JSON.stringify(mine.documents.map((doc) => doc.id)));
    check(`${name}: nobody is told anything`, one.said.length + other.said.length === 0 && !one.note() && !other.note(), one.said.concat(other.said));
    // And back.
    other.type("and here\n", 3);
    check(`${name}: and the other way round`, await one.shows("and here"));
    check(`${name}: the file has both`, /written here[^]*and here/.test(files.all.get("/letter.txt")!.text));
    for (const [turn, [writer, reader]] of [[one, other], [other, one], [one, other]].entries()) {
      await wait(1_000);
      writer!.type(`turn ${turn}, `, 6);
      check(`${name}: and so on, in turns (${turn + 1})`, await reader!.shows(`turn ${turn}, `));
    }
    check(`${name}: all of it is in the one file`, files.all.size === 1 && files.all.get("/letter.txt")!.text.includes("turn 2, turn 1, turn 0, "), [...files.all.keys()]);
    await done();
  }

  {
    const { files, one, other, done } = await pair();
    one.type("from one, ");
    other.type("from the other, ", 5);
    await until(() => files.all.has("/letter (2).txt"));
    await wait(300);
    const [kept, beside] = [files.all.get("/letter.txt")!.text, files.all.get("/letter (2).txt")?.text ?? ""];
    const [first, second] = kept.includes("from one") ? [one, other] : [other, one];
    check("both wrote at once: one is in the file, the other in a file of its own", (kept.includes("from one") && beside.includes("from the other")) || (kept.includes("from the other") && beside.includes("from one")), [kept.slice(0, 60), beside.slice(0, 60)]);
    check("the second one is told where it is", second.note().startsWith("letter.txt was saved on another screen while you wrote here. Your version is in letter (2).txt.") && second.said.join() === "notify: Your version is in letter (2).txt", [second.note(), second.said]);
    check("above the page, which goes on", second.rooted.firstElementChild?.className === "package-web-note" && second.rooted.querySelector("iframe") !== null);
    check("the first one is not", !first.note() && first.said.length === 0, first.said);
    check("its window says which file it writes, and stays the letter's for the others", second.title.startsWith("letter (2).txt") && second.states.every((state) => state.path === "/letter.txt"), [second.title, JSON.stringify(second.states)]);
    second.type("more of the second, ", 9);
    await until(() => files.all.get("/letter (2).txt")!.text.includes("more of the second"));
    check("what they write on goes there too", files.all.get("/letter (2).txt")!.text.includes("more of the second") && !files.all.get("/letter.txt")!.text.includes("more of the second") && files.all.size === 2, [...files.all.keys()]);
    first.type("more of the first, ", 11);
    await until(() => files.all.get("/letter.txt")!.text.includes("more of the first"));
    await wait(1_500);
    check("the first one's words leave the second one's document alone", !(await second.app()).front.text.includes("more of the first"));
    second.press("Show letter.txt");
    check("they can go back to the letter", await second.shows("more of the first"));
    await wait(800);
    const back = await second.app();
    check("which is their one document again", back.documents.length === 1 && !second.note() && second.title.startsWith("letter.txt"), [back.documents.length, second.note(), second.title]);
    second.type("again together, ", 2);
    check("and write in it with the others", await first.shows("again together"));
    check("nothing of it reaches the file of their own", !files.all.get("/letter (2).txt")!.text.includes("again together") && files.all.size === 2);
    await done();
  }

  {
    const { files, one, other, done } = await pair();
    // The other's words are on their way while somebody begins to write.
    files.slow = 700;
    one.type("theirs, ");
    await until(() => files.all.get("/letter.txt")!.text.startsWith("theirs, "));
    await wait(350);
    other.type("mine, ", 7);
    await until(() => files.all.has("/letter (2).txt"));
    const { front } = await other.app();
    check("who began to write meanwhile stays in their document", front.text.includes("mine, ") && !front.text.includes("theirs, "), front.text.slice(0, 90));
    check("and nothing is lost", files.all.get("/letter.txt")!.text.includes("theirs, ") && Boolean(files.all.get("/letter (2).txt")?.text.includes("mine, ")), [...files.all.keys()]);
    await done();
  }

  {
    const { files, one, other, done } = await pair();
    files.broken = new ApiError(0, "network_error", "Upload connection failed");
    one.type("while the line was down, ");
    await until(() => one.said.length > 0);
    await wait(3_000);
    check("a save that failed is said once, and the document stays marked", one.said.length === 1 && one.title.startsWith("• "), [one.said, one.title]);
    files.broken = null;
    check("it is saved when the line is back", await until(() => files.all.get("/letter.txt")!.text.includes("while the line was down"), 14_000));
    check("then the mark is gone", await until(() => one.title.startsWith("letter.txt")), one.title);
    // Somebody opens another file in this window on their screen.
    files.put("/other.txt", "another document");
    other.type("just before, ", 1);
    await wait(100);
    other.moved("/other.txt");
    check("a window follows to the file somebody opened in it", await other.shows("another document"), other.title);
    check("what was written before is saved first", files.all.get("/letter.txt")!.text.includes("just before"));
    await done();
  }

  for (const engine of [true, false]) {
    const name = engine ? "WordCraft's way" : "PdfCraft's way";
    const { files, one, done } = await pair(engine);
    files.put("/other.txt", "another document");
    // The line is down while somebody writes, and they open another file.
    files.broken = new ApiError(0, "network_error", "Upload connection failed");
    one.type("not lost, ");
    await until(() => one.said.length > 0);
    one.type("nor this, ");
    await wait(300);
    one.open("/other.txt");
    check(`${name}: a file somebody opens comes to the front`, await one.shows("another document"));
    await wait(1_500);
    check(`${name}: the window keeps saying that something waits`, one.title === "• other.txt — WordCraft", one.title);
    files.broken = null;
    check(`${name}: what was written before arrives in its own file when the line is back`, await until(() => /nor this, not lost, /.test(files.all.get("/letter.txt")!.text), 90_000), files.all.get("/letter.txt")!.text.slice(0, 40));
    check(`${name}: the window stays with the file in front`, one.title === "other.txt — WordCraft" && one.states.at(-1)?.path === "/other.txt" && files.all.size === 2, [one.title, [...files.all.keys()].join()]);
    // Back to the first: the app has it open.
    one.open("/letter.txt");
    check(`${name}: one that is open comes forward again`, await one.shows("nor this"));
    await wait(800);
    const { documents, front } = await one.app();
    check(`${name}: without a second copy of it`, documents.length === 2 && front.id === 1, documents.map((doc) => `${doc.id} ${doc.name}`));
    await done();
  }

  {
    const { files, one, other, done } = await pair();
    one.type("from one, ");
    other.type("from the other, ", 5);
    await until(() => files.all.has("/letter (2).txt"));
    await wait(300);
    const second = files.all.get("/letter.txt")!.text.includes("from one") ? other : one;
    files.broken = new ApiError(0, "network_error", "Upload connection failed");
    second.type("written since, ", 7);
    await wait(2_500);
    second.press("Show letter.txt");
    await wait(1_500);
    check("a version that is not saved yet stays in front", (await second.app()).front.text.includes("written since") && second.note() !== "" && second.said.at(-1) === "letter.txt opens here once your version is saved.", second.said);
    files.broken = null;
    // Its window is closed before the line is back.
    second.close();
    check("a window that was closed still saves what waits", await until(() => files.all.get("/letter (2).txt")!.text.includes("written since"), 60_000));
    await done();
  }

  for (const engine of [true, false]) {
    const name = engine ? "WordCraft's way" : "PdfCraft's way";
    const { files, one, other, done } = await pair(engine);
    files.put("/other.txt", "another document");
    const opened = (await one.request("rast.openFile", { path: "/other.txt", holder: "chat" })) as { path?: string; holder?: string };
    check(`${name}: RAST AI opens a file in the window`, opened.path === "/other.txt" && opened.holder === "chat" && (await one.app()).front.text === "another document", JSON.stringify(opened));
    // Another screen hears of it from the desktop.
    other.moved("/other.txt");
    check(`${name}: which shows on the other screen`, await other.shows("another document"));
    const handed = (await one.request("rast.open", { name: "letter.txt", path: "/letter.txt", bytes: btoa("by RAST AI"), unsaved: true })) as { path?: string; dirty?: boolean };
    check(`${name}: and hands over one it has not saved`, handed.path === "/letter.txt" && handed.dirty === true && one.title.startsWith("• letter.txt") && (await one.app()).front.text === "by RAST AI", JSON.stringify(handed));
    check(`${name}: that is saved then`, await until(() => files.all.get("/letter.txt")!.text === "by RAST AI"), files.all.get("/letter.txt")!.text.slice(0, 40));
    check(`${name}: in its file alone`, files.all.size === 2 && files.all.get("/other.txt")!.text === "another document", [...files.all.keys()]);
    if (engine) {
      one.type("words, ");
      await wait(100);
      await one.request("engine.execute", { command: "file.save" });
      const state = (await one.request("rast.state", {})) as { saved?: string[] };
      check("RAST AI hears where its save went", state.saved?.join() === "/letter.txt" && files.all.get("/letter.txt")!.text === "words, by RAST AI", JSON.stringify(state));
      // Somebody else was first.
      files.put("/letter.txt", "theirs");
      one.type("more, ");
      await one.request("engine.execute", { command: "file.save" });
      const after = (await one.request("rast.state", {})) as { saved?: string[]; path?: string };
      check("and that it is in a file of its own when somebody else was first", after.saved?.join() === "/letter (2).txt" && after.path === "/letter (2).txt" && files.all.get("/letter.txt")!.text === "theirs", JSON.stringify(after));
    }
    await done();
  }

  for (const engine of [true, false]) {
    const name = engine ? "WordCraft's way" : "PdfCraft's way";
    const { files, one, other, done } = await pair(engine);
    // The app needs long for a document, and its person goes on in the one they have.
    other.opensIn(9_000);
    one.type("from one, ");
    await until(() => files.all.get("/letter.txt")!.text.includes("from one"));
    await wait(3_000);
    if (!engine) {
      other.type("from the other, ", 5);
      await until(() => files.all.size === 2, 12_000);
      check(`${name}: words written while the app opens the newer one are kept beside`, Boolean(files.all.get("/letter (2).txt")?.text.includes("from the other")), [...files.all.keys()]);
    } else {
      check(`${name}: the newer one shows when the app has it`, await other.shows("from one", 12_000));
    }
    check(`${name}: and the first one's stay in the file`, files.all.get("/letter.txt")!.text.startsWith("from one, "), files.all.get("/letter.txt")!.text.slice(0, 40));
    await done();
  }

  {
    const { files, one, other, done } = await pair(false);
    other.opensIn(9_000);
    one.type("from one, ");
    check("one that comes late still takes the place of the older one", await other.shows("from one", 30_000));
    await wait(2_000);
    const { documents } = await other.app();
    check("which is closed", documents.length === 1 && files.all.size === 1, documents.map((doc) => doc.id));
    await done();
  }

  for (const engine of [true, false]) {
    const name = engine ? "WordCraft's way" : "PdfCraft's way";
    const { files, one, other, done } = await pair(engine);
    files.put("/b/letter.txt", "another letter");
    one.open("/b/letter.txt");
    await one.shows("another letter");
    await wait(1_000);
    // Two of one name: each is saved in its own folder, also from behind.
    one.type("this one, ");
    await wait(50);
    one.go(0);
    check(`${name}: of two files of one name each is saved as itself`, await until(() => files.all.get("/b/letter.txt")!.text === "this one, another letter", 10_000), [...files.all].map(([path, file]) => `${path}: ${file.text.slice(0, 20)}`));
    await wait(3_000);
    check(`${name}: and only that`, files.all.get("/letter.txt")!.text.startsWith("line 1") && files.all.size === 2 && !one.title.startsWith("•"), one.title);
    one.go(1);
    one.type("saved, ");
    await wait(50);
    one.go(0, true);
    check(`${name}: also when its person saves it and is in the other one at once`, await until(() => files.all.get("/b/letter.txt")!.text.startsWith("saved, this one, "), 10_000), files.all.get("/b/letter.txt")!.text.slice(0, 30));
    await wait(3_000);
    check(`${name}: which stays as it is`, files.all.get("/letter.txt")!.text.startsWith("line 1") && files.all.size === 2 && !one.title.startsWith("•"), one.title);
    // The others go to another file while a dialog is open here.
    files.put("/other.txt", "elsewhere");
    other.dialog(true);
    other.moved("/other.txt");
    await wait(4_000);
    check(`${name}: a dialog holds a file back that another screen opened`, (await other.app()).front.name === "letter.txt");
    other.dialog(false);
    check(`${name}: and it opens after that`, await other.shows("elsewhere"));
    await done();
  }

  {
    const { files, one, done } = await pair();
    const leaves = (): boolean => window.dispatchEvent(new Event("beforeunload", { cancelable: true }));
    check("a page with nothing to lose is left without a question", leaves());
    files.stuck = true;
    one.type("on a line where nothing moves, ");
    await wait(4_000);
    check("one whose words are on their way asks", !leaves());
    await wait(60_000);
    check("a line that is stuck is given up", one.title === "• letter.txt — WordCraft" && one.said.join() === "Could not save letter.txt: the server does not answer", [one.title, one.said]);
    check("and the page still asks", !leaves());
    files.stuck = false;
    check("then it is saved", await until(() => files.all.get("/letter.txt")!.text.startsWith("on a line where nothing moves, "), 30_000));
    await wait(1_500);
    check("and nobody is asked any more", leaves() && one.title === "letter.txt — WordCraft", one.title);
    await done();
  }

  {
    const { files, one, done } = await pair(false);
    files.put("/other.txt", "another document");
    one.opensIn(9_000);
    one.open("/other.txt");
    await wait(7_000);
    check("the window says what is in front while the app opens another file", one.title === "letter.txt — WordCraft" && (await one.app()).front.name === "letter.txt", one.title);
    check("which comes to the front when it is there", (await one.shows("another document", 10_000)) && (await until(() => one.title === "other.txt — WordCraft")), one.title);
    await done();
  }

  {
    const { files, one, other, done } = await pair();
    // The answers of saves do not come: the window finds its own save again.
    files.lost = true;
    one.type("first, ");
    await until(() => files.all.get("/letter.txt")!.text.includes("first"));
    one.type("second, ");
    await wait(6_000);
    files.lost = false;
    check("a save whose answer was lost is no other's", await until(() => files.all.get("/letter.txt")!.text.startsWith("second, first, "), 60_000), files.all.get("/letter.txt")!.text.slice(0, 40));
    await wait(1_500);
    check("the window goes on in its file", files.all.size === 1 && one.title === "letter.txt — WordCraft" && !one.note(), [one.title, [...files.all.keys()].join()]);
    check("and the other one follows", await other.shows("second, first, "));
    await done();
  }

  {
    const { files, one, other, done } = await pair();
    // The connection is down, and somebody else signs in on this page.
    files.broken = new ApiError(0, "network_error", "Upload connection failed");
    one.type("mine alone, ");
    await until(() => one.said.length > 0);
    other.close();
    one.user = null;
    one.close();
    files.broken = null;
    one.user = { id: 2 };
    await wait(60_000);
    check("what waits is not saved into another account", files.all.get("/letter.txt")!.text.startsWith("line 1") && files.all.size === 1, files.all.get("/letter.txt")!.text.slice(0, 40));
    one.user = { id: 1 };
    check("it is once its person is back", await until(() => files.all.get("/letter.txt")!.text.startsWith("mine alone, "), 60_000));
    check("who is told", one.said.at(-1) === "Saved letter.txt", one.said);
    await done();
  }

  for (const engine of [true, false]) {
    const name = engine ? "WordCraft's way" : "PdfCraft's way";
    const { files, one, done } = await pair(engine);
    files.put("/other.txt", "another document");
    one.open("/other.txt");
    await one.shows("another document");
    await wait(1_000);
    // Two documents, and the keyboard is quicker than the line.
    one.type("in the other, ");
    one.go(0, true);
    await wait(100);
    one.type("in the letter, ");
    one.go(1, true);
    await until(() => files.all.get("/letter.txt")!.text.startsWith("in the letter") && files.all.get("/other.txt")!.text.startsWith("in the other"));
    check(`${name}: a save goes to the file of its document, also when another one is in front by then`, files.all.get("/letter.txt")!.text.startsWith("in the letter, line 1") && files.all.get("/other.txt")!.text === "in the other, another document" && files.all.size === 2, [...files.all].map(([path, file]) => `${path}: ${file.text.slice(0, 30)}`));
    // Saved and closed in one go.
    one.type("and closed, ");
    one.go(0, true, true);
    check(`${name}: also when it is closed right after`, await until(() => files.all.get("/other.txt")!.text.startsWith("and closed, in the other, "), 5_000), files.all.get("/other.txt")!.text.slice(0, 40));
    check(`${name}: which asks nobody`, one.said.length === 0 && files.all.size === 2 && (await one.app()).documents.length === 1, one.said);
    one.open("/other.txt");
    await one.shows("and closed, ");
    await wait(1_000);
    // Left with changes: it is saved from behind the one they went to.
    one.type("left so, ");
    await wait(50);
    one.go(0);
    check(`${name}: a document that was left with changes is saved too`, await until(() => files.all.get("/other.txt")!.text.startsWith("left so, "), 10_000));
    await wait(800);
    const { front } = await one.app();
    check(`${name}: behind the one they are in`, front.name === "letter.txt" && !front.dirty, front.name);
    await done();
  }

  {
    const { files, one, other, done } = await pair();
    // RAST AI handed over a letter that is in no file yet, and its person opens the letter.
    files.broken = new ApiError(0, "network_error", "Upload connection failed");
    await one.request("rast.open", { name: "letter.txt", path: "/letter.txt", bytes: btoa("by RAST AI"), unsaved: true });
    one.open("/letter.txt");
    await wait(2_000);
    check("a document that is in no file yet is not closed for the file's", (await one.app()).documents.some((doc) => doc.text === "by RAST AI") && (await one.app()).front.text === "by RAST AI");
    files.broken = null;
    check("it is saved", await until(() => files.all.get("/letter.txt")!.text === "by RAST AI", 60_000));
    // The person goes on in it: it saves itself as before.
    one.type("and me, ");
    check("and saves itself from then on", await until(() => files.all.get("/letter.txt")!.text === "and me, by RAST AI"), files.all.get("/letter.txt")!.text.slice(0, 40));
    check("also on the other screen", await other.shows("and me, by RAST AI"));
    await done();
  }

  {
    const { files, one, other, done } = await pair();
    // A new document, whose first save fails while somebody else makes a file of that name.
    await one.request("engine.execute", { command: "file.new" });
    one.type("mine");
    await wait(50);
    files.broken = new ApiError(0, "network_error", "Upload connection failed");
    await one.request("engine.execute", { command: "file.save" });
    await until(() => one.said.length > 0);
    files.put("/new.txt", "theirs");
    files.broken = null;
    check("a new document does not take the place of a file that came meanwhile", await until(() => files.all.get("/new (2).txt")?.text === "mine", 60_000) && files.all.get("/new.txt")!.text === "theirs", [...files.all.keys()]);
    // One that is nowhere (its dialog was closed) leaves the others alone.
    await wait(5_000);
    await one.request("engine.execute", { command: "file.new" });
    await wait(4_000);
    one.go(9, true);
    await wait(500);
    one.go(0);
    await wait(500);
    const files0 = files.all.size;
    check("one that is in no file is marked", one.title.startsWith("• "), one.title);
    other.type("from the other, ");
    check("and the letter behind it follows all the same", await one.shows("from the other"));
    await wait(5_000);
    check("without a version of its own", files.all.size === files0, [...files.all.keys()]);
    await done();
  }

  for (const engine of [true, false]) {
    const name = engine ? "WordCraft's way" : "PdfCraft's way";
    const { files, one, other, done } = await pair(engine);
    other.dialog(true);
    one.type("written, ");
    await until(() => files.all.get("/letter.txt")!.text.startsWith("written, "));
    await wait(4_000);
    check(`${name}: the document stays while a dialog of the app is open over it`, (await other.app()).front.text.startsWith("line 1"));
    other.dialog(false);
    check(`${name}: and is read again after it`, await other.shows("written, "));
    await done();
  }

  {
    const { one, other, done } = await pair();
    one.type("a, ");
    await wait(200);
    one.type("b, ");
    check("the others see that somebody writes in the page", one.writing.join() === "true", one.writing);
    await wait(6_500);
    check("and that they stopped", one.writing.join() === "true,false", one.writing);
    check("who only looks is not said to write", other.writing.length === 0, other.writing);
    await done();
  }
}

run()
  .catch((error) => check("ran", false, error instanceof Error ? error.stack : error))
  .finally(() => {
    wm.destroy();
    finish();
  });
