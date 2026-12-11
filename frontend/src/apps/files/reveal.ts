// Opening File Station at one item: `{ path: folder, reveal: item }` shows the
// folder filtered to the item's name, with the item selected. The start
// menu's search opens files this way.

import { baseName, parentPath } from "./types";

export interface RevealPlace {
  /** The folder to show. */
  folder: string;
  /** The item's name, used as the folder's filter. */
  name: string;
  /** The item to select. */
  path: string;
}

const MAX_PATH = 2048;

function isPath(value: unknown): value is string {
  return typeof value === "string" && value.startsWith("/") && value.length <= MAX_PATH && !value.split("/").includes("..");
}

/** Launch parameters that show one item, for an item at `path`. */
export function revealParams(path: string): { path: string; reveal: string } {
  return { path: parentPath(path), reveal: path };
}

/** The item that launch parameters ask to show, if they ask for one. */
export function revealPlace(params: unknown): RevealPlace | null {
  const value = (params ?? {}) as { path?: unknown; reveal?: unknown };
  if (!isPath(value.reveal) || value.reveal === "/") return null;
  const folder = parentPath(value.reveal);
  // The folder, when given, must be the item's own folder.
  if (value.path !== undefined && value.path !== folder) return null;
  const name = baseName(value.reveal);
  if (!name) return null;
  return { folder, name, path: value.reveal };
}
