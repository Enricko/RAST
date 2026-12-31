// An AI program of the account's workspace uses this desktop (`rast desktop`,
// src/cli/hand.rs): it opens and closes apps, reads what a window shows, and
// clicks and types in it. The person sees its pointer do so, by its name, on
// every screen of theirs, and can stop it.
//
// What it may not: answer the account's own questions, type a password, use a
// window that is a shell or another program's chat. What its clicks make this
// page send says so (`changedBy`), and the server asks the person about it as
// it does for a command.

import "../../styles/hand.css";
import "../../styles/together.css";
import type { AppDefinition } from "../../core/app";
import { CodedError } from "../../core/coded-error";
import { clientToStage, rectToStage } from "../../core/display";
import { h } from "../../core/dom";
import { changedBy } from "../../core/requests";
import type { WindowManager } from "../../core/wm";
import type { Pointer } from "../together/line";
import { SpotNames, type Box } from "../together/place";
import { Pointers } from "../together/pointers";
import { Numbers, SHUT, lookAt, plain } from "./look";
import { click, drag, fieldOf, hover, press, readKeys, scroll, spotOf, write, type Spot } from "./touch";

export interface HandHost {
  desktop: HTMLElement;
  windows: HTMLElement;
  wm: WindowManager;
  /** Every app the account may open. */
  apps(): AppDefinition[];
  openApp(id: string, params?: unknown): void;
  /** Windows have an id on this page, and a key all pages know them by. */
  idOf(key: string): string | null;
  keyOf(id: string): string | null;
  /** The window shows the server's own files or a container's settings. */
  guarded(id: string): boolean;
  /** Tell the account's other pages where the pointer is (null: it is gone). */
  tell(name: string, at: Pointer | null): void;
  /** The person stops it: nothing is allowed for a while any more. */
  stopped(): void;
}

export interface Hand {
  /** Do one thing for `name`; the answer has a `text`. */
  run(name: string, method: string, params: unknown): Promise<{ text: string }>;
  /** Something else asked of a window for it: what that changes is asked about, too. */
  during<T>(name: string, app: string, method: string, params: unknown, work: () => Promise<T>): Promise<T>;
  dispose(): void;
}

/** Windows that are a shell, another program's chat or somebody else's screen. */
const CLOSED = new Set(["terminal", "vscode", "rast-code", "assistant", "agent", "remote", "phpmyadmin", "live"]);

/** What a click sends belongs to it for this long, or until the person does something. */
const MARKED_MS = 15_000;
const SURE_MS = 1_500;
/** Nobody takes the keyboard from somebody who types: this long after the last key. */
const REST_MS = 1_200;
const REST_MOST_MS = 8_000;
/** The pointer is on its way. */
const ARRIVE_MS = 420;
/** The page shows what the click did. */
const QUIET_MS = 180;
const SETTLE_MS = 2_500;
const OPEN_MS = 10_000;
/** The pointer and the bar go away after this. */
const LINGER_MS = 45_000;
/** After "Stop" nothing more is done for this long. */
const STOPPED_MS = 30_000;
const ME = 1;

const wait = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));
/** What comes up over a window or the desktop. (A window itself is a dialog to a screen reader.) */
const POPUP = '[role="menu"], .modal-backdrop, .menu-panel, .dialog-window, [role="dialog"]:not(.window), [role="alertdialog"]:not(.window)';

interface Asked {
  window?: unknown;
  app?: unknown;
  path?: unknown;
  url?: unknown;
  how?: unknown;
  find?: unknown;
  on?: unknown;
  text?: unknown;
  add?: unknown;
  enter?: unknown;
  double?: unknown;
  right?: unknown;
  keys?: unknown;
  way?: unknown;
  from?: unknown;
  to?: unknown;
  guarded?: unknown;
  named?: unknown;
}

