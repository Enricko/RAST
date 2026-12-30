// A dialog an app opens without a name of its own: another page opens it by
// the same click, about the same thing, closes it with it, and changes
// nothing by it. (Virtual time: 40000 ms)
import { carryOut } from "../../src/core/dom";
import { changesSent, countChanges } from "../../src/core/requests";
import { contextMenu, modal, sessionsFor } from "../../src/core/ui";
import { BY_CLICK, WindowClicks, controlName, findControl } from "../../src/shell/window-clicks";
import { WindowDialogs, type SavedDialog } from "../../src/shell/window-dialogs";
import { WindowHold } from "../../src/shell/window-hold";
import { check, finish } from "./harness";

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

interface Page {
  frame: HTMLElement;
  root: HTMLElement;
  dialogs: WindowDialogs;
  hold: WindowHold;
  sent: string[];
  /** What the app's server says first. */
  answer: string;
  open(): string[];
}

const clicks = new WeakMap<HTMLElement, WindowClicks>();
sessionsFor((owner) => clicks.get(owner)?.session() ?? null);

function page(changed: (saved: SavedDialog[]) => void): Page {
  const frame = document.createElement("div");
  frame.className = "window is-focused";
  frame.innerHTML = `<div class="root"><button class="new">New connection</button><button class="save">Save</button><button class="after">Start</button><button class="ask">Write</button><button class="more">More</button>
    <button class="local">Add row</button><ul><li class="a"><b>Table a</b><button>Drop</button></li><li class="b"><b>Table b</b><button>Drop</button></li></ul><button class="late">Slow</button><textarea class="text"></textarea></div>`;
  document.body.append(frame);
  const root = frame.querySelector<HTMLElement>(".root")!;
  const hold = new WindowHold(frame, "/api/own");
  const dialogs: WindowDialogs = new WindowDialogs(() => changed(dialogs.capture() ?? []), root, hold);
  clicks.set(frame, new WindowClicks(frame, dialogs, hold));
  dialogs.mounted();
  const sent: string[] = [];
  const api = hold.guard({ get: () => wait(30).then(() => made.answer), post: (what: string) => window.fetch("/api/x", { method: "POST" }).then(() => void sent.push(what)), upload: (what: string) => Promise.resolve(void sent.push(what)) });
  const show = (title: string, words = "") => modal({ title, body: h(title, words), within: root });
  const h = (title: string, words: string): HTMLElement => {
    const body = document.createElement("div");
    if (words) {
      body.textContent = words;
      return body;
    }
    body.innerHTML = '<label>Name <input name="name"></label><button class="inner"></button>';
    const inner = body.querySelector(".inner")!;
    inner.textContent = `Details of ${title}`;
    inner.addEventListener("click", () => show("Details"));
    return body;
  };
  const at = (selector: string): HTMLElement => root.querySelector<HTMLElement>(selector)!;
  at(".new").addEventListener("click", () => show("New connection"));
  at(".local").addEventListener("click", () => sent.push("row"));
  at(".save").addEventListener("click", () => {
    void api.post("saved").catch(() => sent.push("refused"));
    show("Saved");
  });
  // A dialog first, what it is about right after.
  at(".after").addEventListener("click", () => {
    show("Starting");
    void wait(60).then(() => api.post("started").catch(() => sent.push("refused")));
  });
  // It looks first: a question here, straight to work there.
  at(".ask").addEventListener("click", () => {
    void api.get().then((there) => {
      if (there) return show("Replace?");
      void api.post("written").catch(() => sent.push("refused"));
      void api.upload("uploaded").catch(() => sent.push("refused"));
      void window.fetch("/api/own/write", { method: "PUT" }).then(() => sent.push("written, too"), () => sent.push("refused, too"));
      return undefined;
    });
  });
  at(".late").addEventListener("click", () => void wait(200).then(() => show("Slow")));
  at(".more").addEventListener("click", () => contextMenu(10, 10, [{ label: "Import", onClick: () => void show("Import") }]));
  for (const one of root.querySelectorAll("li")) {
    one.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      contextMenu(10, 10, [{ label: "Rename", onClick: () => void show(`Rename ${one.querySelector("b")!.textContent}`) }]);
    });
    one.querySelector("button")!.addEventListener("click", () => show("Drop it?", `${one.dataset.says ?? one.querySelector("b")!.textContent} goes.`));
  }
  const made: Page = { frame, root, dialogs, hold, sent, answer: "there", open: () => [...frame.querySelectorAll(".modal-backdrop:not(.modal-leaving) .modal-title")].map((el) => el.textContent ?? "") };
  return made;
}

