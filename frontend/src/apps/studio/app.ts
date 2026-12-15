// One app's page: its name, how it is and where it opens at the top, the next
// thing to do beside that, and its tabs.

import { copyButton } from "../../core/components";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { contextMenu } from "../../core/ui";
import { tabStrip } from "../controlpanel/panel";
import { moreButton } from "./actions";
import { databaseTab } from "./database";
import { deploymentsTab } from "./deployments";
import { domainsTab } from "./domains";
import { logsTab } from "./logs";
import { addresses, releaseState, sourceText, STATUS_LABEL, statusLine, type ProjectView } from "./model";
import { overviewTab } from "./overview";
import { mark, notice, outButton, outLink, redraw, smallButton, statusText } from "./parts";
import { settingsTab } from "./settings";
import type { Page, Studio, Tab, TabPage } from "./studio";
import { terminalTab } from "./terminal";
import { variablesTab } from "./variables";

const TABS: Array<{ id: Tab; label: string }> = [
  { id: "overview", label: "Overview" },
  { id: "deployments", label: "Deployments" },
  { id: "domains", label: "Domains" },
  { id: "variables", label: "Variables" },
  { id: "database", label: "Database" },
  { id: "logs", label: "Logs" },
  { id: "terminal", label: "Terminal" },
  { id: "settings", label: "Settings" },
];

export const isTab = (value: unknown): value is Tab => TABS.some((tab) => tab.id === value);

export interface AppPage extends Page {
  id: string;
  tab(): Tab;
  show(tab: Tab, release?: number): void;
  /** Load the preview again, when it is in view. */
  reloadPreview(): boolean;
}

