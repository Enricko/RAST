// Small parts that several pages of the Web Apps window use.

import type { AppContext } from "../../core/app";
import { iconButton } from "../../core/components";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { copyText } from "../../core/ui";
import { STATUS_LABEL, type AppStatus, type DeployStep, type WayStep } from "./model";

/** "● Live": how an app is. */
export function statusText(status: AppStatus, label: string = STATUS_LABEL[status]): HTMLElement {
  return h("span", { class: `st-status is-${status}` }, h("span", { class: `st-dot is-${status}` }), h("span", {}, label));
}

/** An app's first letter in a box, to find it by. */
export function mark(name: string): HTMLElement {
  return h("span", { class: "st-mark", ariaHidden: true }, (name.trim()[0] ?? "?").toUpperCase());
}

let ids = 0;

/** A label with its control beside it, and what it is for under that. */
export function formRow(label: string, control: HTMLElement, hint?: string | Node | null): HTMLElement {
  const group = control.getAttribute("role") === "radiogroup";
  const input = group ? null : control.matches("input, select, textarea") ? control : control.querySelector<HTMLElement>("input, select, textarea");
  if (input && !input.id) input.id = `st-field-${++ids}`;
  const name = h(input ? "label" : "span", { class: "syn-field-label" }, label);
  if (input) name.setAttribute("for", input.id);
  if (group) control.setAttribute("aria-label", label);
  return h("div", { class: "syn-field st-form-row" }, name, h("div", { class: "st-control" }, control, hint ? h("p", { class: "syn-hint" }, hint) : null));
}

export function textInput(value: string, placeholder = "", mono = false): HTMLInputElement {
  return h("input", { class: `input${mono ? " is-mono" : ""}`, type: "text", value, placeholder, spellcheck: false, autocomplete: "off" });
}

export function textArea(value: string, placeholder = "", rows = 2): HTMLTextAreaElement {
  const area = h("textarea", { class: "input is-mono", rows, spellcheck: false, placeholder });
  area.value = value;
  return area;
}

export function selectInput(value: string, options: ReadonlyArray<readonly [string, string]>): HTMLSelectElement {
  return h("select", { class: "input select" }, ...options.map(([id, label]) => h("option", { value: id, selected: id === value }, label)));
}

/** A link to an address, opened in a new tab. */
export function outLink(url: string, text: string): HTMLAnchorElement {
  return h("a", { class: "st-link", href: url, target: "_blank", rel: "noopener noreferrer", title: `Open ${url}` }, text);
}

/** The same, as a button. */
export function outButton(url: string, label: string, options: { primary?: boolean; title?: string } = {}): HTMLAnchorElement {
  return h("a", { class: `btn btn-sm${options.primary ? " btn-primary" : ""}`, href: url, target: "_blank", rel: "noopener noreferrer", title: options.title ?? `Open ${url}` }, iconSvg("external", 14), label);
}

/** With `compact`, only its icon is left in a narrow window. */
export function smallButton(label: string, onClick: (button: HTMLButtonElement) => void, options: { icon?: string; primary?: boolean; ghost?: boolean; title?: string; disabled?: boolean; compact?: boolean } = {}): HTMLButtonElement {
  const button = h("button", { class: `btn btn-sm${options.primary ? " btn-primary" : options.ghost ? " btn-ghost" : ""}${options.compact ? " is-compact" : ""}`, type: "button" });
  if (options.title) button.title = options.title;
  relabel(button, label, options.icon);
  button.disabled = options.disabled === true;
  button.addEventListener("click", () => onClick(button));
  return button;
}

/** Another label, and icon, for a button of `smallButton`. */
export function relabel(button: HTMLButtonElement, label: string, icon?: string): void {
  const compact = button.classList.contains("is-compact");
  button.replaceChildren(...(icon ? [iconSvg(icon, 14)] : []), compact ? h("span", {}, label) : label);
  if (compact && !button.title) button.title = label;
}

