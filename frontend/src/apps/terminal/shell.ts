// One shell of the Terminal app: xterm.js over a WebSocket to
// /api/terminal/ws. The shell lives on the server (src/terminal): closing the
// window or losing the network only detaches, and the view reattaches by the
// shell's id, getting its recent output first.

import type { AppContext } from "../../core/app";
import { h } from "../../core/dom";
import { detectPlatform } from "../../core/os-key";
import { followTerminalLinks } from "../../core/terminal-links";
import { TerminalCopies } from "../../core/terminal-copy";
import { CTRL_V, pasteKey, TerminalPaste } from "../../core/terminal-paste";
import { copyText, errorMessage } from "../../core/ui";
import { findAll, nearest, step, type Match } from "./find";
import { shortcutFor, themeColors, type TerminalPrefs, type TerminalShortcut } from "./prefs";

export interface ShellInfo {
  id: string;
  number: number;
  createdAt: number;
  attached: boolean;
  program: string;
}

export type ShellMessage =
  | { type: "ready"; session: ShellInfo; created: boolean }
  | { type: "exit"; code: number | null }
  | { type: "detached" }
  /** The shell's size: this page's own (`mine`), or that of another one somebody types in. */
  | { type: "size"; cols: number; rows: number; mine: boolean }
  | { type: "error"; message: string };

export type ShellPhase = "loading" | "connecting" | "ready" | "reconnecting" | "detached" | "ended" | "failed";

/** What the account badge says about a sandbox (its limits). */
export function sandboxSummary(limits?: { memoryMb?: number; cpus?: string; network?: boolean }): string {
  const parts = ["Your own sandbox: only your home folder"];
  if (limits?.network === false) parts.push("no network");
  if (limits?.memoryMb) parts.push(`${limits.memoryMb >= 1024 ? `${limits.memoryMb / 1024} GB` : `${limits.memoryMb} MB`} memory`);
  if (limits?.cpus) parts.push(`${limits.cpus} CPU${limits.cpus === "1" ? "" : "s"}`);
  return parts.join(", ");
}

/** WebSocket address of the Terminal, on the page's own host. */
export function shellSocketUrl(location: Pick<Location, "protocol" | "host">): string {
  return `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/api/terminal/ws`;
}

function asShellInfo(value: unknown): ShellInfo | null {
  if (!value || typeof value !== "object") return null;
  const v = value as Record<string, unknown>;
  if (typeof v.id !== "string" || !/^[0-9a-f]{16}$/.test(v.id)) return null;
  return {
    id: v.id,
    number: typeof v.number === "number" && v.number > 0 ? v.number : 1,
    createdAt: typeof v.createdAt === "number" ? v.createdAt : 0,
    attached: v.attached === true,
    program: typeof v.program === "string" ? v.program.slice(0, 32) : "",
  };
}

/** Parse a text message from the server; anything unexpected is ignored. */
export function parseShellMessage(text: string): ShellMessage | null {
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return null;
  }
  if (!value || typeof value !== "object") return null;
  const m = value as Record<string, unknown>;
  switch (m.type) {
    case "ready": {
      const session = asShellInfo(m.session);
      return session ? { type: "ready", session, created: m.created === true } : null;
    }
    case "exit":
      return { type: "exit", code: typeof m.code === "number" ? m.code : null };
    case "detached":
      return { type: "detached" };
    case "size": {
      const whole = (n: unknown): n is number => typeof n === "number" && Number.isInteger(n) && n >= 2 && n <= 500;
      return whole(m.cols) && whole(m.rows) ? { type: "size", cols: m.cols, rows: m.rows, mine: m.mine !== false } : null;
    }
    case "error":
      return { type: "error", message: typeof m.message === "string" && m.message ? m.message : "The terminal is not available." };
    default:
      return null;
  }
}

/** Sessions the server listed (`GET /api/terminal`), valid ones only. */
export function parseShellList(value: unknown): ShellInfo[] {
  if (!Array.isArray(value)) return [];
  return value.map(asShellInfo).filter((s): s is ShellInfo => s !== null);
}

/** Wait before reconnect attempt `attempt` (0-based): 1 s, 2 s, 4 s … 15 s. It never gives up: the shell runs on. */
export function reconnectDelay(attempt: number): number {
  return Math.min(15_000, 1000 * 2 ** Math.max(0, attempt));
}

