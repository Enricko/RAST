// An app's deployments: each with its state, its build log under it, and the
// way back to the one before.

import { h } from "../../core/dom";
import { formatBytes, formatDateTime, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { errorMessage } from "../../core/ui";
import { canRollBack, deploySteps, releaseState, shortCommit, tookText, type ProjectView, type Release } from "./model";
import { copyLog, emptyPage, logView, outButton, poll, rowList, smallButton, stepsLine, type ListRow, type LogView } from "./parts";
import type { Studio, TabPage } from "./studio";

/** How often a running deployment and its log are read again. */
export const BUILD_EVERY = 2000;

interface Releases {
  items: Release[];
  live: number | null;
  diskBytes: number;
}

export async function readBuildLog(studio: Studio, id: string, release: number, building: boolean): Promise<string> {
  const res = await studio.ctx.api.get<{ log: string }>(studio.path(id, `/releases/${release}/log`));
  return res.log.trim() || (building ? "Copying the project…" : "This deployment had nothing to build.");
}

export function deploymentsTab(studio: Studio, id: string, release?: number): TabPage {
  const body = h("div", { class: "st-scroll" }, h("p", { class: "st-none" }, "Reading the deployments…"));
  const list = h("div", { class: "st-list" });
  const drawRows = rowList(list);
  const used = h("p", { class: "st-none" });
  /** How long the running deployment has been going on. */
  const clock = h("span", {});
  let data: Releases | null = null;
  let open: number | null = release ?? null;
  let log: LogView | null = null;
  let disposed = false;

  async function load(): Promise<void> {
    try {
      data = await studio.ctx.api.get<Releases>(studio.path(id, "/releases"));
    } catch (error) {
      if (!data && !disposed) body.replaceChildren(h("p", { class: "st-none" }, errorMessage(error)));
      return;
    }
    if (disposed) return;
    render();
    await readLog();
  }

  async function readLog(): Promise<void> {
    const one = data?.items.find((r) => r.number === open);
    if (!one || !log) return;
    const into = log;
    try {
      into.set(await readBuildLog(studio, id, one.number, one.state === "building"));
    } catch (error) {
      if (!into.shown()) into.set(errorMessage(error));
    }
  }

  function toggle(number: number): void {
    open = open === number ? null : number;
    log = null;
    render();
    void readLog();
  }

  function render(): void {
    const p = studio.find(id);
    if (!p || !data) return;
    if (!data.items.length) {
      body.replaceChildren(emptyPage({ icon: "layers", title: "No deployments yet", text: "Each deploy is listed here with its build log, and with a way back to the one before." }));
      return;
    }
    // The open log keeps its place while its row is drawn again.
    const logTop = log?.el.scrollTop ?? 0;
    if (open !== null && !log) log = logView(`Build log of deployment #${open}`);
    const running = data.items.find((r) => r.state === "building");
    if (running) clock.textContent = tookText(running, Date.now());
    used.textContent = `RAST keeps the live deployment and the one before it. With the app's data they use ${formatBytes(data.diskBytes)}.`;
    drawRows(data.items.map((r) => releaseRow(p, r)));
    if (!list.isConnected) body.replaceChildren(list, used);
    if (log && log.el.scrollTop !== logTop) log.el.scrollTop = logTop;
  }

  function releaseRow(p: ProjectView, r: Release): ListRow {
    const building = r.state === "building";
    const about = [relativeTime(r.createdAt), `by ${r.createdBy}`, r.commit ? `commit ${shortCommit(r.commit)}` : "", r.kind, r.finishedAt ? `took ${tookText(r, Date.now())}` : "", r.files ? "" : "no longer kept", building ? "for " : ""].filter(Boolean).join(" · ");
    const steps = building ? deploySteps(p, r) : null;
    return {
      id: String(r.number),
      shows: [r, about, steps, open === r.number, data!.live, p.deployed, p.status, p.staged?.number, p.stagingUrl, p.name, p.runBy],
      make: () => rowOf(p, r, about, steps),
    };
  }

  function rowOf(p: ProjectView, r: Release, about: string, steps: ReturnType<typeof deploySteps> | null): HTMLElement {
    const live = r.number === data!.live && p.deployed;
    const tone = r.state === "building" ? "deploying" : r.state === "failed" ? "failed" : live ? "running" : r.state === "staged" && r.files ? "staged" : "new";
    const busy = p.status === "deploying";
    const actions: Array<HTMLElement | null> = [];
    if (r.state === "staged" && r.stage === "staged" && p.staged?.number === r.number) {
      actions.push(
        p.stagingUrl ? outButton(p.stagingUrl, "Look at it", { title: "Look at this deployment before it goes live" }) : null,
        p.runBy ? null : smallButton("Promote", (button) => studio.act(button, () => studio.change(p.id, `/releases/${r.number}/promote`)), { icon: "upload", primary: true, disabled: busy, title: "Make this deployment live" }),
      );
    }
    // An app package makes the releases of an app it runs live itself.
    if (!p.runBy && canRollBack(r, p.deployed ? data!.live : null)) {
      actions.push(
        smallButton(
          "Roll back",
          (button) =>
            studio.act(button, async () => {
              await studio.change(p.id, `/releases/${r.number}/activate`);
              studio.ctx.toast.success(`Deployment #${r.number} of ${p.name} is live.`);
            }),
          { icon: "restore", disabled: busy, title: "Make this deployment live again, with the database it had" },
        ),
      );
    }
    const expanded = open === r.number;
    const toggleBtn = h(
      "button",
      { class: "st-row-open", type: "button", ariaExpanded: expanded, title: r.files ? "Its build log" : "Its files and log are gone", disabled: !r.files },
      h("span", { class: `st-dot is-${tone}` }),
      h("span", { class: "st-row-text" }, h("strong", {}, `#${r.number}  ${releaseState(r, live)}`), h("span", { class: "st-app-sub" }, h("span", { title: formatDateTime(r.createdAt) }, about, steps ? clock : null))),
    );
    toggleBtn.addEventListener("click", () => toggle(r.number));
    // The same press as the row's, after its buttons: in line with the others'.
    const chevron = h("button", { class: "st-chevron st-row-chevron", type: "button", tabIndex: -1, ariaHidden: true }, r.files ? iconSvg("chevronDown", 15) : null);
    if (r.files) chevron.addEventListener("click", () => toggle(r.number));
    else chevron.disabled = true;
    const copy = expanded && log ? copyLog(log) : null;
    return h(
      "div",
      { class: `st-item${expanded ? " is-open" : ""}` },
      h("div", { class: "st-row" }, toggleBtn, actions.length ? h("div", { class: "st-row-actions" }, ...actions) : null, chevron),
      steps ? h("div", { class: "st-row-more" }, stepsLine(steps)) : null,
      r.error ? h("p", { class: "st-row-more st-error" }, r.error) : null,
      expanded && log ? h("div", { class: "st-row-more st-log-box" }, log.el, copy) : null,
    );
  }

  const stop = poll(studio.ctx, BUILD_EVERY, async () => {
    if (studio.find(id)?.status === "deploying") await load();
  });
  void load();
  return {
    el: body,
    update: () => void load(),
    dispose() {
      disposed = true;
      stop();
    },
  };
}
