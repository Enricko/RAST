// What a window shows, in a few lines of text: its words, and what can be
// used in it with a number each (`rast desktop look`). Shorter than a picture
// by far, and an AI program names what it means by its number.

/** What somebody can use. */
const CONTROL =
  'button, a[href], input, textarea, select, summary, [contenteditable="true"], [contenteditable=""], [draggable="true"], ' +
  ["button", "link", "tab", "menuitem", "menuitemradio", "menuitemcheckbox", "option", "treeitem", "checkbox", "radio", "switch", "slider", "combobox", "textbox", "row"]
    .map((role) => `[role="${role}"]`)
    .join(", ");
/** Things with parts of their own. */
const WHOLE = /^(row|option|treeitem|item)$/;
/** Shells, and the person's own answers: not for reading, not for touching. */
export const SHUT = '.xterm, .cli-asks, .hand-bar, [data-hand="off"]';
/** Nothing to read: pictures, and the key that does the same as an entry of a menu. */
const NOTHING = "script, style, noscript, template, svg, canvas, .together-layer, .menu-item-shortcut, .visually-hidden[aria-live]";

const MAX_NAME = 140;
const MAX_TEXT = 300;
const MAX_ELEMENTS = 12_000;
/** The whole answer: some 2,000 tokens. */
export const MAX_LOOK = 7_000;

export const plain = (text: string | null | undefined, most = MAX_NAME): string => {
  const one = (text ?? "").replace(/\s+/g, " ").trim();
  return one.length > most ? `${one.slice(0, most - 1)}…` : one;
};

const NAMES: Record<string, string> = {
  a: "link",
  textarea: "text",
  select: "choice",
  summary: "fold",
  textbox: "field",
  combobox: "choice",
  menuitem: "item",
  menuitemradio: "item",
  menuitemcheckbox: "item",
  switch: "check",
  checkbox: "check",
};
const INPUTS: Record<string, string> = {
  checkbox: "check",
  radio: "radio",
  range: "slider",
  submit: "button",
  button: "button",
  reset: "button",
  image: "button",
  file: "file",
  password: "password",
};

/** What an element is to somebody who uses it (null: nothing to use). */
export function kindOf(el: Element): string | null {
  if (!el.matches(CONTROL)) return null;
  const tag = el.localName;
  if (tag === "input") {
    const type = (el as HTMLInputElement).type;
    return type === "hidden" ? null : (INPUTS[type] ?? "field");
  }
  const role = el.getAttribute("role");
  if (role && role !== "presentation" && role !== "none" && el.matches(CONTROL)) return NAMES[role] ?? role;
  if (tag === "button") return "button";
  if (NAMES[tag]) return NAMES[tag] as string;
  return el.getAttribute("draggable") === "true" ? "item" : "text";
}

const isField = (el: Element): el is HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement => /^(input|textarea|select)$/.test(el.localName);

/** What is written in an element, without what can be used in it. */
function wordsOf(el: Element): string {
  let text = "";
  const read = (node: Node): void => {
    if (node.nodeType === 3) text += (node as Text).data;
    if (!(node instanceof Element) || node.matches(NOTHING) || (node !== el && node.matches(CONTROL)) || !seen(node)) return;
    // (Words beside each other on the screen are not one word.)
    const apart = node !== el && getComputedStyle(node).display !== "inline";
    if (apart) text += " ";
    node.childNodes.forEach(read);
    if (apart) text += " ";
  };
  read(el);
  return text;
}

/** What an element is called. */
export function nameOf(el: Element): string {
  const said = el.getAttribute("aria-label");
  if (said) return plain(said);
  const by = el.getAttribute("aria-labelledby");
  if (by) {
    const words = by.split(/\s+/).map((id) => el.ownerDocument.getElementById(id)?.textContent ?? "");
    if (plain(words.join(" "))) return plain(words.join(" "));
  }
  if (isField(el)) {
    const label = [...(el.labels ?? [])].map((one) => wordsOf(one)).join(" ");
    const own = el.localName === "input" && /^(submit|button|reset)$/.test((el as HTMLInputElement).type) ? el.value : "";
    return plain(own || plain(label) || el.getAttribute("placeholder") || el.title || el.name);
  }
  const words = plain(wordsOf(el)) || plain(el.textContent);
  return words || plain(el.getAttribute("title")) || plain(el.querySelector("img[alt], [aria-label]")?.getAttribute("alt") ?? el.querySelector("[aria-label]")?.getAttribute("aria-label"));
}

/** What it is now: on, chosen, off, or what stands in it. */
function stateOf(el: Element, kind: string): string {
  const is: string[] = [];
  const on = (name: string): boolean => el.getAttribute(name) === "true";
  let value = "";
  if (kind === "password") value = " (only the person types a password)";
  else if (kind === "check" || kind === "radio") is.push((el as HTMLInputElement).checked || on("aria-checked") ? "on" : "off");
  else if (el.localName === "select") {
    const select = el as HTMLSelectElement;
    const all = [...select.options].map((option) => plain(option.text, 40));
    value = ` = "${plain(select.selectedOptions[0]?.text, 60)}" of ${all.slice(0, 12).join(" | ")}${all.length > 12 ? " | …" : ""}`;
  } else if (isField(el) && !/^(button|file)$/.test(kind)) value = ` = "${plain(el.value, MAX_TEXT)}"`;
  else if (kind === "text") value = ` = "${plain(el.textContent, MAX_TEXT)}"`;
  if (on("aria-selected") || on("aria-current") || el.getAttribute("aria-current") === "page") is.push("chosen");
  if (on("aria-pressed")) is.push("on");
  if (on("aria-expanded")) is.push("open");
  if ((el as HTMLButtonElement).disabled === true || on("aria-disabled")) is.push("cannot be used now");
  return `${value}${is.length ? ` (${is.join(", ")})` : ""}`;
}

