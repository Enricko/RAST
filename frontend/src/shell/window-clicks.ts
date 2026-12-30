// Dialogs an app opens without saying what they are about (most packages'):
// the click that opened one is what the account's other pages know it by, and
// the same click opens it there. Only a click that sent nothing to the server
// counts, and while it is done again nothing can be changed: it shows
// something, it does nothing twice. (An app that names its dialogs has them
// back in any case, see `AppContext.dialog`.)

import { byPerson } from "../core/dom";
import { changesSent, withoutChanges } from "../core/requests";
import type { DialogSession } from "../core/ui";
import type { WindowDialogs } from "./window-dialogs";

/** The name these dialogs are kept by. */
export const BY_CLICK = "by-click";

/** A dialog belongs to the click this long before it. */
const OPENS_MS = 3_000;
/** A menu stays open this long before something in it is chosen. */
const MENU_MS = 30_000;
/** How long the control is waited for on the other page. */
const FIND_MS = 5_000;
const MAX_LABEL = 160;

const CONTROL =
  'button, a[href], summary, [role="button"], [role="treeitem"], [role="option"], [role="row"], [role="gridcell"], [role="listitem"], [role="tab"], [role="link"], [role="menuitem"], tr, li';
const ITEM = '[role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"]';
const APART = '[data-sync="off"], [data-looks="own"], .xterm';

/** What was clicked, as another page finds it: a control, and the entry of the menu it opened. */
interface Clicked {
  c: string;
  /** With the other button of the mouse. */
  r?: 1;
  m?: string;
}

const plain = (text: string | null | undefined): string => (text ?? "").replace(/\s+/g, " ").trim().slice(0, MAX_LABEL);
const labelOf = (el: Element): string => plain(el.getAttribute("aria-label") || el.getAttribute("title") || el.textContent);
const kindOf = (el: Element): string => el.getAttribute("role") ?? el.localName;

/** A control's name inside `scope`: its kind, what it is called, and which of those so called (null: it has none). */
export function controlName(el: Element, scope: Element): string | null {
  const [kind, label] = [kindOf(el), labelOf(el)];
  let index = 0;
  for (const other of scope.querySelectorAll(CONTROL)) {
    if (other === el) return `${kind}|${label}|${index}`;
    if (kindOf(other) === kind && labelOf(other) === label) index += 1;
  }
  return null;
}

export function findControl(scope: Element, name: string): HTMLElement | null {
  const kind = name.slice(0, name.indexOf("|"));
  for (const el of scope.querySelectorAll<HTMLElement>(CONTROL)) if (kindOf(el) === kind && controlName(el, scope) === name) return el;
  return null;
}

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

export class WindowClicks {
  private last: { at: number; sent: number; clicked: Clicked } | null = null;
  /** What opened the menu that is open. */
  private opener: { at: number; clicked: Clicked } | null = null;
  /** Set while another page's click is done again here. */
  private again: Clicked | null = null;
  private readonly stop: Array<() => void> = [];

  /** `frame`: the whole window, with the dialogs over its content. */
  constructor(
    private readonly frame: HTMLElement,
    private readonly dialogs: WindowDialogs,
  ) {
    const on = (target: EventTarget, type: string, hear: (event: Event) => void): void => {
      target.addEventListener(type, hear, true);
      this.stop.push(() => target.removeEventListener(type, hear, true));
    };
    on(frame, "click", (event) => this.heard(event, false));
    on(frame, "contextmenu", (event) => this.heard(event, true));
    // Menus are part of the desktop, not of the window.
    on(document, "click", (event) => {
      if (!byPerson(event) || !(event.target instanceof Element) || this.frame.contains(event.target)) return;
      const item = event.target.closest(ITEM);
      const opener = this.opener;
      this.opener = null;
      if (item && opener && Date.now() - opener.at < MENU_MS) this.keep({ ...opener.clicked, m: labelOf(item) });
    });
    this.stop.push(dialogs.register(BY_CLICK, (params) => this.repeat(params)));
  }

  private heard(event: Event, right: boolean): void {
    if (!byPerson(event) || !(event.target instanceof Element)) return;
    const el = event.target.closest(CONTROL);
    const name = el && this.frame.contains(el) && !el.closest(APART) ? controlName(el, this.frame) : null;
    this.last = null;
    this.opener = null;
    if (!name) return;
    const clicked: Clicked = right ? { c: name, r: 1 } : { c: name };
    this.opener = { at: Date.now(), clicked };
    if (!right) this.keep(clicked);
  }

  private keep(clicked: Clicked): void {
    this.last = { at: Date.now(), sent: changesSent(), clicked };
  }

  /** The session for a dialog that opens now without one of its own (null: no click opened it). */
  session(): DialogSession | null {
    if (this.again) {
      const clicked = this.again;
      this.again = null;
      return this.dialogs.session(BY_CLICK, clicked);
    }
    const last = this.last;
    this.last = null;
    if (!last || Date.now() - last.at > OPENS_MS || changesSent() !== last.sent) return null;
    return this.dialogs.session(BY_CLICK, last.clicked);
  }

  /** Another page's click, here: it opens the same dialog. */
  private async repeat(params: unknown): Promise<void> {
    const { c, r, m } = (params ?? {}) as Partial<Clicked>;
    if (typeof c !== "string") return;
    let el: HTMLElement | null = null;
    for (const end = Date.now() + FIND_MS; !(el = findControl(this.frame, c)) && Date.now() < end; ) await wait(120);
    if (!el || (el as HTMLButtonElement).disabled) return;
    const clicked: Clicked = { c, ...(r ? { r } : {}), ...(typeof m === "string" ? { m } : {}) };
    this.last = null;
    if (!m) this.again = clicked;
    withoutChanges(() => {
      if (!r) return el.click();
      const box = el.getBoundingClientRect();
      el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: box.left + Math.min(12, box.width / 2), clientY: box.top + box.height / 2 }));
    });
    if (m) {
      let item: HTMLElement | undefined;
      const find = (): HTMLElement | undefined => [...document.querySelectorAll<HTMLElement>(ITEM)].filter((one) => labelOf(one) === m && !this.frame.contains(one)).at(-1);
      for (const end = Date.now() + 800; !(item = find()) && Date.now() < end; ) await wait(20);
      if (!item) return;
      this.again = clicked;
      withoutChanges(() => item.click());
    }
    // It opens now or once it has loaded something; later it is no longer the same click's.
    for (const end = Date.now() + OPENS_MS; this.again === clicked && Date.now() < end; ) await wait(60);
    if (this.again === clicked) this.again = null;
  }

  dispose(): void {
    for (const stop of this.stop) stop();
    this.last = this.opener = this.again = null;
  }
}
