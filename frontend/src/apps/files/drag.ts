// Items dragged between File Station windows and the desktop on this page.
//
// Native drag and drop carries the paths (`FILES_DRAG_TYPE`, a JSON array),
// but a page can only read them on drop; while dragging, the window or the
// desktop under the pointer reads this module to show what a drop would do
// (move or copy).

import type { FileEntry } from "../../core/types";
import { FILES_TYPE, offerDownload, type DraggedItem } from "./drag-out";

/** Drag data type for files and folders dragged inside RAST. */
export const FILES_DRAG_TYPE = FILES_TYPE;

export interface FileDrag {
  paths: string[];
  /** The folder they were dragged from. */
  from: string;
  items: DraggedItem[];
}

/** Start dragging `entries` out of the folder `from`. */
export function startFileDrag(data: DataTransfer, entries: ReadonlyArray<FileEntry>, from: string): void {
  const items = entries.map(({ path, name, kind, size, mime, modifiedAt }) => ({ path, name, kind, size, mime, modifiedAt }));
  const paths = items.map((item) => item.path);
  setActiveFileDrag({ paths, from, items });
  data.effectAllowed = "copyMove";
  data.setData(FILES_DRAG_TYPE, JSON.stringify(paths));
  // Beside a file, text would win in some apps of the computer.
  if (!offerDownload(data, items, from)) data.setData("text/plain", paths.join("\n"));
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
