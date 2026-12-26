// Files dragged out of RAST onto the computer.
//
// Chrome and Edge fetch the address a drag carries by themselves when it is
// let go. Browser extensions such as ad blockers can stop that request, and
// the browser then says "Blocked by your organization". The address names the
// drag, and the server tells this page when it was asked for it: when it never
// was, RAST remembers that for this browser and from then on has selected
// files ready before they are dragged. A file the page holds needs no request.

import { detectPlatform } from "../../core/os-key";
import type { FileEntry } from "../../core/types";
import { formatBytes } from "../../core/format";
import { archiveUrl } from "./share-links";
import { baseName } from "./types";

/** Drag data type for files and folders dragged inside RAST. */
export const FILES_TYPE = "application/x-rast-files";

export type DraggedItem = Pick<FileEntry, "path" | "name" | "kind" | "size" | "mime"> & { modifiedAt?: number };

/** As many as the server puts in one zip. */
const MOST_IN_ZIP = 100;
const LONGEST_ADDRESS = 8000;

export interface DragDownload {
  type: string;
  name: string;
  /** On this server, without its origin. */
  address: string;
}

/** What the dragged items are as one download (null: they have none). */
export function dragDownload(items: ReadonlyArray<DraggedItem>, from: string): DragDownload | null {
  const only = items.length === 1 ? items[0] : undefined;
  let made: DragDownload;
  if (only?.kind === "file") {
    made = { type: only.mime.split(";")[0]?.trim() || "application/octet-stream", name: only.name, address: `/api/files/download?path=${encodeURIComponent(only.path)}` };
  } else {
    // Zips are for your own and shared folders, not Server folders.
    const server = items.some(({ path }) => path === "/server" || path.startsWith("/server/"));
    if (items.length === 0 || items.length > MOST_IN_ZIP || server) return null;
    made = { type: "application/zip", name: `${only?.name || baseName(from) || "Home"}.zip`, address: archiveUrl(items.map(({ path }) => path)) };
  }
  if (made.address.length > LONGEST_ADDRESS) return null;
  // The browser splits what a drag carries at colons.
  return { ...made, name: made.name.replace(/[:/\\]/g, "-") };
}

// ------------------------------------------------- a browser that stops them

const STOPPED_KEY = "rast.files.dragsStopped";
/** After this long the browser gets another chance: the extension may be gone. */
const STOPPED_DAYS = 30;
/** Getting files ready is for documents and pictures; more goes through Download. */
export const MOST_READY_BYTES = 100 * 1024 * 1024;
/** Moving through a list with the arrow keys fetches nothing. */
const SETTLE_MS = 250;
/** The browser asks at once when the files are let go. */
const ASKED_WITHIN_MS = 6000;
/** Time for another RAST window to say that it took the files. */
const LANDED_MS = 400;

export function stopsDrags(stored: string | null, now: number): boolean {
  const since = Number(stored ?? "");
  return since > 0 && now - since < STOPPED_DAYS * 86_400_000;
}

let stopped: boolean | null = null;

function dragsStopped(): boolean {
  if (stopped === null) {
    try {
      stopped = stopsDrags(localStorage.getItem(STOPPED_KEY), Date.now());
    } catch {
      stopped = false;
    }
  }
  return stopped;
}

function rememberStopped(value: boolean): void {
  stopped = value;
  try {
    if (value) localStorage.setItem(STOPPED_KEY, String(Date.now()));
    else localStorage.removeItem(STOPPED_KEY);
  } catch {
    /* Private windows: known until the page closes. */
  }
}

// ----------------------------------------------------------- files made ready

type State = "waiting" | "loading" | "ready" | "large" | "failed";

interface Ready {
  key: string;
  state: State;
  url: string | null;
  stop: AbortController;
  timer: number | undefined;
  done: Promise<State>;
}

let ready: Ready | null = null;

const keyOf = (items: ReadonlyArray<DraggedItem>, from: string): string => JSON.stringify([from, items.map(({ path, size, modifiedAt }) => [path, size, modifiedAt ?? 0])]);

function letGo(): void {
  const old = ready;
  ready = null;
  if (!old) return;
  window.clearTimeout(old.timer);
  old.stop.abort();
  // A drop a moment ago may still be reading it.
  if (old.url) window.setTimeout(() => URL.revokeObjectURL(old.url as string), 60_000);
}

async function load(made: DragDownload, signal: AbortSignal): Promise<string | null> {
  const response = await fetch(made.address, { credentials: "same-origin", signal });
  if (!response.ok || !response.body) throw new Error(`the server answered ${response.status}`);
  const reader = response.body.getReader();
  const parts: BlobPart[] = [];
  let size = 0;
  for (let part = await reader.read(); !part.done; part = await reader.read()) {
    size += part.value.byteLength;
    if (size > MOST_READY_BYTES) {
      void reader.cancel();
      return null;
    }
    parts.push(part.value);
  }
  return URL.createObjectURL(new Blob(parts, { type: made.type }));
}

/**
 * The person selected these, or pressed on them (`now`): where the browser
 * stops dragged downloads, have them ready for a drag.
 */
