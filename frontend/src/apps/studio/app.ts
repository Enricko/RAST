// One app's page: its name, how it is and where it opens at the top, the next
// thing to do beside that, and its tabs: Web Apps' own, then the ones that
// other apps the account may open add (see core/web-app-tabs.ts).

import { copyButton } from "../../core/components";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { contextMenu } from "../../core/ui";
import { webAppTabsOf, type WebAppTabContext, type WebAppTabDefinition, type WebAppTabInstance } from "../../core/web-app-tabs";
import { tabStrip } from "../controlpanel/panel";
import { onPackageAppsChanged } from "../registry";
import { moreButton, takeBack } from "./actions";
import { databaseTab } from "./database";
import { deploymentsTab } from "./deployments";
import { domainsTab } from "./domains";
import { logsTab } from "./logs";
import { addresses, releaseState, sourceText, STATUS_LABEL, statusLine, type ProjectView } from "./model";
import { overviewTab } from "./overview";
import { mark, notice, outButton, outLink, redraw, smallButton, statusText } from "./parts";
import { settingsTab } from "./settings";
import type { OwnTab, Page, Studio, Tab, TabPage } from "./studio";
import { terminalTab } from "./terminal";
import { variablesTab } from "./variables";

const TABS: Array<{ id: OwnTab; label: string }> = [
  { id: "overview", label: "Overview" },
  { id: "deployments", label: "Deployments" },
  { id: "domains", label: "Domains" },
  { id: "variables", label: "Variables" },
  { id: "database", label: "Database" },
  { id: "logs", label: "Logs" },
  { id: "terminal", label: "Terminal" },
  { id: "settings", label: "Settings" },
];

/** What Web Apps shows of an app that an app package runs: its settings are that app's. */
const SHOWN_TABS: readonly OwnTab[] = ["overview", "deployments", "logs", "terminal"];

const isOwnTab = (value: unknown): value is OwnTab => TABS.some((tab) => tab.id === value);

/** The tabs that the apps this account may open add to an app's page. */
export const addedTabs = (studio: Pick<Studio, "ctx">): WebAppTabDefinition[] => webAppTabsOf(studio.ctx.desktop.apps());

/** Whether `value` names a tab: one of Web Apps' own, or one of `added`. */
export const isTab = (value: unknown, added: readonly WebAppTabDefinition[] = []): value is Tab => isOwnTab(value) || added.some((tab) => tab.id === value);

/** What tells one list of added tabs from another. */
const tabsKey = (added: readonly WebAppTabDefinition[]): string => JSON.stringify(added.map((tab) => [tab.id, tab.title, tab.version ?? ""]));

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
  let added = addedTabs(studio);
  let elsewhere = Boolean(studio.find(id)?.runBy);

  const head = h("header", { class: "st-head is-app" });
  const notices = h("div", { class: "st-notices" });
  const own = () => (elsewhere ? TABS.filter((tab) => SHOWN_TABS.includes(tab.id)) : TABS);
  const strip = () => tabStrip([...own(), ...added.map((tab) => ({ id: tab.id, label: tab.title }))], active, (tab) => void studio.go({ page: "app", id, tab: tab as Tab }));
  let tabs = strip();
  const tabsRow = h("div", { class: "st-tabs" }, tabs.el);
  const body = h("div", { class: "st-tab", role: "tabpanel" });
  const el = h("div", { class: "st-page" }, head, notices, tabsRow, body);
  const drawHead = redraw(head);
  const drawNotices = redraw(notices);

  function open(tab: OwnTab, of?: number): TabPage {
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
    // A tab that left (its app removed, or no longer open to this account) gives way to the overview.
    const other = isOwnTab(tab) ? undefined : added.find((one) => one.id === tab);
    const own: OwnTab = isOwnTab(tab) ? tab : "overview";
    active = other ? (other.id as Tab) : own;
    page = other ? addedTab(studio, id, other) : open(own, of);
    if (page === terminal) page.update?.();
    tabs.set(active);
    tabs.el.querySelector(".is-active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
    body.setAttribute("aria-label", other ? other.title : TABS.find((one) => one.id === own)!.label);
    body.replaceChildren(page.el, ...(page.foot ? [page.foot] : []));
  }

  /** Apps installed, updated, removed or opened to this account: their tabs follow. */
  function tabsChanged(): void {
    const next = addedTabs(studio);
    if (tabsKey(next) === tabsKey(added)) return;
    const was = added.find((one) => one.id === active);
    added = next;
    const fresh = strip();
    tabs.el.replaceWith(fresh.el);
    tabs = fresh;
    renderTop();
    if (was && !added.some((one) => one.id === was.id)) void studio.go({ page: "app", id, tab: "overview" });
    else if (was) show(was.id as Tab);
  }
  const stopTabs = [onPackageAppsChanged(tabsChanged), studio.ctx.store.subscribe(tabsChanged)];

  function renderTop(): void {
    const p = studio.find(id);
    if (!p) return;
    if (elsewhere !== Boolean(p.runBy)) {
      // An app package adopted it, or Web Apps took it back.
      elsewhere = Boolean(p.runBy);
      const fresh = strip();
      tabs.el.replaceWith(fresh.el);
      tabs = fresh;
      if (isOwnTab(active) && !own().some((tab) => tab.id === active)) void studio.go({ page: "app", id, tab: "overview" });
    }
    const address = addresses(p, window.location.origin)[0];
    drawHead([p.name, p.status, statusLine(p), address, p.deployed, p.pending, p.gitUrl, p.gitBranch, p.folder, p.runBy, studio.projects().length > 1], () => header(studio, p));
    drawNotices([p.name, p.status, p.latest, p.staged, p.stagingUrl, p.deployed, p.liveRelease, p.folder, p.folderError, p.runBy, p.runByName], () => noticesOf(studio, p));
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
      for (const stop of stopTabs) stop();
      if (page !== terminal) page.dispose?.();
      terminal?.dispose?.();
    },
  };
}

