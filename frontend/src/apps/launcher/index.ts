// Applications: every app this account may open, laid out like App Center.
// A wide search on top, a sidebar with All apps, the taskbar's and the
// desktop's apps and the groups (Everyday, Developer tools, System, More
// apps), and the apps as cards or as large icons. Click an app to open it;
// drag it to the desktop or the taskbar, or use its menu (right-click or
// the … button) to add or remove the desktop shortcut and the taskbar pin.
// Apps that are not installed live in App Center ("Get more apps").

import { APP_DRAG_TYPE, type AppContext, type AppDefinition } from "../../core/app";
import { h } from "../../core/dom";
import { appIconSvg, iconSvg } from "../../core/icons";
import { contextMenu, type ContextMenuEntry } from "../../core/ui";
import {
  LAUNCHER_GROUPS,
  appCount,
  appsInView,
  gridMove,
  groupOf,
  groupedApps,
  isLauncherView,
  searchApps,
  type LauncherViewId,
} from "./model";

export const LAUNCHER_ID = "launcher";

const LAYOUT_KEY = "rast.launcher.layout";
type Layout = "cards" | "icons";

export const launcherApp: AppDefinition = {
  id: LAUNCHER_ID,
  name: "Applications",
  icon: "apps",
  description: "Every app you can open",
  singleton: true,
  defaultSize: { w: 900, h: 600 },
  minSize: { w: 360, h: 320 },
  mount(ctx) {
    mountLauncher(ctx);
  },
};

interface ViewInfo {
  title: string;
  icon: string;
  sub: string;
  empty: string;
}

const FIXED_VIEWS: Record<"all" | "pinned" | "desktop", ViewInfo> = {
  all: { title: "All apps", icon: "apps", sub: "", empty: "No apps are available for your account." },
  pinned: {
    title: "On the taskbar",
    icon: "pin",
    sub: "Apps pinned to the taskbar.",
    empty: "No apps are pinned to the taskbar. Right-click an app and choose Pin to taskbar, or drag it there.",
  },
  desktop: {
    title: "On the desktop",
    icon: "monitor",
    sub: "Apps with a shortcut on the desktop.",
    empty: "No apps have a shortcut on the desktop. Right-click an app and choose Add to desktop, or drag it there.",
  },
};

const GROUP_SUBS: Record<string, string> = {
  everyday: "Files, mail, documents and the assistant.",
  developer: "Shells, editors and tools for building apps.",
  system: "Settings, monitoring, logs, backups and the server's apps.",
  more: "Other apps installed from App Center.",
};

function viewInfo(view: LauncherViewId): ViewInfo {
  if (view === "all" || view === "pinned" || view === "desktop") return FIXED_VIEWS[view];
  const group = LAUNCHER_GROUPS.find((entry) => entry.id === view) ?? LAUNCHER_GROUPS[LAUNCHER_GROUPS.length - 1]!;
  return { title: group.label, icon: group.icon, sub: GROUP_SUBS[group.id] ?? "", empty: "No apps here." };
}

function readLayout(): Layout {
  try {
    return localStorage.getItem(LAYOUT_KEY) === "icons" ? "icons" : "cards";
  } catch {
    return "cards";
  }
}

function writeLayout(layout: Layout): void {
  try {
    localStorage.setItem(LAYOUT_KEY, layout);
  } catch {
    /* storage turned off: the choice lasts until the window closes */
  }
}

