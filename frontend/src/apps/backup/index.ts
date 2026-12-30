// Backup Center: archive list, manual backup creation with live job progress,
// schedule editor, integrity verification and an offline restore guide.
// OWNER: teammate `frontend-apps`.

import type { DialogSession } from "../../core/ui";
import { sharedDialog } from "../../core/shared-dialog";
import type { AppContext } from "../../core/app";
import { clear, h } from "../../core/dom";
import { debounceTask, getRealtime, type RealtimeStore } from "../../core/realtime";
import { createLiveIndicator, NoticeBar, type LiveIndicator } from "../../components/live";
import {
  formatBytes,
  formatDate,
  formatDateTime,
} from "../../core/format";
import { iconSvg } from "../../core/icons";
import type { Backup, BackupRemoteConfig, BackupSchedule, Permissions } from "../../core/types";
import { confirmDialog, contextMenu, errorMessage, modal, type ContextMenuEntry } from "../../core/ui";
import { health, madeText, remoteText, scheduleText, scopeNames, type BackupSummary } from "./model";
import { AppLifecycle, isAbortError } from "../../components/lifecycle";
import { watchJob, jobProgressFraction, jobProgressLabel } from "../../components/jobs";
import { Pager } from "../../components/pager";
import {
  banner,
  emptyBlock,
  formError,
  isUnavailableError,
  progressBar,
  renderLoadFailure,
  unavailableReason,
} from "../../components/states";

interface BackupListResponse {
  items?: BackupRow[];
  remote?: BackupRemoteConfig | null;
  total?: number;
  page?: number;
  perPage?: number;
  summary?: BackupSummary;
}

/** Read-only viewers receive metadata only (docs/AUDIT-NOTES.md F1). */
interface BackupRow extends Backup {
  downloadable?: boolean;
  /** Made by the schedule, which removes it again in time. */
  scheduled?: boolean;
}

interface CreateBackupResponse {
  jobId?: string;
  backup?: Backup;
}

interface VerifyResponse {
  ok?: boolean;
  valid?: boolean;
  reason?: string;
  message?: string;
  sha256?: string;
}

interface TestRestoreStep {
  id: string;
  label: string;
  ok: boolean;
  detail: string;
}

interface TestRestoreResponse {
  ok: boolean;
  dryRun?: boolean;
  durationMs?: number;
  error?: string;
  warnings?: string[];
  steps?: TestRestoreStep[];
  summary?: {
    database?: {
      coreTablesReadable?: boolean;
      schemaVersion?: number;
      tables?: number;
      users?: number;
      settings?: number;
      shares?: number;
      apps?: number;
    } | null;
    configFiles?: number;
    userFiles?: number;
    userBytes?: number;
  };
}

type RestoreStep = string | { title?: string; text?: string; message?: string; detail?: string; command?: string | null };

interface RestoreGuideResponse {
  steps?: RestoreStep[];
  warning?: string;
  archive?: string;
  /** Schema/rollback caveat for administrators (F3). */
  rollback?: string;
}

/** `job.*` payload subset for backup jobs. */
interface BackupJobEvent {
  id?: string;
  kind?: string;
  progress?: number;
  total?: number;
  message?: string;
  error?: string;
}

/** `backup.changed` payload. */
interface BackupChangedEvent {
  reason?: string;
  id?: string;
}

/** Local aliases for the shell-carried access policy (docs/GROUPS.md). */
type PermissionsState = Permissions;

interface PermissionsCarrier {
  permissions?: Permissions | null;
  user?: { id?: number; role?: string } | null;
}

const SCOPES: Array<{ id: string; label: string; description: string }> = [
  {
    id: "db",
    label: "Database",
    description: "Users, settings, shares metadata and activity log (SQLite snapshot).",
  },
  {
    id: "config",
    label: "Configuration",
    description: "RAST configuration files, environment file and TLS material references.",
  },
  {
    id: "users",
    label: "User files",
    description: "Per-user home directories under the storage root.",
  },
  {
    id: "apps",
    label: "Container apps",
    description: "Docker apps: Compose definitions, environment and bind data.",
  },
  {
    id: "system",
    label: "Full server (OS rollback)",
    description: "Entire server rollback snapshot (/etc, /var/www, /opt, /usr/local, /srv, /root, /home, crontabs, package & service lists, auto-detected PostgreSQL/MySQL/MongoDB/Redis dumps, and Docker named volumes).",
  },
];

const MAX_FREE_RETENTION_DAYS = 7;
const MAX_FREE_RETENTION_COUNT = 14;

const FREQUENCIES: Array<{ value: BackupSchedule["frequency"]; label: string }> = [
  { value: "hourly", label: "Hourly" },
  { value: "daily", label: "Daily" },
  { value: "weekly", label: "Weekly" },
];

const WEEKDAYS = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

class BackupCenterApp {
  private readonly ctx: AppContext;
  private readonly lc: AppLifecycle;
  private readonly bannerHost: HTMLElement;
  private readonly scheduleHost: HTMLElement;
  private readonly listHost: HTMLElement;
  private readonly createButton: HTMLButtonElement;
  private readonly testRestoreButton: HTMLButtonElement;
  private readonly pager: Pager;
  private readonly contentEl: HTMLElement;
  private readonly jobStatusHost: HTMLElement;
  private readonly realtime: RealtimeStore;
  private readonly liveIndicator: LiveIndicator;
  private readonly notice: NoticeBar;
  private readonly syncList: { run: () => void; cancel: () => void };
  private readonly syncSchedule: { run: () => void; cancel: () => void };

  private backups: BackupRow[] = [];
  private total = 0;
  private summary: BackupSummary = { totalBytes: 0, newest: null, failure: null };
  private page = 1;
  private perPage = 25;
  private loading = true;
  private listError: unknown = null;
  private schedule: BackupSchedule | null = null;
  private remote: BackupRemoteConfig | null = null;
  private scheduleError: unknown = null;
  private unavailable: unknown = null;
  private jobStatus: { jobId: string; progress: number; total: number; message: string } | null = null;
  private scheduleEditorConflict: HTMLElement | null = null;
  private scheduleEditorDirty = false;
  private readonly accessCheck: { run: () => void; cancel: () => void };
  private localPermissions: PermissionsState | null = null;
  private readOnly = false;
  private denied = false;
  private lastAccessSignature = "";
  private lastPermissionsRef: unknown = undefined;
  private activeModalClose: (() => void) | null = null;
  private disposed = false;

