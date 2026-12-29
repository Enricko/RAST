// Pure helpers for the App Center (unit-tested in tests/packages.test.ts).

import type { AppPackage, HostOffer, HostService, JobHistory, PackageView, SystemInstall, SystemLinks, VersionChoice } from "./types";

export type PackageFilter = "all" | "installed" | "updates";

/** Tile order: updates first, then installed, then the rest; by name within each. */
export function sortForTiles(packages: PackageView[]): PackageView[] {
  const rank = (p: PackageView) => (p.updates.length > 0 || hostUpdate(p) ? 0 : p.installed.length > 0 || p.system || p.hostService ? 1 : 2);
  return [...packages].sort((a, b) => rank(a) - rank(b) || a.name.localeCompare(b.name));
}

/** RAST apps in a list view: Installed shows installed ones, Updates none. */
export function filterApps(apps: AppPackage[], view: PackageFilter, query: string): AppPackage[] {
  if (view === "updates") return [];
  const needle = query.trim().toLowerCase();
  return apps.filter(
    (app) =>
      (view !== "installed" || app.installed) &&
      (!needle || `${app.name} ${app.description} ${app.id}`.toLowerCase().includes(needle)),
  );
}

/** The catalog package that provides an app (RAST AI's `ai-agent`), if any. */
export function packageOfApp(app: AppPackage, packages: PackageView[]): PackageView | undefined {
  return packages.find((p) => p.appId === app.id);
}

/** Packages that show on an app tile in the list instead of a tile of their own. */
export function onAppTiles(apps: AppPackage[], packages: PackageView[]): Set<string> {
  const ids = new Set(apps.map((app) => app.id));
  return new Set(packages.filter((p) => p.appId && ids.has(p.appId)).map((p) => p.id));
}

/** Whether a catalog/installed package provides a desktop app (not a runtime). */
export function isAppPackage(p: Pick<PackageView, "packageType">): boolean {
  return p.packageType === "app";
}

/**
 * Split visible packages into desktop app packages (VS Code, Craft apps,
 * …) and runtimes/other packages. Packages already represented on a RAST app
 * tile (such as RAST AI) are excluded from both.
 */
export function splitPackages(
  apps: AppPackage[],
  packages: PackageView[],
  view: PackageFilter,
  query = "",
): { appPackages: PackageView[]; runtimes: PackageView[] } {
  const shownOnApps = onAppTiles(apps, packages);
  const visible = sortForTiles(filterPackages(packages, view, query)).filter((p) => !shownOnApps.has(p.id));
  if (view === "updates") return { appPackages: [], runtimes: visible };
  const appPackages: PackageView[] = [];
  const runtimes: PackageView[] = [];
  for (const p of visible) {
    if (isAppPackage(p)) appPackages.push(p);
    else runtimes.push(p);
  }
  return { appPackages, runtimes };
}

/** The short line under an app's name: its package's version when it has one. */
export function appTileLine(app: AppPackage, pkg?: PackageView): string {
  const kind = app.removable ? "Optional app" : "Built-in app";
  if (!pkg) return kind;
  const update = pkg.updates[0];
  if (update) return `${update.from} → ${update.to}`;
  const installed = installedLabel(pkg);
  if (installed) return `Version ${installed}`;
  const next = pkg.official ? suggestedVersion(pkg) : null;
  return next ? `${next.version} available` : kind;
}

/** Packages shown by a sidebar view, filtered by a free-text query. */
export function filterPackages(packages: PackageView[], view: PackageFilter, query = ""): PackageView[] {
  const q = query.trim().toLowerCase();
  return packages.filter((p) => {
    if (view === "installed" && p.installed.length === 0 && !p.system && !p.hostService) return false;
    if (view === "updates" && p.updateState === "none" && !hostUpdate(p)) return false;
    if (!q) return true;
    return [p.name, p.id, p.description, p.publisher.name, p.sourceRepo ?? ""].some((v) => v.toLowerCase().includes(q));
  });
}

