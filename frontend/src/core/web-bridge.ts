// A web page window's side of RAST's bridge (the page's side is
// `src/apphost/web_bridge.js`, which RAST serves in the page): messages
// between the RAST window and an app in its sandboxed frame that follows the
// Craft web host contract. The app takes documents (`open`), hands over what
// it saves (`save`, answered by `saved`), says when it has unsaved changes
// (`dirty`), and answers requests through its page command API (`request`,
// answered by `reply`). Any page's file pickers ask the window for the
// person's files (`pick`, answered at once by `pick-open` and then by
// `picked`), and its downloads come as
// saves (`save` with `download`). The page's own files (its WebAssembly) come
// from the window (`fetch`, answered at once by `fetch-open` and then by
// `fetched`), which keeps them in the browser's cache. The page's local fonts
// are the fonts RAST keeps for the apps (`fonts`, answered by `fonts-list`;
// a font's bytes: `font`, answered by `font-bytes`). WordCraft's own AutoSave
// switch, locked in a browser, turns the window's autosave on and off: the
// window says whether it offers it (`autosave`), the page whether it found
// the app's switch (`autosave-placed`) and what the person chose there
// (`autosave-set`). RAST's storage in the page
// (`web-storage.ts`) asks the window to keep what the page stores
// (`storage`, answered by `storage-reply` when it has an `id`). The person's
// own clicks and keys in the page (`activity`, at most a few a second) let
// RAST AI wait until they pause.
//
// Everything from the frame is the app's word, never trusted further than
// that: the window decides where a save goes.

/** A file the app saved or exported, for the window to store. */
export interface WebSave {
  /** The file's name (as the app gives it; clean it before use). */
  name: string;
  bytes: ArrayBuffer;
  /** Answer `saved` with it once stored (absent: nothing to answer). */
  id?: unknown;
  /** The saved file becomes the document's file (Save As). */
  saveAs: boolean;
  /** A download of the page's (not the app's Save): a copy saved where the person says. */
  download: boolean;
}

/** What a page's file picker asks for. */
export interface WebPick {
  /** The input's `accept` (file name extensions and media types, comma separated). */
  accept: string;
  multiple: boolean;
}

/** One of the app's own files, for the page. */
export interface WebAppFile {
  /** Its media type. */
  type: string;
  bytes: ArrayBuffer;
}

/**
 * The address of one of the app's own files the page may have from the
 * window: in the folder of the window's page (`/api/appweb/<key>/`, the
 * files of the app's version), on RAST's address, without a query, not a
 * page. Null for anything else.
 */
export function appFileUrl(requested: string, page: string, origin: string): string | null {
  let url: URL;
  try {
    url = new URL(requested);
  } catch {
    return null;
  }
  const folder = appFolder(page, origin)?.slice(origin.length);
  if (!folder || url.origin !== origin) return null;
  if (url.search || url.hash || url.username || url.password) return null;
  if (!url.pathname.startsWith(folder) || url.pathname.length === folder.length) return null;
  // The URL parser resolved dot segments; encoded ones stay suspect.
  if (/%2e|%2f|%5c/i.test(url.pathname) || /\.html?$/i.test(url.pathname)) return null;
  return url.href;
}

/** The folder of the window's page (`<origin>/api/appweb/<key>/`), null for another page. */
export function appFolder(page: string, origin: string): string | null {
  let pageUrl: URL;
  try {
    pageUrl = new URL(page, origin);
  } catch {
    return null;
  }
  const folder = /^\/api\/appweb\/[A-Za-z0-9_-]+\//.exec(pageUrl.pathname)?.[0];
  return folder && pageUrl.origin === origin ? origin + folder : null;
}

/** A font the page's `queryLocalFonts` offers (one of RAST's, `/api/fonts`). */
export interface WebFont {
  /** Its file's name on the server, which the page asks the bytes for. */
  file: string;
  family: string;
  style: string;
  fullName: string;
  postscriptName: string;
}

/** A file the person chose, for the page. */
export interface WebPickedFile {
  name: string;
  type: string;
  lastModified: number;
  bytes: ArrayBuffer;
}

