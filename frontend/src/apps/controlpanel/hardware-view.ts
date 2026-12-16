// Control Panel → Hardware: pure view helpers (docs/BROWSER-DESIGN.md §17.10).
// The page builds its rows and switches from these functions; they
// read the three answers tolerantly (a missing or malformed field gives a
// calm default) so tests prove them without a browser.

import { formatBytes, relativeTime } from "../../core/format";
import type {
  GpuState,
  HardwareDevice,
  HardwareGrantApp,
  HardwareGrantDevice,
  HardwareGrants,
  HardwareInstall,
  HardwareInstallPackage,
  HardwareKind,
  HardwareRepository,
  HardwareSystem,
  HardwareLease,
  HardwareLeases,
  HardwareReport,
  HardwareSession,
  HardwareSessions,
  HardwareVideoRow,
  MonitorGpu,
  SessionRequirement,
  SessionRequirementKey,
  SessionRequirements,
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
/**
 * An `https:` address on one of `hosts` (no credentials, no port), else null:
 * the page only links to the pages RAST names.
 */
function httpsUrlOn(value: unknown, hosts: readonly string[]): string | null {
  const text = strOrNull(value);
  if (!text) return null;
  try {
    const url = new URL(text);
    const ok =
      url.protocol === "https:" && url.username === "" && url.password === "" && url.port === "" && hosts.includes(url.hostname);
    return ok ? text : null;
  } catch {
    return null;
  }
}

/** Where a repository's how-to page may live (src/hardware/needs.rs). */
export const HOWTO_HOSTS = [
  "wiki.debian.org",
  "help.ubuntu.com",
  "rpmfusion.org",
  "docs.fedoraproject.org",
  "en.opensuse.org",
] as const;
/** Where a page that supplies software RAST cannot install may live: Google Chrome's download page only. */
export const MANUAL_HOSTS = ["www.google.com"] as const;
/** Where NVIDIA's license page lives. */
export const LICENSE_HOSTS = ["download.nvidia.com"] as const;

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
    sessions: typeof e.sessions === "boolean" ? e.sessions : null,
    webApps: typeof e.webApps === "boolean" ? e.webApps : null,
    engine: typeof e.engine === "boolean" ? e.engine : null,
  };
}

/** `GET /api/hardware/grants`. */
export function parseGrants(raw: unknown): HardwareGrants {
  const e = obj(raw);
  const list = <T>(value: unknown, read: (item: unknown) => T | null): T[] =>
    Array.isArray(value) ? value.map(read).filter((item): item is T => item !== null) : [];
  return { devices: list(e.devices, parseGrantDevice), apps: list(e.apps, parseGrantApp) };
}

function parseRepository(raw: unknown): HardwareRepository | null {
  const e = obj(raw);
  const name = str(e.name);
  if (!name) return null;
  return { id: str(e.id, name), name, enabled: e.enabled === true, url: httpsUrlOn(e.url, HOWTO_HOSTS) };
}

/**
 * What a missing encoder needs. An earlier server sent only `{package,
 * version}`: that reads as apt's own package. A need with no package keeps its
 * words (label, upstream) so the page can name it.
 */
function parseInstallPackage(raw: unknown): HardwareInstallPackage | null {
  const e = obj(raw);
  const name = strOrNull(e.package);
  const label = strOrNull(e.label);
  const upstream = strOrNull(e.upstream);
  if (!name && !label && !upstream) return null;
  const older = !("manager" in e) && !("source" in e);
  const manager = older ? (name ? "apt" : null) : strOrNull(e.manager);
  const source = e.source === "nvidia" ? "nvidia" : e.source === "distro" || (older && name) ? "distro" : null;
  return {
    package: name,
    version: strOrNull(e.version),
    need: strOrNull(e.need),
    label,
    upstream,
    manager,
    source,
    fallback: e.fallback === "nvidia" ? "nvidia" : null,
    repository: parseRepository(e.repository),
    licenseUrl: httpsUrlOn(e.licenseUrl, LICENSE_HOSTS),
    manual: parseManual(e.manual),
  };
}

