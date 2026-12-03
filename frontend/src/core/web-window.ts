// A web page window: the app's page in a sandboxed frame of its own origin,
// which reaches nothing of RAST. The page works with the person's RAST files
// through the window (see `web-bridge.ts`): its file pickers choose from
// them and its downloads are saved among them. An app that follows the Craft
// web host contract also takes documents: the window opens `{ path }` in it,
// stores what it saves (Save writes the open file, or the file it opened
// through the picker; Save As and exports ask for a folder), and answers
// other apps' requests (RAST AI working in it) through its page command API.
// What the page stores (its localStorage and IndexedDB) the window keeps for
// the account (see `web-storage.ts`).

import { baseName, joinPath, parentPath } from "../apps/files/types";
import { pickDestination, pickFiles } from "../apps/files/picker";
import { AppLifecycle } from "../components/lifecycle";
import type { AppContext, AppInstance } from "./app";
import { confirmDialog, errorMessage } from "./ui";
import { cleanFileName, WebBridge, type WebPick, type WebPickedFile, type WebSave } from "./web-bridge";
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

interface WebWindow {
  appId: string;
  name: string;
}

function pathOf(params: unknown): string | null {
  const path = (params as { path?: unknown } | null | undefined)?.path;
  return typeof path === "string" && path.startsWith("/") && path.length > 1 ? path : null;
}

