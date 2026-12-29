// A web page window: the app's page in a sandboxed frame of its own origin,
// which reaches nothing of RAST. The page works with the person's RAST files
// through the window (see `web-bridge.ts`): its file pickers choose from
// them and its downloads are saved among them. An app that follows the Craft
// web host contract also takes documents: the window opens `{ path }` in it,
// stores what it saves (Save writes the open file, or the file it opened
// through the picker; Save As and exports ask for a folder), and answers
// other apps' requests (RAST AI working in it) through its page command API.
// RAST AI works in this window as the person sees it (RAST host API 10): it
// opens its documents here (`rast.open`, `rast.openFile`), waits until the
// person paused their own clicks and keys (`rast.pause`), reads where the
// window is (`rast.state`), and what the app saves while it works goes
// beside the open file (Home for a new one) without asking. `rast.copy`
// hands RAST AI a copy the app makes with one of its own methods (an export
// that leaves the document as it is), kept off the person's files: RAST AI
// goes on from it when this page closes before a new document was saved.
// What the page stores (its localStorage and IndexedDB) the window keeps for
// the account (see `web-storage.ts`). The app's own files (its WebAssembly,
// PdfCraft's 117 MB) the window keeps in the browser's cache for RAST's
// address: the browser caches nothing for the frame, so every start, and
// every reload of the desktop, downloaded the whole app again. The window
// shows the app's icon and name over the frame until the app runs and the
// document it had open is back.
// Somebody may have the same document open on another screen, and the app
// knows nothing of them: the window reads the document again when they saved
// it, where the person here is in it (`web-place.ts`), and saves more often
// while others are here. What was written here meanwhile never takes the
// place of theirs: the server refuses such a save, and the window keeps it
// in a file of its own beside the document.

import { baseName, joinPath, parentPath } from "../apps/files/types";
import { pickFiles, pickSaveTarget } from "../apps/files/picker";
import { AppLifecycle } from "../components/lifecycle";
import { ApiError } from "./api";
import type { AppContext, AppInstance } from "./app";
import { switchControl } from "./components";
import { h } from "./dom";
import { appIconSvg } from "./icons";
import { openAddress } from "./links";
import { getRealtime } from "./realtime";
import type { FileEntry } from "./types";
import { errorMessage } from "./ui";
import {
  appFileUrl,
  appFolder,
  cleanFileName,
  WebBridge,
  type WebAppFile,
  type WebPick,
  type WebPickedFile,
  type WebSave,
} from "./web-bridge";
import { appFonts, fontBytes } from "./app-fonts";
import { placeInPdf, placeInWord, type AppPlace, type AskApp } from "./web-place";
import { frameName, WebAppStorage } from "./web-storage";

/** What a web page window's frame may do (the server's policy says the same). */
export const WEB_SANDBOX = "allow-scripts allow-forms allow-modals allow-popups allow-downloads allow-pointer-lock";

/** Largest file the window hands an app (the Craft apps' own limit), and most bytes of one pick. */
const MAX_OPEN_BYTES = 512 * 1024 * 1024;
/** How long an app may take to start before it is asked something. */
const START_LIMIT_MS = 90_000;
/** How long one request to the app may take. */
const REQUEST_LIMIT_MS = 45_000;
/** How long the page waits for the account's storage before it starts without. */
const STORAGE_WAIT_MS = 8_000;
/** How long the cover may wait for the app (then the page shows as it is). */
const COVER_LIMIT_MS = 180_000;
/** How long after the page loaded its bridge has to speak (a page without a Craft canvas never does). */
const HEARD_WAIT_MS = 1_500;
/** Files this large say how far their download got on the cover. */
const PROGRESS_FROM_BYTES = 2 * 1024 * 1024;
/** RAST AI's next step waits until the person paused this long… */
const PAUSE_MS = 1_500;
/** …at most this long. */
const PAUSE_LIMIT_MS = 15_000;
/** A save this soon after another app's request is that app's (RAST AI's). */
const AGENT_SAVE_GRACE_MS = 3_000;
/** How long the window asks the app which document is in front. */
const INSPECT_LIMIT_MS = 5_000;
/** A document with a file saves itself this long after the person (or RAST AI) paused… */
const AUTOSAVE_IDLE_MS = 2_000;
/** …or this long after it changed, while they keep typing. */
const AUTOSAVE_MAX_MS = 30_000;
/** How often the window looks whether a change waits to be saved. */
const AUTOSAVE_EVERY_MS = 1_000;
/** While others are on this desktop they see what is saved: sooner after a pause… */
const BESIDE_IDLE_MS = 1_000;
/** …and while the person keeps typing, seldomer where a save takes the app long (one part of this many). */
const BESIDE_MAX_MS = 4_000;
const SAVING_PART = 20;
/** A save that failed is tried again after this, then after twice that and so on, at most… */
const SAVE_AGAIN_MS = 10_000;
const SAVE_AGAIN_MAX_MS = 5 * 60_000;
/** …and for so long after its window was closed. */
const SAVE_LATE_MS = 10 * 60_000;
/** A document somebody else saved is read again once the person here has rested this long. */
const REST_MS = 800;
/** How long the app may take to show a document it was handed. */
const OPENED_MS = 5_000;
/** Largest document an app gets through its command API. */
const MAX_COMMAND_BYTES = 32 * 1024 * 1024;
/** Somebody who wrote in the page writes on until they paused this long. */
const WRITING_MS = 4_000;
/** How often the window looks for an open document to give RAST's fonts to. */
const FONTS_EVERY_MS = 3_000;
/** While RAST fetches its fonts, how often the window looks for more. */
const FONTS_AGAIN_MS = 60_000;
/** How long a closed window's page is still heard: longer than the window takes to leave the desktop. */
const LAST_WORDS_MS = 1_000;
/** How long the window waits for the app's own AutoSave switch before showing one in its title bar. */
const AUTOSAVE_PLACE_MS = 6_000;
/** How long after giving the app RAST's fonts the window looks at what it still asks for. */
const FONTS_SETTLE_MS = 2_000;

/** How an app lists its documents and saves the one in front (its page command API). */
interface SaveWay {
  list: string;
  method: string;
  params: Record<string, unknown>;
}

/** WordCraft's way: `ui.inspect` lists the documents, `engine.execute file.save` saves. */
const ENGINE_SAVE: SaveWay = { list: "ui.inspect", method: "engine.execute", params: { command: "file.save" } };
/** PdfCraft's (the Craft apps' registry commands): `ui.state` lists them, `ui.command file.save` saves. */
const COMMAND_SAVE: SaveWay = { list: "ui.state", method: "ui.command", params: { id: "file.save" } };

/** What the app handed over to be stored. */
interface Kept {
  save: WebSave;
  /** RAST AI's, or an autosave. */
  byAgent: boolean;
  auto: boolean;
  /** The app's document whose save command it was (undefined: the person's own save, of the one in front). */
  appDocument: unknown;
  /** Which of the app's documents it is, once that is known. */
  id?: unknown;
  /** Where the person said it goes. */
  target?: string;
  /** It did not reach the server, and is tried again. */
  again?: boolean;
}

/** One of the app's open documents, as its list says. */
export interface AppDocument {
  id: unknown;
  /** Its file's name (none: a new document, never saved). */
  name: string | null;
  dirty: boolean;
  active: boolean;
}
/** How long a copy (`rast.copy`) may take after the app's method answered… */
const COPY_LIMIT_MS = 10_000;
/** …and its largest size. */
const MAX_COPY_BYTES = 16 * 1024 * 1024;
/** How long a window brought forward takes to show again. */
const SHOW_MS = 300;

interface WebWindow {
  appId: string;
  name: string;
  /** Files the app opens (its package says): it takes documents. */
  opens?: string[] | null;
}

function pathOf(params: unknown): string | null {
  const path = (params as { path?: unknown } | null | undefined)?.path;
  return typeof path === "string" && path.startsWith("/") && path.length > 1 ? path : null;
}

/** The window's AutoSave as its saved state says (`{autosave: false}`: off; null: not said). */
export function autosaveOf(params: unknown): boolean | null {
  const autosave = (params as { autosave?: unknown } | null | undefined)?.autosave;
  return typeof autosave === "boolean" ? autosave : null;
}

