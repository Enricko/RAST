import type { NotificationItem, NotificationService } from "../core/notifications";
// Start menu, user menu, connection-status panel and clock popover.

import { findPages } from "../apps/controlpanel/pages";
import { appsForPermissions, isAppAllowed } from "../apps/registry";
import { segmented } from "../core/components";
import { h } from "../core/dom";
import {
  formatClockSeconds,
  formatDateTime,
  formatWeekdayDate,
  relativeTime,
} from "../core/format";
import { appIconSvg, fileIcon, iconSvg } from "../core/icons";
import { startMenuHint } from "../core/os-key";
import type { ThemePreference } from "../core/store";
import { getRealtime } from "../core/realtime";
import { ApiError, apiErrorMessage } from "../core/api";
import type { FileEntry } from "../core/types";
import { openDisplaySettings } from "./display-settings";
import type { ShellDeps } from "./shared";
import {
  FILE_RESULTS,
  FILE_SEARCH_DELAY_MS,
  fileLocation,
  fileTarget,
  matchApps,
  nextResultIndex,
  wantsFileSearch,
} from "./start-search";
import { START_ACTIONS, startAccount, type StartActionId } from "./start-menu-model";

export interface PanelContext {
  deps: ShellDeps;
  desktop: HTMLElement;
  /** Milliseconds to add to Date.now() to get server time. */
  serverOffset: number;
  openApp(id: string, params?: unknown): void;
  openAccount(tab: string, section?: string): void;
  requestSignOut(): void;
  showShortcuts(): void;
  showAbout(): void;
  showPersonalize(): void;
  /** Change the theme from a shell control and save it to the account. */
  setTheme(preference: ThemePreference): void;
  /** Open the connection panel from the account menu. */
  showStatus(): void;
  /** Full screen as the account menu offers it; null where the browser has none. */
  fullscreen(): { label: string; icon: string; toggle(): void } | null;
  notify(message: string, kind: "info" | "success" | "warning" | "error"): void;
}

const RECENT_KEY = "rast.recentApps";
const MAX_RECENT = 5;

