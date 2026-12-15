// An app's settings: its name and who may open it, where it comes from, how
// it is built, checked and started, and what stays between deployments.

import { h } from "../../core/dom";
import { hint, panelSection, radioGroup } from "../controlpanel/panel";
import { deleteApp, openFolder, packageApp, takeOffline } from "./actions";
import { slugProblem, type ProjectView } from "./model";
import { formRow, saveBar, selectInput, smallButton, textArea, textInput } from "./parts";
import type { Studio, TabPage } from "./studio";

export const WHO: Array<{ value: ProjectView["visibility"]; label: string; hint: string }> = [
  { value: "public", label: "Everyone with the address", hint: "A public website. Domains of its own need this." },
  { value: "auth", label: "People signed in to RAST", hint: "Every account of this server." },
  { value: "private", label: "Only its owner", hint: "Administrators too." },
];

const MODES = [
  ["auto", "RAST finds out"],
  ["static", "Pages (HTML, or a build that makes them)"],
  ["server", "A server of its own"],
] as const;

/** What can be saved; each as the server keeps it. */
type Values = Pick<ProjectView, "name" | "slug" | "visibility" | "gitUrl" | "gitBranch" | "mode" | "buildCommand" | "command" | "publicDir" | "testCommand" | "healthPath" | "beforeLive" | "promote" | "persist">;

/** Those that change nothing about what is deployed. */
const AT_ONCE: ReadonlyArray<keyof Values> = ["name", "slug", "visibility", "promote"];

const valuesOf = (p: ProjectView): Values => ({
  name: p.name,
  slug: p.slug,
  visibility: p.visibility,
  gitUrl: p.gitUrl,
  gitBranch: p.gitBranch,
  mode: p.mode,
  buildCommand: p.buildCommand,
  command: p.command,
  publicDir: p.publicDir,
  testCommand: p.testCommand,
  healthPath: p.healthPath,
  beforeLive: p.beforeLive,
  promote: p.promote,
  persist: p.persist,
});

