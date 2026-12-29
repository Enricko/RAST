// Resource Monitor: pure helpers for the views (no DOM), so tests can prove
// them without a browser. The app (index.ts) renders what these return.

import type {
  ComponentHealth,
  MonitorDisk,
  MonitorHost,
  MonitorProcess,
  MonitorSnapshot,
} from "../../core/types";

/** The periods a chart can show; `1h` is live (5-second samples). */
export type RangeId = "1h" | "24h" | "7d" | "30d";

export const RANGES: ReadonlyArray<{ id: RangeId; label: string; spanMs: number }> = [
  { id: "1h", label: "1 hour", spanMs: 3_600_000 },
  { id: "24h", label: "24 hours", spanMs: 86_400_000 },
  { id: "7d", label: "7 days", spanMs: 7 * 86_400_000 },
  { id: "30d", label: "30 days", spanMs: 30 * 86_400_000 },
];

export function rangeSpan(id: RangeId): number {
  return RANGES.find((r) => r.id === id)?.spanMs ?? 3_600_000;
}

export function isRangeId(value: unknown): value is RangeId {
  return RANGES.some((r) => r.id === value);
}

/** Points shown per chart: enough for a smooth line, cheap to draw. */
export const CHART_POINTS = 240;

/** A chart's data: shared timestamps and one value array per series key. */
export interface ChartData {
  ts: number[];
  series: Record<string, number[]>;
}

/**
 * Read `/api/monitor/history` points into chart data. `fields` maps a series
 * key to a function of one point (so a series can be derived, such as swap
 * as a percentage). Points without a finite timestamp are skipped; a value
 * that is not a finite number becomes 0.
 */
export function parseHistory(payload: unknown, fields: Record<string, (point: Record<string, unknown>) => number>): ChartData {
  const out: ChartData = { ts: [], series: {} };
  for (const key of Object.keys(fields)) out.series[key] = [];
  const points =
    payload && typeof payload === "object" && Array.isArray((payload as { points?: unknown }).points)
      ? ((payload as { points: unknown[] }).points)
      : [];
  for (const raw of points) {
    if (!raw || typeof raw !== "object") continue;
    const point = raw as Record<string, unknown>;
    const ts = Number(point.ts);
    if (!Number.isFinite(ts)) continue;
    out.ts.push(ts);
    for (const [key, read] of Object.entries(fields)) {
      const value = read(point);
      out.series[key]?.push(Number.isFinite(value) ? value : 0);
    }
  }
  return out;
}

/** A field of a history point as a number (NaN when missing). */
export function field(name: string): (point: Record<string, unknown>) => number {
  return (point) => Number(point[name]);
}

/** Used / total as a percentage, 0 when the total is unknown. */
export function ratio(used: string, total: string): (point: Record<string, unknown>) => number {
  return (point) => {
    const t = Number(point[total]);
    return t > 0 ? Math.min(100, Math.max(0, (Number(point[used]) / t) * 100)) : 0;
  };
}

/** Add one live value, dropping points older than `spanMs` before `ts`. */
export function appendLive(data: ChartData, ts: number, values: Record<string, number>, spanMs: number): void {
  const last = data.ts[data.ts.length - 1];
  if (last !== undefined && ts <= last) return;
  data.ts.push(ts);
  for (const key of Object.keys(data.series)) {
    const value = values[key] ?? 0;
    data.series[key]?.push(Number.isFinite(value) ? value : 0);
  }
  let drop = 0;
  while (drop < data.ts.length - 1 && (data.ts[drop] ?? 0) < ts - spanMs) drop++;
  if (drop > 0) {
    data.ts.splice(0, drop);
    for (const key of Object.keys(data.series)) data.series[key]?.splice(0, drop);
  }
}

export type Level = "ok" | "warn" | "crit";

/** How full or busy something is: calm, worth a look, or near the limit. */
export function level(percent: number, warnAt = 75, critAt = 90): Level {
  if (!Number.isFinite(percent)) return "ok";
  if (percent >= critAt) return "crit";
  if (percent >= warnAt) return "warn";
  return "ok";
}

export function percentOf(used: number | undefined, total: number | undefined): number {
  const t = Number(total) || 0;
  if (t <= 0) return 0;
  return Math.min(100, Math.max(0, ((Number(used) || 0) / t) * 100));
}

/** One part of the memory bar. */
export interface MemorySegment {
  key: "used" | "cache" | "free";
  label: string;
  bytes: number;
  percent: number;
}

/**
 * Memory as programs / cache / free. Uses the server's breakdown when
 * present; an older server only sends used and total, so cache is folded
 * into free there.
 */
export function memorySegments(host: MonitorHost | undefined): MemorySegment[] {
  if (!host || !(host.memoryTotal > 0)) return [];
  const total = host.memoryTotal;
  const used = Math.min(total, host.memory?.used ?? host.memoryUsed);
  const cache = Math.min(total - used, host.memory?.cache ?? 0);
  const free = Math.max(0, total - used - cache);
  const pct = (bytes: number) => (bytes / total) * 100;
  return [
    { key: "used", label: "Used by programs", bytes: used, percent: pct(used) },
    { key: "cache", label: "Cache and buffers", bytes: cache, percent: pct(cache) },
    { key: "free", label: "Free", bytes: free, percent: pct(free) },
  ];
}

