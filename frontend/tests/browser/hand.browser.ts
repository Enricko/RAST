// An AI program uses the desktop: what a look says, that a number stays with
// its thing, what clicks and words do, and what stays closed to it.
// (Virtual time: 60000 ms)
import { byPerson } from "../../src/core/dom";
import { CodedError } from "../../src/core/coded-error";
import { WindowManager } from "../../src/core/wm";
import { startHand } from "../../src/shell/hand";
import { check, finish } from "./harness";

const desktop = document.createElement("div");
desktop.style.cssText = "position:fixed;inset:0";
const layer = document.createElement("div");
layer.style.cssText = "position:absolute;inset:0";
desktop.append(layer);
document.body.append(desktop);
const style = document.createElement("style");
style.textContent = ".window{position:absolute;background:#fff}.is-minimized{display:none}.together-layer{position:absolute;inset:0;pointer-events:none}[hidden]{display:none!important}";
document.head.append(style);

const wm = new WindowManager(layer);
const done: string[] = [];
const html: Record<string, string> = {
  files: `<h2>Documents</h2><p>2 items <button class="new"><span>New</span><span class="menu-item-shortcut">Ctrl+N</span></button></p>
    <ul>${["a.txt", "b.txt"].map((name) => `<li role="row" draggable="true"><b>${name}</b> 3 KB <button>Star</button></li>`).join("")}</ul>
    <label>Name <input class="name" value="old"></label><label>Secret <input type="password" value="hunter2"></label>
    <select aria-label="Sort"><option value="n">Name</option><option value="s">Size</option></select><button disabled>Paste</button><p style="display:none">not shown</p><div class="xterm">root#</div>`,
  terminal: `<button>Run</button>`,
};
const apps = Object.keys(html).map((id) => ({ id, name: id === "files" ? "File Station" : "Terminal", icon: "x", description: "", mount: () => ({}) }));
const guarded = new Set<string>();
let stops = 0;
const open = (id: string): void => {
  const app = apps.find((one) => one.id === id)!;
  wm.open(app, null, (ctx) => void (ctx.contentEl.innerHTML = html[id]!));
};
const hand = startHand({
  desktop,
  windows: layer,
  wm,
  apps: () => apps as never,
  openApp: (id, params) => {
    done.push(`open ${id} ${JSON.stringify(params ?? null)}`);
    open(id);
  },
  idOf: (key) => key,
  keyOf: (id) => id,
  guarded: (id) => guarded.has(id),
  tell: () => undefined,
  stopped: () => (stops += 1),
});
const run = async (method: string, params: object = {}): Promise<string> => {
  try {
    return (await hand.run("Claude", method, params)).text;
  } catch (error) {
    return `!${error instanceof CodedError ? error.code : "error"}: ${(error as Error).message}`;
  }
};
const numberOf = (text: string, what: RegExp): number => Number(text.split("\n").map((line) => line.trim()).find((line) => what.test(line))?.match(/^\d+/)?.[0]);

void (async () => {
  try {
    check("nothing is open", /no window is open/.test(await run("hand.windows")));
    const opened = await run("hand.open", { app: "file station", path: "/Documents" });
    check("an app opens by its name, with a folder", opened.startsWith("w1 files") && done[0] === 'open files {"path":"/Documents"}', `${opened} ${done[0]}`);
    const body = layer.querySelector<HTMLElement>(".window .win-body")!;
    body.addEventListener("click", (event) => done.push(`click ${(event.target as Element).textContent?.trim()} ${byPerson(event)}`));
    body.addEventListener("dblclick", (event) => done.push(`double ${(event.target as Element).closest("li")?.querySelector("b")?.textContent}`));

    const look = await run("hand.look");
    check("a heading and words", look.includes("# Documents") && look.includes("2 items"), look);
    check("a button without its keys", /\d+ button "New"\n/.test(look), look);
    check("a row with what is in it", /\d+ row "a\.txt 3 KB"\n\s+\d+ button "Star"/.test(look), look);
    check("fields and choices say what stands in them", /field "Name" = "old"/.test(look) && /choice "Sort" = "Name" of Name \| Size/.test(look), look);
    check("a password is not said", !look.includes("hunter2") && look.includes("only the person types a password"), look);
    check("nothing hidden, no shell", !look.includes("not shown") && !look.includes("root#"), look);
    check("what cannot be used says so", /button "Paste" \(cannot be used now\)/.test(look), look);
    const found = await run("hand.look", { find: "b.txt" });
    check("a search in a look", /row "b\.txt/.test(found) && !found.includes("a.txt"), found);

    const row = numberOf(look, /row "b\.txt/);
    done.length = 0;
    await run("hand.click", { on: row, double: true });
    check("a double click reaches the row, as a person's", done.includes("double b.txt") && done.some((one) => one.startsWith("click") && one.endsWith("true")), done.join());

    // The list draws itself anew: the same number is the same file.
    const list = body.querySelector("ul")!;
    list.innerHTML = list.innerHTML;
    done.length = 0;
    await run("hand.click", { on: row, double: true });
    check("a number stays with its thing", done.includes("double b.txt"), done.join());
    list.innerHTML = '<li role="row"><b>c.txt</b></li>';
    const gone = await run("hand.click", { on: row });
    check("a thing that is gone is not guessed", gone.includes("look again"), gone);

    const name = body.querySelector<HTMLInputElement>(".name")!;
    let typed = 0;
    name.addEventListener("input", () => (typed += 1));
    await run("hand.type", { on: numberOf(look, /field "Name"/), text: "new name" });
    check("words are written over", name.value === "new name" && typed > 1, name.value);
    await run("hand.type", { on: numberOf(look, /field "Name"/), text: " two", add: true });
    check("or after", name.value === "new name two", name.value);
    await run("hand.type", { on: numberOf(look, /choice "Sort"/), text: "size" });
    check("a choice is chosen by its words", body.querySelector("select")!.value === "s");
    const secret = await run("hand.type", { on: numberOf(look, /password "Secret"/), text: "x" });
    check("no password is typed", secret.startsWith("!closed") && body.querySelector<HTMLInputElement>('[type="password"]')!.value === "hunter2", secret);
    check("a thing that is off is not pressed", (await run("hand.click", { on: numberOf(look, /button "Paste"/) })).includes("cannot be used now"));

    // The account's own questions.
    const asks = document.createElement("div");
    asks.className = "cli-asks";
    asks.innerHTML = "<button>Allow</button>";
    desktop.append(asks);
    check("the questions are not seen", !(await run("hand.look", { window: "desktop" })).includes("Allow"));

    await run("hand.open", { app: "terminal" });
    check("a shell's window is closed to it", (await run("hand.look", { window: "terminal" })).startsWith("!closed"));
    check("the window in front of the others is looked at instead", (await run("hand.look")).startsWith("w1 files"));
    guarded.add(wm.list().find((one) => one.appId === "files")!.id);
    check("a guarded window is asked about", (await run("hand.look")).startsWith("!guarded") && (await run("hand.look", { guarded: true })).startsWith("w1 files"));
    guarded.clear();

    const bar = desktop.querySelector<HTMLElement>(".hand-bar")!;
    check("a bar says who it is", !bar.hidden && bar.textContent!.includes("Claude is using your desktop"));
    bar.querySelector("button")!.click();
    check("only a real click stops it", stops === 0 && !bar.hidden);
    await run("hand.close", { window: "w1" });
    check("a window closes", !wm.list().some((one) => one.appId === "files"));
  } catch (error) {
    check("the test ran to its end", false, (error as Error).stack);
  }
  finish();
})();
