// What somebody does on another screen, shown in a window here, in a real
// browser: words that come in leave the cursor where it is, an app's own text
// is told to it, and pointers show at the same thing in a window of another
// size.
import css from "../../src/styles/base.css";
import together from "../../src/styles/together.css";
import { rectToStage } from "../../src/core/display";
import { WindowManager } from "../../src/core/wm";
import { SpotNames } from "../../src/shell/together/place";
import { Pointers } from "../../src/shell/together/pointers";
import { ViewTracker } from "../../src/shell/window-view";
import { check, finish } from "./harness";

const style = document.createElement("style");
style.textContent = css + together;
document.head.append(style);
const layer = document.createElement("div");
layer.style.cssText = "position:fixed;inset:0";
const over = document.createElement("div");
over.className = "together-layer";
document.body.append(layer, over);

// (Nothing is painted here: frames come by the clock.)
window.requestAnimationFrame = (draw) => window.setTimeout(() => draw(performance.now()), 16);
window.cancelAnimationFrame = (id) => window.clearTimeout(id);

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));
const near = (a: number, b: number): boolean => Math.abs(a - b) < 2;

async function run(): Promise<void> {
  const wm = new WindowManager(layer);
  const bodies: HTMLElement[] = [];
  const open = (id: string, w: number): void => {
    wm.open({ id, name: id, icon: "file", defaultSize: { w, h: 420 }, minSize: { w: 300, h: 200 } }, null, (ctx) => {
      ctx.contentEl.innerHTML = '<input name="search"><textarea class="note" data-sync="off"></textarea><div style="padding:20px"><button class="save" style="width:50%;height:40px">Save</button></div>';
      bodies.push(ctx.contentEl);
    });
  };
  open("one", 700);
  const body = bodies[0] as HTMLElement;
  const search = body.querySelector("input") as HTMLInputElement;
  const note = body.querySelector("textarea") as HTMLTextAreaElement;

  const told: string[] = [];
  const view = new ViewTracker(body, () => told.push("save"), {
    typed: (name) => told.push(`typed ${name}`),
    entered: (name) => told.push(`in ${name}`),
    composed: () => undefined,
    shares: () => false,
    live: () => true,
  });

  // A field the desktop keeps.
  search.focus();
  check("the field somebody works in is told", told.includes("in input|search|0"), told.join(", "));
  document.execCommand("insertText", false, "tax 2026");
  check("and what is typed in it", told.includes("typed input|search|0") && told.includes("save"), told.join(", "));
  search.setSelectionRange(3, 8);
  let heard = "";
  search.addEventListener("input", () => (heard = search.value));
  view.type("input|search|0", 0, 0, "my ");
  check("somebody else's words go in", search.value === "my tax 2026" && heard === search.value, search.value);
  check("with the selection where it was in the text", search.selectionStart === 6 && search.selectionEnd === 11, `${search.selectionStart} ${search.selectionEnd}`);

  // The app sends the words, and empties the field.
  search.value = "";
  check("a field its app emptied by itself is not told as typed", !view.emptied("input|search|0"));
  search.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
  check("one that is empty after somebody did something is", view.emptied("input|search|0"));
  told.length = 0;
  view.changed();
  check("and it is kept so", told.join() === "save" && JSON.stringify(view.capture()?.fields) === '[{"field":"input|search|0","value":""}]', JSON.stringify(view.capture()));
  const again = search.cloneNode() as HTMLInputElement;
  search.replaceWith(again);
  check("a field that was made anew is empty for another reason", again.value === "" && !view.emptied("input|search|0"));
  again.replaceWith(search);
  search.value = "my tax 2026";

  // A text its app keeps: shared by its name, saved by nobody else.
  told.length = 0;
  const theirs: unknown[] = [];
  const own = view.share("f:/a.txt", note, {
    start: () => "",
    of: () => 7,
    changed: () => note.value !== "",
    theirs: (splice) => theirs.push(splice),
    taken: () => undefined,
  });
  note.focus();
  document.execCommand("insertText", false, "hello");
  check("an app's own text is told by its name", own.name === "+f:/a.txt" && told.includes("in +f:/a.txt") && told.includes("typed +f:/a.txt"), told.join(", "));
  check("and is not saved with the desktop", !told.includes("save") && view.capture()?.fields?.length === 1, JSON.stringify(view.capture()));
  view.type("+f:/a.txt", 5, 0, " there");
  check("the app hears what comes in", note.value === "hello there" && JSON.stringify(theirs) === '[{"at":5,"del":0,"ins":" there"}]', JSON.stringify(theirs));
  own.stop();
  check("no longer shared, it is no field of the desktop's", view.read("+f:/a.txt") === null && view.sources().length === 0);

  // Somebody points at the button in a window of another size.
  open("two", 460);
  await wait(50);
  const box = (el: Element): ReturnType<typeof rectToStage> => rectToStage(el.getBoundingClientRect());
  const [a, b] = bodies as [HTMLElement, HTMLElement];
  const button = a.querySelector(".save") as HTMLElement;
  const from = box(button);
  const at = new SpotNames(box).say("w", a, button, { x: from.left + from.width / 4, y: from.top + 30 });
  const pointers = new Pointers({ layer: over, root: () => b, box, windowOf: () => "w", field: () => b.querySelector("input"), carries: () => false });
  pointers.show(4, "Sari", 2);
  pointers.at(4, at);
  pointers.typing(4, { window: "w", field: "input|search|0" });
  await wait(120);
  const to = box(b.querySelector(".save") as HTMLElement);
  const arrow = over.querySelector<HTMLElement>(".together-pointer:not([hidden])");
  const place = new DOMMatrix(arrow ? getComputedStyle(arrow).transform : undefined);
  check("their pointer is at the same thing", arrow !== null && near(place.m41, to.left + to.width / 4) && near(place.m42, to.top + 30), `${place.m41} ${place.m42} ${JSON.stringify(to)}`);
  check("with their name", arrow?.querySelector(".together-name")?.textContent === "Sari");
  const ring = over.querySelector<HTMLElement>(".together-ring:not([hidden])");
  const field = box(b.querySelector("input") as HTMLElement);
  check("a ring is around the field they type in", ring !== null && near(ring.getBoundingClientRect().width, field.width), ring?.getAttribute("style"));
  pointers.gone(4);
  check("and nothing of them is left when they go", over.childElementCount === 0, over.innerHTML);
  pointers.dispose();
  view.dispose();
  wm.destroy();
}

run()
  .catch((error) => check("ran", false, error))
  .finally(finish);
