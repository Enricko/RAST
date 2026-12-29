// One document of a web app (WordCraft, PdfCraft) open on two screens, in a
// real browser: each follows what the other saves where its person is in it,
// and what both write at once is all kept. (Virtual time: 180000 ms)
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
