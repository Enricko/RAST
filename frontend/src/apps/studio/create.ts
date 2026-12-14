// A new web app, on one page: where the project is, what RAST found there,
// its name and address, and the database and variables it needs. The rest of
// the page comes once the project is chosen.

import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { errorMessage, pickFolder } from "../../core/ui";
import { panelSection, radioGroup } from "../controlpanel/panel";
import { databaseForm } from "./database";
import { envFrom, envOf, envRows, exampleOf, formatEnv, forVisitors, freeSlug, nameFrom, parseEnv, slugFrom, slugProblem, type FoundFolder, type ProjectView } from "./model";
import { planRows } from "./overview";
import { formRow, smallButton, textArea, textInput } from "./parts";
import { WHO } from "./settings";
import type { Page, Studio } from "./studio";

const REPOSITORY = /^https:\/\/[^/\s]+\/\S+/i;

export function createPage(studio: Studio, startFolder = ""): Page {
  const { ctx } = studio;
  const taken = studio.projects().map((p) => p.slug);
  let found: FoundFolder | null = null;
  let asked = 0;
  /** The folder that was looked at last, and that look. */
  let lookedAt = "";
  let looking: Promise<void> = Promise.resolve();
  let timer = 0;
  let disposed = false;
  let made = false;
  /** Written by the person: RAST's own suggestions stop there. */
  const typed = { name: false, slug: false, database: false };

  // ---------------------------------------------------------- the project

  const folder = textInput(startFolder, "/projects/my-website", true);
  const choose = h("button", { class: "btn", type: "button" }, iconSvg("folder", 15), "Choose…");
  const folderNote = h("span", {}, "In Home, a shared folder or the server.");
  const folderRow = formRow("Folder", h("div", { class: "st-control-line" }, folder, choose), folderNote);
  const repository = textInput("", "https://github.com/you/app.git", true);
  const branch = textInput("main", "main", true);
  const gitRows = h("div", { class: "st-rows" }, formRow("Repository", repository, "The https:// address of a public repository."), formRow("Branch", branch, "Deploy fetches its newest commit."));
  const source = radioGroup({
    name: `st-source-${Math.random().toString(36).slice(2, 8)}`,
    value: "folder",
    choices: [
      { value: "folder", label: "A folder on this server", hint: "Deploy copies it, so your files stay as they are." },
      { value: "git", label: "A public Git repository", hint: "From GitHub, GitLab or another host." },
    ],
    onChange: () => {
      suggest();
      show();
    },
  });
  source.el.setAttribute("aria-label", "Where the project is");
  const git = (): boolean => source.value() === "git";
  const chosen = (): boolean => (git() ? REPOSITORY.test(repository.value.trim()) : found !== null);

  function look(): Promise<void> {
    window.clearTimeout(timer);
    lookedAt = folder.value.trim();
    looking = lookAt(lookedAt);
    return looking;
  }

  async function lookAt(path: string): Promise<void> {
    const mine = ++asked;
    let problem = "";
    let next: FoundFolder | null = null;
    if (path) {
      try {
        next = await ctx.api.get<FoundFolder>("/api/studio/folder", { folder: path });
      } catch (error) {
        problem = errorMessage(error);
      }
    }
    if (disposed || mine !== asked) return;
    found = next;
    folderNote.textContent = problem || "In Home, a shared folder or the server.";
    folderNote.classList.toggle("st-error", problem !== "");
    suggest();
    show();
  }
  folder.addEventListener("input", () => {
    window.clearTimeout(timer);
    timer = window.setTimeout(() => void look(), 600);
  });
  folder.addEventListener("change", () => void look());
  choose.addEventListener("click", () => {
    void pickFolder(ctx, { title: "Choose the project's folder", confirmLabel: "Choose folder", startPath: folder.value.trim() || "/" }).then((picked) => {
      if (picked === null || disposed) return;
      folder.value = picked;
      void look();
    });
  });
  repository.addEventListener("input", () => {
    suggest();
    show();
  });

  // ---------------------------------------------------------- what RAST found

  const build = textArea("");
  const command = textInput("", "", true);
  const publicDir = textInput("", "", true);
  const another = h(
    "details",
    { class: "st-more" },
    h("summary", {}, h("span", { class: "st-chevron" }, iconSvg("chevronDown", 14)), "Build or start it another way"),
    h(
      "div",
      { class: "st-rows" },
      formRow("Build command", build, "Empty: as RAST found it."),
      formRow("Start command", command, "The app listens on 0.0.0.0 and the port in $PORT."),
      formRow("Folder with the pages", publicDir, "For apps without a server, inside the project."),
    ),
  );
  const foundRows = h("div", { class: "st-rows" });
  const foundSection = panelSection("How it runs", [foundRows, another]);
  command.addEventListener("input", () => show());

  function renderFound(): void {
    const plan = git() ? null : (found?.detected ?? null);
    build.placeholder = plan?.buildCommand || "e.g. npm run build";
    command.placeholder = plan?.command || "e.g. node server.js";
    publicDir.placeholder = plan?.publicDir || "e.g. dist";
    const same = git() || !found ? undefined : studio.projects().find((p) => !p.gitUrl && p.folder === found!.folder);
    foundRows.replaceChildren(
      ...planRows(plan),
      ...(git() || !found
        ? []
        : [
            found.problem ? h("p", { class: "st-error st-line" }, `Its rast.toml cannot be used, so a deployment would stop: ${found.problem}`) : null,
            !found.ready ? h("p", { class: "st-aside" }, "This folder has no page, build or program that RAST knows. Write its start command below, or add the app now and deploy once the project is ready.") : null,
            same ? h("p", { class: "st-aside" }, `${same.name} comes from this folder already. `, smallButton(`Go to ${same.name}`, () => void studio.go({ page: "app", id: same.id, tab: "overview" }), { ghost: true })) : null,
          ].filter((node): node is HTMLParagraphElement => node !== null)),
    );
    if (found && !git() && !found.ready) another.open = true;
  }

  // ---------------------------------------------------------- its name

  const name = textInput("", "My website");
  const slug = textInput("", "my-website", true);
  const slugNote = h("span", {});
  const who = radioGroup({ name: `st-new-who-${Math.random().toString(36).slice(2, 8)}`, value: "public", choices: WHO });
  name.addEventListener("input", () => {
    typed.name = name.value.trim() !== "";
    suggest();
  });
  slug.addEventListener("input", () => {
    typed.slug = slug.value.trim() !== "";
    suggest();
  });

  function suggest(): void {
    const from = git() ? repository.value : (found?.folder ?? "");
    if (!typed.name) {
      const text = nameFrom(from);
      name.value = text.charAt(0).toUpperCase() + text.slice(1);
    }
    if (!typed.slug) slug.value = freeSlug(slugFrom(name.value), taken);
    const problem = slugProblem(slug.value, taken);
    slugNote.textContent = slug.value.trim() && problem ? problem : `${window.location.origin}/app/${slug.value.trim() || "…"}`;
    slugNote.classList.toggle("st-error", slug.value.trim() !== "" && problem !== "");
    preselect();
    database.refresh();
  }

  // ---------------------------------------------------------- its database

  const database = databaseForm(ctx, {
    slug: () => slug.value.trim() || "app",
    choice: "none",
    name: "",
    onChange: () => (typed.database = true),
    onServers: () => preselect(),
  });
  const wants = h("p", { class: "st-aside", hidden: true });
  const databaseSection = panelSection("Database", [wants, database.el]);

  /** The project's own settings say whether it uses MySQL, and which database. */
  function preselect(): void {
    const name = git() ? null : (found?.mysql ?? null);
    wants.hidden = name === null;
    wants.textContent = name ? `The project's .env asks for a MySQL database named ${name}.` : "The project's .env asks for a MySQL database.";
    const servers = database.servers();
    if (typed.database || !servers) return;
    const on = servers.server.installed && servers.server.running ? "server" : servers.account.installed ? "account" : "none";
    if (name === null || on === "none") database.set("none", "");
    else database.set(on, servers[on].databases.includes(name) ? name : "");
  }

  // ---------------------------------------------------------- its variables

  const env = textArea("", "APP_ENV=production\nAPP_KEY=…", 5);
  env.setAttribute("aria-label", "Variables, one NAME=value per line");
  env.dataset.sync = "off";
  const envNote = h("p", { class: "syn-hint" });
  const envOffer = h("p", { class: "st-aside", hidden: true });
  const envSection = panelSection("Variables", [envNote, envOffer, h("div", { class: "st-field-wide" }, env)]);

  function setEnv(text: string): void {
    env.value = text;
    env.rows = Math.min(14, Math.max(5, text.split("\n").length));
    renderEnv();
    env.focus();
  }

  /** Put these among what is written there, each on its own line. */
  function writeEnv(values: Record<string, string>): void {
    const lines = env.value.trim() ? env.value.trimEnd().split("\n") : [];
    for (const [name, value] of Object.entries(values)) {
      const line = formatEnv({ [name]: value });
      const at = lines.findIndex((one) => one.replace(/^\s*(export\s+)?/, "").split("=")[0]!.trim() === name);
      if (at < 0) lines.push(line);
      else lines[at] = line;
    }
    setEnv(lines.join("\n"));
  }

  /** What the project brings along, and what to write besides. */
  function renderEnv(): void {
    const files = git() ? [] : (found?.env ?? []);
    const main = envOf(files);
    const example = exampleOf(files);
    const there = parseEnv(env.value).env;
    const count = main ? Object.keys(main).length : 0;
    const keeps = "RAST keeps it encrypted.";
    envNote.textContent = git()
      ? `Optional. A repository usually leaves its .env out: paste yours here, one NAME=value per line. ${keeps}`
      : count
        ? `The project's .env goes along, with its ${count} variable${count === 1 ? "" : "s"}. What you write here goes before it. ${keeps}`
        : `Optional, one NAME=value per line. ${keeps}`;
    const better = forVisitors({ ...main, ...there });
    const lines = Object.entries(better).map(([name, value]) => `${name}=${value}`);
    const wanted = !count && example && !env.value.trim() ? Object.keys(envOf([example], example.name)!).length : 0;
    envOffer.hidden = !lines.length && !wanted;
    if (lines.length) {
      const one = lines.length === 1;
      envOffer.replaceChildren(`${one ? "One setting is" : `${lines.length} settings are`} for a developer's computer. For visitors: ${lines.join(", ")}. `, smallButton(one ? "Write it here" : "Write them here", () => writeEnv(better)));
    } else if (wanted) envOffer.replaceChildren(`The project has no .env. Its ${example!.name} shows the ${wanted} variables it wants. `, smallButton("Start from it", () => setEnv(example!.text!.trim())));
  }
  env.addEventListener("input", renderEnv);

  // ---------------------------------------------------------- the page

  const back = h("button", { class: "btn btn-ghost btn-icon btn-sm st-back", type: "button", title: "All web apps", ariaLabel: "All web apps" }, iconSvg("arrowLeft", 17));
  back.addEventListener("click", () => void studio.go({ page: "home" }));
  const rest = h("div", {}, foundSection, panelSection("Name and address", [formRow("Name", name), formRow("Address", h("div", { class: "st-prefixed" }, h("span", {}, "/app/"), slug), slugNote), formRow("Who can open it", who.el)]), databaseSection, envSection);
  const body = h("div", { class: "st-scroll" }, panelSection("Where is the project?", [source.el, folderRow, gitRows]), rest);
  const add = h("button", { class: "btn btn-sm", type: "button" }, "Add without deploying");
  const deploy = h("button", { class: "btn btn-sm btn-primary", type: "button" }, iconSvg("upload", 14), "Deploy");
  add.addEventListener("click", () => create(add, false));
  deploy.addEventListener("click", () => create(deploy, true));
  const el = h(
    "div",
    { class: "st-page" },
    h("header", { class: "st-head is-app" }, back, h("div", { class: "st-head-main" }, h("h2", { class: "st-title" }, "New web app"), h("p", { class: "st-head-text" }, "RAST builds it, starts it in a container of its own and puts it online."))),
    body,
    h("div", { class: "st-foot" }, h("span", { class: "st-foot-text" }, "Everything here can be changed later."), add, deploy),
  );

  /** Pages alone have nothing to use a database with. */
  const onlyPages = (): boolean => !git() && found?.detected?.mode === "static" && !command.value.trim();

  function show(): void {
    folderRow.hidden = git();
    gitRows.hidden = !git();
    rest.hidden = !chosen();
    add.disabled = deploy.disabled = !chosen();
    databaseSection.hidden = onlyPages();
    renderEnv();
    renderFound();
  }

  function create(button: HTMLButtonElement, thenDeploy: boolean): void {
    studio.act(button, async () => {
      const wrong = (control: HTMLElement, text: string): Error => {
        control.focus();
        return new Error(text);
      };
      // The folder may be another one since RAST looked.
      if (!git()) await (folder.value.trim() === lookedAt ? looking : look());
      if (!git() && !found) throw wrong(folder, folder.value.trim() ? folderNote.textContent! : "Choose the project's folder first.");
      if (!name.value.trim()) throw wrong(name, "Give the app a name.");
      const problem = slugProblem(slug.value, taken);
      if (problem) throw wrong(slug, problem);
      const read = parseEnv(env.value);
      if (read.bad.length) throw wrong(env, `Write each variable as NAME=value. Check this line: ${read.bad[0]}`);
      const variables = envFrom(envRows(read.env));
      if (variables.problem) throw wrong(env, variables.problem.text);
      const res = await ctx.api.post<{ project: ProjectView }>("/api/studio/projects", {
        name: name.value.trim(),
        slug: slug.value.trim(),
        visibility: who.value(),
        ...(git() ? { gitUrl: repository.value.trim(), gitBranch: branch.value.trim() } : { folder: found!.folder }),
        buildCommand: build.value.trim(),
        command: command.value.trim(),
        publicDir: publicDir.value.trim(),
        env: variables.env,
        ...(onlyPages() ? {} : database.value()),
      });
      made = true;
      studio.keep(res.project);
      await studio.go({ page: "app", id: res.project.id, tab: "overview" });
      if (thenDeploy) await studio.deploy(res.project.id);
    });
  }

  suggest();
  show();
  if (startFolder) void look();
  else window.setTimeout(() => !disposed && folder.focus(), 30);
  return {
    el,
    dirty: () => !made && (folder.value.trim() !== startFolder || repository.value.trim() !== "" || env.value.trim() !== "" || typed.name || typed.slug || typed.database),
    dispose() {
      disposed = true;
      window.clearTimeout(timer);
    },
  };
}
