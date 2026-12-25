// Control Panel → Security → Overview: what is safe and what needs a look
// (GET /api/security/advisor). Each finding has a button to the page that
// deals with it. Everything is live.

import { h } from "../../core/dom";
import { formatDateTime, formatTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import { verdict, type Check } from "./advisor-words";
import { installBox, jobTracker } from "./installer";
import { liveLabel, panelSection } from "./panel";
import type { PanelContext } from "./security";

const POLL_MS = 30_000;

interface AdvisorView {
  checkedAt: number;
  checks: Check[];
}

const ICON: Record<Check["status"], string> = { danger: "warning", warn: "warning", info: "info", ok: "check" };

export async function renderAdvisorPanel(p: PanelContext): Promise<() => void> {
  const { ctx, host, actions } = p;
  let stopped = false;
  let loading = false;
  let shown = "";
  const live = liveLabel();
  actions.replaceChildren(live);
  const body = h("div", { class: "syn-body" });
  const jobs = jobTracker(p, () => void load(true));
  host.append(body);

  const row = (check: Check): HTMLElement => {
    const { fix } = check;
    if (fix?.install) {
      return h(
        "li",
        { class: `sec-check is-${check.status}` },
        h("span", { class: "sec-check-icon" }, iconSvg(ICON[check.status], 16)),
        h("span", { class: "sec-check-text" }, h("span", { class: "sec-check-title" }, check.title), h("span", { class: "small muted" }, check.detail)),
        installBox(p, jobs, { component: fix.install, label: fix.label, jobId: fix.jobId, onStarted: () => void load(true) }),
      );
    }
    return h(
      "li",
      { class: `sec-check is-${check.status}` },
      h("span", { class: "sec-check-icon" }, iconSvg(ICON[check.status], 16)),
      h("span", { class: "sec-check-text" }, h("span", { class: "sec-check-title" }, check.title), h("span", { class: "small muted" }, check.detail)),
      fix
        ? h(
            "button",
            {
              class: "btn btn-sm",
              type: "button",
              ariaLabel: `${fix.label}: ${check.title}`,
              onClick: () => (fix.app ? ctx.openApp(fix.app) : p.open(fix.tab ?? "security", fix.section ?? undefined)),
            },
            fix.label,
          )
        : null,
    );
  };

  const draw = (view: AdvisorView): void => {
    live.lastChild!.textContent = `Live · ${formatTime(view.checkedAt)}`;
    live.title = `Updates by itself. Last look: ${formatDateTime(view.checkedAt)}`;
    // Redrawing would take the keyboard's place away for nothing.
    const next = JSON.stringify(view.checks);
    if (next === shown) return;
    shown = next;
    const { tone, text } = verdict(view.checks);
    const open = view.checks.filter((check) => check.status !== "ok");
    const fine = view.checks.filter((check) => check.status === "ok");
    body.replaceChildren(
      h(
        "div",
        { class: `sec-verdict is-${tone}`, role: "status" },
        h("span", { class: "sec-verdict-icon" }, iconSvg(tone === "ok" ? "check" : "shield", 22)),
        h("div", {}, h("div", { class: "sec-verdict-title" }, text), h("div", { class: "small muted" }, "RAST checks sign-ins, ports, certificates, updates and backups for you.")),
      ),
      ...(open.length ? [panelSection("Needs a look", [h("ul", { class: "sec-checks" }, ...open.map(row))])] : []),
      ...(fine.length ? [panelSection("Safe", [h("ul", { class: "sec-checks" }, ...fine.map(row))])] : []),
    );
  };

  async function load(again = false): Promise<void> {
    if (loading || stopped) return;
    loading = true;
    try {
      const next = await ctx.api.get<AdvisorView>("/api/security/advisor");
      if (again) shown = "";
      if (!stopped) draw(next);
    } catch {
      /* the page keeps its last look; the next one comes soon */
    } finally {
      loading = false;
    }
  }

  draw(await ctx.api.get<AdvisorView>("/api/security/advisor"));
  const realtime = getRealtime(ctx.events);
  const soon = debounceTask(() => void load(), 500);
  const poll = window.setInterval(() => {
    if (document.visibilityState === "visible") void load();
  }, POLL_MS);
  const stops = [
    ...["security.changed", "settings.changed", "user.changed", "backup.changed", "system.update"].map((kind) => realtime.on(kind, () => soon.run())),
    realtime.onResync(() => soon.run()),
  ];
  return () => {
    stopped = true;
    window.clearInterval(poll);
    soon.cancel();
    jobs.stop();
    for (const stop of stops) stop();
  };
}
