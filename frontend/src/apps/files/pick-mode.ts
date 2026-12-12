// File Station as a file dialog (`picker.ts`): what the person may choose in
// it, and what it tells the dialog around it.

import type { FileEntry, FileRoot } from "../../core/types";

export interface PickMode {
  /** Files to open, a folder, or the place and name of a file to save. */
  kind: "files" | "folder" | "save";
  multiple: boolean;
  /** Whether the list shows an entry (folders always lead somewhere). */
  shows(entry: FileEntry): boolean;
  /** Whether a location is offered. */
  offers(root: FileRoot): boolean;
  /** The folder shown or the selection changed. */
  changed(): void;
  /** A file was double-clicked, or Enter pressed on it. */
  choose(): void;
  cancel(): void;
  /** Take files straight from the person's computer instead of uploading them first. */
  computer?: { browse(): void; take(files: File[]): void };
}

/** How many entries of one folder the dialog lists. */
export const PICK_LIMIT = 2000;

/** Search results per page in the dialog. */
export const PICK_SEARCH_PAGE = 200;
