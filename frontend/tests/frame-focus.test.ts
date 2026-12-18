import assert from "node:assert/strict";
import test from "node:test";

import { FRAME_FOCUS_POLL_MS, followFrameFocus, type FocusPage } from "../src/core/frame-focus";

/** A page whose events, timers and active element the test drives. */
function fakePage() {
  const listeners = { blur: new Set<() => void>(), focus: new Set<() => void>() };
  const intervals = new Map<number, () => void>();
  const timeouts: Array<() => void> = [];
  let next = 1;
  let active: unknown = "body";
  const page: FocusPage = {
    addEventListener: (type, listener) => listeners[type].add(listener),
    removeEventListener: (type, listener) => listeners[type].delete(listener),
    setInterval: (handler, ms) => {
      assert.equal(ms, FRAME_FOCUS_POLL_MS);
      intervals.set(next, handler);
      return next++;
    },
    clearInterval: (id) => intervals.delete(id),
    setTimeout: (handler) => {
      timeouts.push(handler);
      return next++;
    },
    activeElement: () => active,
  };
  return {
    page,
    intervals,
    listeners,
    /** The page loses the focus to `element` (a click inside a frame). */
    blurTo(element: unknown) {
      active = element;
      for (const listener of listeners.blur) listener();
      for (const handler of timeouts.splice(0)) handler();
    },
    /** The focus goes on to `element` with no event on the page. */
    moveTo(element: unknown) {
      active = element;
      for (const handler of intervals.values()) handler();
    },
    /** A click on the page's own content. */
    focusPage() {
      active = "body";
      for (const listener of listeners.focus) listener();
    },
  };
}

const frameOf = (active: unknown): string | null =>
  typeof active === "string" && active.startsWith("frame:") ? active : null;

test("a click inside a frame says which frame, once", () => {
  const page = fakePage();
  const seen: string[] = [];
  const stop = followFrameFocus(page.page, frameOf, (frame) => seen.push(frame));

  page.blurTo("frame:vscode");
  assert.deepEqual(seen, ["frame:vscode"]);
  // Looking again while it keeps the focus says nothing more.
  page.moveTo("frame:vscode");
  assert.deepEqual(seen, ["frame:vscode"]);

  // From one frame straight into another: no event on the page.
  page.moveTo("frame:phone");
  assert.deepEqual(seen, ["frame:vscode", "frame:phone"]);

  // A click on another window's own content, then back into the first
  // frame: it counts again.
  page.focusPage();
  assert.equal(page.intervals.size, 0, "no looking while the page has the focus");
  page.blurTo("frame:vscode");
  assert.deepEqual(seen, ["frame:vscode", "frame:phone", "frame:vscode"]);

  // Another program took the focus: nothing to say.
  page.focusPage();
  page.blurTo("body");
  assert.equal(seen.length, 3);
  // From that program straight into a frame.
  page.moveTo("frame:phone");
  assert.deepEqual(seen.at(-1), "frame:phone");

  stop();
  assert.equal(page.intervals.size, 0);
  assert.equal(page.listeners.blur.size + page.listeners.focus.size, 0);
});
