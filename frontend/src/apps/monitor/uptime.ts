// Resource Monitor -> Uptime & Alerts page:
// Strictly for the MAIN RAST SERVER itself — live OS uptime, boot time,
// built-in RAST system alert rules (`/api/alerts`), and (when active)
// main server shutdown/recovery watch, Dead Man's Switch heartbeat,
// main RAST server health probe, server incident history, and alert channels.

import { apiErrorMessage } from "../../core/api";
import type { AppContext } from "../../core/app";
import { h } from "../../core/dom";
import { formatDuration, formatPercent } from "../../core/format";
import { iconSvg } from "../../core/icons";
import type { ComponentHealth, MonitorSnapshot } from "../../core/types";

const PRO_UPTIME_API = "/api/pro/uptime";
const REFRESH_MS = 10_000;

interface ActiveAlert {
  key: string;
  title: string;
  severity: "warning" | "error" | "info" | "success";
  since: number;
  notified: boolean;
}

interface AlertsView {
  settings: {
    enabled: boolean;
    cpu: { enabled: boolean; percent: number; minutes: number };
    memory: { enabled: boolean; percent: number; minutes: number };
    disk: { enabled: boolean; percent: number; minutes: number };
    containers: { enabled: boolean; minutes: number };
    email: { enabled: boolean; to: string[] };
    webhook: { enabled: boolean; url: string };
  };
  active: ActiveAlert[];
}

interface UptimeHistoryPoint {
  ts: number;
  ok: boolean;
  latencyMs: number;
  code?: number | null;
}

interface UptimeMonitor {
  id: string;
  name: string;
  kind: "http" | "tcp";
  scope?: "app" | "server";
  target: string;
  paused: boolean;
  status: string;
  lastLatencyMs: number | null;
  lastError: string | null;
  uptimePct: number | null;
  history: UptimeHistoryPoint[];
}

interface UptimeChannel {
  id: string;
  name: string;
  kind: "rast" | "telegram" | "discord" | "slack" | "webhook";
  enabled: boolean;
  target: string;
  chatId: string;
  secretHint: string;
}

interface UptimeIncident {
  id: string;
  sourceKind?: string;
  severity: string;
  title: string;
  detail: string;
  startedAt: number;
  resolvedAt: number | null;
  durationSecs: number | null;
}

interface UptimeOverview {
  server: {
    config: {
      name: string;
      alertOnShutdown: boolean;
      alertOnRecovery: boolean;
      outageThresholdSecs: number;
      heartbeatUrl: string;
      heartbeatIntervalSecs: number;
      memThresholdPct: number | null;
      diskThresholdPct: number | null;
      cpuThresholdPct: number | null;
    };
    host: {
      hostname: string;
      uptimeSecs: number;
      bootAt: number;
    };
    lastRecoveredAt: number | null;
    lastDowntimeSecs: number | null;
    lastHeartbeatOkAt: number | null;
    lastHeartbeatError: string | null;
  };
  summary: {
    totalMonitors: number;
    up: number;
    down: number;
    openIncidents: number;
    avgLatencyMs: number | null;
    enabledChannels: number;
  };
  monitors: UptimeMonitor[];
  channels: UptimeChannel[];
  incidents: UptimeIncident[];
}

const CHANNEL_LABELS: Record<string, string> = {
  rast: "RAST Notification Center",
  telegram: "Telegram Bot",
  discord: "Discord Webhook",
  slack: "Slack Webhook",
  webhook: "Generic Webhook",
};

function fmtTime(unixSec: number | null | undefined): string {
  if (!unixSec) return "—";
  try {
    return new Date(unixSec * 1000).toLocaleString();
  } catch {
    return String(unixSec);
  }
}

function fmtRelative(unixSec: number | null | undefined): string {
  if (!unixSec) return "never";
  const diff = Math.max(0, Math.floor(Date.now() / 1000) - unixSec);
  if (diff < 5) return "just now";
  if (diff < 60) return `${diff}s ago`;
  if (diff < 3600) return `${Math.floor(diff / 60)}m ago`;
  if (diff < 86400) return `${Math.floor(diff / 3600)}h ago`;
  return `${Math.floor(diff / 86400)}d ago`;
}

function isServerMonitor(m: UptimeMonitor): boolean {
  if (m.scope === "server") return true;
  const mainHealth = `${window.location.origin}/healthz`.toLowerCase();
  const target = m.target.trim().replace(/\/+$/, "").toLowerCase();
  return target === mainHealth;
}

