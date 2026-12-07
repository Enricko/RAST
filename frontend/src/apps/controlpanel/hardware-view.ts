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
  };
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
    return [{ ...base, package: base.package, needs: strings(e.needs), labels: strings(e.labels), fixes, installing: e.installing === true, jobId: strOrNull(e.jobId) }];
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