/** Shown, whether or not it is scrolled to. */
export function seen(el: Element): boolean {
  if (el.getAttribute("aria-hidden") === "true" && !el.querySelector(CONTROL)) return false;
  return el.checkVisibility?.({ opacityProperty: true, visibilityProperty: true }) ?? (el as HTMLElement).offsetParent !== null;
}

export interface Line {
  text: string;
  indent: number;
  /** What can be used. */
  el?: Element;
  kind?: string;
  name?: string;
  /** Which of those of this kind and name. */
  nth?: number;
}

/** What `root` shows, line by line. */
export function linesOf(root: Element): Line[] {
  const lines: Line[] = [];
  const count = new Map<string, number>();
  let words = "";
  let indent = 0;
  let left = MAX_ELEMENTS;
  const flush = (before = ""): void => {
    const text = plain(words, MAX_TEXT);
    words = "";
    if (text) lines.push({ text: before + text, indent });
  };
  const visit = (node: Node): void => {
    if (node.nodeType === 3) {
      words += (node as Text).data;
      return;
    }
    if (!(node instanceof Element) || left-- <= 0 || node.matches(NOTHING) || !seen(node)) return;
    if (node.matches(SHUT)) {
      flush();
      if (node.matches(".xterm")) lines.push({ text: "(a shell: not for reading here)", indent });
      return;
    }
    if (node.localName === "iframe") {
      flush();
      lines.push({ text: `(a page of its own${plain(node.getAttribute("title")) ? `: ${plain(node.getAttribute("title"))}` : ""}; the desktop does not see into it)`, indent });
      return;
    }
    const kind = kindOf(node);
    if (kind) {
      flush();
      const name = nameOf(node);
      const key = `${kind}|${name}`;
      const nth = count.get(key) ?? 0;
      count.set(key, nth + 1);
      lines.push({ text: `${kind} "${name}"${stateOf(node, kind)}`, indent, el: node, kind, name, nth });
      if (WHOLE.test(kind)) {
        indent += 1;
        for (const part of node.querySelectorAll(CONTROL)) {
          // (Its own name again adds nothing.)
          if (part.parentElement?.closest(CONTROL) !== node || !seen(part)) continue;
          const own = kindOf(part);
          if (own && !(nameOf(part) === name && !isField(part))) visit(part);
        }
        indent -= 1;
      }
      return;
    }
    const display = getComputedStyle(node).display;
    const cell = display === "table-cell";
    const block = !cell && !display.startsWith("inline") && display !== "contents";
    if (block) flush();
    if (cell) words += "  ";
    const heading = /^h[1-6]$/.test(node.localName) || node.getAttribute("role") === "heading";
    node.childNodes.forEach(visit);
    if (block || heading) flush(heading ? "# " : "");
  };
  visit(root);
  flush();
  return lines;
}

/** Things on the desktop by number. A number stays with its thing. */
export class Numbers {
  private next = 1;
  private readonly by = new WeakMap<Element, number>();
  private readonly known = new Map<number, { el: WeakRef<Element>; root: WeakRef<Element>; kind: string; name: string; nth: number; of: number }>();

  /** The number of a line's thing; `of`: how many there are of its kind and name. */
  give(line: Line, root: Element, of: number): number {
    const el = line.el as Element;
    const n = this.by.get(el) ?? this.next++;
    this.by.set(el, n);
    this.known.set(n, { el: new WeakRef(el), root: new WeakRef(root), kind: line.kind ?? "", name: line.name ?? "", nth: line.nth ?? 0, of });
    return n;
  }

  /** The thing with this number. Lists draw themselves anew: then the same thing in the new one, if there is no doubt. */
  find(n: number): { el: Element; kind: string; name: string } | null {
    const one = this.known.get(n);
    if (!one) return null;
    const { kind, name } = one;
    const el = one.el.deref();
    if (el?.isConnected) return { el, kind, name };
    const root = one.root.deref();
    if (!root?.isConnected) return null;
    const same = linesOf(root).filter((line) => line.kind === kind && line.name === name);
    const again = same.length === one.of ? same[one.nth]?.el : undefined;
    if (!again) return null;
    this.by.set(again, n);
    this.known.set(n, { ...one, el: new WeakRef(again) });
    return { el: again, kind, name };
  }
}

/** The lines as text; `find`: only those with these words. */
export function lookAt(root: Element, numbers: Numbers, find = "", most = MAX_LOOK): string {
  const lines = linesOf(root);
  const count = new Map<string, number>();
  for (const line of lines) if (line.el) count.set(`${line.kind}|${line.name}`, (count.get(`${line.kind}|${line.name}`) ?? 0) + 1);
  const wanted = find.toLowerCase().split(/\s+/).filter(Boolean);
  const shown = lines.filter((line) => wanted.every((word) => line.text.toLowerCase().includes(word)));
  let text = "";
  let done = 0;
  for (const line of shown) {
    const number = line.el ? `${numbers.give(line, root, count.get(`${line.kind}|${line.name}`) ?? 1)} ` : "";
    const next = `${"  ".repeat(line.indent)}${number}${line.text}\n`;
    if (text.length + next.length > most) break;
    text += next;
    done += 1;
  }
  if (done < shown.length) text += `… ${shown.length - done} more lines; --find <words> shows those with them\n`;
  if (!shown.length) text = wanted.length ? "nothing here has these words\n" : "it shows nothing that can be read\n";
  return text;
}
