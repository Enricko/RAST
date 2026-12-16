// A shell in an app's live deployment, as the app runs there: in its folder,
// as its user, with its variables and its database. For what a deployment
// does not do by itself, such as bringing the database up to date.

import { h } from "../../core/dom";
import { mountTerminal, type TerminalView } from "../applications/terminal";
import { hint, panelSection, valueRow } from "../controlpanel/panel";
import type { ProjectView, Release } from "./model";
import { emptyPage, notice, redraw, smallButton } from "./parts";
import type { Studio, TabPage } from "./studio";

/** Why no terminal opens in the app now. */
export type TerminalBlock = "new" | "pages" | "stopped";

/** The command of the app's framework that brings its database up to date;
 * null when RAST does not know it. */
export function migrateCommand(release: Pick<Release, "kind" | "command">): string | null {
  switch (release.kind) {
    case "Laravel":
      return "php artisan migrate --force";
    case "Laravel for Rust":
      return "./.rast-app migrate --force";
    case "Rails":
      return "RAILS_ENV=production bundle exec rails db:migrate";
    case "Django": {
      // The Python it runs with: the one of its .venv, when it has one.
      const [python = ""] = release.command.trim().split(/\s+/);
      return `${/(^|\/)python3?$/.test(python) ? python : "python3"} manage.py migrate`;
    }
    default:
      return null;
  }
}

/** Why no terminal opens in the app now; null when one does. */
export function terminalBlock(p: Pick<ProjectView, "deployed" | "live" | "status">): TerminalBlock | null {
  if (!p.deployed || !p.live) return "new";
  if (p.live.mode !== "server") return "pages";
  if (p.status === "stopped" || p.status === "down") return "stopped";
  return null;
}

export function terminalTab(studio: Studio, id: string): TabPage {
  const { ctx } = studio;
  const el = h("div", { class: "st-scroll is-filled" });
  const notes = h("div", { class: "st-hints" });
  const below = h("div", { class: "st-term-below" });
  const drawNotes = redraw(notes);
  const drawBelow = redraw(below);
  let term: TerminalView | null = null;
  /** The deployment the terminal opened in. */
  let opened: number | null = null;

  const start = (p: ProjectView): HTMLButtonElement => smallButton("Start", (button) => studio.act(button, () => studio.change(p.id, "/start")), { icon: "play", primary: true });

  function blocked(p: ProjectView, why: TerminalBlock): HTMLElement {
    switch (why) {
      case "new":
        return emptyPage({
          icon: "terminal",
          title: "Nothing runs yet",
          text: "The terminal opens in the live deployment, once the app is deployed.",
          action: p.status === "deploying" || p.runBy ? null : smallButton("Deploy", (button) => studio.act(button, () => studio.deploy(p.id)), { icon: "upload", primary: true }),
        });
      case "pages":
        return emptyPage({ icon: "terminal", title: "These are pages", text: "RAST serves this app's pages itself. Apps with a server of their own have a terminal here." });
      case "stopped":
        return emptyPage({ icon: "terminal", title: p.status === "down" ? `${p.name} ended by itself` : `${p.name} is stopped`, text: p.runBy ? `${p.runByName ?? "The app package"} starts it; the terminal opens in it then.` : "Start it to open a terminal in it.", action: p.runBy ? null : start(p) });
    }
  }

  function notesOf(p: ProjectView): HTMLElement[] {
    const why = terminalBlock(p);
    if (why === "stopped") {
      // Start answers once the app runs: a new session can open in it then.
      const again = smallButton("Start", (button) => studio.act(button, async () => (await studio.change(p.id, "/start"), term?.restart())), { icon: "play", primary: true, title: "Start the app and open a new session in it" });
      return p.runBy ? [notice("warning", `${p.name} is stopped.`, `${p.runByName ?? "The app package"} starts it.`)] : [notice("warning", `${p.name} is stopped.`, "Start opens a new session in it too.", [again])];
    }
    if (why === "pages") return [notice("info", "The live deployment is pages.", "No program of the app's runs in it, so no new session opens.")];
    const live = p.liveRelease;
    if (opened !== null && live !== null && live !== opened) {
      return [notice("info", `Deployment #${live} is live now.`, `This terminal is in #${opened}.`, [smallButton(`Open one in #${live}`, () => term?.restart(), { icon: "terminal" })])];
    }
    return [];
  }

  async function runEachTime(command: string): Promise<void> {
    const res = await ctx.api.patch<{ project: ProjectView }>(studio.path(id), { beforeLive: command });
    studio.keep(res.project);
    ctx.toast.success("It runs in each new deployment.");
  }

  function belowOf(p: ProjectView): HTMLElement[] {
    const command = p.live ? migrateCommand(p.live) : null;
    const each = p.beforeLive;
    const rows = [
      command ? valueRow("Command", h("code", {}, command), smallButton("Type it in", () => term?.paste(command), { ghost: true, title: "Puts it at the prompt; Enter runs it" })) : null,
      each || command
        ? valueRow(
            "Each deployment",
            each ? h("code", {}, each) : "Runs nothing",
            each
              ? smallButton("Change", () => void studio.go({ page: "app", id, tab: "settings" }), { ghost: true, title: "Settings: Last command" })
              : smallButton("Run it each time", (button) => studio.act(button, () => runEachTime(command!)), { title: "As the Last command: it runs in each new deployment, after RAST keeps a copy of /data" }),
          )
        : null,
    ];
    return [
      hint("The shell runs as the app does: in its folder, with its variables and its database. What you change in the folder lasts until the next deployment; /data stays."),
      rows.some(Boolean) ? panelSection("Database migrations", rows) : null,
    ].filter((node): node is HTMLElement => node !== null);
  }

  function render(): void {
    const p = studio.find(id);
    if (!p) return;
    if (!term) {
      const why = terminalBlock(p);
      if (why) {
        el.replaceChildren(blocked(p, why));
        return;
      }
      term = mountTerminal({
        ctx,
        id,
        name: p.name,
        path: studio.path(id, "/terminal"),
        onReady: () => {
          opened = studio.find(id)?.liveRelease ?? null;
          render();
        },
      });
      el.replaceChildren(h("div", { class: "st-term" }, notes, term.el, below));
    }
    drawNotes([p.status, p.liveRelease, p.live?.mode, opened], () => notesOf(p));
    drawBelow([p.live?.kind, p.live?.command, p.beforeLive], () => belowOf(p));
  }

  render();
  return {
    el,
    update: render,
    dispose() {
      term?.dispose();
      term = null;
    },
  };
}
