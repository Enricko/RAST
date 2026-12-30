// Dialogs an app opens without saying what they are about (most packages'):
// the click that opened one is what the account's other pages know it by, and
// the same click opens it there. (An app that names its dialogs has them back
// in any case, see `AppContext.dialog`.)
//
// Doing a click again must change nothing, and must ask about the same thing:
// - only a click that sent nothing to the server counts, until a moment after
//   its dialog opened;
// - the other page finds the control by its kind, its name and the row it is
//   in, waits until nobody works in that window, and the window can send no
//   change for a while (`WindowHold`);
// - a dialog that says something else there ("Delete X?") closes at once.

import { byPerson } from "../core/dom";
import { changesSent } from "../core/requests";
import { writes, type DialogSession } from "../core/ui";
import type { WindowDialogs } from "./window-dialogs";
import type { WindowHold } from "./window-hold";

/** The name these dialogs are kept by. */
export const BY_CLICK = "by-click";

/** A dialog belongs to the click this long before it. */
const OPENS_MS = 1_500;
/** What the click still sends after its dialog opened comes within this. */
const SETTLE_MS = 250;
/** A menu stays open this long before something in it is chosen. */
const MENU_MS = 30_000;
/** How long the control, and a quiet moment, are waited for on the other page. */
const FIND_MS = 12_000;
const MAX_LABEL = 160;
/** A long list is not read through for this. */
const MAX_CONTROLS = 5_000;

const ROW = 'tr, li, [role="row"], [role="listitem"], [role="option"], [role="treeitem"]';
const CONTROL = `button, a[href], summary, [role="button"], [role="gridcell"], [role="tab"], [role="link"], [role="menuitem"], ${ROW}`;
const ITEM = '[role="menuitem"], [role="menuitemradio"], [role="menuitemcheckbox"]';
const APART = '[data-sync="off"], [data-looks="own"], .xterm, .win-control';

/** A control as another page finds it: its kind, what it is called, the row it is in, and which of those so called. */
export type ControlName = [kind: string, label: string, row: string, index: number];

/** What was clicked: a control, and the entry of the menu it opened. */
interface Clicked {
  c: ControlName;
  /** What the dialog says. */
  d: string;
  m?: string;
  /** With the other button of the mouse. */
  r?: 1;
}

const plain = (text: string | null | undefined): string => (text ?? "").replace(/\s+/g, " ").trim().slice(0, MAX_LABEL);
const labelOf = (el: Element): string => plain(el.getAttribute("aria-label") || el.getAttribute("title") || el.textContent);
const kindOf = (el: Element): string => el.getAttribute("role") ?? el.localName;

/** What a row is about: its first words (the rest may be a size or a time that goes on). */
function rowLabel(row: Element): string {
  const own = row.getAttribute("aria-label");
  if (own) return plain(own);
  for (const part of row.children) {
    const words = plain(part.textContent);
    if (words) return words;
  }
  return plain(row.textContent);
}
const rowOf = (el: Element, scope: Element): string => {
  const row = el.matches(ROW) ? el : el.closest(ROW);
  return row && scope.contains(row) ? rowLabel(row) : "";
};
/** A row's own name is what it is about; its text may go on changing. */
const nameIn = (el: Element): string => (el.matches(ROW) ? rowLabel(el) : labelOf(el));

/** A control's name inside `scope` (null: it has none). */
export function controlName(el: Element, scope: Element): ControlName | null {
  const [kind, label, row] = [kindOf(el), nameIn(el), rowOf(el, scope)];
  let index = 0;
  const all = scope.querySelectorAll(CONTROL);
  if (all.length > MAX_CONTROLS) return null;
  for (const other of all) {
    if (other === el) return [kind, label, row, index];
    if (kindOf(other) === kind && nameIn(other) === label && rowOf(other, scope) === row) index += 1;
  }
  return null;
}

export function findControl(scope: Element, [kind, label, row, index]: ControlName): HTMLElement | null {
  const all = scope.querySelectorAll<HTMLElement>(CONTROL);
  if (all.length > MAX_CONTROLS) return null;
  let left = index;
  for (const el of all) if (kindOf(el) === kind && nameIn(el) === label && rowOf(el, scope) === row && left-- === 0) return el;
  return null;
}

/** What a dialog is about: its title, and what it asks or tells (not what is filled in there). */
function aboutOf(el: Element): string {
  const title = plain(el.querySelector(".modal-title, .win-title")?.textContent);
  const body = el.querySelector(".modal-body");
  const words = body && !body.querySelector("input, textarea, select, table, canvas, ul") ? plain(body.textContent) : "";
  return `${title}|${words}`;
}

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));
const isName = (value: unknown): value is ControlName => Array.isArray(value) && value.length === 4 && value.slice(0, 3).every((one) => typeof one === "string") && Number.isInteger(value[3]);

type Way = Omit<Clicked, "d">;

export class WindowClicks {
  private last: { at: number; sent: number; way: Way } | null = null;
  /** What opened the menu that is open. */
  private opener: { at: number; way: Way } | null = null;
  /** Set while another page's click is done again here. */
  private again: Clicked | null = null;
  private readonly stop: Array<() => void> = [];
  private disposed = false;

