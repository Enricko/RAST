// Package Center apps on the desktop: `GET /api/appfiles` lists the app
// windows this account may open; each becomes an app definition whose
// `mount` loads the package's styles and window module (served by RAST at a
// versioned path) and hands it the window context and the SDK.

import type { ApiClient } from "./api";
import type { AppDefinition, AppInstance } from "./app";
import { attachCodeWindow, CODE_APP, CODE_PACKAGE } from "./code-window";
import { setPackageAppIcon } from "./icons";
import { sdk } from "./sdk";
import { mountWebPage } from "./web-window";
import type { AppWidgetDefinition, WidgetContext, WidgetInstance } from "./widgets";

export interface PackageWindow {
  appId: string;
  packageId: string;
  name: string;
  description: string;
  version: string;
  entry: string;
  styles: string[];
  sdk: number;
  singleton?: boolean;
  adminOnly?: boolean;
  defaultSize?: { w: number; h: number } | null;
  minSize?: { w: number; h: number } | null;
  /** The package's icon, shown wherever the app's icon is. */
  icon?: { mediaType: string; data: string } | null;
  /** Files the window opens (File Station's "Open with"). */
  opens?: string[] | null;
  /**
   * Set for a web page window: the page's address. It shows in a sandboxed
   * frame of its own origin, which reaches nothing of RAST.
   */
  web?: string | null;
  /** Desktop widgets the window module mounts (`default.widgets[name]`). */
  widgets?: PackageWidget[] | null;
}

/** A widget as the package manifest declares it (`app.window.widgets`). */
export interface PackageWidget {
  name: string;
  title: string;
  description?: string;
  addOnInstall?: boolean;
}

type WidgetMount = (ctx: unknown, sdk: unknown) => WidgetInstance | void | Promise<WidgetInstance | void>;

interface WindowModule {
  default?: {
    mount?: (ctx: unknown, sdk: unknown) => AppInstance | void | Promise<AppInstance | void>;
    widgets?: Record<string, { mount?: WidgetMount } | undefined>;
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

export function packageAppDefinition(window: PackageWindow): AppDefinition {
  setPackageAppIcon(window.appId, window.icon);
  const widgets = packageWidgets(window);
  return {
    id: window.appId,
    name: window.name,
    icon: "package",
    description: window.description,
    ...(window.adminOnly ? { adminOnly: true } : {}),
    ...(window.singleton ? { singleton: true } : {}),
    ...(window.defaultSize ? { defaultSize: window.defaultSize } : {}),
    ...(window.minSize ? { minSize: window.minSize } : {}),
    ...(window.opens?.length ? { opens: window.opens.slice() } : {}),
    ...(widgets.length ? { widgets } : {}),
    packageVersion: window.version,
    async mount(ctx) {
      if (window.web) return mountWebPage(ctx, window, window.web);
      // The module reads the SDK as it loads: publish it first.
      const lent = sdk();
      await Promise.all(window.styles.map((url) => loadStyle(window.appId, url)));
      const module = (await import(/* @vite-ignore */ window.entry)) as WindowModule;
      const app = module.default;
      if (!app || typeof app.mount !== "function") throw new Error(`${window.name} has no window to show`);
      const mounted = await app.mount(ctx, lent);
      if (window.appId === CODE_APP && window.packageId === CODE_PACKAGE) attachCodeWindow(ctx);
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
