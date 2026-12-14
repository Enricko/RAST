// Web Apps (Sandbox Studio before): deploy projects from a folder to
// `/app/<name>`, watch their builds, roll back, set their variables, and
// package them as RAST apps.

import "./studio.css";
import type { AppContext, AppDefinition, AppInstance } from "../../core/app";
import { clear, h } from "../../core/dom";
import { formatBytes, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog, contextMenu, copyText, errorMessage, modal, pickFolder } from "../../core/ui";
import {
  canRollBack,
  domainFrom,
  domainSteps,
  formatEnv,
  fullDeployUrl,
  parseEnv,
  overSsh,
  releaseState,
  shortCommit,
  STATUS_LABEL,
  STUDIO_COMMANDS,
  type DomainSetup,
  type ProjectView,
  type Release,
  type ViewportMode,
  type WebDomain,
} from "./model";

export { canRollBack, domainFrom, domainSteps, formatEnv, fullDeployUrl, parseEnv, STUDIO_COMMANDS, type ProjectView, type ViewportMode };

type Tab = "preview" | "deployments" | "domains" | "variables" | "logs" | "settings";
const TABS: Array<[Tab, string]> = [
  ["preview", "Preview"],
  ["deployments", "Deployments"],
  ["domains", "Domains"],
  ["variables", "Variables"],
  ["logs", "Logs"],
  ["settings", "Settings"],
];
/** How often a running build's and an open app's output is read again. */
const LOG_EVERY = 2000;

