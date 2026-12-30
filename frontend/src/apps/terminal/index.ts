// Terminal: one window with a tab per shell. Administrators get root shells
// on the server (src/terminal; the server owner turns them on once with
// `sudo rast terminal enable`). Accounts an administrator grants the app get
// shells in their own sandbox container instead (src/sandbox): only their
// home folder, no network. Shells keep running when the window closes or the
// page reloads; opening Terminal again shows them.

import "../../styles/terminal.css";
import { accountPrefs } from "../../core/prefs";
import type { AppContext, AppInstance } from "../../core/app";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import { askAi, canAskAi, fenced, tailOf } from "../../core/ask-ai";
import { confirmDialog, contextMenu, copyText, errorMessage, promptDialog, type ContextMenuEntry } from "../../core/ui";
import { countText } from "./find";
import {
  inOrder,
  isBusy,
  mountShell,
  parseNames,
  parsePlace,
  parseShellList,
  sandboxSummary,
  tabLabel,
  type ScreenKey,
  type ShellInfo,
  type ShellPhase,
  type ShellView,
  type TerminalPlace,
} from "./shell";
import {
  clampFontSize,
  DEFAULT_PREFS,
  loadPrefs,
  MAX_FONT_SIZE,
  MIN_FONT_SIZE,
  PREFS_KEY,
  resolveTerminalTheme,
  savePrefs,
  sizeLabel,
  type CursorStyle,
  type TerminalPrefs,
  type TerminalShortcut,
  type TerminalThemeChoice,
} from "./prefs";

interface Overview {
  available: boolean;
  mode?: "root" | "sandbox";
  reason?: "off" | "docker" | "error";
  message?: string;
  enableCommand?: string;
  shellUser?: string;
  /** Sandboxes: is the image built yet (the first time takes minutes). */
  image?: "ready" | "building" | "missing" | "failed";
  imageError?: string | null;
  limits?: { memoryMb?: number; cpus?: string; network?: boolean };
  max?: number;
  sessions?: unknown;
}

const POLL_MS = 10_000;
/** How often the setup screen asks whether the image is ready. */
const SETUP_POLL_MS = 4_000;

/** What the status bar says about the shell in view. */
const PHASE_LABELS: Record<ShellPhase, string> = {
  loading: "Starting…",
  connecting: "Connecting…",
  ready: "Connected",
  reconnecting: "Reconnecting…",
  detached: "Open in another window",
  ended: "Ended",
  failed: "Not connected",
};

interface Tab {
  view: ShellView | null;
  button: HTMLButtonElement;
  label: HTMLElement;
  /** The shell the window's place knows it by. */
  known: string | undefined;
}

/** Names given to shells. */
const NAMES_KEY = "rast.terminal.names";
/** Somebody who typed here a moment ago keeps the shell they type in. */
const IN_USE_MS = 8_000;
/** A shell that calls says so again only after this long. */
const CALL_AGAIN_MS = 60_000;

/** Keys that phones and tablets lack. */
const KEY_ROW: Array<[string, string, ScreenKey | string]> = [
  ["Esc", "Escape", "escape"],
  ["Tab", "Tab", "tab"],
  ["←", "Left", "left"],
  ["↓", "Down", "down"],
  ["↑", "Up", "up"],
  ["→", "Right", "right"],
  ["/", "Slash", "/"],
  ["-", "Dash", "-"],
  ["|", "Pipe", "|"],
  ["~", "Tilde", "~"],
  ["PgUp", "Page up", "pageUp"],
  ["PgDn", "Page down", "pageDown"],
];
const SCREEN_KEYS = new Set<string>(["escape", "tab", "left", "down", "up", "right", "pageUp", "pageDown"]);

