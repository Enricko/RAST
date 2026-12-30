// Persistent Notification Center service: syncs with `/api/notifications`,
// streams `notification.created` / `notification.changed` over SSE, feeds
// bottom-right popups, and tracks Do Not Disturb state.

import { ANNOUNCE_GRACE_MS, isAnnounced } from "./announced-jobs";
import { accountPrefs } from "./prefs";
import type { ApiClient } from "./api";
import type { EventStream } from "./sse";
import type { ToastCenter, ToastKind, ToastSinkPayload } from "./toast";

export interface NotificationItem {
  id: string;
  appId: string;
  appName: string;
  kind: ToastKind;
  title: string;
  body: string;
  actionApp: string | null;
  actionParams: unknown;
  read: boolean;
  readAt: number | null;
  createdAt: number;
}

export interface NotifyRequest {
  title: string;
  body?: string;
  kind?: ToastKind;
  appId?: string;
  appName?: string;
  actionApp?: string;
  actionParams?: unknown;
  /** Persist to server history (default true). */
  persist?: boolean;
  /** Show popup even if Do Not Disturb is active. */
  forcePopup?: boolean;
}

interface NotificationState {
  items: NotificationItem[];
  unreadCount: number;
  dnd: boolean;
  loaded: boolean;
}

type Listener = (state: NotificationState) => void;

const DND_STORAGE_SLOT = "rast.notifications.dnd.v1";
const MAX_LOCAL_ITEMS = 200;

const readDnd = (): boolean => accountPrefs.getItem(DND_STORAGE_SLOT) === "1";

export class NotificationService {
  private items: NotificationItem[] = [];
  private unreadCount = 0;
  private dnd = readDnd();
  private loaded = false;
  private sessionId: string | null = null;
  private readonly listeners = new Set<Listener>();
  private readonly disposers: Array<() => void> = [];
  private readonly recentlyPosted = new Map<string, number>();

  constructor(
    private readonly api: ApiClient,
    private readonly events: EventStream,
    private readonly toast: ToastCenter,
    private readonly openApp: (appId: string, params?: unknown) => void,
  ) {
    // Wire every ToastCenter call into server-backed history automatically.
    this.toast.setSink(
      (payload) => void this.persistFromToast(payload),
      () => this.dnd,
    );

    this.disposers.push(
      accountPrefs.on(DND_STORAGE_SLOT, () => {
        if (this.dnd === readDnd()) return;
        this.dnd = readDnd();
        this.emit();
      }),
      this.events.on("hello", (event) => {
        const data = event.data as { sessionId?: string } | null;
        if (data?.sessionId) this.sessionId = data.sessionId;
      }),
    );

    this.disposers.push(
      this.events.on("notification.created", (event) => {
        const data = event.data as {
          notification?: NotificationItem;
          unreadCount?: number;
          originSessionId?: string | null;
          jobId?: string | null;
        } | null;
        const item = data?.notification;
        if (!item) return;

        const exists = this.items.some((existing) => existing.id === item.id);
        if (!exists) {
          this.items = [item, ...this.items].slice(0, MAX_LOCAL_ITEMS);
        }
        if (typeof data?.unreadCount === "number") {
          this.unreadCount = data.unreadCount;
        } else if (!exists && !item.read) {
          this.unreadCount += 1;
        }
        this.emit();

        // Avoid double popup when this exact tab just emitted the toast locally.
        const fromThisSession = Boolean(data?.originSessionId && this.sessionId && data.originSessionId === this.sessionId);
        const key = `${item.kind}|${item.appId}|${item.title}|${item.body}`;
        const postedAt = this.recentlyPosted.get(key);
        const justPostedHere = postedAt !== undefined && Date.now() - postedAt < 5000;
        if (fromThisSession || justPostedHere) return;
        const jobId = data?.jobId;
        if (!jobId) this.popUp(item);
        else {
          // The window that follows the job tells it itself, once it knows
          // which job it is.
          window.setTimeout(() => {
            if (!isAnnounced(jobId)) this.popUp(item);
          }, ANNOUNCE_GRACE_MS);
        }
      }),
    );

    this.disposers.push(
      this.events.on("notification.changed", (event) => {
        const data = event.data as { reason?: string; id?: string; unreadCount?: number } | null;
        if (!data) return;
        if (data.reason === "read" && data.id) {
          this.items = this.items.map((item) => (item.id === data.id ? { ...item, read: true, readAt: item.readAt ?? Date.now() } : item));
        } else if (data.reason === "read_all") {
          const now = Date.now();
          this.items = this.items.map((item) => ({ ...item, read: true, readAt: item.readAt ?? now }));
        } else if (data.reason === "delete" && data.id) {
          this.items = this.items.filter((item) => item.id !== data.id);
        } else if (data.reason === "clear") {
          this.items = [];
        }
        if (typeof data.unreadCount === "number") {
          this.unreadCount = data.unreadCount;
        }
        this.emit();
      }),
    );

    this.disposers.push(this.events.onResync(() => void this.refresh()));
  }

  get state(): NotificationState {
    return {
      items: this.items,
      unreadCount: this.unreadCount,
      dnd: this.dnd,
      loaded: this.loaded,
    };
  }

