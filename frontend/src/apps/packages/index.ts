// App Center: a store for RAST's apps, catalog apps (VS Code, Android
// Emulator, RAST AI…), developer tools (Python, Node.js, Go…) and server
// components (Docker Engine, LibreOffice…). Home shows what is new and what
// needs an update; each kind has its own page; Installed and Updates are the
// library. A package's page has the details, with paths, checks, consumers and
// history folded away. Catalog, server and terminal information live in
// Settings.

import { sharedDialog } from "../../core/shared-dialog";
import "../../styles/app-center.css";
import type { AppContext } from "../../core/app";
import { clear, h } from "../../core/dom";
import { debounceTask, getRealtime, type RealtimeStore } from "../../core/realtime";
import { createLiveIndicator, NoticeBar, type LiveIndicator } from "../../components/live";
import { formatBytes, formatDateTime, relativeTime } from "../../core/format";
import { appIconSvg, iconSvg } from "../../core/icons";
import type { Permissions } from "../../core/types";
import { confirmDialog, contextMenu, copyText, errorMessage, modal, type ContextMenuEntry } from "../../core/ui";
import { AppLifecycle } from "../../components/lifecycle";
import { watchJob } from "../../components/jobs";
import { banner, emptyBlock, renderLoadFailure } from "../../components/states";
import { gallery, showPicture } from "./gallery";
import { openGithubImport } from "./github";
import {
  appTileLine,
  groupByChannel,
  hostComing,
  hostInstallText,
  hostServiceDetails,
  hostServiceName,
  hostServiceText,
  hostUpdate,
  hostUpdateText,
  isAppPackage,
  jobActionLabel,
  jobCancellable,
  jobFraction,
  linkLabel,
  monogram,
  monogramColor,
  packageIconDataUrl,
  packageOfApp,
  shortSha,
  someOf,
  stateLabel,
  statusLine,
  suggestedVersion,
  systemSourceLabel,
  systemWideText,
  tileState,
  updateSummary,
  versionOptionLabel,
  worksWithNote,
  type TileState,
} from "./format";
import { picturesOf } from "./preview-files";
import {
  componentIcon,
  featuredPackage,
  installedSections,
  isInstalled,
  installedSize,
  LIBRARY_VIEWS,
  parseView,
  publisherText,
  readyUpdates,
  sectionsEmpty,
  shortDescription,
  STORE_VIEWS,
  storeSections,
  TOOL_CATEGORIES,
  toolCategory,
  toolCategoryLabel,
  viewLabel,
  waitingUpdates,
  type StoreSections,
  type StoreView,
  type ToolCategory,
} from "./store";
import type {
  AppPackage,
  AppServerStatus,
  ArtifactView,
  CatalogStatus,
  ConsumerView,
  DockerSetup,
  ExecutablePath,
  InstalledView,
  JobEvent,
  JobHistory,
  OldVersions,
  Overview,
  PackageDetail,
  PackageEvent,
  PackageView,
  ServerComponent,
  VersionChoice,
} from "./types";

/** The Docker app, and the server component it needs (src/packages/docker_engine.rs). */
const DOCKER_APP = "applications";
const DOCKER_COMPONENT = "docker";

interface LiveJob {
  jobId: string;
  packageId: string;
  progress: number;
  total: number;
  message: string;
  /** It installs or updates the server's own copy with apt, which is not stopped halfway. */
  host?: boolean;
}

/** How many cards a Home shelf shows before "See all". */
const SHELF_SIZE = 6;
/** The job that removes them, among the jobs of packages. */
const OLD_VERSIONS = "old-versions";

class PackageCenterApp {
  private readonly ctx: AppContext;
  private readonly lc: AppLifecycle;
  private readonly realtime: RealtimeStore;
  private readonly notice: NoticeBar;
  private readonly live: LiveIndicator;
  private readonly backButton: HTMLButtonElement;
  private readonly checkButton: HTMLButtonElement;
  private readonly search: HTMLInputElement;
  private readonly githubButton: HTMLButtonElement;
  private readonly settingsButton: HTMLButtonElement;
  private readonly sidebar: HTMLElement;
  private readonly main: HTMLElement;
  private readonly sync: { run: () => void; cancel: () => void };

  private overview: Overview | null = null;
  private loadError: unknown = null;
  private view: StoreView = "home";
  /** The chip picked on Developer tools ("all" shows every group). */
  private toolFilter: ToolCategory | "all" = "all";
  private query = "";
  /** The page the main area shows; its scroll position stays across live refreshes. */
  private pageKey = "";
  private selectedId: string | null = null;
  /** Package app servers' status by app id (administrators; kept live by `app.server`). */
  private readonly servers = new Map<string, AppServerStatus>();
  /** Apps whose server log is open on their page. */
  private readonly openLogs = new Set<string>();
  /** The RAST app whose page is open (instead of a package's). */
  private selectedApp: string | null = null;
  /** Apps this account can open now (their tiles offer Open). */
  private openableSignature = "";
  private detail: PackageDetail | null = null;
  private detailError: unknown = null;
  private checking = false;
  private readonly jobs = new Map<string, LiveJob>();
  private readonly busy = new Set<string>();
  /** Jobs this window asked to cancel (the button shows "Cancelling…"). */
  private readonly cancelling = new Set<string>();
  private readOnly = false;
  private denied = false;
  private disposed = false;
  /** Folded sections the user opened on a package page (kept across live refreshes). */
  private readonly openSections = new Set<string>();
  /** Selected version in the version dialog. */
  private readonly pickerVersion = new Map<string, string>();
  private readonly pickerDefault = new Map<string, boolean>();

  /** The picture that shows on the page that is open. */
  private shown: { id: string; at: number } | null = null;
  private showPicture!: (about: { id: string; name: string; at: number }) => void;

  constructor(ctx: AppContext) {
    this.ctx = ctx;
    this.lc = new AppLifecycle(ctx);
    this.realtime = getRealtime(ctx.events);
    this.notice = new NoticeBar(this.lc);
    this.live = createLiveIndicator(this.realtime, this.lc);
    this.sync = debounceTask(() => void this.reload(), 200);
    this.lc.add(() => {
      this.disposed = true;
      this.sync.cancel();
    });

    this.backButton = h("button", { class: "ac-iconbtn", type: "button", title: "Back", ariaLabel: "Back" }, iconSvg("arrowLeft", 16));
    this.backButton.addEventListener("click", () => this.closeDetail());
    this.checkButton = h(
      "button",
      { class: "ac-iconbtn ac-check-btn", type: "button", title: "Check for updates", ariaLabel: "Check for updates" },
      iconSvg("refresh", 16),
    );
    this.checkButton.addEventListener("click", () => void this.checkNow());
    this.search = h("input", {
      class: "ac-search-input",
      type: "search",
      placeholder: "Search apps, developer tools and server components",
      ariaLabel: "Search App Center",
      autocomplete: "off",
      spellcheck: false,
    });
    this.search.addEventListener("input", () => {
      this.query = this.search.value;
      this.selectedId = null;
      this.selectedApp = null;
      this.detail = null;
      this.render();
    });
    this.search.addEventListener("keydown", (event) => {
      if (event.key === "Escape" && this.search.value) {
        event.preventDefault();
        this.clearSearch();
      }
    });
    this.githubButton = h(
      "button",
      { class: "ac-toolbtn", type: "button", title: "Install a package from a GitHub release" },
      iconSvg("github", 15),
      h("span", { class: "ac-toolbtn-label" }, "From GitHub"),
    );
    this.githubButton.addEventListener("click", () => this.openImport());
    this.settingsButton = h(
      "button",
      { class: "ac-iconbtn", type: "button", title: "Catalog, server and terminal settings", ariaLabel: "App Center settings" },
      iconSvg("settings", 16),
    );
    this.settingsButton.addEventListener("click", () => this.shareSettings());
    const toolbar = h(
      "div",
      { class: "ac-toolbar", role: "toolbar", ariaLabel: "App Center" },
      this.backButton,
      h("label", { class: "ac-search" }, iconSvg("search", 15), this.search),
      h("div", { class: "ac-toolbar-actions" }, this.checkButton, this.githubButton, this.settingsButton, this.live.el),
    );
    this.sidebar = h("nav", { class: "ac-sidebar", ariaLabel: "App Center pages" });
    this.main = h("div", { class: "ac-main" });
    ctx.root.classList.add("packages-app", "ac-app");
    ctx.root.append(toolbar, this.notice.el, h("div", { class: "ac-split" }, this.sidebar, this.main));

    this.subscribe();
    // Keep relative times and the stale indicator honest without a reload.
    this.lc.setInterval(() => this.sync.run(), 60_000);
  }

  async start(): Promise<void> {
    this.ctx.setTitle("App Center");
    this.applyParams(this.ctx.params);
    this.openableSignature = this.openableApps();
    this.ctx.onReopen((params) => {
      this.applyParams(params);
      this.render();
      if (this.selectedId) {
        const wanted = this.selectedId;
        void this.loadDetail(wanted).then(() => {
          if (!this.disposed && this.selectedId === wanted) this.render();
        });
      }
    });
    // Dialogs that were open (a reload, another device) open again.
    this.shareSettings = sharedDialog(this.ctx, "settings", () => this.openSettings());
    this.shareVersions = sharedDialog(this.ctx, "versions", (p) => this.openVersionDialog(p), (p) => ({ packageId: p.id }), ({ packageId }) => this.overview?.packages.find((p) => p.id === packageId));
    this.showPicture = sharedDialog(
      this.ctx,
      "picture",
      ({ id, name, at }: { id: string; name: string; at: number }) => {
        const pictures = picturesOf(id);
        showPicture({ name, pictures, at, within: this.ctx.root, onChoose: (next) => this.choosePicture(id, next) });
      },
      (about) => about,
      (about) => (typeof about.id === "string" && typeof about.name === "string" && typeof about.at === "number" && picturesOf(about.id).length ? (about as { id: string; name: string; at: number }) : undefined),
    );
    this.ctx.onDialog("github-import", () => this.openImport());
    this.ctx.onDialog("consumer-edit", (params) => {
      const wanted = (params ?? {}) as { packageId?: unknown; consumerId?: unknown };
      if (typeof wanted.packageId !== "string") return;
      const consumerId = wanted.consumerId;
      void this.ctx.api
        .get<PackageDetail>(`/api/packages/${encodeURIComponent(wanted.packageId)}`)
        .then((detail) => {
          const p = detail.package;
          const existing = consumerId === null ? null : p.consumers.find((c) => c.id === consumerId);
          if (existing !== undefined) void this.editConsumer(p, existing);
        })
        .catch(() => undefined);
    });
    // Confirmations open again only while what they are about is still so.
    this.ctx.onDialog("package-old-versions", () => {
      const old = this.overview?.oldVersions;
      if (old) void this.removeOldVersions(old);
    });
    this.ctx.onDialog("app-uninstall", (params) => {
      const appId = ((params ?? {}) as { appId?: unknown }).appId;
      const app = this.overview?.apps?.find((candidate) => candidate.id === appId);
      if (app?.installed && app.removable) void this.setAppInstalled(app, false);
    });
    const withPackage = (name: string, show: (p: PackageView, wanted: Record<string, unknown>) => void): void => {
      this.ctx.onDialog(name, (params) => {
        const wanted = (params ?? {}) as Record<string, unknown>;
        if (typeof wanted.packageId !== "string") return;
        void this.ctx.api
          .get<PackageDetail>(`/api/packages/${encodeURIComponent(wanted.packageId)}`)
          .then((detail) => show(detail.package, wanted))
          .catch(() => undefined);
      });
    };
    withPackage("package-uninstall", (p) => {
      if (p.installed.length > 0) void this.uninstall(p);
    });
    withPackage("package-default", (p, wanted) => {
      const version = wanted.version;
      if (typeof version === "string" && p.defaultVersion !== version && p.installed.some((v) => v.version === version)) {
        void this.makeDefault(p, version);
      }
    });
    withPackage("package-system", (p) => {
      if (p.system) void this.useSystem(p);
    });
    withPackage("host-copy", (p) => {
      if (hostUpdate(p) || p.hostOffer) void this.changeHostCopy(p);
    });
    withPackage("package-remove", (p, wanted) => {
      const installed = p.installed.find((v) => v.version === wanted.version);
      if (installed) void this.remove(p, installed);
    });
    withPackage("consumer-delete", (p, wanted) => {
      const consumer = p.consumers.find((c) => c.id === wanted.consumerId);
      if (consumer) void this.deleteConsumer(consumer);
    });
    // The same window on another page (tab, device) went elsewhere.
    this.ctx.onPlace((params) => {
      const place = (params ?? {}) as { app?: unknown; package?: unknown; component?: unknown };
      if (!place.app && !place.package && !place.component) {
        this.selectedId = null;
        this.selectedApp = null;
        this.detail = null;
      }
      this.applyParams(params);
      this.render();
      if (this.selectedId && !this.detail) {
        const wanted = this.selectedId;
        void this.loadDetail(wanted).then(() => {
          if (!this.disposed && this.selectedId === wanted) this.render();
        });
      }
    });
    this.applyAccess();
    if (this.denied) return;
    this.render();
    await this.reload();
  }

  /**
   * `{ view }` opens a page (home, apps, tools, server, installed, updates;
   * the older "all" is Home), `{ app }` an app's page (Applications, the
   * launcher), `{ package }` a package's page (a reopened window),
   * `{ component }` a server component's page (RAST AI's "install it"),
   * `{ query }` a search (Applications' "Search App Center").
   * A component's page is kept as the app `component:<id>`.
   */
  private applyParams(params: unknown): void {
    const wanted = (params ?? {}) as { view?: unknown; app?: unknown; package?: unknown; component?: unknown; query?: unknown };
    if (typeof wanted.component === "string" && /^[a-z0-9-]+$/.test(wanted.component)) {
      wanted.app = `component:${wanted.component}`;
    }
    const view = parseView(wanted.view);
    if (view) {
      this.view = view;
      this.selectedId = null;
      this.selectedApp = null;
      this.detail = null;
    }
    if (typeof wanted.app === "string" && wanted.app) {
      this.selectedApp = wanted.app;
      this.selectedId = null;
      this.detail = null;
    } else if (typeof wanted.package === "string" && wanted.package) {
      this.selectedId = wanted.package;
      this.selectedApp = null;
      this.detail = null;
      this.detailError = null;
    }
    // `{ query }`: search the store (Applications' "Search App Center").
    if (typeof wanted.query === "string" && wanted.query.trim()) {
      this.query = wanted.query.trim().slice(0, 100);
      this.selectedId = null;
      this.selectedApp = null;
      this.detail = null;
    }
  }

  private openableApps(): string {
    return this.ctx.desktop
      .apps()
      .map((app) => app.id)
      .join(",");
  }

  private canOpen(appId: string): boolean {
    return this.ctx.desktop.apps().some((app) => app.id === appId);
  }

  // ------------------------------------------------------------------ access

  private grant(): { allowed: boolean; readOnly: boolean } {
    if (this.ctx.store.isAdmin()) return { allowed: true, readOnly: false };
    const permissions = (this.ctx.store.get() as unknown as { permissions?: Permissions | null }).permissions;
    const grant = permissions?.apps?.packages;
    if (grant && typeof grant.allowed === "boolean") {
      return { allowed: grant.allowed, readOnly: grant.allowed && Boolean(grant.readOnly) };
    }
    return { allowed: false, readOnly: true };
  }

  private applyAccess(): void {
    const grant = this.grant();
    const wasDenied = this.denied;
    this.denied = !grant.allowed;
    this.readOnly = grant.readOnly || Boolean(this.overview && !this.overview.canManage);
    if (this.denied) {
      clear(this.sidebar);
      clear(this.main);
      this.main.appendChild(
        h(
          "div",
          { class: "app-access-state", role: "alert" },
          h("div", { class: "app-access-title" }, "App Center is not available"),
          h("div", { class: "app-access-detail" }, "Your account has no access to App Center. Ask an administrator if you need it."),
        ),
      );
      for (const b of [this.checkButton, this.githubButton, this.settingsButton, this.backButton]) b.classList.add("hidden");
      this.search.closest(".ac-search")?.classList.add("hidden");
      return;
    }
    this.checkButton.classList.toggle("hidden", this.readOnly);
    this.githubButton.classList.toggle("hidden", this.readOnly);
    for (const el of [this.settingsButton, this.backButton]) el.classList.remove("hidden");
    this.search.closest(".ac-search")?.classList.remove("hidden");
    if (wasDenied) void this.reload();
  }

