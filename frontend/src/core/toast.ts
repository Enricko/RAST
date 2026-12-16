// In-desktop notifications: stacked, prioritised, deduplicated bottom-right toasts
// wired into the persistent Notification Center.

import { h } from "./dom";

export type ToastKind = "info" | "success" | "error" | "warning";

export interface ToastOptions {
  kind?: ToastKind;
  /** Optional bold heading; when omitted, `message` is shown as the main line. */
  title?: string;
  /** Originating app id/name shown as a subtle badge and recorded in history. */
  appId?: string;
  appName?: string;
  /** Optional app to open when the user clicks the notification in history. */
  actionApp?: string;
  actionParams?: unknown;
  /** Persist to the server Notification Center (default false — toasts are ephemeral UI feedback; use `ctx.notify` for real notifications). */
  persist?: boolean;
  /** Show popup even when Do Not Disturb is active. */
  forcePopup?: boolean;
  /** 0 keeps the toast until dismissed. */
  timeoutMs?: number;
  action?: { label: string; onClick: () => void };
}

export interface ToastSinkPayload {
  appId: string;
  appName: string;
  kind: ToastKind;
  title: string;
  body: string;
  actionApp?: string;
  actionParams?: unknown;
}

interface ToastRecord {
  el: HTMLElement;
  kind: ToastKind;
  key: string;
  count: number;
  countEl: HTMLElement;
  timer: number | undefined;
  timeoutMs: number;
  startedAt: number;
  remaining: number;
  dismiss(): void;
}

const PRIORITY: Record<ToastKind, number> = { error: 0, warning: 1, success: 2, info: 3 };
const HOVER_PAUSE = true;

/** Whether a toast should also be recorded in the persistent Notification Center. */
export function shouldPersistToast(options: Pick<ToastOptions, "persist"> = {}): boolean {
  return options.persist === true;
}

export class ToastCenter {
  private readonly container: HTMLElement;
  private readonly records: ToastRecord[] = [];
  private readonly maxVisible: number;
  private sink: ((payload: ToastSinkPayload) => void) | null = null;
  private muted: () => boolean = () => false;

  constructor(parent: HTMLElement, options: { maxVisible?: number } = {}) {
    this.maxVisible = Math.max(1, options.maxVisible ?? 4);
    this.container = h("div", {
      class: "toast-center",
      role: "region",
      ariaLabel: "Notifications",
    });
    this.container.setAttribute("aria-live", "polite");
    parent.appendChild(this.container);
  }

  /** Connect the persistent Notification Center sink and Do Not Disturb check. */
  setSink(sink: ((payload: ToastSinkPayload) => void) | null, isMuted?: () => boolean): void {
    this.sink = sink;
    if (isMuted) this.muted = isMuted;
  }

  /**
   * Create a lightweight per-app view of this ToastCenter so every
   * `ctx.toast.*` call from an app automatically carries its app identity
   * into both the bottom-right popup and the Notification Center.
   */
  forApp(appId: string, appName: string): ToastCenter {
    const parent = this;
    const withApp = (options?: ToastOptions): ToastOptions => ({
      ...options,
      appId: options?.appId ?? appId,
      appName: options?.appName ?? appName,
      actionApp: options?.actionApp ?? appId,
    });
    return {
      show: (message: string, options?: ToastOptions) => parent.show(message, withApp(options)),
      info: (message: string, options?: ToastOptions) => parent.info(message, withApp(options)),
      success: (message: string, options?: ToastOptions) => parent.success(message, withApp(options)),
      error: (message: string, options?: ToastOptions) => parent.error(message, withApp(options)),
      warning: (message: string, options?: ToastOptions) => parent.warning(message, withApp(options)),
      clear: () => parent.clear(),
      setSink: (s, m) => parent.setSink(s, m),
      forApp: (id, name) => parent.forApp(id, name),
    } as ToastCenter;
  }

