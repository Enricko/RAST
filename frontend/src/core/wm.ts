// Desktop window manager: move, resize, minimize, maximize, snap, close, focus.
//
// Windows are positioned absolutely inside the desktop layer. On small screens
// they fill the available space (the shell behaves like a mobile app switcher).
//
// Snapping works like Windows (see core/snap.ts for the layouts):
//   * drag a title bar to the left or right edge for a half, into a corner
//     for a quarter, to the top to maximize; near the top middle a bar of
//     layouts drops down and the slot under the pointer is where it goes;
//   * hover (or focus) the maximize button for the same layouts;
//   * after a window snaps, Snap Assist offers the other windows for the free
//     slots; windows snapped together are a snap group that fills the screen:
//     dragging the line between two of them resizes both, and a window that
//     leaves (dragged away, maximized or closed) gives its place to its
//     neighbours;
//   * dragging a snapped or maximized window away brings back its old size.
// The taskbar may sit on any edge: slots are shares of the window layer,
// which is the desktop without the taskbar.

import { displayFactor, onDisplayChange, stageSize } from "./display";
import { h } from "./dom";
import { followFrameFocus } from "./frame-focus";
import { appIconSvg, iconSvg } from "./icons";
import {
  edgeTarget,
  fillGap,
  fillsScreen,
  layoutsFor,
  moveEdge,
  newGroupId,
  otherSlots,
  overlapArea,
  sameRect,
  slotPixels,
  validSlot,
  type SnapLayout,
  type SnapRect,
  type SnapTarget,
} from "./snap";
import { WINDOW_CLOSING } from "./ui";

