// Clicks, words and keys of somebody who does not sit at this page, made the
// way a mouse and a keyboard make them, so that apps notice no difference.

import { carryOutFor } from "../../core/dom";
import { kindOf } from "./look";

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

export interface Spot {
  x: number;
  y: number;
}

/** Where to touch an element, and what is there: a part of it that has no use of its own, if there is one. */
export function spotOf(el: Element): { spot: Spot; hit: Element; over: Element | null } {
  const box = el.getBoundingClientRect();
  const [left, top] = [Math.max(box.left, 0), Math.max(box.top, 0)];
  const [right, bottom] = [Math.min(box.right, window.innerWidth), Math.min(box.bottom, window.innerHeight)];
  const y = (top + bottom) / 2;
  let over: Element | null = null;
  let part: { spot: Spot; hit: Element } | null = null;
  for (const share of [0.5, 0.25, 0.75, 0.1, 0.9]) {
    const spot = { x: left + (right - left) * share, y };
    const hit = document.elementFromPoint(spot.x, spot.y);
    if (!hit) continue;
    if (hit === el || el.contains(hit)) {
      let own: Element | null = hit;
      while (own && own !== el && !kindOf(own)) own = own.parentElement;
      if (own === el) return { spot, hit, over: null };
      part ??= { spot, hit: el };
    } else if (!hit.contains(el)) over ??= hit;
  }
  if (part) return { ...part, over: null };
  return { spot: { x: (left + right) / 2, y }, hit: el, over };
}

interface Buttons {
  double?: boolean;
  right?: boolean;
}

function mouse(target: Element, type: string, { x, y }: Spot, extra: MouseEventInit = {}): boolean {
  const init = { bubbles: true, cancelable: true, composed: true, view: window, clientX: x, clientY: y, screenX: x, screenY: y, ...extra };
  const event = type.startsWith("pointer") ? new PointerEvent(type, { ...init, pointerId: 1, pointerType: "mouse", isPrimary: true }) : new MouseEvent(type, init);
  return carryOutFor(target, event);
}

export function hover(target: Element, spot: Spot): void {
  for (const type of ["pointerover", "mouseover", "pointermove", "mousemove"]) mouse(target, type, spot);
}

export function click(target: Element, spot: Spot, { double, right }: Buttons = {}): void {
  const button = right ? 2 : 0;
  const buttons = right ? 2 : 1;
  hover(target, spot);
  for (let detail = 1; detail <= (double ? 2 : 1); detail += 1) {
    // (An app may draw the thing anew on the first click: the second one finds what is there then.)
    const on = target.isConnected ? target : (document.elementFromPoint(spot.x, spot.y) ?? target);
    mouse(on, "pointerdown", spot, { button, buttons, detail });
    mouse(on, "mousedown", spot, { button, buttons, detail });
    mouse(on, "pointerup", spot, { button, detail });
    mouse(on, "mouseup", spot, { button, detail });
    mouse(on, right ? "contextmenu" : "click", spot, { button, detail });
    if (detail === 2) mouse(on.isConnected ? on : (document.elementFromPoint(spot.x, spot.y) ?? on), "dblclick", spot, { button, detail });
  }
}

type Field = HTMLInputElement | HTMLTextAreaElement;

/** The field in or at an element (null: nothing to type in). */
export function fieldOf(el: Element): Field | HTMLSelectElement | HTMLElement | null {
  const FIELD = 'input:not([type="hidden"]), textarea, select, [contenteditable="true"], [contenteditable=""]';
  if (el.matches(FIELD)) return el as HTMLElement;
  if (el instanceof HTMLLabelElement && el.control) return el.control;
  const inside = el.querySelectorAll<HTMLElement>(FIELD);
  return inside.length === 1 ? (inside[0] as HTMLElement) : null;
}

const setValue = (field: Field, value: string): void => {
  const of = field instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  Object.getOwnPropertyDescriptor(of, "value")?.set?.call(field, value);
};

const input = (field: Element, data: string | null, inputType: string): void => {
  carryOutFor(field, new InputEvent("input", { bubbles: true, composed: true, data, inputType }));
};

/** A text is typed in this many steps at most, so that it can be seen. */
const STEPS = 24;
const STEP_MS = 22;