  // ---------------------------------------------------------------- realtime

  private subscribe(): void {
    this.lc.add(
      this.realtime.on<PackageEvent>("package.changed", (data) => {
        if (data?.jobId && data.packageId) {
          const live = this.jobs.get(data.jobId);
          if (!live) this.jobs.set(data.jobId, { jobId: data.jobId, packageId: data.packageId, progress: 0, total: 0, message: "Queued" });
        }
        if (data?.reason === "failed" && data.jobId && this.jobs.has(data.jobId)) this.jobs.delete(data.jobId);
        this.sync.run();
      }),
    );
    this.lc.add(
      this.realtime.on<PackageEvent>("package.catalog", (data) => {
        if (data?.reason === "checking") {
          this.checking = true;
          this.renderChrome();
          return;
        }
        this.checking = false;
        if (data?.reason === "checked" && data.changed) {
          this.notice.show("The verified catalog changed. The list is up to date.", { kind: "info" });
        }
        this.sync.run();
      }),
    );
    for (const kind of ["job.queued", "job.start", "job.progress", "job.done", "job.failed", "job.cancelled"]) {
      this.lc.add(this.realtime.on<JobEvent>(kind, (data) => this.onJob(kind, data)));
    }
    this.lc.add(
      this.realtime.on<{ app?: string; server?: AppServerStatus }>("app.server", (data) => {
        if (!data?.app || !data.server || !this.ctx.store.isAdmin()) return;
        this.servers.set(data.app, data.server);
        this.paintServerNotices(data.app);
      }),
    );
    this.lc.add(this.realtime.onResync(() => this.sync.run()));
    this.lc.add(this.realtime.on("access.changed", () => {
      this.applyAccess();
      this.sync.run();
    }));
    this.lc.add(
      this.ctx.store.subscribe(() => {
        const before = `${this.denied}|${this.readOnly}`;
        const openable = this.openableApps();
        const openableChanged = openable !== this.openableSignature;
        this.openableSignature = openable;
        this.applyAccess();
        if ((`${this.denied}|${this.readOnly}` !== before || openableChanged) && !this.denied) this.render();
      }),
    );
  }

  private onJob(kind: string, data: JobEvent | null): void {
    if (this.disposed || !data?.id || !String(data.kind ?? "").startsWith("package")) return;
    const id = data.id;
    const host = this.jobs.get(id)?.host ?? Boolean(this.overview?.packages.some((p) => p.hostJob === id));
    if (kind === "job.done" || kind === "job.failed" || kind === "job.cancelled") {
      // How it went comes as a notification from the server (see `notify_job_outcome`).
      const known = this.jobs.get(id);
      // installVersion reports its own jobs; this covers jobs started elsewhere.
      if (!this.busy.has(id) && this.cancelling.delete(id)) this.reportCancel(kind, known?.packageId ?? this.packageForJob(id));
      this.jobs.delete(id);
      this.sync.run();
      return;
    }
    const known = this.jobs.get(id);
    const packageId = known?.packageId ?? (data.kind === "package.tidy" ? OLD_VERSIONS : this.packageForJob(id));
    if (!packageId) {
      this.sync.run();
      return;
    }
    this.jobs.set(id, {
      jobId: id,
      packageId,
      progress: typeof data.progress === "number" ? data.progress : known?.progress ?? 0,
      total: typeof data.total === "number" ? data.total : known?.total ?? 0,
      message: typeof data.message === "string" && data.message ? data.message : known?.message ?? "Working…",
      host,
    });
    this.paintProgress(packageId);
  }

  private packageForJob(jobId: string): string | null {
    for (const p of this.overview?.packages ?? []) {
      if (p.activeJob?.jobId === jobId || p.hostJob === jobId) return p.id;
    }
    for (const c of this.overview?.components ?? []) {
      if (c.jobId === jobId) return `component:${c.id}`;
    }
    return null;
  }

  private liveJobFor(p: PackageView): LiveJob | null {
    for (const job of this.jobs.values()) if (job.packageId === p.id) return job;
    const active = p.activeJob;
    if (active && (active.status === "running" || active.status === "pending" || active.status === "queued")) {
      return { jobId: active.jobId, packageId: p.id, progress: active.progress, total: active.total, message: active.message || jobActionLabel(active) };
    }
    if (p.hostJob) return { jobId: p.hostJob, packageId: p.id, progress: 0, total: 0, message: "Working with apt…", host: true };
    return null;
  }

  /** Update progress bars in place (no full re-render on every event). */
  private paintProgress(packageId: string): void {
    const job = [...this.jobs.values()].find((j) => j.packageId === packageId);
    const id = CSS.escape(packageId);
    const hosts = this.main.querySelectorAll<HTMLElement>(`[data-progress-for="${id}"]`);
    // Not on screen: the page shows the job when it is drawn. (This used to
    // reload the whole overview on every progress event of such a job.)
    if (hosts.length === 0) return;
    // A running job replaces the package's action button.
    for (const action of this.main.querySelectorAll<HTMLElement>(`[data-action-for="${id}"]`)) {
      action.classList.toggle("hidden", Boolean(job));
    }
    for (const host of hosts) {
      if (!job) {
        host.classList.add("hidden");
        continue;
      }
      host.classList.remove("hidden");
      paintBar(host, job, this.cancelling.has(job.jobId));
    }
  }

  // ------------------------------------------------------------------- data

  /** App servers' status (administrators only); a failed read keeps what is known. */
  private async loadServers(): Promise<void> {
    if (!this.ctx.store.isAdmin()) {
      this.servers.clear();
      return;
    }
    try {
      const body = await this.ctx.api.get<{ apps: Array<{ appId: string; server?: AppServerStatus }> }>("/api/appfiles");
      this.servers.clear();
      for (const app of body.apps ?? []) if (app.server) this.servers.set(app.appId, app.server);
    } catch {
      /* the next event or reload brings it */
    }
  }

  /** The notice for an app whose server cannot run (empty when it can). */
  private serverNotice(appId: string): HTMLElement {
    const host = h("div", { class: "pkg-server-notice", dataset: { serverNotice: appId } });
    this.fillServerNotice(host, appId);
    return host;
  }

  private fillServerNotice(host: HTMLElement, appId: string): void {
    clear(host);
    const status = this.servers.get(appId);
    if (!status || !this.ctx.store.isAdmin()) return;
    if (status.needs === "helper") {
      host.appendChild(banner("warning", "App servers need the root helper", "Turn on rast-terminal.service."));
    } else if (status.needs === "helper-restart") {
      host.appendChild(banner("warning", "This app is waiting for the root helper", "Restart rast-terminal.service to run this app."));
    } else if (status.lastError && status.state !== "running" && status.state !== "starting" && status.state !== "none") {
      const log = h("details", { class: "pkg-server-log" }, h("summary", {}, "Show log"), h("pre", { class: "pkg-server-log-text" }, status.lastError));
      if (this.openLogs.has(appId)) log.setAttribute("open", "");
      log.addEventListener("toggle", () => {
        if (log.hasAttribute("open")) this.openLogs.add(appId);
        else this.openLogs.delete(appId);
      });
      const note = banner("error", "This app's server stopped", "RAST restarts it when it can.");
      note.querySelector(".banner-body")?.appendChild(log);
      host.appendChild(note);
    }
  }

  /** Update the open page's notice in place: selection and scroll stay. */
  private paintServerNotices(appId: string): void {
    for (const host of this.main.querySelectorAll<HTMLElement>(`[data-server-notice="${CSS.escape(appId)}"]`)) {
      this.fillServerNotice(host, appId);
    }
  }

  private async reload(): Promise<void> {
    if (this.disposed || this.denied) return;
    try {
      this.overview = await this.ctx.api.get<Overview>("/api/packages");
      await this.loadServers();
      this.loadError = null;
      this.checking = this.overview.catalog.checking;
      // Forget live jobs the server no longer reports as active. Server
      // components (Docker Engine, LibreOffice) report theirs as jobId: without
      // them, every refresh dropped a running component install's progress.
      const active = new Set(
        [
          ...this.overview.packages.flatMap((p) => [p.activeJob?.jobId, p.hostJob]),
          ...(this.overview.components ?? []).map((c) => c.jobId),
          this.overview.oldVersions?.jobId,
        ].filter(Boolean) as string[],
      );
      for (const id of [...this.jobs.keys()]) {
        if (!active.has(id) && !this.busy.has(id)) this.jobs.delete(id);
      }
    } catch (error) {
      if (this.disposed) return;
      this.loadError = error;
      const status = (error as { status?: number }).status;
      if (status === 403) {
        this.denied = true;
        this.applyAccess();
        return;
      }
    }
    if (this.selectedId) await this.loadDetail(this.selectedId);
    this.applyAccess();
    if (!this.denied) this.render();
  }

  private async loadDetail(id: string): Promise<void> {
    try {
      this.detail = await this.ctx.api.get<PackageDetail>(`/api/packages/${encodeURIComponent(id)}`);
      this.detailError = null;
    } catch (error) {
      this.detail = null;
      this.detailError = error;
    }
  }

  private sections(): StoreSections {
    const o = this.overview;
    return storeSections(o?.apps ?? [], o?.packages ?? [], o?.components ?? [], this.query);
  }

  // ----------------------------------------------------------------- render

  private render(): void {
    if (this.disposed || this.denied) return;
    // Reopened windows (reload, another device) come back to this page.
    this.ctx.saveState({
      view: this.view,
      ...(this.selectedApp ? { app: this.selectedApp } : this.selectedId ? { package: this.selectedId } : {}),
    });
    // A live refresh of the same page keeps its scroll position (it used to
    // jump back to the top every minute and on every install event).
    const key = this.selectedApp
      ? `app:${this.selectedApp}`
      : this.selectedId
        ? `package:${this.selectedId}`
        : this.query.trim()
          ? "search"
          : `view:${this.view}:${this.toolFilter}`;
    const scroll = key === this.pageKey ? this.main.scrollTop : 0;
    this.pageKey = key;
    if (this.search.value !== this.query) this.search.value = this.query;
    this.renderChrome();
    this.renderSidebar();
    if (this.selectedApp?.startsWith("component:")) this.renderComponentDetail(this.selectedApp.slice("component:".length));
    else if (this.selectedApp) this.renderAppDetail();
    else if (this.selectedId) this.renderDetail();
    else this.renderPage();
    this.main.scrollTop = scroll;
  }

  /** Toolbar state: back on a page or in search results, refresh spins while checking. */
  private renderChrome(): void {
    this.backButton.disabled = !this.selectedId && !this.selectedApp && !this.query.trim();
    const checking = this.checking || Boolean(this.overview?.catalog.checking);
    this.checkButton.disabled = checking;
    this.checkButton.classList.toggle("is-checking", checking);
    this.checkButton.title = checking ? "Checking the catalog…" : "Check for updates";
    const status = this.sidebar.querySelector(".pkg-catalog-status");
    if (status) status.replaceWith(this.catalogStatus());
  }

  private renderSidebar(): void {
    clear(this.sidebar);
    const ready = this.overview ? readyUpdates(this.overview.packages).length : 0;
    const onList = !this.selectedId && !this.selectedApp && !this.query.trim();
    const item = (v: { id: StoreView; label: string; icon: string }): HTMLElement => {
      const active = this.view === v.id && !this.query.trim();
      const count = v.id === "updates" && ready > 0 ? ready : 0;
      const button = h(
        "button",
        {
          class: `ac-nav-item${active ? (onList ? " is-active" : " is-current") : ""}`,
          type: "button",
          ariaPressed: active && onList,
        },
        iconSvg(v.icon, 17),
        h("span", { class: "ac-nav-label" }, v.label),
        count > 0 ? h("span", { class: "ac-count", title: `${count} update${count === 1 ? "" : "s"} ready to install` }, String(count)) : null,
      );
      button.addEventListener("click", () => this.showView(v.id));
      return button;
    };
    this.sidebar.append(
      h("div", { class: "ac-nav" }, ...STORE_VIEWS.map(item)),
      h("div", { class: "ac-nav-title" }, "Library"),
      h("div", { class: "ac-nav" }, ...LIBRARY_VIEWS.map(item)),
      this.catalogStatus(),
    );
  }

  private showView(view: StoreView): void {
    this.view = view;
    this.selectedId = null;
    this.selectedApp = null;
    this.detail = null;
    this.query = "";
    this.render();
    this.main.scrollTop = 0;
  }

  private clearSearch(): void {
    this.query = "";
    this.search.value = "";
    this.render();
  }

  /** One line at the bottom of the sidebar; Settings has the details. */
  private catalogStatus(): HTMLElement {
    const c = this.overview?.catalog;
    let kind = "ok";
    let title = "Catalog verified";
    let detail = "";
    if (this.checking || c?.checking) {
      kind = "checking";
      title = "Checking for updates…";
    } else if (!c) {
      kind = "checking";
      title = "Loading…";
    } else if (c.unreachable) {
      kind = "warn";
      title = "No connection";
      detail = c.checkedAt ? `Checked ${relativeTime(c.checkedAt)}` : "Tries again by itself";
    } else if (c.sequence == null) {
      kind = "error";
      title = "Catalog not verified";
      detail = c.lastError ? "The last check failed" : "Not checked yet";
    } else if (c.expired) {
      kind = "error";
      title = "Catalog expired";
      detail = c.checkedAt ? `Checked ${relativeTime(c.checkedAt)}` : "";
    } else {
      if (c.stale || c.lastError) {
        kind = "warn";
        title = c.lastError ? "Last check failed" : "Catalog not checked recently";
      }
      detail = c.checkedAt ? `Checked ${relativeTime(c.checkedAt)}` : "";
    }
    const button = h(
      "button",
      { class: `pkg-catalog-status is-${kind}`, type: "button", title: c ? catalogTooltip(c) : "" },
      kind === "checking" ? h("span", { class: "spinner pkg-spinner" }) : iconSvg(kind === "ok" ? "shield" : "warning", 15),
      h("span", { class: "pkg-catalog-text" }, h("span", { class: "pkg-catalog-title" }, title), detail ? h("span", { class: "pkg-catalog-detail" }, detail) : null),
    );
    button.addEventListener("click", () => this.shareSettings());
    return button;
  }

  // ------------------------------------------------------------------ pages

  private renderPage(): void {
    clear(this.main);
    if (this.loadError && !this.overview) {
      renderLoadFailure(this.main, this.loadError, { title: "App Center could not load", retry: () => void this.reload() });
      return;
    }
    if (!this.overview) {
      this.main.appendChild(h("div", { class: "loading-block" }, h("span", { class: "spinner" }), "Loading App Center…"));
      return;
    }
    const content = h("div", { class: "ac-content" });
    for (const note of this.listNotices()) content.appendChild(note);
    if (this.query.trim()) this.renderResults(content);
    else if (this.view === "apps") this.renderApps(content);
    else if (this.view === "tools") this.renderTools(content);
    else if (this.view === "server") this.renderServer(content);
    else if (this.view === "installed") this.renderInstalled(content);
    else if (this.view === "updates") this.renderUpdates(content);
    else this.renderHome(content);
    this.main.appendChild(content);
  }

  private pageHead(title: string, subtitle: string | null, ...actions: Array<HTMLElement | null>): HTMLElement {
    return h(
      "header",
      { class: "ac-page-head" },
      h("div", { class: "ac-page-titles" }, h("h2", { class: "ac-page-title" }, title), subtitle ? h("p", { class: "ac-page-sub" }, subtitle) : null),
      ...actions,
    );
  }

  /** A titled row of cards; "See all" opens the page with the rest. */
  private shelf(title: string, view: StoreView | null, cards: HTMLElement[], limit = SHELF_SIZE): HTMLElement | null {
    if (cards.length === 0) return null;
    let more: HTMLElement | null = null;
    if (view && cards.length > limit) {
      more = h("button", { class: "ac-link", type: "button" }, `See all ${cards.length}`, iconSvg("chevronRight", 14));
      more.addEventListener("click", () => this.showView(view));
    }
    return h(
      "section",
      { class: "ac-shelf", ariaLabel: title },
      h("div", { class: "ac-shelf-head" }, h("h3", { class: "ac-shelf-title" }, title), more),
      h("div", { class: "ac-grid" }, ...cards.slice(0, view ? limit : cards.length)),
    );
  }

