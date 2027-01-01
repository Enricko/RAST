// The Terminal app's shell in a real browser, with xterm: files pasted or
// dropped on it are uploaded (from the computer) and typed as the paths the
// shell finds them at; plain Ctrl+V types a copied picture's path and is ^V
// otherwise. The server is a stand-in WebSocket and API.
import { mountShell } from "../../src/apps/terminal/shell";
import { DEFAULT_PREFS } from "../../src/apps/terminal/prefs";
import type { AppContext } from "../../src/core/app";
import { check, finish } from "./harness";

const sent: string[] = [];
const decoder = new TextDecoder();

let shellSocket: FakeSocket | null = null;

/** The shell's server: answers the start message, keeps what the terminal sends. */
class FakeSocket extends EventTarget {
  static OPEN = 1;
  readyState = 0;
  binaryType = "arraybuffer";
  constructor() {
    super();
    shellSocket = this;
    setTimeout(() => {
      this.readyState = 1;
      this.dispatchEvent(new Event("open"));
    }, 0);
  }
  send(data: string | Uint8Array): void {
    if (typeof data === "string" && data.includes('"start"')) {
      const ready = { type: "ready", created: true, session: { id: "0123456789abcdef", number: 1, createdAt: 1, attached: true, program: "bash" } };
      setTimeout(() => this.dispatchEvent(new MessageEvent("message", { data: JSON.stringify(ready) })), 0);
      return;
    }
    if (typeof data !== "string") sent.push(decoder.decode(data));
  }
  close(): void {
    this.readyState = 3;
  }
}
(window as unknown as { WebSocket: unknown }).WebSocket = FakeSocket;
const copied: string[] = [];
Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText: async (text: string) => void copied.push(text) } });

const uploads: string[] = [];
const asked: string[][] = [];
const toasts: string[] = [];
const ctx = {
  api: {
    getCsrfToken: () => "csrf",
    async upload(dir: string, _file: File, options: { name: string }) {
      uploads.push(`${dir}/${options.name}`);
      return { path: `${dir}/${options.name}` };
    },
    async post(path: string, body: { paths: string[] }) {
      if (path !== "/api/terminal/paths") throw new Error(path);
      asked.push(body.paths);
      // An administrator's shell: the server's own paths; Server folders out of reach here.
      return { paths: body.paths.map((p) => (p.startsWith("/server") ? null : `/srv/rast/homes/admin${p}`)) };
    },
  },
  toast: { info: (m: string) => toasts.push(m), error: (m: string) => toasts.push(`error: ${m}`), success: () => {} },
} as unknown as AppContext;

const host = document.createElement("div");
host.style.cssText = "position:fixed;inset:0;width:900px;height:500px";
document.body.append(host);
const view = mountShell({ ctx, prefs: DEFAULT_PREFS, theme: "dark", onChange: () => {} });
host.append(view.el);

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));
const area = (): HTMLTextAreaElement => view.el.querySelector("textarea.xterm-helper-textarea") as HTMLTextAreaElement;
const typed = (): string => sent.join("");
const picture = (): File => new File([new Uint8Array([137, 80, 78, 71])], "image.png", { type: "image/png" });
function paste(data: DataTransfer): void {
  area().dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
}
function drag(type: "dragover" | "drop", data: DataTransfer): DragEvent {
  const event = new DragEvent(type, { dataTransfer: data, bubbles: true, cancelable: true });
  view.el.querySelector(".term-screen")?.dispatchEvent(event);
  return event;
}
const ctrlV = (): boolean => area().dispatchEvent(new KeyboardEvent("keydown", { key: "v", code: "KeyV", ctrlKey: true, keyCode: 86, bubbles: true, cancelable: true } as KeyboardEventInit));

