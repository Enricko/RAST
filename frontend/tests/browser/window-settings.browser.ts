// What somebody sets without typing (a box, an entry of a list, a tab, a part
// that folds) and what an app shows by choice, in a real browser: another
// page gets it by the same names, and an app hears of it as from a person.
import { carryOut } from "../../src/core/dom";
import { changesSent, countChanges } from "../../src/core/requests";
import { findSetting, isFormSetting, readSetting, settingAt, settingName, writeSetting } from "../../src/shell/window-settings";
import { ViewTracker, type WindowView } from "../../src/shell/window-view";
import { check, finish } from "./harness";

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

const FORM = `
  <label><input type="checkbox" class="box"> Hidden files</label>
  <select class="list" aria-label="Period"><option value="d">Day</option><option value="w">Week</option></select>
  <details class="part"><summary>More</summary><p>Text</p></details>
  <div role="tablist" class="tabs"><button role="tab" aria-selected="true">One</button><button role="tab" aria-selected="false">Two</button></div>
  <button class="fold" aria-expanded="false" title="Folder a"></button>
  <button class="menu" aria-expanded="false" aria-haspopup="menu">Menu</button>
  <div data-looks="own"><input type="checkbox" class="own" aria-label="Own"></div>`;

/** An app that draws what was chosen. */
function app(): { root: HTMLElement; heard: string[] } {
  const root = document.createElement("div");
  root.innerHTML = FORM;
  document.body.append(root);
  const heard: string[] = [];
  root.querySelector(".box")!.addEventListener("change", () => heard.push("box"));
  root.querySelector(".list")!.addEventListener("change", (event) => heard.push(`list ${(event.target as HTMLSelectElement).value}`));
  const tabs = [...root.querySelectorAll('[role="tab"]')];
  for (const tab of tabs) tab.addEventListener("click", () => tabs.forEach((one) => one.setAttribute("aria-selected", String(one === tab))));
  const fold = root.querySelector(".fold")!;
  fold.addEventListener("click", () => fold.setAttribute("aria-expanded", String(fold.getAttribute("aria-expanded") !== "true")));
  return { root, heard };
}

async function run(): Promise<void> {
  const [here, there] = [app(), app()];
  const at = (which: { root: HTMLElement }, selector: string): HTMLElement => which.root.querySelector(selector) as HTMLElement;
  const name = (selector: string): string => settingName(settingAt(at(here, selector), here.root)!, here.root)!;

  check("a menu and an app's own part are left out", settingAt(at(here, ".menu"), here.root) === null && settingAt(at(here, ".own"), here.root) === null);
  check("a form is told from what only shows", isFormSetting(name(".box")) && isFormSetting(name(".list")) && !isFormSetting(name(".fold")) && !isFormSetting(name("summary")));

  (at(here, ".box") as HTMLInputElement).checked = true;
  (at(here, ".list") as HTMLSelectElement).value = "w";
  (at(here, ".part") as HTMLDetailsElement).open = true;
  at(here, ".tabs").querySelectorAll<HTMLElement>("button")[1]!.click();
  at(here, ".fold").click();
  for (const selector of [".box", ".list", "summary", '[role="tab"]', ".fold"]) {
    const key = name(selector);
    const value = readSetting(findSetting(here.root, key)!)!;
    const other = findSetting(there.root, key);
    check(`${key} is found on the other page and set there`, other !== null && writeSetting(other, value) && readSetting(other) === value, value);
  }
  check("the app there heard of it as from a person", there.heard.join() === "box,list w", there.heard.join());
  check("an entry that is not in the list yet waits", !writeSetting(at(there, ".list"), '["m"]') && (at(there, ".list") as HTMLSelectElement).value === "w");

  // Kept with the window, shown when it opens again, also for what the app draws later.
  const late = app();
  const box = at(late, ".box").closest("label")!;
  box.remove();
  const view = new ViewTracker(late.root, () => undefined);
  const saved: WindowView = { scroll: [], fields: [{ field: name(".box"), value: "1" }, { field: name(".fold"), value: "1" }, { field: '=view', value: '"large"' }] };
  view.apply(saved, false);
  await wait(50);
  late.root.prepend(box);
  await wait(400);
  check("what the app draws later gets its value", (box.querySelector("input") as HTMLInputElement).checked && at(late, ".fold").getAttribute("aria-expanded") === "true");

  // A look the app says later finds what was kept.
  let shown: unknown = null;
  let mine = "small";
  const chose = view.look("view", { read: () => mine, show: (value) => void (shown = value) });
  check("a look is shown to the app that says it", shown === "large", String(shown));
  mine = "tiles";
  chose();
  const words = (): string => (view.capture()?.fields ?? []).map(({ field, value }) => `${field}=${value}`).join(" ");
  check("and told when the person chose another", words().includes('=view="tiles"'), words());

  // An app that draws its part anew, and names the button after what it does.
  const fold = at(late, ".fold");
  const drawn = fold.cloneNode(true) as HTMLElement;
  fold.replaceWith(drawn);
  check("a part drawn anew is still followed", words().includes("#open|Folder a|0=1"), words());
  drawn.title = "Hide Folder b";
  const hide = settingName(drawn, late.root);
  drawn.title = "Show Folder b";
  check("a button that says what it does next keeps its name", hide === settingName(drawn, late.root) && hide === "#open|Folder b|0", String(hide));
  drawn.title = "Folder a";

  // Once its app saves something, the form's boxes are the app's; what is folded stays.
  countChanges(window);
  const before = changesSent();
  check("they are kept until then", words().includes("#box|"), words());
  view.setNow();
  await fetch("data:text/plain,", { method: "POST" }).catch(() => undefined);
  check("a change that is sent counts", changesSent() === before + 1);
  // A button of the app's that brings another tab to the front.
  const go = document.createElement("button");
  go.textContent = "Unlock";
  go.addEventListener("click", () => at(late, '[role="tab"]').click());
  late.root.append(go);
  at(late, '[role="tab"]:last-child').click();
  await wait(300);
  carryOut(go, new MouseEvent("click", { bubbles: true, cancelable: true }));
  await wait(400);
  check("a tab a button brings to the front", words().includes("One"), words());
  check("a box that was saved is kept no longer, a fold is", !words().includes("#box|") && words().includes("#open|"), words());
  view.dispose();
}

void run().then(finish, (error) => {
  check("the page runs", false, String(error));
  finish();
});