  subscribe(listener: Listener): () => void {
    this.listeners.add(listener);
    listener(this.state);
    return () => this.listeners.delete(listener);
  }

  async refresh(): Promise<void> {
    try {
      const response = await this.api.get<{ items: NotificationItem[]; unreadCount: number }>(
        "/api/notifications",
        { limit: 80 },
      );
      this.items = Array.isArray(response.items) ? response.items : [];
      this.unreadCount = typeof response.unreadCount === "number" ? response.unreadCount : 0;
      this.loaded = true;
      this.emit();
    } catch {
      /* keep current list when offline */
    }
  }

  /** Structured notification entry point for apps, shell and web bridges. */
  notify(request: NotifyRequest): void {
    const title = request.title.trim();
    if (!title) return;
    const body = request.body?.trim() ?? "";
    const kind: ToastKind = request.kind ?? "info";
    const appId = request.appId ?? "system";
    const appName = request.appName ?? (appId === "system" ? "RAST" : appId);

    this.toast.show(body || title, {
      title: body ? title : undefined,
      kind,
      appId,
      appName,
      actionApp: request.actionApp,
      actionParams: request.actionParams,
      persist: request.persist !== false,
      forcePopup: request.forcePopup,
      ...(request.actionApp
        ? {
            action: {
              label: "Open",
              onClick: () => this.openApp(request.actionApp!, request.actionParams ?? undefined),
            },
          }
        : {}),
    });
  }

  setDnd(on: boolean): void {
    if (this.dnd === on) return;
    this.dnd = on;
    accountPrefs.setItem(DND_STORAGE_SLOT, on ? "1" : "0");
    this.emit();
  }

  async markRead(id: string): Promise<void> {
    const target = this.items.find((item) => item.id === id);
    if (target && !target.read) {
      this.items = this.items.map((item) => (item.id === id ? { ...item, read: true, readAt: Date.now() } : item));
      this.unreadCount = Math.max(0, this.unreadCount - 1);
      this.emit();
    }
    try {
      const res = await this.api.post<{ unreadCount: number }>(`/api/notifications/${encodeURIComponent(id)}/read`);
      if (typeof res.unreadCount === "number") {
        this.unreadCount = res.unreadCount;
        this.emit();
      }
    } catch {
      /* ignore */
    }
  }

  async markAllRead(): Promise<void> {
    const now = Date.now();
    this.items = this.items.map((item) => ({ ...item, read: true, readAt: item.readAt ?? now }));
    this.unreadCount = 0;
    this.emit();
    try {
      await this.api.post("/api/notifications/read-all");
    } catch {
      /* ignore */
    }
  }

  async remove(id: string): Promise<void> {
    const target = this.items.find((item) => item.id === id);
    this.items = this.items.filter((item) => item.id !== id);
    if (target && !target.read) this.unreadCount = Math.max(0, this.unreadCount - 1);
    this.emit();
    try {
      const res = await this.api.del<{ unreadCount: number }>(`/api/notifications/${encodeURIComponent(id)}`);
      if (typeof res.unreadCount === "number") {
        this.unreadCount = res.unreadCount;
        this.emit();
      }
    } catch {
      /* ignore */
    }
  }

  async clearAll(): Promise<void> {
    this.items = [];
    this.unreadCount = 0;
    this.emit();
    try {
      await this.api.del("/api/notifications");
    } catch {
      /* ignore */
    }
  }

  dispose(): void {
    this.toast.setSink(null);
    for (const dispose of this.disposers) dispose();
    this.disposers.length = 0;
    this.listeners.clear();
  }

  private popUp(item: NotificationItem): void {
    this.toast.show(item.body || item.title, {
      title: item.body ? item.title : undefined,
      kind: item.kind,
      appId: item.appId,
      appName: item.appName,
      persist: false,
      ...(item.actionApp
        ? {
            action: {
              label: "Open",
              onClick: () => {
                void this.markRead(item.id);
                this.openApp(item.actionApp!, item.actionParams ?? undefined);
              },
            },
          }
        : {}),
    });
  }

  private async persistFromToast(payload: ToastSinkPayload): Promise<void> {
    const key = `${payload.kind}|${payload.appId}|${payload.title}|${payload.body}`;
    this.recentlyPosted.set(key, Date.now());
    if (this.recentlyPosted.size > 40) {
      const cutoff = Date.now() - 10_000;
      for (const [k, ts] of this.recentlyPosted) {
        if (ts < cutoff) this.recentlyPosted.delete(k);
      }
    }
    try {
      const res = await this.api.post<{ notification: NotificationItem; unreadCount: number }>(
        "/api/notifications",
        {
          appId: payload.appId,
          appName: payload.appName,
          kind: payload.kind,
          title: payload.title,
          body: payload.body,
          actionApp: payload.actionApp,
          actionParams: payload.actionParams,
        },
      );
      if (res.notification && !this.items.some((i) => i.id === res.notification.id)) {
        this.items = [res.notification, ...this.items].slice(0, MAX_LOCAL_ITEMS);
      }
      if (typeof res.unreadCount === "number") {
        this.unreadCount = res.unreadCount;
      }
      this.emit();
    } catch {
      /* keep desktop working even if offline */
    }
  }

  private emit(): void {
    const snapshot = this.state;
    for (const listener of [...this.listeners]) listener(snapshot);
  }
}
