// Two screens with one window of a web app each, for the tests: a small app
// that follows the Craft apps' contract, RAST's files, and what the desktop
// gives a window.
import css from "../../src/styles/base.css";
import type { AppContext } from "../../src/core/app";
import { ApiError } from "../../src/core/api";
import { mountWebPage } from "../../src/core/web-window";
import { WindowManager } from "../../src/core/wm";

const style = document.createElement("style");
style.textContent = css;
document.head.append(style);
const layer = document.createElement("div");
layer.style.cssText = "position:fixed;inset:0";
document.body.append(layer);
export const wm = new WindowManager(layer);

/** A file the window sends, its bytes at hand: the browser's own takes real time to be read, which the tests' clock runs ahead of. */
class SentFile {
  constructor(
    readonly parts: ArrayBuffer[],
    readonly name: string,
  ) {}
}
globalThis.File = SentFile as unknown as typeof File;

export const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));
export async function until(so: () => boolean, ms = 8_000): Promise<boolean> {
  for (let i = 0; i < ms / 50 && !so(); i += 1) await wait(50);
  return so();
}

/** A small app that follows the Craft apps' contract: WordCraft's way (`engine`) or PdfCraft's. */
const appPage = (engine: boolean): string => `data:text/html,${encodeURIComponent(`<script>
  const engine = ${engine};
  const say = (message, bytes) => parent.postMessage({ rastWeb: 1, ...message }, "*", bytes || []);
  let documents = [], front = null, next = 1, handed = [], slowly = 0, saving = 0, dialog = false, insert = false;
  const lines = () => front.text.split("\\n");
  const told = () => say({ kind: "dirty", dirty: Boolean(front && front.dirty) });
  const list = () => documents.map((doc) => engine
    ? { id: doc.id, title: doc.name, path: doc.name, dirty: doc.dirty, active: doc === front }
    : { doc: doc.id, name: doc.name, path: null, dirty: doc.dirty, active: doc === front });
  const save = () => {
    const bytes = new TextEncoder().encode(front.text).buffer;
    front.name = front.name || "new.txt";
    const hand = { kind: "save", name: front.name, bytes };
    if (saving) setTimeout(say, saving, hand, [bytes]);
    else say(hand, [bytes]);
    front.dirty = false; // As they do: handed over is saved.
    told();
  };
  const fresh = (name, text) => (documents.push(front = { id: next++, name, text, dirty: false, line: 0, off: 0, scroll: 0, scale: 1 }), told());
  const close = (doc) => {
    if (doc.dirty) throw new Error("the document has unsaved changes");
    documents = documents.filter((other) => other !== doc);
    if (front === doc) front = documents[0] || null;
  };
  const open = (name, bytes, asked) => {
    const text = new TextDecoder().decode(bytes);
    // WordCraft shows the one with the same contents when it is handed one, and opens another one by its command, as PdfCraft always does.
    const same = engine && !asked && documents.find((doc) => doc.text === text);
    const fresh = same || { id: next++, name, text, dirty: false, line: 0, off: 0, scroll: 0, scale: 1 };
    if (!same) documents.push(fresh);
    // (PdfCraft shows a second one behind the first.)
    if (engine || !front || same) front = fresh;
    told();
    return { id: fresh.id };
  };
  const spot = () => ({ off: front.off, path: [front.line], story: "body" });
  const engineCommand = (command, params) => {
    const doc = documents.find((doc) => doc.id === params.id);
    switch (command) {
      case "file.save": return save();
      case "file.new": return fresh(null, "");
      case "file.open": return open(params.path, Uint8Array.from(atob(params.data), (c) => c.charCodeAt(0)), true);
      case "file.closeDocument": return close(doc);
      case "view.switchWindows": front = doc; return told();
      case "view.zoom": front.scale = params.value / 100; return;
      case "document.selection": return { anchor: spot(), focus: spot() };
      case "document.text": return { text: front.text };
      case "document.paragraph": return { paragraph: { text: lines()[params.path[0]] } };
      case "select.range": front.line = params.focus.path[0]; front.off = params.focus.off; return;
    }
    throw new Error("unknown command " + command);
  };
  const methods = {
    "ui.wheel": ({ dy }) => { front.scroll -= dy; },
    ...(engine ? {
      "engine.commands": () => [],
      "engine.execute": ({ command, params }) => engineCommand(command, params || {}),
      "ui.inspect": () => ({ documents: list(), focused: !dialog, scale: front ? front.scale : 1, canvasRect: [0, 0, 400, 300],
        caret: front && { y: 20 * front.line - front.scroll } }),
    } : {
      "ui.commands": () => [{ id: "file.save" }],
      "ui.state": () => ({ documents: list(), dialog: dialog ? "file.properties" : null, active: front && { viewport: [0, 0, 400, 300],
        pages_on_screen: [Math.floor(front.scroll / 500), Math.floor(front.scroll / 500) + 1]
          .map((page) => ({ page: page + 1, rect: [0, page * 500 - front.scroll, 400, page * 500 + 500 - front.scroll] })) } }),
      "ui.command": ({ id }) => {
        if (id === "file.save") return save();
        if (id === "file.close") return close(front);
        if (id === "view.next_tab") { front = documents[(documents.indexOf(front) + 1) % documents.length]; return told(); }
        throw new Error("unknown command " + id);
      },
    }),
  };
  const answer = (data) => {
    try {
      const method = methods[data.method];
      if (!method) throw new Error("unknown method " + data.method);
      say({ kind: "reply", id: data.id, ok: true, result: method(data.params) ?? null });
    } catch (error) {
      say({ kind: "reply", id: data.id, ok: false, error: error.message });
    }
  };
  onmessage = ({ data }) => (busy && data.slowly === undefined ? later.push(data) : handle(data));
  const handle = (data) => {
    if (data.slowly !== undefined) { slowly = data.slowly; blocks = data.blocks; return; }
    if (data.saving !== undefined && data.go === undefined) { saving = data.saving; return; }
    if (data.picks !== undefined) { insert = data.picks; say({ kind: "activity" }); return say({ kind: "pick", id: 1, accept: "", multiple: !insert }); }
    if (data.kind === "picked") {
      // Files its person chose: into the document, or each as one.
      for (const { name, bytes } of data.files) {
        if (!insert) { inTurn(() => { open(name, bytes, true); front = documents.at(-1); told(); }); continue; }
        front.text = new TextDecoder().decode(bytes) + ", " + front.text;
        front.dirty = true;
      }
      return told();
    }
    if (data.drop !== undefined) { say({ kind: "activity" }); return fresh(data.drop, data.text); }
    if (data.dialog !== undefined) { dialog = data.dialog; return; }
    if (data.go !== undefined) {
      // The person saves what they see (Ctrl+S), or not, and goes to another document.
      say({ kind: "activity" });
      if (data.saving) save();
      if (data.closing && !front.dirty && documents.length > 1) close(front);
      if (documents.length) front = documents[data.go % documents.length];
      return told();
    }
    if (data.type !== undefined) {
      // The person: words into a line, or a place to look at.
      if (data.at !== undefined) { front.line = data.at; front.off = 1; front.scroll = data.scroll; front.scale = data.scale || 1; return; }
      say({ kind: "activity" });
      for (const { name, bytes } of handed.splice(0)) open(name, bytes);
      const all = lines();
      all[data.line] = data.type + all[data.line];
      front.text = all.join("\\n");
      front.dirty = true;
      return told();
    }
    if (data.tell) return parent.postMessage({ told: data.tell, documents, front }, "*");
    if (data.rastWeb !== 1) return;
    if (data.kind === "open") {
      // WordCraft reads a handed document at its next drawing: when somebody does something in it.
      if (engine && front) handed.push(data);
      else inTurn(() => open(data.name, data.bytes));
    } else if (data.kind === "request") {
      if (data.params?.command === "file.open") inTurn(() => answer(data));
      else answer(data);
    }
  };
  // What it takes its time to open comes in turn: others go on meanwhile, or wait until it is there, as with the real apps (blocks).
  let line = Promise.resolve(), opening = 0, blocks = false, busy = false;
  const later = [];
  const inTurn = (run) => {
    if (!slowly && !opening) return run();
    if (blocks) {
      busy = true;
      setTimeout(() => { busy = false; run(); while (later.length && !busy) handle(later.shift()); }, slowly);
      return;
    }
    opening += 1;
    const ms = slowly;
    line = line.then(() => new Promise((done) => setTimeout(() => { opening -= 1; run(); done(); }, ms)));
  };
  say({ kind: "hello", started: true, documents: true, commands: true });
  say({ kind: "ready" });
