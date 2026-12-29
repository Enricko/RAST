// Global Desktop Command Palette (Ctrl+Shift+P / Alt+K / Ctrl+K on desktop):
// Spotlight/Raycast-style quick launcher for switching open windows, launching
// apps, snapping/arranging windows, toggling fullscreen keyboard lock on
// Windows, and jumping to system settings.

import { findPages } from "../apps/controlpanel/pages";
import type { AppDefinition } from "../core/app";
import { h, onPointed } from "../core/dom";
import { appIconSvg, iconSvg } from "../core/icons";
import type { WindowInfo, WindowManager } from "../core/wm";
import { rankEntries } from "./palette-match";
import { orderWindowsMru } from "./window-switcher";

export interface PaletteCommand {
  id: string;
  group: "Open Windows" | "Applications" | "Settings" | "Window Actions" | "System";
  title: string;
  subtitle?: string;
  shortcut?: string;
  keywords?: string;
  iconEl: () => SVGSVGElement;
  run: () => void;
}

export interface CommandPaletteOptions {
  host: HTMLElement;
  wm: WindowManager;
  visibleApps: () => AppDefinition[];
  openApp: (appId: string, params?: unknown) => void;
  isAdmin: () => boolean;
  actions: {
    showDesktop: () => void;
    openTaskView: () => void;
    toggleFullscreen: () => void;
    isFullscreen: () => boolean;
    fullscreenSupported: () => boolean;
    toggleTheme: () => void;
    showShortcuts: () => void;
    showPersonalize: () => void;
    showDisplay: () => void;
    showAbout: () => void;
  };
}

export interface CommandPalette {
  isOpen(): boolean;
  open(): void;
  close(): void;
  toggle(): void;
  destroy(): void;
}

/** Most Control Panel places listed for one query. */
const MAX_SETTINGS = 6;

