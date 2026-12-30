// Resource Monitor: live host/container metrics from SSE `monitor` events with
// an HTTP snapshot fallback. A sidebar picks a page (Overview, CPU, Memory,
// Storage, Network, Processes, Containers, GPUs, Health); chart pages show
// the last hour live or the saved 24-hour, 7-day and 30-day history.
// OWNER: teammate `frontend-apps`.

import "./monitor.css";
import type { AppContext } from "../../core/app";
import { clear, h } from "../../core/dom";
import { formatBytes, formatDuration, formatPercent, formatSpeed, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import type {
  ComponentHealth,
  ContainerMetric,
  MonitorDisk,
  MonitorSnapshot,
  Permissions,
} from "../../core/types";
import { askAi, canAskAi } from "../../core/ask-ai";
import { sparkline } from "../../core/ui";
import { debounceTask, getRealtime, type RealtimeStore } from "../../core/realtime";
import { AppLifecycle, isAbortError } from "../../components/lifecycle";
import { createLiveIndicator, type LiveIndicator } from "../../components/live";
import { banner, renderLoadFailure } from "../../components/states";
import { gpuAiLine, gpuCardView, gpuSeriesValue, parseGpuHistory, parseGpus } from "./gpu";
import { LineChart, ringGauge, type ChartSeries } from "./chart";
import { ProgramsPage, ProgramsReader, type ProgramUse } from "./programs";
import { UptimeMonitorView } from "./uptime";
import {
  CHART_POINTS,
  RANGES,
  appendLive,
  attentionItems,
  containerLimit,
  field,
  formatMhz,
  level,
  loadText,
  mainVolume,
  memorySegments,
  parseHistory,
  percentOf,
  rangeSpan,
  ratio,
  sortProcesses,
  type ChartData,
  type ProcessSort,
  type RangeId,
} from "./model";

const GPU_POINTS = 60;
const MIN_RENDER_GAP_MS = 1000;
/** Saved ranges are re-read this often while a chart shows them. */
const SAVED_REFRESH_MS = 60_000;

/** `docker.changed` payload (docs/REALTIME.md). */
interface DockerChangedEvent {
  enabled?: boolean;
  available?: boolean;
}

type PageId = "overview" | "cpu" | "memory" | "storage" | "network" | "programs" | "containers" | "gpus" | "health" | "uptime";
type Metric = "cpu" | "mem" | "net" | "io";

const PAGES: ReadonlyArray<{ id: PageId; label: string; icon: string; charts: boolean }> = [
  { id: "overview", label: "Overview", icon: "gauge", charts: true },
  { id: "cpu", label: "CPU", icon: "cpu", charts: true },
  { id: "memory", label: "Memory", icon: "memory", charts: true },
  { id: "storage", label: "Storage", icon: "disk", charts: true },
  { id: "network", label: "Network", icon: "network", charts: true },
  { id: "programs", label: "Programs", icon: "list", charts: false },
  { id: "containers", label: "Containers", icon: "docker", charts: false },
  { id: "gpus", label: "GPUs", icon: "gpu", charts: false },
  { id: "health", label: "Health", icon: "activity", charts: false },
  { id: "uptime", label: "Uptime & Alerts", icon: "bell", charts: false },
];

/** A page by its name; `processes` is what Programs was called before. */
function pageOf(params: unknown): PageId | null {
  const wanted = params && typeof params === "object" ? (params as { page?: unknown }).page : undefined;
  if (wanted === "processes") return "programs";
  return PAGES.find((p) => p.id === wanted)?.id ?? null;
}

/** How each metric's history is read into chart series. */
const METRIC_FIELDS: Record<Metric, Record<string, (point: Record<string, unknown>) => number>> = {
  cpu: { cpu: field("value"), max: (p) => Number(p.max ?? p.value) },
  mem: { mem: field("value"), swap: ratio("swapUsedBytes", "swapTotalBytes") },
  net: { rx: field("rxBytesPerSec"), tx: field("txBytesPerSec") },
  io: { read: field("readBytesPerSec"), write: field("writeBytesPerSec") },
};

const pct = (v: number) => `${Math.round(v)}%`;
const speed = (v: number) => formatSpeed(v);

interface PageChart {
  metric: Metric;
  chart: LineChart;
}

class MonitorApp {
  private readonly ctx: AppContext;
  private readonly lc: AppLifecycle;
  private readonly bannerHost: HTMLElement;
  private readonly navHost: HTMLElement;
  private readonly pageHead: HTMLElement;
  private readonly pageBody: HTMLElement;
  private readonly ticker: HTMLElement;
  private readonly staleBadge: HTMLElement;
  private readonly pauseButton: HTMLButtonElement;
  private readonly realtime: RealtimeStore;
  private readonly liveIndicator: LiveIndicator;
  private readonly syncSnapshot: { run: () => void; cancel: () => void };
  private readonly accessCheck: { run: () => void; cancel: () => void };
  private localPermissions: Permissions | null = null;
  private denied = false;
  private lastAccessSignature = "";
  private lastPermissionsRef: unknown = undefined;

  private lastGood: MonitorSnapshot | null = null;
  private latestReceivedAt = 0;
  private unavailableReasonText = "";
  private fatalError: unknown = null;
  private paused = false;
  /** Paused or going on: the same on every page of the account. */
  private pauseTold: (() => void) | undefined;
  private layoutBuilt = false;
  private lastRenderAt = 0;
  private renderTimer = 0;
  private unsubMonitor: (() => void) | null = null;
  private monitorController: AbortController | null = null;
  private fallbackContainers: ContainerMetric[] | null = null;
  private fallbackComponents: ComponentHealth[] | null = null;
  private fallbackFetched = false;
  private containersRestricted = false;
  private disposed = false;

  private page: PageId = "overview";
  private range: RangeId = "1h";
  private processSort: ProcessSort = "cpu";
  private processDescending = true;
  /** History per metric for the current range. */
  private readonly history: Record<Metric, ChartData> = {
    cpu: parseHistory(null, METRIC_FIELDS.cpu),
    mem: parseHistory(null, METRIC_FIELDS.mem),
    net: parseHistory(null, METRIC_FIELDS.net),
    io: parseHistory(null, METRIC_FIELDS.io),
  };
  private historyLoadedAt = 0;
  private historyRequest = 0;
  private charts: PageChart[] = [];
  /** The page's live parts, refreshed on every render. */
  private pageLive: HTMLElement | null = null;
  private uptimeView: UptimeMonitorView | null = null;
  /** What each program uses, for administrators. */
  private readonly programs: ProgramsReader;
  private programsPage: ProgramsPage | null = null;
  private readonly gpuSeries = new Map<string, number[]>();

  constructor(ctx: AppContext) {
    this.ctx = ctx;
    this.lc = new AppLifecycle(ctx);
    this.realtime = getRealtime(ctx.events);
    this.liveIndicator = createLiveIndicator(this.realtime, this.lc);
    this.syncSnapshot = debounceTask(() => void this.refreshSnapshot(), 250);
    this.lc.add(() => this.syncSnapshot.cancel());
    this.programs = new ProgramsReader(
      ctx,
      () =>
        !this.disposed &&
        !this.paused &&
        !this.denied &&
        ctx.store.isAdmin() &&
        (this.page === "overview" || this.page === "programs") &&
        document.visibilityState === "visible" &&
        !ctx.window.isMinimized(),
      () => {
        if (this.disposed) return;
        this.programsPage?.render();
        this.scheduleRender();
      },
    );

    this.ticker = h("span", { class: "mon-ticker small muted", role: "status", ariaLive: "polite" }, "Waiting for first sample…");
    this.staleBadge = h("span", { class: "badge mon-stale hidden" }, "stale");
    this.pauseButton = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, iconSvg("pause", 13), document.createTextNode("Pause"));
    this.pauseButton.addEventListener("click", () => this.togglePause());
    const ask = h(
      "button",
      { class: "btn btn-ghost btn-sm", type: "button", title: "Ask RAST AI about the server's load" },
      iconSvg("sparkle", 13),
      document.createTextNode("Ask AI"),
    );
    ask.addEventListener("click", () => askAi(ctx, this.describeForAi()));
    if (!canAskAi(ctx)) ask.classList.add("hidden");
    const toolbar = h(
      "div",
      { class: "app-toolbar mon-toolbar", role: "toolbar", ariaLabel: "Monitor controls" },
      this.pauseButton,
      this.liveIndicator.el,
      h("div", { class: "app-toolbar-spacer" }),
      this.staleBadge,
      this.ticker,
      ask,
    );

    this.bannerHost = h("div", { class: "mon-banners" });
    this.navHost = h("nav", { class: "mon-nav", ariaLabel: "Resource Monitor pages" });
    this.pageHead = h("div", { class: "mon-page-head" });
    this.pageBody = h("div", { class: "mon-page-body" });
    const shell = h(
      "div",
      { class: "mon-shell" },
      this.navHost,
      h("div", { class: "app-content mon-content" }, this.bannerHost, this.pageHead, this.pageBody),
    );

    ctx.root.classList.add("monitor-app");
    ctx.root.append(toolbar, shell);

    this.lc.add(() => {
      this.disposed = true;
      this.uptimeView?.dispose();
      this.uptimeView = null;
      this.unsubMonitor?.();
      this.unsubMonitor = null;
      this.monitorController?.abort();
    });
    this.accessCheck = debounceTask(() => void this.onAccessChanged(), 150);
    this.lastAccessSignature = `${this.ctx.store.get().user?.id ?? 0}|${this.ctx.store.get().user?.role ?? ""}`;
    this.lastPermissionsRef = this.ctx.store.get().permissions ?? null;
    this.lc.add(() => this.accessCheck.cancel());
    this.lc.add(
      this.ctx.store.subscribe(() => {
        const state = this.ctx.store.get() as unknown as {
          permissions?: unknown;
          user?: { id?: number; role?: string } | null;
        };
        const permissionsRef = state.permissions ?? null;
        const signature = `${state.user?.id ?? 0}|${state.user?.role ?? ""}`;
        if (permissionsRef === this.lastPermissionsRef && signature === this.lastAccessSignature) return;
        this.lastPermissionsRef = permissionsRef;
        this.lastAccessSignature = signature;
        this.accessCheck.run();
      }),
    );
    this.lc.add(this.realtime.on("access.changed", () => this.accessCheck.run()));
  }

  // ----------------------------------------------------------- access policy

  private readGrant(): { allowed: boolean; readOnly: boolean } {
    const state = this.ctx.store.get() as unknown as { permissions?: Permissions | null };
    const grant = state.permissions?.apps?.monitor ?? this.localPermissions?.apps?.monitor;
    if (grant) return { allowed: Boolean(grant.allowed), readOnly: Boolean(grant.readOnly) };
    // Resource Monitor is available to every authenticated user by default.
    return { allowed: true, readOnly: false };
  }

  private async onAccessChanged(): Promise<void> {
    if (this.disposed) return;
    const state = this.ctx.store.get() as unknown as { permissions?: Permissions | null };
    if (!state.permissions) {
      try {
        const me = await this.ctx.api.get<{ permissions?: Permissions }>("/api/auth/me");
        this.localPermissions = me.permissions ?? null;
      } catch {
        this.localPermissions = null;
      }
    }
    if (this.disposed) return;
    const grant = this.readGrant();
    if (!grant.allowed) {
      this.denied = true;
      this.renderDenied();
      return;
    }
    if (this.denied) {
      this.denied = false;
      this.paused = false;
      this.layoutBuilt = false;
      this.buildLayout();
    }
    // Still allowed: refetch the snapshot/history for the new access scope.
    void this.refreshSnapshot();
    void this.loadHistory();
    this.scheduleRender();
  }

  private renderDenied(): void {
    this.paused = true;
    clear(this.pageHead);
    clear(this.pageBody);
    clear(this.navHost);
    this.navHost.dataset.signature = "";
    this.charts = [];
    this.pageLive = null;
    const close = h("button", { class: "btn btn-ghost", type: "button" }, "Close window");
    close.addEventListener("click", () => this.ctx.window.close());
    this.pageBody.appendChild(
      h(
        "div",
        { class: "app-access-state", role: "alert" },
        h("div", { class: "app-access-title" }, "Resource Monitor access changed"),
        h(
          "div",
          { class: "app-access-detail" },
          "Your access to Resource Monitor was revoked by a group policy change. Ask an administrator if you need access again.",
        ),
        close,
      ),
    );
    this.ticker.textContent = "Access changed";
    this.staleBadge.classList.add("hidden");
    this.layoutBuilt = false;
  }

  async start(): Promise<void> {
    this.ctx.setTitle("Resource Monitor");
    this.page = pageOf(this.ctx.params) ?? this.page;
    if (!this.ctx.store.get().permissions) {
      try {
        const me = await this.ctx.api.get<{ permissions?: Permissions }>("/api/auth/me");
        if (me.permissions) this.localPermissions = me.permissions;
      } catch {
        /* fall back to the default (monitor allowed) */
      }
    }
    if (!this.readGrant().allowed) {
      this.denied = true;
      this.renderDenied();
      return;
    }
    this.subscribe();
    this.ctx.onReopen?.((raw) => {
      const next = pageOf(raw);
      if (next) this.go(next);
    });
    this.pauseTold = this.ctx.look?.("paused", {
      read: () => this.paused,
      show: (paused) => {
        if (typeof paused === "boolean" && paused !== this.paused) this.togglePause();
      },
    });
    this.ctx.onPlace((raw) => this.go(pageOf(raw) ?? "overview"));
    this.lc.setInterval(() => this.tick(), 1000);
    await this.refreshSnapshot();
    this.buildLayout();
    void this.loadHistory();
    void this.loadGpuHistory();
    void this.loadFallbackData();
  }

  // ------------------------------------------------------------- data flow

  private subscribe(): void {
    this.unsubMonitor?.();
    this.unsubMonitor = this.realtime.on<MonitorSnapshot>("monitor", (snapshot) => {
      if (this.paused || this.disposed) return;
      this.onSample(snapshot);
    });
    this.lc.add(
      this.realtime.on<DockerChangedEvent>("docker.changed", (data) => {
        if (this.disposed || !data || typeof data !== "object") return;
        if (!this.paused) this.syncSnapshot.run();
      }),
    );
    this.lc.add(
      this.realtime.onResync(() => {
        if (this.disposed || this.paused) return;
        void this.refreshSnapshot();
        void this.loadHistory();
      }),
    );
  }

  private onSample(raw: unknown): void {
    if (!raw || typeof raw !== "object") return;
    const snapshot = raw as MonitorSnapshot;
    this.latestReceivedAt = Date.now();
    if (snapshot.host) {
      const fresh = !this.lastGood || snapshot.ts !== this.lastGood.ts;
      this.lastGood = snapshot;
      this.containersRestricted = snapshot.containersRestricted === true;
      this.unavailableReasonText = snapshot.unavailable ? snapshot.reason ?? "" : "";
      this.fatalError = null;
      if (fresh) this.recordLive(snapshot);
    } else if (snapshot.unavailable) {
      this.unavailableReasonText = snapshot.reason || "The monitor could not sample this host.";
    }
    this.scheduleRender();
  }

  /** Feed a new sample into the 1-hour charts and the GPU sparklines. */
  private recordLive(snapshot: MonitorSnapshot): void {
    const host = snapshot.host;
    const ts = snapshot.ts > 0 ? snapshot.ts : Date.now();
    for (const gpu of parseGpus(snapshot.gpus)) {
      const series = this.gpuSeries.get(gpu.id) ?? [];
      series.push(gpuSeriesValue(gpu));
      while (series.length > GPU_POINTS) series.shift();
      this.gpuSeries.set(gpu.id, series);
    }
    if (!host || this.range !== "1h") return;
    const span = rangeSpan("1h");
    appendLive(this.history.cpu, ts, { cpu: host.cpuPercent, max: host.cpuPercent }, span);
    appendLive(
      this.history.mem,
      ts,
      { mem: percentOf(host.memoryUsed, host.memoryTotal), swap: percentOf(host.swapUsed, host.swapTotal) },
      span,
    );
    appendLive(
      this.history.net,
      ts,
      { rx: snapshot.network?.rxBytesPerSec ?? 0, tx: snapshot.network?.txBytesPerSec ?? 0 },
      span,
    );
    const io = snapshot.diskIo ?? [];
    appendLive(
      this.history.io,
      ts,
      {
        read: io.reduce((sum, d) => sum + (d.readBytesPerSec || 0), 0),
        write: io.reduce((sum, d) => sum + (d.writeBytesPerSec || 0), 0),
      },
      span,
    );
  }

  private async refreshSnapshot(): Promise<void> {
    this.monitorController?.abort();
    this.monitorController = this.lc.trackController(new AbortController());
    const request = this.monitorController;
    try {
      const snapshot = await this.ctx.api.get<MonitorSnapshot>("/api/monitor/snapshot", undefined, {
        signal: request.signal,
      });
      if (request.signal.aborted || this.disposed) return;
      this.fatalError = null;
      this.onSample(snapshot);
    } catch (error) {
      if (isAbortError(error) || request.signal.aborted || this.disposed) return;
      if (!this.lastGood) {
        this.fatalError = error;
        this.renderFatal();
      } else {
        this.unavailableReasonText = `Sampling failed: ${error instanceof Error ? error.message : String(error)}`;
        this.renderBanners();
      }
    } finally {
      this.lc.releaseController(request);
    }
  }

  /** Every metric's history for the chosen range. Older responses are dropped. */
  private async loadHistory(): Promise<void> {
    const request = ++this.historyRequest;
    const range = this.range;
    const metrics: Metric[] = ["cpu", "mem", "net", "io"];
    const results = await Promise.all(
      metrics.map(async (metric) => {
        try {
          const payload = await this.ctx.api.get<unknown>("/api/monitor/history", {
            metric,
            range,
            points: CHART_POINTS,
          });
          return parseHistory(payload, METRIC_FIELDS[metric]);
        } catch {
          // History is an enhancement; the live series still fills in.
          return null;
        }
      }),
    );
    if (this.disposed || request !== this.historyRequest) return;
    metrics.forEach((metric, i) => {
      const data = results[i];
      if (data) this.history[metric] = data;
    });
    this.historyLoadedAt = Date.now();
    this.updateCharts();
  }

  /** `metric=gpu` seeds each GPU card's load sparkline. */
  private async loadGpuHistory(): Promise<void> {
    try {
      const payload = await this.ctx.api.get<unknown>("/api/monitor/history", { metric: "gpu", points: GPU_POINTS });
      if (this.disposed) return;
      for (const [id, values] of Object.entries(parseGpuHistory(payload, GPU_POINTS))) {
        if (values.length === 0) continue;
        const live = this.gpuSeries.get(id) ?? [];
        this.gpuSeries.set(id, [...values, ...live].slice(-GPU_POINTS));
      }
      this.scheduleRender();
    } catch {
      // History is an enhancement; the live series still renders without it.
    }
  }

  private async loadFallbackData(): Promise<void> {
    if (this.fallbackFetched || this.disposed) return;
    this.fallbackFetched = true;
    const snapshot = this.lastGood;
    if (!snapshot?.containers) {
      try {
        const payload = await this.ctx.api.get<
          { containers?: ContainerMetric[]; containersRestricted?: boolean } | ContainerMetric[]
        >("/api/monitor/containers");
        if (this.disposed) return;
        if (Array.isArray(payload)) this.fallbackContainers = payload;
        else if (payload && typeof payload === "object") {
          if (payload.containersRestricted === true) this.containersRestricted = true;
          if (Array.isArray(payload.containers)) this.fallbackContainers = payload.containers;
        }
      } catch {
        this.fallbackContainers = [];
      }
    }
    if (!snapshot?.components) {
      try {
        const payload = await this.ctx.api.get<{ components?: ComponentHealth[] } | ComponentHealth[]>(
          "/api/system/components",
        );
        if (this.disposed) return;
        if (Array.isArray(payload)) this.fallbackComponents = payload;
        else if (Array.isArray(payload?.components)) this.fallbackComponents = payload.components;
      } catch {
        this.fallbackComponents = [];
      }
    }
    this.scheduleRender();
  }

  // --------------------------------------------------------------- timers

  private tick(): void {
    if (this.disposed) return;
    this.renderTicker();
    if (this.paused) return;
    void this.programs.look();
    if (!this.layoutBuilt && this.lastGood) this.buildLayout();
    if (this.range !== "1h" && this.charts.length > 0 && Date.now() - this.historyLoadedAt > SAVED_REFRESH_MS) {
      this.historyLoadedAt = Date.now();
      void this.loadHistory();
    }
  }

  private isStale(): boolean {
    if (this.paused) return false;
    if (this.latestReceivedAt === 0) return true;
    const interval = this.lastGood?.intervalSecs ?? 5;
    const staleAfter = Math.max(15000, interval * 3 * 1000);
    return Date.now() - this.latestReceivedAt > staleAfter;
  }

  /** The latest sample in words, for "Ask AI". */
  private describeForAi(): string {
    const snap = this.lastGood;
    const lines: string[] = [];
    if (snap?.host) {
      const host = snap.host;
      lines.push(
        `CPU: ${formatPercent(host.cpuPercent, 1)} of ${host.cpuCores} core(s)${host.cpuModel ? ` (${host.cpuModel})` : ""}, load ${loadText(host.loadAvg)}`,
        `Memory: ${formatBytes(host.memoryUsed)} of ${formatBytes(host.memoryTotal)}; swap ${formatBytes(host.swapUsed)} of ${formatBytes(host.swapTotal)}`,
        `Up ${formatDuration(host.uptimeSecs)}`,
      );
    }
    for (const disk of snap?.disks ?? []) {
      lines.push(`Disk ${disk.mount}: ${formatBytes(disk.usedBytes)} of ${formatBytes(disk.totalBytes)} used`);
    }
    for (const io of snap?.diskIo ?? []) {
      lines.push(
        `Device ${io.device}: read ${formatSpeed(io.readBytesPerSec)}, write ${formatSpeed(io.writeBytesPerSec)}, busy ${Math.round(io.busyPercent)}%`,
      );
    }
    if (snap?.network) {
      lines.push(`Network: ${formatSpeed(snap.network.rxBytesPerSec)} in, ${formatSpeed(snap.network.txBytesPerSec)} out`);
    }
    for (const t of snap?.temperatures ?? []) lines.push(`Temperature ${t.label}: ${Math.round(t.celsius)} °C`);
    for (const p of this.programs.items.slice(0, 12)) {
      lines.push(`Program ${p.label} (${p.sort} ${p.name}): CPU ${formatPercent(p.cpuPercent, 1)}, memory ${formatBytes(p.memoryBytes)}, disk ${formatSpeed(p.readBytesPerSec + p.writeBytesPerSec)}`);
    }
    for (const p of this.programs.items.length ? [] : (snap?.processes ?? []).slice(0, 5)) {
      lines.push(`Process ${p.name}: CPU ${formatPercent(p.cpuPercent, 1)}, memory ${formatBytes(p.memoryBytes)}`);
    }
    for (const g of parseGpus(snap?.gpus)) lines.push(gpuAiLine(g));
    const busy = [...(snap?.containers ?? [])].sort((a, b) => b.cpuPercent - a.cpuPercent).slice(0, 8);
    for (const c of busy) {
      lines.push(`Container ${c.name}: CPU ${formatPercent(c.cpuPercent, 1)}, memory ${formatBytes(c.memoryBytes)}`);
    }
    for (const c of snap?.components ?? []) {
      if (c.status !== "ok") lines.push(`Component ${c.name}: ${c.status}${c.detail ? ` (${c.detail})` : ""}`);
    }
    const reading = lines.length ? `Resource Monitor shows now:\n${lines.map((l) => `- ${l}`).join("\n")}\n\n` : "";
    return `About my RAST server's resources. ${reading}`;
  }

  private togglePause(): void {
    this.paused = !this.paused;
    clear(this.pauseButton);
    this.pauseButton.appendChild(iconSvg(this.paused ? "play" : "pause", 13));
    this.pauseButton.appendChild(document.createTextNode(this.paused ? "Resume" : "Pause"));
    this.staleBadge.classList.add("hidden");
    if (this.paused) {
      this.ticker.textContent = "Updates paused";
    } else {
      void this.refreshSnapshot();
      void this.loadHistory();
      this.scheduleRender();
    }
    this.renderBanners();
    this.pauseTold?.();
  }

  // ------------------------------------------------------------- navigation

  private visiblePages(): typeof PAGES {
    const snap = this.lastGood;
    return PAGES.filter((p) => {
      // What each program uses, or the processes where that is not counted.
      if (p.id === "programs") return snap?.processesRestricted !== true && (this.programs.available !== false || (snap?.processes?.length ?? 0) > 0);
      if (p.id === "gpus") return parseGpus(snap?.gpus).length > 0;
      return true;
    });
  }

  private renderNav(): void {
    const pages = this.visiblePages();
    const signature = `${pages.map((p) => p.id).join(",")}|${this.page}`;
    if (this.navHost.dataset.signature === signature) return;
    this.navHost.dataset.signature = signature;
    clear(this.navHost);
    for (const page of pages) {
      const button = h(
        "button",
        { class: `mon-nav-item${page.id === this.page ? " is-active" : ""}`, type: "button" },
        h("span", { class: `mon-nav-icon is-${page.id}` }, iconSvg(page.icon, 15)),
        h("span", { class: "mon-nav-label" }, page.label),
      );
      if (page.id === this.page) button.setAttribute("aria-current", "page");
      button.addEventListener("click", () => this.go(page.id));
      this.navHost.appendChild(button);
      // On a narrow window the pages are a strip that scrolls.
      if (page.id === this.page) this.lc.frame(() => (this.navHost.scrollLeft = button.offsetLeft - (this.navHost.clientWidth - button.offsetWidth) / 2));
    }
  }

  private go(page: PageId): void {
    if (page === this.page) return;
    this.page = page;
    this.ctx.saveState(page === "overview" ? null : { page });
    this.buildPage();
    this.renderNav();
    void this.programs.look(true);
    if (this.lastGood?.host) this.renderPageLive(this.lastGood);
    this.pageBody.parentElement?.scrollTo?.({ top: 0 });
  }

  private setRange(range: RangeId): void {
    if (range === this.range) return;
    this.range = range;
    for (const metric of Object.keys(this.history) as Metric[]) {
      this.history[metric] = parseHistory(null, METRIC_FIELDS[metric]);
    }
    // The CPU page shows a peak line only for saved ranges, so rebuild it.
    this.buildPage();
    void this.loadHistory();
  }

  // ------------------------------------------------------------- rendering

  private scheduleRender(): void {
    if (this.paused || this.disposed) return;
    if (this.renderTimer) return;
    const wait = Math.max(0, MIN_RENDER_GAP_MS - (Date.now() - this.lastRenderAt));
    this.renderTimer = this.lc.setTimeout(() => {
      this.renderTimer = 0;
      this.lc.frame(() => {
        this.lastRenderAt = Date.now();
        this.renderNow();
      });
    }, wait);
  }

  private renderNow(): void {
    if (this.disposed || this.paused || this.denied) return;
    if (!this.layoutBuilt) {
      if (this.lastGood) this.buildLayout();
      else return;
    }
    const snapshot = this.lastGood;
    if (!snapshot?.host) {
      this.renderTicker();
      return;
    }
    this.renderBanners();
    // A page that went away (no GPUs any more, access changed): back to the overview.
    if (!this.visiblePages().some((p) => p.id === this.page)) {
      this.page = "overview";
      this.buildPage();
    }
    this.renderNav();
    this.renderPageLive(snapshot);
    if (this.range === "1h") this.updateCharts();
    this.renderTicker();
  }

  private renderFatal(): void {
    clear(this.pageHead);
    clear(this.pageBody);
    if (!this.fatalError) return;
    renderLoadFailure(this.pageBody, this.fatalError, {
      title: "Resource monitor unavailable",
      retry: () => {
        this.fatalError = null;
        void this.refreshSnapshot();
      },
    });
    this.layoutBuilt = false;
    this.charts = [];
    this.pageLive = null;
    this.renderTicker();
  }

  private buildLayout(): void {
    if (this.layoutBuilt) return;
    this.layoutBuilt = true;
    this.navHost.dataset.signature = "";
    this.renderNav();
    this.buildPage();
    this.renderBanners();
  }

  private buildPageHead(): void {
    const meta = PAGES.find((p) => p.id === this.page) ?? PAGES[0]!;
    clear(this.pageHead);
    this.pageHead.appendChild(
      h("div", { class: "mon-page-title" }, h("h2", {}, meta.label), h("span", { class: "small muted" }, pageSubtitle(meta.id))),
    );
    if (!meta.charts) return;
    const group = h("div", { class: "mon-segmented", role: "radiogroup", ariaLabel: "Chart period" });
    for (const range of RANGES) {
      const active = range.id === this.range;
      const button = h(
        "button",
        { class: `mon-segment${active ? " is-active" : ""}`, type: "button", role: "radio", ariaChecked: active },
        range.label,
      );
      button.addEventListener("click", () => this.setRange(range.id));
      group.appendChild(button);
    }
    this.pageHead.appendChild(group);
  }

  /** Rebuild the page's frame and charts; numbers fill in from renderPageLive. */
  private buildPage(): void {
    this.uptimeView?.dispose();
    this.uptimeView = null;
    this.programsPage = null;
    this.charts = [];
    clear(this.pageBody);
    this.buildPageHead();
    this.pageLive = h("div", { class: "mon-live" });
    const chartsHost = h("div", { class: "mon-chart-grid" });
    const addChart = (
      metric: Metric,
      title: string,
      series: ChartSeries[],
      format: (v: number) => string,
      fixedMax?: number,
    ) => {
      const chart = new LineChart({ series, format, fixedMax, label: `${title} chart` });
      this.charts.push({ metric, chart });
      chartsHost.appendChild(card(title, chart.el, "mon-chart-card"));
    };
    const cpuAverage: ChartSeries = { key: "cpu", label: "Average", color: "var(--mon-cpu)", area: true };
    const memory: ChartSeries = { key: "mem", label: "Memory", color: "var(--mon-mem)", area: true };
    switch (this.page) {
      case "overview":
        this.pageBody.append(this.pageLive, chartsHost);
        addChart("cpu", "CPU", [cpuAverage], pct, 100);
        addChart("mem", "Memory", [memory], pct, 100);
        addChart("net", "Network", netSeries(), speed);
        addChart("io", "Disk activity", ioSeries(), speed);
        break;
      case "cpu":
        this.pageBody.append(chartsHost, this.pageLive);
        chartsHost.classList.add("is-wide");
        addChart(
          "cpu",
          "CPU load",
          this.range === "1h"
            ? [cpuAverage]
            : [cpuAverage, { key: "max", label: "Peak", color: "var(--mon-cpu)", dashed: true }],
          pct,
          100,
        );
        break;
      case "memory":
        this.pageBody.append(this.pageLive, chartsHost);
        chartsHost.classList.add("is-wide");
        addChart("mem", "Memory and swap use", [memory, { key: "swap", label: "Swap", color: "var(--mon-swap)" }], pct, 100);
        break;
      case "storage":
        this.pageBody.append(this.pageLive, chartsHost);
        chartsHost.classList.add("is-wide");
        addChart("io", "Disk activity, all devices", ioSeries(), speed);
        break;
      case "network":
        this.pageBody.append(chartsHost, this.pageLive);
        chartsHost.classList.add("is-wide");
        addChart("net", "Throughput, all interfaces", netSeries(), speed);
        break;
      case "uptime":
        this.uptimeView = new UptimeMonitorView(this.ctx, this.lastGood, this.fallbackComponents ?? []);
        this.pageBody.append(this.uptimeView.el);
        break;
      case "programs":
        this.programsPage = new ProgramsPage(this.ctx, this.programs);
        this.pageBody.append(this.programsPage.el, this.pageLive);
        break;
      default:
        this.pageBody.append(this.pageLive);
    }
    this.updateCharts();
    if (this.lastGood?.host) this.renderPageLive(this.lastGood);
  }

  private updateCharts(): void {
    const span = rangeSpan(this.range);
    for (const { metric, chart } of this.charts) chart.set(this.history[metric], span);
  }

  private renderPageLive(snapshot: MonitorSnapshot): void {
    const host = this.pageLive;
    if (!host || !snapshot.host) return;
    let parts: Array<HTMLElement | null>;
    switch (this.page) {
      case "overview":
        parts = this.overviewParts(snapshot);
        break;
      case "cpu":
        parts = this.cpuParts(snapshot);
        break;
      case "memory":
        parts = this.memoryParts(snapshot);
        break;
      case "storage":
        parts = this.storageParts(snapshot);
        break;
      case "network":
        parts = [this.networkPart(snapshot)];
        break;
      case "programs": {
        const processes = this.programs.available === false;
        if (this.programsPage) this.programsPage.el.hidden = processes;
        parts = processes ? [this.processesPart(snapshot)] : [];
        break;
      }
      case "containers":
        parts = [this.containersPart(snapshot.containers ?? this.fallbackContainers ?? [], snapshot.host.memoryTotal)];
        break;
      case "gpus":
        parts = [this.gpusPart(snapshot)];
        break;
      case "health":
        parts = [this.healthPart(snapshot.components ?? this.fallbackComponents ?? [])];
        break;
      case "uptime":
        this.uptimeView?.updateHost(snapshot, this.fallbackComponents ?? []);
        return;
    }
    // Drawn anew with every sample: the keyboard and a table that was moved
    // sideways stay where they are.
    const nth = (list: Iterable<Element>, el: Element | null): number => (el ? [...list].indexOf(el) : -1);
    const focused = nth(host.querySelectorAll("button"), document.activeElement);
    const sideways = [...host.querySelectorAll(".mon-table-wrap")].map((el) => el.scrollLeft);
    host.replaceChildren(...parts.filter((p): p is HTMLElement => p !== null));
    if (focused >= 0) host.querySelectorAll("button")[focused]?.focus({ preventScroll: true });
    host.querySelectorAll(".mon-table-wrap").forEach((el, i) => (el.scrollLeft = sideways[i] ?? 0));
  }

  // ------------------------------------------------------------ page parts

  private overviewParts(snapshot: MonitorSnapshot): Array<HTMLElement | null> {
    const host = snapshot.host!;
    const cpu = host.cpuPercent;
    const mem = percentOf(host.memoryUsed, host.memoryTotal);
    const volume = mainVolume(snapshot.disks);
    const volumePct = volume ? percentOf(volume.usedBytes, volume.totalBytes) : 0;
    const tiles = h(
      "div",
      { class: "mon-tiles" },
      this.tile(
        "cpu",
        "CPU",
        cpu,
        level(cpu, 85, 95),
        pct(cpu),
        `${host.cpuCores} core${host.cpuCores === 1 ? "" : "s"} · load ${loadText(host.loadAvg.slice(0, 1))}`,
      ),
      this.tile("memory", "Memory", mem, level(mem, 85, 95), pct(mem), `${formatBytes(host.memoryUsed)} of ${formatBytes(host.memoryTotal)}`),
      volume
        ? this.tile(
            "storage",
            `Storage ${volume.mount}`,
            volumePct,
            level(volumePct, 85, 95),
            pct(volumePct),
            `${formatBytes(Math.max(0, volume.totalBytes - volume.usedBytes))} free of ${formatBytes(volume.totalBytes)}`,
          )
        : null,
      this.networkTile(snapshot),
    );
    const attention = attentionItems(snapshot, snapshot.components ?? this.fallbackComponents ?? []);
    const status = card(
      "Status",
      attention.length === 0
        ? h("div", { class: "mon-all-good" }, h("span", { class: "mon-dot is-ok" }), "Everything looks normal.")
        : h(
            "ul",
            { class: "mon-attention" },
            ...attention.slice(0, 6).map((a) => h("li", {}, h("span", { class: `mon-dot is-${a.level}` }), a.text)),
          ),
    );
    const facts = card(
      "System",
      factList([
        ["Uptime", formatDuration(host.uptimeSecs)],
        ["Load average", loadText(host.loadAvg)],
        ...(host.processCount ? [["Processes", String(host.processCount)] as [string, string]] : []),
        ["Operating system", host.os?.name || "—"],
        ["Kernel", host.os?.kernel || "—"],
      ]),
    );
    const counted: ProgramUse[] = this.programs.items;
    const top = counted.length ? counted.slice(0, 5).map((p) => ({ ...p, name: p.label })) : (snapshot.processes ?? []).slice(0, 5);
    const busiest = top.length
      ? card(
          counted.length ? "Busiest programs" : "Busiest processes",
          h(
            "div",
            { class: "mon-mini-list" },
            ...top.map((p) =>
              h(
                "div",
                { class: "mon-mini-row" },
                h("span", { class: "mon-mini-name", title: p.name }, p.name),
                h("span", { class: "muted small" }, formatBytes(p.memoryBytes)),
                h("strong", {}, formatPercent(p.cpuPercent, 1)),
              ),
            ),
          ),
          "",
          () => this.go("programs"),
        )
      : null;
    return [tiles, h("div", { class: "mon-row-3" }, status, facts, busiest)];
  }

  private tile(page: PageId, label: string, percent: number, lvl: string, value: string, sub: string): HTMLElement {
    const el = h(
      "button",
      { class: `mon-tile is-${lvl}`, type: "button", title: `Open ${label}` },
      ringGauge(percent, lvl, `${label}: ${value}`),
      h("div", { class: "mon-tile-text" }, h("div", { class: "mon-tile-label", title: label }, label), h("div", { class: "mon-tile-value" }, value)),
      h("div", { class: "mon-tile-sub", title: sub }, sub),
    );
    el.addEventListener("click", () => this.go(page));
    return el;
  }

  private networkTile(snapshot: MonitorSnapshot): HTMLElement {
    const net = snapshot.network;
    const count = (net?.interfaces ?? []).length;
    const el = h(
      "button",
      { class: "mon-tile is-ok", type: "button", title: "Open Network" },
      h("div", { class: "mon-tile-icon" }, iconSvg("network", 22)),
      h(
        "div",
        { class: "mon-tile-text" },
        h("div", { class: "mon-tile-label" }, "Network"),
        h(
          "div",
          { class: "mon-tile-flow" },
          h("span", { class: "mon-flow is-rx", title: "Download" }, iconSvg("arrowDown", 12), formatSpeed(net?.rxBytesPerSec)),
          h("span", { class: "mon-flow is-tx", title: "Upload" }, iconSvg("arrowUp", 12), formatSpeed(net?.txBytesPerSec)),
        ),
      ),
      h("div", { class: "mon-tile-sub" }, count ? `${count} interface${count === 1 ? "" : "s"}` : "All interfaces"),
    );
    el.addEventListener("click", () => this.go("network"));
    return el;
  }

  private cpuParts(snapshot: MonitorSnapshot): Array<HTMLElement | null> {
    const host = snapshot.host!;
    const cores = host.cpuPerCore ?? [];
    const coreGrid = cores.length
      ? card(
          `Per core (${cores.length})`,
          h(
            "div",
            { class: "mon-cores" },
            ...cores.map((v, i) => {
              const fill = h("div", { class: `mon-core-fill is-${level(v, 75, 90)}` });
              fill.style.height = `${Math.min(100, Math.max(0, v)).toFixed(0)}%`;
              return h(
                "div",
                { class: "mon-core", title: `Core ${i}: ${formatPercent(v, 0)}` },
                h("div", { class: "mon-core-bar" }, fill),
                h("span", {}, String(Math.round(v))),
              );
            }),
          ),
        )
      : null;
    const details = card(
      "Processor",
      factList([
        ["Usage", formatPercent(host.cpuPercent, 1)],
        ["Model", host.cpuModel || "—"],
        ["Cores", host.physicalCores ? `${host.physicalCores} physical · ${host.cpuCores} logical` : `${host.cpuCores} logical`],
        ["Clock speed", formatMhz(host.cpuMhz)],
        ["Load (1 · 5 · 15 min)", loadText(host.loadAvg)],
        ["Uptime", formatDuration(host.uptimeSecs)],
        ["Architecture", host.os?.arch || "—"],
      ]),
    );
    return [h("div", { class: "mon-row-2" }, details, this.temperaturesPart(snapshot)), coreGrid];
  }

  private temperaturesPart(snapshot: MonitorSnapshot): HTMLElement {
    const sensors = snapshot.temperatures ?? [];
    if (sensors.length === 0) {
      return card(
        "Temperatures",
        h("div", { class: "mon-empty small muted" }, "This server reports no temperature sensors, which is common in virtual machines and containers."),
      );
    }
    return card(
      "Temperatures",
      h(
        "div",
        { class: "mon-sensors" },
        ...sensors.slice(0, 12).map((s) => {
          const critical = s.criticalCelsius && s.criticalCelsius > 0 ? s.criticalCelsius : 0;
          const limit = critical || 100;
          const lvl = critical
            ? s.celsius >= critical - 5
              ? "crit"
              : s.celsius >= critical - 15
                ? "warn"
                : "ok"
            : level(s.celsius, 80, 95);
          return h(
            "div",
            { class: "mon-sensor", title: critical ? `Critical at ${Math.round(critical)} °C` : "" },
            h("span", { class: "mon-sensor-label" }, s.label),
            meter(percentOf(s.celsius, limit), lvl),
            h("strong", { class: `mon-level-text is-${lvl}` }, `${Math.round(s.celsius)} °C`),
          );
        }),
      ),
    );
  }

  private memoryParts(snapshot: MonitorSnapshot): HTMLElement[] {
    const host = snapshot.host!;
    const segments = memorySegments(host);
    const bar = h("div", {
      class: "mon-stack",
      role: "img",
      ariaLabel: segments.map((s) => `${s.label} ${formatBytes(s.bytes)}`).join(", "),
    });
    for (const s of segments) {
      const part = h("div", { class: `mon-stack-part is-${s.key}`, title: `${s.label}: ${formatBytes(s.bytes)}` });
      part.style.width = `${s.percent.toFixed(2)}%`;
      bar.appendChild(part);
    }
    const legend = h(
      "div",
      { class: "mon-stack-legend" },
      ...segments.map((s) =>
        h(
          "div",
          { class: "mon-stack-key" },
          h("span", { class: `mon-key-swatch is-${s.key}` }),
          h("span", { class: "muted" }, s.label),
          h("strong", {}, formatBytes(s.bytes)),
          h("span", { class: "small muted" }, formatPercent(s.percent, 0)),
        ),
      ),
    );
    const memory = host.memory;
    const bytes = (v: number | null | undefined) => (v === undefined || v === null ? "—" : formatBytes(v));
    const summary = card(`Memory · ${formatBytes(host.memoryTotal)}`, h("div", { class: "mon-stack-wrap" }, bar, legend));
    const details = card(
      "Details",
      factList([
        ["Available to programs", bytes(memory?.available)],
        ["Buffers", bytes(memory?.buffers)],
        ["Page cache", bytes(memory?.cached)],
        ["Shared (tmpfs)", bytes(memory?.shared)],
        ["Waiting to be written", bytes(memory?.dirty)],
      ]),
    );
    const swapPct = percentOf(host.swapUsed, host.swapTotal);
    const swap = card(
      "Swap",
      host.swapTotal > 0
        ? h(
            "div",
            { class: "mon-usage" },
            h(
              "div",
              { class: "mon-usage-top" },
              h("strong", {}, formatPercent(swapPct, 0)),
              h("span", { class: "muted small" }, `${formatBytes(host.swapUsed)} of ${formatBytes(host.swapTotal)}`),
            ),
            meter(swapPct, level(swapPct, 50, 80)),
            h("div", { class: "small muted" }, "Swap in use while memory is free usually means memory ran short earlier."),
          )
        : h("div", { class: "mon-empty small muted" }, "No swap configured."),
    );
    return [summary, h("div", { class: "mon-row-2" }, details, swap)];
  }

  private storageParts(snapshot: MonitorSnapshot): HTMLElement[] {
    const disks = (snapshot.disks ?? []).slice(0, 50);
    const volumes = disks.length
      ? h("div", { class: "mon-volumes" }, ...disks.map((d) => volumeCard(d)))
      : h("div", { class: "mon-empty small muted" }, "No disk information reported by the monitor.");
    const io = snapshot.diskIo ?? [];
    const ioTable = io.length
      ? table(
          ["Device", "Read", "Write", "Busy", "Read since boot", "Written since boot"],
          io.map((d) => [
            h("span", { class: "mono", title: d.model || "" }, d.device, d.model ? h("span", { class: "mon-device-model" }, d.model) : null),
            formatSpeed(d.readBytesPerSec),
            formatSpeed(d.writeBytesPerSec),
            h(
              "div",
              { class: "mon-inline-meter" },
              meter(d.busyPercent, level(d.busyPercent, 60, 90)),
              h("span", { class: "small" }, formatPercent(d.busyPercent, 0)),
            ),
            formatBytes(d.readTotal),
            formatBytes(d.writeTotal),
          ]),
          [false, true, true, false, true, true],
        )
      : h("div", { class: "mon-empty small muted" }, "Per-device activity is not available on this server.");
    return [card(`Volumes (${disks.length})`, volumes), card("Devices", ioTable, "is-table")];
  }

  private networkPart(snapshot: MonitorSnapshot): HTMLElement {
    const list = snapshot.network?.interfaces ?? [];
    if (list.length === 0) {
      return card("Interfaces", h("div", { class: "mon-empty small muted" }, "No network interfaces reported."));
    }
    const showAddresses = list.some((i) => Array.isArray(i.addresses));
    const headers = ["Interface", "Download", "Upload", "Received", "Sent", "Errors"];
    if (showAddresses) headers.push("Addresses");
    const rows = list.map((i) => {
      const errors = (i.rxErrors ?? 0) + (i.txErrors ?? 0);
      const row: Array<string | HTMLElement> = [
        h("span", { class: "mono" }, i.name),
        formatSpeed(i.rxBytesPerSec),
        formatSpeed(i.txBytesPerSec),
        formatBytes(i.rxTotal),
        formatBytes(i.txTotal),
        errors > 0 ? h("span", { class: "mon-level-text is-warn" }, String(errors)) : "0",
      ];
      if (showAddresses) row.push(h("span", { class: "mono small" }, (i.addresses ?? []).join(", ") || "—"));
      return row;
    });
    return card(`Interfaces (${list.length})`, table(headers, rows, [false, true, true, true, true, true, false]), "is-table");
  }

  private processesPart(snapshot: MonitorSnapshot): HTMLElement {
    if (snapshot.processesRestricted) {
      return h("div", { class: "mon-restricted-note" }, "Process details are available to administrators.");
    }
    const list = sortProcesses(snapshot.processes ?? [], this.processSort, this.processDescending);
    const head = (label: string, key: ProcessSort, numeric: boolean) => {
      const active = this.processSort === key;
      const button = h(
        "button",
        { class: `mon-sort${active ? " is-active" : ""}`, type: "button", title: `Sort by ${label.toLowerCase()}` },
        label,
        active ? iconSvg(this.processDescending ? "chevronDown" : "chevronUp", 11) : null,
      );
      button.addEventListener("click", () => {
        if (this.processSort === key) this.processDescending = !this.processDescending;
        else {
          this.processSort = key;
          this.processDescending = key === "cpu" || key === "memory";
        }
        if (this.lastGood) this.renderPageLive(this.lastGood);
      });
      return h("th", { class: numeric ? "num" : "" }, button);
    };
    const body = h(
      "tbody",
      {},
      ...list.map((p) =>
        h(
          "tr",
          {},
          h("td", { class: "mon-proc-name", title: p.name }, p.name),
          h("td", { class: "num mono small" }, String(p.pid)),
          h("td", { class: "small muted" }, p.user || "—"),
          h(
            "td",
            { class: "num" },
            h(
              "div",
              { class: "mon-inline-meter is-right" },
              meter(p.cpuPercent, level(p.cpuPercent, 50, 80)),
              h("span", {}, formatPercent(p.cpuPercent, 1)),
            ),
          ),
          h("td", { class: "num" }, formatBytes(p.memoryBytes)),
        ),
      ),
    );
    const tableEl = h(
      "div",
      { class: "table-wrap mon-table-wrap" },
      h(
        "table",
        { class: "table mon-table" },
        h(
          "thead",
          {},
          h(
            "tr",
            {},
            head("Name", "name", false),
            head("PID", "pid", true),
            h("th", {}, "User"),
            head("CPU", "cpu", true),
            head("Memory", "memory", true),
          ),
        ),
        body,
      ),
    );
    const count = snapshot.host?.processCount;
    return card(
      count ? `Busiest of ${count} processes` : "Busiest processes",
      h(
        "div",
        {},
        tableEl,
        h("div", { class: "small muted mon-note" }, "The busiest processes by CPU and by memory. CPU is a share of the whole server."),
      ),
      "is-table",
    );
  }

  private containersPart(containers: ContainerMetric[], serverMemory: number): HTMLElement {
    if (this.containersRestricted) {
      return h("div", { class: "mon-restricted-note" }, "Container details are available to administrators and Applications users.");
    }
    if (containers.length === 0) {
      const dockerEnabled = this.ctx.store.get().features.docker;
      return card(
        "Containers",
        h(
          "div",
          { class: "mon-empty small muted" },
          dockerEnabled
            ? "No container metrics available. Docker containers may not be running."
            : "Docker integration is disabled on this server, so no container metrics are collected.",
        ),
      );
    }
    const rows = [...containers]
      .sort((a, b) => b.cpuPercent - a.cpuPercent)
      .slice(0, 100)
      .map((c) => {
        const cpu = Math.min(100, Math.max(0, c.cpuPercent || 0));
        const limit = containerLimit(c, serverMemory);
        const memPct = percentOf(c.memoryBytes, limit);
        return [
          h("span", { class: "mono" }, c.name),
          h(
            "div",
            { class: "mon-inline-meter is-right" },
            meter(cpu, level(cpu, 50, 80)),
            h("span", {}, formatPercent(cpu, 1)),
          ),
          formatBytes(c.memoryBytes),
          limit
            ? h(
                "div",
                { class: "mon-inline-meter is-right" },
                meter(memPct, level(memPct, 75, 90)),
                h("span", {}, `of ${formatBytes(limit)}`),
              )
            : h("span", { class: "muted" }, "None"),
          c.pids ? String(c.pids) : "—",
        ];
      });
    return card(
      `Containers (${containers.length})`,
      h(
        "div",
        {},
        table(["Container", "CPU", "Memory", "Limit", "Processes"], rows, [false, true, true, true, true]),
        h("div", { class: "small muted mon-note" }, "Docker resource use. It is already counted in the server's totals."),
      ),
      "is-table",
    );
  }

  private gpusPart(snapshot: MonitorSnapshot): HTMLElement {
    const gpus = parseGpus(snapshot.gpus);
    return h(
      "div",
      { class: "mon-gpus" },
      ...gpus.map((gpu) => {
        const view = gpuCardView(gpu);
        const series = this.gpuSeries.get(gpu.id) ?? [];
        const spark = h("div", { class: "mon-spark" });
        if (series.length > 1) spark.appendChild(sparkline(series, { width: 220, height: 40, color: "var(--mon-gpu)" }));
        const body = h(
          "div",
          { class: "mon-gpu", dataset: { state: gpu.state }, title: view.tooltip },
          h("div", { class: "mon-gpu-top" }, h("span", { class: "mon-gpu-value" }, view.value), h("span", { class: "small muted" }, "load")),
          h("div", { class: "small muted mon-gpu-sub" }, view.sub || " "),
          view.memoryFraction !== null ? meter(view.memoryFraction * 100, level(view.memoryFraction * 100, 85, 95)) : null,
          spark,
        );
        return card(view.label, body);
      }),
    );
  }

  private healthPart(components: ComponentHealth[]): HTMLElement {
    if (components.length === 0) {
      return card("Components", h("div", { class: "mon-empty small muted" }, "No component health information reported."));
    }
    return card(
      "Components",
      h(
        "div",
        { class: "mon-components" },
        ...components.slice(0, 50).map((c) => {
          const dot = c.status === "ok" ? "ok" : c.status === "error" ? "crit" : c.status === "warning" ? "warn" : "off";
          const badge = c.status === "ok" ? "ok" : c.status === "warning" ? "warn" : c.status === "error" ? "error" : "";
          return h(
            "div",
            { class: "mon-component" },
            h("span", { class: `mon-dot is-${dot}` }),
            h("span", { class: "mon-component-name" }, c.name || c.id),
            h("span", { class: "small muted mon-component-detail" }, c.detail || ""),
            h("span", { class: `badge ${badge}`.trim() }, c.status),
          );
        }),
      ),
    );
  }

  // ------------------------------------------------------------- banners

  private renderBanners(): void {
    clear(this.bannerHost);
    if (this.paused) {
      this.bannerHost.appendChild(
        banner("info", "Live updates paused", "Values stay frozen until you resume. The server keeps sampling in the background."),
      );
    }
    if (this.unavailableReasonText && !this.paused) {
      this.bannerHost.appendChild(banner("warning", "Monitoring is degraded", this.unavailableReasonText));
    }
    if (!this.paused && this.latestReceivedAt > 0 && this.isStale()) {
      const retry = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Retry now");
      retry.addEventListener("click", () => void this.refreshSnapshot());
      this.bannerHost.appendChild(
        banner(
          "warning",
          "Live metrics are stale",
          `No sample has arrived for ${relativeTime(this.latestReceivedAt).replace(" ago", "")}. The dashboard shows the last known values.`,
          retry,
        ),
      );
    }
    if (!this.paused && !this.ctx.events.isConnected && this.latestReceivedAt > 0) {
      this.bannerHost.appendChild(
        banner("info", "Live connection interrupted", "The event stream is reconnecting; a polling fallback runs every 5 seconds."),
      );
    }
  }

  private renderTicker(): void {
    if (this.paused) {
      this.ticker.textContent = "Updates paused";
      this.staleBadge.classList.add("hidden");
      return;
    }
    const stale = this.isStale();
    this.staleBadge.classList.toggle("hidden", !stale);
    if (this.latestReceivedAt === 0) {
      this.ticker.textContent = "Waiting for first sample…";
      return;
    }
    const interval = this.lastGood?.intervalSecs ?? 0;
    this.ticker.textContent = `Updated ${relativeTime(this.latestReceivedAt)}${interval > 0 ? ` · every ${interval}s` : ""}${stale ? " · stale" : ""}`;
  }
}

