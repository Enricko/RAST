// Tabs of a File Station window, in its title bar as in Windows 11. Each tab
// is a place with its own way back; the station keeps what they hold.

import { clientToStage } from "../../core/display";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { NavHistory } from "./explorer";
import { activeFileDrag, FILES_DRAG_TYPE, hasDragType } from "./drag";
import { isTagColor } from "./marks";

/** Places that are not a folder (paths start with "/"). */
export const TRASH_PLACE = "trash:";
export const QUICK_PLACE = "quick:";
export const TAG_PLACE = "tag:";

const MOST_TABS = 20;
/** How long something is held over a tab before it opens. */
const HOLD_MS = 600;
/** A press that moves this far drags the tab. */
const DRAG_PX = 6;
/** This far above or below the tabs, a dragged tab leaves the window. */
const LEAVE_PX = 26;
/** A tab let go over another window's tabs: `detail` is the `FileTab`. */
const TAB_IN = "rast-file-tab";

export interface FileTab<Kept> {
  history: NavHistory;
  /** What it showed when another tab opened: back at once, then brought up to date. */
  kept: Kept | null;
}

export function newTab<Kept>(place: string): FileTab<Kept> {
  return { history: new NavHistory(place), kept: null };
}

export function isPlace(value: unknown): value is string {
  if (typeof value !== "string" || value.length > 2048) return false;
  if (value === TRASH_PLACE || value === QUICK_PLACE) return true;
  if (value.startsWith(TAG_PLACE)) return isTagColor(value.slice(TAG_PLACE.length));
  return value.startsWith("/") && !value.split("/").includes("..");
}

/** The tabs saved with a window: their places, and which one was open. */
export function savedTabs(params: unknown): { places: string[]; open: number } | null {
  const { tabs, tab } = (params ?? {}) as { tabs?: unknown; tab?: unknown };
  if (!Array.isArray(tabs)) return null;
  const places = tabs.filter(isPlace).slice(0, MOST_TABS);
  if (places.length < 2 || places.length !== Math.min(tabs.length, MOST_TABS)) return null;
  const open = typeof tab === "number" && Number.isInteger(tab) && tab >= 0 && tab < places.length ? tab : 0;
  return { places, open };
}

/**
 * The tabs for `places`, as another device left them. The ones here that show
 * the same place stay as they are. `went`: the open tab has no match, so it is
 * the one that went to `places[at]`, and takes that place in the list.
 */
export function matchTabs<Kept>(
  tabs: Array<FileTab<Kept>>,
  open: FileTab<Kept>,
  places: string[],
  at: number,
): { tabs: Array<FileTab<Kept>>; went: boolean } {
  const left = [...tabs];
  const found = places.map((place) => {
    const index = left.findIndex((tab) => tab.history.location === place);
    return index < 0 ? null : (left.splice(index, 1)[0] ?? null);
  });
  const went = found[at] === null && left.includes(open);
  if (went) found[at] = open;
  return { tabs: found.map((tab, index) => tab ?? newTab<Kept>(places[index] ?? "/")), went };
}

export interface TabLook {
  label: string;
  title: string;
  icon: string;
}

export interface TabHost {
  open(index: number): void;
  close(index: number): void;
  add(): void;
  /** Something dragged was let go over a tab. */
  drop(index: number, event: DragEvent): void;
  /** A tab was dragged to another place among the tabs. */
  move(index: number, to: number): void;
  /** A tab was dragged out of the window. */
  leave(index: number, at: { clientX: number; clientY: number }): void;
  /** Another window's tab was let go here: true when it is taken. */
  take(tab: unknown): boolean;
  /** The tab at `index`, for another window to take. */
  give(index: number): unknown;
  /** Another window took the tab at `index`. */
  gone(index: number): void;
  beside(): void;
  menu(index: number, event: MouseEvent): void;
}

export class TabStrip {
  readonly el: HTMLElement;
  private readonly list: HTMLElement;
  private hold: { index: number; timer: number } | null = null;
  private dragging: { stop: () => void } | null = null;