/**
 * A tab another app adds: that app's window module fills it. RAST gives it
 * the web app's id and name; what the app shows and does there is the app's,
 * through its own API.
 */
export function addedTab(studio: Pick<Studio, "ctx" | "find">, id: string, tab: WebAppTabDefinition): TabPage {
  const root = h("div", { class: "st-added", dataset: { tab: tab.id } });
  const el = h("div", { class: "st-scroll" }, h("p", { class: "st-none" }, `Opening ${tab.title}…`));
  const disposers: Array<() => void> = [];
  let mounted: WebAppTabInstance | undefined;
  let closed = false;
  const run = (callback: () => void): void => {
    try {
      callback();
    } catch (error) {
      console.error(error);
    }
  };
  const ctx: WebAppTabContext = {
    api: studio.ctx.api,
    toast: studio.ctx.toast,
    webApp: { id, name: studio.find(id)?.name ?? "" },
    root,
    openApp: (app, params) => studio.ctx.openApp(app, params),
    // Something the module leaves to do after the tab closed: done now.
    onDispose: (callback) => (closed ? run(callback) : void disposers.push(callback)),
  };
  function mount(): void {
    el.replaceChildren(h("p", { class: "st-none" }, `Opening ${tab.title}…`));
    root.replaceChildren();
    void Promise.resolve()
      .then(() => tab.mount(ctx))
      .then(
        (instance) => {
          const done = (instance ?? undefined) as WebAppTabInstance | undefined;
          if (closed) return void run(() => done?.destroy?.());
          mounted = done;
          el.replaceChildren(root);
        },
        (error: unknown) => {
          if (closed) return;
          for (const callback of disposers.splice(0)) run(callback);
          const again = smallButton("Try again", () => mount(), { icon: "refresh" });
          el.replaceChildren(notice("error", `${tab.title} could not open.`, error instanceof Error ? error.message : String(error), [again]));
        },
      );
  }
  mount();
  return {
    el,
    dispose() {
      closed = true;
      run(() => mounted?.destroy?.());
      for (const callback of disposers.splice(0)) run(callback);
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
  const what = p.filesFrom
    ? `${p.filesFromName ?? "Its app package"} hands over the newest commit of ${p.gitBranch}; RAST builds it and makes it live`
    : p.gitUrl
      ? `Fetch the newest commit of ${p.gitBranch}, build it and make it live`
      : "Copy the folder as it is now, build it and make it live";
  const deploy = smallButton(busy ? "Deploying…" : waits ? "Deploy changes" : p.deployed ? "Deploy again" : "Deploy", (button) => studio.act(button, () => studio.deploy(p.id)), {
    icon: "upload",
    primary: true,
    disabled: busy,
    title: waits ? `Saved changes wait for this. ${what}` : what,
  });
  const start = p.status === "stopped" || p.status === "down" ? smallButton("Start", (button) => studio.act(button, () => studio.change(p.id, "/start")), { icon: "play" }) : null;
  const open = p.status === "running" && address ? outButton(address.url, "Open") : null;
  const actions = p.runBy ? [open] : [start, open, deploy];
  return [
    back,
    mark(p.name),
    h("div", { class: "st-head-main" }, h("h2", { class: "st-title" }, name), line),
    h("div", { class: "st-head-actions" }, ...actions, moreButton(studio, () => studio.find(p.id))),
  ];
}

function noticesOf(studio: Studio, p: ProjectView): HTMLElement[] {
  const out: HTMLElement[] = [];
  const log = (release: number): HTMLElement => smallButton("See its log", () => void studio.go({ page: "app", id: p.id, tab: "deployments", release }));
  if (p.runBy) {
    const who = p.runByName ?? "An app package that is no longer installed";
    const opens = studio.ctx.desktop.apps().some((app) => app.id === p.runBy);
    out.push(
      notice("info", `${who} runs this app.`, p.runByName ? "It is deployed and set up there. Here you see how it is." : "It stays online as it is. Take it back to deploy it here again.", [
        opens ? smallButton(`Open ${who}`, () => studio.ctx.openApp(p.runBy), { primary: true }) : null,
        smallButton("Take it back…", (button) => studio.act(button, () => takeBack(studio, p)), { title: "Web Apps runs this app again" }),
      ]),
    );
    return out;
  }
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