function isServerIncident(inc: UptimeIncident): boolean {
  return inc.sourceKind === "server";
}

function renderBars(history: readonly UptimeHistoryPoint[]): HTMLElement {
  const hist = Array.isArray(history) ? history.slice(-60) : [];
  const pad = Math.max(0, 60 - hist.length);
  const bars: HTMLElement[] = [];
  for (let i = 0; i < pad; i += 1) bars.push(h("span", { class: "mon-upt-bar", title: "No sample yet" }));
  for (const pt of hist) {
    bars.push(
      h("span", {
        class: `mon-upt-bar ${pt.ok ? "is-ok" : "is-fail"}`,
        title: `${fmtTime(pt.ts)} · ${pt.ok ? "Up" : "Down"} · ${pt.latencyMs} ms${pt.code ? ` · HTTP ${pt.code}` : ""}`,
      }),
    );
  }
  return h("div", { class: "mon-upt-bars", ariaLabel: "Recent check history" }, ...bars);
}

export class UptimeMonitorView {
  readonly el: HTMLElement;
  private readonly ctx: AppContext;
  private readonly hostUptimeVal: HTMLElement;
  private readonly hostBootSub: HTMLElement;
  private readonly hostMetaVal: HTMLElement;
  private readonly dynamicHost: HTMLElement;
  private snapshot: MonitorSnapshot | null = null;
  private fallbackComponents: ComponentHealth[] = [];
  private alerts: AlertsView | null = null;
  private uptime: UptimeOverview | null = null;
  private busy = false;
  private disposed = false;
  private showServerSettings = false;
  private showAddChannel = false;
  private readonly timer: number;

  constructor(ctx: AppContext, initialSnapshot: MonitorSnapshot | null, fallbackComponents: ComponentHealth[]) {
    this.ctx = ctx;
    this.snapshot = initialSnapshot;
    this.fallbackComponents = fallbackComponents;

    this.hostUptimeVal = h("div", { class: "mon-upt-tile-val" }, "—");
    this.hostBootSub = h("div", { class: "mon-upt-tile-sub" }, "Reading server uptime…");
    this.hostMetaVal = h("span", { class: "small muted" }, "");
    this.dynamicHost = h("div", { class: "mon-upt-stack" });
    this.el = h("div", { class: "mon-upt" }, this.dynamicHost);

    this.updateHost(initialSnapshot, fallbackComponents);
    this.render();
    void this.refresh();
    this.timer = window.setInterval(() => {
      if (!document.hidden && !this.el.contains(document.activeElement)) void this.refresh();
    }, REFRESH_MS);
  }

  updateHost(snapshot: MonitorSnapshot | null, fallbackComponents?: ComponentHealth[]): void {
    this.snapshot = snapshot;
    if (fallbackComponents) this.fallbackComponents = fallbackComponents;
    const host = snapshot?.host;
    if (!host) return;
    this.hostUptimeVal.textContent = `Up ${formatDuration(host.uptimeSecs)}`;
    const bootAt = Math.floor(Date.now() / 1000 - host.uptimeSecs);
    this.hostBootSub.textContent = `Booted ${fmtTime(bootAt)}`;
    const memPct = host.memoryTotal > 0 ? (host.memoryUsed / host.memoryTotal) * 100 : 0;
    this.hostMetaVal.textContent = `CPU ${formatPercent(host.cpuPercent, 0)} · RAM ${formatPercent(memPct, 0)}`;
  }

  dispose(): void {
    this.disposed = true;
    window.clearInterval(this.timer);
  }

  private async runAction(btn: HTMLButtonElement | null, fn: () => Promise<void>): Promise<void> {
    if (this.busy) return;
    this.busy = true;
    if (btn) btn.disabled = true;
    try {
      await fn();
    } catch (err) {
      if (!this.disposed) this.ctx.toast.error(apiErrorMessage(err));
    } finally {
      this.busy = false;
      if (btn) btn.disabled = false;
    }
  }

  private async refresh(): Promise<void> {
    const isAdmin = this.ctx.store.get().user?.role === "admin";
    const alertsReq = isAdmin
      ? this.ctx.api.get<AlertsView>("/api/alerts").catch(() => null)
      : Promise.resolve(null);
    const uptimeReq = isAdmin
      ? this.ctx.api
          .get<{ open?: boolean }>(`${PRO_UPTIME_API}/status`)
          .then((st) => (st?.open ? this.ctx.api.get<UptimeOverview>(`${PRO_UPTIME_API}/overview`) : null))
          .catch(() => null)
      : Promise.resolve(null);

    const [alerts, uptime] = await Promise.all([alertsReq, uptimeReq]);
    if (this.disposed) return;
    this.alerts = alerts;
    this.uptime = uptime;
    this.render();
  }