export function settingsTab(studio: Studio, id: string): TabPage {
  const { ctx } = studio;
  const body = h("div", { class: "st-scroll" });
  let project = studio.find(id)!;
  let read: () => Values = () => valuesOf(project);
  /** Sections someone opened or closed here stay so. */
  const folds = new Map<string, boolean>();

  /** Open when something in it was chosen, with what it is in a few words. */
  function fold(title: string, set: boolean, about: string, rows: Array<Node | null>): HTMLElement {
    const section = panelSection(title, rows, { collapsible: true, open: folds.get(title) ?? set, aside: h("span", {}, about) }) as HTMLDetailsElement;
    section.querySelector("summary")!.addEventListener("click", () => folds.set(title, !section.open));
    return section;
  }

  function differing(): Array<keyof Values> {
    const [was, is] = [valuesOf(project), read()];
    return (Object.keys(is) as Array<keyof Values>).filter((key) => is[key] !== was[key]);
  }
  const changed = (): void => {
    const keys = differing();
    bar.set(keys.length > 0, keys.some((key) => !AT_ONCE.includes(key)));
  };
  const bar = saveBar({
    save: (button, thenDeploy) =>
      studio.act(button, async () => {
        const keys = differing();
        const is = read();
        // Only what was changed here: the rest may have changed elsewhere.
        const patch = Object.fromEntries(keys.map((key) => [key, key === "persist" ? is.persist.split("\n").filter(Boolean) : is[key]]));
        const res = await ctx.api.patch<{ project: ProjectView }>(studio.path(id), patch);
        project = res.project;
        fill();
        studio.keep(project);
        if (thenDeploy) await studio.deploy(id);
        else ctx.toast.success("Saved.");
      }),
    reset: () => fill(),
  });

  /** Who hands over the files, and the way back to RAST fetching them. */
  function handoverRow(p: ProjectView): HTMLElement {
    const who = p.filesFromName ?? "An app package that is no longer installed";
    const stop = smallButton("Fetch it myself", (button) =>
      studio.act(button, async () => {
        const res = await ctx.api.patch<{ project: ProjectView }>(studio.path(id), { filesFrom: "" });
        project = res.project;
        fill();
        studio.keep(project);
        ctx.toast.success("RAST fetches the repository itself from the next deployment.");
      }),
      { ghost: true, title: "RAST fetches the repository itself, as for a public one" },
    );
    return formRow("Files", h("div", { class: "st-path" }, h("span", {}, `${who} hands them over`), stop), "For a public repository, RAST can fetch the files itself.");
  }

  function fill(): void {
    const p = project;
    const found = p.detected;
    const fromGit = p.gitUrl !== "";
    const top = body.scrollTop;

    const name = textInput(p.name);
    const slug = textInput(p.slug, "", true);
    const slugNote = h("span", {});
    const taken = studio.projects().filter((one) => one.id !== id).map((one) => one.slug);
    const noteSlug = (): void => {
      const problem = slugProblem(slug.value, taken);
      slugNote.textContent = problem || (slug.value.trim() === p.slug || !p.deployed ? `${window.location.origin}/app/${slug.value.trim()}` : "The old address closes at once when you save.");
      slugNote.classList.toggle("st-error", problem !== "");
    };
    noteSlug();
    slug.addEventListener("input", noteSlug);
    const who = radioGroup({ name: `st-who-${id}`, value: p.visibility, choices: WHO, onChange: changed });

    const gitUrl = textInput(p.gitUrl, "https://github.com/you/app.git", true);
    const gitBranch = textInput(p.gitBranch, "main", true);

    const mode = selectInput(p.mode, MODES);
    const build = textArea(p.buildCommand, found?.buildCommand || "Found out when it is deployed");
    const command = textInput(p.command, found?.command || "e.g. node server.js", true);
    const publicDir = textInput(p.publicDir, found?.publicDir || "e.g. dist", true);

    const tests = textArea(p.testCommand, "e.g. npm test");
    const health = textInput(p.healthPath, "e.g. /health", true);
    const beforeLive = textArea(p.beforeLive, "e.g. php artisan migrate --force");
    const promote = radioGroup({
      name: `st-promote-${id}`,
      value: p.promote,
      onChange: changed,
      choices: [
        { value: "auto", label: "By itself, once it passes the checks" },
        { value: "manual", label: "When I press Promote", hint: "It waits at an address of its own, where you can look at it, while the live one goes on." },
      ],
    });
    const persist = textArea(p.persist, "e.g. storage\ndatabase/database.sqlite", 3);

    read = () => ({
      name: name.value.trim(),
      slug: slug.value.trim(),
      visibility: who.value() as Values["visibility"],
      gitUrl: fromGit ? gitUrl.value.trim() : p.gitUrl,
      gitBranch: fromGit ? gitBranch.value.trim() : p.gitBranch,
      mode: mode.value as Values["mode"],
      buildCommand: build.value.trim(),
      command: command.value.trim(),
      publicDir: publicDir.value.trim(),
      testCommand: tests.value.trim(),
      healthPath: health.value.trim(),
      beforeLive: beforeLive.value.trim(),
      promote: promote.value() as Values["promote"],
      persist: persist.value
        .split(/\r?\n/)
        .map((line) => line.trim())
        .filter(Boolean)
        .join("\n"),
    });

    const act = (label: string, text: string, button: HTMLElement): HTMLElement => h("div", { class: "syn-field st-act" }, h("div", {}, h("strong", {}, label), h("p", { class: "syn-hint" }, text)), button);
    const busy = p.status === "deploying";
    body.replaceChildren(
      panelSection("General", [
        formRow("Name", name),
        formRow("Address", h("div", { class: "st-prefixed" }, h("span", {}, "/app/"), slug), slugNote),
        formRow("Who can open it", who.el),
      ]),
      panelSection(
        "Where it comes from",
        fromGit
          ? [
              formRow("Repository", gitUrl, p.filesFrom ? `${p.filesFromName ?? "An app package"} reads this repository for RAST.` : "The https:// address of a public repository."),
              formRow("Branch", gitBranch, p.filesFrom ? `Deploy waits for ${p.filesFromName ?? "the app package"} to hand over its newest commit.` : "Deploy fetches its newest commit."),
              ...(p.filesFrom && !p.previewOf ? [handoverRow(p)] : []),
            ]
          : [formRow("Folder", h("div", { class: "st-path" }, h("code", {}, p.folder), smallButton("Open", () => openFolder(studio, p), { ghost: true })), "Deploy copies the folder as it is at that moment. RAST Pro can also deploy it each time the folder changes.")],
      ),
      fold("Build and start", p.mode !== "auto" || Boolean(p.buildCommand || p.command || p.publicDir), p.buildCommand || p.command || p.publicDir ? "Your own commands" : (found?.kind ?? "RAST finds out"), [
        hint("Leave a field empty to use what RAST finds, shown in grey. A rast.toml in the project can say the same."),
        formRow("What it is", mode),
        formRow("Build command", build),
        formRow("Start command", command, "The app listens on 0.0.0.0 and the port in $PORT."),
        formRow("Folder with the pages", publicDir, "For apps without a server, inside the project."),
      ]),
      fold("Checks before it goes live", Boolean(p.testCommand || p.healthPath || p.beforeLive) || p.promote === "manual", p.promote === "manual" ? "Waits for Promote" : "Goes live by itself", [
        hint("A deployment that fails a check never reaches visitors: the live one stays. A new server is watched for two minutes more, and the one before it comes back when it stops answering."),
        formRow("Test command", tests, "Runs after the build, without the app's data. Empty: no tests."),
        formRow("Health check path", health, "Has to answer 2xx or 3xx three times in a row. Empty: any answer at / counts."),
        formRow("Last command", beforeLive, "Runs in the new deployment once it answers, such as database migrations. RAST keeps a copy of /data first. Empty: none."),
        formRow("It goes live", promote.el),
      ]),
      fold("Files that stay between deployments", p.persist !== "", p.persist ? "Your own list" : "What the framework needs", [
        hint("Each deployment is a fresh copy of the project. These paths live in the app's data folder (/data) instead, so what the app writes there stays."),
        formRow("Paths", persist, "One per line, inside the project. Empty: what RAST knows of the framework, such as Laravel's storage and SQLite file, or Django's db.sqlite3."),
      ]),
      panelSection("This app", [
        act(p.packageId ? "Its app on the desktop" : "An app on the desktop", p.packageId ? "Update the app on RAST's desktop to the live deployment." : "Puts the live deployment on RAST's desktop as an app with an icon of its own.", smallButton(p.packageId ? "Update" : "Add", (button) => studio.act(button, () => packageApp(studio, id)), { icon: "package", disabled: busy })),
        p.deployed ? act("Take it offline", "Stops it and closes its addresses. Everything stays, and Deploy brings it back.", smallButton("Take offline…", (button) => studio.act(button, () => takeOffline(studio, project)), { icon: "wifiOff", disabled: busy })) : null,
        act("Delete it", `Deletes its deployments, variables and data folder. ${fromGit ? "The repository" : "Your project's folder"} and its database stay.`, deleteButton(busy)),
      ]),
    );
    body.scrollTop = top;
    for (const type of ["input", "change"]) for (const control of body.querySelectorAll("input, select, textarea")) control.addEventListener(type, changed);
    bar.set(false);
  }

  function deleteButton(busy: boolean): HTMLButtonElement {
    const button = smallButton("Delete…", (pressed) => studio.act(pressed, () => deleteApp(studio, project)), { icon: "trash", disabled: busy });
    button.classList.add("btn-danger");
    return button;
  }

  fill();
  return {
    el: body,
    foot: bar.el,
    dirty: () => differing().length > 0,
    update() {
      const p = studio.find(id);
      if (!p) return;
      const typing = differing().length > 0;
      const same = JSON.stringify([valuesOf(p), p.detected, p.deployed, p.status, p.packageId]) === JSON.stringify([valuesOf(project), project.detected, project.deployed, project.status, project.packageId]);
      project = p;
      if (!typing && !same) fill();
      else if (typing) changed();
    },
  };
}
