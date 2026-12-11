// Docker's desktop widget: how many containers run, and which ones stopped.
// It goes on every desktop when Docker is installed in App Center.

import { h } from "../../core/dom";
import { pollingWidget, widgetMessage, type AppWidgetDefinition } from "../../core/widgets";
import type { EngineContainer } from "./model";

const MAX_ROWS = 4;

/** Running first, then the rest, by name. */
export function containerSummary(items: EngineContainer[]): { running: number; stopped: EngineContainer[]; total: number } {
  const running = items.filter((item) => item.state === "running").length;
  const stopped = items.filter((item) => item.state !== "running").sort((a, b) => a.name.localeCompare(b.name));
  return { running, stopped, total: items.length };
}

export const APPLICATIONS_WIDGETS: AppWidgetDefinition[] = [
  {
    id: "applications:containers",
    title: "Containers",
    description: "Running and stopped Docker containers",
    icon: "docker",
    addOnInstall: true,
    mount: pollingWidget<EngineContainer[]>({
      everyMs: 30_000,
      load: async (ctx) => {
        const payload = await ctx.api.get<{ items?: EngineContainer[] }>("/api/docker/containers", { perPage: 200 });
        return Array.isArray(payload?.items) ? payload.items : [];
      },
      render(items, ctx) {
        ctx.setFooter("");
        if (items.length === 0) return [widgetMessage("docker", "No containers yet.")];
        const { running, stopped, total } = containerSummary(items);
        return [
          h("div", { class: "widget-row widget-row-split" }, h("span", { class: "widget-strong" }, `${running} of ${total} running`)),
          stopped.length === 0
            ? h("div", { class: "widget-muted widget-small" }, "Every container is running")
            : h(
                "ul",
                { class: "widget-list" },
                ...stopped.slice(0, MAX_ROWS).map((item) =>
                  h(
                    "li",
                    { class: "widget-list-item", title: item.status },
                    h("span", { class: "widget-dot is-off", ariaHidden: true }),
                    h("span", { class: "widget-list-name" }, item.name),
                    h("span", { class: "widget-list-value is-off" }, item.state || "stopped"),
                  ),
                ),
              ),
        ];
      },
    }),
  },
];