/** After this many attempts (about half a minute) it says that the server is away. */
export const AWAY_AFTER = 5;

/** What the key row types; the arrows depend on what the program asked for. */
export type ScreenKey = "escape" | "tab" | "up" | "down" | "left" | "right" | "pageUp" | "pageDown";

export function keySequence(key: ScreenKey, applicationCursor: boolean): string {
  const arrow = applicationCursor ? "\x1bO" : "\x1b[";
  return { escape: "\x1b", tab: "\t", up: `${arrow}A`, down: `${arrow}B`, right: `${arrow}C`, left: `${arrow}D`, pageUp: "\x1b[5~", pageDown: "\x1b[6~" }[key];
}

/** What Ctrl makes of a typed character: Ctrl+C is 0x03. Others stay as they are. */
export function withCtrl(data: string): string {
  if (data === " ") return "\0";
  const code = data.length === 1 ? data.toUpperCase().charCodeAt(0) : 0;
  return code >= 64 && code <= 95 ? String.fromCharCode(code & 31) : data;
}

const SHELLS = new Set(["bash", "sh", "dash", "zsh", "fish", "ksh", "tcsh", "csh", "-bash", "-sh", "-zsh"]);

/**
 * The font that shows `shared` (columns and rows of the page somebody types
 * at) in a window with room for `own` at `font` pixels: smaller when it takes
 * more room, never larger.
 */
export function sharedFont(font: number, own: { cols: number; rows: number }, shared: { cols: number; rows: number }): number {
  const scale = Math.min(1, own.cols / shared.cols, own.rows / shared.rows);
  return Math.max(4, Math.floor(font * scale * 10) / 10);
}

/**
 * What a terminal says by itself, in answer to a program's question (what it
 * is, where the cursor is, its colors) or because it got the focus.
 */
