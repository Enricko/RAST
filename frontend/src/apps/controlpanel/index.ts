// Control Panel: profile, appearance, users, shared folders, storage, mail,
// components, network, security (with its Certificate tab), update, settings.
// Every value comes from the live API; unavailable endpoints render an explicit
// "not available yet" state instead of placeholder numbers.

import type { AppContext, AppDefinition } from "../../core/app";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { errorMessage } from "../../core/ui";
import type { TabRenderer } from "./common";
import { renderAppearanceTab } from "./appearance";
import { renderComponentsTab } from "./components";
import { renderMailTab } from "./mail";
import { renderProfileTab } from "./profile";
import { renderNetworkTab } from "./network";
import { renderSecurityTab } from "./security";
import { renderSettingsTab } from "./settings";
import { renderSharesTab } from "./shares";
import { renderStorageTab } from "./storage";
import { renderUpdateTab } from "./update";
import { renderUsersTab } from "./users";

interface TabDefinition {
  id: string;
  label: string;
  userLabel?: string;
  icon: string;
  adminOnly: boolean;
  render: TabRenderer;
}

const TABS: TabDefinition[] = [
  { id: "profile", label: "Profile", icon: "user", adminOnly: false, render: renderProfileTab },
  { id: "appearance", label: "Appearance", icon: "wallpaper", adminOnly: false, render: renderAppearanceTab },
  { id: "users", label: "Users & Groups", userLabel: "My Groups", icon: "users", adminOnly: false, render: renderUsersTab },
  { id: "shares", label: "Shared folders", icon: "share", adminOnly: false, render: renderSharesTab },
  { id: "storage", label: "Storage", icon: "disk", adminOnly: false, render: renderStorageTab },
  { id: "mail", label: "Mail", icon: "mail", adminOnly: false, render: renderMailTab },
  { id: "components", label: "Components", icon: "activity", adminOnly: false, render: renderComponentsTab },
  { id: "network", label: "Network", icon: "network", adminOnly: true, render: renderNetworkTab },
  { id: "security", label: "Security", icon: "shield", adminOnly: true, render: renderSecurityTab },
  { id: "update", label: "Update", icon: "download", adminOnly: true, render: renderUpdateTab },
  { id: "settings", label: "Settings", icon: "settings", adminOnly: true, render: renderSettingsTab },
];

export const controlPanelApp: AppDefinition = {
  id: "controlpanel",
  name: "Control Panel",
  icon: "control",
  description: "Profile, users, shared folders, storage and system settings",
  singleton: true,
  defaultSize: { w: 1060, h: 700 },
  minSize: { w: 420, h: 380 },
  mount(ctx) {
    return mountControlPanel(ctx);
  },
};

