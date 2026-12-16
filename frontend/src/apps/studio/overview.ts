// What an app is and how it does: the running deployment's steps and log
// while there is one, the live app in a small screen, and the facts beside it.

import { copyButton, segmented } from "../../core/components";
import { h } from "../../core/dom";
import { formatBytes, formatDateTime, formatPercent, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { errorMessage } from "../../core/ui";
import { panelSection, valueRow } from "../controlpanel/panel";
import { openFolder } from "./actions";
import { databaseServerName, openInPhpMyAdmin } from "./database";
import { BUILD_EVERY, readBuildLog } from "./deployments";
import { addresses, deploySteps, releaseState, repositoryName, shortCommit, tookText, type Detected, type ProjectView, type Release, type ViewportMode } from "./model";
import { copyLog, logView, notice, outLink, poll, redraw, smallButton, stepsLine, type LogView, type Redraw } from "./parts";
import type { Studio, TabPage } from "./studio";

/** How wide the screens are that the preview stands for. */
const SCREEN: Record<ViewportMode, { w: number; h: number }> = { desktop: { w: 1280, h: 800 }, tablet: { w: 820, h: 1100 }, mobile: { w: 390, h: 780 } };
const STATS_EVERY = 5000;

export const VISIBILITY: Record<ProjectView["visibility"], string> = {
  public: "Everyone with the address",
  auth: "People signed in to RAST",
  private: "Only its owner",
};

interface Stat {
  name: string;
  cpuPercent: number;
  memoryBytes: number;
  memoryLimitBytes: number;
}

export function overviewTab(studio: Studio, id: string): TabPage & { reloadPreview(): void } {
  const { ctx } = studio;
  const body = h("div", { class: "st-scroll" });
  const progress = h("div", {});
  const hints = h("div", { class: "st-hints" });
  const screen = previewScreen(studio, id);
  const facts = h("div", { class: "st-facts" });
  const cpu = h("span", {}, "Measuring…");
  const memory = h("span", {}, "Measuring…");
  const main = h("div", { class: "st-overview" }, screen.el, facts);
  body.append(progress, hints, main);
  const drawHints = redraw(hints);
  const drawFacts = redraw(facts);
  /** The deployment above all that; its log stays in place while what is
   * around it goes on. */
  let shown: { number: number; log: LogView; section: HTMLElement; time: HTMLElement; before: Redraw; after: Redraw } | null = null;
  let disposed = false;

  // ---------------------------------------------------------- a deployment

  async function readLog(r: Release): Promise<void> {
    const into = shown?.log;
    if (!into) return;
    try {
      into.set(await readBuildLog(studio, id, r.number, r.state === "building"));
    } catch (error) {
      if (!into.shown()) into.set(errorMessage(error));
    }
  }

  /** The one that runs, or the first ones that failed. */
  function shownRelease(p: ProjectView): Release | null {
    const r = p.latest;
    if (!r) return null;
    return p.status === "deploying" || (r.state === "failed" && !p.deployed) ? r : null;
  }

  function renderProgress(p: ProjectView): void {
    const r = shownRelease(p);
    if (!r) {
      shown = null;
      progress.replaceChildren();
      return;
    }
    if (shown?.number !== r.number) {
      const log = logView(`Build log of deployment #${r.number}`);
      const [before, after] = [h("div", { class: "st-progress-part" }), h("div", { class: "st-progress-part" })];
      const section = h("section", { class: "st-progress" }, before, h("div", { class: "st-log-box" }, log.el, copyLog(log)), after);
      shown = { number: r.number, log, section, time: h("span", { class: "st-app-sub" }), before: redraw(before), after: redraw(after) };
      progress.replaceChildren(section);
    }
    const { section, time, before, after } = shown;
    const failed = r.state === "failed";
    const [state, steps] = [releaseState(r, r.number === p.liveRelease), deploySteps(p, r)];
    section.classList.toggle("is-failed", failed);
    time.textContent = tookText(r, Date.now());
    before([state, steps, r.error], () => [
      h("div", { class: "st-progress-head" }, h("h3", {}, `Deployment #${r.number}`), h("span", { class: "st-progress-state" }, state), time),
      stepsLine(steps),
      failed && r.error ? h("p", { class: "st-error" }, r.error) : null,
    ]);
    after([failed, p.deployed], () => [
      failed ? h("p", { class: "syn-hint" }, "Change the project or its Settings, then deploy again.") : p.deployed ? h("p", { class: "syn-hint" }, "Visitors get the live deployment until this one works.") : null,
    ]);
  }

  // ---------------------------------------------------------- facts

  function renderHints(p: ProjectView): void {
    const name = p.status === "running" && p.visibility === "public" && !p.runBy ? p.showsErrors : null;
    drawHints(name, () => [
      name
        ? notice("warning", `${name} is on, so errors show visitors the app's code and settings.`, "Passwords can be among them. Turn it off for an app that everyone can open.", [
            smallButton("Turn it off", (button) => studio.act(button, () => turnOff(p, name)), { title: `Sets ${name} to false in Variables` }),
          ])
        : null,
    ]);
  }

  async function turnOff(p: ProjectView, name: string): Promise<void> {
    const { env } = await ctx.api.get<{ env: Record<string, string> }>(studio.path(p.id, "/env"));
    const res = await ctx.api.put<{ project: ProjectView }>(studio.path(p.id, "/env"), { env: { ...env, [name]: "false" } });
    studio.keep(res.project);
    ctx.toast.success(`${name} is false from the next deployment.`);
  }

  function factsOf(p: ProjectView): HTMLElement[] {
    const live = p.deployed ? p.live : null;
    const open = addresses(p, window.location.origin);
    // The app package that runs an app has its settings; Web Apps has its deployments.
    const to = (tab: "domains" | "settings" | "deployments" | "database" | "variables", label: string): HTMLElement | null => (p.runBy && tab !== "deployments" ? null : smallButton(label, () => void studio.go({ page: "app", id, tab }), { ghost: true }));
    const sections: HTMLElement[] = [];
    const waiting = p.domains.filter((d) => d.state !== "live");
    if (open.length) {
      sections.push(
        panelSection("Opens at", [
          ...open.map((a) => h("div", { class: "syn-field st-address" }, outLink(a.url, a.text), copyButton(a.url, `Copy ${a.url}`))),
          waiting.length ? h("div", { class: "syn-field st-address" }, h("span", { class: "st-status" }, h("span", { class: "st-dot is-staged" }), h("span", {}, waiting.length === 1 ? `${waiting[0]!.domain} waits` : `${waiting.length} domains wait`)), to("domains", "See why")) : null,
          valueRow("For", VISIBILITY[p.visibility], to("settings", "Change")),
        ]),
      );
    }
    if (live) {
      sections.push(
        panelSection("Live deployment", [
          valueRow("Number", h("span", { title: formatDateTime(live.createdAt) }, `#${live.number}, ${relativeTime(live.createdAt)} by ${live.createdBy}`), to("deployments", "All")),
          valueRow("Runs as", live.kind || (live.mode === "server" ? "A server of its own" : "Pages")),
          sourceRow(p, live),
          p.database ? valueRow("Database", `${p.database.name} on ${databaseServerName(p.database.server)}`, openInPhpMyAdmin(ctx, p)) : null,
        ]),
      );
    } else {
      sections.push(foundSection(p, to("settings", "Change")));
    }
    if (p.status === "running" && live?.mode === "server") sections.push(panelSection("Right now", [valueRow("Processor", cpu), valueRow("Memory", memory)]));
    return sections;
  }

  function sourceRow(p: ProjectView, live?: Release): HTMLElement {
    if (p.gitUrl) {
      const commit = live?.commit ? `, commit ${shortCommit(live.commit)}` : "";
      const parent = p.previewOf ? studio.projects().find((one) => one.id === p.previewOf) : undefined;
      const handed = p.filesFrom ? `, handed over by ${p.filesFromName ?? "an app package"}` : "";
      const preview = parent ? ` A preview of ${parent.name}, made by ${p.madeByName ?? "an app package"}.` : "";
      return valueRow("From", h("span", {}, outLink(p.gitUrl, repositoryName(p.gitUrl)), ` (${p.gitBranch}${commit}${handed})${preview}`));
    }
    if (!p.folder) return valueRow("From", `Files that ${p.runByName ?? "an app package"} sent`);
    return valueRow("From", p.folder, smallButton("Open", () => openFolder(studio, p), { ghost: true, title: "Open the project's folder" }));
  }

  /** Before the first deployment: what RAST will do. */
  function foundSection(p: ProjectView, change: HTMLElement | null): HTMLElement {
    const found = p.detected;
    const next = p.nextDatabase;
    return panelSection(p.latest ? "The project" : "Ready to deploy", [
      sourceRow(p),
      ...(found || p.gitUrl || p.onServer ? planRows(found, p) : []),
      next ? valueRow("Database", `${next.name} on ${databaseServerName(next.server)}`) : null,
      valueRow("For", VISIBILITY[p.visibility], change),
    ]);
  }

  // ---------------------------------------------------------- all of it

  function update(): void {
    const p = studio.find(id);
    if (!p) return;
    renderProgress(p);
    renderHints(p);
    // The latest deployment is the one above.
    drawFacts([{ ...p, latest: p.latest !== null }, p.live && relativeTime(p.live.createdAt)], () => factsOf(p));
    const stays = p.deployed && !p.stopped && p.live !== null && p.status !== "down";
    screen.show(stays ? p : null, p.deployed && p.stopped ? "It is stopped. Start it to see it here." : p.status === "down" ? "It ended by itself. Start it to see it here." : "");
    main.classList.toggle("is-alone", !screen.visible());
    const r = shownRelease(p);
    if (r) void readLog(r);
  }

  const stops = [
    // The stages in between are not announced.
    poll(ctx, BUILD_EVERY, async () => {
      const p = studio.find(id);
      if (p?.status !== "deploying") return;
      const res = await ctx.api.get<{ project: ProjectView }>(studio.path(id));
      if (!disposed) studio.keep(res.project);
    }),
    poll(ctx, STATS_EVERY, measure),
  ];

  async function measure(): Promise<void> {
    const p = studio.find(id);
    if (p?.status !== "running" || p.live?.mode !== "server") return;
    const { items } = await ctx.api.get<{ items: Stat[] }>("/api/docker/stats");
    const one = items.find((item) => item.name === `rast-web-${id}-${p.liveRelease}`);
    if (!one || disposed) return;
    cpu.textContent = `${formatPercent(one.cpuPercent, 1)} of one core`;
    memory.textContent = one.memoryLimitBytes ? `${formatBytes(one.memoryBytes)} of ${formatBytes(one.memoryLimitBytes)}` : formatBytes(one.memoryBytes);
  }

  update();
  void measure().catch(() => undefined);
  return {
    el: body,
    update,
    reloadPreview: () => screen.reload(),
    dispose() {
      disposed = true;
      screen.dispose();
      for (const stop of stops) stop();
    },
  };
}

/** What RAST will build and start. */
export function planRows(found: Detected | null, p?: Pick<ProjectView, "mode" | "buildCommand" | "command" | "publicDir">): HTMLElement[] {
  const build = p?.buildCommand || found?.buildCommand || "";
  const start = p?.command || found?.command || "";
  const pages = p?.publicDir || found?.publicDir || "";
  const code = (text: string): HTMLElement => h("code", { class: "st-code" }, text);
  if (!found && !build && !start) return [valueRow("What it is", "RAST finds out when it is deployed")];
  return [
    valueRow("What it is", found?.kind ?? "Your own commands"),
    ...(build ? [valueRow("Build", code(build))] : []),
    ...(start ? [valueRow("Start", code(start))] : []),
    ...(pages ? [valueRow("Pages in", code(pages))] : []),
  ];
}

// ------------------------------------------------------------ the preview

interface Screen {
  el: HTMLElement;
  show(p: ProjectView | null, why: string): void;
  visible(): boolean;
  reload(): void;
  dispose(): void;
}

/** The live app in a small screen: a whole desktop, tablet or phone page,
 * made smaller to fit. */
function previewScreen(studio: Studio, id: string): Screen {
  const stage = h("div", { class: "st-stage" });
  const sizes = segmented<ViewportMode>({
    ariaLabel: "Screen",
    value: studio.viewport,
    items: [
      { value: "desktop", label: "Desktop" },
      { value: "tablet", label: "Tablet" },
      { value: "mobile", label: "Phone" },
    ],
    onChange: (mode) => {
      studio.viewport = mode;
      fit();
    },
  });
  const reload = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "Load the preview again", ariaLabel: "Load the preview again" }, iconSvg("refresh", 15));
  reload.addEventListener("click", () => load());
  const bar = h("div", { class: "st-screen-bar" }, sizes.el, reload);
  const el = h("section", { class: "st-screen", ariaLabel: "Preview" }, bar, stage);
  let frame: HTMLIFrameElement | null = null;
  let of = "";
  let nonce = 0;

  function load(): void {
    const p = studio.find(id);
    if (frame && p) frame.src = `${p.previewUrl}?_r=${Date.now()}${++nonce}`;
  }

  function fit(): void {
    sizes.setValue(studio.viewport);
    if (!frame) return;
    const device = SCREEN[studio.viewport];
    const [w, height] = [stage.clientWidth, stage.clientHeight];
    if (!w || !height) return;
    const wide = studio.viewport === "desktop";
    // A desktop page fills the width; a tablet or phone stands in the middle.
    const scale = wide ? Math.min(1, w / device.w) : Math.min(1, height / device.h, w / device.w);
    frame.style.width = `${wide ? Math.ceil(w / scale) : device.w}px`;
    frame.style.height = `${Math.ceil(height / scale)}px`;
    frame.style.transform = `scale(${scale})`;
    frame.style.left = wide ? "0" : `${Math.max(0, (w - device.w * scale) / 2)}px`;
    stage.classList.toggle("is-device", !wide);
  }
  const watcher = new ResizeObserver(fit);
  watcher.observe(stage);

  return {
    el,
    visible: () => !el.hidden,
    show(p, why) {
      el.hidden = !p && !why;
      bar.hidden = !p;
      if (!p) {
        frame = null;
        of = "";
        stage.replaceChildren(...(why ? [h("p", { class: "st-stage-text" }, why)] : []));
        return;
      }
      // The same deployment stays as it is: someone may be using it.
      const key = `${p.id}:${p.liveRelease}`;
      if (key === of && frame) {
        fit();
        return;
      }
      of = key;
      frame = h("iframe", { class: "st-frame", title: `Preview of ${p.name}` });
      frame.setAttribute("sandbox", "allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads");
      stage.replaceChildren(frame);
      fit();
      load();
    },
    reload: load,
    dispose: () => watcher.disconnect(),
  };
}
