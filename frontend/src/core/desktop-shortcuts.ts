// Windows & macOS desktop shortcuts for RAST's desktop shell.
//
// `matchDesktopShortcut` is pure (no DOM dependency) so it can be unit tested
// directly; `followKeys` says who gets a key first, the desktop or the app, and
// `bridgeSameOriginIframes` forwards shortcuts from same-origin app frames
// (VS Code, etc.) up to the desktop shell.

import type { Platform } from "./os-key";

export interface ShortcutKeyLike {
  key: string;
  code?: string;
  ctrlKey?: boolean;
  metaKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  repeat?: boolean;
}

export interface ShortcutContext {
  /** Focused inside an input, textarea, select, contenteditable, or terminal. */
  editable: boolean;
  /** Inside a modal, popover, context menu, or start panel. */
  inOverlay: boolean;
  /** True while the Window Switcher or Task View is open. */
  switcherOpen: boolean;
  /** True while focused inside a terminal emulator (.xterm). */
  inTerminal?: boolean;
}

export type DesktopShortcutAction =
  | { kind: "command-palette" }
  | { kind: "switch-next"; holdKey: "Shift" | "Alt" | null }
  | { kind: "switch-prev"; holdKey: "Shift" | "Alt" | null }
  | { kind: "task-view" }
  | { kind: "show-desktop" }
  | { kind: "start-menu" }
  | { kind: "close-window" }
  | { kind: "minimize-window" }
  | { kind: "toggle-maximize" }
  | { kind: "snap-left" }
  | { kind: "snap-right" }
  | { kind: "snap-up" }
  | { kind: "snap-down" }
  | { kind: "snap-top-left" }
  | { kind: "snap-top-right" }
  | { kind: "snap-bottom-left" }
  | { kind: "snap-bottom-right" }
  | { kind: "taskbar-slot"; index: number };

export type CustomizableActionId =
  | "command-palette"
  | "switch-next"
  | "task-view"
  | "show-desktop"
  | "close-window"
  | "minimize-window"
  | "toggle-maximize"
  | "snap-left"
  | "snap-right";

export interface CustomBinding {
  ctrl?: boolean;
  alt?: boolean;
  shift?: boolean;
  meta?: boolean;
  key: string;
  code?: string;
}

export type CustomKeybindings = Partial<Record<CustomizableActionId, CustomBinding>>;

const CUSTOM_BINDINGS_KEY = "rast.desktop.keybindings.v1";

export const CUSTOMIZABLE_ACTIONS: Array<{ id: CustomizableActionId; label: string; defaultHint: string }> = [
  { id: "command-palette", label: "Command Palette (search windows, apps & actions)", defaultHint: "Ctrl+Shift+P / Alt+K" },
  { id: "switch-next", label: "Switch windows", defaultHint: "Alt+Tab / Alt+Q / Shift+Tab" },
  { id: "task-view", label: "Task View / Mission Control", defaultHint: "Ctrl+Alt+Tab" },
  { id: "show-desktop", label: "Show desktop / restore windows", defaultHint: "Alt+D" },
  { id: "snap-left", label: "Snap window left", defaultHint: "Alt+Shift+←" },
  { id: "snap-right", label: "Snap window right", defaultHint: "Alt+Shift+→" },
  { id: "toggle-maximize", label: "Maximize / restore window", defaultHint: "Ctrl+Alt+Enter" },
  { id: "minimize-window", label: "Minimize window", defaultHint: "Alt+M" },
  { id: "close-window", label: "Close window", defaultHint: "Alt+W" },
];

export function loadCustomKeybindings(): CustomKeybindings {
  try {
    const raw = window.localStorage.getItem(CUSTOM_BINDINGS_KEY);
    if (!raw) return {};
    const parsed = JSON.parse(raw) as Record<string, unknown> | null;
    if (!parsed || typeof parsed !== "object") return {};
    const out: CustomKeybindings = {};
    for (const def of CUSTOMIZABLE_ACTIONS) {
      const val = parsed[def.id] as Partial<CustomBinding> | undefined;
      if (val && typeof val === "object" && typeof val.key === "string" && val.key) {
        out[def.id] = {
          ctrl: Boolean(val.ctrl),
          alt: Boolean(val.alt),
          shift: Boolean(val.shift),
          meta: Boolean(val.meta),
          key: val.key,
          code: typeof val.code === "string" ? val.code : undefined,
        };
      }
    }
    return out;
  } catch {
    return {};
  }
}

export function saveCustomKeybindings(bindings: CustomKeybindings): void {
  try {
    window.localStorage.setItem(CUSTOM_BINDINGS_KEY, JSON.stringify(bindings));
  } catch {
    // ignore storage quota errors
  }
}

export function resetCustomKeybindings(): void {
  try {
    window.localStorage.removeItem(CUSTOM_BINDINGS_KEY);
  } catch {
    // ignore
  }
}

