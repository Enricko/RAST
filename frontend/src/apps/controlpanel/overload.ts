// Control Panel → Overload protection (administrators): the switch, the
// programs that are limited now with what to do about them, what happened
// lately, and the programs that are never limited. Follows
// `overload.changed` live; every choice counts at once.

import type { DialogSession } from "../../core/ui";
import { sharedDialog } from "../../core/shared-dialog";
import { apiErrorMessage } from "../../core/api";
import { badge, codeValue } from "../../core/components";
import { h } from "../../core/dom";
import { formatBytes, formatClock, formatDateTime, relativeTime } from "../../core/format";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog, modal } from "../../core/ui";
import "./overload.css";
import type { TabRenderContext } from "./common";
import { episodeFacts, episodeTitle, heldFacts, heldWord, statusLine, type Limited, type OverloadView, type Program } from "./overload-words";
import { checkOption, hint, liveLabel, panelSection, toolButton } from "./panel";

type Action = "end" | "free" | "never" | "restart";
type Chosen = OverloadView["never"][number];

/** A list with nothing in it, or what comes before one. */
const line = (text: string): HTMLElement => h("p", { class: "ovl-line muted" }, text);

const same = (a: Program, b: Program): boolean => a.sort === b.sort && a.name === b.name;

export async function renderOverloadTab(tab: TabRenderContext): Promise<() => void> {
  const { ctx, host, actions } = tab;
  let view = await ctx.api.get<OverloadView>("/api/overload");
  let stopped = false;
  let shown = "";
  actions.replaceChildren(liveLabel());

  const master = checkOption({ label: "Protect this server from overload", hint: " ", onChange: (on) => void turn(on) });
  const status = master.el.querySelector<HTMLElement>(".syn-hint")!;
  const helper = h("div", { class: "ovl-helper" });
  const now = h("div", {});
  const recent = h("div", {});
  const never = h("div", {});
  const page = h(
    "div",
    { class: "syn-body" },
    panelSection("Protection", [master.el, helper]),
    panelSection("Limited now", [now]),
    panelSection("Never limited", [never]),
    panelSection("Lately", [recent]),
  );

  // ---- Changes -------------------------------------------------------------

  async function save(change: { enabled?: boolean; never?: Program[]; free?: Program[] }, done: string): Promise<boolean> {
    try {
      fill(await ctx.api.put<OverloadView>("/api/overload", { enabled: view.enabled, never: programsOf(), ...change }));
      ctx.toast.success(done);
      return true;
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      void load();
      return false;
    }
  }

  async function turn(on: boolean): Promise<void> {
    if (!on) {
      const sure = await confirmDialog({
        title: "Turn overload protection off?",
        message: "One program can then take all memory and stop every other one. Programs that are limited now go on.",
        confirmLabel: "Turn off",
        danger: true,
        within: ctx.root,
      });
      if (!sure) {
        master.input.checked = true;
        return;
      }
    }
    master.input.disabled = true;
    await save({ enabled: on }, on ? "Overload protection is on" : "Overload protection is off");
    master.input.disabled = false;
  }

  const programsOf = (): Program[] => view.never.map((entry) => entry.program);

  async function act(held: Limited, action: Action, button: HTMLButtonElement): Promise<void> {
    if (action === "end" || action === "restart") {
      const sure = await confirmDialog({
        title: action === "end" ? `End ${held.who}?` : `Restart ${held.label}?`,
        message:
          action === "end"
            ? "What it has not saved is lost. The programs beside it go on."
            : "People who use it wait until it is back. What it has not saved is lost.",
        confirmLabel: action === "end" ? "End" : "Restart",
        danger: true,
        within: ctx.root,
      });
      if (!sure) return;
    }
    const buttons = button.parentElement?.querySelectorAll("button") ?? [];
    for (const one of buttons) one.disabled = true;
    try {
      fill(await ctx.api.post<OverloadView>(`/api/overload/holds/${held.id}`, { action }));
      const said: Record<Action, string> = {
        end: `${held.who} is ending`,
        restart: `${held.label} was restarted`,
        free: `${held.who} goes on for an hour. RAST steps in when nothing is left.`,
        never: `${held.label} is never limited`,
      };
      ctx.toast.success(said[action]);
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      void load();
    } finally {
      for (const one of buttons) one.disabled = false;
    }
  }

  // ---- Lists ---------------------------------------------------------------

  function heldRow(held: Limited): HTMLElement {
    const button = (label: string, action: Action, primary = false): HTMLElement => {
      const el: HTMLButtonElement = toolButton(label, () => void act(held, action, el), { primary });
      el.setAttribute("aria-label", `${label}: ${held.who}`);
      return el;
    };
    return h(
      "li",
      { class: "ovl-row", dataset: { hold: String(held.id) } },
      h(
        "span",
        { class: "ovl-main" },
        h("span", { class: "ovl-name" }, held.who, " ", badge(heldWord(held), held.way === "paused" ? "warn" : "info")),
        h("span", { class: "small muted", title: `Since ${formatDateTime(held.since)}` }, heldFacts(held)),
      ),
      held.ending
        ? null
        : h(
            "span",
            { class: "ovl-actions" },
            held.canEnd ? button("End", "end", true) : held.canRestart ? button("Restart", "restart", true) : null,
            button("Let it go on", "free"),
            // For one program inside a service, such as a test in Terminal,
            // that would free everything else in there too.
            held.canEnd ? null : button("Never limit", "never"),
          ),
    );
  }

  function drawNow(): void {
    if (!view.enabled) now.replaceChildren(line("Protection is off."));
    else if (!view.holds.length) now.replaceChildren(line("Every program has what it needs."));
    else now.replaceChildren(h("ul", { class: "ovl-list" }, ...view.holds.map(heldRow)));
  }

  function drawRecent(): void {
    if (!view.recent.length) {
      recent.replaceChildren(line("Nothing yet."));
      return;
    }
    recent.replaceChildren(
      h(
        "ul",
        { class: "ovl-list" },
        ...view.recent.map((episode) =>
          h(
            "li",
            { class: "ovl-row" },
            h("span", { class: "ovl-main" }, h("span", { class: "ovl-name" }, episodeTitle(episode)), h("span", { class: "small muted" }, episodeFacts(episode))),
            h("span", { class: "small muted ovl-when", title: formatDateTime(episode.at) }, relativeTime(episode.at)),
          ),
        ),
      ),
    );
  }

  function drawNever(): void {
    const rows = [
      ...view.free.map((entry) => ({ label: entry.label, note: `Goes on until ${formatClock(entry.until)}`, button: limitAgain(entry) })),
      ...view.never.map((entry) => ({ label: entry.label, note: "", button: removeButton(entry) })),
    ];
    const add = toolButton("Add a program", () => openChoice(), { icon: "plus" });
    add.disabled = !view.enabled;
    never.replaceChildren(
      line("RAST and the ways into this server are always left alone. Add a program that may take everything."),
      rows.length
        ? h(
            "ul",
            { class: "ovl-list" },
            ...rows.map((entry) =>
              h(
                "li",
                { class: "ovl-row" },
                h("span", { class: "ovl-main" }, h("span", { class: "ovl-name" }, entry.label), entry.note ? h("span", { class: "small muted" }, entry.note) : null),
                h("span", { class: "ovl-actions" }, entry.button),
              ),
            ),
          )
        : "",
      h("div", { class: "ovl-add" }, add),
    );
  }

  function removeButton(entry: Chosen): HTMLElement {
    const el = toolButton("Remove", () => {
      const left = programsOf().filter((program) => !same(program, entry.program));
      void save({ never: left }, `${entry.label} can be limited again`);
    });
    el.setAttribute("aria-label", `Remove ${entry.label}`);
    return el;
  }

  /** Ends the hour a program goes on. */
  function limitAgain(entry: Chosen): HTMLElement {
    const el = toolButton("Limit again", () => {
      const left = view.free.map((one) => one.program).filter((program) => !same(program, entry.program));
      void save({ free: left }, `${entry.label} can be limited again`);
    });
    el.setAttribute("aria-label", `Limit ${entry.label} again`);
    return el;
  }

  /** Pick one of the programs that run now, the biggest first. */
  const openChoice = sharedDialog(ctx, "overload-program", (_none, session) => choose(session));

  async function choose(session: DialogSession): Promise<void> {
    interface Running {
      program: Program;
      label: string;
      memory: number;
    }
    let running: Running[];
    try {
      running = (await ctx.api.get<{ items: Running[] }>("/api/overload/programs")).items;
    } catch (error) {
      ctx.toast.error(apiErrorMessage(error));
      return;
    }
    const chosen = programsOf();
    const free = running.filter((one) => !chosen.some((program) => same(program, one.program)));
    if (!free.length) {
      ctx.toast.info("Every program that runs now is on the list.");
      return;
    }
    const select = h(
      "select",
      { class: "select ovl-select", ariaLabel: "Program" },
      ...free.map((one, index) => h("option", { value: String(index) }, `${one.label} (${formatBytes(one.memory)})`)),
    ) as HTMLSelectElement;
    modal({
      session,
      title: "Never limit a program",
      within: ctx.root,
      body: h("div", { class: "ovl-dialog" }, h("p", { class: "small muted" }, "It may take all memory, disk and processor, also when other programs stop because of it."), select),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Add",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            const one = free[Number(select.value)];
            if (one && (await save({ never: [...programsOf(), one.program] }, `${one.label} is never limited`))) close();
          },
        },
      ],
    });
  }

  // ---- Showing and following -----------------------------------------------

  function fill(next: OverloadView): void {
    view = next;
    const key = JSON.stringify(next);
    if (key === shown) return;
    shown = key;
    master.input.checked = next.enabled;
    status.textContent = statusLine(next);
    status.classList.toggle("is-trouble", next.status === "trouble" || next.status === "unsupported");
    helper.replaceChildren(...(next.status === "helper" ? [hint("Turn it on once in a terminal on the server:"), codeValue("sudo rast terminal enable")] : []));
    drawNow();
    drawRecent();
    drawNever();
  }

  async function load(): Promise<void> {
    try {
      const next = await ctx.api.get<OverloadView>("/api/overload");
      if (!stopped) fill(next);
    } catch {
      // The next change or reconnect asks again.
    }
  }

  fill(view);
  host.replaceChildren(h("div", { class: "syn-page" }, page));
  const again = debounceTask(() => void load(), 150);
  const realtime = getRealtime(ctx.events);
  const ends = [realtime.on("overload.changed", () => again.run()), realtime.onResync(() => again.run())];
  // "3 minutes ago" and the hour a program goes on.
  const clock = window.setInterval(() => {
    if (document.visibilityState !== "visible") return;
    shown = "";
    fill(view);
  }, 60_000);
  return () => {
    stopped = true;
    again.cancel();
    window.clearInterval(clock);
    for (const end of ends) end();
  };
}
