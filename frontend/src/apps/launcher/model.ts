// Pure parts of Applications: which group each app goes in, the sidebar's
// views and the search. Kept free of the DOM so the tests can check them.

export type LauncherGroupId = "everyday" | "developer" | "system" | "more";
export type LauncherViewId = "all" | "pinned" | "desktop" | LauncherGroupId;

export interface LauncherApp {
  id: string;
  name: string;
  description: string;
  /** Set for apps installed from App Center. */
  packageVersion?: string;
}

export interface LauncherGroup {
  id: LauncherGroupId;
  label: string;
  icon: string;
}

/** Groups in the order the "All apps" page shows them. */
export const LAUNCHER_GROUPS: readonly LauncherGroup[] = [
  { id: "everyday", label: "Everyday", icon: "folder" },
  { id: "developer", label: "Developer tools", icon: "terminal" },
  { id: "system", label: "System", icon: "settings" },
  { id: "more", label: "More apps", icon: "package" },
];

const GROUP_OF: Record<string, LauncherGroupId> = {
  // Everyday: files, mail, documents, the web and the assistant.
  files: "everyday",
  notepad: "everyday",
  mail: "everyday",
  wordcraft: "everyday",
  pdfcraft: "everyday",
  browser: "everyday",
  "web-browser": "everyday",
  "google-chrome": "everyday",
  agent: "everyday",
  // Developer tools.
  terminal: "developer",
  // RAST Deploy, RAST Pro's app for web apps.
  deploy: "developer",
  vscode: "developer",
  code: "developer",
  "rast-code": "developer",
  "circuit-studio": "developer",
  android: "developer",
  db: "developer",
  mysql: "developer",
  phpmyadmin: "developer",
  // Running the server.
  controlpanel: "system",
  monitor: "system",
  logs: "system",
  backup: "system",
  applications: "system",
  packages: "system",
  pro: "system",
};

export function groupOf(app: Pick<LauncherApp, "id">): LauncherGroupId {
  return GROUP_OF[app.id] ?? "more";
}

/** Case- and accent-insensitive match on the name and the description. */
export function matchesQuery(app: LauncherApp, query: string): boolean {
  const words = fold(query).split(/\s+/).filter(Boolean);
  if (words.length === 0) return true;
  const hay = fold(`${app.name} ${app.description}`);
  return words.every((word) => hay.includes(word));
}

/**
 * Search results, best first: names that start with the query, then names
 * that contain it, then descriptions; alphabetical within each.
 */
export function searchApps<T extends LauncherApp>(apps: readonly T[], query: string): T[] {
  const needle = fold(query).trim();
  if (!needle) return sortByName(apps);
  const rank = (app: T): number => {
    const name = fold(app.name);
    if (name.startsWith(needle)) return 0;
    if (name.split(/[\s()-]+/).some((word) => word.startsWith(needle))) return 1;
    if (name.includes(needle)) return 2;
    return 3;
  };
  return apps
    .filter((app) => matchesQuery(app, query))
    .map((app) => ({ app, rank: rank(app) }))
    .sort((a, b) => a.rank - b.rank || compareNames(a.app, b.app))
    .map(({ app }) => app);
}

export function sortByName<T extends LauncherApp>(apps: readonly T[]): T[] {
  return [...apps].sort(compareNames);
}

/** The apps a sidebar view lists, alphabetical. */
export function appsInView<T extends LauncherApp>(
  apps: readonly T[],
  view: LauncherViewId,
  state: { isPinned(id: string): boolean; isOnDesktop(id: string): boolean },
): T[] {
  switch (view) {
    case "all":
      return sortByName(apps);
    case "pinned":
      return sortByName(apps.filter((app) => state.isPinned(app.id)));
    case "desktop":
      return sortByName(apps.filter((app) => state.isOnDesktop(app.id)));
    default:
      return sortByName(apps.filter((app) => groupOf(app) === view));
  }
}

/** "All apps" split into its groups, empty groups left out. */
export function groupedApps<T extends LauncherApp>(apps: readonly T[]): Array<{ group: LauncherGroup; apps: T[] }> {
  return LAUNCHER_GROUPS.map((group) => ({ group, apps: sortByName(apps.filter((app) => groupOf(app) === group.id)) })).filter(
    (entry) => entry.apps.length > 0,
  );
}

export function isLauncherView(value: unknown): value is LauncherViewId {
  return value === "all" || value === "pinned" || value === "desktop" || LAUNCHER_GROUPS.some((group) => group.id === value);
}

/** "15 apps", "1 app". */
export function appCount(count: number): string {
  return `${count} ${count === 1 ? "app" : "apps"}`;
}

/** Where focus goes from `index` in a grid of `count` items `columns` wide. */
export function gridMove(key: string, index: number, count: number, columns: number): number | null {
  if (count <= 0) return null;
  const cols = Math.max(1, columns);
  let next: number;
  switch (key) {
    case "ArrowRight":
      next = index + 1;
      break;
    case "ArrowLeft":
      next = index - 1;
      break;
    case "ArrowDown":
      next = index + cols;
      break;
    case "ArrowUp":
      next = index - cols;
      break;
    case "Home":
      next = 0;
      break;
    case "End":
      next = count - 1;
      break;
    default:
      return null;
  }
  return Math.max(0, Math.min(count - 1, next));
}

function compareNames(a: LauncherApp, b: LauncherApp): number {
  return a.name.localeCompare(b.name, undefined, { sensitivity: "base" });
}

function fold(text: string): string {
  return text
    .normalize("NFD")
    .replace(/[̀-ͯ]/g, "")
    .toLowerCase();
}
