// Desktop widgets: each app brings its own (core/widgets.ts), as on a phone.
//
// The layer shows the account's layout (saved with its appearance), but only
// the widgets of apps the account may open now: a widget of an app that is
// uninstalled or not allowed stays in the saved layout and comes back with
// the app. Installing an app in App Center puts its `addOnInstall` widgets on
// every desktop (the server adds them to each layout); uninstalling it takes
// them off. People add more from the Widgets gallery (grouped by app), drag
// a widget by its title, move it with the arrow keys and remove it with
// Delete or its close button; a removed widget stays removed.
//
// Layout: widgets live in a layer covering the usable desktop (above the icons,
// below windows). A widget's position is stored as fractions of the free area
// (desktop size minus widget size), so it always stays fully visible when the
// browser gets smaller. Changes are saved to the account (appearance API).
// Widgets and icons never cover each other (shell/desktop-space.ts): a widget
// whose saved place is taken (a smaller window) is shown in the nearest free
// spot, or hidden until there is room; a dragged widget lands in the nearest
// free spot, which a dashed outline shows while dragging.

import type { AppDefinition } from "../core/app";
import type { ApiClient } from "../core/api";
import type { Appearance, AppearanceService, DesktopWidget, WidgetId } from "../core/appearance";
import { displayFactor } from "../core/display";
import { h } from "../core/dom";
import { appIconSvg, iconSvg } from "../core/icons";
import type { RealtimeStore } from "../core/realtime";
import type { ToastCenter } from "../core/toast";
import { modal } from "../core/ui";
import { MAX_WIDGETS, widgetMessage, type AppWidgetDefinition, type WidgetInstance, type WidgetStatus } from "../core/widgets";
import { arrangeWidgets, inflate, nearestFreeSpot, tidySpot, translate, type Point, type Rect, type Size, type WidgetBox } from "./desktop-space";

// Resource Monitor's feed and its helpers moved with its widgets.
export { MonitorFeed, sampleAge, staleAfterMs, type FeedState, type FeedStatus } from "../apps/monitor/widgets";

/** A widget the desktop can show now, with the app it belongs to. */
export interface AvailableWidget {
  app: AppDefinition;
  widget: AppWidgetDefinition;
}

/** Every widget of the given apps (the ones the account may open now), in app order. */
export function availableWidgets(apps: AppDefinition[]): AvailableWidget[] {
  const out: AvailableWidget[] = [];
  const seen = new Set<string>();
  for (const app of apps) {
    for (const widget of app.widgets ?? []) {
      if (seen.has(widget.id)) continue;
      seen.add(widget.id);
      out.push({ app, widget });
    }
  }
  return out;
}

/** Where starter widgets go: top right, then bottom right, then the rest top right. */
const STARTER_PLACES: ReadonlyArray<{ x: number; y: number }> = [
  { x: 1, y: 0 },
  { x: 1, y: 1 },
];

/**
 * The layout to show: the account's own list, or (for an account that never
 * chose its own) the starter widgets of the apps it may open.
 */
export function effectiveWidgets(
  appearance: Pick<Appearance, "widgets" | "widgetsCustomized">,
  available: AvailableWidget[],
): DesktopWidget[] {
  if (appearance.widgetsCustomized) return appearance.widgets.map((widget) => ({ ...widget }));
  return available
    .filter((entry) => entry.widget.starter)
    .map((entry, index) => ({ id: entry.widget.id, ...(STARTER_PLACES[index] ?? { x: 1, y: 0 }) }));
}

/** Widgets of a layout that this desktop shows now (known and allowed). */
export function shownWidgets(layout: DesktopWidget[], available: AvailableWidget[]): DesktopWidget[] {
  const ids = new Set(available.map((entry) => entry.widget.id));
  return layout.filter((widget) => ids.has(widget.id));
}

// ---------------------------------------------------------------------------
// Widget cards
// ---------------------------------------------------------------------------

