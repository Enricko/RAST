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
import { numberedName, sumOf, WebDocuments, type AppDocument, type Doc, type Saved } from "./web-documents";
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
/** A document left behind with changes comes forward for its save once the person, whose keyboard is in the page, has rested this long. */
const BEHIND_REST_MS = 5_000;
/** A save that failed is tried again after this, then after twice that and so on, at most… */
const SAVE_AGAIN_MS = 10_000;
const SAVE_AGAIN_MAX_MS = 60_000;
/** A save on a line where nothing moves for so long is given up, and tried again. */
const STUCK_MS = 60_000;
/** A failed one is tried again for so long after its window was closed. */
const SAVE_LATE_MS = 10 * 60_000;
/** A document somebody else saved is read again once the person here has rested this long. */
const REST_MS = 800;
/** How long the app may take to show a document it was handed, a large one longer (this many bytes in a ms). */
const OPENED_MS = 5_000;
const OPENED_BYTES = 2_000;
/** What it got for its file dialog it opens at once, or puts into its document: known after this (and the time a large one takes). */
const GIVEN_MS = 3_000;
/** One that took longer is still shown when it comes within this time. */
const LATE_MS = 60_000;
/** After a file could not be read again, the next try. */
const READ_AGAIN_MS = 5_000;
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
  /** The app's name for the document. */
  name: string;
  /** RAST AI's, or an autosave. */
  byAgent: boolean;
  auto: boolean;
  /** Which of the app's documents it is. */
  whose: Promise<Saved>;
  /** What the window knows of that one, once it has a file. */
  doc?: Doc;
  /** Its document came forward for this save only. */
  behind?: boolean;
  /** It did not reach the server, and is tried again. */
  again?: boolean;
}

/** An autosave: the app's document it is for, and whether that came forward for it only. */
interface AutoSave {
  id: unknown;
  behind: boolean;
}

