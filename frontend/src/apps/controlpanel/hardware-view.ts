// Control Panel → Hardware: pure view helpers (docs/BROWSER-DESIGN.md §17.10).
// The page builds its tiles, rows and switches from these functions; they
// read the three answers tolerantly (a missing or malformed field gives a
// calm default) so tests prove them without a browser.

import { formatBytes, relativeTime } from "../../core/format";
import type {
  GpuState,
  HardwareDevice,
  HardwareGrantApp,
  HardwareGrantDevice,
  HardwareGrants,
  HardwareKind,
  HardwareLease,
  HardwareLeases,
  HardwareReport,
  HardwareVideoRow,
  MonitorGpu,
} from "../../core/types";

export const MAX_SLOTS = 32;

const STATES = new Set<string>(["awake", "idle", "asleep", "unavailable", "waiting"]);
const KINDS = new Set<string>(["gpu", "v4l2", "cpu"]);

function obj(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? (value as Record<string, unknown>) : {};
}
function str(value: unknown, fallback = ""): string {
  return typeof value === "string" ? value : fallback;
}
function strOrNull(value: unknown): string | null {
  return typeof value === "string" && value !== "" ? value : null;
}
function num(value: unknown, fallback = 0): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}
function numOrNull(value: unknown): number | null {
  return typeof value === "number" && Number.isFinite(value) ? value : null;
}
function strings(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((v): v is string => typeof v === "string") : [];
}
function kindOf(value: unknown): HardwareKind {
  return typeof value === "string" && KINDS.has(value) ? (value as HardwareKind) : "cpu";
}

// ---- Parsing the answers ---------------------------------------------------

export function parseDevice(raw: unknown): HardwareDevice | null {
  const e = obj(raw);
  const key = str(e.key);
  if (!key) return null;
  return {
    key,
    id: str(e.id, key),
    kind: kindOf(e.kind),
    vendor: strOrNull(e.vendor),
    label: str(e.label, "Device"),
    apis: strings(e.apis),
    codecs: strings(e.codecs),
    available: e.available !== false,
    message: strOrNull(e.message),
    state: typeof e.state === "string" && STATES.has(e.state) ? (e.state as GpuState) : null,
    encoderPercent: numOrNull(e.encoderPercent),
    slots: Math.max(0, Math.round(num(e.slots))),
    slotsDefault: Math.max(0, Math.round(num(e.slotsDefault, 1))),
    used: Math.max(0, Math.round(num(e.used))),
    apps: Math.max(0, Math.round(num(e.apps))),
  };
}

function parseLease(raw: unknown): HardwareLease | null {
  const e = obj(raw);
  const leaseId = str(e.leaseId);
  if (!leaseId) return null;
  const app = obj(e.app);
  const user = obj(e.user);
  return {
    leaseId,
    app: { id: str(app.id), name: str(app.name, str(app.id, "App")) },
    user: { id: num(user.id), username: str(user.username), displayName: str(user.displayName, str(user.username)) },
    kind: str(e.kind, "video-encode"),
    codec: str(e.codec),
    width: num(e.width),
    height: num(e.height),
    fps: num(e.fps),
    api: str(e.api),
    element: str(e.element),
    device: str(e.device),
    slots: Math.max(1, Math.round(num(e.slots, 1))),
    startedAt: num(e.startedAt),
  };
}

/** `GET /api/hardware/leases` (and the device answer of the slots route, with `device`). */
export function parseLeases(raw: unknown): HardwareLeases {
  const e = obj(raw);
  const list = <T>(value: unknown, read: (item: unknown) => T | null): T[] =>
    Array.isArray(value) ? value.map(read).filter((item): item is T => item !== null) : [];
  return {
    revision: num(e.revision),
    devices: list(e.devices, parseDevice),
    leases: list(e.leases, parseLease),
  };
}

function parseGrantDevice(raw: unknown): HardwareGrantDevice | null {
  const e = obj(raw);
  const key = str(e.key);
  if (!key) return null;
  return { key, id: str(e.id, key), kind: kindOf(e.kind), label: str(e.label, "Device"), present: e.present !== false };
}

