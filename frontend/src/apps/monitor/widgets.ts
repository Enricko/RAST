// Resource Monitor's desktop widgets: System Health, CPU & Memory, Storage
// and Network (their ids predate `<app id>:<name>` and stay as they were).
//
// Data: one feed shared by every Resource Monitor widget on the desktop uses
// the Resource Monitor's own data path (GET /api/monitor/snapshot +
// /api/monitor/history, then the realtime `monitor` events). The server
// applies the same application policy and container redaction as for the
// Resource Monitor, so a widget never shows more than that window would.
// States come from the data itself:
//   loading     -> no sample yet
//   live        -> samples arriving
//   stale       -> no sample for 3 sampling intervals (>= 15 s)
//   unavailable -> the monitor reported that it cannot sample this host
//   denied      -> the account may not use Resource Monitor (401/403)
//   error       -> the snapshot could not be fetched (with Retry)

import type { ApiClient } from "../../core/api";
import { ApiError } from "../../core/api";
import { h } from "../../core/dom";
import { formatBytes, formatDuration, formatPercent, formatSpeed, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import type { RealtimeStore } from "../../core/realtime";
import type { ComponentHealth, MonitorDisk, MonitorSnapshot } from "../../core/types";
import { sparkline } from "../../core/ui";
import { widgetMessage, widgetMeter, widgetSkeleton, type AppWidgetDefinition, type WidgetContext, type WidgetInstance } from "../../core/widgets";

// ---------------------------------------------------------------------------
// Shared monitor feed
// ---------------------------------------------------------------------------

export type FeedStatus = "idle" | "loading" | "live" | "stale" | "unavailable" | "denied" | "error";

export interface FeedState {
  status: FeedStatus;
  snapshot: MonitorSnapshot | null;
  /** Local time the last sample arrived (0 = never). */
  receivedAt: number;
  reason: string;
  cpu: number[];
  mem: number[];
  rx: number[];
  tx: number[];
}

const SERIES_POINTS = 40;
const STALE_CHECK_MS = 5_000;

function push(series: number[], value: number | undefined): number[] {
  if (typeof value !== "number" || !Number.isFinite(value)) return series;
  const next = [...series, value];
  return next.length > SERIES_POINTS ? next.slice(next.length - SERIES_POINTS) : next;
}

/** `ts → points` series from /api/monitor/history (cpu, mem: `value`; net: rx/tx). */
function historyPoints(payload: unknown): Array<Record<string, number>> {
  const points = (payload as { points?: unknown } | null)?.points;
  return Array.isArray(points) ? (points as Array<Record<string, number>>) : [];
}

/** "8 s", "3 min", "2 h": how long ago the last sample arrived. */
export function sampleAge(receivedAt: number, now = Date.now()): string {
  const seconds = Math.max(0, Math.round((now - receivedAt) / 1000));
  if (seconds < 60) return `${seconds} s`;
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes} min`;
  return `${Math.round(minutes / 60)} h`;
}

export function staleAfterMs(snapshot: MonitorSnapshot | null): number {
  const interval = snapshot?.intervalSecs ?? 5;
  return Math.max(15_000, interval * 3 * 1000);
}

export class MonitorFeed {
  state: FeedState = { status: "idle", snapshot: null, receivedAt: 0, reason: "", cpu: [], mem: [], rx: [], tx: [] };
  private readonly listeners = new Set<() => void>();
  private offs: Array<() => void> = [];
  private timer: number | undefined;
  private running = false;
  private generation = 0;

  constructor(
    private readonly api: ApiClient,
    private readonly realtime: RealtimeStore,
    private readonly allowed: () => boolean,
  ) {}

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  private emit(): void {
    for (const listener of this.listeners) {
      try {
        listener();
      } catch (error) {
        console.error("widget feed listener failed", error);
      }
    }
  }

  private set(patch: Partial<FeedState>): void {
    this.state = { ...this.state, ...patch };
    this.emit();
  }

  get isRunning(): boolean {
    return this.running;
  }

  start(): void {
    if (this.running) return;
    this.running = true;
    this.offs.push(this.realtime.on<MonitorSnapshot>("monitor", (snapshot) => this.accept(snapshot)));
    this.offs.push(this.realtime.onResync(() => void this.refresh(false)));
    this.timer = window.setInterval(() => this.tick(), STALE_CHECK_MS);
    void this.refresh(true);
  }

  stop(): void {
    this.running = false;
    this.generation += 1;
    for (const off of this.offs.splice(0)) off();
    if (this.timer !== undefined) window.clearInterval(this.timer);
    this.timer = undefined;
    this.state = { status: "idle", snapshot: null, receivedAt: 0, reason: "", cpu: [], mem: [], rx: [], tx: [] };
  }

  /** Fetch a fresh snapshot (and the recent history when asked). */
  async refresh(withHistory: boolean): Promise<void> {
    if (!this.running) return;
    const generation = ++this.generation;
    if (!this.allowed()) {
      this.set({ status: "denied", snapshot: null, reason: "Resource Monitor is not available for your account." });
      return;
    }
    if (!this.state.snapshot) this.set({ status: "loading", reason: "" });
    try {
      const [snapshot, cpu, mem, net] = await Promise.all([
        this.api.get<MonitorSnapshot>("/api/monitor/snapshot"),
        withHistory ? this.history("cpu") : Promise.resolve(null),
        withHistory ? this.history("mem") : Promise.resolve(null),
        withHistory ? this.history("net") : Promise.resolve(null),
      ]);
      if (generation !== this.generation || !this.running) return;
      if (cpu) this.state.cpu = cpu.map((point) => point.value ?? 0).slice(-SERIES_POINTS);
      if (mem) this.state.mem = mem.map((point) => point.value ?? 0).slice(-SERIES_POINTS);
      if (net) {
        this.state.rx = net.map((point) => point.rxBytesPerSec ?? 0).slice(-SERIES_POINTS);
        this.state.tx = net.map((point) => point.txBytesPerSec ?? 0).slice(-SERIES_POINTS);
      }
      this.accept(snapshot, { fromHistory: withHistory });
    } catch (error) {
      if (generation !== this.generation || !this.running) return;
      if (error instanceof ApiError && (error.status === 403 || error.status === 401)) {
        this.set({ status: "denied", snapshot: null, reason: "Resource Monitor is not available for your account." });
        return;
      }
      const reason = error instanceof Error ? error.message : String(error);
      // Keep showing the last data (marked stale) rather than blanking it.
      if (this.state.snapshot) this.set({ status: "stale", reason });
      else this.set({ status: "error", reason });
    }
  }

  private async history(metric: "cpu" | "mem" | "net"): Promise<Array<Record<string, number>> | null> {
    try {
      const payload = await this.api.get<unknown>("/api/monitor/history", { metric, points: String(SERIES_POINTS) });
      if ((payload as { available?: boolean } | null)?.available === false) return null;
      return historyPoints(payload);
    } catch {
      return null; // history is optional; live samples still fill the charts
    }
  }

  private accept(snapshot: MonitorSnapshot, options: { fromHistory?: boolean } = {}): void {
    if (!this.running || !snapshot) return;
    if (!this.allowed()) {
      this.set({ status: "denied", snapshot: null, reason: "Resource Monitor is not available for your account." });
      return;
    }
    const host = snapshot.host;
    const next: Partial<FeedState> = { snapshot, receivedAt: Date.now() };
    if (snapshot.unavailable) {
      next.status = "unavailable";
      next.reason = snapshot.reason || "The monitor could not sample this host.";
    } else {
      next.status = "live";
      next.reason = "";
      // The history already ends with (about) this sample.
      if (!options.fromHistory || this.state.cpu.length === 0) {
        next.cpu = push(this.state.cpu, host?.cpuPercent);
        next.mem = push(this.state.mem, host && host.memoryTotal > 0 ? (host.memoryUsed / host.memoryTotal) * 100 : undefined);
        next.rx = push(this.state.rx, snapshot.network?.rxBytesPerSec);
        next.tx = push(this.state.tx, snapshot.network?.txBytesPerSec);
      }
    }
    this.set(next);
  }

  private tick(): void {
    if (!this.running) return;
    const { status, receivedAt, snapshot } = this.state;
    if (status === "live" && receivedAt > 0 && Date.now() - receivedAt > staleAfterMs(snapshot)) {
      this.set({ status: "stale", reason: "" });
      return;
    }
    // Refresh "updated … ago" labels.
    this.emit();
  }
}


// ---------------------------------------------------------------------------
// Widget bodies
// ---------------------------------------------------------------------------

function statusDot(status: ComponentHealth["status"]): HTMLElement {
  return h("span", { class: `widget-dot is-${status}`, ariaHidden: true });
}

function componentLabel(status: ComponentHealth["status"]): string {
  if (status === "ok") return "OK";
  if (status === "warning") return "Warning";
  if (status === "error") return "Error";
  return "Off";
}

function renderHealth(snapshot: MonitorSnapshot): Node[] {
  const components = snapshot.components ?? [];
  const attention = components.filter((item) => item.status === "warning" || item.status === "error");
  const summary =
    components.length === 0
      ? "No components reported"
      : attention.length === 0
        ? "All components OK"
        : `${attention.length} need${attention.length === 1 ? "s" : ""} attention`;
  return [
    h(
      "div",
      { class: "widget-row widget-row-split" },
      h("span", { class: "widget-strong" }, summary),
      h("span", { class: "widget-muted" }, `Up ${formatDuration(snapshot.host?.uptimeSecs ?? 0)}`),
    ),
    h(
      "ul",
      { class: "widget-list" },
      ...components.map((component) =>
        h(
          "li",
          { class: "widget-list-item", ...(component.detail ? { title: component.detail } : {}) },
          statusDot(component.status),
          h("span", { class: "widget-list-name" }, component.name),
          h("span", { class: `widget-list-value is-${component.status}` }, componentLabel(component.status)),
        ),
      ),
    ),
  ];
}

function renderCpuMemory(snapshot: MonitorSnapshot, state: FeedState): Node[] {
  const host = snapshot.host;
  const memPercent = host && host.memoryTotal > 0 ? (host.memoryUsed / host.memoryTotal) * 100 : 0;
  const load = host?.loadAvg?.[0];
  return [
    h(
      "div",
      { class: "widget-metric" },
      h(
        "div",
        { class: "widget-metric-head" },
        h("span", { class: "widget-muted" }, "CPU"),
        h("span", { class: "widget-value" }, formatPercent(host?.cpuPercent ?? 0)),
      ),
      sparkline(state.cpu, { width: 220, height: 30 }),
      h(
        "div",
        { class: "widget-muted widget-small" },
        `${host?.cpuCores ?? "?"} cores${typeof load === "number" ? ` · load ${load.toFixed(2)}` : ""}`,
      ),
    ),
    h(
      "div",
      { class: "widget-metric" },
      h(
        "div",
        { class: "widget-metric-head" },
        h("span", { class: "widget-muted" }, "Memory"),
        h("span", { class: "widget-value" }, formatPercent(memPercent)),
      ),
      sparkline(state.mem, { width: 220, height: 30, color: "var(--chart-2)" }),
      h("div", { class: "widget-muted widget-small" }, `${formatBytes(host?.memoryUsed ?? 0)} of ${formatBytes(host?.memoryTotal ?? 0)}`),
    ),
  ];
}

const MAX_DISKS = 3;

function renderStorage(snapshot: MonitorSnapshot): Node[] {
  const disks = [...(snapshot.disks ?? [])]
    .filter((disk) => disk.totalBytes > 0)
    .sort((a, b) => b.totalBytes - a.totalBytes);
  if (disks.length === 0) return [h("div", { class: "widget-muted" }, "No disks reported")];
  const rows = disks.slice(0, MAX_DISKS).map((disk: MonitorDisk) => {
    const percent = (disk.usedBytes / disk.totalBytes) * 100;
    const free = Math.max(0, disk.totalBytes - disk.usedBytes);
    return h(
      "div",
      { class: "widget-disk" },
      h(
        "div",
        { class: "widget-row widget-row-split" },
        h("span", { class: "widget-strong widget-ellipsis", title: disk.mount }, disk.mount),
        h("span", { class: "widget-muted" }, formatPercent(percent)),
      ),
      widgetMeter(percent, `${disk.mount} used`),
      h("div", { class: "widget-muted widget-small" }, `${formatBytes(free)} free of ${formatBytes(disk.totalBytes)}`),
    );
  });
  if (disks.length > MAX_DISKS) {
    rows.push(h("div", { class: "widget-muted widget-small" }, `+${disks.length - MAX_DISKS} more in Resource Monitor`));
  }
  return rows;
}

function renderNetwork(snapshot: MonitorSnapshot, state: FeedState): Node[] {
  const net = snapshot.network;
  const line = (label: string, icon: string, rate: number | undefined, series: number[], color: string): HTMLElement =>
    h(
      "div",
      { class: "widget-metric" },
      h(
        "div",
        { class: "widget-metric-head" },
        h("span", { class: "widget-muted widget-icon-label" }, iconSvg(icon, 13), label),
        h("span", { class: "widget-value" }, formatSpeed(rate ?? 0)),
      ),
      sparkline(series, { width: 220, height: 26, color }),
    );
  return [
    line("Receive", "arrowDown", net?.rxBytesPerSec, state.rx, "var(--accent)"),
    line("Transmit", "arrowUp", net?.txBytesPerSec, state.tx, "var(--chart-3)"),
    h("div", { class: "widget-muted widget-small" }, `Total ↓ ${formatBytes(net?.rxTotal ?? 0)} · ↑ ${formatBytes(net?.txTotal ?? 0)}`),
  ];
}


type MonitorWidgetId = "health" | "cpu-memory" | "storage" | "network";

function renderBody(id: MonitorWidgetId, state: FeedState): Node[] {
  const snapshot = state.snapshot;
  if (!snapshot) return [];
  if (id === "health") return renderHealth(snapshot);
  if (id === "cpu-memory") return renderCpuMemory(snapshot, state);
  if (id === "storage") return renderStorage(snapshot);
  return renderNetwork(snapshot, state);
}

// ---------------------------------------------------------------------------
// One feed for every Resource Monitor widget on the desktop
// ---------------------------------------------------------------------------

let shared: { feed: MonitorFeed; api: ApiClient; users: number } | null = null;

function acquireFeed(api: ApiClient, realtime: RealtimeStore): MonitorFeed {
  if (!shared || shared.api !== api) {
    shared?.feed.stop();
    // A widget shows only while the account may open Resource Monitor; a
    // 401/403 from the server still shows "No access".
    shared = { feed: new MonitorFeed(api, realtime, () => true), api, users: 0 };
  }
  shared.users += 1;
  if (!shared.feed.isRunning) shared.feed.start();
  return shared.feed;
}

function releaseFeed(feed: MonitorFeed): void {
  if (!shared || shared.feed !== feed) return;
  shared.users -= 1;
  if (shared.users <= 0) {
    shared.feed.stop();
    shared = null;
  }
}

/** Show the feed's state in one widget. */
export function renderMonitorWidget(id: MonitorWidgetId, state: FeedState, ctx: Pick<WidgetContext, "body" | "setStatus" | "setFooter">, retry: () => void): void {
  const status = state.status;
  ctx.setStatus(status === "idle" ? "loading" : status);
  let body: Node[];
  let foot = "";
  if (status === "idle" || status === "loading" || (status === "live" && !state.snapshot)) {
    body = widgetSkeleton();
    foot = "Loading live data…";
  } else if (status === "denied") {
    body = [widgetMessage("lock", state.reason)];
    foot = "Remove it, or ask an administrator for access.";
  } else if (status === "unavailable") {
    body = [widgetMessage("warning", state.reason)];
    foot = state.receivedAt ? `Reported ${relativeTime(state.receivedAt)}` : "";
  } else if (status === "error") {
    body = [
      widgetMessage("warning", `Could not load monitoring data: ${state.reason}`),
      h("button", { class: "btn btn-sm", type: "button", onClick: () => retry() }, iconSvg("refresh", 13), "Retry"),
    ];
  } else {
    body = renderBody(id, state);
    foot =
      status === "stale"
        ? state.reason
          ? `No new data for ${sampleAge(state.receivedAt)}: ${state.reason}`
          : `No new data for ${sampleAge(state.receivedAt)}. Waiting for the live connection…`
        : `Updated ${relativeTime(state.receivedAt)}`;
  }
  ctx.body.replaceChildren(...body);
  ctx.setFooter(foot);
}

function monitorWidget(id: MonitorWidgetId, title: string, description: string, icon: string, starter: boolean): AppWidgetDefinition {
  return {
    id,
    title,
    description,
    icon,
    ...(starter ? { starter: true } : {}),
    mount(ctx): WidgetInstance {
      const feed = acquireFeed(ctx.api, ctx.realtime);
      const draw = (): void => renderMonitorWidget(id, feed.state, ctx, () => void feed.refresh(true));
      const off = feed.subscribe(draw);
      draw();
      return {
        destroy() {
          off();
          releaseFeed(feed);
        },
      };
    },
  };
}

export const MONITOR_WIDGETS: AppWidgetDefinition[] = [
  monitorWidget("health", "System Health", "Component status and uptime", "activity", true),
  monitorWidget("cpu-memory", "CPU & Memory", "Current usage and recent history", "cpu", true),
  monitorWidget("storage", "Storage", "Used and available capacity", "disk", false),
  monitorWidget("network", "Network", "Current receive and transmit rates", "network", false),
];