export function startHand(host: HandHost): Hand {
  const { wm } = host;
  const layer = h("div", { class: "together-layer hand-layer", ariaHidden: true });
  host.desktop.append(layer);
  const box = (el: Element): Box => rectToStage(el.getBoundingClientRect());
  const rootOf = (key: string | null): Element | null => {
    if (key === null) return host.desktop;
    const id = host.idOf(key);
    const el = id ? wm.element(id) : null;
    return el && !el.classList.contains("is-minimized") ? el : null;
  };
  const keyAt = (el: Element): string | null => {
    const id = wm.windowOf(el);
    return id ? host.keyOf(id) : null;
  };
  const pointers = new Pointers({ layer, root: rootOf, box, windowOf: keyAt, field: () => null, carries: () => false }, 95);
  const names = new SpotNames(box);
  const numbers = new Numbers();
  const windowNumbers = new Map<string, number>();
  const cleanup: Array<() => void> = [];

  let who = "";
  let deed = "";
  let actedAt = 0;
  let markedUntil = 0;
  let typedAt = 0;
  let stoppedAt = 0;
  let sending = 0;
  let linger: number | undefined;
  /** What the hand touched last: keys go there. */
  let target: Element | null = null;
  let turn: Promise<unknown> = Promise.resolve();

  // -------------------------------------------------- what its clicks change

  cleanup.push(
    changedBy({
      by: () => (Date.now() < markedUntil ? encodeURIComponent(deed.slice(0, 200)) : null),
      sent: (answer) => {
        sending += 1;
        const over = (): void => void (sending -= 1);
        answer.then(over, over);
      },
    }),
  );
  const mark = (what: string): void => {
    deed = what;
    actedAt = Date.now();
    markedUntil = actedAt + MARKED_MS;
  };

  // --------------------------------------------------- the person comes first

  const theirs = (event: Event): void => {
    if (!event.isTrusted) return;
    if (event.type === "keydown") typedAt = Date.now();
    if (event.target instanceof Element && event.target.closest(".cli-asks, .hand-bar")) return;
    // What follows is the person's own again.
    markedUntil = Math.min(markedUntil, actedAt + SURE_MS);
  };
  const watched = new WeakSet<Document>();
  /** Keys in frames count, too (a chat in VS Code), as deep as this page sees into them. */
  const watch = (doc: Document, deep = 0): void => {
    if (!watched.has(doc)) {
      watched.add(doc);
      for (const type of ["pointerdown", "keydown"]) {
        doc.addEventListener(type, theirs, { capture: true, passive: true });
        cleanup.push(() => doc.removeEventListener(type, theirs, true));
      }
    }
    if (deep > 4) return;
    for (const frame of doc.querySelectorAll("iframe")) {
      try {
        if (frame.contentDocument) watch(frame.contentDocument, deep + 1);
      } catch {
        // Another origin.
      }
    }
  };
  const rest = async (): Promise<void> => {
    watch(document);
    const begun = Date.now();
    while (Date.now() - typedAt < REST_MS && Date.now() - begun < REST_MOST_MS) await wait(100);
  };
  const go = (): void => {
    if (Date.now() - stoppedAt < STOPPED_MS) throw new CodedError("stopped", "the person pressed Stop on their desktop; ask them before you go on");
  };

  // ------------------------------------------------------ pointer and its bar

  const label = h("span", { class: "hand-bar-text" });
  const stop = h("button", { class: "btn btn-sm", type: "button" }, "Stop");
  stop.addEventListener("click", (event) => {
    if (!event.isTrusted) return;
    stoppedAt = Date.now();
    markedUntil = 0;
    hide();
    host.stopped();
  });
  stop.addEventListener("mousedown", (event) => event.preventDefault());
  const bar = h("div", { class: "hand-bar", role: "status", hidden: true }, h("span", { class: "hand-bar-dot" }), label, stop);
  host.desktop.append(bar);

  function hide(): void {
    window.clearTimeout(linger);
    bar.hidden = true;
    pointers.gone(ME);
    host.tell(who, null);
  }
  const present = (name: string): void => {
    who = name;
    pointers.show(ME, name, "ai");
    label.textContent = `${name} is using your desktop`;
    bar.hidden = false;
    window.clearTimeout(linger);
    linger = window.setTimeout(hide, LINGER_MS);
  };
  const point = (el: Element, spot: Spot, down = false): void => {
    const id = wm.windowOf(el);
    const key = id ? host.keyOf(id) : null;
    const root = (id && key ? wm.element(id) : null) ?? host.desktop;
    const at = names.say(id && key ? key : null, root, root.contains(el) ? el : root, clientToStage(spot.x, spot.y));
    if (down) at.d = true;
    pointers.at(ME, at);
    host.tell(who, at);
  };
  const reach = async (el: Element): Promise<{ spot: Spot; hit: Element }> => {
    el.scrollIntoView({ block: "nearest", inline: "nearest" });
    await wait(30);
    let found = spotOf(el);
    point(el, found.spot);
    await wait(document.visibilityState === "visible" ? ARRIVE_MS : 0);
    go();
    found = spotOf(el);
    const over = found.over?.closest(POPUP);
    if (over && !over.contains(el)) throw new Error("a dialog or a menu is open over it: look again");
    return found;
  };
  const touch = (el: Element, spot: Spot): void => {
    point(el, spot, true);
    window.setTimeout(() => el.isConnected && point(el, spot), 140);
  };

  // ------------------------------------------------------------------ windows

  const appOf = (id: string): AppDefinition | undefined => host.apps().find((app) => app.id === id);
  const numberOf = (id: string): string => {
    if (!windowNumbers.has(id)) windowNumbers.set(id, Math.max(0, ...windowNumbers.values()) + 1);
    return `w${windowNumbers.get(id)}`;
  };
  const infoOf = (id: string): string => {
    const info = wm.list().find((one) => one.id === id);
    if (!info) return "the desktop";
    const name = appOf(info.appId)?.name ?? info.appId;
    return `${numberOf(id)} ${info.appId} — ${plain(info.title) || name}`;
  };
  const findWindow = (written: unknown): string => {
    const wanted = String(written ?? "").trim().toLowerCase();
    const all = wm.list();
    const byNumber = all.find((one) => numberOf(one.id) === wanted);
    if (byNumber) return byNumber.id;
    const order = wm.stackOrder().reverse();
    const app = appNamed(wanted);
    const id = app && order.find((one) => all.find((info) => info.id === one)?.appId === app.id);
    if (id) return id;
    throw new Error(`there is no window \`${wanted}\`; \`rast desktop\` lists them`);
  };
  const appNamed = (written: string): AppDefinition | undefined => {
    const wanted = written.toLowerCase();
    const same = (name: string): boolean => name.toLowerCase().replace(/[\s-]+/g, "") === wanted.replace(/[\s-]+/g, "");
    const apps = host.apps();
    return apps.find((app) => app.id === wanted) ?? apps.find((app) => same(app.name));
  };
  /** The window in front that is no shell and no chat. */
  const frontWindow = (): string | null => {
    const all = new Map(wm.list().map((info) => [info.id, info]));
    return wm.stackOrder().reverse().find((id) => { const info = all.get(id); return info && !info.minimized && !CLOSED.has(info.appId); }) ?? null;
  };
  const mayUse = (el: Element, asked: Asked): void => {
    if (el.closest(SHUT)) throw new CodedError("closed", "this is the person's own to use");
    const id = wm.windowOf(el);
    if (id) mayOpen(id, asked);
  };
  const mayOpen = (id: string, asked: Asked): void => {
    const info = wm.list().find((one) => one.id === id);
    if (info && CLOSED.has(info.appId)) throw new CodedError("closed", `${appOf(info.appId)?.name ?? info.appId} is closed to \`rast desktop\`: a shell, or another program's chat`);
    if (asked.guarded !== true && host.guarded(id)) throw new CodedError("guarded", "this window is asked about each time");
  };

  /** Until the page rests after something was done. */
  const settle = async (): Promise<void> => {
    let changed = Date.now();
    const seen = new MutationObserver((all) => {
      if (all.some((one) => !(one.target instanceof Element) || !one.target.closest(".together-layer, .hand-bar"))) changed = Date.now();
    });
    seen.observe(host.desktop, { subtree: true, childList: true, characterData: true, attributes: true, attributeFilter: ["class", "hidden", "aria-expanded", "aria-selected"] });
    const begun = Date.now();
    while (Date.now() - begun < SETTLE_MS && (Date.now() - changed < QUIET_MS || sending > 0)) await wait(40);
    seen.disconnect();
  };
  const popups = (): Element[] =>
    [...document.querySelectorAll(POPUP)].filter((el) => !el.matches(".is-closing, .closing") && !el.closest(SHUT) && !el.parentElement?.closest(POPUP) && (el.checkVisibility?.() ?? true));
  /** What was done, and what came up because of it. */
  const after = async (what: string, before: Element[], asked: Asked): Promise<{ text: string }> => {
    const front = frontWindow();
    await settle();
    let text = `${what}\n`;
    if (sending > 0) text += "it goes on, or waits for the person's word on their desktop\n";
    const now = frontWindow();
    if (now && now !== front) text += `in front now: ${infoOf(now)}\n`;
    const opened = popups().filter((el) => !before.includes(el)).pop();
    if (opened) {
      const id = wm.windowOf(opened);
      const shut = id !== null && (CLOSED.has(wm.list().find((one) => one.id === id)?.appId ?? "") || (asked.guarded !== true && host.guarded(id)));
      if (!shut) text += `${opened.matches('[role="menu"]') ? "a menu" : "a dialog"} opened:\n${lookAt(opened, numbers, "", 2_500)}`;
    }
    return { text };
  };

  const thing = (n: unknown, asked: Asked): { el: Element; called: string } => {
    const found = typeof n === "number" ? numbers.find(n) : null;
    if (!found) throw new Error(`${String(n)} is gone or was never there: look again`);
    mayUse(found.el, asked);
    const id = wm.windowOf(found.el);
    const info = id ? wm.list().find((one) => one.id === id) : undefined;
    const where = info ? ` in ${appOf(info.appId)?.name ?? info.appId}` : "";
    if (id && info && (info.minimized || wm.focusedWindowId() !== id)) wm.activate(id);
    return { el: found.el, called: `${found.kind} “${plain(found.name, 60)}”${where}` };
  };

  // -------------------------------------------------------------- what it does

  const does: Record<string, (asked: Asked) => Promise<{ text: string }> | { text: string }> = {
    "hand.windows": () => {
      const all = wm.list();
      const front = wm.focusedWindowId();
      const lines = wm.stackOrder().reverse().map((id) => {
        const info = all.find((one) => one.id === id);
        const is = [id === front ? "in front" : "", info?.minimized ? "hidden" : ""].filter(Boolean).join(", ");
        return `${infoOf(id)}${is ? ` (${is})` : ""}`;
      });
      return { text: lines.length ? lines.join("\n") : "no window is open; `rast desktop apps` lists what can be opened" };
    },
    "hand.apps": () => ({ text: host.apps().map((app) => `${app.id}\t${app.name}`).join("\n") }),
    "hand.open": async (asked) => {
      const app = appNamed(String(asked.app ?? ""));
      if (!app) throw new Error(`there is no app \`${String(asked.app)}\`; \`rast desktop apps\` lists them`);
      await rest();
      go();
      const before = new Set(wm.list().map((one) => one.id));
      mark(`open ${app.name}`);
      const params = typeof asked.path === "string" ? { path: asked.path } : typeof asked.url === "string" ? { url: asked.url } : undefined;
      host.openApp(app.id, params);
      const until = Date.now() + OPEN_MS;
      let id: string | undefined;
      const theApp = (): string | undefined => {
        const mine = wm.list().filter((one) => one.appId === app.id);
        return (mine.find((one) => !before.has(one.id)) ?? mine.find((one) => one.focused) ?? mine[0])?.id;
      };
      while (!(id = theApp()) && Date.now() < until) await wait(60);
      if (!id) throw new Error(`${app.name} did not open; the desktop may say why`);
      await settle();
      const el = wm.element(id);
      const title = el?.querySelector(".win-title") ?? el;
      if (title) {
        const spot = spotOf(title).spot;
        point(title, spot);
      }
      return { text: `${infoOf(id)} is open` };
    },
    "hand.arrange": async (asked) => {
      const id = findWindow(asked.window);
      await rest();
      go();
      if (asked.how === "hide") wm.minimize(id);
      else {
        wm.activate(id);
        if (asked.how === "full" && !wm.list().find((one) => one.id === id)?.maximized) wm.toggleMaximize(id);
        if (asked.how === "left" || asked.how === "right") wm.snapTo(id, { x: asked.how === "left" ? 0 : 0.5, y: 0, w: 0.5, h: 1 }, { assist: false });
      }
      return { text: `done: ${infoOf(id)}` };
    },
    "hand.close": async (asked) => {
      const id = findWindow(asked.window);
      const name = infoOf(id);
      await rest();
      go();
      const cross = wm.element(id)?.querySelector(".win-control.close, .win-close, [aria-label^='Close']");
      if (cross) {
        const { spot } = await reach(cross);
        touch(cross, spot);
      }
      mark(`close ${name}`);
      const before = popups();
      wm.close(id);
      return after(`closed ${name}`, before, asked);
    },
    "hand.look": async (asked) => {
      const find = typeof asked.find === "string" ? asked.find : "";
      if (asked.window === "desktop") {
        const parts = [...host.desktop.children].filter((el) => el !== host.windows && !el.contains(host.windows) && !el.matches(`${SHUT}, .together-layer`));
        return { text: parts.map((el) => lookAt(el, numbers, find, 3_000)).filter((text) => !/^(it shows|nothing here)/.test(text)).join("") || "the desktop is empty" };
      }
      const id = asked.window === undefined || asked.window === null ? frontWindow() : findWindow(asked.window);
      const menu = popups().filter((el) => !wm.windowOf(el)).pop();
      let text = menu ? `over it, a menu or dialog:\n${lookAt(menu, numbers, find, 2_500)}\n` : "";
      if (!id) return { text: text || "no window that can be looked into is open" };
      mayOpen(id, asked);
      const el = wm.element(id);
      if (!el || el.classList.contains("is-minimized")) throw new Error(`that window is hidden; \`rast desktop front ${numberOf(id)}\` shows it`);
      await settle();
      const body = el.querySelector(":scope > .win-body") ?? el;
      text += `${infoOf(id)}\n${lookAt(body, numbers, find)}`;
      // Dialogs of a window lie beside its content.
      if (body.querySelector('iframe[src*="/api/appweb/"]')) {
        const app = wm.list().find((one) => one.id === id)?.appId ?? "";
        text += `its own commands: rast window ${app} ui.inspect, ui.click '{"x":…,"y":…}', …\n`;
      }
      for (const dialog of el.querySelectorAll(":scope > .modal-backdrop")) text += `a dialog is open over it:\n${lookAt(dialog, numbers, find, 2_500)}`;
      return { text };
    },
    "hand.click": async (asked) => {
      await rest();
      go();
      const { el, called } = thing(asked.on, asked);
      if ((el as HTMLButtonElement).disabled === true || el.getAttribute("aria-disabled") === "true") throw new Error(`${called} cannot be used now`);
      const { spot, hit } = await reach(el);
      const before = popups();
      const buttons = { double: asked.double === true, right: asked.right === true };
      const what = `${buttons.double ? "double-click" : buttons.right ? "right-click" : "click"} ${called}`;
      mark(what);
      target = el;
      touch(el, spot);
      click(hit, spot, buttons);
      return after(what, before, asked);
    },
    "hand.type": async (asked) => {
      await rest();
      go();
      const { el, called } = thing(asked.on, asked);
      const field = fieldOf(el);
      if (!field) throw new Error(`${called} is nothing to type in`);
      if (field instanceof HTMLInputElement && field.type === "password") throw new CodedError("closed", "only the person types a password; ask them to");
      const { spot } = await reach(field);
      const before = popups();
      const what = `type in ${called}`;
      mark(what);
      target = field;
      touch(field, spot);
      hover(field, spot);
      await write(field, String(asked.text ?? ""), asked.add === true);
      if (asked.enter === true) press(field, readKeys("Enter"), root(field));
      return after(what, before, asked);
    },
    "hand.key": async (asked) => {
      const keys = readKeys(String(asked.keys ?? ""));
      await rest();
      go();
      const front = frontWindow();
      const active = document.activeElement;
      const inFront = front ? wm.element(front) : null;
      const open = popups().pop();
      const on = open && !open.contains(target) ? (open.contains(active) ? (active as Element) : open) : target?.isConnected ? target : active && inFront?.contains(active) && active.localName !== "iframe" ? active : inFront;
      if (!on) throw new Error("no window is open that takes keys");
      mayUse(on, asked);
      if (on instanceof HTMLInputElement && on.type === "password") throw new CodedError("closed", "only the person types a password");
      const before = popups();
      const what = `press ${String(asked.keys)}`;
      mark(what);
      press(on, keys, root(on));
      if (keys.key === "Tab" && document.activeElement) target = document.activeElement;
      return after(what, before, asked);
    },
    "hand.scroll": async (asked) => {
      const number = /^\d+$/.test(String(asked.on)) ? Number(asked.on) : null;
      const el = number === null ? wm.element(findWindow(asked.on)) : thing(number, asked).el;
      if (!el) throw new Error("there is no such window");
      mayUse(el, asked);
      point(el, spotOf(el).spot);
      const text = scroll(el, String(asked.way));
      await settle();
      return { text };
    },
    "hand.drag": async (asked) => {
      await rest();
      go();
      const from = thing(asked.from, asked);
      const to = thing(asked.to, asked);
      const end = spotOf(to.el);
      const start = await reach(from.el);
      const before = popups();
      const what = `drag ${from.called} to ${to.called}`;
      mark(what);
      await drag(start.hit, start.spot, end.hit, end.spot, (spot) => point(document.elementFromPoint(spot.x, spot.y) ?? to.el, spot, true));
      point(to.el, end.spot);
      return after(what, before, asked);
    },
  };
  const root = (el: Element): Element => el.closest(POPUP) ?? wm.element(wm.windowOf(el) ?? "") ?? host.desktop;

  // The person's own scrolling and other windows move what the pointer is at.
  const moved = (): void => pointers.kick();
  document.addEventListener("scroll", moved, { capture: true, passive: true });
  cleanup.push(() => document.removeEventListener("scroll", moved, true));

  return {
    run(name, method, params) {
      const asked = (params && typeof params === "object" ? params : {}) as Asked;
      const work = async (): Promise<{ text: string }> => {
        // Another page is on a screen: the person looks there.
        if (asked.named === true && document.visibilityState === "hidden") throw new CodedError("hidden", "this page is not on a screen");
        go();
        const doing = does[method];
        if (!doing) throw new Error("this desktop is older than the command; reload the page");
        if (method !== "hand.windows" && method !== "hand.apps") present(name);
        return doing(asked);
      };
      // One after the other: there is one pointer.
      const mine = turn.then(work, work);
      turn = mine.catch(() => undefined);
      return mine;
    },
    async during(name, app, method, params, work) {
      go();
      present(name);
      // Where it points in the app's own page (`ui.click {x, y}`).
      const { x, y } = (params ?? {}) as { x?: unknown; y?: unknown };
      const id = wm.stackOrder().reverse().find((one) => wm.list().find((info) => info.id === one)?.appId === app);
      const page = id ? wm.element(id)?.querySelector("iframe") : null;
      if (page && method.startsWith("ui.") && typeof x === "number" && typeof y === "number") {
        const at = page.getBoundingClientRect();
        const [wide, high] = [at.width / (page.clientWidth || 1), at.height / (page.clientHeight || 1)];
        const spot = { x: at.left + x * wide, y: at.top + y * high };
        point(page, spot);
        await wait(ARRIVE_MS);
        if (/click|drag/.test(method)) touch(page, spot);
      } else if (id) {
        const title = wm.element(id)?.querySelector(".win-title");
        if (title) point(title, spotOf(title).spot);
      }
      mark(`${method} in ${appOf(app)?.name ?? app}`);
      try {
        return await work();
      } finally {
        actedAt = Date.now();
        markedUntil = Math.max(markedUntil, actedAt + SURE_MS);
      }
    },
    dispose() {
      window.clearTimeout(linger);
      for (const undo of cleanup.splice(0)) undo();
      pointers.dispose();
      layer.remove();
      bar.remove();
    },
  };
}