async function mountControlPanel(ctx: AppContext): Promise<void> {
  const params = placeOf(ctx.params);
  const isAdmin = ctx.store.isAdmin();
  const tabs = TABS.filter((tab) => !tab.adminOnly || isAdmin);
  let active = tabs.find((tab) => tab.id === params.tab)?.id ?? "profile";
  let section = params.section;
  let cleanup: (() => void) | void;
  let renderToken = 0;

  ctx.root.classList.add("app-controlpanel");
  ctx.setTitle("Control Panel");

  const nav = h("nav", { class: "cp-nav", role: "tablist", ariaLabel: "Control Panel sections" });
  const navList = h("div", { class: "cp-nav-list" });
  nav.appendChild(navList);
  if (!isAdmin) {
    nav.appendChild(
      h(
        "div",
        { class: "cp-nav-note small faint" },
        "System settings and updates require an administrator.",
      ),
    );
  }

  const headerTitle = h("h2", { class: "cp-header-title" });
  const headerDetail = h("div", { class: "cp-header-detail small muted" });
  const headerActions = h("div", { class: "cp-header-actions" });
  const content = h("div", { class: "cp-content", role: "tabpanel" });
  const header = h("header", { class: "cp-header" }, h("div", { class: "cp-header-text" }, headerTitle, headerDetail), headerActions);
  const main = h("div", { class: "cp-main" }, header, content);
  ctx.root.append(nav, main);

  const renderNav = (): void => {
    navList.replaceChildren();
    for (const [index, tab] of tabs.entries()) {
      const activeTab = tab.id === active;
      const label = !isAdmin && tab.userLabel ? tab.userLabel : tab.label;
      const button = h(
        "button",
        {
          class: `cp-nav-item${activeTab ? " is-active" : ""}`,
          type: "button",
          // Tooltip for the narrow-window icon rail (the label stays the accessible name).
          title: label,
          role: "tab",
          ariaSelected: activeTab,
          tabIndex: activeTab ? 0 : -1,
          onClick: () => selectTab(tab.id),
          onKeyDown: (event) => {
            if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
            event.preventDefault();
            const next = tabs[(index + (event.key === "ArrowDown" ? 1 : -1) + tabs.length) % tabs.length];
            if (!next) return;
            selectTab(next.id);
            window.setTimeout(() => {
              navList.children[tabs.indexOf(next)]?.querySelector<HTMLElement>(".cp-nav-item")?.focus();
            }, 0);
          },
        },
        h("span", { class: "cp-nav-icon" }, iconSvg(tab.icon, 17)),
        h("span", { class: "cp-nav-label" }, label),
      );
      navList.appendChild(button);
    }
  };

  const setHeader = (title: string, detail: string): void => {
    headerTitle.textContent = title;
    headerDetail.textContent = detail;
    ctx.setTitle(`Control Panel — ${title}`);
  };

  async function selectTab(tabId: string, nextSection?: string): Promise<void> {
    const tab = tabs.find((candidate) => candidate.id === tabId);
    if (!tab) return;
    const label = !isAdmin && tab.userLabel ? tab.userLabel : tab.label;
    active = tab.id;
    section = nextSection;
    ctx.saveState(nextSection ? { tab: tab.id, section: nextSection } : { tab: tab.id });
    renderNav();
    setHeader(label, tabDescription(tab.id, isAdmin));
    headerActions.replaceChildren();
    content.replaceChildren();
    cleanup?.();
    cleanup = undefined;
    const token = ++renderToken;
    const loading = h("div", { class: "cp-loading", role: "status" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading…"));
    content.appendChild(loading);
    try {
      const result = await tab.render({
        ctx,
        host: content,
        actions: headerActions,
        section,
        open: (next, nextSection) => void selectTab(next, nextSection),
      });
      if (token !== renderToken) {
        // A newer tab render superseded this one; discard its cleanup.
        if (typeof result === "function") result();
        return;
      }
      cleanup = result;
    } catch (error) {
      if (token !== renderToken) return;
      content.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, `Could not load ${tab.label}`),
          h("div", { class: "error-detail" }, errorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void selectTab(tab.id) }, "Retry"),
        ),
      );
    }
  }

  renderNav();
  // The same window on another page (tab, device) switched tabs, or a
  // notification opened the Control Panel at a page.
  const goTo = (next: unknown): void => {
    const place = placeOf(next);
    if (place.tab && (place.tab !== active || (place.section && place.section !== section))) {
      void selectTab(place.tab, place.section);
    }
  };
  ctx.onPlace(goTo);
  ctx.onReopen(goTo);
  await selectTab(active, section);

  ctx.onDispose(() => {
    cleanup?.();
    cleanup = undefined;
  });
}

/** `{tab, section}` from launch parameters; older names lead to their new place. */
function placeOf(raw: unknown): { tab?: string; section?: string } {
  const value = (raw ?? {}) as { tab?: unknown; section?: unknown };
  let tab = typeof value.tab === "string" ? value.tab : undefined;
  let section = typeof value.section === "string" ? value.section : undefined;
  if (tab === "certificates") {
    tab = "security";
    section = "certificate";
  }
  return { tab, section };
}

function tabDescription(tabId: string, isAdmin: boolean): string {
  switch (tabId) {
    case "profile":
      return "Your account, password, appearance and active sessions";
    case "appearance":
      return "Theme, wallpaper, desktop layout and pinned apps";
    case "users":
      return isAdmin
        ? "Accounts, groups, quotas, sign-in activity and access rules"
        : "Your group memberships and effective application access (read-only)";
    case "shares":
      return isAdmin
        ? "Shared folders and access permissions"
        : "Shared folders available to your account (read-only)";
    case "storage":
      return isAdmin
        ? "Storage locations, capacity and per-user usage"
        : "Your storage quota and space usage (read-only)";
    case "mail":
      return isAdmin
        ? "Mail domain, receiving, sending, DNS and addresses"
        : "Your email addresses and mail service status (read-only)";
    case "components":
      return isAdmin
        ? "System health, host resources and database"
        : "System status and basic server information (read-only)";
    case "network":
      return "Server name, gateway, DNS, network interfaces and routes";
    case "security":
      return "Sign-in protection, firewall, auto block and SSL certificates";
    case "update":
      return "RAST version and updates";
    case "settings":
      return "Server-wide preferences and read-only configuration";
    default:
      return "";
  }
}