  constructor(private readonly host: TabHost) {
    this.list = h("div", { class: "fx-tabs-list", role: "tablist", ariaLabel: "Tabs" });
    const add = h("button", { class: "fx-tab-add", type: "button", title: "New tab", ariaLabel: "New tab" }, iconSvg("plus", 14));
    add.addEventListener("click", () => host.add());
    const beside = h(
      "button",
      { class: "fx-tab-beside", type: "button", title: "Two windows side by side", ariaLabel: "Two windows side by side" },
      iconSvg("split", 15),
    );
    beside.addEventListener("click", () => host.beside());
    this.el = h("div", { class: "fx-tabs" }, this.list, add, beside);
    this.el.addEventListener(TAB_IN, (event) => {
      if (host.take((event as CustomEvent<unknown>).detail)) event.preventDefault();
    });
    this.el.addEventListener("dragleave", (event) => {
      if (!(event.relatedTarget instanceof Node) || !this.el.contains(event.relatedTarget)) this.letGo();
    });
  }

  render(looks: TabLook[], open: number): void {
    this.dragging?.stop();
    const focused = this.list.contains(document.activeElement);
    this.list.replaceChildren(...looks.map((look, index) => this.tab(look, index, index === open, looks.length > 1)));
    const current = this.list.children[open];
    current?.scrollIntoView({ block: "nearest", inline: "nearest" });
    if (focused) current?.querySelector<HTMLElement>(".fx-tab-open")?.focus({ preventScroll: true });
  }

  stop(): void {
    this.letGo();
    this.dragging?.stop();
  }

  /** Dragging a tab: along the others, onto another window's tabs, or out into a window of its own. */
  private startDrag(el: HTMLElement, index: number, down: PointerEvent): void {
    if (down.button !== 0 || down.pointerType === "touch" || (down.target as Element).closest(".fx-tab-close")) return;
    this.dragging?.stop();
    let ghost: HTMLElement | null = null;
    let over: HTMLElement | null = null;
    const bounds = () => this.el.getBoundingClientRect();
    const outside = (event: PointerEvent): boolean => {
      const { top, bottom, left, right } = bounds();
      return event.clientY < top - LEAVE_PX || event.clientY > bottom + LEAVE_PX || event.clientX < left - LEAVE_PX || event.clientX > right + LEAVE_PX;
    };
    /** Another File Station window's tabs under the pointer. */
    const otherTabs = (event: PointerEvent): HTMLElement | null => {
      const bar = document.elementFromPoint(event.clientX, event.clientY)?.closest(".win-titlebar");
      const tabs = bar?.querySelector<HTMLElement>(".fx-tabs") ?? null;
      return tabs === this.el ? null : tabs;
    };
    const place = (event: PointerEvent): number => {
      const middles = [...this.list.children].map((tab) => {
        const { left, width } = tab.getBoundingClientRect();
        return left + width / 2;
      });
      return middles.filter((middle, at) => at !== index && middle < event.clientX).length;
    };
    const move = (event: PointerEvent): void => {
      if (!ghost) {
        if (Math.hypot(event.clientX - down.clientX, event.clientY - down.clientY) < DRAG_PX) return;
        ghost = h("div", { class: "fx-tab-ghost", ariaHidden: true }, el.querySelector(".fx-tab-label")?.textContent ?? "");
        document.body.appendChild(ghost);
        el.classList.add("is-dragged");
      }
      const { x, y } = clientToStage(event.clientX, event.clientY);
      ghost.style.left = `${x + 10}px`;
      ghost.style.top = `${y + 12}px`;
      const tabs = otherTabs(event);
      if (tabs !== over) {
        over?.classList.remove("is-tab-target");
        tabs?.classList.add("is-tab-target");
        over = tabs;
      }
      ghost.classList.toggle("is-window", !tabs && outside(event));
    };
    const stop = (): void => {
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", stop);
      window.removeEventListener("keydown", key, true);
      ghost?.remove();
      over?.classList.remove("is-tab-target");
      el.classList.remove("is-dragged");
      this.dragging = null;
    };
    const up = (event: PointerEvent): void => {
      const dragged = ghost !== null;
      const tabs = otherTabs(event);
      const left = outside(event);
      const to = place(event);
      stop();
      if (!dragged) return;
      // The click that follows is the end of the drag, not a choice of the tab.
      const swallow = (click: Event): void => click.stopPropagation();
      el.addEventListener("click", swallow, { capture: true, once: true });
      window.setTimeout(() => el.removeEventListener("click", swallow, { capture: true }), 0);
      if (tabs) {
        // Prevented: the other window has it now.
        if (!tabs.dispatchEvent(new CustomEvent(TAB_IN, { detail: this.host.give(index), cancelable: true }))) this.host.gone(index);
      } else if (left) this.host.leave(index, { clientX: event.clientX, clientY: event.clientY });
      else if (to !== index) this.host.move(index, to);
    };
    const key = (event: KeyboardEvent): void => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      stop();
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", stop);
    window.addEventListener("keydown", key, true);
    this.dragging = { stop };
  }