  private appCards(s: StoreSections): HTMLElement[] {
    return [...s.appPackages.map((p) => this.packageCard(p)), ...s.apps.map((app) => this.appCard(app))];
  }

  private renderHome(content: HTMLElement): void {
    const overview = this.overview!;
    const s = this.sections();
    const featured = featuredPackage(overview.packages);
    if (featured) content.appendChild(this.featureBanner(featured));
    const ready = readyUpdates(overview.packages);
    if (ready.length > 0) content.appendChild(this.updatesCallout(ready));
    for (const part of [
      this.shelf("Apps", "apps", this.appCards(s).filter((card) => card.dataset.packageId !== featured?.id)),
      this.dockerPromo(),
      this.shelf("Developer tools", "tools", s.tools.map((p) => this.packageCard(p)), 9),
      this.shelf("Server components", "server", s.components.map((c) => this.componentCard(c)), 3),
    ]) {
      if (part) content.appendChild(part);
    }
    if (sectionsEmpty(s, false)) {
      content.appendChild(emptyBlock("Nothing to show yet", "Check for updates to load the verified catalog."));
    }
  }

  private renderApps(content: HTMLElement): void {
    const s = this.sections();
    content.appendChild(this.pageHead("Apps", "Apps for the RAST desktop. Catalog apps are verified and update from the official catalog."));
    const cards = this.appCards(s);
    content.appendChild(cards.length ? h("div", { class: "ac-grid" }, ...cards) : emptyBlock("No apps yet", "Check for updates to load the catalog."));
    const promo = this.dockerPromo();
    if (promo) content.appendChild(promo);
    if (s.builtIn.length) {
      content.appendChild(
        h(
          "section",
          { class: "ac-shelf", ariaLabel: "Built into RAST" },
          h(
            "div",
            { class: "ac-shelf-head" },
            h("h3", { class: "ac-shelf-title" }, "Built into RAST"),
            h("span", { class: "ac-shelf-note" }, "Always installed, updated with RAST"),
          ),
          h("div", { class: "ac-grid is-compact" }, ...s.builtIn.map((app) => this.appCard(app, true))),
        ),
      );
    }
  }

  private renderTools(content: HTMLElement): void {
    const s = this.sections();
    content.appendChild(
      this.pageHead(
        "Developer tools",
        "Languages, SDKs, build tools and databases from the verified catalog. Versions install side by side; terminals run the default one.",
      ),
    );
    const groups = TOOL_CATEGORIES.map((c) => ({ ...c, items: s.tools.filter((p) => toolCategory(p) === c.id) })).filter((g) => g.items.length > 0);
    if (groups.length > 1) {
      const chips = h("div", { class: "ac-chips", role: "group", ariaLabel: "Filter developer tools" });
      const chip = (id: ToolCategory | "all", label: string, count: number): HTMLElement => {
        const active = this.toolFilter === id;
        const button = h("button", { class: `ac-chip${active ? " is-active" : ""}`, type: "button", ariaPressed: active }, label, h("span", { class: "ac-chip-count" }, String(count)));
        button.addEventListener("click", () => {
          this.toolFilter = id;
          this.render();
        });
        return button;
      };
      chips.append(chip("all", "All", s.tools.length), ...groups.map((g) => chip(g.id, g.label, g.items.length)));
      content.appendChild(chips);
    }
    const shown = groups.filter((g) => this.toolFilter === "all" || g.id === this.toolFilter);
    if (shown.length === 0) {
      content.appendChild(emptyBlock("No developer tools yet", "Check for updates to load the catalog."));
      return;
    }
    for (const g of shown) {
      content.appendChild(
        h(
          "section",
          { class: "ac-shelf", ariaLabel: g.label },
          groups.length > 1 ? h("div", { class: "ac-shelf-head" }, h("h3", { class: "ac-shelf-title" }, g.label)) : null,
          h("div", { class: "ac-grid" }, ...g.items.map((p) => this.packageCard(p))),
        ),
      );
    }
  }

  private renderServer(content: HTMLElement): void {
    const s = this.sections();
    content.appendChild(
      this.pageHead("Server", "Parts of the operating system that RAST's apps use. Administrators install them with the server's own package manager."),
    );
    content.appendChild(
      s.components.length
        ? h("div", { class: "ac-grid" }, ...s.components.map((c) => this.componentCard(c)))
        : emptyBlock("No server components", "This version of RAST lists none."),
    );
    if (s.hostServices.length) {
      content.appendChild(
        h(
          "section",
          { class: "ac-shelf", ariaLabel: "The server's own services" },
          h(
            "div",
            { class: "ac-shelf-head" },
            h("h3", { class: "ac-shelf-title" }, "The server's own services"),
            h("span", { class: "ac-shelf-note" }, "One for the whole server, from its own package sources"),
          ),
          h("div", { class: "ac-list" }, ...s.hostServices.map((p) => this.hostServiceRow(p))),
        ),
      );
    }
  }

  private renderInstalled(content: HTMLElement): void {
    const s = installedSections(this.sections());
    const total = s.apps.length + s.appPackages.length + s.tools.length + s.components.length;
    content.appendChild(this.pageHead("Installed", total ? `${total} installed from App Center, plus RAST's built-in apps.` : null));
    const old = this.overview?.oldVersions;
    if (old && !this.readOnly) content.appendChild(h("div", { class: "ac-list" }, this.oldVersionsRow(old)));
    if (total === 0) {
      const browse = h("button", { class: "btn btn-primary btn-sm", type: "button" }, "Browse App Center");
      browse.addEventListener("click", () => this.showView("home"));
      content.appendChild(emptyBlock("Nothing installed yet", "Apps and developer tools you install show here.", browse));
    }
    const list = (title: string, rows: HTMLElement[]): void => {
      if (rows.length === 0) return;
      content.appendChild(h("section", { class: "ac-shelf", ariaLabel: title }, h("div", { class: "ac-shelf-head" }, h("h3", { class: "ac-shelf-title" }, title)), h("div", { class: "ac-list" }, ...rows)));
    };
    list("Apps", [...s.appPackages.map((p) => this.packageRow(p)), ...s.apps.map((app) => this.appRow(app))]);
    list("Developer tools", s.tools.map((p) => this.packageRow(p)));
    list("Server components", s.components.map((c) => this.componentRow(c)));
    list("The server's own services", s.hostServices.map((p) => this.hostServiceRow(p)));
    if (s.builtIn.length) {
      const fold = h(
        "details",
        { class: "ac-fold" },
        h("summary", {}, `Built into RAST (${s.builtIn.length})`),
        h("div", { class: "ac-list" }, ...s.builtIn.map((app) => this.appRow(app))),
      );
      fold.open = this.openSections.has("installed-builtin");
      fold.addEventListener("toggle", () => {
        if (fold.open) this.openSections.add("installed-builtin");
        else this.openSections.delete("installed-builtin");
      });
      content.appendChild(fold);
    }
  }

  /** What earlier updates left on the disk, until somebody decided once. */
  private oldVersionsRow(old: OldVersions): HTMLElement {
    const job =
      [...this.jobs.values()].find((j) => j.packageId === OLD_VERSIONS) ??
      (old.jobId ? { jobId: old.jobId, packageId: OLD_VERSIONS, progress: 0, total: 0, message: "Removing old versions" } : null);
    const progress = h(
      "div",
      { class: `pkg-progress is-tile${job ? "" : " hidden"}`, role: "status", ariaLive: "polite", dataset: { progressFor: OLD_VERSIONS } },
      h("div", { class: "pkg-progress-row" }, h("div", { class: "progress" }, h("div", { class: "progress-bar" }))),
      h("div", { class: "pkg-progress-label" }, ""),
    );
    if (job) paintBar(progress, job);
    const remove = this.actionButton("Remove", "secondary", () => this.removeOldVersions(old));
    remove.dataset.actionFor = OLD_VERSIONS;
    remove.classList.toggle("hidden", job !== null);
    return h(
      "div",
      { class: "ac-row is-plain", dataset: { oldVersions: "" } },
      h("div", { class: "pkg-icon pkg-icon-tile is-component", ariaHidden: true }, iconSvg("archive", 26)),
      h("div", { class: "ac-row-main" }, h("div", { class: "ac-row-title" }, "Old versions"), h("div", { class: "ac-row-sub", title: old.apps.join(", ") }, `${formatBytes(old.bytes)} left behind by updates of ${someOf(old.apps)}`), progress),
      h("div", { class: "ac-row-meta" }, old.versions === 1 ? "1 version" : `${old.versions} versions`),
      h("div", { class: "ac-row-actions" }, remove),
    );
  }

  private async removeOldVersions(old: OldVersions): Promise<void> {
    const ok = await confirmDialog({
      title: old.versions === 1 ? "Remove 1 old version?" : `Remove ${old.versions} old versions?`,
      message: `This frees ${formatBytes(old.bytes)}. Every app keeps the version in use and the one before it. From now on RAST does this by itself, once a day.`,
      confirmLabel: "Remove",
      danger: true,
      session: this.ctx.dialog("package-old-versions", {}),
    });
    if (!ok) return;
    try {
      const { jobId } = await this.ctx.api.del<{ jobId: string }>("/api/packages/old-versions");
      if (!this.jobs.has(jobId)) this.jobs.set(jobId, { jobId, packageId: OLD_VERSIONS, progress: 0, total: 0, message: "Removing old versions" });
      this.paintProgress(OLD_VERSIONS);
    } catch (error) {
      this.ctx.toast.error(errorMessage(error));
    }
  }

  private renderUpdates(content: HTMLElement): void {
    const overview = this.overview!;
    const ready = readyUpdates(overview.packages);
    const waiting = waitingUpdates(overview.packages);
    let updateAll: HTMLElement | null = null;
    if (ready.length > 1 && !this.readOnly) {
      updateAll = this.actionButton(`Update all (${ready.length})`, "primary", () => this.updateAll(ready));
    }
    content.appendChild(
      this.pageHead(
        "Updates",
        ready.length ? `${ready.length} verified update${ready.length === 1 ? "" : "s"} ready to install.` : null,
        updateAll,
      ),
    );
    if (ready.length) {
      content.appendChild(h("div", { class: "ac-list" }, ...ready.map((p) => this.packageRow(p, "update"))));
    }
    if (waiting.length) {
      content.appendChild(
        h(
          "section",
          { class: "ac-shelf", ariaLabel: "Waiting for the catalog" },
          h(
            "div",
            { class: "ac-shelf-head" },
            h("h3", { class: "ac-shelf-title" }, "Waiting for the catalog"),
            h("span", { class: "ac-shelf-note" }, "A newer release exists, but it can be installed only once the catalog has verified it"),
          ),
          h("div", { class: "ac-list" }, ...waiting.map((p) => this.packageRow(p, "waiting"))),
        ),
      );
    }
    if (!ready.length && !waiting.length) {
      const c = overview.catalog;
      const check = this.readOnly ? undefined : this.actionButton("Check for updates", "secondary", () => this.checkNow());
      content.appendChild(
        emptyBlock("Everything is up to date", c.checkedAt ? `The catalog was checked ${relativeTime(c.checkedAt)}.` : "The catalog has not been checked yet.", check),
      );
    }
  }

  private renderResults(content: HTMLElement): void {
    const s = this.sections();
    const query = this.query.trim();
    content.appendChild(this.pageHead(`Results for “${query}”`, null));
    if (sectionsEmpty(s)) {
      content.appendChild(emptyBlock("Nothing matches your search", "Try another name, like Python, VS Code or Docker."));
      return;
    }
    for (const part of [
      this.shelf("Apps", null, [...this.appCards(s), ...s.builtIn.map((app) => this.appCard(app, true))]),
      this.shelf("Developer tools", null, s.tools.map((p) => this.packageCard(p))),
      this.shelf("Server components", null, s.components.map((c) => this.componentCard(c))),
    ]) {
      if (part) content.appendChild(part);
    }
  }

  // ------------------------------------------------------------ home parts

  private featureBanner(p: PackageView): HTMLElement {
    const state = tileState(p);
    const details = h("button", { class: "ac-feature-more", type: "button" }, "See details");
    details.addEventListener("click", (event) => {
      event.stopPropagation();
      this.openDetail(p.id);
    });
    const picture = picturesOf(p.id)[0];
    const banner = h(
      "section",
      { class: `ac-feature${picture ? "" : " is-icon"}`, dataset: { packageId: p.id }, ariaLabel: p.name },
      h(
        "div",
        { class: "ac-feature-text" },
        h("div", { class: "ac-feature-who" }, this.iconEl(p, "tile"), h("h2", { class: "ac-feature-name" }, p.name)),
        h("p", { class: "ac-feature-desc" }, shortDescription(p.description, 170)),
        h("div", { class: "ac-feature-actions" }, this.tileAction(p, state), details),
        this.progressEl(p, "hero"),
      ),
      h("div", { class: "ac-feature-art", ariaHidden: true }, picture ? this.picture(picture.large) : this.iconEl(p, "hero")),
    );
    banner.addEventListener("click", (event) => {
      if ((event.target as HTMLElement).closest("button, a")) return;
      this.openDetail(p.id);
    });
    return banner;
  }

  private updatesCallout(ready: PackageView[]): HTMLElement {
    const names = ready.slice(0, 3).map((p) => p.name).join(", ") + (ready.length > 3 ? ` and ${ready.length - 3} more` : "");
    const see = h("button", { class: "btn btn-secondary btn-sm", type: "button" }, "See updates");
    see.addEventListener("click", () => this.showView("updates"));
    const all = this.readOnly ? null : this.actionButton(ready.length > 1 ? "Update all" : "Update", "primary", () => this.updateAll(ready));
    return h(
      "section",
      { class: "ac-callout", role: "status" },
      h("span", { class: "ac-callout-icon", ariaHidden: true }, iconSvg("refresh", 18)),
      h("div", { class: "ac-callout-text" }, h("strong", {}, `${ready.length} update${ready.length === 1 ? "" : "s"} ready`), h("span", {}, names)),
      h("div", { class: "ac-callout-actions" }, see, all),
    );
  }

  /** The Docker app's one-click catalog (Nextcloud, Jellyfin…) lives in the Docker app. */
  private dockerPromo(): HTMLElement | null {
    const docker = this.overview?.apps?.find((app) => app.id === DOCKER_APP);
    if (!docker) return null;
    let action: HTMLElement | null = null;
    if (docker.installed && this.canOpen(DOCKER_APP)) {
      action = this.pill("Browse Docker apps", "is-accent", "Open the Docker app's catalog", () => this.ctx.openApp(DOCKER_APP, { view: "catalog" }));
    } else if (!docker.installed && !this.readOnly) {
      action = this.pill("Install Docker", "is-accent", "Install the Docker app and Docker Engine", () => this.setAppInstalled(docker, true));
    }
    return h(
      "section",
      { class: "ac-promo" },
      h("span", { class: "ac-promo-icon", ariaHidden: true }, iconSvg("docker", 26)),
      h(
        "div",
        { class: "ac-promo-text" },
        h("strong", {}, "One-click Docker apps"),
        h("span", {}, "Nextcloud, Jellyfin, WordPress, Gitea and more, set up as containers in one step in the Docker app."),
      ),
      action,
    );
  }

  private async updateAll(all: PackageView[]): Promise<void> {
    const ready = all.filter((p) => p.updates.length > 0);
    let installs: Promise<unknown> = Promise.resolve();
    if (ready.length > 0) {
      const ok = await confirmDialog({
        title: ready.length === 1 ? `Update ${ready[0]!.name}?` : `Update ${ready.length} packages?`,
        message: `${ready.map((p) => `${p.name} ${p.updates[0]!.from} → ${p.updates[0]!.to}`).join(", ")}. Each one is verified before it replaces the installed version.`,
        confirmLabel: ready.length === 1 ? "Update" : "Update all",
        within: this.ctx.root,
      });
      if (!ok) return;
      // Each package has its own lock on the server, so they install side by side.
      installs = Promise.all(
        ready.filter((p) => !this.liveJobFor(p)).map((p) => {
          const u = p.updates[0]!;
          return this.installVersion(p, u.to, "update", u.replacesDefault);
        }),
      );
    }
    // The server's own database is away for a while: it asks by itself.
    for (const p of all) if (hostUpdate(p) && !this.disposed) await this.changeHostCopy(p);
    await installs;
  }

  // ------------------------------------------------------------------ cards

