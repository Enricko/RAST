// Snap layouts: where snapped windows sit, as shares of the desktop (0 to 1
// from the top left), so a slot keeps its place when the desktop changes size
// or the taskbar moves to another edge.
//
//   * dragging a window to an edge snaps it to a half, to a corner a quarter,
//     to the top maximizes it (or, over the layout bar, to the slot chosen);
//   * the maximize button's layout menu and the bar offer these layouts;
//   * windows snapped together form a snap group that fills the screen: the
//     line between two of them moves both, and a window leaving the group
//     gives its place to its neighbours (`fillGap`).
//
// Everything here is pure (no DOM) so it can be tested on its own.

export interface SnapRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface SnapLayout {
  id: string;
  label: string;
  slots: SnapRect[];
}

/** Where a drag would snap a window. */
export type SnapTarget = { kind: "maximize" } | { kind: "slot"; rect: SnapRect; layout: string | null };

/** A window of a snap group and its slot. */
export interface SnapMember {
  id: string;
  rect: SnapRect;
}

/** Shares closer than this are the same line. */
export const SNAP_EPS = 0.002;

const r = (x: number, y: number, w: number, h: number): SnapRect => ({ x, y, w, h });
const THIRD = 1 / 3;

/** Layouts for a landscape desktop, as Windows offers them. */
export const SNAP_LAYOUTS: SnapLayout[] = [
  { id: "halves", label: "Two halves", slots: [r(0, 0, 0.5, 1), r(0.5, 0, 0.5, 1)] },
  { id: "two-thirds", label: "Two thirds and one third", slots: [r(0, 0, 2 * THIRD, 1), r(2 * THIRD, 0, THIRD, 1)] },
  {
    id: "half-quarters",
    label: "Half and two quarters",
    slots: [r(0, 0, 0.5, 1), r(0.5, 0, 0.5, 0.5), r(0.5, 0.5, 0.5, 0.5)],
  },
  {
    id: "quarters",
    label: "Four quarters",
    slots: [r(0, 0, 0.5, 0.5), r(0.5, 0, 0.5, 0.5), r(0, 0.5, 0.5, 0.5), r(0.5, 0.5, 0.5, 0.5)],
  },
  {
    id: "thirds",
    label: "Three columns",
    slots: [r(0, 0, THIRD, 1), r(THIRD, 0, THIRD, 1), r(2 * THIRD, 0, THIRD, 1)],
  },
  {
    id: "wide-middle",
    label: "Wide middle column",
    slots: [r(0, 0, 0.25, 1), r(0.25, 0, 0.5, 1), r(0.75, 0, 0.25, 1)],
  },
];

/** Layouts for a desktop taller than it is wide (a portrait screen, a side taskbar on a narrow one). */
export const PORTRAIT_LAYOUTS: SnapLayout[] = [
  { id: "rows", label: "Top and bottom", slots: [r(0, 0, 1, 0.5), r(0, 0.5, 1, 0.5)] },
  {
    id: "top-two-bottom",
    label: "Top and two bottom quarters",
    slots: [r(0, 0, 1, 0.5), r(0, 0.5, 0.5, 0.5), r(0.5, 0.5, 0.5, 0.5)],
  },
  {
    id: "three-rows",
    label: "Three rows",
    slots: [r(0, 0, 1, THIRD), r(0, THIRD, 1, THIRD), r(0, 2 * THIRD, 1, THIRD)],
  },
  SNAP_LAYOUTS[3] as SnapLayout,
];

/** Desktops narrower than this get no three-column layouts. */
const THREE_COLUMN_MIN_WIDTH = 1100;

/** The layouts that suit a desktop of this size (in pixels). */
export function layoutsFor(width: number, height: number): SnapLayout[] {
  if (height > width) return PORTRAIT_LAYOUTS;
  if (width < THREE_COLUMN_MIN_WIDTH) return SNAP_LAYOUTS.slice(0, 4);
  return SNAP_LAYOUTS;
}

export function findLayout(id: string | null | undefined): SnapLayout | null {
  if (!id) return null;
  return [...SNAP_LAYOUTS, ...PORTRAIT_LAYOUTS].find((layout) => layout.id === id) ?? null;
}

const near = (a: number, b: number): boolean => Math.abs(a - b) <= SNAP_EPS;

export function sameRect(a: SnapRect, b: SnapRect): boolean {
  return near(a.x, b.x) && near(a.y, b.y) && near(a.w, b.w) && near(a.h, b.h);
}

/** Area two slots share (0 when they only touch). */
export function overlapArea(a: SnapRect, b: SnapRect): number {
  const w = Math.min(a.x + a.w, b.x + b.w) - Math.max(a.x, b.x);
  const h = Math.min(a.y + a.h, b.y + b.h) - Math.max(a.y, b.y);
  return w > SNAP_EPS && h > SNAP_EPS ? w * h : 0;
}

