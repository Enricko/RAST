import assert from "node:assert/strict";
import test from "node:test";

import {
  DEFAULT_PREFS,
  MAX_FONT_SIZE,
  MIN_FONT_SIZE,
  clampFontSize,
  loadPrefs,
  parsePrefs,
  resolveTerminalTheme,
  savePrefs,
  shortcutFor,
  sizeLabel,
  themeColors,
  TERMINAL_LIGHT_THEME,
} from "../src/apps/terminal/prefs";
import { TERMINAL_THEME } from "../src/apps/applications/terminal";

function key(code: string, mods: { ctrl?: boolean; shift?: boolean; alt?: boolean; meta?: boolean; key?: string; type?: string } = {}) {
  return {
    type: mods.type ?? "keydown",
    ctrlKey: mods.ctrl ?? false,
    metaKey: mods.meta ?? false,
    shiftKey: mods.shift ?? false,
    altKey: mods.alt ?? false,
    code,
    key: mods.key ?? "",
  };
}

test("font size stays readable", () => {
  assert.equal(clampFontSize(2), MIN_FONT_SIZE);
  assert.equal(clampFontSize(99), MAX_FONT_SIZE);
  assert.equal(clampFontSize(14.4), 14);
  assert.equal(clampFontSize(Number.NaN), DEFAULT_PREFS.fontSize);
});

test("stored settings fall back to defaults when missing or odd", () => {
  assert.deepEqual(parsePrefs(null), DEFAULT_PREFS);
  assert.deepEqual(parsePrefs("not json"), DEFAULT_PREFS);
  assert.deepEqual(parsePrefs("42"), DEFAULT_PREFS);
  assert.deepEqual(parsePrefs(JSON.stringify({ fontSize: 40, theme: "neon", cursor: "bar", copyOnSelect: "yes" })), {
    fontSize: MAX_FONT_SIZE,
    theme: DEFAULT_PREFS.theme,
    cursor: "bar",
    copyOnSelect: false,
  });
  assert.deepEqual(parsePrefs(JSON.stringify({ fontSize: 15, theme: "auto", cursor: "underline", copyOnSelect: true })), {
    fontSize: 15,
    theme: "auto",
    cursor: "underline",
    copyOnSelect: true,
  });
});

test("settings round-trip through storage and survive a broken one", () => {
  const data = new Map<string, string>();
  const storage = { getItem: (k: string) => data.get(k) ?? null, setItem: (k: string, v: string) => void data.set(k, v) };
  const prefs = { fontSize: 16, theme: "light" as const, cursor: "bar" as const, copyOnSelect: true };
  savePrefs(storage, prefs);
  assert.deepEqual(loadPrefs(storage), prefs);
  const broken = {
    getItem: () => {
      throw new Error("denied");
    },
    setItem: () => {
      throw new Error("full");
    },
  };
  assert.doesNotThrow(() => savePrefs(broken, prefs));
  assert.deepEqual(loadPrefs(broken), DEFAULT_PREFS);
  assert.deepEqual(loadPrefs(null), DEFAULT_PREFS);
});

test("colours follow the desktop only when set to auto", () => {
  assert.equal(resolveTerminalTheme("auto", "light"), "light");
  assert.equal(resolveTerminalTheme("auto", "dark"), "dark");
  assert.equal(resolveTerminalTheme("dark", "light"), "dark");
  assert.equal(themeColors("light"), TERMINAL_LIGHT_THEME);
  assert.equal(themeColors("dark").background, TERMINAL_THEME.background);
});

test("terminal shortcuts leave plain Ctrl keys to the shell", () => {
  assert.equal(shortcutFor(key("KeyC", { ctrl: true, shift: true })), "copy");
  assert.equal(shortcutFor(key("KeyV", { ctrl: true, shift: true })), "paste");
  assert.equal(shortcutFor(key("KeyA", { ctrl: true, shift: true })), "selectAll");
  assert.equal(shortcutFor(key("Equal", { ctrl: true })), "zoomIn");
  assert.equal(shortcutFor(key("Equal", { ctrl: true, shift: true, key: "+" })), "zoomIn");
  assert.equal(shortcutFor(key("NumpadAdd", { ctrl: true })), "zoomIn");
  assert.equal(shortcutFor(key("Minus", { ctrl: true })), "zoomOut");
  assert.equal(shortcutFor(key("Digit0", { meta: true })), "zoomReset");
  // Plain Ctrl+C is the shell's interrupt, Ctrl+V and Ctrl+A belong to the shell too.
  assert.equal(shortcutFor(key("KeyC", { ctrl: true })), null);
  assert.equal(shortcutFor(key("KeyV", { ctrl: true })), null);
  assert.equal(shortcutFor(key("KeyA", { ctrl: true })), null);
  assert.equal(shortcutFor(key("KeyC", { ctrl: true, shift: true, alt: true })), null);
  assert.equal(shortcutFor(key("KeyC", { shift: true })), null);
  assert.equal(shortcutFor(key("KeyC", { ctrl: true, shift: true, type: "keyup" })), null);
});

test("screen size label", () => {
  assert.equal(sizeLabel(120, 32), "120 × 32");
  assert.equal(sizeLabel(0, 32), "");
});