/** The message an empty page or a page without its content shows. */
export function emptyPage(options: { icon?: string; title: string; text: string; action?: Node | null }): HTMLElement {
  return h("div", { class: "st-empty" }, options.icon ? h("span", { class: "st-empty-icon" }, iconSvg(options.icon, 24)) : null, h("h3", {}, options.title), h("p", {}, options.text), options.action ?? null);
}

/** A line under the header about something that wants a decision. */
export function notice(tone: "info" | "warning" | "error", title: string, text: string, actions: Array<HTMLElement | null> = []): HTMLElement {
  return h(
    "div",
    { class: `st-notice is-${tone}`, role: tone === "error" ? "alert" : "status" },
    iconSvg(tone === "info" ? "info" : "warning", 16),
    h("div", { class: "st-notice-text" }, h("strong", {}, title), text ? h("span", {}, text) : null),
    actions.some(Boolean) ? h("div", { class: "st-notice-actions" }, ...actions) : null,
  );
}

/** How far something is: its steps in a line. `now` goes on by itself,
 * `todo` waits for someone. */
export function stepsLine(steps: ReadonlyArray<Pick<DeployStep, "label"> & { state: DeployStep["state"] | WayStep["state"] }>, label = "Steps of this deployment"): HTMLElement {
  const words = { done: "done", now: "now", todo: "to do now", failed: "failed", next: "later" };
  return h(
    "ol",
    { class: "st-steps", ariaLabel: label },
    ...steps.map((step) =>
      h(
        "li",
        { class: `st-step is-${step.state}`, ariaLabel: `${step.label}: ${words[step.state]}` },
        h("span", { class: "st-step-mark" }, step.state === "done" ? iconSvg("check", 12) : step.state === "failed" ? iconSvg("close", 12) : null),
        h("span", {}, step.label),
      ),
    ),
  );
}

// ------------------------------------------------------------ logs

export interface LogView {
  el: HTMLElement;
  set(text: string): void;
  /** What is shown now. */
  shown(): string;
  /** Show only the lines with this text. */
  filter(query: string): void;
  /** Go to the end now, and stay there. */
  toEnd(): void;
}

/** Text that grows: it stays at the end unless someone scrolled up. */
export function logView(label: string, options: { onFollow?: (following: boolean) => void } = {}): LogView {
  const el = h("pre", { class: "st-log", tabIndex: 0, ariaLabel: label });
  let full = "";
  let query = "";
  let following = true;
  const toEnd = (): void => {
    el.scrollTop = el.scrollHeight;
  };
  const show = (): void => {
    const text = query ? full.split("\n").filter((line) => line.toLowerCase().includes(query)).join("\n") : full;
    if (el.textContent === text) return;
    el.textContent = text;
    if (following) toEnd();
  };
  el.addEventListener("scroll", () => {
    const now = el.scrollHeight - el.scrollTop - el.clientHeight < 30;
    if (now === following) return;
    following = now;
    options.onFollow?.(now);
  });
  return {
    el,
    set(text) {
      full = text;
      show();
    },
    shown: () => el.textContent ?? "",
    filter(text) {
      query = text.trim().toLowerCase();
      show();
    },
    toEnd() {
      following = true;
      toEnd();
      options.onFollow?.(true);
    },
  };
}

/** Copies what the log shows at that moment. */
export function copyLog(log: LogView): HTMLButtonElement {
  const button = iconButton(
    "copy",
    "Copy the log",
    () =>
      void copyText(log.shown()).then((ok) => {
        button.classList.add(ok ? "is-copied" : "is-copy-failed");
        window.setTimeout(() => button.classList.remove("is-copied", "is-copy-failed"), 1400);
      }),
    { size: "sm", variant: "subtle" },
  );
  button.classList.add("copy-button");
  return button;
}

// ------------------------------------------------------------ saving

export interface SaveBar {
  el: HTMLElement;
  /** `deploy`: the changes hold from the next deployment. */
  set(dirty: boolean, deploy?: boolean): void;
}