// ---------------------------------------------------------------------------
// View helpers
// ---------------------------------------------------------------------------

function pageSubtitle(page: PageId): string {
  switch (page) {
    case "overview":
      return "The whole server at a glance";
    case "cpu":
      return "Load over time, each core and temperatures";
    case "memory":
      return "What uses memory, and swap";
    case "storage":
      return "Space on each volume and activity on each device";
    case "network":
      return "Throughput on each interface";
    case "programs":
      return "What each service, container and account uses right now";
    case "containers":
      return "CPU and memory of Docker containers";
    case "gpus":
      return "Load, video engine and memory";
    case "health":
      return "RAST's own services";
    case "uptime":
      return "Main server uptime, shutdown & recovery watch, and alert rules";
  }
}

function netSeries(): ChartSeries[] {
  return [
    { key: "rx", label: "Download", color: "var(--mon-rx)", area: true },
    { key: "tx", label: "Upload", color: "var(--mon-tx)", area: true },
  ];
}

function ioSeries(): ChartSeries[] {
  return [
    { key: "read", label: "Read", color: "var(--mon-read)", area: true },
    { key: "write", label: "Write", color: "var(--mon-write)", area: true },
  ];
}

/** A rounded box with a small heading above its content. */
function card(title: string, body: Node, extraClass = "", onOpen?: () => void): HTMLElement {
  const heading = h("div", { class: "mon-card-head" }, h("h3", {}, title));
  if (onOpen) {
    const more = h("button", { class: "mon-card-more", type: "button" }, "Details", iconSvg("chevronRight", 12));
    more.addEventListener("click", onOpen);
    heading.appendChild(more);
  }
  return h("section", { class: `mon-card ${extraClass}`.trim() }, heading, h("div", { class: "mon-card-body" }, body));
}

