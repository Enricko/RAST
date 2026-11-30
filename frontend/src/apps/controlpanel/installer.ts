// One-click installs of server components (fail2ban, ufw, CPU microcode)
// from the Security tabs: an Install button, then apt's progress live in its
// place. The server installs with POST /api/packages/components/{id}/install
// (the root helper runs apt in a unit of its own); the job's
// `job.progress` / `job.done` / `job.failed` events carry the progress, and
// `security.changed` tells every open page when it starts and ends.

import { apiErrorMessage } from "../../core/api";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { getRealtime } from "../../core/realtime";
import type { PanelContext } from "./security";

interface JobEvent {
  id?: string;
  message?: string;
  error?: string;
}

export interface JobTracker {
  /** apt's last line for a running job (and follow that job). */
  line: (jobId: string) => string | null;
  /** A job this page started (its progress shows before the next report). */
  started: (component: string, jobId: string) => void;
  startedJob: (component: string) => string | null;
  stop: () => void;
}

/**
 * Follow install jobs for a page: keep apt's last line per job, write it into
 * `[data-job-line]` elements, and call `onFinish` when one ends.
 */
export function jobTracker(p: PanelContext, onFinish: (ok: boolean) => void): JobTracker {
  const { ctx, host } = p;
  const lines = new Map<string, string>();
  /** Component → the job this page started. */
  const mine = new Map<string, string>();
  /** Jobs shown on this page. */
  const watching = new Set<string>();
  const realtime = getRealtime(ctx.events);
  const finish = (data: JobEvent | null | undefined, ok: boolean): void => {
    if (!data?.id || !watching.has(data.id)) return;
    watching.delete(data.id);
    for (const [component, id] of mine) if (id === data.id) mine.delete(component);
    if (!ok) ctx.toast.error(data.error ?? "The install stopped.");
    onFinish(ok);
  };
  const stops = [
    realtime.on<JobEvent>("job.progress", (data) => {
      if (!data?.id || !data.message) return;
      lines.set(data.id, data.message);
      for (const el of host.querySelectorAll<HTMLElement>(`[data-job-line="${CSS.escape(data.id)}"]`)) el.textContent = data.message;
    }),
    realtime.on<JobEvent>("job.done", (data) => finish(data, true)),
    realtime.on<JobEvent>("job.failed", (data) => finish(data, false)),
  ];
  return {
    line: (jobId) => {
      watching.add(jobId);
      return lines.get(jobId) ?? null;
    },
    started: (component, jobId) => {
      mine.set(component, jobId);
      watching.add(jobId);
    },
    startedJob: (component) => mine.get(component) ?? null,
    stop: () => {
      for (const stop of stops) stop();
    },
  };
}

/** An Install button, or the install's live progress while it runs. */
export function installBox(
  p: PanelContext,
  jobs: JobTracker,
  options: { component: string; label: string; jobId: string | null; note?: string; onStarted?: () => void },
): HTMLElement {
  const { ctx } = p;
  const jobId = options.jobId ?? jobs.startedJob(options.component);
  if (jobId) {
    return h(
      "div",
      { class: "syn-install", role: "status", ariaLive: "polite" },
      h("span", { class: "spinner" }),
      h(
        "span",
        { class: "syn-install-text" },
        h("strong", {}, `${options.label.replace(/^Install /, "Installing ")}…`),
        h("span", { class: "small muted", dataset: { jobLine: jobId } }, jobs.line(jobId) ?? "Starting apt"),
      ),
    );
  }
  const button = h("button", { class: "btn btn-primary btn-sm", type: "button" }, iconSvg("download", 14), options.label) as HTMLButtonElement;
  button.addEventListener("click", async () => {
    button.disabled = true;
    try {
      const { jobId: started } = await ctx.api.post<{ jobId: string }>(`/api/packages/components/${encodeURIComponent(options.component)}/install`);
      jobs.started(options.component, started);
      options.onStarted?.();
    } catch (error) {
      button.disabled = false;
      ctx.toast.error(apiErrorMessage(error));
    }
  });
  return h("div", { class: "syn-install" }, button, options.note ? h("span", { class: "small muted" }, options.note) : null);
}