/** One of the app's open documents that the window knows the file of. */
type OpenDocument = AppDocument & { doc: Doc };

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

  /** What the window knows of the app's documents: which files they are. */
  const docs = new WebDocuments();
  /** The one the window's title and place are about, and its file. */
  let shown: Doc | null = null;
  const openFile = (): string | null => shown?.file ?? null;
  let dirty = false;
  let opened = 0;
  /** The document being opened: requests wait for it. */
  let opening: Promise<void> = Promise.resolve();
  let onItsWay = 0;
  /**
   * What opens, closes or brings forward the app's documents, one after the
   * other: some of its commands act on the one in front.
   */
  let moving: Promise<unknown> = Promise.resolve();
  function alone<T>(run: () => Promise<T>): Promise<T> {
    const turn = moving.then(run);
    moving = turn.catch(() => undefined);
    return turn;
  }
  let saving: Promise<void> = Promise.resolve();
  /** Saves on their way to the server. */
  let storing = 0;
  let storageWarned = false;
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
  /** The app reads a file again now that somebody else saved; when that may be tried next. */
  let reading: Promise<void> = Promise.resolve();
  let readAgainAt = 0;
  /** It is one behind the one in front: looked at again once the person did something after this. */
  let behindAt = -1;
  /** The file the others are in, while the person here has words or a dialog in the way of it. */
  let elsewhere: string | null = null;
  /** One the app takes long to open, and when the person last touched the page before; until when it may come. */
  let late: { doc: Doc; touched: number } | null = null;
  let lateUntil = 0;
  const note = h("div", { class: "package-web-note", role: "status" });
  /** Others are on this desktop now. */
  let live = false;
  /** How long the app's last save took. */
  let saveTook = 0;
  /** Saves that did not reach the server: tried again, whatever the window shows by then. */
  const waiting = new Map<Doc, Kept>();
  /** How often saving failed in a row, and when to try again. */
  let failed = 0;
  let saveAgainAt = 0;
  /** The person changes the document now, as the others were told. */
  let changedAt = 0;
  let toldWriting = false;
  /** Files this window wrote, each with the app's document that wrote it (its id): RAST AI's saves write no other's. */
  const written = new Map<string, unknown>();
  /** The app's document RAST AI's last save command was for (its id, `ui.inspect`'s). */
  let savingDocument: unknown = undefined;
  /** How the app saves (asked once; null: it has no save command to give). */
  let saveWay: SaveWay | null | undefined = undefined;
  /** The document an autosave is for (its id): the app's next save writes that document's file. */
  let autoSaving: AutoSave | null = null;
  /** An autosave looks or saves now. */
  let autosaveBusy = false;
  /** Saves the app is asked about now: which documents they were. */
  let savesAsked = 0;
  /** When the app last said which documents it has. */
  let listedAt = 0;
  /** A document behind the one in front may have changes of its own. */
  let othersWait = false;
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
  const saveWindowState = () => {
    const file = shown?.of ?? openFile();
    ctx.saveState({ ...(file ? { path: file } : {}), ...(autosaveOn ? {} : { autosave: false }) });
  };
  /** The chat whose work this window has open (`rast.open`, `rast.openFile`). */
  let holder: string | null = null;
  /** RAST AI's copy on its way (`rast.copy`): the app's next save is it, not a file. */
  let copying: ((save: WebSave) => void) | null = null;
  /** The file RAST AI's last method named (`file.saveAs {path}`): its next save of that name goes there. */
  let wanted: { name: string; path: string } | null = null;
  const storage = new WebAppStorage(ctx.api, window.appId, (error) => {
    if (storageWarned || lifecycle.signal.aborted) return;
    storageWarned = true;
    ctx.toast.warning(`${window.name} could not keep its settings: ${errorMessage(error)}`);
  });

  /** The app takes a document as saved, and it is in no file as it is. */
  const takenAsSaved = (): boolean => docs.all().some((doc) => doc.unsaved);
  /** Words of this window are not in a file yet. */
  const unsaved = (): boolean => dirty || waiting.size > 0 || takenAsSaved();
  const showTitle = () => {
    const mark = unsaved() ? "• " : "";
    const file = openFile();
    const next = file ? `${mark}${baseName(file)} — ${window.name}` : `${mark}${window.name}`;
    if (next === titled) return;
    titled = next;
    ctx.setTitle(next);
  };
  let titled: string | null = null;
  /** Whether the document in front has changes, by the app's list (undefined: a new one there, or it has none). */
  function changedBy(front: AppDocument | undefined): void {
    dirty = front?.dirty === true;
    dirtySince = dirty ? dirtySince || Date.now() : 0;
  }
  /** The window is about `doc` now. */
  function showing(doc: Doc): void {
    behindAt = -1;
    shown = doc;
    showNote();
    saveWindowState();
    showTitle();
  }

  /** Whose window this is: after a sign-out somebody else may be here, and their files are others. */
  const owner = ctx.store.get().user?.id;
  const signedIn = (): boolean => ctx.store.get().user?.id === owner;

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
        const auto = save.saveAs || save.download ? null : autoSaving;
        autoSaving = null;
        const byAgent = !auto && (working > 0 || Date.now() - workEnded < AGENT_SAVE_GRACE_MS);
        const name = cleanFileName(save.name) || "Untitled";
        const whose = savedNow(name, auto ? auto.id : byAgent ? savingDocument : undefined);
        // (That was its save.)
        if (!auto) savingDocument = undefined;
        keep({ save, name, byAgent, auto: auto !== null, whose, behind: auto?.behind === true });
      },
      dirty: (next) => {
        if (next && !dirty) dirtySince = Date.now();
        if (!next) dirtySince = 0;
        // Saved, or the person went to another document and left this one so.
        if (dirty && !next) othersWait = true;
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
   * screen's document does not take its place. `called`: the app's name for
   * it.
   */
  function openDocument(next: string, by: "person" | "agent" | "screen" = "person", called?: string): void {
    const ticket = ++opened;
    const left = (): boolean => ticket !== opened || lifecycle.signal.aborted;
    const name = baseName(next);
    late = null;
    elsewhere = null;
    onItsWay += 1;
    opening = (async () => {
      if (!(await bridge.takesDocuments(START_LIMIT_MS, takesFiles))) {
        if (ticket === opened) ctx.toast.info(`${window.name} opens files from its own File menu.`);
        return;
      }
      await reading;
      const response = await fetch(ctx.api.downloadUrl(next), { credentials: "same-origin", signal: lifecycle.signal });
      if (!response.ok) throw new Error(response.status === 404 ? "it is no longer there" : `the server answered ${response.status}`);
      const size = Number(response.headers.get("content-length") ?? "0");
      if (size > MAX_OPEN_BYTES) throw new Error("it is larger than 512 MB");
      const bytes = await response.arrayBuffer();
      if (left()) return;
      const all = await allSaved();
      if (left()) return;
      if (by === "screen" && (!all || (await inDialog()))) {
        elsewhere = next;
        return;
      }
      await alone(() => bring(next, bytes, versionOf(response), by, left, called));
      if (left()) return;
      // The app reads it in its next frames.
      await new Promise((resolve) => setTimeout(resolve, 400));
    })()
      .catch((error) => {
        if (lifecycle.signal.aborted) return;
        ctx.toast.error(`Could not open ${name}: ${errorMessage(error)}`);
      })
      .finally(() => {
        onItsWay -= 1;
      });
    // Somebody may have saved it while it was on its way.
    void opening.then(() => look());
  }

  /** Have the app show the file at `next`: these bytes, the version `was`. */
  async function bring(next: string, bytes: ArrayBuffer, was: number | undefined, by: "person" | "agent" | "screen", left: () => boolean, called?: string): Promise<void> {
    if (left()) return;
    // The app may have it open already, behind another one or as it was before.
    const there = await openAs(next).catch(() => undefined);
    if (left()) return;
    const doc: Doc = { name: called ?? there?.doc.name ?? docs.nameFor(cleanFileName(baseName(next)), next), file: next, was };
    let front = doc;
    if (there && (keepsWords(there) || (doc.was !== undefined && there.doc.was === doc.was))) {
      await bringForward(there.id);
      front = there.doc;
    } else if (there) {
      front = await exchange(there, doc, bytes, true);
      if (front === there.doc) {
        // The app takes its time: until it is there they see what the app has of it (see `readAgain`).
        await bringForward(there.id);
        if (doc.was) there.doc.newer = there.doc.tried = doc.was;
        lateUntil = Date.now() + LATE_MS;
      }
    } else if (saveWay === undefined && by === "person" && docs.all().length === 0) {
      // (An app that is starting takes it as soon as it can. Of a second one with the same contents WordCraft would show the first.)
      docs.hand(doc);
      bridge.open(doc.name, bytes);
    } else {
      const touched = lastActivity;
      const now = await show(doc, bytes);
      if (!now) {
        late = { doc, touched };
        lateUntil = Date.now() + LATE_MS;
        return;
      }
      front = now;
    }
    // (They may have written in it already.)
    changedBy((await documents().catch(() => [])).find((one) => docs.of(one.id) === front));
    holder = null;
    showing(front);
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
      startPath: pickFolder ?? parentPath(openFile() ?? "/"),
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
    const chosen: Doc[] = [];
    try {
      for (const entry of entries) {
        const response = await fetch(ctx.api.downloadUrl(entry.path), { credentials: "same-origin", signal: lifecycle.signal });
        if (!response.ok) throw new Error(response.status === 404 ? `${entry.name} is no longer there` : `the server answered ${response.status} for ${entry.name}`);
        const bytes = await response.arrayBuffer();
        chosen.push({ name: cleanFileName(entry.name), file: entry.path, was: versionOf(response) });
        files.push({ name: entry.name, type: entry.mime || "", lastModified: entry.modifiedAt || Date.now(), bytes });
      }
    } catch (error) {
      if (!lifecycle.signal.aborted) ctx.toast.error(`Could not open the file: ${errorMessage(error)}`);
      return [];
    }
    const before = await documents().catch(() => []);
    chosen.forEach((doc, index) => {
      doc.name = docs.nameFor(doc.name, doc.file);
      docs.hand(doc, before);
      Object.assign(files[index] ?? {}, { name: doc.name });
    });
    const first = chosen[0];
    if (first?.file) pickFolder = parentPath(first.file);
    if (saveWay) void given(chosen, GIVEN_MS + total / OPENED_BYTES);
    // An app that takes documents gets it back after a reload of the desktop.
    else if (chosen.length === 1 && first && bridge.takesDocumentsNow) {
      holder = null;
      showing(first);
    }
    return files;
  }

  /**
   * The app got `chosen` for its file dialog: to open them, or to put them
   * into its document (a picture, some pages). Its list tells. One whose
   * file was open already takes the place of that one, unless words in it
   * are in no file yet. What its list has not after `ms` is no document,
   * unless the app asks something about it (its password); while it is busy
   * with one it does not answer.
   */
  async function given(chosen: Doc[], ms: number): Promise<void> {
    const ticket = opened;
    const waits = new Set(chosen);
    const [soon, end] = [Date.now() + ms, Date.now() + LATE_MS];
    while (waits.size > 0 && !lifecycle.signal.aborted) {
      const asked = Date.now();
      const list = await listed(LATE_MS).catch(() => null);
      if (list) docs.seen(list);
      for (const one of list ?? []) {
        const doc = docs.of(one.id);
        if (!doc?.file || !waits.delete(doc)) continue;
        // (Somebody may have saved it while it was on its way.)
        void look((file) => file === doc.file);
        const { file } = doc;
        await alone(async () => {
          const old = (await allOpenAs(file)).find((other) => other.doc !== doc);
          const now = old ? await takeTurns(old, doc) : doc;
          const front = await frontDocument();
          if (ticket !== opened || !front || docs.of(front.id) !== now) return;
          changedBy(front);
          holder = null;
          elsewhere = null;
          showing(now);
        }).catch(() => undefined);
      }
      if (Date.now() >= end || (list && asked >= soon && !(await inDialog(false)))) break;
      await new Promise((resolve) => setTimeout(resolve, Date.now() < soon ? 80 : 1_000));
    }
    for (const doc of waits) docs.forget(doc);
  }

  /** Where a Save As or an export goes: the folder and name the person picks. */
  async function chooseTarget(name: string): Promise<string | null> {
    const target = await pickSaveTarget(ctx, lifecycle, {
      title: `Save “${name}” as`,
      name,
      startPath: pickFolder ?? parentPath(openFile() ?? "/"),
    });
    if (target !== null) pickFolder = parentPath(target);
    return target;
  }

  /**
   * Where RAST AI's Save As or export goes: the folder its method named
   * (`file.saveAs {path: "/Docs/Report.docx"}`), else beside the open file
   * (Home for a new one), under a name of its own (`name (2).ext`) beside a
   * file there that this window did not write (`fresh`: beside any).
   */
  async function placeFor(name: string, id: unknown, fresh: boolean): Promise<string> {
    let folder = parentPath(openFile() ?? "/");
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
      const writer = written.get(candidate);
      const theirs = writer !== undefined && id !== undefined && writer !== id;
      if (!fresh && (candidate === openFile() || written.has(candidate)) && !theirs) return candidate;
      const exists = await ctx.api
        .get("/api/files/stat", { path: candidate })
        .then(() => true)
        .catch(() => false);
      if (!exists) return candidate;
    }
    return joinPath(folder, name);
  }

  /** Store what the app saved, one after the other. */
  function keep(entry: Kept): void {
    storing += 1;
    globalThis.addEventListener("beforeunload", onlyHere);
    saving = saving
      .then(() => store(entry))
      .catch((error) => notSaved(entry, error))
      .finally(() => {
        storing -= 1;
        if (storing === 0 && waiting.size === 0) globalThis.removeEventListener("beforeunload", onlyHere);
      });
  }

  /**
   * Save writes the document's own file; a new one, a Save As and an export
   * go where the person says (or, saved for RAST AI, beside the open file).
   * RAST AI's may take a numbered name (`Report (2).docx`): the document's
   * next Save writes it again. An autosave writes the document's file only.
   */
  async function store(entry: Kept): Promise<void> {
    const { save, name, byAgent, auto } = entry;
    const { id, doc: known, among } = await entry.whose;
    // A later save of the same document took the place of this one.
    if (entry.again && entry.doc && waiting.get(entry.doc) !== entry) return;
    const isKnown = !save.download && !save.saveAs && known?.file && known.name === name;
    const own = entry.doc ?? (isKnown ? known : undefined);
    const before = docs.of(id);
    let doc = own;
    const maybe = save.download || save.saveAs ? [] : (among ?? []).flatMap(({ doc }) => (doc?.file ? [doc] : []));
    // Its window is closed: nobody can say which one of that name it is. It goes beside the file, as a new one.
    if (!doc && maybe[0] && lifecycle.signal.aborted) doc = { ...maybe[0], was: null };
    if (!doc) {
      const target = auto ? null : byAgent ? await placeFor(name, id, among !== undefined) : await chooseTarget(name);
      if (!target) {
        if (!save.download) inNoFile(await entry.whose, name, auto);
        return;
      }
      if (save.download) {
        // A copy: the document stays what it was.
        const fileName = baseName(target);
        await ctx.api.upload(parentPath(target), new File([save.bytes], fileName), { name: fileName, overwrite: true });
        finished(target, id, entry);
        saidWhere(target);
        return;
      }
      // The place says which one of that name it is.
      doc = maybe.find((one) => one.file === target);
      if (!doc) {
        const same = byAgent ? docs.all().find((other) => other.file === target)?.was : undefined;
        doc = { name, file: target, was: same ?? (await versionNow(target).catch(() => null)) };
        // (One that nobody can tell from others has its words in that file, and stays unknown.)
        if (!among) docs.is(id, doc);
      }
    }
    entry.doc = doc;
    await put(doc, entry);
    // (What waited is older than this.)
    waiting.delete(doc);
    doc.unsaved = doc.asks = false;
    if (doc.file) finished(doc.file, id, entry);
    if (doc === shown) {
      showNote();
    } else {
      if (!own && doc.file) saidWhere(doc.file);
      // (It may be behind another one by now.)
      const front = !entry.behind && (await frontDocument().catch(() => undefined))?.id === id;
      if (front && (own || save.saveAs || !openFile() || before === shown)) showing(doc);
    }
    showTitle();
    if (entry.again && lifecycle.signal.aborted && doc.file && signedIn()) ctx.toast.success(`Saved ${baseName(doc.file)}`);
  }

  /** The app's save is in `file`. */
  function finished(file: string, id: unknown, { save, byAgent }: Kept): void {
    written.set(file, id);
    if (byAgent) agentSaved.push(file);
    if (save.id !== undefined) bridge.saved(save.id);
  }

  function saidWhere(file: string): void {
    const folder = parentPath(file);
    ctx.toast.success(`Saved ${baseName(file)} to ${folder === "/" ? "Home" : folder}`);
  }

  /** What was saved just now is in no file: its document waits for another save, or each one it may have been. */
  function inNoFile({ id, among }: Saved, name: string, asks = false): void {
    if (!among?.length) return leftUnsaved(id, name, asks);
    for (const one of among) leftUnsaved(one.id, name);
  }

  /** The app takes its document as saved, and it is in no file: its person closed the dialog, or it `asks` for one. */
  function leftUnsaved(id: unknown, name: string, asks = false): void {
    let doc = docs.of(id, name);
    if (!doc) {
      doc = { name, file: null, was: undefined };
      docs.is(id, doc);
    }
    doc.unsaved = true;
    doc.asks = asks;
    showTitle();
  }

  /** Which file a download brings (its `modifiedAt`). */
  const versionOf = (response: Response): number | undefined => Number(response.headers.get("x-rast-modified") ?? "") || undefined;

  /** Which file is there now (null: none). */
  async function versionNow(file: string): Promise<number | null> {
    try {
      return (await ctx.api.get<FileEntry>("/api/files/stat", { path: file })).modifiedAt;
    } catch (error) {
      if (error instanceof ApiError && error.status === 404) return null;
      throw error;
    }
  }

  /** The document's file is what it was saved as just now. */
  function stands(doc: Doc, version: number | undefined): void {
    doc.was = version || undefined;
    delete doc.sent;
    delete doc.newer;
    failed = 0;
    saveAgainAt = 0;
  }

  /**
   * Put a document's bytes in the place of its file, as long as that is the
   * one it came from. When somebody else was there first they go into a
   * file of their own.
   */
  async function put(doc: Doc, entry: Kept): Promise<void> {
    const { bytes } = entry.save;
    for (let round = 0; round < 3 && doc.file; round += 1) {
      const { file, was } = doc;
      const name = baseName(file);
      const place = was === null ? {} : was === undefined ? { overwrite: true } : { overwrite: true, was };
      try {
        const stored = await sent(doc, bytes, (moves) => ctx.api.upload(parentPath(file), new File([bytes], name), { name, ...place, ...moves }));
        return stands(doc, stored?.modifiedAt);
      } catch (error) {
        if (was === undefined || !(error instanceof ApiError) || error.status !== 409) throw error;
      }
      // It may be this window's own save, whose answer did not come.
      const there = await sumThere(file);
      if (there?.sum === sumOf(bytes)) return stands(doc, there.version);
      if (there && !doc.sent?.includes(there.sum)) break;
      doc.was = there ? there.version : null;
    }
    await keepBeside(doc, entry);
  }

  /**
   * Send bytes as `doc`'s, and remember them when the answer does not come:
   * they may have arrived. A line on which nothing `moves` is given up.
   */
  async function sent<T>(doc: Doc, bytes: ArrayBuffer, send: (moves: { signal: AbortSignal; onProgress: () => void }) => Promise<T>): Promise<T> {
    // (Somebody else may be signed in by now, with files of their own.)
    if (!signedIn()) throw new ApiError(0, "signed_out", "you signed out");
    const stuck = new AbortController();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const onProgress = (): void => {
      clearTimeout(timer);
      timer = setTimeout(() => stuck.abort(), STUCK_MS);
    };
    onProgress();
    try {
      return await send({ signal: stuck.signal, onProgress });
    } catch (error) {
      const answered = error instanceof ApiError && error.status > 0 && error.status < 500;
      if (!answered) doc.sent = [...new Set([...(doc.sent ?? []), sumOf(bytes)])];
      throw stuck.signal.aborted ? new Error("the server does not answer") : error;
    } finally {
      clearTimeout(timer);
    }
  }

  /** The file at `file` as it is now, by its sum (undefined: there is none). */
  async function sumThere(file: string): Promise<{ version: number | undefined; sum: string } | undefined> {
    const response = await fetch(ctx.api.downloadUrl(file), { credentials: "same-origin" });
    if (response.status === 404) return undefined;
    if (!response.ok) throw new Error(`the server answered ${response.status}`);
    return { version: versionOf(response), sum: sumOf(await response.arrayBuffer()) };
  }

  /** A save did not reach the server. The app takes its document as saved: the window keeps it, and tries again. */
  function notSaved(entry: Kept, error: unknown): void {
    const { save, name, auto, again, doc } = entry;
    // Said once, not with every try.
    if (signedIn() && (failed === 0 || (!auto && !again))) ctx.toast.error(`Could not save ${name}: ${errorMessage(error)}`);
    if (save.download) return;
    if (!doc) return void entry.whose.then((saved) => inNoFile(saved, name));
    entry.again = true;
    waiting.set(doc, entry);
    // (One that was tried before its time does not put the next one off.)
    if (Date.now() >= saveAgainAt) saveAgainAt = Date.now() + Math.min(SAVE_AGAIN_MS * 2 ** failed, SAVE_AGAIN_MAX_MS);
    failed += 1;
    showTitle();
  }

  /** Words are only in this page: the browser asks before it leaves it. */
  function onlyHere(event: BeforeUnloadEvent): void {
    if (signedIn()) event.preventDefault();
  }

  /** Try the saves again that did not reach the server, when it is time. */
  function saveAgain(atOnce = false): void {
    if (waiting.size === 0 || storing > 0 || !signedIn() || (!atOnce && Date.now() < saveAgainAt)) return;
    for (const entry of [...waiting.values()]) keep(entry);
  }

  /**
   * Somebody else saved the document's file since it was read here: what was
   * written here goes into a new file beside it, and so do its next saves.
   * The window stays the one of the first file for the other screens.
   */
  async function keepBeside(doc: Doc, entry: Kept): Promise<void> {
    const { bytes } = entry.save;
    const of = doc.of ?? doc.file;
    if (!of) return;
    const folder = parentPath(of);
    for (let n = 2; ; n += 1) {
      const name = numberedName(baseName(of), n);
      const file = joinPath(folder, name);
      // (Asked first: when a server refuses a large file before all of it
      // was sent, the browser may see a broken connection only.)
      if ((await versionNow(file)) !== null) {
        const there = doc.sent && (await sumThere(file));
        if (!there || !doc.sent?.includes(there.sum)) continue;
        // This window's own, whose answer did not come.
        Object.assign(doc, { of, file, was: there.version });
        await put(doc, entry);
        break;
      }
      try {
        const stored = await sent(doc, bytes, (moves) => ctx.api.upload(folder, new File([bytes], name), { name, ...moves }));
        Object.assign(doc, { of, file });
        stands(doc, stored?.modifiedAt);
        break;
      } catch (error) {
        if (!(error instanceof ApiError) || error.status !== 409 || n > 999) throw error;
      }
    }
    // (RAST AI says itself where it saved.)
    if (entry.byAgent || !doc.file) return;
    ctx.notify?.({
      title: `Your version is in ${baseName(doc.file)}`,
      body: `${baseName(of)} was saved on another screen while you wrote in it.`,
      kind: "info",
      actionApp: window.appId,
      actionParams: { path: doc.file },
    });
  }

  /** The line over the page while the document here has a file of its own. */
  function showNote(): void {
    const [of, file] = [shown?.of, openFile()];
    if (!of || !file) {
      note.remove();
      return;
    }
    const theirs = baseName(of);
    note.replaceChildren(
      h("span", { class: "package-web-note-text" }, `${theirs} was saved on another screen while you wrote here. Your version is in ${baseName(file)}.`),
      h("button", { class: "btn btn-sm", type: "button", onClick: () => void showTheirs() }, `Show ${theirs}`),
    );
    if (frame.parentElement === ctx.root) frame.before(note);
  }

  /** Back to the document everybody has: what was written here stays in its own file. */
  async function showTheirs(): Promise<void> {
    const mine = shown;
    if (!mine?.of) return;
    if (!(await allSaved())) {
      ctx.toast.info(`${baseName(mine.of)} opens here once your version is saved.`);
      return;
    }
    // (By the name the app has for it now: this one closes.)
    openDocument(mine.of, "person", mine.name);
    await opening;
    if (shown === mine || lifecycle.signal.aborted) return;
    await alone(async () => {
      const list = await documents().catch(() => []);
      const left = list.find((one) => docs.of(one.id) === mine);
      const theirs = list.find((one) => docs.of(one.id) === shown);
      // (They closed it again at once: their version stays.)
      if (left && !theirs) return showing(mine);
      if (!left || (await closeDocument(left.id))) return;
      // They wrote on in their version just then.
      if (theirs) await closeDocument(theirs.id);
      await stays(left.id);
      showing(mine);
    });
  }

  /** Save now what waits to be saved: whether the window's document is in its file. */
  async function allSaved(): Promise<boolean> {
    await saving;
    // (Newer words take the place of what waits.)
    if (dirty || takenAsSaved()) await autosave(true);
    else saveAgain(true);
    await saving;
    return !dirty && !(shown && (shown.unsaved || waiting.has(shown)));
  }

  /** The app's list of its open documents (null: it has none to give). */
  async function listed(ms: number): Promise<AppDocument[] | null> {
    const answer = saveWay ? await bridge.request(saveWay.list, {}, ms) : null;
    return Array.isArray((answer as { documents?: unknown } | null)?.documents) ? readDocuments(answer) : null;
  }

  /** The app's open documents. */
  async function documents(): Promise<AppDocument[]> {
    const asked = Date.now();
    const list = await listed(INSPECT_LIMIT_MS);
    if (list) docs.seen(list);
    if (list) listedAt = asked;
    return list ?? [];
  }

  /** The app's list is known as it was a moment ago, also when the person closed a document. */
  async function keepsList(): Promise<void> {
    if (lastActivity <= listedAt || !saveWay || onItsWay > 0 || autosaveBusy || working > 0 || copying) return;
    await documents();
    showTitle();
  }

  /**
   * Which document the app saved just now (`told`: which one it was asked to
   * save). Asked at once: the next moment the person may have another one in
   * front, or have closed this one.
   */
  async function savedNow(name: string, told: unknown): Promise<Saved> {
    // (What the app closes with its save may be forgotten by the time it answers. Which one was in front says
    // nothing about a second save that comes before that.)
    const then = docs.now(savesAsked === 0);
    savesAsked += 1;
    const list = await listed(REQUEST_LIMIT_MS).catch(() => null);
    savesAsked -= 1;
    const saved = docs.savedOne(list, name, told, then);
    if (list) docs.seen(list);
    return saved;
  }

  async function frontDocument(): Promise<AppDocument | undefined> {
    return (await documents()).find((doc) => doc.active);
  }

  /** Ask until it is so, or for `ms`. */
  async function until(so: () => Promise<boolean>, ms: number, every = 80): Promise<void> {
    for (const end = Date.now() + ms; Date.now() < end && !lifecycle.signal.aborted; ) {
      if (await so().catch(() => false)) return;
      await new Promise((resolve) => setTimeout(resolve, every));
    }
  }

  const command = (id: string): Promise<unknown> => bridge.request("ui.command", { id }, INSPECT_LIMIT_MS);

  /** The app's documents of the file at `file`. */
  async function allOpenAs(file: string): Promise<OpenDocument[]> {
    return (await documents()).flatMap((one) => {
      const doc = docs.of(one.id);
      return doc?.file === file ? [{ ...one, doc }] : [];
    });
  }

  /** The one in front of them, or the last (undefined: none). */
  async function openAs(file: string): Promise<OpenDocument | undefined> {
    const all = await allOpenAs(file);
    return all.find((one) => one.active) ?? all.at(-1);
  }

  /** It has words that are in no file yet. */
  const keepsWords = (one: OpenDocument): boolean => one.dirty || one.doc.unsaved === true || waiting.has(one.doc);

  /** The person is in one of the app's dialogs or menus: the document under it stays (`sure`: no other reason fits). */
  async function inDialog(sure = true): Promise<boolean> {
    if (!saveWay) return false;
    const ui = ((await bridge.request(saveWay.list, {}, INSPECT_LIMIT_MS).catch(() => null)) ?? {}) as Record<string, unknown>;
    // WordCraft says that its document has not the keyboard, while the page has it.
    if (saveWay === ENGINE_SAVE) return ui.focused === false && (!sure || document.activeElement === frame);
    const active = (ui.active ?? {}) as Record<string, unknown>;
    return [ui.dialog, ui.close_prompt, ui.password_prompt, ui.palette_open, active.comment_composer_open].some(Boolean);
  }

  /**
   * Have the app open `bytes` as `doc` and show it: what it shows then, one
   * of its own when it had these very bytes open (null: it takes too long,
   * and may still come). WordCraft takes it by its own command: one it is
   * handed waits until something moves in its page, and it asks for the
   * fonts it lacks each time. `place` is said right behind it. `asked`: the
   * person or RAST AI opens it, so the app may ask them something.
   */
  async function show(doc: Doc, bytes: ArrayBuffer, asked = true, place: AppPlace | null = null): Promise<Doc | null> {
    if (saveWay === undefined) await offerAutosave();
    if (!saveWay) {
      docs.hand(doc);
      bridge.open(doc.name, bytes);
      return doc;
    }
    const before = await documents().catch(() => []);
    if (saveWay === ENGINE_SAVE && bytes.byteLength <= MAX_COMMAND_BYTES) {
      try {
        const params = { command: "file.open", params: { path: doc.name, data: toBase64(bytes) } };
        const opens = bridge.request("engine.execute", params, REQUEST_LIMIT_MS);
        place?.near().catch(() => undefined);
        const id = ((await opens) as { id?: unknown } | null)?.id;
        // (An app may say that it has these bytes open already.)
        const known = before.some((one) => one.id === id) ? docs.of(id) : undefined;
        if (known) return known;
        if (id !== undefined) {
          docs.is(id, doc);
          docs.moved(id, doc.name);
          return doc;
        }
      } catch {
        // One it has a question about (its password): it asks when it is handed that.
        if (!asked) return null;
      }
    }
    // One at a time: of two that come late nobody could tell which is which.
    if (!asked && docs.awaits(doc.name)) return null;
    docs.hand(doc, before);
    const limit = OPENED_MS + bytes.byteLength / OPENED_BYTES;
    bridge.open(doc.name, bytes);
    let id: unknown = undefined;
    // (Being asked wakes the other apps.)
    await until(
      async () => {
        id = (await documents()).find((one) => docs.of(one.id) === doc)?.id;
        return id !== undefined;
      },
      limit,
    );
    if (id === undefined) return null;
    // PdfCraft opens it behind the one in front. (While its person's place is kept, that one closes first.)
    if (!place) await bringForward(id);
    return doc;
  }

  /**
   * Have the app show `bytes` as `doc` in the place of its document `old`,
   * where the person is in that one. What it shows then: `old` stays when
   * they began to write in it, or when the app takes too long.
   */
  async function exchange(old: OpenDocument, doc: Doc, bytes: ArrayBuffer, asked = false): Promise<Doc> {
    const touched = lastActivity;
    const quiet = (): boolean => lastActivity === touched;
    const ask: AskApp = (method, params) => bridge.request(method, params, INSPECT_LIMIT_MS);
    const place = old.active ? await (saveWay === ENGINE_SAVE ? placeInWord(ask, quiet) : placeInPdf(ask, quiet)).catch(() => null) : null;
    const now = await show(doc, bytes, asked, place);
    return now ? takeTurns(old, now, place) : old.doc;
  }

  /** `doc`, which the app has open already, in the place of `old`. */
  async function takeTurns(old: OpenDocument, doc: Doc, place: AppPlace | null = null): Promise<Doc> {
    const list = await documents();
    const fresh = list.find((one) => docs.of(one.id) === doc);
    if (!fresh || fresh.id === old.id) return old.doc;
    const now = list.find((one) => one.id === old.id);
    if (now && keepsWords({ ...now, doc: old.doc })) {
      // The person wrote in it meanwhile: it stays, and is kept beside with its next save.
      await closeDocument(fresh.id);
      await stays(old.id, now.dirty);
      return old.doc;
    }
    await closeDocument(old.id);
    await bringForward(fresh.id);
    await place?.exact();
    return doc;
  }

  /** Bring one of the app's documents to the front. */
  async function bringForward(id: unknown): Promise<void> {
    if (saveWay === ENGINE_SAVE) {
      await bridge.request("engine.execute", { command: "view.switchWindows", params: { id } }, INSPECT_LIMIT_MS);
      docs.moved(id);
      return;
    }
    for (const _ of await documents()) {
      if ((await frontDocument())?.id === id) return;
      await command("view.next_tab");
    }
  }

  /** A document with words that are in no file stays in front, though another one was opened. */
  async function stays(id: unknown, changed = true): Promise<void> {
    await bringForward(id);
    dirty = changed;
    dirtySince = changed ? dirtySince || Date.now() : 0;
    showTitle();
  }

  /** The file the others went to opens here, too, once nothing is in its way. */
  async function goesAlong(): Promise<void> {
    if (elsewhere === null || onItsWay > 0 || autosaveBusy || working > 0 || !resting() || (shown && (shown.unsaved || waiting.has(shown)))) return;
    if ((await inDialog()) || elsewhere === null || onItsWay > 0) return;
    openDocument(elsewhere, "screen");
  }

  /** One the app took its time to open comes to the front, unless the person went on in another meanwhile. */
  async function comesLate(): Promise<void> {
    if (!late || onItsWay > 0 || autosaveBusy || working > 0) return;
    const { doc, touched } = late;
    const one = (await documents()).find((one) => docs.of(one.id) === doc);
    if (late?.doc !== doc || (!one && Date.now() < lateUntil)) return;
    late = null;
    if (!one || lastActivity !== touched) return;
    await alone(() => bringForward(one.id));
    showing(doc);
  }

  /** Close one of the app's documents, unless it has words that are in no file: whether it is closed. */
  async function closeDocument(id: unknown): Promise<boolean> {
    const doc = docs.of(id);
    if (doc && (doc.unsaved || waiting.has(doc))) return false;
    const open = async (): Promise<boolean> => (await documents()).some((one) => one.id === id);
    if (saveWay === ENGINE_SAVE) {
      return bridge.request("engine.execute", { command: "file.closeDocument", params: { id } }, INSPECT_LIMIT_MS).then(
        () => {
          docs.moved(id, null, false);
          return true;
        },
        async () => !(await open()),
      );
    }
    const front = await frontDocument();
    await bringForward(id);
    const now = await frontDocument();
    if (now && now.id === id && !now.dirty) await command("file.close");
    if (front && front.id !== id) await bringForward(front.id);
    return !(await open());
  }

  /** The person here neither clicks nor types, and nothing they wrote waits to be saved or is on its way. */
  const resting = (): boolean => !dirty && storing === 0 && Date.now() - lastActivity >= REST_MS;

  /** Are the documents' files still the ones they were read from or saved as? (`maybe`: which may be others.) */
  async function look(maybe: (file: string) => boolean = () => true): Promise<void> {
    await opening;
    await saving;
    for (const doc of docs.all()) {
      const { file, was } = doc;
      // (One with a file of its own goes its own way.)
      if (!file || doc.of || typeof was !== "number" || !maybe(file)) continue;
      const now = await versionNow(file).catch(() => was);
      if (doc.was !== was) continue;
      if (now === null || now === was) delete doc.newer;
      else doc.newer = now;
    }
    behindAt = -1;
    void catchUp();
  }

  /** Read the document in front again that somebody else saved, once the person here rests. */
  async function catchUp(): Promise<void> {
    if (!saveWay || onItsWay > 0 || autosaveBusy || autoSaving || working > 0 || copying || !docs.all().some((doc) => doc.newer)) return;
    if (!resting() || lastActivity === behindAt || Date.now() < readAgainAt || document.visibilityState !== "visible" || ctx.window.isMinimized()) return;
    autosaveBusy = true;
    reading = alone(readAgain)
      .catch(() => {
        readAgainAt = Date.now() + READ_AGAIN_MS;
      })
      .finally(() => {
        autosaveBusy = false;
      });
    opening = reading;
    await reading;
  }

  async function readAgain(): Promise<void> {
    const list = await documents();
    const front = list.find((one) => one.active);
    const doc = front && docs.of(front.id);
    if (!front || !doc?.file || !doc.newer) {
      behindAt = lastActivity;
      return;
    }
    const { file, newer } = doc;
    const old: OpenDocument = { ...front, doc };
    // (Another copy of it is on its way still: which one comes next nobody could tell.)
    if (keepsWords(old) || (saveWay !== ENGINE_SAVE && docs.awaits(doc.name)) || (await inDialog())) return;
    const instead = (now: Doc): void => {
      if (doc === shown) showing(now);
    };
    // One the app took its time to open. (There may be a newer one still.)
    const later = (one: Doc | undefined): boolean => one !== undefined && one.file === file && (one.was ?? 0) > (doc.was ?? 0);
    const came = list.map((one) => docs.of(one.id)).find(later);
    if (came) {
      if (came.was !== newer) came.newer = newer;
      return instead(await takeTurns(old, came));
    }
    if (doc.tried === newer) {
      if (Date.now() > lateUntil) behindAt = lastActivity;
      return;
    }
    const ticket = opened;
    const response = await fetch(ctx.api.downloadUrl(file), { credentials: "same-origin", signal: lifecycle.signal });
    if (!response.ok) throw new Error(`the server answered ${response.status}`);
    const fresh: Doc = { name: doc.name, file, was: versionOf(response) };
    const bytes = await response.arrayBuffer();
    if (!resting() || ticket !== opened || lifecycle.signal.aborted) return;
    if ((await frontDocument())?.id !== old.id) return;
    // (Once: an app that did not open it is not asked over and over.)
    doc.tried = newer;
    lateUntil = Date.now() + LATE_MS;
    instead(await exchange(old, fresh, bytes));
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
    if (!next) return;
    elsewhere = null;
    if (next === (shown?.of ?? openFile())) return;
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
      const changed = [event?.path, ...(event?.paths ?? [])].filter((one): one is string => typeof one === "string" && one.startsWith("/"));
      const maybe = (file: string): boolean => changed.some((one) => one === file || one === parentPath(file) || file.startsWith(`${one}/`));
      if (docs.all().some((doc) => doc.file && maybe(doc.file))) void look(maybe);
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
    if (next !== openFile() || !dirty) openDocument(next);
    else ctx.toast.info(`${baseName(next)} keeps your unsaved changes here. Save them, then open it again for its saved copy.`);
  });

  ctx.onRequest(async (method, params) => {
    if (method.startsWith("rast.")) return windowMethod(method, (params ?? {}) as Record<string, unknown>);
    working += 1;
    try {
      await opening;
      // (Its commands are for the document in front, not for one that is there for a moment.)
      await moving;
      if (!(await bridge.takesCommands(START_LIMIT_MS))) throw new Error(`${window.name} takes no commands`);
      if (ctx.window.isMinimized()) ctx.window.focus();
      const named = wantedFile(method, params);
      if (named) wanted = named;
      // Which of the app's documents the save is for: its file is its own.
      savingDocument = savesDocument(method, params) && bridge.takesDocumentsNow ? await activeDocument() : undefined;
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
    if (!autosaveOn || autosaveBusy || lifecycle.signal.aborted || (!dirty && !othersWait && !takenAsSaved())) return;
    if (saveWay === undefined) await offerAutosave();
    if (!saveWay || autosaveBusy) return;
    // (One at a time: the last one may still be on its way.)
    if (working > 0 || copying || autoSaving || storing > 0 || !bridge.takesDocumentsNow) return;
    const now = Date.now();
    const most = live ? Math.min(AUTOSAVE_MAX_MS, Math.max(BESIDE_MAX_MS, saveTook * SAVING_PART)) : AUTOSAVE_MAX_MS;
    const waited = dirtySince > 0 && now - dirtySince >= most;
    if (!atOnce && ((!rested() && !waited) || now < saveAgainAt)) return;
    const way = saveWay;
    autosaveBusy = true;
    await alone(() => saveNext(way)).finally(() => {
      autosaveBusy = false;
    });
  }

  /** Neither the person nor RAST AI did something in the app for a moment. */
  function rested(): boolean {
    const now = Date.now();
    return now - lastActivity >= (live ? BESIDE_IDLE_MS : AUTOSAVE_IDLE_MS) && now - workEnded >= AUTOSAVE_IDLE_MS;
  }

  /** Have the app save the document in front, or else one that waits behind it. */
  async function saveNext(way: SaveWay): Promise<void> {
    const now = Date.now();
    let asked: AutoSave | null = null;
    let back: unknown = undefined;
    try {
      const list = await documents();
      const waits = (one: AppDocument): boolean => {
        const doc = docs.of(one.id);
        return Boolean(doc?.file && !doc.asks && (one.dirty || doc.unsaved));
      };
      const front = list.find((one) => one.active);
      // One the person left with changes comes forward for the moment of its
      // save, while they rest: their next key would go into it.
      const typing = document.activeElement === frame && document.hasFocus() && now - lastActivity < BEHIND_REST_MS;
      const next = front && waits(front) ? front : rested() && !typing ? list.find(waits) : undefined;
      othersWait = list.some((one) => one !== front && waits(one));
      // (RAST AI began meanwhile: its turn. Or the person did.)
      if (!next || working > 0 || copying || (next !== front && lastActivity > now)) return;
      if (next !== front) {
        back = front?.id;
        await bringForward(next.id);
      }
      asked = { id: next.id, behind: next !== front };
      autoSaving = asked;
      const began = Date.now();
      await bridge.request(way.method, way.params, REQUEST_LIMIT_MS);
      saveTook = Date.now() - began;
      dirtySince = dirty ? Date.now() : 0;
    } catch {
      // The next look tries again.
    } finally {
      const token = asked;
      if (back !== undefined) {
        // (The bytes may come after the answer. But the person's keys go to their own document.)
        if (token) await until(async () => autoSaving !== token || lastActivity > now, AUTOSAVE_IDLE_MS, 20);
        await bringForward(back).catch(() => undefined);
      }
      // A save the app did not make goes with its request.
      if (token) {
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
    // Somebody may have saved its document while it started.
    void look();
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
    void autosave()
      .then(() => {
        saveAgain();
        return comesLate();
      })
      .then(goesAlong)
      .then(catchUp)
      .then(keepsList)
      .catch(() => undefined);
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
    const path = openFile();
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
        const called = cleanFileName(typeof params.name === "string" ? params.name : "") || "Untitled";
        const bytes = fromBase64(typeof params.bytes === "string" ? params.bytes : "");
        if (bytes.byteLength === 0) throw new Error("the document came without its contents");
        if (bytes.byteLength > MAX_OPEN_BYTES) throw new Error("the document is larger than 512 MB");
        const target = typeof params.path === "string" && params.path.startsWith("/") ? params.path : null;
        // A document still on its way gives way.
        opened += 1;
        onItsWay += 1;
        elsewhere = null;
        try {
          await opening;
          // (Which version of the file RAST AI had it does not say: the one there is now.)
          const was = target ? await versionNow(target).catch(() => undefined) : undefined;
          await documents().catch(() => []);
          const doc: Doc = { name: docs.nameFor(called, target), file: target, was, unsaved: params.unsaved === true };
          const now = (await alone(() => show(doc, bytes))) ?? doc;
          dirty = false;
          holder = holderOf();
          showing(now);
        } finally {
          onItsWay -= 1;
        }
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
        if (openFile() !== next) throw new Error(`${baseName(next)} did not open`);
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
        await moving;
        const front = await frontDocument().catch(() => undefined);
        const waits = front ? front.dirty : dirty;
        copying = take;
        try {
          await bridge.request(copyMethod, params.params ?? {}, REQUEST_LIMIT_MS);
          const save = await Promise.race([taken, new Promise<null>((resolve) => setTimeout(() => resolve(null), COPY_LIMIT_MS))]);
          if (waits && front) leftUnsaved(front.id, front.name ?? "");
          else if (waits && shown) shown.unsaved = true;
          showTitle();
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
          if (waiting.size > 0 && Date.now() < until) return saveAgain();
          if (storing > 0 && Date.now() < until) return;
          globalThis.clearInterval(late);
          globalThis.removeEventListener("beforeunload", onlyHere);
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
      return { id: doc.id ?? doc.doc, name: name && (cleanFileName(name) || null), dirty: doc.dirty === true, active: doc.active === true };
    });
}

/** Whether a method saves the app's document (`file.save`, `file.saveAs`, …). */
export function savesDocument(method: string, params: unknown): boolean {
  if (method !== "engine.execute" || !params || typeof params !== "object") return false;
  const command = (params as { command?: unknown }).command;
  return typeof command === "string" && /^file\.save/.test(command);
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
