// Taskbar ordering.
//
// Pinned applications own fixed slots in the user's order. Opening a pinned
// application shows its window(s) in that slot instead of moving them to the
// end, so buttons never jump. Windows of applications that are not pinned
// follow the pinned slots in the order they were opened, or in the order the
// user dragged them into (`runningOrder`).
//
// Like Windows, buttons are dragged into a new order: a pinned application
// moves among the pins (saved with the account), a window of an unpinned
// application among the other running windows (kept while it is open).

export interface TaskbarWindow {
  id: string;
  appId: string;
}

export type TaskbarSlot<W extends TaskbarWindow> =
  | { kind: "launcher"; appId: string }
  | { kind: "window"; win: W; pinned: boolean };

/**
 * @param pins      the account's pinned application ids, in order
 * @param windows   open windows, in opening order
 * @param canLaunch whether a pinned application may be shown as a launcher
 *                  (known to this client and allowed for the account)
 */
export function taskbarSlots<W extends TaskbarWindow>(
  pins: ReadonlyArray<string>,
  windows: ReadonlyArray<W>,
  canLaunch: (appId: string) => boolean,
  runningOrder: ReadonlyArray<string> = [],
): Array<TaskbarSlot<W>> {
  const slots: Array<TaskbarSlot<W>> = [];
  const placed = new Set<string>();
  for (const appId of pins) {
    if (placed.has(appId)) continue;
    placed.add(appId);
    const own = orderRunning(windows.filter((win) => win.appId === appId), runningOrder);
    if (own.length > 0) {
      for (const win of own) slots.push({ kind: "window", win, pinned: true });
    } else if (canLaunch(appId)) {
      slots.push({ kind: "launcher", appId });
    }
  }
  for (const win of orderRunning(windows.filter((win) => !placed.has(win.appId)), runningOrder)) {
    slots.push({ kind: "window", win, pinned: false });
  }
  return slots;
}

/**
 * Windows in the order the user dragged them into: ids listed in `order`
 * first, in that order, then the others in opening order.
 */
export function orderRunning<W extends TaskbarWindow>(windows: ReadonlyArray<W>, order: ReadonlyArray<string>): W[] {
  const rank = (win: W): number => {
    const index = order.indexOf(win.id);
    return index === -1 ? order.length : index;
  };
  return windows
    .map((win, index) => ({ win, index }))
    .sort((a, b) => rank(a.win) - rank(b.win) || a.index - b.index)
    .map((entry) => entry.win);
}

/** `list` with `item` moved to `index` (counted in the list without it). */
export function moveTo<T>(list: ReadonlyArray<T>, item: T, index: number): T[] {
  const rest = list.filter((entry) => entry !== item);
  if (rest.length === list.length) return [...list];
  const at = Math.max(0, Math.min(rest.length, Math.round(index)));
  return [...rest.slice(0, at), item, ...rest.slice(at)];
}

/**
 * Where a dragged button lands among its group: the number of the other
 * buttons whose centre lies before the pointer (`centres` in group order,
 * without the dragged one).
 */
export function dropIndex(centres: ReadonlyArray<number>, pointer: number): number {
  let index = 0;
  for (const centre of centres) if (pointer > centre) index += 1;
  return index;
}

/** What the taskbar gives up for its app strip (the classes of taskbar.css). */
export interface TaskbarDensity {
  /** The tray drops its secondary text: date, name and role (`is-tight`). */
  tight: boolean;
  /** App buttons are icon-only (`is-compact`). */
  compact: boolean;
  /** The strip still does not fit and scrolls (`is-scrollable`). */
  scrollable: boolean;
}

/**
 * The least the taskbar has to give up for its app buttons to fit: the tray's
 * secondary text first, then the app names, then both; past that it scrolls.
 * `overflows` applies a density and measures the strip.
 */
export function fitTaskbar(overflows: (density: TaskbarDensity) => boolean): TaskbarDensity {
  const steps: ReadonlyArray<readonly [tight: boolean, compact: boolean]> = [
    [false, false],
    [true, false],
    [false, true],
    [true, true],
  ];
  for (const [tight, compact] of steps) {
    const density = { tight, compact, scrollable: false };
    if (!overflows(density)) return density;
  }
  return { tight: true, compact: true, scrollable: true };
}
