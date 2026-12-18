// Windows with a frame (VS Code, a web page) in a real browser: a window that
// comes forward without a click in it (the same account's other browser,
// the taskbar's menu) takes the focus from a frame in another window, so a
// click back in that frame changes the focus and brings its window forward.
import css from "../../src/styles/base.css";
import { WindowManager } from "../../src/core/wm";
import { check, finish } from "./harness";

const style = document.createElement("style");
style.textContent = css;
document.head.append(style);
const layer = document.createElement("div");
layer.style.cssText = "position:fixed;inset:0";
document.body.append(layer);

const wm = new WindowManager(layer);
let frame!: HTMLIFrameElement;
const code = wm.open({ id: "code", name: "VS Code", icon: "code" }, null, (ctx) => {
  frame = document.createElement("iframe");
  frame.srcdoc = "<textarea></textarea>";
  ctx.contentEl.append(frame);
});
const panel = wm.open({ id: "cp", name: "Control Panel", icon: "settings" }, null, (ctx) => {
  ctx.contentEl.append(document.createElement("button"));
});
const id = (appId: string): string => wm.list().find((win) => win.appId === appId)?.id ?? "";
const front = (): string => wm.list().find((win) => win.focused)?.appId ?? "";
const typeInFrame = (): void => frame.contentDocument?.querySelector("textarea")?.focus();
const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

frame.addEventListener("load", async () => {
  try {
    // The frame takes the focus: its window comes forward.
    typeInFrame();
    await wait(400);
    check("a frame that takes the focus brings its window forward", front() === "code", front());

    // The other browser brings Control Panel forward.
    wm.setStack([id("code"), id("cp")], id("cp"));
    check("a window brought forward from elsewhere takes the focus from the frame", document.activeElement !== frame, document.activeElement?.tagName);
    typeInFrame();
    await wait(400);
    check("a click back in the frame then brings VS Code forward", front() === "code", front());

    // The same from the taskbar (focus without a click in the window).
    panel.focus();
    check("the taskbar bringing a window forward takes the focus from the frame", document.activeElement !== frame, document.activeElement?.tagName);
    typeInFrame();
    await wait(400);
    check("and VS Code comes forward again", front() === "code", front());

    // A frame's own window keeps its frame's focus.
    code.focus();
    check("focusing the frame's own window leaves the focus in the frame", document.activeElement === frame, document.activeElement?.tagName);
  } catch (error) {
    check("ran", false, error);
  }
  wm.destroy();
  finish();
});