export function mountStudio(ctx: AppContext): AppInstance {
  ctx.root.classList.add("st");

  let projects: ProjectView[] = [];
  let loaded = false;
  let selectedId: string | null = null;
  let viewport: ViewportMode = "desktop";
  let tab: Tab = "preview";
  // What the page shows, so a live update of the same app leaves a form
  // being edited, the preview and the scroll position alone.
  let shownKey = "";
  let dirty = false;
  let frame: HTMLIFrameElement | null = null;
  let frameNonce = 1;
  let openLog: number | null = null;
  let disposed = false;

  const path = (id: string, rest = ""): string => `/api/studio/projects/${encodeURIComponent(id)}${rest}`;
  const selected = (): ProjectView | null => projects.find((p) => p.id === selectedId) ?? projects[0] ?? null;

  const newBtn = h("button", { class: "btn btn-primary btn-sm", type: "button", title: "Add a web app" }, iconSvg("plus", 13), "New");
  const listEl = h("div", { class: "st-list", role: "listbox", ariaLabel: "Web apps" });
  const side = h("aside", { class: "st-side" }, h("div", { class: "st-side-head" }, h("span", { class: "st-side-title" }, "Web Apps"), newBtn), listEl);
  const head = h("div", { class: "st-toolbar" });
  const note = h("div", { class: "st-note hidden", role: "status" });
  const tabsEl = h("div", { class: "tabs", role: "tablist" });
  const body = h("div", { class: "st-body" });
  const main = h("section", { class: "st-main" }, head, note, tabsEl, body);
  ctx.root.append(side, main);

  function findByIdOrSlug(idOrSlug?: unknown): ProjectView | null {
    if (typeof idOrSlug === "string" && idOrSlug.trim()) {
      const q = idOrSlug.trim().toLowerCase();
      return projects.find((p) => p.id === q || p.slug.toLowerCase() === q) ?? null;
    }
    return selected();
  }
  function need(idOrSlug?: unknown): ProjectView {
    const found = findByIdOrSlug(idOrSlug);
    if (!found) throw new Error("Choose a web app first.");
    return found;
  }

  function replaceProject(updated: ProjectView): void {
    const idx = projects.findIndex((x) => x.id === updated.id);
    if (idx >= 0) projects[idx] = updated;
    else projects.unshift(updated);
  }

  function select(id: string | null, next: Tab = tab): void {
    selectedId = id;
    tab = next;
    shownKey = "";
    render();
  }

  // ------------------------------------------------------------ actions

  async function change(id: string, rest: string, payload?: unknown): Promise<ProjectView> {
    const res = await ctx.api.post<{ project: ProjectView }>(path(id, rest), payload);
    replaceProject(res.project);
    render();
    return res.project;
  }

  async function deploy(id: string): Promise<ProjectView> {
    const p = await change(id, "/deploy");
    if (p.status === "deploying") {
      if (selectedId === id || selected()?.id === id) {
        openLog = p.latest?.number ?? null;
        select(id, "deployments");
      }
    } else if (p.latest?.state === "failed") {
      throw new Error(p.latest.error ?? "The deploy failed.");
    } else {
      ctx.toast.success(`${p.name} is live at /app/${p.slug}`);
      reloadPreview();
    }
    return p;
  }

  async function activate(id: string, release: number): Promise<ProjectView> {
    const p = await change(id, `/releases/${release}/activate`);
    ctx.toast.success(`Deployment #${release} of ${p.name} is live.`);
    reloadPreview();
    return p;
  }

  async function promote(id: string, release: number): Promise<ProjectView> {
    const p = await change(id, `/releases/${release}/promote`);
    ctx.toast.success(`Deployment #${release} of ${p.name} is being promoted.`);
    return p;
  }

  async function packageProject(id: string, version?: string): Promise<{ package: unknown; project: ProjectView }> {
    const res = await ctx.api.post<{ package: { version: string }; project: ProjectView }>(path(id, "/package"), version ? { version } : {});
    replaceProject(res.project);
    render();
    ctx.toast.success(`Installed ${res.project.name} (${res.package.version}) as a RAST app.`);
    return res;
  }

  /** Run an action of a button: busy while it runs, its error as a toast. */
  function act(button: HTMLButtonElement | null, work: () => Promise<unknown>): void {
    if (button) button.disabled = true;
    work()
      .catch((err) => ctx.toast.error(errorMessage(err)))
      .finally(() => {
        if (button) button.disabled = false;
      });
  }

  async function deleteProject(p: ProjectView): Promise<void> {
    const ok = await confirmDialog({
      within: ctx.root,
      title: `Delete ${p.name}?`,
      message: `This stops the app, unpublishes /app/${p.slug} and deletes its deployments, its variables and what it saved in its data folder (/data). ${p.gitUrl ? "The repository" : `Your project in ${p.folder}`} stays as it is.`,
      confirmLabel: "Delete",
      danger: true,
    });
    if (!ok) return;
    await ctx.api.request("DELETE", path(p.id));
    projects = projects.filter((x) => x.id !== p.id);
    select(projects[0]?.id ?? null);
    ctx.toast.success(`${p.name} is deleted.`);
  }

  // ------------------------------------------------------------ list, header

  function renderList(): void {
    clear(listEl);
    const cur = selected();
    for (const p of projects) {
      const item = h(
        "button",
        { class: `st-item${cur?.id === p.id ? " is-active" : ""}`, type: "button", role: "option", ariaSelected: cur?.id === p.id },
        h("span", { class: "st-item-name" }, p.name),
        h("span", { class: "st-item-sub" }, h("span", { class: `st-dot is-${p.status}` }), STATUS_LABEL[p.status]),
      );
      item.addEventListener("click", () => select(p.id));
      listEl.appendChild(item);
    }
  }

  function renderHead(p: ProjectView): void {
    clear(head);
    const kind = p.live?.kind || p.detected?.kind || "";
    const url = fullDeployUrl(window.location.origin, p.deployUrl);
    const own = p.domains.find((d) => d.state === "live");
    const where = p.deployed && own && p.visibility === "public"
      ? h("a", { class: "st-link", href: `https://${own.domain}/`, target: "_blank", rel: "noopener noreferrer", title: `Open https://${own.domain}` }, own.domain)
      : p.deployed && p.baseUrl && p.visibility === "public"
      ? h("a", { class: "st-link", href: p.baseUrl, target: "_blank", rel: "noopener noreferrer", title: `Open ${p.baseUrl}` }, p.baseUrl.replace(/^https:\/\//, "").replace(/\/$/, ""))
      : p.deployed
      ? h("a", { class: "st-link", href: p.deployUrl, target: "_blank", rel: "noopener noreferrer", title: `Open ${url}` }, `/app/${p.slug}`)
      : h("span", {}, p.folder);
    const title = h(
      "div",
      { class: "st-title" },
      h("strong", {}, p.name),
      h("span", { class: "st-item-sub" }, h("span", { class: `st-dot is-${p.status}` }), STATUS_LABEL[p.status], kind ? ` · ${kind} · ` : " · ", where),
    );
    const deployBtn = h("button", { class: "btn btn-primary btn-sm", type: "button", title: "Copy the folder as it is now, build it and make it live" }, iconSvg("upload", 13), p.deployed ? "Deploy again" : "Deploy") as HTMLButtonElement;
    deployBtn.disabled = p.status === "deploying";
    deployBtn.addEventListener("click", () => act(deployBtn, () => deploy(p.id)));

    let power: HTMLButtonElement | null = null;
    if (p.status === "stopped" || p.status === "down") {
      power = h("button", { class: "btn btn-sm", type: "button" }, iconSvg("play", 13), "Start") as HTMLButtonElement;
      power.addEventListener("click", () => act(power, () => change(p.id, "/start").then(reloadPreview)));
    }

    const more = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "More", ariaLabel: "More" }, iconSvg("more", 15));
    more.addEventListener("click", () => {
      const at = more.getBoundingClientRect();
      const busy = p.status === "deploying";
      contextMenu(
        at.left,
        at.bottom,
        [
          ...(p.deployed
            ? [
                { label: "Open in a new tab", icon: "external", onClick: () => void window.open(p.deployUrl, "_blank", "noopener") },
                { label: "Copy address", icon: "copy", onClick: () => void copyText(url).then((ok) => ok && ctx.toast.success(`Copied ${url}`)) },
              ]
            : []),
          { label: "Open the folder", icon: "folder", onClick: () => openFolder(p) },
          { label: p.packageId ? "Update the RAST app" : "Install as a RAST app", icon: "package", hint: "An icon on the desktop for the app's pages", disabled: busy, onClick: () => act(null, () => packageProject(p.id)) },
          "separator" as const,
          ...(p.deployed && !p.stopped ? [{ label: "Stop", icon: "stop", disabled: busy, onClick: () => act(null, () => change(p.id, "/stop")) }] : []),
          ...(p.deployed ? [{ label: "Unpublish", icon: "wifiOff", disabled: busy, onClick: () => act(null, () => change(p.id, "/undeploy")) }] : []),
          { label: "Delete…", icon: "trash", danger: true, disabled: busy, onClick: () => act(null, () => deleteProject(p)) },
        ],
        { ariaLabel: `${p.name} actions`, anchor: more },
      );
    });
    head.append(title, h("div", { class: "st-spacer" }), ...(power ? [power] : []), deployBtn, more);

    const failed = p.latest?.state === "failed" ? p.latest : null;
    const text = p.folderError
      ? `The project folder ${p.folder}: ${p.folderError}`
      : failed
        ? `Deployment #${failed.number} failed${p.deployed ? ` and #${p.liveRelease} stays live` : ""}: ${failed.error ?? "see its build log"}`
        : "";
    clear(note);
    note.classList.toggle("hidden", !text);
    if (text) {
      note.append(h("span", {}, text));
      if (failed && !p.folderError) {
        const show = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Build log");
        show.addEventListener("click", () => {
          openLog = failed.number;
          select(p.id, "deployments");
        });
        note.append(show);
      }
    }
  }

  function openFolder(p: ProjectView): void {
    if (ctx.desktop.apps().some((a) => a.id === "code")) ctx.openApp("code", { root: p.folder });
    else ctx.openApp("files", { path: p.folder });
  }

  function renderTabs(): void {
    clear(tabsEl);
    for (const [id, label] of TABS) {
      const b = h("button", { class: `tab${tab === id ? " is-active" : ""}`, type: "button", role: "tab", ariaSelected: tab === id }, label);
      b.addEventListener("click", () => {
        if (tab !== id) select(selected()?.id ?? null, id);
      });
      tabsEl.appendChild(b);
    }
  }

  // ------------------------------------------------------------ pages

  function render(): void {
    if (disposed) return;
    renderList();
    const p = selected();
    for (const el of [side, head, tabsEl]) el.classList.toggle("hidden", !p);
    if (!p) {
      note.classList.add("hidden");
      frame = null;
      shownKey = "";
      clear(body);
      if (loaded) renderWelcome();
      return;
    }
    renderHead(p);
    renderTabs();
    const key = `${p.id}:${tab}`;
    if (key !== shownKey) {
      shownKey = key;
      dirty = false;
      frame = null;
      clear(body);
      body.className = `st-body is-${tab}`;
      if (tab === "variables") void renderVariables(p);
      else if (tab === "settings") renderSettings(p);
      else if (tab === "logs") renderLogs(p);
      else if (tab === "domains") void renderDomains(p);
    } else if (tab === "domains" && !dirty) {
      void renderDomains(p);
    } else if (tab === "settings" && !dirty) {
      clear(body);
      renderSettings(p);
    }
    if (tab === "preview") renderPreview(p);
    if (tab === "deployments") void renderDeployments(p);
  }

  function renderWelcome(): void {
    body.className = "st-body";
    const create = h("button", { class: "btn btn-primary", type: "button" }, iconSvg("plus", 14), "Add a web app");
    create.addEventListener("click", () => openCreateDialog());
    body.append(
      h(
        "div",
        { class: "st-empty" },
        iconSvg("studio", 34),
        h("h3", {}, "Web Apps"),
        h("p", {}, "Choose a project folder in Home, a shared folder or the server. RAST builds it, runs it in a container of its own and serves it at /app/<name>."),
        create,
      ),
    );
  }

  function renderPreview(p: ProjectView): void {
    const live = p.status === "running";
    if (!live) {
      frame = null;
      clear(body);
      const text: Partial<Record<ProjectView["status"], string>> = {
        deploying: "The preview opens when the deploy is done.",
        stopped: "Start the app to see it here.",
        down: "The app ended by itself. Its Logs tab says why; Start runs it again.",
      };
      body.append(h("div", { class: "st-empty" }, h("h3", {}, STATUS_LABEL[p.status]), h("p", {}, text[p.status] ?? `Deploy to see ${p.name} here and at /app/${p.slug}.`)));
      return;
    }
    if (frame) return;
    clear(body);
    const wrap = h("div", { class: "st-frame-wrap" });
    const bar = h("div", { class: "st-seg", role: "group", ariaLabel: "Preview size" });
    const size = (): void => {
      wrap.classList.toggle("vp-tablet", viewport === "tablet");
      wrap.classList.toggle("vp-mobile", viewport === "mobile");
      for (const b of bar.children) b.classList.toggle("is-active", (b as HTMLElement).dataset["vp"] === viewport);
    };
    for (const [mode, label] of [
      ["desktop", "Desktop"],
      ["tablet", "Tablet"],
      ["mobile", "Mobile"],
    ] as Array<[ViewportMode, string]>) {
      const b = h("button", { type: "button" }, label) as HTMLButtonElement;
      b.dataset["vp"] = mode;
      b.addEventListener("click", () => {
        viewport = mode;
        size();
      });
      bar.appendChild(b);
    }
    const reload = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "Reload the preview" }, iconSvg("refresh", 14));
    reload.addEventListener("click", reloadPreview);
    frame = h("iframe", { class: "st-frame", title: `${p.name} preview` }) as HTMLIFrameElement;
    frame.setAttribute("sandbox", "allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads");
    wrap.append(frame);
    size();
    body.append(h("div", { class: "st-preview-bar" }, bar, reload), h("div", { class: "st-stage" }, wrap));
    reloadPreview();
  }

  function reloadPreview(): void {
    const p = selected();
    if (frame && p) frame.src = `${p.previewUrl}?_r=${++frameNonce}`;
  }

  async function renderDeployments(p: ProjectView): Promise<void> {
    const key = shownKey;
    let res: { items: Release[]; live: number | null; diskBytes: number };
    try {
      res = await ctx.api.get(path(p.id, "/releases"));
    } catch (err) {
      if (key === shownKey) body.replaceChildren(h("p", { class: "muted" }, errorMessage(err)));
      return;
    }
    if (disposed || key !== shownKey) return;
    const top = body.scrollTop;
    const oldLog = body.querySelector<HTMLElement>(".st-logs");
    const oldText = oldLog?.dataset["release"] === String(openLog) ? (oldLog.textContent ?? "") : "";
    const oldTop = oldLog?.scrollTop ?? 0;
    clear(body);
    if (!res.items.length) {
      body.append(h("div", { class: "st-empty" }, h("p", {}, "Every deploy is listed here, with its build log and a way back to the one before.")));
      return;
    }
    const list = h("div", { class: "st-rows" });
    for (const r of res.items) {
      const isLive = r.number === res.live && p.deployed;
      const state = releaseState(r, isLive);
      const seconds = r.finishedAt ? Math.max(1, Math.round((r.finishedAt - r.createdAt) / 1000)) : 0;
      const row = h(
        "div",
        { class: "st-row" },
        h("span", { class: `st-dot is-${r.state === "building" ? "deploying" : r.state === "failed" ? "failed" : isLive ? "running" : "new"}` }),
        h(
          "div",
          { class: "st-row-text" },
          h("strong", {}, `#${r.number} · ${state}`),
          h("span", { class: "small muted" }, [relativeTime(r.createdAt), r.createdBy, r.commit ? shortCommit(r.commit) : "", r.kind, seconds ? `${seconds} s` : ""].filter(Boolean).join(" · ")),
          r.error ? h("span", { class: "small st-error" }, r.error) : null,
        ),
      );
      if (r.state === "staged" && r.stage === "staged" && p.staged?.number === r.number) {
        if (p.stagingUrl) {
          row.append(h("a", { class: "btn btn-ghost btn-sm", href: p.stagingUrl, target: "_blank", rel: "noopener noreferrer", title: "Look at this deployment before it goes live" }, iconSvg("external", 13), "Open staging"));
        }
        const up = h("button", { class: "btn btn-primary btn-sm", type: "button", title: "Make this deployment live" }, iconSvg("upload", 13), "Promote") as HTMLButtonElement;
        up.disabled = p.status === "deploying";
        up.addEventListener("click", () => act(up, () => promote(p.id, r.number)));
        row.append(up);
      }
      if (canRollBack(r, p.deployed ? res.live : null)) {
        const back = h("button", { class: "btn btn-sm", type: "button", title: "Make this deployment live again" }, iconSvg("restore", 13), "Roll back") as HTMLButtonElement;
        back.disabled = p.status === "deploying";
        back.addEventListener("click", () => act(back, () => activate(p.id, r.number)));
        row.append(back);
      }
      if (r.files) {
        const show = h("button", { class: "btn btn-ghost btn-sm", type: "button", ariaExpanded: openLog === r.number }, "Build log");
        show.addEventListener("click", () => {
          openLog = openLog === r.number ? null : r.number;
          void renderDeployments(p);
        });
        row.append(show);
      }
      list.append(row);
      if (openLog === r.number) {
        const pre = h("pre", { class: "st-logs" }, oldText || "Reading the build log…");
        pre.dataset["release"] = String(r.number);
        list.append(pre);
        pre.scrollTop = oldTop;
        void fillBuildLog(p.id, r.number, pre, r.state === "building");
      }
    }
    body.append(list, h("p", { class: "small muted" }, `The live deployment and the one before it are kept for a rollback. Together with the app's data they use ${formatBytes(res.diskBytes)}.`));
    body.scrollTop = top;
  }

  async function fillBuildLog(id: string, release: number, pre: HTMLElement, building: boolean): Promise<void> {
    try {
      const res = await ctx.api.get<{ log: string }>(path(id, `/releases/${release}/log`));
      setLog(pre, res.log.trim() || (building ? "Copying the project…" : "This deployment had nothing to build."));
    } catch {
      // The next round reads it again.
    }
  }

  /** New text in a log; it follows the end unless someone scrolled up. */
  function setLog(pre: HTMLElement, text: string): void {
    if (!pre.isConnected || pre.textContent === text) return;
    const atEnd = pre.scrollHeight - pre.scrollTop - pre.clientHeight < 40;
    pre.textContent = text;
    if (atEnd) pre.scrollTop = pre.scrollHeight;
  }

  function renderLogs(p: ProjectView): void {
    body.append(h("pre", { class: "st-logs is-page" }, "Reading…"));
    void fillAppLog(p);
  }

  async function fillAppLog(p: ProjectView): Promise<void> {
    const pre = body.querySelector<HTMLElement>(".st-logs.is-page");
    if (!pre) return;
    if (p.live?.mode !== "server") {
      setLog(pre, p.live ? "RAST serves this app's pages itself. Apps with a server of their own show what it prints here." : "What the app prints shows here once it is deployed.");
      return;
    }
    try {
      const res = await ctx.api.get<{ lines: string[] }>(path(p.id, "/logs"));
      setLog(pre, res.lines.join("\n") || "The app has printed nothing so far.");
    } catch {
      // The next round reads it again.
    }
  }

  async function renderVariables(p: ProjectView): Promise<void> {
    const key = shownKey;
    let env: Record<string, string>;
    try {
      env = (await ctx.api.get<{ env: Record<string, string> }>(path(p.id, "/env"))).env;
    } catch (err) {
      if (key === shownKey) body.replaceChildren(h("p", { class: "muted" }, errorMessage(err)));
      return;
    }
    if (disposed || key !== shownKey) return;
    const area = h("textarea", { class: "input st-env", spellcheck: false, rows: 12, placeholder: "DATABASE_URL=mysql://…\nAPP_KEY=…", ariaLabel: "Variables" }) as HTMLTextAreaElement;
    area.value = formatEnv(env);
    const save = h("button", { class: "btn btn-primary btn-sm", type: "button" }, "Save") as HTMLButtonElement;
    save.addEventListener("click", () =>
      act(save, async () => {
        const read = parseEnv(area.value);
        if (read.bad.length) throw new Error(`Write each variable as NAME=value. Check this line: ${read.bad[0]}`);
        const res = await ctx.api.put<{ project: ProjectView }>(path(p.id, "/env"), { env: read.env });
        dirty = false;
        replaceProject(res.project);
        render();
        ctx.toast.success(p.deployed ? "Saved. Deploy again to use the new values." : "Saved.");
      }),
    );
    body.replaceChildren(
      h(
        "div",
        { class: "st-page" },
        h("p", { class: "muted" }, "One NAME=value per line, as in a .env file. RAST keeps them encrypted and gives them to the build and to the app. A variable that a build puts into pages can be read by everyone who opens them."),
        area,
        h("p", { class: "small muted" }, "RAST sets PORT (the port to listen on), HOST and DATA_DIR (/data, the folder whose files stay between deploys)."),
        h("div", {}, save),
      ),
    );
  }

  // ------------------------------------------------------------ domains

  async function renderDomains(p: ProjectView): Promise<void> {
    const key = shownKey;
    let setup: DomainSetup;
    try {
      setup = await ctx.api.get<DomainSetup>("/api/studio/domains");
    } catch (err) {
      if (key === shownKey) body.replaceChildren(h("p", { class: "muted" }, errorMessage(err)));
      return;
    }
    if (disposed || key !== shownKey || dirty) return;
    const page = h("div", { class: "st-page is-wide" });
    const top = body.scrollTop;
    if (!setup.target) {
      page.append(
        h("p", { class: "muted" }, "Give this app a domain of its own, bought anywhere: GoDaddy, Hostinger, Rumahweb, Cloudflare and others. First, tell RAST once how people reach this server."),
        setupForm(setup),
      );
    } else {
      const input = text("", "shop.example.com");
      const addBtn = h("button", { class: "btn btn-primary btn-sm", type: "submit" }, "Add domain") as HTMLButtonElement;
      const form = h("form", { class: "row st-add" }, input, addBtn);
      form.addEventListener("submit", (event) => {
        event.preventDefault();
        act(addBtn, async () => {
          const domain = domainFrom(input.value);
          if (!domain) throw new Error("Write the domain, such as shop.example.com.");
          const res = await ctx.api.post<{ project: ProjectView }>(path(p.id, "/domains"), { domain });
          dirty = false;
          replaceProject(res.project);
          render();
        });
      });
      page.append(form);
      if (p.visibility !== "public") page.append(h("p", { class: "muted" }, "This app is for people signed in to RAST, so it opens at its RAST address. Its domains answer once Settings → Who can open it is Everyone with the address."));
      if (!p.domains.length) page.append(h("p", { class: "muted" }, "Add a domain and RAST shows the DNS record it needs. Add both example.com and www.example.com to answer at both."));
      else page.append(h("div", { class: "st-rows" }, ...p.domains.map((d) => domainRow(p, d, setup))));
      const more = h("details", { class: "st-setup" }, h("summary", {}, "Connection of this server"), setupForm(setup));
      page.append(more);
    }
    body.replaceChildren(page);
    body.scrollTop = top;
  }

  function domainRow(p: ProjectView, d: WebDomain, setup: DomainSetup): HTMLElement {
    const dot = d.state === "live" ? "running" : "deploying";
    const label = { live: "Live", insecure: "Waiting for HTTPS", waiting: "Waiting for DNS" }[d.state];
    const checkBtn = h("button", { class: "btn btn-sm", type: "button" }, iconSvg("refresh", 13), "Check now") as HTMLButtonElement;
    const at = `/domains/${encodeURIComponent(d.domain)}`;
    checkBtn.addEventListener("click", () => {
      dirty = false;
      act(checkBtn, () => change(p.id, `${at}/check`));
    });
    const removeBtn = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: `Remove ${d.domain}`, ariaLabel: `Remove ${d.domain}` }, iconSvg("trash", 14)) as HTMLButtonElement;
    removeBtn.addEventListener("click", () =>
      act(removeBtn, async () => {
        const ok = await confirmDialog({
          within: ctx.root,
          title: `Remove ${d.domain}?`,
          message: `${d.domain} stops opening ${p.name}. The app stays at /app/${p.slug}, and the record at your DNS provider stays until you delete it there.`,
          confirmLabel: "Remove",
          danger: true,
        });
        if (!ok) return;
        const res = await ctx.api.request<{ project: ProjectView }>("DELETE", path(p.id, at));
        dirty = false;
        replaceProject(res.project);
        render();
      }),
    );
    const name = d.state === "waiting" ? h("strong", {}, d.domain) : h("a", { class: "st-link", href: `${d.state === "live" ? "https" : "http"}://${d.domain}/`, target: "_blank", rel: "noopener noreferrer" }, h("strong", {}, d.domain));
    const steps = domainSteps(d, setup);
    const checked = d.checkedAt ? ` · checked ${relativeTime(d.checkedAt)}` : "";
    return h(
      "div",
      { class: "st-domain" },
      h(
        "div",
        { class: "st-row" },
        h("span", { class: `st-dot is-${dot}` }),
        h("div", { class: "st-row-text" }, name, h("span", { class: "small muted" }, `${label}${checked}`), d.detail && d.state !== "live" ? h("span", { class: "small" }, d.detail) : null),
        checkBtn,
        removeBtn,
      ),
      steps.length
        ? h(
            "div",
            { class: "st-steps" },
            h("ol", {}, ...steps.map((step) => h("li", {}, step))),
            h("dl", { class: "st-record" }, ...(d.record ? [copyCell("Type", d.record.kind), copyCell("Name", d.record.name), copyCell("Value", d.record.value)] : [])),
            setup.cloudflare && d.record ? cloudflareButton(p, d) : null,
            h("p", { class: "small muted" }, "RAST keeps checking and shows Live when it is done. A new record takes minutes; changed nameservers can take up to a day."),
          )
        : null,
    );
  }

  /** Have RAST add the domain's record at Cloudflare with its token. */
  function cloudflareButton(p: ProjectView, d: WebDomain): HTMLElement {
    const button = h("button", { class: "btn btn-sm", type: "button" }, "Add this record at Cloudflare") as HTMLButtonElement;
    button.addEventListener("click", () =>
      act(button, async () => {
        const res = await ctx.api.post<{ project: ProjectView; made: boolean }>(path(p.id, `/domains/${encodeURIComponent(d.domain)}/cloudflare`), {});
        dirty = false;
        replaceProject(res.project);
        render();
        ctx.toast.success(res.made ? `Added the record for ${d.domain} at Cloudflare.` : `Cloudflare has this record for ${d.domain} already.`);
      }),
    );
    return h("div", {}, button);
  }

  function copyCell(label: string, value: string): HTMLElement {
    const copy = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: `Copy ${value}`, ariaLabel: `Copy ${label}` }, iconSvg("copy", 13));
    copy.addEventListener("click", () => void copyText(value).then((ok) => ok && ctx.toast.success(`Copied ${value}`)));
    return h("div", {}, h("dt", {}, label), h("dd", {}, h("code", {}, value), copy));
  }

  /** How people reach this server: asked once, for every app's domains. */
  function setupForm(setup: DomainSetup): HTMLElement {
    const kind = choice(setup.target?.kind ?? "tunnel", [
      ["tunnel", "Cloudflare Tunnel"],
      ["address", "This server's public IP address"],
      ["hostname", "A host name that leads here (CNAME)"],
    ]);
    const value = text(setup.target?.value ?? "");
    const label = h("span", {});
    const hint = h("span", { class: "small muted" });
    const listen = setup.listen ?? "127.0.0.1:8722";
    const once = h("p", { class: "small muted" });
    const words = (): void => {
      const texts: Record<string, [string, string, string, string]> = {
        tunnel: ["Tunnel ID", "1b2c3d4e-…", "In Cloudflare: Zero Trust → Networks → Tunnels.", `Once: in the tunnel's settings, let the last rule (every other name) go to http://${listen}. Names that have a rule of their own stay as they are.`],
        address: ["IP address", "203.0.113.9", "Ports 80 and 443 of this address reach this server.", `Once: let your web server (Caddy, nginx) get certificates and hand every other name to http://${listen}, keeping the Host header.`],
        hostname: ["Host name", "apps.example.com", "A name whose DNS already leads to this server.", `Once: let the proxy behind that name hand every other name to http://${listen}, keeping the Host header.`],
      };
      const [l, example, h1, h2] = texts[kind.value]!;
      label.textContent = l;
      value.placeholder = example;
      hint.textContent = h1;
      once.textContent = h2;
    };
    kind.addEventListener("change", () => {
      value.value = kind.value === setup.target?.kind ? setup.target.value : "";
      words();
    });
    words();
    const save = h("button", { class: "btn btn-sm", type: "button" }, "Save") as HTMLButtonElement;
    if (!setup.target) save.classList.add("btn-primary");
    save.addEventListener("click", () =>
      act(save, async () => {
        await ctx.api.put("/api/studio/domains", { kind: kind.value, value: value.value.trim() });
        dirty = false;
        ctx.toast.success("Saved.");
        await load(true);
      }),
    );
    return h(
      "div",
      { class: "st-form" },
      field("People reach this server through", kind),
      h("label", { class: "st-field" }, label, value, hint),
      once,
      setup.listening ? null : h("p", { class: "small st-error" }, setup.listen ? `RAST could not open ${setup.listen}: another program uses it. Choose another apps_bind in rast.toml and restart RAST.` : "Domains are turned off in rast.toml (apps_bind)."),
      h("div", {}, save),
      baseDomainForm(setup),
    );
  }

  function baseDomainForm(setup: DomainSetup): HTMLElement {
    const base = text(setup.baseDomain ?? "", "apps.example.com");
    const save = h("button", { class: "btn btn-sm", type: "button" }, "Save") as HTMLButtonElement;
    save.addEventListener("click", () =>
      act(save, async () => {
        const domain = base.value.trim() ? domainFrom(base.value) : "";
        if (base.value.trim() && !domain) throw new Error("Write the domain, such as apps.example.com.");
        await ctx.api.put("/api/studio/base-domain", { domain });
        dirty = false;
        ctx.toast.success(domain ? `Apps answer at their name under ${domain}.` : "Saved.");
        await load(true);
      }),
    );
    const listen = setup.listen ?? "127.0.0.1:8722";
    const example = setup.baseDomain ?? "apps.example.com";
    return h(
      "div",
      { class: "st-form" },
      h("h4", {}, "Base domain"),
      field(
        "Every app also answers at its name under",
        base,
        `Such as shop.${example}, and shop--staging.${example} for a deployment that waits for Promote. Once: a DNS record *.${example} that leads to this server, and certificates for those names from your web server (Caddy's on-demand TLS asks http://${listen}/.well-known/rast-web-app-domain first). Empty: none.`,
      ),
      h("div", { class: "row" }, save, ...(setup.baseDomain && setup.cloudflare ? [baseAtCloudflare(setup.baseDomain)] : [])),
      cloudflareForm(setup),
    );
  }

  function baseAtCloudflare(base: string): HTMLButtonElement {
    const button = h("button", { class: "btn btn-sm", type: "button" }, `Add *.${base} at Cloudflare`) as HTMLButtonElement;
    button.addEventListener("click", () =>
      act(button, async () => {
        const res = await ctx.api.post<DomainSetup & { made: boolean }>("/api/studio/base-domain/cloudflare", {});
        ctx.toast.success(res.made ? `Added *.${base} at Cloudflare.` : `Cloudflare has *.${base} already.`);
      }),
    );
    return button;
  }

  /** A Cloudflare API token, for RAST to add the DNS records itself. */
  function cloudflareForm(setup: DomainSetup): HTMLElement {
    const token = h("input", { class: "input", type: "password", autocomplete: "off", spellcheck: false, placeholder: setup.cloudflare ? "Kept. Write a new one to replace it." : "" }) as HTMLInputElement;
    const save = h("button", { class: "btn btn-sm", type: "button" }, "Save token") as HTMLButtonElement;
    save.addEventListener("click", () =>
      act(save, async () => {
        const value = token.value.trim();
        if (!value) throw new Error("Paste the token first.");
        await ctx.api.put("/api/studio/cloudflare", { token: value });
        dirty = false;
        ctx.toast.success("Cloudflare accepted the token.");
        await load(true);
      }),
    );
    const forget = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Forget token") as HTMLButtonElement;
    forget.addEventListener("click", () =>
      act(forget, async () => {
        await ctx.api.put("/api/studio/cloudflare", { token: "" });
        dirty = false;
        ctx.toast.success("Forgot the token.");
        await load(true);
      }),
    );
    return h(
      "div",
      { class: "st-form" },
      h("h4", {}, "Cloudflare"),
      field(
        "API token",
        token,
        "Only for domains whose DNS is at Cloudflare. Make it in Cloudflare: My Profile → API Tokens → Create Token, with Zone → Zone → Read and Zone → DNS → Edit, for the zones of your apps. RAST keeps it encrypted, never shows it again, and only adds records; one that leads elsewhere stays as it is.",
      ),
      h("div", { class: "row" }, save, ...(setup.cloudflare ? [forget] : [])),
    );
  }

  function field(label: string, input: HTMLElement, hint = ""): HTMLElement {
    return h("label", { class: "st-field" }, h("span", {}, label), input, hint ? h("span", { class: "small muted" }, hint) : null);
  }
  function choice(value: string, options: Array<[string, string]>): HTMLSelectElement {
    return h("select", { class: "input" }, ...options.map(([id, label]) => h("option", { value: id, selected: id === value }, label))) as HTMLSelectElement;
  }
  const text = (value: string, placeholder = ""): HTMLInputElement => h("input", { class: "input", value, placeholder, spellcheck: false }) as HTMLInputElement;
  const VISIBILITY: Array<[string, string]> = [
    ["public", "Everyone with the address"],
    ["auth", "People signed in to RAST"],
    ["private", "Only the owner"],
  ];
  const MODES: Array<[string, string]> = [
    ["auto", "Find out from the folder"],
    ["static", "Pages (HTML, or a build that makes them)"],
    ["server", "A server of its own"],
  ];

  function renderSettings(p: ProjectView): void {
    const found = p.detected;
    const name = text(p.name);
    const slug = text(p.slug);
    const visibility = choice(p.visibility, VISIBILITY);
    const mode = choice(p.mode, MODES);
    const build = h("textarea", { class: "input", rows: 2, spellcheck: false, placeholder: found?.buildCommand || "Found out when it is deployed" }) as HTMLTextAreaElement;
    build.value = p.buildCommand;
    const command = text(p.command, found?.command || "e.g. node server.js");
    const publicDir = text(p.publicDir, found?.publicDir || "e.g. dist");
    const tests = h("textarea", { class: "input", rows: 2, spellcheck: false, placeholder: "e.g. npm test" }) as HTMLTextAreaElement;
    tests.value = p.testCommand;
    const health = text(p.healthPath, "e.g. /health");
    const beforeLive = h("textarea", { class: "input", rows: 2, spellcheck: false, placeholder: "e.g. php artisan migrate --force" }) as HTMLTextAreaElement;
    beforeLive.value = p.beforeLive;
    const goLive = choice(p.promote, [
      ["auto", "By itself, once it passes the checks"],
      ["manual", "When I press Promote"],
    ]);
    const persist = h("textarea", { class: "input", rows: 3, spellcheck: false, placeholder: "e.g. storage\ndatabase/database.sqlite" }) as HTMLTextAreaElement;
    persist.value = p.persist;
    const fromGit = p.gitUrl !== "";
    const gitUrl = text(p.gitUrl, "git@github.com:you/app.git");
    const gitBranch = text(p.gitBranch, "main");
    const poll = h("input", { class: "input", type: "number", min: "0", max: "1440", value: String(p.pollMinutes) }) as HTMLInputElement;
    const sourceSection = (): HTMLElement[] => {
      if (!fromGit) return [];
      const key = h("textarea", { class: "input", rows: 2, readOnly: true, spellcheck: false }) as HTMLTextAreaElement;
      key.value = p.gitPublicKey;
      const copy = h("button", { class: "btn btn-sm", type: "button" }, "Copy key") as HTMLButtonElement;
      copy.addEventListener("click", () => {
        void copyText(p.gitPublicKey).then((ok) => ok && ctx.toast.success("Copied the deploy key."));
      });
      const renew = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "New key") as HTMLButtonElement;
      renew.addEventListener("click", () =>
        act(renew, async () => {
          const ok = await confirmDialog({
            within: ctx.root,
            title: "Make a new deploy key?",
            message: "The key the repository has now stops working here. Add the new one to the repository before the next deploy.",
            confirmLabel: "Make a new key",
          });
          if (!ok) return;
          const res = await ctx.api.post<{ project: ProjectView }>(`${path(p.id)}/deploy-key`, {});
          replaceProject(res.project);
          render();
        }),
      );
      return [
        h("h4", {}, "Source"),
        field("Repository", gitUrl, "https://… for a public repository, or git@host:owner/app.git for a private one."),
        field("Branch", gitBranch),
        h(
          "label",
          { class: "st-field" },
          h("span", {}, "Deploy key"),
          key,
          h("span", { class: "small muted" }, overSsh(p.gitUrl) ? "Add it to the repository as a read-only deploy key (GitHub: Settings → Deploy keys)." : "Only needed when the address starts with git@ or ssh://."),
          h("div", { class: "row" }, copy, renew),
        ),
        field("Deploy new commits by themselves", poll, "RAST looks at the branch every this many minutes and deploys a new commit, through the same checks. 0: only when you deploy."),
        ...webhookSection(),
        ...previewSection(),
      ];
    };
    const previews = h("input", { type: "checkbox", checked: p.previews }) as HTMLInputElement;
    const previewSection = (): HTMLElement[] => {
      if (p.previewOf !== "") {
        return [h("p", { class: "small muted" }, `The preview of pull request #${p.previewNumber}. It goes when the pull request is closed or merged.`)];
      }
      return [
        h(
          "label",
          { class: "st-field" },
          h("span", { class: "row" }, previews, h("span", {}, "Deploy each pull request as a preview")),
          h(
            "span",
            { class: "small muted" },
            "Through the webhook, with pull request events on: each pull request to this branch from the same repository is deployed, through the same checks, as an app of its own named pr-<number>--…. It goes when the pull request is closed or merged. Pull requests from forks are never run.",
          ),
        ),
      ];
    };
    const webhookSection = (): HTMLElement[] => {
      const address = `${window.location.origin}/api/studio/hooks/${p.id}`;
      const secret = p.hookSecret ?? "";
      const copyOf = (label: string, value: string, done: string): HTMLButtonElement => {
        const button = h("button", { class: "btn btn-sm", type: "button" }, label) as HTMLButtonElement;
        button.addEventListener("click", () => {
          void copyText(value).then((ok) => ok && ctx.toast.success(done));
        });
        return button;
      };
      const renew = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "New secret") as HTMLButtonElement;
      renew.addEventListener("click", () =>
        act(renew, async () => {
          const ok = await confirmDialog({
            within: ctx.root,
            title: "Make a new webhook secret?",
            message: "The repository's webhook stops working until you give it the new secret.",
            confirmLabel: "Make a new secret",
          });
          if (!ok) return;
          const res = await ctx.api.post<{ project: ProjectView }>(`${path(p.id)}/hook-secret`, {});
          replaceProject(res.project);
          render();
        }),
      );
      const shown = (value: string): HTMLInputElement => h("input", { class: "input", value, readOnly: true, spellcheck: false }) as HTMLInputElement;
      return [
        h(
          "label",
          { class: "st-field" },
          h("span", {}, "Webhook (deploys right after a push)"),
          shown(address),
          h("div", { class: "row" }, copyOf("Copy address", address, "Copied the webhook address.")),
        ),
        h(
          "label",
          { class: "st-field" },
          h("span", {}, "Webhook secret"),
          shown(secret),
          h("span", { class: "small muted" }, "GitHub and Gitea: Settings → Webhooks, content type application/json, this secret, push events (and pull requests, for previews). GitLab: the secret goes in Secret token, with push and merge request events. The server has to be reachable from the internet."),
          h("div", { class: "row" }, copyOf("Copy secret", secret, "Copied the webhook secret."), renew),
        ),
      ];
    };
    const watch = h("input", { type: "checkbox", checked: p.watchFolder }) as HTMLInputElement;
    const watchSection = (): HTMLElement[] => {
      if (fromGit || p.onServer) return [];
      return [
        h("h4", {}, "Source"),
        h(
          "label",
          { class: "st-field" },
          h("span", { class: "row" }, watch, h("span", {}, "Deploy when the folder changes")),
          h("span", { class: "small muted" }, "Once the app is deployed, RAST looks at the folder every 15 seconds and deploys it again, through the same checks, after 20 seconds without changes."),
        ),
      ];
    };
    const database = h("input", { type: "checkbox", checked: p.mysql }) as HTMLInputElement;
    const databaseSection = (): HTMLElement[] => {
      const made = p.mysql && p.mysqlDatabase !== "" && p.mysqlUser;
      return [
        h("h4", {}, "Database"),
        h(
          "label",
          { class: "st-field" },
          h("span", { class: "row" }, database, h("span", {}, "A MySQL database")),
          h(
            "span",
            { class: "small muted" },
            "On your own MySQL server from App Center, made at the next deploy, with a user that can use only it. The app gets DB_DATABASE, DB_USERNAME, DB_PASSWORD, DB_SOCKET and DATABASE_URL; its Variables go first. Turned off, the app no longer gets it and the database stays, for phpMyAdmin.",
          ),
        ),
        ...(made ? [h("p", { class: "small muted" }, `Database ${p.mysqlDatabase}, user ${p.mysqlUser}, socket /run/mysqld/mysqld.sock. Open it in phpMyAdmin.`)] : []),
      ];
    };
    const save = h("button", { class: "btn btn-primary btn-sm", type: "button" }, "Save") as HTMLButtonElement;
    save.addEventListener("click", () =>
      act(save, async () => {
        const res = await ctx.api.patch<{ project: ProjectView }>(path(p.id), {
          name: name.value.trim(),
          slug: slug.value.trim(),
          visibility: visibility.value,
          mode: mode.value,
          buildCommand: build.value.trim(),
          command: command.value.trim(),
          publicDir: publicDir.value.trim(),
          testCommand: tests.value.trim(),
          healthPath: health.value.trim(),
          beforeLive: beforeLive.value.trim(),
          promote: goLive.value,
          mysql: database.checked,
          persist: persist.value.split(/\r?\n/).map((line) => line.trim()).filter(Boolean),
          ...(fromGit ? { gitUrl: gitUrl.value.trim(), gitBranch: gitBranch.value.trim(), pollMinutes: Number(poll.value) || 0 } : {}),
          ...(fromGit && p.previewOf === "" ? { previews: previews.checked } : {}),
          ...(!fromGit && !p.onServer ? { watchFolder: watch.checked } : {}),
        });
        dirty = false;
        replaceProject(res.project);
        render();
        ctx.toast.success("Saved.");
      }),
    );
    body.append(
      h(
        "div",
        { class: "st-page" },
        h("h4", {}, "App"),
        field("Name", name),
        field("Address", slug, `${window.location.origin}/app/…`),
        field("Who can open it", visibility),
        ...sourceSection(),
        ...watchSection(),
        h("h4", {}, "Build and run"),
        h("p", { class: "muted" }, `${found ? `RAST found: ${found.kind}. ` : ""}Empty fields use what RAST finds in the folder. Changes here hold from the next deploy.`),
        field("Type", mode),
        field("Build command", build),
        field("Start command", command, "The app listens on 0.0.0.0 and the port in $PORT."),
        field("Folder with the pages", publicDir, "For apps without a server, inside the project."),
        h("h4", {}, "Checks before it goes live"),
        h("p", { class: "muted" }, "A deployment that fails a check never reaches visitors: the live one stays. A new server is watched for its first two minutes, and when it stops answering the one before it comes back."),
        field("Test command", tests, "Runs after the build, without the app's data. Empty: no tests."),
        field("Health check path", health, "Has to answer 2xx or 3xx three times in a row, asked at localhost. Empty: any answer at / counts."),
        field("Command before it goes live", beforeLive, "Runs in the new release once it answers, for example database migrations. A copy of /data is kept first. Empty: none."),
        field("It goes live", goLive, "With Promote, a deployment that passes the checks waits at its staging address while the live one goes on; the command before it goes live runs when you press Promote."),
        ...databaseSection(),
        h("h4", {}, "Data kept between deploys"),
        h("p", { class: "muted" }, "Each path, one per line, lives in the app's /data folder instead of the release, so a deploy does not replace it. Empty: what rast.toml says, else what RAST knows of the framework (Laravel's storage and SQLite file, Django's db.sqlite3)."),
        field("Paths", persist),
        h("div", {}, save),
      ),
    );
  }

  function openCreateDialog(initialFolder = ""): void {
    const name = text("", "My website");
    const folder = text(initialFolder, "/projects/my-website");
    folder.style.cssText = "flex:1;min-width:0";
    const browse = h("button", { class: "btn", type: "button" }, "Browse…");
    const suggestName = (): void => {
      const last = folder.value.trim().replace(/\/+$/, "").split("/").pop() ?? "";
      if (!name.value.trim()) name.value = last.replace(/[-_]+/g, " ").trim();
    };
    browse.addEventListener("click", () => {
      void pickFolder(ctx, { title: "Choose the project's folder", startPath: folder.value.trim() || "/" }).then((picked) => {
        if (picked === null) return;
        folder.value = picked;
        suggestName();
      });
    });
    folder.addEventListener("change", suggestName);
    if (initialFolder) suggestName();
    const visibility = choice("public", VISIBILITY);
    const source = choice("folder", [
      ["folder", "A folder on this server"],
      ["git", "A Git repository"],
    ]);
    const repo = text("", "https://github.com/you/app.git");
    const branch = text("main", "main");
    repo.addEventListener("change", () => {
      if (!name.value.trim()) name.value = (repo.value.trim().replace(/\.git$/, "").split(/[/:]/).pop() ?? "").replace(/[-_]+/g, " ").trim();
    });
    const folderRow = field("Project folder", h("div", { class: "row" }, folder, browse), "In Home, a shared folder or the server.");
    const gitRows = h("div", { class: "st-form" }, field("Repository", repo, "https://… for a public one; git@host:owner/app.git for a private one, with the deploy key RAST shows after this."), field("Branch", branch));
    const showSource = (): void => {
      const git = source.value === "git";
      folderRow.hidden = git;
      gitRows.hidden = !git;
    };
    source.addEventListener("change", showSource);
    showSource();
    const create = async (close: () => void, thenDeploy: boolean): Promise<void> => {
      try {
        const git = source.value === "git";
        const res = await ctx.api.post<{ project: ProjectView }>("/api/studio/projects", {
          name: name.value.trim(),
          ...(git ? { gitUrl: repo.value.trim(), gitBranch: branch.value.trim() } : { folder: folder.value.trim() }),
          visibility: visibility.value,
        });
        replaceProject(res.project);
        close();
        // A private repository needs its deploy key first.
        const deployNow = thenDeploy && !(git && overSsh(res.project.gitUrl));
        select(res.project.id, deployNow ? "preview" : "settings");
        if (deployNow) await deploy(res.project.id);
      } catch (err) {
        ctx.toast.error(errorMessage(err));
      }
    };
    modal({
      within: ctx.root,
      title: "Add a web app",
      body: h("div", { class: "st-form" }, field("From", source), folderRow, gitRows, field("Name", name), field("Who can open it", visibility)),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        { label: "Add and set up", variant: "ghost", keepOpen: true, onClick: (close) => create(close, false) },
        { label: "Add and deploy", variant: "primary", keepOpen: true, onClick: (close) => create(close, true) },
      ],
    });
    window.setTimeout(() => (initialFolder ? name : folder).focus(), 30);
  }

  newBtn.addEventListener("click", () => openCreateDialog());
  for (const type of ["input", "change"]) {
    body.addEventListener(type, () => {
      dirty = true;
    });
  }

  // ------------------------------------------------------------ RAST AI

  ctx.onRequest(async (method, rawParams) => {
    const p = (rawParams && typeof rawParams === "object" ? rawParams : {}) as Record<string, unknown>;
    if (method === "engine.commands") {
      const q = typeof p.search === "string" ? p.search.trim().toLowerCase() : "";
      const has = Boolean(selected());
      return {
        commands: STUDIO_COMMANDS.filter((c) => !q || c.id.toLowerCase().includes(q) || c.label.toLowerCase().includes(q)).map((c) => ({
          ...c,
          enabled: has || c.id === "project.list" || c.id === "project.create",
        })),
      };
    }
    if (method === "document.inspect") return { projects, selected: selected(), tab, viewport };
    if (method === "engine.execute") {
      const args = (p.params && typeof p.params === "object" ? p.params : {}) as Record<string, unknown>;
      return execute(typeof p.command === "string" ? p.command : "", args);
    }
    throw new Error(`Unknown method: ${method}`);
  });

  async function execute(command: string, args: Record<string, unknown>): Promise<unknown> {
    switch (command) {
      case "project.list":
        await load();
        return { items: projects };
      case "project.create": {
        const res = await ctx.api.post<{ project: ProjectView }>("/api/studio/projects", args);
        replaceProject(res.project);
        select(res.project.id);
        return { project: res.project };
      }
      case "project.select": {
        const found = need(args.idOrSlug);
        select(found.id);
        return { project: found };
      }
      case "project.deploy": {
        let found = need(args.idOrSlug);
        const changes = Object.fromEntries(["slug", "visibility"].filter((k) => typeof args[k] === "string").map((k) => [k, args[k]]));
        if (Object.keys(changes).length) {
          found = (await ctx.api.patch<{ project: ProjectView }>(path(found.id), changes)).project;
          replaceProject(found);
        }
        const project = await deploy(found.id);
        return { project, url: fullDeployUrl(window.location.origin, project.deployUrl) };
      }
      case "project.releases":
        return ctx.api.get(path(need(args.idOrSlug).id, "/releases"));
      case "project.buildLog": {
        const found = need(args.idOrSlug);
        const release = typeof args.release === "number" ? args.release : found.latest?.number;
        if (!release) throw new Error("This app has no deployment yet.");
        return ctx.api.get(path(found.id, `/releases/${release}/log`));
      }
      case "project.rollback":
        if (typeof args.release !== "number") throw new Error("release must be a deployment's number");
        return { project: await activate(need(args.idOrSlug).id, args.release) };
      case "project.domains":
        return { domains: need(args.idOrSlug).domains, setup: await ctx.api.get("/api/studio/domains") };
      case "project.addDomain":
      case "project.checkDomain":
      case "project.removeDomain": {
        const found = need(args.idOrSlug);
        const domain = domainFrom(typeof args.domain === "string" ? args.domain : "");
        if (!domain) throw new Error("domain is needed");
        const one = path(found.id, `/domains/${encodeURIComponent(domain)}`);
        const res =
          command === "project.addDomain"
            ? await ctx.api.post<{ project: ProjectView }>(path(found.id, "/domains"), { domain })
            : command === "project.checkDomain"
              ? await ctx.api.post<{ project: ProjectView }>(`${one}/check`)
              : await ctx.api.request<{ project: ProjectView }>("DELETE", one);
        replaceProject(res.project);
        render();
        return { domains: res.project.domains };
      }
      case "project.start":
      case "project.stop":
      case "project.undeploy":
        return { project: await change(need(args.idOrSlug).id, command.replace("project.", "/")) };
      case "project.logs":
        return ctx.api.get(path(need(args.idOrSlug).id, "/logs"));
      case "project.package":
        return packageProject(need(args.idOrSlug).id, typeof args.version === "string" ? args.version : undefined);
      case "project.reload":
        reloadPreview();
        return { reloaded: Boolean(frame) };
      case "project.viewport": {
        const vp = args.viewport;
        if (vp !== "desktop" && vp !== "tablet" && vp !== "mobile") throw new Error("viewport must be desktop, tablet, or mobile");
        viewport = vp;
        if (tab === "preview") select(selected()?.id ?? null);
        return { viewport };
      }
      default:
        throw new Error(`Unknown command: ${command}`);
    }
  }

  // ------------------------------------------------------------ live

  async function load(quiet = false): Promise<void> {
    try {
      const res = await ctx.api.get<{ items: ProjectView[] }>("/api/studio/projects");
      projects = res.items ?? [];
      loaded = true;
      render();
    } catch (err) {
      if (!quiet) ctx.toast.error(errorMessage(err));
    }
  }

  function applyParams(raw: unknown): void {
    if (!raw || typeof raw !== "object") return;
    const params = raw as Record<string, unknown>;
    if (typeof params.project === "string") {
      const found = findByIdOrSlug(params.project);
      if (found) select(found.id);
    } else if (typeof params.path === "string" && params.path.startsWith("/")) {
      const found = projects.find((p) => p.folder === params.path);
      if (found) select(found.id);
      else openCreateDialog(params.path);
    }
  }
  ctx.onReopen(applyParams);
  ctx.onPlace(applyParams);

  const realtime = getRealtime(ctx.events);
  let reloadNext = false;
  const refresh = debounceTask(() => {
    const reload = reloadNext;
    reloadNext = false;
    void load(true).then(() => reload && reloadPreview());
  }, 250);
  const stops = [
    realtime.on<{ projectId?: string; reason?: string }>("studio.changed", (data) => {
      if (data?.projectId === selected()?.id && (data?.reason === "deployed" || data?.reason === "started")) reloadNext = true;
      refresh.run();
    }),
    // A container that ended or came back by itself.
    realtime.on<{ source?: string }>("docker.inventory", (data) => {
      if (data?.source === "docker") refresh.run();
    }),
    realtime.onResync(() => refresh.run()),
  ];
  const logTimer = window.setInterval(() => {
    const p = selected();
    if (!p || document.hidden) return;
    if (tab === "logs") void fillAppLog(p);
    if (tab === "deployments" && p.status === "deploying" && openLog !== null) {
      const pre = body.querySelector<HTMLElement>(".st-logs");
      if (pre) void fillBuildLog(p.id, openLog, pre, true);
    }
  }, LOG_EVERY);

  ctx.onDispose(() => {
    disposed = true;
    window.clearInterval(logTimer);
    refresh.cancel();
    for (const stop of stops) stop();
  });

  void load().then(() => applyParams(ctx.params));

  return { destroy() {} };
}

export const studioApp: AppDefinition = {
  id: "studio",
  name: "Web Apps",
  icon: "studio",
  description: "Deploy websites and web apps from a folder to /app/<name>, or package them as RAST apps.",
  singleton: true,
  adminOnly: true,
  defaultSize: { w: 1080, h: 720 },
  minSize: { w: 560, h: 380 },
  mount: mountStudio,
};