  constructor(ctx: AppContext) {
    this.ctx = ctx;
    this.lc = new AppLifecycle(ctx);
    this.realtime = getRealtime(ctx.events);
    this.notice = new NoticeBar(this.lc);
    this.liveIndicator = createLiveIndicator(this.realtime, this.lc);
    this.syncList = debounceTask(() => void this.loadBackups(), 250);
    this.syncSchedule = debounceTask(() => void this.loadSchedule(), 300);
    this.lc.add(() => {
      this.syncList.cancel();
      this.syncSchedule.cancel();
    });

    this.createButton = h("button", { class: "btn btn-primary btn-sm", type: "button" }, iconSvg("plus", 14), document.createTextNode("Create backup"));
    this.createButton.addEventListener("click", () => void this.openCreateDialog());
    this.testRestoreButton = h(
      "button",
      { class: "btn btn-ghost btn-sm", type: "button", title: "Simulate restoring a backup into an isolated sandbox without touching live data" },
      iconSvg("restore", 14),
      document.createTextNode("Test restore"),
    );
    this.testRestoreButton.addEventListener("click", () => void this.openTestRestorePicker());
    const toolbar = h(
      "div",
      { class: "app-toolbar", role: "toolbar", ariaLabel: "Backup actions" },
      this.createButton,
      this.testRestoreButton,
      h("div", { class: "app-toolbar-spacer" }),
      this.liveIndicator.el,
    );

    this.bannerHost = h("div", { class: "backup-banners" });
    this.jobStatusHost = h("div", { class: "backup-job-status hidden", role: "status", ariaLive: "polite" });
    this.scheduleHost = h("div", { class: "backup-schedule" });
    this.listHost = h("div", { class: "backup-list" });
    this.pager = new Pager({
      onChange: (page, perPage) => {
        this.page = page;
        this.perPage = perPage;
        void this.loadBackups();
      },
      label: "Backup pages",
      perPageOptions: [10, 25, 50],
    });
    this.contentEl = h(
      "div",
      { class: "app-content backup-content" },
      this.bannerHost,
      this.jobStatusHost,
      this.scheduleHost,
      this.listHost,
    );
    ctx.root.classList.add("backup-app");
    ctx.root.append(toolbar, this.notice.el, this.contentEl);

    this.lc.add(() => {
      this.disposed = true;
      this.scheduleEditorConflict = null;
    });
    this.subscribeRealtime();
    this.accessCheck = debounceTask(() => void this.onAccessChanged(), 150);
    this.lastAccessSignature = `${this.ctx.store.get().user?.id ?? 0}|${this.ctx.store.get().user?.role ?? ""}`;
    this.lastPermissionsRef = this.ctx.store.get().permissions ?? null;
    this.lc.add(() => this.accessCheck.cancel());
    this.lc.add(
      this.ctx.store.subscribe(() => {
        const state = this.ctx.store.get() as unknown as {
          permissions?: unknown;
          user?: { id?: number; role?: string } | null;
        };
        const permissionsRef = state.permissions ?? null;
        const signature = `${state.user?.id ?? 0}|${state.user?.role ?? ""}`;
        if (permissionsRef === this.lastPermissionsRef && signature === this.lastAccessSignature) return;
        this.lastPermissionsRef = permissionsRef;
        this.lastAccessSignature = signature;
        this.accessCheck.run();
      }),
    );
    this.lc.add(this.realtime.on("access.changed", () => this.accessCheck.run()));
    this.applyAccessPolicy();
  }

  // ----------------------------------------------------------- access policy


  private readGrant(): { allowed: boolean; readOnly: boolean } {
    const state = this.ctx.store.get() as unknown as PermissionsCarrier;
    const grant = state.permissions?.apps?.backup ?? this.localPermissions?.apps?.backup;
    if (grant && typeof grant.allowed === "boolean") {
      return { allowed: grant.allowed, readOnly: grant.allowed && Boolean(grant.readOnly) };
    }
    const admin = this.ctx.store.isAdmin();
    return { allowed: admin, readOnly: false };
  }

  private async onAccessChanged(): Promise<void> {
    if (this.disposed) return;
    const state = this.ctx.store.get() as unknown as PermissionsCarrier;
    if (!state.permissions) {
      try {
        const me = await this.ctx.api.get<{ permissions?: Permissions }>("/api/auth/me");
        this.localPermissions = me.permissions ?? null;
      } catch {
        this.localPermissions = null;
      }
    }
    if (this.disposed) return;
    this.applyAccessPolicy();
  }

  private applyAccessPolicy(): void {
    if (this.disposed) return;
    const grant = this.readGrant();
    const wasDenied = this.denied;
    this.denied = !grant.allowed;
    this.readOnly = grant.allowed && grant.readOnly;
    if (this.denied) {
      this.activeModalClose?.();
      this.activeModalClose = null;
      this.renderDenied();
      return;
    }
    if (wasDenied) void this.loadBackups();
    this.render();
  }

  private renderDenied(): void {
    clear(this.bannerHost);
    clear(this.jobStatusHost);
    clear(this.scheduleHost);
    clear(this.listHost);
    this.bannerHost.appendChild(
      h(
        "div",
        { class: "app-access-state", role: "alert" },
        h("div", { class: "app-access-title" }, "Backup Center access changed"),
        h(
          "div",
          { class: "app-access-detail" },
          "Your access to Backup Center was revoked by a group policy change. Ask an administrator if you need access again.",
        ),
        (() => {
          const btn = h("button", { class: "btn btn-ghost", type: "button" }, "Close window");
          btn.addEventListener("click", () => this.ctx.window.close());
          return btn;
        })(),
      ),
    );
    this.createButton.classList.add("hidden");
    this.testRestoreButton.classList.add("hidden");
    this.notice.show("Your access to Backup Center was changed.", { kind: "warning" });
    this.ctx.toast.warning("Your access to Backup Center was changed.");
  }

  // -------------------------------------------------------------- realtime

  private subscribeRealtime(): void {
    this.lc.add(
      this.realtime.on<BackupChangedEvent>("backup.changed", (data) => {
        if (this.disposed) return;
        this.syncList.run();
        this.syncSchedule.run();
        if (data?.reason && this.scheduleEditorConflict) {
          this.signalScheduleConflict(`The backup schedule changed on the server (${data.reason}). Review before saving.`);
        }
      }),
    );
    this.lc.add(
      this.realtime.on("backup.done", () => {
        if (this.disposed) return;
        this.jobStatus = null;
        this.renderJobStatus();
        this.syncList.run();
        this.syncSchedule.run();
      }),
    );
    for (const kind of ["job.queued", "job.start", "job.progress"]) {
      this.lc.add(this.realtime.on<BackupJobEvent>(kind, (data) => this.onBackupJob(kind, data)));
    }
    for (const kind of ["job.done", "job.failed", "job.cancelled"]) {
      this.lc.add(this.realtime.on<BackupJobEvent>(kind, (data) => this.onBackupJob(kind, data)));
    }
    this.lc.add(
      this.realtime.onResync(() => {
        if (this.disposed) return;
        this.syncList.run();
        this.syncSchedule.run();
      }),
    );
  }

  private onBackupJob(kind: string, data: BackupJobEvent | null): void {
    if (this.disposed || !data || typeof data !== "object") return;
    const jobKind = typeof data.kind === "string" ? data.kind : "";
    if (!jobKind.startsWith("backup")) return;
    const jobId = typeof data.id === "string" ? data.id : "";
    if (kind === "job.progress" || kind === "job.start" || kind === "job.queued") {
      if (!jobId) return;
      this.jobStatus = {
        jobId,
        progress: typeof data.progress === "number" ? data.progress : 0,
        total: typeof data.total === "number" ? data.total : 0,
        message: typeof data.message === "string" ? data.message : "",
      };
      this.renderJobStatus();
      return;
    }
    this.jobStatus = null;
    this.renderJobStatus();
    // The Notification Center says how it went; the list shows it here.
    this.syncList.run();
    this.syncSchedule.run();
  }

  private renderJobStatus(): void {
    clear(this.jobStatusHost);
    const status = this.jobStatus;
    if (!status) {
      this.jobStatusHost.classList.add("hidden");
      return;
    }
    this.jobStatusHost.classList.remove("hidden");
    const fraction = status.total > 0 ? Math.min(1, status.progress / status.total) : 0;
    const bar = h("div", { class: "progress backup-job-bar" });
    const fill = h("div", { class: "progress-bar" });
    fill.style.width = `${(fraction * 100).toFixed(1)}%`;
    bar.appendChild(fill);
    this.jobStatusHost.append(
      h("span", { class: "backup-job-label" }, "Backup job running"),
      bar,
      h(
        "span",
        { class: "small muted backup-job-message" },
        status.total > 0
          ? `${Math.min(status.progress, status.total)} / ${status.total}${status.message ? ` · ${status.message}` : ""}`
          : status.message || "Queued…",
      ),
    );
  }

  private signalScheduleConflict(message: string): void {
    const target = this.scheduleEditorConflict;
    if (!target || !this.scheduleEditorDirty) return;
    target.textContent = message;
    target.classList.remove("hidden");
    this.notice.show(message, { kind: "warning" });
  }

  private shareRemote: () => void = () => undefined;
  private shareGuide: (backup: BackupRow) => void = () => undefined;

