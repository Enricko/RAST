// An app's MySQL database: on whose server, and which one. Either server may
// have databases already; a name that is not there yet is made by the next
// deployment, with a MySQL user for the app that can use only it.

import type { AppContext } from "../../core/app";
import { h } from "../../core/dom";
import { errorMessage } from "../../core/ui";
import { hint, panelSection, valueRow } from "../controlpanel/panel";
import type { AppDatabase, MysqlServers, ProjectView } from "./model";
import { formRow, redraw, saveBar, smallButton, textInput } from "./parts";
import type { Studio, TabPage } from "./studio";

export type DatabaseChoice = "none" | AppDatabase["server"];

/** A server as a sentence names it. */
export function databaseServerName(server: AppDatabase["server"]): string {
  return server === "server" ? "this server's MySQL" : "your own MySQL";
}

/** Whether the next deployment gets another database than the live one has. */
export function databaseChanges(p: Pick<ProjectView, "database" | "nextDatabase" | "deployed">): boolean {
  if (!p.deployed) return false;
  const [now, next] = [p.database, p.nextDatabase];
  return now?.server !== next?.server || now?.name !== next?.name;
}

/** What stands in the way of a database there, or what is there. */
export function databaseServerNote(server: AppDatabase["server"], servers: MysqlServers | null): string {
  if (!servers) return "";
  if (server === "account") {
    const own = servers.account;
    if (!own.installed) return "Install MySQL in App Center first (for each account).";
    return own.error ?? `MySQL ${own.version ?? ""}, for your account only. The deployment switches it on.`;
  }
  const shared = servers.server;
  if (!shared.installed) return "Install MySQL for the whole server in App Center first.";
  if (!shared.running) return `${shared.name ?? "MySQL"} is stopped. Start it, then deploy.`;
  return shared.error ?? `${shared.name ?? "MySQL"} ${shared.version ?? ""}, the one the whole server uses.`;
}

/** The name RAST gives an app's database. */
export function usualDatabase(slug: string): string {
  return `web_${slug.replace(/[^a-z0-9]/gi, "_").toLowerCase()}`;
}

/** What the next deployment does with a database of this name. */
export function databaseNameNote(name: string, usual: string, there: readonly string[]): string {
  const wanted = name.trim() || usual;
  if (!/^[A-Za-z0-9_$-]{1,64}$/.test(wanted)) return "Use up to 64 letters, digits, _ and -.";
  return there.includes(wanted) ? `${wanted} is there already: the app works with the data in it.` : `The next deployment makes ${wanted}, empty.`;
}

/** Opens a database in phpMyAdmin; empty while phpMyAdmin cannot show it. */
export function openInPhpMyAdmin(ctx: AppContext, p: Pick<ProjectView, "ownerId" | "database">): HTMLElement {
  const place = h("span", {});
  const database = p.database;
  // An account's own MySQL opens in that account's phpMyAdmin only.
  const mine = database?.server === "server" || p.ownerId === ctx.store.get().user?.id;
  if (!database || !mine || !ctx.desktop.apps().some((app) => app.id === "phpmyadmin")) return place;
  void ctx.api
    .get<{ servers?: Array<{ id: string }> }>("/api/phpmyadmin/status")
    .then((status) => {
      if (!status.servers?.some((one) => one.id === database.server)) return;
      place.append(smallButton("Open", () => ctx.openApp("phpmyadmin", { server: database.server, database: database.name }), { ghost: true, title: `Open ${database.name} in phpMyAdmin` }));
    })
    .catch(() => undefined);
  return place;
}

export interface DatabaseForm {
  el: HTMLElement;
  value(): { mysql: boolean; mysqlServer: AppDatabase["server"]; mysqlDatabase: string };
  set(choice: DatabaseChoice, name: string): void;
  /** The app's address changed, and with it the usual name. */
  refresh(): void;
  /** The servers as they were found. */
  servers(): MysqlServers | null;
}