interface Card {
  id: WidgetId;
  el: HTMLElement;
  head: HTMLElement;
  pill: HTMLElement;
  body: HTMLElement;
  foot: HTMLElement;
  instance: WidgetInstance | null;
  disposers: Array<() => void>;
  disposed: boolean;
}

const STATUS_LABEL: Record<WidgetStatus, string> = {
  loading: "Loading",
  live: "Live",
  stale: "Stale",
  unavailable: "Unavailable",
  denied: "No access",
  error: "Error",
};

// ---------------------------------------------------------------------------
// Layer controller
// ---------------------------------------------------------------------------

export interface WidgetLayerOptions {
  layer: HTMLElement;
  api: ApiClient;
  realtime: RealtimeStore;
  appearance: AppearanceService;
  toast: ToastCenter;
  /** Apps this account may open now (installed and allowed), in order. */
  apps: () => AppDefinition[];
  openApp: (appId: string, params?: unknown) => void;
  /** Cells the desktop icons use, in the desktop's pixels (the layers' shared offset parent). */
  iconRects?: () => Rect[];
}

export interface WidgetLayer {
  /** Show exactly this layout (widgets of apps the account cannot open stay hidden). */
  sync(widgets: DesktopWidget[]): void;
  /** Show the layout being saved, else the account's saved (or starter) layout. */
  showSaved(): void;
  openCatalog(): void;
  /** Apps were installed, uninstalled, allowed or revoked: show what is available now. */
  permissionsChanged(): void;
  /** Lay the widgets out again around the icons (after the icons moved). */
  arrange(): void;
  /** Widgets shown now, in the desktop's pixels. */
  rects(): Rect[];
  dispose(): void;
}

/** Space kept between two widgets. */
const LAYER_GAP = 12;
/** Space kept between a widget and an icon's cell (the cell has its own 2 px). */
const ICON_MARGIN = 6;
const KEY_STEP = 24;