/** Write in a field; `add`: after what stands there. */
export async function write(field: Field | HTMLSelectElement | HTMLElement, text: string, add: boolean): Promise<void> {
  if (field instanceof HTMLSelectElement) {
    const wanted = text.trim().toLowerCase();
    const all = [...field.options];
    const option = all.find((one) => one.value === text || one.text.trim().toLowerCase() === wanted) ?? all.find((one) => one.text.toLowerCase().includes(wanted));
    if (!option) throw new Error(`it offers: ${all.map((one) => one.text.trim()).join(" | ")}`);
    field.value = option.value;
    input(field, null, "insertReplacementText");
    carryOutFor(field, new Event("change", { bubbles: true }));
    return;
  }
  field.focus({ preventScroll: true });
  if (!(field instanceof HTMLInputElement || field instanceof HTMLTextAreaElement)) {
    const range = document.createRange();
    range.selectNodeContents(field);
    if (add) range.collapse(false);
    const chosen = document.getSelection();
    chosen?.removeAllRanges();
    chosen?.addRange(range);
    document.execCommand("insertText", false, text);
    return;
  }
  if (field.disabled || field.readOnly) throw new Error("nobody can write there now");
  const whole = field instanceof HTMLInputElement && !/^(text|search|email|url|tel|number|)$/.test(field.getAttribute("type") ?? "");
  const line = field instanceof HTMLInputElement ? text.replace(/[\r\n]+/g, " ") : text;
  let value = add ? field.value : "";
  if (!add && field.value) {
    setValue(field, "");
    input(field, null, "deleteContentBackward");
  }
  const letters = [...line];
  const step = whole ? Math.max(letters.length, 1) : Math.max(1, Math.ceil(letters.length / STEPS));
  for (let at = 0; at < letters.length; at += step) {
    const part = letters.slice(at, at + step).join("");
    value += part;
    setValue(field, value);
    input(field, part, "insertText");
    if (at + step < letters.length) await wait(STEP_MS);
  }
  carryOutFor(field, new Event("change", { bubbles: true }));
}

const KEYS: Record<string, string> = {
  esc: "Escape", return: "Enter", space: " ", spacebar: " ", del: "Delete", up: "ArrowUp", down: "ArrowDown", left: "ArrowLeft", right: "ArrowRight", pgup: "PageUp", pgdn: "PageDown",
};
const NAMED = ["Enter", "Escape", "Tab", "Backspace", "Delete", "Home", "End", "PageUp", "PageDown", "ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight", "Insert"];

/** `ctrl+shift+s` as a keyboard event has it. */
export function readKeys(typed: string): KeyboardEventInit & { key: string; code: string } {
  const parts = typed === "+" ? ["+"] : typed.split("+");
  const last = parts.pop() ?? "";
  const held = parts.map((part) => part.toLowerCase());
  const known = (name: string): boolean => /^(ctrl|control|shift|alt|option|meta|cmd|super)$/.test(name);
  const named = KEYS[last.toLowerCase()] ?? NAMED.find((name) => name.toLowerCase() === last.toLowerCase()) ?? (/^f([1-9]|1[0-2])$/i.test(last) ? last.toUpperCase() : null);
  const key = named ?? last;
  if ((!named && [...last].length !== 1) || !held.every(known)) throw new Error(`\`${typed}\` is no key: Enter, Escape, ctrl+s`);
  const code = key === " " ? "Space" : /^[a-z]$/i.test(key) ? `Key${key.toUpperCase()}` : /^\d$/.test(key) ? `Digit${key}` : named ? key : "";
  const has = (...names: string[]): boolean => held.some((name) => names.includes(name));
  return { key, code, ctrlKey: has("ctrl", "control"), shiftKey: has("shift"), altKey: has("alt", "option"), metaKey: has("meta", "cmd", "super") };
}

const TABBED = 'button, a[href], input, textarea, select, summary, [tabindex]:not([tabindex="-1"])';

