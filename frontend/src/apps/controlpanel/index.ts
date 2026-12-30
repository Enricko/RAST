// Control Panel: profile, appearance, users, shared folders, share links,
// storage, mail, hardware, components, network, security (with its
// Certificate tab), alerts, overload protection, update, settings.
// Laid out like a NAS or desktop settings app: the sidebar has a search box
// (it finds pages and the tabs inside them: "iptables", "2fa", "dns"), your
// account card (Profile), All settings, and the pages under quiet group
// labels, each with a coloured icon tile. The window opens on All settings:
// what needs attention, then every page as a tile by group. Every value comes from the live API and
// every page updates by itself.

import type { AppContext } from "../../core/app";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { errorMessage } from "../../core/ui";
import { renderAlertsTab } from "./alerts";
import type { TabRenderer } from "./common";
import { renderAppearanceTab } from "./appearance";
import { renderComponentsTab } from "./components";
import { renderHardwareTab } from "./hardware";
import { renderLinksTab } from "./links";
import { renderMailTab } from "./mail";
import { pageTile, renderOverview } from "./overview";
import { renderProfileTab } from "./profile";
import { renderNetworkTab } from "./network";
import { renderOverloadTab } from "./overload";
import { findRow, showRow, TAB_CHANGED } from "./panel";
import { guardBar } from "./guard";
import { renderSecurityTab } from "./security";
import { renderSettingsTab } from "./settings";
import { renderSharesTab } from "./shares";
import { renderStorageTab } from "./storage";
import { renderUpdateTab } from "./update";
import { renderUsersTab } from "./users";
import { findPages, groupsFor, OVERVIEW, pageDescription, pageLabel, PAGES, type PageInfo } from "./pages";

interface TabDefinition extends PageInfo {
  render: TabRenderer;
}

const RENDERERS: Record<string, TabRenderer> = {
  profile: renderProfileTab,
  appearance: renderAppearanceTab,
  users: renderUsersTab,
  shares: renderSharesTab,
  links: renderLinksTab,
  storage: renderStorageTab,
  mail: renderMailTab,
  components: renderComponentsTab,
  hardware: renderHardwareTab,
  network: renderNetworkTab,
  security: renderSecurityTab,
  alerts: renderAlertsTab,
  overload: renderOverloadTab,
  update: renderUpdateTab,
  settings: renderSettingsTab,
};

const TABS: TabDefinition[] = PAGES.flatMap((page) => {
  const render = RENDERERS[page.id];
  return render ? [{ ...page, render }] : [];
});