/** A slot that is a valid share of the desktop (saved sessions, other pages). */
export function validSlot(value: unknown): value is SnapRect {
  if (!value || typeof value !== "object") return false;
  const { x, y, w, h } = value as SnapRect;
  const share = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v) && v >= 0 && v <= 1;
  return share(x) && share(y) && share(w) && share(h) && w > 0 && h > 0 && x + w <= 1.001 && y + h <= 1.001;
}

/** Slots that tile the whole desktop: no gaps and no overlaps. */
export function fillsScreen(rects: SnapRect[]): boolean {
  if (rects.length === 0) return false;
  let area = 0;
  for (let i = 0; i < rects.length; i += 1) {
    const a = rects[i] as SnapRect;
    area += a.w * a.h;
    for (let j = i + 1; j < rects.length; j += 1) {
      if (overlapArea(a, rects[j] as SnapRect) > 0) return false;
    }
  }
  return Math.abs(area - 1) <= SNAP_EPS * 4;
}

/** A slot in pixels of a desktop `bounds` big; neighbouring slots share their edge exactly. */
export function slotPixels(
  slot: SnapRect,
  bounds: { w: number; h: number },
): { x: number; y: number; w: number; h: number } {
  const x = Math.round(slot.x * bounds.w);
  const y = Math.round(slot.y * bounds.h);
  const right = Math.round(Math.min(1, slot.x + slot.w) * bounds.w);
  const bottom = Math.round(Math.min(1, slot.y + slot.h) * bounds.h);
  return { x, y, w: Math.max(1, right - x), h: Math.max(1, bottom - y) };
}

export interface EdgeOptions {
  /** How close to an edge (pixels) the pointer snaps. */
  edge?: number;
  /** How far from a corner along an edge (pixels) the pointer snaps to a quarter. */
  corner?: number;
}

/**
 * Where a window dragged with the pointer at (`x`, `y`) — in the desktop's
 * own pixels, which may be outside it — would snap on a desktop `w` by `h`:
 * a half at the left or right edge, a quarter near a corner, maximized at
 * the top. Null away from the edges.
 */
export function edgeTarget(x: number, y: number, w: number, h: number, options: EdgeOptions = {}): SnapTarget | null {
  const edge = options.edge ?? 18;
  const corner = options.corner ?? Math.max(edge * 2, Math.min(140, Math.round(Math.min(w, h) * 0.15)));
  const atLeft = x <= edge;
  const atRight = x >= w - edge;
  const atTop = y <= edge;
  const atBottom = y >= h - edge;
  const nearTop = y <= corner;
  const nearBottom = y >= h - corner;
  const nearLeft = x <= corner;
  const nearRight = x >= w - corner;
  const quarter = (right: boolean, bottom: boolean): SnapTarget => ({
    kind: "slot",
    rect: r(right ? 0.5 : 0, bottom ? 0.5 : 0, 0.5, 0.5),
    layout: "quarters",
  });
  if (atLeft || atRight) {
    if (nearTop) return quarter(atRight, false);
    if (nearBottom) return quarter(atRight, true);
    return { kind: "slot", rect: r(atRight ? 0.5 : 0, 0, 0.5, 1), layout: "halves" };
  }
  if (atTop) {
    if (nearLeft) return quarter(false, false);
    if (nearRight) return quarter(true, false);
    return { kind: "maximize" };
  }
  if (atBottom) {
    if (nearLeft) return quarter(false, true);
    if (nearRight) return quarter(true, true);
  }
  return null;
}

/**
 * The other slots of the layout a window was snapped into: a layout's other
 * slots, or for a half or a quarter snapped at an edge, the rest of the
 * halves or quarters. Empty when the slot is in no known layout.
 */
export function otherSlots(rect: SnapRect, layoutId: string | null): SnapRect[] {
  const layout = findLayout(layoutId);
  const candidates = layout ? [layout] : [...SNAP_LAYOUTS, ...PORTRAIT_LAYOUTS];
  for (const candidate of candidates) {
    if (candidate.slots.some((slot) => sameRect(slot, rect))) {
      return candidate.slots.filter((slot) => !sameRect(slot, rect)).map((slot) => ({ ...slot }));
    }
  }
  return [];
}

type Side = "n" | "s" | "e" | "w";

/**
 * Move the line under the `side` edge of member `id` to `to` (a share of the
 * desktop): every member with an edge on that line follows, so the windows
 * on both sides of a divider grow and shrink together. `min` keeps each
 * member at least that big (shares). Null when the edge is the screen's own
 * edge (nothing to move).
 */
