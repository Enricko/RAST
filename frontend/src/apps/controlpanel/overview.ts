// Control Panel → All settings: the start page. What needs attention, when
// something does, and every page this account may open, as a tile with its
// icon and one line on what it holds, by group.

import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import type { ComponentStatusResponse, Page, SystemInfo, UpdateView, User } from "../../core/types";
import { needsAttention, ownNeeds, type Facts, type Need } from "./attention";
import type { TabRenderContext } from "./common";
import { pageDescription, pageLabel, type GroupPages, type PageTint } from "./pages";

/** A page's icon on a rounded, coloured tile. */
export function pageTile(icon: string, tint: PageTint, size: "sm" | "md" | "lg" = "sm"): HTMLElement {
  const glyph = size === "lg" ? 22 : size === "md" ? 18 : 15;
  return h("span", { class: `cp-tile cp-tile-${size} cp-tint-${tint}`, ariaHidden: true }, iconSvg(icon, glyph));
}

const LOOK_AGAIN_MS = 60_000;

/** Ask the pages behind the list; one that fails leaves its part out. */
async function askAll(tab: TabRenderContext): Promise<Facts> {
  const get = <T>(path: string, query?: Record<string, unknown>): Promise<T | undefined> =>
    tab.ctx.api.get<T>(path, query).catch(() => undefined);
  const [alerts, overload, update, certificates, info, components, users] = await Promise.all([
    get<NonNullable<Facts["alerts"]>>("/api/alerts"),
    get<NonNullable<Facts["overload"]>>("/api/overload"),
    get<UpdateView>("/api/system/update"),
    get<NonNullable<Facts["certificates"]>>("/api/security/certificates"),
    get<SystemInfo>("/api/system/info"),
    get<ComponentStatusResponse>("/api/system/components"),
    get<Page<User>>("/api/users", { page: 1, perPage: 100 }),
  ]);
  return { alerts, overload, update, certificates, info, components, users: users?.items };
}

function needRow(tab: TabRenderContext, need: Need): HTMLElement {
  return h(
    "button",
    { class: `cp-need is-${need.tone}`, type: "button", onClick: () => tab.open?.(need.tab, need.section) },
    h("span", { class: "cp-need-icon", ariaHidden: true }, iconSvg(need.tone === "info" ? "download" : "warning", 17)),
    h(
      "span",
      { class: "cp-need-text" },
      h("span", { class: "cp-need-title" }, need.title),
      h("span", { class: "cp-need-detail" }, need.detail),
    ),
    h("span", { class: "cp-need-go", ariaHidden: true }, iconSvg("chevronRight", 15)),
  );
}

/** Keeps the list of what needs attention; hidden while nothing does. */
function watchNeeds(tab: TabRenderContext, isAdmin: boolean): { el: HTMLElement; stop: () => void } {
  const list = h("div", { class: "cp-needs" });
  const el = h("section", { class: "cp-overview-needs", ariaLabel: "Needs attention", hidden: true }, h("h3", { class: "cp-overview-title" }, "Needs attention"), list);
  let stopped = false;
  let shown = "";
  const look = async (): Promise<void> => {
    const needs = isAdmin ? needsAttention(await askAll(tab)) : ownNeeds(tab.ctx.store.get().user);
    // Drawn again only when it says something else: a row may have the focus.
    const next = JSON.stringify(needs);
    if (stopped || next === shown) return;
    shown = next;
    list.replaceChildren(...needs.map((need) => needRow(tab, need)));
    el.hidden = needs.length === 0;
  };
  void look();
  const again = debounceTask(() => void look(), 600);
  const realtime = getRealtime(tab.ctx.events);
  const kinds = isAdmin
    ? ["alerts.changed", "overload.changed", "system.update", "security.changed", "user.changed", "file.quota"]
    : ["user.changed", "file.quota"];
  const stops = [...kinds.map((kind) => realtime.on(kind, () => again.run())), realtime.onResync(() => again.run())];
  // Disks and components say nothing when they change.
  const timer = isAdmin
    ? window.setInterval(() => {
        if (document.visibilityState === "visible") void look();
      }, LOOK_AGAIN_MS)
    : undefined;
  return {
    el,
    stop: () => {
      stopped = true;
      again.cancel();
      window.clearInterval(timer);
      for (const end of stops) end();
    },
  };
}

export function renderOverview(tab: TabRenderContext, groups: GroupPages[], isAdmin: boolean): () => void {
  const needs = watchNeeds(tab, isAdmin);
  // Replace, never add to, what the host holds: the Control Panel puts its
  // "Loading…" line there before calling a page's renderer.
  tab.host.replaceChildren(
    h(
      "div",
      { class: "cp-overview" },
      needs.el,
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
  return needs.stop;
}
