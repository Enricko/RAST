// RAST apps in the Docker app: what the API sends about an app (status, its
// containers, ports, deployments) read into plain values, and what the app's
// page offers for each state. Pure, so tests can run it without a browser.

import type { ManagedApp } from "../../core/types";

export type AppStatus = ManagedApp["status"];
export type Tone = "ok" | "warn" | "error" | "idle";

interface PortMappingLike {
  hostPort?: number;
  containerPort?: number;
  protocol?: string;
  hostIp?: string | null;
}

/** A list from a payload that is either the list or `{ items | <key> }`. */
export function listOf<T>(payload: unknown, key = "items"): T[] {
  if (Array.isArray(payload)) return payload as T[];
  if (payload && typeof payload === "object") {
    const record = payload as Record<string, unknown>;
    const candidate = record[key] ?? record.items ?? record.containers;
    if (Array.isArray(candidate)) return candidate as T[];
  }
  return [];
}

/** "8080:80", "53/udp" or the string the server already formatted. */
export function portLabel(value: unknown): string | null {
  if (typeof value === "string") return value;
  if (value && typeof value === "object") {
    const mapping = value as PortMappingLike;
    if (typeof mapping.containerPort !== "number") return null;
    const protocol = mapping.protocol && mapping.protocol !== "tcp" ? `/${mapping.protocol}` : "";
    if (typeof mapping.hostPort === "number") return `${mapping.hostPort}:${mapping.containerPort}${protocol}`;
    return `${mapping.containerPort}${protocol}`;
  }
  return null;
}

export function portLabels(values: unknown): string[] {
  if (!Array.isArray(values)) return [];
  const out: string[] = [];
  for (const value of values) {
    const label = portLabel(value);
    if (label && !out.includes(label)) out.push(label);
  }
  return out;
}

/** Published ports for an app: top-level list when present, else container mappings. */
export function publishedPorts(app: { ports?: unknown; containers?: Array<{ ports?: unknown }> }): string[] {
  const direct = portLabels(app.ports);
  if (direct.length > 0) return direct;
  const out: string[] = [];
  for (const container of app.containers ?? []) {
    for (const label of portLabels(container.ports)) {
      if (!out.includes(label)) out.push(label);
    }
  }
  return out;
}

/** The host port of "8080:80" or "0.0.0.0:8080:80/tcp" (null for "80"). */
export function hostPortOf(label: string): number | null {
  const parts = label.split("/")[0]!.split(":");
  if (parts.length < 2) return null;
  const port = Number(parts[parts.length - 2]);
  return Number.isInteger(port) && port > 0 && port < 65536 ? port : null;
}

/** The address of the server that a port is published at: "127.0.0.1" of "127.0.0.1:8080:80" (undefined for all of them). */
export function hostIpOf(label: string): string | undefined {
  return label.split("/")[0]!.split(":").slice(0, -2).join(":") || undefined;
}

export function normalizeContainers(value: unknown): ManagedApp["containers"] | undefined {
  if (!Array.isArray(value)) return undefined;
  const out: NonNullable<ManagedApp["containers"]> = [];
  for (const item of value) {
    if (!item || typeof item !== "object") continue;
    const record = item as Record<string, unknown>;
    if (typeof record.name !== "string") continue;
    out.push({
      name: record.name,
      state: typeof record.state === "string" ? record.state : "",
      image: typeof record.image === "string" ? record.image : "",
      ports: Array.isArray(record.ports) ? portLabels(record.ports) : undefined,
    });
  }
  return out;
}

export function normalizeStatus(value: unknown, fallback: AppStatus): AppStatus {
  switch (value) {
    case "running":
    case "stopped":
    case "partial":
    case "error":
    case "deploying":
    case "unknown":
      return value;
    default:
      return fallback;
  }
}

export function appStatusLabel(status: string): string {
  switch (status) {
    case "running":
      return "Running";
    case "stopped":
      return "Stopped";
    case "partial":
      return "Partly running";
    case "deploying":
      return "Deploying…";
    case "error":
      return "Error";
    default:
      return "Unknown";
  }
}

export function appStatusTone(status: string): Tone {
  switch (status) {
    case "running":
      return "ok";
    case "partial":
    case "deploying":
      return "warn";
    case "error":
      return "error";
    default:
      return "idle";
  }
}

/** Colour of a container line on an app's page, from Docker's state. */
export function containerStateTone(state: string): Tone {
  switch (state) {
    case "running":
      return "ok";
    case "restarting":
    case "paused":
    case "created":
      return "warn";
    case "dead":
      return "error";
    default:
      return "idle";
  }
}

/** Colour of a deployment in the History tab. */
export function recordTone(status: string): Tone {
  if (status === "failed" || status === "error") return "error";
  if (status === "running" || status === "pending") return "warn";
  if (status === "cancelled") return "idle";
  return "ok";
}

export interface AppActionSet {
  start: boolean;
  stop: boolean;
  restart: boolean;
  /** Something is under way: no buttons, a "Working…" line instead. */
  working: boolean;
}

/** Which of Start, Stop and Restart an app's page offers in each state. */
export function appActionSet(status: AppStatus, busy: boolean): AppActionSet {
  if (busy || status === "deploying") return { start: false, stop: false, restart: false, working: true };
  switch (status) {
    case "running":
      return { start: false, stop: true, restart: true, working: false };
    case "partial":
      // Start brings up the containers that are down; Stop takes all down.
      return { start: true, stop: true, restart: true, working: false };
    default:
      return { start: true, stop: false, restart: false, working: false };
  }
}

/** "2 of 3 running", "No containers". */
export function runningSummary(containers: Array<{ state: string }> | undefined): string {
  const list = containers ?? [];
  if (list.length === 0) return "No containers";
  const running = list.filter((c) => c.state === "running").length;
  return `${running} of ${list.length} running`;
}
