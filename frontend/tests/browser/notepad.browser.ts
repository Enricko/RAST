// Notepad in a real browser: it opens a file in a tab, saves it back with
// its own line endings, finds and replaces (one step for Undo), follows
// changes made elsewhere, and says what it cannot show as text.
import { ApiError } from "../../src/core/api";
import type { AppContext } from "../../src/core/app";
import type { FileEntry } from "../../src/core/types";
import { mountNotepad } from "../../src/apps/notepad";
import css from "../../src/styles/notepad.css";
import { check, finish } from "./harness";

const style = document.createElement("style");
style.textContent = `${css}\n.hidden{display:none!important}\n:root{--font-mono:monospace;--font-sans:sans-serif}`;
document.head.append(style);

interface Stored {
  entry: FileEntry;
  content: string;
  binary?: boolean;
}

const files = new Map<string, Stored>();
let clock = 500;
function put(path: string, content: string, options: { binary?: boolean; writable?: boolean } = {}): void {
  clock += 1;
  const name = path.slice(path.lastIndexOf("/") + 1);
  const entry: FileEntry = { name, path, kind: "file", size: content.length, modifiedAt: clock, mime: "text/plain", readable: true, writable: options.writable ?? true };
  files.set(path, { entry, content, binary: options.binary });
}
put("/notes/todo.txt", "alpha\r\nbeta\r\ngamma beta\r\n");
put("/server/etc/hosts", "127.0.0.1 localhost\n");
put("/tool.bin", "", { binary: true });

const uploads: Array<{ path: string; text: string }> = [];
const handlers = new Map<string, Set<(event: unknown) => void>>();
const events = {
  on(kind: string, handler: (event: unknown) => void) {
    const set = handlers.get(kind) ?? new Set();
    handlers.set(kind, set);
    set.add(handler);
    return () => set.delete(handler);
  },
  onResync: () => () => {},
  onStatus: () => () => {},
};
const emit = (kind: string, data: unknown) => {
  for (const handler of handlers.get(kind) ?? []) handler({ kind, data });
};

let title = "";
let closed = false;
const saved: unknown[] = [];
let reopen: (params: unknown) => void = () => {};
const root = document.createElement("div");
root.className = "app";
root.style.cssText = "position:relative;width:900px;height:560px;display:flex;flex-direction:column";
document.body.append(root);

const ctx = {
  root,
  params: { path: "/notes/todo.txt" },
  api: {
    get: async (url: string, query: { path: string }) => {
      if (url === "/api/files/roots") {
        return [
          { name: "Home", path: "/", kind: "home" },
          { name: "Server", path: "/server", kind: "server" },
        ];
      }
      const file = files.get(query.path);
      if (!file) throw new ApiError(404, "not_found", "It is not there");
      if (url === "/api/files/stat") return { ...file.entry };
      if (url === "/api/files/text") return file.binary ? { content: "", truncated: false, encoding: "binary" } : { content: file.content, truncated: false, encoding: "utf-8" };
      throw new Error(`unexpected ${url}`);
    },
    upload: async (dir: string, file: File, options: { name: string }) => {
      const path = `${dir === "/" ? "" : dir}/${options.name}`;
      const text = await file.text();
      uploads.push({ path, text });
      put(path, text);
      return { ...files.get(path)!.entry };
    },
    download: () => {},
    getCsrfToken: () => "token",
  },
  store: { get: () => ({ user: { id: 7 } }) },
  events,
  toast: { error: () => {}, warning: () => {}, info: () => {}, success: () => {} },
  desktop: { apps: () => [] },
  openApp: () => {},
  setTitle: (text: string) => (title = text),
  window: { close: () => (closed = true) },
  saveState: (state: unknown) => saved.push(state),
  onReopen: (callback: (params: unknown) => void) => (reopen = callback),
  onPlace: () => {},
  onResize: () => () => {},
  onDispose: () => () => {},
} as unknown as AppContext;

