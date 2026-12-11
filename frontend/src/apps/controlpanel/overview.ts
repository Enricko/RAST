// Control Panel → All settings: the start page. Every page this account may
// open, as a tile with its icon and one line on what it holds, by group.

import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import type { TabRenderContext } from "./common";
import { pageDescription, pageLabel, type GroupPages, type PageTint } from "./pages";

/** A page's icon on a rounded, coloured tile. */
export function pageTile(icon: string, tint: PageTint, size: "sm" | "md" | "lg" = "sm"): HTMLElement {
  const glyph = size === "lg" ? 22 : size === "md" ? 18 : 15;
  return h("span", { class: `cp-tile cp-tile-${size} cp-tint-${tint}`, ariaHidden: true }, iconSvg(icon, glyph));
}

export function renderOverview(tab: TabRenderContext, groups: GroupPages[], isAdmin: boolean): void {
  // Replace, never add to, what the host holds: the Control Panel puts its
  // "Loading…" line there before calling a page's renderer.
  tab.host.replaceChildren(
    h(
      "div",
      { class: "cp-overview" },
      ...groups.map((group) =>
        h(
          "section",
          { class: "cp-overview-group", ariaLabel: group.label },
          h("h3", { class: "cp-overview-title" }, group.label),
          h(
            "div",
            { class: "cp-overview-grid" },
            ...group.pages.map((page) =>
              h(
                "button",
                { class: "cp-overview-item", type: "button", onClick: () => tab.open?.(page.id) },
                pageTile(page.icon, page.tint, "lg"),
                h(
                  "span",
                  { class: "cp-overview-text" },
                  h("span", { class: "cp-overview-name" }, pageLabel(page, isAdmin)),
                  h("span", { class: "cp-overview-detail" }, pageDescription(page.id, isAdmin)),
                ),
              ),
            ),
          ),
        ),
      ),
      isAdmin
        ? null
        : h("p", { class: "cp-overview-note small muted" }, "System settings and updates require an administrator."),
    ),
  );
}
