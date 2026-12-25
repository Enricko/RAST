// What Ctrl+Z takes back in File Station: the last renames, moves, copies,
// new folders and deletions, in every File Station window of this page.
//
// The steps come off in reverse order, so the paths each one names are right
// again by its turn. After a change that has no way back (a folder that took
// another one in, something in Server folders) the list starts over.

import { baseName, joinPath, parentPath } from "./types";

export interface MovedItem {
  from: string;
  to: string;
}

export type UndoStep =
  | { kind: "rename"; from: string; to: string }
  | { kind: "move"; items: MovedItem[] }
  | { kind: "copy"; paths: string[] }
  | { kind: "create"; path: string }
  | { kind: "delete"; ids: string[] };

const MOST_STEPS = 30;

let steps: UndoStep[] = [];
const listeners = new Set<() => void>();

function changed(): void {
  for (const listener of listeners) listener();
}

export function pushUndo(step: UndoStep): void {
  steps = [...steps, step].slice(-MOST_STEPS);
  changed();
}

export function lastUndo(): UndoStep | undefined {
  return steps.at(-1);
}

/** Whether a step is still to be taken back. */
export function canUndo(step: UndoStep): boolean {
  return steps.includes(step);
}

/** Take the last step off the list, to undo it. */
export function takeUndo(): UndoStep | undefined {
  const step = steps.at(-1);
  if (step) {
    steps = steps.slice(0, -1);
    changed();
  }
  return step;
}

let running: Promise<unknown> = Promise.resolve();

/** One after the other: a step's paths are right only once the later ones are undone. */
export function inTurn(run: () => Promise<void>): Promise<void> {
  const next = running.then(run, run);
  running = next.catch(() => undefined);
  return next;
}

export function clearUndo(): void {
  if (steps.length === 0) return;
  steps = [];
  changed();
}

export function onUndoChange(listener: () => void): () => void {
  listeners.add(listener);
  return () => listeners.delete(listener);
}

/** "Undo move", for the menu. */
export function undoLabel(step: UndoStep | undefined): string {
  if (!step) return "Undo";
  return { rename: "Undo rename", move: "Undo move", copy: "Undo copy", create: "Undo new folder", delete: "Undo delete" }[step.kind];
}

function strings(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string" && item.length > 0) : [];
}

/** The step a finished copy, move or delete job leaves, by what it says it did. */
export function stepOfJob(kind: "copy" | "move" | "delete", result: unknown): UndoStep | null {
  const said = (result ?? {}) as { undo?: unknown; items?: unknown; trash?: unknown; skipped?: unknown };
  if (kind === "delete") {
    const ids = strings(said.trash);
    return ids.length > 0 ? { kind, ids } : null;
  }
  if (said.undo !== true || Number(said.skipped) > 0) return null;
  if (kind === "copy") {
    const paths = strings(said.items);
    return paths.length > 0 ? { kind, paths } : null;
  }
  const items = (Array.isArray(said.items) ? said.items : []).filter(
    (item): item is MovedItem => typeof item?.from === "string" && typeof item?.to === "string",
  );
  return items.length > 0 ? { kind, items } : null;
}

export interface WayBack {
  dest: string;
  paths: string[];
  /** Items that got a number where they went: their own name again after it. */
  rename: Array<{ path: string; name: string }>;
}

/** The moves that bring `items` back, one per folder they came from. */
export function waysBack(items: MovedItem[]): WayBack[] {
  const ways = new Map<string, WayBack>();
  for (const { from, to } of items) {
    const dest = parentPath(from);
    const way = ways.get(dest) ?? { dest, paths: [], rename: [] };
    way.paths.push(to);
    if (baseName(from) !== baseName(to)) way.rename.push({ path: joinPath(dest, baseName(to)), name: baseName(from) });
    ways.set(dest, way);
  }
  return [...ways.values()];
}
