// Several people on one desktop, in a real browser: what an app does in a
// window behind the one in use (it opened on another screen, and focuses its
// field) leaves the keyboard here where it is.
import css from "../../src/styles/base.css";
import { WindowManager } from "../../src/core/wm";
import { Keyboard } from "../../src/shell/together/keyboard";
import { check, finish } from "./harness";

const style = document.createElement("style");
style.textContent = css;
document.head.append(style);
const layer = document.createElement("div");
layer.style.cssText = "position:fixed;inset:0";
const search = document.createElement("input");
document.body.append(layer, search);

let keyboard: Keyboard | null = null;
const wm = new WindowManager(layer, { onChange: () => keyboard?.look(), onFrameFocus: (frame) => keyboard?.took(frame) ?? true });
const id = (appId: string): string => wm.list().find((win) => win.appId === appId)?.id ?? "";
const body = (appId: string): HTMLElement => wm.element(id(appId))?.querySelector<HTMLElement>(":scope > .win-body") as HTMLElement;
const fields = new Map<string, HTMLTextAreaElement>();
const field = (appId: string): HTMLTextAreaElement => fields.get(appId) as HTMLTextAreaElement;
const open = (appId: string, background = false): void => {
  wm.open(
    { id: appId, name: appId, icon: "file" },
    null,
    (ctx) => {
      const area = document.createElement("textarea");
      fields.set(appId, area);
      ctx.contentEl.append(area);
    },
    background ? { background: true } : {},
  );
};
const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));
const active = (): string => document.activeElement?.id || document.activeElement?.tagName || "";

keyboard = new Keyboard({
  windows: layer,
  *contents() {
    for (const { id: win } of wm.list()) {
      const content = wm.element(win)?.querySelector<HTMLElement>(":scope > .win-body");
      if (content) yield [win, content] as const;
    }
  },
  front: () => wm.focusedWindowId(),
});

async function run(): Promise<void> {
  open("mine");
  field("mine").focus();
  keyboard?.start();
  open("theirs", true);
  field("theirs").focus();
  check("a window opened elsewhere leaves the keyboard here", document.activeElement === field("mine"), active());

  // The same for a page in a frame.
  const frame = document.createElement("iframe");
  const loaded = new Promise((resolve) => frame.addEventListener("load", resolve, { once: true }));
  frame.srcdoc = "<textarea></textarea>";
  body("theirs").append(frame);
  await loaded;
  frame.contentDocument?.querySelector("textarea")?.focus();
  frame.contentWindow?.focus();
  await wait(350);
  check("so does a page in its frame", document.activeElement === field("mine") && wm.focusedWindowId() === id("mine"), active());

  // The pointer over it: a click there is meant.
  const mouse = (at: Element): boolean => at.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }));
  mouse(field("theirs"));
  field("theirs").focus();
  check("a window under the pointer takes the keyboard", document.activeElement === field("theirs"), active());
  mouse(field("mine"));
  field("mine").focus();
  check("and gives it back", document.activeElement === field("mine") && body("theirs").inert, active());

  // It comes forward (the taskbar, nobody typing here).
  wm.setStack([id("mine"), id("theirs")], id("theirs"));
  field("theirs").focus();
  check("a window that comes forward takes the keyboard", document.activeElement === field("theirs"), active());

  // Typing in a panel of the desktop: every window is behind it.
  search.id = "search";
  mouse(search);
  search.focus();
  field("theirs").focus();
  field("mine").focus();
  check("a field of the desktop itself keeps it too", document.activeElement === search, active());
  search.blur();

  wm.setStack([id("theirs"), id("mine")], id("mine"));
  field("mine").focus();

  // A finger: a tap has to reach what is in the window behind, so that is not
  // `inert`; the focus is guarded all the same.
  const touch = (at: Element): boolean => at.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "touch" }));
  touch(field("mine"));
  check("a finger reaches the windows behind", !body("theirs").inert && !body("mine").inert, active());
  field("theirs").focus();
  check("and the keyboard stays all the same", document.activeElement === field("mine"), active());
  touch(field("theirs"));
  field("theirs").focus();
  check("until it taps there", document.activeElement === field("theirs"), active());
  touch(field("mine"));
  field("mine").focus();
  field("mine").dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }));
  const held = body("theirs").inert;
  keyboard?.stop();
  check("alone again, every window takes it", held && !body("theirs").inert && !body("mine").inert, held);
  field("theirs").focus();
  check("as before", document.activeElement === field("theirs"), active());
}

run()
  .catch((error) => check("ran", false, error))
  .finally(() => {
    wm.destroy();
    finish();
  });
