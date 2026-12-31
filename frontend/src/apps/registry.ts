// Application registry: everything the desktop can launch.

import type { AppDefinition } from "../core/app";
import type { Permissions } from "../core/types";
import { applicationsApp } from "./applications/app";
import { backupApp } from "./backup/app";
import { controlPanelApp } from "./controlpanel/app";
import { filesApp } from "./files/app";
import { launcherApp } from "./launcher/app";
import { liveApp } from "./live/app";
import { logsApp } from "./logs/app";
import { mailApp } from "./mail/app";
import { monitorApp } from "./monitor/app";
import { notepadApp } from "./notepad/app";
import { packagesApp } from "./packages/app";
import { terminalApp } from "./terminal/app";

export const APPS: AppDefinition[] = [
  launcherApp,
  filesApp,
  notepadApp,
  mailApp,
  applicationsApp,
  monitorApp,
  backupApp,
  packagesApp,
  controlPanelApp,
  logsApp,
  terminalApp,
];

// Windows that open only from elsewhere (never listed on the desktop, in the
// launcher or in App Center): a live window of an app on the server, which a
// package puts on the desktop.
const WINDOW_APPS: AppDefinition[] = [liveApp];

// Package Center apps (see core/package-apps.ts): they join the built-in
// apps, and one with a built-in app's id takes its place.
let packageApps: AppDefinition[] = [];
const packageAppsListeners = new Set<() => void>();

/** Set the Package Center apps; true when the list changed. */
export function setPackageApps(apps: AppDefinition[]): boolean {
  // What an app opens changes without a new version, too: a web browser is
  // ready for links once its addresses are chosen.
  const key = (list: AppDefinition[]) => list.map((app) => `${app.id}@${app.packageVersion ?? ""} ${app.opens?.join() ?? ""}`).join(";");
  if (key(apps) === key(packageApps)) return false;
  packageApps = apps.slice();
  for (const listener of [...packageAppsListeners]) {
    try {
      listener();
    } catch (error) {
      console.error(error);
    }
  }
  return true;
}

/**
 * Run `listener` after the Package Center apps changed (one installed,
 * updated or removed); returns a function that stops it.
 */
export function onPackageAppsChanged(listener: () => void): () => void {
  packageAppsListeners.add(listener);
  return () => {
    packageAppsListeners.delete(listener);
  };
}

/** Every app the desktop knows: built-in ones and Package Center ones. */
export function allApps(): AppDefinition[] {
  const replaced = new Set(packageApps.map((app) => app.id));
  return [...APPS.filter((app) => !replaced.has(app.id)), ...packageApps];
}

export function findApp(id: string): AppDefinition | undefined {
  return packageApps.find((app) => app.id === id) ?? APPS.find((app) => app.id === id) ?? WINDOW_APPS.find((app) => app.id === id);
}

/** Apps visible to the current role (fallback when permissions are absent). */
export function appsForRole(isAdmin: boolean): AppDefinition[] {
  return allApps().filter((app) => !app.adminOnly || isAdmin);
}

/**
 * Whether a single app is allowed for this account.
 *
 * Uses the effective permissions from /api/auth/me when present; missing app
 * entries (or a missing permissions object entirely) fall back to the role
 * defaults so older servers keep working unchanged.
 */
export function isAppAllowed(appId: string, permissions: Permissions | null, isAdmin: boolean): boolean {
  const app = findApp(appId);
  if (!app) return false;
  if (app.accessOf && app.accessOf !== appId) return isAppAllowed(app.accessOf, permissions, isAdmin);
  const granted = permissions?.apps?.[appId];
  // Uninstalled in App Center: closed for everyone, administrators included.
  if (granted?.installed === false) return false;
  // A visitor sees where it is, as the account does.
  if (app.stays) return true;
  // Closed to whoever visits this desktop, an administrator's too.
  if (granted?.closed) return false;
  if (isAdmin || appId === "controlpanel") return true;
  if (granted && typeof granted.allowed === "boolean") return granted.allowed;
  return !app.adminOnly;
}

/** Apps visible to the current account, driven by effective permissions. */
export function appsForPermissions(permissions: Permissions | null, isAdmin: boolean): AppDefinition[] {
  return allApps().filter((app) => isAppAllowed(app.id, permissions, isAdmin));
}

/** True when the app is read-only for this account (e.g. group `allow` grant). */
export function isAppReadOnly(appId: string, permissions: Permissions | null, isAdmin: boolean): boolean {
  if (isAdmin) return false;
  const accessOf = findApp(appId)?.accessOf;
  if (accessOf && accessOf !== appId) return isAppReadOnly(accessOf, permissions, isAdmin);
  const granted = permissions?.apps?.[appId];
  return Boolean(granted?.readOnly && granted.allowed);
}

/** Whether an app is installed (uninstalled apps live only in App Center). */
export function isAppInstalled(appId: string, permissions: Permissions | null): boolean {
  return permissions?.apps?.[appId]?.installed !== false;
}

/** Stable signature used to detect effective permission changes. */
export function permissionsSignature(permissions: Permissions | null, isAdmin: boolean): string {
  const flags = appsForPermissions(permissions, isAdmin).map((app) => {
    const version = app.packageVersion ? `@${app.packageVersion}` : "";
    return `${app.id}${version}:${isAppReadOnly(app.id, permissions, isAdmin) ? "ro" : "rw"}`;
  });
  return flags.join(",");
}
