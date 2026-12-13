// Items dragged between File Station windows and the desktop on this page.
//
// Native drag and drop carries the paths (`FILES_DRAG_TYPE`, a JSON array),
// but a page can only read them on drop; while dragging, the window or the
// desktop under the pointer reads this module to show what a drop would do
// (move or copy).

/** Drag data type for files and folders dragged inside RAST. */
export const FILES_DRAG_TYPE = "application/x-rast-files";

export interface FileDrag {
  paths: string[];
  /** The folder they were dragged from. */
  from: string;
}

let active: FileDrag | null = null;

/** The items being dragged now (null when none, or from another page). */
export function activeFileDrag(): FileDrag | null {
  return active;
}

export function setActiveFileDrag(drag: FileDrag | null): void {
  active = drag ? { paths: [...drag.paths], from: drag.from } : null;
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