export function createWidgetLayer(options: WidgetLayerOptions): WidgetLayer {
  const { layer, appearance, toast } = options;
  const cards = new Map<WidgetId, Card>();
  let layout: DesktopWidget[] = [];
  let dragging: WidgetId | null = null;
  let disposed = false;
  let keySaveTimer: number | undefined;
  let catalogRefresh: (() => void) | null = null;
  /** Where each widget is shown now (layer pixels); absent = hidden for lack of room. */
  const shownAt = new Map<WidgetId, Point>();
  /** Where a dragged widget will land. */
  const dropMarker = h("div", { class: "widget-drop", ariaHidden: true, hidden: true });
  layer.prepend(dropMarker);

  const available = (): AvailableWidget[] => availableWidgets(options.apps());
  const find = (id: WidgetId): AvailableWidget | undefined => available().find((entry) => entry.widget.id === id);

  // Keep every widget inside the usable desktop: on resize and whenever a
  // card's own size changes (content arrives, fonts load).
  const resizeObserver =
    typeof ResizeObserver === "function" ? new ResizeObserver(() => positionAll()) : null;
  resizeObserver?.observe(layer);
  const onWindowResize = (): void => positionAll();
  if (!resizeObserver) window.addEventListener("resize", onWindowResize);

  function freeArea(card: Card): { width: number; height: number } {
    return {
      width: Math.max(0, layer.clientWidth - card.el.offsetWidth),
      height: Math.max(0, layer.clientHeight - card.el.offsetHeight),
    };
  }

  const sizeOf = (card: Card): Size => ({ width: card.el.offsetWidth, height: card.el.offsetHeight });
  const bounds = (): Size => ({ width: layer.clientWidth, height: layer.clientHeight });

  /** A widget's saved place on this desktop, in layer pixels. */
  function desiredFor(card: Card, widget: DesktopWidget): Point {
    const area = freeArea(card);
    return { left: Math.round(widget.x * area.width), top: Math.round(widget.y * area.height) };
  }

  /** Icon cells (with their margin) in layer pixels. */
  function iconObstacles(): Rect[] {
    const rects = options.iconRects?.() ?? [];
    return rects.map((rect) => inflate(translate(rect, -layer.offsetLeft, -layer.offsetTop), ICON_MARGIN));
  }

  /** Everything a widget must keep clear of: icons and the other shown widgets. */
  function obstaclesFor(id: WidgetId): Rect[] {
    const out = iconObstacles();
    for (const [otherId, at] of shownAt) {
      const other = cards.get(otherId);
      if (otherId === id || !other) continue;
      out.push(inflate({ ...at, ...sizeOf(other) }, LAYER_GAP));
    }
    return out;
  }

  function place(card: Card, at: Point | null): void {
    const hidden = at === null;
    if (at) {
      card.el.style.left = `${Math.round(at.left)}px`;
      card.el.style.top = `${Math.round(at.top)}px`;
      shownAt.set(card.id, { left: Math.round(at.left), top: Math.round(at.top) });
    } else {
      shownAt.delete(card.id);
    }
    // Hidden for lack of room: still measurable (visibility), never focusable.
    card.el.style.visibility = hidden ? "hidden" : "";
    card.el.inert = hidden;
    if (hidden) card.el.dataset.noRoom = "true";
    else delete card.el.dataset.noRoom;
  }

  /**
   * Lay every widget out around the icons. The widget moved last keeps its
   * place first; the others follow from the top down, so a stack of widgets
   * stays in the same order when the desktop gets smaller and they have to
   * make room for each other.
   */
  function positionAll(): void {
    if (disposed) return;
    const boxes: WidgetBox[] = [];
    for (const widget of layout) {
      if (widget.id === dragging) continue;
      const card = cards.get(widget.id);
      if (!card) continue;
      boxes.push({ id: widget.id, size: sizeOf(card), desired: desiredFor(card, widget) });
    }
    const last = boxes.pop();
    boxes.sort((a, b) => a.desired.top - b.desired.top || b.desired.left - a.desired.left);
    if (last) boxes.unshift(last);
    const draggedCard = dragging ? cards.get(dragging) : undefined;
    const draggedAt = dragging ? shownAt.get(dragging) : undefined;
    const obstacles = iconObstacles();
    if (draggedCard && draggedAt) obstacles.push(inflate({ ...draggedAt, ...sizeOf(draggedCard) }, LAYER_GAP));
    const placed = arrangeWidgets(boxes, bounds(), obstacles, LAYER_GAP);
    let visibilityChanged = false;
    for (const [id, at] of placed) {
      const card = cards.get(id as WidgetId);
      if (!card) continue;
      if (shownAt.has(card.id) !== (at !== null)) visibilityChanged = true;
      place(card, at);
    }
    if (visibilityChanged) catalogRefresh?.();
  }

  function fractionsFor(card: Card, left: number, top: number): { x: number; y: number } {
    const area = freeArea(card);
    const x = area.width > 0 ? left / area.width : 0;
    const y = area.height > 0 ? top / area.height : 0;
    const round = (value: number): number => Math.round(Math.max(0, Math.min(1, value)) * 10_000) / 10_000;
    return { x: round(x), y: round(y) };
  }

  function persist(): void {
    void appearance.saveWidgets(layout).then((ok) => {
      if (ok || disposed) return;
      toast.warning("Could not save the widget layout to your account. Showing the saved layout.");
      showSaved();
    });
  }

  function setStatus(card: Card, status: WidgetStatus | null): void {
    card.el.dataset.status = status ?? "";
    card.pill.hidden = status === null;
    card.pill.className = status ? `widget-pill is-${status}` : "widget-pill";
    card.pill.textContent = status ? STATUS_LABEL[status] : "";
    card.el.classList.toggle("is-stale", status === "stale");
  }

  function setFooter(card: Card, text: string): void {
    card.foot.textContent = text;
    card.foot.hidden = !text;
  }

  /** Hand the card's body to the widget's own code. */
  function mountWidget(card: Card, entry: AvailableWidget): void {
    const failed = (error: unknown): void => {
      if (card.disposed) return;
      console.error(`widget ${card.id} failed`, error);
      setStatus(card, "error");
      card.body.replaceChildren(widgetMessage("warning", `${entry.widget.title} could not start.`));
      setFooter(card, "");
    };
    try {
      const result = entry.widget.mount({
        api: options.api,
        realtime: options.realtime,
        body: card.body,
        setStatus: (status) => {
          if (!card.disposed) setStatus(card, status);
        },
        setFooter: (text) => {
          if (!card.disposed) setFooter(card, String(text ?? ""));
        },
        openApp: (params) => options.openApp(entry.app.id, params),
        onDispose: (callback) => {
          card.disposers.push(callback);
        },
      });
      void Promise.resolve(result).then((instance) => {
        if (!instance) return;
        if (card.disposed) instance.destroy?.();
        else card.instance = instance;
      }, failed);
    } catch (error) {
      failed(error);
    }
  }

  function destroyCard(card: Card): void {
    if (card.disposed) return;
    card.disposed = true;
    resizeObserver?.unobserve(card.el);
    card.el.remove();
    try {
      card.instance?.destroy?.();
    } catch (error) {
      console.error(`widget ${card.id} failed to stop`, error);
    }
    for (const dispose of card.disposers.splice(0)) {
      try {
        dispose();
      } catch (error) {
        console.error(`widget ${card.id} failed to stop`, error);
      }
    }
  }

  function buildCard(entry: AvailableWidget): Card {
    const { app, widget } = entry;
    const id = widget.id;
    const pill = h("span", { class: "widget-pill", hidden: true });
    const removeButton = h(
      "button",
      {
        class: "widget-action",
        type: "button",
        ariaLabel: `Remove ${widget.title} widget`,
        title: "Remove widget",
        onClick: () => remove(id),
      },
      iconSvg("close", 13),
    );
    const openButton = h(
      "button",
      {
        class: "widget-action",
        type: "button",
        ariaLabel: `Open ${app.name}`,
        title: `Open ${app.name}`,
        onClick: () => options.openApp(app.id),
      },
      iconSvg("external", 13),
    );
    const head = h(
      "div",
      { class: "widget-head" },
      h("span", { class: "widget-head-icon" }, appIconSvg(app.id, widget.icon ?? app.icon, 16)),
      h("span", { class: "widget-title" }, widget.title),
      pill,
      h("span", { class: "widget-actions" }, openButton, removeButton),
    );
    const body = h("div", { class: "widget-body" });
    const foot = h("div", { class: "widget-foot", hidden: true });
    const el = h(
      "section",
      {
        class: "desktop-widget",
        tabIndex: 0,
        role: "group",
        ariaLabel: `${widget.title} widget from ${app.name}. Drag the title or use the arrow keys to move it; Delete removes it.`,
        dataset: { widget: id, app: app.id },
      },
      head,
      body,
      foot,
    );
    const card: Card = { id, el, head, pill, body, foot, instance: null, disposers: [], disposed: false };
    attachDrag(card);
    attachKeys(card);
    resizeObserver?.observe(el);
    mountWidget(card, entry);
    return card;
  }

  // ------------------------------------------------------------- dragging
  function attachDrag(card: Card): void {
    card.head.addEventListener("pointerdown", (event) => {
      if (event.button !== 0) return;
      if ((event.target as Element).closest("button")) return;
      event.preventDefault();
      const startX = event.clientX;
      const startY = event.clientY;
      const startLeft = card.el.offsetLeft;
      const startTop = card.el.offsetTop;
      const wasOnTop = layout[layout.length - 1]?.id === card.id;
      dragging = card.id;
      bringToFront(card.id);
      card.el.classList.add("is-dragging");
      card.head.setPointerCapture(event.pointerId);
      const area = freeArea(card);
      const size = sizeOf(card);
      const space = bounds();
      // Icons and the other widgets do not move while this one is dragged.
      const obstacles = obstaclesFor(card.id);
      let left = startLeft;
      let top = startTop;
      let landing: Point | null = { left: startLeft, top: startTop };
      // Pointer deltas are on-screen pixels; widgets are placed in desktop pixels.
      const f = displayFactor();
      const move = (moveEvent: PointerEvent): void => {
        left = Math.max(0, Math.min(area.width, startLeft + (moveEvent.clientX - startX) / f));
        top = Math.max(0, Math.min(area.height, startTop + (moveEvent.clientY - startY) / f));
        card.el.style.left = `${Math.round(left)}px`;
        card.el.style.top = `${Math.round(top)}px`;
        landing = nearestFreeSpot(size, { left: Math.round(left), top: Math.round(top) }, space, obstacles);
        showDropMarker(landing, size);
      };
      const end = (): void => {
        card.head.removeEventListener("pointermove", move);
        card.head.removeEventListener("pointerup", end);
        card.head.removeEventListener("pointercancel", end);
        card.el.classList.remove("is-dragging");
        dropMarker.hidden = true;
        dragging = null;
        // No free spot anywhere near: back to where it was.
        const at = landing ?? { left: startLeft, top: startTop };
        const moved = Math.abs(at.left - startLeft) > 1 || Math.abs(at.top - startTop) > 1;
        place(card, at);
        if (moved) {
          const { x, y } = fractionsFor(card, at.left, at.top);
          layout = layout.map((widget) => (widget.id === card.id ? { ...widget, x, y } : widget));
        }
        if (moved || !wasOnTop) persist();
        positionAll();
      };
      card.head.addEventListener("pointermove", move);
      card.head.addEventListener("pointerup", end);
      card.head.addEventListener("pointercancel", end);
    });
  }

  function showDropMarker(at: Point | null, size: Size): void {
    if (!at) {
      dropMarker.hidden = true;
      return;
    }
    dropMarker.style.left = `${Math.round(at.left)}px`;
    dropMarker.style.top = `${Math.round(at.top)}px`;
    dropMarker.style.width = `${size.width}px`;
    dropMarker.style.height = `${size.height}px`;
    dropMarker.hidden = false;
  }

  function attachKeys(card: Card): void {
    card.el.addEventListener("keydown", (event) => {
      if (event.target !== card.el) return;
      if (event.key === "Delete" || event.key === "Backspace") {
        event.preventDefault();
        remove(card.id);
        return;
      }
      const step = event.shiftKey ? 4 : KEY_STEP;
      const delta: Record<string, [number, number]> = {
        ArrowLeft: [-step, 0],
        ArrowRight: [step, 0],
        ArrowUp: [0, -step],
        ArrowDown: [0, step],
      };
      const move = delta[event.key];
      if (!move) return;
      event.preventDefault();
      const area = freeArea(card);
      const left = Math.max(0, Math.min(area.width, card.el.offsetLeft + move[0]));
      const top = Math.max(0, Math.min(area.height, card.el.offsetTop + move[1]));
      // Up to the next icon or widget, never over it.
      const at = nearestFreeSpot(sizeOf(card), { left, top }, bounds(), obstaclesFor(card.id));
      if (!at || (at.left === card.el.offsetLeft && at.top === card.el.offsetTop)) return;
      place(card, at);
      const { x, y } = fractionsFor(card, at.left, at.top);
      layout = layout.map((widget) => (widget.id === card.id ? { ...widget, x, y } : widget));
      window.clearTimeout(keySaveTimer);
      keySaveTimer = window.setTimeout(() => persist(), 500);
    });
  }

  function bringToFront(id: WidgetId): void {
    const index = layout.findIndex((widget) => widget.id === id);
    if (index < 0 || index === layout.length - 1) return;
    const [widget] = layout.splice(index, 1);
    layout.push(widget!);
    const card = cards.get(id);
    if (card) layer.appendChild(card.el);
  }

  // ------------------------------------------------------- add / remove
  function add(id: WidgetId): void {
    if (!appearance.isKnown) {
      toast.error("Your saved desktop could not be loaded yet, so widgets cannot be changed. Try again in a moment.");
      return;
    }
    if (layout.some((widget) => widget.id === id)) return;
    const entry = find(id);
    if (!entry) return;
    if (layout.length >= MAX_WIDGETS) {
      toast.warning(`A desktop holds up to ${MAX_WIDGETS} widgets. Remove one to add ${entry.widget.title}.`);
      return;
    }
    const card = cards.get(id) ?? buildCard(entry);
    cards.set(id, card);
    card.el.style.visibility = "hidden";
    layer.appendChild(card.el);
    // Next in the stack on the right (icons fill from the top left).
    const size = sizeOf(card);
    const space = bounds();
    const at = tidySpot(size, { left: space.width - size.width, top: 0 }, space, obstaclesFor(id));
    if (!at) {
      destroyCard(card);
      cards.delete(id);
      toast.warning(
        `There is no free space on the desktop for ${entry.widget.title}. Move or remove icons or widgets, make the window bigger, or choose a smaller Scale in Display settings.`,
      );
      return;
    }
    layout = [...layout, { id, ...fractionsFor(card, at.left, at.top) }];
    place(card, at);
    persist();
    catalogRefresh?.();
  }

  function remove(id: WidgetId): void {
    if (!appearance.isKnown) {
      toast.error("Your saved desktop could not be loaded yet, so widgets cannot be changed. Try again in a moment.");
      return;
    }
    const card = cards.get(id);
    const hadFocus = card?.el.contains(document.activeElement) ?? false;
    layout = layout.filter((widget) => widget.id !== id);
    if (card) {
      destroyCard(card);
      cards.delete(id);
    }
    shownAt.delete(id);
    // The space it used may fit a widget that had no room.
    positionAll();
    persist();
    catalogRefresh?.();
    // Keep keyboard users on the desktop rather than losing focus to <body>.
    if (hadFocus) {
      const next = layout[layout.length - 1];
      const nextCard = next ? cards.get(next.id) : undefined;
      nextCard?.el.focus({ preventScroll: true });
    }
  }

  // ---------------------------------------------------------------- sync
  function sync(widgets: DesktopWidget[]): void {
    if (disposed) return;
    // A drag in progress owns its card; its drop saves the final layout.
    if (dragging) return;
    // The whole layout is kept (and saved), the shown part is what this
    // account may open now.
    layout = widgets.map((widget) => ({ ...widget }));
    const entries = available();
    const wanted = new Set(shownWidgets(layout, entries).map((widget) => widget.id));
    for (const [id, card] of cards) {
      if (wanted.has(id)) continue;
      destroyCard(card);
      cards.delete(id);
      shownAt.delete(id);
    }
    for (const widget of layout) {
      if (!wanted.has(widget.id)) continue;
      let card = cards.get(widget.id);
      if (!card) {
        const entry = entries.find((item) => item.widget.id === widget.id);
        if (!entry) continue;
        card = buildCard(entry);
        cards.set(widget.id, card);
      }
      // Array order is stacking order.
      layer.appendChild(card.el);
    }
    positionAll();
    catalogRefresh?.();
  }

  function showSaved(): void {
    if (!appearance.isKnown) return;
    sync(appearance.pendingWidgets ?? effectiveWidgets(appearance.value, available()));
  }

  // ------------------------------------------------------------- catalog
  function openCatalog(): void {
    const list = h("div", { class: "widget-catalog-groups" });
    const notice = h("div", { class: "banner banner-warning", hidden: true, role: "status" });
    const render = (): void => {
      const known = appearance.isKnown;
      const entries = available();
      const full = layout.length >= MAX_WIDGETS;
      notice.hidden = known && entries.length > 0;
      notice.textContent = !known
        ? "Your saved desktop could not be loaded yet, so widgets cannot be changed. Try again in a moment."
        : "None of the apps you can open offers a widget.";
      const groups = new Map<string, AvailableWidget[]>();
      for (const entry of entries) {
        const group = groups.get(entry.app.id) ?? [];
        group.push(entry);
        groups.set(entry.app.id, group);
      }
      list.replaceChildren(
        ...[...groups.values()].map((group) => {
          const app = group[0]!.app;
          return h(
            "section",
            { class: "widget-catalog-group", ariaLabel: `${app.name} widgets` },
            h("h3", { class: "widget-catalog-app" }, appIconSvg(app.id, app.icon, 18), h("span", {}, app.name)),
            h(
              "ul",
              { class: "widget-catalog", role: "list" },
              ...group.map(({ widget }) => {
                const active = layout.some((item) => item.id === widget.id);
                const noRoom = active && cards.has(widget.id) && !shownAt.has(widget.id) && dragging !== widget.id;
                const button = h(
                  "button",
                  {
                    class: `btn btn-sm ${active ? "btn-ghost" : "btn-primary"}`,
                    type: "button",
                    ariaPressed: active,
                    ariaLabel: active ? `Remove ${widget.title} from the desktop` : `Add ${widget.title} to the desktop`,
                    disabled: !known || (!active && full),
                    title: !active && full ? `A desktop holds up to ${MAX_WIDGETS} widgets` : undefined,
                    onClick: () => (active ? remove(widget.id) : add(widget.id)),
                  },
                  iconSvg(active ? "close" : "plus", 13),
                  active ? "Remove" : "Add",
                );
                return h(
                  "li",
                  { class: `widget-catalog-item${active ? " is-active" : ""}` },
                  h("span", { class: "widget-catalog-icon" }, iconSvg(widget.icon ?? app.icon, 18)),
                  h(
                    "span",
                    { class: "widget-catalog-text" },
                    h(
                      "span",
                      { class: "widget-catalog-title" },
                      widget.title,
                      active ? h("span", { class: noRoom ? "badge warning" : "badge" }, noRoom ? "No room" : "On desktop") : null,
                    ),
                    h(
                      "span",
                      { class: "widget-catalog-detail" },
                      noRoom
                        ? "Hidden: there is no free space for it on this screen. It comes back when there is room (a bigger window, a smaller Scale, or fewer icons)."
                        : widget.description,
                    ),
                  ),
                  button,
                );
              }),
            ),
          );
        }),
      );
    };
    render();
    catalogRefresh = render;
    modal({
      title: "Widgets",
      body: h(
        "div",
        { class: "widget-catalog-wrap" },
        h(
          "p",
          { class: "muted small" },
          "Each app brings its own widgets, and installing an app can add them for you. Drag a widget by its title to move it; your layout is saved to your account.",
        ),
        notice,
        list,
      ),
      actions: [{ label: "Done", variant: "primary", onClick: (close) => close() }],
      onClose: () => {
        if (catalogRefresh === render) catalogRefresh = null;
      },
    });
  }

  function permissionsChanged(): void {
    // Apps installed, uninstalled, allowed or revoked: their widgets follow.
    showSaved();
    catalogRefresh?.();
  }

  function dispose(): void {
    disposed = true;
    window.clearTimeout(keySaveTimer);
    for (const card of cards.values()) destroyCard(card);
    resizeObserver?.disconnect();
    if (!resizeObserver) window.removeEventListener("resize", onWindowResize);
    cards.clear();
    shownAt.clear();
    dropMarker.remove();
  }

  function rects(): Rect[] {
    const out: Rect[] = [];
    for (const [id, at] of shownAt) {
      const card = cards.get(id);
      if (card) out.push(translate({ ...at, ...sizeOf(card) }, layer.offsetLeft, layer.offsetTop));
    }
    return out;
  }

  return { sync, showSaved, openCatalog, permissionsChanged, arrange: positionAll, rects, dispose };
}