  async start(): Promise<void> {
    // Dialogs that were open (a reload, another device) open again.
    this.ctx.onDialog("backup-create", () => void this.openCreateDialog());
    this.ctx.onDialog("backup-schedule", () => void this.openScheduleEditor());
    // A confirmation opens again only for a backup that is still there.
    this.ctx.onDialog("backup-delete", (params) => {
      const id = ((params ?? {}) as { id?: unknown }).id;
      const backup = this.backups.find((candidate) => candidate.id === id);
      if (backup) void this.deleteBackup(backup);
    });
    this.shareRemote = sharedDialog(this.ctx, "backup-copies", (_none, session) => this.openRemoteEditor(session));
    this.shareGuide = sharedDialog(this.ctx, "backup-guide", (backup, session) => this.openRestoreGuide(backup, session), (backup) => ({ id: backup.id }), ({ id }) => this.backups.find((backup) => backup.id === id));
    this.ctx.setTitle("Backup Center");
    await this.hydratePermissions();
    this.applyAccessPolicy();
    if (this.denied) return;
    this.render();
    await Promise.all([this.loadBackups(), this.loadSchedule()]);
  }

  /** Older shells may not copy `permissions` into the store yet. */
  private async hydratePermissions(): Promise<void> {
    if (this.ctx.store.get().permissions) return;
    try {
      const me = await this.ctx.api.get<{ permissions?: Permissions }>("/api/auth/me");
      if (me.permissions) this.localPermissions = me.permissions;
    } catch {
      /* fall back to role defaults */
    }
  }

  private async loadBackups(): Promise<void> {
    if (this.disposed || this.denied) return;
    try {
      const payload = await this.ctx.api.get<BackupListResponse>("/api/backups", {
        page: this.page,
        perPage: this.perPage,
      });
      if (this.disposed) return;
      if (payload?.remote !== undefined) {
        this.remote = payload.remote;
      }
      const items = Array.isArray(payload?.items) ? payload.items : [];
      this.backups = items as BackupRow[];
      this.total = typeof payload?.total === "number" ? payload.total : items.length;
      if (payload?.summary) this.summary = payload.summary;
      this.page = typeof payload?.page === "number" ? payload.page : this.page;
      this.listError = null;
      this.unavailable = null;
      this.pager.set(this.page, this.perPage, this.total);
    } catch (error) {
      if (isAbortError(error) || this.disposed) return;
      this.backups = [];
      this.total = 0;
      this.listError = error;
      if (isUnavailableError(error)) this.unavailable = error;
    } finally {
      this.loading = false;
      if (!this.disposed) this.render();
    }
  }

  private async loadSchedule(): Promise<void> {
    if (this.denied) return;
    try {
      const payload = await this.ctx.api.get<{ schedule?: BackupSchedule | null } | BackupSchedule>(
        "/api/backups/schedule",
      );
      if (this.disposed) return;
      const wrapped = payload && typeof payload === "object" && "schedule" in payload ? payload.schedule : null;
      this.schedule = wrapped ?? (payload as BackupSchedule | null);
      this.scheduleError = null;
    } catch (error) {
      if (isAbortError(error) || this.disposed) return;
      this.scheduleError = error;
    }
    if (!this.disposed) this.render();
  }

  // ------------------------------------------------------------- rendering

  private render(): void {
    if (this.disposed) return;
    if (this.denied) {
      this.renderDenied();
      return;
    }
    const scrollTop = this.contentEl?.scrollTop ?? 0;
    this.renderBanners();
    this.renderSchedule();
    this.renderList();
    this.createButton.classList.toggle("hidden", this.readOnly);
    this.testRestoreButton.classList.toggle("hidden", this.readOnly);
    this.createButton.disabled = this.unavailable !== null;
    this.createButton.title = this.unavailable !== null ? "Backup creation is not available on this server yet" : "";
    this.testRestoreButton.disabled = this.unavailable !== null || !this.backups.some((b) => b.status === "done");
    if (this.contentEl) this.contentEl.scrollTop = scrollTop;
  }

  private renderBanners(): void {
    clear(this.bannerHost);
    if (this.readOnly) {
      this.bannerHost.appendChild(
        banner(
          "info",
          "Read-only access",
          "A group policy grants you read-only access to Backup Center. You can see when backups ran, their size, scope and status. Archives contain account data and are available to administrators only, so file names, checksums, downloads and the restore guide are hidden. Creating, deleting, verifying or scheduling backups requires an administrator.",
        ),
      );
    }
    if (this.unavailable) {
      this.bannerHost.appendChild(
        banner(
          "warning",
          "Backup Center is not available yet",
          unavailableReason(this.unavailable),
        ),
      );
    } else if (this.scheduleError && isUnavailableError(this.scheduleError)) {
      this.bannerHost.appendChild(
        banner("info", "Schedule API unavailable", unavailableReason(this.scheduleError)),
      );
    }
    const running = this.backups.find((backup) => backup.status === "running");
    if (running) {
      this.bannerHost.appendChild(
        banner(
          "info",
          "A backup is running",
          `“${running.fileName || running.id}” is being written. Progress updates automatically when the job finishes.`,
        ),
      );
    }
  }

  /** Whether the server is backed up, how it goes on by itself, and where the copies are. */
  private renderSchedule(): void {
    clear(this.scheduleHost);
    if (this.scheduleError || !this.schedule) {
      if (this.scheduleError && !isUnavailableError(this.scheduleError)) {
        this.scheduleHost.appendChild(banner("error", "The schedule could not be loaded", errorMessage(this.scheduleError)));
      }
      return;
    }
    const schedule = this.schedule;
    if (!this.loading && !this.listError) {
      const state = health(schedule, this.summary);
      const action = h("button", { class: "btn btn-primary btn-sm", type: "button" }, state.action === "enable" ? "Turn on" : "Back up now");
      action.addEventListener("click", () => (state.action === "enable" ? void this.enableSchedule(action) : void this.openCreateDialog()));
      this.scheduleHost.appendChild(
        h(
          "div",
          { class: `backup-health is-${state.tone}`, role: "status" },
          h("span", { class: "backup-health-icon" }, iconSvg(state.tone === "ok" ? "check" : "warning", 20)),
          h("div", { class: "backup-health-text" }, h("strong", {}, state.title), h("span", {}, state.text)),
          state.action && !this.readOnly ? action : null,
        ),
      );
    }
    const row = (icon: string, title: string, text: string, tone: string, label: string, onClick: () => void): HTMLElement => {
      const button = h("button", { class: "btn btn-ghost btn-sm", type: "button", ariaLabel: `${label}: ${title}` }, label);
      button.addEventListener("click", onClick);
      return h(
        "div",
        { class: "backup-fact" },
        h("span", { class: "backup-fact-icon" }, iconSvg(icon, 17)),
        h("div", { class: "backup-fact-text" }, h("strong", {}, title), h("span", { class: tone ? `is-${tone}` : "" }, text)),
        this.readOnly ? null : button,
      );
    };
    const rows = [
      row("clock", "Automatic backups", schedule.enabled ? `${scheduleText(schedule)}: ${scopeNames(schedule.scopes)}` : "Off", "", schedule.enabled ? "Change" : "Set up", () => void this.openScheduleEditor()),
    ];
    if (!this.readOnly) {
      const copies = remoteText(this.remote);
      rows.push(row("upload", "Copies elsewhere", copies.text, copies.tone, this.remote?.enabled ? "Change" : "Set up", () => this.shareRemote()));
    }
    this.scheduleHost.appendChild(h("div", { class: "backup-facts" }, ...rows));
  }

