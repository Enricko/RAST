// What the start menu's search finds besides apps: Control Panel pages and
// files in the account's Home. Pure helpers, so they can be tested without a
// browser; the menu itself is built in panels.ts.

import { revealParams } from "../apps/files/reveal";
import { parentPath } from "../apps/files/types";

/**
 * Shortest query that also searches files: shorter ones match too much, and
 * each search walks the whole Home on the server.
 */
export const FILE_SEARCH_MIN = 3;
/** Longest query the server's file search takes. */
export const FILE_SEARCH_MAX = 128;
/** Files the menu shows; the rest are a refinement away. */
export const FILE_RESULTS = 6;
/** Pause after typing before the menu asks the server for files. */
export const FILE_SEARCH_DELAY_MS = 350;

interface AppLike {
  id: string;
  name: string;
  description: string;
}

function words(query: string): string[] {
  return query.trim().toLowerCase().split(/\s+/).filter(Boolean);
}

/** Apps whose name, description or id hold every word of the query. */
export function matchApps<T extends AppLike>(apps: T[], query: string): T[] {
  const wanted = words(query);
  if (!wanted.length) return apps;
  return apps.filter((app) => {
    const text = `${app.name} ${app.description} ${app.id}`.toLowerCase();
    return wanted.every((word) => text.includes(word));
  });
}

/** Whether a query is one the menu also searches files for. */
export function wantsFileSearch(query: string): boolean {
  const length = query.trim().length;
  return length >= FILE_SEARCH_MIN && length <= FILE_SEARCH_MAX;
}

/** Where a found file is, as the menu shows it under its name. */
export function fileLocation(path: string): string {
  const folder = parentPath(path);
  return folder === "/" ? "Home" : `Home${folder}`;
}

/** The app and launch parameters that show a found file or folder. */
export function fileTarget(entry: { path: string; kind: string }): { appId: "files"; params: Record<string, string> } {
  return entry.kind === "dir" ? { appId: "files", params: { path: entry.path } } : { appId: "files", params: revealParams(entry.path) };
}

/**
 * Where the focus goes in the results list after a key, from `index` in a
 * list of `count` results: a new index, -1 for the search box, or null when
 * the key does not move the focus.
 */
export function nextResultIndex(index: number, count: number, key: string): number | null {
  if (count <= 0) return null;
  switch (key) {
    case "ArrowDown":
      return Math.min(index + 1, count - 1);
    case "ArrowUp":
      return index <= 0 ? -1 : index - 1;
    case "Home":
      return 0;
    case "End":
      return count - 1;
    default:
      return null;
  }
}
