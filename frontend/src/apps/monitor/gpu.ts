// Resource Monitor GPU panel: pure view helpers (docs/BROWSER-DESIGN.md §16.8-16.10).
// The panel hides through `hasGpus` and renders each card from `gpuCardView`;
// both are plain functions so tests prove them without a browser.

import { formatBytes } from "../../core/format";
import type { MonitorGpu } from "../../core/types";

export const GPU_SERIES_POINTS = 60;

export interface GpuCardView {
  id: string;
  label: string;
  /** The big value: "4%", "Idle", "Asleep" or "—". */
  value: string;
  /** One calm line; parts joined by " · ". */
  sub: string;
  /** Extra detail for the tooltip (an administrator's message). */
  tooltip: string;
  /** 0–1 when used and total memory are both known. */
  memoryFraction: number | null;
  /** True once a reading carries live values. */
  live: boolean;
}

const STATES = new Set(["awake", "idle", "asleep", "unavailable", "waiting"]);

function num(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}

/** Reads the snapshot's `gpus` tolerantly: missing, null or malformed gives []. */
export function parseGpus(raw: unknown): MonitorGpu[] {
  if (!Array.isArray(raw)) return [];
  const out: MonitorGpu[] = [];
  for (const entry of raw) {
    if (!entry || typeof entry !== "object") continue;
    const e = entry as Record<string, unknown>;
    if (typeof e.id !== "string" || e.id === "") continue;
    const state = typeof e.state === "string" && STATES.has(e.state) ? (e.state as MonitorGpu["state"]) : "waiting";
    const needs = e.needs === "helper" || e.needs === "helper-restart" || e.needs === "unit" ? e.needs : null;
    out.push({
      id: e.id,
      pciAddress: typeof e.pciAddress === "string" ? e.pciAddress : null,
      vendor: typeof e.vendor === "string" ? e.vendor : "",
      label: typeof e.label === "string" && e.label !== "" ? e.label : "GPU",
      state,
      source: e.source === "nvml" || e.source === "pmu" || e.source === "sysfs" ? e.source : null,
      loadPercent: num(e.loadPercent),
      encoderPercent: num(e.encoderPercent),
      decoderPercent: num(e.decoderPercent),
      memoryUsedBytes: num(e.memoryUsedBytes),
      memoryTotalBytes: num(e.memoryTotalBytes),
      memoryShared: e.memoryShared === true,
      temperatureC: num(e.temperatureC),
      powerWatts: num(e.powerWatts),
      clockMhz: num(e.clockMhz),
      needs,
      message: typeof e.message === "string" && e.message !== "" ? e.message : null,
    });
  }
  return out;
}

/** The section shows only when there is at least one GPU. */
export function hasGpus(raw: unknown): boolean {
  return parseGpus(raw).length > 0;
}

function percent(value: number): string {
  return `${Math.round(Math.min(100, Math.max(0, value)))}%`;
}

function needsText(needs: MonitorGpu["needs"]): string {
  switch (needs) {
    case "helper-restart":
      return "Load needs a helper restart";
    case "helper":
      return "Load needs the root helper";
    case "unit":
      return "Load needs the GPU metrics unit";
    default:
      return "";
  }
}

/** The value, sub line and bar of one GPU card. */
export function gpuCardView(gpu: MonitorGpu): GpuCardView {
  const total = gpu.memoryTotalBytes !== null && gpu.memoryTotalBytes > 0 ? gpu.memoryTotalBytes : null;
  const used = gpu.memoryUsedBytes;
  const memoryFraction = total !== null && used !== null ? Math.min(1, Math.max(0, used / total)) : null;
  const base = { id: gpu.id, label: gpu.label, tooltip: "", memoryFraction: null, live: false };

  if (gpu.state === "asleep") {
    return { ...base, value: "Asleep", sub: total !== null ? `Sleeping · ${formatBytes(total, 0)}` : "Sleeping" };
  }
  if (gpu.state === "unavailable") {
    // Administrators get the message; other accounts get no `message`.
    const text = gpu.message ?? "No reading";
    return { ...base, value: "—", sub: text, tooltip: gpu.message ?? "" };
  }
  if (gpu.state === "waiting") {
    return { ...base, value: "—", sub: "Waiting for a reading" };
  }

  const parts: string[] = [];
  const needs = needsText(gpu.needs);
  if (needs) parts.push(needs);
  if (gpu.encoderPercent !== null) parts.push(`Encoder ${percent(gpu.encoderPercent)}`);
  if (used !== null && total !== null) parts.push(`${formatBytes(used, 1)} of ${formatBytes(total, 0)}`);
  else if (gpu.memoryShared) parts.push("Shared memory");
  if (gpu.temperatureC !== null) parts.push(`${Math.round(gpu.temperatureC)} °C`);
  if (gpu.powerWatts !== null) parts.push(`${Math.round(gpu.powerWatts)} W`);
  if (gpu.clockMhz !== null && gpu.temperatureC === null && gpu.powerWatts === null) {
    parts.push(`${Math.round(gpu.clockMhz)} MHz`);
  }
  const sub = parts.length > 0 ? parts.join(" · ") : "";
  const tooltip = gpu.message ?? "";

  if (gpu.state === "idle") {
    return { ...base, value: "Idle", sub, tooltip, memoryFraction, live: true };
  }
  // awake
  if (gpu.loadPercent === null) {
    return { ...base, value: "—", sub: sub || "No reading", tooltip, memoryFraction, live: false };
  }
  return { ...base, value: percent(gpu.loadPercent), sub, tooltip, memoryFraction, live: true };
}

/** The value a sparkline plots for a live snapshot: idle, asleep and unknown plot 0. */
export function gpuSeriesValue(gpu: MonitorGpu): number {
  if (gpu.state !== "awake" || gpu.loadPercent === null) return 0;
  return Math.min(100, Math.max(0, gpu.loadPercent));
}

/** `metric=gpu` history, as series per device id (the last `limit` points). */
export function parseGpuHistory(payload: unknown, limit = GPU_SERIES_POINTS): Record<string, number[]> {
  const out: Record<string, number[]> = {};
  if (!payload || typeof payload !== "object") return out;
  const devices = (payload as Record<string, unknown>).devices;
  if (!Array.isArray(devices)) return out;
  for (const device of devices) {
    if (!device || typeof device !== "object") continue;
    const d = device as Record<string, unknown>;
    if (typeof d.id !== "string" || !Array.isArray(d.points)) continue;
    const values: number[] = [];
    for (const point of d.points) {
      const v = point && typeof point === "object" ? num((point as Record<string, unknown>).value) : null;
      if (v !== null) values.push(Math.min(100, Math.max(0, v)));
    }
    out[d.id] = values.slice(-limit);
  }
  return out;
}

/** One line per GPU for "Ask AI". */
export function gpuAiLine(gpu: MonitorGpu): string {
  const view = gpuCardView(gpu);
  return `GPU ${gpu.label}: ${view.value}${view.sub ? ` (${view.sub})` : ""}`;
}
