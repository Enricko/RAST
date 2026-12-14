// The access-rule lists a group's and an account's dialogs share: one row per
// shared folder and one per app, each with its rule.
//
// The apps come from the server (GET /api/access/apps): everything the policy
// knows, so a new app, or one App Center installed, shows up by itself.

import type { AppContext } from "../../core/app";
import { badge } from "../../core/components";
import { h } from "../../core/dom";
import { appIconSvg, iconSvg } from "../../core/icons";
import type { AppPolicy, AppRule, FolderRule, GroupAppRule, GroupFolderRule } from "../../core/types";
import { APP_RULE_OPTIONS, FOLDER_RULE_OPTIONS } from "./common";

/** A list gets its own search box once it is longer than this. */
const SEARCH_FROM = 8;

export interface RulesEditor<Rule> {
  el: HTMLElement;
  /** The rules as they are now; resources that inherit are left out. */
  collect(): Rule[];
}

/** Every app a rule can name, in the server's order. */
export async function loadAppPolicies(ctx: AppContext): Promise<AppPolicy[]> {
  const response = await ctx.api.get<{ items?: AppPolicy[] }>("/api/access/apps");
  return Array.isArray(response?.items) ? response.items : [];
}

/**
 * The rows of the app list: every app the server named, then apps that only
 * a stored rule still names, so no rule is ever kept out of sight.
 */
export function appRuleRows(apps: AppPolicy[], rules: GroupAppRule[]): AppPolicy[] {
  const known = new Set(apps.map((app) => app.appId));
  const orphans = rules
    .filter((rule) => rule.rule !== "inherit" && !known.has(rule.appId))
    .map((rule) => ({
      appId: rule.appId,
      label: rule.appId,
      description: "",
      appCenter: true,
      installed: false,
      defaultAllowed: false,
      alwaysAllowed: false,
      adminOnly: false,
      allowReadOnly: false,
    }));
  return [...apps, ...orphans];
}

/** Why an app has no choice of rule; null when it has one. */
export function fixedAppRule(app: AppPolicy, rule: AppRule): string | null {
  if (app.alwaysAllowed) return "Always allowed";
  // A rule that is there can be cleared, though it opens nothing.
  if (app.adminOnly && rule === "inherit") return "Administrators only";
  return null;
}

/** What Allow hands over, for the apps where that is more than opening them. */
export function allowNote(appId: string): string | null {
  switch (appId) {
    case "packages":
      return "Allow lets them install, update and uninstall apps for the whole server.";
    case "terminal":
      return "Allow gives shells in a sandbox of their own: only their home folder, no network.";
    case "server-files":
      return "Allow reads and changes every file on this server as root. Only for people you trust with the whole server.";
    default:
      return null;
  }
}

/** Whether a row matches what was typed in the list's search box. */
export function matchesSearch(query: string, ...texts: string[]): boolean {
  const needle = query.trim().toLowerCase();
  return !needle || texts.some((text) => text.toLowerCase().includes(needle));
}

interface RuleRow {
  el: HTMLElement;
  matches(query: string): boolean;
}

/** One resource: icon, name with a line under it, and what decides its access. */
export function ruleRow(parts: {
  icon: Node;
  name: Node | string;
  lines?: Array<Node | string | null | undefined>;
  side?: Node | null;
  control: Node;
}): HTMLElement {
  return h(
    "li",
    { class: "rule-row" },
    h("span", { class: "rule-row-icon", ariaHidden: true }, parts.icon),
    h(
      "div",
      { class: "rule-row-text" },
      h("div", { class: "rule-row-name" }, parts.name),
      ...(parts.lines ?? [])
        .filter((line): line is Node | string => Boolean(line))
        .map((line) => (typeof line === "string" ? h("div", { class: "rule-row-line" }, line) : line)),
    ),
    parts.side ?? null,
    h("div", { class: "rule-row-control" }, parts.control),
  );
}

function ruleSelect<Value extends string>(
  name: string,
  choices: Array<{ value: Value; label: string }>,
  current: Value,
  onChange: (value: Value) => void,
): HTMLSelectElement {
  const select = h(
    "select",
    { class: "select select-sm rule-select", ariaLabel: `Rule for ${name}` },
    ...choices.map((choice) => h("option", { value: choice.value, selected: choice.value === current }, choice.label)),
  );
  // Set rules stand out in a column where most rows inherit.
  const paint = (): void => {
    select.dataset.rule = select.value;
  };
  paint();
  select.addEventListener("change", () => {
    paint();
    onChange(select.value as Value);
  });
  return select;
}