export interface WindowRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** How a window is shown when it is not minimized ("left"/"right": older sessions' halves). */
export type WindowState = "normal" | "maximized" | "left" | "right" | "snapped";

/** A snapped window's slot (shares of the desktop) and its snap group. */
export interface SnapPlace extends SnapRect {
  group?: string | null;
}

/**
 * Where a window is, independent of the screen it is shown on: its position
 * and size when neither maximized nor snapped (`null`: the default place),
 * its state and whether it is minimized. Saved with the desktop session.
 */
export interface WindowPlacement {
  rect: WindowRect | null;
  state: WindowState;
  minimized: boolean;
  /** The slot when `state` is "snapped". */
  snap?: SnapPlace | null;
  /** Somebody put it partly off the desktop: it stays there on every screen. */
  hangs?: boolean;
}

export interface WindowInfo {
  id: string;
  appId: string;
  title: string;
  icon: string;
  minimized: boolean;
  maximized: boolean;
  tiled: "left" | "right" | null;
  /** In a snap layout slot. */
  snapped: boolean;
  /** The snap group it shares the screen with. */
  snapGroup: string | null;
  focused: boolean;
}

export interface WindowHandle {
  id: string;
  appId: string;
  contentEl: HTMLElement;
  setTitle(title: string): void;
  setIcon(name: string): void;
  /**
   * Controls of the app's own in the title bar, after its icon (e.g. a web
   * page window's AutoSave switch); null takes them away.
   */
  setTitleTools?(tools: HTMLElement | null): void;
  close(): void;
  minimize(): void;
  toggleMaximize(): void;
  focus(): void;
  isMinimized(): boolean;
  isMaximized(): boolean;
  isClosed(): boolean;
  onResize(callback: () => void): () => void;
}

/**
 * Whether a press in the title bar lands on something with a use of its own.
 * The space around an app's tools moves the window like the rest of the bar,
 * and so does a tool marked `data-window-drag`.
 */
export function onTitleControl(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  if (target.closest(".win-control")) return true;
  if (!target.closest(".win-tools") || target.closest("[data-window-drag]")) return false;
  return target.closest("button, a, input, select, textarea, label, [role='tab']") !== null;
}

interface WindowRecord {
  id: string;
  appId: string;
  appIcon: string;
  el: HTMLElement;
  titlebar: HTMLElement;
  titleEl: HTMLElement;
  iconEl: HTMLElement;
  /** The app's own controls in the title bar (`setTitleTools`). */
  toolsEl: HTMLElement;
  contentEl: HTMLElement;
  minimized: boolean;
  maximized: boolean;
  /** The slot it is snapped to, and its snap group. */
  snap: { rect: SnapRect; group: string | null } | null;
  /** Position and size before it was maximized or snapped (dragging it away brings them back). */
  prevRect: WindowRect | null;
  maximizeButton: HTMLElement;
  /**
   * The placement on a desktop-sized screen while the window is shown full
   * screen on a phone (restored when the screen is large again, and saved
   * instead of the phone's full-screen layout).
   */
  desktopPlacement: Omit<WindowPlacement, "minimized"> | null;
  /** Its own place is partly off the desktop because somebody put it there. */
  hangs: boolean;
  /** Where somebody put it, while this screen is too small for that place. */
  wanted: WindowRect | null;
  defaultSize: { w: number; h: number };
  resizeCallbacks: Set<() => void>;
  closeCallbacks: Set<() => void>;
  cleanup: Array<() => void>;
  /** Somebody at another device drags or resizes it: it moves with them. */
  heldElsewhere: boolean;
  /** Ends the drag or resize that is going on here. */
  cancelMove: (() => void) | null;
}

/** Where a window is while it is dragged or resized: its place, or its slot in a snap group. */
export interface WindowFrame {
  rect?: WindowRect;
  slot?: SnapRect;
}

export interface WindowManagerOptions {
  /** Height reserved at the bottom (taskbar) when the host spans the viewport. */
  taskbarHeight?: number;
  onChange?: (windows: WindowInfo[]) => void;
  /** Somebody here starts to drag or resize a window, and lets go of it. */
  onGrab?: (id: string) => void;
  onRelease?: (id: string) => void;
  /** The window moved while it is held (at every step of the pointer). */
  onFrame?: (id: string, frame: WindowFrame) => void;
  /** The page in a window's frame took the focus: whether its window comes forward (it does, unless this says no). */
  onFrameFocus?: (frame: HTMLIFrameElement) => boolean;
}

const MOBILE_BREAKPOINT = 820;

const sameBox = (a: WindowRect, b: WindowRect): boolean => a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h;
/** Every window fills the screen here. */
export function isPhoneScreen(): boolean {
  return stageSize().width <= MOBILE_BREAKPOINT;
}

/** The least height of a window put under the pointer. */
const PLACED_LEAST_H = 420;
const DEFAULT_SIZE = { w: 940, h: 620 };
const MIN_SIZE = { w: 360, h: 260 };
/** Hovering the maximize button this long opens its layout menu. */
const FLYOUT_DELAY_MS = 450;
/** The menu stays this long after the pointer leaves it. */
const FLYOUT_HIDE_MS = 300;
/** Width of a layout's thumbnail (menu and bar). */
const THUMB_WIDTH = 84;

let windowSeq = 0;

export class WindowManager {
  private readonly host: HTMLElement;
  private readonly records = new Map<string, WindowRecord>();
  private zCounter = 10;
  private focusedId: string | null = null;
  private readonly options: WindowManagerOptions;
  private readonly stopDisplayWatch: () => void;
  /** Follows the layer itself (the taskbar moving to another edge resizes it). */
  private readonly hostObserver: ResizeObserver | null;
  private readonly resizeHandler: () => void;
  private resizeFrame: number | undefined;
  /** Stops bringing forward the window whose frame takes the focus. */
  private readonly stopFrameFocus: () => void;
  private cascade = 0;
  private snapPreview: HTMLElement | null = null;
  private snapTarget: SnapTarget | null = null;
  /** The layout bar shown while a window is dragged near the top. */
  private snapBar: HTMLElement | null = null;
  /** The maximize button's layout menu. */
  private flyout: { el: HTMLElement; id: string; hide: number | undefined } | null = null;
  private flyoutTimer: number | undefined;
  /** Snap Assist: the free slots of a group being filled. */
  private assist: { el: HTMLElement; group: string; slots: SnapRect[]; cleanup: () => void } | null = null;

  constructor(host: HTMLElement, options: WindowManagerOptions = {}) {
    this.host = host;
    this.options = options;
    this.resizeHandler = () => {
      if (this.resizeFrame !== undefined) return;
      this.resizeFrame = window.requestAnimationFrame(() => {
        this.resizeFrame = undefined;
        this.layoutAll();
      });
    };
    // The desktop size follows the display (resolution / scale), not the
    // browser viewport, so a scale change re-lays windows out like a resize.
    this.stopDisplayWatch = onDisplayChange(() => this.resizeHandler());
    window.addEventListener("resize", this.resizeHandler);
    this.hostObserver = typeof ResizeObserver === "function" ? new ResizeObserver(() => this.resizeHandler()) : null;
    this.hostObserver?.observe(host);
    // A click inside a window's frame (VS Code, phpMyAdmin, a web page)
    // brings that window forward too.
    this.stopFrameFocus = followFrameFocus(
      {
        addEventListener: (type, listener) => window.addEventListener(type, listener),
        removeEventListener: (type, listener) => window.removeEventListener(type, listener),
        setInterval: (handler, ms) => window.setInterval(handler, ms),
        clearInterval: (id) => window.clearInterval(id),
        setTimeout: (handler, ms) => window.setTimeout(handler, ms),
        activeElement: () => document.activeElement,
      },
      (active) => (active instanceof HTMLIFrameElement ? active : null),
      (frame) => {
        if (this.options.onFrameFocus?.(frame) === false) return;
        for (const record of this.records.values()) {
          if (!record.el.contains(frame)) continue;
          if (this.focusedId !== record.id) this.focus(record.id);
          return;
        }
      },
    );
  }

  get isMobile(): boolean {
    return isPhoneScreen();
  }

  open(
    app: {
      id: string;
      name: string;
      icon: string;
      defaultSize?: { w: number; h: number };
      minSize?: { w: number; h: number };
    },
    params: unknown,
    mount: (ctx: {
      contentEl: HTMLElement;
      window: WindowHandle;
      onResize: (cb: () => void) => () => void;
      onDispose: (cb: () => void) => () => void;
    }) => void | Promise<void>,
    options: {
      singleton?: boolean;
      placement?: WindowPlacement;
      /** Opened on another device: it comes on top here too, and the focus stays where it is. */
      background?: boolean;
    } = {},
  ): WindowHandle {
    if (options.singleton) {
      const existing = this.findByApp(app.id);
      if (existing) {
        if (!options.background) this.reveal(existing.id);
        return this.handle(existing);
      }
    }

    void params;
    const id = `win-${++windowSeq}`;
    const el = h("section", { class: "window entering", role: "dialog", ariaLabel: app.name });
    el.dataset.windowId = id;
    el.dataset.appId = app.id;
    el.tabIndex = -1;

    const iconEl = h("span", { class: "win-icon", dataset: { app: app.id } });
    iconEl.appendChild(appIconSvg(app.id, app.icon, 16));
    const titleEl = h("span", { class: "win-title" }, app.name);
    const toolsEl = h("div", { class: "win-tools", hidden: true });
    const maximizeButton = this.controlButton("maximize", "Maximize", () => this.toggleMaximize(id));
    maximizeButton.setAttribute("aria-haspopup", "menu");
    const titlebar = h(
      "header",
      { class: "win-titlebar" },
      iconEl,
      toolsEl,
      titleEl,
      h(
        "div",
        { class: "win-controls" },
        this.controlButton("minimize", "Minimize", () => this.minimize(id)),
        maximizeButton,
        this.controlButton("close", "Close", () => this.close(id)),
      ),
    );

    const contentEl = h("div", { class: "win-body" });
    el.appendChild(titlebar);
    el.appendChild(contentEl);
    for (const dir of ["n", "s", "e", "w", "ne", "nw", "se", "sw"]) {
      el.appendChild(h("div", { class: `win-resize win-resize-${dir}`, dataset: { dir } }));
    }

    const record: WindowRecord = {
      id,
      appId: app.id,
      appIcon: app.icon,
      el,
      titlebar,
      titleEl,
      iconEl,
      toolsEl,
      contentEl,
      minimized: false,
      maximized: false,
      snap: null,
      prevRect: null,
      maximizeButton,
      desktopPlacement: null,
      hangs: false,
      wanted: null,
      defaultSize: app.defaultSize ?? DEFAULT_SIZE,
      resizeCallbacks: new Set(),
      closeCallbacks: new Set(),
      cleanup: [],
      heldElsewhere: false,
      cancelMove: null,
    };
    this.records.set(id, record);
    this.host.appendChild(el);
    const size = app.defaultSize ?? DEFAULT_SIZE;
    const placement = options.placement;
    if (this.isMobile) {
      // Full screen here; a desktop-sized screen shows it as it was saved
      // (or in the default place, not at a phone's size).
      this.applyDefaultRect(record, size);
      record.desktopPlacement = {
        rect: placement?.rect ?? null,
        state: placement?.state ?? "normal",
        snap: placement?.snap ? { ...placement.snap } : null,
      };
    } else if (placement) {
      this.applyPlacement(record, placement, size);
    } else {
      this.applyDefaultRect(record, size);
    }
    if (placement?.minimized) {
      record.minimized = true;
      el.classList.add("is-minimized");
    }

    // Drag and resize.
    record.cleanup.push(this.attachDrag(record));
    record.cleanup.push(this.attachResize(record, app));
    record.cleanup.push(this.attachLayoutMenu(record));
    titlebar.addEventListener("dblclick", (event) => {
      if (onTitleControl(event.target)) return;
      this.toggleMaximize(id);
    });
    el.addEventListener("pointerdown", () => this.focus(id), { capture: true });

    const notifyResize = () => {
      for (const cb of record.resizeCallbacks) {
        try {
          cb();
        } catch (error) {
          console.error("resize callback failed", error);
        }
      }
    };
    const resizeObserver = new ResizeObserver(() => notifyResize());
    resizeObserver.observe(contentEl);
    record.cleanup.push(() => resizeObserver.disconnect());

    const handle = this.handle(record);
    const onResize = (cb: () => void) => {
      record.resizeCallbacks.add(cb);
      return () => record.resizeCallbacks.delete(cb);
    };
    const onDispose = (cb: () => void) => {
      // An app that finished loading after its window was closed still cleans up.
      if (handle.isClosed()) {
        queueMicrotask(cb);
        return () => {};
      }
      record.closeCallbacks.add(cb);
      return () => record.closeCallbacks.delete(cb);
    };

    if (record.minimized || options.background) {
      this.zCounter += 1;
      el.style.zIndex = String(this.zCounter);
    } else {
      this.focus(id);
    }
    this.emitChange();
    requestAnimationFrame(() => el.classList.remove("entering"));

    // Mount the application asynchronously; errors are shown inside the window.
    Promise.resolve(mount({ contentEl, window: handle, onResize, onDispose })).catch((error) => {
      console.error(`app ${app.id} failed to mount`, error);
      contentEl.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, "Application failed to start"),
          h("div", { class: "error-detail" }, String(error instanceof Error ? error.message : error)),
        ),
      );
    });

    // Re-apply mobile layout when the window was opened on a small screen.
    this.layout(record);
    return handle;
  }

  destroy(): void {
    this.stopFrameFocus();
    for (const record of this.records.values()) {
      for (const cb of record.closeCallbacks) {
        try {
          cb();
        } catch (error) {
          console.error("dispose callback failed", error);
        }
      }
      for (const cleanup of record.cleanup) {
        try {
          cleanup();
        } catch {
          /* ignore */
        }
      }
      record.el.remove();
    }
    this.records.clear();
    this.snapPreview?.remove();
    this.snapPreview = null;
    this.hideSnapBar();
    this.hideFlyout(true);
    this.closeAssist();
    window.removeEventListener("resize", this.resizeHandler);
    this.hostObserver?.disconnect();
    this.stopDisplayWatch();
    this.emitChange();
  }

  private controlButton(
    kind: "minimize" | "maximize" | "close",
    label: string,
    action: () => void,
  ): HTMLElement {
    const btn = h("button", { class: `win-control win-control-${kind}`, type: "button", ariaLabel: label });
    btn.appendChild(iconSvg(kind === "maximize" ? "maximize" : kind, 14));
    btn.addEventListener("click", (event) => {
      event.stopPropagation();
      action();
    });
    btn.addEventListener("pointerdown", (event) => event.stopPropagation());
    return btn;
  }

  private handle(record: WindowRecord): WindowHandle {
    const manager = this;
    return {
      id: record.id,
      appId: record.appId,
      contentEl: record.contentEl,
      setTitle(title: string) {
        record.titleEl.textContent = title;
        record.el.setAttribute("aria-label", title);
        manager.emitChange();
      },
      setIcon(name: string) {
        record.iconEl.replaceChildren(iconSvg(name, 18));
        record.appIcon = name;
        manager.emitChange();
      },
      setTitleTools(tools: HTMLElement | null) {
        record.toolsEl.replaceChildren(...(tools ? [tools] : []));
        record.toolsEl.hidden = !tools;
      },
      close() {
        manager.close(record.id);
      },
      minimize() {
        manager.minimize(record.id);
      },
      toggleMaximize() {
        manager.toggleMaximize(record.id);
      },
      focus() {
        manager.focus(record.id);
      },
      isMinimized() {
        return record.minimized;
      },
      isMaximized() {
        return record.maximized;
      },
      isClosed() {
        return !manager.records.has(record.id);
      },
      onResize(cb: () => void) {
        record.resizeCallbacks.add(cb);
        return () => record.resizeCallbacks.delete(cb);
      },
    };
  }

  /** The app's window, the one used last when it has several. */
  private findByApp(appId: string): WindowRecord | undefined {
    let found: WindowRecord | undefined;
    for (const record of this.records.values()) {
      if (record.appId === appId && (!found || Number(record.el.style.zIndex || 0) > Number(found.el.style.zIndex || 0))) found = record;
    }
    return found;
  }

  /** A place for a new window of the size of `like`, its title bar under a point of the page. */
  placeUnder(clientX: number, clientY: number, like: string | null): WindowPlacement {
    const record = like ? this.records.get(like) : undefined;
    const own = record ? (record.maximized || record.snap ? record.prevRect : this.rectOf(record)) : null;
    const bounds = this.bounds();
    const w = Math.min(own?.w ?? record?.defaultSize.w ?? DEFAULT_SIZE.w, bounds.w - 16);
    const point = this.localPoint(clientX, clientY);
    // Low on the screen it is less tall, so that its title bar is still where the pointer is.
    const below = Math.max(PLACED_LEAST_H, bounds.h - point.y + 18);
    const h = Math.min(own?.h ?? record?.defaultSize.h ?? DEFAULT_SIZE.h, bounds.h - 16, below);
    return {
      rect: {
        x: Math.max(0, Math.min(point.x - 90, bounds.w - w)),
        y: Math.max(0, Math.min(point.y - 18, bounds.h - h)),
        w,
        h,
      },
      state: "normal",
      minimized: false,
    };
  }

  /** Two windows share the screen, half each; the second one is in front. */
  sideBySide(left: string, right: string): void {
    for (const id of [left, right]) if (this.records.get(id)?.minimized) this.restore(id);
    this.snapTo(left, { x: 0, y: 0, w: 0.5, h: 1 }, { assist: false });
    this.snapTo(right, { x: 0.5, y: 0, w: 0.5, h: 1 }, { assist: false });
    this.focus(left);
    this.focus(right);
  }

  findWindow(appId: string): WindowHandle | null {
    const record = this.findByApp(appId);
    return record ? this.handle(record) : null;
  }

  focusedAppId(): string | null {
    if (!this.focusedId) return null;
    return this.records.get(this.focusedId)?.appId ?? null;
  }

  focusedWindowId(): string | null {
    return this.focusedId;
  }

  /** Restore a minimized window (if needed) and bring it to front. */
  activate(id: string): void {
    const record = this.records.get(id);
    if (!record) return;
    if (record.minimized) this.restore(id);
    this.focus(id);
  }

  /** Restore a maximized or snapped window back to floating; returns true if it changed state. */
  restoreFloating(id: string): boolean {
    const record = this.records.get(id);
    if (!record || this.isMobile) return false;
    if (record.maximized) {
      this.toggleMaximize(id);
      return true;
    }
    if (record.snap) {
      const prev = record.prevRect;
      this.unsnap(record);
      if (prev) this.setRect(record, prev);
      record.prevRect = null;
      record.resizeCallbacks.forEach((cb) => cb());
      this.emitChange();
      return true;
    }
    return false;
  }

  focus(id: string): void {
    const record = this.records.get(id);
    if (!record) return;
    this.releaseFrameFocus(record);
    this.focusedId = id;
    this.zCounter += 1;
    record.el.style.zIndex = String(this.zCounter);
    for (const other of this.records.values()) {
      other.el.classList.toggle("is-focused", other.id === id);
    }
    this.emitChange();
  }

  /** Bring a window forward, also from the taskbar. */
  reveal(id: string): void {
    if (this.records.get(id)?.minimized) this.restore(id);
    this.focus(id);
  }

  private restore(id: string): void {
    const record = this.records.get(id);
    if (!record) return;
    record.minimized = false;
    record.el.classList.remove("is-minimized");
    this.emitChange();
  }

  minimize(id: string): void {
    const record = this.records.get(id);
    if (!record) return;
    if (record.minimized) return;
    record.minimized = true;
    record.el.classList.add("is-minimized");
    if (this.focusedId === id) {
      this.focusedId = null;
      this.focusTopmost();
    }
    this.emitChange();
  }

  minimizeAll(): void {
    for (const record of this.records.values()) {
      record.minimized = true;
      record.el.classList.add("is-minimized");
    }
    this.focusedId = null;
    this.emitChange();
  }

  toggleMinimize(id: string): void {
    const record = this.records.get(id);
    if (!record) return;
    if (record.minimized) {
      this.restore(id);
      this.focus(id);
    } else if (this.focusedId === id) {
      this.minimize(id);
    } else {
      this.focus(id);
    }
  }

  toggleMaximize(id: string): void {
    const record = this.records.get(id);
    if (!record) return;
    if (this.isMobile) {
      // On mobile windows are always fullscreen; toggling minimizes instead.
      this.minimize(id);
      return;
    }
    this.hideFlyout(true);
    if (record.maximized) {
      record.maximized = false;
      record.el.classList.remove("is-maximized");
      if (record.prevRect) this.setRect(record, record.prevRect);
      record.prevRect = null;
    } else {
      this.maximizeRecord(record);
    }
    record.resizeCallbacks.forEach((cb) => cb());
    this.emitChange();
  }

  /** Fill the desktop (a snapped window leaves its slot and group first). */
  private maximizeRecord(record: WindowRecord): void {
    if (record.snap) this.unsnap(record);
    else if (!record.maximized) record.prevRect = this.rectOf(record);
    record.maximized = true;
    record.el.classList.add("is-maximized");
    const bounds = this.bounds();
    this.setRect(record, { x: 0, y: 0, w: bounds.w, h: bounds.h });
  }

  close(id: string): void {
    const record = this.records.get(id);
    if (!record) return;
    // Its snap group closes the gap (the others grow over its slot).
    if (record.snap) this.leaveGroup(record, true);
    if (this.flyout?.id === id) this.hideFlyout(true);
    for (const cb of record.closeCallbacks) {
      try {
        cb();
      } catch (error) {
        console.error("dispose callback failed", error);
      }
    }
    for (const cleanup of record.cleanup) {
      try {
        cleanup();
      } catch {
        /* ignore */
      }
    }
    this.records.delete(id);
    if (this.assist) this.refreshAssist();
    // Dialogs opened over this window close with it.
    record.el.dispatchEvent(new CustomEvent(WINDOW_CLOSING));
    record.el.classList.add("closing");
    const el = record.el;
    window.setTimeout(() => el.remove(), 130);
    if (this.focusedId === id) {
      this.focusedId = null;
      this.focusTopmost();
    }
    this.emitChange();
  }

  closeAll(): void {
    for (const id of Array.from(this.records.keys())) this.close(id);
  }

  private focusTopmost(): void {
    let top: WindowRecord | null = null;
    for (const other of this.records.values()) {
      if (other.minimized) continue;
      if (!top || Number(other.el.style.zIndex) > Number(top.el.style.zIndex)) top = other;
    }
    if (top) this.focus(top.id);
  }

  list(): WindowInfo[] {
    return Array.from(this.records.values()).map((record) => ({
      id: record.id,
      appId: record.appId,
      title: record.titleEl.textContent ?? "",
      icon: record.appIcon,
      minimized: record.minimized,
      maximized: record.maximized,
      tiled: this.halfOf(record),
      snapped: record.snap !== null,
      snapGroup: record.snap?.group ?? null,
      focused: this.focusedId === record.id,
    }));
  }

  /** Window ids from the bottom of the stack to the top. */
  stackOrder(): string[] {
    return Array.from(this.records.values())
      .sort((a, b) => Number(a.el.style.zIndex || 0) - Number(b.el.style.zIndex || 0))
      .map((record) => record.id);
  }

  /** Where a window is, as it would be shown on a desktop-sized screen. */
  placement(id: string): WindowPlacement | null {
    const record = this.records.get(id);
    if (!record) return null;
    const base = record.el.classList.contains("is-mobile")
      ? (record.desktopPlacement ?? { rect: null, state: "normal" as WindowState })
      : this.desktopPlacementOf(record);
    const placement: WindowPlacement = { rect: base.rect ? { ...base.rect } : null, state: base.state, minimized: record.minimized };
    if (base.state === "snapped" && base.snap) placement.snap = { ...base.snap };
    if (base.hangs) placement.hangs = true;
    return placement;
  }

  /** Move an open window to a placement (another page of the account moved it). */
  arrange(id: string, placement: WindowPlacement): void {
    const record = this.records.get(id);
    if (!record) return;
    if (record.el.classList.contains("is-mobile")) {
      record.desktopPlacement = {
        rect: placement.rect ? { ...placement.rect } : null,
        state: placement.state,
        snap: placement.snap ? { ...placement.snap } : null,
        hangs: placement.hangs === true,
      };
    } else {
      this.applyPlacement(record, placement, record.defaultSize);
      this.layout(record);
    }
    record.minimized = placement.minimized;
    record.el.classList.toggle("is-minimized", placement.minimized);
    if (placement.minimized && this.focusedId === id) {
      this.focusedId = null;
      record.el.classList.remove("is-focused");
    }
    record.resizeCallbacks.forEach((cb) => cb());
    this.emitChange();
  }

  /** Stack windows in this order (bottom first) and focus one, or none. */
  setStack(ids: string[], focusedId: string | null): void {
    for (const id of ids) {
      const record = this.records.get(id);
      if (!record) continue;
      this.zCounter += 1;
      record.el.style.zIndex = String(this.zCounter);
    }
    const target = focusedId ? this.records.get(focusedId) : undefined;
    this.focusedId = target && !target.minimized ? target.id : null;
    if (target && this.focusedId) this.releaseFrameFocus(target);
    for (const other of this.records.values()) {
      other.el.classList.toggle("is-focused", other.id === this.focusedId);
    }
    this.emitChange();
  }

  /**
   * A window comes forward without a click in it (the taskbar's menu, a
   * window opened for an app, the same account's other browser): a frame in
   * another window (VS Code, a web page) gives the focus to the window that
   * comes forward, as on a computer, so keys no longer go to a window behind and
   * a click back in that frame is a change of focus again, which brings its
   * window forward (see frame-focus.ts).
   */
  private releaseFrameFocus(record: WindowRecord): void {
    const active = document.activeElement;
    // An iframe's blur() leaves the focus where it is: the window takes it.
    if (active instanceof HTMLIFrameElement && !record.el.contains(active)) record.el.focus({ preventScroll: true });
  }

  /**
   * Somebody at another device holds a window (`held`), or let go of it: it
   * is theirs to move meanwhile, and a drag of it that began here ends.
   */
  holdElsewhere(id: string, held: boolean): void {
    const record = this.records.get(id);
    if (!record || record.heldElsewhere === held) return;
    record.heldElsewhere = held;
    record.el.classList.toggle("is-held", held);
    if (held) record.cancelMove?.();
  }

  /**
   * Show a window where somebody at another device has it while they move it.
   * Their screen may be larger: its title bar stays within reach here.
   * (Where it ends comes with `arrange`.)
   */
  showFrame(id: string, frame: WindowFrame): void {
    const record = this.records.get(id);
    if (!record || this.isMobile || record.maximized || record.cancelMove) return;
    if (frame.slot && record.snap) {
      record.snap.rect = frame.slot;
      this.placeSnapped(record);
    } else if (frame.rect && !record.snap) {
      this.setRect(record, this.inReach(frame.rect));
    }
  }

  /** Where a window is right now, in the desktop's pixels. */
  rect(id: string): WindowRect | null {
    const record = this.records.get(id);
    return record ? this.rectOf(record) : null;
  }

  /** The window's element (null: closed). */
  element(id: string): HTMLElement | null {
    return this.records.get(id)?.el ?? null;
  }

  /** The window an element is in. */
  windowOf(el: Element): string | null {
    const id = el.closest<HTMLElement>(".window")?.dataset.windowId;
    return id && this.records.has(id) ? id : null;
  }

  /** A window is being dragged or resized. */
  isInteracting(): boolean {
    for (const record of this.records.values()) {
      if (record.el.classList.contains("is-dragging") || record.el.classList.contains("is-resizing")) return true;
    }
    return false;
  }

  private desktopPlacementOf(record: WindowRecord): Omit<WindowPlacement, "minimized"> {
    const { hangs } = record;
    if (record.maximized) return { rect: record.prevRect ? { ...record.prevRect } : null, state: "maximized", hangs };
    if (record.snap) {
      return {
        rect: record.prevRect ? { ...record.prevRect } : this.rectOf(record),
        state: "snapped",
        snap: { ...record.snap.rect, group: record.snap.group },
        hangs,
      };
    }
    return { rect: record.wanted ? { ...record.wanted } : this.rectOf(record), state: "normal", hangs };
  }

  /** Show a window at a saved placement (desktop-sized screens). */
  private applyPlacement(
    record: WindowRecord,
    placement: Omit<WindowPlacement, "minimized">,
    size: { w: number; h: number },
  ): void {
    record.maximized = false;
    record.snap = null;
    record.prevRect = null;
    record.hangs = placement.hangs === true;
    record.el.classList.remove("is-maximized", "is-tiled", "is-snapped");
    if (placement.rect) this.setRect(record, placement.rect);
    else this.applyDefaultRect(record, size);
    if (placement.state === "maximized") {
      record.prevRect = this.rectOf(record);
      record.maximized = true;
      record.el.classList.add("is-maximized");
      const bounds = this.bounds();
      this.setRect(record, { x: 0, y: 0, w: bounds.w, h: bounds.h });
    } else if (placement.state === "left" || placement.state === "right") {
      // Older sessions: a half without a group.
      record.prevRect = this.rectOf(record);
      record.snap = { rect: { x: placement.state === "left" ? 0 : 0.5, y: 0, w: 0.5, h: 1 }, group: null };
      this.placeSnapped(record);
    } else if (placement.state === "snapped" && validSlot(placement.snap)) {
      const { x, y, w, h: height, group } = placement.snap;
      record.prevRect = this.rectOf(record);
      record.snap = { rect: { x, y, w, h: height }, group: typeof group === "string" && group ? group : null };
      this.placeSnapped(record);
    }
  }

  /** Bring all windows back into the viewport after a viewport change. */
  layoutAll(): void {
    for (const record of this.records.values()) this.layout(record);
    if (this.isMobile) {
      this.closeAssist();
      this.hideFlyout(true);
    } else if (this.assist) {
      this.renderAssist();
    }
  }

  private layout(record: WindowRecord): void {
    if (this.isMobile) {
      if (!record.el.classList.contains("is-mobile")) {
        // Remember how it is shown on the desktop, then go full screen.
        record.desktopPlacement ??= this.desktopPlacementOf(record);
        record.maximized = true;
        record.snap = null;
        record.el.classList.remove("is-tiled", "is-snapped");
      }
      const bounds = this.bounds();
      record.el.classList.add("is-mobile", "is-maximized");
      this.setRect(record, { x: 0, y: 0, w: bounds.w, h: bounds.h });
      return;
    }
    if (record.el.classList.contains("is-mobile")) {
      record.el.classList.remove("is-mobile");
      const placement = record.desktopPlacement ?? { rect: null, state: "normal" as WindowState };
      record.desktopPlacement = null;
      this.applyPlacement(record, placement, record.defaultSize);
      record.resizeCallbacks.forEach((cb) => cb());
    }
    if (record.snap) {
      this.placeSnapped(record);
      return;
    }
    if (record.maximized) {
      const bounds = this.bounds();
      this.setRect(record, { x: 0, y: 0, w: bounds.w, h: bounds.h });
      return;
    }
    // Within reach here, and back at its own place once that is there again.
    const rect = record.wanted ?? this.rectOf(record);
    const next = this.fits(rect) || (record.hangs && this.mayHang(rect)) ? rect : this.whole(rect);
    if (!sameBox(next, this.rectOf(record))) this.setRect(record, next);
    record.wanted = sameBox(next, rect) ? null : rect;
  }

  /** Somebody moved or resized a window here: whether it hangs over the edge now. */
  private settled(record: WindowRecord): void {
    if (this.isMobile || record.maximized || record.snap || record.wanted) return;
    record.hangs = !this.fits(this.rectOf(record));
  }

  /** Whether all of a window shows here (it may touch the edges). */
  private fits(rect: WindowRect): boolean {
    const bounds = this.bounds();
    return rect.x >= 0 && rect.y >= 0 && rect.x + rect.w <= bounds.w && rect.y + rect.h <= bounds.h;
  }

  /** Whether a window may be there on this screen: its title bar within reach, and no wider than fits. */
  private mayHang(rect: WindowRect): boolean {
    return sameBox(this.inReach(rect), rect) && rect.w + Math.min(0, rect.x) <= this.bounds().w;
  }

  /** As far as a window may be dragged: its title bar stays within reach. */
  private inReach(rect: WindowRect): WindowRect {
    const bounds = this.bounds();
    return {
      ...rect,
      x: Math.min(Math.max(rect.x, -rect.w + 120), bounds.w - 80),
      y: Math.min(Math.max(rect.y, 0), bounds.h - 60),
    };
  }

  /** Where all of a window shows: as large as fits, moved onto the desktop. */
  private whole(rect: WindowRect): WindowRect {
    const bounds = this.bounds();
    const w = Math.min(rect.w, bounds.w - 16);
    const h = Math.min(rect.h, bounds.h - 16);
    return {
      x: Math.min(Math.max(rect.x, -w + 140), Math.max(8, bounds.w - w - 8)),
      y: Math.min(Math.max(rect.y, 0), Math.max(8, bounds.h - h - 8)),
      w,
      h,
    };
  }

  private bounds(): { w: number; h: number } {
    const hostW = this.host.clientWidth;
    const hostH = this.host.clientHeight;
    if (hostW > 0 && hostH > 0) {
      return { w: Math.max(320, hostW), h: Math.max(240, hostH) };
    }
    const taskbar = this.options.taskbarHeight ?? 58;
    const stage = stageSize();
    return {
      w: Math.max(320, stage.width),
      h: Math.max(240, stage.height - taskbar),
    };
  }

  private applyDefaultRect(record: WindowRecord, size: { w: number; h: number }): void {
    const bounds = this.bounds();
    const w = Math.min(size.w, Math.max(MIN_SIZE.w, bounds.w - 16));
    const h = Math.min(size.h, Math.max(MIN_SIZE.h, bounds.h - 16));
    const offset = (this.cascade % 7) * 26;
    this.cascade += 1;
    const x = Math.min(Math.max(8 + offset, 8), Math.max(8, bounds.w - w - 8));
    const y = Math.min(Math.max(8 + offset, 8), Math.max(8, bounds.h - h - 8));
    this.setRect(record, { x, y, w, h });
  }

  private rectOf(record: WindowRecord): WindowRect {
    return {
      x: parseFloat(record.el.style.left || "0"),
      y: parseFloat(record.el.style.top || "0"),
      w: parseFloat(record.el.style.width || "0"),
      h: parseFloat(record.el.style.height || "0"),
    };
  }

  private setRect(record: WindowRecord, rect: WindowRect): void {
    record.wanted = null;
    record.el.style.left = `${Math.round(rect.x)}px`;
    record.el.style.top = `${Math.round(rect.y)}px`;
    record.el.style.width = `${Math.round(rect.w)}px`;
    record.el.style.height = `${Math.round(rect.h)}px`;
  }

  /** A point on screen (client pixels) in the window layer's own pixels. */
  private localPoint(clientX: number, clientY: number): { x: number; y: number } {
    const rect = this.host.getBoundingClientRect();
    const f = displayFactor();
    return { x: (clientX - rect.left) / f, y: (clientY - rect.top) / f };
  }

  /** A z-index above every window (overlays shown over the desktop). */
  private overlayZ(): string {
    return String(this.zCounter + 1000);
  }

  // --------------------------------------------------------------- snapping

  /** The old "left"/"right" halves, for listeners that still read `tiled`. */
  private halfOf(record: WindowRecord): "left" | "right" | null {
    if (!record.snap) return null;
    if (sameRect(record.snap.rect, { x: 0, y: 0, w: 0.5, h: 1 })) return "left";
    if (sameRect(record.snap.rect, { x: 0.5, y: 0, w: 0.5, h: 1 })) return "right";
    return null;
  }

  private placeSnapped(record: WindowRecord): void {
    if (!record.snap) return;
    record.el.classList.add("is-snapped", "is-tiled");
    record.el.classList.remove("is-maximized");
    record.el.dataset.snap = slotName(record.snap.rect);
    this.setRect(record, slotPixels(record.snap.rect, this.bounds()));
  }

  private groupRecords(group: string): WindowRecord[] {
    return Array.from(this.records.values()).filter((record) => record.snap?.group === group);
  }

  /** Visible snapped windows other than `except`, topmost first. */
  private snappedOthers(except: WindowRecord): WindowRecord[] {
    return Array.from(this.records.values())
      .filter((record) => record !== except && record.snap && !record.minimized)
      .sort((a, b) => Number(b.el.style.zIndex || 0) - Number(a.el.style.zIndex || 0));
  }

  /**
   * Snap a window into a slot. Windows that already fill the rest of the
   * screen become its snap group; otherwise Snap Assist offers the other
   * windows for the free slots of the layout (`assist: false` skips that).
   * `group`: join this group (a pick in Snap Assist).
   */
  snapTo(
    id: string,
    rect: SnapRect,
    options: { layout?: string | null; group?: string | null; assist?: boolean } = {},
  ): void {
    const record = this.records.get(id);
    if (record) this.snapRecord(record, rect, options);
  }

  private snapRecord(
    record: WindowRecord,
    rect: SnapRect,
    options: { layout?: string | null; group?: string | null; assist?: boolean } = {},
  ): void {
    if (this.isMobile || !validSlot(rect)) return;
    const slot = { x: rect.x, y: rect.y, w: rect.w, h: rect.h };
    let group = options.group ?? null;
    if (record.maximized) {
      record.maximized = false;
      record.el.classList.remove("is-maximized");
    } else if (record.snap) {
      if (record.snap.group && record.snap.group !== group) this.leaveGroup(record, !sameRect(record.snap.rect, slot));
    } else {
      record.prevRect = this.rectOf(record);
    }
    // Snapped windows under the new slot leave their groups; one in exactly
    // this slot hands its place in its group over.
    for (const other of this.snappedOthers(record)) {
      if (!other.snap || overlapArea(other.snap.rect, slot) === 0) continue;
      if (!group && other.snap.group && sameRect(other.snap.rect, slot)) group = other.snap.group;
      const left = other.snap.group;
      other.snap.group = null;
      if (left && left !== group) this.tidyGroup(left);
    }
    record.snap = { rect: slot, group };
    this.placeSnapped(record);
    const assistSlots: SnapRect[] = [];
    if (!group) {
      const others = this.snappedOthers(record).filter((other) => other.snap && overlapArea(other.snap.rect, slot) === 0);
      const fresh = newGroupId();
      if (others.length > 0 && fillsScreen([slot, ...others.map((other) => (other.snap as { rect: SnapRect }).rect)])) {
        // Together they fill the screen: one group.
        for (const other of others) {
          const old = other.snap?.group;
          if (other.snap) other.snap.group = fresh;
          if (old) this.tidyGroup(old);
        }
        record.snap.group = fresh;
      } else {
        record.snap.group = fresh;
        for (const free of otherSlots(slot, options.layout ?? null)) {
          const match = others.find((other) => other.snap && !other.snap.group && sameRect(other.snap.rect, free));
          if (match?.snap) match.snap.group = fresh;
          else if (!others.some((other) => other.snap && overlapArea(other.snap.rect, free) > 0)) assistSlots.push(free);
        }
      }
      group = fresh;
    }
    record.resizeCallbacks.forEach((cb) => cb());
    for (const member of this.groupRecords(group)) {
      if (member !== record) member.resizeCallbacks.forEach((cb) => cb());
    }
    if (options.assist !== false && assistSlots.length > 0) this.openAssist(group, assistSlots);
    else if (!options.group) this.tidyGroup(group);
    this.emitChange();
  }

  /**
   * Take a window out of its snap group; with `fill` its neighbours grow
   * over its slot so the group still fills the screen.
   */
  private leaveGroup(record: WindowRecord, fill: boolean): void {
    const group = record.snap?.group;
    if (!record.snap || !group) return;
    record.snap.group = null;
    const members = this.groupRecords(group);
    if (fill && members.length > 0) {
      const filled = fillGap(
        members.map((member) => ({ id: member.id, rect: (member.snap as { rect: SnapRect }).rect })),
        record.snap.rect,
      );
      for (const next of filled) {
        const member = this.records.get(next.id);
        if (!member?.snap || sameRect(member.snap.rect, next.rect)) continue;
        member.snap.rect = next.rect;
        this.placeSnapped(member);
        member.resizeCallbacks.forEach((cb) => cb());
      }
    }
    this.tidyGroup(group);
  }

  /** A group of one is no group; a lone window that fills the screen is maximized. */
  private tidyGroup(group: string): void {
    if (this.assist?.group === group) return;
    const members = this.groupRecords(group);
    if (members.length !== 1) return;
    const only = members[0] as WindowRecord;
    if (!only.snap) return;
    only.snap.group = null;
    if (sameRect(only.snap.rect, { x: 0, y: 0, w: 1, h: 1 })) {
      only.snap = null;
      only.el.classList.remove("is-snapped", "is-tiled");
      delete only.el.dataset.snap;
      only.maximized = true;
      only.el.classList.add("is-maximized");
      const bounds = this.bounds();
      this.setRect(only, { x: 0, y: 0, w: bounds.w, h: bounds.h });
      only.resizeCallbacks.forEach((cb) => cb());
    }
  }

  /** Back to a normal window (its group closes the gap). */
  private unsnap(record: WindowRecord): void {
    if (!record.snap) return;
    this.leaveGroup(record, true);
    record.snap = null;
    record.el.classList.remove("is-snapped", "is-tiled");
    delete record.el.dataset.snap;
  }

  private ensureSnapPreview(): HTMLElement {
    if (!this.snapPreview) {
      this.snapPreview = h("div", { class: "snap-preview", hidden: true });
      this.snapPreview.setAttribute("aria-hidden", "true");
      this.host.appendChild(this.snapPreview);
    }
    return this.snapPreview;
  }

  /** Show where a window would go (null hides the preview). */
  private showPreview(target: SnapTarget | null, z?: string): void {
    const preview = this.ensureSnapPreview();
    if (!target) {
      preview.hidden = true;
      return;
    }
    const bounds = this.bounds();
    const rect = target.kind === "maximize" ? { x: 0, y: 0, w: bounds.w, h: bounds.h } : slotPixels(target.rect, bounds);
    preview.hidden = false;
    preview.dataset.zone = target.kind === "maximize" ? "top" : slotName(target.rect);
    if (z) preview.style.zIndex = z;
    preview.style.left = `${rect.x + 6}px`;
    preview.style.top = `${rect.y + 6}px`;
    preview.style.width = `${Math.max(60, rect.w - 12)}px`;
    preview.style.height = `${Math.max(60, rect.h - 12)}px`;
  }

  /** While dragging: the snap target under the pointer (layout bar first, then the edges). */
  private updateSnap(clientX: number, clientY: number): void {
    const point = this.localPoint(clientX, clientY);
    const bounds = this.bounds();
    const fromBar = this.updateSnapBar(point, bounds, clientX, clientY);
    this.snapTarget = fromBar ?? edgeTarget(point.x, point.y, bounds.w, bounds.h);
    this.showPreview(this.snapTarget);
  }

  private hideSnapPreview(): void {
    this.snapTarget = null;
    if (this.snapPreview) this.snapPreview.hidden = true;
    this.hideSnapBar();
  }

  /** Snap (or maximize) the dropped window where the preview showed. */
  private applySnap(record: WindowRecord): void {
    const target = this.snapTarget;
    this.hideSnapPreview();
    if (!target) return;
    if (target.kind === "maximize") {
      this.maximizeRecord(record);
      record.resizeCallbacks.forEach((cb) => cb());
      this.emitChange();
      return;
    }
    this.snapRecord(record, target.rect, { layout: target.layout });
  }

  // ------------------------------------------------- layout bar (dragging)

  /**
   * The bar of layouts that drops down while a window is dragged near the
   * top middle; returns the slot under the pointer, if any.
   */
  private updateSnapBar(
    point: { x: number; y: number },
    bounds: { w: number; h: number },
    clientX: number,
    clientY: number,
  ): SnapTarget | null {
    const reach = Math.max(180, Math.min(420, bounds.w * 0.22));
    const near = point.y <= (this.snapBar ? 150 : 64) && Math.abs(point.x - bounds.w / 2) <= (this.snapBar ? reach + 60 : reach);
    if (!near) {
      this.hideSnapBar();
      return null;
    }
    if (!this.snapBar) {
      const bar = h("div", { class: "snap-bar", ariaHidden: true });
      for (const layout of layoutsFor(bounds.w, bounds.h)) {
        bar.appendChild(layoutThumb(layout, bounds, (slot, index) => {
          const cell = h("div", { class: "snap-slot", dataset: { layout: layout.id, slot: String(index) } });
          void slot;
          return cell;
        }));
      }
      bar.style.zIndex = this.overlayZ();
      this.host.appendChild(bar);
      bar.style.left = `${Math.round(bounds.w / 2 - bar.offsetWidth / 2)}px`;
      this.snapBar = bar;
      requestAnimationFrame(() => bar.classList.add("is-open"));
    }
    const bar = this.snapBar;
    let hit: SnapTarget | null = null;
    const under = document.elementFromPoint(clientX, clientY);
    const cell = under instanceof Element ? under.closest<HTMLElement>(".snap-slot") : null;
    for (const slotEl of bar.querySelectorAll<HTMLElement>(".snap-slot")) slotEl.classList.toggle("is-hot", slotEl === cell);
    if (cell && bar.contains(cell)) {
      const layout = layoutsFor(bounds.w, bounds.h).find((candidate) => candidate.id === cell.dataset.layout);
      const slot = layout?.slots[Number(cell.dataset.slot)];
      if (layout && slot) hit = { kind: "slot", rect: { ...slot }, layout: layout.id };
    }
    return hit;
  }

  private hideSnapBar(): void {
    this.snapBar?.remove();
    this.snapBar = null;
  }

  // ------------------------------------------- layout menu (maximize button)

  private attachLayoutMenu(record: WindowRecord): () => void {
    const button = record.maximizeButton;
    const onEnter = (event: PointerEvent): void => {
      if (event.pointerType === "touch" || this.isMobile) return;
      if (this.flyout?.id === record.id) {
        this.keepFlyout();
        return;
      }
      window.clearTimeout(this.flyoutTimer);
      this.flyoutTimer = window.setTimeout(() => this.showFlyout(record, false), FLYOUT_DELAY_MS);
    };
    const onLeave = (): void => {
      window.clearTimeout(this.flyoutTimer);
      if (this.flyout?.id === record.id) this.scheduleFlyoutHide();
    };
    const onKey = (event: KeyboardEvent): void => {
      if (event.key === "ArrowDown" || (event.altKey && event.key.toLowerCase() === "z")) {
        event.preventDefault();
        event.stopPropagation();
        this.showFlyout(record, true);
      }
    };
    button.addEventListener("pointerenter", onEnter);
    button.addEventListener("pointerleave", onLeave);
    button.addEventListener("keydown", onKey);
    return () => {
      button.removeEventListener("pointerenter", onEnter);
      button.removeEventListener("pointerleave", onLeave);
      button.removeEventListener("keydown", onKey);
    };
  }

  /** Open the layout menu of a window (the maximize button's; `focus`: from the keyboard). */
  showLayouts(id: string, focus = true): void {
    const record = this.records.get(id);
    if (record) this.showFlyout(record, focus);
  }

  private showFlyout(record: WindowRecord, focus: boolean): void {
    this.hideFlyout(true);
    if (this.isMobile || record.minimized || !this.records.has(record.id)) return;
    const bounds = this.bounds();
    const el = h("div", { class: "snap-flyout", role: "menu", ariaLabel: "Snap layouts" });
    const grid = h("div", { class: "snap-flyout-grid" });
    const slots: HTMLButtonElement[] = [];
    for (const layout of layoutsFor(bounds.w, bounds.h)) {
      grid.appendChild(
        layoutThumb(layout, bounds, (slot) => {
          const button = h("button", {
            class: "snap-slot",
            type: "button",
            role: "menuitem",
            ariaLabel: `${layout.label}: ${slotName(slot)}`,
            title: slotName(slot),
            tabIndex: -1,
          });
          const preview = (): void => this.showPreview({ kind: "slot", rect: slot, layout: layout.id }, this.overlayZ());
          button.addEventListener("pointerenter", preview);
          button.addEventListener("focus", preview);
          button.addEventListener("pointerleave", () => this.showPreview(null));
          button.addEventListener("blur", () => this.showPreview(null));
          button.addEventListener("click", (event) => {
            event.stopPropagation();
            this.hideFlyout(true);
            this.snapRecord(record, slot, { layout: layout.id });
            this.focus(record.id);
          });
          slots.push(button);
          return button;
        }),
      );
    }
    el.append(h("div", { class: "snap-flyout-title" }, "Snap layouts"), grid);
    el.style.zIndex = this.overlayZ();
    el.addEventListener("pointerenter", () => this.keepFlyout());
    el.addEventListener("pointerleave", () => this.scheduleFlyoutHide());
    el.addEventListener("pointerdown", (event) => event.stopPropagation());
    el.addEventListener("keydown", (event) => {
      const index = slots.indexOf(document.activeElement as HTMLButtonElement);
      if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        this.hideFlyout(true);
        record.maximizeButton.focus();
      } else if (["ArrowRight", "ArrowDown", "ArrowLeft", "ArrowUp"].includes(event.key)) {
        event.preventDefault();
        const step = event.key === "ArrowRight" || event.key === "ArrowDown" ? 1 : -1;
        slots[(index + step + slots.length) % slots.length]?.focus();
      } else if (event.key === "Tab") {
        this.hideFlyout(true);
      }
    });
    this.host.appendChild(el);
    // Under the maximize button, kept on the desktop.
    const anchor = record.maximizeButton.getBoundingClientRect();
    const corner = this.localPoint(anchor.right, anchor.bottom);
    const width = el.offsetWidth;
    const height = el.offsetHeight;
    el.style.left = `${Math.round(Math.min(Math.max(8, corner.x - width + 16), bounds.w - width - 8))}px`;
    el.style.top = `${Math.round(Math.min(Math.max(8, corner.y + 4), bounds.h - height - 8))}px`;
    const onOutside = (event: PointerEvent): void => {
      if (event.target instanceof Node && (el.contains(event.target) || record.maximizeButton.contains(event.target))) return;
      this.hideFlyout(true);
    };
    document.addEventListener("pointerdown", onOutside, true);
    this.flyout = { el, id: record.id, hide: undefined };
    el.addEventListener("rast-flyout-close", () => document.removeEventListener("pointerdown", onOutside, true), { once: true });
    if (focus) {
      slots[0]?.setAttribute("tabindex", "0");
      slots[0]?.focus();
    }
  }

  private keepFlyout(): void {
    if (!this.flyout) return;
    window.clearTimeout(this.flyout.hide);
    this.flyout.hide = undefined;
  }

  private scheduleFlyoutHide(): void {
    if (!this.flyout) return;
    window.clearTimeout(this.flyout.hide);
    this.flyout.hide = window.setTimeout(() => this.hideFlyout(true), FLYOUT_HIDE_MS);
  }

  private hideFlyout(now: boolean): void {
    window.clearTimeout(this.flyoutTimer);
    const flyout = this.flyout;
    if (!flyout) return;
    if (!now) {
      this.scheduleFlyoutHide();
      return;
    }
    window.clearTimeout(flyout.hide);
    this.flyout = null;
    flyout.el.dispatchEvent(new CustomEvent("rast-flyout-close"));
    flyout.el.remove();
    this.showPreview(null);
  }

  // ------------------------------------------------------------ snap assist

  private openAssist(group: string, slots: SnapRect[]): void {
    this.closeAssist();
    const el = h("div", { class: "snap-assist", role: "dialog", ariaLabel: "Snap Assist: choose a window for the free space" });
    const onKey = (event: KeyboardEvent): void => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      this.closeAssist();
    };
    el.addEventListener("pointerdown", (event) => {
      if (event.target === el) this.closeAssist();
    });
    document.addEventListener("keydown", onKey, true);
    this.assist = { el, group, slots: slots.map((slot) => ({ ...slot })), cleanup: () => document.removeEventListener("keydown", onKey, true) };
    this.host.appendChild(el);
    this.renderAssist();
  }

  /** Show the free slots and, in the first, the windows that can go there. */
  private renderAssist(): void {
    const assist = this.assist;
    if (!assist) return;
    const candidates = Array.from(this.records.values())
      .filter((record) => record.snap?.group !== assist.group)
      .sort((a, b) => Number(b.el.style.zIndex || 0) - Number(a.el.style.zIndex || 0));
    if (this.isMobile || candidates.length === 0 || assist.slots.length === 0 || this.groupRecords(assist.group).length === 0) {
      this.closeAssist();
      return;
    }
    const bounds = this.bounds();
    assist.el.style.zIndex = this.overlayZ();
    assist.el.replaceChildren();
    let first: HTMLButtonElement | null = null;
    assist.slots.forEach((slot, index) => {
      const px = slotPixels(slot, bounds);
      const box = h("div", { class: index === 0 ? "snap-assist-slot is-active" : "snap-assist-slot" });
      box.style.left = `${px.x + 6}px`;
      box.style.top = `${px.y + 6}px`;
      box.style.width = `${Math.max(60, px.w - 12)}px`;
      box.style.height = `${Math.max(60, px.h - 12)}px`;
      if (index === 0) {
        const list = h("div", { class: "snap-assist-list", role: "list" });
        for (const candidate of candidates) {
          const icon = h("span", { class: "snap-assist-icon" });
          icon.appendChild(appIconSvg(candidate.appId, candidate.appIcon, 22));
          const item = h(
            "button",
            { class: "snap-assist-item", type: "button", role: "listitem", title: candidate.titleEl.textContent ?? "" },
            icon,
            h("span", { class: "snap-assist-name" }, candidate.titleEl.textContent ?? candidate.appId),
          );
          item.addEventListener("click", () => this.assistPick(candidate, slot));
          first ??= item;
          list.appendChild(item);
        }
        box.append(h("div", { class: "snap-assist-hint" }, "Choose a window for this space"), list);
      } else {
        box.setAttribute("role", "button");
        box.setAttribute("aria-label", `Fill the ${slotName(slot)} space next`);
        box.tabIndex = 0;
        const activate = (): void => {
          assist.slots = [slot, ...assist.slots.filter((other) => other !== slot)];
          this.renderAssist();
        };
        box.addEventListener("click", activate);
        box.addEventListener("keydown", (event) => {
          if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            activate();
          }
        });
      }
      assist.el.appendChild(box);
    });
    (first as HTMLButtonElement | null)?.focus({ preventScroll: true });
  }

  private assistPick(record: WindowRecord, slot: SnapRect): void {
    const assist = this.assist;
    if (!assist || !this.records.has(record.id)) return;
    assist.slots = assist.slots.filter((other) => other !== slot);
    if (record.minimized) this.restore(record.id);
    this.snapRecord(record, slot, { group: assist.group, assist: false });
    this.focus(record.id);
    this.renderAssist();
  }

  private refreshAssist(): void {
    if (this.assist) this.renderAssist();
  }

  private closeAssist(): void {
    const assist = this.assist;
    if (!assist) return;
    this.assist = null;
    assist.cleanup();
    assist.el.remove();
    this.tidyGroup(assist.group);
    this.emitChange();
  }

  // ---------------------------------------------------------------- pointer

  private attachDrag(record: WindowRecord): () => void {
    let dragging = false;
    let moved = false;
    let startX = 0;
    let startY = 0;
    let originX = 0;
    let originY = 0;

    const onPointerDown = (event: PointerEvent) => {
      if (this.isMobile || record.heldElsewhere) return;
      if (onTitleControl(event.target)) return;
      if (event.button !== 0) return;
      dragging = true;
      moved = false;
      startX = event.clientX;
      startY = event.clientY;
      const rect = this.rectOf(record);
      originX = rect.x;
      originY = rect.y;
      record.titlebar.setPointerCapture(event.pointerId);
      event.preventDefault();
    };

    /** A maximized or snapped window dragged away gets its old size back, under the pointer. */
    const tearOff = (event: PointerEvent): void => {
      const rect = this.rectOf(record);
      const grab = this.localPoint(startX, startY);
      const point = this.localPoint(event.clientX, event.clientY);
      const ratio = rect.w > 0 ? Math.min(1, Math.max(0, (grab.x - rect.x) / rect.w)) : 0.5;
      const restore = record.prevRect ?? { x: 0, y: 0, ...record.defaultSize };
      if (record.maximized) {
        record.maximized = false;
        record.el.classList.remove("is-maximized");
      } else {
        this.unsnap(record);
      }
      record.prevRect = null;
      const bounds = this.bounds();
      const w = Math.min(restore.w, Math.max(MIN_SIZE.w, bounds.w - 16));
      const h = Math.min(restore.h, Math.max(MIN_SIZE.h, bounds.h - 16));
      const x = point.x - ratio * w;
      const y = Math.max(0, point.y - (grab.y - rect.y));
      this.setRect(record, { x, y, w, h });
      originX = x;
      originY = y;
      startX = event.clientX;
      startY = event.clientY;
      record.resizeCallbacks.forEach((cb) => cb());
      this.emitChange();
    };

    const onPointerMove = (event: PointerEvent) => {
      if (!dragging) return;
      if (!moved && Math.abs(event.clientX - startX) + Math.abs(event.clientY - startY) < 4) return;
      if (!moved) {
        moved = true;
        record.cancelMove = () => {
          dragging = false;
          moved = false;
          this.hideSnapPreview();
          record.el.classList.remove("is-dragging");
          record.cancelMove = null;
        };
        this.options.onGrab?.(record.id);
        record.el.classList.add("is-dragging");
        this.closeAssist();
        this.hideFlyout(true);
        // The preview shows over the other windows, under this one.
        this.zCounter += 1;
        this.ensureSnapPreview().style.zIndex = String(this.zCounter);
        this.focus(record.id);
        if (record.maximized || record.snap) tearOff(event);
      }
      this.updateSnap(event.clientX, event.clientY);
      const f = displayFactor();
      this.setRect(
        record,
        this.inReach({ ...this.rectOf(record), x: originX + (event.clientX - startX) / f, y: originY + (event.clientY - startY) / f }),
      );
      this.options.onFrame?.(record.id, { rect: this.rectOf(record) });
    };

    const onPointerUp = (event: PointerEvent) => {
      if (!dragging) return;
      dragging = false;
      record.cancelMove = null;
      record.el.classList.remove("is-dragging");
      if (record.titlebar.hasPointerCapture(event.pointerId)) {
        record.titlebar.releasePointerCapture(event.pointerId);
      }
      if (moved) {
        if (event.type === "pointerup") this.applySnap(record);
        this.settled(record);
        this.emitChange();
      }
      this.hideSnapPreview();
      if (moved) this.options.onRelease?.(record.id);
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (!dragging) return;
      if (event.key === "Escape") {
        const held = moved;
        dragging = false;
        moved = false;
        record.cancelMove = null;
        this.hideSnapPreview();
        record.el.classList.remove("is-dragging");
        this.settled(record);
        this.emitChange();
        if (held) this.options.onRelease?.(record.id);
      }
    };

    record.titlebar.addEventListener("pointerdown", onPointerDown);
    record.titlebar.addEventListener("pointermove", onPointerMove);
    record.titlebar.addEventListener("pointerup", onPointerUp);
    record.titlebar.addEventListener("pointercancel", onPointerUp);
    document.addEventListener("keydown", onKeyDown);
    return () => {
      record.titlebar.removeEventListener("pointerdown", onPointerDown);
      record.titlebar.removeEventListener("pointermove", onPointerMove);
      record.titlebar.removeEventListener("pointerup", onPointerUp);
      record.titlebar.removeEventListener("pointercancel", onPointerUp);
      document.removeEventListener("keydown", onKeyDown);
    };
  }

  private attachResize(record: WindowRecord, app: { minSize?: { w: number; h: number } }): () => void {
    let active: string | null = null;
    let startX = 0;
    let startY = 0;
    let origin: WindowRect | null = null;
    /** Resizing a snap group member moves the line it shares with its neighbours. */
    let divider: { id: string; rect: SnapRect }[] | null = null;
    /** The windows this resize moves. */
    let held: string[] = [];
    const minW = app.minSize?.w ?? MIN_SIZE.w;
    const minH = app.minSize?.h ?? MIN_SIZE.h;

    const onPointerDown = (event: PointerEvent) => {
      const target = event.target as HTMLElement;
      if (!target.classList.contains("win-resize")) return;
      if (this.isMobile || record.maximized || record.heldElsewhere || event.button !== 0) return;
      active = target.dataset.dir ?? null;
      if (!active) return;
      startX = event.clientX;
      startY = event.clientY;
      origin = this.rectOf(record);
      divider = null;
      if (record.snap) {
        const members = record.snap.group ? this.groupRecords(record.snap.group).filter((member) => !member.minimized) : [];
        if (members.length > 1 && members.includes(record)) {
          divider = members.map((member) => ({ id: member.id, rect: { ...(member.snap as { rect: SnapRect }).rect } }));
        } else {
          // A window snapped on its own becomes a normal window.
          this.unsnap(record);
          record.prevRect = null;
        }
      }
      this.closeAssist();
      target.setPointerCapture(event.pointerId);
      record.el.classList.add("is-resizing");
      held = divider ? divider.map((member) => member.id) : [record.id];
      record.cancelMove = () => {
        const [others, windows] = [divider?.filter((member) => member.id !== record.id) ?? [], held];
        active = null;
        origin = null;
        divider = null;
        held = [];
        record.el.classList.remove("is-resizing");
        record.cancelMove = null;
        // The windows beside it go back too, and are free again for everybody.
        for (const { id, rect } of others) {
          const member = this.records.get(id);
          if (!member?.snap) continue;
          member.snap.rect = rect;
          this.placeSnapped(member);
          this.options.onFrame?.(id, { slot: rect });
        }
        for (const id of windows) this.options.onRelease?.(id);
      };
      for (const id of held) this.options.onGrab?.(id);
      event.preventDefault();
      event.stopPropagation();
    };
    const onPointerMove = (event: PointerEvent) => {
      if (!active || !origin) return;
      const f = displayFactor();
      const dx = (event.clientX - startX) / f;
      const dy = (event.clientY - startY) / f;
      if (divider) {
        const bounds = this.bounds();
        let members = divider;
        for (const side of ["n", "s", "e", "w"] as const) {
          if (!active.includes(side)) continue;
          const horizontal = side === "e" || side === "w";
          const edge =
            side === "e" ? origin.x + origin.w : side === "w" ? origin.x : side === "s" ? origin.y + origin.h : origin.y;
          const to = (edge + (horizontal ? dx : dy)) / (horizontal ? bounds.w : bounds.h);
          members = moveEdge(members, record.id, side, to, { w: minW / bounds.w, h: minH / bounds.h }) ?? members;
        }
        for (const next of members) {
          const member = this.records.get(next.id);
          // (One that somebody else moves right now is theirs.)
          if (!member?.snap || member.heldElsewhere) continue;
          member.snap.rect = next.rect;
          this.placeSnapped(member);
          this.options.onFrame?.(member.id, { slot: next.rect });
        }
        return;
      }
      let { x, y, w, h } = origin;
      if (active.includes("e")) w = Math.max(minW, origin.w + dx);
      if (active.includes("s")) h = Math.max(minH, origin.h + dy);
      if (active.includes("w")) {
        w = Math.max(minW, origin.w - dx);
        x = origin.x + (origin.w - w);
      }
      if (active.includes("n")) {
        h = Math.max(minH, origin.h - dy);
        y = origin.y + (origin.h - h);
      }
      this.setRect(record, { x, y, w, h });
      this.options.onFrame?.(record.id, { rect: this.rectOf(record) });
    };
    const finish = (event: PointerEvent) => {
      if (!active) return;
      const target = event.target as HTMLElement;
      if (target.hasPointerCapture?.(event.pointerId)) target.releasePointerCapture(event.pointerId);
      active = null;
      origin = null;
      record.cancelMove = null;
      record.el.classList.remove("is-resizing");
      if (divider) {
        for (const member of divider) {
          const other = this.records.get(member.id);
          if (other && other !== record) other.resizeCallbacks.forEach((cb) => cb());
        }
        divider = null;
      }
      record.resizeCallbacks.forEach((cb) => cb());
      this.settled(record);
      this.emitChange();
      for (const id of held) this.options.onRelease?.(id);
      held = [];
    };

    record.el.addEventListener("pointerdown", onPointerDown);
    record.el.addEventListener("pointermove", onPointerMove);
    record.el.addEventListener("pointerup", finish);
    record.el.addEventListener("pointercancel", finish);
    return () => {
      record.el.removeEventListener("pointerdown", onPointerDown);
      record.el.removeEventListener("pointermove", onPointerMove);
      record.el.removeEventListener("pointerup", finish);
      record.el.removeEventListener("pointercancel", finish);
    };
  }

  private emitChange(): void {
    this.options.onChange?.(this.list());
  }
}