  private cardShell(o: {
    dataset: Record<string, string>;
    icon: HTMLElement;
    /** Apps have their picture above the rest; `null`: none yet. */
    cover?: HTMLElement | null;
    name: string;
    /** Said when it is not RAST's own catalog. */
    publisher: string | null;
    description: string;
    meta: string;
    metaTitle?: string;
    metaKind?: string;
    action: HTMLElement | null;
    progress: HTMLElement | null;
    open: () => void;
    compact?: boolean;
  }): HTMLElement {
    const name = h("button", { class: "ac-card-name", type: "button", title: `About ${o.name}` }, o.name);
    name.addEventListener("click", (event) => {
      event.stopPropagation();
      o.open();
    });
    const card = h(
      "article",
      { class: `ac-card${o.compact ? " is-compact" : ""}${o.cover ? " has-cover" : ""}`, dataset: o.dataset },
      o.cover ?? null,
      h(
        "div",
        { class: "ac-card-head" },
        o.icon,
        h(
          "div",
          { class: "ac-card-titles" },
          name,
          h("div", { class: `ac-card-meta${o.metaKind ? ` is-${o.metaKind}` : ""}`, title: o.metaTitle ?? o.meta }, o.publisher ? `${o.publisher} · ${o.meta}` : o.meta),
        ),
        o.action,
      ),
      o.description && !o.compact ? h("p", { class: "ac-card-desc", title: o.description }, o.description) : null,
      o.progress,
    );
    card.addEventListener("click", (event) => {
      if ((event.target as HTMLElement).closest("button, a, input, select, summary")) return;
      o.open();
    });
    return card;
  }

  private picture(src: string): HTMLImageElement {
    const img = h("img", { class: "ac-picture" });
    img.alt = "";
    img.loading = "lazy";
    img.decoding = "async";
    img.draggable = false;
    img.src = src;
    return img;
  }

  /** The top of an app's card: its picture, or its icon while there is none. */
  private cover(id: string, icon: () => HTMLElement): HTMLElement {
    const first = picturesOf(id)[0];
    return h("div", { class: `ac-cover${first ? "" : " is-icon"}`, ariaHidden: true }, first ? this.picture(first.small) : icon());
  }

  private packageCard(p: PackageView): HTMLElement {
    const state = tileState(p);
    return this.cardShell({
      dataset: { packageId: p.id },
      icon: this.iconEl(p, "tile"),
      cover: isAppPackage(p) ? this.cover(p.id, () => this.iconEl(p, "hero")) : null,
      name: p.name,
      publisher: p.official ? null : publisherText(p),
      description: shortDescription(p.description),
      meta: state.action === "update" ? `Update ${state.subtitle}` : state.action === "install" ? `Version ${state.subtitle}` : state.subtitle,
      metaTitle: tileTitle(p, state),
      metaKind: state.action,
      action: this.tileAction(p, state),
      progress: this.progressEl(p),
      open: () => this.openDetail(p.id),
    });
  }

  private appCard(app: AppPackage, compact = false): HTMLElement {
    // An app with a catalog package opens the package's page (versions, updates).
    const pkg = packageOfApp(app, this.overview?.packages ?? []);
    const state = pkg ? tileState(pkg) : null;
    return this.cardShell({
      dataset: pkg ? { appId: app.id, packageId: pkg.id } : { appId: app.id },
      icon: this.appIconEl(app, "tile"),
      cover: compact ? null : this.cover(app.id, () => this.appIconEl(app, "hero")),
      name: app.name,
      publisher: null,
      description: shortDescription(app.description || pkg?.description || ""),
      meta: appTileLine(app, pkg),
      metaKind: state?.action === "update" ? "update" : app.installed ? "installed" : "install",
      action: this.appTileAction(app, pkg),
      progress: pkg ? this.progressEl(pkg) : null,
      open: () => (pkg ? this.openDetail(pkg.id) : this.openAppPage(app.id)),
      compact,
    });
  }

  private componentCard(c: ServerComponent): HTMLElement {
    return this.cardShell({
      dataset: { componentId: c.id },
      icon: this.componentIconEl(c, "tile"),
      name: c.name,
      publisher: null,
      description: shortDescription(c.summary),
      meta: componentState(c),
      metaKind: c.installed === "all" ? "installed" : "install",
      action: this.componentAction(c, "tile"),
      progress: this.componentProgress(c, "tile"),
      open: () => this.openAppPage(`component:${c.id}`),
    });
  }

  // ------------------------------------------------------------------- rows

  private rowShell(o: {
    dataset: Record<string, string>;
    icon: HTMLElement;
    name: string;
    sub: string;
    meta: string;
    metaTitle?: string;
    action: HTMLElement | null;
    progress: HTMLElement | null;
    open: () => void;
  }): HTMLElement {
    const name = h("button", { class: "ac-row-name", type: "button", title: `About ${o.name}` }, o.name);
    name.addEventListener("click", (event) => {
      event.stopPropagation();
      o.open();
    });
    const row = h(
      "div",
      { class: "ac-row", dataset: o.dataset },
      o.icon,
      h("div", { class: "ac-row-main" }, name, h("div", { class: "ac-row-sub" }, o.sub), o.progress),
      h("div", { class: "ac-row-meta", title: o.metaTitle ?? o.meta }, o.meta),
      h("div", { class: "ac-row-actions" }, o.action),
    );
    row.addEventListener("click", (event) => {
      if ((event.target as HTMLElement).closest("button, a")) return;
      o.open();
    });
    return row;
  }

  private packageRow(p: PackageView, mode: "installed" | "update" | "waiting" = "installed"): HTMLElement {
    const state = tileState(p);
    const kind = isAppPackage(p) ? "App" : toolCategoryLabel(toolCategory(p));
    const size = installedSize(p);
    let meta = state.subtitle;
    let metaTitle = tileTitle(p, state);
    let action: HTMLElement | null = this.tileAction(p, state);
    if (mode === "installed" && size > 0) meta = `${state.subtitle} · ${formatBytes(size)}`;
    if (mode === "waiting") {
      const d = p.detected[0]!;
      meta = `${p.defaultVersion ?? p.installed[0]?.version ?? p.system?.version ?? "?"} → ${d.version}`;
      metaTitle = `${d.detail}${d.detectedAt ? ` Detected ${d.detectedAt.replace("T", " ").replace("Z", " UTC")}.` : ""}`;
      action = h("span", { class: "pkg-pill is-static", title: metaTitle }, d.source === "github" ? "Review first" : capitalize(stateLabel(d.state)));
    }
    return this.rowShell({
      dataset: { packageId: p.id },
      icon: this.iconEl(p, "tile"),
      name: p.name,
      sub: `${publisherText(p)} · ${kind}`,
      meta,
      metaTitle,
      action,
      progress: this.progressEl(p),
      open: () => this.openDetail(p.id),
    });
  }

  private appRow(app: AppPackage): HTMLElement {
    const pkg = packageOfApp(app, this.overview?.packages ?? []);
    return this.rowShell({
      dataset: pkg ? { appId: app.id, packageId: pkg.id } : { appId: app.id },
      icon: this.appIconEl(app, "tile"),
      name: app.name,
      sub: `RAST · ${app.removable ? "Optional app" : "Built-in app"}`,
      meta: pkg ? appTileLine(app, pkg) : this.ctx.store.get().version ? `RAST ${this.ctx.store.get().version}` : "",
      action: this.appTileAction(app, pkg),
      progress: pkg ? this.progressEl(pkg) : null,
      open: () => (pkg ? this.openDetail(pkg.id) : this.openAppPage(app.id)),
    });
  }

  private componentRow(c: ServerComponent): HTMLElement {
    return this.rowShell({
      dataset: { componentId: c.id },
      icon: this.componentIconEl(c, "tile"),
      name: c.name,
      sub: `${c.publisher ?? "Ubuntu"} · Server component`,
      meta: componentState(c),
      action: this.componentAction(c, "tile"),
      progress: this.componentProgress(c, "tile"),
      open: () => this.openAppPage(`component:${c.id}`),
    });
  }

  /** The server's own copy of a service: its page explains both. */
  private hostServiceRow(p: PackageView): HTMLElement {
    const s = p.hostService!;
    const update = hostUpdate(p);
    return this.rowShell({
      dataset: { hostService: p.id },
      icon: this.iconEl(p, "tile"),
      name: s.name,
      sub: hostServiceDetails(s),
      meta: update ? `${update.from} → ${update.to}` : s.version ?? "Unknown version",
      metaTitle: s.path,
      action: update ? this.tileAction(p, tileState(p)) : h("span", { class: "pkg-pill is-static" }, s.running ? "Running" : "Stopped"),
      progress: this.progressEl(p),
      open: () => this.openDetail(p.id),
    });
  }

  /** Only what needs attention: access, and a catalog that cannot offer anything. */
  private listNotices(): HTMLElement[] {
    const notes: HTMLElement[] = [];
    const overview = this.overview;
    if (!overview) return notes;
    if (this.readOnly) {
      notes.push(banner("info", "Read-only access", "Installing and changing versions requires an administrator."));
    }
    const catalog = overview.catalog;
    const checkAction = (label = "Check for updates") => {
      if (this.readOnly) return undefined;
      const btn = h("button", { class: "btn btn-sm btn-secondary banner-action", type: "button" }, label);
      btn.addEventListener("click", () => void this.checkNow());
      return btn;
    };
    if (catalog.unreachable && (catalog.sequence == null || catalog.expired)) {
      notes.push(
        banner(
          "warning",
          "The app catalog cannot be reached right now",
          "RAST tries again by itself. Installed apps go on working; new ones show up here once the connection is back.",
          checkAction("Try now"),
        ),
      );
    } else if (catalog.sequence == null) {
      notes.push(
        banner(
          catalog.lastError ? "error" : "info",
          catalog.lastError ? "The package catalog could not be verified" : "The package catalog has not been loaded yet",
          catalog.lastError ?? "Check for updates to fetch and verify it.",
          checkAction(),
        ),
      );
    } else if (catalog.expired) {
      notes.push(banner("warning", "The catalog has expired", "Check for updates to refresh it.", checkAction()));
    } else if (overview.packages.some((p) => p.official) && overview.packages.every((p) => !p.official || p.versions.length === 0)) {
      notes.push(
        banner(
          "warning",
          "No versions to install yet",
          `This server has catalog sequence ${catalog.sequence}, which lists no versions. Check for updates to load the newest catalog.`,
          checkAction(),
        ),
      );
    }
    return notes;
  }

  // ------------------------------------------------------------------ apps

  /**
   * Install or Update when the app's package offers one (to administrators),
   * else Open when it is installed (and this account may open it), else Install.
   */
  private appTileAction(app: AppPackage, pkg?: PackageView): HTMLElement {
    if (pkg && app.installed && !this.readOnly) {
      const state = tileState(pkg);
      if (state.action === "update" || state.action === "install") return this.tileAction(pkg, state);
    }
    if (app.installed) {
      if (app.id !== "packages" && this.canOpen(app.id)) {
        return this.pill("Open", "is-quiet", `Open ${app.name}`, () => this.ctx.openApp(app.id));
      }
      return h("span", { class: "pkg-pill is-static" }, "Installed");
    }
    if (this.readOnly) return h("span", { class: "pkg-pill is-static" }, "Not installed");
    return this.pill("Install", "is-accent", `Install ${app.name}`, () => this.setAppInstalled(app, true));
  }

  // --------------------------------------------------- server components

  /** Install (administrators) while a part is missing, else Installed. */
  private componentAction(c: ServerComponent, size: "tile" | "hero"): HTMLElement | null {
    const running = this.componentJob(c);
    let action: HTMLElement | null;
    if (c.installed === "all") action = size === "tile" ? h("span", { class: "pkg-pill is-static" }, "Installed") : null;
    else if (!c.canInstall) action = size === "tile" ? h("span", { class: "pkg-pill is-static" }, "Administrators install it") : null;
    else {
      const label = c.installed === "some" ? "Add the rest" : "Install";
      action =
        size === "tile"
          ? this.pill(label, "is-accent", `${label}: ${c.packages.join(", ")}`, () => this.installComponent(c))
          : this.actionButton(label, "primary", () => this.installComponent(c));
    }
    if (!action) return null;
    action.dataset.actionFor = `component:${c.id}`;
    action.classList.toggle("hidden", Boolean(running));
    return size === "hero" ? h("div", { class: "pkg-hero-actions" }, action) : action;
  }

  private componentJob(c: ServerComponent): LiveJob | null {
    for (const job of this.jobs.values()) if (job.packageId === `component:${c.id}`) return job;
    return c.jobId ? { jobId: c.jobId, packageId: `component:${c.id}`, progress: 0, total: 0, message: `Installing ${c.name}` } : null;
  }

  /** apt's progress (no Cancel: apt is not stopped halfway). */
  private componentProgress(c: ServerComponent, size: "tile" | "hero"): HTMLElement {
    const job = this.componentJob(c);
    const host = h(
      "div",
      { class: `pkg-progress is-${size}${job ? "" : " hidden"}`, role: "status", ariaLive: "polite", dataset: { progressFor: `component:${c.id}` } },
      h("div", { class: "pkg-progress-row" }, h("div", { class: "progress" }, h("div", { class: "progress-bar" }))),
      h("div", { class: "pkg-progress-label" }, ""),
    );
    if (job) paintBar(host, job, false);
    return host;
  }

  private async installComponent(c: ServerComponent): Promise<void> {
    try {
      const { jobId } = await this.ctx.api.post<{ jobId: string }>(`/api/packages/components/${encodeURIComponent(c.id)}/install`);
      this.jobs.set(jobId, { jobId, packageId: `component:${c.id}`, progress: 0, total: 0, message: `Installing ${c.name}` });
      this.paintProgress(`component:${c.id}`);
    } catch (error) {
      this.ctx.toast.error(errorMessage(error));
    }
  }

  /** A component's mark: Docker's whale, a shield for the firewall, a chip for microcode. */
  private componentIconEl(c: ServerComponent, size: "tile" | "hero"): HTMLElement {
    return h(
      "div",
      { class: `pkg-icon pkg-icon-${size} is-component`, ariaHidden: true, dataset: { component: c.id } },
      iconSvg(componentIcon(c.id), size === "hero" ? 46 : 28),
    );
  }

  private renderComponentDetail(id: string): void {
    clear(this.main);
    const content = h("div", { class: "ac-content pkg-detail" }, this.crumbs());
    this.main.appendChild(content);
    if (!this.overview) {
      content.appendChild(h("div", { class: "loading-block" }, h("span", { class: "spinner" }), "Loading…"));
      return;
    }
    const c = this.overview.components?.find((candidate) => candidate.id === id);
    if (!c) {
      content.appendChild(emptyBlock("This component is not available", "Go back to the list of packages."));
      return;
    }
    const status = c.installed === "all" ? "Installed" : c.installed === "some" ? "Partly installed" : "Not installed";
    content.append(
      ...this.pageTop({
        id: `component:${c.id}`,
        name: c.name,
        icon: (size) => this.componentIconEl(c, size),
        publisher: h("span", { class: "pkg-hero-publisher" }, iconSvg("shield", 13), `${c.publisher ?? "Ubuntu"} · Server component`),
        status: { kind: c.installed === "all" ? "installed" : "available", text: status },
        actions: this.componentAction(c, "hero"),
        progress: this.componentProgress(c, "hero"),
        about: c.about,
        facts: [
          ["Version", c.version ?? "—"],
          ["Used by", c.usedBy],
          ["From", c.from ?? "Ubuntu's package archive, with apt (signed by Ubuntu)"],
          ["Installs", c.packages.length ? c.packages.join(", ") : "Everything is installed"],
          ["Updates", c.from ? "With the server's other package updates" : "With the server's other Ubuntu updates"],
          ["Who installs it", "Administrators (Terminal must be on: the install runs as root)"],
        ],
      }),
      h(
        "section",
        { class: "pkg-section" },
        h("h3", { class: "pkg-section-title" }, "Parts"),
        h(
          "ul",
          { class: "pkg-parts" },
          ...c.parts.map((part) =>
            h(
              "li",
              { class: `pkg-part is-${part.installed ? "installed" : "missing"}` },
              iconSvg(part.installed ? "check" : "plus", 14),
              h("span", {}, part.label),
              h("span", { class: "pkg-part-state" }, part.installed ? "Installed" : "To add"),
            ),
          ),
        ),
      ),
    );
  }

