// Files dragged out of File Station (or off the desktop) onto an app's window.
//
// File Station, the desktop, Notepad, Terminal and VS Code know RAST's own
// drag type. Every other app knows files of the computer: while something is
// dragged over its window it gets the same events as for those, and on the
// drop the files themselves. An app whose page RAST only shows in a frame
// opens the file instead, when it is one of those it opens.

import type { ApiClient } from "../core/api";
import type { AppDefinition } from "../core/app";
import type { ToastCenter } from "../core/toast";
import type { FileEntry } from "../core/types";
import { activeFileDrag, droppedPaths, FILES_DRAG_TYPE, hasDragType } from "../apps/files/drag";
import type { DraggedItem } from "../apps/files/drag-out";
import { formatBytes } from "../core/format";
import { baseName, openersFor } from "../apps/files/types";

/** What is handed over at once stays in the browser's memory until the app is done with it. */
export const MOST_HANDED_BYTES = 500 * 1024 * 1024;
export const MOST_HANDED_FILES = 50;
const MOST_OPENED = 5;
/** Handing over this much takes a moment worth a word. */
const WORTH_A_WORD_BYTES = 8 * 1024 * 1024;

const FRAMED = ".package-web-root";
/** File Station's own windows and file dialogs say themselves what a drop does. */
const KNOWS_RAST_FILES = ".fx-app";

/** Why these are not handed to an app (null: they are). */
export function refusal(items: ReadonlyArray<Pick<DraggedItem, "kind" | "size">>): string | null {
  if (items.some((item) => item.kind === "dir")) return "Apps take files. Open the folder and drag the files in it.";
  if (items.length > MOST_HANDED_FILES) return `Drag up to ${MOST_HANDED_FILES} files to an app at a time.`;
  if (items.reduce((sum, item) => sum + item.size, 0) > MOST_HANDED_BYTES) {
    return `Drag up to ${formatBytes(MOST_HANDED_BYTES)} to an app at a time.`;
  }
  return null;
}

type Plan = { kind: "hand"; target: Element } | { kind: "open"; app: AppDefinition };

export interface FileBridgeOptions {
  api: ApiClient;
  toast: ToastCenter;
  findApp(id: string): AppDefinition | undefined;
  openApp(id: string, params?: unknown): void;
}

