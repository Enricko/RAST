// Control Panel → Storage: filesystem capacity, storage locations, managed
// content and per-user quota usage.

import { apiErrorMessage } from "../../core/api";
import { codeValue, usageBar } from "../../core/components";
import { h } from "../../core/dom";
import { formatBytes, formatDateTime } from "../../core/format";
import { debounceTask, getRealtime } from "../../core/realtime";
import { iconSvg } from "../../core/icons";
import type { Page, StorageSettings, SystemInfo, User } from "../../core/types";
import { errorMessage } from "../../core/ui";
import { volumes } from "./attention";
import {
  attachTabRealtime,
  disposeTabRealtime,
  quotaCell,
  type TabRenderContext,
} from "./common";
import { emptyList, hint, panelSection, tabStrip, valueRow } from "./panel";

function diskBar(
  disk: { available: boolean; reason?: string; mountPoint?: string; filesystem?: string; totalBytes?: number; usedBytes?: number; availableBytes?: number },
  label: string,
): HTMLElement {
  if (!disk.available) {
    return h(
      "div",
      { class: "disk-block" },
      h("div", { class: "disk-block-title" }, label),
      h("div", { class: "muted small" }, `Unavailable: ${disk.reason ?? "unknown reason"}`),
    );
  }
  return h(
    "div",
    { class: "disk-block" },
    h(
      "div",
      { class: "disk-block-head" },
      h("div", { class: "disk-block-title" }, label),
      h("div", { class: "small muted" }, disk.mountPoint ?? ""),
    ),
    usageBar(disk.usedBytes ?? 0, disk.totalBytes ?? 0),
    h(
      "div",
      { class: "small faint" },
      `${formatBytes(disk.availableBytes)} free${disk.filesystem ? ` · ${disk.filesystem}` : ""}`,
    ),
  );
}

/** The tab an administrator last chose; kept when realtime events redraw the page. */
let adminTab = "overview";

interface OwnUsageResponse {
  quotaBytes: number;
  usedBytes: number;
  trashBytes: number;
  byType: Record<string, number>;
}

async function renderUserStorageTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  let userTab = tab.section === "types" ? "types" : "quota";
  host.replaceChildren();
  actions.replaceChildren();

  let disposed = false;
  let loading = false;
  const content = h("div", { class: "syn-page" });
  host.append(content);

  async function load(silent = false): Promise<void> {
    if (loading || disposed) return;
    loading = true;
    if (!silent) {
      content.replaceChildren(
        h("div", { class: "loading-block" }, h("span", { class: "spinner" }), h("span", { class: "muted" }, "Loading storage usage…")),
      );
    }
    try {
      const me = ctx.store.get().user;
      let usage: OwnUsageResponse | null = null;
      let usageForbidden = false;
      try {
        usage = await ctx.api.get<OwnUsageResponse>("/api/files/usage");
      } catch (err) {
        if (err && typeof err === "object" && "status" in err && (err as { status: number }).status === 403) {
          usageForbidden = true;
        } else {
          throw err;
        }
      }
      if (disposed) return;

      const usedBytes = usage?.usedBytes ?? me?.usedBytes ?? 0;
      const quotaBytes = usage?.quotaBytes ?? me?.quotaBytes ?? 0;
      const trashBytes = usage?.trashBytes ?? 0;
      const unlimited = !quotaBytes || quotaBytes <= 0;
      const remaining = unlimited ? null : Math.max(0, quotaBytes - usedBytes);

      const quotaRows: Array<Node | null> = [
        hint("How much room your account has for files, and how much of it is used. An administrator sets the limit."),
        valueRow("Used", formatBytes(usedBytes)),
        valueRow("Quota", unlimited ? "Unlimited" : formatBytes(quotaBytes)),
        remaining !== null ? valueRow("Available", formatBytes(remaining)) : null,
        usage ? valueRow("Recycle bin", formatBytes(trashBytes)) : null,
        unlimited
          ? hint("Your account has no storage limit set by an administrator.")
          : usageBar(usedBytes, quotaBytes),
      ];

      const breakdownRows: Array<Node> = [hint("Which kinds of files take the most room in your home folder, so you know what to clean up first.")];
      if (usageForbidden) {
        breakdownRows.push(
          emptyList("Detailed file breakdown is unavailable because File Station access is disabled for your account."),
        );
      } else if (usage) {
        const entries = Object.entries(usage.byType ?? {})
          .filter(([, bytes]) => bytes > 0)
          .sort((a, b) => b[1] - a[1]);
        if (entries.length === 0) {
          breakdownRows.push(emptyList("No files in your home folder yet."));
        } else {
          for (const [kind, bytes] of entries) {
            breakdownRows.push(valueRow(kind.charAt(0).toUpperCase() + kind.slice(1), formatBytes(bytes)));
          }
        }
      }

      const sections = [
        { id: "quota", label: "Quota & usage", body: [panelSection("Quota & usage", quotaRows)] },
        { id: "types", label: "File types", body: [panelSection("Breakdown by file type", breakdownRows)] },
      ];
      if (!sections.some((entry) => entry.id === userTab)) userTab = "quota";
      const body = h("div", { class: "syn-body" });
      const paint = (): void => body.replaceChildren(...(sections.find((entry) => entry.id === userTab)?.body ?? []));
      const strip = tabStrip(sections, userTab, (id) => {
        userTab = id;
        strip.set(id);
        ctx.saveState({ tab: "storage", section: id });
        paint();
      });
      paint();
      content.replaceChildren(strip.el, body);
    } catch (error) {
      if (disposed) return;
      content.replaceChildren(
        h(
          "div",
          { class: "error-state" },
          h("div", { class: "error-title" }, "Could not load storage usage"),
          h("div", { class: "error-detail" }, apiErrorMessage(error)),
          h("button", { class: "btn btn-sm", type: "button", onClick: () => void load() }, "Retry"),
        ),
      );
    } finally {
      loading = false;
    }
  }

  await load();
  const realtime = getRealtime(ctx.events);
  const refresh = debounceTask(() => void load(true), 800);
  const userId = ctx.store.get().user?.id;
  const stops = [
    realtime.on<{ userId?: number }>("file.quota", (data) => {
      if (!data?.userId || data.userId === userId) refresh.run();
    }),
    realtime.on<{ userId?: number }>("user.changed", (data) => {
      if (!data?.userId || data.userId === userId) refresh.run();
    }),
    realtime.onResync(() => refresh.run()),
  ];
  return () => {
    disposed = true;
    refresh.cancel();
    for (const stop of stops) stop();
  };
}