export function readRecentApps(): string[] {
  try {
    const raw = window.localStorage.getItem(RECENT_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((value): value is string => typeof value === "string").slice(0, MAX_RECENT);
  } catch {
    return [];
  }
}

export function pushRecentApp(appId: string): void {
  try {
    const recent = [appId, ...readRecentApps().filter((id) => id !== appId)].slice(0, MAX_RECENT);
    window.localStorage.setItem(RECENT_KEY, JSON.stringify(recent));
  } catch {
    /* ignore */
  }
}

export function menuItem(
  icon: string,
  label: string,
  onClick: () => void,
  options: { danger?: boolean; shortcut?: string; disabled?: boolean } = {},
): HTMLButtonElement {
  const btn = h(
    "button",
    {
      class: `menu-item${options.danger ? " menu-item-danger" : ""}`,
      type: "button",
      onClick,
    },
    iconSvg(icon, 16),
    h("span", { class: "menu-item-label" }, label),
    options.shortcut ? h("span", { class: "menu-item-shortcut" }, options.shortcut) : null,
  );
  if (options.disabled) btn.disabled = true;
  return btn;
}

export function panelHeader(title: string, detail?: string): HTMLElement {
  return h(
    "div",
    { class: "panel-header" },
    h("div", { class: "panel-header-title" }, title),
    detail ? h("div", { class: "panel-header-detail small muted" }, detail) : null,
  );
}

function appTile(
  app: { id: string; name: string; icon: string; description: string },
  open: () => void,
): HTMLButtonElement {
  const tile = h(
    "button",
    { class: "menu-app start-tile", type: "button", title: app.description, onClick: open },
    h("span", { class: "menu-app-glyph" }, appIconSvg(app.id, app.icon, 26)),
    h(
      "span",
      { class: "menu-app-text" },
      h("span", { class: "menu-app-name" }, app.name),
      h("span", { class: "menu-app-desc" }, app.description),
    ),
  );
  return tile;
}

/** Arrow keys move between the app tiles; one listener serves every render. */
function installGridKeys(container: HTMLElement): void {
  container.addEventListener("keydown", (event) => {
    const target = event.target as HTMLElement;
    if (!target.classList.contains("menu-app")) return;
    const tiles = Array.from(container.querySelectorAll<HTMLButtonElement>(".menu-app"));
    const index = tiles.indexOf(target as HTMLButtonElement);
    if (index < 0) return;
    if (!["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Home", "End"].includes(event.key)) return;
    event.preventDefault();
    const columns = Math.max(1, getComputedStyle(container).gridTemplateColumns.split(" ").length);
    let next: number;
    if (event.key === "ArrowRight") next = index + 1;
    else if (event.key === "ArrowLeft") next = index - 1;
    else if (event.key === "ArrowDown") next = index + columns;
    else if (event.key === "ArrowUp") next = index - columns;
    else if (event.key === "Home") next = 0;
    else next = tiles.length - 1;
    if (next < 0) next = 0;
    if (next >= tiles.length) next = tiles.length - 1;
    tiles[next]?.focus();
  });
}

/** One row of the search results: an app, a Control Panel page or a file. */
function resultRow(glyph: SVGSVGElement, name: string, detail: string, open: () => void): HTMLButtonElement {
  return h(
    "button",
    { class: "menu-app start-result", type: "button", role: "option", onClick: open },
    h("span", { class: "menu-app-glyph" }, glyph),
    h(
      "span",
      { class: "menu-app-text" },
      h("span", { class: "menu-app-name" }, name),
      h("span", { class: "menu-app-desc" }, detail),
    ),
  );
}

interface FileSearchResponse {
  items?: FileEntry[];
  total?: number;
  truncated?: boolean;
}

export function buildStartMenu(ctx: PanelContext, onClose: () => void): HTMLElement {
  const store = ctx.deps.store;
  const isAdmin = store.isAdmin();
  const permissions = store.get().permissions;
  const apps = appsForPermissions(permissions, isAdmin);
  const canOpenSettings = isAppAllowed("controlpanel", permissions, isAdmin);
  const canOpenFiles = isAppAllowed("files", permissions, isAdmin);
  const placeholder = canOpenFiles ? "Search apps, settings and files…" : "Search apps and settings…";
  const search = h("input", {
    class: "input menu-search",
    type: "search",
    placeholder,
    ariaLabel: placeholder.replace("…", ""),
    autocomplete: "off",
    spellcheck: false,
  }) as HTMLInputElement;
  const grid = h("div", { class: "start-grid", role: "listbox", ariaLabel: "Applications" });
  const appsTitle = h("div", { class: "menu-section-title" }, "All apps");
  const results = h("div", { class: "start-results", role: "listbox", ariaLabel: "Search results", hidden: true });
  const recentWrap = h("div", { class: "start-recent" });
  const hiddenLabel = h("div", { class: "menu-section-title", hidden: true }, "No matching applications");
  installGridKeys(grid);

  const launch = (appId: string, params?: unknown) => {
    cancelFiles();
    pushRecentApp(appId);
    ctx.openApp(appId, params);
    onClose();
  };

  const renderRecent = () => {
    recentWrap.replaceChildren();
    const recent = readRecentApps()
      .map((id) => apps.find((app) => app.id === id))
      .filter((app): app is NonNullable<ReturnType<typeof apps.find>> => Boolean(app));
    if (recent.length === 0) {
      recentWrap.hidden = true;
      return;
    }
    recentWrap.hidden = false;
    recentWrap.appendChild(h("div", { class: "menu-section-title" }, "Recent"));
    const chips = h("div", { class: "recent-chips" });
    for (const app of recent) {
      chips.appendChild(
        h(
          "button",
          { class: "recent-chip", type: "button", onClick: () => launch(app.id), title: app.description },
          appIconSvg(app.id, app.icon, 14),
          h("span", {}, app.name),
        ),
      );
    }
    recentWrap.appendChild(chips);
  };

  /** Every app, as tiles: the menu with nothing typed. */
  const renderApps = () => {
    grid.replaceChildren(...apps.map((app) => appTile(app, () => launch(app.id))));
    hiddenLabel.hidden = apps.length > 0;
    hiddenLabel.textContent = "No applications available for your account";
    renderRecent();
  };

  // Files come from the server a moment after typing stops; a newer query
  // cancels the older request. Each search walks the whole Home on the
  // server, so the same query (say, plus a space) is not sent again.
  let fileTimer = 0;
  let fileRequest: AbortController | null = null;
  let fileQuery: string | null = null;
  let filesPending = false;
  const filesGroup = h("div", { class: "start-result-group", role: "group", ariaLabel: "Files" });
  const cancelFiles = () => {
    window.clearTimeout(fileTimer);
    fileRequest?.abort();
    fileRequest = null;
    fileQuery = null;
    filesPending = false;
  };

  const groupOf = (title: string, rows: HTMLElement[]): HTMLElement =>
    h("div", { class: "start-result-group", role: "group", ariaLabel: title }, h("div", { class: "menu-section-title" }, title), ...rows);

  const updateEmpty = (query: string, filesPending: boolean) => {
    const found = results.querySelector(".start-result") !== null;
    hiddenLabel.hidden = found || filesPending;
    hiddenLabel.textContent = `Nothing matches “${query}”`;
  };

  const renderFiles = (query: string, entries: FileEntry[], total: number) => {
    if (!entries.length) {
      filesGroup.replaceChildren();
      updateEmpty(query, false);
      return;
    }
    const rows = entries.map((entry) => {
      const target = fileTarget(entry);
      return resultRow(iconSvg(fileIcon(entry), 22), entry.name, fileLocation(entry.path), () => launch(target.appId, target.params));
    });
    filesGroup.replaceChildren(h("div", { class: "menu-section-title" }, "Files in Home"), ...rows);
    if (total > entries.length) {
      filesGroup.appendChild(h("div", { class: "start-result-note small faint" }, `${total - entries.length} more. Type more of the name to narrow them down.`));
    }
    updateEmpty(query, false);
  };

  /** Searches files for `query` (once); true while the answer is still to come. */
  const searchFiles = (query: string): boolean => {
    if (query === fileQuery) return filesPending;
    cancelFiles();
    fileQuery = query;
    if (!canOpenFiles || !wantsFileSearch(query)) {
      filesGroup.replaceChildren();
      return false;
    }
    filesPending = true;
    filesGroup.replaceChildren(h("div", { class: "menu-section-title" }, "Files in Home"), h("div", { class: "start-result-note small faint", role: "status" }, "Searching…"));
    fileTimer = window.setTimeout(() => {
      // The menu closed (an app opened, Escape, a click elsewhere): no search.
      if (!panel.isConnected) return;
      const request = new AbortController();
      fileRequest = request;
      ctx.deps.api
        .get<FileSearchResponse>("/api/files/search", { q: query, path: "/", perPage: FILE_RESULTS }, { signal: request.signal })
        .then((response) => {
          if (request.signal.aborted || !panel.isConnected) return;
          filesPending = false;
          const entries = Array.isArray(response?.items) ? response.items.slice(0, FILE_RESULTS) : [];
          const total = typeof response?.total === "number" ? response.total : entries.length;
          renderFiles(query, entries, total);
        })
        .catch((error: unknown) => {
          if (request.signal.aborted || !panel.isConnected) return;
          filesPending = false;
          filesGroup.replaceChildren(
            h("div", { class: "menu-section-title" }, "Files in Home"),
            h("div", { class: "start-result-note small faint" }, `Could not search files: ${apiErrorMessage(error)}`),
          );
          updateEmpty(query, false);
        })
        .finally(() => {
          if (fileRequest === request) fileRequest = null;
        });
    }, FILE_SEARCH_DELAY_MS);
    return true;
  };

  /** Apps, Control Panel pages and files that match, grouped. */
  const renderResults = (query: string) => {
    const appRows = matchApps(apps, query).map((app) => resultRow(appIconSvg(app.id, app.icon, 22), app.name, app.description, () => launch(app.id)));
    const pageRows = canOpenSettings
      ? findPages(query, isAdmin).map((hit) =>
          resultRow(
            iconSvg(hit.icon, 22),
            hit.row ?? (hit.sub ? `${hit.page} › ${hit.sub}` : hit.page),
            hit.row ? `Control Panel › ${hit.page}${hit.sub ? ` › ${hit.sub}` : ""}` : "Control Panel",
            () => launch("controlpanel", { tab: hit.tab, ...(hit.section ? { section: hit.section } : {}), ...(hit.row ? { row: hit.row } : {}) }),
          ),
        )
      : [];
    results.replaceChildren(
      ...(appRows.length ? [groupOf("Applications", appRows)] : []),
      ...(pageRows.length ? [groupOf("Settings", pageRows)] : []),
      filesGroup,
    );
    updateEmpty(query, searchFiles(query));
  };

  const render = () => {
    const query = search.value.trim();
    const searching = query.length > 0;
    grid.hidden = searching;
    appsTitle.hidden = searching;
    results.hidden = !searching;
    if (searching) {
      recentWrap.hidden = true;
      renderResults(query);
    } else {
      cancelFiles();
      results.replaceChildren();
      filesGroup.replaceChildren();
      renderApps();
    }
  };
  render();

  const resultButtons = () => Array.from(results.querySelectorAll<HTMLButtonElement>(".start-result"));
  const firstResult = (): HTMLButtonElement | null =>
    results.hidden ? grid.querySelector<HTMLButtonElement>(".menu-app") : (resultButtons()[0] ?? null);

  // Up and down walk the results in order, through every group; up from the
  // first goes back to the search box.
  results.addEventListener("keydown", (event) => {
    const buttons = resultButtons();
    const index = buttons.indexOf(event.target as HTMLButtonElement);
    if (index < 0) return;
    const next = nextResultIndex(index, buttons.length, event.key);
    if (next === null) return;
    event.preventDefault();
    if (next < 0) search.focus();
    else buttons[next]?.focus();
  });

  search.addEventListener("input", () => render());
  search.addEventListener("keydown", (event) => {
    if (event.key === "ArrowDown") {
      event.preventDefault();
      firstResult()?.focus();
    } else if (event.key === "Enter") {
      event.preventDefault();
      firstResult()?.click();
    }
  });

  // Windows-style layout: search on top, the apps (or the search results) in
  // the middle, scrolling on their own, and a footer that never scrolls with
  // the account on the left and the other actions, sign out last, on the
  // right.
  const runAction: Record<StartActionId, () => void> = {
    personalize: () => ctx.showPersonalize(),
    display: () => openDisplaySettings(),
    shortcuts: () => ctx.showShortcuts(),
    about: () => ctx.showAbout(),
    signout: () => ctx.requestSignOut(),
  };
  const account = startAccount(store.get().user);
  const accountButton = h(
    "button",
    {
      class: "start-account",
      type: "button",
      title: "Account settings",
      ariaLabel: `Account settings for ${account.name}`,
      onClick: () => {
        onClose();
        ctx.openAccount("profile");
      },
    },
    h("span", { class: "avatar start-avatar", ariaHidden: true }, account.initial),
    h(
      "span",
      { class: "start-account-text" },
      h("span", { class: "start-account-name" }, account.name),
      h("span", { class: "start-account-detail" }, account.detail ? `${account.detail} · Account settings` : "Account settings"),
    ),
  );
  const actions = h(
    "div",
    { class: "start-actions", role: "group", ariaLabel: "Account and session" },
    ...START_ACTIONS.map((action) =>
      h(
        "button",
        {
          class: `start-action${action.danger ? " start-action-danger" : ""}`,
          type: "button",
          title: action.label,
          ariaLabel: action.label,
          dataset: { action: action.id },
          onClick: () => {
            onClose();
            runAction[action.id]();
          },
        },
        iconSvg(action.icon, 18),
      ),
    ),
  );
  const footer = h("div", { class: "start-footer" }, accountButton, actions);

  const siteName = store.get().siteName || "RAST";
  const version = store.get().version;
  const panel = h(
    "div",
    {
      class: "menu-panel start-menu",
      role: "dialog",
      ariaLabel: version ? `${siteName} start menu, version ${version}` : `${siteName} start menu`,
    },
    h(
      "div",
      { class: "start-top" },
      h(
        "label",
        { class: "start-search" },
        iconSvg("search", 16),
        search,
        h("span", { class: "start-hint", title: `Opens with ${startMenuHint().tip}` }, startMenuHint().short),
      ),
    ),
    h("div", { class: "start-body" }, recentWrap, appsTitle, grid, results, hiddenLabel),
    footer,
  );
  window.setTimeout(() => search.focus(), 20);
  return panel;
}

export function buildUserMenu(ctx: PanelContext, onClose: () => void): HTMLElement {
  const store = ctx.deps.store;
  const user = store.get().user;
  const groups = store.get().permissions?.groups ?? [];
  const canUseControlPanel = isAppAllowed("controlpanel", store.get().permissions, store.isAdmin());
  const artwork = segmented<ThemePreference>({
    items: [
      { value: "dark", label: "Dark", icon: "moon" },
      { value: "light", label: "Light", icon: "sun" },
      { value: "system", label: "System", icon: "monitor" },
    ],
    value: store.get().themePreference,
    ariaLabel: "Theme preference",
    onChange: (value) => ctx.setTheme(value),
  });
  // Phones: the tray controls that move here (`is-from-tray`, taskbar.css).
  const fromTray = (item: HTMLButtonElement): HTMLButtonElement => {
    item.classList.add("is-from-tray");
    return item;
  };
  const fullscreen = ctx.fullscreen();
  const themeNote = h("div", { class: "small faint theme-note" }, themeDescription(store.get().themePreference, store.get().theme));

  const panel = h(
    "div",
    { class: "menu-panel user-menu", role: "dialog", ariaLabel: "Account menu" },
    h(
      "div",
      { class: "user-menu-head" },
      h("div", { class: "avatar avatar-lg" }, (user?.displayName || user?.username || "?").slice(0, 1).toUpperCase()),
      h(
        "div",
        { class: "user-menu-id" },
        h("div", { class: "user-menu-name" }, user?.displayName || user?.username || "User"),
        h(
          "div",
          { class: "small muted" },
          [user?.username ? `@${user.username}` : null, user?.role === "admin" ? "Administrator" : "User"]
            .filter(Boolean)
            .join(" · "),
        ),
        h("div", { class: "small faint" }, `Signed in ${relativeTime(store.get().user?.lastLoginAt ?? Date.now())}`),
      ),
    ),
    groups.length > 0
      ? h(
          "div",
          { class: "user-menu-groups" },
          h("div", { class: "menu-section-title" }, "Groups"),
          h("div", { class: "chip-row" }, ...groups.slice(0, 4).map((group) => h("span", { class: "chip" }, group.name))),
        )
      : null,
    h("div", { class: "menu-sep" }),
    h("div", { class: "menu-section-title" }, "Appearance"),
    artwork.el,
    themeNote,
    menuItem("wallpaper", "Personalize wallpaper…", () => {
      onClose();
      ctx.showPersonalize();
    }),
    fullscreen
      ? fromTray(
          menuItem(fullscreen.icon, fullscreen.label, () => {
            onClose();
            fullscreen.toggle();
          }),
        )
      : null,
    h("div", { class: "menu-sep" }),
    fromTray(
      menuItem("wifi", "Connection status", () => {
        onClose();
        ctx.showStatus();
      }),
    ),
    canUseControlPanel
      ? menuItem("user", "Account settings", () => {
          onClose();
          ctx.openAccount("profile");
        })
      : null,
    canUseControlPanel
      ? menuItem("sessions", "Active sessions", () => {
          onClose();
          ctx.openAccount("profile", "sessions");
        })
      : null,
    menuItem("grid", "Keyboard shortcuts", () => {
      onClose();
      ctx.showShortcuts();
    }),
    menuItem("info", "About RAST", () => {
      onClose();
      ctx.showAbout();
    }),
    h("div", { class: "menu-sep" }),
    menuItem("logout", "Sign out", () => {
      onClose();
      ctx.requestSignOut();
    }, { danger: true }),
  );
  const observer = store.subscribe((state) => {
    artwork.setValue(state.themePreference);
    themeNote.textContent = themeDescription(state.themePreference, state.theme);
  });
  cleanupWhenDetached(panel, observer);
  return panel;
}

function themeDescription(preference: ThemePreference, resolved: string): string {
  if (preference === "system") return `Following the operating system (currently ${resolved})`;
  return `${resolved === "dark" ? "Dark" : "Light"} mode enabled`;
}

function cleanupWhenDetached(el: HTMLElement, cleanup: () => void): void {
  const id = window.setInterval(() => {
    if (!el.isConnected) {
      window.clearInterval(id);
      cleanup();
    }
  }, 1000);
}

export function buildStatusPanel(ctx: PanelContext, onClose: () => void): HTMLElement {
  const deps = ctx.deps;
  const realtime = getRealtime(deps.events);
  const statusBadge = h("span", { class: "badge" });
  const lastUpdateEl = h("dd");
  const reconnect = h(
    "button",
    { class: "btn btn-sm", type: "button" },
    iconSvg("refresh", 15),
    "Reconnect now",
  );
  reconnect.addEventListener("click", () => {
    deps.events.reconnectNow();
    ctx.notify("Reconnecting to the live event stream…", "info");
    onClose();
  });

  const serverTime = new Date(Date.now() + ctx.serverOffset);
  const expires = deps.store.get().sessionExpiresAt;
  const panel = h(
    "div",
    { class: "menu-panel status-panel", role: "dialog", ariaLabel: "Connection status" },
    panelHeader("Connection & session", deps.store.get().siteName || "RAST"),
    h(
      "dl",
      { class: "kv compact" },
      h("dt", {}, "Connection"),
      h("dd", {}, statusBadge),
      h("dt", {}, "Last update"),
      lastUpdateEl,
      h("dt", {}, "Session expires"),
      h("dd", {}, expires ? formatDateTime(expires) : "unknown"),
      h("dt", {}, "Server time"),
      h("dd", { class: "mono" }, formatClockSeconds(serverTime.getTime())),
      h("dt", {}, "Version"),
      h("dd", {}, deps.store.get().version || "unknown"),
    ),
    h(
      "div",
      { class: "status-actions" },
      reconnect,
      h(
        "button",
        {
          class: "btn btn-sm",
          type: "button",
          onClick: () => {
            onClose();
            ctx.openAccount("profile", "sessions");
          },
        },
        iconSvg("sessions", 15),
        "Manage sessions",
      ),
    ),
    h(
      "div",
      { class: "small faint status-note" },
      "Live data uses one shared event stream per tab. Reconnecting and offline states recover automatically and refresh open views.",
    ),
  );

  const render = (): void => {
    if (!panel.isConnected) return;
    const state = realtime.status;
    const label = state === "connected" ? "Live" : state === "offline" ? "Offline" : "Reconnecting";
    statusBadge.textContent = label;
    statusBadge.className = `badge ${state === "connected" ? "ok" : state === "offline" ? "error" : "warn"}`;
    reconnect.disabled = state === "connected";
    const last = realtime.lastUpdate;
    lastUpdateEl.textContent = last ? `${relativeTime(last)} · ${formatClockSeconds(last)}` : "no updates received yet";
  };
  render();
  const unsubscribe = realtime.onStatus(render);
  const timer = window.setInterval(() => {
    if (!panel.isConnected) {
      window.clearInterval(timer);
      unsubscribe();
      return;
    }
    render();
  }, 1000);
  return panel;
}

export function buildClockPanel(ctx: PanelContext, onClose: () => void): HTMLElement {
  const timeEl = h("div", { class: "clock-popover-time" });
  const dateEl = h("div", { class: "clock-popover-date muted" });
  const zone = (() => {
    try {
      return Intl.DateTimeFormat().resolvedOptions().timeZone || "local time";
    } catch {
      return "local time";
    }
  })();
  const panel = h(
    "div",
    { class: "menu-panel clock-panel", role: "dialog", ariaLabel: "Clock" },
    panelHeader("Date and time", zone),
    timeEl,
    dateEl,
    h("div", { class: "menu-sep" }),
    h(
      "dl",
      { class: "kv compact" },
      h("dt", {}, "Server time"),
      h("dd", { class: "mono", id: "clock-server-time" }, "—"),
      h("dt", {}, "Session expires"),
      h("dd", {}, formatDateTime(ctx.deps.store.get().sessionExpiresAt)),
      h("dt", {}, "Product"),
      h("dd", {}, ctx.deps.store.get().siteName || "RAST"),
    ),
    h(
      "div",
      { class: "status-actions" },
      h(
        "button",
        { class: "btn btn-sm", type: "button", onClick: () => onClose() },
        "Close",
      ),
    ),
  );
  const render = () => {
    const now = Date.now();
    timeEl.textContent = formatClockSeconds(now);
    dateEl.textContent = formatWeekdayDate(now);
    const serverEl = panel.querySelector<HTMLElement>("#clock-server-time");
    if (serverEl) serverEl.textContent = formatClockSeconds(now + ctx.serverOffset);
  };
  // The first paint happens before the panel is attached; the ticks stop
  // once it is closed.
  render();
  const interval = window.setInterval(() => {
    if (!panel.isConnected) {
      window.clearInterval(interval);
      return;
    }
    render();
  }, 1000);
  window.setTimeout(() => {
    if (!panel.isConnected) window.clearInterval(interval);
  }, 500);
  return panel;
}

/** Message for a failed optional API call, used by panels/apps. */
export function optionalFeatureMessage(error: unknown, feature: string): string {
  if (error instanceof ApiError) return error.message;
  return `${feature} is not available: ${String(error)}`;
}

type NotificationFilter = "all" | "unread" | "alerts";


export function buildNotificationsPanel(
  ctx: PanelContext,
  notifications: NotificationService,
  onClose: () => void,
): { el: HTMLElement; dispose: () => void } {
  let filter: NotificationFilter = "all";

  const countBadge = h("span", { class: "notif-panel-count" });
  const dndBtn = h("button", {
    class: "btn btn-sm btn-subtle notif-dnd-btn",
    type: "button",
    onClick: () => notifications.setDnd(!notifications.state.dnd),
  });
  const markAllBtn = h(
    "button",
    {
      class: "btn btn-sm btn-subtle",
      type: "button",
      onClick: () => void notifications.markAllRead(),
    },
    "Mark all read",
  );
  const clearBtn = h(
    "button",
    {
      class: "btn btn-sm btn-subtle",
      type: "button",
      onClick: () => void notifications.clearAll(),
    },
    "Clear",
  );

  const filterButtons = new Map<NotificationFilter, HTMLButtonElement>();
  const makeFilter = (id: NotificationFilter, label: string) => {
    const btn = h(
      "button",
      {
        class: "notif-filter-btn",
        type: "button",
        onClick: () => {
          filter = id;
          render();
        },
      },
      label,
    );
    filterButtons.set(id, btn);
    return btn;
  };

  const filtersRow = h(
    "div",
    { class: "notif-panel-filters", role: "tablist", ariaLabel: "Filter notifications" },
    makeFilter("all", "All"),
    makeFilter("unread", "Unread"),
    makeFilter("alerts", "Alerts"),
  );

  const listEl = h("div", { class: "notif-panel-list", role: "list" });

  const header = h(
    "div",
    { class: "notif-panel-header" },
    h("div", { class: "notif-panel-title-wrap" }, h("span", { class: "notif-panel-title" }, "Notifications"), countBadge),
    h("div", { class: "notif-panel-actions" }, dndBtn, markAllBtn, clearBtn),
  );

  const el = h(
    "div",
    { class: "menu-panel notif-panel", role: "dialog", ariaLabel: "Notifications" },
    header,
    filtersRow,
    listEl,
  );

  function matchesFilter(item: NotificationItem): boolean {
    if (filter === "unread") return !item.read;
    if (filter === "alerts") return item.kind === "warning" || item.kind === "error";
    return true;
  }

  function render(): void {
    const state = notifications.state;
    countBadge.textContent = state.unreadCount > 0 ? `${state.unreadCount} unread` : "All caught up";
    countBadge.classList.toggle("has-unread", state.unreadCount > 0);

    dndBtn.replaceChildren(iconSvg(state.dnd ? "bell-off" : "bell", 14), state.dnd ? "DND on" : "DND");
    dndBtn.classList.toggle("is-active", state.dnd);
    dndBtn.setAttribute("aria-pressed", String(state.dnd));
    dndBtn.title = state.dnd
      ? "Do Not Disturb is on (popups muted except errors)"
      : "Mute popups (notifications still saved here)";

    markAllBtn.disabled = state.unreadCount === 0;
    clearBtn.disabled = state.items.length === 0;

    for (const [id, btn] of filterButtons) {
      btn.classList.toggle("is-active", id === filter);
      btn.setAttribute("aria-selected", String(id === filter));
    }

    const visible = state.items.filter(matchesFilter);
    if (visible.length === 0) {
      listEl.replaceChildren(
        h(
          "div",
          { class: "notif-empty" },
          iconSvg(state.dnd ? "bell-off" : "bell", 24),
          h(
            "div",
            { class: "notif-empty-title" },
            filter === "unread"
              ? "No unread notifications"
              : filter === "alerts"
                ? "No warnings or errors"
                : "No notifications yet",
          ),
          h(
            "div",
            { class: "notif-empty-sub" },
            "Activity from RAST and your installed apps appears here.",
          ),
        ),
      );
      return;
    }

    listEl.replaceChildren(
      ...visible.map((item) => {
        const open = () => {
          void notifications.markRead(item.id);
          if (item.actionApp) {
            onClose();
            ctx.openApp(item.actionApp, item.actionParams ?? undefined);
          }
        };
        const delBtn = h(
          "button",
          {
            class: "notif-item-remove",
            type: "button",
            ariaLabel: "Remove notification",
            title: "Remove",
            onClick: (event: MouseEvent) => {
              event.stopPropagation();
              void notifications.remove(item.id);
            },
          },
          "×",
        );
        return h(
          "div",
          {
            class: `notif-item notif-kind-${item.kind}${item.read ? "" : " is-unread"}${item.actionApp ? " is-clickable" : ""}`,
            role: "listitem",
            tabIndex: 0,
            onClick: () => open(),
            onKeyDown: (event: KeyboardEvent) => {
              if (event.key === "Enter" || event.key === " ") {
                event.preventDefault();
                open();
              }
            },
          },
          h("span", { class: "notif-item-dot", ariaHidden: true }),
          h(
            "div",
            { class: "notif-item-main" },
            h(
              "div",
              { class: "notif-item-meta" },
              h("span", { class: "notif-item-app" }, item.appName),
              h("span", { class: "notif-item-time" }, relativeTime(item.createdAt)),
            ),
            h("div", { class: "notif-item-title" }, item.title),
            item.body ? h("div", { class: "notif-item-body" }, item.body) : null,
          ),
          delBtn,
        );
      }),
    );
  }

  const unsub = notifications.subscribe(() => render());
  return { el, dispose: unsub };
}