function parseGrantApp(raw: unknown): HardwareGrantApp | null {
  const e = obj(raw);
  const appId = str(e.appId);
  if (!appId) return null;
  return {
    appId,
    packageId: str(e.packageId, appId),
    name: str(e.name, appId),
    running: e.running === true,
    devices: strings(e.devices),
    leases: Math.max(0, Math.round(num(e.leases))),
  };
}

/** `GET /api/hardware/grants`. */
export function parseGrants(raw: unknown): HardwareGrants {
  const e = obj(raw);
  const list = <T>(value: unknown, read: (item: unknown) => T | null): T[] =>
    Array.isArray(value) ? value.map(read).filter((item): item is T => item !== null) : [];
  return { devices: list(e.devices, parseGrantDevice), apps: list(e.apps, parseGrantApp) };
}

function parseVideoRow(raw: unknown): HardwareVideoRow | null {
  const e = obj(raw);
  const codec = str(e.codec);
  if (!codec) return null;
  return {
    device: str(e.device),
    pciAddress: strOrNull(e.pciAddress),
    api: str(e.api),
    codec,
    direction: str(e.direction, "encode"),
    element: strOrNull(e.element),
    confirmed: e.confirmed === true,
    kept: e.kept === true,
    failure: strOrNull(e.failure),
    error: strOrNull(e.error),
    hint: strOrNull(e.hint),
  };
}

/** `GET /api/hardware` and the answer of the Rescan. */
export function parseReport(raw: unknown): HardwareReport {
  const e = obj(raw);
  const probe = obj(e.probe);
  return {
    // A stored probe that fit has no scan time of its own: its run time stands in.
    scannedAt: numOrNull(e.scannedAt) ?? numOrNull(probe.finishedAt),
    scanning: e.scanning === true,
    gpus: (Array.isArray(e.gpus) ? e.gpus : []).flatMap((g) => {
      const x = obj(g);
      const pciAddress = str(x.pciAddress);
      if (!pciAddress) return [];
      const nvidia = obj(x.nvidia);
      return [
        {
          pciAddress,
          name: strOrNull(x.name),
          vendor: str(x.vendor),
          driver: strOrNull(x.driver),
          renderNode: strOrNull(x.renderNode),
          available: x.available !== false,
          problem: strOrNull(x.problem),
          nvidiaDriver: strOrNull(nvidia.kernelModule),
        },
      ];
    }),
    video: (Array.isArray(e.video) ? e.video : []).map(parseVideoRow).filter((r): r is HardwareVideoRow => r !== null),
    probe: {
      state: str(probe.state, "waiting"),
      message: strOrNull(probe.message),
      skipping: strings(probe.skipping),
      kept: Math.max(0, Math.round(num(probe.kept))),
    },
  };
}

// ---- Words -------------------------------------------------------------------

export function codecLabel(codec: string): string {
  switch (codec) {
    case "h264":
      return "H.264";
    case "hevc":
      return "HEVC";
    case "av1":
      return "AV1";
    default:
      return codec.toUpperCase();
  }
}

export function apiLabel(api: string): string {
  switch (api) {
    case "nvenc":
      return "NVENC";
    case "vaapi":
      return "VA-API";
    case "v4l2":
      return "V4L2";
    case "software":
      return "Software";
    default:
      return api;
  }
}

/** "1 encoder in use" / "All free". */
export function inUseValue(leases: readonly HardwareLease[]): string {
  if (leases.length === 0) return "All free";
  return `${leases.length} encoder${leases.length === 1 ? "" : "s"} in use`;
}

/** "1 app allowed" / "Choose apps". An app counts once it may use a device that is there. */
export function appsValue(apps: readonly HardwareGrantApp[], devices: readonly HardwareGrantDevice[] = []): string {
  const present = new Set(devices.filter((d) => d.present).map((d) => d.key));
  const allowed = apps.filter((a) => a.devices.some((key) => devices.length === 0 || present.has(key))).length;
  if (allowed === 0) return "Choose apps";
  return `${allowed} app${allowed === 1 ? "" : "s"} allowed`;
}

/** "Checked 5 min ago", "Checking…" or "Not checked yet". */
export function checkedText(scannedAt: number | null, scanning: boolean): string {
  if (scanning) return "Checking…";
  if (!scannedAt) return "Not checked yet";
  const ago = relativeTime(scannedAt);
  return ago === "just now" ? "Checked just now" : `Checked ${ago}`;
}