  private render(): void {
    const host = this.snapshot?.host;
    const comps = this.snapshot?.components ?? this.fallbackComponents ?? [];
    const activeAlerts = this.alerts?.active ?? [];
    const up = this.uptime;
    const serverMonitors = up ? up.monitors.filter(isServerMonitor) : [];
    const serverIncidents = up ? up.incidents.filter(isServerIncident) : [];
    const openServerIncidents = serverIncidents.filter((i) => i.resolvedAt == null).length;
    const mainProbe = serverMonitors[0] ?? null;

    // 4 top summary tiles (strictly Main RAST Server)
    const mainTile = h(
      "div",
      { class: "mon-upt-tile" },
      h("span", { class: "mon-upt-tile-icon is-ok", ariaHidden: true }, iconSvg("monitor", 20)),
      h(
        "div",
        { class: "mon-upt-tile-text" },
        h("div", { class: "mon-upt-tile-label" }, "Main RAST Server"),
        this.hostUptimeVal,
        this.hostBootSub,
      ),
    );

    const sysAlertsTile = h(
      "div",
      { class: "mon-upt-tile" },
      h(
        "span",
        { class: `mon-upt-tile-icon ${activeAlerts.length > 0 ? "is-crit" : "is-ok"}`, ariaHidden: true },
        iconSvg("bell", 20),
      ),
      h(
        "div",
        { class: "mon-upt-tile-text" },
        h("div", { class: "mon-upt-tile-label" }, "System Alerts"),
        h("div", { class: "mon-upt-tile-val" }, activeAlerts.length > 0 ? `${activeAlerts.length} active` : "All clear"),
        h(
          "div",
          { class: "mon-upt-tile-sub" },
          this.alerts
            ? this.alerts.settings.enabled
              ? "Threshold rules active"
              : "Threshold rules paused"
            : "Host health active",
        ),
      ),
    );

    const okComps = comps.filter((c) => c.status === "ok").length;
    const probeTile = up
      ? h(
          "div",
          { class: "mon-upt-tile" },
          h(
            "span",
            {
              class: `mon-upt-tile-icon ${mainProbe?.status === "down" ? "is-crit" : mainProbe?.status === "up" ? "is-ok" : ""}`,
              ariaHidden: true,
            },
            iconSvg("activity", 20),
          ),
          h(
            "div",
            { class: "mon-upt-tile-text" },
            h("div", { class: "mon-upt-tile-label" }, "RAST Health Probe"),
            h(
              "div",
              { class: "mon-upt-tile-val" },
              mainProbe
                ? mainProbe.status === "up"
                  ? "Healthy"
                  : mainProbe.status === "down"
                    ? "Down"
                    : mainProbe.status === "paused"
                      ? "Paused"
                      : "Checking…"
                : "Not added",
            ),
            h(
              "div",
              { class: "mon-upt-tile-sub" },
              mainProbe
                ? [mainProbe.uptimePct != null ? `${mainProbe.uptimePct}%` : null, mainProbe.lastLatencyMs != null ? `${mainProbe.lastLatencyMs} ms` : null]
                    .filter(Boolean)
                    .join(" · ") || mainProbe.target
                : "Enable /healthz check below",
            ),
          ),
        )
      : h(
          "div",
          { class: "mon-upt-tile" },
          h(
            "span",
            { class: `mon-upt-tile-icon ${okComps === comps.length ? "is-ok" : "is-warn"}`, ariaHidden: true },
            iconSvg("activity", 20),
          ),
          h(
            "div",
            { class: "mon-upt-tile-text" },
            h("div", { class: "mon-upt-tile-label" }, "RAST Services"),
            h("div", { class: "mon-upt-tile-val" }, comps.length ? `${okComps} / ${comps.length} OK` : "Online"),
            h("div", { class: "mon-upt-tile-sub" }, host?.os?.name || "Linux host"),
          ),
        );

    const channelsTile = up
      ? h(
          "div",
          { class: "mon-upt-tile" },
          h(
            "span",
            { class: `mon-upt-tile-icon ${openServerIncidents > 0 ? "is-crit" : ""}`, ariaHidden: true },
            iconSvg("check", 20),
          ),
          h(
            "div",
            { class: "mon-upt-tile-text" },
            h("div", { class: "mon-upt-tile-label" }, "Server Incidents"),
            h("div", { class: "mon-upt-tile-val" }, `${openServerIncidents} open`),
            h(
              "div",
              { class: "mon-upt-tile-sub" },
              `${serverIncidents.length} total · ${up.summary.enabledChannels} alert ${up.summary.enabledChannels === 1 ? "channel" : "channels"}`,
            ),
          ),
        )
      : h(
          "div",
          { class: "mon-upt-tile" },
          h("span", { class: "mon-upt-tile-icon", ariaHidden: true }, iconSvg("check", 20)),
          h(
            "div",
            { class: "mon-upt-tile-text" },
            h("div", { class: "mon-upt-tile-label" }, "Alert Delivery"),
            h(
              "div",
              { class: "mon-upt-tile-val" },
              this.alerts?.settings.email.enabled || this.alerts?.settings.webhook.enabled ? "Connected" : "In-app",
            ),
            h("div", { class: "mon-upt-tile-sub" }, "RAST Notification Center"),
          ),
        );

    const tiles = h("div", { class: "mon-upt-tiles" }, mainTile, sysAlertsTile, probeTile, channelsTile);

    const sections: HTMLElement[] = [tiles];
    if (up) {
      sections.push(this.renderServerWatchCard(up));
      sections.push(this.renderServerProbeCard(serverMonitors));
      sections.push(h("div", { class: "mon-upt-grid-2" }, this.renderServerIncidentsCard(serverIncidents), this.renderChannelsCard(up)));
    }
    if (this.alerts) {
      sections.push(this.renderSystemAlertsCard(this.alerts));
    }

    this.dynamicHost.replaceChildren(...sections);
  }

