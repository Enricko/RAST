// Items dragged between File Station windows and the desktop on this page.
//
// Native drag and drop carries the paths (`FILES_DRAG_TYPE`, a JSON array),
// but a page can only read them on drop; while dragging, the window or the
// desktop under the pointer reads this module to show what a drop would do
// (move or copy).

import type { FileEntry } from "../../core/types";
import { archiveUrl } from "./share-links";
import { baseName } from "./types";

/** Drag data type for files and folders dragged inside RAST. */
export const FILES_DRAG_TYPE = "application/x-rast-files";

export type DraggedItem = Pick<FileEntry, "path" | "name" | "kind" | "size" | "mime">;

export interface FileDrag {
  paths: string[];
  /** The folder they were dragged from. */
  from: string;
  items: DraggedItem[];
}

/** As many as the server puts in one zip. */
const MOST_IN_ZIP = 100;
const LONGEST_ADDRESS = 8000;

/**
 * What the browser needs to save the dragged items where they are let go
 * outside of it, e.g. in the Finder (Chrome and Edge's `DownloadURL`: one file
 * per drag). A file goes as it is; folders and several items go as one zip.
 * Null when they have no download of that kind.
 */
export function downloadOffer(items: DraggedItem[], from: string, origin: string): string | null {
  const only = items.length === 1 ? items[0] : undefined;
  let name: string;
  let type = "application/zip";
  let address: string;
  if (only?.kind === "file") {
    name = only.name;
    type = only.mime.split(";")[0]?.trim() || "application/octet-stream";
    address = `/api/files/download?path=${encodeURIComponent(only.path)}`;
  } else {
    // Zips are for your own and shared folders, not Server folders.
    const server = items.some(({ path }) => path === "/server" || path.startsWith("/server/"));
    if (items.length === 0 || items.length > MOST_IN_ZIP || server) return null;
    name = `${only?.name || baseName(from) || "Home"}.zip`;
    address = archiveUrl(items.map(({ path }) => path));
  }
  if (address.length > LONGEST_ADDRESS) return null;
  return `${type}:${name.replace(/[:/\\]/g, "-")}:${origin}${address}`;
}

/** Start dragging `entries` out of the folder `from`. */
export function startFileDrag(data: DataTransfer, entries: ReadonlyArray<FileEntry>, from: string): void {
  const items = entries.map(({ path, name, kind, size, mime }) => ({ path, name, kind, size, mime }));
  const paths = items.map((item) => item.path);
  setActiveFileDrag({ paths, from, items });
  data.effectAllowed = "copyMove";
  data.setData(FILES_DRAG_TYPE, JSON.stringify(paths));
  const offer = downloadOffer(items, from, window.location.origin);
  if (offer) data.setData("DownloadURL", offer);
  // Beside a file, text would win in some apps of the computer.
  else data.setData("text/plain", paths.join("\n"));
}

let active: FileDrag | null = null;

/** The items being dragged now (null when none, or from another page). */
export function activeFileDrag(): FileDrag | null {
  return active;
}

export function setActiveFileDrag(drag: FileDrag | null): void {
  active = drag ? { paths: [...drag.paths], from: drag.from, items: [...drag.items] } : null;
}

const LEFT_MS = 120_000;
const left = new Map<string, number>();

/** The person moves these away on this page, whichever window or the desktop does it. */
export function noteMoved(paths: ReadonlyArray<string>): void {
  const now = Date.now();
  for (const [path, at] of left) if (now - at > LEFT_MS) left.delete(path);
  for (const path of paths) left.set(path, now);
}

/** Whether the person moved this away a moment ago: a window that had it selected says nothing about it. */
export function movedAway(path: string): boolean {
  return Date.now() - (left.get(path) ?? 0) <= LEFT_MS;
}

/** Whether a drag event carries data of `type` (e.g. "Files" from the computer). */
export function hasDragType(event: DragEvent, type: string): boolean {
  const types = event.dataTransfer?.types;
  if (!types) return false;
  for (let i = 0; i < types.length; i += 1) {
    if (types[i] === type) return true;
  }
  return false;
}

/** Paths read back from a drop (only absolute paths of a sane length). */
export function droppedPaths(event: DragEvent): string[] {
  if (active) return [...active.paths];
  try {
    const parsed: unknown = JSON.parse(event.dataTransfer?.getData(FILES_DRAG_TYPE) || "[]");
    return Array.isArray(parsed)
      ? parsed.filter(
          (value): value is string => typeof value === "string" && value.startsWith("/") && value.length <= 2048,
        )
      : [];
  } catch {
    return [];
  }
}