async function main(): Promise<void> {
  for (let i = 0; i < 50 && view.phase !== "ready"; i += 1) await wait(50);
  check("the shell is ready", view.phase === "ready", view.phase);

  // A copied picture pasted with the paste key: uploaded, its path typed.
  sent.length = 0;
  const shot = new DataTransfer();
  shot.items.add(picture());
  paste(shot);
  await wait(200);
  check("a pasted picture is uploaded to .cache/rast-paste", /^\/\.cache\/rast-paste\/\d{8}-\d{6}-image\.png$/.test(uploads[0] ?? ""), uploads);
  check("and its path on the server is typed", typed() === `/srv/rast/homes/admin${uploads[0]} `, JSON.stringify(typed()));

  // Text pasted stays text.
  sent.length = 0;
  const text = new DataTransfer();
  text.setData("text/plain", "echo hi");
  paste(text);
  await wait(100);
  check("pasted text is typed as before", typed() === "echo hi", JSON.stringify(typed()));

  // Plain Ctrl+V without a paste event (text on the clipboard, or none): ^V.
  sent.length = 0;
  ctrlV();
  await wait(400);
  check("Ctrl+V is ^V for the program when no picture comes", typed() === "\x16", JSON.stringify(typed()));

  // Ctrl+V, then the browser's paste brings a picture: its path, no ^V.
  sent.length = 0;
  ctrlV();
  const again = new DataTransfer();
  again.items.add(picture());
  paste(again);
  await wait(400);
  check("Ctrl+V with a picture types its path, without ^V", /^\/srv\/rast\/homes\/admin\/\.cache\/rast-paste\/\d{8}-\d{6}-image(-2)?\.png $/.test(typed()), JSON.stringify(typed()));

  // Ctrl+V, then the browser's paste brings text: ^V, not the text.
  sent.length = 0;
  ctrlV();
  const words = new DataTransfer();
  words.setData("text/plain", "not typed");
  paste(words);
  await wait(400);
  check("Ctrl+V with text on the clipboard stays ^V", typed() === "\x16", JSON.stringify(typed()));

  // The Paste button, where the browser allows one look at the clipboard for
  // each tap (an iPhone): a text, a picture, and a clipboard kept closed.
  const own = Object.getOwnPropertyDescriptor(navigator, "clipboard");
  let looks = 1;
  // (The test's clock does not wait while a real Blob is read.)
  const written = (text: string) => ({ text: async () => text }) as Blob;
  const holds = (items: Array<Record<string, Blob>>): void => {
    looks = 1;
    const look = (): void => {
      if (looks-- < 1) throw new DOMException("one look for a tap", "NotAllowedError");
    };
    const clipboard = {
      read: async () => (look(), items.map((parts) => ({ types: Object.keys(parts), getType: async (type: string) => parts[type] }))),
      readText: async () => (look(), (await items[0]?.["text/plain"]?.text()) ?? ""),
    };
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: clipboard });
  };
  sent.length = 0;
  holds([{ "text/plain": written("echo phone") }]);
  await view.pasteFromClipboard();
  check("the Paste button brings a text with one look at the clipboard", typed() === "echo phone" && toasts.length === 0, [typed(), toasts]);
  sent.length = 0;
  holds([{ "image/png": picture() }]);
  await view.pasteFromClipboard();
  check("and a picture, as its path", /\/rast-paste\/\d{8}-\d{6}-image(-\d)?\.png $/.test(typed()) && toasts.length === 0, [typed(), toasts]);
  sent.length = 0;
  holds([]);
  looks = 0;
  await view.pasteFromClipboard();
  check("a clipboard kept closed is said", typed() === "" && toasts.length === 1, [typed(), toasts]);
  toasts.length = 0;
  if (own) Object.defineProperty(navigator, "clipboard", own);

  // Files from File Station dropped: their paths, quoted for the shell.
  sent.length = 0;
  const station = new DataTransfer();
  station.setData("application/x-rast-files", JSON.stringify(["/Projects/a b.txt", "/server/etc/hosts"]));
  station.setData("text/plain", "/Projects/a b.txt");
  const over = drag("dragover", station);
  check("a File Station drag may drop on the shell", over.defaultPrevented);
  check("and the shell shows it", view.el.classList.contains("is-drop"));
  drag("drop", station);
  await wait(200);
  check("dropped File Station files are typed as the shell's paths", typed() === "/srv/rast/homes/admin/Projects/a\\ b.txt ", JSON.stringify(typed()));
  check("the server was asked for them", JSON.stringify(asked.at(-1)) === JSON.stringify(["/Projects/a b.txt", "/server/etc/hosts"]), asked);
  check("what the shell cannot reach is said", toasts.some((t) => /sandbox opens your home folder/.test(t)), toasts);
  check("the drop mark goes", !view.el.classList.contains("is-drop"));

  // A file from the computer dropped: uploaded, typed.
  sent.length = 0;
  const computer = new DataTransfer();
  computer.items.add(new File(["report"], "Q4 report (final).pdf", { type: "application/pdf" }));
  drag("drop", computer);
  await wait(200);
  check("a dropped file's name is kept safe for the shell", /\/\.cache\/rast-paste\/\d{8}-\d{6}-Q4-report-final\.pdf$/.test(uploads.at(-1) ?? ""), uploads.at(-1));
  check("and its path is typed", typed() === `/srv/rast/homes/admin${uploads.at(-1)} `, JSON.stringify(typed()));

  // A program in the shell copies (OSC 52), as Claude Code does after a drag.
  const print = (text: string): void => void shellSocket?.dispatchEvent(new MessageEvent("message", { data: new TextEncoder().encode(text).buffer }));
  view.el.querySelector(".term-screen")?.dispatchEvent(new MouseEvent("mouseup", { bubbles: true }));
  print(`\x1b]52;c;${btoa("flutter run")}\x07`);
  await wait(200);
  check("what a program copies reaches the clipboard", JSON.stringify(copied) === JSON.stringify(["flutter run"]), copied);
  print("\x1b]52;c;?\x07");
  await wait(100);
  check("a program that asks for the clipboard gets no answer", !typed().includes("]52"), JSON.stringify(typed()));

  // Other drags (text from a page) are left to the browser.
  const plain = new DataTransfer();
  plain.setData("text/plain", "hello");
  check("plain text drags are left alone", !drag("dragover", plain).defaultPrevented);

  view.detach();
}

void main()
  .catch((error) => check("the test ran", false, error instanceof Error ? error.stack : error))
  .finally(finish);