/** A layout's thumbnail: its slots drawn at the desktop's proportions, made by `slotEl`. */
function layoutThumb(
  layout: SnapLayout,
  bounds: { w: number; h: number },
  slotEl: (slot: SnapRect, index: number) => HTMLElement,
): HTMLElement {
  const width = THUMB_WIDTH;
  const height = Math.round(Math.min(THUMB_WIDTH, Math.max(40, (THUMB_WIDTH * bounds.h) / Math.max(1, bounds.w))));
  const thumb = h("div", { class: "snap-layout", title: layout.label, dataset: { layout: layout.id } });
  thumb.style.width = `${width}px`;
  thumb.style.height = `${height}px`;
  layout.slots.forEach((slot, index) => {
    const el = slotEl(slot, index);
    el.style.left = `calc(${(slot.x * 100).toFixed(3)}% + 2px)`;
    el.style.top = `calc(${(slot.y * 100).toFixed(3)}% + 2px)`;
    el.style.width = `calc(${(slot.w * 100).toFixed(3)}% - 4px)`;
    el.style.height = `calc(${(slot.h * 100).toFixed(3)}% - 4px)`;
    thumb.appendChild(el);
  });
  return thumb;
}

/** A slot in words ("left", "top right", "middle") for labels. */
export function slotName(slot: SnapRect): string {
  const cx = slot.x + slot.w / 2;
  const cy = slot.y + slot.h / 2;
  const across = slot.w > 0.99 ? "" : cx < 0.4 ? "left" : cx > 0.6 ? "right" : "middle";
  const down = slot.h > 0.99 ? "" : cy < 0.4 ? "top" : cy > 0.6 ? "bottom" : "middle";
  const words = [down, across].filter(Boolean);
  if (words.length === 2 && words[0] === "middle" && words[1] === "middle") return "middle";
  return words.join(" ") || "whole screen";
}