export function createCommandPalette(o: CommandPaletteOptions): CommandPalette {
  const { host, wm } = o;
  let overlay: HTMLElement | null = null;
  let inputEl: HTMLInputElement | null = null;
  let listEl: HTMLElement | null = null;
  let allCommands: PaletteCommand[] = [];
  let filtered: PaletteCommand[] = [];
  let selected = 0;

  function buildCommands(): PaletteCommand[] {
    const out: PaletteCommand[] = [];

    // 1. Open Windows (MRU order)
    const wins: WindowInfo[] = orderWindowsMru(wm);
    for (const w of wins) {
      const state = w.minimized ? "Minimized" : w.maximized ? "Maximized" : w.focused ? "Active" : "Open";
      out.push({
        id: `win:${w.id}`,
        group: "Open Windows",
        title: w.title || w.appId,
        subtitle: state,
        keywords: `window switch focus ${w.appId}`,
        iconEl: () => appIconSvg(w.appId, w.icon || "grid", 18),
        run: () => wm.activate(w.id),
      });
    }

    // 2. Applications
    for (const app of o.visibleApps()) {
      out.push({
        id: `app:${app.id}`,
        group: "Applications",
        title: app.name,
        subtitle: app.description || "Open application",
        keywords: `app launch open ${app.id} ${app.name}`,
        iconEl: () => appIconSvg(app.id, app.icon || "grid", 18),
        run: () => o.openApp(app.id),
      });
    }

    // 3. Window Actions
    const focused = wm.focusedWindowId();
    if (focused) {
      out.push(
        {
          id: "act:snap-left",
          group: "Window Actions",
          title: "Snap active window left",
          shortcut: "Alt+Shift+←",
          keywords: "tile half left",
          iconEl: () => iconSvg("pane", 16),
          run: () => wm.snapTo(focused, { x: 0, y: 0, w: 0.5, h: 1 }, { layout: "halves" }),
        },
        {
          id: "act:snap-right",
          group: "Window Actions",
          title: "Snap active window right",
          shortcut: "Alt+Shift+→",
          keywords: "tile half right",
          iconEl: () => iconSvg("pane", 16),
          run: () => wm.snapTo(focused, { x: 0.5, y: 0, w: 0.5, h: 1 }, { layout: "halves" }),
        },
        {
          id: "act:maximize",
          group: "Window Actions",
          title: "Maximize / restore active window",
          shortcut: "Ctrl+Alt+Enter",
          keywords: "full restore",
          iconEl: () => iconSvg("maximize", 16),
          run: () => wm.toggleMaximize(focused),
        },
        {
          id: "act:minimize",
          group: "Window Actions",
          title: "Minimize active window",
          shortcut: "Alt+M",
          keywords: "hide",
          iconEl: () => iconSvg("minimize", 16),
          run: () => wm.minimize(focused),
        },
        {
          id: "act:close",
          group: "Window Actions",
          title: "Close active window",
          shortcut: "Alt+W",
          keywords: "quit exit",
          iconEl: () => iconSvg("close", 16),
          run: () => wm.close(focused),
        },
      );
    }

    out.push(
      {
        id: "act:task-view",
        group: "Window Actions",
        title: "Open Task View",
        subtitle: "View and switch all open windows",
        shortcut: "Ctrl+Alt+Tab",
        keywords: "mission control overview windows",
        iconEl: () => iconSvg("sessions", 16),
        run: () => o.actions.openTaskView(),
      },
      {
        id: "act:show-desktop",
        group: "Window Actions",
        title: "Show desktop / restore windows",
        shortcut: "Alt+D",
        keywords: "minimize all desktop",
        iconEl: () => iconSvg("monitor", 16),
        run: () => o.actions.showDesktop(),
      },
    );

    // 4. System & Settings
    if (o.actions.fullscreenSupported()) {
      out.push({
        id: "sys:fullscreen",
        group: "System",
        title: o.actions.isFullscreen() ? "Exit full screen" : "Enter full screen (enables Windows Alt+Tab lock)",
        subtitle: "Locks browser OS shortcuts like Alt+Tab inside RAST",
        shortcut: "Ctrl+Shift+F",
        keywords: "windows alt tab keyboard lock fullscreen",
        iconEl: () => iconSvg(o.actions.isFullscreen() ? "fullscreen-exit" : "fullscreen", 16),
        run: () => o.actions.toggleFullscreen(),
      });
    }
    out.push(
      {
        id: "sys:shortcuts",
        group: "System",
        title: "Keyboard shortcuts & custom keybindings",
        subtitle: "View or customize Windows/macOS shortcuts",
        shortcut: "?",
        keywords: "keys hotkeys bind customize windows",
        iconEl: () => iconSvg("grid", 16),
        run: () => o.actions.showShortcuts(),
      },
      {
        id: "sys:theme",
        group: "System",
        title: "Toggle Light / Dark theme",
        keywords: "appearance dark mode light mode",
        iconEl: () => iconSvg("moon", 16),
        run: () => o.actions.toggleTheme(),
      },
      {
        id: "sys:personalize",
        group: "System",
        title: "Personalize desktop & wallpaper",
        keywords: "theme wallpaper taskbar",
        iconEl: () => iconSvg("palette", 16),
        run: () => o.actions.showPersonalize(),
      },
      {
        id: "sys:display",
        group: "System",
        title: "Display & zoom settings",
        keywords: "scale resolution dpi",
        iconEl: () => iconSvg("monitor", 16),
        run: () => o.actions.showDisplay(),
      },
      {
        id: "sys:about",
        group: "System",
        title: "About RAST",
        keywords: "version info",
        iconEl: () => iconSvg("info", 16),
        run: () => o.actions.showAbout(),
      },
    );

    return out;
  }

  /** Control Panel's pages and settings that match, as the start menu finds them. */
  function settingCommands(query: string): PaletteCommand[] {
    if (!o.visibleApps().some((app) => app.id === "controlpanel")) return [];
    return findPages(query, o.isAdmin())
      .slice(0, MAX_SETTINGS)
      .map((hit) => {
        const { tab, section, row } = hit;
        const place = hit.sub ? `${hit.page} › ${hit.sub}` : hit.page;
        return {
          id: `set:${tab}:${section ?? ""}:${row ?? ""}`,
          group: "Settings",
          title: row ?? place,
          subtitle: row ? `Control Panel › ${place}` : "Control Panel",
          keywords: query,
          iconEl: () => iconSvg(hit.icon, 18),
          run: () => o.openApp("controlpanel", { tab, ...(section ? { section } : {}), ...(row ? { row } : {}) }),
        };
      });
  }

  function renderList(): void {
    if (!listEl) return;
    const q = inputEl?.value.trim() ?? "";
    if (!q) {
      filtered = allCommands.slice(0, 18);
    } else {
      filtered = rankEntries([...allCommands, ...settingCommands(q)], q, 24);
    }
    selected = Math.min(selected, Math.max(0, filtered.length - 1));

    if (filtered.length === 0) {
      listEl.replaceChildren(h("div", { class: "cmdpal-empty" }, `No matching windows, apps, or commands for “${q}”.`));
      return;
    }

    const nodes: HTMLElement[] = [];
    let lastGroup = "";
    filtered.forEach((cmd, idx) => {
      if (cmd.group !== lastGroup) {
        nodes.push(h("div", { class: "cmdpal-group" }, cmd.group));
        lastGroup = cmd.group;
      }
      const row = h(
        "button",
        {
          class: `cmdpal-item${idx === selected ? " is-selected" : ""}`,
          type: "button",
          role: "option",
          ariaSelected: idx === selected,
          onClick: () => execute(idx),
        },
        h("span", { class: "cmdpal-icon" }, cmd.iconEl()),
        h(
          "span",
          { class: "cmdpal-text" },
          h("span", { class: "cmdpal-title" }, cmd.title),
          cmd.subtitle ? h("span", { class: "cmdpal-sub" }, cmd.subtitle) : null,
        ),
        cmd.shortcut ? h("kbd", { class: "cmdpal-key" }, cmd.shortcut) : null,
      );
      onPointed(row, () => {
        if (selected !== idx) {
          selected = idx;
          markSelected();
        }
      });
      nodes.push(row);
    });
    listEl.replaceChildren(...nodes);
    markSelected();
  }

  function markSelected(): void {
    if (!listEl) return;
    const rows = listEl.querySelectorAll<HTMLElement>(".cmdpal-item");
    rows.forEach((el, i) => {
      const on = i === selected;
      el.classList.toggle("is-selected", on);
      el.setAttribute("aria-selected", String(on));
      if (on) el.scrollIntoView({ block: "nearest" });
    });
  }

  function execute(idx: number): void {
    const cmd = filtered[idx];
    if (!cmd) return;
    close();
    cmd.run();
  }

  function close(): void {
    if (!overlay) return;
    overlay.remove();
    overlay = null;
    inputEl = null;
    listEl = null;
    filtered = [];
    selected = 0;
  }

  function open(): void {
    if (overlay) {
      inputEl?.focus();
      inputEl?.select();
      return;
    }
    allCommands = buildCommands();
    selected = 0;
    inputEl = h("input", {
      class: "cmdpal-input",
      type: "search",
      placeholder: "Switch window, launch app, or run command…",
      ariaLabel: "Command palette search",
      autocomplete: "off",
      spellcheck: false,
    });
    listEl = h("div", { class: "cmdpal-list", role: "listbox", ariaLabel: "Commands" });
    const box = h(
      "div",
      { class: "cmdpal-box" },
      h("div", { class: "cmdpal-head" }, iconSvg("search", 16), inputEl, h("kbd", { class: "cmdpal-esc" }, "Esc")),
      listEl,
      h(
        "div",
        { class: "cmdpal-foot" },
        h("span", {}, "↑ ↓ navigate · Enter run · Esc close"),
        h("span", {}, "Ctrl+Shift+P / Alt+K"),
      ),
    );
    overlay = h("div", { class: "cmdpal-overlay", role: "dialog", ariaModal: true, ariaLabel: "Command Palette" }, box);
    overlay.addEventListener("pointerdown", (ev) => {
      if (ev.target === overlay) close();
    });
    inputEl.addEventListener("input", () => {
      selected = 0;
      renderList();
    });
    inputEl.addEventListener("keydown", (ev) => {
      if (ev.key === "ArrowDown") {
        ev.preventDefault();
        if (filtered.length) {
          selected = (selected + 1) % filtered.length;
          markSelected();
        }
      } else if (ev.key === "ArrowUp") {
        ev.preventDefault();
        if (filtered.length) {
          selected = (selected - 1 + filtered.length) % filtered.length;
          markSelected();
        }
      } else if (ev.key === "Enter") {
        ev.preventDefault();
        execute(selected);
      } else if (ev.key === "Escape") {
        ev.preventDefault();
        ev.stopPropagation();
        close();
      }
    });
    host.appendChild(overlay);
    renderList();
    requestAnimationFrame(() => inputEl?.focus());
  }

  return {
    isOpen: () => overlay !== null,
    open,
    close,
    toggle: () => (overlay ? close() : open()),
    destroy: () => close(),
  };
}
