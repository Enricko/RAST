// Sandbox Studio: run, preview (Desktop / Tablet / Mobile), deploy to
// `/app/<project-name>`, and package projects as Custom RAST Apps.

import "./studio.css";
import type { AppContext, AppDefinition, AppInstance } from "../../core/app";
import { clear, h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { debounceTask, getRealtime } from "../../core/realtime";
import { confirmDialog, copyText, errorMessage, modal, pickFolder } from "../../core/ui";
import { fullDeployUrl, STUDIO_COMMANDS, type ProjectView, type ViewportMode } from "./model";

export { fullDeployUrl, STUDIO_COMMANDS, type ProjectView, type ViewportMode };

export function mountStudio(ctx: AppContext): AppInstance {
  const isAdmin = ctx.store.get().user?.role === "admin";
  ctx.root.classList.add("st");

  let projects: ProjectView[] = [];
  let selectedId: string | null = null;
  let viewport: ViewportMode = "desktop";
  let bottomTab: "logs" | "settings" = "logs";
  let bottomCollapsed = false;
  let logLines: string[] = [];
  let frameNonce = 1;
  let frameReloadedAt = 0;
  // The Settings form has edits not saved yet: a live redraw leaves it.
  let settingsDirty = false;

  const newBtn = h("button", { class: "btn btn-primary btn-sm", type: "button", title: "New sandbox project" }, iconSvg("plus", 13), "New");
  const listEl = h("div", { class: "st-list", role: "listbox", ariaLabel: "Projects" });
  const side = h(
    "aside",
    { class: "st-side" },
    h("div", { class: "st-side-head" }, h("span", { class: "st-side-title" }, "Projects"), h("div", { class: "st-bar-group" }, newBtn)),
    listEl,
  );

  const toolbar = h("div", { class: "st-toolbar" });
  const frame = h("iframe", {
    class: "st-frame",
    title: "Sandbox preview",
  }) as HTMLIFrameElement;
  frame.setAttribute("sandbox", "allow-scripts allow-same-origin allow-forms allow-popups allow-modals allow-downloads");
  const frameWrap = h("div", { class: "st-frame-wrap" }, frame);
  const stage = h("div", { class: "st-stage" }, frameWrap);
  const emptyEl = h("div", { class: "st-empty hidden" });
  const bottom = h("div", { class: "st-bottom" });
  const main = h("section", { class: "st-main" }, toolbar, stage, emptyEl, bottom);
  ctx.root.append(side, main);

  const selected = (): ProjectView | null => projects.find((p) => p.id === selectedId) ?? projects[0] ?? null;

  function findByIdOrSlug(idOrSlug?: unknown): ProjectView | null {
    if (typeof idOrSlug === "string" && idOrSlug.trim()) {
      const q = idOrSlug.trim().toLowerCase();
      return projects.find((p) => p.id === q || p.slug.toLowerCase() === q) ?? null;
    }
    return selected();
  }

  function reloadPreview(): void {
    const p = selected();
    if (!p) {
      frame.src = "about:blank";
      return;
    }
    frameNonce++;
    frameReloadedAt = Date.now();
    const sep = p.previewUrl.includes("?") ? "&" : "?";
    frame.src = `${p.previewUrl}${sep}_r=${frameNonce}`;
  }

  function applyViewport(): void {
    frameWrap.classList.toggle("vp-tablet", viewport === "tablet");
    frameWrap.classList.toggle("vp-mobile", viewport === "mobile");
  }

  function replaceProject(updated: ProjectView): void {
    const idx = projects.findIndex((x) => x.id === updated.id);
    if (idx >= 0) projects[idx] = updated;
    else projects.unshift(updated);
    selectedId = updated.id;
  }

  function renderList(): void {
    clear(listEl);
    if (!projects.length) {
      listEl.appendChild(h("p", { class: "small muted", style: "padding:10px" }, "No projects yet. Click New to add a folder."));
      return;
    }
    const cur = selected();
    for (const p of projects) {
      const live = p.status.running || p.mode === "static" || (p.mode === "auto" && p.detectedMode === "static");
      const item = h(
        "button",
        { class: `st-item${cur?.id === p.id ? " is-active" : ""}`, type: "button", role: "option", ariaSelected: cur?.id === p.id },
        h(
          "div",
          { class: "st-item-top" },
          h("span", { class: "st-item-name" }, p.name),
          p.deployed ? h("span", { class: "st-badge is-deployed" }, "Live") : h("span", { class: "st-badge" }, p.detectedKind),
        ),
        h("div", { class: "st-item-sub" }, h("span", { class: `st-dot${live ? " is-live" : ""}` }), h("span", {}, p.deployed ? `/app/${p.slug}` : p.folder)),
      );
      item.addEventListener("click", () => {
        selectedId = p.id;
        renderAll(true);
      });
      listEl.appendChild(item);
    }
  }

  function renderToolbar(): void {
    clear(toolbar);
    const p = selected();
    if (!p) return;

    const isServer = p.mode === "server" || (p.mode === "auto" && p.detectedMode === "server");
    const runBtn = p.status.running
      ? h("button", { class: "btn btn-ghost btn-sm", type: "button", title: "Stop server" }, iconSvg("stop", 13), "Stop")
      : h("button", { class: "btn btn-primary btn-sm", type: "button", title: isServer ? "Start server" : "Reload preview" }, iconSvg("play", 13), isServer ? "Start" : "Preview");
    runBtn.addEventListener("click", () => {
      if (p.status.running) void stopProject(p.id);
      else if (isServer) void startProject(p.id);
      else reloadPreview();
    });

    const relBtn = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "Reload preview" }, iconSvg("refresh", 14));
    relBtn.addEventListener("click", () => reloadPreview());

    const openCodeBtn = h("button", { class: "btn btn-ghost btn-sm", type: "button", title: "Open folder in Code Editor" }, iconSvg("edit", 13), "Code");
    openCodeBtn.addEventListener("click", () => {
      if (ctx.desktop.apps().some((a) => a.id === "code")) ctx.openApp("code", { root: p.folder });
      else ctx.openApp("files", { path: p.folder });
    });

    const vpSeg = h("div", { class: "st-seg", role: "group", ariaLabel: "Viewport" });
    for (const [mode, label] of [
      ["desktop", "Desktop"],
      ["tablet", "Tablet"],
      ["mobile", "Mobile"],
    ] as Array<[ViewportMode, string]>) {
      const b = h("button", { type: "button", class: viewport === mode ? "is-active" : "" }, label);
      b.addEventListener("click", () => {
        viewport = mode;
        applyViewport();
        renderToolbar();
      });
      vpSeg.appendChild(b);
    }

    const deployBtn = p.deployed
      ? h("button", { class: "btn btn-ghost btn-sm", type: "button", title: `Unpublish /app/${p.slug}` }, iconSvg("wifiOff", 13), "Unpublish")
      : h("button", { class: "btn btn-primary btn-sm", type: "button", title: `Deploy to /app/${p.slug}` }, iconSvg("external", 13), "Deploy");
    deployBtn.addEventListener("click", () => {
      if (p.deployed) void undeployProject(p.id);
      else void deployProject(p.id);
    });

    const deployPill = p.deployed
      ? h("a", { class: "st-url-pill", href: p.deployUrl, target: "_blank", rel: "noopener noreferrer", title: fullDeployUrl(window.location.origin, p.deployUrl) }, iconSvg("external", 12), `/app/${p.slug}`)
      : null;

    const copyUrlBtn = p.deployed
      ? h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "Copy public deploy URL" }, iconSvg("copy", 13))
      : null;
    copyUrlBtn?.addEventListener("click", () => {
      const url = fullDeployUrl(window.location.origin, p.deployUrl);
      void copyText(url).then((ok) => ok && ctx.toast.success(`Copied ${url}`));
    });

    const pkgBtn = isAdmin
      ? h("button", { class: "btn btn-ghost btn-sm", type: "button", title: "Package & install as a Custom RAST Desktop App" }, iconSvg("package", 13), p.packageId ? "Repackage App" : "Install as RAST App")
      : null;
    pkgBtn?.addEventListener("click", () => void packageProject(p.id));

    const delBtn = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "Delete project" }, iconSvg("trash", 13));
    delBtn.addEventListener("click", () => void deleteProject(p));

    toolbar.append(
      h("div", { class: "st-bar-group" }, runBtn, relBtn, openCodeBtn),
      vpSeg,
      h("div", { class: "st-spacer" }),
      h("div", { class: "st-bar-group" }, deployPill, copyUrlBtn, deployBtn, pkgBtn, delBtn),
    );
  }

  function renderBottom(): void {
    settingsDirty = false;
    clear(bottom);
    bottom.classList.toggle("is-collapsed", bottomCollapsed);
    const p = selected();
    if (!p) {
      bottom.classList.add("hidden");
      return;
    }
    bottom.classList.remove("hidden");

    const logsTabBtn = h("button", { class: `btn btn-ghost btn-sm${bottomTab === "logs" ? " is-active" : ""}`, type: "button" }, "Console Logs");
    logsTabBtn.addEventListener("click", () => {
      bottomTab = "logs";
      bottomCollapsed = false;
      renderBottom();
    });
    const cfgTabBtn = h("button", { class: `btn btn-ghost btn-sm${bottomTab === "settings" ? " is-active" : ""}`, type: "button" }, "Settings & Deploy");
    cfgTabBtn.addEventListener("click", () => {
      bottomTab = "settings";
      bottomCollapsed = false;
      renderBottom();
    });
    const toggleBtn = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: bottomCollapsed ? "Expand" : "Collapse" }, iconSvg(bottomCollapsed ? "chevronUp" : "chevronDown", 13));
    toggleBtn.addEventListener("click", () => {
      bottomCollapsed = !bottomCollapsed;
      renderBottom();
    });

    const statusText = p.status.running ? `Running on 127.0.0.1:${p.status.port ?? "?"} (PID ${p.status.pid ?? "?"})` : `${p.detectedKind} · ${p.folder}`;
    bottom.appendChild(h("div", { class: "st-bottom-tabs" }, logsTabBtn, cfgTabBtn, h("span", { class: "st-spacer" }), h("span", { class: "small muted" }, statusText), toggleBtn));
    if (bottomCollapsed) return;

    if (bottomTab === "logs") {
      const pre = h("pre", { class: "st-logs" }, logLines.length ? logLines.join("\n") : p.status.running ? "(waiting for process output…)" : "(static preview or server stopped — no process logs yet)");
      bottom.appendChild(pre);
      pre.scrollTop = pre.scrollHeight;
      return;
    }

    const nameIn = h("input", { class: "input", value: p.name }) as HTMLInputElement;
    const slugIn = h("input", { class: "input", value: p.slug, placeholder: "my-project" }) as HTMLInputElement;
    const modeSel = h(
      "select",
      { class: "input" },
      h("option", { value: "auto", selected: p.mode === "auto" }, `Auto (${p.detectedMode})`),
      h("option", { value: "static", selected: p.mode === "static" }, "Static files"),
      h("option", { value: "server", selected: p.mode === "server" }, "Server process"),
    ) as HTMLSelectElement;
    const visSel = h(
      "select",
      { class: "input" },
      h("option", { value: "public", selected: p.visibility === "public" }, "Public (anyone)"),
      h("option", { value: "auth", selected: p.visibility === "auth" }, "RAST users only"),
      h("option", { value: "private", selected: p.visibility === "private" }, "Owner only"),
    ) as HTMLSelectElement;
    const cmdIn = h("input", { class: "input", value: p.command, placeholder: p.detectedCommand || "e.g. npm run dev -- --port $PORT" }) as HTMLInputElement;
    const pubIn = h("input", { class: "input", value: p.publicDir, placeholder: "e.g. dist or public (blank = root)" }) as HTMLInputElement;
    const saveBtn = h("button", { class: "btn btn-primary btn-sm", type: "button" }, "Save Settings");
    saveBtn.addEventListener("click", async () => {
      try {
        const res = await ctx.api.patch<{ project: ProjectView }>(`/api/studio/projects/${encodeURIComponent(p.id)}`, {
          name: nameIn.value.trim(),
          slug: slugIn.value.trim(),
          mode: modeSel.value,
          visibility: visSel.value,
          command: cmdIn.value.trim(),
          publicDir: pubIn.value.trim(),
        });
        replaceProject(res.project);
        ctx.toast.success("Settings saved.");
        renderAll(true);
      } catch (err) {
        ctx.toast.error(errorMessage(err));
      }
    });

    bottom.appendChild(
      h(
        "div",
        { class: "st-config" },
        h("div", { class: "st-field" }, h("label", {}, "Project Name"), nameIn),
        h("div", { class: "st-field" }, h("label", {}, "Deploy Slug (/app/<slug>)"), slugIn),
        h("div", { class: "st-field" }, h("label", {}, "Run Mode"), modeSel),
        h("div", { class: "st-field" }, h("label", {}, "Visibility"), visSel),
        h("div", { class: "st-field" }, h("label", {}, "Start Command ($PORT)"), cmdIn),
        h("div", { class: "st-field" }, h("label", {}, "Static / Build Folder"), pubIn),
        h("div", { class: "st-field" }, saveBtn),
      ),
    );
  }

  function renderAll(reloadFrame = false): void {
    renderList();
    const p = selected();
    const has = Boolean(p);
    toolbar.classList.toggle("hidden", !has);
    stage.classList.toggle("hidden", !has);
    emptyEl.classList.toggle("hidden", has);
    if (!has) {
      clear(emptyEl);
      const createCta = h("button", { class: "btn btn-primary", type: "button" }, iconSvg("plus", 14), "Create Sandbox Project");
      createCta.addEventListener("click", () => openCreateDialog());
      emptyEl.append(
        iconSvg("studio", 34),
        h("h3", {}, "Sandbox Studio"),
        h("p", {}, "Preview any web or server project from your RAST files in Desktop, Tablet, or Mobile view, deploy it straight to /app/<project-name>, or package it as a Custom RAST App."),
        createCta,
      );
      bottom.classList.add("hidden");
      return;
    }
    applyViewport();
    renderToolbar();
    renderBottom();
    if (reloadFrame) reloadPreview();
    void fetchLogs();
  }

  /** `live`: a refresh from another window or the running process: it
   * keeps the Settings form being edited and stays quiet when it fails. */
  async function loadProjects(reloadFrame = false, live = false): Promise<void> {
    try {
      const res = await ctx.api.get<{ items: ProjectView[] }>("/api/studio/projects");
      const before = selected()?.id ?? null;
      projects = res.items ?? [];
      if (!selectedId && projects.length) selectedId = projects[0]!.id;
      if (selectedId && !projects.some((p) => p.id === selectedId)) selectedId = projects[0]?.id ?? null;
      const after = selected();
      if (!live || !after || after.id !== before) {
        renderAll(reloadFrame);
        return;
      }
      renderList();
      renderToolbar();
      if (!(bottomTab === "settings" && settingsDirty)) renderBottom();
      if (reloadFrame) reloadPreview();
      void fetchLogs();
    } catch (err) {
      if (!live) ctx.toast.error(errorMessage(err));
    }
  }

  async function fetchLogs(): Promise<void> {
    const p = selected();
    if (!p) return;
    try {
      const res = await ctx.api.get<{ lines: string[] }>(`/api/studio/projects/${encodeURIComponent(p.id)}/logs`);
      logLines = res.lines ?? [];
      if (bottomTab === "logs" && !bottomCollapsed) renderBottom();
    } catch {
      // ignore transient errors
    }
  }

  async function startProject(id: string): Promise<ProjectView> {
    const res = await ctx.api.post<{ project: ProjectView }>(`/api/studio/projects/${encodeURIComponent(id)}/start`);
    replaceProject(res.project);
    renderAll(true);
    ctx.toast.success(`Started ${res.project.name}.`);
    return res.project;
  }

  async function stopProject(id: string): Promise<ProjectView> {
    const res = await ctx.api.post<{ project: ProjectView }>(`/api/studio/projects/${encodeURIComponent(id)}/stop`);
    replaceProject(res.project);
    renderAll(false);
    ctx.toast.info(`Stopped ${res.project.name}.`);
    return res.project;
  }

  async function deployProject(id: string, opts?: { slug?: string; visibility?: string }): Promise<ProjectView> {
    const res = await ctx.api.post<{ project: ProjectView }>(`/api/studio/projects/${encodeURIComponent(id)}/deploy`, opts ?? {});
    replaceProject(res.project);
    renderAll(true);
    ctx.toast.success(`Deployed at ${res.project.deployUrl}`);
    return res.project;
  }

  async function undeployProject(id: string): Promise<ProjectView> {
    const res = await ctx.api.post<{ project: ProjectView }>(`/api/studio/projects/${encodeURIComponent(id)}/undeploy`);
    replaceProject(res.project);
    renderAll(false);
    ctx.toast.info(`Unpublished /app/${res.project.slug}.`);
    return res.project;
  }

  async function packageProject(id: string, version?: string): Promise<{ package: unknown; project: ProjectView }> {
    const res = await ctx.api.post<{ package: { packageId: string; appId: string; version: string }; project: ProjectView }>(
      `/api/studio/projects/${encodeURIComponent(id)}/package`,
      version ? { version } : {},
    );
    replaceProject(res.project);
    renderAll(false);
    ctx.toast.success(`Installed "${res.project.name}" (${res.package.version}) as a RAST App!`);
    return res;
  }

  async function deleteProject(p: ProjectView): Promise<void> {
    const ok = await confirmDialog({
      within: ctx.root,
      title: `Remove "${p.name}" from Sandbox Studio?`,
      message: `This stops any running preview and unpublishes /app/${p.slug}. Your files in ${p.folder} are not deleted.`,
      confirmLabel: "Remove",
      danger: true,
    });
    if (!ok) return;
    try {
      await ctx.api.request("DELETE", `/api/studio/projects/${encodeURIComponent(p.id)}`);
      projects = projects.filter((x) => x.id !== p.id);
      selectedId = projects[0]?.id ?? null;
      renderAll(true);
      ctx.toast.success("Project removed.");
    } catch (err) {
      ctx.toast.error(errorMessage(err));
    }
  }

  function openCreateDialog(initialFolder = "/"): void {
    const nameIn = h("input", { class: "input", placeholder: "e.g. Profile Website" }) as HTMLInputElement;
    const folderIn = h("input", { class: "input", value: initialFolder, placeholder: "/projects/profile", style: "flex:1;min-width:0" }) as HTMLInputElement;
    const browse = h("button", { class: "btn", type: "button" }, "Browse…") as HTMLButtonElement;
    browse.addEventListener("click", () => {
      void pickFolder(ctx, { title: "Choose the project's folder", startPath: folderIn.value.trim() || "/" }).then((folder) => {
        if (folder !== null) folderIn.value = folder;
      });
    });
    const slugIn = h("input", { class: "input", placeholder: "auto from name (e.g. profile-website)" }) as HTMLInputElement;
    const modeSel = h(
      "select",
      { class: "input" },
      h("option", { value: "auto" }, "Auto-detect (HTML / Vite / Node / Python / PHP / Go)"),
      h("option", { value: "static" }, "Static Web App"),
      h("option", { value: "server" }, "Server Process"),
    ) as HTMLSelectElement;
    const cmdIn = h("input", { class: "input", placeholder: "Optional custom command (use $PORT)" }) as HTMLInputElement;
    const visSel = h(
      "select",
      { class: "input" },
      h("option", { value: "public" }, "Public (/app/<slug> open to anyone)"),
      h("option", { value: "auth" }, "RAST users only"),
      h("option", { value: "private" }, "Owner only"),
    ) as HTMLSelectElement;

    modal({
      within: ctx.root,
      title: "New Sandbox Project",
      body: h(
        "div",
        { style: "display:flex;flex-direction:column;gap:10px;min-width:340px" },
        h("div", { class: "st-field" }, h("label", {}, "Project Name"), nameIn),
        h("div", { class: "st-field" }, h("label", {}, "Folder in RAST Files"), h("div", { class: "row" }, folderIn, browse)),
        h("div", { class: "st-field" }, h("label", {}, "Deploy Slug (optional)"), slugIn),
        h("div", { class: "st-field" }, h("label", {}, "Mode"), modeSel),
        h("div", { class: "st-field" }, h("label", {}, "Start Command (optional)"), cmdIn),
        h("div", { class: "st-field" }, h("label", {}, "Deploy Visibility"), visSel),
      ),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: () => undefined },
        {
          label: "Create",
          variant: "primary",
          onClick: async () => {
            try {
              const res = await ctx.api.post<{ project: ProjectView }>("/api/studio/projects", {
                name: nameIn.value.trim(),
                folder: folderIn.value.trim(),
                slug: slugIn.value.trim() || undefined,
                mode: modeSel.value,
                command: cmdIn.value.trim() || undefined,
                visibility: visSel.value,
              });
              replaceProject(res.project);
              renderAll(true);
              ctx.toast.success(`Created project "${res.project.name}".`);
            } catch (err) {
              ctx.toast.error(errorMessage(err));
            }
          },
        },
      ],
    });
    window.setTimeout(() => nameIn.focus(), 30);
  }

  newBtn.addEventListener("click", () => openCreateDialog());

  ctx.onRequest(async (method, rawParams) => {
    const p = (rawParams && typeof rawParams === "object" ? rawParams : {}) as Record<string, unknown>;
    if (method === "engine.commands") {
      const q = typeof p.search === "string" ? p.search.trim().toLowerCase() : "";
      const hasSel = Boolean(selected());
      return {
        commands: STUDIO_COMMANDS.filter((c) => !q || c.id.includes(q) || c.label.toLowerCase().includes(q)).map((c) => ({
          ...c,
          enabled: hasSel || c.id === "project.list" || c.id === "project.create",
        })),
      };
    }
    if (method === "document.inspect") {
      return {
        projects: projects.map((x) => ({
          id: x.id,
          name: x.name,
          slug: x.slug,
          folder: x.folder,
          mode: x.mode,
          detectedKind: x.detectedKind,
          running: x.status.running,
          port: x.status.port,
          deployed: x.deployed,
          deployUrl: x.deployUrl,
          packageId: x.packageId,
        })),
        selected: selected(),
        viewport,
        recentLogs: logLines.slice(-40),
      };
    }
    if (method === "engine.execute") {
      const command = typeof p.command === "string" ? p.command : "";
      const args = (p.params && typeof p.params === "object" ? p.params : {}) as Record<string, unknown>;
      switch (command) {
        case "project.list":
          await loadProjects(false);
          return { items: projects };
        case "project.create": {
          const res = await ctx.api.post<{ project: ProjectView }>("/api/studio/projects", args);
          replaceProject(res.project);
          renderAll(true);
          return { project: res.project };
        }
        case "project.select": {
          const found = findByIdOrSlug(args.idOrSlug);
          if (!found) throw new Error("Project not found.");
          selectedId = found.id;
          renderAll(true);
          return { project: found };
        }
        case "project.start": {
          const found = findByIdOrSlug(args.idOrSlug);
          if (!found) throw new Error("No project selected or found.");
          return { project: await startProject(found.id) };
        }
        case "project.stop": {
          const found = findByIdOrSlug(args.idOrSlug);
          if (!found) throw new Error("No project selected or found.");
          return { project: await stopProject(found.id) };
        }
        case "project.reload":
          reloadPreview();
          return { reloaded: true };
        case "project.viewport": {
          const vp = args.viewport;
          if (vp !== "desktop" && vp !== "tablet" && vp !== "mobile") throw new Error("viewport must be desktop, tablet, or mobile");
          viewport = vp;
          applyViewport();
          renderToolbar();
          return { viewport };
        }
        case "project.logs": {
          const found = findByIdOrSlug(args.idOrSlug);
          if (!found) throw new Error("No project selected or found.");
          const res = await ctx.api.get<{ lines: string[] }>(`/api/studio/projects/${encodeURIComponent(found.id)}/logs`);
          return { lines: res.lines ?? [] };
        }
        case "project.deploy": {
          const found = findByIdOrSlug(args.idOrSlug);
          if (!found) throw new Error("No project selected or found.");
          const proj = await deployProject(found.id, {
            slug: typeof args.slug === "string" ? args.slug : undefined,
            visibility: typeof args.visibility === "string" ? args.visibility : undefined,
          });
          return { project: proj, url: fullDeployUrl(window.location.origin, proj.deployUrl) };
        }
        case "project.undeploy": {
          const found = findByIdOrSlug(args.idOrSlug);
          if (!found) throw new Error("No project selected or found.");
          return { project: await undeployProject(found.id) };
        }
        case "project.package": {
          const found = findByIdOrSlug(args.idOrSlug);
          if (!found) throw new Error("No project selected or found.");
          return await packageProject(found.id, typeof args.version === "string" ? args.version : undefined);
        }
        default:
          throw new Error(`Unknown command: ${command}`);
      }
    }
    throw new Error(`Unknown method: ${method}`);
  });

  async function applyParams(raw: unknown): Promise<void> {
    if (!raw || typeof raw !== "object") return;
    const params = raw as Record<string, unknown>;
    if (typeof params.project === "string") {
      const found = findByIdOrSlug(params.project);
      if (found) {
        selectedId = found.id;
        renderAll(true);
      }
    } else if (typeof params.path === "string" && params.path.startsWith("/")) {
      const found = projects.find((p) => p.folder === params.path);
      if (found) {
        selectedId = found.id;
        renderAll(true);
      } else {
        openCreateDialog(params.path);
      }
    }
  }

  ctx.onReopen((p) => void applyParams(p));
  ctx.onPlace((p) => void applyParams(p));

  // Live: projects changed in another window or by an administrator, a
  // project starting, stopping or ending by itself, and new console output.
  const bottomEdited = (): void => {
    if (bottomTab === "settings") settingsDirty = true;
  };
  bottom.addEventListener("input", bottomEdited);
  bottom.addEventListener("change", bottomEdited);
  const realtime = getRealtime(ctx.events);
  let reloadFrameNext = false;
  const refreshProjects = debounceTask(() => {
    const reloadFrame = reloadFrameNext;
    reloadFrameNext = false;
    void loadProjects(reloadFrame, true);
  }, 250);
  const refreshLogs = debounceTask(() => void fetchLogs(), 100);
  const stops = [
    realtime.on<{ projectId?: string; reason?: string }>("studio.changed", (data) => {
      // The open project was started again elsewhere: its preview reloads.
      // (This window's own Start reloaded it a moment ago.)
      if (data?.projectId && data.projectId === selected()?.id && data.reason === "started" && Date.now() - frameReloadedAt > 2000) reloadFrameNext = true;
      refreshProjects.run();
    }),
    realtime.on<{ projectId?: string }>("studio.logs", (data) => {
      if (data?.projectId === selected()?.id) refreshLogs.run();
    }),
    realtime.onResync(() => refreshProjects.run()),
  ];

  ctx.onDispose(() => {
    refreshProjects.cancel();
    refreshLogs.cancel();
    for (const stop of stops) stop();
  });

  void loadProjects(true).then(() => applyParams(ctx.params));

  return { destroy() {} };
}

export const studioApp: AppDefinition = {
  id: "studio",
  name: "Sandbox Studio",
  icon: "studio",
  description: "Run, preview and deploy web or desktop apps to /app/<name>, or package them as RAST apps.",
  singleton: true,
  adminOnly: true,
  defaultSize: { w: 1180, h: 760 },
  minSize: { w: 560, h: 380 },
  mount: mountStudio,
};