/** Show a web page window: its page fills the window. */
export function mountWebPage(ctx: AppContext, window: WebWindow, page: string): AppInstance {
  const lifecycle = new AppLifecycle(ctx);
  const frame = document.createElement("iframe");
  frame.className = "package-web-frame";
  frame.title = window.name;
  frame.setAttribute("sandbox", WEB_SANDBOX);
  frame.setAttribute("allow", "fullscreen; clipboard-read; clipboard-write");
  frame.setAttribute("referrerpolicy", "no-referrer");
  ctx.root.classList.add("package-web-root");

  let path: string | null = null;
  let dirty = false;
  let opened = 0;
  /** The document being opened: requests wait for it. */
  let opening: Promise<void> = Promise.resolve();
  let saving: Promise<void> = Promise.resolve();
  let storageWarned = false;
  /** The files the app's picker opened, one at a time, by name: the app's Save of that name writes it. */
  const picked = new Map<string, string>();
  /** Where the picker opens next: the folder of the last file chosen. */
  let pickFolder: string | null = null;
  const storage = new WebAppStorage(ctx.api, window.appId, (error) => {
    if (storageWarned || lifecycle.signal.aborted) return;
    storageWarned = true;
    ctx.toast.warning(`${window.name} could not keep its settings: ${errorMessage(error)}`);
  });

  const showTitle = () => {
    const mark = dirty ? "• " : "";
    ctx.setTitle(path ? `${mark}${baseName(path)} — ${window.name}` : `${mark}${window.name}`);
  };

  const bridge = new WebBridge(
    { postMessage: (message, origin, transfer) => frame.contentWindow?.postMessage(message, origin, transfer ?? []) },
    {
      save: (save) => {
        saving = saving.then(() => store(save)).catch((error) => {
          ctx.toast.error(`Could not save ${cleanFileName(save.name) || "the file"}: ${errorMessage(error)}`);
        });
      },
      dirty: (next) => {
        dirty = next;
        showTitle();
      },
      failed: (error) => {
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
      storage: (request) => storage.handle(request),
      pick: (request) => choose(request),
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
        frame.name = frameName(items);
      },
      () => undefined,
    )
    .finally(() => {
      if (lifecycle.signal.aborted) return;
      frame.src = page;
      ctx.root.replaceChildren(frame);
    });
  const leaving = () => void storage.flush(true);
  globalThis.addEventListener("pagehide", leaving);

  const onMessage = (event: MessageEvent) => {
    if (frame.contentWindow && event.source === frame.contentWindow) bridge.receive(event.data);
  };
  globalThis.addEventListener("message", onMessage);

  /** Hand the app the file at `next` from the person's files. */
  function openDocument(next: string): void {
    const ticket = ++opened;
    const name = baseName(next);
    opening = (async () => {
      if (!(await bridge.takesDocuments(START_LIMIT_MS))) {
        if (ticket === opened) ctx.toast.info(`${window.name} opens files from its own File menu.`);
        return;
      }
      const response = await fetch(ctx.api.downloadUrl(next), { credentials: "same-origin", signal: lifecycle.signal });
      if (!response.ok) throw new Error(response.status === 404 ? "it is no longer there" : `the server answered ${response.status}`);
      const size = Number(response.headers.get("content-length") ?? "0");
      if (size > MAX_OPEN_BYTES) throw new Error("it is larger than 512 MB");
      const bytes = await response.arrayBuffer();
      if (ticket !== opened || lifecycle.signal.aborted) return;
      bridge.open(name, bytes);
      path = next;
      dirty = false;
      ctx.saveState({ path });
      showTitle();
      // The app reads it in its next frames.
      await new Promise((resolve) => setTimeout(resolve, 400));
    })().catch((error) => {
      if (lifecycle.signal.aborted) return;
      ctx.toast.error(`Could not open ${name}: ${errorMessage(error)}`);
    });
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
        files.push({ name: entry.name, type: entry.mime || "", lastModified: entry.modifiedAt || Date.now(), bytes });
      }
    } catch (error) {
      if (!lifecycle.signal.aborted) ctx.toast.error(`Could not open the file: ${errorMessage(error)}`);
      return [];
    }
    const first = entries[0];
    if (first) pickFolder = parentPath(first.path);
    if (entries.length === 1 && first) picked.set(first.name, first.path);
    return files;
  }

  /** Where a Save As or an export goes: a folder the person picks. */
  async function chooseTarget(name: string): Promise<string | null> {
    const folder = await pickDestination(ctx, lifecycle, {
      title: `Save “${name}”`,
      confirmLabel: "Save here",
      startPath: pickFolder ?? (path ? parentPath(path) : "/"),
    });
    if (folder === null) return null;
    const target = joinPath(folder, name);
    const exists = await ctx.api
      .get("/api/files/stat", { path: target })
      .then(() => true)
      .catch(() => false);
    if (exists) {
      const replace = await confirmDialog({
        title: "Replace the file?",
        message: `${name} is already in ${folder === "/" ? "Home" : folder}. Replace it?`,
        confirmLabel: "Replace",
        danger: true,
        within: ctx.root,
      });
      if (!replace) return null;
    }
    return target;
  }

  async function store(save: WebSave): Promise<void> {
    const name = cleanFileName(save.name) || "Untitled";
    // Save writes the open file, or the file of that name the app opened
    // through the picker; everything else goes where the person says.
    const own = save.download || save.saveAs ? null : path && baseName(path) === name ? path : (picked.get(name) ?? null);
    const target = own ?? (await chooseTarget(name));
    if (!target) return;
    const file = new File([save.bytes], name);
    await ctx.api.upload(parentPath(target), file, { name, overwrite: true });
    if (save.id !== undefined) bridge.saved(save.id);
    if (target !== path) {
      if (!own) ctx.toast.success(`Saved ${name} to ${parentPath(target) === "/" ? "Home" : parentPath(target)}`);
      // A download is a copy: the window's document stays what it was.
      if (!save.download && (own || save.saveAs || !path)) {
        path = target;
        ctx.saveState({ path });
      }
    }
    showTitle();
  }

  const first = pathOf(ctx.params);
  if (first) openDocument(first);
  ctx.onReopen((params) => {
    const next = pathOf(params);
    if (next && next !== path) openDocument(next);
  });

  ctx.onRequest(async (method, params) => {
    await opening;
    if (!(await bridge.takesCommands(START_LIMIT_MS))) throw new Error(`${window.name} takes no commands`);
    if (ctx.window.isMinimized()) ctx.window.focus();
    return bridge.request(method, params, REQUEST_LIMIT_MS);
  });

  // A click inside the frame stays in the frame: bring the window forward
  // when the frame takes the focus.
  const onBlur = () => {
    if (document.activeElement === frame) ctx.window.focus();
  };
  globalThis.addEventListener("blur", onBlur);
  return {
    destroy() {
      globalThis.removeEventListener("blur", onBlur);
      globalThis.removeEventListener("pagehide", leaving);
      globalThis.removeEventListener("message", onMessage);
      void storage.flush(true);
      bridge.dispose();
      lifecycle.dispose();
      frame.remove();
    },
  };
}