function mountLauncher(ctx: AppContext): void {
  ctx.setTitle("Applications");
  let query = "";
  let signature = "";
  let layout: Layout = readLayout();
  const saved = (ctx.params ?? {}) as { view?: unknown };
  let view: LauncherViewId = isLauncherView(saved.view) ? saved.view : "all";

  // ------------------------------------------------------------- toolbar
  const search = h("input", {
    class: "ac-search-input",
    type: "search",
    placeholder: "Search apps",
    ariaLabel: "Search apps",
    autocomplete: "off",
    spellcheck: false,
  });
  const searchBox = h("label", { class: "ac-search la-search" }, iconSvg("search", 16), search);

  const layoutButtons: Record<Layout, HTMLButtonElement> = {
    cards: h("button", { class: "la-seg-btn", type: "button", title: "Cards with descriptions", ariaLabel: "Cards" }, iconSvg("list", 16)),
    icons: h("button", { class: "la-seg-btn", type: "button", title: "Large icons", ariaLabel: "Large icons" }, iconSvg("grid", 16)),
  };
  const layoutToggle = h("div", { class: "la-seg", role: "group", ariaLabel: "Layout" }, layoutButtons.cards, layoutButtons.icons);
  for (const id of ["cards", "icons"] as const) {
    layoutButtons[id].addEventListener("click", () => {
      if (layout === id) return;
      layout = id;
      writeLayout(id);
      render(true);
    });
  }

  const moreButton = h(
    "button",
    { class: "ac-toolbtn la-get-more", type: "button", title: "Install more apps in App Center" },
    iconSvg("package", 16),
    h("span", { class: "ac-toolbtn-label" }, "Get more apps"),
  );
  moreButton.addEventListener("click", () => ctx.openApp("packages", { view: "all" }));

  const toolbar = h(
    "div",
    { class: "ac-toolbar la-toolbar", role: "toolbar", ariaLabel: "Applications" },
    searchBox,
    h("div", { class: "ac-toolbar-actions" }, layoutToggle, moreButton),
  );

  // ------------------------------------------------------------- layout
  const nav = h("nav", { class: "ac-sidebar la-sidebar", ariaLabel: "App groups" });
  const content = h("div", { class: "ac-content la-content" });
  const main = h("div", { class: "ac-main la-main" }, content);

  ctx.root.classList.add("launcher-app", "ac-app");
  ctx.root.append(toolbar, h("div", { class: "ac-split la-split" }, nav, main));

  const apps = (): AppDefinition[] => ctx.desktop.apps().filter((app) => app.id !== LAUNCHER_ID);
  const canOpenPackageCenter = (): boolean => ctx.desktop.apps().some((app) => app.id === "packages");
  const desktopState = {
    isPinned: (id: string) => ctx.desktop.isPinned(id),
    isOnDesktop: (id: string) => ctx.desktop.isOnDesktop(id),
  };

  function setView(next: LauncherViewId): void {
    view = next;
    query = "";
    search.value = "";
    ctx.saveState({ view });
    render(true);
    main.scrollTop = 0;
  }

  // ------------------------------------------------------------- menu
  function menuItems(app: AppDefinition): ContextMenuEntry[] {
    const desktop = ctx.desktop;
    // Pins and shortcuts are not in the store: show the change at once.
    const then = (action: () => void) => () => {
      action();
      render(true);
    };
    const items: ContextMenuEntry[] = [
      { label: "Open", icon: "arrowRight", onClick: () => ctx.openApp(app.id) },
      "separator",
      desktop.isOnDesktop(app.id)
        ? { label: "Remove from desktop", icon: "close", onClick: then(() => desktop.removeFromDesktop(app.id)) }
        : { label: "Add to desktop", icon: "plus", onClick: then(() => desktop.addToDesktop(app.id)) },
      desktop.isPinned(app.id)
        ? { label: "Unpin from taskbar", icon: "unpin", onClick: then(() => desktop.unpin(app.id)) }
        : { label: "Pin to taskbar", icon: "pin", onClick: then(() => desktop.pin(app.id)) },
    ];
    if (app.id !== "packages" && canOpenPackageCenter()) {
      items.push("separator", {
        label: "Show in App Center",
        icon: "package",
        onClick: () => ctx.openApp("packages", { app: app.id }),
      });
    }
    return items;
  }

  // ------------------------------------------------------------- items
  function item(app: AppDefinition): HTMLElement {
    const flags = h(
      "span",
      { class: "la-flags" },
      desktopState.isPinned(app.id) ? h("span", { class: "la-flag", title: "Pinned to the taskbar" }, iconSvg("pin", 12)) : null,
      desktopState.isOnDesktop(app.id) ? h("span", { class: "la-flag", title: "On the desktop" }, iconSvg("monitor", 12)) : null,
    );
    const open = h(
      "button",
      {
        class: "la-open",
        type: "button",
        title: app.description ? `${app.name}\n${app.description}` : app.name,
        ariaLabel: app.description ? `${app.name}: ${app.description}` : app.name,
        dataset: { app: app.id },
      },
      h("span", { class: "la-glyph" }, appIconSvg(app.id, app.icon, layout === "icons" ? 34 : 28)),
      h(
        "span",
        { class: "la-text" },
        h("span", { class: "la-name" }, app.name),
        layout === "cards" ? h("span", { class: "la-desc" }, app.description || " ") : null,
      ),
    );
    const more = h("button", { class: "la-menu", type: "button", title: "More", ariaLabel: `More for ${app.name}`, tabIndex: -1 }, iconSvg("more", 16));
    more.setAttribute("aria-haspopup", "menu");
    const cell = h("div", { class: "la-item", role: "listitem" }, open, flags, more);

    open.draggable = true;
    open.addEventListener("click", () => ctx.openApp(app.id));
    open.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      contextMenu(event.clientX, event.clientY, menuItems(app), { ariaLabel: app.name });
    });
    open.addEventListener("keydown", (event) => onItemKey(event, open, app));
    open.addEventListener("dragstart", (event) => {
      if (!event.dataTransfer) return;
      event.dataTransfer.setData(APP_DRAG_TYPE, app.id);
      event.dataTransfer.setData("text/plain", app.name);
      event.dataTransfer.effectAllowed = "copy";
      const glyph = open.querySelector<HTMLElement>(".la-glyph");
      if (glyph) event.dataTransfer.setDragImage(glyph, glyph.offsetWidth / 2, glyph.offsetHeight / 2);
      cell.classList.add("is-dragging");
    });
    open.addEventListener("dragend", () => cell.classList.remove("is-dragging"));
    more.addEventListener("click", (event) => {
      event.stopPropagation();
      const rect = more.getBoundingClientRect();
      contextMenu(rect.left, rect.bottom + 2, menuItems(app), { ariaLabel: app.name });
    });
    return cell;
  }

  function onItemKey(event: KeyboardEvent, button: HTMLButtonElement, app: AppDefinition): void {
    if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
      event.preventDefault();
      const rect = button.getBoundingClientRect();
      contextMenu(rect.left, rect.bottom, menuItems(app), { ariaLabel: app.name });
      return;
    }
    // Typing on an app goes to the search box, as in a store or a start menu.
    if (event.key.length === 1 && event.key !== " " && !event.ctrlKey && !event.metaKey && !event.altKey) {
      search.focus();
      return;
    }
    const buttons = [...content.querySelectorAll<HTMLButtonElement>(".la-open")];
    const grid = button.closest<HTMLElement>(".la-grid");
    const columns = grid ? getComputedStyle(grid).gridTemplateColumns.split(" ").filter(Boolean).length : 1;
    const next = gridMove(event.key, buttons.indexOf(button), buttons.length, columns);
    if (next === null) return;
    event.preventDefault();
    buttons[next]?.focus();
    buttons[next]?.scrollIntoView({ block: "nearest" });
  }

  function grid(list: AppDefinition[], label: string): HTMLElement {
    return h("div", { class: `la-grid is-${layout}`, role: "list", ariaLabel: label }, ...list.map(item));
  }

  // ------------------------------------------------------------- sidebar
  function navItem(id: LauncherViewId, label: string, icon: string, count: number): HTMLElement {
    const active = !query.trim() && view === id;
    const button = h(
      "button",
      { class: `ac-nav-item la-nav-item${active ? " is-active" : ""}`, type: "button" },
      iconSvg(icon, 18),
      h("span", { class: "ac-nav-label" }, label),
      h("span", { class: "la-nav-count" }, String(count)),
    );
    if (active) button.setAttribute("aria-current", "page");
    button.addEventListener("click", () => setView(id));
    return button;
  }

  function renderNav(all: AppDefinition[]): void {
    const counts = new Map<string, number>();
    for (const app of all) counts.set(groupOf(app), (counts.get(groupOf(app)) ?? 0) + 1);
    const pinned = all.filter((app) => desktopState.isPinned(app.id)).length;
    const onDesktop = all.filter((app) => desktopState.isOnDesktop(app.id)).length;
    nav.replaceChildren(
      h(
        "div",
        { class: "ac-nav" },
        navItem("all", "All apps", "apps", all.length),
        navItem("pinned", "On the taskbar", "pin", pinned),
        navItem("desktop", "On the desktop", "monitor", onDesktop),
      ),
      h("div", { class: "ac-nav-title" }, "Groups"),
      h(
        "div",
        { class: "ac-nav" },
        ...LAUNCHER_GROUPS.filter((group) => (counts.get(group.id) ?? 0) > 0 || view === group.id).map((group) =>
          navItem(group.id, group.label, group.icon, counts.get(group.id) ?? 0),
        ),
      ),
      h("p", { class: "la-hint" }, "Drag an app to the desktop or the taskbar."),
    );
  }

  // ------------------------------------------------------------- content
  function head(title: string, sub: string): HTMLElement {
    return h(
      "div",
      { class: "ac-page-head" },
      h("div", { class: "ac-page-titles" }, h("h2", { class: "ac-page-title" }, title), sub ? h("p", { class: "ac-page-sub" }, sub) : null),
    );
  }

  function emptyState(icon: string, text: string, action?: HTMLElement | null): HTMLElement {
    return h("div", { class: "la-empty" }, h("span", { class: "la-empty-icon" }, iconSvg(icon, 26)), h("p", {}, text), action ?? null);
  }

  function showOnly(id: LauncherViewId): HTMLElement {
    const link = h("button", { class: "ac-link", type: "button" }, "Show only these");
    link.addEventListener("click", () => setView(id));
    return link;
  }

  function renderContent(all: AppDefinition[]): void {
    const needle = query.trim();
    if (needle) {
      const found = searchApps(all, needle);
      let store: HTMLElement | null = null;
      if (canOpenPackageCenter()) {
        store = h("button", { class: "btn btn-sm", type: "button" }, iconSvg("package", 14), h("span", {}, "Search App Center"));
        store.addEventListener("click", () => ctx.openApp("packages", { view: "all", query: needle }));
      }
      content.replaceChildren(
        head(`Results for “${needle}”`, found.length ? appCount(found.length) : ""),
        found.length ? grid(found, "Search results") : emptyState("search", `None of your apps match “${needle}”.`, store),
      );
      return;
    }
    const info = viewInfo(view);
    if (view === "all") {
      const groups = groupedApps(all);
      content.replaceChildren(
        head(info.title, appCount(all.length)),
        ...(groups.length === 0
          ? [emptyState(info.icon, info.empty)]
          : groups.map(({ group, apps: list }) =>
              h(
                "section",
                { class: "ac-shelf la-shelf" },
                h(
                  "div",
                  { class: "ac-shelf-head" },
                  h("h3", { class: "ac-shelf-title" }, group.label),
                  h("span", { class: "ac-shelf-note" }, appCount(list.length)),
                  groups.length > 1 ? showOnly(group.id) : null,
                ),
                grid(list, group.label),
              ),
            )),
      );
      return;
    }
    const list = appsInView(all, view, desktopState);
    content.replaceChildren(
      head(info.title, [info.sub, list.length ? appCount(list.length) : ""].filter(Boolean).join(" ")),
      list.length ? grid(list, info.title) : emptyState(info.icon, info.empty),
    );
  }

  // ------------------------------------------------------------- render
  function render(force = false): void {
    const all = apps();
    const nextSignature = [
      query,
      view,
      layout,
      canOpenPackageCenter(),
      ...all.map((app) => `${app.id}:${app.name}:${desktopState.isPinned(app.id) ? 1 : 0}${desktopState.isOnDesktop(app.id) ? 1 : 0}`),
    ].join("|");
    if (!force && nextSignature === signature) return;
    signature = nextSignature;
    const focused = (document.activeElement as HTMLElement | null)?.dataset?.app;
    renderNav(all);
    renderContent(all);
    moreButton.hidden = !canOpenPackageCenter();
    for (const id of ["cards", "icons"] as const) {
      layoutButtons[id].classList.toggle("is-active", layout === id);
      layoutButtons[id].setAttribute("aria-pressed", String(layout === id));
    }
    ctx.root.dataset.layout = layout;
    if (focused) {
      for (const button of content.querySelectorAll<HTMLElement>(".la-open")) {
        if (button.dataset.app === focused) {
          button.focus();
          break;
        }
      }
    }
  }

  search.addEventListener("input", () => {
    query = search.value;
    render();
  });
  search.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      const first = query.trim() ? searchApps(apps(), query)[0] : undefined;
      if (first) ctx.openApp(first.id);
    } else if (event.key === "Escape" && search.value) {
      event.preventDefault();
      event.stopPropagation();
      search.value = "";
      query = "";
      render();
    } else if (event.key === "ArrowDown") {
      event.preventDefault();
      content.querySelector<HTMLElement>(".la-open")?.focus();
    }
  });

  // The same window on another page (a tab, another device) moved elsewhere.
  ctx.onPlace((params) => {
    const next = ((params ?? {}) as { view?: unknown }).view;
    if (isLauncherView(next) && next !== view) setView(next);
  });

  // Installs, uninstalls and access changes show up right away; pins and
  // desktop shortcuts changed elsewhere show when the window is next used.
  ctx.onDispose(ctx.store.subscribe(() => render()));
  ctx.root.addEventListener("pointerenter", () => render());
  ctx.root.addEventListener("focusin", () => render());
  render(true);
  window.setTimeout(() => search.focus(), 0);
}
