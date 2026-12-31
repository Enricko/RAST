// Package Center apps on the desktop: `GET /api/appfiles` lists the app
// windows this account may open; each becomes an app definition whose
// `mount` loads the package's styles and window module (served by RAST at a
// versioned path) and hands it the window context and the SDK.

import type { ApiClient } from "./api";
import type { AppDefinition, AppInstance } from "./app";
import { h } from "./dom";
import { appIconSvg, setPackageAppIcon } from "./icons";
import { isAddressKind } from "./links";
import { loadPart } from "./parts";
import { sdk } from "./sdk";
import { isWebAppTabName, MAX_WEB_APP_TABS, type WebAppTabContext, type WebAppTabDefinition, type WebAppTabInstance } from "./web-app-tabs";
import type { AppWidgetDefinition, WidgetContext, WidgetInstance } from "./widgets";

/** VS Code: its window also follows what the editor asks of RAST (code-window.ts). */
export const CODE_PACKAGE = "code-server";
export const CODE_APP = "vscode";

export interface PackageWindow {
  appId: string;
  packageId: string;
  name: string;
  description: string;
  version: string;
  entry: string;
  apiPrefix?: string | null;
  styles: string[];
  sdk: number;
  singleton?: boolean;
  adminOnly?: boolean;
  defaultSize?: { w: number; h: number } | null;
  minSize?: { w: number; h: number } | null;
  /** The package's icon, shown wherever the app's icon is. */
  icon?: { mediaType: string; data: string } | null;
  /** Files the window opens (File Station's "Open with"), and addresses (links.ts). */
  opens?: string[] | null;
  /** The web addresses of an app that draws its pages at some of its own (`app.site`). */
  site?: PackageSite | null;
  /**
   * Set for a web page window: the page's address. It shows in a sandboxed
   * frame of its own origin, which reaches nothing of RAST.
   */
  web?: string | null;
  /** Desktop widgets the window module mounts (`default.widgets[name]`). */
  widgets?: PackageWidget[] | null;
  /** Tabs on each web app's page that the window module mounts (`default.webAppTabs[name]`). */
  webAppTabs?: PackageWebAppTab[] | null;
  /** On the desktop of the account somebody visits; it works for the account only. */
  stays?: boolean;
}

/** An app's own web addresses: `host` is the name chosen for one, `rast` where RAST has to be open to show them. */
export interface PackageSite {
  addresses: { name: string; host: string | null }[];
  rast: string | null;
}

/** Whether an app's own pages show in RAST as it is open at `origin`: their addresses are chosen, and may be framed here. */
export function pagesShowAt(origin: string, site: PackageSite | null | undefined): boolean {
  if (!site) return true;
  const hosts = site.addresses.map(({ host }) => host ?? "");
  return !hosts.includes("") && (site.rast === origin || hosts.every((host) => host.endsWith(".localhost")));
}

/** A tab as the package manifest declares it (`app.window.webAppTabs`). */
export interface PackageWebAppTab {
  name: string;
  title: string;
}

/** A widget as the package manifest declares it (`app.window.widgets`). */
export interface PackageWidget {
  name: string;
  title: string;
  description?: string;
  addOnInstall?: boolean;
}

type WidgetMount = (ctx: unknown, sdk: unknown) => WidgetInstance | void | Promise<WidgetInstance | void>;
type WebAppTabMount = (ctx: unknown, sdk: unknown) => WebAppTabInstance | void | Promise<WebAppTabInstance | void>;

interface WindowModule {
  default?: {
    mount?: (ctx: unknown, sdk: unknown) => AppInstance | void | Promise<AppInstance | void>;
    widgets?: Record<string, { mount?: WidgetMount } | undefined>;
    webAppTabs?: Record<string, { mount?: WebAppTabMount } | undefined>;
  };
}

const styleLinks = new Map<string, Promise<void>>();

/** Add a style sheet once; an app's sheets of other versions leave. */
function loadStyle(appId: string, url: string): Promise<void> {
  const known = styleLinks.get(url);
  if (known) return known;
  document.querySelectorAll<HTMLLinkElement>(`link[data-app-style="${CSS.escape(appId)}"]`).forEach((link) => {
    if (link.getAttribute("href") !== url && !link.dataset.keep) {
      styleLinks.delete(link.getAttribute("href") ?? "");
      link.remove();
    }
  });
  const loading = new Promise<void>((resolve, reject) => {
    const link = document.createElement("link");
    link.rel = "stylesheet";
    link.href = url;
    link.dataset.appStyle = appId;
    link.onload = () => resolve();
    link.onerror = () => {
      styleLinks.delete(url);
      link.remove();
      reject(new Error(`could not load ${url}`));
    };
    document.head.appendChild(link);
  });
  styleLinks.set(url, loading);
  return loading;
}

/** The window module, with its style sheets loaded (the SDK published first). */
async function loadWindowModule(window: PackageWindow): Promise<WindowModule> {
  sdk();
  await Promise.all(window.styles.map((url) => loadStyle(window.appId, url)));
  return (await import(/* @vite-ignore */ window.entry)) as WindowModule;
}