  /** The Docker app's page: what of Docker the server has, with Install. */
  private dockerEngineSection(engine: ServerComponent): HTMLElement {
    const state =
      engine.installed === "all"
        ? `Docker is ready${engine.version ? ` (Docker ${engine.version})` : ""}.`
        : `The Docker app needs ${engine.packages.join(", ")} on the server.`;
    const open = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Details");
    open.addEventListener("click", () => this.openAppPage(`component:${engine.id}`));
    return h(
      "section",
      { class: "pkg-section" },
      h("h3", { class: "pkg-section-title" }, "Docker on this server"),
      h("p", { class: "pkg-about" }, state, " ", open),
      this.componentAction(engine, "hero") ?? h("span"),
      this.componentProgress(engine, "hero"),
    );
  }

  /** Show the Docker setup job that Install on the Docker app started. */
  private followDockerJob(jobId: string): void {
    const packageId = `component:${DOCKER_COMPONENT}`;
    if (!this.jobs.has(jobId)) this.jobs.set(jobId, { jobId, packageId, progress: 0, total: 0, message: "Installing Docker" });
    this.ctx.toast.info("Installing Docker Engine on the server…");
    this.paintProgress(packageId);
  }

  private appIconEl(app: AppPackage, size: "tile" | "hero"): HTMLElement {
    return h("div", { class: `pkg-icon pkg-icon-${size} is-app`, ariaHidden: true }, appIconSvg(app.id, "apps", size === "hero" ? 54 : 34));
  }

  private openAppPage(id: string): void {
    this.selectedApp = id;
    this.selectedId = null;
    this.detail = null;
    this.render();
    this.main.scrollTop = 0;
  }

  private renderAppDetail(): void {
    clear(this.main);
    const content = h("div", { class: "ac-content pkg-detail" }, this.crumbs());
    this.main.appendChild(content);
    if (!this.overview) {
      content.appendChild(h("div", { class: "loading-block" }, h("span", { class: "spinner" }), "Loading…"));
      return;
    }
    const app = this.overview.apps?.find((candidate) => candidate.id === this.selectedApp);
    if (!app) {
      content.appendChild(emptyBlock("This app is not available", "Go back to the list of packages."));
      return;
    }
    const kind = app.removable ? "Optional" : "Built-in";
    const version = this.ctx.store.get().version;
    content.append(
      ...this.pageTop({
        id: app.id,
        name: app.name,
        icon: (size) => this.appIconEl(app, size),
        publisher: h("span", { class: "pkg-hero-publisher" }, iconSvg("shield", 13), `RAST · ${kind}`),
        status: { kind: app.installed ? "installed" : "available", text: app.installed ? "Installed" : "Not installed" },
        actions: this.appActions(app),
        progress: null,
        about: app.description,
        facts: [
          ["Version", version ? `RAST ${version}` : "Comes with RAST"],
          ["Kind", app.removable ? "Optional app" : "Built-in app"],
          ["Updates", "Together with RAST"],
          ["Developer", "RAST"],
          ...(app.removable ? ([["When uninstalled", uninstallKeeps(app)]] as Array<[string, string]>) : []),
        ],
      }),
    );
    if (app.id === DOCKER_APP) {
      const engine = this.overview.components?.find((c) => c.id === DOCKER_COMPONENT);
      if (engine) content.appendChild(this.dockerEngineSection(engine));
    }
  }

  private appActions(app: AppPackage): HTMLElement | null {
    const buttons: HTMLButtonElement[] = [];
    if (app.installed) {
      if (app.id !== "packages" && this.canOpen(app.id)) buttons.push(this.actionButton("Open", "primary", () => this.ctx.openApp(app.id)));
      if (app.removable && !this.readOnly) {
        const uninstall = this.actionButton("Uninstall", "secondary", () => this.setAppInstalled(app, false));
        uninstall.title = `Hide ${app.name} for everyone; its data stays`;
        buttons.push(uninstall);
      }
    } else if (!this.readOnly) {
      buttons.push(this.actionButton("Install", "primary", () => this.setAppInstalled(app, true)));
    }
    return buttons.length ? h("div", { class: "pkg-hero-actions" }, ...buttons) : null;
  }

  private async setAppInstalled(app: AppPackage, installed: boolean): Promise<void> {
    if (!installed) {
      const ok = await confirmDialog({
        title: `Uninstall ${app.name}?`,
        message: `${app.name} disappears from every desktop and menu, and its windows close for everyone. ${uninstallKeeps(app)} You can install it again at any time.`,
        confirmLabel: "Uninstall",
        danger: true,
        session: this.ctx.dialog("app-uninstall", { appId: app.id }),
      });
      if (!ok) return;
    }
    const id = encodeURIComponent(app.id);
    try {
      const res = installed
        ? await this.ctx.api.post<{ apps?: AppPackage[]; docker?: DockerSetup }>(`/api/packages/apps/${id}/install`)
        : await this.ctx.api.del<{ apps?: AppPackage[]; docker?: DockerSetup }>(`/api/packages/apps/${id}`, { confirm: app.id });
      if (this.overview && res?.apps) this.overview.apps = res.apps;
      this.ctx.toast.success(installed ? `${app.name} is installed` : `${app.name} was uninstalled`);
      // Installing the Docker app also adds Docker on the server.
      const docker = installed ? res?.docker : undefined;
      if (docker?.jobId) this.followDockerJob(docker.jobId);
      else if (docker?.error) this.ctx.toast.warning(docker.error);
      // The desktop, menus and this window follow the new permissions.
      await this.ctx.refreshUser().catch(() => undefined);
    } catch (error) {
      this.ctx.toast.error(errorMessage(error));
    }
    this.render();
    this.sync.run();
  }

  private tileAction(p: PackageView, state: TileState): HTMLElement {
    let el: HTMLElement;
    const version = state.version;
    if ((state.action === "update" || state.action === "install") && version && !this.readOnly) {
      const update = state.action === "update";
      el = this.pill(update ? "Update" : "Install", update ? "is-strong" : "is-accent", `${update ? "Update" : "Install"} ${p.name} ${version}`, () =>
        state.server ? this.changeHostCopy(p) : this.installVersion(p, version, update ? "update" : "install", state.makeDefault ?? true),
      );
    } else if (state.action === "installed" && p.appId && p.appId !== "packages" && this.canOpen(p.appId)) {
      const appId = p.appId;
      el = this.pill("Open", "is-quiet", `Open ${p.name}`, () => this.ctx.openApp(appId));
    } else {
      const label =
        state.action === "update" ? "Update available" : state.action === "installed" ? "Installed" : state.action === "unavailable" ? "Unavailable" : "Not installed";
      el = h("span", { class: "pkg-pill is-static", title: state.action === "unavailable" ? p.unavailableReason ?? "" : "" }, label);
    }
    el.dataset.actionFor = p.id;
    if (this.liveJobFor(p)) el.classList.add("hidden");
    return el;
  }

  private pill(label: string, variant: string, title: string, run: () => Promise<void> | void): HTMLButtonElement {
    const btn = h("button", { class: `pkg-pill ${variant}`, type: "button", title, ariaLabel: title }, label);
    btn.addEventListener("click", async (event) => {
      event.stopPropagation();
      btn.disabled = true;
      try {
        await run();
      } finally {
        if (btn.isConnected) btn.disabled = false;
      }
    });
    return btn;
  }

  private iconEl(p: PackageView, size: "tile" | "hero"): HTMLElement {
    const image = packageIconDataUrl(p.icon);
    if (image) {
      const imageEl = h("img", { ariaHidden: true });
      imageEl.src = image;
      imageEl.alt = "";
      imageEl.loading = "lazy";
      imageEl.decoding = "async";
      const el = h(
        "div",
        { class: `pkg-icon pkg-icon-${size} has-image`, ariaHidden: true },
        imageEl,
      );
      el.title = p.icon?.attribution ?? p.name;
      return el;
    }
    if (p.packageType === "app") {
      // Without an icon in its manifest a package has its app's (RAST AI), or
      // a neutral app glyph rather than a letter monogram.
      const appEl = h(
        "div",
        { class: `pkg-icon pkg-icon-${size} is-app`, ariaHidden: true },
        appIconSvg((p.official && p.appId) || "", "apps", size === "hero" ? 54 : 34),
      );
      return appEl;
    }
    const text = monogram(p.name, p.id);
    const el = h("div", { class: `pkg-icon pkg-icon-${size}`, ariaHidden: true, dataset: { len: String(text.length) } }, text);
    el.style.setProperty("--pkg-color", monogramColor(p.id));
    return el;
  }

  private progressEl(p: PackageView, size: "tile" | "hero" = "tile"): HTMLElement {
    const job = this.liveJobFor(p);
    const cancel = this.readOnly
      ? null
      : h(
          "button",
          { class: `btn btn-sm pkg-cancel ${size === "hero" ? "btn-secondary" : "btn-ghost btn-icon"}`, type: "button", title: "Cancel", ariaLabel: `Cancel ${p.name}` },
          iconSvg("close", 14),
          size === "hero" ? h("span", {}, "Cancel") : null,
        );
    cancel?.addEventListener("click", (event) => {
      event.stopPropagation();
      const live = this.liveJobFor(p);
      if (live) void this.cancelJob(p, live);
    });
    const host = h(
      "div",
      { class: `pkg-progress is-${size}${job ? "" : " hidden"}`, role: "status", ariaLive: "polite", dataset: { progressFor: p.id } },
      h("div", { class: "pkg-progress-row" }, h("div", { class: "progress" }, h("div", { class: "progress-bar" })), cancel),
      h("div", { class: "pkg-progress-label" }, ""),
    );
    if (job) paintBar(host, job, this.cancelling.has(job.jobId));
    return host;
  }

  private actionButton(label: string, variant: "primary" | "ghost" | "danger" | "secondary", run: () => Promise<void> | void): HTMLButtonElement {
    const btn = h("button", { class: `btn btn-sm btn-${variant}`, type: "button" }, label);
    btn.addEventListener("click", async (event) => {
      event.stopPropagation();
      btn.disabled = true;
      try {
        await run();
      } finally {
        if (btn.isConnected) btn.disabled = false;
      }
    });
    return btn;
  }

  private openDetail(id: string): void {
    this.selectedId = id;
    this.detail = null;
    this.detailError = null;
    this.openSections.clear();
    this.render();
    this.main.scrollTop = 0;
    void this.loadDetail(id).then(() => {
      if (this.selectedId === id) this.render();
    });
  }

  /** Back: from a page to the list it came from, from search results to the page. */
  private closeDetail(): void {
    if (!this.selectedId && !this.selectedApp) {
      if (this.query) this.clearSearch();
      return;
    }
    this.selectedId = null;
    this.selectedApp = null;
    this.detail = null;
    this.render();
  }

  // ---------------------------------------------------------------- details

  /** "App Center › Apps" above a page: back to the page it was opened from. */
  private crumbs(): HTMLElement {
    const home = h("button", { class: "ac-crumb", type: "button" }, "App Center");
    home.addEventListener("click", () => this.showView("home"));
    const page = h("button", { class: "ac-crumb", type: "button" }, this.query.trim() ? "Search results" : viewLabel(this.view));
    page.addEventListener("click", () => this.closeDetail());
    return h(
      "nav",
      { class: "ac-crumbs", ariaLabel: "Breadcrumb" },
      home,
      this.view === "home" && !this.query.trim() ? null : iconSvg("chevronRight", 13),
      this.view === "home" && !this.query.trim() ? null : page,
    );
  }

  /**
   * The top of every page: what it is and what to do with it, and below that
   * its pictures with what it is for and its facts beside them.
   */
  private pageTop(o: {
    id: string;
    name: string;
    icon: (size: "tile" | "hero") => HTMLElement;
    publisher: HTMLElement;
    status: { kind: string; text: string };
    notes?: Array<HTMLElement | null>;
    actions: HTMLElement | null;
    progress: HTMLElement | null;
    about: string | null;
    facts: Array<[string, Node | string]>;
  }): HTMLElement[] {
    const pictures = picturesOf(o.id);
    const at = this.shown?.id === o.id ? this.shown.at : 0;
    const choose = (next: number): void => {
      this.shown = { id: o.id, at: next };
    };
    return [
      h(
        "section",
        { class: "pkg-hero" },
        o.icon("hero"),
        h(
          "div",
          { class: "pkg-hero-body" },
          h("h2", { class: "pkg-hero-name" }, o.name),
          h("div", { class: "pkg-hero-line" }, o.publisher, h("span", { class: `pkg-hero-status is-${o.status.kind}` }, o.status.text)),
          ...(o.notes ?? []),
        ),
        o.actions,
        o.progress,
      ),
      h(
        "div",
        { class: "ac-show" },
        gallery({ name: o.name, pictures, at, icon: o.icon("hero"), onChoose: choose, onOpen: (i) => this.showPicture({ id: o.id, name: o.name, at: i }) }),
        h(
          "div",
          { class: "ac-show-side" },
          o.about ? h("p", { class: "pkg-about" }, o.about) : null,
          h("dl", { class: "ac-facts" }, ...o.facts.map(([label, value]) => h("div", { class: "ac-fact" }, h("dt", {}, label), h("dd", { title: typeof value === "string" ? value : "" }, value)))),
        ),
      ),
    ];
  }

  /** The page behind the large picture goes along. */
  private choosePicture(id: string, at: number): void {
    this.main.querySelectorAll<HTMLElement>(".ac-gallery .ac-thumb")[at]?.click();
    this.shown = { id, at };
  }

  private packageFacts(p: PackageView): Array<[string, Node | string]> {
    const size = installedSize(p);
    const newest = p.latest?.version;
    const facts: Array<[string, Node | string]> = [];
    if (isInstalled(p)) facts.push(["Installed", installedText(p)]);
    if (newest && newest !== (p.defaultVersion ?? p.installed[0]?.version)) facts.push(["Newest", newest]);
    if (size > 0) facts.push(["Size", formatBytes(size)]);
    else if (p.latest?.artifact) facts.push(["Download", formatBytes(p.latest.artifact.size)]);
    facts.push(
      ["Category", isAppPackage(p) ? "App" : toolCategoryLabel(toolCategory(p))],
      ["Developer", p.publisher.url ? externalLink(p.publisher.url, p.publisher.name) : p.publisher.name],
      ["Source", p.official ? "Official RAST catalog" : p.sourceRepo ? externalLink(`https://github.com/${p.sourceRepo}`, p.sourceRepo) : "Installed by hand"],
    );
    if (p.license) facts.push(["License", p.license]);
    if (p.homepage) facts.push(["Homepage", externalLink(p.homepage, linkLabel(p.homepage))]);
    return facts;
  }

  private renderDetail(): void {
    const scroll = this.main.scrollTop;
    clear(this.main);
    const content = h("div", { class: "ac-content pkg-detail" }, this.crumbs());
    this.main.appendChild(content);
    if (this.detailError) {
      const host = h("div", {});
      content.appendChild(host);
      renderLoadFailure(host, this.detailError, { title: "The package could not load", retry: () => this.openDetail(this.selectedId ?? "") });
      return;
    }
    const detail = this.detail;
    if (!detail) {
      content.appendChild(h("div", { class: "loading-block" }, h("span", { class: "spinner" }), "Loading package…"));
      return;
    }
    const p = detail.package;
    const sections: Array<HTMLElement | null> = [
      ...this.hero(p),
      p.appId && p.installed.length > 0 ? this.serverNotice(p.appId) : null,
      ...(p.hostService || p.hostOffer ? [this.wholeServerSection(p), this.eachAccountSection(p)] : []),
      p.hostService || p.hostOffer ? null : this.versionsSection(p),
      this.terminalSection(p),
      this.technicalSection(p),
      this.consumersSection(p),
      this.historySection(detail.jobs),
    ];
    for (const section of sections) if (section) content.appendChild(section);
    this.main.scrollTop = scroll;
  }

