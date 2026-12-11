// Desktop widgets that apps bring with them, as on a phone.
//
// Every app may offer widgets (`AppDefinition.widgets`). A widget's id is
// `<app id>:<name>`; Resource Monitor's first four widgets keep their older
// ids (`health`, `cpu-memory`, `storage`, `network`) so saved layouts keep
// working. The desktop shows a widget only while the account may open its
// app, and an app's widgets come and go with it:
//
//   * installing an app in App Center puts its `addOnInstall` widgets on
//     every desktop (the server adds them to each account's layout);
//   * uninstalling it takes its widgets off every desktop;
//   * people still add, move and remove widgets themselves (Widgets gallery,
//     drag, Delete), and a removed widget stays removed.
//
// Package Center apps declare their widgets in the package manifest
// (`app.window.widgets`) and mount them from their window module; see
// docs/APP-PACKAGES.md.

import type { ApiClient } from "./api";
import { h } from "./dom";
import { iconSvg } from "./icons";
import type { RealtimeStore } from "./realtime";

export { LEGACY_WIDGET_IDS, MAX_WIDGETS, widgetAppId } from "./widget-ids";

/** The state a widget's status pill shows (`null` hides the pill). */
export type WidgetStatus = "loading" | "live" | "stale" | "unavailable" | "denied" | "error";

export interface WidgetContext {
  api: ApiClient;
  realtime: RealtimeStore;
  /** The widget's content area (the card's title bar belongs to the desktop). */
  body: HTMLElement;
  /** Show a status pill next to the title (`null` hides it). */
  setStatus(status: WidgetStatus | null): void;
  /** A short line under the content ("Updated 5 s ago"); empty hides it. */
  setFooter(text: string): void;
  /** Open the widget's app (with parameters for its window). */
  openApp(params?: unknown): void;
  /** Run when the widget leaves the desktop. */
  onDispose(callback: () => void): void;
}

export interface WidgetInstance {
  destroy?(): void;
}

export interface AppWidgetDefinition {
  /** `<app id>:<name>` (Resource Monitor's first widgets keep their old ids). */
  id: string;
  title: string;
  description: string;
  /** Icon name for the card and the gallery (the app's icon when absent). */
  icon?: string;
  /**
   * Put the widget on every desktop when the app is installed. For built-in
   * apps the server keeps the same list (`BUILTIN_INSTALL_WIDGETS`).
   */
  addOnInstall?: boolean;
  /** Shown to accounts that never chose their own widgets. */
  starter?: boolean;
  mount(ctx: WidgetContext): WidgetInstance | void | Promise<WidgetInstance | void>;
}

/** Grey placeholder lines while a widget loads. */
export function widgetSkeleton(): Node[] {
  return [
    h("div", { class: "skeleton-line", style: "width:70%" }),
    h("div", { class: "skeleton-line", style: "width:90%" }),
    h("div", { class: "skeleton-line", style: "width:55%" }),
  ];
}

/** An icon and a sentence (no access, cannot load, nothing to show). */
export function widgetMessage(icon: string, text: string): HTMLElement {
  return h("div", { class: "widget-message" }, iconSvg(icon, 16), h("span", {}, text));
}

/** A labelled usage bar (0-100). */
export function widgetMeter(percent: number, label: string): HTMLElement {
  const clamped = Math.max(0, Math.min(100, Number.isFinite(percent) ? percent : 0));
  const level = clamped >= 90 ? "is-danger" : clamped >= 75 ? "is-warning" : "";
  return h(
    "div",
    { class: `widget-meter ${level}`, role: "meter", ariaLabel: label, ariaValueMin: "0", ariaValueMax: "100", ariaValueNow: String(Math.round(clamped)) },
    h("span", { class: "widget-meter-fill", style: `width:${clamped.toFixed(1)}%` }),
  );
}

/**
 * A widget that loads once, again every `everyMs` and on reconnect, and
 * renders what it got. A 401/403 shows "no access"; other failures keep the
 * last content (marked stale) or show a retry.
 */
export function pollingWidget<T>(options: {
  load(ctx: WidgetContext): Promise<T>;
  render(data: T, ctx: WidgetContext): Node[];
  everyMs?: number;
}): (ctx: WidgetContext) => WidgetInstance {
  return (ctx) => {
    let disposed = false;
    let loaded = false;
    let generation = 0;
    const refresh = async (): Promise<void> => {
      const mine = ++generation;
      if (!loaded) {
        ctx.setStatus("loading");
        ctx.body.replaceChildren(...widgetSkeleton());
      }
      try {
        const data = await options.load(ctx);
        if (disposed || mine !== generation) return;
        loaded = true;
        ctx.body.replaceChildren(...options.render(data, ctx));
        ctx.setStatus(null);
      } catch (error) {
        if (disposed || mine !== generation) return;
        const status = (error as { status?: number } | null)?.status;
        if (status === 401 || status === 403) {
          loaded = false;
          ctx.setStatus("denied");
          ctx.body.replaceChildren(widgetMessage("lock", "This is not available for your account."));
          return;
        }
        if (loaded) {
          ctx.setStatus("stale");
          return;
        }
        ctx.setStatus("error");
        const message = error instanceof Error ? error.message : String(error);
        ctx.body.replaceChildren(
          widgetMessage("warning", `Could not load: ${message}`),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void refresh() }, iconSvg("refresh", 13), "Retry"),
        );
      }
    };
    void refresh();
    const timer = window.setInterval(() => void refresh(), options.everyMs ?? 60_000);
    const offResync = ctx.realtime.onResync(() => void refresh());
    return {
      destroy() {
        disposed = true;
        window.clearInterval(timer);
        offResync();
      },
    };
  };
}