/** What a package tile offers: one action and one short line. */
export type TileAction = "update" | "install" | "installed" | "unavailable" | "none";

export interface TileState {
  action: TileAction;
  /** One short line under the name, e.g. "8.5.4 → 8.5.12" or "8.5.4 · System". */
  subtitle: string;
  /** Version the action installs (update and install only). */
  version?: string;
  /** Whether the installed version becomes the default (terminal command). */
  makeDefault?: boolean;
  /** It is about the server's own copy (its MySQL), which apt installs and updates. */
  server?: boolean;
}

/** The version a tile shows as installed: the default, else the first, else the system's. */
export function installedLabel(p: PackageView): string | null {
  const shown = p.installed.find((v) => v.isDefault) ?? p.installed[0];
  if (shown) {
    const more = p.installed.length - 1;
    return more > 0 ? `${shown.version} +${more}` : shown.version;
  }
  if (p.system) return systemVersionLabel(p.system);
  return null;
}

/** "8.5.4 · System": what the server has from outside App Center. */
export function systemVersionLabel(s: { version?: string | null }): string {
  return `${s.version ?? "Unknown version"} · System`;
}

/** The newer version apt has for the server's own copy, if App Center can install it. */
export function hostUpdate(p: Pick<PackageView, "hostService">): { from: string; to: string } | null {
  const own = p.hostService;
  if (!own?.update || own.source !== "apt") return null;
  return { from: own.version ?? "?", to: own.update };
}

export function tileState(p: PackageView): TileState {
  // The server's own copy comes first: every account and root use it.
  const server = hostUpdate(p);
  if (server) return { action: "update", subtitle: `${server.from} → ${server.to}`, version: server.to, server: true };
  const update = p.updates[0];
  if (update) {
    return { action: "update", subtitle: `${update.from} → ${update.to}`, version: update.to, makeDefault: update.replacesDefault };
  }
  const installed = installedLabel(p);
  if (installed) return { action: "installed", subtitle: installed };
  if (p.hostService) return { action: "installed", subtitle: systemVersionLabel(p.hostService), server: true };
  if (p.hostOffer) return { action: "install", subtitle: p.hostOffer.version, version: p.hostOffer.version, server: true };
  const next = p.official ? suggestedVersion(p) : null;
  if (next) return { action: "install", subtitle: next.version, version: next.version, makeDefault: true };
  if (p.unavailableReason) return { action: "unavailable", subtitle: "Not available" };
  return { action: "none", subtitle: "Not installed" };
}

/** The coloured status line under a package's name on its page (text, not only colour). */
export function statusLine(p: PackageView): { kind: "update" | "installed" | "available" | "unavailable"; text: string } {
  const server = hostUpdate(p);
  if (server) return { kind: "update", text: `Update available: ${server.from} → ${server.to}` };
  const update = p.updates[0];
  if (update) return { kind: "update", text: `Update available: ${update.from}${update.fromSystem ? " (system)" : ""} → ${update.to}` };
  if (p.installed.length > 0 || p.system) {
    const where = p.installed.length === 0 ? " (system)" : "";
    return { kind: "installed", text: p.latest ? `Installed${where} · ${upToDateText(p).replace(/^Up/, "up")}` : `Installed${where}` };
  }
  if (p.hostService) {
    const s = p.hostService;
    return { kind: "installed", text: `Installed for the whole server${s.source === "apt" ? " · up to date" : ""}${s.running ? "" : " · stopped"}` };
  }
  if (p.official && suggestedVersion(p)) return { kind: "available", text: "Not installed" };
  return { kind: "unavailable", text: p.unavailableReason ? "Not available for this server" : "Not installed" };
}

/** "Up to date", naming the release line when a newer line exists. */
export function upToDateText(p: PackageView): string {
  const current = p.installed.find((v) => v.isDefault)?.channel ?? (p.system?.version ? channelOf(p.system.version, p.versions) : null);
  const line = current ? p.versions.find((v) => v.channel === current) : undefined;
  if (!line || !p.latest || p.latest.channel === line.channel) return "Up to date";
  return `Up to date in ${line.channelLabel || line.channel}`;
}

