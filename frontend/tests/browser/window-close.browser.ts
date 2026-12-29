// What an app started ends with its window, in a real browser: at the window's
// close, or as soon as the app has loaded when its window was closed before.
// (Terminals went on asking the server, and Notepad kept its timer, for every
// window ever closed.)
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
const settled = (): Promise<void> => new Promise((resolve) => setTimeout(resolve, 50));

async function run(): Promise<void> {
  const ended: string[] = [];
  const app = (id: string) => ({ id, name: id, icon: "code" });

  const open = wm.open(app("open"), null, (mount) => {
    mount.onDispose(() => {
      ended.push("first");
      throw new Error("this one fails");
    });
    mount.onDispose(() => ended.push("second"));
    mount.onDispose(() => ended.push("taken back"))();
  });
  await settled();
  check("nothing ends while the window is open", ended.length === 0, ended);
  open.close();
  await settled();
  check("all of it ends with the window, also after one that fails", ended.join() === "first,second", ended);

  ended.length = 0;
  let loaded: () => void = () => {};
  const early = wm.open(app("early"), null, async (mount) => {
    await new Promise<void>((resolve) => (loaded = resolve));
    mount.onDispose(() => ended.push("late"));
  });
  await settled();
  early.close();
  await settled();
  check("an app that still loads has nothing to end yet", ended.length === 0, ended);
  loaded();
  await settled();
  check("it ends once it has loaded, its window closed before", ended.join() === "late", ended);
  check("no window is left", wm.list().length === 0, wm.list().length);
}

run()
  .catch((error) => check("ran", false, error))
  .finally(() => {
    wm.destroy();
    finish();
  });
