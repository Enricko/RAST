// An app's variables. The project's own .env comes first, as it is there,
// with every value open to a change that RAST keeps and that goes before the
// file; then what only RAST has, the other .env files, and what RAST sets.

import { copyButton } from "../../core/components";
import { h } from "../../core/dom";
import { formatDateTime, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { copyText, errorMessage, modal } from "../../core/ui";
import { hint, panelSection } from "../controlpanel/panel";
import { openFile } from "./actions";
import { addresses, envFrom, envNameProblem, envOf, envRows, exampleOf, formatEnv, forVisitors, isSecret, parseEnv, RAST_SETS, rebaseEnv, sameEnv, type EnvAnswer, type EnvFile, type EnvRow, type ProjectView } from "./model";
import { notice, poll, redraw, relabel, saveBar, smallButton, textArea } from "./parts";
import type { Studio, TabPage } from "./studio";

/** A list is worth a search box from this many variables on. */
const SEARCH_FROM = 12;
/** The files are read again this often while nobody writes here. */
const FILES_EVERY = 10_000;

/** A variable in the project's .env. */
interface FileRow {
  kind: "file";
  el: HTMLElement;
  name: string;
  /** As the file has it. */
  file: string;
  /** The app's database has it, and goes before the file. */
  given: string | undefined;
  /** RAST sets it itself, or it cannot be set here. */
  fixed: string;
  /** RAST keeps the value of its own. */
  own: boolean;
  value: HTMLTextAreaElement;
  shown: boolean;
}

/** One that only RAST has. */
interface OwnRow {
  kind: "own";
  el: HTMLElement;
  name: HTMLInputElement;
  value: HTMLTextAreaElement;
  problem: HTMLElement;
  shown: boolean;
}

type Row = FileRow | OwnRow;

const nameOf = (row: Row): string => (row.kind === "file" ? row.name : row.name.value.trim());

export function variablesTab(studio: Studio, id: string): TabPage {
  const { ctx } = studio;
  const body = h("div", { class: "st-scroll", dataset: { sync: "off" } }, h("p", { class: "st-none" }, "Reading the variables…"));
  const top = h("div", { class: "st-hints" });
  const drawTop = redraw(top);
  const fileBox = h("div", {});
  const fileList = h("div", { class: "st-vars" });
  const ownList = h("div", { class: "st-vars" });
  const ownBox = h("div", {});
  const otherBox = h("div", {});
  const givenBox = h("div", {});
  let saved: EnvAnswer | null = null;
  /** The app as it was when the variables were read. */
  let readAt = 0;
  let fileRows: FileRow[] = [];
  let ownRows: OwnRow[] = [];
  let all = false;
  let disposed = false;

  const bar = saveBar({ save: (button, thenDeploy) => save(button, thenDeploy), reset: () => saved && fill(saved) });

  // ---------------------------------------------------------- one variable

  /** A value that stays hidden until someone asks for it, or writes it. */
  const hidden = (row: Row): boolean => !row.shown && !all && isSecret(nameOf(row), row.value.value) && document.activeElement !== row.value;

  function paint(row: Row): void {
    const secret = isSecret(nameOf(row), row.value.value);
    const hide = hidden(row);
    row.value.classList.toggle("is-hidden-value", hide);
    // A key of several lines shows them while it is seen.
    row.value.rows = hide ? 1 : Math.min(8, Math.max(1, row.value.value.split("\n").length));
    const eye = row.el.querySelector<HTMLButtonElement>(".st-var-eye")!;
    eye.hidden = !secret || all;
    eye.replaceChildren(iconSvg(row.shown ? "eyeOff" : "eye", 15));
    eye.title = row.shown ? "Hide the value" : "Show the value";
    eye.setAttribute("aria-label", `${eye.title} of ${nameOf(row) || "this variable"}`);
    if (row.kind === "file") {
      row.el.classList.toggle("is-own", row.own);
      const tag = row.el.querySelector<HTMLElement>(".st-var-tag")!;
      tag.textContent = row.own ? "Changed here" : row.fixed || (row.given !== undefined ? "From its database" : "");
      tag.title = row.own ? `The file has: ${isSecret(row.name, row.file) ? "another value" : row.file || "nothing"}` : "";
      row.el.querySelector<HTMLElement>(".st-var-undo")!.hidden = !row.own;
    }
  }

  function makeValue(text: string, name: string): HTMLTextAreaElement {
    const value = textArea(text, "", 1);
    value.setAttribute("aria-label", name ? `Value of ${name}` : "Value");
    return value;
  }

  const eyeButton = (): HTMLButtonElement => h("button", { class: "btn btn-ghost btn-icon btn-sm st-var-eye", type: "button" });

  function listen(row: Row): void {
    row.el.querySelector(".st-var-eye")!.addEventListener("click", () => {
      row.shown = !row.shown;
      paint(row);
    });
    // What is being written is seen.
    row.value.addEventListener("focus", () => paint(row));
    row.value.addEventListener("blur", () => paint(row));
    row.value.addEventListener("keydown", (event) => {
      if (event.key !== "Enter" || event.shiftKey) return;
      event.preventDefault();
      const rows: Row[] = [...fileRows, ...ownRows].filter((one) => !one.el.hidden && !(one.kind === "file" && one.fixed));
      const next = rows[rows.indexOf(row) + 1];
      if (next) (next.kind === "own" ? next.name : next.value).focus();
      else addOwn().name.focus();
    });
  }

  function makeFileRow(name: string, file: string, answer: EnvAnswer): FileRow {
    const mine = answer.env[name];
    const given = answer.given[name];
    const fixed = RAST_SETS.some(([one]) => one === name) ? "RAST sets its own" : envNameProblem(name) ? "Only from the file" : "";
    const value = makeValue(mine ?? given ?? file, name);
    value.readOnly = fixed !== "";
    const undo = h("button", { class: "btn btn-ghost btn-icon btn-sm st-var-undo", type: "button", title: `Use the file's value of ${name} again`, ariaLabel: `Use the file's value of ${name} again` }, iconSvg("restore", 15));
    const el = h("div", { class: `st-var${fixed ? " is-fixed" : ""}` }, h("span", { class: "st-var-name", title: name }, name), value, h("span", { class: "st-var-tag" }), h("span", { class: "st-var-buttons" }, eyeButton(), undo));
    const row: FileRow = { kind: "file", el, name, file, given, fixed, own: mine !== undefined, value, shown: false };
    value.addEventListener("input", () => {
      row.own = value.value !== (given ?? file);
      paint(row);
      changed();
    });
    undo.addEventListener("click", () => {
      value.value = given ?? file;
      row.own = false;
      paint(row);
      changed();
      value.focus();
    });
    listen(row);
    paint(row);
    return row;
  }

  function makeOwnRow(from: EnvRow): OwnRow {
    const name = h("input", { class: "input is-mono st-var-name", type: "text", value: from.name, placeholder: "NAME", ariaLabel: "Name", spellcheck: false, autocomplete: "off" });
    const value = makeValue(from.value, from.name);
    value.placeholder = "Value";
    const remove = h("button", { class: "btn btn-ghost btn-icon btn-sm", type: "button", title: "Remove this variable", ariaLabel: "Remove this variable" }, iconSvg("trash", 15));
    const problem = h("p", { class: "st-error st-var-problem", hidden: true, role: "alert" });
    const row: OwnRow = { kind: "own", el: h("div", { class: "st-var is-mine" }, name, value, h("span", { class: "st-var-buttons" }, eyeButton(), remove), problem), name, value, problem, shown: false };
    remove.addEventListener("click", () => {
      const index = ownRows.indexOf(row);
      ownRows.splice(index, 1);
      row.el.remove();
      (ownRows[index] ?? ownRows[index - 1])?.name.focus();
      changed();
    });
    // Lines of a .env pasted into a name become rows.
    name.addEventListener("paste", (event) => {
      const text = event.clipboardData?.getData("text") ?? "";
      if (!text.includes("=")) return;
      const read = parseEnv(text);
      if (!Object.keys(read.env).length) return;
      event.preventDefault();
      take(read.env);
    });
    name.addEventListener("input", () => {
      paint(row);
      changed();
    });
    value.addEventListener("input", changed);
    listen(row);
    paint(row);
    return row;
  }

  function addOwn(from: EnvRow = { name: "", value: "" }): OwnRow {
    const row = makeOwnRow(from);
    ownRows.push(row);
    ownList.append(row.el);
    changed();
    return row;
  }

  // ---------------------------------------------------------- what is written

  /** Every variable RAST is to keep, with the row of a problem. */
  function written(): { env: Record<string, string>; problem: { row: OwnRow; text: string } | null } {
    const { env, problem } = envFrom(ownRows.map((row) => ({ name: row.name.value, value: row.value.value })));
    for (const row of fileRows) if (row.own && !(row.name in env)) env[row.name] = row.value.value;
    return { env, problem: problem && { row: ownRows[problem.row]!, text: problem.text } };
  }

  function dirty(): boolean {
    if (!saved) return false;
    const { env, problem } = written();
    return problem !== null || !sameEnv(env, saved.env);
  }

  function changed(): void {
    for (const row of ownRows) {
      row.problem.hidden = true;
      row.name.classList.remove("is-invalid");
    }
    bar.set(dirty());
    renderOwnHead();
    renderTop();
  }

  /** Put these over what is there: a name of the file changes there. */
  function take(env: Record<string, string>): number {
    // A row without a name or value was only waiting for this.
    for (const row of ownRows.filter((one) => !one.name.value.trim() && !one.value.value)) {
      ownRows.splice(ownRows.indexOf(row), 1);
      row.el.remove();
    }
    let count = 0;
    for (const [name, value] of Object.entries(env)) {
      const there = [...fileRows, ...ownRows].find((row) => nameOf(row) === name);
      if (there?.kind === "file" && there.fixed) continue;
      if (!there) {
        ownRows.push(makeOwnRow({ name, value }));
        ownList.append(ownRows.at(-1)!.el);
      } else if (there.value.value === value) continue;
      else {
        there.value.value = value;
        if (there.kind === "file") there.own = value !== (there.given ?? there.file);
        paint(there);
      }
      count++;
    }
    changed();
    return count;
  }

  const said = (count: number): void => {
    if (count) ctx.toast.success(`${count} variable${count === 1 ? "" : "s"} filled in. Save to keep ${count === 1 ? "it" : "them"}.`);
    else ctx.toast.info("The app has these already.");
  };

  function save(button: HTMLButtonElement, thenDeploy: boolean): void {
    const { env, problem } = written();
    if (problem) {
      const { row, text } = problem;
      row.problem.textContent = text;
      row.problem.hidden = false;
      row.el.hidden = false;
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
      studio.keep(res.project);
      if (thenDeploy) await studio.deploy(id);
      else ctx.toast.success("Saved.");
    });
  }

  // ---------------------------------------------------------- the page

  const showAll = smallButton(
    "Show values",
    () => {
      all = !all;
      for (const row of [...fileRows, ...ownRows]) paint(row);
      showAll.title = "";
      relabel(showAll, all ? "Hide values" : "Show values", all ? "eyeOff" : "eye");
      renderGiven();
      renderOthers();
    },
    { icon: "eye", ghost: true, compact: true },
  );
  const search = h("input", { class: "input st-search", type: "search", placeholder: "Search names", ariaLabel: "Show only variables with this in their name", spellcheck: false, hidden: true });
  search.addEventListener("input", filter);
  const copy = smallButton("Copy as .env", () => void copyText(formatEnv(everything())).then((ok) => ok && ctx.toast.success("Copied every variable as the text of a .env file.")), { icon: "copy", ghost: true, compact: true });
  const tools = h("div", { class: "syn-toolbar" }, smallButton("Add a variable", () => addOwn().name.focus(), { icon: "plus" }), smallButton("Paste a .env", pasteDialog, { icon: "paste" }), h("span", { class: "syn-toolbar-end" }), search, showAll, copy);

  /** What the app has in the end, under the names here. */
  const everything = (): Record<string, string> => ({ ...saved!.given, ...Object.fromEntries(fileRows.map((row) => [row.name, row.value.value])), ...written().env });

  function filter(): void {
    const wanted = search.hidden ? "" : search.value.trim().toLowerCase();
    for (const row of [...fileRows, ...ownRows]) row.el.hidden = wanted !== "" && !nameOf(row).toLowerCase().includes(wanted);
  }

  function pasteDialog(): void {
    const area = textArea("", "APP_ENV=production\nAPP_KEY=…", 12);
    area.setAttribute("aria-label", "The text of a .env file");
    area.dataset.sync = "off";
    area.dataset.autofocus = "true";
    const problem = h("p", { class: "field-error", hidden: true, role: "alert" });
    area.addEventListener("input", () => (problem.hidden = true));
    modal({
      within: ctx.root,
      title: "Paste a .env file",
      body: h("div", { class: "col" }, h("p", { class: "syn-hint" }, "One NAME=value per line. They are filled in on the page, for you to look over and save."), area, problem),
      actions: [
        { label: "Cancel", variant: "ghost", onClick: () => undefined },
        {
          label: "Fill in",
          variant: "primary",
          keepOpen: true,
          onClick: (close) => {
            const read = parseEnv(area.value);
            const count = Object.keys(read.env).length;
            if (read.bad.length || !count) {
              problem.textContent = read.bad.length ? `Write each variable as NAME=value. Check this line: ${read.bad[0]}` : "Paste at least one NAME=value.";
              problem.hidden = false;
              return;
            }
            close();
            said(take(read.env));
          },
        },
      ],
    });
  }

  /** Settings for a developer's computer, and a .env newer than what is live. */
  function renderTop(): void {
    const p = studio.find(id);
    if (!p || !saved) return;
    const address = addresses(p, window.location.origin)[0]?.url ?? "";
    const better = forVisitors(Object.fromEntries([...fileRows.filter((row) => !row.fixed), ...ownRows].map((row) => [nameOf(row), row.value.value])), address);
    const names = Object.keys(better);
    // With other changes that wait, the app's header says it already.
    const newer = saved.files.newer && !p.pending && p.status !== "deploying" && !dirty();
    drawTop([better, newer], () => [
      names.length
        ? notice("warning", names.length === 1 ? `${names[0]} is set for a developer's computer.` : `${names.length} settings are for a developer's computer.`, `For visitors: ${names.map((name) => `${name}=${better[name]!}`).join(", ")}`, [
            smallButton(names.length === 1 ? "Fill it in" : "Fill these in", () => said(take(better)), { title: "Changes them here; the project's file stays as it is" }),
          ])
        : null,
      newer ? notice("info", "The project's .env changed after the last deployment.", "The app gets it when it is deployed again.", [smallButton("Deploy", (button) => studio.act(button, () => studio.deploy(id)), { icon: "upload" })]) : null,
    ]);
  }

  function renderFile(): void {
    const p = studio.find(id);
    if (!p || !saved) return;
    const { files } = saved;
    const main = files.items.find((file) => file.name === ".env");
    if (files.problem) {
      fileBox.replaceChildren(panelSection(".env", [h("p", { class: "st-error" }, `RAST cannot look into the project's folder: ${files.problem}`)]));
      return;
    }
    if (!main) {
      fileBox.replaceChildren();
      return;
    }
    const git = files.from === "deployment";
    const about = h("span", { class: "st-aside-line" }, h("span", { title: formatDateTime(main.modifiedAt) }, git ? `From deployment #${files.release}` : `Changed ${relativeTime(main.modifiedAt)}`), git ? null : smallButton("Open the file", () => openFile(studio, p, ".env"), { ghost: true }));
    fileBox.replaceChildren(
      panelSection(
        git ? "The repository's .env" : "The project's .env",
        [
          main.text === null
            ? h("p", { class: "st-error" }, main.problem ?? "RAST cannot read it.")
            : fileRows.length
              ? hint("It goes along with every deployment. A value you change here is kept by RAST and goes before the file, which stays as it is.")
              : hint("It is there, with no variables in it."),
          fileList,
        ],
        { aside: about },
      ),
    );
  }

  const ownTitle = h("h3", { class: "syn-section-title" });
  const ownHint = h("p", { class: "syn-hint" });
  ownBox.append(h("section", { class: "syn-section" }, ownTitle, h("div", { class: "syn-section-body" }, ownHint, ownList)));

  function renderOwnHead(): void {
    ownTitle.textContent = fileRows.length ? "Only in RAST" : "Variables";
    ownHint.textContent = ownRows.length ? "RAST keeps these encrypted. What a build puts into pages can be read by everyone who opens them." : fileRows.length ? "None yet. A key that the project's .env leaves out can go here." : "None yet. An app's keys and settings go here, such as APP_KEY or an API token.";
  }

  /** The other .env files, and what is to be had from them. */
  function renderOthers(): void {
    if (!saved) return;
    const { items } = saved.files;
    const example = exampleOf(items);
    const open = new Set([...otherBox.querySelectorAll<HTMLDetailsElement>("details[open]")].map((one) => one.dataset.name));
    otherBox.replaceChildren(...items.filter((file) => file.name !== ".env").map((file) => otherFile(file, file === example, open.has(file.name))));
  }

  function otherFile(file: EnvFile, example: boolean, open: boolean): HTMLElement {
    const values = file.text === null ? {} : parseEnv(file.text).env;
    const has = new Set([...fileRows, ...ownRows].map(nameOf));
    const missing = Object.keys(values).filter((name) => !has.has(name) && !envNameProblem(name) && !(name in saved!.given));
    const count = Object.keys(values).length;
    const about = file.text === null ? "Cannot be read" : missing.length ? `${missing.length} of ${count} not set for this app` : `${count} variable${count === 1 ? "" : "s"}`;
    const use = example ? missing : Object.keys(values).filter((name) => !envNameProblem(name));
    const pick = Object.fromEntries(use.map((name) => [name, values[name]!]));
    const section = panelSection(
      file.name,
      [
        file.problem ? h("p", { class: "st-error" }, file.problem) : null,
        hint(example ? "Shows which variables the project wants. It is only an example, so the app does not read it." : "The app reads it when its framework does, and the project's .env or RAST's values may go before it."),
        ...Object.entries(values).map(([name, value]) => h("div", { class: "syn-field st-given" }, h("code", {}, name), hiddenValue(name, value), null)),
        use.length
          ? h(
              "div",
              { class: "st-buttons" },
              smallButton(example ? (use.length === 1 ? "Add the one that is missing" : `Add the ${use.length} that are missing`) : "Use these values", () => {
                said(take(pick));
                renderOthers();
              }, { icon: "plus", title: "Fills them in on this page" }),
            )
          : null,
      ],
      { collapsible: true, open, aside: h("span", {}, about) },
    );
    section.dataset.name = file.name;
    return section;
  }

  const hiddenValue = (name: string, value: string): HTMLElement => {
    const hide = !all && isSecret(name, value);
    return h("span", { class: `st-given-value${hide ? " is-hidden-value" : ""}` }, hide ? "••••••••••••" : value);
  };

  function renderGiven(): void {
    if (!saved) return;
    const p = studio.find(id);
    const open = givenBox.querySelector("details")?.open ?? false;
    const names = Object.keys(saved.given);
    givenBox.replaceChildren(
      panelSection(
        "Set by RAST",
        [
          ...RAST_SETS.map(([name, what]) => h("div", { class: "syn-field st-given" }, h("code", {}, name), h("span", { class: "st-app-sub" }, what))),
          ...names.map((name) => h("div", { class: "syn-field st-given" }, h("code", {}, name), hiddenValue(name, saved!.given[name]!), copyButton(saved!.given[name]!, `Copy ${name}`))),
          names.length ? hint("The last ones are for the live deployment's database, and go before the project's .env.") : p?.nextDatabase ? hint("The names for its database follow here once the app is deployed with it.") : null,
        ],
        { collapsible: true, open, aside: h("span", {}, `${RAST_SETS.length + names.length} variables`) },
      ),
    );
  }

  function fill(answer: EnvAnswer): void {
    const inFile = envOf(answer.files.items) ?? {};
    fileRows = Object.entries(inFile).map(([name, value]) => makeFileRow(name, value, answer));
    ownRows = envRows(answer.env)
      .filter((row) => !(row.name in inFile))
      .map(makeOwnRow);
    fileList.replaceChildren(...fileRows.map((row) => row.el));
    ownList.replaceChildren(...ownRows.map((row) => row.el));
    search.hidden = fileRows.length + ownRows.length < SEARCH_FROM;
    copy.hidden = !fileRows.length && !ownRows.length;
    filter();
    renderFile();
    renderOthers();
    renderGiven();
    changed();
  }

  /** What was read, to see whether a new answer says something else. */
  let shown = "";

  async function load(): Promise<void> {
    const p = studio.find(id);
    try {
      const answer = await ctx.api.get<EnvAnswer>(studio.path(id, "/env"));
      // What someone is writing, or about to change, stays.
      if (disposed || dirty() || (saved && body.contains(document.activeElement) && document.activeElement?.matches("input, textarea"))) return;
      const first = saved === null;
      readAt = p?.updatedAt ?? 0;
      const now = JSON.stringify(answer);
      if (now === shown) return;
      shown = now;
      saved = answer;
      if (first) body.replaceChildren(top, tools, fileBox, ownBox, otherBox, givenBox);
      fill(answer);
    } catch (error) {
      if (!disposed && !saved) body.replaceChildren(h("p", { class: "st-none" }, errorMessage(error)));
    }
  }

  // The files change outside RAST, where nothing tells it.
  const stop = poll(ctx, FILES_EVERY, load);
  void load();
  return {
    el: body,
    foot: bar.el,
    dirty,
    update() {
      const p = studio.find(id);
      if (saved && p && p.updatedAt !== readAt) void load();
      renderTop();
    },
    dispose() {
      disposed = true;
      stop();
    },
  };
}