</script>`)}`;

export interface AppDocument {
  id: number;
  name: string | null;
  text: string;
  dirty: boolean;
  line: number;
  scroll: number;
  scale: number;
}

/** RAST's files, as the server answers. */
export class Files {
  readonly all = new Map<string, { text: string; at: number }>();
  readonly buses = new Set<(kind: string, data: unknown) => void>();
  /** The next saves fail so. */
  broken: Error | null = null;
  /** They arrive, and their answers do not. */
  lost = false;
  /** Nothing moves on the line. */
  stuck = false;
  /** Reading a file takes this long. */
  slow = 0;
  private clock = 1_000;

  put(path: string, text: string): number {
    this.clock += 7;
    this.all.set(path, { text, at: this.clock });
    setTimeout(() => this.buses.forEach((tell) => tell("file.changed", { op: "upload", paths: [path] })), 10);
    return this.clock;
  }

  /** The file or folder at `path`, as RAST lists it. */
  entry(path: string): Record<string, unknown> | null {
    const file = this.all.get(path);
    if (!file && ![...this.all.keys()].some((one) => one.startsWith(path === "/" ? "/" : `${path}/`))) return null;
    return { name: path.slice(path.lastIndexOf("/") + 1), path, kind: file ? "file" : "dir", size: file?.text.length ?? 0, modifiedAt: file?.at ?? 1, mime: file ? "text/plain" : "", readable: true, writable: true, trashed: false };
  }