/** "H.264 1920×1080 · 60 fps". */
export function leaseLine(lease: Pick<HardwareLease, "codec" | "width" | "height" | "fps">): string {
  return `${codecLabel(lease.codec)} ${lease.width}×${lease.height} · ${lease.fps} fps`;
}

/** "Ends 1 encode" / "Ends 3 encodes". */
export function endsText(count: number): string {
  return `Ends ${count} encode${count === 1 ? "" : "s"}`;
}

// ---- Device tiles ---------------------------------------------------------------

export type TileTone = "ok" | "off" | "warn";

export interface DeviceTile {
  value: string;
  tone: TileTone;
  /** True when no codec is confirmed and a driver package is missing. */
  needsDriver: boolean;
}

/** The monitor's reading that belongs to a device (a GPU only). */
export function monitorFor(device: Pick<HardwareDevice, "key" | "id" | "kind">, gpus: readonly MonitorGpu[]): MonitorGpu | null {
  if (device.kind !== "gpu") return null;
  return gpus.find((g) => g.pciAddress === device.key) ?? gpus.find((g) => g.id === device.id) ?? null;
}

function pct(value: number): string {
  return `${Math.round(Math.min(100, Math.max(0, value)))} %`;
}

/**
 * The value of a device tile: "Load 12 % · 1 of 4 in use", "Idle · 4 free",
 * "Asleep · 4 free" or "Needs a driver package".
 */
export function deviceTile(device: HardwareDevice, monitor: MonitorGpu | null = null): DeviceTile {
  const free = Math.max(0, device.slots - device.used);
  const state = monitor?.state ?? device.state;
  if (device.codecs.length === 0 && (device.message || !device.available)) {
    return { value: "Needs a driver package", tone: "warn", needsDriver: true };
  }
  if (device.slots === 0) return { value: "Not taking work", tone: "off", needsDriver: false };
  const load = monitor && monitor.state === "awake" ? monitor.loadPercent : null;
  const inUse = `${device.used} of ${device.slots} in use`;
  if (state === "asleep") return { value: `Asleep · ${free} free`, tone: "off", needsDriver: false };
  if (state === "unavailable") return { value: "No reading", tone: "off", needsDriver: false };
  if (device.used > 0) {
    return { value: load !== null ? `Load ${pct(load)} · ${inUse}` : inUse, tone: "ok", needsDriver: false };
  }
  if (load !== null && load >= 1) return { value: `Load ${pct(load)} · ${free} free`, tone: "ok", needsDriver: false };
  if (state === "waiting") return { value: `Waiting · ${free} free`, tone: "off", needsDriver: false };
  return { value: `Idle · ${free} free`, tone: "ok", needsDriver: false };
}

// ---- Device page ----------------------------------------------------------------------

export interface CodecRow {
  codec: string;
  confirmed: boolean;
  /** "H.264 · VA-API · vah264enc", or "HEVC · VA-API" while unconfirmed. */
  text: string;
  hint: string | null;
}

/** The probe rows that belong to a device. */
export function videoRowsFor(device: Pick<HardwareDevice, "key" | "kind">, rows: readonly HardwareVideoRow[]): HardwareVideoRow[] {
  return rows.filter((r) => {
    if (r.direction !== "encode") return false;
    if (device.kind === "gpu") return r.pciAddress === device.key;
    if (device.kind === "v4l2") return r.api === "v4l2" && r.device.split("/").pop() === device.key;
    return r.api === "software" && r.device === "cpu";
  });
}

/** Confirmed encodes first, then the codecs that need something installed. */
export function codecRows(device: Pick<HardwareDevice, "key" | "kind">, rows: readonly HardwareVideoRow[]): CodecRow[] {
  const mine = videoRowsFor(device, rows);
  const confirmed = mine
    .filter((r) => r.confirmed)
    .map<CodecRow>((r) => ({
      codec: r.codec,
      confirmed: true,
      text: [codecLabel(r.codec), apiLabel(r.api), r.element].filter(Boolean).join(" · "),
      hint: null,
    }));
  const seen = new Set(confirmed.map((r) => `${r.codec}`));
  const missing: CodecRow[] = [];
  for (const r of mine) {
    if (r.confirmed || seen.has(r.codec)) continue;
    seen.add(r.codec);
    missing.push({ codec: r.codec, confirmed: false, text: `${codecLabel(r.codec)} · ${apiLabel(r.api)}`, hint: r.hint ?? r.error });
  }
  return [...confirmed, ...missing];
}

