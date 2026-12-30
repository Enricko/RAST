// Terminal settings (font size, colours, cursor, copy on select) and its
// keyboard shortcuts. Pure: the app keeps the settings with the account
// (core/prefs.ts), like File Station's view settings.

import { TERMINAL_THEME } from "../applications/terminal";

export type TerminalThemeChoice = "dark" | "light" | "auto";
export type CursorStyle = "block" | "bar" | "underline";

export interface TerminalPrefs {
  fontSize: number;
  theme: TerminalThemeChoice;
  cursor: CursorStyle;
  copyOnSelect: boolean;
}

export const PREFS_KEY = "rast.terminal.prefs";
export const MIN_FONT_SIZE = 9;
export const MAX_FONT_SIZE = 24;
export const DEFAULT_PREFS: TerminalPrefs = { fontSize: 13, theme: "dark", cursor: "block", copyOnSelect: false };

/** Font size kept within what stays readable and fits a window. */
export function clampFontSize(size: number): number {
  if (!Number.isFinite(size)) return DEFAULT_PREFS.fontSize;
  return Math.min(MAX_FONT_SIZE, Math.max(MIN_FONT_SIZE, Math.round(size)));
}

/** Settings read back from storage; anything odd falls back to the default. */
export function parsePrefs(raw: string | null | undefined): TerminalPrefs {
  if (!raw) return { ...DEFAULT_PREFS };
  let value: unknown;
  try {
    value = JSON.parse(raw);
  } catch {
    return { ...DEFAULT_PREFS };
  }
  if (!value || typeof value !== "object") return { ...DEFAULT_PREFS };
  const v = value as Record<string, unknown>;
  return {
    fontSize: typeof v.fontSize === "number" ? clampFontSize(v.fontSize) : DEFAULT_PREFS.fontSize,
    theme: v.theme === "light" || v.theme === "auto" || v.theme === "dark" ? v.theme : DEFAULT_PREFS.theme,
    cursor: v.cursor === "bar" || v.cursor === "underline" || v.cursor === "block" ? v.cursor : DEFAULT_PREFS.cursor,
    copyOnSelect: v.copyOnSelect === true,
  };
}

export function loadPrefs(storage: Pick<Storage, "getItem"> | null): TerminalPrefs {
  try {
    return parsePrefs(storage?.getItem(PREFS_KEY));
  } catch {
    return { ...DEFAULT_PREFS };
  }
}

export function savePrefs(storage: Pick<Storage, "setItem"> | null, prefs: TerminalPrefs): void {
  try {
    storage?.setItem(PREFS_KEY, JSON.stringify(prefs));
  } catch {
    /* storage full or turned off: the settings last until the page closes */
  }
}

/** Light colours for the screen (dark stays the default, like the log viewers). */
export const TERMINAL_LIGHT_THEME = {
  background: "#fbfcfd",
  foreground: "#1f2933",
  cursor: "#1f2933",
  cursorAccent: "#fbfcfd",
  selectionBackground: "#b9d4f1",
  black: "#1f2933",
  red: "#c4323b",
  green: "#2f7d32",
  yellow: "#8a6100",
  blue: "#1f5fbf",
  magenta: "#8a3fb3",
  cyan: "#0f7b80",
  white: "#d9dee4",
  brightBlack: "#6b7785",
  brightRed: "#d9454e",
  brightGreen: "#3c9a40",
  brightYellow: "#a87700",
  brightBlue: "#2f74d6",
  brightMagenta: "#a052cc",
  brightCyan: "#16969c",
  brightWhite: "#f2f4f7",
};

/** Which colours the screen uses: "auto" follows the desktop's theme. */
export function resolveTerminalTheme(choice: TerminalThemeChoice, desktop: "dark" | "light"): "dark" | "light" {
  return choice === "auto" ? desktop : choice;
}

export function themeColors(theme: "dark" | "light"): typeof TERMINAL_LIGHT_THEME {
  return theme === "light" ? TERMINAL_LIGHT_THEME : { ...TERMINAL_LIGHT_THEME, ...TERMINAL_THEME };
}

export type TerminalShortcut = "copy" | "paste" | "selectAll" | "find" | "zoomIn" | "zoomOut" | "zoomReset";

/** Keys the Terminal keeps for itself; everything else goes to the shell
 * (plain Ctrl+C stays an interrupt). Browser-reserved keys such as Ctrl+T
 * and Ctrl+W are left alone: a page cannot take them. */
export function shortcutFor(event: Pick<KeyboardEvent, "type" | "ctrlKey" | "metaKey" | "shiftKey" | "altKey" | "code" | "key">): TerminalShortcut | null {
  if (event.type !== "keydown" || event.altKey) return null;
  const mod = event.ctrlKey || event.metaKey;
  if (!mod) return null;
  // Cmd+F too: the browser's own search does not see the screen.
  if (event.code === "KeyF" && (event.shiftKey || (event.metaKey && !event.ctrlKey))) return "find";
  if (event.shiftKey) {
    if (event.code === "KeyC") return "copy";
    if (event.code === "KeyV") return "paste";
    if (event.code === "KeyA") return "selectAll";
    // Ctrl+Shift+= types "+" on most layouts.
    if (event.code === "Equal" || event.key === "+") return "zoomIn";
    return null;
  }
  if (event.code === "Equal" || event.code === "NumpadAdd") return "zoomIn";
  if (event.code === "Minus" || event.code === "NumpadSubtract") return "zoomOut";
  if (event.code === "Digit0" || event.code === "Numpad0") return "zoomReset";
  return null;
}

/** Status bar text for the screen size: "120 × 32". */
export function sizeLabel(cols: number, rows: number): string {
  return cols > 0 && rows > 0 ? `${cols} × ${rows}` : "";
}