/** Reset, Save and "Save and deploy", in view while something is not saved. */
export function saveBar(options: { save: (button: HTMLButtonElement, thenDeploy: boolean) => void; reset: () => void }): SaveBar {
  const text = h("span", { class: "st-foot-text" });
  const reset = h("button", { class: "btn btn-sm btn-ghost", type: "button", onClick: () => options.reset() }, "Reset");
  const save = h("button", { class: "btn btn-sm", type: "button" }, "Save");
  const both = h("button", { class: "btn btn-sm btn-primary", type: "button" }, iconSvg("upload", 14), "Save and deploy");
  save.addEventListener("click", () => options.save(save, false));
  both.addEventListener("click", () => options.save(both, true));
  const el = h("div", { class: "st-foot", hidden: true }, text, reset, save, both);
  return {
    el,
    set(dirty, deploy = true) {
      el.hidden = !dirty;
      both.hidden = !deploy;
      save.classList.toggle("btn-primary", !deploy);
      text.textContent = deploy ? "Used from the next deployment." : "Used as soon as they are saved.";
    },
  };
}

// ------------------------------------------------------------ drawing again

const nameOf = (control: HTMLElement): string => control.getAttribute("aria-label") || control.textContent || "";

/** Change `old` for what `make` returns, with the keyboard on the control
 * that has the name of the one it was on. */
function swap(old: HTMLElement, make: () => HTMLElement): HTMLElement {
  const on = document.activeElement;
  const name = on instanceof HTMLElement && on !== old && old.contains(on) ? nameOf(on) : "";
  const now = make();
  if (name) [...now.querySelectorAll<HTMLElement>("button, a[href], [tabindex]")].find((one) => nameOf(one) === name)?.focus({ preventScroll: true });
  return now;
}

/** `shows`: everything that `make` uses. */
export type Redraw = (shows: unknown, make: () => ReadonlyArray<Node | null>) => void;

/** Draws a part of a page again only when what it shows is something else.
 * News comes every few seconds: a button that is being pressed and a text
 * that is being marked stay. */
export function redraw(box: HTMLElement): Redraw {
  let before = "";
  return (shows, make) => {
    const now = JSON.stringify(shows);
    if (now === before) return;
    before = now;
    swap(box, () => {
      box.replaceChildren(...make().filter((node) => node !== null));
      return box;
    });
  };
}

export interface ListRow {
  id: string;
  /** Everything that `make` uses. */
  shows: unknown;
  make: () => HTMLElement;
}

/** The same for a list, one row at a time. */
export function rowList(list: HTMLElement): (rows: readonly ListRow[]) => void {
  const there = new Map<string, { shows: string; el: HTMLElement }>();
  return (rows) => {
    const ids = new Set(rows.map((row) => row.id));
    for (const [id, { el }] of there) {
      if (ids.has(id)) continue;
      el.remove();
      there.delete(id);
    }
    rows.forEach(({ id, shows, make }, index) => {
      const now = JSON.stringify(shows);
      const old = there.get(id);
      const el =
        old?.shows === now
          ? old.el
          : old
            ? swap(old.el, () => {
                const made = make();
                old.el.replaceWith(made);
                return made;
              })
            : make();
      there.set(id, { shows: now, el });
      if (list.children[index] !== el) list.insertBefore(el, list.children[index] ?? null);
    });
  };
}

// ------------------------------------------------------------ reading again

/** Do `work` every `ms` while the window is seen, one at a time. */
export function poll(ctx: AppContext, ms: number, work: () => Promise<unknown>): () => void {
  let busy = false;
  const timer = window.setInterval(() => {
    if (busy || document.hidden || ctx.window.isMinimized()) return;
    busy = true;
    void work()
      .catch(() => undefined) // The next round reads it again.
      .finally(() => (busy = false));
  }, ms);
  return () => window.clearInterval(timer);
}
