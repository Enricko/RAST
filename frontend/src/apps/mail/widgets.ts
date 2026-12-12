// Mail's desktop widget: unread conversations in each of the account's inboxes.

import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { pollingWidget, widgetMessage, type AppWidgetDefinition } from "../../core/widgets";
import type { MailOverview } from "./types";

const MAX_ROWS = 4;

export const MAIL_WIDGETS: AppWidgetDefinition[] = [
  {
    id: "mail:inbox",
    title: "Inbox",
    description: "Unread conversations in your mailboxes",
    icon: "inbox",
    mount: pollingWidget<MailOverview>({
      everyMs: 30_000,
      load: (ctx) => ctx.api.get<MailOverview>("/api/mail"),
      render(overview, ctx) {
        const addresses = Array.isArray(overview.addresses) ? overview.addresses : [];
        ctx.setFooter("");
        if (addresses.length === 0) return [widgetMessage("mail", "You have no mail address yet.")];
        const unread = addresses.reduce((sum, address) => sum + (address.counts?.inbox ?? 0), 0);
        const rows = addresses.slice(0, MAX_ROWS).map((address) =>
          h(
            "li",
            { class: "widget-list-item" },
            h("span", { class: "widget-list-name", title: address.address }, address.name || address.address),
            h("span", { class: "widget-list-value" }, String(address.counts?.inbox ?? 0)),
          ),
        );
        const nodes: Node[] = [
          h(
            "button",
            { class: "widget-row widget-row-split widget-link", type: "button", onClick: () => ctx.openApp() },
            h("span", { class: "widget-strong widget-icon-label" }, iconSvg("inbox", 14), unread === 0 ? "No unread mail" : `${unread} unread`),
          ),
          h("ul", { class: "widget-list" }, ...rows),
        ];
        if (addresses.length > MAX_ROWS) {
          nodes.push(h("div", { class: "widget-muted widget-small" }, `+${addresses.length - MAX_ROWS} more in Mail`));
        }
        return nodes;
      },
    }),
  },
];
