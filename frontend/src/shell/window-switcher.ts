// Windows Alt+Tab / Shift+Tab Window Switcher HUD and macOS Mission Control /
// Windows Task View overlay for RAST's desktop shell.

import { h } from "../core/dom";
import { appIconSvg, iconSvg } from "../core/icons";
import type { WindowInfo, WindowManager } from "../core/wm";

export interface SwitcherOptions {
  host: HTMLElement;
  wm: WindowManager;
  onShowDesktop: () => void;
  onOpenStart: () => void;
}

export interface WindowSwitcher {
  /** True when either the compact Switcher HUD or Task View is open. */
  isOpen(): boolean;
  /** True when the full Task View / Mission Control overlay is open. */
  isTaskViewOpen(): boolean;
  /** Open or step through the compact Alt+Tab / Shift+Tab switcher. */
  step(direction: 1 | -1, holdKey: "Shift" | "Alt" | null): void;
  /** Toggle or open the full Task View / Mission Control overview. */
  toggleTaskView(force?: boolean): void;
  /** Close any open switcher overlay (commit = activate highlighted window). */
  close(commit?: boolean): void;
  /** Handle keydown while open (also callable from bridged same-origin iframes). */
  handleKeyDown(event: KeyboardEvent): boolean;
  /** Handle keyup (commits Shift/Alt hold-release switching, also from bridged iframes). */
  handleKeyUp(event: KeyboardEvent): boolean;
  destroy(): void;
}

/** Order open windows by most-recently-focused first (MRU stack order). */
export function orderWindowsMru(wm: WindowManager): WindowInfo[] {
  const stack = wm.stackOrder();
  const rank = new Map<string, number>();
  stack.forEach((id, i) => rank.set(id, i));
  return wm
    .list()
    .sort((a, b) => {
      if (a.focused !== b.focused) return a.focused ? -1 : 1;
      if (a.minimized !== b.minimized) return a.minimized ? 1 : -1;
      return (rank.get(b.id) ?? -1) - (rank.get(a.id) ?? -1);
    });
}

function windowStateLabel(win: WindowInfo): string {
  if (win.minimized) return "Minimized";
  if (win.maximized) return "Maximized";
  if (win.tiled === "left") return "Snapped left";
  if (win.tiled === "right") return "Snapped right";
  if (win.snapped) return "Snapped";
  if (win.focused) return "Active";
  return "";
}

