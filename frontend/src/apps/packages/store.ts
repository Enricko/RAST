// App Center as a store: pure helpers for its pages (Home, Apps, Developer
// tools, Server, Installed, Updates and search results). Unit-tested in
// tests/app-center-store.test.ts.

import { filterApps, hostUpdate, isAppPackage, onAppTiles, sortForTiles } from "./format";
import type { AppPackage, PackageView, ServerComponent } from "./types";

/** The pages in the sidebar. */
export type StoreView = "home" | "apps" | "tools" | "server" | "installed" | "updates";

export const STORE_VIEWS: Array<{ id: StoreView; label: string; icon: string }> = [
  { id: "home", label: "Home", icon: "home" },
  { id: "apps", label: "Apps", icon: "apps" },
  { id: "tools", label: "Developer tools", icon: "terminal" },
  { id: "server", label: "Server", icon: "cpu" },
];

export const LIBRARY_VIEWS: Array<{ id: StoreView; label: string; icon: string }> = [
  { id: "installed", label: "Installed", icon: "check" },
  { id: "updates", label: "Updates", icon: "refresh" },
];

/**
 * A saved or requested view. Older windows saved "all" (the whole list), which
 * is Home now; "runtimes" is an alias of Developer tools.
 */
export function parseView(value: unknown): StoreView | null {
  switch (value) {
    case "home":
    case "apps":
    case "tools":
    case "server":
    case "installed":
    case "updates":
      return value;
    case "all":
      return "home";
    case "runtimes":
      return "tools";
    default:
      return null;
  }
}

export function viewLabel(view: StoreView): string {
  return [...STORE_VIEWS, ...LIBRARY_VIEWS].find((v) => v.id === view)?.label ?? "App Center";
}

/** Developer tool groups (chips on the Developer tools page). */
export type ToolCategory = "languages" | "build" | "databases" | "other";

export const TOOL_CATEGORIES: Array<{ id: ToolCategory; label: string }> = [
  { id: "languages", label: "Languages and SDKs" },
  { id: "build", label: "Build tools and package managers" },
  { id: "databases", label: "Databases" },
  { id: "other", label: "Other" },
];

const DATABASES = new Set(["postgresql", "sqlite", "redis", "valkey", "mariadb", "mongodb"]);
const BUILD_TOOLS = new Set(["composer", "cmake", "gradle", "maven", "make", "ninja", "meson", "pnpm", "yarn", "poetry", "uv"]);
const LANGUAGES = new Set([
  "python",
  "php",
  "go",
  "nodejs",
  "rust",
  "java",
  "bun",
  "deno",
  "dotnet",
  "clang",
  "flutter",
  "zig",
  "kotlin",
  "lua",
  "ruby",
  "perl",
  "elixir",
  "erlang",
  "swift",
  "dart",
  "scala",
]);

export function toolCategory(p: Pick<PackageView, "id" | "official">): ToolCategory {
  if (BUILD_TOOLS.has(p.id)) return "build";
  if (DATABASES.has(p.id)) return "databases";
  if (LANGUAGES.has(p.id)) return "languages";
  return "other";
}

export function toolCategoryLabel(category: ToolCategory): string {
  return TOOL_CATEGORIES.find((c) => c.id === category)?.label ?? "Other";
}

/** True when every word of the query is somewhere in the text (case-insensitive). */
export function matchesQuery(query: string, ...parts: Array<string | null | undefined>): boolean {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return true;
  const text = parts.filter(Boolean).join(" ").toLowerCase();
  return words.every((word) => text.includes(word));
}

function packageMatches(p: PackageView, query: string): boolean {
  return matchesQuery(query, p.name, p.id, p.description, p.publisher.name, p.sourceRepo, p.official ? "" : "github");
}

function componentMatches(c: ServerComponent, query: string): boolean {
  return matchesQuery(query, c.name, c.id, c.summary, c.usedBy, c.about);
}

/** Packages that are installed (by App Center or on the system). */
export function isInstalled(p: PackageView): boolean {
  return p.installed.length > 0 || Boolean(p.system);
}

/** What every page draws from: the overview split into kinds, in store order. */
export interface StoreSections {
  /** RAST's optional apps (Docker, Backup, RAST AI) and catalog app packages. */
  apps: AppPackage[];
  appPackages: PackageView[];
  /** RAST's built-in apps (always installed). */
  builtIn: AppPackage[];
  tools: PackageView[];
  components: ServerComponent[];
  /** Packages of services the server also runs by itself (its own MySQL). */
  hostServices: PackageView[];
}

