// The Variables page of a web app, in a real browser: the project's .env as
// rows, a value changed over the file, the settings for a developer's
// computer, the names an example asks for, and what is saved of all that.
import type { AppContext } from "../../src/core/app";
import type { EnvAnswer, EnvFile, ProjectView } from "../../src/apps/studio/model";
import type { Studio } from "../../src/apps/studio/studio";
import { variablesTab } from "../../src/apps/studio/variables";
import { check, finish } from "./harness";

const file = (name: string, text: string): EnvFile => ({ name, modifiedAt: 1, text, problem: null });
const answer: EnvAnswer = {
  env: { SENTRY_DSN: "https://key@example.com/1" },
  given: { DB_DATABASE: "web_shop" },
  files: {
    from: "folder",
    release: null,
    items: [file(".env", "APP_NAME=Shop\nAPP_ENV=local\nAPP_KEY=base64:abc\nDB_DATABASE=shop\nPORT=3000\n"), file(".env.example", "APP_NAME=\nMAIL_HOST=smtp.example.com\n")],
    problem: null,
    newer: false,
  },
};
const project = { id: "a1", name: "Shop", slug: "shop", folder: "/projects/shop", deployUrl: "/app/shop/", deployed: true, status: "running", visibility: "public", domains: [], baseUrl: null, pending: false, updatedAt: 1, nextDatabase: null } as unknown as ProjectView;

const saved: Array<Record<string, string>> = [];
let work: Promise<unknown> = Promise.resolve();
const said: string[] = [];
const ctx = {
  root: document.body,
  api: {
    get: () => Promise.resolve(structuredClone(answer)),
    put: (_path: string, body: { env: Record<string, string> }) => {
      saved.push(body.env);
      answer.env = body.env;
      return Promise.resolve({ project });
    },
  },
  toast: { success: (text: string) => said.push(text), info: (text: string) => said.push(text) },
  window: { isMinimized: () => false },
} as unknown as AppContext;
const studio = {
  ctx,
  find: () => project,
  path: (id: string, rest = "") => `/api/studio/projects/${id}${rest}`,
  keep: () => undefined,
  act: (_button: unknown, run: () => Promise<unknown>) => (work = run()),
} as unknown as Studio;

const page = variablesTab(studio, "a1");
document.body.append(page.el, page.foot!);
const settled = (): Promise<void> => new Promise((done) => setTimeout(done, 0));
const row = (name: string): HTMLElement => [...page.el.querySelectorAll<HTMLElement>(".st-var")].find((one) => one.querySelector<HTMLElement>("span.st-var-name")?.textContent === name || one.querySelector<HTMLInputElement>("input.st-var-name")?.value === name)!;
const value = (name: string): HTMLTextAreaElement => row(name).querySelector("textarea")!;
const tag = (name: string): string => row(name).querySelector(".st-var-tag")?.textContent ?? "";
const write = (name: string, text: string): void => {
  value(name).value = text;
  value(name).dispatchEvent(new Event("input"));
};
const press = (label: string, within: ParentNode = document): void => [...within.querySelectorAll("button")].find((one) => one.textContent === label)!.click();

void (async () => {
  await settled();
  check("the .env is there in its own order", [...page.el.querySelectorAll("span.st-var-name")].map((one) => one.textContent).join() === "APP_NAME,APP_ENV,APP_KEY,DB_DATABASE,PORT");
  check("what is typed here is not sent to other windows", page.el.dataset.sync === "off");
  check("a key is hidden, a name is not", value("APP_KEY").classList.contains("is-hidden-value") && !value("APP_NAME").classList.contains("is-hidden-value"));
  check("the app's database goes before the file", value("DB_DATABASE").value === "web_shop" && tag("DB_DATABASE") === "From its database", tag("DB_DATABASE"));
  check("the port is RAST's", value("PORT").readOnly && tag("PORT") !== "");
  check("one that only RAST has is a row of its own", row("SENTRY_DSN").classList.contains("is-mine"));
  check("nothing is to be saved at first", page.foot!.hidden && page.dirty!() === false);

  write("APP_NAME", "Shop 2");
  check("a changed value says so", tag("APP_NAME") === "Changed here" && !page.foot!.hidden);
  write("APP_NAME", "Shop");
  check("the file's own value is no change", tag("APP_NAME") === "" && page.foot!.hidden);

  press("Fill it in", page.el);
  check("a developer's settings get what visitors need", value("APP_ENV").value === "production", value("APP_ENV").value);
  press("Add the one that is missing", page.el);
  check("a name of the example becomes a row", value("MAIL_HOST").value === "smtp.example.com");

  press("Save", page.foot!);
  await work;
  await settled();
  const kept = Object.entries(saved[0] ?? {}).map((one) => one.join("=")).sort();
  check("only what RAST keeps is saved", saved.length === 1 && kept.join() === "APP_ENV=production,MAIL_HOST=smtp.example.com,SENTRY_DSN=https://key@example.com/1", kept.join());
  check("and nothing is left to save", page.foot!.hidden && said.includes("Saved."), said.join(" | "));

  // A name RAST cannot take is told at its row.
  press("Add a variable", page.el);
  const name = [...page.el.querySelectorAll<HTMLInputElement>("input.st-var-name")].at(-1)!;
  name.value = "BAD NAME";
  name.dispatchEvent(new Event("input"));
  press("Save", page.foot!);
  const problem = name.closest(".st-var")!.querySelector<HTMLElement>(".st-var-problem")!;
  check("a bad name is told and not saved", !problem.hidden && saved.length === 1, problem.textContent);

  page.dispose!();
  finish();
})();