export async function renderStorageTab(tab: TabRenderContext): Promise<() => void> {
  if (!tab.ctx.store.isAdmin()) {
    return renderUserStorageTab(tab);
  }
  await drawStorage(tab, false);
  return () => disposeTabRealtime(tab.host);
}

/** `live`: a refresh, which leaves the page as it is when it fails. */
async function drawStorage(tab: TabRenderContext, live: boolean): Promise<void> {
  const { ctx, host } = tab;
  const results = await Promise.allSettled([
    ctx.api.get<SystemInfo>("/api/system/info"),
    ctx.api.get<StorageSettings>("/api/settings/storage"),
    ctx.api.get<Page<User>>("/api/users", { page: 1, perPage: 100 }),
  ]);
  const info = results[0].status === "fulfilled" ? results[0].value : null;
  const storage = results[1].status === "fulfilled" ? results[1].value : null;
  const usersPage = results[2].status === "fulfilled" ? results[2].value : null;
  const firstError = results.find((result) => result.status === "rejected");
  // Left while it loaded: nothing to draw, and no live updates to set up.
  if (live && !host.isConnected) return;
  if (!info && !storage) {
    if (live) return;
    throw new Error(
      firstError && firstError.status === "rejected" ? apiErrorMessage(firstError.reason) : "Storage data unavailable",
    );
  }

  const STORAGE_TABS = [
    { id: "overview", label: "Overview" },
    { id: "locations", label: "Locations" },
    { id: "usage", label: "Usage by account" },
  ];
  const requested = STORAGE_TABS.some((entry) => entry.id === tab.section) ? (tab.section as string) : null;
  if (requested) adminTab = requested;
  if (!STORAGE_TABS.some((entry) => entry.id === adminTab)) adminTab = "overview";

  // Overview ---------------------------------------------------------------
  const capacityChildren: Array<Node> = [
    hint("How full the disks are that hold RAST's files and its own data. Free space running low stops uploads, so check here first."),
  ];
  // One bar when RAST's files and its own data are on the same disk.
  if (info) {
    for (const { label, disk } of volumes(storage ? { storage: storage.filesystem, dataDisk: info.dataDisk } : info)) {
      capacityChildren.push(diskBar(disk, label));
    }
  } else if (storage) capacityChildren.push(diskBar(storage.filesystem, "Storage volume"));
  if (capacityChildren.length === 1) capacityChildren.push(emptyList("Capacity information is unavailable."));

  const overview: Node[] = [panelSection("Capacity", capacityChildren)];
  if (storage) {
    const homeNames = storage.homes.slice(0, 12);
    overview.push(
      panelSection("Managed content", [
        hint("What RAST stores for your accounts: personal home folders and folders shared between people."),
        valueRow("Files on disk", formatBytes(storage.usedBytes)),
        valueRow("User homes", String(storage.homes.length)),
        valueRow("Shared folders", String(storage.sharedFolders.length)),
        homeNames.length > 0
          ? h(
              "div",
              { class: "chip-row" },
              ...homeNames.map((name) => h("span", { class: "chip" }, iconSvg("folder", 13), name)),
              storage.homes.length > homeNames.length
                ? h("span", { class: "chip chip-more" }, `+${storage.homes.length - homeNames.length} more`)
                : null,
            )
          : hint("No user home directories found."),
      ]),
    );
  }

  // Locations --------------------------------------------------------------
  const locationRows: Array<Node> = [
    hint("The folders on the server where RAST keeps everything. Useful when you back up, move or look for files by hand."),
  ];
  if (storage) {
    const rows: Array<[string, string]> = [
      ["Data directory", storage.dataDir],
      ["Storage directory", storage.storageDir],
      ["User homes", storage.homesDir],
      ["Shared folders", storage.sharedDir],
      ["Recycle bin", storage.trashDir],
    ];
    for (const [label, value] of rows) locationRows.push(valueRow(label, codeValue(value || "—")));
  } else if (info) {
    const server = info.server;
    const pick = (key: string): string => {
      const value = server[key];
      return typeof value === "string" ? value : "—";
    };
    locationRows.push(
      valueRow("Data directory", codeValue(pick("dataDir"))),
      valueRow("Storage directory", codeValue(pick("storageDir"))),
      h("div", { class: "banner banner-warn" }, "Detailed storage locations require the /api/settings/storage endpoint."),
    );
  }
  const locations: Node[] = [panelSection("Locations", locationRows)];

  // Usage by account -------------------------------------------------------
  const usage: Node[] = [
    panelSection("Quotas", [
      hint(
        "Each account has a storage quota (0 means unlimited). RAST blocks uploads, copies and restores that would go over a quota, so nobody can fill the disk by accident.",
      ),
      h(
        "div",
        { class: "syn-toolbar" },
        h(
          "button",
          { class: "btn btn-sm", type: "button", onClick: () => ctx.openApp("controlpanel", { tab: "users" }) },
          iconSvg("users", 15),
          "Manage users & quotas",
        ),
      ),
    ]),
  ];
  if (usersPage) {
    const sorted = [...usersPage.items].sort((a, b) => b.usedBytes - a.usedBytes);
    const tableBody = h("tbody");
    for (const user of sorted) {
      tableBody.appendChild(
        h(
          "tr",
          {},
          h(
            "td",
            {},
            h(
              "div",
              { class: "user-cell" },
              h("span", { class: "avatar avatar-sm" }, (user.displayName || user.username).slice(0, 1).toUpperCase()),
              h(
                "span",
                { class: "user-cell-text" },
                h("span", { class: "user-cell-name" }, user.displayName || user.username),
                h("span", { class: "user-cell-id small faint" }, `@${user.username}`),
              ),
            ),
          ),
          h("td", {}, quotaCell(user)),
          h("td", { class: "num small" }, formatBytes(user.usedBytes)),
          h("td", { class: "hide-sm small muted" }, user.lastLoginAt ? formatDateTime(user.lastLoginAt) : "Never"),
        ),
      );
    }
    const table = h(
      "table",
      { class: "table" },
      h("thead", {}, h("tr", {}, h("th", {}, "User"), h("th", {}, "Quota usage"), h("th", { class: "num" }, "Used"), h("th", { class: "hide-sm" }, "Last sign-in"))),
      tableBody,
    );
    usage.push(
      panelSection("Per-user usage", [
        hint(
          usersPage.total > usersPage.items.length
            ? `Who uses the most space. Showing the first ${usersPage.items.length} of ${usersPage.total} accounts.`
            : `Who uses the most space, largest first (${usersPage.items.length} account${usersPage.items.length === 1 ? "" : "s"}).`,
        ),
        h("div", { class: "table-wrap" }, table),
      ]),
    );
  } else if (firstError && firstError.status === "rejected") {
    usage.push(
      panelSection("Per-user usage", [
        h("div", { class: "error-state inline-state" }, h("div", { class: "error-detail" }, errorMessage(firstError.reason))),
      ]),
    );
  }

  const panes: Record<string, Node[]> = { overview, locations, usage };
  const body = h("div", { class: "syn-body" }, ...panes[adminTab]!);
  const strip = tabStrip(STORAGE_TABS, adminTab, (id) => {
    adminTab = id;
    strip.set(id);
    ctx.saveState({ tab: "storage", section: id });
    body.replaceChildren(...panes[id]!);
  });
  host.replaceChildren(h("div", { class: "syn-page" }, strip.el, body));

  // Realtime: quota/file/account events change the numbers shown here. Views
  // refetch in place (debounced); there is no routine Refresh button.
  attachTabRealtime(host, () => {
    const realtime = getRealtime(ctx.events);
    const refresh = debounceTask(() => {
      void drawStorage(tab, true);
    }, 1200);
    const unsubscribers = [
      realtime.on("file.quota", () => refresh.run()),
      realtime.on("user.changed", () => refresh.run()),
      realtime.on("settings.changed", () => refresh.run()),
      realtime.on<{ action?: string }>("audit.created", (data) => {
        const action = typeof data?.action === "string" ? data.action : "";
        if (action.startsWith("file.") || action.startsWith("share.") || action.startsWith("user.")) {
          refresh.run();
        }
      }),
      realtime.onResync(() => refresh.run()),
    ];
    return () => {
      refresh.cancel();
      for (const unsubscribe of unsubscribers) unsubscribe();
    };
  });
}