/**
 * Everything App Center offers, split by kind. App packages that belong to a
 * RAST app (RAST AI) show on that app's card, not on their own.
 */
export function storeSections(apps: AppPackage[], packages: PackageView[], components: ServerComponent[], query = ""): StoreSections {
  const listed = filterApps(apps, "all", query);
  const onApps = onAppTiles(apps, packages);
  const visible = sortForTiles(packages.filter((p) => !onApps.has(p.id) && packageMatches(p, query)));
  return {
    apps: listed.filter((app) => app.removable),
    builtIn: listed.filter((app) => !app.removable),
    appPackages: visible.filter((p) => isAppPackage(p)),
    tools: visible.filter((p) => !isAppPackage(p)),
    components: components.filter((c) => componentMatches(c, query)),
    hostServices: sortByName(packages.filter((p) => p.hostService && packageMatches(p, query))),
  };
}

/** Only what is installed, for the Installed page. */
export function installedSections(sections: StoreSections): StoreSections {
  return {
    apps: sections.apps.filter((app) => app.installed),
    builtIn: sections.builtIn,
    appPackages: sections.appPackages.filter(isInstalled),
    tools: sections.tools.filter(isInstalled),
    components: sections.components.filter((c) => c.installed !== "none"),
    hostServices: sections.hostServices,
  };
}

export function sectionsEmpty(s: StoreSections, withBuiltIn = true): boolean {
  return (
    s.apps.length === 0 &&
    s.appPackages.length === 0 &&
    s.tools.length === 0 &&
    s.components.length === 0 &&
    (!withBuiltIn || s.builtIn.length === 0)
  );
}

/** Packages with a verified update that can be installed now, the server's own copy of a service included. */
export function readyUpdates(packages: PackageView[]): PackageView[] {
  return sortByName(packages.filter((p) => p.updates.length > 0 || hostUpdate(p)));
}

/**
 * Packages with a newer release that the catalog has not verified yet
 * (`updateState` "detected"): nothing to install until the catalog lists it.
 */
export function waitingUpdates(packages: PackageView[]): PackageView[] {
  return sortByName(packages.filter((p) => p.updates.length === 0 && p.updateState === "detected" && p.detected.length > 0));
}

function sortByName(packages: PackageView[]): PackageView[] {
  return [...packages].sort((a, b) => a.name.localeCompare(b.name));
}

/** The apps Home puts in its banner, most wanted first. */
const FEATURED = ["code-server", "android-emulator", "ai-agent"];

/**
 * The package in Home's banner: an update first (so it is not missed), else
 * the first featured app that is not installed yet, else the first featured
 * one, else any official app package.
 */
export function featuredPackage(packages: PackageView[]): PackageView | null {
  const apps = packages.filter((p) => isAppPackage(p) && p.official);
  const featured = FEATURED.map((id) => apps.find((p) => p.id === id)).filter((p): p is PackageView => Boolean(p));
  return (
    featured.find((p) => p.updates.length > 0) ??
    featured.find((p) => !isInstalled(p) && p.versions.length > 0) ??
    featured[0] ??
    apps[0] ??
    null
  );
}

/** A card's description: the first sentence, cut at a word near `max`. */
export function shortDescription(text: string, max = 110): string {
  const clean = text.replace(/\s+/g, " ").trim();
  const sentence = /^(.+?[.!?])(\s|$)/.exec(clean)?.[1] ?? clean;
  if (sentence.length <= max) return sentence;
  const cut = sentence.slice(0, max);
  const space = cut.lastIndexOf(" ");
  return `${(space > max * 0.6 ? cut.slice(0, space) : cut).replace(/[,;:.\s]+$/, "")}…`;
}

/** Who makes a package, as the card's second line. */
export function publisherText(p: Pick<PackageView, "official" | "source" | "publisher" | "sourceRepo">): string {
  if (p.official) return p.publisher.name;
  if (p.source === "local") return `${p.publisher.name} · Custom app`;
  return p.sourceRepo ?? p.publisher.name;
}

/** Total disk use of the versions App Center installed. */
export function installedSize(p: Pick<PackageView, "installed">): number {
  return p.installed.reduce((sum, v) => sum + (v.sizeBytes || 0), 0);
}

/** The icon for a server component (no package icon is published for them). */
export function componentIcon(id: string): string {
  if (id === "docker") return "docker";
  if (id === "ufw") return "shield";
  if (id === "unattended-upgrades") return "refresh";
  if (id === "fail2ban") return "shieldAlert";
  if (id.endsWith("microcode")) return "cpu";
  if (id === "libreoffice") return "file";
  return "box";
}