export function bindingFromEvent(event: ShortcutKeyLike): CustomBinding | null {
  const k = event.key;
  if (!k || k === "Control" || k === "Alt" || k === "Shift" || k === "Meta") return null;
  if (!event.ctrlKey && !event.altKey && !event.metaKey && !k.startsWith("F")) return null;
  return {
    ctrl: Boolean(event.ctrlKey),
    alt: Boolean(event.altKey),
    shift: Boolean(event.shiftKey),
    meta: Boolean(event.metaKey),
    key: k.length === 1 ? k.toLowerCase() : k,
    code: event.code || undefined,
  };
}

export function formatBinding(b: CustomBinding): string {
  const parts: string[] = [];
  if (b.ctrl) parts.push("Ctrl");
  if (b.alt) parts.push("Alt");
  if (b.shift) parts.push("Shift");
  if (b.meta) parts.push("Meta");
  const keyLabel = b.key === " " ? "Space" : b.key.length === 1 ? b.key.toUpperCase() : b.key.replace(/^Arrow/, "");
  parts.push(keyLabel);
  return parts.join("+");
}

function matchesCustom(event: ShortcutKeyLike, b: CustomBinding): boolean {
  if (Boolean(event.ctrlKey) !== Boolean(b.ctrl)) return false;
  if (Boolean(event.altKey) !== Boolean(b.alt)) return false;
  if (Boolean(event.shiftKey) !== Boolean(b.shift)) return false;
  if (Boolean(event.metaKey) !== Boolean(b.meta)) return false;
  if (b.code && event.code && event.code === b.code) return true;
  const evKey = event.key.length === 1 ? event.key.toLowerCase() : event.key;
  const bKey = b.key.length === 1 ? b.key.toLowerCase() : b.key;
  return evKey === bKey;
}

function actionForCustom(id: CustomizableActionId, b: CustomBinding): DesktopShortcutAction {
  if (id === "switch-next") {
    return { kind: "switch-next", holdKey: b.alt ? "Alt" : b.shift ? "Shift" : null };
  }
  return { kind: id };
}

/**
 * Match a Windows / macOS desktop keyboard shortcut.
 *
 * Browser-safe aliases are supported alongside native Windows & macOS chords
 * (which also work directly in Full Screen via Keyboard Lock):
 * - Window switcher: Shift+Tab (outside forms/menus/terminals), Alt+Tab /
 *   Alt+Shift+Tab, Alt+` / Alt+Shift+` (macOS ⌘` style), Alt+Q / Alt+Shift+Q
 * - Task View / Mission Control: Ctrl+Alt+Tab, Win/Meta+Tab, Ctrl+↑
 * - Show Desktop: Alt+D, Win/Meta+D, Win/Meta+M
 * - Snapping: Win/Meta+Arrow, Alt+Shift+Arrow, Ctrl+Alt+Arrow, Ctrl+Alt+U/I/J/K/Enter
 * - Window actions: Alt+W / Alt+F4 (close), Alt+M (minimize),
 *   Alt+1..9 / Win+1..9 (taskbar apps), Alt+Space (Start / Spotlight)
 */