const settle = (ms = 80) => new Promise((resolve) => setTimeout(resolve, ms));
/** Wait (up to `ms`) until `ready` says so: reading a Blob takes its own time. */
async function until(ready: () => boolean, ms = 3000): Promise<boolean> {
  for (let waited = 0; waited < ms; waited += 20) {
    if (ready()) return true;
    await settle(20);
  }
  return ready();
}
const area = () => root.querySelector<HTMLTextAreaElement>(".np-text:not(.hidden)");
const tabNames = () => [...root.querySelectorAll(".np-tab .np-tab-name")].map((el) => el.textContent).join(",");
const status = () => root.querySelector(".np-status")?.textContent ?? "";
const press = (target: Element, key: string, init: KeyboardEventInit = {}) =>
  target.dispatchEvent(new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }));
const type = (text: string) => {
  const box = area()!;
  box.focus();
  document.execCommand("insertText", false, text);
};
const button = (label: string) => [...root.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === label && !b.closest(".hidden"));

window.addEventListener("unhandledrejection", (event) => check("no promise fails unseen", false, event.reason instanceof Error ? event.reason.stack : event.reason));
window.addEventListener("error", (event) => check("no error is thrown", false, event.error instanceof Error ? event.error.stack : event.message));

async function run(): Promise<void> {
  const app = mountNotepad(ctx);
  await settle(300);

  check("the file opens in a tab of its own", tabNames() === "todo.txt", tabNames());
  check("its text shows with plain line endings", area()?.value === "alpha\nbeta\ngamma beta\n", JSON.stringify(area()?.value));
  check("the title names the file", title === "todo.txt — Notepad", title);
  check("the status bar says where it is, the line endings and UTF-8", /Home/.test(status()) && /Windows \(CRLF\)/.test(status()) && /UTF-8/.test(status()), status());
  check("the window keeps the tab", JSON.stringify(saved.at(-1)) === JSON.stringify({ tabs: [{ path: "/notes/todo.txt" }], active: 0 }), JSON.stringify(saved.at(-1)));

  // Typing and saving.
  area()!.setSelectionRange(0, 0);
  type("NEW ");
  check("typing marks the tab unsaved", root.querySelector(".np-tab.is-dirty") !== null);
  press(area()!, "s", { ctrlKey: true });
  await until(() => uploads.length === 1 && root.querySelector(".np-tab.is-dirty") === null);
  check("Ctrl+S writes it back with its own CRLF", uploads.at(-1)?.text === "NEW alpha\r\nbeta\r\ngamma beta\r\n", JSON.stringify(uploads.at(-1)));
  check("the tab is saved then", root.querySelector(".np-tab.is-dirty") === null);

  // Tab puts in what the file uses (a tab for a .txt).
  area()!.setSelectionRange(0, 0);
  press(area()!, "Tab");
  check("Tab indents in the text", area()!.value.startsWith("\tNEW"), JSON.stringify(area()!.value.slice(0, 8)));
  document.execCommand("undo");
  check("Undo takes the indent back", area()!.value.startsWith("NEW alpha"), JSON.stringify(area()!.value.slice(0, 8)));

  // Find: the card counts, Enter goes on, Escape leaves the match selected.
  press(area()!, "f", { ctrlKey: true });
  await settle(50);
  const find = root.querySelector<HTMLElement>(".np-find")!;
  const findInput = find.querySelector<HTMLInputElement>(".np-find-input")!;
  check("Ctrl+F opens the find card with the keyboard in it", !find.classList.contains("hidden") && document.activeElement === findInput);
  area()!.setSelectionRange(0, 0);
  findInput.value = "beta";
  findInput.dispatchEvent(new Event("input", { bubbles: true }));
  await settle(400);
  const count = () => find.querySelector(".np-find-count")?.textContent ?? "";
  check("it finds the first match and counts them all", count() === "1 of 2", count());
  check("a box shows the match in the text", !root.querySelector(".np-hit")!.classList.contains("hidden"));
  press(findInput, "Enter");
  await settle(100);
  check("Enter goes to the next one", count() === "2 of 2", count());
  press(findInput, "Escape");
  await settle(50);
  const box = area()!;
  check(
    "Escape closes it and leaves the match selected",
    find.classList.contains("hidden") && document.activeElement === box && box.value.slice(box.selectionStart, box.selectionEnd) === "beta" && box.selectionStart > 12,
    `${box.selectionStart}-${box.selectionEnd}`,
  );

  // Replace all is one step for Undo.
  press(box, "h", { ctrlKey: true });
  await settle(50);
  const inputs = find.querySelectorAll<HTMLInputElement>(".np-find-input");
  inputs[0]!.value = "beta";
  inputs[0]!.dispatchEvent(new Event("input", { bubbles: true }));
  inputs[1]!.value = "$&!";
  await settle(200);
  button("Replace all")?.click();
  await settle(100);
  check("Replace all puts in the words as typed", area()!.value === "NEW alpha\n$&!\ngamma $&!\n", JSON.stringify(area()!.value));
  check("the status bar says how many", /2 replaced/.test(status()), status());
  area()!.focus();
  document.execCommand("undo");
  check("one Undo takes them all back", area()!.value === "NEW alpha\nbeta\ngamma beta\n", JSON.stringify(area()!.value));
  press(inputs[0]!, "Escape");
  await settle(50);
  // Back as saved.
  check("after Undo the tab is as saved again", root.querySelector(".np-tab.is-dirty") === null);

  // A change made elsewhere shows in a saved tab, after the reread pause.
  files.get("/notes/todo.txt")!.content = "written by RAST AI\r\n";
  files.get("/notes/todo.txt")!.entry.modifiedAt = 9000;
  emit("file.changed", { op: "write", path: "/notes/todo.txt", paths: ["/notes"] });
  await settle(1800);
  check("a change made elsewhere shows in a saved tab", area()?.value === "written by RAST AI\n", JSON.stringify(area()?.value));

  // While there are unsaved changes, it asks instead.
  area()!.setSelectionRange(0, 0);
  type("mine ");
  files.get("/notes/todo.txt")!.content = "again\r\n";
  files.get("/notes/todo.txt")!.entry.modifiedAt = 9500;
  emit("file.changed", { op: "write", path: "/notes/todo.txt", paths: ["/notes"] });
  await settle(200);
  check("a change elsewhere while editing is told, the text kept", root.querySelector(".np-notice.is-changed") !== null && area()!.value.startsWith("mine "));
  const keep = button("Keep mine");
  check("the notice offers to keep mine", Boolean(keep));
  keep?.click();
  press(area()!, "s", { ctrlKey: true });
  await until(() => uploads.length === 2 || document.querySelector(".modal") !== null);
  check("Keep mine, then Save writes mine", uploads.at(-1)?.text === "mine written by RAST AI\r\n", `${JSON.stringify(uploads.at(-1))} modal: ${document.querySelector(".modal")?.textContent ?? "none"}`);

  // Other files: a new tab, root's files, binary data, a file that is gone.
  press(area()!, "n", { altKey: true, code: "KeyN" });
  await settle(100);
  check("Alt+N opens a new tab", tabNames() === "todo.txt,Untitled", tabNames());
  const place = saved.at(-1) as { tabs: Array<{ path?: string; draft?: string }>; active: number };
  check("the window keeps a new tab by its draft", place.active === 1 && typeof place.tabs[1]?.draft === "string", JSON.stringify(place));
  check("a new document saves nowhere yet", /New document/.test(status()), status());

  reopen({ path: "/server/etc/hosts" });
  await settle(200);
  check("a Server folder file says it is edited as root", /Server · root/.test(status()) && root.querySelector(".np-tab.is-active.is-server") !== null, status());
  reopen({ path: "/tool.bin" });
  await settle(200);
  check("binary data is told, not shown", /holds binary data/.test(root.querySelector(".np-state")?.textContent ?? ""));
  reopen({ path: "/gone.txt" });
  await settle(200);
  check("a file that is gone is told", /was moved or deleted/.test(root.querySelector(".np-state")?.textContent ?? ""));

  // Closing every tab closes Notepad.
  for (let i = 0; i < 6 && root.querySelector(".np-tab"); i++) {
    root.querySelector<HTMLElement>(".np-tab .np-tab-close")?.click();
    await settle(60);
  }
  check("closing the last tab closes the window", closed && root.querySelector(".np-tab") === null, tabNames());
  app?.destroy?.();
}

run()
  .catch((error) => check("the run finished", false, error instanceof Error ? error.stack : error))
  .finally(finish);