/** The volume the overview shows: `/` when listed, else the largest writable one. */
export function mainVolume(disks: MonitorDisk[] | undefined): MonitorDisk | null {
  const list = (disks ?? []).filter((d) => Number(d.totalBytes) > 0);
  if (list.length === 0) return null;
  const root = list.find((d) => d.mount === "/");
  if (root) return root;
  const writable = list.filter((d) => !d.readOnly);
  const pool = writable.length > 0 ? writable : list;
  return pool.reduce((best, d) => (d.totalBytes > best.totalBytes ? d : best));
}

/** A container's own ceiling; 0 without one (Docker then names the server's memory). */
export function containerLimit(container: { memoryLimitBytes?: number }, serverMemory: number): number {
  const limit = container.memoryLimitBytes ?? 0;
  return limit > 0 && !(serverMemory > 0 && limit >= serverMemory * 0.99) ? limit : 0;
}

export type ProcessSort = "cpu" | "memory" | "name" | "pid";

export function sortProcesses(list: MonitorProcess[], key: ProcessSort, descending = true): MonitorProcess[] {
  const sign = descending ? -1 : 1;
  const value = (p: MonitorProcess): number | string => {
    switch (key) {
      case "cpu":
        return p.cpuPercent;
      case "memory":
        return p.memoryBytes;
      case "pid":
        return p.pid;
      default:
        return p.name.toLowerCase();
    }
  };
  return [...list].sort((a, b) => {
    const x = value(a);
    const y = value(b);
    const order = typeof x === "string" ? x.localeCompare(String(y)) : x - (y as number);
    return order !== 0 ? sign * order : a.pid - b.pid;
  });
}

/** What needs a look right now, worst first, for the overview's list. */
export interface Attention {
  level: Exclude<Level, "ok">;
  text: string;
}

export function attentionItems(snapshot: MonitorSnapshot | null, components: ComponentHealth[] = []): Attention[] {
  const out: Attention[] = [];
  const host = snapshot?.host;
  if (host) {
    const cpu = host.cpuPercent;
    const cpuLevel = level(cpu, 85, 95);
    if (cpuLevel !== "ok") out.push({ level: cpuLevel, text: `CPU is ${Math.round(cpu)}% busy` });
    const mem = percentOf(host.memoryUsed, host.memoryTotal);
    const memLevel = level(mem, 85, 95);
    if (memLevel !== "ok") out.push({ level: memLevel, text: `Memory is ${Math.round(mem)}% used` });
    const swap = percentOf(host.swapUsed, host.swapTotal);
    if (host.swapTotal > 0 && swap >= 50) {
      out.push({ level: swap >= 80 ? "crit" : "warn", text: `Swap is ${Math.round(swap)}% used` });
    }
  }
  for (const disk of snapshot?.disks ?? []) {
    if (disk.readOnly) continue;
    const used = percentOf(disk.usedBytes, disk.totalBytes);
    const diskLevel = level(used, 85, 95);
    if (diskLevel !== "ok") out.push({ level: diskLevel, text: `${disk.mount} is ${Math.round(used)}% full` });
  }
  for (const sensor of snapshot?.temperatures ?? []) {
    const critical = sensor.criticalCelsius;
    if (critical && sensor.celsius >= critical - 5) {
      out.push({ level: "crit", text: `${sensor.label} is at ${Math.round(sensor.celsius)} °C (limit ${Math.round(critical)} °C)` });
    } else if (critical && sensor.celsius >= critical - 15) {
      out.push({ level: "warn", text: `${sensor.label} is warm: ${Math.round(sensor.celsius)} °C` });
    }
  }
  for (const c of components) {
    if (c.status === "error") out.push({ level: "crit", text: `${c.name || c.id}: ${c.detail || "error"}` });
    else if (c.status === "warning") out.push({ level: "warn", text: `${c.name || c.id}: ${c.detail || "warning"}` });
  }
  return out.sort((a, b) => (a.level === b.level ? 0 : a.level === "crit" ? -1 : 1));
}

/** "1.2 / 0.9 / 0.7" style load text. */
export function loadText(load: number[] | undefined): string {
  if (!load || load.length === 0) return "—";
  return load
    .slice(0, 3)
    .map((v) => (Number.isFinite(v) ? v.toFixed(2) : "—"))
    .join(" · ");
}

/** "3.4 GHz" or "800 MHz"; "—" when unknown. */
export function formatMhz(mhz: number | undefined | null): string {
  if (!mhz || !Number.isFinite(mhz) || mhz <= 0) return "—";
  return mhz >= 1000 ? `${(mhz / 1000).toFixed(2)} GHz` : `${Math.round(mhz)} MHz`;
}