  private hero(p: PackageView): HTMLElement[] {
    const beside = worksWithNote(p, this.overview?.packages ?? []);
    const pending = updateSummary(p);
    const publisher = p.official
      ? h("div", { class: "pkg-hero-publisher", title: p.verification.detail }, iconSvg("shield", 13), `${p.publisher.name} · Official`)
      : p.source === "local"
        ? h("div", { class: "pkg-hero-publisher", title: "Packaged locally in Web Apps" }, iconSvg("package", 13), `${p.publisher.name} · Custom App`)
        : h("div", { class: "pkg-hero-publisher", title: p.verification.detail }, iconSvg("github", 13), `${p.sourceRepo ?? p.publisher.name} · Third-party`);
    return this.pageTop({
      id: p.id,
      name: p.name,
      icon: (size) => this.iconEl(p, size),
      publisher,
      status: statusLine(p),
      notes: [
        beside ? h("div", { class: "pkg-hero-note" }, iconSvg("info", 13), beside) : null,
        pending.kind === "detected" ? h("div", { class: "pkg-hero-note" }, iconSvg("clock", 13), pending.text) : null,
        p.unavailableReason && p.installed.length === 0 ? h("div", { class: "pkg-hero-note is-warn" }, p.unavailableReason) : null,
      ],
      actions: this.heroActions(p),
      progress: this.progressEl(p, "hero"),
      about: p.description || null,
      facts: this.packageFacts(p),
    });
  }

  /** One main button (Update, Install or Up to date) and a menu for the rest. */
  private heroActions(p: PackageView): HTMLElement | null {
    const openableAppId = p.installed.length > 0 && p.appId && p.appId !== "packages" && this.canOpen(p.appId) ? p.appId : null;
    const openBtn = openableAppId ? this.actionButton("Open", "primary", () => this.ctx.openApp(openableAppId)) : null;
    if (this.readOnly) {
      return openBtn ? h("div", { class: "pkg-hero-actions" }, openBtn) : null;
    }
    const state = tileState(p);
    const version = state.version;
    let primary: HTMLButtonElement;
    if ((state.action === "update" || state.action === "install") && version) {
      const update = state.action === "update";
      primary = this.actionButton(update ? `Update to ${version}` : `Install ${version}`, "primary", () =>
        state.server ? this.changeHostCopy(p) : this.installVersion(p, version, update ? "update" : "install", state.makeDefault ?? true),
      );
    } else if (openBtn) {
      primary = openBtn;
    } else {
      primary = h("button", { class: "btn btn-sm btn-secondary", type: "button", disabled: true }, state.action === "installed" ? "Up to date" : "Unavailable");
    }
    const items = this.menuItems(p);
    const group = h("div", { class: "pkg-split-btn" }, primary);
    if (items.length) {
      const caret = h(
        "button",
        { class: `btn btn-sm ${primary.disabled ? "btn-secondary" : "btn-primary"} btn-icon pkg-caret`, type: "button", title: "More actions", ariaLabel: "More actions" },
        iconSvg("chevronDown", 14),
      );
      caret.addEventListener("click", () => {
        const rect = caret.getBoundingClientRect();
        contextMenu(rect.left, rect.bottom + 4, items, { ariaLabel: `${p.name} actions` });
      });
      group.appendChild(caret);
    }
    // When an update is ready, keep Open beside Update so the installed app stays one click away.
    const extraOpen = openBtn && primary !== openBtn ? this.actionButton("Open", "secondary", () => this.ctx.openApp(openableAppId!)) : null;
    // With a copy for the whole server, the app for each account has its own section.
    const uninstall =
      p.installed.length > 0 && !p.hostService && !p.hostOffer
        ? this.actionButton("Uninstall", "secondary", () => this.uninstall(p))
        : null;
    if (uninstall) uninstall.title = `Remove every ${p.name} version installed by App Center`;
    const actions = h("div", { class: "pkg-hero-actions", dataset: { actionFor: p.id } }, group, extraOpen, uninstall);
    if (this.liveJobFor(p)) actions.classList.add("hidden");
    return actions;
  }

  private menuItems(p: PackageView): ContextMenuEntry[] {
    const items: ContextMenuEntry[] = [];
    if (p.official && p.versions.length > 0 && !p.hostService && !p.hostOffer) {
      items.push({ label: "Install another version…", icon: "download", onClick: () => this.shareVersions(p) });
    }
    if (!p.official) {
      items.push({ label: "Install a newer release…", icon: "github", onClick: () => this.openImport() });
    }
    if (p.system && p.defaultVersion && p.system.onPath) {
      items.push({ label: `Use the system version (${p.system.version ?? p.system.command})`, icon: "restore", onClick: () => void this.useSystem(p) });
    }
    if (p.homepage) {
      const url = p.homepage;
      if (items.length) items.push("separator");
      items.push({ label: `Open ${linkLabel(url)}`, icon: "external", onClick: () => window.open(url, "_blank", "noopener,noreferrer") });
    }
    return items;
  }

  /** Which version runs where commands are typed. */
  private terminalSection(p: PackageView): HTMLElement | null {
    const items: Array<[string, Node | string]> = [];
    if (!isAppPackage(p) || p.terminal) {
      items.push(["In the terminal", this.terminalText(p)]);
    }
    const everywhere = systemWideText(p, this.overview?.shell?.system);
    if (everywhere) {
      items.push([
        "sudo and services",
        h("span", {}, everywhere.text, everywhere.sub ? h("span", { class: "pkg-info-sub" }, everywhere.sub) : null),
      ]);
    }
    if (!items.length) return null;
    return h(
      "section",
      { class: "pkg-section" },
      h("h3", { class: "pkg-section-title" }, "On the command line"),
      h("dl", { class: "pkg-info" }, ...items.map(([k, v]) => h("div", { class: "pkg-info-item" }, h("dt", {}, k), h("dd", {}, v)))),
    );
  }

  private terminalText(p: PackageView): HTMLElement {
    const t = p.terminal;
    const shell = this.overview?.shell;
    const offPath = p.defaultVersion && shell && !shell.active;
    const note = offPath
      ? h(
          "span",
          { class: "pkg-info-sub", title: shell.enabled ? `Run ${shell.syncCommand}` : "packages_shell_path = false" },
          "App Center versions are not on the terminal PATH",
        )
      : null;
    if (!t) return h("span", {}, "—", note);
    return h(
      "span",
      { title: t.path },
      h("code", {}, t.command),
      ` runs ${t.version ?? "an unknown version"}`,
      t.source === "system" ? " (system)" : "",
      note,
    );
  }

  private versionsSection(p: PackageView): HTMLElement {
    const section = h("section", { class: "pkg-section" }, h("h3", { class: "pkg-section-title" }, "Versions on this server"));
    const rows: HTMLElement[] = [];
    if (p.system) rows.push(this.systemRow(p));
    for (const v of p.installed) rows.push(this.installedRow(p, v));
    if (rows.length) section.appendChild(h("div", { class: "pkg-vlist" }, ...rows));
    else section.appendChild(h("p", { class: "pkg-empty-line" }, "No version is installed."));
    if (!this.readOnly && p.official && p.versions.length > 0) {
      const another = h("button", { class: "btn btn-ghost btn-sm pkg-another", type: "button" }, iconSvg("plus", 14), "Install another version");
      another.addEventListener("click", () => this.shareVersions(p));
      section.appendChild(another);
    }
    return section;
  }

  private systemRow(p: PackageView): HTMLElement {
    const s = p.system!;
    // The system copy is the default only while App Center has none.
    const isDefault = !p.defaultVersion;
    const actions = h("div", { class: "pkg-row-actions" });
    if (!this.readOnly && p.defaultVersion && s.onPath) {
      const use = this.actionButton("Make default", "ghost", () => this.useSystem(p));
      use.title = "Terminals run the system version again";
      actions.appendChild(use);
    }
    return h(
      "div",
      { class: "pkg-vrow" },
      h("span", { class: "pkg-vrow-version" }, s.version ?? "Unknown"),
      h(
        "span",
        { class: "pkg-vrow-info", title: s.path },
        h("span", { class: "badge" }, "System"),
        isDefault ? h("span", { class: "badge info" }, "Default") : null,
        h("span", { class: "pkg-vrow-meta" }, systemSourceLabel(s)),
      ),
      actions,
    );
  }

  /**
   * The service for the whole server, from its own package sources: what runs,
   * and the one button that installs or updates it for every account and root.
   */
  private wholeServerSection(p: PackageView): HTMLElement {
    const s = p.hostService;
    const name = s?.name ?? p.hostOffer!.name;
    const admin = this.ctx.store.isAdmin();
    const busy = Boolean(this.liveJobFor(p)?.host);
    const actions = h("div", { class: "pkg-row-actions" });
    const update = hostUpdate(p);
    if (admin && !this.readOnly && !busy) {
      if (update) actions.appendChild(this.actionButton(`Update to ${update.to}`, "primary", () => this.changeHostCopy(p)));
      else if (!s && p.hostOffer) actions.appendChild(this.actionButton(`Install ${p.hostOffer.version}`, "primary", () => this.changeHostCopy(p)));
    }
    const row = h(
      "div",
      { class: "pkg-vrow" },
      h("span", { class: "pkg-vrow-version" }, s ? s.version ?? "Unknown" : "Not installed"),
      h(
        "span",
        { class: "pkg-vrow-info", title: s?.path ?? "" },
        s ? h("span", { class: `badge${s.running ? " ok" : " warn"}` }, s.running ? "Running" : "Stopped") : null,
        update ? h("span", { class: "badge info" }, `${update.to} available`) : null,
        h("span", { class: "pkg-vrow-meta" }, s ? hostServiceDetails(s) : `${p.hostOffer!.package} ${p.hostOffer!.version} from the server's package sources`),
      ),
      actions,
    );
    const coming = hostComing(p);
    const result = p.hostResult;
    return h(
      "section",
      { class: "pkg-section", dataset: { section: "whole-server" } },
      h("h3", { class: "pkg-section-title" }, "For the whole server"),
      h("p", { class: "pkg-section-note" }, `One ${name} for every account, website and service here, root included.`),
      h("div", { class: "pkg-vlist" }, row),
      coming ? h("p", { class: "pkg-section-note" }, `${name} ${coming} is out. It comes here as soon as the server's package sources have it.`) : null,
      result && !busy
        ? h(
            "p",
            { class: `pkg-host-result${result.ok ? "" : " is-error"}`, role: result.ok ? undefined : "alert" },
            iconSvg(result.ok ? "check" : "warning", 14),
            h("span", {}, result.message, h("span", { class: "pkg-vrow-meta" }, ` ${relativeTime(result.at)}`)),
          )
        : null,
      !admin && (update || !s) ? h("p", { class: "pkg-section-note" }, `An administrator ${s ? "updates" : "installs"} it.`) : null,
    );
  }

  /** The same service as an app: a server of its own for each account. */
  private eachAccountSection(p: PackageView): HTMLElement {
    const next = p.official ? suggestedVersion(p) : null;
    const update = p.updates[0];
    const busy = Boolean(this.liveJobFor(p));
    const section = h(
      "section",
      { class: "pkg-section", dataset: { section: "each-account" } },
      h("h3", { class: "pkg-section-title" }, "For each account"),
      h(
        "p",
        { class: "pkg-section-note" },
        `The ${p.name} app gives an account a ${p.name} of its own, to try things in without touching the server's. Each one has its own databases and runs only while it is switched on.`,
      ),
    );
    const rows = p.installed.map((v) => this.installedRow(p, v));
    if (rows.length) section.appendChild(h("div", { class: "pkg-vlist" }, ...rows));
    if (this.readOnly) return section;
    const actions = h("div", { class: "pkg-section-actions" });
    const open = p.installed.length > 0 && p.appId && this.canOpen(p.appId) ? p.appId : null;
    if (update) actions.appendChild(this.actionButton(`Update to ${update.to}`, "secondary", () => this.installVersion(p, update.to, "update", update.replacesDefault)));
    else if (!rows.length && next) actions.appendChild(this.actionButton(`Install the app (${next.version})`, "secondary", () => this.installVersion(p, next.version, "install", true)));
    if (open) actions.appendChild(this.actionButton("Open", "secondary", () => this.ctx.openApp(open)));
    if (rows.length) actions.appendChild(this.actionButton("Uninstall", "ghost", () => this.uninstall(p)));
    if (!rows.length && !next) section.appendChild(h("p", { class: "pkg-section-note" }, p.unavailableReason ?? "The catalog has no version of it yet."));
    if (actions.childElementCount > 0 && !busy) section.appendChild(actions);
    return section;
  }

  private installedRow(p: PackageView, v: InstalledView): HTMLElement {
    const actions = h("div", { class: "pkg-row-actions" });
    if (!this.readOnly) {
      if (!v.isDefault) actions.appendChild(this.actionButton("Make default", "ghost", () => this.makeDefault(p, v.version)));
      // The server refuses pinned versions, and the default while others are installed.
      if (v.pinnedBy.length === 0 && (!v.isDefault || p.installed.length === 1)) {
        actions.appendChild(this.actionButton("Remove", "ghost", () => this.remove(p, v)));
      }
    }
    return h(
      "div",
      { class: "pkg-vrow" },
      h("span", { class: "pkg-vrow-version" }, v.version, v.revision > 1 ? h("span", { class: "pkg-vrow-meta" }, ` rev ${v.revision}`) : null),
      h(
        "span",
        { class: "pkg-vrow-info", title: v.path },
        v.isDefault ? h("span", { class: "badge info" }, "Default") : null,
        v.status !== "ok" ? h("span", { class: "badge error", title: "The files were removed outside RAST" }, "Files missing") : null,
        v.pinnedBy.length ? h("span", { class: "badge warn", title: `Pinned by ${v.pinnedBy.join(", ")}` }, "Pinned") : null,
        h("span", { class: "pkg-vrow-meta", title: formatDateTime(v.installedAt) }, `${formatBytes(v.sizeBytes)} · installed ${relativeTime(v.installedAt)}`),
      ),
      actions,
    );
  }

  /** A folded section that stays open across live refreshes. */
  private fold(key: string, title: string, count: number | null, ...body: Array<Node | null>): HTMLElement {
    const el = h(
      "details",
      { class: "pkg-more" },
      h("summary", {}, title, count != null ? h("span", { class: "pkg-summary-count" }, ` ${count}`) : null),
      h("div", { class: "pkg-more-body" }, ...body),
    );
    el.open = this.openSections.has(key);
    el.addEventListener("toggle", () => {
      if (el.open) this.openSections.add(key);
      else this.openSections.delete(key);
    });
    return el;
  }

  private technicalSection(p: PackageView): HTMLElement {
    const blocks: Array<HTMLElement | null> = [];
    blocks.push(
      techBlock("Verification", h("div", {}, h("strong", {}, p.verification.label)), h("div", { class: "small muted" }, p.verification.detail)),
    );
    if (p.defaultVersion && p.defaultExecutables.length) {
      blocks.push(
        techBlock(
          `Stable paths (follow the default, ${p.defaultVersion})`,
          h("div", { class: "pkg-paths" }, ...p.defaultExecutables.map((e) => pathRow(e, this.ctx))),
        ),
      );
    }
    for (const v of p.installed) {
      const bundled = v.bundled.map((b) => `${b.name} ${b.version}`).join(", ");
      blocks.push(
        techBlock(
          `${p.name} ${v.version}`,
          h("div", { class: "pkg-paths" }, h("div", { class: "pkg-path-root mono small", title: v.path }, v.path), ...v.executables.map((e) => pathRow(e, this.ctx))),
          h(
            "div",
            { class: "pkg-meta small muted" },
            `${v.target} · installed ${formatDateTime(v.installedAt)} by ${v.installedBy}`,
            bundled ? ` · bundled ${bundled}` : "",
            v.releaseTag ? ` · release ${v.releaseTag}` : "",
            v.pinnedBy.length ? ` · pinned by ${v.pinnedBy.join(", ")}` : "",
          ),
          v.checkOutput ? h("pre", { class: "code pkg-check-output" }, v.checkOutput) : null,
        ),
      );
    }
    const s = p.system;
    if (s) {
      blocks.push(
        techBlock(
          `System ${p.name} ${s.version ?? ""}`.trim(),
          h(
            "div",
            { class: "pkg-paths" },
            pathRow({ name: s.command, path: s.path }, this.ctx),
            s.realPath !== s.path ? h("div", { class: "pkg-path-root mono small", title: s.realPath }, `→ ${s.realPath}`) : null,
          ),
          h(
            "div",
            { class: "pkg-meta small muted" },
            `${systemSourceLabel(s)} · `,
            s.version ? `version read by running ${s.versionCommand}` : `the version could not be read (${s.versionCommand})`,
            s.onPath ? "" : " · not on the system PATH",
            s.detectedAt ? ` · checked ${relativeTime(s.detectedAt)}` : "",
          ),
          h("pre", { class: "code pkg-check-output" }, s.output),
          h("p", { class: "small muted" }, "Installed outside App Center: RAST never changes or removes it. Updates install next to it."),
        ),
      );
    }
    const own = p.hostService;
    if (own) {
      blocks.push(
        techBlock(
          `The server's own ${hostServiceName(own)}`,
          h("div", { class: "pkg-paths" }, pathRow({ name: own.name, path: own.path }, this.ctx)),
          h("div", { class: "pkg-meta small muted" }, hostServiceDetails(own), own.detectedAt ? ` · checked ${relativeTime(own.detectedAt)}` : ""),
          h("p", { class: "small muted" }, "From the server's own package sources, for the whole server. RAST never removes it."),
        ),
      );
    }
    for (const d of p.detected) {
      blocks.push(
        techBlock(
          d.source === "github" ? `New release ${d.version}` : `Upstream ${d.version} (${stateLabel(d.state)})`,
          h("div", { class: "small muted" }, d.detail, d.detectedAt ? ` Detected ${d.detectedAt.replace("T", " ").replace("Z", " UTC")}.` : ""),
          d.releaseUrl ? externalLink(d.releaseUrl, "View release") : null,
        ),
      );
    }
    if (p.unsupported.length) {
      blocks.push(
        techBlock(
          `${p.unsupported.length} catalog version${p.unsupported.length === 1 ? "" : "s"} this RAST cannot use`,
          h("ul", { class: "pkg-unsupported" }, ...p.unsupported.map((u) => h("li", {}, h("strong", {}, u.version), ` — ${u.reason}`))),
        ),
      );
    }
    return this.fold("technical", "Paths and verification", null, ...blocks);
  }