export function saysByItself(data: string): boolean {
  // eslint-disable-next-line no-control-regex
  return /^(?:\x1b\[[?>]?[\d;]*[cn]|\x1b\[\d+;\d+R|\x1b\[\?[\d;]+(?:\$y|u)|\x1b\[[IO]|\x1b[P\]_][^\x07\x1b]*(?:\x07|\x1b\\))+$/.test(data);
}

/** Whether a program other than the shell itself is in the foreground. */
export function isBusy(program: string): boolean {
  return Boolean(program) && !SHELLS.has(program);
}

/** Tab label: "1" or the name it was given, and "2 · htop" while a program runs. */
export function tabLabel(info: Pick<ShellInfo, "number" | "program">, name = ""): string {
  const label = name || String(info.number);
  return isBusy(info.program) ? `${label} · ${info.program}` : label;
}

/** Names given to shells, by the shell's id: only what can be one. */
export function parseNames(value: unknown): Record<string, string> {
  const names: Record<string, string> = {};
  if (!value || typeof value !== "object") return names;
  for (const [id, name] of Object.entries(value)) {
    if (/^[0-9a-f]{16}$/.test(id) && typeof name === "string" && name.trim()) names[id] = name.trim().slice(0, 40);
  }
  return names;
}

/** What a Terminal window keeps, for a reload and for the account's other pages. */
export interface TerminalPlace {
  names: Record<string, string>;
  /** The shells in the order of their tabs (null: not said). */
  tabs: string[] | null;
  /** The one in view. */
  active: string | null;
}

export function parsePlace(value: unknown): TerminalPlace {
  const place = (value && typeof value === "object" ? value : {}) as { names?: unknown; tabs?: unknown; active?: unknown };
  const shell = (id: unknown): id is string => typeof id === "string" && /^[0-9a-f]{16}$/.test(id);
  return {
    names: parseNames(place.names),
    tabs: Array.isArray(place.tabs) ? place.tabs.filter(shell).slice(0, 32) : null,
    active: shell(place.active) ? place.active : null,
  };
}

/** `tabs` in the order of `ids`; those it does not name stay behind them, as they are. */
export function inOrder<T>(tabs: readonly T[], ids: readonly string[], idOf: (tab: T) => string | undefined): T[] {
  const place = (tab: T): number => {
    const at = ids.indexOf(idOf(tab) ?? "");
    return at < 0 ? ids.length : at;
  };
  return tabs.map((tab, at) => ({ tab, at })).sort((a, b) => place(a.tab) - place(b.tab) || a.at - b.at).map(({ tab }) => tab);
}

export interface ShellView {
  el: HTMLElement;
  readonly phase: ShellPhase;
  readonly info: ShellInfo | null;
  setVisible(visible: boolean): void;
  focus(): void;
  copySelection(): Promise<void>;
  /** Paste the clipboard into the shell (asks the browser for it). */
  pasteFromClipboard(): Promise<void>;
  /** Paste text into the shell (bracketed when the program asks for it). */
  paste(text: string): void;
  selectAll(): void;
  /** Clear the scrollback and the screen (the shell keeps running). */
  clear(): void;
  hasSelection(): boolean;
  /** Screen size in characters (0 × 0 until it is shown). */
  size(): { cols: number; rows: number };
  /** Font size, colours and cursor from the Terminal's settings. */
  applyPrefs(prefs: TerminalPrefs, theme: "dark" | "light"): void;
  /** The selected text, else the latest lines of output (up to the cursor). */
  textForAi(): string;
  /** Select the matches of a text one after the other; "" ends it. */
  find(text: string, by?: 1 | -1): { index: number; count: number };
  /** Press a key the phone's keyboard lacks, or type text. */
  press(key: ScreenKey): void;
  type(text: string): void;
  /** Ctrl goes with the next typed character. */
  holdCtrl(on: boolean): void;
  readonly ctrlHeld: boolean;
  /** Show the shell here again (after it was opened in another window). */
  reattach(): void;
  /** The network or the server is back: connect now, not in a while. */
  wake(): void;
  /** A new shell in the place of one that ended. */
  again(): void;
  /** Close the connection; the shell keeps running on the server. */
  detach(): void;
  /** The shell ended elsewhere (closed in another window, or it exited). */
  markEnded(): void;
}

export interface ShellOptions {
  ctx: AppContext;
  /** Reattach to this shell; without it a new shell is started. */
  session?: ShellInfo;
  prefs: TerminalPrefs;
  /** Colours in use: the settings' choice, with "auto" resolved. */
  theme: "dark" | "light";
  onChange(view: ShellView): void;
  /** Output came, or a program rang the bell. */
  onNews?(kind: "output" | "bell"): void;
  /** The button beside "This shell has ended". */
  onClose?(): void;
  /** A Terminal shortcut was pressed in this shell (zoom and the like). */
  onShortcut?(shortcut: TerminalShortcut): void;
  /** Right click on the screen, at page coordinates. */
  onContextMenu?(x: number, y: number): void;
}

/** Output from before is shown again within this long. */
const REPLAY_MS = 400;

export function mountShell(options: ShellOptions): ShellView {
  const { ctx } = options;
  let info: ShellInfo | null = options.session ?? null;
  let phase: ShellPhase = "loading";
  let socket: WebSocket | null = null;
  let term: import("../applications/xterm-bundle").Terminal | null = null;
  let fit: import("../applications/xterm-bundle").FitAddon | null = null;
  let observer: ResizeObserver | null = null;
  let fitFrame = 0;
  let retryTimer = 0;
  let attempts = 0;
  /** The view was removed (detach). */
  let disposed = false;
  /** The shell is gone: nothing to reattach to. */
  let finished = false;
  /** The connection could not be made: worth trying when the network is back. */
  let lost = false;
  let ctrlHeld = false;
  let readyAt = 0;
  /** The size of another page that somebody types at (null: this one's own). */
  let shared: { cols: number; rows: number } | null = null;
  /** The size this window has room for, as the server heard it. */
  let told = "";
  /** Output from before is being shown again: programs asked their questions then. */
  let replaying = false;
  /** Matches of the text that is looked for, and the one selected. */
  let found: { text: string; matches: Match[]; index: number; lines: number } | null = null;
  let selecting = false;
  let visible = true;
  let prefs = options.prefs;
  let theme = options.theme;
  const encoder = new TextEncoder();
  const platform = detectPlatform();
  // Files pasted or dropped here are typed as the paths the shell finds them at.
  const files = new TerminalPaste(ctx.api, ctx.toast, {
    type(text) {
      if (phase !== "ready" || !term) return;
      term.paste(text);
      term.focus();
    },
    // Terminal bytes go as binary: text messages are the server's own.
    sendCtrlV: () => send(encoder.encode(CTRL_V)),
    async shellPaths(paths) {
      const answer = await ctx.api.post<{ paths?: Array<string | null> }>("/api/terminal/paths", { paths });
      return paths.map((_, index) => answer.paths?.[index] ?? null);
    },
    outOfReach: "The shell got the paths it can open; a sandbox opens your home folder only.",
  });

  const screen = h("div", { class: "term-screen", ariaLabel: "Terminal" });
  const overlayTitle = h("p", { class: "term-overlay-title" });
  const overlayText = h("p", { class: "term-overlay-text muted" });
  const overlayButton = h("button", { class: "btn btn-primary btn-sm", type: "button" });
  const overlay = h("div", { class: "term-overlay hidden", role: "status" }, overlayTitle, overlayText, overlayButton);
  const againButton = h("button", { class: "btn btn-primary btn-sm", type: "button" }, "New shell here");
  const closeButton = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Close tab");
  const ended = h("div", { class: "term-ended hidden", role: "status" }, h("span", {}, "This shell has ended."), againButton, closeButton);
  const el = h("div", { class: "term-shell" }, screen, overlay, ended);
  overlayButton.addEventListener("click", () => (finished ? view.again() : view.reattach()));
  againButton.addEventListener("click", () => view.again());
  closeButton.addEventListener("click", () => options.onClose?.());

  const view: ShellView = {
    el,
    get phase() {
      return phase;
    },
    get info() {
      return info;
    },
    setVisible(next) {
      visible = next;
      el.classList.toggle("hidden", !next);
      if (next) fitSoon();
    },
    focus() {
      term?.focus();
    },
    copySelection,
    pasteFromClipboard,
    paste(text) {
      if (text && phase === "ready") term?.paste(text);
    },
    selectAll() {
      term?.selectAll();
    },
    clear() {
      term?.clear();
      term?.focus();
    },
    hasSelection() {
      return Boolean(term?.hasSelection());
    },
    size() {
      return term ? { cols: term.cols, rows: term.rows } : { cols: 0, rows: 0 };
    },
    applyPrefs(next, nextTheme) {
      prefs = next;
      theme = nextTheme;
      if (!term) return;
      if (!shared) term.options.fontSize = prefs.fontSize;
      term.options.cursorStyle = prefs.cursor;
      term.options.theme = themeColors(theme);
      fitSoon();
    },
    textForAi() {
      if (!term) return "";
      const selected = term.getSelection();
      if (selected.trim()) return selected;
      const buffer = term.buffer.active;
      const last = buffer.baseY + buffer.cursorY;
      const lines: string[] = [];
      for (let i = Math.max(0, last - 80); i <= last; i += 1) lines.push(buffer.getLine(i)?.translateToString(true) ?? "");
      return lines.join("\n").replace(/^\s*\n/, "").trimEnd();
    },
    find(text, by) {
      if (!term || !text) {
        found = null;
        if (term) quietly(() => term?.clearSelection());
        return { index: -1, count: 0 };
      }
      const buffer = term.buffer.active;
      if (!found || found.text !== text || found.lines !== buffer.length) {
        const kept = found?.text === text ? found.matches[found.index] : undefined;
        const matches = findAll(buffer, term.cols, text);
        const same = kept ? matches.findIndex((one) => one.row === kept.row && one.col === kept.col) : -1;
        const index = same >= 0 ? same : nearest(matches, buffer.viewportY + term.rows - 1);
        found = { text, matches, index: by && same >= 0 ? step(index, matches.length, by) : index, lines: buffer.length };
      } else if (by) found.index = step(found.index, found.matches.length, by);
      const match = found.matches[found.index];
      quietly(() => {
        if (!term) return;
        if (!match) {
          term.clearSelection();
          return;
        }
        term.select(match.col, match.row, match.length);
        if (match.row < buffer.viewportY || match.row >= buffer.viewportY + term.rows) term.scrollToLine(Math.max(0, match.row - Math.floor(term.rows / 2)));
      });
      return { index: found.index, count: found.matches.length };
    },
    press(key) {
      send(encoder.encode(keySequence(key, Boolean(term?.modes.applicationCursorKeysMode))));
      term?.scrollToBottom();
    },
    type(text) {
      send(encoder.encode(ctrlHeld ? withCtrl(text) : text));
      view.holdCtrl(false);
    },
    holdCtrl(on) {
      if (ctrlHeld === on) return;
      ctrlHeld = on;
      options.onChange(view);
    },
    get ctrlHeld() {
      return ctrlHeld;
    },
    reattach() {
      if (phase !== "detached" && phase !== "failed" && phase !== "reconnecting") return;
      if (phase !== "reconnecting") attempts = 0;
      connect();
    },
    wake() {
      if (phase === "reconnecting" || (phase === "failed" && lost)) connect();
    },
    again() {
      if (!finished || disposed || !term) return;
      finished = false;
      info = null;
      attempts = 0;
      ended.classList.add("hidden");
      connect();
      term.focus();
    },
    markEnded() {
      if (finished || disposed) return;
      finished = true;
      window.clearTimeout(retryTimer);
      closeSocket();
      setPhase("ended", { title: "This shell has ended", text: "It was closed on the server, or it exited.", action: "New shell here" });
    },
    detach() {
      disposed = true;
      files.dispose();
      window.clearTimeout(retryTimer);
      if (fitFrame) cancelAnimationFrame(fitFrame);
      observer?.disconnect();
      closeSocket();
      term?.dispose();
      term = null;
      el.remove();
    },
  };

  function setPhase(next: ShellPhase, overlayInfo?: { title: string; text: string; action?: string }): void {
    phase = next;
    el.dataset.phase = next;
    overlay.classList.toggle("hidden", !overlayInfo);
    if (overlayInfo) {
      overlayTitle.textContent = overlayInfo.title;
      overlayText.textContent = overlayInfo.text;
      overlayButton.textContent = overlayInfo.action ?? "";
      overlayButton.classList.toggle("hidden", !overlayInfo.action);
    }
    options.onChange(view);
  }

  /** What a shell shows again when it is reached is no news. */
  function news(kind: "output" | "bell"): void {
    if (Date.now() - readyAt > 1500) options.onNews?.(kind);
  }

  /** Select what was found: that is no choice of the person's to copy. */
  function quietly(change: () => void): void {
    selecting = true;
    change();
    selecting = false;
  }

  async function copySelection(): Promise<void> {
    const text = term?.getSelection() ?? "";
    if (!text) {
      ctx.toast.info("Select text in the terminal first");
      return;
    }
    if (await copyText(text)) ctx.toast.success("Copied");
    else ctx.toast.error("Could not copy");
  }

  // What a program in the shell copies (Claude Code, tmux, vim).
  const copies = new TerminalCopies(
    async (text) => {
      // Somebody else at this shell copied it.
      if (shared) return true;
      const focused = document.activeElement;
      const done = await copyText(text);
      // Without the clipboard's own interface the text went through a field.
      if (focused instanceof HTMLElement && document.activeElement !== focused) focused.focus();
      return done;
    },
    () => ctx.toast.error("The browser kept the clipboard closed: allow it for this page, then copy again."),
  );

  async function pasteFromClipboard(): Promise<void> {
    if (phase !== "ready") return;
    // A copied picture is typed as its path.
    const found = await files.pasteClipboard();
    if (found.closed) {
      // The browser keeps the clipboard to itself (no permission, or no
      // secure page): its own paste key still works, where there is one.
      ctx.toast.info(
        window.matchMedia("(pointer: coarse)").matches
          ? "The browser kept the clipboard closed: allow it for this page, then paste again."
          : "Press Ctrl+Shift+V to paste here",
      );
      return;
    }
    if (found.text) term?.paste(found.text);
    term?.focus();
  }

  function send(data: Uint8Array | string): void {
    if (socket?.readyState === WebSocket.OPEN && phase === "ready") socket.send(data);
  }

  function fitSoon(): void {
    if (fitFrame) return;
    fitFrame = requestAnimationFrame(() => {
      fitFrame = 0;
      if (disposed || !visible || !fit || !screen.isConnected || screen.clientWidth === 0) return;
      try {
        if (shared) fitShared(shared);
        else fit.fit();
      } catch {
        /* not measurable yet */
      }
    });
  }

  /** Show the size of the page somebody types at; the server knows what fits here. */
  function fitShared(size: { cols: number; rows: number }): void {
    if (!term || !fit) return;
    term.options.fontSize = prefs.fontSize;
    const own = fit.proposeDimensions();
    if (!own || !(own.cols > 0 && own.rows > 0)) return;
    tellSize(own.cols, own.rows);
    term.options.fontSize = sharedFont(prefs.fontSize, own, size);
    term.resize(size.cols, size.rows);
  }

  function tellSize(cols: number, rows: number): void {
    if (told === `${cols}x${rows}` || phase !== "ready") return;
    told = `${cols}x${rows}`;
    send(JSON.stringify({ type: "resize", cols, rows }));
  }

  async function start(): Promise<void> {
    try {
      const xterm = await import("../applications/xterm-bundle");
      if (disposed) return;
      const mono = getComputedStyle(document.documentElement).getPropertyValue("--font-mono").trim();
      term = new xterm.Terminal({
        cursorBlink: true,
        fontFamily: mono || "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
        fontSize: prefs.fontSize,
        lineHeight: 1.15,
        scrollback: 10000,
        cursorStyle: prefs.cursor,
        theme: themeColors(theme),
        // Option+click moves the cursor and Option is a Meta key on a Mac.
        macOptionIsMeta: true,
      });
      fit = new xterm.FitAddon();
      term.loadAddon(fit);
      term.open(screen);
      followTerminalLinks(term);
      copies.take(term);
      for (const type of ["keydown", "mousedown", "mouseup"]) screen.addEventListener(type, () => copies.act(), true);
      fitSoon();
      term.onData((data) => {
        if (phase === "ended" && data === "\r") view.again();
        else if (!replaying || !saysByItself(data)) view.type(data);
      });
      term.onBell(() => news("bell"));
      term.onBinary((data) => send(Uint8Array.from(data, (c) => c.charCodeAt(0) & 0xff)));
      term.onResize(({ cols, rows }) => {
        if (!shared) tellSize(cols, rows);
        options.onChange(view);
      });
      term.onSelectionChange(() => {
        if (!prefs.copyOnSelect || !term || selecting) return;
        const text = term.getSelection();
        if (text.trim()) void copyText(text);
      });
      term.attachCustomKeyEventHandler((event) => {
        // Plain Ctrl+V: a copied picture's path, else ^V for the program.
        if (pasteKey({ ...pick(event), type: "keydown" }, platform) === "ctrl-v") {
          if (event.type === "keydown") {
            // On a Mac it is not the paste key: the clipboard is read.
            if (platform === "mac") event.preventDefault();
            files.ctrlV();
          }
          return false;
        }
        const shortcut = shortcutFor(event);
        if (!shortcut) return true;
        // Ctrl+Shift+V: the browser's own paste lands in the terminal (no
        // clipboard permission needed); xterm must not see the key itself.
        if (shortcut === "paste") return false;
        // Ctrl+Shift+C would open the browser's inspector.
        event.preventDefault();
        if (shortcut === "copy") void copySelection();
        else if (shortcut === "selectAll") term?.selectAll();
        else options.onShortcut?.(shortcut);
        return false;
      });
      // Before xterm's own paste: files become paths, a Ctrl+V gets its answer.
      screen.addEventListener(
        "paste",
        (event) => {
          if (phase === "ready" && files.paste(event)) event.stopPropagation();
        },
        true,
      );
      el.addEventListener("dragover", (event) => {
        if (phase !== "ready" || !event.dataTransfer || !files.accepts(event.dataTransfer)) return;
        event.preventDefault();
        event.stopPropagation();
        event.dataTransfer.dropEffect = "copy";
        el.classList.add("is-drop");
      });
      el.addEventListener("dragleave", (event) => {
        if (!(event.relatedTarget instanceof Node) || !el.contains(event.relatedTarget)) el.classList.remove("is-drop");
      });
      el.addEventListener("drop", (event) => {
        el.classList.remove("is-drop");
        if (phase !== "ready" || !files.accepts(event.dataTransfer)) return;
        event.stopPropagation();
        files.drop(event);
        term?.focus();
      });
      screen.addEventListener("contextmenu", (event) => {
        if (!options.onContextMenu) return;
        event.preventDefault();
        options.onContextMenu(event.clientX, event.clientY);
      });
      observer = new ResizeObserver(() => fitSoon());
      observer.observe(screen);
      connect();
    } catch (error) {
      if (disposed) return;
      setPhase("failed", { title: "Terminal unavailable", text: `The terminal could not be loaded: ${errorMessage(error)}` });
    }
  }

  function showDetached(): void {
    setPhase("detached", { title: "Open in another window", text: "This shell is shown somewhere else now.", action: "Show it here" });
  }

  function waitingText(): { title: string; text: string; action?: string } {
    if (attempts <= AWAY_AFTER) return { title: "Reconnecting…", text: "The connection to the server was lost. Your shell is still running." };
    return { title: "The server cannot be reached", text: "Your shell is still running. It comes back here by itself as soon as the connection does.", action: "Try now" };
  }

  function connect(): void {
    if (disposed || finished || !term) return;
    window.clearTimeout(retryTimer);
    closeSocket();
    setPhase(attempts > 0 ? "reconnecting" : "connecting", attempts > 0 ? waitingText() : undefined);
    const ws = new WebSocket(shellSocketUrl(window.location));
    ws.binaryType = "arraybuffer";
    socket = ws;
    let answered = false;
    ws.addEventListener("open", () => {
      if (socket !== ws || !term) return;
      // The size this window has room for, not another page's.
      const own = shared ? fit?.proposeDimensions() : undefined;
      if (shared) term.options.fontSize = prefs.fontSize;
      shared = null;
      const [cols, rows] = [own?.cols || term.cols, own?.rows || term.rows];
      told = `${cols}x${rows}`;
      const start: Record<string, unknown> = { type: "start", csrf: ctx.api.getCsrfToken(), cols, rows };
      if (info) start.session = info.id;
      if (!visible || document.visibilityState !== "visible") start.visible = false;
      ws.send(JSON.stringify(start));
    });
    ws.addEventListener("message", (event) => {
      if (socket !== ws || !term) return;
      if (typeof event.data !== "string") {
        // (What was shown lately may come in several parts.)
        const shown = (): void => void window.setTimeout(() => (replaying = false), REPLAY_MS);
        term.write(new Uint8Array(event.data as ArrayBuffer), replaying ? shown : undefined);
        news("output");
        return;
      }
      const message = parseShellMessage(event.data);
      if (!message) return;
      answered = true;
      switch (message.type) {
        case "ready":
          // A reattached shell's recent output follows: start from a clean screen.
          term.reset();
          info = message.session;
          attempts = 0;
          lost = false;
          found = null;
          readyAt = Date.now();
          replaying = !message.created;
          setPhase("ready");
          fitSoon();
          if (visible) term.focus();
          break;
        case "size":
          shared = message.mine ? null : { cols: message.cols, rows: message.rows };
          if (message.mine) term.options.fontSize = prefs.fontSize;
          el.classList.toggle("is-shared", shared !== null);
          // Before the output that was made for this size.
          if (shared) term.resize(shared.cols, shared.rows);
          fitSoon();
          break;
        case "exit":
          term.write(`\r\n\x1b[2m[${message.code === null || message.code === 0 ? "The shell exited." : `The shell exited with code ${message.code}.`}]\x1b[0m\r\n`);
          finished = true;
          ended.classList.remove("hidden");
          setPhase("ended");
          break;
        case "detached":
          showDetached();
          break;
        case "error":
          if (/no longer open/i.test(message.message)) {
            finished = true;
            setPhase("ended", { title: "This shell has ended", text: "It was closed on the server, or it exited.", action: "New shell here" });
          } else {
            lost = false;
            setPhase("failed", { title: "Terminal unavailable", text: message.message, action: "Try again" });
          }
          break;
      }
    });
    ws.addEventListener("close", () => {
      if (socket !== ws) return;
      socket = null;
      if (disposed || finished || phase === "detached" || phase === "failed") return;
      // Dropped (network, server restart, sleep): try again with backoff.
      if (!answered && attempts === 0 && !info) {
        lost = true;
        setPhase("failed", { title: "Terminal unavailable", text: "Could not connect to the terminal. Check that you are still signed in.", action: "Try again" });
        return;
      }
      const delay = reconnectDelay(attempts);
      attempts += 1;
      setPhase("reconnecting", waitingText());
      retryTimer = window.setTimeout(connect, delay);
    });
  }

  function closeSocket(): void {
    const ws = socket;
    socket = null;
    if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) ws.close();
  }

  setPhase("loading");
  void start();
  return view;
}

/** The fields of a key event that say which key it is. */
function pick(event: KeyboardEvent): Pick<KeyboardEvent, "type" | "ctrlKey" | "metaKey" | "shiftKey" | "altKey" | "code" | "key"> {
  const { type, ctrlKey, metaKey, shiftKey, altKey, code, key } = event;
  return { type, ctrlKey, metaKey, shiftKey, altKey, code, key };
}