/** `{name, url}` of software with a page of its own: https, Google's host, under /chrome. */
function parseManual(raw: unknown): { name: string; url: string } | null {
  const e = obj(raw);
  const name = strOrNull(e.name);
  const url = httpsUrlOn(e.url, MANUAL_HOSTS);
  if (!name || !url) return null;
  // The path is /chrome or below it: not another name that starts with it.
  const path = new URL(url).pathname;
  return path === "/chrome" || path.startsWith("/chrome/") ? { name, url } : null;
}

function parseSystem(raw: unknown): HardwareSystem | null {
  const e = obj(raw);
  if (Object.keys(e).length === 0) return null;
  return {
    name: str(e.name, "Linux"),
    id: strOrNull(e.id),
    versionId: strOrNull(e.versionId),
    family: strOrNull(e.family),
    flavor: strOrNull(e.flavor),
    manager: strOrNull(e.manager),
    immutable: e.immutable === true,
    nvidiaDownload: e.nvidiaDownload === true,
  };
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
    install: parseInstallPackage(e.install),
  };
}

function parseInstalls(raw: unknown): HardwareInstall[] {
  return (Array.isArray(raw) ? raw : []).flatMap((item) => {
    const e = obj(item);
    const base = parseInstallPackage(e);
    if (!base?.package) return [];
    const fixes = (Array.isArray(e.fixes) ? e.fixes : []).map((f) => {
      const x = obj(f);
      return { device: str(x.device), pciAddress: strOrNull(x.pciAddress), api: str(x.api), codec: str(x.codec), direction: str(x.direction, "encode") };
    });
    return [{ ...base, package: base.package, for: e.for === "sessions" ? "sessions" : "video", needs: strings(e.needs), labels: strings(e.labels), fixes, installing: e.installing === true, jobId: strOrNull(e.jobId) }];
  });
}

/** Entries of `install[]` for browser sessions that name a page instead of a package. */
function parseSessionManual(raw: unknown): Array<HardwareInstallPackage & { needs: string[] }> {
  return (Array.isArray(raw) ? raw : []).flatMap((item) => {
    const e = obj(item);
    const base = parseInstallPackage(e);
    if (!base || base.package || e.for !== "sessions") return [];
    return [{ ...base, needs: strings(e.needs) }];
  });
}