/** The AutoSave a new window of the app starts with: the account's last choice in this browser, else on. */
function autosaveDefault(key: string): boolean {
  try {
    return globalThis.localStorage?.getItem(key) !== "off";
  } catch {
    return true;
  }
}

/**
 * A response's bytes, saying how many came so far. `size` is how many there
 * will be: they go straight to their place, so that a program of 100 MB is
 * held once and not twice. When it is wrong there is room for more.
 */
export async function readAll(response: Response, size: number, progress: ((done: number) => void) | null): Promise<ArrayBuffer> {
  if (!progress || !response.body) return response.arrayBuffer();
  const reader = response.body.getReader();
  let bytes = new Uint8Array(Math.max(0, size));
  let done = 0;
  for (;;) {
    const next = await reader.read();
    if (next.done) break;
    const end = done + next.value.byteLength;
    if (end > bytes.byteLength) {
      const more = new Uint8Array(Math.max(end, bytes.byteLength * 2));
      more.set(bytes.subarray(0, done));
      bytes = more;
    }
    bytes.set(next.value, done);
    done = end;
    progress(done);
  }
  return done === bytes.byteLength ? bytes.buffer : bytes.slice(0, done).buffer;
}

/** Show a web page window: its page fills the window. */
export function mountWebPage(ctx: AppContext, window: WebWindow, page: string): AppInstance {
  const lifecycle = new AppLifecycle(ctx);
  const takesFiles = Boolean(window.opens?.length);
  const frame = document.createElement("iframe");
  frame.className = "package-web-frame";
  frame.title = window.name;
  frame.setAttribute("sandbox", WEB_SANDBOX);
  frame.setAttribute("allow", "fullscreen; clipboard-read; clipboard-write");
  frame.setAttribute("referrerpolicy", "no-referrer");
  ctx.root.classList.add("package-web-root");

  // The app's icon and name until it runs.
  const app = ctx.desktop.apps().find((entry) => entry.id === window.appId);
  const coverStatus = h("div", { class: "package-web-cover-status" }, `Starting ${window.name}…`);
  const coverBar = h("span", { class: "package-web-cover-fill" });
  const cover = h(
    "div",
    { class: "package-web-cover", role: "status" },
    h("div", { class: "package-web-cover-icon" }, appIconSvg(window.appId, app?.icon ?? "package", 56)),
    h("div", { class: "package-web-cover-name" }, window.name),
    h("div", { class: "package-web-cover-bar" }, coverBar),
    coverStatus,
  );
  ctx.root.replaceChildren(cover);
  let covered = true;
  const uncover = () => {
    if (!covered) return;
    covered = false;
    cover.classList.add("is-leaving");
    lifecycle.setTimeout(() => cover.remove(), 240);
  };
  lifecycle.setTimeout(uncover, COVER_LIMIT_MS);

  let path: string | null = null;
  let dirty = false;
  let opened = 0;
  /** The document being opened: requests wait for it. */
  let opening: Promise<void> = Promise.resolve();
  let saving: Promise<void> = Promise.resolve();
  /** Saves on their way to the server. */
  let storing = 0;
  let storageWarned = false;
  /** The files the app's picker opened, one at a time, by name: the app's Save of that name writes it. */
  const picked = new Map<string, string>();
  /** Where the picker opens next: the folder of the last file chosen. */
  let pickFolder: string | null = null;
  // RAST AI in this window (see the top).
  /** When the person last clicked or pressed a key in the app, and how often since RAST AI asked. */
  let lastActivity = 0;
  let activities = 0;
  /** Another app's requests running now, and when the last ended: what the app saves then is theirs. */
  let working = 0;
  let workEnded = 0;
  /** Files saved for those requests since RAST AI last asked. */
  const agentSaved: string[] = [];
  /** Which file the app's documents were read from or saved as last (its `modifiedAt`), by path. */
  const versions = new Map<string, number>();
  /** Somebody else saved these since. */
  const behind = new Set<string>();
  /** The document here has a file of its own (`path`) since somebody else saved the window's (`of`). */
  let aside: { of: string } | null = null;
  /** The app's documents that got one (`file`), by id: their saves go there, whatever the window shows. */
  const ownFiles = new Map<unknown, { file: string; of: string }>();
  const note = h("div", { class: "package-web-note", role: "status" });
  /** Others are on this desktop now. */
  let live = false;
  /** How long the app's last save took. */
  let saveTook = 0;
  /** Saves that did not reach the server, by the app's document: tried again, whatever the window shows by then. */
  const waiting = new Map<unknown, Kept>();
  /** How often saving failed in a row, and when to try again. */
  let failed = 0;
  let saveAgainAt = 0;
  /** The person changes the document now, as the others were told. */
  let changedAt = 0;
  let toldWriting = false;
  /**
   * Files this window wrote, each with the app's document that wrote it (its
   * id; undefined: not known, a save of the person's): a save of another
   * of the app's documents writes a file of its own.
   */
  const written = new Map<string, unknown>();
  /** The app's document RAST AI's last save command was for (its id, `ui.inspect`'s). */
  let savingDocument: unknown = undefined;
  /** How the app saves (asked once; null: it has no save command to give). */
  let saveWay: SaveWay | null | undefined = undefined;
  /** The document an autosave is for (its id): the app's next save writes that document's file. */
  let autoSaving: { id: unknown } | null = null;
  /** An autosave looks or saves now. */
  let autosaveBusy = false;
  /** When the app's changes began to wait for a save (0: none waits). */
  let dirtySince = 0;
  /** AutoSave, the switch in the title bar: the window's own, and the account's last choice for new windows. */
  const autosaveKey = `rast.autosave.${ctx.store.get().user?.id ?? 0}.${window.appId}`;
  let autosaveOn = autosaveOf(ctx.params) ?? autosaveDefault(autosaveKey);
  /**
   * Where the switch shows: in the app's own place when the page found it
   * (WordCraft's title bar), else in the window's title bar. Null: not said yet.
   */
  let autosaveInApp: boolean | null = null;
  const autosaveSwitch = switchControl({
    label: "AutoSave",
    checked: autosaveOn,
    onChange: (on) => setAutosave(on),
  });
  /** AutoSave on or off (either switch): kept for the window and the account's next windows. */
  function setAutosave(on: boolean): void {
    autosaveOn = on;
    autosaveSwitch.setChecked(on);
    try {
      globalThis.localStorage?.setItem(autosaveKey, on ? "on" : "off");
    } catch {
      // A browser without storage: this window keeps it.
    }
    saveWindowState();
    if (saveWay) bridge.autosave(true, on);
    if (on) void autosave();
  }
  /** The switch in the window's title bar, unless the app shows it in its own place. */
  function showAutosaveSwitch(): void {
    if (!saveWay) return;
    ctx.window.setTitleTools?.(autosaveInApp === true ? null : autosaveSwitch.el);
  }
  autosaveSwitch.el.title = "Saves the document by itself a moment after each change (a new document after its first Save)";
  /** The window's place, for the desktop to open it again (here and on the other screens): its file and AutoSave. */
  const saveWindowState = (file: string | null = aside ? aside.of : path) => {
    ctx.saveState({ ...(file ? { path: file } : {}), ...(autosaveOn ? {} : { autosave: false }) });
  };
  /** The chat whose work this window has open (`rast.open`, `rast.openFile`). */
  let holder: string | null = null;
  /** A document RAST AI handed over unsaved: the app takes it as saved. */
  let unsavedCopy = false;
  /** RAST AI's copy on its way (`rast.copy`): the app's next save is it, not a file. */
  let copying: ((save: WebSave) => void) | null = null;
  /** The file RAST AI's last method named (`file.saveAs {path}`): its next save of that name goes there. */
  let wanted: { name: string; path: string } | null = null;
  const storage = new WebAppStorage(ctx.api, window.appId, (error) => {
    if (storageWarned || lifecycle.signal.aborted) return;
    storageWarned = true;
    ctx.toast.warning(`${window.name} could not keep its settings: ${errorMessage(error)}`);
  });

  /** Words of this window are not in a file yet. */
  const unsaved = (): boolean => dirty || unsavedCopy || waiting.size > 0;
  const showTitle = () => {
    const mark = unsaved() ? "• " : "";
    ctx.setTitle(path ? `${mark}${baseName(path)} — ${window.name}` : `${mark}${window.name}`);
  };

  const bridge = new WebBridge(
    { postMessage: (message, origin, transfer) => frame.contentWindow?.postMessage(message, origin, transfer ?? []) },
    {
      save: (save) => {
        if (copying) {
          const take = copying;
          copying = null;
          take(save);
          if (save.id !== undefined) bridge.saved(save.id);
          return;
        }
        const auto = autoSaving;
        autoSaving = null;
        if (auto && !save.saveAs && !save.download) {
          keep({ save, byAgent: false, auto: true, appDocument: auto.id });
          return;
        }
        const byAgent = working > 0 || Date.now() - workEnded < AGENT_SAVE_GRACE_MS;
        const appDocument = byAgent ? savingDocument : undefined;
        keep({ save, byAgent, auto: false, appDocument });
      },
      dirty: (next) => {
        if (next && !dirty) dirtySince = Date.now();
        if (!next) dirtySince = 0;
        dirty = next;
        if (next) changedAt = Date.now();
        showTitle();
        tellWriting();
      },
      failed: (error) => {
        uncover();
        if (error) ctx.toast.warning(`${window.name}: ${error}`);
      },
      notify: (item) => {
        if (ctx.notify) {
          ctx.notify({
            title: item.title,
            body: item.body,
            kind: item.kind,
            actionApp: window.appId,
            actionParams: item.actionParams,
            persist: item.persist,
          });
        } else {
          ctx.toast.show(item.body || item.title, {
            title: item.body ? item.title : undefined,
            kind: item.kind,
            appId: window.appId,
            appName: window.name,
            actionApp: window.appId,
            actionParams: item.actionParams,
            persist: item.persist,
          });
        }
      },
      // As for any page, only while the person does something.
      link: (url, own) => {
        if (navigator.userActivation?.isActive !== false) openAddress(url, own);
      },
      storage: (request) => storage.handle(request),
      pick: (request) => choose(request),
      fetch: (url) => appFile(url),
      autosaveSet: (on) => {
        if (saveWay) setAutosave(on);
      },
      autosavePlaced: (placed) => {
        autosaveInApp = placed;
        if (!saveWay) return;
        bridge.autosave(true, autosaveOn);
        showAutosaveSwitch();
      },
      fonts: () => appFonts(ctx.api).then(({ fonts }) => fonts),
      font: (file) => fontBytes(ctx.api, file, lifecycle.signal),
      activity: () => {
        lastActivity = Date.now();
        activities += 1;
      },
    },
  );

  // The page starts with the account's localStorage of the app in the
  // frame's name (without it, when RAST is slow to answer, the page keeps
  // nothing, as before). The browser gives the page the name the frame has
  // when it joins the window, so the frame joins with its name and address.
  const wait = new Promise<never>((_, reject) => setTimeout(() => reject(new Error("RAST took too long")), STORAGE_WAIT_MS));
  void Promise.race([storage.loadLocal(), wait])
    .then(
      (items) => {
        // `files`: this window serves the app's own files from the browser's cache.
        frame.name = frameName(items, true);
      },
      () => undefined,
    )
    .finally(() => {
      if (lifecycle.signal.aborted) return;
      frame.src = page;
      ctx.root.replaceChildren(frame, ...(covered ? [cover] : []));
      showNote();
    });
  // The cover stays until the app runs and has the document back; a page
  // that does not follow the contract shows once it loaded.
  frame.addEventListener("load", () => {
    void (async () => {
      if (!(await bridge.heardFrom(HEARD_WAIT_MS))) return uncover();
      await bridge.takesDocuments(START_LIMIT_MS, takesFiles);
      await opening;
      lifecycle.setTimeout(uncover, 300);
    })();
  });
  const leaving = () => void storage.flush(true);
  globalThis.addEventListener("pagehide", leaving);

  const onMessage = (event: MessageEvent) => {
    if (frame.contentWindow && event.source === frame.contentWindow) bridge.receive(event.data);
  };
  globalThis.addEventListener("message", onMessage);

  /**
   * Show the file at `next` from the person's files in the app. `by`: RAST AI
   * opens it, or another screen, and the person here looks on. What was
   * written here so far is saved first; as long as it is not, another
   * screen's document does not take its place.
   */
  function openDocument(next: string, by: "person" | "agent" | "screen" = "person"): void {
    const ticket = ++opened;
    const left = (): boolean => ticket !== opened || lifecycle.signal.aborted;
    const name = baseName(next);
    opening = (async () => {
      if (!(await bridge.takesDocuments(START_LIMIT_MS, takesFiles))) {
        if (ticket === opened) ctx.toast.info(`${window.name} opens files from its own File menu.`);
        return;
      }
      const response = await fetch(ctx.api.downloadUrl(next), { credentials: "same-origin", signal: lifecycle.signal });
      if (!response.ok) throw new Error(response.status === 404 ? "it is no longer there" : `the server answered ${response.status}`);
      const size = Number(response.headers.get("content-length") ?? "0");
      if (size > MAX_OPEN_BYTES) throw new Error("it is larger than 512 MB");
      const bytes = await response.arrayBuffer();
      if (left()) return;
      const all = await allSaved();
      if (left() || (by === "screen" && !all)) return;
      // The app may have it open already, behind another one or as it was before.
      const there = await documentOf(next).catch(() => undefined);
      const same = there !== undefined && versionOf(response) === versions.get(next);
      if (left()) return;
      if (there && (there.dirty || same)) {
        await bringForward(there.id);
      } else {
        let id: unknown = undefined;
        // (An app that is starting takes it as soon as it can.)
        if (saveWay === undefined && by === "person") bridge.open(name, bytes);
        else id = await show(name, bytes);
        readFrom(next, response, id);
        if (there && id !== undefined) await closeDocument(there.id).catch(() => undefined);
      }
      path = next;
      aside = null;
      showNote();
      dirty = there?.dirty === true;
      unsavedCopy = false;
      holder = null;
      // A Save of this document by its name writes it, also once another is in front.
      picked.set(name, next);
      saveWindowState();
      showTitle();
      // The app reads it in its next frames.
      await new Promise((resolve) => setTimeout(resolve, 400));
    })().catch((error) => {
      if (lifecycle.signal.aborted) return;
      ctx.toast.error(`Could not open ${name}: ${errorMessage(error)}`);
    });
    // Somebody may have saved it while it was on its way.
    void opening.then(() => look());
  }

  /** One of the app's own files, from the browser's cache (filled on the app's first start). */
  const cacheName = `rast-web-app:${window.appId}`;
  const folder = appFolder(page, location.origin);
  let pruned = false;
  async function appFile(requested: string): Promise<WebAppFile> {
    const url = appFileUrl(requested, page, location.origin);
    if (!url || !folder) throw new Error("not one of the app's files");
    const store = typeof caches === "undefined" ? null : await caches.open(cacheName).catch(() => null);
    if (store && !pruned) {
      // One version of the app is kept: the files of the others go.
      pruned = true;
      void store
        .keys()
        .then((requests) => Promise.all(requests.filter((r) => !r.url.startsWith(folder)).map((r) => store.delete(r))))
        .catch(() => undefined);
    }
    const kept = store ? await store.match(url).catch(() => undefined) : undefined;
    if (kept) return { type: kept.headers.get("content-type") ?? "", bytes: await kept.arrayBuffer() };
    const response = await fetch(url, { credentials: "omit", signal: lifecycle.signal });
    if (!response.ok) throw new Error(`the server answered ${response.status}`);
    const keeping = store ? store.put(url, response.clone()).catch(() => undefined) : Promise.resolve();
    // A compressed file's length is not what arrives: RAST says its whole size.
    // Where something in between compressed it, its progress goes unsaid.
    const encoded = (response.headers.get("content-encoding") ?? "identity") !== "identity";
    const size = response.headers.get("x-rast-size") ?? (encoded ? null : response.headers.get("content-length"));
    const total = Number(size ?? "0");
    const bytes = await readAll(response, total, total >= PROGRESS_FROM_BYTES ? (done) => downloading(done, total) : null);
    await keeping;
    return { type: response.headers.get("content-type") ?? "", bytes };
  }

  /** The cover says how far the app's download got (its first start in this browser). */
  function downloading(done: number, total: number): void {
    if (!covered) return;
    const mb = (bytes: number) => Math.round(bytes / (1024 * 1024));
    coverStatus.textContent = `Getting ${window.name} for this browser · ${mb(done)} of ${mb(total)} MB`;
    coverBar.style.width = `${Math.min(100, Math.round((done / total) * 100))}%`;
    cover.classList.add("is-downloading");
    if (done >= total) {
      coverStatus.textContent = `Starting ${window.name}…`;
      cover.classList.remove("is-downloading");
    }
  }

  /** The app's own Open: files the person chooses from their RAST files. */
  async function choose(request: WebPick): Promise<WebPickedFile[]> {
    if (lifecycle.signal.aborted) return [];
    const entries = await pickFiles(ctx, lifecycle, {
      title: request.multiple ? `Open files in ${window.name}` : `Open a file in ${window.name}`,
      confirmLabel: "Open",
      startPath: pickFolder ?? (path ? parentPath(path) : "/"),
      accept: request.accept,
      multiple: request.multiple,
    });
    if (!entries || entries.length === 0 || lifecycle.signal.aborted) return [];
    const total = entries.reduce((sum, entry) => sum + Math.max(0, entry.size), 0);
    if (total > MAX_OPEN_BYTES) {
      ctx.toast.error(`${window.name} opens up to 512 MB at a time. Choose fewer or smaller files.`);
      return [];
    }
    const files: WebPickedFile[] = [];
    try {
      for (const entry of entries) {
        const response = await fetch(ctx.api.downloadUrl(entry.path), { credentials: "same-origin", signal: lifecycle.signal });
        if (!response.ok) throw new Error(response.status === 404 ? `${entry.name} is no longer there` : `the server answered ${response.status} for ${entry.name}`);
        const bytes = await response.arrayBuffer();
        readFrom(entry.path, response);
        files.push({ name: entry.name, type: entry.mime || "", lastModified: entry.modifiedAt || Date.now(), bytes });
      }
    } catch (error) {
      if (!lifecycle.signal.aborted) ctx.toast.error(`Could not open the file: ${errorMessage(error)}`);
      return [];
    }
    const first = entries[0];
    if (first) pickFolder = parentPath(first.path);
    if (entries.length === 1 && first) {
      picked.set(first.name, first.path);
      // An app that takes documents gets it back after a reload of the desktop.
      if (bridge.takesDocumentsNow) {
        holder = null;
        unsavedCopy = false;
        path = first.path;
        aside = null;
        showNote();
        saveWindowState();
        showTitle();
      }
    }
    return files;
  }

  /** Where a Save As or an export goes: the folder and name the person picks. */
  async function chooseTarget(name: string): Promise<string | null> {
    const target = await pickSaveTarget(ctx, lifecycle, {
      title: `Save “${name}” as`,
      name,
      startPath: pickFolder ?? (path ? parentPath(path) : "/"),
    });
    if (target !== null) pickFolder = parentPath(target);
    return target;
  }

  /**
   * Where RAST AI's Save As or export goes: the folder its method named
   * (`file.saveAs {path: "/Docs/Report.docx"}`), else beside the open file
   * (Home for a new one), under a name of its own (`name (2).ext`) beside a
   * file there that this window did not write.
   */
  async function placeFor(name: string, appDocument: unknown): Promise<string> {
    let folder = path ? parentPath(path) : "/";
    const named = wanted;
    wanted = null;
    if (named && named.name === name) {
      const there = await ctx.api
        .get<{ kind?: string }>("/api/files/stat", { path: parentPath(named.path) })
        .then((stat) => stat.kind === "dir")
        .catch(() => false);
      if (there) folder = parentPath(named.path);
    }
    for (let n = 1; n < 1000; n += 1) {
      const candidate = joinPath(folder, n === 1 ? name : numberedName(name, n));
      if ((candidate === path || written.has(candidate)) && writtenBy(candidate, appDocument)) return candidate;
      const exists = await ctx.api
        .get("/api/files/stat", { path: candidate })
        .then(() => true)
        .catch(() => false);
      if (!exists) return candidate;
    }
    return joinPath(folder, name);
  }

  /** Whether `appDocument`'s save may write `file`: no other of the app's documents wrote it. */
  function writtenBy(file: string, appDocument: unknown): boolean {
    const writer = written.get(file);
    return writer === undefined || appDocument === undefined || writer === appDocument;
  }

  /** The key of a document's file among the picked ones: its name, and its id when known. */
  function pickedKey(name: string, appDocument: unknown): string {
    return appDocument === undefined ? name : `${name}\u0000${String(appDocument)}`;
  }

  /**
   * The file a Save of the document `name` (the app's document
   * `appDocument`) writes: the open file, or the file of that name the app
   * opened through the picker or saved before. None: a new document.
   */
  function fileOf(name: string, appDocument: unknown): string | null {
    const own = ownFiles.get(appDocument);
    if (own) return own.file;
    const mine = (file: string | null | undefined): file is string => !!file && writtenBy(file, appDocument);
    if (mine(path) && baseName(path) === name) return path;
    return [picked.get(pickedKey(name, appDocument)), picked.get(name)].find(mine) ?? null;
  }

  /** Store what the app saved, one after the other. */
  function keep(entry: Kept): void {
    storing += 1;
    saving = saving
      .then(() => store(entry))
      .catch((error) => notSaved(entry, error))
      .finally(() => {
        storing -= 1;
      });
  }

  async function store(entry: Kept): Promise<void> {
    const { save, byAgent, auto, appDocument } = entry;
    const name = cleanFileName(save.name) || "Untitled";
    const ask = !save.download && !lifecycle.signal.aborted;
    const id = appDocument ?? entry.id ?? (ask ? (await frontDocument().catch(() => undefined))?.id : undefined);
    entry.id = id;
    // A later save of the same document takes the place of one that waits.
    if (entry.again && waiting.get(id ?? name) !== entry) return;
    if (!save.download) waiting.delete(id ?? name);
    // Save writes the open file, or the file of that name the app opened
    // through the picker; everything else goes where the person says (or,
    // saved for RAST AI, beside the open file). A document RAST AI saved
    // has its own file (`name` and its id): two of the app's documents of
    // one name each write theirs. An autosave writes the document's file
    // only.
    const kept = pickedKey(name, appDocument);
    const own = save.download || save.saveAs || entry.target ? null : fileOf(name, id);
    const target = own ?? entry.target ?? (auto ? null : byAgent ? await placeFor(name, appDocument) : await chooseTarget(name));
    if (!target) {
      // The app takes it as saved all the same.
      if (!save.download) {
        unsavedCopy = true;
        showTitle();
      }
      return;
    }
    if (!own) entry.target = target;
    // RAST AI's file may take a numbered name (`Report (2).docx`): the
    // app's next Save of this name (of this document) writes it again.
    const fileName = baseName(target);
    if ((fileName !== name || appDocument !== undefined) && !save.download && !ownFiles.has(id)) picked.set(kept, target);
    const file = new File([save.bytes], fileName);
    // Only in the place of the file this document came from.
    const was = own ? versions.get(target) : undefined;
    try {
      saved(target, await ctx.api.upload(parentPath(target), file, { name: fileName, overwrite: true, ...(was === undefined ? {} : { was }) }));
    } catch (error) {
      if (was === undefined || !(error instanceof ApiError) || error.code !== "changed") throw error;
      await keepBeside(target, entry, name);
      return;
    }
    if (!save.download) {
      written.set(target, id);
      unsavedCopy = false;
    }
    if (byAgent) agentSaved.push(target);
    if (save.id !== undefined) bridge.saved(save.id);
    // (One that was tried again may be behind another document by now.)
    const shown = !entry.again || (await frontDocument().catch(() => undefined))?.id === id;
    const another = ownFiles.get(id);
    if (another && !save.saveAs && !save.download) {
      // The person is back in the document that has a file of its own.
      if (shown && target !== path) goAside(another);
    } else if (target !== path) {
      if (!own) ctx.toast.success(`Saved ${fileName} to ${parentPath(target) === "/" ? "Home" : parentPath(target)}`);
      // A download is a copy: the window's document stays what it was.
      if (shown && !save.download && (own || save.saveAs || !path)) {
        path = target;
        // (Saved under another name: that is the window's document from now on.)
        ownFiles.delete(id);
        aside = null;
        showNote();
        saveWindowState();
      }
    }
    showTitle();
  }

  /** Which file a download brings (its `modifiedAt`). */
  const versionOf = (response: Response): number | undefined => Number(response.headers.get("x-rast-modified") ?? "") || undefined;

  /** The app has the file at `file` as `response` brought it, as its document `id` (undefined: not known). */
  function readFrom(file: string, response: Response, id: unknown = undefined): void {
    const version = versionOf(response);
    if (version !== undefined) versions.set(file, version);
    else versions.delete(file);
    behind.delete(file);
    // Another document of the app's is this file now: it is the one that writes it.
    if (id === undefined) written.delete(file);
    else written.set(file, id);
  }

  /** The file at `file` is what was saved here just now. */
  function saved(file: string, entry: FileEntry | undefined): void {
    if (entry?.modifiedAt) versions.set(file, entry.modifiedAt);
    else versions.delete(file);
    behind.delete(file);
    failed = 0;
    saveAgainAt = 0;
  }

  /** A save did not reach the server. The app takes its document as saved: the window keeps it, and tries again. */
  function notSaved(entry: Kept, error: unknown): void {
    const name = cleanFileName(entry.save.name) || "Untitled";
    // Said once, not with every try.
    if (failed === 0 || (!entry.auto && !entry.again)) ctx.toast.error(`Could not save ${name}: ${errorMessage(error)}`);
    if (entry.save.download) return;
    waiting.set(entry.id ?? name, { ...entry, again: true });
    saveAgainAt = Date.now() + Math.min(SAVE_AGAIN_MS * 2 ** failed, SAVE_AGAIN_MAX_MS);
    failed += 1;
    showTitle();
  }

  /** Try the saves again that did not reach the server, when it is time. */
  function saveAgain(atOnce = false): void {
    if (storing > 0 || (!atOnce && Date.now() < saveAgainAt)) return;
    for (const entry of [...waiting.values()]) keep(entry);
  }

  /**
   * Somebody else saved `file` since this window read it: what was written
   * here goes into a new file beside it, and so do its next saves. The
   * window stays the one of `file` for the other screens.
   */
  async function keepBeside(file: string, { save, byAgent, id }: Kept, name: string): Promise<void> {
    const folder = parentPath(file);
    let kept: string | null = null;
    for (let n = 2; kept === null; n += 1) {
      const next = numberedName(baseName(file), n);
      try {
        const entry = await ctx.api.upload(folder, new File([save.bytes], next), { name: next });
        kept = joinPath(folder, next);
        saved(kept, entry);
      } catch (error) {
        if (!(error instanceof ApiError) || error.status !== 409 || n > 999) throw error;
      }
    }
    written.set(kept, id);
    if (id !== undefined) ownFiles.set(id, { file: kept, of: file });
    // (An app that does not say which document it is: the one of that name.)
    else picked.set(name, kept);
    if (byAgent) agentSaved.push(kept);
    unsavedCopy = false;
    if (save.id !== undefined) bridge.saved(save.id);
    if (file === path) goAside({ file: kept, of: file });
    // (RAST AI says itself where it saved.)
    if (byAgent) return;
    ctx.notify?.({
      title: `Your version is in ${baseName(kept)}`,
      body: `${baseName(file)} was saved on another screen while you wrote in it.`,
      kind: "info",
      actionApp: window.appId,
      actionParams: { path: kept },
    });
  }

  /** The window shows a document that has a file of its own (`file`) beside the window's (`of`). */
  function goAside({ file, of }: { file: string; of: string }): void {
    aside = { of };
    path = file;
    showTitle();
    showNote();
  }

  /** The line over the page while the document here has a file of its own. */
  function showNote(): void {
    if (!aside || !path) {
      note.remove();
      return;
    }
    const theirs = baseName(aside.of);
    note.replaceChildren(
      h("span", { class: "package-web-note-text" }, `${theirs} was saved on another screen while you wrote here. Your version is in ${baseName(path)}.`),
      h("button", { class: "btn btn-sm", type: "button", onClick: () => void showTheirs() }, `Show ${theirs}`),
    );
    if (frame.parentElement === ctx.root) frame.before(note);
  }

  /** Back to the document everybody has: what was written here stays in its own file. */
  async function showTheirs(): Promise<void> {
    if (!aside) return;
    const { of } = aside;
    if (!(await allSaved())) {
      ctx.toast.info(`${baseName(of)} opens here once your version is saved.`);
      return;
    }
    const mine = await frontDocument().catch(() => undefined);
    openDocument(of, "screen");
    await opening;
    if (path !== of || !mine || lifecycle.signal.aborted) return;
    await closeDocument(mine.id).catch(() => undefined);
    const own = ownFiles.get(mine.id);
    const left = await documents().catch(() => []);
    if (!own || !left.some((doc) => doc.id === mine.id && doc.dirty)) return;
    // They wrote on in their version just then.
    for (const doc of left) if (doc.id !== mine.id && doc.name === baseName(of)) await closeDocument(doc.id).catch(() => undefined);
    await stays(mine.id);
    goAside(own);
  }

  /** Save now what waits to be saved: whether all of it is. */
  async function allSaved(): Promise<boolean> {
    await saving;
    // (Newer words take the place of what waits.)
    if (dirty || unsavedCopy) await autosave(true);
    else saveAgain(true);
    await saving;
    return !unsaved();
  }

  /** The app's open documents. */
  async function documents(): Promise<AppDocument[]> {
    return saveWay ? readDocuments(await bridge.request(saveWay.list, {}, INSPECT_LIMIT_MS)) : [];
  }

  async function frontDocument(): Promise<AppDocument | undefined> {
    return (await documents()).find((doc) => doc.active);
  }

  /** Ask until it is so (false: it took too long). */
  async function until(so: () => Promise<boolean>): Promise<boolean> {
    for (const end = Date.now() + OPENED_MS; Date.now() < end && !lifecycle.signal.aborted; ) {
      if (await so().catch(() => false)) return true;
      await new Promise((resolve) => setTimeout(resolve, 80));
    }
    return false;
  }

  const command = (id: string): Promise<unknown> => bridge.request("ui.command", { id }, INSPECT_LIMIT_MS);

  /** The app's document of the file at `file` (undefined: none, or which one is not sure). */
  async function documentOf(file: string): Promise<AppDocument | undefined> {
    const name = baseName(file);
    const named = (await documents()).filter((doc) => doc.name === name && !ownFiles.has(doc.id));
    const id = written.get(file);
    if (id !== undefined) return named.find((doc) => doc.id === id);
    return named.length === 1 && picked.get(name) === file ? named[0] : undefined;
  }

  /**
   * Have the app open a document and show it; the id it got (undefined: it
   * has this very document open). WordCraft takes it by its own command: one
   * it is handed waits until something moves in its page, and it asks for
   * the fonts it lacks each time. `place` is said right behind it.
   */
  async function show(name: string, bytes: ArrayBuffer, place?: AppPlace | null): Promise<unknown> {
    if (saveWay === undefined) await offerAutosave();
    if (!saveWay) {
      bridge.open(name, bytes);
      return undefined;
    }
    const before = await documents().catch(() => []);
    const another = (id: unknown): boolean => id !== undefined && !before.some((doc) => doc.id === id);
    if (saveWay === ENGINE_SAVE && bytes.byteLength <= MAX_COMMAND_BYTES) {
      try {
        const params = { command: "file.open", params: { path: name, data: toBase64(bytes) } };
        const asked = bridge.request("engine.execute", params, REQUEST_LIMIT_MS);
        place?.near().catch(() => undefined);
        const answer = (await asked) as { id?: unknown } | null;
        return another(answer?.id) ? answer?.id : undefined;
      } catch {
        // One it has a question about (its password): it asks for one it is handed.
      }
    }
    bridge.open(name, bytes);
    let id: unknown = undefined;
    // (Being asked wakes the other apps.)
    await until(async () => {
      id = (await documents()).find((doc) => another(doc.id))?.id;
      return id !== undefined;
    });
    // PdfCraft opens it behind the one in front. (While its person's place is kept, that one closes first.)
    if (id !== undefined && !place) await bringForward(id);
    return id;
  }

  /** Bring one of the app's documents to the front. */
  async function bringForward(id: unknown): Promise<void> {
    if (saveWay === ENGINE_SAVE) {
      await bridge.request("engine.execute", { command: "view.switchWindows", params: { id } }, INSPECT_LIMIT_MS);
      return;
    }
    for (const _ of await documents()) {
      if ((await frontDocument())?.id === id) return;
      await command("view.next_tab");
    }
  }

  /** A document with unsaved changes stays in front, though another one was opened. */
  async function stays(id: unknown): Promise<void> {
    await bringForward(id);
    dirty = true;
    dirtySince = dirtySince || Date.now();
    showTitle();
  }

  /** Close one of the app's documents, unless it has unsaved changes. */
  async function closeDocument(id: unknown): Promise<void> {
    if (saveWay === ENGINE_SAVE) {
      await bridge.request("engine.execute", { command: "file.closeDocument", params: { id } }, INSPECT_LIMIT_MS);
      return;
    }
    const front = await frontDocument();
    await bringForward(id);
    const now = await frontDocument();
    if (now && now.id === id && !now.dirty) await command("file.close");
    if (front && front.id !== id) await bringForward(front.id);
  }

  /** The person here neither clicks nor types, and nothing of theirs waits to be saved or is on its way. */
  const resting = (): boolean => !unsaved() && storing === 0 && Date.now() - lastActivity >= REST_MS;

  /** Is the window's file still the one it read or saved last? */
  async function look(): Promise<void> {
    const file = path;
    if (!file || !versions.has(file)) return;
    await opening;
    await saving;
    const entry = await ctx.api.get<FileEntry>("/api/files/stat", { path: file }).catch(() => null);
    if (!entry || !versions.has(file) || entry.modifiedAt === versions.get(file)) {
      behind.delete(file);
      return;
    }
    behind.add(file);
    void catchUp();
  }

  /** Read the window's document again that somebody else saved, once the person here rests. */
  async function catchUp(): Promise<void> {
    const file = path;
    if (!file || !behind.has(file) || aside || !saveWay || autosaveBusy || autoSaving || working > 0 || copying) return;
    if (!resting() || document.visibilityState !== "visible" || ctx.window.isMinimized()) return;
    autosaveBusy = true;
    const reading = readAgain(file)
      .catch(() => undefined)
      .finally(() => {
        autosaveBusy = false;
      });
    opening = reading.then(() => undefined);
    await reading;
  }

  async function readAgain(file: string): Promise<void> {
    const name = baseName(file);
    const old = await documentOf(file);
    // (Another document may be the one looked at.)
    if (!old || !old.active || old.dirty) return;
    const ask: AskApp = (method, params) => bridge.request(method, params, INSPECT_LIMIT_MS);
    const place = await (saveWay === ENGINE_SAVE ? placeInWord(ask) : placeInPdf(ask)).catch(() => null);
    const response = await fetch(ctx.api.downloadUrl(file), { credentials: "same-origin", signal: lifecycle.signal });
    if (!response.ok) return;
    const bytes = await response.arrayBuffer();
    if (!resting() || path !== file || lifecycle.signal.aborted) return;
    const had = versions.get(file);
    const fresh = await show(name, bytes, place);
    // (Undefined: the app had this very document already.)
    readFrom(file, response, fresh ?? old.id);
    if (fresh === undefined) return;
    if ((await documents()).find((doc) => doc.id === old.id)?.dirty) {
      // The person began to write in it meanwhile: it stays, and is kept beside with its next save.
      if (had !== undefined) versions.set(file, had);
      written.set(file, old.id);
      await closeDocument(fresh);
      await stays(old.id);
      return;
    }
    await closeDocument(old.id);
    await bringForward(fresh);
    await place?.exact();
  }

  /** Tell the others on this desktop whether somebody writes in this page. */
  function tellWriting(): void {
    const writing = live && changedAt > 0 && Date.now() - Math.max(lastActivity, changedAt) < WRITING_MS;
    if (!writing) changedAt = 0;
    if (writing === toldWriting) return;
    toldWriting = writing;
    ctx.writing?.(writing);
  }

  const first = pathOf(ctx.params);
  if (first) openDocument(first);
  // Another screen opened a file in this window, or turned its AutoSave.
  ctx.onPlace((params) => {
    const on = autosaveOf(params) ?? true;
    if (on !== autosaveOn) {
      autosaveOn = on;
      autosaveSwitch.setChecked(on);
      if (saveWay) bridge.autosave(true, on);
    }
    const next = pathOf(params);
    if (!next || next === (aside ? aside.of : path)) return;
    // (Words that are not saved yet stay in front: they are only there.)
    openDocument(next, "screen");
  });
  const stopLive = ctx.onLive?.((on) => {
    live = on;
    tellWriting();
  });
  if (stopLive) lifecycle.add(stopLive);
  const realtime = getRealtime(ctx.events);
  lifecycle.listen(
    realtime.on<{ path?: string; paths?: string[] }>("file.changed", (event) => {
      const file = path;
      if (!file) return;
      const changed = [event?.path, ...(event?.paths ?? [])].filter((one): one is string => typeof one === "string" && one.startsWith("/"));
      if (changed.some((one) => one === file || one === parentPath(file) || file.startsWith(`${one}/`))) void look();
    }),
  );
  // The server is back in reach: what waits goes there now.
  lifecycle.listen(
    realtime.onResync(() => {
      saveAgain(true);
      void look();
    }),
  );
  ctx.onReopen((params) => {
    const next = pathOf(params);
    if (!next) return;
    // The same file again: it may have changed since (RAST AI saved it in
    // its window on the server), so the app reads it again, unless the
    // person has changes of their own here.
    if (next === path && !dirty && !aside && saveWay && versions.has(next)) void look();
    else if (next !== path || !dirty) openDocument(next);
    else ctx.toast.info(`${baseName(next)} keeps your unsaved changes here. Save them, then open it again for its saved copy.`);
  });

  ctx.onRequest(async (method, params) => {
    if (method.startsWith("rast.")) return windowMethod(method, (params ?? {}) as Record<string, unknown>);
    working += 1;
    try {
      await opening;
      if (!(await bridge.takesCommands(START_LIMIT_MS))) throw new Error(`${window.name} takes no commands`);
      if (ctx.window.isMinimized()) ctx.window.focus();
      const named = wantedFile(method, params);
      if (named) wanted = named;
      // Which of the app's documents the save is for: its file is its own.
      if (savesDocument(method, params) && bridge.takesDocumentsNow) savingDocument = await activeDocument();
      try {
        return await bridge.request(method, params, REQUEST_LIMIT_MS);
      } catch (error) {
        // A picture of a window behind others: bring it forward, once.
        if (method !== "ui.screenshot" || !/occluded/i.test(errorMessage(error))) throw error;
        ctx.window.focus();
        await new Promise((resolve) => setTimeout(resolve, SHOW_MS));
        return await bridge.request(method, params, REQUEST_LIMIT_MS);
      }
    } finally {
      working -= 1;
      workEnded = Date.now();
    }
  });

  /** How the app lists and saves its documents (undefined: ask again later). */
  async function findSaveWay(): Promise<SaveWay | null | undefined> {
    const unknown = (error: unknown) => /unknown (method|command)/i.test(errorMessage(error));
    try {
      await bridge.request("engine.commands", {}, INSPECT_LIMIT_MS);
      return ENGINE_SAVE;
    } catch (error) {
      if (!unknown(error)) return undefined;
    }
    try {
      const listed = (await bridge.request("ui.commands", {}, INSPECT_LIMIT_MS)) as { commands?: unknown } | unknown[] | null;
      const commands = Array.isArray(listed) ? listed : Array.isArray(listed?.commands) ? listed.commands : [];
      return commands.some((command) => (command as { id?: unknown } | null)?.id === "file.save") ? COMMAND_SAVE : null;
    } catch (error) {
      return unknown(error) ? null : undefined;
    }
  }

  /**
   * Autosave: the app's document in front saves itself once its changes
   * (the person's or RAST AI's) rest a moment, or after a while of typing,
   * when it has a file (a new document's first Save says where it goes).
   * RAST AI's calls and copies go first.
   */
  async function autosave(atOnce = false): Promise<void> {
    if (!autosaveOn || autosaveBusy || lifecycle.signal.aborted || (!dirty && !unsavedCopy)) return;
    if (saveWay === undefined) await offerAutosave();
    if (!saveWay || autosaveBusy) return;
    // (One at a time: the last one may still be on its way.)
    if (working > 0 || copying || autoSaving || storing > 0 || !bridge.takesDocumentsNow) return;
    const now = Date.now();
    const idle = live ? BESIDE_IDLE_MS : AUTOSAVE_IDLE_MS;
    const most = live ? Math.min(AUTOSAVE_MAX_MS, Math.max(BESIDE_MAX_MS, saveTook * SAVING_PART)) : AUTOSAVE_MAX_MS;
    const rested = now - lastActivity >= idle && now - workEnded >= AUTOSAVE_IDLE_MS;
    const waited = dirtySince > 0 && now - dirtySince >= most;
    if (!atOnce && ((!rested && !waited) || now < saveAgainAt)) return;
    autosaveBusy = true;
    let asked: { id: unknown } | null = null;
    try {
      const front = readDocuments(await bridge.request(saveWay.list, {}, INSPECT_LIMIT_MS)).find((doc) => doc.active);
      if (!front || (!front.dirty && !unsavedCopy) || !front.name) return;
      const name = cleanFileName(front.name);
      if (!name || !fileOf(name, front.id)) return;
      // RAST AI began meanwhile: its turn.
      if (working > 0 || copying) return;
      asked = { id: front.id };
      autoSaving = asked;
      const began = Date.now();
      await bridge.request(saveWay.method, saveWay.params, REQUEST_LIMIT_MS);
      saveTook = Date.now() - began;
      dirtySince = dirty ? Date.now() : 0;
    } catch {
      // The next look tries again.
    } finally {
      autosaveBusy = false;
      // A save the app did not make goes with its request.
      if (asked) {
        const token = asked;
        lifecycle.setTimeout(() => {
          if (autoSaving === token) autoSaving = null;
        }, AUTOSAVE_IDLE_MS);
      }
    }
  }
  /** An app that saves through its page command API shows AutoSave in the title bar. */
  async function offerAutosave(): Promise<void> {
    if (saveWay !== undefined || autosaveBusy || !bridge.takesDocumentsNow) return;
    autosaveBusy = true;
    try {
      if (!(await bridge.takesCommands(AUTOSAVE_EVERY_MS))) return;
      saveWay = await findSaveWay();
    } finally {
      autosaveBusy = false;
    }
    if (!saveWay) return;
    // The app's own switch (the page says when it found it), else the window's.
    bridge.autosave(true, autosaveOn);
    if (autosaveInApp !== null || saveWay !== ENGINE_SAVE) showAutosaveSwitch();
    else lifecycle.setTimeout(showAutosaveSwitch, AUTOSAVE_PLACE_MS);
  }
  /**
   * RAST's fonts in the app (`app-fonts.ts`): WordCraft takes them with its
   * Load System Installed Fonts, which needs an open document, and takes
   * the ones RAST got since when asked again (RAST fetches its set in the
   * background).
   */
  let fontsTaken = -1;
  let fontsDone = false;
  let fontsBusy = false;
  let fontsNext = 0;
  async function giveFonts(): Promise<void> {
    if (fontsDone || fontsBusy || saveWay !== ENGINE_SAVE || working > 0 || lifecycle.signal.aborted) return;
    const now = Date.now();
    if (now < fontsNext) return;
    fontsBusy = true;
    fontsNext = now + FONTS_EVERY_MS;
    try {
      const { fonts, getting } = await appFonts(ctx.api, fontsTaken >= 0);
      if (fonts.length === 0 || fonts.length === fontsTaken) {
        if (getting) fontsNext = now + FONTS_AGAIN_MS;
        else fontsDone = true;
        return;
      }
      const ui = (await bridge.request("ui.inspect", {}, INSPECT_LIMIT_MS)) as { documents?: unknown } | null;
      if (!Array.isArray(ui?.documents) || ui.documents.length === 0) return;
      await bridge.request("engine.execute", { command: "font.loadSystem" }, INSPECT_LIMIT_MS);
      fontsTaken = fonts.length;
      lifecycle.setTimeout(() => void closeFontsAsked(), FONTS_SETTLE_MS);
      if (getting) fontsNext = Date.now() + FONTS_AGAIN_MS;
      else fontsDone = true;
    } catch (error) {
      // An app without the command takes no fonts this way; otherwise look again.
      if (/unknown (method|command)/i.test(errorMessage(error))) fontsDone = true;
    } finally {
      fontsBusy = false;
    }
  }
  /**
   * WordCraft asks for the fonts a document lacks as it opens it (Get the
   * Missing Fonts), before RAST's fonts arrive: once they are in, the
   * question goes when every font it names is there.
   */
  async function closeFontsAsked(): Promise<void> {
    if (lifecycle.signal.aborted || working > 0) return;
    try {
      const ui = (await bridge.request("ui.inspect", {}, INSPECT_LIMIT_MS)) as { dialog?: unknown } | null;
      const dialog = (ui?.dialog ?? null) as { dialog?: unknown; fonts?: unknown } | null;
      if (!dialog || dialog.dialog !== "fontDownload" || !Array.isArray(dialog.fonts)) return;
      const asked = dialog.fonts.map((item) => (item as { font?: unknown } | null)?.font).filter((name) => typeof name === "string");
      const answer = (await bridge.request("engine.execute", { command: "font.missing" }, INSPECT_LIMIT_MS)) as { missing?: unknown } | null;
      const lacking = new Set(
        (Array.isArray(answer?.missing) ? answer.missing : [])
          .map((item) => item as { font?: unknown; metricCompatible?: unknown } | null)
          .filter((item) => item && item.metricCompatible !== true)
          .map((item) => item?.font),
      );
      if (asked.length === 0 || asked.some((name) => lacking.has(name))) return;
      await bridge.request("ui.key", { key: "Escape" }, INSPECT_LIMIT_MS);
    } catch {
      // The app answers no more: its question stays for the person.
    }
  }
  lifecycle.setInterval(() => {
    if (saveWay === undefined) {
      void offerAutosave();
      return;
    }
    void autosave().then(() => {
      saveAgain();
      return catchUp();
    });
    void giveFonts();
  }, AUTOSAVE_EVERY_MS);
  lifecycle.setInterval(tellWriting, AUTOSAVE_EVERY_MS);
  lifecycle.add(() => ctx.window.setTitleTools?.(null));

  /** The id of the app's document in front (undefined: not known). */
  async function activeDocument(): Promise<unknown> {
    try {
      const ui = (await bridge.request("ui.inspect", {}, INSPECT_LIMIT_MS)) as { documents?: unknown } | null;
      const documents = Array.isArray(ui?.documents) ? (ui.documents as Record<string, unknown>[]) : [];
      return documents.find((doc) => doc && doc.active === true)?.id;
    } catch {
      return undefined;
    }
  }

  /** Where the window is, for RAST AI (the files saved for it since it last asked go with it). */
  async function windowState(): Promise<Record<string, unknown>> {
    await saving;
    const saved = agentSaved.splice(0);
    let active: Record<string, unknown> | null = null;
    if (bridge.takesDocumentsNow && (await bridge.takesCommands(1_000))) {
      try {
        const ui = (await bridge.request("ui.inspect", {}, INSPECT_LIMIT_MS)) as { documents?: unknown } | null;
        const documents = Array.isArray(ui?.documents) ? (ui.documents as Record<string, unknown>[]) : [];
        const front = documents.find((doc) => doc && doc.active === true);
        if (front) {
          active = {
            id: front.id ?? null,
            title: typeof front.title === "string" ? front.title : null,
            dirty: front.dirty === true,
          };
        }
      } catch {
        // An app that does not say which document is in front.
      }
    }
    return {
      path,
      name: path ? baseName(path) : null,
      dirty: unsaved(),
      holder,
      saved,
      active,
      documents: bridge.takesDocumentsNow,
    };
  }

  /** The window's own methods for RAST AI (`rast.*`). */
  async function windowMethod(method: string, params: Record<string, unknown>): Promise<unknown> {
    const holderOf = (): string | null => (typeof params.holder === "string" ? params.holder.slice(0, 64) : null);
    switch (method) {
      case "rast.state":
        await opening;
        return windowState();
      case "rast.pause": {
        // The person's own clicks and keys come first: wait until they paused.
        const until = Date.now() + PAUSE_LIMIT_MS;
        while (Date.now() - lastActivity < PAUSE_MS && Date.now() < until && !lifecycle.signal.aborted) {
          await new Promise((resolve) => setTimeout(resolve, 200));
        }
        const worked = activities;
        activities = 0;
        await opening;
        return { ...(await windowState()), worked };
      }
      case "rast.open": {
        // A document RAST AI worked on elsewhere (its window on the server), unsaved.
        if (!(await bridge.takesDocuments(START_LIMIT_MS, takesFiles))) {
          throw new Error(`${window.name} opens files from its own File menu`);
        }
        const name = cleanFileName(typeof params.name === "string" ? params.name : "") || "Untitled";
        const bytes = fromBase64(typeof params.bytes === "string" ? params.bytes : "");
        if (bytes.byteLength === 0) throw new Error("the document came without its contents");
        if (bytes.byteLength > MAX_OPEN_BYTES) throw new Error("the document is larger than 512 MB");
        const target = typeof params.path === "string" && params.path.startsWith("/") ? params.path : null;
        // A document still on its way gives way.
        opened += 1;
        await opening;
        await show(name, bytes);
        path = target;
        aside = null;
        showNote();
        dirty = false;
        unsavedCopy = params.unsaved === true;
        holder = holderOf();
        if (target) picked.set(name, target);
        // (Which version of the file RAST AI had, it does not say.)
        if (target) versions.delete(target);
        saveWindowState(target);
        showTitle();
        // The app reads it in its next frames.
        await new Promise((resolve) => setTimeout(resolve, 400));
        return windowState();
      }
      case "rast.openFile": {
        const next = typeof params.path === "string" ? params.path : "";
        if (!next.startsWith("/")) throw new Error("give the file's path, like /Docs/Report.docx");
        if (!(await bridge.takesDocuments(START_LIMIT_MS, takesFiles))) {
          throw new Error(`${window.name} opens files from its own File menu`);
        }
        openDocument(next, "agent");
        await opening;
        if (path !== next) throw new Error(`${baseName(next)} did not open`);
        holder = holderOf();
        return windowState();
      }
      case "rast.copy": {
        // A copy for RAST AI, made by one of the app's methods (WordCraft's
        // own Save), kept off the person's files. The app may take its
        // document as saved then: the window keeps it unsaved.
        const copyMethod = typeof params.method === "string" ? params.method : "";
        if (!/^[A-Za-z0-9_-]+\.[A-Za-z0-9._-]+$/.test(copyMethod) || copyMethod.startsWith("rast.")) {
          throw new Error("give the app's method that makes the copy");
        }
        if (copying) throw new Error("a copy is on its way");
        await opening;
        if (!(await bridge.takesCommands(START_LIMIT_MS))) throw new Error(`${window.name} takes no commands`);
        let take: (save: WebSave) => void = () => undefined;
        const taken = new Promise<WebSave>((resolve) => {
          take = resolve;
        });
        // An autosave on its way first: the app's next save is then the copy.
        for (let waited = 0; (autosaveBusy || autoSaving) && waited < REQUEST_LIMIT_MS; waited += 50) {
          await new Promise((resolve) => setTimeout(resolve, 50));
        }
        copying = take;
        const waits = unsaved();
        try {
          await bridge.request(copyMethod, params.params ?? {}, REQUEST_LIMIT_MS);
          const save = await Promise.race([taken, new Promise<null>((resolve) => setTimeout(() => resolve(null), COPY_LIMIT_MS))]);
          if (waits && !unsavedCopy) {
            unsavedCopy = true;
            showTitle();
          }
          if (!save) throw new Error(`${window.name} made no copy`);
          if (save.bytes.byteLength > MAX_COPY_BYTES) throw new Error("the copy is larger than 16 MB");
          return { name: cleanFileName(save.name) || "Untitled", bytes: toBase64(save.bytes) };
        } finally {
          if (copying === take) copying = null;
        }
      }
      default:
        throw new Error(`${window.name}'s window has no method ${method}`);
    }
  }

  // A click inside the frame brings the window forward: the window manager
  // follows which frame has the focus (see frame-focus.ts).
  return {
    destroy() {
      globalThis.removeEventListener("pagehide", leaving);
      void storage.flush(true);
      lifecycle.dispose();
      // The page runs on until its window has faded out: a save it began
      // just before still arrives, and is still stored.
      globalThis.setTimeout(() => {
        globalThis.removeEventListener("message", onMessage);
        void storage.flush(true);
        bridge.dispose();
        frame.remove();
        // What did not reach the server is tried again for a while.
        const until = Date.now() + SAVE_LATE_MS;
        const late = globalThis.setInterval(() => {
          if (waiting.size > 0 && Date.now() < until) saveAgain();
          else if (storing === 0 || Date.now() >= until) globalThis.clearInterval(late);
        }, AUTOSAVE_EVERY_MS);
      }, LAST_WORDS_MS);
    },
  };
}

