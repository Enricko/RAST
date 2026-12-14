// Web Apps (Sandbox Studio before): deploy websites and web apps from a
// folder or a Git repository, at `/app/<name>` and domains of their own.
//
// This is the window itself: which page is shown, the apps it knows, live
// updates, and what RAST AI may do in it. The pages are in home.ts (every
// app), create.ts (a new one), app.ts (one app and its tabs) and
// server-domains.ts (how domains reach this server).

import "./studio.css";
import type { AppContext, AppDefinition, AppInstance } from "../../core/app";
import { h } from "../../core/dom";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog, errorMessage } from "../../core/ui";
import { renderLoadFailure } from "../../components/states";
import { packageApp } from "./actions";
import { appPage, isTab, type AppPage } from "./app";
import { createPage } from "./create";
import { homePage } from "./home";
import { canRollBack, domainFrom, domainSteps, formatEnv, fullDeployUrl, parseEnv, STUDIO_COMMANDS, type ProjectView, type ViewportMode } from "./model";
import { serverDomainsPage } from "./server-domains";
import type { Page, Place, Studio } from "./studio";

export { canRollBack, domainFrom, domainSteps, formatEnv, fullDeployUrl, parseEnv, STUDIO_COMMANDS, type ProjectView, type ViewportMode };

export function mountStudio(ctx: AppContext): AppInstance {
  ctx.root.classList.add("st");
  const view = h("div", { class: "st-view" }, h("p", { class: "st-none" }, "Reading your web apps…"));
  ctx.root.append(view);

  let projects: ProjectView[] = [];
  let loaded = false;
  let disposed = false;
  let place: Place = { page: "home" };
  let page: Page | null = null;
  /** `page`, while it is an app's. */
  let app: AppPage | null = null;
  let asking = false;
  /** Apps with saved changes, and the deployment that was their newest then. */
  const changedAt = new Map<string, number>();

  const path = (id: string, rest = ""): string => `/api/studio/projects/${encodeURIComponent(id)}${rest}`;
  const find = (id: string): ProjectView | undefined => projects.find((p) => p.id === id);
  const newest = (id: string): number => find(id)?.latest?.number ?? 0;

  const studio: Studio = {
    ctx,
    projects: () => projects,
    find,
    path,
    keep(project) {
      const index = projects.findIndex((p) => p.id === project.id);
      projects = index < 0 ? [project, ...projects] : projects.map((p) => (p.id === project.id ? project : p));
      page?.update?.();
    },
    async change(id, rest, payload) {
      const res = await ctx.api.post<{ project: ProjectView }>(path(id, rest), payload);
      studio.keep(res.project);
      return res.project;
    },
    async deploy(id) {
      const p = await studio.change(id, "/deploy");
      if (p.latest?.state === "failed" && p.status !== "deploying") {
        await watch(id);
        throw new Error(p.latest.error ?? "The deployment failed. Its log says why.");
      }
      if (p.status === "deploying") await watch(id);
      else {
        // Plain pages are live when the answer comes.
        ctx.toast.success(`${p.name} is live.`);
        app?.reloadPreview();
      }
      return p;
    },
    go,
    act(button, work) {
      if (button?.getAttribute("aria-disabled") === "true") return;
      button?.classList.add("is-loading");
      button?.setAttribute("aria-disabled", "true");
      void work()
        .catch((error: unknown) => {
          if (!disposed) ctx.toast.error(errorMessage(error));
        })
        .finally(() => {
          button?.classList.remove("is-loading");
          button?.removeAttribute("aria-disabled");
        });
    },
    reload: () => load(true),
    waiting: {
      has: (id) => changedAt.get(id) === newest(id),
      add: (id) => void changedAt.set(id, newest(id)),
    },
    forget(id) {
      projects = projects.filter((p) => p.id !== id);
      if (app?.id === id) show({ page: "home" });
      else page?.update?.();
    },
    viewport: "desktop",
  };

  /** Where a running deployment can be followed, unless someone writes here. */
  async function watch(id: string): Promise<void> {
    if (!page?.dirty?.()) await go({ page: "app", id, tab: "overview" });
  }

  // ---------------------------------------------------------- pages

  /** Put a page in the window, whatever was there. */
  function show(next: Place): void {
    if (next.page === "app" && !find(next.id)) next = { page: "home" };
    place = next;
    if (next.page === "app" && app?.id === next.id) app.show(next.tab, next.release);
    else {
      page?.dispose?.();
      app = null;
      switch (next.page) {
        case "home":
          page = homePage(studio);
          break;
        case "new":
          page = createPage(studio, next.folder);
          break;
        case "domains":
          page = serverDomainsPage(studio, next.back);
          break;
        case "app":
          page = app = appPage(studio, next.id, next.tab, next.release);
          break;
      }
      view.replaceChildren(page.el);
    }
    const name = next.page === "app" ? find(next.id)?.name : "";
    ctx.setTitle(name ? `Web Apps: ${name}` : "Web Apps");
    ctx.saveState(next.page === "app" ? { project: next.id, tab: next.tab } : next.page === "new" ? { page: "new", path: next.folder ?? "" } : next.page === "domains" ? { page: "domains" } : {});
  }

  async function go(next: Place): Promise<boolean> {
    if (asking || disposed) return false;
    if (page?.dirty?.()) {
      asking = true;
      const leave = await confirmDialog({
        within: ctx.root,
        title: "Leave without saving?",
        message: "What you wrote on this page is not saved yet.",
        confirmLabel: "Leave",
        cancelLabel: "Stay",
      }).finally(() => (asking = false));
      if (!leave || disposed) return false;
    }
    show(next);
    return true;
  }

  // ---------------------------------------------------------- live

  async function load(quiet = false): Promise<void> {
    try {
      const res = await ctx.api.get<{ items: ProjectView[] }>("/api/studio/projects");
      if (disposed) return;
      projects = res.items ?? [];
    } catch (error) {
      if (disposed) return;
      if (!loaded) renderLoadFailure(view, error, { title: "Web Apps did not load", retry: () => void load().then(() => loaded && open(ctx.params)) });
      else if (!quiet) ctx.toast.error(errorMessage(error));
      return;
    }
    if (!loaded) {
      loaded = true;
      show(place);
    } else if (app && !find(app.id)) {
      // Deleted on another page.
      show({ page: "home" });
    } else page?.update?.();
  }

  /** The place that `params` name: an app (by id, address or folder) and its
   * tab, a folder that is to become an app, or the server's domains. */
  function placeOf(params: unknown): Place | null {
    const wanted = (params && typeof params === "object" ? params : {}) as Record<string, unknown>;
    const tab = isTab(wanted.tab) ? wanted.tab : "overview";
    if (typeof wanted.project === "string") {
      const found = byIdOrSlug(wanted.project);
      return found ? { page: "app", id: found.id, tab } : null;
    }
    if (wanted.page === "domains") return { page: "domains" };
    if (typeof wanted.path === "string" && wanted.path.startsWith("/")) {
      const found = wanted.page === "new" ? undefined : projects.find((p) => !p.gitUrl && p.folder === wanted.path);
      return found ? { page: "app", id: found.id, tab } : { page: "new", folder: wanted.path };
    }
    return wanted.page === "new" ? { page: "new" } : null;
  }

  const isHere = (next: Place): boolean => JSON.stringify(next) === JSON.stringify({ ...place, release: undefined });

  function open(params: unknown): void {
    const next = loaded ? placeOf(params) : null;
    if (next && !isHere(next)) void go(next);
  }
  ctx.onReopen(open);
  // Another of the account's pages went elsewhere; what is written here stays.
  ctx.onPlace((params) => {
    if (!loaded || page?.dirty?.()) return;
    const next = placeOf(params) ?? { page: "home" };
    if (!isHere(next)) show(next);
  });

  const realtime = getRealtime(ctx.events);
  let newLive = false;
  const refresh = debounceTask(() => {
    const reload = newLive;
    newLive = false;
    void load(true).then(() => reload && app?.reloadPreview());
  }, 250);
  const stops = [
    realtime.on<{ projectId?: string; reason?: string }>("studio.changed", (data) => {
      if (data?.projectId === app?.id && (data?.reason === "deployed" || data?.reason === "started")) newLive = true;
      refresh.run();
    }),
    // A container that ended or came back by itself.
    realtime.on<{ source?: string }>("docker.inventory", (data) => {
      if (data?.source === "docker") refresh.run();
    }),
    realtime.onResync(() => refresh.run()),
  ];
  ctx.onDispose(() => {
    disposed = true;
    refresh.cancel();
    for (const stop of stops) stop();
    page?.dispose?.();
  });

  // ---------------------------------------------------------- RAST AI

  /** The app that is open, or the only one there is. */
  const selected = (): ProjectView | null => (app ? find(app.id) : projects.length === 1 ? projects[0] : undefined) ?? null;

  function byIdOrSlug(text: string): ProjectView | undefined {
    const wanted = text.trim().toLowerCase();
    return projects.find((p) => p.id === wanted || p.slug.toLowerCase() === wanted);
  }

  function need(idOrSlug: unknown): ProjectView {
    const found = typeof idOrSlug === "string" && idOrSlug.trim() ? byIdOrSlug(idOrSlug) : selected();
    if (!found) throw new Error(projects.length ? "Say which web app: idOrSlug is its id or address (see project.list)." : "There is no web app yet. Add one with project.create.");
    return found;
  }

  /** Show a page for RAST AI; what a person writes here is never dropped. */
  function turnTo(next: Place): void {
    if (page?.dirty?.()) throw new Error("The person has changes on this page that are not saved. Ask them to save or reset those first.");
    show(next);
  }

  ctx.onRequest(async (method, rawParams) => {
    const params = (rawParams && typeof rawParams === "object" ? rawParams : {}) as Record<string, unknown>;
    if (!loaded) await load();
    if (method === "engine.commands") {
      const q = typeof params.search === "string" ? params.search.trim().toLowerCase() : "";
      return {
        commands: STUDIO_COMMANDS.filter((c) => !q || c.id.toLowerCase().includes(q) || c.label.toLowerCase().includes(q)).map((c) => ({
          ...c,
          enabled: projects.length > 0 || c.id === "project.list" || c.id === "project.create",
        })),
      };
    }
    if (method === "document.inspect") return { projects, selected: selected(), page: place.page, tab: app?.tab() ?? null, viewport: studio.viewport };
    if (method === "engine.execute") {
      const args = (params.params && typeof params.params === "object" ? params.params : {}) as Record<string, unknown>;
      return execute(typeof params.command === "string" ? params.command : "", args);
    }
    throw new Error(`Unknown method: ${method}`);
  });

  async function execute(command: string, args: Record<string, unknown>): Promise<unknown> {
    switch (command) {
      case "project.list":
        await load();
        return { items: projects };
      case "project.create": {
        const res = await ctx.api.post<{ project: ProjectView }>("/api/studio/projects", args);
        studio.keep(res.project);
        if (!page?.dirty?.()) show({ page: "app", id: res.project.id, tab: "overview" });
        return { project: res.project };
      }
      case "project.select": {
        const found = need(args.idOrSlug);
        turnTo({ page: "app", id: found.id, tab: "overview" });
        return { project: found };
      }
      case "project.deploy": {
        const found = need(args.idOrSlug);
        const changes = Object.fromEntries(["slug", "visibility"].filter((key) => typeof args[key] === "string").map((key) => [key, args[key]]));
        if (Object.keys(changes).length) studio.keep((await ctx.api.patch<{ project: ProjectView }>(path(found.id), changes)).project);
        const project = await studio.deploy(found.id);
        return { project, url: fullDeployUrl(window.location.origin, project.deployUrl) };
      }
      case "project.releases":
        return ctx.api.get(path(need(args.idOrSlug).id, "/releases"));
      case "project.buildLog": {
        const found = need(args.idOrSlug);
        const release = typeof args.release === "number" ? args.release : found.latest?.number;
        if (!release) throw new Error("This app has no deployment yet.");
        return ctx.api.get(path(found.id, `/releases/${release}/log`));
      }
      case "project.rollback":
        if (typeof args.release !== "number") throw new Error("release must be a deployment's number");
        return { project: await studio.change(need(args.idOrSlug).id, `/releases/${args.release}/activate`) };
      case "project.domains":
        return { domains: need(args.idOrSlug).domains, setup: await ctx.api.get("/api/studio/domains") };
      case "project.addDomain":
      case "project.checkDomain":
      case "project.removeDomain": {
        const found = need(args.idOrSlug);
        const domain = domainFrom(typeof args.domain === "string" ? args.domain : "");
        if (!domain) throw new Error("domain is needed");
        const one = `/domains/${encodeURIComponent(domain)}`;
        if (command === "project.addDomain") return { domains: (await studio.change(found.id, "/domains", { domain })).domains };
        if (command === "project.checkDomain") return { domains: (await studio.change(found.id, `${one}/check`)).domains };
        const res = await ctx.api.request<{ project: ProjectView }>("DELETE", path(found.id, one));
        studio.keep(res.project);
        return { domains: res.project.domains };
      }
      case "project.start":
      case "project.stop":
      case "project.undeploy":
        return { project: await studio.change(need(args.idOrSlug).id, command.replace("project.", "/")) };
      case "project.logs":
        return ctx.api.get(path(need(args.idOrSlug).id, "/logs"));
      case "project.package":
        return packageApp(studio, need(args.idOrSlug).id, typeof args.version === "string" ? args.version : undefined);
      case "project.reload":
        return { reloaded: app?.reloadPreview() ?? false };
      case "project.viewport": {
        const wanted = args.viewport;
        if (wanted !== "desktop" && wanted !== "tablet" && wanted !== "mobile") throw new Error("viewport must be desktop, tablet, or mobile");
        studio.viewport = wanted;
        const found = selected();
        if (found) turnTo({ page: "app", id: found.id, tab: "overview" });
        page?.update?.();
        return { viewport: wanted };
      }
      default:
        throw new Error(`Unknown command: ${command}`);
    }
  }

  void load().then(() => open(ctx.params));
  return {};
}

export const studioApp: AppDefinition = {
  id: "studio",
  name: "Web Apps",
  icon: "studio",
  description: "Put websites and web apps online, from a folder or a Git repository.",
  singleton: true,
  adminOnly: true,
  defaultSize: { w: 1080, h: 720 },
  minSize: { w: 560, h: 380 },
  mount: mountStudio,
};
