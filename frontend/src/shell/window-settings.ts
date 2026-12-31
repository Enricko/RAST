// What a person sets in a window without typing: a box to tick, an entry of
// a list, a date, one of several choices, a tab, a part that is open or
// folded. `window-view.ts` keeps it with the window and follows it from the
// account's other pages, for every app.
//
// Each one has a name (what it is called, and which of those so called) and
// tells what it is set to as text. It is set the way a person does it, so
// that its app hears of it. A button that stays pressed counts, and a panel
// a button opens (`aria-haspopup="dialog"`). Menus and lists that drop down
// are left out: they are open for a moment only, and a click in them does
// something.

import type { WindowHold } from "./window-hold";

/** Begins the name of something that is set. */
export const SETTING = "#";

const VALUES = new Set(["range", "date", "time", "datetime-local", "month", "week", "color"]);
/** The kind of each, in its name. */
type Kind = "box" | "one" | "list" | "value" | "part" | "open" | "pop" | "press" | "pick" | "tab";

/** Everything that may be set, of one kind. */
const FIND: Record<Kind, string> = {
  box: 'input[type="checkbox"]',
  one: 'input[type="radio"]',
  list: "select",
  value: "input",
  part: "details",
  open: "[aria-expanded]",
  pop: '[aria-haspopup="dialog"]',
  press: "[aria-pressed]",
  pick: '[role="radiogroup"]',
  tab: '[role="tablist"]',
};
/** What an app may save: a form's boxes and lists. The others only show something. */
const SAVED = /^#(box|one|list|value)\|/;
const MAX_LABEL = 160;

/** "Show values", "Reveal the password" */
const SECRET = /\b(show|hide|reveal|conceal)\b.*\b(passwords?|passphrases?|secrets?|tokens?|credentials?|keys?|values?)\b/i;

function kindOf(el: Element): Kind | null {
  if (el instanceof HTMLInputElement) {
    if (el.type === "checkbox") return "box";
    if (el.type === "radio") return "one";
    return VALUES.has(el.type) ? "value" : null;
  }
  if (el instanceof HTMLSelectElement) return "list";
  if (el instanceof HTMLDetailsElement) return "part";
  const role = el.getAttribute("role");
  if (role === "radiogroup") return "pick";
  if (role === "tablist") return "tab";
  // What opens over the window (a menu, a list to choose from) is no part of it.
  const over = el.getAttribute("aria-haspopup");
  // What shows a secret does so on the screen in front of the person only.
  if (SECRET.test(`${el.getAttribute("aria-label") ?? ""} ${el.getAttribute("title") ?? ""} ${el.textContent ?? ""}`)) return null;
  // (Many say so only once their panel was open.)
  if (over === "dialog" && role !== "combobox") return "pop";
  if (el.hasAttribute("aria-expanded") && role !== "combobox" && (!over || over === "false")) return "open";
  return /^(true|false)$/.test(el.getAttribute("aria-pressed") ?? "") ? "press" : null;
}

const plain = (text: string | null | undefined): string => (text ?? "").replace(/\s+/g, " ").trim();

function labelOf(el: Element): string {
  const own = el.getAttribute("aria-label") || el.getAttribute("name");
  if (own) return plain(own).slice(0, MAX_LABEL);
  if (el instanceof HTMLInputElement || el instanceof HTMLSelectElement) {
    return plain(el.labels?.[0]?.textContent || el.id).slice(0, MAX_LABEL);
  }
  if (el instanceof HTMLDetailsElement) return plain(el.querySelector(":scope > summary")?.textContent).slice(0, MAX_LABEL);
  if (el.matches(FIND.pick) || el.matches(FIND.tab)) return "";
  return plain(el.getAttribute("title") || el.textContent).slice(0, MAX_LABEL);
}

/** What a button does with the part it opens changes with it ("Show web", "Hide web"): not a part of its name. */
const DOES = /^(show|hide|open|close|expand|collapse|fold|unfold)\s+(?=\S)/i;

const nameOf = (el: Element, kind: Kind): string => (kind === "open" || kind === "pop" || kind === "press" ? labelOf(el).replace(DOES, "") : labelOf(el));

/** The choices of a group, by what they are called. */
const choicesOf = (group: Element, kind: "pick" | "tab"): Element[] => Array.from(group.querySelectorAll(kind === "pick" ? '[role="radio"]' : '[role="tab"]'));
const chosenIn = (group: Element, kind: "pick" | "tab"): Element | undefined =>
  choicesOf(group, kind).find((one) => one.getAttribute(kind === "pick" ? "aria-checked" : "aria-selected") === "true");

/** Parts of a window that are this page's own: nothing is told of them, and nobody else sets something there. */
const APART = '[data-sync="off"], [data-looks="own"], .xterm';

/** What `target`, which a person used, sets (null: nothing that is followed). */
export function settingAt(target: EventTarget | null, root: Element): Element | null {
  if (!(target instanceof Element)) return null;
  const el = target.closest('input, select, [role="radio"], [role="tab"], summary, [aria-expanded], [aria-haspopup="dialog"], [aria-pressed]');
  if (!el || !root.contains(el) || el.closest(APART)) return null;
  if (el.matches('[role="radio"]')) return el.closest(FIND.pick);
  if (el.matches('[role="tab"]')) return el.closest(FIND.tab);
  if (el.matches("summary")) return el.parentElement instanceof HTMLDetailsElement ? el.parentElement : null;
  return kindOf(el) ? el : null;
}