/**
 * The file a method names for the app to save (`engine.execute` of
 * `file.saveAs {path: "/Docs/Report.docx"}` and the like): its name and
 * path in the person's files.
 */
export function wantedFile(method: string, params: unknown): { name: string; path: string } | null {
  if (method !== "engine.execute" || !params || typeof params !== "object") return null;
  const inner = (params as { params?: unknown }).params;
  if (!inner || typeof inner !== "object") return null;
  const raw = (inner as { path?: unknown }).path;
  if (typeof raw !== "string") return null;
  const path = raw.trim();
  if (!path.startsWith("/") || path.split("/").includes("..")) return null;
  const name = cleanFileName(path);
  return name ? { name, path } : null;
}

/**
 * The app's open documents from its list (WordCraft's `ui.inspect`,
 * PdfCraft's `ui.state`): their ids, file names, and which waits to be
 * saved and is in front.
 */
export function readDocuments(listed: unknown): AppDocument[] {
  const documents = (listed as { documents?: unknown } | null)?.documents;
  if (!Array.isArray(documents)) return [];
  return documents
    .filter((doc): doc is Record<string, unknown> => !!doc && typeof doc === "object")
    .map((doc) => {
      const name = typeof doc.path === "string" && doc.path ? doc.path : typeof doc.name === "string" && doc.name ? doc.name : null;
      return { id: doc.id ?? doc.doc, name, dirty: doc.dirty === true, active: doc.active === true };
    });
}