/** The catalog channel a version belongs to (longest matching channel id). */
function channelOf(version: string, versions: VersionChoice[]): string | null {
  let best: string | null = null;
  for (const v of versions) {
    const c = v.channel;
    if ((version === c || version.startsWith(`${c}.`)) && (!best || c.length > best.length)) best = c;
  }
  return best;
}

/** Host part of a URL for compact links ("nodejs.org"). */
export function linkLabel(url: string): string {
  try {
    return new URL(url).host.replace(/^www\./, "");
  } catch {
    return url;
  }
}

/** Short status line for a package card. */
export function updateSummary(p: PackageView): { kind: "ready" | "detected" | "none"; text: string } {
  const ready = p.updates[0];
  if (ready) {
    const more = p.updates.length > 1 ? ` (+${p.updates.length - 1} more)` : "";
    const from = ready.fromSystem ? `${ready.from} (system)` : ready.from;
    return { kind: "ready", text: `Update ready: ${from} → ${ready.to}${more}` };
  }
  const detected = p.detected[0];
  if (p.updateState === "detected" && detected) {
    return {
      kind: "detected",
      text:
        detected.source === "github"
          ? `New release ${detected.version} published — review before installing`
          : `New upstream ${detected.version} detected — ${stateLabel(detected.state)}`,
    };
  }
  return { kind: "none", text: "" };
}

export function stateLabel(state: string): string {
  switch (state) {
    case "pending":
      return "waiting for the catalog workflow";
    case "verifying":
      return "being verified";
    case "building":
      return "being built";
    case "failed":
      return "verification failed";
    case "review":
      return "needs review";
    default:
      return state || "not verified yet";
  }
}

/** Versions grouped by channel, newest channel first (input is newest-first). */
export function groupByChannel(versions: VersionChoice[]): Array<{ channel: string; label: string; versions: VersionChoice[] }> {
  const groups: Array<{ channel: string; label: string; versions: VersionChoice[] }> = [];
  for (const v of versions) {
    let group = groups.find((g) => g.channel === v.channel);
    if (!group) {
      const status = v.channelStatus ? ` · ${v.channelStatus}` : "";
      group = { channel: v.channel, label: `${v.channelLabel || v.channel}${status}`, versions: [] };
      groups.push(group);
    }
    group.versions.push(v);
  }
  return groups;
}

/** Label of a version in the picker. */
export function versionOptionLabel(v: VersionChoice): string {
  const parts = [v.version];
  if (v.revision > 1) parts.push(`rev ${v.revision}`);
  if (v.prerelease) parts.push("pre-release");
  if (v.installedRevision != null) {
    parts.push(v.installedRevision < v.revision ? "installed (older revision)" : "installed");
  }
  if (!v.compatible) parts.push("unavailable");
  return parts.join(" · ");
}

/** Where a system runtime comes from, e.g. "apt · php8.5-cli" or "manual install". */
export function systemSourceLabel(s: Pick<SystemInstall, "source" | "sourcePackage"> & Partial<Pick<SystemInstall, "displaced">>): string {
  if (s.source === "apt") return s.sourcePackage ? `apt · ${s.sourcePackage}` : "apt";
  if (s.source === "snap") return "snap";
  return s.displaced ? "manual install · moved aside" : "manual install";
}

/** "This server runs MySQL 8.4.13.1", or "has" while it is stopped. */
export function hostServiceText(s: Pick<HostService, "name" | "version" | "running">): string {
  return `This server ${s.running ? "runs" : "has"} ${hostServiceName(s)}`;
}

/** "MySQL 8.4.13.1". */
export function hostServiceName(s: Pick<HostService, "name" | "version">): string {
  return s.version ? `${s.name} ${s.version}` : s.name;
}