  /** `frame`: the whole window, with the dialogs over its content. */
  constructor(
    private readonly frame: HTMLElement,
    private readonly dialogs: WindowDialogs,
    private readonly hold: WindowHold,
  ) {
    const on = (target: EventTarget, type: string, hear: (event: Event) => void): void => {
      target.addEventListener(type, hear, true);
      this.stop.push(() => target.removeEventListener(type, hear, true));
    };
    on(frame, "click", (event) => this.heard(event, false));
    on(frame, "contextmenu", (event) => this.heard(event, true));
    // What a key opens is not the last click's. (Enter on a button is a click of its own, after this.)
    on(frame, "keydown", () => (this.last = null));
    // Menus are part of the desktop, not of the window.
    on(document, "click", (event) => {
      if (!byPerson(event) || !(event.target instanceof Element) || this.frame.contains(event.target)) return;
      const item = event.target.closest(ITEM);
      const opener = this.opener;
      this.opener = null;
      if (item && opener && Date.now() - opener.at < MENU_MS) this.keep({ ...opener.way, m: labelOf(item) });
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
    const way: Way = right ? { c: name, r: 1 } : { c: name };
    this.opener = { at: Date.now(), way };
    if (!right) this.keep(way);
  }

  private keep(way: Way): void {
    this.last = { at: Date.now(), sent: changesSent(), way };
  }

  /** The session for a dialog that opens now without one of its own (null: no click opened it). */
  session(): DialogSession | null {
    if (this.again) {
      const clicked = this.again;
      this.again = null;
      return this.mirrored(clicked);
    }
    const last = this.last;
    this.last = null;
    if (!last || Date.now() - last.at > OPENS_MS || changesSent() !== last.sent) return null;
    return this.shared(last.way, last.sent);
  }

  /** This page's dialog, told to the others once it is clear that its click changed nothing. */
  private shared(way: Way, sent: number): DialogSession {
    let session: DialogSession | null = null;
    let timer: number | undefined;
    const looks: Array<() => void> = [];
    return {
      host: this.frame,
      update: () => undefined,
      look: (name, source) => {
        let chose: (() => void) | undefined;
        const begin = (): void => void (chose = session?.look?.(name, source));
        if (session) begin();
        else looks.push(begin);
        return () => chose?.();
      },
      opened: (el, close) => {
        const about = aboutOf(el);
        timer = window.setTimeout(() => {
          if (this.disposed || !el.isConnected || changesSent() !== sent) return;
          session = this.dialogs.session(BY_CLICK, { ...way, d: about });
          session.opened(el, close);
          for (const begin of looks.splice(0)) begin();
        }, SETTLE_MS);
      },
      closed: () => {
        window.clearTimeout(timer);
        session?.closed();
      },
    };
  }

  /** Another page's dialog, here. */
  private mirrored(clicked: Clicked): DialogSession {
    const session = this.dialogs.session(BY_CLICK, clicked);
    let same = false;
    return {
      ...session,
      elsewhere: true,
      opened: (el, close) => {
        this.hold.ends();
        same = aboutOf(el) === clicked.d;
        if (same) session.opened(el, close);
        else close();
      },
      closed: () => {
        if (same) session.closed();
      },
    };
  }

  /** Another page's click, here: it opens the same dialog. */
  private async repeat(params: unknown): Promise<void> {
    const { c, d, m, r } = (params ?? {}) as Partial<Clicked>;
    if (!isName(c) || typeof d !== "string") return;
    const clicked: Clicked = { c, d, ...(typeof m === "string" ? { m } : {}), ...(r ? { r: 1 } : {}) };
    const writer = writes() ? (document.activeElement as HTMLElement) : null;
    let el: HTMLElement | null = null;
    for (const end = Date.now() + FIND_MS; ; await wait(150)) {
      if (this.disposed) return;
      el = this.hold.busy ? null : findControl(this.frame, c);
      if (el) break;
      if (Date.now() > end) return;
    }
    if ((el as HTMLButtonElement).disabled || el.closest(APART)) return;
    this.last = null;
    if (!clicked.m) this.again = clicked;
    this.hold.begin(OPENS_MS);
    if (r) {
      const box = el.getBoundingClientRect();
      el.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: box.left + Math.min(12, box.width / 2), clientY: box.top + box.height / 2 }));
    } else el.click();
    if (clicked.m) {
      const find = (): HTMLElement | undefined => [...document.querySelectorAll<HTMLElement>(ITEM)].filter((one) => labelOf(one) === clicked.m && !this.frame.contains(one)).at(-1);
      let item: HTMLElement | undefined;
      for (const end = Date.now() + 800; !(item = find()) && Date.now() < end; ) await wait(20);
      if (!item) return;
      this.again = clicked;
      this.hold.begin(OPENS_MS);
      item.click();
    }
    // It opens now or once it has loaded something; later it is no longer the same click's.
    for (const end = Date.now() + OPENS_MS; this.again === clicked && Date.now() < end; ) await wait(60);
    if (this.again === clicked) this.again = null;
    if (writer?.isConnected && !writes()) writer.focus({ preventScroll: true });
  }

  dispose(): void {
    this.disposed = true;
    for (const stop of this.stop) stop();
    this.last = this.opener = this.again = null;
  }
}