/** Lists of rows under their headings, with one search box over them. */
function ruleLists(
  groups: Array<{ title?: string; rows: RuleRow[] }>,
  options: { searchLabel: string; empty: string },
): HTMLElement {
  const filled = groups.filter((group) => group.rows.length > 0);
  const total = filled.reduce((sum, group) => sum + group.rows.length, 0);
  if (total === 0) return h("div", { class: "rule-lists" }, h("p", { class: "rule-list-empty" }, options.empty));
  const sections = filled.map((group) => ({
    ...group,
    el: h(
      "section",
      { class: "rule-list-section", ariaLabel: group.title ?? options.searchLabel },
      group.title ? h("h4", { class: "rule-list-title" }, group.title) : null,
      h("ul", { class: "rule-list" }, ...group.rows.map((row) => row.el)),
    ),
  }));
  const nothing = h("p", { class: "rule-list-empty", hidden: true, role: "status" });
  const el = h("div", { class: "rule-lists" });
  if (total > SEARCH_FROM) {
    const search = h("input", {
      class: "input input-search",
      type: "search",
      placeholder: `${options.searchLabel}…`,
      ariaLabel: options.searchLabel,
      autocomplete: "off",
      spellcheck: false,
    });
    search.addEventListener("input", () => {
      let shown = 0;
      for (const section of sections) {
        let visible = 0;
        for (const row of section.rows) {
          row.el.hidden = !row.matches(search.value);
          if (!row.el.hidden) visible += 1;
        }
        section.el.hidden = visible === 0;
        shown += visible;
      }
      nothing.hidden = shown > 0;
      nothing.textContent = shown > 0 ? "" : `Nothing named “${search.value.trim()}”.`;
    });
    el.append(h("div", { class: "search-wrap rule-search" }, h("span", { class: "search-icon" }, iconSvg("search", 15)), search));
  }
  el.append(...sections.map((section) => section.el), nothing);
  return el;
}

/** The shared folders, each with its rule (by name, keeping its stable id). */
export function folderRulesEditor(options: {
  shares: Array<{ shareName: string; shareId?: string }>;
  rules: GroupFolderRule[];
  onChange: () => void;
}): RulesEditor<GroupFolderRule> {
  const rules = new Map<string, FolderRule>(options.rules.map((rule) => [rule.shareName, rule.rule]));
  const ids = new Map<string, string | undefined>(options.shares.map((share) => [share.shareName, share.shareId]));
  // A rule may name a folder that is no longer listed: it stays to be cleared.
  for (const rule of options.rules) if (!ids.get(rule.shareName)) ids.set(rule.shareName, rule.shareId);
  const names = [...ids.keys()].sort((a, b) => a.localeCompare(b));

  const rows = names.map((name): RuleRow => ({
    el: ruleRow({
      icon: iconSvg("folder", 18),
      name,
      control: ruleSelect(name, FOLDER_RULE_OPTIONS, rules.get(name) ?? "inherit", (rule) => {
        rules.set(name, rule);
        options.onChange();
      }),
    }),
    matches: (query) => matchesSearch(query, name),
  }));

  return {
    el: ruleLists([{ rows }], { searchLabel: "Search shared folders", empty: "There are no shared folders yet." }),
    collect: () =>
      names.flatMap((shareName) => {
        const rule = rules.get(shareName) ?? "inherit";
        const shareId = ids.get(shareName);
        return rule === "inherit" ? [] : [{ shareName, rule, ...(shareId ? { shareId } : {}) }];
      }),
  };
}

/** Every app, each with its rule: RAST's own first, then App Center's. */
export function appRulesEditor(options: {
  apps: AppPolicy[];
  rules: GroupAppRule[];
  onChange: () => void;
}): RulesEditor<GroupAppRule> {
  const rules = new Map<string, AppRule>(options.rules.map((rule) => [rule.appId, rule.rule]));
  const apps = appRuleRows(options.apps, options.rules);
  // The server refuses a rule here, and it would change nothing.
  for (const app of apps) if (app.alwaysAllowed) rules.delete(app.appId);

  const row = (app: AppPolicy): RuleRow => {
    const current = rules.get(app.appId) ?? "inherit";
    const fixed = fixedAppRule(app, current);
    const noteText = fixed ? null : allowNote(app.appId);
    const note = noteText ? h("div", { class: "rule-row-note", hidden: current !== "allow" }, noteText) : null;
    const choices = APP_RULE_OPTIONS.map((choice) =>
      choice.value === "allow" && app.allowReadOnly ? { ...choice, label: "Allow (view only)" } : choice,
    );
    const side = fixed ? null : h("div", { class: "rule-row-default" }, app.defaultAllowed ? "Open by default" : "Closed by default");
    const el = ruleRow({
      icon: appIconSvg(app.appId, app.appId === "server-files" ? "disk" : "box", 22),
      name: app.installed ? app.label : h("span", { class: "rule-row-badged" }, `${app.label} `, badge("Not installed")),
      lines: [
        app.description ? h("div", { class: "rule-row-line rule-row-about", title: app.description }, app.description) : null,
        app.description || app.installed ? null : "No longer on this server. The rule counts again once it is installed.",
        note,
      ],
      side,
      control: fixed
        ? h("span", { class: "rule-row-fixed" }, fixed)
        : ruleSelect(app.label, choices, current, (rule) => {
            rules.set(app.appId, rule);
            if (note) note.hidden = rule !== "allow";
            options.onChange();
          }),
    });
    return { el, matches: (query) => matchesSearch(query, app.label, app.description, app.appId) };
  };

  return {
    el: ruleLists(
      [
        { title: "Part of RAST", rows: apps.filter((app) => !app.appCenter).map(row) },
        { title: "From App Center", rows: apps.filter((app) => app.appCenter).map(row) },
      ],
      { searchLabel: "Search apps", empty: "The apps could not be loaded." },
    ),
    collect: () =>
      [...rules].flatMap(([appId, rule]) => (rule === "inherit" ? [] : [{ appId, rule }])).sort((a, b) => a.appId.localeCompare(b.appId)),
  };
}
