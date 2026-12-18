// Full screen: the keyboard shortcut and its hint.
import assert from "node:assert/strict";
import test from "node:test";
import { EDITING_KEYS, LOCKED_KEYS, fullscreenShortcutLabel, isFullscreenShortcut } from "../src/core/fullscreen";

test("Ctrl+Shift+F (⌘⇧F on a Mac) toggles full screen", () => {
  assert.equal(isFullscreenShortcut({ key: "F", code: "KeyF", ctrlKey: true, shiftKey: true }, "windows"), true);
  assert.equal(isFullscreenShortcut({ key: "F", code: "KeyF", ctrlKey: true, shiftKey: true }, "other"), true);
  assert.equal(isFullscreenShortcut({ key: "F", code: "KeyF", metaKey: true, shiftKey: true }, "mac"), true);
  // Other layouts: the key, whatever its position.
  assert.equal(isFullscreenShortcut({ key: "f", code: "KeyU", ctrlKey: true, shiftKey: true }, "other"), true);
  assert.equal(isFullscreenShortcut({ key: "f", code: "KeyF", ctrlKey: true }, "windows"), false);
  assert.equal(isFullscreenShortcut({ key: "F", code: "KeyF", ctrlKey: true, shiftKey: true, altKey: true }, "windows"), false);
  assert.equal(isFullscreenShortcut({ key: "F", code: "KeyF", ctrlKey: true, shiftKey: true, repeat: true }, "windows"), false);
  assert.equal(isFullscreenShortcut({ key: "F", code: "KeyF", metaKey: true, shiftKey: true }, "windows"), false);
  assert.equal(fullscreenShortcutLabel("mac"), "⌘⇧F");
  assert.equal(fullscreenShortcutLabel("windows"), "Ctrl+Shift+F");
});

test("full screen locks the system shortcuts' keys, never copy and paste's", () => {
  for (const code of ["Tab", "Escape", "MetaLeft", "MetaRight", "KeyW", "KeyQ", "KeyT", "KeyN", "KeyD", "F4", "F5", "ArrowLeft", "Digit1"]) {
    assert.ok(LOCKED_KEYS.includes(code), code);
  }
  // ⌘C/⌘V/⌘X/⌘A/⌘Z run from a Mac browser's Edit menu, which a locked key never reaches.
  for (const code of ["KeyC", "KeyV", "KeyX", "KeyA", "KeyZ", "Insert"]) assert.ok(!LOCKED_KEYS.includes(code), code);
  assert.deepEqual([...EDITING_KEYS].sort(), ["KeyA", "KeyC", "KeyV", "KeyX", "KeyZ"]);
  assert.equal(new Set(LOCKED_KEYS).size, LOCKED_KEYS.length);
});