  list(folder: string): Record<string, unknown> {
    const start = folder === "/" ? "/" : `${folder}/`;
    const names = [...this.all.keys()].filter((path) => path.startsWith(start)).map((path) => path.slice(start.length).split("/")[0]);
    const items = [...new Set(names)].map((name) => this.entry(start + name));
    return { items, total: items.length, page: 1, perPage: 500, path: folder, breadcrumbs: [], quota: {} };
  }

  async upload(folder: string, file: File, options: { name: string; overwrite?: boolean; was?: number; signal?: AbortSignal }): Promise<unknown> {
    const text = new TextDecoder().decode((file as unknown as SentFile).parts[0]);
    await wait(20);
    if (this.stuck) await new Promise((_, reject) => options.signal?.addEventListener("abort", () => reject(new ApiError(0, "aborted", "Upload cancelled"))));
    if (this.broken) throw this.broken;
    const path = `${folder === "/" ? "" : folder}/${options.name}`;
    const there = this.all.get(path);
    if (there && !options.overwrite) throw new ApiError(409, "conflict", "a file with that name already exists");
    if (there && options.was !== undefined && there.at !== options.was) throw new ApiError(409, "changed", "the file was changed since it was read");
    const modifiedAt = this.put(path, text);
    if (this.lost) throw new ApiError(0, "network_error", "Upload connection failed");
    return { path, modifiedAt };
  }
}

/** A screen: the window as one of the account's pages has it. */
export class Screen {
  title = "";
  readonly said: string[] = [];
  readonly states: { path?: string }[] = [];
  readonly writing: boolean[] = [];
  /** Who is signed in here. */
  user: { id: number } | null = { id: 1 };
  private place: (params: unknown) => void = () => undefined;
  private reopen: (params: unknown) => void = () => undefined;
  /** RAST AI's way into the window. */
  request: (method: string, params: unknown) => Promise<unknown> = () => Promise.reject(new Error("not yet"));
  private readonly root: HTMLElement;
  private stop: () => void;