async function run(): Promise<void> {
  window.fetch = () => Promise.resolve(new Response("{}"));
  countChanges();
  let relay = true;
  // (As the server hands it on: the names of a value in the order of the alphabet.)
  const sorted = (value: unknown): unknown =>
    Array.isArray(value) ? value.map(sorted) : value && typeof value === "object" ? Object.fromEntries(Object.entries(value).sort(([a], [b]) => (a < b ? -1 : 1)).map(([name, one]) => [name, sorted(one)])) : value;
  const here: Page = page((saved) => relay && there?.dialogs.apply(sorted(saved), true));
  const there: Page = page((saved) => relay && here.dialogs.apply(sorted(saved), true));
  // (A click a person makes: the browser's own are trusted, these say so.)
  const click = (el: Element): void => void carryOut(el, new MouseEvent("click", { bubbles: true, cancelable: true }));
  const at = (which: Page, selector: string): HTMLElement => which.frame.querySelector<HTMLElement>(selector)!;
  const both = (): unknown => [here.open(), there.open(), there.sent];
  const close = async (): Promise<void> => {
    for (const one of [...here.frame.querySelectorAll(".modal-backdrop:not(.modal-leaving) .modal-close")].reverse()) click(one);
    await wait(250);
  };

  check("a control is found by its name", findControl(there.frame, controlName(at(here, ".b button"), here.frame)!) === at(there, ".b button"));

  click(at(here, ".new"));
  await wait(450);
  check("a click's dialog opens on the other page", there.open().join() === "New connection", both());
  click(at(here, ".modal .inner"));
  await wait(550);
  check("and one opened from it", there.open().join() === "New connection,Details", both());
  await close();
  check("closed on one, closed on the other", there.open().length === 0 && here.open().length === 0, both());

  click(at(here, ".late"));
  await wait(1000);
  check("one that loads something first", there.open().join() === "Slow", both());
  click(at(there, ".modal-close"));
  await wait(250);
  check("the other page closes it, too", here.open().length === 0, both());
  await wait(1000);

  click(at(here, ".more"));
  await wait(60);
  click(document.querySelector('[role="menuitem"]')!);
  await wait(600);
  check("from a menu", there.open().join() === "Import" && here.open().join() === "Import", both());
  await close();

  void carryOut(at(here, ".b"), new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
  await wait(60);
  click(document.querySelector('[role="menuitem"]')!);
  await wait(600);
  check("from the menu of an entry, for the same entry", there.open().join() === "Rename Table b", both());
  const field = at(here, ".modal input") as HTMLInputElement;
  field.value = "words";
  carryOut(field, new InputEvent("input", { bubbles: true }));
  await wait(300);
  check("what is typed there follows, and it stays open", (at(there, ".modal input") as HTMLInputElement).value === "words" && here.open().length === 1, both());
  await close();

  // A new row on the other page: the same button belongs to the same row still.
  at(there, "ul").insertAdjacentHTML("afterbegin", "<li><b>Table new</b><button>Drop</button></li>");
  click(at(here, ".b button"));
  await wait(550);
  check("asked about the same row, wherever it is", there.open().join() === "Drop it?" && at(there, ".modal-body").textContent === "Table b goes.", both());
  await close();
  at(there, ".b").dataset.says = "Table x";
  click(at(here, ".b button"));
  await wait(700);
  check("one that asks about something else there closes at once", there.open().length === 0 && here.open().join() === "Drop it?", both());
  await close();

  const before = changesSent();
  click(at(here, ".save"));
  await wait(550);
  check("a click that changed something is one page's", here.open().join() === "Saved" && there.open().length === 0 && changesSent() === before + 1, both());
  await close();
  click(at(here, ".after"));
  await wait(600);
  check("so is one that sends something once its dialog is open", here.open().join() === "Starting" && there.open().length === 0 && there.sent.length === 0, both());
  await close();

  // The other page's app would go straight to work.
  there.answer = "";
  click(at(here, ".ask"));
  await wait(900);
  check("done again, a click sends nothing, now or later", here.open().join() === "Replace?" && there.sent.sort().join() === "refused,refused,refused, too", both());
  there.sent.length = 0;
  await close();
  there.answer = "there";

  // Somebody works there.
  await wait(1000);
  const text = at(there, ".text") as HTMLTextAreaElement;
  click(at(here, ".new"));
  // (Both are one document here: the first page's own dialog has taken the keyboard by now.)
  await wait(60);
  text.focus();
  await wait(550);
  check("the keyboard stays with who writes there", there.open().join() === "New connection" && document.activeElement === text, both());
  await close();
  text.focus();
  void carryOut(text, new KeyboardEvent("keydown", { key: "a", bubbles: true }));
  click(at(here, ".new"));
  await wait(400);
  const soon = there.open().length;
  await wait(2700);
  check("it opens once they pause", soon === 0 && there.open().join() === "New connection", both());
  await close();
  text.blur();

  // A key opens a dialog soon after a click on something else.
  await wait(1000);
  click(at(here, ".local"));
  void carryOut(at(here, ".root"), new KeyboardEvent("keydown", { key: "n", ctrlKey: true, bubbles: true }));
  at(here, ".new").click();
  await wait(550);
  check("a dialog a key opened is not the last click's", there.open().length === 0 && there.sent.length === 0 && here.open().length === 1, both());
  await close();

  relay = false;
  there.dialogs.apply([{ name: BY_CLICK, params: { c: "nonsense", d: 1 } }], true);
  there.dialogs.apply([{ name: BY_CLICK, params: { c: ["button", "Save", "", 0], d: "Saved|" } }], true);
  await wait(400);
  check("nonsense and a click that changes something do no harm", there.sent.join() === "refused", there.sent);
}

void run().then(finish, (error) => {
  check("no error", false, String((error as Error)?.stack ?? error));
  finish();
});
