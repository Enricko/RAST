// Taskbar ordering: pinned applications keep their slots when opened.
import { test } from "node:test";
import assert from "node:assert/strict";
import { dropIndex, fitTaskbar, moveTo, orderRunning, taskbarSlots, type TaskbarSlot, type TaskbarWindow } from "../src/shell/taskbar-order";

const PINS = ["files", "monitor", "controlpanel"];
const allowed = () => true;
const label = (slots: Array<TaskbarSlot<TaskbarWindow>>) =>
  slots.map((slot) => (slot.kind === "launcher" ? `pin:${slot.appId}` : `win:${slot.win.id}`));

test("opening a pinned application keeps its button in place", () => {
  assert.deepEqual(label(taskbarSlots(PINS, [], allowed)), ["pin:files", "pin:monitor", "pin:controlpanel"]);
  // Control Panel opened: it stays third (it used to jump behind the others).
  assert.deepEqual(label(taskbarSlots(PINS, [{ id: "w1", appId: "controlpanel" }], allowed)), [
    "pin:files",
    "pin:monitor",
    "win:w1",
  ]);
  // File Station opened: it stays first.
  assert.deepEqual(label(taskbarSlots(PINS, [{ id: "w2", appId: "files" }], allowed)), [
    "win:w2",
    "pin:monitor",
    "pin:controlpanel",
  ]);
});

test("a pinned application's windows share its slot; unpinned windows follow in opening order", () => {
  const windows = [
    { id: "a", appId: "logs" },
    { id: "b", appId: "files" },
    { id: "c", appId: "applications" },
    { id: "d", appId: "files" },
  ];
  const slots = taskbarSlots(["files", "monitor"], windows, allowed);
  assert.deepEqual(label(slots), ["win:b", "win:d", "pin:monitor", "win:a", "win:c"]);
  assert.deepEqual(
    slots.flatMap((slot) => (slot.kind === "window" ? [slot.pinned] : [])),
    [true, true, false, false],
  );
});

test("pins the account cannot open show no launcher; nothing pinned lists windows only", () => {
  const noMonitor = (appId: string) => appId !== "monitor";
  assert.deepEqual(label(taskbarSlots(PINS, [], noMonitor)), ["pin:files", "pin:controlpanel"]);
  assert.deepEqual(label(taskbarSlots([], [{ id: "x", appId: "files" }, { id: "y", appId: "logs" }], allowed)), [
    "win:x",
    "win:y",
  ]);
  // A repeated pin is placed once.
  assert.deepEqual(label(taskbarSlots(["files", "files"], [], allowed)), ["pin:files"]);
});

test("running windows follow the order they were dragged into", () => {
  const windows = [
    { id: "a", appId: "logs" },
    { id: "b", appId: "files" },
    { id: "c", appId: "applications" },
    { id: "d", appId: "backup" },
  ];
  assert.deepEqual(label(taskbarSlots(["files"], windows, allowed, ["d", "a"])), ["win:b", "win:d", "win:a", "win:c"]);
  // Ids of closed windows are ignored; new windows go last.
  assert.deepEqual(label(taskbarSlots([], windows, allowed, ["gone", "c"])), ["win:c", "win:a", "win:b", "win:d"]);
});

test("moving a button and finding where it lands", () => {
  assert.deepEqual(moveTo(["files", "monitor", "controlpanel"], "files", 2), ["monitor", "controlpanel", "files"]);
  assert.deepEqual(moveTo(["files", "monitor", "controlpanel"], "controlpanel", 0), ["controlpanel", "files", "monitor"]);
  assert.deepEqual(moveTo(["files", "monitor"], "logs", 0), ["files", "monitor"], "an unknown item changes nothing");
  assert.deepEqual(moveTo(["files", "monitor"], "files", 9), ["monitor", "files"], "clamped to the end");
  // Centres of the other buttons: 20, 60, 100.
  assert.equal(dropIndex([20, 60, 100], 5), 0);
  assert.equal(dropIndex([20, 60, 100], 61), 2);
  assert.equal(dropIndex([20, 60, 100], 140), 3);
  assert.equal(orderRunning([{ id: "x", appId: "a" }], []).length, 1);
});

test("the taskbar gives up only what its app buttons need", () => {
  // Widths: the strip's buttons with and without names, and the room next to
  // a tray with and without its date and name.
  const fit = (named: number, icons: number, room: number, roomTight: number) =>
    fitTaskbar(({ tight, compact }) => (compact ? icons : named) > (tight ? roomTight : room));
  assert.deepEqual(fit(500, 200, 600, 700), { tight: false, compact: false, scrollable: false });
  // The tray's date and name go before the app names do.
  assert.deepEqual(fit(650, 200, 600, 700), { tight: true, compact: false, scrollable: false });
  // Where that is not enough, icon-only buttons leave the tray whole.
  assert.deepEqual(fit(900, 200, 600, 700), { tight: false, compact: true, scrollable: false });
  assert.deepEqual(fit(900, 650, 600, 700), { tight: true, compact: true, scrollable: false });
  // A phone with more apps than fit: the strip scrolls.
  assert.deepEqual(fit(900, 284, 174, 174), { tight: true, compact: true, scrollable: true });
});