  constructor(
    private readonly files: Files,
    path: string,
    engine = true,
  ) {
    let root: HTMLElement | null = null;
    const handlers = new Map<string, Set<(event: unknown) => void>>();
    const bus = (kind: string, data: unknown) => handlers.get(kind)?.forEach((handler) => handler({ data }));
    files.buses.add(bus);
    const open = wm.open({ id: "wordcraft", name: "WordCraft", icon: "file" }, null, (mount) => {
      root = mount.contentEl;
      root.classList.add("app");
      const tell = (text: string) => void this.said.push(text);
      const ctx = {
        root,
        window: mount.window,
        params: { path },
        events: {
          on: (kind: string, handler: (event: unknown) => void) => {
            handlers.set(kind, (handlers.get(kind) ?? new Set()).add(handler));
            return () => handlers.get(kind)?.delete(handler);
          },
          onResync: () => () => undefined,
          onStatus: () => () => undefined,
        },
        onDispose: mount.onDispose,
        onReopen: (callback: (params: unknown) => void) => (this.reopen = callback),
        onPlace: (callback: (params: unknown) => void) => (this.place = callback),
        onLive: (callback: (live: boolean) => void) => (callback(true), () => undefined),
        onRequest: (handler: Screen["request"]) => (this.request = handler),
        writing: (on: boolean) => this.writing.push(on),
        saveState: (state: { path?: string }) => this.states.push(state),
        setTitle: (next: string) => (this.title = next),
        notify: (item: { title: string }) => tell(`notify: ${item.title}`),
        desktop: { apps: () => [] },
        store: { get: () => ({ user: this.user, permissions: null }), subscribe: () => () => undefined },
        openApp: () => undefined,
        toast: { error: tell, warning: tell, success: tell, info: tell },
        api: {
          get: async (url: string, query: { path: string }) => {
            const path = query?.path ?? "/";
            if (url === "/api/files/roots") return [{ name: "Home", path: "/", kind: "home" }];
            if (url === "/api/files") return files.list(path);
            if (url !== "/api/files/stat") return { items: {} };
            const entry = files.entry(path);
            if (!entry) throw new ApiError(404, "not_found", "gone");
            return entry;
          },
          post: async () => ({}),
          downloadUrl: (file: string) => `test:${file}`,
          upload: (folder: string, file: File, options: { name: string; overwrite?: boolean; was?: number }) => files.upload(folder, file, options),
        },
      } as unknown as AppContext;
      const app = mountWebPage(ctx, { appId: "wordcraft", name: "WordCraft", opens: ["txt"] }, appPage(engine));
      if (app.destroy) mount.onDispose(() => app.destroy?.());
    });
    this.root = root as unknown as HTMLElement;
    this.stop = () => {
      files.buses.delete(bus);
      open.close();
    };
  }

  private send(message: unknown): void {
    this.root.querySelector("iframe")?.contentWindow?.postMessage(message, "*");
  }

  type(words: string, line = 0): void {
    this.send({ type: words, line });
  }

  /** Look at a place: the line with the caret, how far down, how large. */
  look(at: number, scroll: number, scale = 1): void {
    this.send({ type: "", at, scroll, scale });
  }

  /** They go to another of the app's documents (the first is 0), and save and close the one they leave when `saving` and `closing`. */
  go(to: number, saving = false, closing = false): void {
    this.send({ go: to, saving, closing });
  }

  /** The app takes `ms` to open a document from now on (`blocks`: and does nothing else meanwhile). */
  opensIn(ms: number, blocks = false): void {
    this.send({ slowly: ms, blocks });
  }

  /** What the app saves comes `ms` after it said that it is saved. */
  savesIn(ms: number): void {
    this.send({ saving: ms });
  }