  /** The schedule as it is set (every day at 03:00 at first), switched on. */
  private async enableSchedule(button: HTMLButtonElement): Promise<void> {
    const schedule = this.schedule;
    if (!schedule) return;
    button.disabled = true;
    try {
      await this.ctx.api.put("/api/backups/schedule", {
        enabled: true,
        frequency: schedule.frequency,
        timeOfDay: normalizeTime(schedule.timeOfDay),
        weekday: schedule.weekday,
        retentionDays: schedule.retentionDays ?? MAX_FREE_RETENTION_DAYS,
        retentionCount: schedule.retentionCount,
        scopes: schedule.scopes,
      });
      await this.loadSchedule();
      if (this.schedule) this.ctx.toast.success(scheduleText(this.schedule), { title: "Automatic backups are on" });
    } catch (error) {
      button.disabled = false;
      this.ctx.toast.error(`Automatic backups could not be turned on: ${errorMessage(error)}`);
    }
  }

  private renderList(): void {
    this.testRestoreButton.disabled = this.unavailable !== null || !this.backups.some((b) => b.status === "done");
    clear(this.listHost);
    const head = h(
      "div",
      { class: "backup-list-head" },
      h("h3", { class: "backup-section-title" }, "Backups"),
      h("span", { class: "small muted" }, this.total ? `${this.total.toLocaleString()} · ${formatBytes(this.summary.totalBytes)}` : ""),
    );
    this.listHost.appendChild(head);

    if (this.loading) {
      this.listHost.appendChild(h("div", { class: "spinner-wrap" }, h("span", { class: "spinner" }), "Loading backups…"));
      return;
    }
    if (this.listError) {
      renderLoadFailure(this.listHost, this.listError, {
        title: "Could not load backups",
        retry: () => {
          this.loading = true;
          this.renderList();
          void this.loadBackups();
        },
      });
      return;
    }
    if (this.backups.length === 0) {
      const create = h(
        "button",
        { class: "btn btn-primary", type: "button", disabled: this.unavailable !== null },
        "Create your first backup",
      );
      if (this.readOnly) create.classList.add("hidden");
      create.addEventListener("click", () => void this.openCreateDialog());
      this.listHost.appendChild(
        emptyBlock(
          "No backups yet",
          "Make one now, or turn on automatic backups above.",
          create,
        ),
      );
      return;
    }

    this.listHost.appendChild(h("ul", { class: "backup-rows" }, ...this.backups.map((backup) => this.renderRow(backup))));
    if (this.total > this.perPage || this.page > 1) this.listHost.appendChild(h("div", { class: "backup-footer" }, this.pager.el));
  }

  private renderRow(backup: BackupRow): HTMLElement {
    const restricted = this.readOnly || backup.downloadable === false;
    const done = backup.status === "done";
    const about = [backup.scheduled ? "" : backup.note, scopeNames(backup.scope)].filter(Boolean).join(" · ");
    const more = h("button", { class: "appmgmt-icon-btn", type: "button", ariaLabel: "More", title: "More", dataset: { more: backup.id } }, iconSvg("more", 16));
    more.addEventListener("click", () => {
      const rect = more.getBoundingClientRect();
      this.rowMenu(backup, rect.right, rect.bottom + 2, more);
    });
    const download = h("button", { class: "appmgmt-icon-btn", type: "button", ariaLabel: `Download the backup of ${madeText(backup.createdAt)}`, title: `Download ${backup.fileName}`, disabled: !done }, iconSvg("download", 16));
    download.addEventListener("click", () => this.download(backup));
    const row = h(
      "li",
      { class: `backup-row${done ? "" : ` is-${backup.status}`}` },
      h("span", { class: "backup-row-icon" }, iconSvg(backup.status === "failed" ? "warning" : backup.scheduled ? "clock" : "archive", 17)),
      h(
        "div",
        { class: "backup-row-text" },
        h(
          "div",
          { class: "backup-row-title" },
          h("strong", { title: formatDateTime(backup.createdAt) }, madeText(backup.createdAt)),
          done ? null : h("span", { class: `badge ${backupStatusClass(backup.status)}` }, backup.status === "running" ? "Running" : backup.status === "failed" ? "Failed" : backup.status),
        ),
        h("div", { class: "backup-row-about", title: about }, about),
        backup.error ? h("div", { class: "backup-row-error" }, backup.error) : null,
      ),
      h("span", { class: "backup-row-size" }, done ? formatBytes(backup.sizeBytes) : ""),
      restricted ? null : h("div", { class: "backup-row-actions" }, download, more),
    );
    if (!restricted) {
      row.addEventListener("contextmenu", (event) => {
        event.preventDefault();
        this.rowMenu(backup, event.clientX, event.clientY);
      });
    }
    return row;
  }

  private rowMenu(backup: BackupRow, x: number, y: number, anchor?: HTMLElement): void {
    const done = backup.status === "done";
    const items: ContextMenuEntry[] = [
      { label: "Download", icon: "download", disabled: !done, onClick: () => this.download(backup) },
      { label: "Try a restore", icon: "restore", disabled: !done, onClick: () => void this.testRestore(backup) },
      { label: "Check the file", icon: "shield", disabled: !done, onClick: () => void this.verify(backup) },
      { label: "How to restore it", icon: "info", onClick: () => this.shareGuide(backup) },
    ];
    if (this.remote?.enabled) items.push({ label: "Copy elsewhere now", icon: "upload", disabled: !done, onClick: () => void this.uploadRemote(backup) });
    if (backup.sha256) items.push({ label: "Copy its checksum", icon: "copy", onClick: () => void this.copyChecksum(backup.sha256) });
    items.push("separator", { label: "Delete…", icon: "trash", danger: true, onClick: () => void this.deleteBackup(backup) });
    contextMenu(x, y, items, { ariaLabel: `Backup of ${madeText(backup.createdAt)}`, ...(anchor ? { anchor } : {}) });
  }

  // --------------------------------------------------------------- actions

  private async copyChecksum(checksum: string): Promise<void> {
    try {
      await navigator.clipboard.writeText(checksum);
      this.ctx.toast.success("Checksum copied");
    } catch {
      this.ctx.toast.warning("Could not access the clipboard; select the checksum manually.");
    }
  }

  private download(backup: BackupRow): void {
    if (this.readOnly || backup.downloadable === false) {
      this.ctx.toast.warning("Backup archives contain account data and are available to administrators only.");
      return;
    }
    const anchor = document.createElement("a");
    anchor.href = `/api/backups/${encodeURIComponent(backup.id)}/download`;
    anchor.download = backup.fileName || `backup-${backup.id}.tar.gz`;
    anchor.rel = "noopener";
    document.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
  }

  private async verify(backup: Backup): Promise<void> {
    if (this.denied || this.readOnly) {
      this.ctx.toast.warning(
        this.denied ? "Your access to Backup Center was changed." : "You have read-only access to Backup Center.",
      );
      return;
    }
    const body = h("div", { class: "col" }, h("p", {}, `Verifying “${backup.fileName}” checks integrity without modifying the archive.`));
    const status = h("div", { class: "small muted" }, "Running integrity check…");
    body.appendChild(status);
    const closeDialog = modal({
      within: this.ctx.root,
      title: "Verify backup",
      body,
      actions: [{ label: "Close", variant: "ghost", onClick: () => {} }],
    });
    this.lc.add(closeDialog);
    try {
      const result = await this.ctx.api.post<VerifyResponse>(`/api/backups/${encodeURIComponent(backup.id)}/verify`);
      if (this.disposed) return;
      const ok = result?.ok ?? result?.valid ?? false;
      status.textContent = ok
        ? `Integrity verified${result?.sha256 ? ` — sha256 ${result.sha256}` : ""}.`
        : `Verification failed: ${result?.reason || result?.message || "the archive did not pass the integrity check."}`;
      status.className = ok ? "small backup-verify-ok" : "small backup-verify-fail";
      if (ok) this.ctx.toast.success("Backup integrity verified");
      else this.ctx.toast.error("Backup verification failed");
    } catch (error) {
      if (this.disposed) return;
      status.textContent = `Verification failed: ${errorMessage(error)}`;
      status.className = "small backup-verify-fail";
      this.ctx.toast.error(`Verification failed: ${errorMessage(error)}`);
    }
  }