  private tab(look: TabLook, index: number, open: boolean, closes: boolean): HTMLElement {
    const button = h(
      "button",
      { class: "fx-tab-open", type: "button", role: "tab", title: look.title, tabIndex: open ? 0 : -1 },
      iconSvg(look.icon, 14),
      h("span", { class: "fx-tab-label" }, look.label),
    );
    button.setAttribute("aria-selected", String(open));
    button.addEventListener("click", () => this.host.open(index));
    button.addEventListener("keydown", (event) => {
      // Alt+Left goes back in the tab, from here too.
      if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
      const by = event.key === "ArrowRight" ? 1 : event.key === "ArrowLeft" ? -1 : 0;
      if (by !== 0) {
        event.preventDefault();
        event.stopPropagation();
        this.host.open((index + by + this.list.children.length) % this.list.children.length);
      } else if (event.key === "Delete" && closes) {
        event.preventDefault();
        event.stopPropagation();
        this.host.close(index);
      }
    });
    const el = h("div", { class: `fx-tab${open ? " is-open" : ""}`, role: "none" }, button);
    // The only tab is the window's title: it moves the window.
    if (!closes) el.dataset.windowDrag = "";
    if (closes) {
      const close = h("button", { class: "fx-tab-close", type: "button", title: "Close tab", ariaLabel: `Close ${look.label}`, tabIndex: -1 }, iconSvg("close", 11));
      close.addEventListener("click", () => this.host.close(index));
      el.appendChild(close);
      el.addEventListener("pointerdown", (event) => this.startDrag(el, index, event));
    }
    // The middle button closes a tab, as in a browser.
    el.addEventListener("mousedown", (event) => {
      if (event.button === 1) event.preventDefault();
    });
    el.addEventListener("auxclick", (event) => {
      if (event.button !== 1 || !closes) return;
      event.preventDefault();
      this.host.close(index);
    });
    el.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      event.stopPropagation();
      this.host.menu(index, event);
    });
    el.addEventListener("dragover", (event) => {
      if (!activeFileDrag() && !hasDragType(event, FILES_DRAG_TYPE)) return;
      event.preventDefault();
      if (event.dataTransfer) event.dataTransfer.dropEffect = event.ctrlKey || event.metaKey ? "copy" : "move";
      el.classList.add("is-drop-target");
      if (this.hold?.index === index) return;
      this.letGo();
      this.hold = { index, timer: window.setTimeout(() => this.host.open(index), HOLD_MS) };
    });
    el.addEventListener("dragleave", () => el.classList.remove("is-drop-target"));
    el.addEventListener("drop", (event) => {
      this.letGo();
      el.classList.remove("is-drop-target");
      this.host.drop(index, event);
    });
    return el;
  }

  private letGo(): void {
    if (this.hold) window.clearTimeout(this.hold.timer);
    this.hold = null;
  }
}

export function canAddTab(count: number): boolean {
  return count < MOST_TABS;
}
