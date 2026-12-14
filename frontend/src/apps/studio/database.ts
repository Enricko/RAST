// An app's MySQL database: on whose server, and which one. Either server may
// have databases already; a name that is not there yet is made by the next
// deployment, with a MySQL user for the app that can use only it.

import { h } from "../../core/dom";
import type { ApiClient } from "../../core/api";
import { errorMessage } from "../../core/ui";
import type { AppDatabase, MysqlServers, ProjectView } from "./model";

type Choice = "none" | AppDatabase["server"];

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

export interface DatabaseForm {
  el: HTMLElement;
  /** What to save. */
  value(): { mysql: boolean; mysqlServer: AppDatabase["server"]; mysqlDatabase: string };
}

/** The form for an app's database. `changed` is told about every change. */
export function databaseForm(api: Pick<ApiClient, "get">, p: ProjectView, changed: () => void): DatabaseForm {
  let choice: Choice = p.mysql ? p.mysqlServer : "none";
  let servers: MysqlServers | null = null;
  const usual = `web_${p.slug.replace(/[^a-z0-9]/gi, "_").toLowerCase()}`;
  const where = h(
    "select",
    { class: "input" },
    ...([
      ["none", "No database"],
      ["server", "On this server's MySQL"],
      ["account", "On your own MySQL"],
    ] as Array<[Choice, string]>).map(([id, label]) => h("option", { value: id, selected: id === choice }, label)),
  ) as HTMLSelectElement;
  const listId = `st-databases-${p.id}`;
  const list = h("datalist", { id: listId });
  const name = h("input", { class: "input", value: p.mysqlDatabase, placeholder: usual, spellcheck: false, autocomplete: "off" }) as HTMLInputElement;
  name.setAttribute("list", listId);
  const note = h("span", { class: "small muted" });
  const nameField = h(
    "label",
    { class: "st-field" },
    h("span", {}, "Database"),
    name,
    list,
    h("span", { class: "small muted" }, "Choose one that is there, or write a new name: the next deployment makes it. The app gets a MySQL user of its own that can use only this database."),
  );

  const show = (): void => {
    nameField.classList.toggle("hidden", choice === "none");
    const there = choice === "none" || !servers ? [] : servers[choice].databases;
    list.replaceChildren(...there.map((one) => h("option", { value: one })));
    note.textContent = choice === "none" ? "The app can still keep its data in /data, or use any database its Variables name." : databaseServerNote(choice, servers);
  };
  where.addEventListener("change", () => {
    choice = where.value as Choice;
    show();
    changed();
  });
  name.addEventListener("input", changed);
  show();
  api
    .get<MysqlServers>(`/api/studio/mysql?project=${encodeURIComponent(p.id)}`)
    .then((found) => {
      servers = found;
      show();
    })
    .catch((err) => {
      note.textContent = errorMessage(err);
    });

  return {
    el: h("div", { class: "st-page" }, h("label", { class: "st-field" }, h("span", {}, "MySQL"), where, note), nameField),
    value: () => ({
      mysql: choice !== "none",
      mysqlServer: choice === "none" ? p.mysqlServer : choice,
      mysqlDatabase: name.value.trim(),
    }),
  };
}
