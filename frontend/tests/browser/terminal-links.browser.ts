// Addresses in a terminal, pointed at and clicked: a printed one (also over
// two rows), one behind a text (OSC 8), and text that is only marked.
import { FitAddon, Terminal } from "../../src/apps/applications/xterm-bundle";
import { followTerminalLinks } from "../../src/core/terminal-links";
import { followLinks } from "../../src/core/links";
import { check, finish } from "./harness";

const opened: string[] = [];
const own: string[] = [];
const took = (): string => opened.splice(0).join(" ");
followLinks(window, ({ url }) => (opened.push(url), true));
// A click that nobody takes is the browser's: it opens the link in a tab.
HTMLAnchorElement.prototype.click = function click(this: HTMLAnchorElement) {
  if (this.dispatchEvent(new MouseEvent("click", { bubbles: true, cancelable: true, composed: true }))) own.push(this.href);
};

const host = document.createElement("div");
host.style.cssText = "position:fixed;left:0;top:0;width:800px;height:300px";
document.body.append(host);
const term = new Terminal({ cols: 40, rows: 10, allowProposedApi: true });
term.loadAddon(new FitAddon());
term.open(host);
followTerminalLinks(term);

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));
const screen = host.querySelector(".xterm-screen") as HTMLElement;
/** Do something with the mouse at a cell, as a person would. */
const mouse = (type: string, column: number, row: number, more: MouseEventInit = {}): void => {
  const box = screen.getBoundingClientRect();
  const at = { clientX: box.left + ((column - 0.5) * box.width) / term.cols, clientY: box.top + ((row - 0.5) * box.height) / term.rows };
  const target = document.elementFromPoint(at.clientX, at.clientY) ?? screen;
  target.dispatchEvent(new MouseEvent(type, { bubbles: true, cancelable: true, composed: true, view: window, button: 0, detail: 1, ...at, ...more }));
};
const click = async (column: number, row: number, more: MouseEventInit = {}): Promise<void> => {
  mouse("mousemove", column, row);
  await wait(120);
  mouse("mousedown", column, row, { buttons: 1, ...more });
  mouse("mouseup", column, row, more);
  await wait(30);
};

async function run(): Promise<void> {
  const long = "http://localhost:5173/a/long/way/to/a/page?with=words";
  await new Promise<void>((done) =>
    term.write(`see http://localhost:3000/x, now\r\n\x1b]8;;https://example.org/doc\x1b\\the docs\x1b]8;;\x1b\\\r\n${long}\r\nplain text\r\n\x1b]8;;file:///etc/hosts\x1b\\hosts\x1b]8;;\x1b\\`, done),
  );
  await click(10, 1);
  check("a printed address opens, without the comma after it", took() === "http://localhost:3000/x");
  check("pointing at it says where it leads", term.element?.title === "http://localhost:3000/x", term.element?.title);
  await click(3, 2);
  check("so does a text with an address behind it", took() === "https://example.org/doc");
  check("which is said, too", term.element?.title === "https://example.org/doc", term.element?.title);
  await click(5, 3);
  check("an address goes on in the next row", took() === long);
  await click(5, 4);
  check("and opens from there", took() === long);
  await click(4, 5);
  check("other text is no link", took() === "");
  check("and says nothing", term.element?.title === "", term.element?.title);
  await click(2, 6);
  check("an address of another kind stays closed", took() === "" && own.length === 0, own);

  await click(10, 1, { ctrlKey: true });
  check("a click with Ctrl is for the person's own browser", took() === "" && own.splice(0).join() === "http://localhost:3000/x");
  await click(10, 1, { button: 2 });
  check("the other button opens nothing", took() === "" && own.length === 0);
  // Marked by dragging from one letter of it to another.
  mouse("mousemove", 6, 1);
  await wait(120);
  mouse("mousedown", 6, 1, { buttons: 1 });
  mouse("mousemove", 20, 1, { buttons: 1 });
  await wait(60);
  mouse("mouseup", 20, 1);
  await wait(30);
  check("marking a part of it only marks", term.hasSelection() && took() === "", `${term.getSelection()} ${opened}`);
}

void run()
  .catch((error: unknown) => check("ran", false, error))
  .then(finish);