  private async openRemoteEditor(session: DialogSession): Promise<void> {
    if (this.denied || this.readOnly) {
      this.ctx.toast.warning(
        this.denied ? "Your access to Backup Center was changed." : "You have read-only access to Backup Center.",
      );
      return;
    }
    let current: BackupRemoteConfig = this.remote ?? {
      enabled: false,
      provider: "r2",
      endpoint: "",
      region: "auto",
      bucket: "",
      prefix: "rast-backups",
      accessKeyId: "",
      hasSecretKey: false,
      autoUpload: true,
      pruneRemote: true,
      lastUploadAt: null,
      lastError: null,
    };
    try {
      const res = await this.ctx.api.get<{ remote: BackupRemoteConfig }>("/api/backups/remote");
      if (res.remote) {
        current = res.remote;
        this.remote = res.remote;
      }
    } catch {
      // Fall back to cached state.
    }

    const enabled = h("input", { type: "checkbox" });
    enabled.checked = current.enabled;
    const provider = h(
      "select",
      { class: "select" },
      h("option", { value: "r2" }, "Cloudflare R2"),
      h("option", { value: "s3" }, "AWS S3"),
      h("option", { value: "b2" }, "Backblaze B2 (S3-compatible)"),
      h("option", { value: "minio" }, "MinIO / Self-hosted S3"),
      h("option", { value: "custom" }, "Other S3-compatible"),
    );
    provider.value = current.provider || "r2";
    const endpoint = h("input", {
      class: "input",
      type: "url",
      value: current.endpoint,
      placeholder: "https://<account-id>.r2.cloudflarestorage.com",
    });
    const region = h("input", {
      class: "input",
      type: "text",
      value: current.region || "auto",
      placeholder: "auto",
    });
    const bucket = h("input", {
      class: "input",
      type: "text",
      value: current.bucket,
      placeholder: "my-server-backups",
    });
    const prefix = h("input", {
      class: "input",
      type: "text",
      value: current.prefix,
      placeholder: "rast-backups",
    });
    const accessKeyId = h("input", {
      class: "input",
      type: "text",
      value: current.accessKeyId,
      placeholder: "Access Key ID",
      autocomplete: "off",
    });
    const secretAccessKey = h("input", {
      class: "input",
      type: "password",
      value: "",
      placeholder: current.hasSecretKey ? "Saved (leave blank to keep existing key)" : "Secret Access Key",
      autocomplete: "new-password",
    });
    const autoUpload = h("input", { type: "checkbox" });
    autoUpload.checked = current.autoUpload;
    const pruneRemote = h("input", { type: "checkbox" });
    pruneRemote.checked = current.pruneRemote;

    provider.addEventListener("change", () => {
      if (provider.value === "r2") {
        endpoint.placeholder = "https://<account-id>.r2.cloudflarestorage.com";
        if (!region.value) region.value = "auto";
      } else if (provider.value === "s3") {
        endpoint.placeholder = "https://s3.ap-southeast-1.amazonaws.com";
        if (region.value === "auto") region.value = "ap-southeast-1";
      } else if (provider.value === "b2") {
        endpoint.placeholder = "https://s3.us-west-004.backblazeb2.com";
      } else {
        endpoint.placeholder = "https://minio.example.com:9000";
      }
    });

    const statusLine = h("div", { class: "small", role: "status", style: "min-height:18px;" });
    const buildPayload = () => ({
      enabled: enabled.checked,
      provider: provider.value,
      endpoint: endpoint.value.trim(),
      region: region.value.trim() || "auto",
      bucket: bucket.value.trim(),
      prefix: prefix.value.trim(),
      accessKeyId: accessKeyId.value.trim(),
      secretAccessKey: secretAccessKey.value.trim() || undefined,
      autoUpload: autoUpload.checked,
      pruneRemote: pruneRemote.checked,
    });

    const testBtn = h(
      "button",
      { class: "btn btn-ghost btn-sm", type: "button" },
      iconSvg("check", 14),
      document.createTextNode("Test connection"),
    );
    testBtn.addEventListener("click", async () => {
      testBtn.disabled = true;
      statusLine.className = "small muted";
      statusLine.textContent = "Testing S3 / R2 connection…";
      try {
        const res = await this.ctx.api.post<{ ok: boolean; detail?: string }>("/api/backups/remote/test", buildPayload());
        statusLine.className = "small";
        statusLine.style.color = "var(--ok)";
        statusLine.textContent = res.detail || "Connection succeeded.";
      } catch (err) {
        statusLine.className = "small";
        statusLine.style.color = "var(--danger)";
        statusLine.textContent = errorMessage(err);
      } finally {
        testBtn.disabled = false;
      }
    });

    const body = h(
      "div",
      { class: "col" },
      h(
        "p",
        { class: "small muted" },
        "Replicate full-server backups off-site so snapshots survive total server wipe or ransomware. Secret Access Key is encrypted at rest with the server master key.",
      ),
      h("label", { class: "row", style: "gap:8px;align-items:center;" }, enabled, h("span", {}, "Enable off-site S3 / R2 backup")),
      h(
        "div",
        { class: "backup-schedule-grid" },
        h("label", { class: "field" }, h("span", { class: "field-label" }, "Provider"), provider),
        h("label", { class: "field" }, h("span", { class: "field-label" }, "Region"), region),
        h("label", { class: "field" }, h("span", { class: "field-label" }, "Endpoint URL"), endpoint),
        h("label", { class: "field" }, h("span", { class: "field-label" }, "Bucket name"), bucket),
        h("label", { class: "field" }, h("span", { class: "field-label" }, "Folder prefix (optional)"), prefix),
        h("label", { class: "field" }, h("span", { class: "field-label" }, "Access Key ID"), accessKeyId),
      ),
      h("label", { class: "field" }, h("span", { class: "field-label" }, "Secret Access Key"), secretAccessKey),
      h("label", { class: "row", style: "gap:8px;align-items:center;" }, autoUpload, h("span", { class: "small" }, "Automatically upload every new backup to S3 / R2")),
      h("label", { class: "row", style: "gap:8px;align-items:center;" }, pruneRemote, h("span", { class: "small" }, "Automatically delete expired objects on S3 / R2 when retention (1–7 days) prunes them")),
      h("div", { class: "row", style: "gap:10px;align-items:center;margin-top:4px;" }, testBtn, statusLine),
    );

    const close = modal({
      session,
      within: this.ctx.root,
      title: "Off-site backup (S3 / Cloudflare R2)",
      body,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: () => {} },
        {
          label: "Save off-site target",
          variant: "primary",
          keepOpen: true,
          onClick: async () => {
            try {
              const res = await this.ctx.api.put<{ remote: BackupRemoteConfig }>("/api/backups/remote", buildPayload());
              this.remote = res.remote;
              close();
              this.ctx.toast.success(res.remote.enabled ? "Off-site S3 / R2 backup saved and enabled" : "Off-site backup settings saved");
              this.render();
            } catch (err) {
              statusLine.className = "small";
              statusLine.style.color = "var(--danger)";
              statusLine.textContent = errorMessage(err);
            }
          },
        },
      ],
    });
    this.lc.add(close);
  }

  private async uploadRemote(backup: Backup): Promise<void> {
    if (this.denied || this.readOnly) return;
    this.ctx.toast.info(`Uploading “${backup.fileName || backup.id}” to S3 / R2…`);
    try {
      const res = await this.ctx.api.post<{ ok: boolean; upload?: { bucket: string; key: string; sizeBytes: number } }>(
        `/api/backups/${encodeURIComponent(backup.id)}/upload-remote`,
      );
      if (this.disposed) return;
      const target = res.upload ? `s3://${res.upload.bucket}/${res.upload.key}` : "S3 / R2";
      this.ctx.toast.success(`Uploaded to ${target}`);
      void this.loadBackups();
    } catch (err) {
      if (this.disposed) return;
      this.ctx.toast.error(`Off-site upload failed: ${errorMessage(err)}`);
    }
  }

  private async openTestRestorePicker(): Promise<void> {
    if (this.denied || this.readOnly) {
      this.ctx.toast.warning(
        this.denied ? "Your access to Backup Center was changed." : "You have read-only access to Backup Center.",
      );
      return;
    }
    const completed = this.backups.filter((b) => b.status === "done");
    if (completed.length === 0) {
      this.ctx.toast.warning("No completed backup archives are available to test yet.");
      return;
    }
    const first = completed[0];
    if (!first) return;
    if (completed.length === 1) {
      await this.testRestore(first);
      return;
    }
    const select = h("select", { class: "select", ariaLabel: "Select backup archive to test" });
    for (const item of completed) {
      const label = `${item.fileName || item.id} (${formatBytes(item.sizeBytes)} · ${formatDateTime(item.createdAt)})`;
      select.appendChild(h("option", { value: item.id }, label));
    }
    const body = h(
      "div",
      { class: "col" },
      h(
        "p",
        { class: "small muted" },
        "Choose a backup archive to run an isolated restore drill. RAST extracts the archive to a temporary sandbox, verifies every SHA-256 checksum, restores the SQLite database, and checks table integrity without touching live data.",
      ),
      h("label", { class: "field" }, h("span", { class: "field-label" }, "Backup archive"), select),
    );
    const close = modal({
      within: this.ctx.root,
      title: "Test restore",
      body,
      actions: [
        { label: "Cancel", variant: "ghost", onClick: () => {} },
        {
          label: "Run test restore",
          variant: "primary",
          onClick: () => {
            const chosen = completed.find((b) => b.id === select.value) ?? first;
            void this.testRestore(chosen);
          },
        },
      ],
    });
    this.lc.add(close);
  }

  private async testRestore(backup: Backup): Promise<void> {
    if (this.denied || this.readOnly) {
      this.ctx.toast.warning(
        this.denied ? "Your access to Backup Center was changed." : "You have read-only access to Backup Center.",
      );
      return;
    }
    const resultHost = h(
      "div",
      { class: "col" },
      h("div", { class: "spinner-wrap" }, h("span", { class: "spinner" }), "Running isolated restore drill…"),
    );
    const body = h(
      "div",
      { class: "col" },
      h(
        "p",
        { class: "small muted" },
        `Simulates restoring “${backup.fileName}” into a disposable temporary sandbox: extracts every entry, verifies SHA-256 checksums, restores the SQLite database, runs PRAGMA integrity_check, and reads core tables without touching live server data.`,
      ),
      resultHost,
    );
    const closeDialog = modal({
      within: this.ctx.root,
      title: "Test restore",
      body,
      wide: true,
      actions: [{ label: "Close", variant: "primary", onClick: () => {} }],
    });
    this.lc.add(closeDialog);
    try {
      const report = await this.ctx.api.post<TestRestoreResponse>(
        `/api/backups/${encodeURIComponent(backup.id)}/test-restore`,
      );
      if (this.disposed) return;
      clear(resultHost);

      const ok = Boolean(report?.ok);
      const duration = typeof report?.durationMs === "number" ? ` in ${report.durationMs} ms` : "";
      resultHost.appendChild(
        banner(
          ok ? "info" : "error",
          ok ? `Restore drill passed${duration}` : "Restore drill failed",
          ok
            ? "This backup archive extracted cleanly and restored into an isolated sandbox with valid data. Live data was not modified."
            : report?.error || "One or more checks failed during the isolated restore drill.",
        ),
      );

      if (Array.isArray(report?.steps) && report.steps.length > 0) {
        const list = h("div", { class: "backup-drill-steps" });
        for (const step of report.steps) {
          list.appendChild(
            h(
              "div",
              { class: `backup-drill-step ${step.ok ? "is-ok" : "is-fail"}` },
              h(
                "span",
                { class: "backup-drill-step-icon" },
                iconSvg(step.ok ? "check" : "warning", 15),
              ),
              h(
                "div",
                { class: "backup-drill-step-body" },
                h("div", { class: "backup-drill-step-label" }, step.label),
                h("div", { class: "small muted" }, step.detail),
              ),
            ),
          );
        }
        resultHost.appendChild(list);
      }

      if (Array.isArray(report?.warnings) && report.warnings.length > 0) {
        for (const warning of report.warnings) {
          resultHost.appendChild(banner("warning", "Warning", warning));
        }
      }

      if (ok) this.ctx.toast.success("Test restore passed");
      else this.ctx.toast.error("Test restore failed");
    } catch (error) {
      if (this.disposed) return;
      clear(resultHost);
      resultHost.appendChild(
        banner("error", "Test restore failed", errorMessage(error)),
      );
      this.ctx.toast.error(`Test restore failed: ${errorMessage(error)}`);
    }
  }

  private async deleteBackup(backup: Backup): Promise<void> {
    if (this.denied || this.readOnly) {
      this.ctx.toast.warning(
        this.denied ? "Your access to Backup Center was changed." : "You have read-only access to Backup Center.",
      );
      return;
    }
    const confirmed = await confirmDialog({
      title: "Delete backup archive",
      message: `Delete “${backup.fileName || backup.id}” and its archive file? This cannot be undone. Other backups are not affected.`,
      confirmLabel: "Delete archive",
      danger: true,
      requireTyped: "DELETE",
      session: this.ctx.dialog("backup-delete", { id: backup.id }),
    });
    if (!confirmed) return;
    try {
      await this.ctx.api.del(`/api/backups/${encodeURIComponent(backup.id)}`);
      this.ctx.toast.success("Backup deleted");
      await this.loadBackups();
    } catch (error) {
      this.ctx.toast.error(`Could not delete backup: ${errorMessage(error)}`);
    }
  }

  // --------------------------------------------------------- create dialog

  private async openCreateDialog(): Promise<void> {
    if (this.denied || this.readOnly) {
      this.ctx.toast.warning(
        this.denied ? "Your access to Backup Center was changed." : "You have read-only access to Backup Center.",
      );
      return;
    }
    if (this.unavailable) {
      this.ctx.toast.warning("Backup creation is not available on this server yet.");
      return;
    }
    const selected = new Set<string>(["db", "config", "system"]);
    const createChecks: { id: string; checkbox: HTMLInputElement }[] = [];
    const scopeRows: HTMLElement[] = SCOPES.map((scope) => {
      const checkbox = h("input", { type: "checkbox", ariaLabel: scope.label });
      checkbox.checked = selected.has(scope.id);
      checkbox.addEventListener("change", () => {
        if (checkbox.checked) selected.add(scope.id);
        else selected.delete(scope.id);
      });
      createChecks.push({ id: scope.id, checkbox });
      return h(
        "label",
        { class: "backup-scope-option" },
        checkbox,
        h("span", {}, h("span", { class: "backup-scope-option-title" }, scope.label), h("span", { class: "small muted" }, scope.description)),
      );
    });
    const fullDrBtn = h(
      "button",
      { class: "btn btn-ghost btn-xs", type: "button", style: "margin-bottom:6px;align-self:flex-start;" },
      iconSvg("shield", 13),
      document.createTextNode("Full Disaster Recovery (select all 5 scopes)"),
    );
    fullDrBtn.addEventListener("click", () => {
      for (const entry of createChecks) {
        entry.checkbox.checked = true;
        selected.add(entry.id);
      }
    });
    scopeRows.unshift(fullDrBtn);
    const noteInput = h("textarea", {
      class: "textarea backup-note-input",
      placeholder: "Optional note (e.g. before upgrading to 2.x)",
      rows: 2,
    });
    noteInput.maxLength = 200;
    const validation = formError("");
    const progress = progressBar();
    progress.el.classList.add("hidden");
    const progressLabel = h("div", { class: "small muted" });
    const body = h(
      "div",
      { class: "col" },
      h("p", { class: "small muted" }, "Select what to include. The archive is written to the backup directory on the server; download it afterwards from the list."),
      h("div", { class: "backup-scope-options" }, ...scopeRows),
      h(
        "label",
        { class: "field" },
        h("span", { class: "field-label" }, "Note"),
        noteInput,
        h("span", { class: "field-hint" }, "Up to 200 characters."),
      ),
      progress.el,
      progressLabel,
      validation,
    );
    let submitting = false;
    const closeCreate = modal({
      title: "Create backup",
      body,
      wide: true,
      session: this.ctx.dialog("backup-create"),
      onClose: () => {
        this.activeModalClose = null;
      },
      actions: [
        { label: "Cancel", variant: "ghost", onClick: () => {} },
        {
          label: "Start backup",
          variant: "primary",
          keepOpen: true,
          onClick: async (closeDialog) => {
            if (submitting) return;
            validation.textContent = "";
            if (selected.size === 0) {
              validation.textContent = "Select at least one scope to back up.";
              return;
            }
            submitting = true;
            progress.el.classList.remove("hidden");
            progress.update(0.05);
            progressLabel.textContent = "Queuing backup job…";
            try {
              const response = await this.ctx.api.post<CreateBackupResponse>("/api/backups", {
                scope: [...selected],
                note: noteInput.value.trim(),
              });
              if (response?.jobId) {
                const outcome = await watchJob(this.ctx, this.lc, response.jobId, (update) => {
                  progress.update(jobProgressFraction(update));
                  progressLabel.textContent = jobProgressLabel(update) || "Creating backup…";
                });
                if (outcome.status === "done") {
                  progress.update(1);
                  closeDialog();
                  await this.loadBackups();
                  return;
                }
                progress.setError(true);
                validation.textContent =
                  outcome.status === "failed" ? `Backup failed: ${outcome.error ?? "unknown error"}` : "Backup was cancelled.";
                progressLabel.textContent = "";
                submitting = false;
                return;
              }
              this.ctx.toast.success("Backup requested");
              closeDialog();
              await this.loadBackups();
            } catch (error) {
              progress.setError(true);
              validation.textContent = `Backup failed: ${errorMessage(error)}`;
              progressLabel.textContent = "";
              submitting = false;
            }
          },
        },
      ],
    });
    this.activeModalClose = closeCreate;
  }

  // ------------------------------------------------------- schedule editor

  private async openScheduleEditor(): Promise<void> {
    if (this.denied || this.readOnly) {
      this.ctx.toast.warning(
        this.denied ? "Your access to Backup Center was changed." : "You have read-only access to Backup Center.",
      );
      return;
    }
    if (this.unavailable) {
      this.ctx.toast.warning("The backup schedule API is not available on this server yet.");
      return;
    }
    if (this.scheduleError) {
      this.ctx.toast.error(`Could not load the current schedule: ${errorMessage(this.scheduleError)}`);
      return;
    }
    const current = this.schedule;
    if (!current) return;

    const enabled = h("input", { type: "checkbox" });
    enabled.checked = Boolean(current.enabled);
    const frequency = h("select", { class: "select", ariaLabel: "Backup frequency" });
    for (const entry of FREQUENCIES) {
      const option = h("option", { value: entry.value }, entry.label);
      if (entry.value === current.frequency) option.selected = true;
      frequency.appendChild(option);
    }
    const time = h("input", { class: "input", type: "time", value: normalizeTime(current.timeOfDay) });
    const weekday = h("select", { class: "select", ariaLabel: "Weekday" });
    WEEKDAYS.forEach((label, index) => {
      const option = h("option", { value: String(index) }, label);
      if (index === current.weekday) option.selected = true;
      weekday.appendChild(option);
    });
    const currentDays = Math.min(MAX_FREE_RETENTION_DAYS, Math.max(1, current.retentionDays ?? MAX_FREE_RETENTION_DAYS));
    const retentionDays = h("select", { class: "select", ariaLabel: "Keep backups for (days)" });
    for (let d = 1; d <= MAX_FREE_RETENTION_DAYS; d++) {
      const label =
        d === 1
          ? "1 day (minimal storage)"
          : d === 3
            ? "3 days (recommended for small disks)"
            : d === MAX_FREE_RETENTION_DAYS
              ? `${d} days (maximum)`
              : `${d} days`;
      const opt = h("option", { value: String(d) }, label);
      if (d === currentDays) opt.selected = true;
      retentionDays.appendChild(opt);
    }

    const retention = h("input", {
      class: "input",
      type: "number",
      min: "1",
      max: String(MAX_FREE_RETENTION_COUNT),
      step: "1",
      value: String(Math.min(MAX_FREE_RETENTION_COUNT, Math.max(1, current.retentionCount || 7))),
    });
    const scopeChecks = SCOPES.map((scope) => {
      const checkbox = h("input", { type: "checkbox", ariaLabel: scope.label });
      checkbox.checked = current.scopes.includes(scope.id);
      return { scope, checkbox };
    });
    const validation = formError("");
    const conflict = h("div", { class: "realtime-conflict hidden", role: "status", ariaLive: "polite" });
    this.scheduleEditorConflict = conflict;
    this.scheduleEditorDirty = false;
    const markDirty = (): void => {
      this.scheduleEditorDirty = true;
    };
    for (const control of [enabled, frequency, time, weekday, retentionDays, retention, ...scopeChecks.map((entry) => entry.checkbox)]) {
      control.addEventListener("change", markDirty);
      control.addEventListener("input", markDirty);
    }
    const timeField = h("label", { class: "field backup-time-field" }, h("span", { class: "field-label" }, "Time of day"), time);
    const weekdayField = h("label", { class: "field backup-weekday-field" }, h("span", { class: "field-label" }, "Weekday"), weekday);
    const syncVisibility = () => {
      const freq = frequency.value;
      timeField.classList.toggle("hidden", freq === "hourly");
      weekdayField.classList.toggle("hidden", freq !== "weekly");
    };
    frequency.addEventListener("change", syncVisibility);
    syncVisibility();

    const body = h(
      "div",
      { class: "col" },
      h(
        "label",
        { class: "checkbox backup-enable-row" },
        enabled,
        h("span", {}, "Enable scheduled backups"),
      ),
      h(
        "div",
        { class: "backup-form-grid" },
        h("label", { class: "field" }, h("span", { class: "field-label" }, "Frequency"), frequency),
        timeField,
        weekdayField,
        h(
          "label",
          { class: "field" },
          h("span", { class: "field-label" }, "Keep backups for"),
          retentionDays,
          h(
            "span",
            { class: "field-hint" },
            "Older automatic backups are deleted by themselves (up to 7 days).",
          ),
        ),
        h(
          "label",
          { class: "field" },
          h("span", { class: "field-label" }, "Max archives kept"),
          retention,
          h("span", { class: "field-hint" }, `Automatic backups kept at most: 1 to ${MAX_FREE_RETENTION_COUNT}.`),
        ),
      ),
      h(
        "div",
        { class: "field" },
        h("span", { class: "field-label" }, "Scopes"),
        (() => {
          const allBtn = h(
            "button",
            { class: "btn btn-ghost btn-xs", type: "button", style: "margin-bottom:6px;align-self:flex-start;" },
            iconSvg("shield", 13),
            document.createTextNode("Select Full Disaster Recovery (all 5 scopes)"),
          );
          allBtn.addEventListener("click", () => {
            for (const entry of scopeChecks) entry.checkbox.checked = true;
            this.scheduleEditorDirty = true;
            validation.textContent = "";
          });
          return allBtn;
        })(),
        h(
          "div",
          { class: "backup-scope-options" },
          ...scopeChecks.map(({ scope, checkbox }) =>
            h(
              "label",
              { class: "backup-scope-option" },
              checkbox,
              h("span", {}, h("span", { class: "backup-scope-option-title" }, scope.label), h("span", { class: "small muted" }, scope.description)),
            ),
          ),
        ),
      ),
      h(
        "div",
        { class: "backup-retention-note small muted" },
        "Only backups the schedule made are deleted by themselves. The ones you make stay until you delete them.",
      ),
      conflict,
      validation,
    );

    const closeSchedule = modal({
      title: "Backup schedule",
      body,
      wide: true,
      session: this.ctx.dialog("backup-schedule"),
      onClose: () => {
        this.scheduleEditorConflict = null;
        this.scheduleEditorDirty = false;
        this.activeModalClose = null;
      },
      actions: [
        { label: "Cancel", variant: "ghost", onClick: () => {} },
        {
          label: "Save schedule",
          variant: "primary",
          keepOpen: true,
          onClick: async (closeDialog) => {
            validation.textContent = "";
            const scopes = scopeChecks.filter((entry) => entry.checkbox.checked).map((entry) => entry.scope.id);
            if (scopes.length === 0) {
              validation.textContent = "Select at least one scope.";
              return;
            }
            const retentionDaysValue = Number(retentionDays.value);
            if (!Number.isInteger(retentionDaysValue) || retentionDaysValue < 1 || retentionDaysValue > MAX_FREE_RETENTION_DAYS) {
              validation.textContent = `Retention period must be between 1 and ${MAX_FREE_RETENTION_DAYS} days.`;
              return;
            }
            const retentionValue = Number(retention.value);
            if (!Number.isInteger(retentionValue) || retentionValue < 1 || retentionValue > MAX_FREE_RETENTION_COUNT) {
              validation.textContent = `Max archives must be between 1 and ${MAX_FREE_RETENTION_COUNT}.`;
              return;
            }
            const timeValue = frequency.value === "hourly" ? normalizeTime(time.value || "00:00") : time.value;
            if (!/^\d{2}:\d{2}$/.test(timeValue)) {
              validation.textContent = "Choose a valid time of day.";
              return;
            }
            const payload = {
              enabled: enabled.checked,
              frequency: frequency.value,
              timeOfDay: timeValue,
              weekday: Number(weekday.value),
              retentionDays: retentionDaysValue,
              retentionCount: retentionValue,
              scopes,
            };
            try {
              await this.ctx.api.put("/api/backups/schedule", payload);
              this.ctx.toast.success("Backup schedule saved");
              closeDialog();
              await this.loadSchedule();
            } catch (error) {
              validation.textContent = `Could not save schedule: ${errorMessage(error)}`;
            }
          },
        },
      ],
    });
    this.activeModalClose = closeSchedule;
  }

  // --------------------------------------------------------- restore guide

  private async openRestoreGuide(backup: BackupRow, session: DialogSession): Promise<void> {
    if (this.readOnly || backup.downloadable === false) {
      this.ctx.toast.warning("The restore guide is available to administrators only.");
      return;
    }
    const stepsHost = h("div", { class: "backup-restore-steps" }, h("div", { class: "spinner-wrap" }, h("span", { class: "spinner" }), "Loading restore guide…"));
    const body = h(
      "div",
      { class: "col" },
      banner(
        "warning",
        "Restore is an offline operation",
        "RAST does not perform an online restore from the web UI. Stop the service first, run the CLI restore command as the rast user, then start the service again. Keep the current data directory backed up before restoring.",
      ),
      stepsHost,
    );
    const close = modal({
      session,
      within: this.ctx.root,
      title: `Restore guide — ${backup.fileName || backup.id}`,
      body,
      wide: true,
      actions: [
        { label: "Download archive", variant: "ghost", onClick: () => this.download(backup) },
        { label: "Close", variant: "primary", onClick: () => {} },
      ],
    });
    this.lc.add(close);
    try {
      const guide = await this.ctx.api.get<RestoreGuideResponse>("/api/backups/restore-guide", {
        backupId: backup.id,
      });
      const steps = Array.isArray(guide?.steps) ? guide.steps : [];
      clear(stepsHost);
      if (steps.length > 0) {
        if (guide?.warning) {
          stepsHost.appendChild(banner("warning", "Application data is not covered", guide.warning));
        }
        stepsHost.appendChild(renderSteps(steps));
        if (guide?.rollback) {
          stepsHost.appendChild(banner("warning", "Rollback and schema compatibility", guide.rollback));
        }
        stepsHost.appendChild(
          h(
            "div",
            { class: "small muted backup-restore-fallback" },
            "Always follow the command names for your installation. The archive must be readable by the rast service user.",
          ),
        );
      } else {
        stepsHost.appendChild(fallbackSteps(backup));
      }
    } catch (error) {
      clear(stepsHost);
      if (isUnavailableError(error)) {
        stepsHost.appendChild(
          h("div", { class: "small muted" }, `The server has no restore guide yet (${unavailableReason(error)}). Use the manual steps below.`),
        );
      }
      stepsHost.appendChild(fallbackSteps(backup));
    }
  }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

