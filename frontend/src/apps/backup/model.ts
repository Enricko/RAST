// Backup Center: what the window says about the backups, without a DOM.

import { formatBytes, formatClock, relativeTime } from "../../core/format";
import type { BackupRemoteConfig, BackupSchedule } from "../../core/types";

/** `summary` of GET /api/backups. */
export interface BackupSummary {
  totalBytes: number;
  newest: { at: number; sizeBytes: number } | null;
  /** The last attempt, when it failed and nothing worked since. */
  failure: { at: number; error: string } | null;
}

export interface Health {
  tone: "ok" | "warn" | "bad";
  title: string;
  text: string;
  /** What helps now. */
  action?: "create" | "enable";
}

const HOUR = 3_600_000;
const EVERY: Record<string, number> = { hourly: HOUR, daily: 24 * HOUR, weekly: 7 * 24 * HOUR };
const WEEKDAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

const SCOPE_NAMES: Record<string, string> = {
  db: "Database",
  config: "Configuration",
  users: "User files",
  apps: "Container apps",
  system: "Full server",
};

export function scopeNames(scopes: string[] | undefined): string {
  return (scopes ?? []).map((scope) => SCOPE_NAMES[scope] ?? scope).join(", ");
}

/** "today at 03:00", "tomorrow at 03:00", "on Sunday at 03:00". */
export function whenText(ts: number, now = Date.now()): string {
  const day = (time: number): number => new Date(time).setHours(0, 0, 0, 0);
  const days = Math.round((day(ts) - day(now)) / (24 * HOUR));
  const clock = `at ${formatClock(ts)}`;
  if (days === 0) return `today ${clock}`;
  if (days === 1) return `tomorrow ${clock}`;
  if (days === -1) return `yesterday ${clock}`;
  const date = new Date(ts);
  if (Math.abs(days) < 7) return `on ${WEEKDAYS[date.getDay()]} ${clock}`;
  return `on ${date.toLocaleDateString(undefined, { day: "numeric", month: "long", ...(date.getFullYear() === new Date(now).getFullYear() ? {} : { year: "numeric" }) })} ${clock}`;
}

const capital = (text: string): string => text.charAt(0).toUpperCase() + text.slice(1);

/** The title of a backup: when it was made. */
export function madeText(ts: number, now = Date.now()): string {
  return capital(whenText(ts, now).replace(/^on /, "").replace(/ at (?=\S+$)/, ", "));
}

/** Whether the server is backed up, in a line. */
export function health(schedule: BackupSchedule | null, summary: BackupSummary, now = Date.now()): Health {
  const { newest, failure } = summary;
  const last = newest ? `The last backup is from ${relativeTime(newest.at)} (${formatBytes(newest.sizeBytes)}).` : "";
  if (failure) {
    return { tone: "bad", title: "The last backup failed", text: [`${capital(whenText(failure.at, now))}${failure.error ? `: ${failure.error.replace(/\.$/, "")}` : ""}.`, last].filter(Boolean).join(" "), action: "create" };
  }
  if (!schedule?.enabled) {
    if (!newest) return { tone: "bad", title: "Nothing is backed up yet", text: "Turn on automatic backups: every day, by themselves.", action: "enable" };
    return { tone: "warn", title: "Automatic backups are off", text: last, action: "enable" };
  }
  const next = schedule.nextRunAt > now ? `The next one is made ${whenText(schedule.nextRunAt, now)}.` : "The next one starts in a moment.";
  if (!newest) return { tone: "ok", title: "Automatic backups are on", text: next, action: "create" };
  // One may be missed (the server was off); more than that is worth a look.
  if (now - newest.at > (EVERY[schedule.frequency] ?? 24 * HOUR) * 2.1) return { tone: "warn", title: `The last backup is from ${relativeTime(newest.at)}`, text: next, action: "create" };
  return { tone: "ok", title: "Your server is backed up", text: `${last} ${next}` };
}

/** "Every day at 03:00, kept for 7 days". */
export function scheduleText(schedule: BackupSchedule): string {
  const at = /^\d{2}:\d{2}/.test(schedule.timeOfDay) ? ` at ${schedule.timeOfDay.slice(0, 5)}` : "";
  const every = schedule.frequency === "hourly" ? "Every hour" : schedule.frequency === "weekly" ? `Every ${WEEKDAYS[schedule.weekday] ?? "week"}${at}` : `Every day${at}`;
  const days = schedule.retentionDays ?? 7;
  return `${every}, kept for ${days} day${days === 1 ? "" : "s"} (up to ${schedule.retentionCount})`;
}

/** Copies on another server: where, and whether the last one arrived. */
export function remoteText(remote: BackupRemoteConfig | null, now = Date.now()): { tone: "ok" | "warn" | "off"; text: string } {
  if (!remote?.enabled || !remote.bucket) return { tone: "off", text: "Backups are on this server only. A copy elsewhere helps when its disk fails." };
  const where = `${remote.bucket}${remote.prefix ? `/${remote.prefix}` : ""}`;
  if (remote.lastError) return { tone: "warn", text: `The last copy to ${where} failed: ${remote.lastError}` };
  const how = remote.autoUpload ? "Every backup is copied" : "Copied when you choose to";
  return { tone: "ok", text: `${how} to ${where}${remote.lastUploadAt ? `, last ${whenText(remote.lastUploadAt, now)}` : ""}` };
}
