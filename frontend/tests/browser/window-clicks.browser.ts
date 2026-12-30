// A dialog an app opens without a name of its own: another page opens it by
// the same click, closes it with it, and changes nothing by it.
import { changesSent, countChanges } from "../../src/core/requests";
import { contextMenu, modal, sessionsFor } from "../../src/core/ui";
import { BY_CLICK, WindowClicks, controlName, findControl } from "../../src/shell/window-clicks";
import { WindowDialogs, type SavedDialog } from "../../src/shell/window-dialogs";
import { check, finish } from "./harness";

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

interface Page {
  frame: HTMLElement;
  root: HTMLElement;
  dialogs: WindowDialogs;
  sent: string[];
  open(): string[];
}

const clicks = new WeakMap<HTMLElement, WindowClicks>();
sessionsFor((owner) => clicks.get(owner)?.session() ?? null);

function page(changed: (saved: SavedDialog[]) => void): Page {
  const frame = document.createElement("div");
  frame.className = "window is-focused";
  frame.innerHTML = `<div class="root"><button class="new">New connection</button><button class="save">Save</button><button class="more">More</button>
    <ul><li class="a">Table a</li><li class="b">Table b</li></ul><button class="late">Slow</button></div>`;
  document.body.append(frame);
  const root = frame.querySelector<HTMLElement>(".root")!;
  const dialogs: WindowDialogs = new WindowDialogs(() => changed(dialogs.capture() ?? []), root);
  clicks.set(frame, new WindowClicks(frame, dialogs));
  dialogs.mounted();
  const sent: string[] = [];
  const show = (title: string) => modal({ title, body: h(title), within: root });
  const h = (title: string): HTMLElement => {
    const body = document.createElement("div");
    body.innerHTML = `<label>Name <input name="name"></label><button class="inner">Details of ${title}</button>`;
    body.querySelector(".inner")!.addEventListener("click", () => show("Details"));
    return body;
  };
  const at = (selector: string): HTMLElement => root.querySelector<HTMLElement>(selector)!;
  at(".new").addEventListener("click", () => show("New connection"));
  at(".save").addEventListener("click", () => {
    void window.fetch("/api/x", { method: "POST" }).then(() => sent.push("saved"), () => sent.push("refused"));
    show("Saved");
  });
  at(".late").addEventListener("click", () => void wait(200).then(() => show("Slow")));
  at(".more").addEventListener("click", () => contextMenu(10, 10, [{ label: "Import", onClick: () => void show("Import") }]));
  for (const one of ["a", "b"]) at(`.${one}`).addEventListener("contextmenu", (event) => {
    event.preventDefault();
    contextMenu(10, 10, [{ label: "Rename", onClick: () => void show(`Rename ${one}`) }]);
  });
  return { frame, root, dialogs, sent, open: () => [...frame.querySelectorAll(".modal-backdrop:not(.modal-leaving) .modal-title")].map((el) => el.textContent ?? "") };
}

async function run(): Promise<void> {
  window.fetch = () => Promise.resolve(new Response("{}"));
  countChanges();
  let relay = true;
  const here: Page = page((saved) => relay && there?.dialogs.apply(saved, true));
  const there: Page = page((saved) => relay && here.dialogs.apply(saved, true));
  // (A click a person makes: the browser's own are trusted, these say so.)
  const { carryOut } = await import("../../src/core/dom");
  const click = (el: Element): void => void carryOut(el, new MouseEvent("click", { bubbles: true, cancelable: true }));
  const at = (which: Page, selector: string): HTMLElement => which.frame.querySelector<HTMLElement>(selector)!;

  check("a control is found by its name", findControl(there.frame, controlName(at(here, ".b"), here.frame)!) === at(there, ".b"));

  click(at(here, ".new"));
  await wait(200);
  check("a click's dialog opens on the other page", there.open().join() === "New connection", there.open());
  click(at(here, ".modal .inner"));
  await wait(300);
  check("and one opened from it", there.open().join() === "New connection,Details", there.open());
  for (const close of [...here.frame.querySelectorAll(".modal-close")].reverse()) click(close);
  await wait(300);
  check("closed on one, closed on the other", there.open().length === 0 && here.open().length === 0, [here.open(), there.open()]);

  click(at(here, ".late"));
  await wait(700);
  check("one that loads something first", there.open().join() === "Slow", there.open());
  click(at(there, ".modal-close"));
  await wait(200);
  check("the other page closes it, too", here.open().length === 0, here.open());

  click(at(here, ".more"));
  await wait(60);
  click(document.querySelector('[role="menuitem"]')!);
  await wait(500);
  check("from a menu", there.open().join() === "Import" && here.open().join() === "Import", [here.open(), there.open()]);
  click(at(here, ".modal-close"));
  await wait(200);

  void carryOut(at(here, ".b"), new MouseEvent("contextmenu", { bubbles: true, cancelable: true }));
  await wait(60);
  click(document.querySelector('[role="menuitem"]')!);
  await wait(500);
  check("from the menu of an entry, for the same entry", there.open().join() === "Rename b", there.open());
  click(at(here, ".modal-close"));
  await wait(200);

  const before = changesSent();
  click(at(here, ".save"));
  await wait(400);
  check("a click that changed something is one page's", here.open().join() === "Saved" && there.open().length === 0 && changesSent() === before + 1, [here.open(), there.open()]);
  click(at(here, ".modal-close"));
  await wait(200);

  // Should another page ask for such a click after all, nothing is sent.
  relay = false;
  there.dialogs.apply([{ name: BY_CLICK, params: { c: controlName(at(there, ".save"), there.frame) } }], true);
  await wait(300);
  check("done again, a click changes nothing", there.sent.join() === "refused" && changesSent() === before + 1, [there.sent, changesSent() - before]);

  // A program's own click is nobody's.
  relay = true;
  there.dialogs.apply([], true);
  await wait(200);
  at(here, ".new").click();
  await wait(300);
  check("a dialog the app opens by itself stays where it is", here.open().join() === "New connection" && there.open().length === 0, [here.open(), there.open()]);
}

void run().then(finish, (error) => {
  check("no error", false, String((error as Error)?.stack ?? error));
  finish();
});
