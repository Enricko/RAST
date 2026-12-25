// "Still connected?" at the top of the Control Panel after a firewall
// change. The server puts the old rules back by itself when nobody answers
// (src/security/guard.rs), so a mistake that shuts this browser out lasts a
// minute. Every administrator's open Control Panel shows the same question.

import { apiErrorMessage, ApiError } from "../../core/api";
import type { AppContext } from "../../core/app";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { getRealtime } from "../../core/realtime";
import { confirmDialog } from "../../core/ui";
import type { Pending } from "./ports-logic";
import "./guard.css";

/** The question's place, kept up to date until `stop`. */
export function guardBar(ctx: AppContext): { el: HTMLElement; stop: () => void } {
  const el = h("div", { class: "guard-slot" });
  const seconds = h("strong", { class: "guard-seconds" });
  let pending: Pending | null = null;
  let endsAt = 0;
  let busy = false;
  let stopped = false;
  let timer = 0;

  const keepButton = h("button", { class: "btn btn-sm btn-primary", type: "button", onClick: () => void answer("keep") }, "Keep") as HTMLButtonElement;
  const undoButton = h("button", { class: "btn btn-sm", type: "button", onClick: () => void answer("undo") }, "Undo now") as HTMLButtonElement;

  function set(next: Pending | null): void {
    const fresh = Boolean(next) && !pending;
    pending = next;
    window.clearInterval(timer);
    if (!next) {
      el.replaceChildren();
      return;
    }
    endsAt = Date.now() + next.secondsLeft * 1000;
    const last = next.changes[next.changes.length - 1] ?? "The firewall changed.";
    const more = next.changes.length - 1;
    el.replaceChildren(
      h(
        "div",
        { class: "guard-bar", role: "alertdialog", ariaLabel: "Still connected?" },
        h("span", { class: "guard-icon" }, iconSvg("shield", 18)),
        h(
          "div",
          { class: "guard-text" },
          h("div", { class: "guard-title" }, "Still connected?"),
          h("div", { class: "small muted" }, `${last}${more ? ` (and ${more} more)` : ""}`),
          h("div", { class: "small", ariaLive: "off" }, "The old rules return in ", seconds, " unless you keep this change."),
        ),
        h("div", { class: "guard-actions" }, undoButton, keepButton),
      ),
    );
    tick();
    timer = window.setInterval(tick, 250);
    if (fresh) keepButton.focus({ preventScroll: true });
  }

  function tick(): void {
    const left = Math.max(0, Math.ceil((endsAt - Date.now()) / 1000));
    seconds.textContent = left === 1 ? "1 second" : `${left} seconds`;
    if (left > 0 || !pending) return;
    // The server needs a moment to put the rules back.
    window.clearInterval(timer);
    keepButton.disabled = true;
    undoButton.disabled = true;
    window.setTimeout(() => {
      keepButton.disabled = false;
      undoButton.disabled = false;
      void load();
    }, 7000);
  }

  async function load(): Promise<void> {
    try {
      const next = await ctx.api.get<{ pending: Pending | null }>("/api/security/guard");
      if (!stopped) set(next.pending);
    } catch {
      /* The next event or resync asks again. */
    }
  }

  async function answer(what: "keep" | "undo", anyway = false): Promise<void> {
    if (busy) return;
    busy = true;
    keepButton.disabled = true;
    undoButton.disabled = true;
    try {
      const next = await ctx.api.post<{ pending: Pending | null }>(`/api/security/guard/${what}`, what === "keep" ? { anyway } : {});
      if (!stopped) set(next.pending);
      ctx.toast.success(what === "keep" ? "The change stays." : "The old rules are back.");
    } catch (error) {
      if (what === "keep" && !anyway && error instanceof ApiError && error.message.startsWith("This device")) {
        busy = false;
        const sure = await confirmDialog({
          title: "Keep a change that shuts you out?",
          message: "With the new rules, this device could not open RAST again. Keep them only when you have another way in.",
          confirmLabel: "Keep anyway",
          cancelLabel: "Back",
          danger: true,
          within: ctx.root,
        });
        if (sure) return await answer("keep", true);
      } else {
        ctx.toast.error(apiErrorMessage(error));
        void load();
      }
    } finally {
      busy = false;
      keepButton.disabled = false;
      undoButton.disabled = false;
    }
  }

  const realtime = getRealtime(ctx.events);
  const stops = [
    realtime.on<{ part?: string }>("security.changed", (data) => {
      if (data?.part === "guard") void load();
    }),
    realtime.onResync(() => void load()),
  ];
  void load();
  return {
    el,
    stop: () => {
      stopped = true;
      window.clearInterval(timer);
      for (const stop of stops) stop();
    },
  };
}