export interface WebNotification {
  title: string;
  body: string;
  kind: "info" | "success" | "warning" | "error";
  persist: boolean;
  actionParams?: unknown;
}

export interface WebBridgeHooks {
  /** The app takes documents now. */
  ready?(): void;
  save?(save: WebSave): void;
  dirty?(dirty: boolean): void;
  failed?(error: string): void;
  /** A link to a website was followed; `own`: with a modifier key, for the person's own browser. */
  link?(url: string, own: boolean): void;
  /** A desktop notification raised by the web app (`<app>:notify` or `window.rastNotify`). */
  notify?(notification: WebNotification): void;
  /** What the page stores (`web-storage.ts`): the answer to send back. */
  storage?(request: Record<string, unknown>): Promise<unknown>;
  /** The page's file picker: the files the person chose (none: closed without). */
  pick?(request: WebPick): Promise<WebPickedFile[]>;
  /** One of the app's own files (the page checked nothing: `url` is the page's word). */
  fetch?(url: string): Promise<WebAppFile>;
  /** The page's local fonts: the fonts RAST keeps for the apps. */
  fonts?(): Promise<WebFont[]>;
  /** A font's bytes (the page checked nothing: `file` is the page's word). */
  font?(file: string): Promise<WebAppFile>;
  /** The person turned AutoSave on or off with the app's own switch. */
  autosaveSet?(on: boolean): void;
  /** Whether the page found the app's own AutoSave switch (and shows the window's there). */
  autosavePlaced?(placed: boolean): void;
  /** The person clicked or pressed a key in the page. */
  activity?(): void;
}

/** The frame's window, as the bridge posts to it. */
export interface WebFrameTarget {
  postMessage(message: unknown, targetOrigin: string, transfer?: Transferable[]): void;
}

/** How long after the page's modules ran the app may still say what it offers. */
export const OFFER_GRACE_MS = 4000;

interface Pending {
  resolve(value: unknown): void;
  reject(error: Error): void;
  timer: ReturnType<typeof setTimeout>;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

export class WebBridge {
  private documents = false;
  private commands = false;
  /** The page's bridge said something (an app that follows the contract runs in it). */
  private heard = false;
  /** When the page's modules ran (null: not yet). */
  private startedAt: number | null = null;
  private readonly pending = new Map<number, Pending>();
  private readonly waiters = new Set<() => void>();
  private nextId = 1;
  private disposed = false;

  constructor(
    private readonly target: WebFrameTarget,
    private readonly hooks: WebBridgeHooks,
    private readonly now: () => number = () => Date.now(),
  ) {}