export function prepareDrag(items: ReadonlyArray<DraggedItem>, from: string, now = false): void {
  if (!dragsStopped()) return;
  const key = keyOf(items, from);
  if (ready?.key === key && ready.state !== "failed" && !(now && ready.state === "waiting")) return;
  letGo();
  const made = dragDownload(items, from);
  if (!made) return;
  const stop = new AbortController();
  const large = items.reduce((sum, item) => sum + (item.kind === "file" ? item.size : 0), 0) > MOST_READY_BYTES;
  const next: Ready = { key, state: large ? "large" : "waiting", url: null, stop, timer: undefined, done: Promise.resolve("large") };
  ready = next;
  if (large) return;
  next.done = new Promise((resolve) => {
    const start = (): void => {
      next.state = "loading";
      load(made, stop.signal)
        .then((url) => {
          next.url = url;
          next.state = url ? "ready" : "large";
          if (stop.signal.aborted && url) URL.revokeObjectURL(url);
        })
        .catch(() => (next.state = "failed"))
        .finally(() => resolve(next.state));
    };
    if (now) start();
    else next.timer = window.setTimeout(start, SETTLE_MS);
  });
}

// ------------------------------------------------------------- the drag itself

interface Dragged {
  id: string;
  items: DraggedItem[];
  from: string;
  name: string;
  /** The page held the file: nothing had to be asked for. */
  held: boolean;
  dropped: boolean;
}

let dragged: Dragged | null = null;
/** The drags of this page, newest last: the server's word about others is for other pages. */
const own: string[] = [];

/** Put the download on a drag that starts. False when these items have none. */
export function offerDownload(data: DataTransfer, items: DraggedItem[], from: string): boolean {
  dragged = null;
  const made = dragDownload(items, from);
  if (!made) return false;
  const held = ready?.key === keyOf(items, from) ? ready.url : null;
  const id = Array.from(crypto.getRandomValues(new Uint8Array(12)), (byte) => byte.toString(16).padStart(2, "0")).join("");
  data.setData("DownloadURL", `${made.type}:${made.name}:${held ?? `${window.location.origin}${made.address}&drag=${id}`}`);
  if (!held) own.push(id);
  if (own.length > 20) own.shift();
  dragged = { id, items, from, name: made.name, held: held !== null, dropped: false };
  return true;
}

export interface DragOutHost {
  /** Calls back with the id of each drag the server was asked for. */
  onAsked(callback: (id: string) => void): () => void;
  /** Whether the server's messages arrive now. */
  hears(): boolean;
  toast: { info(message: string): unknown; success(message: string): unknown; warning(message: string): unknown };
}

/** Notice drags that left RAST and never reached the server, and help with the next. */
export function watchDragsOut(host: DragOutHost): () => void {
  // Elsewhere browsers have no such drags.
  if (detectPlatform() === "other" || !("chrome" in window)) return () => undefined;
  const asked = new Set<string>();
  // Files let go in another window with RAST never left it.
  const windows = typeof BroadcastChannel === "function" ? new BroadcastChannel("rast-drag-landed") : null;
  let landedAt = 0;
  if (windows) windows.onmessage = () => (landedAt = Date.now());
  const timers = new Set<number>();

  const makeReady = async (drag: Dragged): Promise<void> => {
    prepareDrag(drag.items, drag.from, true);
    const mine = ready;
    const state = await mine?.done;
    if (ready !== mine) return;
    if (state === "ready") host.toast.success(`${drag.name} is ready: drag it to your computer now.`);
    else host.toast.info(`Use Download for ${drag.name}${state === "large" ? `: files over ${formatBytes(MOST_READY_BYTES)} go that way` : ""}.`);
  };

  const onDrop = (event: DragEvent): void => {
    if (dragged) dragged.dropped = true;
    else if (event.dataTransfer?.types.includes(FILES_TYPE)) windows?.postMessage("landed");
  };
  const onEnd = (event: DragEvent): void => {
    const drag = dragged;
    dragged = null;
    if (!drag || drag.held || drag.dropped || !event.dataTransfer || event.dataTransfer.dropEffect === "none") return;
    // Let go over a page inside RAST (VS Code): that page knows about it.
    if (document.elementFromPoint(event.clientX, event.clientY)?.localName === "iframe") return;
    const endedAt = Date.now();
    const known = dragsStopped();
    const timer = window.setTimeout(() => {
      timers.delete(timer);
      if (asked.has(drag.id) || landedAt > endedAt - 1000 || !host.hears()) return;
      if (known) {
        host.toast.info(`RAST is getting ${drag.name} ready. A message says when to drag it again.`);
        void makeReady(drag);
        return;
      }
      rememberStopped(true);
      host.toast.warning(`Your browser stopped ${drag.name}. An extension such as an ad blocker does that. RAST now gets files ready first, so this one can go in a moment.`);
      void makeReady(drag);
    }, known ? LANDED_MS : ASKED_WITHIN_MS);
    timers.add(timer);
  };
  const off = host.onAsked((id) => {
    if (!own.includes(id)) return;
    asked.add(id);
    // The browser lets them through again.
    if (dragsStopped()) rememberStopped(false);
  });
  window.addEventListener("drop", onDrop, true);
  window.addEventListener("dragend", onEnd);
  return () => {
    off();
    windows?.close();
    for (const timer of timers) window.clearTimeout(timer);
    window.removeEventListener("drop", onDrop, true);
    window.removeEventListener("dragend", onEnd);
    letGo();
  };
}