/** Something that lies over the window for a while: it opens with it on other pages, and stays closed when the window is opened again. */
export const isPassing = (name: string): boolean => name.startsWith("#pop|");

/** Set by a click on it, which its app deals with in its own time. */
export const isClicked = (name: string): boolean => /^#(press|open|pop)\|/.test(name);

/** A button that stays pressed. */
export const isToggle = (name: string): boolean => name.startsWith("#press|");

/** Whether an app may save what is set there (a form), by its name. */
export const isFormSetting = (name: string): boolean => SAVED.test(name);

/** The name of something that is set, inside `root` (null: it has none). */
export function settingName(el: Element, root: Element): string | null {
  const kind = kindOf(el);
  if (!kind) return null;
  const label = nameOf(el, kind);
  // Radio buttons of one name are told apart by what each stands for.
  const value = el instanceof HTMLInputElement && kind === "one" ? `=${el.value.slice(0, 80)}` : "";
  let index = 0;
  for (const other of root.querySelectorAll(FIND[kind])) {
    if (other === el) return `${SETTING}${kind}|${label}${value}|${index}`;
    if (kindOf(other) === kind && nameOf(other, kind) === label && (!value || (other as HTMLInputElement).value === (el as HTMLInputElement).value)) index += 1;
  }
  return null;
}

export function findSetting(root: Element, name: string): Element | null {
  const kind = /^#(\w+)\|/.exec(name)?.[1] as Kind | undefined;
  if (!kind || !(kind in FIND)) return null;
  for (const el of root.querySelectorAll(FIND[kind])) if (settingName(el, root) === name && !el.closest(APART)) return el;
  return null;
}

/** What it is set to. */
export function readSetting(el: Element): string | null {
  switch (kindOf(el)) {
    case "box":
    case "one":
      return (el as HTMLInputElement).checked ? "1" : "0";
    case "value":
      return (el as HTMLInputElement).value;
    case "list":
      return JSON.stringify([...(el as HTMLSelectElement).selectedOptions].map((option) => option.value));
    case "part":
      return (el as HTMLDetailsElement).open ? "1" : "0";
    case "open":
    case "pop":
      return el.getAttribute("aria-expanded") === "true" ? "1" : "0";
    case "press":
      return el.getAttribute("aria-pressed") === "true" ? "1" : "0";
    case "pick":
    case "tab": {
      const chosen = chosenIn(el, el.matches(FIND.tab) ? "tab" : "pick");
      return chosen ? plain(chosen.getAttribute("aria-label") || chosen.textContent).slice(0, MAX_LABEL) : null;
    }
    default:
      return null;
  }
}

/**
 * Another page's click, here: it shows something and changes nothing, and
 * whoever writes on this page keeps the keyboard.
 */
function click(el: HTMLElement, hold: WindowHold | undefined): void {
  const writes = document.activeElement;
  const keeps = writes instanceof HTMLElement && writes.matches("input, textarea, iframe, [contenteditable]") ? writes : null;
  hold?.begin();
  el.click();
  if (!keeps) return;
  const back = (): void => {
    if (keeps.isConnected && document.activeElement !== keeps) keeps.focus({ preventScroll: true });
  };
  back();
  window.setTimeout(back, 40);
}

/**
 * Set it, as a person does. False when it cannot be yet: the entry is not in
 * the list, or it is turned off.
 */
export function writeSetting(el: Element, value: string, hold?: WindowHold): boolean {
  if (readSetting(el) === value) return true;
  const kind = kindOf(el);
  if (!kind || (el as HTMLInputElement).disabled) return false;
  const tell = (): void => {
    for (const type of ["input", "change"]) el.dispatchEvent(new Event(type, { bubbles: true }));
  };
  switch (kind) {
    case "box":
      (el as HTMLInputElement).checked = value === "1";
      tell();
      return true;
    case "one":
      // (Another one of its name takes its place.)
      if (value !== "1") return true;
      (el as HTMLInputElement).checked = true;
      tell();
      return true;
    case "value":
      (el as HTMLInputElement).value = value;
      tell();
      return true;
    case "list": {
      let wanted: unknown;
      try {
        wanted = JSON.parse(value);
      } catch {
        return true;
      }
      const list = el as HTMLSelectElement;
      if (!Array.isArray(wanted) || !wanted.every((one) => [...list.options].some((option) => option.value === one))) return false;
      for (const option of list.options) option.selected = wanted.includes(option.value);
      tell();
      return true;
    }
    case "part":
      (el as HTMLDetailsElement).open = value === "1";
      return true;
    case "open":
    case "pop":
    case "press":
      click(el as HTMLElement, hold);
      return true;
    case "pick":
    case "tab": {
      const choice = choicesOf(el, kind).find((one) => plain(one.getAttribute("aria-label") || one.textContent).slice(0, MAX_LABEL) === value);
      if (!choice || (choice as HTMLButtonElement).disabled) return false;
      (choice as HTMLElement).click();
      return true;
    }
  }
}
