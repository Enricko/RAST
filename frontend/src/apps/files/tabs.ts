// Tabs of a File Station window, in its title bar as in Windows 11. Each tab
// is a place with its own way back; the station keeps what they hold.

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
  menu(index: number, event: MouseEvent): void;
}

export class TabStrip {
  readonly el: HTMLElement;
  private readonly list: HTMLElement;
  private hold: { index: number; timer: number } | null = null;

  constructor(private readonly host: TabHost) {
    this.list = h("div", { class: "fx-tabs-list", role: "tablist", ariaLabel: "Tabs" });
    const add = h("button", { class: "fx-tab-add", type: "button", title: "New tab", ariaLabel: "New tab" }, iconSvg("plus", 14));
    add.addEventListener("click", () => host.add());
    this.el = h("div", { class: "fx-tabs" }, this.list, add);
    this.el.addEventListener("dragleave", (event) => {
      if (!(event.relatedTarget instanceof Node) || !this.el.contains(event.relatedTarget)) this.letGo();
    });
  }

  render(looks: TabLook[], open: number): void {
    const focused = this.list.contains(document.activeElement);
    this.list.replaceChildren(...looks.map((look, index) => this.tab(look, index, index === open, looks.length > 1)));
    const current = this.list.children[open];
    current?.scrollIntoView({ block: "nearest", inline: "nearest" });
    if (focused) current?.querySelector<HTMLElement>(".fx-tab-open")?.focus({ preventScroll: true });
  }

  stop(): void {
    this.letGo();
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