export function createWindowSwitcher(options: SwitcherOptions): WindowSwitcher {
  const { host, wm } = options;
  let mode: "closed" | "hud" | "taskview" = "closed";
  let items: WindowInfo[] = [];
  let selected = 0;
  let holdKey: "Shift" | "Alt" | null = null;
  let overlay: HTMLElement | null = null;

  function clearOverlay(): void {
    if (overlay) {
      overlay.remove();
      overlay = null;
    }
    mode = "closed";
    holdKey = null;
    items = [];
    selected = 0;
  }

  function close(commit = false): void {
    const picked = commit ? items[selected] : undefined;
    clearOverlay();
    if (picked) {
      wm.activate(picked.id);
    }
  }

  function renderHud(): void {
    if (!overlay || mode !== "hud") return;
    const list = h("div", { class: "switcher-list", role: "listbox", ariaLabel: "Switch window" });
    items.forEach((win, i) => {
      const state = windowStateLabel(win);
      const card = h(
        "button",
        {
          class: `switcher-item${i === selected ? " is-selected" : ""}${win.minimized ? " is-minimized" : ""}`,
          type: "button",
          role: "option",
          ariaSelected: i === selected,
          onClick: () => {
            selected = i;
            close(true);
          },
        },
        h("span", { class: "switcher-icon" }, appIconSvg(win.appId, win.icon || "grid", 30)),
        h("span", { class: "switcher-title" }, win.title || win.appId),
        state ? h("span", { class: "switcher-state" }, state) : null,
      );
      card.addEventListener("pointerenter", () => {
        if (selected !== i) {
          selected = i;
          updateSelectedClass();
        }
      });
      list.appendChild(card);
    });
    const activeWin = items[selected];
    const hint = holdKey
      ? `Release ${holdKey} to switch · ← → move · Esc cancel`
      : "Enter to switch · ← → move · Esc cancel";
    const dock = h(
      "div",
      { class: "switcher-dock" },
      list,
      h(
        "div",
        { class: "switcher-foot" },
        h("span", { class: "switcher-active-name" }, activeWin?.title ?? ""),
        h("span", { class: "switcher-hint" }, hint),
      ),
    );
    overlay.replaceChildren(dock);
    overlay.querySelector(".switcher-item.is-selected")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }

  function renderTaskView(): void {
    if (!overlay || mode !== "taskview") return;
    items = orderWindowsMru(wm);
    if (items.length === 0) selected = 0;
    else selected = Math.min(selected, items.length - 1);

    const head = h(
      "div",
      { class: "taskview-head" },
      h(
        "div",
        { class: "taskview-title-group" },
        h("h2", { class: "taskview-title" }, "Task View"),
        h(
          "span",
          { class: "taskview-count" },
          items.length === 1 ? "1 open window" : `${items.length} open windows`,
        ),
      ),
      h(
        "div",
        { class: "taskview-actions" },
        h(
          "button",
          {
            class: "btn btn-sm",
            type: "button",
            onClick: () => {
              close(false);
              options.onShowDesktop();
            },
          },
          iconSvg("monitor", 14),
          "Show desktop",
        ),
        h(
          "button",
          {
            class: "btn btn-sm btn-primary",
            type: "button",
            onClick: () => {
              close(false);
              options.onOpenStart();
            },
          },
          iconSvg("apps", 14),
          "Open app",
        ),
        h(
          "button",
          {
            class: "btn btn-sm btn-ghost",
            type: "button",
            ariaLabel: "Close Task View",
            onClick: () => close(false),
          },
          iconSvg("close", 15),
        ),
      ),
    );

    let content: HTMLElement;
    if (items.length === 0) {
      content = h(
        "div",
        { class: "taskview-empty" },
        h("p", {}, "Open apps from Start and they appear here for quick switching."),
        h(
          "button",
          {
            class: "btn btn-primary",
            type: "button",
            onClick: () => {
              close(false);
              options.onOpenStart();
            },
          },
          iconSvg("apps", 15),
          "Open Start menu",
        ),
      );
    } else {
      const grid = h("div", { class: "taskview-grid", role: "listbox", ariaLabel: "Open windows" });
      items.forEach((win, i) => {
        const state = windowStateLabel(win);
        const closeBtn = h(
          "button",
          {
            class: "taskview-card-close",
            type: "button",
            title: `Close ${win.title}`,
            ariaLabel: `Close ${win.title}`,
            onClick: (event: MouseEvent) => {
              event.stopPropagation();
              wm.close(win.id);
              renderTaskView();
            },
          },
          iconSvg("close", 13),
        );
        const card = h(
          "div",
          {
            class: `taskview-card${i === selected ? " is-selected" : ""}${win.minimized ? " is-minimized" : ""}`,
            role: "option",
            tabIndex: 0,
            ariaSelected: i === selected,
            onClick: () => {
              selected = i;
              close(true);
            },
          },
          h(
            "div",
            { class: "taskview-card-top" },
            h("span", { class: "taskview-card-icon" }, appIconSvg(win.appId, win.icon || "grid", 20)),
            h("span", { class: "taskview-card-title" }, win.title || win.appId),
            i < 9 ? h("kbd", { class: "taskview-card-key" }, String(i + 1)) : null,
            closeBtn,
          ),
          h(
            "div",
            { class: "taskview-card-preview" },
            appIconSvg(win.appId, win.icon || "grid", 44),
            state ? h("span", { class: "taskview-card-state" }, state) : null,
          ),
        );
        card.addEventListener("pointerenter", () => {
          if (selected !== i) {
            selected = i;
            updateSelectedClass();
          }
        });
        grid.appendChild(card);
      });
      content = grid;
    }

    const foot = h(
      "div",
      { class: "taskview-foot" },
      "↑ ↓ ← → choose · Enter open · 1–9 jump · Delete close · Esc exit",
    );
    overlay.replaceChildren(h("div", { class: "taskview-shell" }, head, content, foot));
  }

  function updateSelectedClass(): void {
    if (!overlay) return;
    const selector = mode === "hud" ? ".switcher-item" : ".taskview-card";
    overlay.querySelectorAll<HTMLElement>(selector).forEach((el, idx) => {
      const on = idx === selected;
      el.classList.toggle("is-selected", on);
      el.setAttribute("aria-selected", String(on));
      if (on) el.scrollIntoView({ block: "nearest", inline: "nearest" });
    });
    const activeName = overlay.querySelector(".switcher-active-name");
    if (activeName) activeName.textContent = items[selected]?.title ?? "";
  }

  function step(direction: 1 | -1, nextHoldKey: "Shift" | "Alt" | null): void {
    if (mode === "taskview") {
      if (items.length === 0) return;
      selected = (selected + direction + items.length) % items.length;
      updateSelectedClass();
      return;
    }
    if (mode === "closed") {
      items = orderWindowsMru(wm);
      if (items.length === 0) {
        toggleTaskView(true);
        return;
      }
      mode = "hud";
      holdKey = nextHoldKey;
      selected = items.length > 1 ? (direction > 0 ? 1 : items.length - 1) : 0;
      overlay = h("div", { class: "switcher-backdrop", role: "dialog", ariaLabel: "Window switcher" });
      overlay.addEventListener("pointerdown", (event) => {
        if (event.target === overlay) close(false);
      });
      host.appendChild(overlay);
      renderHud();
      return;
    }
    // Already open in HUD mode: advance selection.
    if (nextHoldKey) holdKey = nextHoldKey;
    if (items.length === 0) return;
    selected = (selected + direction + items.length) % items.length;
    updateSelectedClass();
  }

  function toggleTaskView(force?: boolean): void {
    const wantOpen = force !== undefined ? force : mode !== "taskview";
    if (!wantOpen) {
      if (mode === "taskview") close(false);
      return;
    }
    clearOverlay();
    mode = "taskview";
    items = orderWindowsMru(wm);
    selected = items.length > 1 ? 1 : 0;
    overlay = h("div", { class: "taskview-backdrop", role: "dialog", ariaLabel: "Task View" });
    overlay.addEventListener("pointerdown", (event) => {
      if (event.target === overlay) close(false);
    });
    host.appendChild(overlay);
    renderTaskView();
  }

  // Handle keydown/keyup while switcher or Task View is open (returns true if consumed).
  const handleKeyDown = (event: KeyboardEvent): boolean => {
    if (mode === "closed") return false;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      close(false);
      return true;
    }
    if (event.key === "Enter" || event.key === " ") {
      if (items.length > 0) {
        event.preventDefault();
        event.stopPropagation();
        close(true);
        return true;
      }
      return false;
    }
    if (event.key === "ArrowRight" || event.key === "ArrowDown") {
      event.preventDefault();
      event.stopPropagation();
      if (items.length) {
        selected = (selected + 1) % items.length;
        updateSelectedClass();
      }
      return true;
    }
    if (event.key === "ArrowLeft" || event.key === "ArrowUp") {
      event.preventDefault();
      event.stopPropagation();
      if (items.length) {
        selected = (selected - 1 + items.length) % items.length;
        updateSelectedClass();
      }
      return true;
    }
    if (mode === "taskview") {
      if (event.key === "Tab") {
        event.preventDefault();
        event.stopPropagation();
        if (items.length) {
          selected = (selected + (event.shiftKey ? -1 : 1) + items.length) % items.length;
          updateSelectedClass();
        }
        return true;
      }
      if ((event.key === "Delete" || event.key === "Backspace") && items[selected]) {
        event.preventDefault();
        event.stopPropagation();
        wm.close(items[selected]!.id);
        renderTaskView();
        return true;
      }
      if (/^[1-9]$/.test(event.key) && !event.ctrlKey && !event.metaKey && !event.altKey) {
        const idx = Number(event.key) - 1;
        if (items[idx]) {
          event.preventDefault();
          event.stopPropagation();
          selected = idx;
          close(true);
          return true;
        }
      }
    }
    return false;
  };

  const handleKeyUp = (event: KeyboardEvent): boolean => {
    if (mode !== "hud" || !holdKey) return false;
    if ((holdKey === "Shift" && event.key === "Shift") || (holdKey === "Alt" && event.key === "Alt")) {
      event.preventDefault();
      close(true);
      return true;
    }
    return false;
  };

  const onBlur = (): void => {
    if (mode === "hud") close(true);
  };

  window.addEventListener("blur", onBlur);

  return {
    isOpen: () => mode !== "closed",
    isTaskViewOpen: () => mode === "taskview",
    step,
    toggleTaskView,
    close,
    handleKeyDown,
    handleKeyUp,
    destroy: () => {
      clearOverlay();
      window.removeEventListener("blur", onBlur);
    },
  };
}
