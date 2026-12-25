// Building blocks for every Control Panel page: a segmented row of tabs,
// sections as rounded boxes under a plain heading with their rows split by
// thin lines, check boxes with a grey line under them, a toolbar over lists
// whose rows open in place, and Reset / Apply at the bottom of a page that
// changes settings.

import "./panel.css";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";

export interface PanelTab {
  id: string;
  label: string;
}

/** Fired by a page's tabs when another one opens. */
export const TAB_CHANGED = "cp-tab-changed";

/**
 * The row called `name` in a page: a switch, a value, a field or a section.
 * Its name is compared without case; a required field's star is left out.
 */
export function findRow(host: HTMLElement, name: string): HTMLElement | null {
  const wanted = name.trim().toLowerCase();
  const names = host.querySelectorAll<HTMLElement>(".syn-check > span, .syn-field-label, .field-label, label, .syn-section-title > span");
  for (const el of names) {
    const text = (el.textContent ?? "").replace(/\*\s*$/, "").trim().toLowerCase();
    if (text !== wanted || el.closest("[hidden]")) continue;
    // A form field is a label inside a box with its hint: the box is the row.
    const box = el.closest<HTMLElement>(".syn-option, .syn-field, .field, .syn-section") ?? el;
    return box.parentElement?.matches(".field") ? box.parentElement : box;
  }
  return null;
}

/** Bring a row into view, light it up for a moment and give it the keyboard. */
export function showRow(row: HTMLElement): void {
  const details = row.closest("details");
  if (details) details.open = true;
  row.scrollIntoView({ block: "center" });
  row.classList.add("is-found");
  window.setTimeout(() => row.classList.remove("is-found"), 2400);
  row.querySelector<HTMLElement>("input, select, textarea, button")?.focus({ preventScroll: true });
}

/** The tabs along the top of a page. */
export function tabStrip(
  tabs: PanelTab[],
  active: string,
  onSelect: (id: string) => void,
): { el: HTMLElement; set: (id: string) => void; count: (id: string, value: number) => void } {
  const buttons = new Map<string, HTMLButtonElement>();
  const el = h("div", { class: "syn-tabs", role: "tablist" });
  const set = (id: string): void => {
    for (const [key, button] of buttons) {
      const on = key === id;
      button.classList.toggle("is-active", on);
      button.setAttribute("aria-selected", String(on));
      button.tabIndex = on ? 0 : -1;
    }
    // The path at the top of the page follows.
    el.dispatchEvent(new CustomEvent(TAB_CHANGED, { bubbles: true }));
  };
  tabs.forEach((tab, index) => {
    const button = h(
      "button",
      {
        class: "syn-tab",
        type: "button",
        role: "tab",
        onClick: () => onSelect(tab.id),
        onKeyDown: (event: KeyboardEvent) => {
          if (event.key !== "ArrowRight" && event.key !== "ArrowLeft") return;
          event.preventDefault();
          const next = tabs[(index + (event.key === "ArrowRight" ? 1 : -1) + tabs.length) % tabs.length];
          if (!next) return;
          onSelect(next.id);
          buttons.get(next.id)?.focus();
        },
      },
      tab.label,
    ) as HTMLButtonElement;
    buttons.set(tab.id, button);
    el.appendChild(button);
  });
  set(active);
  /** A small number after a tab's label; none at zero. */
  const count = (id: string, value: number): void => {
    const button = buttons.get(id);
    if (!button) return;
    button.querySelector(".syn-tab-count")?.remove();
    // The space keeps the spoken name "Apps 3", not "Apps3".
    if (value > 0) button.append(h("span", { class: "syn-tab-count" }, ` ${value}`));
  };
  return { el, set, count };
}

export interface DialogPage extends PanelTab {
  body: Array<Node | null | false | undefined>;
}

export interface DialogPages {
  el: HTMLElement;
  show: (id: string) => void;
  count: (id: string, value: number) => void;
}

/**
 * A dialog's form on tabs: the tabs and the footer (Save) stay in view and
 * only the open page scrolls. `top` sits over every page (notices).
 */