/** Where the server's own service comes from, its port and its updates. */
export function hostServiceDetails(s: Pick<HostService, "source" | "sourcePackage" | "running" | "port" | "update" | "automaticUpdates">): string {
  const parts = [systemSourceLabel(s)];
  if (s.running && s.port) parts.push(`port ${s.port}`);
  // Only apt says which versions there are.
  if (s.source === "apt" && !s.update) parts.push(s.automaticUpdates ? "kept up to date by the server" : "up to date");
  return parts.join(" · ");
}

/**
 * What the dialog says before the server's own copy is updated: what RAST
 * does first, that it is away for a while, and the way back.
 */
export function hostUpdateText(s: Pick<HostService, "name" | "version" | "update">): string {
  return (
    `RAST first saves every database of this server in a backup file, then installs ${s.name} ${s.update ?? ""} from the server's package sources. ` +
    `Your databases, accounts and settings stay. ${s.name} stops for a few minutes meanwhile, so websites and apps that use it wait for it; on a busy disk it takes longer. ` +
    `${s.name} cannot go back to an older version: for that, restore the backup.`
  );
}

/** What the dialog says before the server gets a copy of its own. */
export function hostInstallText(o: Pick<HostOffer, "name" | "version" | "package">): string {
  return (
    `One ${o.name} for the whole server: every account, website and service can use it, and root, with the command ${o.name.toLowerCase()}. ` +
    `RAST installs ${o.package} ${o.version} from the server's package sources and starts it with the server. It listens on this server only, on port 3306.`
  );
}

/** Packages that work with another package's service: phpMyAdmin with MySQL. */
const WORKS_WITH: Record<string, string> = { phpmyadmin: "mysql" };

/**
 * What the page of an app says about the server's own copy of the service it
 * works with: administrators open that one with it too. `null` without such a
 * service.
 */
export function worksWithNote(p: Pick<PackageView, "id">, packages: Array<Pick<PackageView, "id" | "name" | "hostService">>): string | null {
  const service = packages.find((other) => other.id === WORKS_WITH[p.id]);
  if (!service?.hostService) return null;
  return `Opens the databases of your ${service.name} app and, for administrators, of this server's own ${hostServiceName(service.hostService)}.`;
}

/**
 * The version people read about when the server's package sources do not have
 * it yet: the catalog is checked against the maker's releases every hour.
 */
export function hostComing(p: Pick<PackageView, "hostService" | "latest">): string | null {
  const own = p.hostService;
  const newest = p.latest?.version;
  if (!own?.version || own.update || own.source !== "apt" || !newest) return null;
  return compareVersions(newest, own.version) > 0 ? newest : null;
}

/** Compares dotted versions by their numbers: "8.4.14" is newer than "8.4.13.1". */
export function compareVersions(a: string, b: string): number {
  const numbers = (v: string) => v.split(/[^0-9]+/).filter(Boolean).map(Number);
  const [left, right] = [numbers(a), numbers(b)];
  for (let i = 0; i < Math.max(left.length, right.length); i++) {
    const diff = (left[i] ?? 0) - (right[i] ?? 0);
    if (diff !== 0) return diff;
  }
  return 0;
}

/** The version a fresh install would pick: newest compatible, not installed, stable. */
export function suggestedVersion(p: PackageView): VersionChoice | null {
  const fresh = p.versions.filter((v) => v.compatible && v.installedRevision == null);
  return fresh.find((v) => !v.prerelease) ?? fresh[0] ?? null;
}

export function jobActionLabel(job: Pick<JobHistory, "action" | "version">): string {
  const verb = job.action === "update" ? "Update to" : job.action === "reinstall" ? "Reinstall" : "Install";
  return `${verb} ${job.version}`;
}

/**
 * Whether a running install can still be cancelled. From "Moving into place"
 * (the server's `CANCEL_ENDS_AT`) the install finishes; everything before it
 * (queued, downloading, extracting, checking) stops cleanly.
 */
export function jobCancellable(message: string): boolean {
  return !/^(Moving into place|Recording installation|Making it the RAST default)/.test(message);
}