function normalizeTime(value: string | undefined): string {
  if (!value) return "03:00";
  const match = /^(\d{1,2}):(\d{2})/.exec(value);
  if (!match) return "03:00";
  const hours = Math.min(23, Math.max(0, Number(match[1])));
  const minutes = Math.min(59, Math.max(0, Number(match[2])));
  return `${String(hours).padStart(2, "0")}:${String(minutes).padStart(2, "0")}`;
}

function backupStatusClass(status: string): string {
  switch (status) {
    case "done":
      return "ok";
    case "running":
      return "warn";
    case "failed":
      return "error";
    default:
      return "";
  }
}

function renderSteps(steps: RestoreStep[]): HTMLElement {
  const list = h("ol", { class: "backup-restore-list" });
  for (const step of steps) {
    if (typeof step === "string") {
      list.appendChild(h("li", {}, h("span", {}, step)));
      continue;
    }
    const item = h("li", {});
    if (step.title) item.appendChild(h("div", { class: "backup-restore-step-title" }, step.title));
    const text = step.text ?? step.message ?? step.detail;
    if (text) item.appendChild(h("div", { class: "small muted" }, text));
    if (step.command) item.appendChild(h("pre", { class: "code backup-command" }, step.command));
    list.appendChild(item);
  }
  return list;
}