/** The widgets a package app declares, mounted by its window module. */
export function packageWidgets(window: PackageWindow): AppWidgetDefinition[] {
  if (window.web || !Array.isArray(window.widgets)) return [];
  return window.widgets
    .filter((widget) => typeof widget?.name === "string" && typeof widget.title === "string")
    .slice(0, 4)
    .map((widget) => ({
      id: `${window.appId}:${widget.name}`,
      title: widget.title,
      description: widget.description ?? "",
      ...(widget.addOnInstall ? { addOnInstall: true } : {}),
      async mount(ctx: WidgetContext) {
        const lent = sdk();
        const module = await loadWindowModule(window);
        const mount = module.default?.widgets?.[widget.name]?.mount;
        if (typeof mount !== "function") throw new Error(`${window.name} has no ${widget.title} widget to show`);
        return mount(ctx, lent);
      },
    }));
}

/** The tabs a package app adds to each web app's page, mounted by its window module. */
export function packageWebAppTabs(window: PackageWindow): WebAppTabDefinition[] {
  if (window.web || !Array.isArray(window.webAppTabs)) return [];
  const names = new Set<string>();
  return window.webAppTabs
    .filter((tab) => {
      if (!isWebAppTabName(tab?.name) || typeof tab.title !== "string" || !tab.title.trim() || names.has(tab.name)) return false;
      names.add(tab.name);
      return true;
    })
    .slice(0, MAX_WEB_APP_TABS)
    .map((tab) => ({
      id: `${window.appId}:${tab.name}`,
      appId: window.appId,
      title: tab.title.trim().slice(0, 24),
      version: window.version,
      async mount(ctx: WebAppTabContext) {
        const lent = sdk();
        const module = await loadWindowModule(window);
        const mount = module.default?.webAppTabs?.[tab.name]?.mount;
        if (typeof mount !== "function") throw new Error(`${window.name} has no ${tab.title} tab to show`);
        return mount(ctx, lent);
      },
    }));
}

/** The place of a window that works with the account only: on a visitor's screen it says so. */
function standIn(window: PackageWindow): AppDefinition {
  return {
    id: window.appId,
    name: window.name,
    icon: "package",
    description: window.description,
    stays: true,
    ...(window.singleton ? { singleton: true } : {}),
    ...(window.defaultSize ? { defaultSize: window.defaultSize } : {}),
    ...(window.minSize ? { minSize: window.minSize } : {}),
    mount(ctx) {
      ctx.root.replaceChildren(
        h(
          "div",
          { class: "empty-state" },
          appIconSvg(window.appId, "package", 40),
          h("div", { class: "empty-title" }, `${window.name} works on the owner's own screen`),
          h("div", { class: "empty-detail" }, "They see it here. It decides who may connect, so visitors see its place only."),
        ),
      );
    },
  };
}

export function packageAppDefinition(window: PackageWindow): AppDefinition {
  setPackageAppIcon(window.appId, window.icon);
  if (window.stays) return standIn(window);
  const widgets = packageWidgets(window);
  const webAppTabs = packageWebAppTabs(window);
  // A web browser gets the desktop's links once it can show pages.
  const browses = pagesShowAt(globalThis.location?.origin ?? "", window.site);
  const opens = (window.opens ?? []).filter((rule) => browses || !isAddressKind(rule));
  return {
    id: window.appId,
    name: window.name,
    icon: "package",
    description: window.description,
    ...(window.adminOnly ? { adminOnly: true } : {}),
    ...(window.singleton ? { singleton: true } : {}),
    ...(window.defaultSize ? { defaultSize: window.defaultSize } : {}),
    ...(window.minSize ? { minSize: window.minSize } : {}),
    ...(opens.length ? { opens } : {}),
    ...(widgets.length ? { widgets } : {}),
    ...(webAppTabs.length ? { webAppTabs } : {}),
    packageVersion: window.version,
    ...(window.apiPrefix ? { apiPrefix: window.apiPrefix } : {}),
    async mount(ctx) {
      if (window.web) {
        const { mountWebPage } = await loadPart(() => import("./web-window"));
        return mountWebPage(ctx, window, window.web);
      }
      // The module reads the SDK as it loads: publish it first.
      const lent = sdk();
      await Promise.all(window.styles.map((url) => loadStyle(window.appId, url)));
      const module = (await import(/* @vite-ignore */ window.entry)) as WindowModule;
      const app = module.default;
      if (!app || typeof app.mount !== "function") throw new Error(`${window.name} has no window to show`);
      const mounted = await app.mount(ctx, lent);
      if (window.appId === CODE_APP && window.packageId === CODE_PACKAGE) {
        const { attachCodeWindow } = await loadPart(() => import("./code-window"));
        attachCodeWindow(ctx);
      }
      return mounted;
    },
  };
}

/** The app windows of installed Package Center apps (empty when the list cannot be read). */
export async function fetchPackageWindows(api: ApiClient): Promise<PackageWindow[]> {
  try {
    const body = await api.get<{ apps: PackageWindow[] }>("/api/appfiles");
    return Array.isArray(body.apps) ? body.apps.filter((app) => app.sdk === 1) : [];
  } catch {
    return [];
  }
}