function factList(rows: Array<[string, string]>): HTMLElement {
  return h("dl", { class: "mon-facts" }, ...rows.flatMap(([label, value]) => [h("dt", {}, label), h("dd", { title: value }, value)]));
}

function meter(percent: number, lvl: string): HTMLElement {
  const fill = h("div", { class: `mon-meter-fill is-${lvl}` });
  const clamped = Math.min(100, Math.max(0, Number.isFinite(percent) ? percent : 0));
  fill.style.width = `${clamped.toFixed(1)}%`;
  return h("div", { class: "mon-meter" }, fill);
}

function volumeCard(disk: MonitorDisk): HTMLElement {
  const total = Number(disk.totalBytes) || 0;
  const used = Number(disk.usedBytes) || 0;
  const p = percentOf(used, total);
  const lvl = disk.readOnly ? "ok" : level(p, 85, 95);
  const kind = [disk.filesystem, disk.name].filter(Boolean).join(" · ");
  return h(
    "div",
    { class: "mon-volume" },
    h(
      "div",
      { class: "mon-volume-top" },
      h("span", { class: "mon-volume-icon" }, iconSvg("disk", 16)),
      h("div", { class: "mon-volume-name" }, h("strong", { class: "mono", title: disk.mount }, disk.mount), h("span", { class: "small muted" }, kind || "—")),
      h("strong", { class: `mon-level-text is-${lvl}` }, formatPercent(p, 0)),
    ),
    meter(p, lvl),
    h(
      "div",
      { class: "mon-volume-foot small muted" },
      h("span", {}, `${formatBytes(used)} used`),
      h("span", {}, `${formatBytes(Math.max(0, total - used))} free of ${formatBytes(total)}`),
    ),
    disk.readOnly ? h("span", { class: "badge mon-volume-badge" }, "read-only") : null,
  );
}

function table(headers: string[], rows: Array<Array<string | HTMLElement>>, numeric: boolean[]): HTMLElement {
  return h(
    "div",
    { class: "table-wrap mon-table-wrap" },
    h(
      "table",
      { class: "table mon-table" },
      h("thead", {}, h("tr", {}, ...headers.map((label, i) => h("th", { class: numeric[i] ? "num" : "" }, label)))),
      h("tbody", {}, ...rows.map((cells) => h("tr", {}, ...cells.map((cell, i) => h("td", { class: numeric[i] ? "num" : "" }, cell))))),
    ),
  );
}

// ---------------------------------------------------------------------------

export async function mountMonitor(ctx: AppContext): Promise<void> {
  const app = new MonitorApp(ctx);
  await app.start();
}