/** What the device page shows for the live video engine load. */
export function engineLoadText(device: HardwareDevice, monitor: MonitorGpu | null): string {
  const state = monitor?.state ?? device.state;
  if (state === "asleep") return "Asleep";
  const value = monitor?.encoderPercent ?? device.encoderPercent;
  return value === null || value === undefined ? "No reading" : pct(value);
}

export function memoryText(monitor: MonitorGpu | null): string {
  if (!monitor) return "No reading";
  if (monitor.memoryShared) return "Shared with the system";
  const { memoryUsedBytes: used, memoryTotalBytes: total } = monitor;
  if (used !== null && total !== null && total > 0) return `${formatBytes(used, 1)} of ${formatBytes(total, 0)}`;
  if (total !== null && total > 0) return formatBytes(total, 0);
  return "No reading";
}

/** Driver line: "i915", or "nvidia 595.112.07". */
export function driverText(gpu: HardwareReport["gpus"][number] | undefined): string {
  if (!gpu) return "—";
  if (!gpu.driver) return "None loaded";
  return gpu.nvidiaDriver && gpu.driver === "nvidia" ? `nvidia ${gpu.nvidiaDriver}` : gpu.driver;
}

// ---- "At once" ----------------------------------------------------------------------------

export type SlotsInput = { ok: true; slots: number | null } | { ok: false; error: string };

/** "Default (4)" for the field's placeholder. */
export function defaultSlotsLabel(slotsDefault: number): string {
  return `Default (${slotsDefault})`;
}

/**
 * The "At once" field: empty (or the default's number) means the default
 * (`null` for the PUT); a whole number 0–32 is that many.
 */
export function parseSlotsInput(text: string, slotsDefault: number): SlotsInput {
  const trimmed = text.trim();
  if (trimmed === "") return { ok: true, slots: null };
  if (!/^\d+$/.test(trimmed)) return { ok: false, error: `Use a whole number from 0 to ${MAX_SLOTS}.` };
  const value = Number(trimmed);
  if (value > MAX_SLOTS) return { ok: false, error: `Use a whole number from 0 to ${MAX_SLOTS}.` };
  return { ok: true, slots: value === slotsDefault ? null : value };
}

/** What the field shows for a device: empty while it follows the default. */
export function slotsFieldValue(device: Pick<HardwareDevice, "slots" | "slotsDefault">): string {
  return device.slots === device.slotsDefault ? "" : String(device.slots);
}

// ---- Grants ---------------------------------------------------------------------------------

export interface GrantSwitch {
  key: string;
  label: string;
  present: boolean;
  allowed: boolean;
  /** Leases of this app on this device. */
  leases: number;
}

/**
 * One switch per device for an app: every present device, and a device that
 * left while the app still holds a grant for it (shown as not present, so
 * the grant can be taken back).
 */
export function grantSwitches(app: HardwareGrantApp, devices: readonly HardwareGrantDevice[], leases: readonly HardwareLease[]): GrantSwitch[] {
  const known = new Set(devices.map((d) => d.key));
  const rows: GrantSwitch[] = [];
  for (const device of devices) {
    const allowed = app.devices.includes(device.key);
    if (!device.present && !allowed) continue;
    rows.push({
      key: device.key,
      label: device.present ? device.label : `${device.label} (not present)`,
      present: device.present,
      allowed,
      leases: leases.filter((l) => l.app.id === app.appId && l.device === device.key).length,
    });
  }
  // A grant for a device the list does not name at all.
  for (const key of app.devices) {
    if (known.has(key)) continue;
    rows.push({ key, label: `${key} (not present)`, present: false, allowed: true, leases: leases.filter((l) => l.app.id === app.appId && l.device === key).length });
  }
  return rows;
}

/** Apps allowed on a device, for its page. */
export function appsOnDevice(deviceKey: string, apps: readonly HardwareGrantApp[]): HardwareGrantApp[] {
  return apps.filter((a) => a.devices.includes(deviceKey));
}
