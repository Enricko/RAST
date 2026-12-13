// Where the files of the Desktop folder sit on the desktop grid: pure
// functions (tested in tests/desktop-files.test.ts), and the positions this
// device remembers for each account.
//
// File icons share the grid with the app shortcuts and widgets: those cells
// are `blocked`, and a file whose saved cell is blocked, taken or off the
// grid goes to the first free cell instead.

import type { DesktopIcon } from "../core/appearance";
import {
  cellKey,
  firstFreeCell,
  nearestFreeCell,
  type BlockedCells,
  type Cell,
  type FillOrder,
  type Grid,
} from "./icon-layout";

/** The folder in each account's Home that the desktop shows. */
export const DESKTOP_FOLDER = "/Desktop";

/** Saved cells by file name. */
export type FileCells = Record<string, Cell>;

const MAX_SAVED = 500;
const MAX_CELL = 999;

/**
 * Lay out the desktop's files: saved cells first (when free), the rest in
 * fill order. `names` are in the order new files take free cells (e.g.
 * folders first, then by name).
 */
export function placeFiles(
  names: string[],
  saved: FileCells,
  grid: Grid,
  order: FillOrder,
  blocked: BlockedCells,
): DesktopIcon[] {
  const placed: DesktopIcon[] = [];
  const used = new Set<string>(blocked);
  const fits = (cell: Cell): boolean =>
    cell.col >= 0 && cell.row >= 0 && cell.col < grid.cols && cell.row < grid.rows && !used.has(cellKey(cell));
  const rest: string[] = [];
  for (const name of names) {
    const cell = Object.prototype.hasOwnProperty.call(saved, name) ? saved[name] : undefined;
    if (cell && fits(cell)) {
      placed.push({ id: name, col: cell.col, row: cell.row });
      used.add(cellKey(cell));
    } else {
      rest.push(name);
    }
  }
  for (const name of rest) {
    const cell = firstFreeCell(placed, grid, order, blocked);
    if (!cell) break;
    placed.push({ id: name, ...cell });
    used.add(cellKey(cell));
  }
  return placed;
}

/**
 * Move dragged files so the one grabbed lands on `target` and the others keep
 * their places around it (each on the nearest free cell when theirs is taken).
 * Returns the cells to save for the moved names.
 */
export function moveFiles(
  layout: DesktopIcon[],
  moved: string[],
  grabbed: string,
  target: Cell,
  grid: Grid,
  blocked: BlockedCells,
): FileCells {
  const anchor = layout.find((icon) => icon.id === grabbed);
  const movedSet = new Set(moved);
  const staying: DesktopIcon[] = layout.filter((icon) => !movedSet.has(icon.id));
  const out: FileCells = {};
  const order = [grabbed, ...moved.filter((name) => name !== grabbed)];
  for (const name of order) {
    const icon = layout.find((candidate) => candidate.id === name);
    const want =
      icon && anchor
        ? { col: target.col + (icon.col - anchor.col), row: target.row + (icon.row - anchor.row) }
        : { ...target };
    const clamped = {
      col: Math.max(0, Math.min(grid.cols - 1, want.col)),
      row: Math.max(0, Math.min(grid.rows - 1, want.row)),
    };
    const cell = nearestFreeCell(staying, clamped, grid, blocked);
    if (!cell) continue;
    out[name] = cell;
    staying.push({ id: name, ...cell });
  }
  return out;
}

/** Cells for new files dropped at `target` (e.g. uploads): from there on in fill order. */
export function cellsFrom(
  layout: DesktopIcon[],
  names: string[],
  target: Cell,
  grid: Grid,
  blocked: BlockedCells,
  order: FillOrder = "columns",
): FileCells {
  const used = new Set<string>(blocked);
  for (const icon of layout) used.add(cellKey(icon));
  const out: FileCells = {};
  const total = grid.cols * grid.rows;
  const indexOf = (cell: Cell): number =>
    order === "rows" ? cell.row * grid.cols + cell.col : cell.col * grid.rows + cell.row;
  const cellOf = (index: number): Cell =>
    order === "rows"
      ? { col: index % grid.cols, row: Math.floor(index / grid.cols) }
      : { col: Math.floor(index / grid.rows), row: index % grid.rows };
  let index = indexOf({
    col: Math.max(0, Math.min(grid.cols - 1, target.col)),
    row: Math.max(0, Math.min(grid.rows - 1, target.row)),
  });
  for (const name of names) {
    while (index < total && used.has(cellKey(cellOf(index)))) index += 1;
    let cell: Cell | null = index < total ? cellOf(index) : null;
    // Past the last cell: the free cell nearest the drop.
    cell ??= nearestFreeCell(
      [...used].map((key) => {
        const [col, row] = key.split(",").map(Number);
        return { id: key, col: col ?? 0, row: row ?? 0 };
      }),
      target,
      grid,
    );
    if (!cell) break;
    out[name] = cell;
    used.add(cellKey(cell));
  }
  return out;
}

export function storageKey(userId: number | string): string {
  return `rast.desktop.files.${userId}`;
}

/** Saved cells from storage (anything unreadable is left out). */
export function parseCells(raw: string | null): FileCells {
  const out: FileCells = {};
  if (!raw) return out;
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    return out;
  }
  if (!value || typeof value !== "object" || Array.isArray(value)) return out;
  let count = 0;
  for (const [name, cell] of Object.entries(value as Record<string, unknown>)) {
    if (count >= MAX_SAVED) break;
    if (!name || name.includes("/") || !Array.isArray(cell) || cell.length !== 2) continue;
    const [col, row] = cell as unknown[];
    if (!Number.isInteger(col) || !Number.isInteger(row)) continue;
    if ((col as number) < 0 || (row as number) < 0 || (col as number) > MAX_CELL || (row as number) > MAX_CELL)
      continue;
    out[name] = { col: col as number, row: row as number };
    count += 1;
  }
  return out;
}

export function serializeCells(cells: FileCells): string {
  const out: Record<string, [number, number]> = {};
  for (const [name, cell] of Object.entries(cells).slice(0, MAX_SAVED)) out[name] = [cell.col, cell.row];
  return JSON.stringify(out);
}

/** Folders first, then by name (like a new Explorer window), for files without a saved cell. */
export function desktopOrder<T extends { name: string; kind: string }>(entries: T[]): T[] {
  return [...entries].sort((a, b) => {
    if (a.kind !== b.kind) return a.kind === "dir" ? -1 : 1;
    return a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: "base" });
  });
}