/** What `sudo`, services and scripts run for the package's main command. */
export function systemWideText(
  p: Pick<PackageView, "official" | "defaultVersion" | "terminal" | "system">,
  links: SystemLinks | undefined,
): { text: string; sub?: string } | null {
  const command = p.terminal?.command;
  if (!p.official || !p.defaultVersion || !command) return null;
  if (!links?.enabled) {
    const system = p.system && !p.system.displaced ? `the system ${p.system.version ?? "version"}` : "nothing (not on their PATH)";
    return { text: `run ${system}`, sub: "App Center versions are for login shells only (packages_system_wide = false)" };
  }
  if (links.linked.includes(command)) return { text: `run ${p.defaultVersion}`, sub: `Linked in ${links.directory}` };
  if (!links.watcher) return { text: "Not linked yet", sub: "Run sudo rast packages path sync once" };
  return { text: "Linking…" };
}

export function jobFraction(progress: number, total: number): number {
  if (!total || total <= 0) return 0;
  return Math.max(0, Math.min(1, progress / total));
}

export function shortSha(sha: string | undefined | null): string {
  return sha ? `${sha.slice(0, 12)}…` : "";
}

/** `VS Code, Circuit Studio and 9 more`. */
export function someOf(names: string[], shown = 2): string {
  if (names.length <= shown + 1) return names.length > 1 ? `${names.slice(0, -1).join(", ")} and ${names.at(-1)}` : names.join("");
  return `${names.slice(0, shown).join(", ")} and ${names.length - shown} more`;
}

/** Stable accent colour for a package monogram. */
export function monogramColor(id: string): string {
  const known: Record<string, string> = {
    python: "#3776AB",
    php: "#777BB4",
    go: "#00ADD8",
    nodejs: "#3C873A",
    lua: "#2C2D72",
  };
  if (known[id]) return known[id];
  let hash = 0;
  for (const ch of id) hash = (hash * 31 + ch.charCodeAt(0)) >>> 0;
  return `hsl(${hash % 360} 45% 42%)`;
}

export function monogram(name: string, id = ""): string {
  const known: Record<string, string> = { nodejs: "JS", python: "Py", php: "PHP", go: "Go", lua: "Lua" };
  if (known[id]) return known[id];
  const letters = name.replace(/[^A-Za-z0-9]/g, "");
  if (!letters) return "?";
  return letters.length > 2 && /^[A-Z]{2,}/.test(letters) ? letters.slice(0, 3) : letters.slice(0, 2).replace(/^./, (c) => c.toUpperCase());
}

/** Allowed icon types; anything else is ignored (the tile falls back to a monogram). */
const PACKAGE_ICON_TYPES = new Set(["image/svg+xml", "image/png"]);
/** ~64 KiB decoded icon; base64 is ~4/3 of that. */
const PACKAGE_ICON_MAX_BASE64 = 96 * 1024;

/**
 * Build a safe data: URI for a package icon.
 *
 * The backend validates icons before publishing them, but the browser must not
 * trust catalog/manifest data: only the two image types RAST supports are
 * rendered, the payload must be plain base64, and it is bounded. SVGs are
 * served through an `<img>` element (script execution and external references
 * are blocked there), never injected as inline markup.
 */
export function packageIconDataUrl(icon: { mediaType?: unknown; data?: unknown } | null | undefined): string | null {
  if (!icon || typeof icon !== "object") return null;
  const mediaType = typeof icon.mediaType === "string" ? icon.mediaType : "";
  const data = typeof icon.data === "string" ? icon.data.trim() : "";
  if (!PACKAGE_ICON_TYPES.has(mediaType)) return null;
  if (!data || data.length > PACKAGE_ICON_MAX_BASE64) return null;
  if (data.length % 4 !== 0 || !/^[A-Za-z0-9+/]+={0,2}$/.test(data)) return null;
  return `data:${mediaType};base64,${data}`;
}