  show(message: string, options: ToastOptions = {}): () => void {
    const kind = options.kind ?? "info";
    const title = options.title?.trim() || message;
    const body = options.title?.trim() ? message : "";
    const appId = options.appId ?? "system";
    const appName = options.appName ?? (appId === "system" ? "RAST" : appId);

    if (shouldPersistToast(options) && this.sink) {
      this.sink({
        appId,
        appName,
        kind,
        title,
        body,
        ...(options.actionApp ? { actionApp: options.actionApp } : {}),
        ...(options.actionParams !== undefined ? { actionParams: options.actionParams } : {}),
      });
    }

    // Respect Do Not Disturb: keep recording in history, skip popup unless error/forced.
    if (this.muted() && !options.forcePopup && kind !== "error") {
      return () => undefined;
    }

    const dedupeKey = `${kind}|${appId}|${title}|${body}`;
    const existing = this.records.find(
      (record) => record.key === dedupeKey && !record.el.classList.contains("toast-leaving"),
    );
    if (existing) {
      existing.count += 1;
      existing.countEl.textContent = `${existing.count}`;
      existing.countEl.hidden = false;
      this.restartTimer(existing);
      return () => existing.dismiss();
    }

    const dot = h("div", { class: "toast-dot" });
    const countEl = h("span", { class: "toast-count", hidden: true });
    const headerRow = h(
      "div",
      { class: "toast-head" },
      h("span", { class: "toast-app" }, appName),
      countEl,
    );
    const titleEl = h("div", { class: body ? "toast-title" : "toast-message" }, title);
    const bodyEl = body ? h("div", { class: "toast-body" }, body) : null;
    const content = h("div", { class: "toast-content" }, headerRow, titleEl, bodyEl);
    const toast = h(
      "div",
      {
        class: `toast toast-${kind}`,
        role: kind === "error" || kind === "warning" ? "alert" : "status",
      },
      dot,
      content,
    );

    let removed = false;
    const record: ToastRecord = {
      el: toast,
      kind,
      key: dedupeKey,
      count: 1,
      countEl,
      timer: undefined,
      timeoutMs: options.timeoutMs ?? (kind === "error" ? 9000 : kind === "warning" ? 6500 : 4800),
      startedAt: 0,
      remaining: 0,
      dismiss: () => dismiss(),
    };

    if (options.action) {
      const btn = h("button", { class: "toast-action", type: "button" }, options.action.label);
      btn.addEventListener("click", () => {
        options.action?.onClick();
        dismiss();
      });
      toast.appendChild(btn);
    }
    const close = h(
      "button",
      { class: "toast-close", type: "button", ariaLabel: "Dismiss notification" },
      "×",
    );
    close.addEventListener("click", () => dismiss());
    toast.appendChild(close);

    const dismiss = () => {
      if (removed) return;
      removed = true;
      if (record.timer !== undefined) window.clearTimeout(record.timer);
      toast.classList.add("toast-leaving");
      window.setTimeout(() => {
        toast.remove();
        const index = this.records.indexOf(record);
        if (index >= 0) this.records.splice(index, 1);
      }, 180);
    };

    // Insert by priority: high-priority toasts at the top of the stack.
    const index = this.records.findIndex((other) => PRIORITY[other.kind] > PRIORITY[kind]);
    if (index < 0) {
      this.records.push(record);
      this.container.appendChild(toast);
    } else {
      this.records.splice(index, 0, record);
      this.container.insertBefore(toast, this.container.children[index] ?? null);
    }

    this.trim();
    this.restartTimer(record);
    if (HOVER_PAUSE) {
      toast.addEventListener("pointerenter", () => this.pause(record));
      toast.addEventListener("pointerleave", () => this.restartTimer(record));
      toast.addEventListener("focusin", () => this.pause(record));
      toast.addEventListener("focusout", () => this.restartTimer(record));
    }
    return () => dismiss();
  }

  info(message: string, options?: ToastOptions): void {
    this.show(message, { ...options, kind: "info" });
  }

  success(message: string, options?: ToastOptions): void {
    this.show(message, { ...options, kind: "success" });
  }

  error(message: string, options?: ToastOptions): void {
    this.show(message, { ...options, kind: "error" });
  }

  warning(message: string, options?: ToastOptions): void {
    this.show(message, { ...options, kind: "warning" });
  }

  clear(): void {
    for (const record of [...this.records]) record.dismiss();
  }

  private trim(): void {
    while (this.records.length > this.maxVisible) {
      let victim = this.records.find((record) => record.kind === "info" || record.kind === "success");
      victim ??= this.records.find((record) => record.kind === "warning");
      victim ??= this.records[0];
      if (!victim) break;
      victim.dismiss();
      const index = this.records.indexOf(victim);
      if (index < 0) break;
      this.records.splice(index, 1);
    }
  }

  private pause(record: ToastRecord): void {
    if (record.timer === undefined) return;
    window.clearTimeout(record.timer);
    record.timer = undefined;
    const elapsed = Date.now() - record.startedAt;
    record.remaining = Math.max(0, record.remaining - elapsed);
  }

  private restartTimer(record: ToastRecord): void {
    if (record.timer !== undefined) window.clearTimeout(record.timer);
    record.timer = undefined;
    if (record.timeoutMs <= 0) return;
    if (record.remaining <= 0) record.remaining = record.timeoutMs;
    record.startedAt = Date.now();
    record.timer = window.setTimeout(() => record.dismiss(), record.remaining);
  }
}