/** Whether a method saves the app's document (`file.save`, `file.saveAs`, …). */
export function savesDocument(method: string, params: unknown): boolean {
  if (method !== "engine.execute" || !params || typeof params !== "object") return false;
  const command = (params as { command?: unknown }).command;
  return typeof command === "string" && /^file\.save/.test(command);
}

/** `name (n).ext`, the n-th name of its own. */
export function numberedName(name: string, n: number): string {
  const dot = name.lastIndexOf(".");
  return dot > 0 ? `${name.slice(0, dot)} (${n})${name.slice(dot)}` : `${name} (${n})`;
}

/** Base64 of bytes. */
export function toBase64(data: ArrayBuffer): string {
  const bytes = new Uint8Array(data);
  let text = "";
  for (let at = 0; at < bytes.length; at += 0x8000) {
    text += String.fromCharCode(...bytes.subarray(at, at + 0x8000));
  }
  return btoa(text);
}

/** Bytes from base64 (empty for anything else). */
export function fromBase64(data: string): ArrayBuffer {
  try {
    const text = atob(data);
    const bytes = new Uint8Array(text.length);
    for (let index = 0; index < text.length; index += 1) bytes[index] = text.charCodeAt(index);
    return bytes.buffer;
  } catch {
    return new ArrayBuffer(0);
  }
}