export function matchDesktopShortcut(
  event: ShortcutKeyLike,
  _platform: Platform,
  ctx: ShortcutContext,
  customBindings?: CustomKeybindings,
): DesktopShortcutAction | null {
  if (customBindings) {
    for (const def of CUSTOMIZABLE_ACTIONS) {
      const b = customBindings[def.id];
      if (b && matchesCustom(event, b)) {
        if (event.repeat && def.id !== "switch-next") return null;
        return actionForCustom(def.id, b);
      }
    }
  }

  const ctrl = Boolean(event.ctrlKey);
  const meta = Boolean(event.metaKey);
  const alt = Boolean(event.altKey);
  const shift = Boolean(event.shiftKey);
  const key = event.key;
  const lower = key.length === 1 ? key.toLowerCase() : key;
  const code = event.code ?? "";
  const inInput = ctx.editable || Boolean(ctx.inTerminal);

  // --- Global Desktop Command Palette (Windows-safe & macOS-safe) ----------
  // Ctrl+Shift+P or Alt+K works in every browser on Windows & macOS.
  if (!event.repeat) {
    if ((ctrl || meta) && shift && !alt && (code === "KeyP" || lower === "p") && !ctx.inTerminal) {
      return { kind: "command-palette" };
    }
    if (alt && !ctrl && !meta && !shift && (code === "KeyK" || lower === "k") && !ctx.inTerminal) {
      return { kind: "command-palette" };
    }
  }

  // --- Window Switcher & Task View -----------------------------------------
  // Ctrl+Alt+Tab or Win/Meta+Tab -> sticky Task View / Mission Control.
  if (key === "Tab" && ((ctrl && alt && !meta) || (meta && !ctrl && !alt && !shift))) {
    if (event.repeat) return null;
    return { kind: "task-view" };
  }

  // Alt+Tab / Alt+Shift+Tab -> classic Windows window switcher.
  if (key === "Tab" && alt && !ctrl && !meta) {
    return { kind: shift ? "switch-prev" : "switch-next", holdKey: "Alt" };
  }

  // Alt+` / Alt+Shift+` (macOS ⌘` style) and Alt+Q / Alt+Shift+Q -> browser-safe switchers.
  if (
    ((code === "Backquote" || key === "`" || key === "~") ||
      (!ctx.inTerminal && (code === "KeyQ" || lower === "q"))) &&
    alt &&
    !ctrl &&
    !meta
  ) {
    return { kind: shift ? "switch-prev" : "switch-next", holdKey: "Alt" };
  }

  // Shift+Tab -> Windows-style window switcher when not editing text / inside a menu / terminal.
  if (key === "Tab" && shift && !ctrl && !alt && !meta) {
    if (ctx.switcherOpen) {
      return { kind: "switch-next", holdKey: "Shift" };
    }
    if (!inInput && !ctx.inOverlay) {
      return { kind: "switch-next", holdKey: "Shift" };
    }
    return null;
  }

  // macOS Mission Control: Ctrl+ArrowUp (when not typing or in terminal).
  if (key === "ArrowUp" && ctrl && !alt && !meta && !shift && !inInput && !ctx.inOverlay) {
    if (event.repeat) return null;
    return { kind: "task-view" };
  }

  // Remaining shortcuts do not fire on key repeat.
  if (event.repeat) return null;

  // --- Start / Spotlight ---------------------------------------------------
  if (code === "Space" && alt && !ctrl && !meta && !shift && !ctx.inTerminal) {
    return { kind: "start-menu" };
  }

  // --- Show Desktop (Win+D / Win+M / Alt+D) --------------------------------
  if (
    (code === "KeyD" || lower === "d") &&
    ((alt && !ctrl && !meta && !shift) || (meta && !ctrl && !alt && !shift && !inInput))
  ) {
    if (!ctx.inTerminal || meta) return { kind: "show-desktop" };
  }
  if ((code === "KeyM" || lower === "m") && meta && !ctrl && !alt && !shift && !inInput) {
    return { kind: "show-desktop" };
  }

  // --- Close & Minimize Window ---------------------------------------------
  if (key === "F4" && alt && !ctrl && !meta && !shift) {
    return { kind: "close-window" };
  }
  if ((code === "KeyW" || lower === "w") && alt && !meta && !shift && !ctx.inTerminal) {
    return { kind: "close-window" };
  }
  if ((code === "KeyM" || lower === "m") && alt && !meta && !shift && !ctx.inTerminal) {
    return { kind: "minimize-window" };
  }

  // --- Window Snapping (Alt+Shift+Arrow, Ctrl+Alt+Arrow, Win/Meta+Arrow) ---
  const snapMod =
    (alt && shift && !ctrl && !meta) ||
    (ctrl && alt && !meta && !shift) ||
    (meta && !ctrl && !alt && !shift && !inInput);
  if (snapMod) {
    if (key === "ArrowLeft") return { kind: "snap-left" };
    if (key === "ArrowRight") return { kind: "snap-right" };
    if (key === "ArrowUp") return { kind: "snap-up" };
    if (key === "ArrowDown") return { kind: "snap-down" };
  }

  // macOS Rectangle / PowerToys quadrant & maximize chords (Ctrl+Alt+U/I/J/K/Enter).
  if (ctrl && alt && !meta && !shift) {
    if (code === "KeyU" || lower === "u") return { kind: "snap-top-left" };
    if (code === "KeyI" || lower === "i") return { kind: "snap-top-right" };
    if (code === "KeyJ" || lower === "j") return { kind: "snap-bottom-left" };
    if (code === "KeyK" || lower === "k") return { kind: "snap-bottom-right" };
    if (key === "Enter") return { kind: "toggle-maximize" };
  }

  // --- Taskbar quick launch / focus: Alt+1..9 and Win+1..9 -----------------
  const taskbarMod = (alt && !ctrl && !meta && !shift && !ctx.inTerminal) || (meta && !ctrl && !alt && !shift && !inInput);
  if (taskbarMod) {
    const match = /^Digit([1-9])$/.exec(code);
    const digit = match ? Number(match[1]) : /^[1-9]$/.test(key) ? Number(key) : 0;
    if (digit >= 1 && digit <= 9) {
      return { kind: "taskbar-slot", index: digit - 1 };
    }
  }

  return null;
}

/**
 * Text is typed here: a form's field, an editable element, or the text area
 * of an editor that uses an `EditContext` (Monaco in Chrome).
 */