  /** The person drops a file from their computer on the page (null: a new document). */
  drop(name: string | null, text = ""): void {
    this.send({ drop: name, text });
  }

  /** The person opens a file from the app's own menu, or puts one into their document. */
  picks(insert = false): void {
    this.send({ picks: insert });
  }

  /** One of the app's dialogs is open, or closed again. */
  dialog(open: boolean): void {
    this.root.querySelector("iframe")?.focus();
    this.send({ dialog: open });
  }

  /** The person opens `path` in this window. */
  open(path: string): void {
    this.reopen({ path });
  }

  /** Another screen opened `path` in this window (and turned its AutoSave). */
  moved(path: string, autosave = true): void {
    this.place({ path, ...(autosave ? {} : { autosave }) });
  }

  async app(): Promise<{ documents: AppDocument[]; front: AppDocument }> {
    const tell = Math.random();
    return new Promise((resolve) => {
      const on = (event: MessageEvent) => {
        if (event.data?.told !== tell) return;
        removeEventListener("message", on);
        resolve(event.data as { documents: AppDocument[]; front: AppDocument });
      };
      addEventListener("message", on);
      this.send({ tell });
    });
  }

  async shows(words: string, ms = 8_000): Promise<boolean> {
    for (let i = 0; i < ms / 100; i += 1) {
      if ((await this.app()).front?.text.includes(words)) return true;
      await wait(100);
    }
    return false;
  }

  note(): string {
    return this.root.querySelector(".package-web-note")?.textContent ?? "";
  }

  press(label: string): void {
    [...this.root.querySelectorAll("button")].find((button) => button.textContent === label)?.click();
  }

  get rooted(): HTMLElement {
    return this.root;
  }

  /** The file dialog over this window, once it is there. */
  async asked(ms = 1_500): Promise<HTMLElement | null> {
    const dialog = (): HTMLElement | null => document.querySelector<HTMLElement>(".file-dialog:not(.closing)");
    await until(() => dialog()?.querySelector(".fx-item") !== null && dialog() !== null, ms);
    return dialog();
  }

  /** The person says where it goes, or which one they mean (null: they close the dialog). */
  async answers(path: string | null): Promise<void> {
    const dialog = await this.asked();
    const press = (label: RegExp, within: ParentNode = dialog ?? document): void => [...within.querySelectorAll<HTMLButtonElement>("button")].filter((button) => label.test(button.textContent ?? "")).at(-1)?.click();
    const name = dialog?.querySelector<HTMLInputElement>(".fx-pick-name");
    if (!name) return;
    if (path === null) return press(/^Cancel$/);
    name.value = path;
    name.dispatchEvent(new Event("input", { bubbles: true }));
    press(/^(Save|Open)$/);
    await wait(400);
    press(/^Replace$/, document);
    await wait(400);
  }

  close(): void {
    this.stop();
    this.stop = () => undefined;
  }
}

export const LINES = Array.from({ length: 60 }, (_, index) => `line ${index + 1}`).join("\n");

export async function pair(engine = true): Promise<{ files: Files; one: Screen; other: Screen; done: () => Promise<void> }> {
  const files = new Files();
  files.put("/letter.txt", LINES);
  globalThis.fetch = (async (url: string) => {
    const file = files.all.get(String(url).slice("test:".length));
    const answer = new Response(file?.text ?? "", { status: file ? 200 : 404, headers: { "x-rast-modified": String(file?.at ?? "") } });
    if (files.slow) await wait(files.slow);
    return answer;
  }) as typeof fetch;
  const [one, other] = [new Screen(files, "/letter.txt", engine), new Screen(files, "/letter.txt", engine)];
  await until(() => one.title.startsWith("letter.txt") && other.title.startsWith("letter.txt"));
  // (The window asks the app what it can do.)
  await wait(2_500);
  return {
    files,
    one,
    other,
    done: async () => {
      one.close();
      other.close();
      await wait(1_500);
    },
  };
}
