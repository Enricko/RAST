// One RAST app's page in the Docker app, laid out like a container's page:
// a header with the app's state and the actions that fit it, then Overview
// (containers, ports, storage, settings), Logs (live, all containers) and
// History (deployments). Mounted into the app's main area in place of the
// lists; the caller disposes it. It replaces the older pop-up window.

import type { AppContext } from "../../core/app";
import type { AppEnvVar, ManagedApp } from "../../core/types";
import { displayFactor } from "../../core/display";
import { clear, h } from "../../core/dom";
import { formatBytes, formatDateTime, formatPercent, formatTime, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { opensLocalhost } from "../../core/links";
import { askAi, canAskAi, fenced, tailOf } from "../../core/ask-ai";
import { contextMenu, copyText, type ContextMenuEntry } from "../../core/ui";
import { isAbortError, type AppLifecycle } from "../../components/lifecycle";
import { banner, isUnavailableError, renderLoadFailure, unavailableReason } from "../../components/states";
import {
  appActionSet,
  appStatusLabel,
  appStatusTone,
  containerStateTone,
  hostIpOf,
  hostPortOf,
  listOf,
  normalizeContainers,
  normalizeStatus,
  publishedPorts,
  recordTone,
  runningSummary,
} from "./app-model";
import { onLocalhost } from "./model";

export type AppAction = "start" | "stop" | "restart" | "redeploy";

/** What the list knows about an app (read-only viewers get counts, not values). */
export interface AppSummary extends ManagedApp {
  envCount?: number;
  secretCount?: number;
}

interface AppDetail extends AppSummary {
  description?: string;
  resources?: Array<{ name?: string; cpuPercent?: number; memoryBytes?: number; memoryLimitBytes?: number }>;
  compose?: string;
}

interface LogLine {
  ts: number;
  stream: string;
  message: string;
}

interface DeploymentRecord {
  id?: number | string;
  action: string;
  status: string;
  detail: string;
  createdAt: number;
  finishedAt?: number | null;
}

/** `app.changed` payload (docs/REALTIME.md). */
export interface AppChange {
  appId?: string;
  status?: string;
  containers?: unknown[];
}

export interface AppPageDeps {
  ctx: AppContext;
  lc: AppLifecycle;
  appId: string;
  /** The app as the list has it (shown at once, before the details load). */
  summary: AppSummary;
  readOnly: () => boolean;
  canChange: () => boolean;
  /** An action on this app is under way (from the list or this page). */
  busy: () => boolean;
  /** Containers can be opened (administrators). */
  canOpenContainers: () => boolean;
  onBack: () => void;
  perform: (app: AppSummary, action: AppAction) => void;
  remove: (app: AppSummary) => void;
  /** Open a container's page by its name. */
  openContainer: (name: string) => void;
}

export interface AppPage {
  el: HTMLElement;
  refresh(): void;
  /** Paint the header again (busy changed). */
  repaint(): void;
  /** A live `app.changed` for this app. */
  update(change: AppChange): void;
  /** Read-only access was turned on or off. */
  accessChanged(): void;
  dispose(): void;
}

type Tab = "overview" | "logs" | "history";

const TAILS = [200, 500, 1000];
const MAX_LOG_LINES = 1000;
const MAX_LOG_CHARS = 600_000;

export function mountAppPage(deps: AppPageDeps): AppPage {
  const { ctx, lc } = deps;
  const path = `/api/apps/${encodeURIComponent(deps.appId)}`;
  let disposed = false;
  let detail: AppDetail = { ...deps.summary };
  let loadError: unknown = null;
  let tab: Tab = "overview";
  let showEnv = false;
  let request: AbortController | null = null;

  const head = h("div", { class: "dk-page-head" });
  const tabs = h("div", { class: "tabs dk-tabs", role: "tablist", ariaLabel: "App views" });
  const body = h("div", { class: "dk-page-body" });
  const el = h("div", { class: "dk-page dk-app-page" }, head, tabs, body);

  // ------------------------------------------------------------------ data

  async function load(): Promise<void> {
    request?.abort();
    const controller = lc.trackController(new AbortController());
    request = controller;
    try {
      const fresh = await ctx.api.get<AppDetail>(path, undefined, { signal: controller.signal });
      if (disposed || controller.signal.aborted) return;
      detail = { ...detail, ...fresh };
      loadError = null;
    } catch (error) {
      if (disposed || controller.signal.aborted || isAbortError(error)) return;
      loadError = error;
    } finally {
      lc.releaseController(controller);
    }
    renderHead();
    if (tab === "overview") renderBody();
    if (tab === "history") void loadHistory();
  }

  // ---------------------------------------------------------------- header

  function renderHead(): void {
    clear(head);
    const back = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "Back to containers", ariaLabel: "Back to containers" }, iconSvg("arrowLeft", 16));
    back.addEventListener("click", () => deps.onBack());
    const actions = h("div", { class: "dk-page-actions" });
    if (deps.canChange()) {
      const set = appActionSet(detail.status, deps.busy());
      if (set.working) {
        actions.append(h("span", { class: "dk-busy muted small" }, h("span", { class: "spinner spinner-sm" }), detail.status === "deploying" ? "Deploying…" : "Working…"));
      } else {
        if (set.start) actions.append(actionButton("play", "Start", () => deps.perform(detail, "start"), !set.stop));
        if (set.stop) actions.append(actionButton("stop", "Stop", () => deps.perform(detail, "stop")));
        if (set.restart) actions.append(actionButton("restart", "Restart", () => deps.perform(detail, "restart")));
      }
      const more = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "More actions", ariaLabel: "More actions", disabled: set.working }, iconSvg("more", 16));
      more.addEventListener("click", () => {
        const rect = more.getBoundingClientRect();
        contextMenu(rect.right - 210 * displayFactor(), rect.bottom + 4 * displayFactor(), menuItems(), { ariaLabel: detail.name });
      });
      actions.append(more);
    }
    const tone = appStatusTone(detail.status);
    const sub = h(
      "div",
      { class: "dk-page-sub" },
      h("span", { class: "dk-chip is-quiet" }, "RAST app"),
      h("span", { class: "mono muted", title: "App name on the server" }, detail.slug),
      h("span", { class: "dk-sep", ariaHidden: true }, "·"),
      h("span", { class: "muted" }, runningSummary(detail.containers)),
      h("span", { class: "dk-sep", ariaHidden: true }, "·"),
      h("span", { class: "muted", title: formatDateTime(detail.updatedAt) }, `Updated ${relativeTime(detail.updatedAt)}`),
      ...portLinks().slice(0, 3).flatMap((link) => [h("span", { class: "dk-sep", ariaHidden: true }, "·"), link]),
    );
    head.append(
      h(
        "div",
        { class: "dk-page-title-row" },
        back,
        h("span", { class: `dk-dot is-${tone}`, ariaHidden: true }),
        h("h2", { class: "dk-page-title", title: detail.name }, detail.name || detail.slug),
        h("span", { class: "dk-state muted" }, appStatusLabel(detail.status)),
        h("div", { class: "app-toolbar-spacer" }),
        actions,
      ),
      sub,
    );
    if (loadError && isUnavailableError(loadError)) head.append(banner("warning", "Details are not available", unavailableReason(loadError)));
  }

  function actionButton(icon: string, label: string, onClick: () => void, primary = false): HTMLButtonElement {
    const button = h("button", { class: `btn ${primary ? "btn-primary" : "btn-ghost"} btn-sm`, type: "button" }, iconSvg(icon, 14), h("span", {}, label));
    button.addEventListener("click", onClick);
    return button;
  }

  /** Links to the app's published ports: on this server's localhost where RAST's web browser opens it, or else at the address RAST is open at. */
  function portLinks(): HTMLElement[] {
    const host = window.location.hostname;
    const scheme = window.location.protocol === "https:" ? "https" : "http";
    const localhost = opensLocalhost(ctx);
    return publishedPorts(detail).map((label) => {
      const port = hostPortOf(label);
      if (!port || /\/udp$/.test(label) || !host) return h("span", { class: "dk-port is-plain", title: "Published on the server" }, label);
      const href = localhost && onLocalhost(hostIpOf(label)) ? `http://localhost:${port}/` : `${scheme}://${host.includes(":") ? `[${host}]` : host}:${port}/`;
      return h("a", { class: "dk-port", href, target: "_blank", rel: "noopener noreferrer", title: `Open ${href}` }, label, iconSvg("external", 11));
    });
  }

  function menuItems(): ContextMenuEntry[] {
    const items: ContextMenuEntry[] = [{ label: "Redeploy…", icon: "refresh", hint: "Recreate the containers from the saved Compose file", onClick: () => deps.perform(detail, "redeploy") }];
    const link = portLinks().find((node): node is HTMLAnchorElement => node instanceof HTMLAnchorElement);
    if (link) items.push({ label: `Open port ${link.textContent ?? ""} in browser`, icon: "external", onClick: () => window.open(link.href, "_blank", "noopener") });
    items.push(
      { label: "Copy app name", icon: "copy", onClick: () => void copyText(detail.slug).then((ok) => (ok ? ctx.toast.success("App name copied") : ctx.toast.error("Could not copy"))) },
      "separator",
      { label: "Delete app…", icon: "trash", danger: true, onClick: () => deps.remove(detail) },
    );
    return items;
  }

  // ------------------------------------------------------------------ tabs

  function renderTabs(): void {
    clear(tabs);
    const entries: Array<[Tab, string]> = [["overview", "Overview"]];
    if (!deps.readOnly()) entries.push(["logs", "Logs"]);
    entries.push(["history", "History"]);
    if (!entries.some(([id]) => id === tab)) tab = "overview";
    for (const [id, label] of entries) {
      const button = h("button", { class: `tab${tab === id ? " is-active" : ""}`, type: "button", role: "tab", ariaSelected: tab === id }, label);
      button.addEventListener("click", () => {
        if (tab === id) return;
        tab = id;
        renderTabs();
        renderBody();
      });
      tabs.append(button);
    }
  }

  function renderBody(): void {
    stopLogs();
    clear(body);
    if (tab === "logs") mountLogs();
    else if (tab === "history") void loadHistory();
    else renderOverview();
  }

  // -------------------------------------------------------------- overview

  function section(title: string, extra: Node | null, ...children: Array<Node | null>): HTMLElement {
    return h(
      "section",
      { class: "dk-section" },
      extra ? h("div", { class: "dk-section-head" }, h("h3", { class: "dk-section-title" }, title), extra) : h("h3", { class: "dk-section-title" }, title),
      ...children.filter((child): child is Node => Boolean(child)),
    );
  }

  function renderOverview(): void {
    const parts: Array<Node | null> = [];
    if (loadError && !isUnavailableError(loadError)) {
      const host = h("div", {});
      renderLoadFailure(host, loadError, { title: "Could not load the app's details", retry: () => void load() });
      parts.push(host);
    }
    if (detail.lastError) parts.push(banner("error", "The last deployment failed", detail.lastError));

    // Usage, summed over the app's containers.
    const resources = Array.isArray(detail.resources) ? detail.resources : [];
    const cpu = resources.reduce((sum, r) => sum + (typeof r.cpuPercent === "number" ? r.cpuPercent : 0), 0);
    const memory = resources.reduce((sum, r) => sum + (typeof r.memoryBytes === "number" ? r.memoryBytes : 0), 0);
    const tile = (label: string, value: string, note?: string): HTMLElement =>
      h("div", { class: "dk-stat" }, h("div", { class: "dk-stat-label" }, label), h("div", { class: "dk-stat-value" }, value), note ? h("div", { class: "dk-stat-detail muted" }, note) : null);
    parts.push(
      h(
        "div",
        { class: "dk-stats dk-app-stats" },
        tile("Status", appStatusLabel(detail.status), runningSummary(detail.containers)),
        tile("CPU", resources.length ? formatPercent(cpu, 1) : "—", resources.length ? "100% is one full core" : "Not running"),
        tile("Memory", resources.length ? formatBytes(memory) : "—"),
        tile("Created", formatDateTime(detail.createdAt).split(",")[0] ?? "", relativeTime(detail.createdAt)),
      ),
    );

    const containers = detail.containers ?? [];
    const openable = deps.canOpenContainers();
    parts.push(
      section(
        `Containers (${containers.length})`,
        null,
        containers.length
          ? h(
              "div",
              { class: "dk-list dk-app-containers" },
              ...containers.map((container) => {
                const usage = resources.find((r) => r.name === container.name);
                const row = h(
                  openable ? "button" : "div",
                  { class: `dk-list-row dk-app-container${openable ? " is-link" : ""}`, ...(openable ? { type: "button", title: `Open ${container.name}` } : {}) },
                  h("span", { class: `dk-dot is-${containerStateTone(container.state)}`, ariaHidden: true }),
                  h("span", { class: "dk-app-container-name" }, h("span", { class: "dk-name" }, container.name), h("span", { class: "dk-sub muted mono" }, container.image)),
                  h("span", { class: "dk-app-container-state muted small" }, container.state || "unknown"),
                  h("span", { class: "dk-app-container-usage muted small" }, usage && typeof usage.cpuPercent === "number" ? `${formatPercent(usage.cpuPercent, 1)} · ${formatBytes(usage.memoryBytes)}` : ""),
                  openable ? iconSvg("chevronRight", 14) : null,
                );
                if (openable) row.addEventListener("click", () => deps.openContainer(container.name));
                return row;
              }),
            )
          : h("p", { class: "muted small" }, "No containers yet. The app may still be deploying."),
      ),
    );

    const ports = portLinks();
    parts.push(section("Ports", null, ports.length ? h("div", { class: "dk-chip-row" }, ...ports) : h("p", { class: "muted small" }, "This app publishes no ports.")));

    const volumes = detail.volumes ?? [];
    parts.push(
      section(
        "Storage",
        null,
        volumes.length
          ? h("div", { class: "dk-list" }, ...volumes.slice(0, 50).map((volume) => h("div", { class: "dk-list-row mono" }, volume)))
          : h("p", { class: "muted small" }, "No volumes or folders."),
      ),
    );

    parts.push(envSection(detail.env ?? []));
    el.dataset.status = detail.status;
    body.replaceChildren(h("div", { class: "dk-inspect dk-app-overview" }, ...parts.filter((part): part is Node => Boolean(part))));
  }

  function envSection(env: AppEnvVar[]): HTMLElement {
    if (deps.readOnly()) {
      const total = typeof detail.envCount === "number" ? detail.envCount : env.length;
      const secrets = typeof detail.secretCount === "number" ? detail.secretCount : 0;
      return section(
        "Settings",
        null,
        h("p", { class: "muted small" }, total > 0 ? `${total} setting${total === 1 ? "" : "s"} (${secrets} secret). Only administrators see the values.` : "This app has no settings."),
      );
    }
    if (env.length === 0) return section("Settings", null, h("p", { class: "muted small" }, "This app has no settings (environment variables)."));
    const toggle = h("button", { class: "btn btn-ghost btn-sm", type: "button", ariaPressed: showEnv }, iconSvg(showEnv ? "eyeOff" : "eye", 13), h("span", {}, showEnv ? "Hide values" : "Show values"));
    toggle.addEventListener("click", () => {
      showEnv = !showEnv;
      renderOverview();
    });
    return section(
      "Settings",
      toggle,
      h(
        "div",
        { class: "dk-list" },
        ...env.slice(0, 100).map((row) =>
          h(
            "div",
            { class: "dk-list-row mono" },
            h("span", { class: "dk-env-key" }, row.key),
            h("span", { class: "muted" }, "="),
            h("span", { class: "dk-env-value" }, row.secret ? h("span", { class: "muted" }, "•••• secret") : showEnv ? row.value : row.value ? "••••" : ""),
          ),
        ),
      ),
    );
  }

  // ------------------------------------------------------------------ logs

  let stream: EventSource | null = null;
  let retryTimer = 0;
  let watchdog = 0;
  let attempts = 0;
  let tail = TAILS[0]!;
  let filter = "";
  let follow = true;
  let lines: LogLine[] = [];
  let chars = 0;
  let logBox: HTMLElement | null = null;
  let logStatus: HTMLElement | null = null;
  let reconnectButton: HTMLButtonElement | null = null;
  let logState: "connecting" | "live" | "reconnecting" | "paused" | "unavailable" = "connecting";

  function stopLogs(): void {
    stream?.close();
    stream = null;
    if (retryTimer) lc.clearTimeout(retryTimer);
    if (watchdog) lc.clearTimeout(watchdog);
    retryTimer = 0;
    watchdog = 0;
  }

  function setLogState(next: typeof logState): void {
    logState = next;
    if (!logStatus) return;
    const labels: Record<typeof logState, string> = {
      connecting: "Connecting…",
      live: "Live",
      reconnecting: "Reconnecting…",
      paused: `Paused · ${lines.length} lines`,
      unavailable: "Not connected",
    };
    // The shared live badge knows connected / connecting / reconnecting / offline.
    const badge: Record<typeof logState, string> = {
      connecting: "connecting",
      live: "connected",
      reconnecting: "reconnecting",
      paused: "paused",
      unavailable: "offline",
    };
    logStatus.dataset.state = badge[next];
    logStatus.replaceChildren(h("span", { class: "live-dot", ariaHidden: true }), labels[next]);
    reconnectButton?.classList.toggle("hidden", next !== "unavailable");
  }

  function mountLogs(): void {
    const search = h("input", { class: "input input-search dk-log-search", type: "search", placeholder: "Search logs", ariaLabel: "Search logs", value: filter });
    search.addEventListener("input", () => {
      filter = search.value;
      paintLogs();
    });
    const tailSelect = h("select", { class: "input dk-log-tail", ariaLabel: "Lines to show" }) as HTMLSelectElement;
    for (const value of TAILS) tailSelect.append(h("option", { value: String(value), selected: value === tail }, `Last ${value} lines`));
    tailSelect.addEventListener("change", () => {
      tail = Number(tailSelect.value) || TAILS[0]!;
      attempts = 0;
      connect();
    });
    const followButton = h("button", { class: `btn btn-ghost btn-sm${follow ? " is-on" : ""}`, type: "button", ariaPressed: follow, title: "Show new lines as they arrive" }, iconSvg(follow ? "pause" : "play", 13), h("span", {}, follow ? "Pause" : "Follow"));
    followButton.addEventListener("click", () => {
      follow = !follow;
      renderBody();
    });
    const iconButton = (icon: string, label: string, onClick: () => void): HTMLButtonElement => {
      const button = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: label, ariaLabel: label }, iconSvg(icon, 14));
      button.addEventListener("click", onClick);
      return button;
    };
    const copy = iconButton("copy", "Copy logs", () => void copyText(logText()).then((ok) => (ok ? ctx.toast.success("Logs copied") : ctx.toast.error("Could not copy"))));
    const download = iconButton("download", "Download logs", () => {
      const blob = new Blob([logText()], { type: "text/plain;charset=utf-8" });
      const url = URL.createObjectURL(blob);
      const anchor = document.createElement("a");
      anchor.href = url;
      anchor.download = `${detail.slug || "app"}-logs.txt`;
      anchor.click();
      window.setTimeout(() => URL.revokeObjectURL(url), 4000);
    });
    const ask = iconButton("sparkle", "Ask AI about these logs", () => {
      const recent = visibleLines().slice(-80).map((line) => line.message).join("\n");
      askAi(ctx, `About my Docker app "${detail.name}" (${appStatusLabel(detail.status).toLowerCase()}).${recent ? ` Its latest log lines:\n${fenced(tailOf(recent, 12_000))}` : ""}\n\n`);
    });
    if (!canAskAi(ctx)) ask.classList.add("hidden");
    reconnectButton = h("button", { class: "btn btn-ghost btn-sm hidden", type: "button" }, "Reconnect");
    reconnectButton.addEventListener("click", () => {
      attempts = 0;
      connect();
    });
    logStatus = h("span", { class: "dk-log-status live-badge small", role: "status" });
    logBox = h("div", { class: "dk-log", role: "log", ariaLabel: "App logs", tabIndex: 0 });
    body.append(
      h("div", { class: "dk-log-toolbar" }, search, tailSelect, followButton, copy, download, ask, h("div", { class: "app-toolbar-spacer" }), reconnectButton, logStatus),
      logBox,
    );
    paintLogs();
    if (follow) connect();
    else setLogState("paused");
  }

  function connect(): void {
    if (disposed || tab !== "logs" || !follow) return;
    stopLogs();
    setLogState(attempts > 0 ? "reconnecting" : "connecting");
    let source: EventSource;
    try {
      source = new EventSource(`${path}/logs/stream?tail=${tail}`, { withCredentials: true });
    } catch {
      setLogState("unavailable");
      return;
    }
    stream = source;
    let opened = false;
    source.addEventListener("open", () => {
      if (stream !== source) return;
      opened = true;
      attempts = 0;
      setLogState("live");
    });
    source.addEventListener("app.logs", ((event: MessageEvent<string>) => {
      if (stream !== source) return;
      let payload: { appId?: string; lines?: unknown; reset?: boolean } | null;
      try {
        payload = JSON.parse(event.data) as { appId?: string; lines?: unknown; reset?: boolean } | null;
      } catch {
        payload = null;
      }
      if (!payload || typeof payload !== "object") return;
      if (typeof payload.appId === "string" && payload.appId !== deps.appId) return;
      attempts = 0;
      setLogState("live");
      appendLines(Array.isArray(payload.lines) ? payload.lines : [], payload.reset === true);
    }) as EventListener);
    source.addEventListener("error", () => {
      if (stream !== source) return;
      if (source.readyState === EventSource.CLOSED) retry();
      else setLogState("reconnecting");
    });
    watchdog = lc.setTimeout(() => {
      watchdog = 0;
      if (!opened && stream === source) retry();
    }, 6000);
  }

  function retry(): void {
    stopLogs();
    attempts += 1;
    if (attempts > 3) {
      setLogState("unavailable");
      return;
    }
    setLogState("reconnecting");
    retryTimer = lc.setTimeout(() => {
      retryTimer = 0;
      connect();
    }, Math.min(8000, 800 * 2 ** (attempts - 1)));
  }

  function appendLines(incoming: unknown[], reset: boolean): void {
    if (reset) {
      lines = [];
      chars = 0;
    }
    for (const item of incoming) {
      if (!item || typeof item !== "object") continue;
      const record = item as Record<string, unknown>;
      const message = typeof record.message === "string" ? record.message : "";
      lines.push({ ts: typeof record.ts === "number" ? record.ts : 0, stream: typeof record.stream === "string" ? record.stream : "stdout", message });
      chars += message.length + 24;
    }
    while (lines.length > 1 && (lines.length > MAX_LOG_LINES || chars > MAX_LOG_CHARS)) chars -= (lines.shift()?.message.length ?? 0) + 24;
    paintLogs();
  }

  function visibleLines(): LogLine[] {
    const needle = filter.trim().toLowerCase();
    return needle ? lines.filter((line) => line.message.toLowerCase().includes(needle)) : lines;
  }

  function logText(): string {
    return visibleLines()
      .map((line) => `${line.ts ? new Date(line.ts).toISOString() : ""} ${line.message}`)
      .join("\n");
  }

  function paintLogs(): void {
    if (!logBox) return;
    const box = logBox;
    const atBottom = box.scrollTop + box.clientHeight >= box.scrollHeight - 8;
    const shown = visibleLines();
    if (shown.length === 0) {
      box.replaceChildren(h("div", { class: "dk-log-empty muted" }, lines.length === 0 ? (follow ? "Waiting for log output…" : "No log output.") : "No lines match your search."));
      return;
    }
    const fragment = document.createDocumentFragment();
    for (const line of shown) {
      fragment.append(
        h(
          "div",
          { class: `dk-log-line${line.stream === "stderr" ? " is-stderr" : ""}` },
          h("span", { class: "dk-log-time", title: line.ts ? formatDateTime(line.ts) : "" }, line.ts ? formatTime(line.ts) : ""),
          h("span", { class: "dk-log-text" }, line.message),
        ),
      );
    }
    box.replaceChildren(fragment);
    if (atBottom || follow) box.scrollTop = box.scrollHeight;
  }

  // --------------------------------------------------------------- history

  let historyToken = 0;

  async function loadHistory(): Promise<void> {
    if (tab !== "history") return;
    const token = ++historyToken;
    if (!body.querySelector(".dk-history")) body.replaceChildren(h("div", { class: "spinner-wrap" }, h("span", { class: "spinner" }), "Loading deployments…"));
    try {
      const payload = await ctx.api.get<unknown>(`${path}/history`, undefined, { signal: lc.signal });
      if (disposed || token !== historyToken || tab !== "history") return;
      const records = listOf<DeploymentRecord>(payload, "history");
      if (records.length === 0) {
        body.replaceChildren(h("div", { class: "dk-empty muted dk-history" }, "No deployments recorded yet."));
        return;
      }
      const list = h(
        "ol",
        { class: "dk-history" },
        ...records.slice(0, 100).map((record) => {
          const tone = recordTone(record.status);
          return h(
            "li",
            { class: `dk-history-item is-${tone}` },
            h("span", { class: `dk-dot is-${tone}`, ariaHidden: true }),
            h(
              "div",
              { class: "dk-history-body" },
              h(
                "div",
                { class: "dk-history-head" },
                h("span", { class: "dk-history-action" }, capitalize(record.action || "deployment")),
                h("span", { class: "dk-chip is-quiet" }, record.status),
                h("span", { class: "dk-history-time muted small", title: formatDateTime(record.createdAt) }, relativeTime(record.createdAt)),
              ),
              record.detail ? h("div", { class: "dk-history-detail muted small" }, record.detail) : null,
            ),
          );
        }),
      );
      const note = deps.readOnly() ? h("p", { class: "muted small" }, "Error details are shown to administrators only.") : null;
      body.replaceChildren(...(note ? [note, list] : [list]));
    } catch (error) {
      if (disposed || token !== historyToken || isAbortError(error)) return;
      const host = h("div", { class: "dk-history" });
      renderLoadFailure(host, error, { title: "Could not load the deployments", retry: () => void loadHistory() });
      body.replaceChildren(host);
    }
  }

  // ------------------------------------------------------------------ live

  function update(change: AppChange): void {
    if (disposed) return;
    if (change.appId && change.appId !== deps.appId) return;
    if (typeof change.status === "string") detail.status = normalizeStatus(change.status, detail.status);
    const containers = normalizeContainers(change.containers);
    if (containers) detail.containers = containers;
    detail.updatedAt = Date.now();
    renderHead();
    if (tab === "overview") renderOverview();
    if (tab === "history") void loadHistory();
    // The change list carries no settings or usage: read them again.
    sync.run();
  }

  let syncTimer = 0;
  const sync = {
    run(): void {
      if (syncTimer) lc.clearTimeout(syncTimer);
      syncTimer = lc.setTimeout(() => {
        syncTimer = 0;
        void load();
      }, 400);
    },
  };

  renderHead();
  renderTabs();
  renderBody();
  void load();

  return {
    el,
    refresh: () => void load(),
    repaint: () => renderHead(),
    update,
    accessChanged() {
      renderHead();
      renderTabs();
      renderBody();
    },
    dispose() {
      disposed = true;
      request?.abort();
      if (syncTimer) lc.clearTimeout(syncTimer);
      stopLogs();
      el.remove();
    },
  };
}

function capitalize(text: string): string {
  return text ? text[0]!.toUpperCase() + text.slice(1) : text;
}