/** Press a key at `target`, with what a browser does by itself then. */
export function press(target: Element, keys: ReturnType<typeof readKeys>, root: Element): void {
  const send = (type: string): boolean => carryOutFor(target, new KeyboardEvent(type, { bubbles: true, cancelable: true, composed: true, ...keys }));
  const goes = send("keydown");
  const bare = !keys.ctrlKey && !keys.altKey && !keys.metaKey;
  if (goes && bare && target.isConnected) {
    const field = target instanceof HTMLInputElement || target instanceof HTMLTextAreaElement ? target : null;
    const typed = field && !(field instanceof HTMLInputElement && /^(checkbox|radio|button|submit|reset|range|file|color)$/.test(field.type)) ? field : null;
    if (keys.key === "Enter" && typed instanceof HTMLInputElement) typed.form?.requestSubmit();
    else if ((keys.key === "Enter" || keys.key === " ") && !typed && target.matches('button, a[href], summary, input')) carryOutFor(target, new MouseEvent("click", { bubbles: true, cancelable: true, composed: true, view: window }));
    else if (keys.key === "Tab") {
      const all = [...root.querySelectorAll<HTMLElement>(TABBED)].filter((el) => el.checkVisibility() && !(el as HTMLButtonElement).disabled);
      const at = all.indexOf(target as HTMLElement);
      all[(at + (keys.shiftKey ? -1 : 1) + all.length) % all.length]?.focus();
    } else if (typed && keys.key === "Backspace" && typed.value) {
      setValue(typed, typed.value.slice(0, -1));
      input(typed, null, "deleteContentBackward");
    } else if (typed && [...keys.key].length === 1) {
      setValue(typed, typed.value + keys.key);
      input(typed, keys.key, "insertText");
    } else if (typed instanceof HTMLTextAreaElement && keys.key === "Enter") {
      setValue(typed, `${typed.value}\n`);
      input(typed, null, "insertLineBreak");
    }
  }
  send("keyup");
}

/** What scrolls around an element, or in it. */
export function scrollerOf(el: Element): Element | null {
  const scrolls = (one: Element): boolean => one.scrollHeight > one.clientHeight + 4 && /auto|scroll/.test(getComputedStyle(one).overflowY);
  for (let one: Element | null = el; one; one = one.parentElement) if (scrolls(one)) return one;
  let best: Element | null = null;
  for (const one of el.querySelectorAll("*")) if (one.clientHeight > (best?.clientHeight ?? 60) && scrolls(one)) best = one;
  return best;
}

export function scroll(el: Element, way: string): string {
  const box = scrollerOf(el);
  if (!box) return "there is nothing to scroll";
  const page = Math.max(box.clientHeight * 0.85, 40);
  const to = way === "top" ? 0 : way === "bottom" ? box.scrollHeight : box.scrollTop + (way === "up" ? -page : page);
  box.scrollTo({ top: to, behavior: "auto" });
  const end = box.scrollTop + box.clientHeight >= box.scrollHeight - 4;
  return `scrolled ${way}${box.scrollTop <= 2 ? ", at the top" : end ? ", at the end" : ""}`;
}

/** Take a thing to another one: as a browser drags what may be dragged, else by the mouse alone. */
export async function drag(from: Element, start: Spot, to: Element, end: Spot, moved: (spot: Spot) => void): Promise<void> {
  const source = from.closest('[draggable="true"]') ?? from.querySelector('[draggable="true"]');
  mouse(from, "pointerdown", start, { buttons: 1 });
  mouse(from, "mousedown", start, { buttons: 1 });
  const held = new DataTransfer();
  const send = (target: Element, type: string, spot: Spot): boolean =>
    carryOutFor(target, new DragEvent(type, { bubbles: true, cancelable: true, composed: true, view: window, clientX: spot.x, clientY: spot.y, dataTransfer: held, buttons: 1 }));
  const drags = source !== null && send(source, "dragstart", start);
  for (let step = 1; step <= 8; step += 1) {
    const spot = { x: start.x + ((end.x - start.x) * step) / 8, y: start.y + ((end.y - start.y) * step) / 8 };
    const under = document.elementFromPoint(spot.x, spot.y) ?? to;
    moved(spot);
    if (drags) send(under, step === 1 ? "dragenter" : "dragover", spot);
    else mouse(under, "pointermove", spot, { buttons: 1 });
    await wait(40);
  }
  if (drags && source) {
    send(to, "dragenter", end);
    const taken = !send(to, "dragover", end);
    if (taken) send(to, "drop", end);
    send(source, "dragend", end);
    if (!taken) throw new Error("it cannot be dropped there");
  }
  mouse(to, "pointerup", end);
  mouse(to, "mouseup", end);
}
