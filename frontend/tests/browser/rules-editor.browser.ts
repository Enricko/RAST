// The app rules of a group or an account, in a real browser: every app has a
// row, a changed rule is collected, the search narrows the list, and a
// dialog's tabs show one page and their counts.
import { dialogPages } from "../../src/apps/controlpanel/panel";
import { appRulesEditor, folderRulesEditor } from "../../src/apps/controlpanel/rules-editor";
import type { AppPolicy } from "../../src/core/types";
import { check, finish } from "./harness";

const app = (appId: string, patch: Partial<AppPolicy> = {}): AppPolicy => ({
  appId,
  label: appId.toUpperCase(),
  description: `${appId} does things`,
  appCenter: false,
  installed: true,
  defaultAllowed: false,
  alwaysAllowed: false,
  adminOnly: false,
  allowReadOnly: false,
  ...patch,
});
const apps = [
  app("files", { defaultAllowed: true }),
  app("controlpanel", { alwaysAllowed: true }),
  app("studio", { adminOnly: true }),
  app("applications", { allowReadOnly: true }),
  app("terminal"),
  app("mail", { defaultAllowed: true }),
  app("logs", { defaultAllowed: true }),
  app("vscode", { appCenter: true }),
  app("agent", { appCenter: true, installed: false }),
];

let changes = 0;
const editor = appRulesEditor({
  apps,
  rules: [
    { appId: "mail", rule: "none" },
    { appId: "gone", rule: "allow" },
    { appId: "controlpanel", rule: "none" },
  ],
  onChange: () => changes++,
});
document.body.append(editor.el);
const rows = (): HTMLElement[] => [...editor.el.querySelectorAll<HTMLElement>(".rule-row")];
const select = (label: string): HTMLSelectElement | null => editor.el.querySelector(`select[aria-label="Rule for ${label}"]`);

check("every app and every stored rule has a row", rows().length === apps.length + 1, rows().length);
check("an app no rule can close has no choice", select("CONTROLPANEL") === null);
check("an administrators' app has no choice", select("STUDIO") === null);
check("Docker's grant says it only shows", select("APPLICATIONS")?.options[2]?.textContent === "Allow (view only)");
check("a stored rule is chosen", select("MAIL")?.value === "none", select("MAIL")?.value);
check(
  "stored rules are collected, Control Panel's dropped",
  JSON.stringify(editor.collect()) === JSON.stringify([{ appId: "gone", rule: "allow" }, { appId: "mail", rule: "none" }]),
  JSON.stringify(editor.collect()),
);

const terminal = select("TERMINAL");
const note = terminal?.closest(".rule-row")?.querySelector<HTMLElement>(".rule-row-note");
check("what Allow hands over waits until it is chosen", note?.hidden === true);
if (terminal) {
  terminal.value = "allow";
  terminal.dispatchEvent(new Event("change"));
}
check("choosing Allow shows it", note?.hidden === false);
check("a change is reported and collected", changes === 1 && editor.collect().some((rule) => rule.appId === "terminal"), changes);
const mail = select("MAIL");
if (mail) {
  mail.value = "inherit";
  mail.dispatchEvent(new Event("change"));
}
check("Inherit leaves no rule", !editor.collect().some((rule) => rule.appId === "mail"));

const search = editor.el.querySelector<HTMLInputElement>("input[type=search]");
const type = (text: string): void => {
  if (!search) return;
  search.value = text;
  search.dispatchEvent(new Event("input"));
};
type("vsc");
check("the search keeps what matches", rows().filter((row) => !row.hidden).length === 1);
type("nothing like this");
check("and says when nothing does", editor.el.querySelector<HTMLElement>(".rule-list-empty")?.hidden === false);
type("");
check("cleared, every app is back", rows().every((row) => !row.hidden));

const folders = folderRulesEditor({
  shares: [{ shareName: "Docs", shareId: "s1" }],
  rules: [{ shareName: "Old", rule: "read", shareId: "s2" }],
  onChange: () => undefined,
});
check("a rule of an unlisted folder stays to be cleared", folders.el.querySelectorAll(".rule-row").length === 2);
check("folders keep their stable id", folders.collect()[0]?.shareId === "s2", JSON.stringify(folders.collect()));

const page = (text: string): HTMLElement => {
  const el = document.createElement("p");
  el.textContent = text;
  return el;
};
const pages = dialogPages([
  { id: "one", label: "One", body: [page("first")] },
  { id: "two", label: "Two", body: [page("second")] },
]);
document.body.append(pages.el);
const open = (): string =>
  [...pages.el.querySelectorAll<HTMLElement>(".dialog-page")].filter((el) => !el.hidden).map((el) => el.textContent).join();
check("a dialog opens on its first tab", open() === "first", open());
pages.el.querySelectorAll<HTMLButtonElement>(".syn-tab")[1]?.click();
check("a tab shows its page alone", open() === "second", open());
pages.count("one", 3);
check("a tab counts what is set", pages.el.querySelector(".syn-tab")?.textContent === "One 3");
pages.count("one", 0);
check("and nothing when nothing is", pages.el.querySelector(".syn-tab")?.textContent === "One");

finish();