/** The choice of a database: none, or a name on one of the two servers. */
export function databaseForm(
  ctx: AppContext,
  options: { project?: string; slug: () => string; choice: DatabaseChoice; name: string; onChange: () => void; onServers?: (servers: MysqlServers) => void },
): DatabaseForm {
  let choice = options.choice;
  let servers: MysqlServers | null = null;
  const group = `st-database-${Math.random().toString(36).slice(2, 8)}`;
  const listId = `${group}-names`;
  const names = h("datalist", { id: listId });
  const name = textInput(options.name, "", true);
  name.setAttribute("list", listId);
  const nameNote = h("span", {});
  const nameRow = h("div", {}, formRow("Database", h("div", { class: "st-control-stack" }, name, names), nameNote));

  const choices: Array<{ value: DatabaseChoice; label: string; text: string }> = [
    { value: "none", label: "No MySQL database", text: "The app can keep files in its data folder (/data), or use any database its Variables name." },
    { value: "server", label: "On this server's MySQL", text: "Looking…" },
    { value: "account", label: "On your own MySQL", text: "Looking…" },
  ];
  const radios = choices.map((one) => {
    const input = h("input", { type: "radio", class: "syn-radio", name: group, value: one.value });
    input.checked = one.value === choice;
    const note = h("p", { class: "syn-hint is-under" }, one.text);
    input.addEventListener("change", () => {
      if (!input.checked) return;
      choice = one.value;
      show();
      options.onChange();
    });
    return { ...one, input, note, el: h("div", { class: "syn-option" }, h("label", { class: "syn-check" }, input, h("span", {}, one.label)), note) };
  });
  const el = h("div", { class: "st-database" }, h("div", { class: "syn-radios", role: "radiogroup", ariaLabel: "The app's database" }, ...radios.map((one) => one.el)), nameRow);

  const there = (): string[] => (choice === "none" || !servers ? [] : servers[choice].databases);

  function show(): void {
    const usual = usualDatabase(options.slug());
    for (const one of radios) {
      one.input.checked = one.value === choice;
      if (one.value === "none" || !servers) continue;
      const missing = !servers[one.value].installed;
      one.note.replaceChildren(
        databaseServerNote(one.value, servers),
        ...(missing && ctx.desktop.apps().some((app) => app.id === "packages") ? [" ", smallButton("Open App Center", () => ctx.openApp("packages", { package: "mysql" }), { ghost: true })] : []),
      );
    }
    nameRow.hidden = choice === "none";
    name.placeholder = usual;
    names.replaceChildren(...there().map((one) => h("option", { value: one })));
    nameNote.textContent = `${databaseNameNote(name.value, usual, there())} The app gets a MySQL user of its own that can use only this database.`;
  }
  name.addEventListener("input", () => {
    show();
    options.onChange();
  });
  show();
  void ctx.api
    .get<MysqlServers>("/api/studio/mysql", options.project ? { project: options.project } : undefined)
    .then((found) => {
      servers = found;
      options.onServers?.(found);
      show();
    })
    .catch((error) => {
      for (const one of radios) if (one.value !== "none") one.note.textContent = errorMessage(error);
    });

  return {
    el,
    value: () => ({ mysql: choice !== "none", mysqlServer: choice === "none" ? "account" : choice, mysqlDatabase: choice === "none" ? "" : name.value.trim() }),
    set(next, text) {
      choice = next;
      name.value = text;
      show();
    },
    refresh: show,
    servers: () => servers,
  };
}

const GIVEN = ["DB_CONNECTION", "DB_HOST", "DB_PORT", "DB_SOCKET", "DB_DATABASE", "DB_USERNAME", "DB_PASSWORD", "DATABASE_URL"];

export function databaseTab(studio: Studio, id: string): TabPage {
  const { ctx } = studio;
  const body = h("div", { class: "st-scroll" });
  let project = studio.find(id)!;
  const choiceOf = (p: ProjectView): DatabaseChoice => (p.mysql ? p.mysqlServer : "none");
  const form = databaseForm(ctx, { project: id, slug: () => project.slug, choice: choiceOf(project), name: project.mysqlDatabase, onChange: () => bar.set(dirty()) });
  const now = h("div", {});
  const drawNow = redraw(now);
  const pages = h("div", {});

  const dirty = (): boolean => {
    const v = form.value();
    if (v.mysql !== project.mysql) return true;
    return v.mysql && (v.mysqlServer !== project.mysqlServer || v.mysqlDatabase !== project.mysqlDatabase);
  };
  const bar = saveBar({
    save: (button, thenDeploy) =>
      studio.act(button, async () => {
        const value = form.value();
        // Off: the server and name chosen before stay for the next time.
        const res = await ctx.api.patch<{ project: ProjectView }>(studio.path(id), value.mysql ? value : { mysql: false });
        project = res.project;
        bar.set(false);
        studio.keep(project);
        if (thenDeploy) await studio.deploy(id);
        else ctx.toast.success("Saved.");
      }),
    reset: () => {
      form.set(choiceOf(project), project.mysqlDatabase);
      bar.set(false);
    },
  });

  function render(): void {
    const live = project.deployed ? project.database : null;
    const mode = project.mode === "auto" ? (project.detected?.mode ?? project.live?.mode) : project.mode;
    drawNow([live, project.nextDatabase, project.ownerId], () => [
      live &&
        panelSection("The live app uses", [
          valueRow("Database", h("span", {}, h("code", {}, live.name), ` on ${databaseServerName(live.server)}`), openInPhpMyAdmin(ctx, project)),
          valueRow("Signed in as", h("span", {}, h("code", {}, live.user ?? "a user of its own"), ", who can use only this database")),
          databaseChanges(project) ? hint(project.nextDatabase ? `The next deployment uses ${project.nextDatabase.name} on ${databaseServerName(project.nextDatabase.server)}. The data in ${live.name} stays where it is.` : `The next deployment has no database. The data in ${live.name} stays where it is.`) : null,
        ]),
    ]);
    pages.replaceChildren(...(mode === "static" ? [h("p", { class: "st-aside" }, "This app is pages, which have nothing to use a database with. It takes an app with a server, such as PHP, Node.js or Python.")] : []));
  }

  body.append(
    now,
    panelSection(project.deployed ? "The next deployment uses" : "Database", [pages, form.el]),
    panelSection(
      "What the app gets",
      [
        hint("These variables, unless its own Variables have the same name. The app reaches MySQL through a socket: Laravel reads DB_SOCKET by itself, others use the address in DATABASE_URL."),
        h("p", { class: "st-names" }, ...GIVEN.map((name) => h("code", {}, name))),
        hint("A deployment keeps the database it was made with, so rolling back brings it back. Deleting the app keeps the database."),
      ],
      { collapsible: true, open: false },
    ),
  );
  render();
  return {
    el: body,
    foot: bar.el,
    dirty,
    update() {
      const p = studio.find(id);
      if (!p) return;
      const typing = dirty();
      project = p;
      render();
      if (!typing) form.set(choiceOf(p), p.mysqlDatabase);
      bar.set(dirty());
    },
  };
}
