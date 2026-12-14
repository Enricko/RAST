// How the pages of Web Apps draw again what news changed, in a real browser:
// what did not change stays as it is, with the keyboard where it was.
import { redraw, rowList } from "../../src/apps/studio/parts";
import { check, finish } from "./harness";

const button = (label: string): HTMLButtonElement => {
  const el = document.createElement("button");
  el.textContent = label;
  return el;
};

const box = document.createElement("div");
const list = document.createElement("div");
document.body.append(box, list);

const draw = redraw(box);
let drawn = 0;
const facts = (state: string): void =>
  draw({ state }, () => {
    drawn++;
    const text = document.createElement("p");
    text.textContent = state;
    return [text, null, button("Open"), button("Change")];
  });
facts("live");
const first = box.querySelector("button");
facts("live");
check("the same again is not drawn again", drawn === 1 && box.querySelector("button") === first);
[...box.querySelectorAll("button")][1]!.focus();
facts("stopped");
check("news is drawn", drawn === 2 && box.querySelector("p")!.textContent === "stopped" && box.children.length === 3);
check("the keyboard stays on the same button", document.activeElement !== document.body && document.activeElement?.textContent === "Change" && box.contains(document.activeElement));

const rows = rowList(list);
const show = (items: Array<[id: string, state: string]>): void =>
  rows(
    items.map(([id, state]) => ({
      id,
      shows: state,
      make: () => {
        const el = document.createElement("div");
        el.append(`${id} ${state} `, button(`Check ${id}`));
        return el;
      },
    })),
  );
const text = (): string => [...list.children].map((el) => el.firstChild!.textContent!.trim()).join(", ");
show([["a", "waits"], ["b", "waits"], ["c", "live"]]);
const [a, b, c] = [...list.children];
b!.querySelector("button")!.focus();
show([["a", "waits"], ["b", "live"], ["c", "live"]]);
check("only the row that changed is a new one", list.children[0] === a && list.children[1] !== b && list.children[2] === c, text());
check("the keyboard stays in that row", document.activeElement?.textContent === "Check b" && list.children[1]!.contains(document.activeElement));
show([["d", "new"], ["a", "waits"], ["c", "live"]]);
check("rows come and go in their order", text() === "d new, a waits, c live" && list.children[1] === a && list.children[2] === c, text());
show([["c", "live"], ["a", "waits"], ["d", "new"]]);
check("and may change places", text() === "c live, a waits, d new" && list.children[0] === c, text());
show([]);
check("until none is left", list.children.length === 0);
finish();