export function dialogPages(pages: DialogPage[], options: { top?: Array<Node | null>; footer?: Node } = {}): DialogPages {
  const bodies = new Map(
    pages.map((page) => [
      page.id,
      h(
        "div",
        { class: "dialog-page", role: "tabpanel", ariaLabel: page.label },
        ...page.body.filter((node): node is Node => Boolean(node)),
      ),
    ]),
  );
  const scroll = h("div", { class: "dialog-pages-scroll" }, ...(options.top ?? []).filter((node): node is Node => Boolean(node)), ...bodies.values());
  const show = (id: string): void => {
    strip.set(id);
    for (const [key, body] of bodies) body.hidden = key !== id;
    scroll.scrollTop = 0;
    // A narrow dialog's tabs scroll sideways: bring the open one into view.
    strip.el.querySelector(".is-active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  };
  const strip = tabStrip(pages, pages[0]?.id ?? "", show);
  show(pages[0]?.id ?? "");
  return {
    el: h(
      "div",
      { class: "dialog-pages" },
      h("div", { class: "dialog-pages-tabs" }, strip.el),
      scroll,
      options.footer ? h("div", { class: "dialog-pages-foot" }, options.footer) : null,
    ),
    show,
    count: strip.count,
  };
}

/** A heading over a rounded box of rows. `collapsible` folds it. */
export function panelSection(
  title: string,
  children: Array<Node | null | false | undefined>,
  options: { collapsible?: boolean; open?: boolean; aside?: Node | null } = {},
): HTMLElement {
  const body = h("div", { class: "syn-section-body" }, ...children.filter((c): c is Node => Boolean(c)));
  const aside = options.aside ? h("span", { class: "syn-section-aside" }, options.aside) : null;
  if (options.collapsible) {
    const details = h(
      "details",
      { class: "syn-section is-collapsible" },
      h("summary", { class: "syn-section-title" }, h("span", { class: "syn-chevron" }, iconSvg("chevronDown", 14)), h("span", {}, title), aside),
      body,
    ) as HTMLDetailsElement;
    details.open = options.open ?? true;
    return details;
  }
  return h("section", { class: "syn-section" }, h("h3", { class: "syn-section-title" }, h("span", {}, title), aside), body);
}

/** A line of grey text under an option. */
/** "● Live · 17:05:14" in a page's header: the page updates by itself. */
export function liveLabel(): HTMLElement {
  return h("span", { class: "syn-live small muted" }, h("span", { class: "syn-live-dot" }), h("span", {}, "Live"));
}

export function hint(...text: Array<string | Node>): HTMLElement {
  return h("p", { class: "syn-hint" }, ...text);
}

/** A check box with its label, and an optional grey line under it. */
export function checkOption(options: {
  label: string;
  hint?: string | Node;
  checked?: boolean;
  disabled?: boolean;
  onChange?: (checked: boolean) => void;
}): { el: HTMLElement; input: HTMLInputElement } {
  const input = h("input", { type: "checkbox", class: "syn-checkbox" }) as HTMLInputElement;
  input.checked = Boolean(options.checked);
  input.disabled = Boolean(options.disabled);
  input.addEventListener("change", () => options.onChange?.(input.checked));
  const el = h(
    "div",
    { class: `syn-option${options.disabled ? " is-disabled" : ""}` },
    h("label", { class: "syn-check" }, input, h("span", {}, options.label)),
    options.hint ? h("p", { class: "syn-hint is-under" }, options.hint) : null,
  );
  return { el, input };
}

/** Radio buttons; `value()` reads the chosen one. */
export function radioGroup(options: {
  name: string;
  choices: Array<{ value: string; label: string; hint?: string }>;
  value: string;
  onChange?: (value: string) => void;
}): { el: HTMLElement; value: () => string; set: (value: string) => void; setDisabled: (disabled: boolean) => void } {
  const inputs: HTMLInputElement[] = [];
  const el = h("div", { class: "syn-radios", role: "radiogroup" });
  for (const choice of options.choices) {
    const input = h("input", { type: "radio", class: "syn-radio", name: options.name, value: choice.value }) as HTMLInputElement;
    input.checked = choice.value === options.value;
    input.addEventListener("change", () => {
      if (input.checked) options.onChange?.(choice.value);
    });
    inputs.push(input);
    el.appendChild(
      h(
        "div",
        { class: "syn-option" },
        h("label", { class: "syn-check" }, input, h("span", {}, choice.label)),
        choice.hint ? h("p", { class: "syn-hint is-under" }, choice.hint) : null,
      ),
    );
  }
  return {
    el,
    value: () => inputs.find((input) => input.checked)?.value ?? options.value,
    set: (value) => {
      for (const input of inputs) input.checked = input.value === value;
    },
    setDisabled: (disabled) => {
      el.classList.toggle("is-disabled", disabled);
      for (const input of inputs) input.disabled = disabled;
    },
  };
}

/** A number box with a label in front and a unit after it. */
export function numberField(options: {
  label: string;
  value: number;
  min: number;
  max: number;
  unit?: string;
  onInput?: () => void;
}): { el: HTMLElement; input: HTMLInputElement; value: () => number; setDisabled: (disabled: boolean) => void } {
  const input = h("input", {
    class: "input syn-number",
    type: "number",
    min: String(options.min),
    max: String(options.max),
    step: "1",
    value: String(options.value),
  }) as HTMLInputElement;
  input.addEventListener("input", () => options.onInput?.());
  const el = h(
    "label",
    { class: "syn-field" },
    h("span", { class: "syn-field-label" }, options.label),
    h("span", { class: "syn-field-control" }, input, options.unit ? h("span", { class: "syn-unit muted" }, options.unit) : null),
  );
  return {
    el,
    input,
    value: () => Math.round(Number(input.value)),
    setDisabled: (disabled) => {
      input.disabled = disabled;
      el.classList.toggle("is-disabled", disabled);
    },
  };
}

/** A label and a read-only value on one line. */
export function valueRow(label: string, value: string | Node, action?: Node | null): HTMLElement {
  return h(
    "div",
    { class: "syn-field" },
    h("span", { class: "syn-field-label" }, label),
    h("span", { class: "syn-field-value" }, value),
    action ?? null,
  );
}

/** Buttons over a list (Create, Delete, Settings…). */
export function toolbar(...items: Array<Node | null | false>): HTMLElement {
  return h("div", { class: "syn-toolbar" }, ...items.filter((item): item is Node => Boolean(item)));
}

export function toolButton(label: string, onClick: () => void, options: { disabled?: boolean; icon?: string; primary?: boolean } = {}): HTMLButtonElement {
  const button = h(
    "button",
    { class: `btn btn-sm${options.primary ? " btn-primary" : ""}`, type: "button", onClick },
    options.icon ? iconSvg(options.icon, 14) : null,
    label,
  ) as HTMLButtonElement;
  button.disabled = Boolean(options.disabled);
  return button;
}

/**
 * Reset / Apply at the bottom of a settings page. Apply is enabled while the
 * page differs from what the server has.
 */
export function applyBar(options: { onApply: () => Promise<void>; onReset: () => void }): {
  el: HTMLElement;
  setDirty: (dirty: boolean) => void;
} {
  const reset = h("button", { class: "btn", type: "button" }, "Reset") as HTMLButtonElement;
  const apply = h("button", { class: "btn btn-primary", type: "button" }, "Apply") as HTMLButtonElement;
  let dirty = false;
  let busy = false;
  const sync = (): void => {
    reset.disabled = !dirty || busy;
    apply.disabled = !dirty || busy;
  };
  reset.addEventListener("click", () => options.onReset());
  apply.addEventListener("click", () => {
    if (busy) return;
    busy = true;
    apply.classList.add("is-busy");
    sync();
    void options.onApply().finally(() => {
      busy = false;
      apply.classList.remove("is-busy");
      sync();
    });
  });
  sync();
  return {
    el: h("div", { class: "syn-footer" }, reset, apply),
    setDirty: (next) => {
      dirty = next;
      sync();
    },
  };
}

/** One row of a list whose details open under it (the chevron on the right). */
export function expandRow(options: {
  icon: Node;
  title: Array<Node | string>;
  subtitle?: Array<Node | string>;
  detail: () => Node;
  open?: boolean;
  selected?: boolean;
  onToggle?: (open: boolean) => void;
  onSelect?: () => void;
}): HTMLElement {
  const detail = h("div", { class: "syn-item-detail" });
  const chevron = h(
    "button",
    { class: "syn-item-toggle", type: "button", ariaLabel: "Details", ariaExpanded: Boolean(options.open) },
    iconSvg("chevronDown", 16),
  );
  const row = h(
    "div",
    { class: `syn-item${options.open ? " is-open" : ""}${options.selected ? " is-selected" : ""}`, role: "listitem" },
    h(
      "div",
      { class: "syn-item-head", tabIndex: 0 },
      h("span", { class: "syn-item-icon" }, options.icon),
      h(
        "span",
        { class: "syn-item-main" },
        h("span", { class: "syn-item-title" }, ...options.title),
        options.subtitle?.length ? h("span", { class: "syn-item-subtitle" }, ...options.subtitle) : null,
      ),
      chevron,
    ),
    detail,
  );
  const setOpen = (open: boolean): void => {
    row.classList.toggle("is-open", open);
    chevron.setAttribute("aria-expanded", String(open));
    if (open) detail.replaceChildren(options.detail());
    else detail.replaceChildren();
  };
  if (options.open) detail.replaceChildren(options.detail());
  const head = row.firstElementChild as HTMLElement;
  head.addEventListener("click", (event) => {
    if ((event.target as HTMLElement).closest(".syn-item-toggle")) return;
    options.onSelect?.();
  });
  head.addEventListener("keydown", (event) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      const open = !row.classList.contains("is-open");
      setOpen(open);
      options.onToggle?.(open);
    }
  });
  chevron.addEventListener("click", () => {
    const open = !row.classList.contains("is-open");
    setOpen(open);
    options.onToggle?.(open);
  });
  head.addEventListener("dblclick", () => {
    const open = !row.classList.contains("is-open");
    setOpen(open);
    options.onToggle?.(open);
  });
  return row;
}

/** A grey message in an empty list. */
export function emptyList(text: string): HTMLElement {
  return h("div", { class: "syn-empty" }, h("span", { class: "syn-empty-icon" }, iconSvg("list", 22)), h("span", {}, text));
}