export async function mountControlPanel(ctx: AppContext): Promise<void> {
  const params = placeOf(ctx.params);
  const isAdmin = ctx.store.isAdmin();
  const groups = groupsFor(isAdmin);
  const overview: TabDefinition = {
    id: OVERVIEW,
    label: "All settings",
    icon: "grid",
    tint: "blue",
    adminOnly: false,
    render: (tab) => renderOverview(tab, groups, isAdmin),
  };
  const tabs = [overview, ...TABS.filter((tab) => !tab.adminOnly || isAdmin)];
  let active = tabs.find((tab) => tab.id === params.tab)?.id ?? OVERVIEW;
  let section = params.section;
  let cleanup: (() => void) | void;
  let renderToken = 0;

  ctx.root.classList.add("app-controlpanel");
  ctx.setTitle("Control Panel");

  const nav = h("nav", { class: "cp-nav", ariaLabel: "Control Panel sections" });
  const navList = h("div", { class: "cp-nav-list" });
  const search = h("input", {
    class: "input cp-nav-search-input",
    type: "search",
    placeholder: "Search",
    ariaLabel: "Search the Control Panel",
    autocomplete: "off",
    spellcheck: false,
  }) as HTMLInputElement;
  nav.append(h("label", { class: "cp-nav-search" }, iconSvg("search", 14), search), navList);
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
  let headerActions = h("div", { class: "cp-header-actions" });
  const content = h("div", { class: "cp-content", role: "region", ariaLabel: "Control Panel page" });
  // On a phone "All settings" is the way to every page, and the way back.
  const back = h("button", { class: "cp-back", type: "button", title: "All settings", ariaLabel: "Back to all settings", onClick: () => go(OVERVIEW) }, iconSvg("chevron-left", 18));
  const header = h(
    "header",
    { class: "cp-header" },
    back,
    h("div", { class: "cp-header-text" }, headerTitle, headerDetail),
    headerActions,
  );
  // A firewall change waits for an answer on every page.
  const guard = isAdmin ? guardBar(ctx) : null;
  const main = h("div", { class: "cp-main" }, header, guard?.el ?? null, content);
  ctx.root.append(nav, main);

  const labelOf = (tab: TabDefinition): string => pageLabel(tab, isAdmin);
  const tabOf = (id: string): TabDefinition | undefined => tabs.find((tab) => tab.id === id);

  /** The sidebar's buttons in order, for the arrow keys. */
  const navButtons = (): HTMLButtonElement[] => [...navList.querySelectorAll<HTMLButtonElement>(".cp-nav-item")];
  const moveFocus = (event: KeyboardEvent): void => {
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
    const buttons = navButtons();
    const at = buttons.indexOf(event.currentTarget as HTMLButtonElement);
    if (at < 0) return;
    event.preventDefault();
    buttons[(at + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length]?.focus();
  };

  const go = (tabId: string, nextSection?: string, row?: string): void => {
    if (search.value) search.value = "";
    void selectTab(tabId, nextSection).then(() => {
      if (row && active === tabId) revealRow(row);
    });
  };

  /** A setting's row, once the page has drawn it (some draw a moment later). */
  const revealRow = (name: string, tries = 20): void => {
    const row = findRow(content, name);
    if (row) showRow(row);
    else if (tries > 0) window.setTimeout(() => revealRow(name, tries - 1), 100);
  };

  const navButton = (tab: TabDefinition, options: { section?: string; sub?: string; row?: string } = {}): HTMLElement => {
    const current = !options.row && tab.id === active && (!options.section || options.section === section);
    const label = labelOf(tab);
    const button = h(
      "button",
      {
        class: `cp-nav-item${current ? " is-active" : ""}`,
        type: "button",
        // Tooltip for the narrow-window icon rail (the label stays the accessible name).
        title: options.sub ? `${label} › ${options.sub}` : label,
        onClick: () => go(tab.id, options.section, options.row),
        onKeyDown: moveFocus,
      },
      pageTile(tab.icon, tab.tint),
      options.row
        ? h("span", { class: "cp-nav-label cp-nav-setting" }, h("span", { class: "cp-nav-row" }, options.row), h("span", { class: "cp-nav-sub" }, options.sub ? `${label} › ${options.sub}` : label))
        : h("span", { class: "cp-nav-label" }, label, options.sub ? h("span", { class: "cp-nav-sub" }, ` › ${options.sub}`) : null),
    );
    if (current) button.setAttribute("aria-current", "page");
    return button;
  };

  /** Your account at the top of the sidebar: it opens Profile. */
  const accountCard = (tab: TabDefinition): HTMLElement => {
    const user = ctx.store.get().user;
    const name = user?.displayName || user?.username || "Your account";
    const current = tab.id === active;
    const button = h(
      "button",
      {
        class: `cp-nav-item cp-nav-account${current ? " is-active" : ""}`,
        type: "button",
        title: `${name}: ${labelOf(tab)}`,
        onClick: () => go(tab.id),
        onKeyDown: moveFocus,
      },
      h("span", { class: "avatar cp-nav-avatar", ariaHidden: true }, name.slice(0, 1).toUpperCase()),
      h(
        "span",
        { class: "cp-nav-label cp-nav-account-text" },
        h("span", { class: "cp-nav-account-name" }, name),
        h("span", { class: "cp-nav-account-detail" }, "Profile, password & sign-in"),
      ),
    );
    if (current) button.setAttribute("aria-current", "page");
    return button;
  };

  const renderNav = (): void => {
    const query = search.value.trim().toLowerCase();
    if (query) {
      const found = findPages(query, isAdmin).flatMap((hit) => {
        const tab = tabOf(hit.tab);
        return tab ? [navButton(tab, { section: hit.section, sub: hit.sub, row: hit.row })] : [];
      });
      navList.replaceChildren(
        found.length
          ? h("div", { class: "cp-nav-results", role: "group", ariaLabel: "Search results" }, ...found)
          : h("p", { class: "cp-nav-empty small muted" }, `Nothing named “${search.value.trim()}”.`),
      );
      return;
    }
    const profile = tabOf("profile");
    const sections = groups.map((group, index) => {
      const items = group.pages
        .filter((page) => page.id !== "profile")
        .flatMap((page) => {
          const tab = tabOf(page.id);
          return tab ? [navButton(tab)] : [];
        });
      // The first group (Personal) sits under the account card with no label.
      const first = index === 0;
      return h(
        "div",
        { class: `cp-nav-section${first ? " is-first" : ""}`, role: "group", ariaLabel: group.label },
        first ? null : h("div", { class: "cp-nav-group", ariaHidden: true }, group.label),
        ...(first ? [navButton(overview)] : []),
        ...items,
      );
    });
    navList.replaceChildren(...(profile ? [accountCard(profile)] : []), ...sections);
  };

  search.addEventListener("input", () => renderNav());
  search.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      navButtons()[0]?.click();
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      navButtons()[0]?.focus();
    } else if (event.key === "Escape" && search.value) {
      event.preventDefault();
      event.stopPropagation();
      search.value = "";
      renderNav();
    }
  });

  /**
   * "Security › Sign-in & Blocking › Auto Block": the page and the tabs that
   * are open on it, as the tabs themselves say. The page's name leads back to
   * its first tab.
   */
  const showPath = (title: string): void => {
    const strips = content.querySelectorAll<HTMLElement>(".syn-page > .syn-tabs, .syn-page > .sec-second > .syn-tabs");
    const parts: string[] = [];
    for (const strip of strips) {
      const open = strip.querySelector<HTMLElement>(".syn-tab.is-active");
      const name = open?.firstChild?.textContent?.trim() ?? "";
      // The first tab of a page is the page.
      if (name && (strip.querySelector(".syn-tab") !== open || parts.length)) parts.push(name);
    }
    const crumb = (name: string, onClick?: () => void): HTMLElement =>
      onClick ? h("button", { class: "cp-crumb", type: "button", onClick }, name) : h("span", { class: "cp-crumb is-here" }, name);
    headerTitle.replaceChildren(
      ...[title, ...parts].flatMap((name, index, all) => [
        ...(index ? [h("span", { class: "cp-crumb-sep", ariaHidden: true }, "›")] : []),
        crumb(name, index === 0 && all.length > 1 ? () => go(active) : undefined),
      ]),
    );
  };
  // What scrolled away ends at a line, not in the middle of a sentence.
  const lineWhenScrolled = (scroller: HTMLElement, above: HTMLElement): void =>
    scroller.addEventListener("scroll", () => above.classList.toggle("is-over", scroller.scrollTop > 2), { passive: true });
  lineWhenScrolled(content, header);
  lineWhenScrolled(navList, nav);
  content.addEventListener(TAB_CHANGED, () => {
    const tab = tabOf(active);
    if (tab) showPath(labelOf(tab));
  });

  const setHeader = (tab: TabDefinition): void => {
    const title = labelOf(tab);
    showPath(title);
    headerDetail.textContent = pageDescription(tab.id, isAdmin);
    back.hidden = tab.id === OVERVIEW;
    ctx.setTitle(tab.id === OVERVIEW ? "Control Panel" : `Control Panel — ${title}`);
  };

  /** What a page gets: its dialogs open again only while it is open, and the part of it that shows is known here. */
  let stops: Array<() => void> = [];
  const pageContext = (): AppContext => ({
    ...ctx,
    onDialog: (name, reopen) => {
      const stop = ctx.onDialog(name, reopen);
      stops.push(stop);
      return stop;
    },
    saveState: (next) => {
      const place = placeOf(next);
      if (place.tab === active) section = place.section;
      ctx.saveState(next);
    },
  });
  const leave = (): void => {
    for (const stop of stops) stop();
    stops = [];
    cleanup?.();
    cleanup = undefined;
  };

  async function selectTab(tabId: string, nextSection?: string): Promise<void> {
    const tab = tabOf(tabId);
    if (!tab) return;
    const label = labelOf(tab);
    active = tab.id;
    section = nextSection;
    ctx.saveState(nextSection ? { tab: tab.id, section: nextSection } : { tab: tab.id });
    renderNav();
    setHeader(tab);
    leave();
    const token = ++renderToken;
    const loading = h("div", { class: "cp-loading", role: "status" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading…"));
    // Every page gets its own place to draw in: one left before it finished
    // loading finishes out of sight, not over the page that is open by then.
    const host = h("div", { class: "cp-page" }, loading);
    const actions = h("div", { class: "cp-header-actions" });
    content.replaceChildren(host);
    headerActions.replaceWith(actions);
    headerActions = actions;
    try {
      const result = await tab.render({
        ctx: pageContext(),
        host,
        actions,
        section,
        open: (next, nextSection) => go(next, nextSection),
      });
      if (token !== renderToken) {
        // A newer tab render superseded this one; discard its cleanup.
        if (typeof result === "function") result();
        return;
      }
      // A page that added its content beside the placeholder instead of
      // replacing it would otherwise keep "Loading…" on top forever.
      loading.remove();
      cleanup = result;
      showPath(label);
    } catch (error) {
      if (token !== renderToken) return;
      host.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, `Could not load ${label}`),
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
    if (place.tab && (place.row || place.tab !== active || (place.section && place.section !== section))) {
      go(place.tab, place.section, place.row);
    }
  };
  ctx.onPlace((next) => {
    const place = placeOf(next);
    // Back at the start of the page there.
    if (place.tab === active && !place.section && section) go(active);
    else goTo(next);
  });
  ctx.onReopen(goTo);
  ctx.onDispose(() => {
    // A page still loading cleans up as soon as it is done.
    renderToken += 1;
    guard?.stop();
    leave();
  });
  await selectTab(active, section);
  if (params.row) revealRow(params.row);
}

/** `{tab, section, row}` from launch parameters; older names lead to their new place. */
function placeOf(raw: unknown): { tab?: string; section?: string; row?: string } {
  const value = (raw ?? {}) as { tab?: unknown; section?: unknown; row?: unknown };
  const row = typeof value.row === "string" ? value.row : undefined;
  let tab = typeof value.tab === "string" ? value.tab : undefined;
  let section = typeof value.section === "string" ? value.section : undefined;
  if (tab === "certificates") {
    tab = "security";
    section = "certificate";
  }
  return { tab, section, row };
}
