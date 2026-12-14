// An app's variables: a row each, hidden until asked for, with a way to paste
// a whole .env. What RAST gives the app is listed apart.

import { copyButton } from "../../core/components";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { copyText, errorMessage, modal } from "../../core/ui";
import { hint, panelSection } from "../controlpanel/panel";
import { envFrom, envRows, formatEnv, mergeEnv, parseEnv, rebaseEnv, sameEnv, type EnvRow, type ProjectView } from "./model";
import { saveBar, smallButton, textArea } from "./parts";
import type { Studio, TabPage } from "./studio";

interface EnvAnswer {
  env: Record<string, string>;
  /** What RAST gives the app for its database. */
  given: Record<string, string>;
}

interface Row {
  el: HTMLElement;
  name: HTMLInputElement;
  value: HTMLTextAreaElement;
  problem: HTMLElement;
  shown: boolean;
}

const FROM_RAST: Array<[string, string]> = [
  ["PORT", "the port the app listens on"],
  ["HOST", "0.0.0.0, the address it listens on"],
  ["DATA_DIR", "/data, the folder whose files stay between deployments"],
];

export function variablesTab(studio: Studio, id: string): TabPage {
  const { ctx } = studio;
  const body = h("div", { class: "st-scroll" }, h("p", { class: "st-none" }, "Reading the variables…"));
  const list = h("div", { class: "st-env" });
  const givenBox = h("div", {});
  let saved: EnvAnswer | null = null;
  /** The app as it was when the variables were read. */
  let readAt = 0;
  let rows: Row[] = [];
  let all = false;
  let disposed = false;

  const bar = saveBar({ save: (button, thenDeploy) => save(button, thenDeploy), reset: () => saved && fill(saved) });
  const showAll = smallButton("Show values", () => {
    all = !all;
    for (const row of rows) show(row, all);
    showAll.lastChild!.textContent = all ? "Hide values" : "Show values";
    renderGiven();
  }, { icon: "eye", ghost: true });

  // ---------------------------------------------------------- rows

  function show(row: Row, shown: boolean): void {
    row.shown = shown;
    row.value.classList.toggle("is-hidden-value", !shown);
    // A key of several lines shows them all while it is seen.
    row.value.rows = shown ? Math.min(8, Math.max(1, row.value.value.split("\n").length)) : 1;
    const eye = row.el.querySelector<HTMLButtonElement>(".st-env-eye")!;
    eye.replaceChildren(iconSvg(shown ? "eyeOff" : "eye", 15));
    eye.title = shown ? "Hide the value" : "Show the value";
    eye.setAttribute("aria-label", eye.title);
  }

  function makeRow(from: EnvRow): Row {
    const name = h("input", { class: "input is-mono", type: "text", value: from.name, placeholder: "NAME", ariaLabel: "Name", spellcheck: false, autocomplete: "off" });
    const value = textArea(from.value, "Value", 1);
    value.setAttribute("aria-label", "Value");
    const eye = h("button", { class: "btn btn-ghost btn-icon btn-sm st-env-eye", type: "button" });
    const remove = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "Remove this variable", ariaLabel: "Remove this variable" }, iconSvg("trash", 15));
    const problem = h("p", { class: "st-error st-env-problem", hidden: true });
    const row: Row = { el: h("div", { class: "st-env-row" }, name, value, eye, remove, problem), name, value, problem, shown: false };
    eye.addEventListener("click", () => show(row, !row.shown));
    remove.addEventListener("click", () => {
      const index = rows.indexOf(row);
      rows.splice(index, 1);
      row.el.remove();
      (rows[index] ?? rows[index - 1])?.name.focus();
      changed();
    });
    // A value that is written can be seen while it is.
    value.addEventListener("focus", () => value.classList.remove("is-hidden-value"));
    value.addEventListener("blur", () => show(row, row.shown));
    value.addEventListener("keydown", (event) => {
      if (event.key !== "Enter" || event.shiftKey) return;
      event.preventDefault();
      const next = rows[rows.indexOf(row) + 1];
      if (next) next.name.focus();
      else add().name.focus();
    });
    // Lines of a .env pasted into a name become rows.
    name.addEventListener("paste", (event) => {
      const text = event.clipboardData?.getData("text") ?? "";
      if (!text.includes("=")) return;
      const read = parseEnv(text);
      if (!Object.keys(read.env).length) return;
      event.preventDefault();
      paste(read.env);
    });
    for (const input of [name, value]) input.addEventListener("input", changed);
    show(row, all);
    return row;
  }

  function draw(next: readonly EnvRow[]): void {
    rows = next.map(makeRow);
    list.replaceChildren(...rows.map((row) => row.el));
  }

  function add(): Row {
    const row = makeRow({ name: "", value: "" });
    rows.push(row);
    list.append(row.el);
    changed();
    return row;
  }

  const now = (): EnvRow[] => rows.map((row) => ({ name: row.name.value, value: row.value.value }));

  function paste(env: Record<string, string>): void {
    const merged = mergeEnv(now(), env);
    draw(merged.rows);
    changed();
    const said = [merged.added ? `${merged.added} added` : "", merged.changed ? `${merged.changed} changed` : ""].filter(Boolean).join(", ");
    ctx.toast.success(said ? `Variables: ${said}. Save to keep them.` : "These variables are there already.");
  }

  function dirty(): boolean {
    if (!saved) return false;
    const { env, problem } = envFrom(now());
    return problem !== null || !sameEnv(env, saved.env);
  }

  function changed(): void {
    for (const row of rows) {
      row.problem.hidden = true;
      row.name.classList.remove("is-invalid");
    }
    bar.set(dirty());
    empty.hidden = rows.length > 0;
  }

  // ---------------------------------------------------------- saving

  function save(button: HTMLButtonElement, thenDeploy: boolean): void {
    const { env, problem } = envFrom(now());
    if (problem) {
      const row = rows[problem.row]!;
      row.problem.textContent = problem.text;
      row.problem.hidden = false;
      row.name.classList.add("is-invalid");
      row.name.focus();
      return;
    }
    studio.act(button, async () => {
      // Another page may have saved variables since these were read.
      const there = (await ctx.api.get<EnvAnswer>(studio.path(id, "/env"))).env;
      const res = await ctx.api.put<{ project: ProjectView }>(studio.path(id, "/env"), { env: rebaseEnv(saved!.env, env, there) });
      saved = { ...saved!, env };
      bar.set(false);
      if (res.project.deployed) studio.waiting.add(id);
      studio.keep(res.project);
      if (thenDeploy) await studio.deploy(id);
      else ctx.toast.success("Saved.");
    });
  }

  // ---------------------------------------------------------- the page

  function pasteDialog(): void {
    const area = textArea("", "APP_ENV=production\nAPP_KEY=…", 12);
    area.setAttribute("aria-label", "The text of a .env file");
    modal({
      within: ctx.root,
      title: "Paste a .env file",
      body: h("div", { class: "col" }, h("p", { class: "syn-hint" }, "One NAME=value per line. A variable that is there already gets the new value; nothing is saved before you press Save."), area),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: (close) => close() },
        {
          label: "Add them",
          variant: "primary",
          keepOpen: true,
          onClick: (close) => {
            const read = parseEnv(area.value);
            if (read.bad.length) {
              ctx.toast.error(`Write each variable as NAME=value. Check this line: ${read.bad[0]}`);
              return;
            }
            close();
            if (Object.keys(read.env).length) paste(read.env);
          },
        },
      ],
    });
    window.setTimeout(() => area.focus(), 40);
  }

  const addBtn = smallButton("Add a variable", () => add().name.focus(), { icon: "plus" });
  const pasteBtn = smallButton("Paste a .env", pasteDialog, { icon: "paste" });
  const copyBtn = smallButton("Copy all", () => void copyText(formatEnv(envFrom(now()).env)).then((ok) => ok && ctx.toast.success("Copied as a .env file.")), { icon: "copy", ghost: true });
  const empty = h("p", { class: "st-none", hidden: true }, "No variables yet. An app's keys and settings go here, such as APP_KEY or an API token.");

  function renderGiven(): void {
    const p = studio.find(id);
    const given = saved?.given ?? {};
    const names = Object.keys(given);
    const hide = (name: string): boolean => !all && (name.includes("PASSWORD") || name === "DATABASE_URL");
    givenBox.replaceChildren(
      panelSection("Set by RAST", [
        ...FROM_RAST.map(([name, what]) => h("div", { class: "syn-field st-given" }, h("code", {}, name), h("span", { class: "st-app-sub" }, what))),
        ...names.map((name) => h("div", { class: "syn-field st-given" }, h("code", {}, name), h("span", { class: `st-given-value${hide(name) ? " is-hidden-value" : ""}` }, hide(name) ? "••••••••••••" : given[name]!), copyButton(given[name]!, `Copy ${name}`))),
        names.length
          ? hint("The database's are for the live deployment. A variable above with the same name goes first.")
          : p?.nextDatabase
            ? hint("The database's names follow here once the app is deployed with it.")
            : null,
      ]),
    );
  }

  function fill(answer: EnvAnswer): void {
    draw(envRows(answer.env));
    renderGiven();
    changed();
  }

  async function load(): Promise<void> {
    const p = studio.find(id);
    try {
      const answer = await ctx.api.get<EnvAnswer>(studio.path(id, "/env"));
      if (disposed || dirty()) return;
      const first = saved === null;
      saved = { env: answer.env, given: answer.given ?? {} };
      readAt = p?.updatedAt ?? 0;
      if (first) {
        body.replaceChildren(
          hint("The build and the app read these as environment variables. RAST keeps them encrypted. What a build puts into pages can be read by everyone who opens them."),
          h("div", { class: "syn-toolbar" }, addBtn, pasteBtn, h("span", { class: "syn-toolbar-end" }), showAll, copyBtn),
          list,
          empty,
          givenBox,
        );
      }
      fill(saved);
    } catch (error) {
      if (!disposed && !saved) body.replaceChildren(h("p", { class: "st-none" }, errorMessage(error)));
    }
  }

  void load();
  return {
    el: body,
    foot: bar.el,
    dirty,
    update() {
      const p = studio.find(id);
      if (saved && !dirty() && p && p.updatedAt !== readAt) void load();
    },
    dispose: () => (disposed = true),
  };
}
