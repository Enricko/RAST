// Who gets a key first, in a real browser: the desktop, or an app whose
// window has keys of its own (`data-keys="own"`, as a code editor's).
import { followKeys, isTextField } from "../../src/core/desktop-shortcuts";
import { WindowManager } from "../../src/core/wm";
import { check, finish } from "./harness";

const layer = document.createElement("div");
document.body.append(layer);
const wm = new WindowManager(layer);
const frame = (of: Element): Element => of.closest(".window")!;
const button = (): HTMLButtonElement => document.createElement("button");

let own!: HTMLElement;
const area = document.createElement("div");
const terminal = document.createElement("div");
const tool = button();
const editor = wm.open({ id: "editor", name: "Editor", icon: "code" }, null, (ctx) => {
  own = document.createElement("div");
  own.dataset.keys = "own";
  area.tabIndex = tool.tabIndex = terminal.tabIndex = 0;
  terminal.className = "xterm";
  own.append(area, tool, terminal);
  ctx.contentEl.append(own);
});
const field = document.createElement("textarea");
const plain = button();
const notes = wm.open({ id: "notes", name: "Notes", icon: "file" }, null, (ctx) => ctx.contentEl.append(field, plain));

// The editor takes "p" and stops it, and only prevents "s".
own.addEventListener("keydown", (event) => {
  log.push(`app ${event.key}`);
  if (event.key === "p") {
    event.preventDefault();
    event.stopPropagation();
  }
  if (event.key === "s") event.preventDefault();
});
let log: string[] = [];
let waiting = false;
const stop = followKeys(window, (event) => log.push(`desktop ${event.key}`), () => waiting);
const press = (target: Element, key: string): string => {
  log = [];
  target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true }));
  return log.join(", ");
};
const is = (name: string, got: string, wanted: string): void => check(name, got === wanted, got);

editor.focus();
is("a key the app stops stays with it", press(area, "p"), "app p");
is("a key the app prevents stays with it", press(area, "s"), "app s");
is("a key the app leaves goes to the desktop after it", press(area, "d"), "app d, desktop d");
is("the same on a button of the app", press(tool, "p"), "app p");
is("a terminal in the app has every terminal's rules", press(terminal, "d"), "desktop d, app d");
is("in another window the desktop goes first", press(plain, "p"), "desktop p");
is("and in its text field", press(field, "p"), "desktop p");

// Nothing focused, or the window's frame: the key belongs to that window.
const outside = (event: KeyboardEvent): void => {
  if (event.key === "p") event.preventDefault();
};
document.addEventListener("keydown", outside);
is("nothing focused: the window in front goes first", press(document.body, "p"), "");
is("its frame focused: the same", press(frame(area), "p"), "");
is("the frame of a window without keys of its own", press(frame(field), "p"), "desktop p");
notes.focus();
is("nothing focused with that window in front", press(document.body, "p"), "desktop p");
document.removeEventListener("keydown", outside);

waiting = true;
is("the desktop waits for a key (its window switcher): it goes first", press(area, "p"), "desktop p, app p");
waiting = false;
stop();
is("stopped", press(area, "d"), "app d");

const context = (window as unknown as { EditContext?: new () => unknown }).EditContext;
check("this browser has EditContext", Boolean(context));
check("a plain element is no text field", !isTextField(area));
if (context) (area as unknown as { editContext: unknown }).editContext = new context();
check("an element with an EditContext is one", isTextField(area));
check("so is a form's field", isTextField(field));
check("a button is none", !isTextField(plain));
check("nothing is none", !isTextField(null) && !isTextField(window));

wm.destroy();
finish();