/** `GET /api/hardware` and the answer of the Rescan. */
export function parseReport(raw: unknown): HardwareReport {
  const e = obj(raw);
  const probe = obj(e.probe);
  return {
    // A stored probe that fit has no scan time of its own: its run time stands in.
    scannedAt: numOrNull(e.scannedAt) ?? numOrNull(probe.finishedAt),
    scanning: e.scanning === true,
    system: parseSystem(e.system),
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
    install: parseInstalls(e.install),
    sessionManual: parseSessionManual(e.install),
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

/** "1 video" / "Nothing". What is using the encoders now. */
export function inUseValue(leases: readonly HardwareLease[]): string {
  if (leases.length === 0) return "Nothing";
  return `${leases.length} video${leases.length === 1 ? "" : "s"} being encoded`;
}

/** "1 app" / "None yet". An app counts once it may use a device that is there. */
export function appsValue(apps: readonly HardwareGrantApp[], devices: readonly HardwareGrantDevice[] = []): string {
  const present = new Set(devices.filter((d) => d.present).map((d) => d.key));
  const allowed = apps.filter((a) => a.devices.some((key) => devices.length === 0 || present.has(key))).length;
  if (allowed === 0) return "None yet";
  return `${allowed} app${allowed === 1 ? "" : "s"}`;
}

/** The devices that can encode now: "2 of 3 devices". */
export function readyValue(devices: readonly HardwareDevice[]): { ready: number; text: string } {
  const ready = devices.filter((d) => d.codecs.length > 0).length;
  return { ready, text: `${devices.length} device${devices.length === 1 ? "" : "s"}` };
}

/** "Checked 5 min ago", "Checking…" or "Not checked yet". */
export function checkedText(scannedAt: number | null, scanning: boolean): string {
  if (scanning) return "Checking…";
  if (!scannedAt) return "Not checked yet";
  const ago = relativeTime(scannedAt);
  return ago === "just now" ? "Checked just now" : `Checked ${ago}`;
}

/** "H.264 · 1920×1080 · 60 fps". */
export function leaseLine(lease: Pick<HardwareLease, "codec" | "width" | "height" | "fps">): string {
  return `${codecLabel(lease.codec)} · ${lease.width}×${lease.height} · ${lease.fps} fps`;
}

/** "Ends 1 video encode" / "Ends 3 video encodes". */
export function endsText(count: number): string {
  return `Ends ${count} video encode${count === 1 ? "" : "s"}`;
}

// ---- Device status ---------------------------------------------------------------

/** The heading of a device's section: its model, or "Processor (CPU)". */
export function deviceTitle(device: Pick<HardwareDevice, "kind" | "label">): string {
  return device.kind === "cpu" ? "Processor (CPU)" : device.label;
}

/** The Type row: what kind of encoder the device is. */
export function deviceType(device: Pick<HardwareDevice, "kind" | "label" | "vendor">): string {
  if (device.kind === "gpu") return "Graphics card (GPU)";
  if (device.kind === "v4l2") return "Video encoder chip";
  const cores = device.label.replace(/^CPU\s*·\s*/, "");
  return cores && cores !== device.label ? `Processor, encodes in software (${cores})` : "Processor, encodes in software";
}

/** The monitor's reading that belongs to a device (a GPU only). */
export function monitorFor(device: Pick<HardwareDevice, "key" | "id" | "kind">, gpus: readonly MonitorGpu[]): MonitorGpu | null {
  if (device.kind !== "gpu") return null;
  return gpus.find((g) => g.pciAddress === device.key) ?? gpus.find((g) => g.id === device.id) ?? null;
}

function pct(value: number): string {
  return `${Math.round(Math.min(100, Math.max(0, value)))} %`;
}

export type StatusTone = "ok" | "off" | "warn";

export interface DeviceStatus {
  text: string;
  tone: StatusTone;
  /** True when no codec is confirmed and software is missing. */
  needsSoftware: boolean;
}

/** The Status row of a device: "Ready", "1 of 4 in use", "Asleep" or "Needs software". */
export function deviceStatus(device: HardwareDevice, monitor: MonitorGpu | null = null): DeviceStatus {
  const state = monitor?.state ?? device.state;
  if (device.codecs.length === 0 && (device.message || !device.available)) {
    return { text: "Needs software to encode video", tone: "warn", needsSoftware: true };
  }
  if (device.slots === 0) return { text: "Turned off for apps (0 videos at once)", tone: "off", needsSoftware: false };
  const inUse = `${device.used} of ${device.slots} in use`;
  if (state === "asleep") return { text: device.used > 0 ? inUse : "Asleep, wakes when an app needs it", tone: device.used > 0 ? "ok" : "off", needsSoftware: false };
  if (state === "unavailable") return { text: "No reading", tone: "off", needsSoftware: false };
  if (device.used > 0) return { text: inUse, tone: "ok", needsSoftware: false };
  if (state === "waiting") return { text: "Waiting for the first reading", tone: "off", needsSoftware: false };
  return { text: "Ready", tone: "ok", needsSoftware: false };
}

// ---- Device page ----------------------------------------------------------------------

export type CodecStatus = "works" | "needs" | "restart" | "unsupported" | "other";

export interface CodecRow {
  codec: string;
  /** Works, needs a package (button), needs the root helper restarted, is not offered by the device, or did not confirm. */
  status: CodecStatus;
  confirmed: boolean;
  /** "H.264". */
  label: string;
  /** "VA-API · vah264enc" for a working codec. */
  detail: string;
  /** The package the Install button adds. */
  install: HardwareInstallPackage | null;
  /** The probe's own words about what is missing. */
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

/** Why the Install button is missing for a row that names a package. */
export const RESTART_HELPER_TEXT = "Restart rast-terminal.service on the server, then Rescan, to install from here.";

/** Confirmed encodes first, then the codecs that need something installed or that the device lacks. */
export function codecRows(device: Pick<HardwareDevice, "key" | "kind">, rows: readonly HardwareVideoRow[]): CodecRow[] {
  const mine = videoRowsFor(device, rows);
  const confirmed = mine
    .filter((r) => r.confirmed)
    .map<CodecRow>((r) => ({
      codec: r.codec,
      status: "works",
      confirmed: true,
      label: codecLabel(r.codec),
      detail: [apiLabel(r.api), r.element].filter(Boolean).join(" · "),
      install: null,
      hint: null,
    }));
  const seen = new Set(confirmed.map((r) => r.codec));
  const missing: CodecRow[] = [];
  for (const r of mine) {
    if (r.confirmed || seen.has(r.codec)) continue;
    seen.add(r.codec);
    const status: CodecStatus = r.install ? "needs" : r.hint ? "restart" : r.failure === "missing-element" || r.failure === null ? "unsupported" : "other";
    missing.push({
      codec: r.codec,
      status,
      confirmed: false,
      label: codecLabel(r.codec),
      detail: apiLabel(r.api),
      install: r.install,
      hint: r.hint ?? r.error,
    });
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

// ---- "Videos at once" ----------------------------------------------------------------------------

export type SlotsInput = { ok: true; slots: number | null } | { ok: false; error: string };

/** "Default (4)" for the field's placeholder. */
export function defaultSlotsLabel(slotsDefault: number): string {
  return `Default (${slotsDefault})`;
}

/**
 * The "Videos at once" field: empty (or the default's number) means the default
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

// ---- Installing software ---------------------------------------------------------------------

/** How big NVIDIA's download is, in words: the libraries are taken from one installer file. */
export const NVIDIA_DOWNLOAD_SIZE = "about 350 MB";

const MANAGER_NAMES: Record<string, string> = { apt: "apt", dnf: "dnf", zypper: "zypper", pacman: "pacman" };

/** "Ubuntu 26.04 LTS · installs with apt". */
export function systemText(system: HardwareSystem | null): string {
  if (!system) return "Not read yet";
  if (system.manager) return `${system.name} · installs with ${MANAGER_NAMES[system.manager] ?? system.manager}`;
  return system.immutable ? `${system.name} · image-based system` : system.name;
}

/** The plain line under the "Server system" row. */
export function systemNote(system: HardwareSystem | null): string {
  return system?.manager
    ? "RAST installs encoder software with this system's own package tool."
    : "RAST shows what each encoder needs; NVIDIA's libraries install straight from NVIDIA.";
}

/** The words of a need: its label, else the package that serves it. */
export function needName(install: HardwareInstallPackage): string {
  return install.label ?? install.upstream ?? install.package ?? "more software";
}

/** "Intel VA-API driver" or "Intel VA-API driver and VA-API tools" for an entry that serves several needs. */
export function needsName(install: HardwareInstallPackage & { labels?: readonly string[] }): string {
  const labels = install.labels?.length ? install.labels : [needName(install)];
  return labels.length > 1 ? `${labels.slice(0, -1).join(", ")} and ${labels[labels.length - 1]}` : labels[0]!;
}

/** "Needs Intel VA-API driver". */
export function needsLine(install: HardwareInstallPackage & { labels?: readonly string[] }): string {
  return `Needs ${needsName(install)}`;
}

/** The muted line under a need: "intel-media-driver · dnf", or the driver NVIDIA's download takes. */
export function packageLine(install: HardwareInstallPackage): string {
  if (install.source === "nvidia") return `${install.version ? `Driver ${install.version}` : "Running driver"} · from NVIDIA`;
  if (!install.package) return install.upstream ?? "";
  return install.manager ? `${install.package} · ${install.manager}` : install.package;
}

/** True when the package waits for a repository that is off. */
export function repositoryOff(install: HardwareInstallPackage): boolean {
  return install.repository !== null && !install.repository.enabled;
}

/** "Turn on RPM Fusion nonfree first". */
export function repositoryLine(repository: HardwareRepository): string {
  return `Turn on ${repository.name} first`;
}

/** What an NVIDIA download does, before Install. */
export function nvidiaDownloadText(install: HardwareInstallPackage): string {
  const driver = install.version ? `driver ${install.version}` : "the driver now running";
  return `Downloads NVIDIA's libraries for ${driver} (${NVIDIA_DOWNLOAD_SIZE}) and keeps only the video parts. NVIDIA's installer itself never runs.`;
}

/** The line for an NVIDIA package that falls back to NVIDIA's download. */
export function nvidiaFallbackText(install: HardwareInstallPackage): string {
  return `If ${install.manager ?? "the package tool"} has no matching package, RAST downloads it from NVIDIA.`;
}

/** True when NVIDIA's download is part of this install (its license line shows before Install). */
export function usesNvidiaDownload(install: HardwareInstallPackage): boolean {
  return install.source === "nvidia" || install.fallback === "nvidia";
}

/** The line for a need that has nothing for RAST to install on this system (the project's name is its muted line). */
export const MANUAL_TEXT = "Install it with your system's package tool.";

/** The words of an error the install POST answers with, for the page. */
export function installErrorText(code: string, message: string, repository: HardwareRepository | null): string {
  switch (code) {
    case "helper_restart":
      return "Restart rast-terminal.service on the server, then try again.";
    case "repository_off":
      return repository ? `${repositoryLine(repository)}, then use Rescan.` : "Turn on the software source it needs first, then use Rescan.";
    case "in_progress":
      return "An install or a scan is running. Try again when it is done.";
    case "not_suggested":
      return "The last scan suggests something else now. Use Rescan to look again.";
    default:
      return message;
  }
}

/** Needs of encoders that this system has no package for: one entry per need, in the rows' order. */
export function manualNeeds(rows: readonly HardwareVideoRow[]): HardwareInstallPackage[] {
  const out: HardwareInstallPackage[] = [];
  for (const r of rows) {
    const i = r.install;
    if (r.direction !== "encode" || r.confirmed || !i || i.package) continue;
    if (out.some((o) => (o.need ?? o.upstream) === (i.need ?? i.upstream))) continue;
    out.push(i);
  }
  return out;
}

// ---- Browser sessions ----------------------------------------------------------------------------

const REQUIREMENT_KEYS: SessionRequirementKey[] = ["browser", "network", "display", "media", "audio", "users"];

function parseSession(raw: unknown): HardwareSession | null {
  const e = obj(raw);
  const sessionId = str(e.sessionId);
  if (!sessionId) return null;
  const app = obj(e.app);
  const user = obj(e.user);
  return {
    sessionId,
    app: { id: str(app.id), name: str(app.name, str(app.id, "App")) },
    user: { id: num(user.id), username: str(user.username), displayName: str(user.displayName, str(user.username)) },
    kind: str(e.kind, "browser"),
    browser: str(e.browser),
    encoder: str(e.encoder),
    width: num(e.width),
    height: num(e.height),
    audio: e.audio === true,
    startedAt: num(e.startedAt),
  };
}

function parseRequirements(raw: unknown): SessionRequirements {
  const e = obj(raw);
  const helper = e.helper === "ok" || e.helper === "old" || e.helper === "off" ? e.helper : "unknown";
  const rows = REQUIREMENT_KEYS.map<SessionRequirement>((key) => {
    const r = obj(e[key]);
    const state = r.state === "ok" || r.state === "missing" ? r.state : "unknown";
    const name = strOrNull(r.name);
    const version = strOrNull(r.version);
    return {
      key,
      state,
      need: strOrNull(r.need),
      message: strOrNull(r.message),
      detail: name ? (version ? `${name} ${version.split(".")[0]}` : name) : null,
    };
  });
  return { ready: e.ready === true, helper, rows };
}

/** `GET /api/hardware/sessions`. */
export function parseSessions(raw: unknown): HardwareSessions {
  const e = obj(raw);
  const limits = obj(e.limits);
  return {
    revision: num(e.revision),
    limits: { perServer: Math.max(0, Math.round(num(limits.perServer))), running: Math.max(0, Math.round(num(limits.running))) },
    requirements: parseRequirements(e.requirements),
    sessions: (Array.isArray(e.sessions) ? e.sessions : []).map(parseSession).filter((x): x is HardwareSession => x !== null),
  };
}

/** The switch's explanation under each app that declares sessions. */
export const SESSIONS_SWITCH_TEXT =
  "Lets the app start a real Chrome browser on this server for each person. The app controls those browsers, their pages and sign-ins. Each browser runs as its own user inside a sandbox, on a private network that reaches the public internet only.";

/** The switch's explanation under each app that asks for web apps. */
export const WEB_APPS_SWITCH_TEXT =
  "Lets the app see the web apps on this server and deploy them, as their owners do with Deploy. It may also hand over a web app's files, from a repository it reads for you, and make previews of an app. Files it hands over run with that app's variables and database, so allow it for an app you trust. Each deployment shows the app's name.";

/** The switch's explanation under each app that asks for the app engine. */
export const ENGINE_SWITCH_TEXT =
  "Lets the app make and run web apps on this server: it builds and starts them in containers, gives them domains and databases, also ones already on the server's MySQL, and decides what goes live. It may take over the apps that Web Apps runs, with their variables, and read the folders it makes apps of: any folder in an administrator's Home or a shared folder they may open. Allow it for an app you trust. Turned off, its web apps keep running as they are, and Web Apps can take them back.";

/** What the Apps tab and In use explain about browser sessions. */
export const SESSIONS_INTRO_TEXT =
  "A browser session is a real browser that RAST runs on this server for one person, so an app can show it in its window. Apps start them only after you turn them on.";

/** "Ends 1 browser session" / "Ends 3 browser sessions". */
export function endsSessionsText(count: number): string {
  return `Ends ${count} browser session${count === 1 ? "" : "s"}`;
}

/** "Google Chrome 158 · GeForce (nvenc) · 1920×1080 · Sound on": the value line of a session row. */
export function sessionLine(session: Pick<HardwareSession, "browser" | "encoder" | "width" | "height" | "audio">): string {
  return [
    session.browser || "Browser",
    session.encoder || "Software encoder",
    `${session.width}×${session.height}`,
    session.audio ? "Sound on" : "Sound off",
  ].join(" · ");
}

/** "12 min" / "1 h 5 min" / "Just started": how long a session has run. */
export function ranFor(startedAt: number, now: number = Date.now()): string {
  const minutes = Math.floor(Math.max(0, now - startedAt) / 60_000);
  if (minutes < 1) return "Just started";
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} h ${minutes % 60} min`;
  return `${Math.floor(hours / 24)} d ${hours % 24} h`;
}

/** The row label and the plain explanation of each requirement. */
export const REQUIREMENT_WORDS: Record<SessionRequirementKey, { label: string; why: string }> = {
  browser: { label: "Browser", why: "The Chrome or Chromium that each session runs." },
  network: { label: "Private network", why: "Gives each browser its own network that reaches the public internet only, and keeps this server's own services out of its reach." },
  display: { label: "Virtual screen", why: "A screen inside each session where the browser draws its pages." },
  media: { label: "Video streaming", why: "GStreamer parts that turn the screen into video for the app's window." },
  audio: { label: "Sound", why: "Carries the browser's sound to the window. Sessions run without sound until it is installed." },
  users: { label: "Free user ids", why: "Each account's browser runs as a user of its own. A new one needs room among the server's system user ids." },
};

/** "Ready", "Not installed" or "Waiting for the helper" for a requirement's value. */
export function requirementState(row: SessionRequirement): string {
  if (row.state === "ok") return row.detail ? `Ready · ${row.detail}` : "Ready";
  if (row.state === "missing") return row.key === "users" ? "Too few free" : "Not installed";
  return "Waiting for the helper";
}

/** The Install entry that serves a missing requirement: by the entry's needs, packaged first, then a page of its own. */
export function installFor(
  row: SessionRequirement,
  report: Pick<HardwareReport, "install" | "sessionManual">,
): HardwareInstallPackage | null {
  if (!row.need) return null;
  const packaged = report.install.find((i) => i.need === row.need || i.needs.includes(row.need!));
  if (packaged) return packaged;
  return report.sessionManual.find((i) => i.need === row.need || i.needs.includes(row.need!)) ?? null;
}

/** The helper line for the requirements section: null when the helper is fine. */
export function sessionHelperText(helper: SessionRequirements["helper"]): string | null {
  if (helper === "old") return `RAST's helper is older than browser sessions need. ${RESTART_HELPER_TEXT}`;
  if (helper === "off") return "RAST's helper (rast-terminal.service) is not running. Start it on the server, then the parts below show their state.";
  return null;
}
