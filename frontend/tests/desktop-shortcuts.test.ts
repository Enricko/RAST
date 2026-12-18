import assert from "node:assert/strict";
import test from "node:test";

import { bindingFromEvent, formatBinding, matchDesktopShortcut, type ShortcutContext } from "../src/core/desktop-shortcuts";

const DESKTOP: ShortcutContext = { editable: false, inOverlay: false, switcherOpen: false };
const TYPING: ShortcutContext = { editable: true, inOverlay: false, switcherOpen: false };
const OVERLAY: ShortcutContext = { editable: false, inOverlay: true, switcherOpen: false };
const TERMINAL: ShortcutContext = { editable: false, inOverlay: false, switcherOpen: false, inTerminal: true };
const SWITCHING: ShortcutContext = { editable: true, inOverlay: true, switcherOpen: true };

test("Shift+Tab switches windows on desktop and stays normal in forms, menus and terminals", () => {
  assert.deepEqual(
    matchDesktopShortcut({ key: "Tab", shiftKey: true }, "windows", DESKTOP),
    { kind: "switch-next", holdKey: "Shift" },
  );
  assert.equal(matchDesktopShortcut({ key: "Tab", shiftKey: true }, "windows", TYPING), null);
  assert.equal(matchDesktopShortcut({ key: "Tab", shiftKey: true }, "windows", OVERLAY), null);
  assert.equal(matchDesktopShortcut({ key: "Tab", shiftKey: true }, "windows", TERMINAL), null);
  assert.deepEqual(
    matchDesktopShortcut({ key: "Tab", shiftKey: true }, "windows", SWITCHING),
    { kind: "switch-next", holdKey: "Shift" },
  );
});

test("Windows and macOS window switcher, Task View, snapping and taskbar shortcuts", () => {
  assert.deepEqual(
    matchDesktopShortcut({ key: "Tab", altKey: true }, "windows", TYPING),
    { kind: "switch-next", holdKey: "Alt" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "Tab", altKey: true, shiftKey: true }, "windows", TYPING),
    { kind: "switch-prev", holdKey: "Alt" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "`", code: "Backquote", altKey: true }, "mac", TYPING),
    { kind: "switch-next", holdKey: "Alt" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "q", code: "KeyQ", altKey: true }, "windows", TYPING),
    { kind: "switch-next", holdKey: "Alt" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "m", code: "KeyM", metaKey: true }, "windows", DESKTOP),
    { kind: "show-desktop" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "2", code: "Digit2", metaKey: true }, "windows", DESKTOP),
    { kind: "taskbar-slot", index: 1 },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "Tab", ctrlKey: true, altKey: true }, "windows", DESKTOP),
    { kind: "task-view" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "ArrowUp", ctrlKey: true }, "mac", DESKTOP),
    { kind: "task-view" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "d", code: "KeyD", altKey: true }, "windows", DESKTOP),
    { kind: "show-desktop" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "w", code: "KeyW", altKey: true }, "mac", DESKTOP),
    { kind: "close-window" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "F4", altKey: true }, "windows", DESKTOP),
    { kind: "close-window" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "m", code: "KeyM", altKey: true }, "mac", DESKTOP),
    { kind: "minimize-window" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "ArrowLeft", altKey: true, shiftKey: true }, "windows", DESKTOP),
    { kind: "snap-left" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "ArrowRight", ctrlKey: true, altKey: true }, "mac", DESKTOP),
    { kind: "snap-right" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "ArrowUp", metaKey: true }, "windows", DESKTOP),
    { kind: "snap-up" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "ArrowDown", metaKey: true }, "windows", DESKTOP),
    { kind: "snap-down" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "u", code: "KeyU", ctrlKey: true, altKey: true }, "mac", DESKTOP),
    { kind: "snap-top-left" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "Enter", ctrlKey: true, altKey: true }, "mac", DESKTOP),
    { kind: "toggle-maximize" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "3", code: "Digit3", altKey: true }, "windows", DESKTOP),
    { kind: "taskbar-slot", index: 2 },
  );
  // Terminal keeps Alt+1..9 and Alt+W for tmux/readline.
  assert.equal(matchDesktopShortcut({ key: "1", code: "Digit1", altKey: true }, "windows", TERMINAL), null);
  assert.equal(matchDesktopShortcut({ key: "w", code: "KeyW", altKey: true }, "windows", TERMINAL), null);
});

test("Global Command Palette shortcuts and custom keybindings work on Windows and macOS", () => {
  assert.deepEqual(
    matchDesktopShortcut({ key: "P", code: "KeyP", ctrlKey: true, shiftKey: true }, "windows", TYPING),
    { kind: "command-palette" },
  );
  assert.deepEqual(
    matchDesktopShortcut({ key: "k", code: "KeyK", altKey: true }, "windows", DESKTOP),
    { kind: "command-palette" },
  );
  assert.equal(matchDesktopShortcut({ key: "k", code: "KeyK", altKey: true }, "windows", TERMINAL), null);

  const custom = bindingFromEvent({ key: "j", code: "KeyJ", ctrlKey: true, altKey: true });
  assert.ok(custom);
  assert.equal(formatBinding(custom), "Ctrl+Alt+J");
  assert.deepEqual(
    matchDesktopShortcut({ key: "j", code: "KeyJ", ctrlKey: true, altKey: true }, "windows", DESKTOP, {
      "command-palette": custom,
    }),
    { kind: "command-palette" },
  );
});