  private consumersSection(p: PackageView): HTMLElement | null {
    if (isAppPackage(p) && p.consumers.length === 0) return null;
    if (p.installed.length === 0 && p.consumers.length === 0) return null;
    const body: Array<HTMLElement | null> = [
      h("p", { class: "small muted" }, "Record what uses this runtime. A consumer that follows the default moves with it; a pinned one keeps its version and protects it from removal."),
    ];
    if (p.consumers.length) {
      const list = h("div", { class: "pkg-consumers" });
      for (const c of p.consumers) list.appendChild(this.consumerRow(p, c));
      body.push(list);
    }
    if (!this.readOnly && p.installed.length > 0) {
      const add = this.actionButton("Add consumer", "ghost", () => this.editConsumer(p, null));
      body.push(h("div", {}, add));
    }
    return this.fold("consumers", "Consumers", p.consumers.length, ...body);
  }

  private consumerRow(p: PackageView, c: ConsumerView): HTMLElement {
    const actions = h("div", { class: "pkg-row-actions" });
    if (!this.readOnly) {
      actions.append(
        this.actionButton("Edit", "ghost", () => this.editConsumer(p, c)),
        this.actionButton("Delete", "ghost", () => this.deleteConsumer(c)),
      );
    }
    return h(
      "div",
      { class: "pkg-consumer" },
      h(
        "div",
        { class: "pkg-installed-head" },
        h("strong", {}, c.name),
        c.followsDefault
          ? h("span", { class: "badge info" }, `Follows default · ${c.effectiveVersion ?? "—"}`)
          : h("span", { class: "badge warn" }, `Pinned · ${c.version}`),
        h("div", { class: "grow" }),
        actions,
      ),
      c.description ? h("div", { class: "small muted" }, c.description) : null,
      h("div", { class: "pkg-paths" }, ...c.executables.map((e) => pathRow(e, this.ctx))),
    );
  }

  private historySection(jobs: JobHistory[]): HTMLElement {
    if (jobs.length === 0) return this.fold("history", "Activity", 0, h("p", { class: "small muted" }, "No install or update jobs yet."));
    const table = h(
      "table",
      { class: "table pkg-history" },
      h("thead", {}, h("tr", {}, h("th", {}, "Job"), h("th", {}, "Status"), h("th", {}, "By"), h("th", {}, "Started"), h("th", {}, "Detail"))),
    );
    const body = h("tbody", {});
    for (const j of jobs) {
      const kind = j.status === "done" ? "ok" : j.status === "failed" ? "error" : j.status === "cancelled" ? "warn" : "info";
      body.appendChild(
        h(
          "tr",
          {},
          h("td", {}, jobActionLabel(j)),
          h("td", {}, h("span", { class: `badge ${kind}` }, j.status)),
          h("td", {}, j.username),
          h("td", { title: formatDateTime(j.createdAt) }, relativeTime(j.createdAt)),
          h("td", { class: "pkg-history-detail" }, j.error ?? j.message ?? ""),
        ),
      );
    }
    table.appendChild(body);
    return this.fold("history", "Activity", jobs.length, h("div", { class: "pkg-table-wrap" }, table));
  }

  // ---------------------------------------------------------------- dialogs

  private shareSettings: () => void = () => undefined;
  private shareVersions: (p: PackageView) => void = () => undefined;

  private openVersionDialog(p: PackageView): void {
    if (p.versions.length === 0) return;
    const select = h("select", { class: "select pkg-version-select", ariaLabel: "Version" });
    const remembered = this.pickerVersion.get(p.id);
    const fallback = suggestedVersion(p)?.version ?? p.versions[0]?.version ?? "";
    const chosen = p.versions.some((v) => v.version === remembered) ? remembered! : fallback;
    for (const group of groupByChannel(p.versions)) {
      const og = document.createElement("optgroup");
      og.label = group.label;
      for (const v of group.versions) og.appendChild(h("option", { value: v.version, selected: v.version === chosen }, versionOptionLabel(v)));
      select.appendChild(og);
    }
    const makeDefault = h("input", { type: "checkbox", class: "checkbox-input" });
    makeDefault.checked = this.pickerDefault.get(p.id) ?? !p.defaultVersion;
    makeDefault.addEventListener("change", () => this.pickerDefault.set(p.id, makeDefault.checked));
    const info = h("div", { class: "pkg-version-info" });
    const installBtn = h("button", { class: "btn btn-primary", type: "button" }, "Install");
    let close: () => void = () => undefined;
    installBtn.addEventListener("click", () => {
      const v = p.versions.find((x) => x.version === select.value);
      if (!v) return;
      close();
      // The server labels the job (install, update or reinstall) by what it does.
      void this.installVersion(p, v.version, "install", makeDefault.checked);
    });
    const paint = () => {
      this.pickerVersion.set(p.id, select.value);
      const v = p.versions.find((x) => x.version === select.value);
      clear(info);
      if (!v) return;
      info.appendChild(versionInfo(v));
      const installed = v.installedRevision != null && v.installedRevision >= v.revision;
      installBtn.disabled = !v.compatible || installed || this.liveJobFor(p) !== null;
      installBtn.textContent = installed ? "Installed" : v.installedRevision != null ? `Reinstall ${v.version} (rev ${v.revision})` : `Install ${v.version}`;
    };
    select.addEventListener("change", paint);
    paint();
    const defaultLabel = p.defaultVersion
      ? `Make it the default (now ${p.defaultVersion})`
      : p.system
        ? `Make it the default (terminals now run the system ${p.system.version ?? p.system.command})`
        : "Make it the default";
    const body = h(
      "div",
      { class: "col pkg-version-dialog" },
      h("label", { class: "field" }, h("span", { class: "field-label" }, "Version"), select),
      h("label", { class: "check pkg-default-check" }, makeDefault, h("span", {}, defaultLabel)),
      h("div", { class: "pkg-dialog-actions" }, installBtn),
      info,
    );
    close = modal({
      within: this.ctx.root,
      title: `Install ${p.name}`,
      body,
      wide: true,
      actions: [{ label: "Close", variant: "ghost", onClick: (done) => done() }],
    });
  }

  private openSettings(): void {
    const overview = this.overview;
    if (!overview) return;
    const c = overview.catalog;
    const host = overview.host;
    const shell = overview.shell;
    const badge = c.sequence == null
      ? h("span", { class: "badge error" }, "Not verified")
      : c.expired
        ? h("span", { class: "badge error" }, "Expired")
        : c.stale
          ? h("span", { class: "badge warn" }, "Not checked recently")
          : h("span", { class: "badge ok" }, "Verified");
    const catalogRows: Array<[string, Node | string]> = [
      ["Source", c.official ? "Official RAST catalog" : c.name || c.url],
      ["Signing key", c.keyId ? `${c.keyId}${c.officialKey ? " (official)" : ""}` : "—"],
      ["Sequence", c.sequence != null ? `${c.sequence}${c.generatedAt ? ` · generated ${c.generatedAt.replace("T", " ").replace("Z", " UTC")}` : ""}` : "—"],
      ["Last verified", c.checkedAt ? `${relativeTime(c.checkedAt)} (${formatDateTime(c.checkedAt)})` : "Never"],
      [
        "Automatic checks",
        c.intervalMinutes > 0
          ? `Every ${formatInterval(c.intervalMinutes)}${c.nextCheckAt ? ` · next ${formatDateTime(c.nextCheckAt)}` : ""}`
          : "Off",
      ],
    ];
    if (c.lastError) catalogRows.push(["Last error", h("span", { class: "pkg-error-text" }, c.lastError)]);
    let close: () => void = () => undefined;
    const check = h("button", { class: "btn btn-secondary btn-sm", type: "button" }, iconSvg("refresh", 14), "Check for updates");
    check.disabled = this.checking || this.readOnly;
    check.addEventListener("click", () => {
      close();
      void this.checkNow();
    });
    const terminal = !shell
      ? "—"
      : shell.active
        ? h("span", {}, "On: login shells run the App Center defaults first", h("span", { class: "pkg-settings-sub mono" }, shell.profile))
        : !shell.enabled
          ? h("span", {}, "Off (packages_shell_path = false)")
          : h("span", {}, "Not set up yet. Run this once as root:", commandLine(shell.syncCommand, this.ctx));
    const links = shell?.system;
    const everywhere = !links
      ? "—"
      : !links.enabled
        ? h("span", {}, "Off: only login shells use App Center versions", h("span", { class: "pkg-settings-sub mono" }, "packages_system_wide = false"))
        : !links.watcher
          ? h("span", {}, "Not set up yet. Run this once as root:", commandLine(shell.syncCommand, this.ctx))
          : h(
              "span",
              {},
              links.linked.length ? `On: ${links.linked.join(", ")}` : "On: nothing linked yet",
              h("span", { class: "pkg-settings-sub mono" }, links.directory),
              links.displaced.length ? h("span", { class: "pkg-settings-sub" }, `Moved aside: ${links.displaced.join(", ")}`) : null,
            );
    const body = h(
      "div",
      { class: "pkg-settings" },
      h(
        "section",
        { class: "pkg-settings-section" },
        h("h3", { class: "pkg-settings-title" }, "Catalog", badge),
        kvList(catalogRows),
        this.readOnly ? null : h("div", {}, check),
      ),
      h(
        "section",
        { class: "pkg-settings-section" },
        h("h3", { class: "pkg-settings-title" }, "This server"),
        kvList([
          ["Platform", host.target],
          ["C library", host.libc === "glibc" ? `glibc ${host.glibcVersion ?? "?"}` : host.libc],
          ["RAST", host.rastVersion],
          ["Terminal PATH", terminal],
          ["sudo and services", everywhere],
        ]),
      ),
    );
    close = modal({ within: this.ctx.root, title: "App Center settings", body, actions: [{ label: "Close", variant: "ghost", onClick: (done) => done() }] });
  }

  // ---------------------------------------------------------------- actions

  private async checkNow(): Promise<void> {
    if (this.checking) return;
    this.checking = true;
    this.renderChrome();
    try {
      const res = await this.ctx.api.post<{ catalog: CatalogStatus }>("/api/packages/check");
      if (res.catalog.lastError) {
        this.ctx.toast.error(`Catalog check failed: ${res.catalog.lastError}`);
      } else {
        this.ctx.toast.success(`Catalog verified (sequence ${res.catalog.sequence ?? "?"})`);
      }
    } catch (error) {
      this.ctx.toast.error(`Catalog check failed: ${errorMessage(error)}`);
    } finally {
      this.checking = false;
      await this.reload();
    }
  }

  private async installVersion(p: PackageView, version: string, action: "install" | "update", makeDefault: boolean): Promise<void> {
    const path = action === "update" ? "update" : "install";
    let jobId = "";
    try {
      const res = await this.ctx.api.post<{ jobId: string }>(`/api/packages/${encodeURIComponent(p.id)}/${path}`, { version, makeDefault });
      jobId = res.jobId;
    } catch (error) {
      this.ctx.toast.error(`Cannot ${action} ${p.name} ${version}: ${errorMessage(error)}`);
      return;
    }
    this.busy.add(jobId);
    this.jobs.set(jobId, { jobId, packageId: p.id, progress: 0, total: 0, message: `Queued: ${action === "update" ? "update to" : "install"} ${version}` });
    this.paintProgress(p.id);
    this.ctx.toast.info(`${action === "update" ? "Updating" : "Installing"} ${p.name} ${version}…`);
    const outcome = await watchJob(this.ctx, this.lc, jobId, (u) => {
      const live = this.jobs.get(jobId);
      if (live) {
        live.progress = u.progress;
        live.total = u.total;
        if (u.message) live.message = u.message;
        this.paintProgress(p.id);
      }
    });
    this.busy.delete(jobId);
    this.jobs.delete(jobId);
    const askedToCancel = this.cancelling.delete(jobId);
    if (this.disposed) return;
    if (outcome.status === "done") {
      this.ctx.toast.success(
        `${askedToCancel ? "Too late to cancel: " : ""}${p.name} ${version} installed and verified${makeDefault ? " — now the default" : ""}`,
      );
    } else if (outcome.status === "failed") {
      this.ctx.toast.error(`${p.name} ${version} was not installed: ${outcome.error ?? "unknown error"}. Installed versions are unchanged.`);
    } else if (askedToCancel) {
      this.ctx.toast.info(`${p.name} ${version} cancelled. Nothing was changed.`);
    }
    this.sync.run();
  }

  /** Install the server's own copy, or update it (after saving its databases). */
  private async changeHostCopy(p: PackageView): Promise<void> {
    const s = p.hostService;
    const update = hostUpdate(p);
    if (this.liveJobFor(p) || (s ? !update : !p.hostOffer)) return;
    const name = s?.name ?? p.hostOffer!.name;
    const ok = await confirmDialog({
      title: s ? `Update ${name} to ${update!.to}?` : `Install ${name} for the whole server?`,
      message: s ? hostUpdateText(s) : hostInstallText(p.hostOffer!),
      confirmLabel: s ? "Back up and update" : "Install",
      session: this.ctx.dialog("host-copy", { packageId: p.id }),
    });
    if (!ok) return;
    try {
      const { jobId } = await this.ctx.api.post<{ jobId: string }>(`/api/packages/services/${encodeURIComponent(p.id)}/${s ? "update" : "install"}`);
      this.jobs.set(jobId, { jobId, packageId: p.id, progress: 0, total: 0, message: s ? `Updating ${name}` : `Installing ${name}`, host: true });
      this.render();
    } catch (error) {
      this.ctx.toast.error(errorMessage(error));
    }
  }

  private async cancelJob(p: PackageView, job: LiveJob): Promise<void> {
    if (!job.jobId || this.cancelling.has(job.jobId)) return;
    this.cancelling.add(job.jobId);
    this.paintProgress(p.id);
    try {
      const res = await this.ctx.api.post<{ cancelRequested: boolean }>(`/api/jobs/${encodeURIComponent(job.jobId)}/cancel`);
      if (!res.cancelRequested) {
        this.cancelling.delete(job.jobId);
        this.ctx.toast.info(`${p.name}: the job already finished.`);
        this.sync.run();
      }
    } catch (error) {
      this.cancelling.delete(job.jobId);
      this.paintProgress(p.id);
      this.ctx.toast.error(`Cannot cancel: ${errorMessage(error)}`);
    }
  }

  private reportCancel(kind: string, packageId: string | null): void {
    const name = this.overview?.packages.find((x) => x.id === packageId)?.name ?? "The package";
    if (kind === "job.cancelled") this.ctx.toast.info(`${name}: cancelled. Nothing was changed.`);
    else if (kind === "job.done") this.ctx.toast.info(`${name}: too late to cancel, the install finished.`);
  }

