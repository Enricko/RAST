// Control Panel → Components: component health, host resources, database and
// job counts. Realtime events refresh the affected numbers; there is no routine
// Refresh button or polling timer.

import { apiErrorMessage } from "../../core/api";
import { badge, card, codeValue, statusBadge, usageBar } from "../../core/components";
import { debounceTask, getRealtime } from "../../core/realtime";
import { h } from "../../core/dom";
import { formatBytes, formatDateTime, formatDuration, formatTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import type { ComponentStatusResponse, SystemInfo, SystemSummary } from "../../core/types";
import { pageIntro, scrollToSection, type TabRenderContext } from "./common";
import { emptyList, hint, panelSection, tabStrip, valueRow } from "./panel";

export async function renderComponentsTab(tab: TabRenderContext): Promise<(() => void) | void> {
  const { ctx, host, actions } = tab;
  host.replaceChildren();
  actions.replaceChildren();

  let lastUpdated: number | null = null;
  let loading = false;
  let disposed = false;

  const isAdmin = ctx.store.isAdmin();

  // The Control Panel header already names the page; no second heading.
  const intro = pageIntro(
    null,
    isAdmin
      ? "Live health of RAST internals plus host resources and database footprint."
      : "Read-only health status of RAST services and basic server information.",
  );

  const lastUpdatedLabel = h("span", { class: "small muted" });
  const toolbar = h(
    "div",
    { class: "cp-toolbar" },
    h("div", { class: "cp-toolbar-spacer" }),
    lastUpdatedLabel,
  );
  const content = h("div", { class: "components-content" });
  // Administrators get tabs at the top and the time in the header, like Network.
  if (isAdmin) {
    actions.replaceChildren(lastUpdatedLabel);
    host.append(content);
  } else {
    host.append(intro, toolbar, content);
  }

  async function load(silent = false): Promise<void> {
    if (loading || disposed) return;
    loading = true;
    if (!silent) {
      content.replaceChildren(h("div", { class: "loading-block" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading component health…")));
    }
    try {
      if (isAdmin) {
        const [components, info] = await Promise.all([
          ctx.api.get<ComponentStatusResponse>("/api/system/components"),
          ctx.api.get<SystemInfo>("/api/system/info"),
        ]);
        if (disposed) return;
        lastUpdated = Date.now();
        render(components, info);
      } else {
        const [components, summary] = await Promise.all([
          ctx.api.get<ComponentStatusResponse>("/api/system/components"),
          ctx.api.get<SystemSummary>("/api/system/summary"),
        ]);
        if (disposed) return;
        lastUpdated = Date.now();
        renderUser(components, summary);
      }
      lastUpdatedLabel.textContent = `Updated ${formatTime(lastUpdated)}`;
    } catch (error) {
      if (disposed) return;
      lastUpdatedLabel.textContent = "";
      content.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, "Could not load component health"),
          h("div", { class: "error-detail" }, apiErrorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void load() }, "Retry"),
        ),
      );
    } finally {
      loading = false;
    }
  }

  // Administrators: tabs Health, Host resources and Database, like Network.
  const COMPONENT_TABS = [
    { id: "health", label: "Component health" },
    { id: "resources", label: "Host resources" },
    { id: "database", label: "Database" },
  ];
  let currentTab = COMPONENT_TABS.some((t) => t.id === tab.section) ? (tab.section as string) : "health";
  let last: { components: ComponentStatusResponse; info: SystemInfo } | null = null;
  const tabBody = h("div", { class: "syn-body" });
  const tabs = tabStrip(COMPONENT_TABS, currentTab, (id) => {
    currentTab = id;
    tabs.set(id);
    ctx.saveState({ tab: "components", section: id });
    if (last) paint(last.components, last.info);
  });

  function render(components: ComponentStatusResponse, info: SystemInfo): void {
    last = { components, info };
    if (!tabBody.isConnected) content.replaceChildren(h("div", { class: "syn-page" }, tabs.el, tabBody));
    paint(components, info);
  }

  function paint(components: ComponentStatusResponse, info: SystemInfo): void {
    const parts = currentTab === "resources" ? resourcesTab(info) : currentTab === "database" ? databaseTab(components, info) : healthTab(components);
    const scroller = host.closest<HTMLElement>(".cp-content");
    const top = scroller?.scrollTop ?? 0;
    tabBody.replaceChildren(...parts);
    if (scroller) scroller.scrollTop = top;
  }

  function healthTab(components: ComponentStatusResponse): HTMLElement[] {
    const sorted = [...components.components].sort((a, b) => {
      const weight: Record<string, number> = { error: 0, warning: 1, ok: 2, disabled: 3 };
      return (weight[a.status] ?? 4) - (weight[b.status] ?? 4);
    });
    const failing = components.components.filter((component) => component.status === "error").length;
    const warnings = components.components.filter((component) => component.status === "warning").length;
    const healthy = components.components.filter((component) => component.status === "ok").length;
    return [
      panelSection("Summary", [
        hint("Live health of RAST's own parts. The list follows jobs, backups, apps and settings by itself."),
        valueRow(
          "Overall",
          failing > 0 ? `${failing} component${failing === 1 ? "" : "s"} failing` : warnings > 0 ? `${warnings} warning${warnings === 1 ? "" : "s"}` : "All components healthy",
        ),
        valueRow("Healthy", `${healthy} of ${components.components.length}`),
      ]),
      panelSection("Components", [
        sorted.length
          ? h(
              "div",
              { class: "component-list" },
              ...sorted.map((component) =>
                h(
                  "div",
                  { class: `component-row component-${component.status}` },
                  h("span", { class: "component-dot", ariaHidden: true }),
                  h(
                    "div",
                    { class: "component-main" },
                    h("div", { class: "component-name" }, component.name),
                    h("div", { class: "component-detail small muted" }, component.detail || "—"),
                  ),
                  statusBadge(component.status),
                ),
              ),
            )
          : emptyList("No components reported."),
      ]),
    ];
  }

  function resourcesTab(info: SystemInfo): HTMLElement[] {
    const memoryTotal = info.host.memoryTotalBytes;
    const memoryUsed = Math.max(0, memoryTotal - info.host.memoryAvailableBytes);
    return [
      panelSection("Host", [
        valueRow("Server", `${info.host.hostname} · ${info.host.os}`),
        valueRow("Kernel", info.host.kernel),
        valueRow("RAST version", info.version),
        valueRow("Server ID", codeValue(info.serverId, { copyLabel: "Copy the server ID" })),
        valueRow("Server time", formatDateTime(info.serverTime)),
      ]),
      panelSection("Resources", [
        hint("How much of the server's memory and disk space is in use."),
        memoryTotal > 0
          ? h(
              "div",
              { class: "resource-row" },
              h(
                "div",
                { class: "resource-head" },
                h("span", { class: "resource-label" }, iconSvg("memory", 15), "Memory"),
                h("span", { class: "small muted" }, `${formatBytes(memoryUsed)} / ${formatBytes(memoryTotal)}`),
              ),
              usageBar(memoryUsed, memoryTotal),
            )
          : hint("Memory information unavailable."),
        h(
          "div",
          { class: "resource-row" },
          h(
            "div",
            { class: "resource-head" },
            h("span", { class: "resource-label" }, iconSvg("cpu", 15), "CPU"),
            h("span", { class: "small muted" }, `${info.host.cpuCount} core${info.host.cpuCount === 1 ? "" : "s"}`),
          ),
          h("div", { class: "small muted" }, `Uptime ${formatDuration(info.host.uptimeSecs)} · ${info.host.arch}`),
        ),
        diskRow("Storage disk", info.storage),
        diskRow("Data disk", info.dataDisk),
      ]),
    ];
  }

  function databaseTab(components: ComponentStatusResponse, info: SystemInfo): HTMLElement[] {
    return [
      panelSection("Database", [
        hint("RAST keeps its accounts, settings and history in one SQLite database."),
        valueRow("Database size", formatBytes(info.database.totalBytes)),
        valueRow("Write-ahead log (WAL)", formatBytes(info.database.walBytes)),
      ]),
      panelSection("Records", [
        valueRow("Users", String(info.counts.users)),
        valueRow("Administrators", String(info.counts.admins)),
        valueRow("Managed apps", String(info.counts.managedApps)),
        valueRow("Jobs running", String(components.jobsRunning)),
      ]),
    ];
  }

  function renderUser(components: ComponentStatusResponse, summary: SystemSummary): void {
    content.replaceChildren();
    const grid = h("div", { class: "cp-grid" });

    const healthList = h("div", { class: "component-list" });
    const sorted = [...components.components].sort((a, b) => {
      const weight: Record<string, number> = { error: 0, warning: 1, ok: 2, disabled: 3 };
      return (weight[a.status] ?? 4) - (weight[b.status] ?? 4);
    });
    for (const component of sorted) {
      healthList.appendChild(
        h(
          "div",
          { class: `component-row component-${component.status}` },
          h("span", { class: "component-dot", ariaHidden: true }),
          h(
            "div",
            { class: "component-main" },
            h("div", { class: "component-name" }, component.name),
            h("div", { class: "component-detail small muted" }, component.detail || "—"),
          ),
          statusBadge(component.status),
        ),
      );
    }
    if (sorted.length === 0) {
      healthList.appendChild(h("div", { class: "table-empty" }, "No components reported."));
    }
    grid.appendChild(
      card({
        title: "Component health",
        subtitle: `${components.components.filter((component) => component.status === "ok").length} of ${components.components.length} healthy`,
        actions: badge("Read-only", "neutral"),
        children: [healthList],
      }),
    );

    grid.appendChild(
      card({
        title: "System info",
        subtitle: `${summary.product} ${summary.version}`,
        children: [
          h(
            "div",
            { class: "stat-row" },
            statInline("Operating system", summary.host.os || "Linux"),
            statInline("Architecture", summary.host.arch),
            statInline("CPU cores", String(summary.host.cpuCount)),
            statInline("Uptime", formatDuration(summary.host.uptimeSecs)),
            statInline("Your active jobs", String(components.jobsRunning)),
          ),
          h(
            "div",
            { class: "small faint", style: "margin-top:10px" },
            `Server time ${formatTime(summary.serverTime)}`,
          ),
        ],
      }),
    );

    const failing = components.components.filter((component) => component.status === "error").length;
    const warnings = components.components.filter((component) => component.status === "warning").length;
    grid.appendChild(
      h(
        "div",
        { class: "cp-span-2 component-summary" },
        h(
          "div",
          { class: `summary-pill${failing > 0 ? " is-error" : warnings > 0 ? " is-warn" : " is-ok"}` },
          failing > 0
            ? `${failing} component${failing === 1 ? "" : "s"} failing`
            : warnings > 0
              ? `${warnings} warning${warnings === 1 ? "" : "s"}`
              : "All components healthy",
        ),
        h("div", { class: "small muted" }, `Updated ${lastUpdated ? formatDateTime(lastUpdated) : "—"}`),
      ),
    );
    content.appendChild(grid);
  }

  function diskRow(label: string, disk: SystemInfo["storage"]): HTMLElement {
    if (!disk.available) {
      return h(
        "div",
        { class: "resource-row" },
        h("div", { class: "resource-head" }, h("span", { class: "resource-label" }, iconSvg("disk", 15), label), h("span", { class: "small muted" }, "unavailable")),
        h("div", { class: "small faint" }, disk.reason ?? ""),
      );
    }
    return h(
      "div",
      { class: "resource-row" },
      h(
        "div",
        { class: "resource-head" },
        h("span", { class: "resource-label" }, iconSvg("disk", 15), label),
        h("span", { class: "small muted" }, `${formatBytes(disk.usedBytes)} / ${formatBytes(disk.totalBytes)}`),
      ),
      usageBar(disk.usedBytes ?? 0, disk.totalBytes ?? 0),
    );
  }

  function statInline(label: string, value: string): HTMLElement {
    return h(
      "div",
      { class: "stat-inline" },
      h("div", { class: "stat-label" }, label),
      h("div", { class: "stat-value-sm" }, value),
    );
  }

  await load();
  scrollToSection(host, tab.section);

  // Realtime: jobs, backups, apps, docker, settings and account changes all
  // affect something shown here. Progress events are ignored on purpose.
  const realtime = getRealtime(ctx.events);
  const refresh = debounceTask(() => void load(true), 600);
  const unsubscribers: Array<() => void> = [
    realtime.on("job.queued", () => refresh.run()),
    realtime.on("job.start", () => refresh.run()),
    realtime.on("job.done", () => refresh.run()),
    realtime.on("job.failed", () => refresh.run()),
    realtime.on("job.cancelled", () => refresh.run()),
    realtime.on("backup.changed", () => refresh.run()),
    realtime.on("app.changed", () => refresh.run()),
    realtime.on("docker.changed", () => refresh.run()),
    realtime.on("settings.changed", () => refresh.run()),
    realtime.on("user.changed", () => refresh.run()),
    realtime.onResync(() => refresh.run()),
  ];

  return () => {
    disposed = true;
    refresh.cancel();
    for (const unsubscribe of unsubscribers) unsubscribe();
  };
}