export function bridgeFileDrops(options: FileBridgeOptions): () => void {
  /** The events made here, which are not looked at again. */
  const made = new WeakSet<Event>();
  let plan: Plan | null = null;
  let stopped = false;

  const isRastDrag = (event: DragEvent): boolean => activeFileDrag() !== null || hasDragType(event, FILES_DRAG_TYPE);

  const windowUnder = (event: DragEvent): { target: Element; app: AppDefinition } | null => {
    const target = event.target instanceof Element ? event.target : null;
    const window = target?.closest<HTMLElement>(".window");
    if (!target || !window || !target.closest(".win-body") || target.closest(KNOWS_RAST_FILES)) return null;
    const app = options.findApp(window.dataset.appId ?? "");
    return app ? { target, app } : null;
  };

  /** Give the app the event it would get for files of the computer. True when it takes them. */
  const tell = (type: string, from: DragEvent, target: Element, files?: File[]): boolean => {
    const data = new DataTransfer();
    // Until they are let go, an app learns how many files and of what type, as from the browser.
    const shown = files ?? (activeFileDrag()?.items ?? [{ mime: "" }]).slice(0, MOST_HANDED_FILES).map((item) => new File([], "file", { type: item.mime }));
    for (const file of shown) data.items.add(file);
    const event = new DragEvent(type, {
      bubbles: true,
      cancelable: true,
      composed: true,
      clientX: from.clientX,
      clientY: from.clientY,
      relatedTarget: from.relatedTarget,
      dataTransfer: data,
    });
    made.add(event);
    target.dispatchEvent(event);
    return event.defaultPrevented;
  };

  const planFor = (event: DragEvent): Plan | null => {
    const under = windowUnder(event);
    if (!under) return null;
    const items = activeFileDrag()?.items ?? null;
    if (under.target.closest(FRAMED)) {
      const opens = items !== null && items.length > 0 && items.length <= MOST_OPENED && items.every((item) => openersFor([under.app], item as FileEntry).length > 0);
      return opens ? { kind: "open", app: under.app } : null;
    }
    // Folders are taken along so that the drop can say what to do instead.
    return tell("dragover", event, under.target) ? { kind: "hand", target: under.target } : null;
  };

  const onDragOver = (event: DragEvent): void => {
    if (made.has(event) || !isRastDrag(event)) return;
    plan = event.defaultPrevented ? null : planFor(event);
    if (!plan) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
  };

  const onPass = (event: DragEvent): void => {
    if (made.has(event) || event.defaultPrevented || !isRastDrag(event)) return;
    const under = windowUnder(event);
    if (under && !under.target.closest(FRAMED)) tell(event.type, event, under.target);
  };

  const onDrop = (event: DragEvent): void => {
    if (made.has(event)) return;
    const taken = plan;
    plan = null;
    if (!taken || event.defaultPrevented || !isRastDrag(event)) return;
    event.preventDefault();
    const items = activeFileDrag()?.items ?? null;
    const paths = droppedPaths(event);
    if (taken.kind === "open") {
      for (const path of paths) options.openApp(taken.app.id, { path });
      return;
    }
    // The app's "drop here" goes now; the files follow when they are there.
    tell("dragleave", event, taken.target);
    void hand(event, taken.target, paths, items);
  };

  async function hand(event: DragEvent, target: Element, paths: string[], known: DraggedItem[] | null): Promise<void> {
    if (paths.length === 0) return;
    try {
      const items = known ?? (await Promise.all(paths.slice(0, MOST_HANDED_FILES + 1).map((path) => options.api.get<FileEntry>("/api/files/stat", { path }))));
      const reason = refusal(items);
      if (reason) {
        options.toast.info(reason);
        return;
      }
      const size = items.reduce((sum, item) => sum + item.size, 0);
      if (size > WORTH_A_WORD_BYTES) options.toast.info(`Handing over ${items.length === 1 ? (items[0]?.name ?? "the file") : `${items.length} files`} (${formatBytes(size)})…`);
      const files: File[] = [];
      for (const item of items) {
        const name = item.name || baseName(item.path);
        const response = await fetch(options.api.downloadUrl(item.path), { credentials: "same-origin" });
        if (!response.ok) throw new Error(response.status === 404 ? `${name} is no longer there` : `the server answered ${response.status} for ${name}`);
        files.push(new File([await response.blob()], name, { type: item.mime }));
      }
      if (stopped) return;
      if (!target.isConnected) {
        options.toast.info("The window changed meanwhile: drop the files on it again.");
        return;
      }
      tell("drop", event, target, files);
    } catch (error) {
      options.toast.error(`The files did not reach the app: ${error instanceof Error ? error.message : String(error)}`);
    }
  }

  // A framed page keeps drags to itself: while files are dragged, its window gets them.
  const root = document.documentElement;
  const onStart = (): void => {
    window.setTimeout(() => root.classList.toggle("is-file-drag", activeFileDrag() !== null), 0);
  };
  const onEnd = (): void => {
    plan = null;
    root.classList.remove("is-file-drag");
  };

  const listeners: Array<[string, (event: DragEvent) => void]> = [
    ["dragstart", onStart],
    ["dragover", onDragOver],
    ["dragenter", onPass],
    ["dragleave", onPass],
    ["drop", onDrop],
    ["drop", onEnd],
    ["dragend", onEnd],
  ];
  for (const [type, listener] of listeners) window.addEventListener(type, listener as EventListener);
  return () => {
    stopped = true;
    onEnd();
    for (const [type, listener] of listeners) window.removeEventListener(type, listener as EventListener);
  };
}