export function moveEdge(
  members: SnapMember[],
  id: string,
  side: Side,
  to: number,
  min: { w: number; h: number },
): SnapMember[] | null {
  const self = members.find((member) => member.id === id);
  if (!self) return null;
  const vertical = side === "e" || side === "w";
  const start = (m: SnapRect): number => (vertical ? m.x : m.y);
  const size = (m: SnapRect): number => (vertical ? m.w : m.h);
  const line = side === "e" || side === "s" ? start(self.rect) + size(self.rect) : start(self.rect);
  if (line <= SNAP_EPS || line >= 1 - SNAP_EPS) return null;
  const minSize = vertical ? min.w : min.h;
  // Members ending at the line (before it) and starting at it (after it).
  const before = members.filter((m) => near(start(m.rect) + size(m.rect), line));
  const after = members.filter((m) => near(start(m.rect), line));
  let low = 0;
  let high = 1;
  for (const m of before) low = Math.max(low, start(m.rect) + minSize);
  for (const m of after) high = Math.min(high, start(m.rect) + size(m.rect) - minSize);
  if (low > high) return members;
  const at = Math.min(high, Math.max(low, to));
  return members.map((m) => {
    const rect = { ...m.rect };
    if (before.includes(m)) {
      if (vertical) rect.w = at - rect.x;
      else rect.h = at - rect.y;
    } else if (after.includes(m)) {
      const end = start(m.rect) + size(m.rect);
      if (vertical) {
        rect.x = at;
        rect.w = end - at;
      } else {
        rect.y = at;
        rect.h = end - at;
      }
    }
    return { id: m.id, rect };
  });
}

/**
 * Give the slot `gap` (a member that left the group) to its neighbours: the
 * members along one of its sides whose spans together cover that side
 * exactly grow over it, so the group keeps filling the screen. The side with
 * the fewest such neighbours wins. Unchanged when no side fits.
 */
export function fillGap(members: SnapMember[], gap: SnapRect): SnapMember[] {
  type Option = { ids: Set<string>; grow: (rect: SnapRect) => SnapRect };
  const options: Option[] = [];
  const covers = (spans: Array<[number, number]>, from: number, to: number): boolean => {
    const sorted = [...spans].sort((a, b) => a[0] - b[0]);
    let at = from;
    for (const [s, e] of sorted) {
      if (!near(s, at)) return false;
      at = e;
    }
    return near(at, to);
  };
  const consider = (
    touching: (m: SnapRect) => boolean,
    span: (m: SnapRect) => [number, number],
    from: number,
    to: number,
    grow: (rect: SnapRect) => SnapRect,
  ): void => {
    // Only the members along the gap's side (not further along the same line).
    const side = members.filter((m) => {
      if (!touching(m.rect)) return false;
      const [s, e] = span(m.rect);
      return s < to - SNAP_EPS && e > from + SNAP_EPS;
    });
    if (side.length === 0) return;
    const spans = side.map((m) => span(m.rect));
    if (spans.some(([s, e]) => s < from - SNAP_EPS || e > to + SNAP_EPS)) return;
    if (!covers(spans, from, to)) return;
    options.push({ ids: new Set(side.map((m) => m.id)), grow });
  };
  const xSpan = (m: SnapRect): [number, number] => [m.x, m.x + m.w];
  const ySpan = (m: SnapRect): [number, number] => [m.y, m.y + m.h];
  // Neighbours on the left grow right, on the right grow left, and so on.
  consider(
    (m) => near(m.x + m.w, gap.x),
    ySpan,
    gap.y,
    gap.y + gap.h,
    (m) => ({ ...m, w: m.w + gap.w }),
  );
  consider(
    (m) => near(m.x, gap.x + gap.w),
    ySpan,
    gap.y,
    gap.y + gap.h,
    (m) => ({ ...m, x: gap.x, w: m.w + gap.w }),
  );
  consider(
    (m) => near(m.y + m.h, gap.y),
    xSpan,
    gap.x,
    gap.x + gap.w,
    (m) => ({ ...m, h: m.h + gap.h }),
  );
  consider(
    (m) => near(m.y, gap.y + gap.h),
    xSpan,
    gap.x,
    gap.x + gap.w,
    (m) => ({ ...m, y: gap.y, h: m.h + gap.h }),
  );
  if (options.length === 0) return members;
  const best = options.reduce((a, b) => (b.ids.size < a.ids.size ? b : a));
  return members.map((m) => (best.ids.has(m.id) ? { id: m.id, rect: best.grow(m.rect) } : m));
}

/** A new snap group id. */
export function newGroupId(): string {
  const random =
    typeof crypto !== "undefined" && "randomUUID" in crypto
      ? crypto.randomUUID().replace(/-/g, "").slice(0, 10)
      : Math.random().toString(36).slice(2, 12);
  return `g-${random}`;
}