export function mountTerminalApp(ctx: AppContext): AppInstance {
  ctx.root.classList.add("app-terminal");
  // The shell keeps what was typed and shown: the desktop session does not.
  ctx.root.dataset.sync = "off";
  let disposed = false;
  let max = 8;
  let pollTimer = 0;
  let setupTimer = 0;
  /** While Terminal is off or not answering, it looks again by itself. */
  let waitTimer = 0;
  const tabs: Tab[] = [];
  let active: Tab | null = null;
  /** Foreground program per shell, from the last poll. */
  const programs = new Map<string, string>();
  let place = parsePlace(ctx.params);
  let names = { ...readNames(), ...place.names };
  /** The shell the window shows on the page it was last used on. */
  let wanted = place.active;
  let usedAt = 0;
  const calledAt = new Map<string, number>();

  let prefs = loadPrefs(accountPrefs);
  const desktopTheme = (): "dark" | "light" => (ctx.store.get().theme === "light" ? "light" : "dark");
  let theme = resolveTerminalTheme(prefs.theme, desktopTheme());
  let closeSettings: (() => void) | null = null;

  const tabsEl = h("div", { class: "term-tabs", role: "tablist", ariaLabel: "Shells" });
  const newButton = h("button", { class: "term-iconbtn term-new", type: "button", title: "New shell", ariaLabel: "New shell" }, iconSvg("plus", 15));
  const tool = (icon: string, label: string, onClick: () => void): HTMLButtonElement => {
    const button = h("button", { class: "term-iconbtn", type: "button", title: label, ariaLabel: label }, iconSvg(icon, 15));
    button.addEventListener("click", onClick);
    return button;
  };
  const pasteButton = tool("paste", "Paste (Ctrl+Shift+V)", () => void active?.view?.pasteFromClipboard());
  const copyButton = tool("copy", "Copy selection (Ctrl+Shift+C)", () => void active?.view?.copySelection());
  const askButton = tool("sparkle", "Ask AI about the selection (or the latest output)", () => askAboutScreen());
  if (!canAskAi(ctx)) askButton.classList.add("hidden");
  const findButton = tool("search", "Find in the output (Ctrl+Shift+F)", () => openFind());
  const settingsButton = tool("settings", "Terminal settings", () => toggleSettings());
  settingsButton.setAttribute("aria-haspopup", "dialog");
  const bar = h(
    "div",
    { class: "term-bar hidden" },
    h("div", { class: "term-tabstrip" }, tabsEl, newButton),
    h("div", { class: "term-tools", role: "toolbar", ariaLabel: "Terminal" }, findButton, pasteButton, copyButton, askButton, h("span", { class: "term-tools-sep", ariaHidden: true }), settingsButton),
  );
  const stage = h("div", { class: "term-stage hidden" });
  const empty = h(
    "div",
    { class: "term-empty hidden" },
    h("span", { class: "term-panel-icon" }, iconSvg("terminal", 30)),
    h("p", { class: "term-empty-title" }, "No shells open"),
    h("p", { class: "term-empty-text" }, "Shells keep running on the server when this window closes."),
    h("button", { class: "btn btn-primary btn-sm", type: "button", onClick: () => newShell() }, iconSvg("plus", 14), h("span", {}, "New shell")),
  );
  const statusDot = h("span", { class: "term-status-dot", ariaHidden: true });
  const statusText = h("span", { class: "term-status-text" });
  const userBadge = h("span", { class: "term-user hidden", title: "Shells run as this account on the server" });
  const sizeText = h("span", { class: "term-status-size", title: "Columns × rows" });
  const fontText = h("button", { class: "term-status-btn", type: "button", title: "Text size (Ctrl+= and Ctrl+−)" });
  fontText.addEventListener("click", () => toggleSettings());
  const statusBar = h(
    "div",
    { class: "term-status hidden", role: "status", ariaLive: "polite" },
    h("span", { class: "term-status-phase" }, statusDot, statusText),
    userBadge,
    h("span", { class: "app-toolbar-spacer" }),
    sizeText,
    fontText,
  );
  // Touch screens: the keys their keyboards lack. Pressing one leaves the
  // keyboard open (the pointer takes no focus).
  const ctrlKey = h("button", { class: "term-key", type: "button", ariaPressed: false }, "Ctrl");
  ctrlKey.addEventListener("click", () => active?.view?.holdCtrl(!active.view.ctrlHeld));
  const keyRow = h(
    "div",
    { class: "term-keys hidden", role: "toolbar", ariaLabel: "Keys" },
    ...KEY_ROW.map(([label, name, key]) => {
      const button = h("button", { class: "term-key", type: "button", ariaLabel: name }, label);
      button.addEventListener("click", () => (SCREEN_KEYS.has(key) ? active?.view?.press(key as ScreenKey) : active?.view?.type(key)));
      return button;
    }),
  );
  keyRow.insertBefore(ctrlKey, keyRow.children[2] ?? null);
  keyRow.addEventListener("pointerdown", (event) => event.preventDefault());
  keyRow.addEventListener("mousedown", (event) => event.preventDefault());

  const findInput = h("input", { class: "term-find-input", type: "search", placeholder: "Find", ariaLabel: "Find in the output", autocomplete: "off", spellcheck: false });
  const findCount = h("span", { class: "term-find-count", role: "status" });
  const findBar = h(
    "div",
    { class: "term-find hidden", role: "search" },
    findInput,
    findCount,
    tool("arrowUp", "Older (Enter)", () => look(-1)),
    tool("arrowDown", "Newer (Shift+Enter)", () => look(1)),
    tool("close", "Close (Esc)", () => closeFind()),
  );
  findInput.addEventListener("input", () => look());
  findInput.addEventListener("keydown", (event) => {
    if (event.key === "Enter") look(event.shiftKey ? 1 : -1);
    else if (event.key === "Escape") closeFind();
    else return;
    event.preventDefault();
    event.stopPropagation();
  });
  stage.append(findBar);

  function look(by?: 1 | -1): void {
    const text = findInput.value;
    const { index, count } = active?.view?.find(text, by) ?? { index: -1, count: 0 };
    findCount.textContent = text ? countText(index, count) : "";
  }

  function openFind(): void {
    findBar.classList.remove("hidden");
    findInput.focus();
    findInput.select();
    look();
  }

  function closeFind(): void {
    findBar.classList.add("hidden");
    active?.view?.find("");
    active?.view?.focus();
  }

  const panel = h("div", { class: "term-panel hidden" });
  ctx.root.append(bar, stage, keyRow, statusBar, panel);
  stage.append(empty);
  ctx.root.dataset.termTheme = theme;

  newButton.addEventListener("click", () => newShell());
  for (const type of ["keydown", "pointerdown", "paste"]) stage.addEventListener(type, () => (usedAt = Date.now()), { capture: true, passive: true });
  // Double-clicking the empty part of the tab strip opens a shell, as in
  // desktop terminals.
  bar.addEventListener("dblclick", (event) => {
    const target = event.target as HTMLElement;
    if (target === bar || target === tabsEl || target.classList.contains("term-tabstrip")) newShell();
  });
  // A mouse wheel scrolls the tab strip sideways when the tabs overflow.
  tabsEl.addEventListener(
    "wheel",
    (event) => {
      if (tabsEl.scrollWidth <= tabsEl.clientWidth || Math.abs(event.deltaX) > Math.abs(event.deltaY)) return;
      tabsEl.scrollLeft += event.deltaY;
      event.preventDefault();
    },
    { passive: false },
  );

  function askAboutScreen(): void {
    const text = active?.view?.textForAi() ?? "";
    askAi(ctx, text ? `About this from my terminal:\n${fenced(tailOf(text, 12_000))}\n\n` : "About my terminal: ");
  }

  // --------------------------------------------------------------- names

  function readNames(): Record<string, string> {
    try {
      return parseNames(JSON.parse(accountPrefs.getItem(NAMES_KEY) ?? "null"));
    } catch {
      return {};
    }
  }

  function storeNames(next: Record<string, string>): void {
    names = next;
    try {
      accountPrefs.setItem(NAMES_KEY, JSON.stringify(names));
    } catch {
      /* the names stay in this window */
    }
  }

  function keepNames(next: Record<string, string>): void {
    storeNames(next);
    keepPlace();
    for (const tab of tabs) updateTab(tab);
  }

  const idOf = (tab: Tab | null): string | undefined => tab?.view?.info?.id;

  /** Every page of the account shows this window with the same shells, the same one in view. */
  function keepPlace(): void {
    const ids = tabs.map(idOf).filter((id): id is string => id !== undefined);
    place = { names, tabs: ids, active: idOf(active) ?? null };
    ctx.saveState({
      ...(Object.keys(names).length ? { names } : {}),
      tabs: ids,
      ...(place.active ? { active: place.active } : {}),
    });
  }

  /** The window was used on another page: show it as it is there. */
  function follow(next: TerminalPlace): void {
    place = next;
    names = next.names;
    wanted = next.active;
    // A shell that ended, and whose tab was closed there.
    for (const tab of [...tabs]) {
      const id = idOf(tab);
      if (id && tab.view?.phase === "ended" && next.tabs && !next.tabs.includes(id)) dropTab(tab);
    }
    arrange();
    for (const tab of tabs) updateTab(tab);
  }

  /** The tabs in the place's order, with the shell in view that it names. */
  function arrange(): void {
    const sorted = inOrder(tabs, place.tabs ?? [], idOf);
    if (sorted.some((tab, at) => tab !== tabs[at])) {
      tabs.splice(0, tabs.length, ...sorted);
      tabsEl.append(...sorted.map((tab) => tab.button));
    }
    const target = wanted ? tabs.find((tab) => idOf(tab) === wanted) : undefined;
    if (!target) return;
    wanted = null;
    if (target === active || (active && Date.now() - usedAt < IN_USE_MS)) return;
    show(target);
    // The keyboard was in the shell that was in view.
    if (ctx.root.contains(document.activeElement) || document.activeElement === document.body) target.view?.focus();
  }

  async function rename(tab: Tab): Promise<void> {
    const info = tab.view?.info;
    if (!info) return;
    const name = await promptDialog({
      title: `Name shell ${info.number}`,
      label: "Name",
      value: names[info.id] ?? "",
      placeholder: `Shell ${info.number}`,
      confirmLabel: "Save",
      validate: (value) => (value.trim().length > 40 ? "Use up to 40 characters" : null),
      session: ctx.dialog("shell-name", { session: info.id }),
    });
    if (name === null) return;
    const { [info.id]: _old, ...others } = names;
    keepNames(name.trim() ? { ...others, [info.id]: name.trim() } : others);
    active?.view?.focus();
  }

  function tabMenu(tab: Tab, x: number, y: number): void {
    const others = tabs.filter((other) => other !== tab);
    contextMenu(
      x,
      y,
      [
        { label: "Rename…", icon: "rename", shortcut: "F2", disabled: !tab.view?.info, onClick: () => void rename(tab) },
        { label: "New shell", icon: "plus", disabled: tabs.length >= max, onClick: () => newShell() },
        "separator",
        { label: "Close shell", icon: "close", onClick: () => void closeTab(tab) },
        { label: "Close the others", icon: "close", disabled: !others.length, onClick: () => void closeAll(others) },
      ],
      { ariaLabel: "Shell" },
    );
  }

  /** One after the other: each one that runs something asks first. */
  async function closeAll(list: Tab[]): Promise<void> {
    for (const tab of list) await closeTab(tab);
  }

  /** Something happened in a shell nobody looks at: its tab shows it, and a
   * bell (a program that waits for an answer) is said once in a while. */
  function onNews(tab: Tab, kind: "output" | "bell"): void {
    const away = document.visibilityState !== "visible" || ctx.window.isMinimized() || !ctx.root.closest(".window")?.classList.contains("is-focused");
    if (tab === active && !(kind === "bell" && away)) return;
    if (tab !== active && tab.button.dataset.news !== "bell") tab.button.dataset.news = kind;
    const info = tab.view?.info;
    if (kind !== "bell" || !away || !info || Date.now() - (calledAt.get(info.id) ?? 0) < CALL_AGAIN_MS) return;
    calledAt.set(info.id, Date.now());
    const program = programs.get(info.id) ?? info.program;
    ctx.toast.info(`${isBusy(program) ? program : "A program"} in ${names[info.id] || `shell ${info.number}`} is calling`);
  }

  // ------------------------------------------------------------ settings

  function setPrefs(next: TerminalPrefs): void {
    prefs = { ...next, fontSize: clampFontSize(next.fontSize) };
    savePrefs(accountPrefs, prefs);
    applyPrefs();
  }

  // Changed on another device.
  ctx.onDispose(
    accountPrefs.on(PREFS_KEY, () => {
      prefs = loadPrefs(accountPrefs);
      applyPrefs();
    }),
  );

  function applyPrefs(): void {
    theme = resolveTerminalTheme(prefs.theme, desktopTheme());
    ctx.root.dataset.termTheme = theme;
    for (const tab of tabs) tab.view?.applyPrefs(prefs, theme);
    renderStatus();
  }

  function onShortcut(shortcut: TerminalShortcut): void {
    if (shortcut === "zoomIn") setPrefs({ ...prefs, fontSize: prefs.fontSize + 1 });
    else if (shortcut === "zoomOut") setPrefs({ ...prefs, fontSize: prefs.fontSize - 1 });
    else if (shortcut === "zoomReset") setPrefs({ ...prefs, fontSize: DEFAULT_PREFS.fontSize });
    else if (shortcut === "find") openFind();
  }

  function segmented<T extends string>(label: string, value: T, options: Array<[T, string]>, onPick: (next: T) => void): HTMLElement {
    const group = h("div", { class: "term-seg", role: "radiogroup", ariaLabel: label });
    for (const [id, text] of options) {
      const button = h("button", { class: `term-seg-btn${id === value ? " is-active" : ""}`, type: "button", role: "radio", ariaChecked: id === value }, text);
      button.addEventListener("click", () => onPick(id));
      group.append(button);
    }
    return h("div", { class: "term-pop-row" }, h("span", { class: "term-pop-label" }, label), group);
  }

  function renderSettings(pop: HTMLElement): void {
    const minus = h("button", { class: "term-iconbtn", type: "button", title: "Smaller text", ariaLabel: "Smaller text", disabled: prefs.fontSize <= MIN_FONT_SIZE }, "A−");
    const plus = h("button", { class: "term-iconbtn", type: "button", title: "Larger text", ariaLabel: "Larger text", disabled: prefs.fontSize >= MAX_FONT_SIZE }, "A+");
    minus.addEventListener("click", () => update({ ...prefs, fontSize: prefs.fontSize - 1 }));
    plus.addEventListener("click", () => update({ ...prefs, fontSize: prefs.fontSize + 1 }));
    const copyOnSelect = h("input", { type: "checkbox", checked: prefs.copyOnSelect }) as HTMLInputElement;
    copyOnSelect.addEventListener("change", () => update({ ...prefs, copyOnSelect: copyOnSelect.checked }));
    const reset = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Reset to defaults");
    reset.addEventListener("click", () => update({ ...DEFAULT_PREFS }));
    pop.replaceChildren(
      h("p", { class: "term-pop-title" }, "Terminal settings"),
      h(
        "div",
        { class: "term-pop-row" },
        h("span", { class: "term-pop-label" }, "Text size"),
        h("div", { class: "term-stepper" }, minus, h("span", { class: "term-stepper-value" }, `${prefs.fontSize} px`), plus),
      ),
      segmented<TerminalThemeChoice>("Colours", prefs.theme, [["dark", "Dark"], ["light", "Light"], ["auto", "Desktop"]], (theme) => update({ ...prefs, theme })),
      segmented<CursorStyle>("Cursor", prefs.cursor, [["block", "Block"], ["bar", "Bar"], ["underline", "Line"]], (cursor) => update({ ...prefs, cursor })),
      h("label", { class: "term-pop-check" }, copyOnSelect, h("span", {}, "Copy text as soon as it is selected")),
      h(
        "div",
        { class: "term-pop-keys small" },
        h("span", {}, h("kbd", {}, "Ctrl+Shift+C"), " copy"),
        h("span", {}, h("kbd", {}, "Ctrl+Shift+V"), " paste"),
        h("span", {}, h("kbd", {}, "Ctrl+Shift+F"), " find"),
        h("span", {}, h("kbd", {}, "Ctrl+="), " ", h("kbd", {}, "Ctrl+−"), " text size"),
        h("span", {}, "Right click for more"),
      ),
      h("div", { class: "term-pop-foot" }, reset),
    );
    function update(next: TerminalPrefs): void {
      setPrefs(next);
      renderSettings(pop);
    }
  }

  function toggleSettings(): void {
    if (closeSettings) {
      closeSettings();
      return;
    }
    const pop = h("div", { class: "term-pop", role: "dialog", ariaLabel: "Terminal settings" });
    renderSettings(pop);
    ctx.root.append(pop);
    settingsButton.classList.add("is-on");
    settingsButton.setAttribute("aria-expanded", "true");
    const outside = (event: PointerEvent): void => {
      const target = event.target as Node;
      if (!pop.contains(target) && !settingsButton.contains(target) && !fontText.contains(target)) close();
    };
    const keys = (event: KeyboardEvent): void => {
      if (event.key === "Escape") {
        event.stopPropagation();
        close();
        active?.view?.focus();
      }
    };
    function close(): void {
      pop.remove();
      document.removeEventListener("pointerdown", outside, true);
      pop.removeEventListener("keydown", keys);
      settingsButton.classList.remove("is-on");
      settingsButton.setAttribute("aria-expanded", "false");
      closeSettings = null;
    }
    document.addEventListener("pointerdown", outside, true);
    pop.addEventListener("keydown", keys);
    closeSettings = close;
    pop.querySelector<HTMLElement>("button")?.focus();
  }

  // --------------------------------------------------------- status bar

  function renderStatus(): void {
    const view = active?.view ?? null;
    const phase = view?.phase ?? "loading";
    statusBar.dataset.phase = view ? phase : "none";
    statusText.textContent = view ? PHASE_LABELS[phase] : "No shell";
    const size = view?.size() ?? { cols: 0, rows: 0 };
    sizeText.textContent = phase === "ready" ? sizeLabel(size.cols, size.rows) : "";
    fontText.textContent = `${prefs.fontSize} px`;
    pasteButton.disabled = phase !== "ready";
    copyButton.disabled = !view;
    ctrlKey.classList.toggle("is-on", Boolean(view?.ctrlHeld));
    ctrlKey.setAttribute("aria-pressed", String(Boolean(view?.ctrlHeld)));
  }

  function contextMenuAt(x: number, y: number): void {
    const view = active?.view;
    if (!view) return;
    const ready = view.phase === "ready";
    const items: ContextMenuEntry[] = [
      { label: "Copy", icon: "copy", shortcut: "Ctrl+Shift+C", disabled: !view.hasSelection(), onClick: () => void view.copySelection() },
      { label: "Paste", icon: "paste", shortcut: "Ctrl+Shift+V", disabled: !ready, onClick: () => void view.pasteFromClipboard() },
      { label: "Select all", icon: "selectAll", shortcut: "Ctrl+Shift+A", onClick: () => view.selectAll() },
      { label: "Find…", icon: "search", shortcut: "Ctrl+Shift+F", onClick: () => openFind() },
      { label: "Clear screen", icon: "refresh", onClick: () => view.clear() },
    ];
    if (canAskAi(ctx)) items.push("separator", { label: "Ask AI about this", icon: "sparkle", onClick: () => askAboutScreen() });
    items.push(
      "separator",
      { label: "New shell", icon: "plus", disabled: tabs.length >= max, onClick: () => newShell() },
      { label: "Close shell", icon: "close", onClick: () => active && void closeTab(active) },
      "separator",
      { label: "Settings…", icon: "settings", onClick: () => toggleSettings() },
    );
    contextMenu(x, y, items, { ariaLabel: "Terminal" });
  }

  function updateTab(tab: Tab): void {
    const view = tab.view;
    const info = view?.info;
    if (info && info.id !== tab.known) {
      // A shell that was started here.
      tab.known = info.id;
      keepPlace();
    }
    const program = info ? (programs.get(info.id) ?? info.program) : "";
    tab.label.textContent = info ? tabLabel({ number: info.number, program }, names[info.id]) : "…";
    tab.button.dataset.phase = view?.phase ?? "loading";
    tab.button.title = info ? `Shell ${info.number}${isBusy(program) ? ` — ${program} running` : ""}` : "New shell";
    newButton.disabled = tabs.length >= max;
    if (tab === active) renderStatus();
  }

  function select(tab: Tab | null): void {
    show(tab);
    tab?.view?.focus();
    if (tab === null || idOf(tab)) keepPlace();
  }

  function show(tab: Tab | null): void {
    if (active !== tab && !findBar.classList.contains("hidden")) {
      active?.view?.find("");
      findBar.classList.add("hidden");
    }
    active = tab;
    if (tab) delete tab.button.dataset.news;
    for (const t of tabs) {
      const on = t === tab;
      t.view?.setVisible(on);
      t.button.classList.toggle("is-active", on);
      t.button.setAttribute("aria-selected", String(on));
      t.button.tabIndex = on ? 0 : -1;
    }
    empty.classList.toggle("hidden", tabs.length > 0);
    tab?.button.scrollIntoView({ block: "nearest", inline: "nearest" });
    renderStatus();
  }

  function addTab(session?: ShellInfo): Tab {
    const label = h("span", { class: "term-tab-label" }, "…");
    const close = h("span", { class: "term-tab-close", title: "Close shell", ariaHidden: true }, iconSvg("close", 11));
    const button = h("button", { class: "term-tab", type: "button", role: "tab" }, h("span", { class: "term-tab-dot", ariaHidden: true }), label, close) as HTMLButtonElement;
    const tab: Tab = { view: null, button, label, known: session?.id };
    button.addEventListener("click", (event) => {
      if (close.contains(event.target as Node)) {
        void closeTab(tab);
        return;
      }
      // Choosing a shell that moved to another window brings it back here.
      if (tab.view?.phase === "detached") tab.view.reattach();
      select(tab);
    });
    button.addEventListener("auxclick", (event) => {
      if (event.button === 1) void closeTab(tab);
    });
    button.addEventListener("dblclick", (event) => {
      event.stopPropagation();
      if (!close.contains(event.target as Node)) void rename(tab);
    });
    button.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      tabMenu(tab, event.clientX, event.clientY);
    });
    button.addEventListener("keydown", (event) => {
      if (event.key === "F2") void rename(tab);
      if (event.key === "Delete") void closeTab(tab);
      if (event.key === "ArrowRight" || event.key === "ArrowLeft") {
        const next = tabs[(tabs.indexOf(tab) + (event.key === "ArrowRight" ? 1 : tabs.length - 1)) % tabs.length];
        if (next) {
          select(next);
          next.button.focus();
        }
      }
    });
    tabs.push(tab);
    tabsEl.append(button);
    tab.view = mountShell({
      ctx,
      ...(session ? { session } : {}),
      prefs,
      theme,
      onChange: () => updateTab(tab),
      onNews: (kind) => onNews(tab, kind),
      onClose: () => void closeTab(tab),
      onShortcut,
      onContextMenu: (x, y) => {
        if (active !== tab) select(tab);
        contextMenuAt(x, y);
      },
    });
    stage.append(tab.view.el);
    updateTab(tab);
    return tab;
  }

  function newShell(): void {
    if (tabs.length >= max) {
      ctx.toast.info(`At most ${max} shells can be open at once`);
      return;
    }
    select(addTab());
  }

  async function closeTab(tab: Tab): Promise<void> {
    const view = tab.view;
    const info = view?.info;
    if (view && info && view.phase !== "ended") {
      const program = programs.get(info.id) ?? info.program;
      if (isBusy(program)) {
        const ok = await confirmDialog({
          title: "Close this shell?",
          message: `${program} is still running in shell ${info.number}. Closing the shell stops it.`,
          confirmLabel: "Close shell",
          danger: true,
          session: ctx.dialog("shell-close", { session: info.id }),
        });
        if (!ok) return;
      }
      try {
        await ctx.api.del(`/api/terminal/sessions/${info.id}`);
      } catch (error) {
        // Already gone is fine; anything else is worth saying.
        if (!/no longer open|not found/i.test(errorMessage(error))) ctx.toast.error(`Could not close the shell: ${errorMessage(error)}`);
      }
    }
    const next = dropTab(tab);
    select(next);
  }

  /** Take a tab away; returns the one in view then. */
  function dropTab(tab: Tab): Tab | null {
    tab.view?.detach();
    tab.button.remove();
    const index = tabs.indexOf(tab);
    if (index >= 0) tabs.splice(index, 1);
    if (active === tab) show(tabs[Math.min(index, tabs.length - 1)] ?? null);
    newButton.disabled = tabs.length >= max;
    return active;
  }

  function showPanel(overview: Overview | null, error?: string): void {
    closeSettings?.();
    bar.classList.add("hidden");
    stage.classList.add("hidden");
    statusBar.classList.add("hidden");
    keyRow.classList.add("hidden");
    panel.classList.remove("hidden");
    panel.replaceChildren();
    const command = overview?.enableCommand ?? "sudo rast terminal enable";
    window.clearTimeout(waitTimer);
    waitTimer = window.setTimeout(() => void load(), 5_000);
    const again = h("p", { class: "term-panel-live small faint", role: "status" }, h("span", { class: "spinner spinner-sm" }), " Opens by itself once it is ready.");
    if (overview?.reason === "docker") {
      panel.append(
        h("span", { class: "term-panel-icon" }, iconSvg("terminal", 30)),
        h("p", { class: "term-panel-title" }, "Terminal is not available"),
        h("p", { class: "muted" }, "Terminal needs Docker on this server, and it is not running. Ask an administrator."),
        again,
      );
      return;
    }
    if (error || overview?.reason === "error") {
      panel.append(
        h("span", { class: "term-panel-icon" }, iconSvg("terminal", 30)),
        h("p", { class: "term-panel-title" }, "Terminal is not answering"),
        h("p", { class: "muted" }, error ?? overview?.message ?? "The terminal helper did not answer."),
        again,
      );
      return;
    }
    const copy = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "Copy", ariaLabel: "Copy command" }, iconSvg("copy", 14));
    copy.addEventListener("click", () => {
      void copyText(command).then((ok) => (ok ? ctx.toast.success("Copied") : ctx.toast.error("Could not copy")));
    });
    panel.append(
      h("span", { class: "term-panel-icon" }, iconSvg("terminal", 30)),
      h("p", { class: "term-panel-title" }, "Terminal is off"),
      h("p", { class: "muted" }, "Root shells in the browser are turned on from the server itself, once. Run this on the server:"),
      h("div", { class: "term-command" }, h("code", {}, command), copy),
      again,
      h("p", { class: "small faint" }, "Turn it off again with sudo rast terminal disable."),
    );
  }

  async function poll(): Promise<void> {
    window.clearTimeout(pollTimer);
    if (disposed) return;
    try {
      const overview = await ctx.api.get<Overview>("/api/terminal");
      if (disposed || !overview.available) return;
      const shells = parseShellList(overview.sessions);
      programs.clear();
      for (const shell of shells) programs.set(shell.id, shell.program);
      const open = new Set(shells.map((shell) => shell.id));
      const gone = Object.keys(names).filter((id) => !open.has(id));
      if (gone.length) storeNames(Object.fromEntries(Object.entries(names).filter(([id]) => open.has(id))));
      // Shells closed or ended elsewhere end here too.
      for (const tab of tabs) {
        const id = tab.view?.info?.id;
        if (id && !open.has(id) && tab.view?.phase !== "ready" && tab.view?.phase !== "ended") tab.view?.markEnded();
      }
      // Shells another window or device opened show up as tabs, on both. A
      // shell this window is still starting has no id yet: the next listing
      // places it.
      if (!tabs.some((tab) => !tab.view?.info)) {
        const shown = new Set(tabs.map((tab) => tab.view?.info?.id).filter(Boolean));
        for (const shell of shells) {
          if (shown.has(shell.id) || tabs.length >= max) continue;
          addTab(shell).view?.setVisible(false);
        }
        arrange();
        if (!active && tabs[0]) show(tabs[0]);
        empty.classList.toggle("hidden", tabs.length > 0);
      }
      for (const tab of tabs) updateTab(tab);
    } catch {
      /* the next poll tries again */
    } finally {
      if (!disposed) pollTimer = window.setTimeout(() => void poll(), POLL_MS);
    }
  }

  /** Sandboxes, the first time: the image is built on the server. */
  function showSetup(overview: Overview): void {
    closeSettings?.();
    bar.classList.add("hidden");
    stage.classList.add("hidden");
    statusBar.classList.add("hidden");
    keyRow.classList.add("hidden");
    panel.classList.remove("hidden");
    panel.replaceChildren();
    if (overview.image === "failed") {
      const retry = h("button", { class: "btn btn-primary btn-sm", type: "button", onClick: () => void startSetup() }, iconSvg("refresh", 13), h("span", {}, "Try again"));
      panel.append(
        h("span", { class: "term-panel-icon" }, iconSvg("terminal", 30)),
        h("p", { class: "term-panel-title" }, "Terminal could not be set up"),
        h("p", { class: "muted" }, overview.imageError || "Preparing the sandbox failed."),
        retry,
      );
      return;
    }
    panel.append(
      h("span", { class: "term-panel-icon term-setup-spin" }, iconSvg("refresh", 26)),
      h("p", { class: "term-panel-title" }, "Setting up Terminal"),
      h("p", { class: "muted" }, "The server is preparing the sandbox your shells run in. This happens once and can take a few minutes; you can close this window and come back."),
    );
    window.clearTimeout(setupTimer);
    setupTimer = window.setTimeout(() => void load(), SETUP_POLL_MS);
  }

  async function startSetup(): Promise<void> {
    try {
      const state = await ctx.api.post<Pick<Overview, "image" | "imageError">>("/api/terminal/setup");
      if (disposed) return;
      if (state.image === "ready") void load();
      else showSetup({ available: true, mode: "sandbox", ...state });
    } catch (error) {
      if (!disposed) showPanel(null, errorMessage(error));
    }
  }

  async function load(): Promise<void> {
    window.clearTimeout(setupTimer);
    window.clearTimeout(waitTimer);
    let overview: Overview;
    try {
      overview = await ctx.api.get<Overview>("/api/terminal");
    } catch (error) {
      if (!disposed) showPanel(null, errorMessage(error));
      return;
    }
    if (disposed) return;
    if (!overview.available) {
      showPanel(overview);
      return;
    }
    if (overview.mode === "sandbox" && overview.image !== "ready") {
      if (overview.image === "missing") void startSetup();
      else showSetup(overview);
      return;
    }
    max = overview.max ?? max;
    panel.classList.add("hidden");
    bar.classList.remove("hidden");
    stage.classList.remove("hidden");
    statusBar.classList.remove("hidden");
    keyRow.classList.remove("hidden");
    if (overview.shellUser) {
      const sandboxed = overview.mode === "sandbox";
      userBadge.textContent = sandboxed ? `${overview.shellUser} · sandbox` : overview.shellUser;
      userBadge.title = sandboxed ? sandboxSummary(overview.limits) : "Shells run as this account on the server";
      userBadge.classList.toggle("is-root", !sandboxed && overview.shellUser === "root");
      userBadge.classList.remove("hidden");
    }
    if (tabs.length === 0) {
      const sessions = parseShellList(overview.sessions);
      for (const session of sessions) programs.set(session.id, session.program);
      if (sessions.length) {
        for (const session of sessions) addTab(session).view?.setVisible(false);
        arrange();
        if (!active) show(tabs[0] ?? null);
        active?.view?.focus();
      } else if (!ctx.elsewhere) {
        newShell();
      }
    }
    placed = true;
    renderStatus();
    // load() runs again after the setup screen or a lost helper: one poll loop.
    window.clearTimeout(pollTimer);
    // (A shell that starts on another page shows here in a moment.)
    pollTimer = window.setTimeout(() => void poll(), tabs.length ? POLL_MS : 2_000);
  }

  // Shells opened, closed or ended in another window or on another device
  // (and after a lost connection) list again here at once.
  let placed = false;
  const realtime = getRealtime(ctx.events);
  const relist = debounceTask(() => {
    if (disposed) return;
    if (placed) void poll();
    else if (!panel.classList.contains("hidden")) void load();
  }, 250);
  const stopRealtime = [
    realtime.on("terminal.changed", () => relist.run()),
    realtime.onResync(() => {
      wake();
      relist.run();
    }),
    // "Desktop" colours follow the desktop's light or dark theme.
    ctx.store.subscribe(() => {
      if (prefs.theme === "auto" && resolveTerminalTheme("auto", desktopTheme()) !== theme) applyPrefs();
    }),
  ];

  /** The connection may be back: shells that wait for it try at once. */
  function wake(): void {
    for (const tab of tabs) tab.view?.wake();
  }
  const onVisible = (): void => {
    if (document.visibilityState === "visible") wake();
  };
  window.addEventListener("online", wake);
  document.addEventListener("visibilitychange", onVisible);

  ctx.setTitle("Terminal");
  void load();
  ctx.onPlace((params) => follow(parsePlace(params)));
  ctx.onDialog("shell-name", (params) => {
    const id = ((params ?? {}) as { session?: unknown }).session;
    const tab = tabs.find((candidate) => candidate.view?.info?.id === id);
    if (tab) void rename(tab);
  });
  ctx.onReopen(() => active?.view?.focus());
  // "Close this shell?" opens again only while that shell still runs
  // something (otherwise opening it again would close the shell unasked).
  ctx.onDialog("shell-close", (params) => {
    const id = ((params ?? {}) as { session?: unknown }).session;
    if (typeof id !== "string") return;
    let tries = 0;
    const look = (): void => {
      if (disposed) return;
      const tab = tabs.find((candidate) => candidate.view?.info?.id === id);
      const info = tab?.view?.info;
      if (tab && info && tab.view?.phase !== "ended") {
        if (isBusy(programs.get(info.id) ?? info.program)) void closeTab(tab);
        return;
      }
      tries += 1;
      if (tries < 20) window.setTimeout(look, 250); // the shells are still connecting
    };
    look();
  });

  return {
    destroy() {
      disposed = true;
      closeSettings?.();
      window.removeEventListener("online", wake);
      document.removeEventListener("visibilitychange", onVisible);
      relist.cancel();
      for (const stop of stopRealtime) stop();
      window.clearTimeout(pollTimer);
      window.clearTimeout(waitTimer);
      window.clearTimeout(setupTimer);
      // Closing the window only detaches: the shells keep running.
      for (const tab of tabs) tab.view?.detach();
      tabs.length = 0;
    },
  };
}
