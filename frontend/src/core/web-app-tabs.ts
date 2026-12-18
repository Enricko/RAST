// Tabs that apps add to each web app's page in Web Apps, after Web Apps' own:
// `app.window.webAppTabs` in a package manifest, mounted by the package's
// window module (`export default { mount, webAppTabs: { <name>: { mount } } }`).
// A tab's id is `<app id>:<name>`, and it shows to the accounts that may open
// its app.

import type { ApiClient } from "./api";
import type { AppDefinition } from "./app";
import type { ToastCenter } from "./toast";

/** What a tab's module gets, with the SDK, when its tab opens. */
export interface WebAppTabContext {
  api: ApiClient;
  toast: ToastCenter;
  /** The web app whose page shows the tab. */
  webApp: { id: string; name: string };
  /** The tab's content area (the page scrolls it). */
  root: HTMLElement;
  /** Open an app's window, as a window's `openApp` does. */
  openApp(id: string, params?: unknown): void;
  /** Run when the tab closes: another tab, another web app, or the window closing. */
  onDispose(callback: () => void): void;
}

export interface WebAppTabInstance {
  destroy?(): void;
}

export interface WebAppTabDefinition {
  /** `<app id>:<name>` */
  id: string;
  /** The app that adds the tab. */
  appId: string;
  title: string;
  /** The app's installed version: a new one mounts the tab again. */
  version?: string;
  mount(ctx: WebAppTabContext): WebAppTabInstance | void | Promise<WebAppTabInstance | void>;
}

/** Most tabs one app adds (the manifest refuses more). */
export const MAX_WEB_APP_TABS = 2;

const NAME = /^[a-z0-9][a-z0-9-]{0,31}$/;
const ID = /^[a-z0-9][a-z0-9-]{0,63}:[a-z0-9][a-z0-9-]{0,31}$/;

/** A tab name as the manifest allows it: 1-32 lowercase letters, digits or dashes. */
export const isWebAppTabName = (value: unknown): value is string => typeof value === "string" && NAME.test(value);

/** Whether `value` is shaped like an added tab's id (`<app id>:<name>`). */
export const isWebAppTabId = (value: unknown): value is string => typeof value === "string" && ID.test(value);

/** The tabs that `apps` (the ones this account may open, in order) add. */
export function webAppTabsOf(apps: AppDefinition[]): WebAppTabDefinition[] {
  const seen = new Set<string>();
  return apps.flatMap((app) =>
    (app.webAppTabs ?? []).filter((tab) => {
      if (tab.appId !== app.id || seen.has(tab.id)) return false;
      seen.add(tab.id);
      return true;
    }),
  );
}