export function isTextField(target: EventTarget | null): boolean {
  const el = target as (Element & { editContext?: unknown }) | null;
  if (typeof el?.closest !== "function") return false;
  return Boolean(el.editContext || el.closest("input, textarea, select, [contenteditable='true'], [role='textbox']"));
}

export function isInTerminal(target: EventTarget | null): boolean {
  const el = target as Element | null;
  return typeof el?.closest === "function" && Boolean(el.closest(".xterm, .terminal-stage"));
}

/** The mark of a window's content with keys of its own. */
const OWN_KEYS = '[data-keys="own"]';

/**
 * Whether an app goes first for a key: its window's content has the mark
 * above (an editor with a command palette of its own). With nothing focused,
 * or a window's frame (a click on its title bar), the key belongs to the
 * window in front. A terminal in such a window keeps every terminal's rules.
 */
function appGoesFirst(target: EventTarget | null): boolean {
  if (!(target instanceof Element) || isInTerminal(target)) return false;
  if (target.closest(OWN_KEYS)) return true;
  const frame =
    target === document.body ? document.querySelector(".window.is-focused") : target.matches(".window") ? target : null;
  return Boolean(frame?.querySelector(OWN_KEYS));
}

/**
 * Give the desktop its keys. It hears of them before the page does, so that
 * a terminal or a frame cannot swallow them, except where an app goes first:
 * there it takes what the app leaves (a key the app neither stopped nor
 * prevented). `waiting`: the desktop itself waits for a key, with its window
 * switcher or a menu open. Returns the function that stops it.
 */
export function followKeys(
  page: Window,
  take: (event: KeyboardEvent) => void,
  waiting: () => boolean,
): () => void {
  let asked: KeyboardEvent | null = null;
  const before = (event: KeyboardEvent): void => {
    asked = !waiting() && appGoesFirst(event.target) ? event : null;
    if (!asked) take(event);
  };
  const after = (event: KeyboardEvent): void => {
    const left = asked === event && !event.defaultPrevented;
    asked = null;
    if (left) take(event);
  };
  page.addEventListener("keydown", before, true);
  page.addEventListener("keydown", after);
  return () => {
    page.removeEventListener("keydown", before, true);
    page.removeEventListener("keydown", after);
  };
}

/**
 * Bridge keyboard shortcuts from same-origin app iframes (VS Code `/code/`,
 * phpMyAdmin, local web apps) up to RAST's desktop shell so `Shift+Tab`,
 * `Alt+Tab`, `Alt+` `, and snapping keep working seamlessly while focused
 * inside embedded apps.
 */
export function bridgeSameOriginIframes(
  container: HTMLElement,
  handlers: {
    onKeyDown: (event: KeyboardEvent) => void;
    onKeyUp: (event: KeyboardEvent) => void;
  },
): () => void {
  const attached = new WeakMap<HTMLIFrameElement, () => void>();

  const attachFrame = (frame: HTMLIFrameElement): void => {
    attached.get(frame)?.();
    let win: Window | null = null;
    try {
      win = frame.contentWindow;
      // Access document to confirm same-origin (throws SecurityError if cross-origin).
      if (!win || !win.document) return;
    } catch {
      return;
    }
    const w = win;
    w.addEventListener("keydown", handlers.onKeyDown, true);
    w.addEventListener("keyup", handlers.onKeyUp, true);
    attached.set(frame, () => {
      try {
        w.removeEventListener("keydown", handlers.onKeyDown, true);
        w.removeEventListener("keyup", handlers.onKeyUp, true);
      } catch {
        /* frame navigated away */
      }
    });
  };

  const watchFrame = (frame: HTMLIFrameElement): void => {
    const onLoad = (): void => attachFrame(frame);
    frame.addEventListener("load", onLoad);
    attachFrame(frame);
    const prevCleanup = attached.get(frame);
    attached.set(frame, () => {
      frame.removeEventListener("load", onLoad);
      prevCleanup?.();
    });
  };

  const scan = (root: ParentNode): void => {
    root.querySelectorAll<HTMLIFrameElement>("iframe").forEach(watchFrame);
  };

  scan(container);
  const observer = new MutationObserver((records) => {
    for (const rec of records) {
      rec.addedNodes.forEach((node) => {
        if (node instanceof HTMLIFrameElement) watchFrame(node);
        else if (node instanceof Element) scan(node);
      });
      rec.removedNodes.forEach((node) => {
        if (node instanceof HTMLIFrameElement) {
          attached.get(node)?.();
          attached.delete(node);
        }
      });
    }
  });
  observer.observe(container, { childList: true, subtree: true });

  return () => {
    observer.disconnect();
    container.querySelectorAll<HTMLIFrameElement>("iframe").forEach((f) => {
      attached.get(f)?.();
      attached.delete(f);
    });
  };
}