  /** A message from the frame (the caller checked it came from the frame). */
  receive(data: unknown): void {
    if (this.disposed || !isRecord(data) || data.rastWeb !== 1) return;
    if (data.kind === "hello" || data.kind === "ready") this.heard = true;
    switch (data.kind) {
      case "hello":
        if (data.started === true && this.startedAt === null) this.startedAt = this.now();
        if (data.documents === true) this.documents = true;
        if (data.commands === true) this.commands = true;
        this.wake();
        break;
      case "ready": {
        const first = !this.documents;
        this.documents = true;
        this.wake();
        if (first) this.hooks.ready?.();
        break;
      }
      case "save":
        if (typeof data.name === "string" && data.bytes instanceof ArrayBuffer) {
          this.hooks.save?.({
            name: data.name,
            bytes: data.bytes,
            ...(data.id !== undefined ? { id: data.id } : {}),
            saveAs: data.saveAs === true,
            download: data.download === true,
          });
        }
        break;
      case "dirty":
        this.hooks.dirty?.(data.dirty === true);
        break;
      case "activity":
        this.hooks.activity?.();
        break;
      case "autosave-set":
        this.hooks.autosaveSet?.(data.on === true);
        break;
      case "autosave-placed":
        this.hooks.autosavePlaced?.(data.placed === true);
        break;
      case "link":
        if (typeof data.url === "string" && /^https?:\/\//i.test(data.url)) this.hooks.link?.(data.url, data.own === true);
        break;
      case "failed":
        this.hooks.failed?.(typeof data.error === "string" ? data.error : "");
        break;
      case "notify": {
        const title = typeof data.title === "string" ? data.title.trim() : "";
        if (!title) break;
        const body = typeof data.body === "string" ? data.body.trim() : "";
        const rawLevel = typeof data.level === "string" ? data.level.toLowerCase() : "info";
        const kind =
          rawLevel === "success" || rawLevel === "warning" || rawLevel === "error" || rawLevel === "info"
            ? rawLevel
            : "info";
        this.hooks.notify?.({
          title,
          body,
          kind,
          persist: data.persist !== false,
          ...(data.actionParams !== undefined ? { actionParams: data.actionParams } : {}),
        });
        break;
      }
      case "storage": {
        const id = typeof data.id === "number" ? data.id : null;
        const hook = this.hooks.storage;
        const answer = hook ? hook(data) : Promise.reject(new Error("this window keeps nothing for the page"));
        answer.then(
          (result) => {
            if (id !== null) this.post({ kind: "storage-reply", id, ok: true, result: result ?? null });
          },
          (error: unknown) => {
            if (id === null) return;
            const name = isRecord(error) && typeof error.storageName === "string" ? error.storageName : "UnknownError";
            const message = error instanceof Error ? error.message : String(error);
            this.post({ kind: "storage-reply", id, ok: false, error: message, name });
          },
        );
        break;
      }
      case "pick": {
        if (typeof data.id !== "number") break;
        const id = data.id;
        // The page asks for a reload unless the window says it shows its picker.
        this.post({ kind: "pick-open", id });
        const hook = this.hooks.pick;
        const request: WebPick = {
          accept: typeof data.accept === "string" ? data.accept.slice(0, 2000) : "",
          multiple: data.multiple === true,
        };
        (hook ? hook(request) : Promise.resolve([])).then(
          (files) => this.picked(id, files),
          () => this.picked(id, []),
        );
        break;
      }
      case "fetch": {
        if (typeof data.id !== "number" || typeof data.url !== "string") break;
        const id = data.id;
        const hook = this.hooks.fetch;
        if (!hook) break;
        // The page fetches the file itself unless the window says it has it in hand.
        this.post({ kind: "fetch-open", id });
        hook(data.url.slice(0, 4096)).then(
          (file) => this.post({ kind: "fetched", id, ok: true, type: file.type, bytes: file.bytes }, [file.bytes]),
          () => this.post({ kind: "fetched", id, ok: false }),
        );
        break;
      }
      case "fonts": {
        if (typeof data.id !== "number") break;
        const id = data.id;
        const hook = this.hooks.fonts;
        if (!hook) {
          this.post({ kind: "fonts-list", id, ok: false });
          break;
        }
        hook().then(
          (fonts) =>
            this.post({
              kind: "fonts-list",
              id,
              ok: true,
              fonts: fonts.map(({ file, family, style, fullName, postscriptName }) => ({ file, family, style, fullName, postscriptName })),
            }),
          () => this.post({ kind: "fonts-list", id, ok: false }),
        );
        break;
      }
      case "font": {
        if (typeof data.id !== "number" || typeof data.file !== "string") break;
        const id = data.id;
        const hook = this.hooks.font;
        (hook ? hook(data.file.slice(0, 255)) : Promise.reject(new Error("no fonts here"))).then(
          (file) => this.post({ kind: "font-bytes", id, ok: true, type: file.type, bytes: file.bytes }, [file.bytes]),
          () => this.post({ kind: "font-bytes", id, ok: false }),
        );
        break;
      }
      case "reply": {
        const id = typeof data.id === "number" ? data.id : NaN;
        const waiting = this.pending.get(id);
        if (!waiting) return;
        this.pending.delete(id);
        clearTimeout(waiting.timer);
        if (data.ok === true) waiting.resolve(data.result ?? null);
        else waiting.reject(new Error(typeof data.error === "string" && data.error ? data.error : "the app could not do it"));
        break;
      }
    }
  }

  /** Whether the app said it takes documents. */
  get takesDocumentsNow(): boolean {
    return this.documents;
  }

  /** Whether the page's bridge spoke (waits at most `limitMs`): a page without a Craft canvas never does. */
  heardFrom(limitMs: number): Promise<boolean> {
    return this.until(() => (this.heard ? true : null), limitMs);
  }

  /**
   * Whether the app takes documents (waits until it says, at most `limitMs`;
   * an `expected` app gets the whole `limitMs` to say so).
   */
  takesDocuments(limitMs: number, expected = false): Promise<boolean> {
    // An app known to open files (its package says what it opens) may take
    // longer than the grace to say so on a busy computer: wait for it.
    const gaveUp = () => (expected ? this.disposed : this.settled());
    return this.until(() => (this.documents ? true : gaveUp() ? false : null), limitMs);
  }

  /** Whether the app answers requests (waits until it says, at most `limitMs`). */
  takesCommands(limitMs: number): Promise<boolean> {
    return this.until(() => (this.commands ? true : this.settled() ? false : null), limitMs);
  }

  /** Hand the app a document to open (the bytes move to the frame). */
  open(name: string, bytes: ArrayBuffer): void {
    this.post({ kind: "open", name, bytes }, [bytes]);
  }

  /** The files for the page's picker `id` (none: the person closed it). */
  private picked(id: number, files: WebPickedFile[]): void {
    this.post(
      { kind: "picked", id, files: files.map(({ name, type, lastModified, bytes }) => ({ name, type, lastModified, bytes })) },
      files.map((file) => file.bytes),
    );
  }

  /** Whether the window offers AutoSave, and whether it is on (for the app's own switch). */
  autosave(offered: boolean, on: boolean): void {
    this.post({ kind: "autosave", offered, on });
  }

  /** The save `id` is stored. */
  saved(id: unknown): void {
    this.post({ kind: "saved", id });
  }

  /** Ask the frame what the app offers again (after the frame reloaded). */
  hello(): void {
    this.post({ kind: "hello" });
  }

  /** One request to the app's page command API. */
  request(method: string, params: unknown, timeoutMs: number): Promise<unknown> {
    if (this.disposed) return Promise.reject(new Error("the window is closed"));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`no answer in ${Math.round(timeoutMs / 1000)} seconds`));
      }, timeoutMs);
      this.pending.set(id, { resolve, reject, timer });
      this.post({ kind: "request", id, method, params: params ?? {} });
    });
  }

  dispose(): void {
    if (this.disposed) return;
    this.disposed = true;
    for (const waiting of this.pending.values()) {
      clearTimeout(waiting.timer);
      waiting.reject(new Error("the window is closed"));
    }
    this.pending.clear();
    this.wake();
  }

  /** The page ran long enough that what it offers is what it says. */
  private settled(): boolean {
    return this.disposed || (this.startedAt !== null && this.now() - this.startedAt >= OFFER_GRACE_MS);
  }

  private post(message: Record<string, unknown>, transfer: Transferable[] = []): void {
    if (this.disposed) return;
    // The frame's origin is opaque: it has no name to address it by.
    this.target.postMessage({ rastWeb: 1, ...message }, "*", transfer);
  }

  private wake(): void {
    for (const waiter of [...this.waiters]) waiter();
  }

  private until(decide: () => boolean | null, limitMs: number): Promise<boolean> {
    const first = decide();
    if (first !== null) return Promise.resolve(first);
    return new Promise((resolve) => {
      const check = () => {
        const answer = this.disposed ? false : decide();
        if (answer === null) return;
        done(answer);
      };
      const tick = setInterval(check, 250);
      const limit = setTimeout(() => done(decide() ?? false), limitMs);
      const done = (answer: boolean) => {
        clearInterval(tick);
        clearTimeout(limit);
        this.waiters.delete(check);
        resolve(answer);
      };
      this.waiters.add(check);
    });
  }
}

/** A file name the app gave, as one safe name (empty when nothing is left). */
export function cleanFileName(raw: string): string {
  const last = raw.split(/[/\\]/).pop() ?? "";
  // eslint-disable-next-line no-control-regex
  const name = last.replace(/[\u0000-\u001f\u007f]/g, "").trim().slice(0, 255);
  return name === "." || name === ".." ? "" : name;
}