  private renderServerWatchCard(up: UptimeOverview): HTMLElement {
    const { server } = up;
    const cfg = server.config;

    const testShut = h("button", { class: "btn btn-subtle btn-sm", type: "button" }, "Test shutdown alert");
    testShut.addEventListener("click", () =>
      void this.runAction(testShut, async () => {
        await this.ctx.api.post(`${PRO_UPTIME_API}/server/test`, { kind: "shutdown" });
        this.ctx.toast.success("Sent simulated shutdown alert to all enabled channels.");
      }),
    );
    const testRec = h("button", { class: "btn btn-subtle btn-sm", type: "button" }, "Test back-online alert");
    testRec.addEventListener("click", () =>
      void this.runAction(testRec, async () => {
        await this.ctx.api.post(`${PRO_UPTIME_API}/server/test`, { kind: "recovered" });
        this.ctx.toast.success("Sent simulated back-online alert to all enabled channels.");
      }),
    );
    const toggleCfg = h(
      "button",
      { class: "btn btn-ghost btn-sm", type: "button" },
      this.showServerSettings ? "Hide settings" : "Configure watch",
    );
    toggleCfg.addEventListener("click", () => {
      this.showServerSettings = !this.showServerSettings;
      this.render();
    });

    const hbStatus = !cfg.heartbeatUrl
      ? "Not configured (optional — alerts on sudden power loss or internet cut)"
      : server.lastHeartbeatError
        ? `Error: ${server.lastHeartbeatError}`
        : server.lastHeartbeatOkAt
          ? `Active · last ping ${fmtRelative(server.lastHeartbeatOkAt)}`
          : "Starting…";

    const rows = h(
      "div",
      { class: "mon-upt-kv-list" },
      kv("Server status", h("span", { class: "mon-upt-pill is-up" }, h("span", { class: "mon-upt-dot is-up" }), `Online · ${server.host.hostname}`)),
      kv("Live load", this.hostMetaVal),
      kv("Shutdown alert (SIGTERM / reboot)", cfg.alertOnShutdown ? "Enabled — fires before exit" : "Off"),
      kv("Back-online / recovery alert", cfg.alertOnRecovery ? "Enabled — reports exact downtime" : "Off"),
      kv("Dead Man's Switch heartbeat", hbStatus),
      kv(
        "Last recovery",
        server.lastRecoveredAt
          ? `${fmtTime(server.lastRecoveredAt)} (down ${formatDuration(server.lastDowntimeSecs ?? 0)})`
          : "None recorded yet",
      ),
    );

    let settingsForm: HTMLElement | null = null;
    if (this.showServerSettings) {
      const nameIn = h("input", { class: "input", type: "text", value: cfg.name ?? "" });
      const shutChk = h("input", { type: "checkbox", checked: Boolean(cfg.alertOnShutdown) });
      const recChk = h("input", { type: "checkbox", checked: Boolean(cfg.alertOnRecovery) });
      const gapIn = h("input", { class: "input", type: "number", min: "15", max: "3600", value: String(cfg.outageThresholdSecs ?? 45) });
      const hbUrlIn = h("input", {
        class: "input",
        type: "text",
        value: cfg.heartbeatUrl ?? "",
        placeholder: "https://hc-ping.com/your-uuid (optional Dead Man's Switch)",
      });
      const hbIntIn = h("input", { class: "input", type: "number", min: "30", max: "3600", value: String(cfg.heartbeatIntervalSecs ?? 60) });
      const memIn = h("input", { class: "input", type: "number", min: "50", max: "99", value: cfg.memThresholdPct != null ? String(cfg.memThresholdPct) : "", placeholder: "Off (e.g. 90)" });
      const diskIn = h("input", { class: "input", type: "number", min: "50", max: "99", value: cfg.diskThresholdPct != null ? String(cfg.diskThresholdPct) : "", placeholder: "Off (e.g. 90)" });
      const cpuIn = h("input", { class: "input", type: "number", min: "50", max: "100", value: cfg.cpuThresholdPct != null ? String(cfg.cpuThresholdPct) : "", placeholder: "Off (e.g. 95)" });

      const saveBtn = h("button", { class: "btn btn-primary btn-sm", type: "submit" }, "Save watch settings");
      const form = h(
        "form",
        { class: "mon-upt-form" },
        field("Server display name", nameIn),
        field("Unexpected outage threshold (seconds)", gapIn),
        h(
          "div",
          { class: "mon-upt-field is-full" },
          h("label", { class: "mon-upt-check" }, shutChk, "Alert immediately when this server shuts down or restarts (SIGTERM)"),
          h("label", { class: "mon-upt-check" }, recChk, "Alert when this server comes back online (with exact downtime)"),
        ),
        field("Dead Man's Switch heartbeat URL", hbUrlIn, true),
        field("Heartbeat interval (seconds)", hbIntIn),
        field("Memory warning threshold (%)", memIn),
        field("Disk warning threshold (%)", diskIn),
        field("CPU load warning threshold (%)", cpuIn),
        h("div", { class: "mon-upt-field is-full" }, h("div", { class: "mon-upt-actions" }, saveBtn)),
      );
      form.addEventListener("submit", (e) => {
        e.preventDefault();
        const optNum = (el: HTMLInputElement): number | null => {
          const v = el.value.trim();
          return v === "" ? null : Number(v);
        };
        void this.runAction(saveBtn, async () => {
          this.uptime = await this.ctx.api.put<UptimeOverview>(`${PRO_UPTIME_API}/server`, {
            name: nameIn.value,
            alertOnShutdown: shutChk.checked,
            alertOnRecovery: recChk.checked,
            outageThresholdSecs: Number(gapIn.value || 45),
            heartbeatUrl: hbUrlIn.value,
            heartbeatIntervalSecs: Number(hbIntIn.value || 60),
            memThresholdPct: optNum(memIn),
            diskThresholdPct: optNum(diskIn),
            cpuThresholdPct: optNum(cpuIn),
          });
          this.showServerSettings = false;
          this.ctx.toast.success("Main server uptime watch settings saved.");
          this.render();
        });
      });
      settingsForm = form;
    }

    return h(
      "section",
      { class: "mon-card" },
      h(
        "div",
        { class: "mon-card-head" },
        h("h3", {}, "Main Server Shutdown & Recovery Watch"),
        h("div", { class: "mon-upt-actions" }, testShut, testRec, toggleCfg),
      ),
      h("div", { class: "mon-card-body mon-upt-card-stack" }, rows, settingsForm),
    );
  }

