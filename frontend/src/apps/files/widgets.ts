// File Station's desktop widget: how much of the account's storage is used.

import { h } from "../../core/dom";
import { formatBytes, formatPercent } from "../../core/format";
import { pollingWidget, widgetMeter, type AppWidgetDefinition } from "../../core/widgets";
import type { UsageStats } from "./types";

export const FILES_WIDGETS: AppWidgetDefinition[] = [
  {
    id: "files:usage",
    title: "My Storage",
    description: "How much of your storage is used",
    icon: "disk",
    mount: pollingWidget<UsageStats>({
      load: (ctx) => ctx.api.get<UsageStats>("/api/files/usage"),
      render(usage, ctx) {
        const used = usage.usedBytes ?? 0;
        const quota = usage.quotaBytes ?? 0;
        const trash = usage.trashBytes ?? 0;
        ctx.setFooter(trash > 0 ? `${formatBytes(trash)} in the trash` : "");
        if (quota <= 0) {
          return [
            h("div", { class: "widget-row widget-row-split" }, h("span", { class: "widget-strong" }, formatBytes(used)), h("span", { class: "widget-muted" }, "used")),
            h("div", { class: "widget-muted widget-small" }, "No storage limit on your account"),
          ];
        }
        const percent = (used / quota) * 100;
        return [
          h("div", { class: "widget-row widget-row-split" }, h("span", { class: "widget-strong" }, `${formatBytes(used)} of ${formatBytes(quota)}`), h("span", { class: "widget-muted" }, formatPercent(percent))),
          widgetMeter(percent, "Storage used"),
          h("div", { class: "widget-muted widget-small" }, `${formatBytes(Math.max(0, quota - used))} free`),
        ];
      },
    }),
  },
];