export function appPage(studio: Studio, id: string, first: Tab, release?: number): AppPage {
  let active: Tab = first;
  let page: TabPage & { reloadPreview?(): void };
  /** The terminal stays open while another tab is shown. */
  let terminal: TabPage | null = null;

  const head = h("header", { class: "st-head is-app" });
  const notices = h("div", { class: "st-notices" });
  const tabs = tabStrip(TABS, first, (tab) => void studio.go({ page: "app", id, tab: tab as Tab }));
  const tabsRow = h("div", { class: "st-tabs" }, tabs.el);
  const body = h("div", { class: "st-tab", role: "tabpanel" });
  const el = h("div", { class: "st-page" }, head, notices, tabsRow, body);
  const drawHead = redraw(head);
  const drawNotices = redraw(notices);

  function open(tab: Tab, of?: number): TabPage {
    switch (tab) {
      case "overview":
        return overviewTab(studio, id);
      case "deployments":
        return deploymentsTab(studio, id, of);
      case "domains":
        return domainsTab(studio, id);
      case "variables":
        return variablesTab(studio, id);
      case "database":
        return databaseTab(studio, id);
      case "logs":
        return logsTab(studio, id);
      case "terminal":
        return (terminal ??= terminalTab(studio, id));
      case "settings":
        return settingsTab(studio, id);
    }
  }

  function show(tab: Tab, of?: number): void {
    if (page !== terminal) page?.dispose?.();
    active = tab;
    page = open(tab, of);
    if (page === terminal) page.update?.();
    tabs.set(tab);
    tabs.el.querySelector(".is-active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
    body.setAttribute("aria-label", TABS.find((one) => one.id === tab)!.label);
    body.replaceChildren(page.el, ...(page.foot ? [page.foot] : []));
  }

  function renderTop(): void {
    const p = studio.find(id);
    if (!p) return;
    const address = addresses(p, window.location.origin)[0];
    drawHead([p.name, p.status, statusLine(p), address, p.deployed, p.pending, p.gitUrl, p.gitBranch, p.folder, studio.projects().length > 1], () => header(studio, p));
    drawNotices([p.name, p.status, p.latest, p.staged, p.stagingUrl, p.deployed, p.liveRelease, p.folder, p.folderError], () => noticesOf(studio, p));
    tabs.count("domains", p.domains.length);
  }

  renderTop();
  show(first, release);

  return {
    id,
    el,
    tab: () => active,
    show,
    reloadPreview() {
      page.reloadPreview?.();
      return page.reloadPreview !== undefined;
    },
    update() {
      renderTop();
      page.update?.();
    },
    dirty: () => page.dirty?.() ?? false,
    dispose: () => {
      if (page !== terminal) page.dispose?.();
      terminal?.dispose?.();
    },
  };
}

function header(studio: Studio, p: ProjectView): HTMLElement[] {
  const back = h("button", { class: "btn btn-ghost btn-icon btn-sm st-back", type: "button", title: "All web apps", ariaLabel: "All web apps" }, iconSvg("arrowLeft", 17));
  back.addEventListener("click", () => void studio.go({ page: "home" }));

  const several = studio.projects().length > 1;
  const name = several ? h("button", { class: "st-switch", type: "button", title: "Go to another web app" }, h("span", {}, p.name), iconSvg("chevronDown", 15)) : h("span", {}, p.name);
  if (several) {
    name.addEventListener("click", () => {
      const at = name.getBoundingClientRect();
      contextMenu(
        at.left,
        at.bottom,
        studio.projects().map((one) => ({ label: one.name, hint: STATUS_LABEL[one.status], checked: one.id === p.id, onClick: () => void studio.go({ page: "app", id: one.id, tab: "overview" }) })),
        { ariaLabel: "Web apps", anchor: name },
      );
    });
  }

  const [address] = addresses(p, window.location.origin);
  const line = h("p", { class: "st-head-text" }, statusText(p.status, statusLine(p)), address ? h("span", { class: "st-head-address" }, outLink(address.url, address.text), copyButton(address.url, "Copy the address")) : h("span", {}, sourceText(p)));

  const busy = p.status === "deploying";
  const waits = p.pending && p.deployed;
  const what = p.gitUrl ? `Fetch the newest commit of ${p.gitBranch}, build it and make it live` : "Copy the folder as it is now, build it and make it live";
  const deploy = smallButton(busy ? "Deploying…" : waits ? "Deploy changes" : p.deployed ? "Deploy again" : "Deploy", (button) => studio.act(button, () => studio.deploy(p.id)), {
    icon: "upload",
    primary: true,
    disabled: busy,
    title: waits ? `Saved changes wait for this. ${what}` : what,
  });
  const start = p.status === "stopped" || p.status === "down" ? smallButton("Start", (button) => studio.act(button, () => studio.change(p.id, "/start")), { icon: "play" }) : null;
  const open = p.status === "running" && address ? outButton(address.url, "Open") : null;
  return [
    back,
    mark(p.name),
    h("div", { class: "st-head-main" }, h("h2", { class: "st-title" }, name), line),
    h("div", { class: "st-head-actions" }, start, open, deploy, moreButton(studio, () => studio.find(p.id))),
  ];
}

function noticesOf(studio: Studio, p: ProjectView): HTMLElement[] {
  const out: HTMLElement[] = [];
  const log = (release: number): HTMLElement => smallButton("See its log", () => void studio.go({ page: "app", id: p.id, tab: "deployments", release }));
  if (p.folderError) out.push(notice("error", `RAST cannot read the project folder ${p.folder}.`, p.folderError));
  const failed = p.latest?.state === "failed" ? p.latest : null;
  // Without a live deployment the overview is all about the failed one.
  if (failed && p.deployed) out.push(notice("error", `Deployment #${failed.number}: ${releaseState(failed, false).toLowerCase()}. #${p.liveRelease} stays live.`, failed.error ?? "", [log(failed.number)]));
  if (p.status === "down") out.push(notice("error", `${p.name} ended by itself.`, "Its last lines are under Logs. Start runs it again.", [smallButton("See the logs", () => void studio.go({ page: "app", id: p.id, tab: "logs" }))]));
  const staged = p.staged;
  if (staged?.stage === "staged" && p.status !== "deploying") {
    out.push(
      notice("info", `Deployment #${staged.number} passed its checks and waits for you.`, p.deployed ? `Visitors get #${p.liveRelease} until you promote it.` : "Nothing is live until you promote it.", [
        p.stagingUrl ? outButton(p.stagingUrl, "Look at it") : null,
        smallButton("Promote", (button) => studio.act(button, () => studio.change(p.id, `/releases/${staged.number}/promote`)), { primary: true, icon: "upload", title: "Make this deployment live" }),
      ]),
    );
  }
  return out;
}