  private renderServerProbeCard(serverMonitors: UptimeMonitor[]): HTMLElement {
    const mainHealthUrl = `${window.location.origin}/healthz`;
    const hasMainMonitor = serverMonitors.some(
      (m) => m.target.trim().replace(/\/+$/, "").toLowerCase() === mainHealthUrl.toLowerCase(),
    );

    const addMainBtn = !hasMainMonitor
      ? h("button", { class: "btn btn-primary btn-sm", type: "button" }, "+ Monitor Main RAST Server")
      : null;
    if (addMainBtn) {
      addMainBtn.addEventListener("click", () =>
        void this.runAction(addMainBtn, async () => {
          this.uptime = await this.ctx.api.post<UptimeOverview>(`${PRO_UPTIME_API}/monitors`, {
            name: `Main RAST Server (${window.location.host})`,
            kind: "http",
            scope: "server",
            target: mainHealthUrl,
            intervalSecs: 60,
            retries: 2,
          });
          this.ctx.toast.success("Main RAST Server health probe enabled.");
          this.render();
        }),
      );
    }

    const list = serverMonitors.length
      ? h(
          "div",
          { class: "mon-upt-list" },
          ...serverMonitors.map((m) => {
            const tone = m.status === "up" ? "is-up" : m.status === "down" ? "is-down" : m.status === "degraded" ? "is-warn" : "is-paused";
            const label = m.status === "up" ? "Up" : m.status === "down" ? "Down" : m.status === "paused" ? "Paused" : m.status === "degraded" ? "Retrying" : "Checking…";
            const checkBtn = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Check now");
            checkBtn.addEventListener("click", () =>
              void this.runAction(checkBtn, async () => {
                this.uptime = await this.ctx.api.post<UptimeOverview>(`${PRO_UPTIME_API}/monitors/${encodeURIComponent(m.id)}/check`, {});
                this.render();
              }),
            );
            const pauseBtn = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, m.paused ? "Resume" : "Pause");
            pauseBtn.addEventListener("click", () =>
              void this.runAction(pauseBtn, async () => {
                this.uptime = await this.ctx.api.patch<UptimeOverview>(`${PRO_UPTIME_API}/monitors/${encodeURIComponent(m.id)}`, {
                  paused: !m.paused,
                });
                this.render();
              }),
            );
            const delBtn = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Remove");
            delBtn.addEventListener("click", () =>
              void this.runAction(delBtn, async () => {
                this.uptime = await this.ctx.api.request<UptimeOverview>("DELETE", `${PRO_UPTIME_API}/monitors/${encodeURIComponent(m.id)}`);
                this.ctx.toast.success(`Removed "${m.name}".`);
                this.render();
              }),
            );
            return h(
              "div",
              { class: "mon-upt-mon" },
              h(
                "div",
                { class: "mon-upt-mon-top" },
                h(
                  "div",
                  { class: "mon-upt-mon-id" },
                  h("span", { class: `mon-upt-dot ${tone}` }),
                  h("div", { class: "mon-upt-mon-text" }, h("strong", {}, m.name), h("span", { class: "mon-upt-mon-target" }, `${m.kind.toUpperCase()} · ${m.target}`)),
                ),
                h(
                  "div",
                  { class: "mon-upt-actions" },
                  h("span", { class: `mon-upt-pill ${tone}` }, label),
                  m.uptimePct != null ? h("span", { class: "mon-upt-pill" }, `${m.uptimePct}%`) : null,
                  m.lastLatencyMs != null ? h("span", { class: "mon-upt-pill" }, `${m.lastLatencyMs} ms`) : null,
                  checkBtn,
                  pauseBtn,
                  delBtn,
                ),
              ),
              renderBars(m.history),
              m.lastError && m.status !== "up" ? h("div", { class: "mon-upt-err" }, m.lastError) : null,
            );
          }),
        )
      : h(
          "div",
          { class: "mon-empty small muted" },
          `Enable an HTTP health probe for ${mainHealthUrl} to track public reachability and response latency of RAST itself.`,
        );

