// What needs somebody's attention, for the Control Panel's start page: a few
// things the pages behind it know. No page here, so the tests can import it.

import { formatBytes } from "../../core/format";
import type { ComponentStatusResponse, DiskUsage, SystemInfo, UpdateView, User } from "../../core/types";
import { heldFacts, heldWord, type Held } from "./overload-words";

export interface Need {
  tone: "error" | "warn" | "info";
  title: string;
  detail: string;
  /** Where it is dealt with. */
  tab: string;
  section?: string;
}

/** What the pages' own endpoints answered; what failed is left out. */
export interface Facts {
  alerts?: { active: Array<{ key: string; title: string; severity: string }> };
  overload?: { holds: Held[] };
  update?: Pick<UpdateView, "available" | "latest" | "current" | "running">;
  certificates?: { items: Array<{ host: string; status: string; daysLeft: number | null }> };
  info?: Pick<SystemInfo, "storage" | "dataDisk">;
  components?: Pick<ComponentStatusResponse, "components">;
  users?: Array<Pick<User, "username" | "displayName" | "usedBytes" | "quotaBytes">>;
}

/** A disk this full needs a look, and an account this close to its quota. */
const DISK_FULL = 0.9;
const QUOTA_FULL = 0.95;

function fullness(disk: DiskUsage): number {
  return disk.available && disk.totalBytes ? (disk.usedBytes ?? 0) / disk.totalBytes : 0;
}

/** The disks RAST is on; one when its files and its data share it. */
export function volumes(info: Pick<SystemInfo, "storage" | "dataDisk">): Array<{ label: string; disk: DiskUsage }> {
  const { storage, dataDisk } = info;
  const same = storage.available && dataDisk.available && Boolean(storage.mountPoint) && storage.mountPoint === dataDisk.mountPoint;
  return same
    ? [{ label: "Files and RAST's own data", disk: storage }]
    : [
        { label: "Storage volume", disk: storage },
        { label: "Data volume", disk: dataDisk },
      ];
}

function accountsNearQuota(users: NonNullable<Facts["users"]>): Need[] {
  const near = users.filter((user) => user.quotaBytes > 0 && user.usedBytes / user.quotaBytes >= QUOTA_FULL);
  const [first] = near;
  if (!first) return [];
  return [
    {
      tone: "warn",
      title:
        near.length === 1
          ? `${first.displayName || first.username} is almost out of space`
          : `${near.length} accounts are almost out of space`,
      detail:
        near.length === 1
          ? `${formatBytes(first.usedBytes)} of ${formatBytes(first.quotaBytes)} used`
          : near.map((user) => user.displayName || user.username).slice(0, 4).join(", ") + (near.length > 4 ? ", …" : ""),
      tab: "users",
    },
  ];
}

/** The list, the most pressing first. */
export function needsAttention(facts: Facts): Need[] {
  const needs: Need[] = [];
  const alerts = facts.alerts?.active ?? [];
  for (const alert of alerts) {
    needs.push({
      tone: alert.severity === "error" ? "error" : "warn",
      title: alert.title,
      detail: "An alert is on",
      tab: "alerts",
    });
  }
  // A program that only lets others go first loses nothing.
  for (const held of facts.overload?.holds.filter((one) => one.kind !== "processor") ?? []) {
    needs.push({ tone: "warn", title: `${held.who}: ${heldWord(held).toLowerCase()}`, detail: heldFacts(held), tab: "overload" });
  }
  for (const part of facts.components?.components ?? []) {
    if (part.status === "error") needs.push({ tone: "error", title: `${part.name} has a problem`, detail: part.detail, tab: "components" });
  }
  // The disk alert says the same, when it is on.
  if (facts.info && !alerts.some((alert) => alert.key.startsWith("disk"))) {
    for (const { label, disk } of volumes(facts.info)) {
      const full = fullness(disk);
      if (full < DISK_FULL) continue;
      needs.push({
        tone: full >= 0.97 ? "error" : "warn",
        title: `${label}: ${Math.floor(full * 100)}% full`,
        detail: `${formatBytes(disk.availableBytes ?? 0)} left`,
        tab: "storage",
      });
    }
  }
  for (const item of facts.certificates?.items ?? []) {
    if (item.status !== "expired" && item.status !== "critical" && item.status !== "warning") continue;
    const days = item.daysLeft ?? 0;
    needs.push({
      tone: item.status === "warning" ? "warn" : "error",
      title: item.status === "expired" ? `The certificate of ${item.host} expired` : `The certificate of ${item.host} expires soon`,
      detail: item.status === "expired" ? "Browsers warn people who open it" : days < 1 ? "Less than a day left" : `${days} day${days === 1 ? "" : "s"} left`,
      tab: "security",
      section: "certificate",
    });
  }
  needs.push(...accountsNearQuota(facts.users ?? []));
  const { update } = facts;
  if (update?.available && update.latest && !update.running) {
    needs.push({ tone: "info", title: `RAST ${update.latest.version} is ready to install`, detail: `This server runs ${update.current}`, tab: "update" });
  }
  const order = { error: 0, warn: 1, info: 2 };
  return needs.sort((a, b) => order[a.tone] - order[b.tone]);
}

/** The same for an account that is not an administrator: its own space. */
export function ownNeeds(user: Pick<User, "usedBytes" | "quotaBytes"> | null | undefined): Need[] {
  if (!user || user.quotaBytes <= 0 || user.usedBytes / user.quotaBytes < QUOTA_FULL) return [];
  return [
    {
      tone: "warn",
      title: "Your space is almost full",
      detail: `${formatBytes(user.usedBytes)} of ${formatBytes(user.quotaBytes)} used. Empty the recycle bin or ask an administrator for more.`,
      tab: "storage",
    },
  ];
}
