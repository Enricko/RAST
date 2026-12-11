// Backup Center's desktop widget: the newest backup and whether it worked.
// It goes on every desktop when Backup Center is installed in App Center.

import { h } from "../../core/dom";
import { formatBytes, relativeTime } from "../../core/format";
import type { Backup } from "../../core/types";
import { pollingWidget, widgetMessage, type AppWidgetDefinition } from "../../core/widgets";

export const BACKUP_WIDGETS: AppWidgetDefinition[] = [
  {
    id: "backup:status",
    title: "Last Backup",
    description: "When the newest backup ran and whether it worked",
    icon: "backup",
    addOnInstall: true,
    mount: pollingWidget<Backup | null>({
      load: async (ctx) => {
        const payload = await ctx.api.get<{ items?: Backup[] }>("/api/backups", { page: 1, perPage: 1 });
        return Array.isArray(payload?.items) ? (payload.items[0] ?? null) : null;
      },
      render(backup, ctx) {
        ctx.setFooter("");
        if (!backup) return [widgetMessage("backup", "No backup yet.")];
        const at = backup.finishedAt ?? backup.createdAt;
        const state = backup.status === "done" ? "ok" : backup.status === "failed" ? "error" : "warning";
        const label = backup.status === "done" ? "Done" : backup.status === "failed" ? "Failed" : "Running";
        return [
          h(
            "div",
            { class: "widget-row widget-row-split" },
            h("span", { class: "widget-strong" }, relativeTime(at)),
            h("span", { class: `widget-list-value is-${state}` }, label),
          ),
          h(
            "div",
            { class: "widget-muted widget-small" },
            backup.status === "failed" && backup.error ? backup.error : `${formatBytes(backup.sizeBytes)} · ${backup.scope.join(", ")}`,
          ),
        ];
      },
    }),
  },
];