  private async uninstall(p: PackageView): Promise<void> {
    const versions = p.installed.map((v) => v.version).join(", ");
    const size = p.installed.reduce((sum, v) => sum + v.sizeBytes, 0);
    const s = p.system;
    const after = s
      ? `The system ${p.name} ${s.version ?? ""} (${systemSourceLabel({ ...s, displaced: false })}) is used again.`.replace(/ +\(/, " (")
      : `${p.name} will no longer be available on this server.`;
    const ok = await confirmDialog({
      title: `Uninstall ${p.name}?`,
      message: `This removes ${versions} (${formatBytes(size)}) and its commands from App Center. ${after} You can install it again later.`,
      confirmLabel: "Uninstall",
      danger: true,
      requireTyped: p.id,
      session: this.ctx.dialog("package-uninstall", { packageId: p.id }),
    });
    if (!ok) return;
    try {
      await this.ctx.api.del(`/api/packages/${encodeURIComponent(p.id)}`, { confirm: p.id });
      this.ctx.toast.success(`${p.name} uninstalled`);
      // An imported package is gone entirely; an official one can be installed again.
      if (!p.official && this.selectedId === p.id) {
        this.selectedId = null;
        this.detail = null;
        this.render();
      }
    } catch (error) {
      this.ctx.toast.error(errorMessage(error));
    }
    this.sync.run();
  }

  private async makeDefault(p: PackageView, version: string): Promise<void> {
    const ok = await confirmDialog({
      title: `Make ${p.name} ${version} the default?`,
      message: `Terminals and the stable paths under runtimes/${p.id}/current switch to ${version}. Consumers that follow the default switch too; pinned consumers keep their versions.${p.defaultVersion ? ` ${p.defaultVersion} stays installed.` : ""}`,
      confirmLabel: "Make default",
      session: this.ctx.dialog("package-default", { packageId: p.id, version }),
    });
    if (!ok) return;
    try {
      const res = await this.ctx.api.put<{ activation?: { conflicts?: string[] } }>(`/api/packages/${encodeURIComponent(p.id)}/default`, { version });
      const conflicts = res.activation?.conflicts ?? [];
      this.ctx.toast.success(`${p.name} ${version} is now the default`);
      if (conflicts.length) {
        this.ctx.toast.warning(`Shims not created for ${conflicts.join(", ")} (owned by another package).`);
      }
    } catch (error) {
      this.ctx.toast.error(errorMessage(error));
    }
    this.sync.run();
  }

  private async useSystem(p: PackageView): Promise<void> {
    const s = p.system;
    if (!s) return;
    const ok = await confirmDialog({
      title: `Use the system ${p.name} ${s.version ?? ""}?`.replace(/ \?$/, "?"),
      message: `Terminals run ${s.path} again. ${p.defaultVersion ?? "The installed version"} stays installed and can be made the default again.`,
      confirmLabel: "Use the system version",
      session: this.ctx.dialog("package-system", { packageId: p.id }),
    });
    if (!ok) return;
    try {
      await this.ctx.api.put(`/api/packages/${encodeURIComponent(p.id)}/default`, { system: true });
      this.ctx.toast.success(`Terminals use the system ${p.name} again`);
    } catch (error) {
      this.ctx.toast.error(errorMessage(error));
    }
    this.sync.run();
  }

  private async remove(p: PackageView, v: InstalledView): Promise<void> {
    const ok = await confirmDialog({
      title: `Remove ${p.name} ${v.version}?`,
      message: `This deletes ${v.path}. Pinned or default versions cannot be removed. This cannot be undone, but you can install the version again.`,
      confirmLabel: "Remove",
      danger: true,
      requireTyped: v.version,
      session: this.ctx.dialog("package-remove", { packageId: p.id, version: v.version }),
    });
    if (!ok) return;
    try {
      await this.ctx.api.del(`/api/packages/${encodeURIComponent(p.id)}/versions/${encodeURIComponent(v.version)}`, { confirm: v.version });
      this.ctx.toast.success(`${p.name} ${v.version} removed`);
    } catch (error) {
      this.ctx.toast.error(errorMessage(error));
    }
    this.sync.run();
  }

  private editConsumer(p: PackageView, existing: ConsumerView | null): Promise<void> {
    return new Promise((resolve) => {
      const name = h("input", { class: "input", type: "text", value: existing?.name ?? "", placeholder: "e.g. billing-worker", dataset: { autofocus: "true" } });
      const description = h("input", { class: "input", type: "text", value: existing?.description ?? "", placeholder: "Optional" });
      const version = h("select", { class: "select" });
      version.appendChild(h("option", { value: "", selected: !existing || existing.followsDefault }, `Follow the default${p.defaultVersion ? ` (${p.defaultVersion})` : ""}`));
      for (const v of p.installed) {
        version.appendChild(h("option", { value: v.version, selected: existing?.version === v.version }, `Pin ${v.version}`));
      }
      const error = h("div", { class: "form-error hidden", role: "alert" });
      const body = h(
        "div",
        { class: "col pkg-consumer-form" },
        h("label", { class: "field" }, h("span", { class: "field-label" }, "Name"), name),
        h("label", { class: "field" }, h("span", { class: "field-label" }, "Version"), version),
        h("label", { class: "field" }, h("span", { class: "field-label" }, "Description"), description),
        error,
      );
      modal({
        title: existing ? `Edit ${existing.name}` : `Add a ${p.name} consumer`,
        body,
        session: this.ctx.dialog("consumer-edit", { packageId: p.id, consumerId: existing?.id ?? null }),
        onClose: () => resolve(),
        actions: [
          { label: "Cancel", variant: "ghost", onClick: (close) => close() },
          {
            label: existing ? "Save" : "Add",
            variant: "primary",
            keepOpen: true,
            onClick: async (close) => {
              const payload = { name: name.value, description: description.value, packageId: p.id, version: version.value || null };
              try {
                if (existing) await this.ctx.api.put(`/api/packages/consumers/${existing.id}`, payload);
                else await this.ctx.api.post("/api/packages/consumers", payload);
                close();
                this.sync.run();
              } catch (err) {
                error.textContent = errorMessage(err);
                error.classList.remove("hidden");
                throw err;
              }
            },
          },
        ],
      });
    });
  }

  private async deleteConsumer(c: ConsumerView): Promise<void> {
    const ok = await confirmDialog({
      title: `Delete consumer ${c.name}?`,
      message: c.followsDefault ? "It no longer follows the default." : `${c.version} will no longer be protected by this pin.`,
      confirmLabel: "Delete",
      danger: true,
      session: this.ctx.dialog("consumer-delete", { packageId: c.packageId, consumerId: c.id }),
    });
    if (!ok) return;
    try {
      await this.ctx.api.del(`/api/packages/consumers/${c.id}`);
    } catch (error) {
      this.ctx.toast.error(errorMessage(error));
    }
    this.sync.run();
  }

  private openImport(): void {
    openGithubImport(this.ctx, {
      onStarted: (jobId, packageId, version) => {
        this.busy.add(jobId);
        this.jobs.set(jobId, { jobId, packageId, progress: 0, total: 0, message: `Queued: install ${version}` });
        this.view = "installed";
        this.selectedId = null;
        void this.reload();
        void watchJob(this.ctx, this.lc, jobId, (u) => {
          const live = this.jobs.get(jobId);
          if (live) {
            live.progress = u.progress;
            live.total = u.total;
            if (u.message) live.message = u.message;
            this.paintProgress(packageId);
          }
        }).then((outcome) => {
          this.busy.delete(jobId);
          this.jobs.delete(jobId);
          const askedToCancel = this.cancelling.delete(jobId);
          if (this.disposed) return;
          if (outcome.status === "done") this.ctx.toast.success(`${packageId} ${version} installed from GitHub`);
          else if (outcome.status === "failed") this.ctx.toast.error(`Import failed: ${outcome.error ?? "unknown error"}`);
          else if (askedToCancel) this.ctx.toast.info(`${packageId} ${version} cancelled. Nothing was changed.`);
          this.sync.run();
        });
      },
    });
  }
}

// ------------------------------------------------------------------ helpers

function paintBar(host: HTMLElement, job: LiveJob, cancelRequested = false): void {
  const fill = host.querySelector<HTMLElement>(".progress-bar");
  const label = host.querySelector<HTMLElement>(".pkg-progress-label");
  const cancel = host.querySelector<HTMLButtonElement>(".pkg-cancel");
  if (cancel) {
    cancel.hidden = !job.jobId || Boolean(job.host) || !jobCancellable(job.message);
    cancel.disabled = cancelRequested;
    const text = cancel.querySelector("span");
    if (text) text.textContent = cancelRequested ? "Cancelling…" : "Cancel";
  }
  const fraction = jobFraction(job.progress, job.total);
  if (fill) {
    fill.style.width = job.total > 0 ? `${(fraction * 100).toFixed(1)}%` : "100%";
    fill.classList.toggle("is-indeterminate", job.total <= 0);
  }
  if (label) {
    label.textContent = job.total > 0 ? `${Math.round(fraction * 100)}% · ${job.message}` : job.message;
    label.title = job.message;
  }
}

/** Hover text for a tile's version line. */
function tileTitle(p: PackageView, state: TileState): string {
  if (state.server) {
    return p.hostService ? `${hostServiceText(p.hostService)} (${hostServiceDetails(p.hostService)})` : `${p.hostOffer?.package ?? ""} for the whole server`;
  }
  if (state.action === "update") {
    const u = p.updates[0]!;
    return `Update ready: ${u.from}${u.fromSystem ? " (system)" : ""} → ${u.to}`;
  }
  if (state.action === "installed" && p.installed.length === 0 && p.system) {
    return `${p.system.path} · ${systemSourceLabel(p.system)}`;
  }
  if (state.action === "install") return `Newest version ${state.version ?? ""}`.trim();
  return p.unavailableReason ?? "";
}

/** A page's "About" text. */
function installedText(p: PackageView): string {
  const def = p.installed.find((v) => v.isDefault);
  const others = p.installed.filter((v) => v !== def).map((v) => v.version);
  const parts: string[] = [];
  if (def) parts.push(def.version);
  parts.push(...others);
  const system = p.system ?? p.hostService;
  if (system) parts.push(`${system.version ?? "unknown"} (system)`);
  return parts.length ? parts.join(", ") : "—";
}

function externalLink(url: string, label: string): HTMLAnchorElement {
  return h("a", { href: url, target: "_blank", rel: "noopener noreferrer", class: "pkg-break" }, label);
}

function techBlock(title: string, ...body: Array<Node | null>): HTMLElement {
  return h("div", { class: "pkg-tech-block" }, h("div", { class: "pkg-tech-title" }, title), ...body);
}

function kvList(rows: Array<[string, Node | string]>): HTMLElement {
  return h("dl", { class: "kv pkg-kv" }, ...rows.flatMap(([k, v]) => [h("dt", {}, k), h("dd", {}, v)]));
}

function commandLine(command: string, ctx: AppContext): HTMLElement {
  const copy = h("button", { class: "btn btn-icon btn-sm pkg-copy", type: "button", title: "Copy command", ariaLabel: "Copy command" }, iconSvg("copy", 13));
  copy.addEventListener("click", async () => {
    if (await copyText(command)) ctx.toast.success("Command copied");
  });
  return h("span", { class: "pkg-command" }, h("code", {}, command), copy);
}

function pathRow(e: ExecutablePath, ctx: AppContext): HTMLElement {
  const copy = h("button", { class: "btn btn-icon btn-sm pkg-copy", type: "button", title: `Copy path of ${e.name}`, ariaLabel: `Copy path of ${e.name}` }, iconSvg("copy", 13));
  copy.addEventListener("click", async () => {
    const ok = await copyText(e.path);
    if (ok) ctx.toast.success(`Copied ${e.path}`);
  });
  return h("div", { class: "pkg-path" }, h("span", { class: "pkg-path-name" }, e.name), h("code", { class: "pkg-path-value", title: e.path }, e.path), copy);
}

function artifactRows(a: ArtifactView): Node[] {
  const p = a.provenance;
  const rows: Node[] = [
    h("dt", {}, "Artifact"),
    h("dd", {}, h("a", { href: a.url, target: "_blank", rel: "noopener noreferrer", class: "pkg-break" }, a.url)),
    h("dt", {}, "Size · SHA-256"),
    h("dd", {}, `${formatBytes(a.size)} · `, h("code", { title: a.sha256 }, shortSha(a.sha256))),
    h("dt", {}, "Provenance"),
    h(
      "dd",
      {},
      p.kind === "built" ? "Built in CI from " : "Upstream release ",
      p.source ? h("a", { href: p.source, target: "_blank", rel: "noopener noreferrer", class: "pkg-break" }, p.source) : "—",
    ),
  ];
  if (p.verification) rows.push(h("dt", {}, "Verified by"), h("dd", {}, p.verification));
  if (p.buildUrl) rows.push(h("dt", {}, "Build"), h("dd", {}, h("a", { href: p.buildUrl, target: "_blank", rel: "noopener noreferrer" }, "Workflow run")));
  if (p.attestationUrl) rows.push(h("dt", {}, "Attestation"), h("dd", {}, h("a", { href: p.attestationUrl, target: "_blank", rel: "noopener noreferrer" }, "Build provenance")));
  if (a.requires.glibc) rows.push(h("dt", {}, "Requires"), h("dd", {}, `glibc ${a.requires.glibc} or newer`));
  if (a.requires.notes) rows.push(h("dt", {}, "Host notes"), h("dd", {}, a.requires.notes));
  return rows;
}

function versionInfo(v: VersionChoice): HTMLElement {
  const box = h("div", { class: "pkg-version-box" });
  if (!v.compatible) {
    box.appendChild(banner("warning", `${v.version} is not available for this server`, v.reason ?? "Incompatible."));
  }
  const kv = h(
    "dl",
    { class: "kv pkg-kv" },
    h("dt", {}, "Targets"),
    h("dd", {}, v.targets.join(", ")),
    v.releaseDate ? h("dt", {}, "Released") : null,
    v.releaseDate ? h("dd", {}, v.releaseDate) : null,
    v.bundled.length ? h("dt", {}, "Bundled") : null,
    v.bundled.length ? h("dd", {}, v.bundled.map((b) => `${b.name} ${b.version}`).join(", ")) : null,
    v.extensions.length ? h("dt", {}, "Extensions") : null,
    v.extensions.length ? h("dd", { class: "pkg-extensions" }, v.extensions.join(", ")) : null,
    v.executables.length ? h("dt", {}, "Executables") : null,
    v.executables.length ? h("dd", {}, v.executables.map((e) => e.path).join(", ")) : null,
    ...(v.artifact ? artifactRows(v.artifact) : []),
  );
  box.appendChild(kv);
  if (v.notes) box.appendChild(h("p", { class: "small muted" }, v.notes));
  return box;
}

function formatInterval(minutes: number): string {
  if (minutes % 1440 === 0) return `${minutes / 1440} day${minutes === 1440 ? "" : "s"}`;
  if (minutes % 60 === 0) return `${minutes / 60} hour${minutes === 60 ? "" : "s"}`;
  return `${minutes} minutes`;
}

/** What stays when an optional app is uninstalled. */
function uninstallKeeps(app: AppPackage): string {
  if (app.id === "applications") return "Running containers keep running, and their data stays.";
  if (app.id === "backup") return "Scheduled backups keep running, and existing backups stay.";
  return "Its data stays.";
}

function catalogTooltip(c: CatalogStatus): string {
  const lines = [c.url];
  if (c.keyId) lines.push(`Signed with ${c.keyId}${c.officialKey ? " (official key)" : ""}`);
  if (c.sequence != null) lines.push(`Sequence ${c.sequence}, generated ${c.generatedAt ?? "?"}`);
  if (c.expiresAt) lines.push(`Expires ${c.expiresAt}`);
  if (c.lastError) lines.push(`Last error: ${c.lastError}`);
  return lines.join("\n");
}

/** A server component's state, as a card's or row's short line. */
function componentState(c: ServerComponent): string {
  if (c.installed === "all") return c.version ? `Installed · ${c.version}` : "Installed";
  if (c.installed === "some") {
    const missing = c.parts.filter((part) => !part.installed).map((part) => part.label.split(":")[0]);
    return `${missing.join(" and ")} to add`;
  }
  return "Not installed";
}

function capitalize(text: string): string {
  return text ? text[0]!.toUpperCase() + text.slice(1) : text;
}

export async function mountPackages(ctx: AppContext): Promise<void> {
  const app = new PackageCenterApp(ctx);
  await app.start();
}