    return h(
      "section",
      { class: "mon-card" },
      h(
        "div",
        { class: "mon-card-head" },
        h("h3", {}, "Main RAST Server Health Probe"),
        h("div", { class: "mon-upt-actions" }, addMainBtn),
      ),
      h("div", { class: "mon-card-body" }, list),
    );
  }

  private renderServerIncidentsCard(serverIncidents: UptimeIncident[]): HTMLElement {
    const clearBtn = h("button", { class: "btn btn-ghost btn-sm", type: "button", disabled: serverIncidents.length === 0 }, "Clear");
    clearBtn.addEventListener("click", () =>
      void this.runAction(clearBtn, async () => {
        this.uptime = await this.ctx.api.request<UptimeOverview>("DELETE", `${PRO_UPTIME_API}/incidents?scope=server`);
        this.ctx.toast.success("Server incident history cleared.");
        this.render();
      }),
    );

    const body = serverIncidents.length
      ? h(
          "div",
          { class: "mon-upt-list" },
          ...serverIncidents.slice(0, 15).map((inc) => {
            const tone = inc.severity === "error" ? "is-down" : inc.severity === "warning" ? "is-warn" : "is-up";
            return h(
              "div",
              { class: "mon-upt-row" },
              h(
                "div",
                { class: "mon-upt-row-main" },
                h("span", { class: `mon-upt-dot ${tone} is-top` }),
                h("div", { class: "mon-upt-row-text" }, h("strong", {}, inc.title), h("span", { class: "small muted" }, inc.detail)),
              ),
              h(
                "div",
                { class: "mon-upt-row-meta small muted" },
                inc.durationSecs != null ? h("span", { class: "mon-upt-pill" }, formatDuration(inc.durationSecs)) : null,
                h("span", {}, fmtTime(inc.resolvedAt ?? inc.startedAt)),
              ),
            );
          }),
        )
      : h("div", { class: "mon-empty small muted" }, "No server incidents recorded yet.");

    return h(
      "section",
      { class: "mon-card" },
      h("div", { class: "mon-card-head" }, h("h3", {}, `Server Incidents (${serverIncidents.length})`), clearBtn),
      h("div", { class: "mon-card-body" }, body),
    );
  }

  private renderChannelsCard(up: UptimeOverview): HTMLElement {
    const addToggle = h(
      "button",
      { class: "btn btn-subtle btn-sm", type: "button" },
      this.showAddChannel ? "Cancel" : "+ Add channel",
    );
    addToggle.addEventListener("click", () => {
      this.showAddChannel = !this.showAddChannel;
      this.render();
    });

    const list = up.channels.length
      ? h(
          "div",
          { class: "mon-upt-list" },
          ...up.channels.map((ch) => {
            const testBtn = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Test");
            testBtn.addEventListener("click", () =>
              void this.runAction(testBtn, async () => {
                await this.ctx.api.post(`${PRO_UPTIME_API}/channels/${encodeURIComponent(ch.id)}/test`, {});
                this.ctx.toast.success(`Test alert sent to "${ch.name}".`);
              }),
            );
            const toggleBtn = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, ch.enabled ? "Disable" : "Enable");
            toggleBtn.addEventListener("click", () =>
              void this.runAction(toggleBtn, async () => {
                this.uptime = await this.ctx.api.patch<UptimeOverview>(`${PRO_UPTIME_API}/channels/${encodeURIComponent(ch.id)}`, {
                  enabled: !ch.enabled,
                });
                this.render();
              }),
            );
            const delBtn = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Remove");
            delBtn.addEventListener("click", () =>
              void this.runAction(delBtn, async () => {
                this.uptime = await this.ctx.api.request<UptimeOverview>("DELETE", `${PRO_UPTIME_API}/channels/${encodeURIComponent(ch.id)}`);
                this.ctx.toast.success(`Removed channel "${ch.name}".`);
                this.render();
              }),
            );
            const detail =
              ch.kind === "telegram"
                ? `Telegram · Chat ${ch.chatId}`
                : ch.kind === "rast"
                  ? "RAST Notification Center (admins)"
                  : `${CHANNEL_LABELS[ch.kind] || ch.kind} · ${ch.target}`;
            return h(
              "div",
              { class: "mon-upt-row" },
              h(
                "div",
                { class: "mon-upt-row-main" },
                h("span", { class: `mon-upt-dot ${ch.enabled ? "is-up" : "is-paused"} is-top` }),
                h("div", { class: "mon-upt-row-text" }, h("strong", {}, ch.name), h("span", { class: "small muted" }, detail)),
              ),
              h("div", { class: "mon-upt-actions" }, testBtn, toggleBtn, delBtn),
            );
          }),
        )
      : h("div", { class: "mon-empty small muted" }, "No alert channels configured.");

    let addForm: HTMLElement | null = null;
    if (this.showAddChannel) {
      const kindIn = h(
        "select",
        { class: "input" },
        h("option", { value: "telegram" }, "Telegram Bot"),
        h("option", { value: "discord" }, "Discord Webhook"),
        h("option", { value: "slack" }, "Slack Webhook"),
        h("option", { value: "webhook" }, "Generic Webhook"),
        h("option", { value: "rast" }, "RAST Notification Center"),
      );
      const nameIn = h("input", { class: "input", type: "text", placeholder: "e.g. Ops Telegram" });
      const targetIn = h("input", { class: "input", type: "text", placeholder: "https://discord.com/api/webhooks/..." });
      const secretIn = h("input", { class: "input", type: "password", placeholder: "Bot token / secret" });
      const chatIn = h("input", { class: "input", type: "text", placeholder: "Telegram Chat ID" });
      const targetWrap = field("Webhook URL", targetIn, true);
      const secretWrap = field("Bot Token / Secret", secretIn);
      const chatWrap = field("Telegram Chat ID", chatIn);
      const sync = () => {
        const k = kindIn.value;
        targetWrap.hidden = k === "telegram" || k === "rast";
        secretWrap.hidden = k === "discord" || k === "slack" || k === "rast";
        chatWrap.hidden = k !== "telegram";
      };
      kindIn.addEventListener("change", sync);
      sync();
      const submitBtn = h("button", { class: "btn btn-primary btn-sm", type: "submit" }, "Save channel");
      const form = h(
        "form",
        { class: "mon-upt-form" },
        field("Type", kindIn),
        field("Name", nameIn),
        targetWrap,
        secretWrap,
        chatWrap,
        h("div", { class: "mon-upt-field is-full" }, h("div", { class: "mon-upt-actions" }, submitBtn)),
      );
      form.addEventListener("submit", (e) => {
        e.preventDefault();
        void this.runAction(submitBtn, async () => {
          this.uptime = await this.ctx.api.post<UptimeOverview>(`${PRO_UPTIME_API}/channels`, {
            name: nameIn.value,
            kind: kindIn.value,
            enabled: true,
            target: targetIn.value,
            secret: secretIn.value,
            chatId: chatIn.value,
          });
          this.showAddChannel = false;
          this.ctx.toast.success(`Alert channel "${nameIn.value.trim()}" added.`);
          this.render();
        });
      });
      addForm = form;
    }

    return h(
      "section",
      { class: "mon-card" },
      h("div", { class: "mon-card-head" }, h("h3", {}, `Alert Channels (${up.channels.length})`), addToggle),
      h("div", { class: "mon-card-body mon-upt-card-stack" }, list, addForm),
    );
  }

  private renderSystemAlertsCard(alerts: AlertsView): HTMLElement {
    const s = alerts.settings;
    const openBtn = h("button", { class: "btn btn-subtle btn-sm", type: "button" }, "Configure in Control Panel");
    openBtn.addEventListener("click", () => this.ctx.openApp("controlpanel", { tab: "alerts" }));

    const activeBox = alerts.active.length
      ? h(
          "div",
          { class: "mon-upt-list" },
          ...alerts.active.map((a) =>
            h(
              "div",
              { class: "mon-upt-row" },
              h(
                "div",
                { class: "mon-upt-row-main" },
                h("span", { class: `mon-upt-dot ${a.severity === "error" ? "is-down" : "is-warn"} is-top` }),
                h("div", { class: "mon-upt-row-text" }, h("strong", {}, a.title)),
              ),
              h("span", { class: "small muted" }, fmtTime(a.since)),
            ),
          ),
        )
      : null;

    const rules = h(
      "div",
      { class: "mon-upt-kv-list" },
      kv("System threshold alerts", s.enabled ? "Enabled" : "Off"),
      kv("CPU rule", s.cpu.enabled ? `Over ${s.cpu.percent}% for ${s.cpu.minutes} min` : "Off"),
      kv("Memory rule", s.memory.enabled ? `Over ${s.memory.percent}% for ${s.memory.minutes} min` : "Off"),
      kv("Disk rule", s.disk.enabled ? `Over ${s.disk.percent}% for ${s.disk.minutes} min` : "Off"),
      kv("Stopped containers", s.containers.enabled ? `Alert after ${s.containers.minutes} min` : "Off"),
    );

    return h(
      "section",
      { class: "mon-card" },
      h("div", { class: "mon-card-head" }, h("h3", {}, "RAST System Alert Rules"), openBtn),
      h("div", { class: "mon-card-body mon-upt-card-stack" }, activeBox, rules),
    );
  }
}

function kv(label: string, value: string | Node): HTMLElement {
  return h("div", { class: "mon-upt-kv" }, h("span", { class: "mon-upt-kv-label" }, label), h("span", { class: "mon-upt-kv-val" }, value));
}

function field(label: string, control: HTMLElement, full = false): HTMLElement {
  return h("div", { class: `mon-upt-field${full ? " is-full" : ""}` }, h("label", {}, label), control);
}