function fallbackSteps(backup: Backup): HTMLElement {
  const fileName = backup.fileName || `${backup.id}.tar.gz`;
  const list = h("ol", { class: "backup-restore-list" });
  list.appendChild(
    h(
      "li",
      {},
      h("div", { class: "backup-restore-step-title" }, "Download the archive"),
      h("div", { class: "small muted" }, `Save “${fileName}” to the server (for example /var/lib/rast/backups/).`),
    ),
  );
  list.appendChild(
    h(
      "li",
      {},
      h("div", { class: "backup-restore-step-title" }, "Stop the RAST service"),
      h("pre", { class: "code backup-command" }, "sudo systemctl stop rast"),
    ),
  );
  list.appendChild(
    h(
      "li",
      {},
      h("div", { class: "backup-restore-step-title" }, "Restore from the archive (offline)"),
      h(
        "pre",
        { class: "code backup-command" },
        `sudo -u rast rast restore --from /var/lib/rast/backups/${fileName}`,
      ),
      h("div", { class: "small muted" }, "The service must be stopped. RAST never runs this command from the web UI."),
    ),
  );
  list.appendChild(
    h(
      "li",
      {},
      h("div", { class: "backup-restore-step-title" }, "Start the service and verify"),
      h("pre", { class: "code backup-command" }, "sudo systemctl start rast"),
      h("div", { class: "small muted" }, `Archive created ${formatDate(backup.createdAt)} · size ${formatBytes(backup.sizeBytes)}.`),
    ),
  );
  return list;
}

// ---------------------------------------------------------------------------

export async function mountBackup(ctx: AppContext): Promise<void> {
  const app = new BackupCenterApp(ctx);
  await app.start();
}
