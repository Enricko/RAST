import assert from "node:assert/strict";
import { test } from "node:test";

import {
  PORTRAIT_LAYOUTS,
  SNAP_LAYOUTS,
  edgeTarget,
  fillGap,
  fillsScreen,
  layoutsFor,
  moveEdge,
  newGroupId,
  otherSlots,
  slotPixels,
  validSlot,
} from "../src/core/snap";

const half = (right: boolean) => ({ x: right ? 0.5 : 0, y: 0, w: 0.5, h: 1 });

test("every layout fills the whole screen", () => {
  for (const layout of [...SNAP_LAYOUTS, ...PORTRAIT_LAYOUTS]) {
    assert.ok(fillsScreen(layout.slots), layout.id);
    for (const slot of layout.slots) assert.ok(validSlot(slot), `${layout.id} slot`);
  }
});

test("small and portrait screens get fewer or taller layouts", () => {
  assert.equal(layoutsFor(1920, 1080).length, SNAP_LAYOUTS.length);
  assert.ok(layoutsFor(1000, 700).length < SNAP_LAYOUTS.length);
  assert.deepEqual(layoutsFor(800, 1280), PORTRAIT_LAYOUTS);
});

test("dragging to an edge picks a half, a quarter or maximize", () => {
  assert.deepEqual(edgeTarget(2, 500, 1600, 900), { kind: "slot", rect: half(false), layout: "halves" });
  assert.deepEqual(edgeTarget(1598, 500, 1600, 900), { kind: "slot", rect: half(true), layout: "halves" });
  assert.deepEqual(edgeTarget(800, 2, 1600, 900), { kind: "maximize" });
  const corner = edgeTarget(2, 3, 1600, 900);
  assert.equal(corner?.kind, "slot");
  assert.deepEqual(corner?.kind === "slot" ? corner.rect : null, { x: 0, y: 0, w: 0.5, h: 0.5 });
  const bottomRight = edgeTarget(1598, 898, 1600, 900);
  assert.deepEqual(bottomRight?.kind === "slot" ? bottomRight.rect : null, { x: 0.5, y: 0.5, w: 0.5, h: 0.5 });
  assert.equal(edgeTarget(800, 450, 1600, 900), null);
});

test("the other slots of a layout are offered for Snap Assist", () => {
  assert.deepEqual(otherSlots(half(false), "halves"), [half(true)]);
  assert.equal(otherSlots({ x: 0, y: 0, w: 0.5, h: 0.5 }, "quarters").length, 3);
  assert.deepEqual(otherSlots({ x: 0.1, y: 0, w: 0.2, h: 1 }, null), []);
});

test("slots become whole pixels that share their edges", () => {
  const bounds = { w: 1001, h: 700 };
  const left = slotPixels({ x: 0, y: 0, w: 1 / 3, h: 1 }, bounds);
  const middle = slotPixels({ x: 1 / 3, y: 0, w: 1 / 3, h: 1 }, bounds);
  const right = slotPixels({ x: 2 / 3, y: 0, w: 1 / 3, h: 1 }, bounds);
  assert.equal(left.x + left.w, middle.x);
  assert.equal(middle.x + middle.w, right.x);
  assert.equal(right.x + right.w, bounds.w);
});

test("moving the line between snapped windows resizes both sides", () => {
  const members = [
    { id: "a", rect: half(false) },
    { id: "b", rect: { x: 0.5, y: 0, w: 0.5, h: 0.5 } },
    { id: "c", rect: { x: 0.5, y: 0.5, w: 0.5, h: 0.5 } },
  ];
  const moved = moveEdge(members, "a", "e", 0.6, { w: 0.1, h: 0.1 }) ?? [];
  assert.equal(moved.length, 3);
  assert.ok(fillsScreen(moved.map((m) => m.rect)));
  assert.equal(moved.find((m) => m.id === "a")?.rect.w, 0.6);
  assert.equal(moved.find((m) => m.id === "b")?.rect.x, 0.6);
  assert.equal(moved.find((m) => m.id === "c")?.rect.x, 0.6);
  // The line between the two on the right moves only those two.
  const split = moveEdge(members, "b", "s", 0.3, { w: 0.1, h: 0.1 });
  assert.equal(split?.find((m) => m.id === "a")?.rect.h, 1);
  assert.equal(split?.find((m) => m.id === "c")?.rect.y, 0.3);
  // Windows keep their smallest size.
  const clamped = moveEdge(members, "a", "e", 0.98, { w: 0.2, h: 0.1 });
  assert.ok(Math.abs((clamped?.find((m) => m.id === "b")?.rect.w ?? 0) - 0.2) < 1e-9);
  // The screen's own border is not a line between windows.
  assert.equal(moveEdge(members, "a", "w", 0.1, { w: 0.1, h: 0.1 }), null);
});

test("when a window leaves, its neighbours grow over its place", () => {
  const filled = fillGap([{ id: "a", rect: half(false) }], half(true));
  assert.deepEqual(filled, [{ id: "a", rect: { x: 0, y: 0, w: 1, h: 1 } }]);
  const quarters = fillGap(
    [
      { id: "a", rect: { x: 0, y: 0, w: 0.5, h: 0.5 } },
      { id: "b", rect: { x: 0, y: 0.5, w: 0.5, h: 0.5 } },
      { id: "c", rect: { x: 0.5, y: 0.5, w: 0.5, h: 0.5 } },
    ],
    { x: 0.5, y: 0, w: 0.5, h: 0.5 },
  );
  assert.ok(fillsScreen(quarters.map((m) => m.rect)));
  // The window beside it grows across (one neighbour on each side: the left one).
  assert.deepEqual(quarters.find((m) => m.id === "a")?.rect, { x: 0, y: 0, w: 1, h: 0.5 });
  // Fewer neighbours win: the half on the left fills the gap of a whole column.
  const column = fillGap(
    [
      { id: "a", rect: half(false) },
      { id: "b", rect: { x: 0.5, y: 0.5, w: 0.5, h: 0.5 } },
    ],
    { x: 0.5, y: 0, w: 0.5, h: 0.5 },
  );
  assert.deepEqual(column.find((m) => m.id === "b")?.rect, half(true));
});

test("slots from a saved session are checked", () => {
  assert.ok(validSlot({ x: 0, y: 0, w: 0.5, h: 1 }));
  assert.ok(!validSlot({ x: 0.8, y: 0, w: 0.5, h: 1 }));
  assert.ok(!validSlot({ x: 0, y: 0, w: 0, h: 1 }));
  assert.ok(!validSlot({ x: "0", y: 0, w: 1, h: 1 }));
  assert.ok(!validSlot(null));
  assert.match(newGroupId(), /^g-[a-z0-9]{10}$/);
});
