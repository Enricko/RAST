// Several people, or one person's devices, on one desktop at the same time.
//
// While another page of the account is open, the two are connected
// (line.ts): a window moves on every screen while it is dragged, words show
// up as they are typed, and everybody sees the others' pointers, the window
// each one works in, and who they are. The desktop itself (which windows are
// open, and where) is kept by the session saver, which sends its changes
// over the same line. A page that is alone has no connection at all.

import "../../styles/together.css";
import type { TextOrigin } from "../../core/app";
import { onDisplayChange, rectToStage, stageSize } from "../../core/display";
import { showsWindows } from "../../core/display-math";
import { h } from "../../core/dom";
import type { ToastCenter } from "../../core/toast";
import type { WindowFrame, WindowManager, WindowRect } from "../../core/wm";
import { PAGE_ID } from "../../core/page-id";
import type { SessionSaver } from "../window-session";
import type { ViewTracker } from "../window-view";
import { Hand } from "./hand";
import { Keyboard } from "./keyboard";
import { Line, type Heard, type Pointer, type Who } from "./line";
export { learnDevice } from "./device";
import { deviceName } from "./device";
import { buildPeoplePanel, labelsOf, showCircles, type PeoplePanel } from "./people";
import { glide, type Box } from "./place";
import { Pointers } from "./pointers";
import { SharedTexts, textKey } from "./texts";

export interface TogetherHost {
  csrf(): string;
  saver: SessionSaver;
  desktop: HTMLElement;
  windows: HTMLElement;
  /** Where the circles go in the taskbar. */
  tray: HTMLElement;
  wm: WindowManager;
  toast: ToastCenter;
  /** Windows have an id on this page, and a key all pages know them by. */
  idOf(key: string): string | null;
  keyOf(id: string): string | null;
  view(key: string): ViewTracker | null;
  title(key: string): string | null;
  /** A window as it is while somebody moves it; the session keeps where it was. */
  showFrame(id: string, frame: WindowFrame): void;
  /** Back to where the session has it. */
  putBack(id: string): void;
  /** Bring the window forward that somebody this page follows works in. */
  lead(key: string): void;
  openPanel(build: () => { el: HTMLElement; dispose(): void }, anchor: HTMLElement): void;
  closePanel(): void;
  /** The windows as the taskbar has them, and as another screen's has them. */
  bar(): string[];
  showBar(keys: string[]): void;
  /** Lay this desktop out as on a screen of this size. */
  showScreen(size: { width: number; height: number }): void;
  /** Whether others are on this desktop changed. */
  live(on: boolean): void;
}

/** What an app says about a text it keeps itself: it is on this page, was saved, read anew, given up, goes on under another name, or is gone from here. */
export type SharedTextNews = "shared" | "settled" | "fresh" | "dropped" | "moved" | "ended";

export interface Together {
  /** Another page of the account is open. */
  meet(): void;
  /** Somebody looks at this desktop on another screen now. */
  beside(): boolean;
  /** This page follows somebody. */
  following(): boolean;
  /** The window the followed one works in (null: none). */
  leadKey(): string | null;
  /** Whose change is being shown. */
  speaker(): string;
  /** A window is dragged or resized here. */
  grab(key: string): void;
  frame(key: string, frame: WindowFrame): void;
  release(key: string): void;
  /** The windows changed: another one in front, one that moved. */
  changed(): void;
  /** The page in a frame took the focus: whether its window comes forward. */
  took(frame: HTMLIFrameElement): boolean;
  closed(key: string): void;
  /** An AI program uses this page: where its pointer is (null: gone). */
  hand(name: string, at: Pointer | null): void;
  typed(key: string, field: string, before: string): void;
  entered(key: string, field: string | null): void;
  /** Somebody writes in a window's page here, which the desktop does not see into, or stopped. */
  writing(key: string, on: boolean): void;
  composed(key: string, field: string): void;
  text(what: SharedTextNews, key: string, field: string): void;
  /** An app saves such a text; to call once that is over. */
  saving(key: string, field: string): () => void;
  shares(key: string, field: string): boolean;
  /** What an app's text has of the others' words. */
  origin(key: string, field: string): TextOrigin | null;
  /** The server has all that was typed in an app's text, or a moment passed. */
  sent(key: string, field: string): Promise<void>;
  live(): boolean;
  dispose(): void;
}

/** A page alone, or in a tab behind others, hangs up after this. */
const ALONE_MS = 25_000;
/** Places of a window on its way, told in a second. */
const FRAME_MS = 33;
const SAID_MS = 8_000;
/** How often a page looks whether an app emptied a field that others have, too. */
const LOOK_MS = 250;
/** What was typed is at the server within this long, or the line is slow. */
const SENT_MS = 1_500;

/** The pointer of an AI program at somebody's page is known by this and their number. */
const HANDS = 1_000_000_000;

/** The whole page of a window, as the field somebody types in (no field is called so). */
const PAGE_FIELD = "page";

const NAME = "rast.desktop.name";
const COLOR = "rast.desktop.color";
const POINTERS = "rast.desktop.pointers";
const MET = "rast.desktop.met";

function kept(key: string): string | null {
  try {
    return window.localStorage.getItem(key);
  } catch {
    return null;
  }
}

function keep(key: string, value: string): void {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    /* private mode: for this page only */
  }
}

/** A window on its way, as somebody else moves it. */
interface Way {
  p: number;
  x: number;
  y: number;
  to: WindowRect;
}

export function startTogether(host: TogetherHost): Together {
  const { wm, saver } = host;
  const people = new Map<number, Who>();
  const held = new Map<string, number>();
  const ways = new Map<string, Way>();
  const said = new Map<number, { text: string; until: number }>();
  let you = 0;
  let speaking = 0;
  let followed: number | null = null;
  let typingIn: string | null = null;
  let toldFocus: string | null | undefined;
  let toldField: string | null = null;
  let panel: PeoplePanel | null = null;
  /** Puts the first-time note away. */
  let putNoteAway: (() => void) | null = null;
  let aloneTimer: number | undefined;
  let looking: number | undefined;
  let hiddenTimer: number | undefined;
  /** Another page was there when this one was last looked at. */
  let wanted = false;
  let disposed = false;

  const layer = h("div", { class: "together-layer" });
  layer.setAttribute("aria-hidden", "true");
  layer.hidden = kept(POINTERS) === "off";
  const frame = h("div", { class: "together-follow", hidden: true }, h("span", { class: "together-follow-name" }));
  const stop = h("button", { class: "together-follow-stop", type: "button", onClick: () => follow(null) }, "Stop");
  frame.append(stop);
  host.desktop.append(layer, frame);
  const button = h("button", {
    class: "tray-button together-button",
    type: "button",
    ariaExpanded: false,
    dataset: { panelTrigger: "together" },
    onClick: () => openPanel(),
  });
  button.hidden = true;
  host.tray.prepend(button);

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
  const others = (): Who[] => [...people.values()].filter((who) => who.p !== you);
  const beside = (): boolean => line.connected && others().some((who) => who.visible);
  const labelOf = (p: number): string => labelsOf(others()).get(p) ?? "Somebody";

  const sizeHere = (): [number, number] => {
    const { width, height } = stageSize();
    return [Math.round(width), Math.round(height)];
  };

  const line = new Line({
    start: () => ({
      csrf: host.csrf(),
      page: PAGE_ID,
      version: saver.version,
      name: kept(NAME) ?? "",
      device: deviceName(),
      color: Number(kept(COLOR) ?? -1) >= 0 ? Number(kept(COLOR)) : null,
      visible: document.visibilityState === "visible",
      size: sizeHere(),
    }),
    heard,
    lost,
  });
  const say = (word: Record<string, unknown>): void => line.say(word);

  const pointers = new Pointers({
    layer,
    root: rootOf,
    box,
    windowOf: keyAt,
    field: (key, field) => host.view(key)?.field(field) ?? null,
    carries: (p, key) => held.get(key) === p,
  });
  const hand = new Hand({
    windows: host.windows,
    rootOf: (el) => {
      const id = wm.windowOf(el);
      const key = id ? host.keyOf(id) : null;
      const root = id && key ? wm.element(id) : null;
      return root ? { key, root } : { key: null, root: host.desktop };
    },
    box,
    tell: (at) => (at ? line.murmur({ t: "at", at }) : say({ t: "off" })),
    used: (el) => {
      const key = keyAt(el);
      if (key) host.view(key)?.used();
    },
    pressed: (frame) => keyboard.pressed(frame),
    took: (frame) => void keyboard.took(frame),
  });
  const keyboard = new Keyboard({
    windows: host.windows,
    *contents() {
      for (const { id } of wm.list()) {
        const content = wm.element(id)?.querySelector<HTMLElement>(":scope > .win-body");
        if (content) yield [id, content] as const;
      }
    },
    front: () => wm.focusedWindowId(),
  });
  const texts = new SharedTexts(
    PAGE_ID,
    {
      read: (key, field) => host.view(key)?.read(field) ?? null,
      write: (key, field, splice) => {
        const view = host.view(key);
        if (!view) return;
        if (view.source(field)) {
          view.type(field, splice.at, splice.del, splice.ins);
          return;
        }
        // Words typed here and not saved yet go with the next save, all of
        // them; otherwise the one who typed saves them.
        const own = view.typedIn(field) && saver.saved(key, field) !== view.read(field);
        view.type(field, splice.at, splice.del, splice.ins);
        const now = view.read(field);
        if (!own && now !== null) saver.adopt(key, field, now);
      },
      composing: (key, field) => host.view(key)?.composing(field) ?? false,
      source: (key, field) => host.view(key)?.source(field) ?? null,
      emptied: (key, field) => host.view(key)?.emptied(field) ?? false,
      *sources() {
        for (const { id } of wm.list()) {
          const key = host.keyOf(id);
          for (const field of (key && host.view(key)?.sources()) || []) yield [key as string, field] as const;
        }
      },
    },
    line,
  );

  // ------------------------------------------------------------- the words

  function heard(word: Heard): void {
    switch (word.t) {
      case "hello":
        arrived(word);
        return;
      case "who":
        people.set(word.who.p, word.who);
        peopleChanged();
        if (word.who.p === followed) lead();
        return;
      case "gone":
        people.delete(word.p);
        said.delete(word.p);
        pointers.gone(word.p);
        pointers.gone(HANDS + word.p);
        writes(word.p, null);
        for (const [key, p] of held) if (p === word.p) letGo(key);
        if (followed === word.p) follow(null);
        peopleChanged();
        return;
      case "at":
        pointers.at(word.p, word.at);
        return;
      case "off":
        pointers.off(word.p);
        return;
      case "hand":
        // An AI program at that page.
        if (word.at) {
          pointers.show(HANDS + word.p, word.name, "ai");
          pointers.at(HANDS + word.p, word.at);
        } else pointers.gone(HANDS + word.p);
        return;
      case "in": {
        const slash = word.k?.indexOf("/") ?? -1;
        const at = word.k && slash > 0 ? { window: word.k.slice(0, slash), field: word.k.slice(slash + 1) } : null;
        const page = at?.field === PAGE_FIELD;
        writes(word.p, page ? at.window : null);
        pointers.typing(word.p, page ? null : at);
        return;
      }
      case "say":
        said.set(word.p, { text: word.text, until: Date.now() + SAID_MS });
        // Their pointer may be elsewhere: the words are said all the same.
        if (layer.hidden || !pointers.say(word.p, word.text)) {
          host.toast.info(word.text, { title: labelOf(word.p), forcePopup: true, timeoutMs: SAID_MS });
        }
        panel?.refresh();
        return;
      case "grab":
        hold(word.w, word.p);
        return;
      case "held": {
        // Somebody was first: the window goes back, and with them.
        hold(word.w, word.p);
        const id = host.idOf(word.w);
        if (id) host.putBack(id);
        return;
      }
      case "drop":
        letGo(word.w);
        return;
      case "move":
        onItsWay(word);
        return;
      case "set":
        speaking = word.p ?? [...people.values()].find((who) => who.page === word.page)?.p ?? 0;
        saver.heard(word.b, word.v, word.changes, word.page ?? null);
        speaking = 0;
        pointers.kick();
        return;
      case "ok":
        saver.took(word.id, word.b, word.v);
        return;
      case "no":
        saver.refused(word.id, word.v, word.session);
        return;
      case "all":
        saver.whole(word.v, word.session);
        pointers.kick();
        return;
      case "text":
        texts.heard(word);
        pointers.kick();
        return;
      case "typed":
        texts.taken(word);
        return;
      case "whole":
        texts.whole(word);
        return;
      case "saved":
        texts.saved(word);
        return;
      case "forget":
        texts.forgotten(word.k, word.p === you);
        return;
    }
  }

  function arrived(word: Extract<Heard, { t: "hello" }>): void {
    you = word.you;
    people.clear();
    for (const who of word.people) people.set(who.p, who);
    const me = people.get(you);
    if (me) keep(COLOR, String(me.color));
    saver.connect({
      set: (id, changes) => say({ t: "set", id, changes }),
      all: () => say({ t: "all" }),
    });
    saver.hello(word.v, word.session);
    texts.connected();
    for (const [key, p] of word.held) if (p !== you) hold(key, p);
    toldFocus = undefined;
    toldField = null;
    toldBar = "";
    peopleChanged();
    tellBar();
  }

  /** The line is gone: this page goes on by itself, and saves as a page alone does. */
  function lost(): void {
    people.clear();
    said.clear();
    pointers.clear();
    for (const p of [...writers.keys()]) writes(p, null);
    for (const key of [...held.keys()]) letGo(key);
    follow(null);
    saver.connect(null);
    peopleChanged();
  }

  // ----------------------------------------------------------- the people

  /**
   * A visitor's page shows the desktop as the account's own screen has it:
   * in its size, and with its taskbar. While that screen is away it stays so.
   */
  let screen = 0;
  let shownScreen = "";
  let shownBar = "";
  function asTheirs(): void {
    if (!people.get(you)?.visit) return;
    const shows = (who: Who | undefined): boolean => Boolean(who && !who.visit && who.size && showsWindows({ width: who.size[0], height: who.size[1] }));
    const theirs = (followed === null ? undefined : [people.get(followed)].find(shows)) ?? [people.get(screen)].find(shows)
      ?? others().filter(shows).sort((a, b) => Number(b.visible) - Number(a.visible) || a.p - b.p)[0];
    if (!theirs?.size) return;
    screen = theirs.p;
    const [width, height] = theirs.size;
    if (shownScreen !== `${width},${height}`) {
      shownScreen = `${width},${height}`;
      host.showScreen({ width, height });
    }
    const bar = theirs.bar ?? [];
    if (bar.length && shownBar !== bar.join()) {
      shownBar = bar.join();
      host.showBar(bar);
    }
  }

  let toldBar = "";
  function tellBar(): void {
    if (!line.connected || people.get(you)?.visit) return;
    const bar = host.bar();
    if (toldBar === bar.join()) return;
    toldBar = bar.join();
    say({ t: "me", bar });
  }

  let toldLive = false;
  function peopleChanged(): void {
    asTheirs();
    if (toldLive !== others().length > 0) {
      toldLive = !toldLive;
      host.live(toldLive);
    }
    const list = others().sort((a, b) => Number(b.visible) - Number(a.visible) || a.p - b.p);
    const labels = labelsOf(list);
    for (const who of list) {
      const label = labels.get(who.p) ?? "";
      pointers.show(who.p, label, who.color);
      if (!who.visible) {
        pointers.off(who.p);
        pointers.typing(who.p, null);
        writes(who.p, null);
      }
    }
    button.hidden = list.length === 0;
    showCircles(button, list);
    const names = list.map((who) => labels.get(who.p) ?? "").join(", ");
    button.dataset.tip = names ? `On this desktop: ${names}` : "";
    button.setAttribute("aria-label", names ? `On this desktop: ${names}` : "On this desktop");
    window.clearTimeout(aloneTimer);
    aloneTimer = undefined;
    if (list.length === 0) hangUpSoon();
    if (beside()) {
      hand.start();
      keyboard.start();
      looking ??= window.setInterval(() => {
        for (const [key] of texts.look()) host.view(key)?.changed();
      }, LOOK_MS);
      tellFocus();
      tellField();
      if (!kept(MET)) {
        keep(MET, "1");
        putNoteAway = host.toast.show("You see each other's pointers, and windows move together.", {
          kind: "info",
          title: `${labels.get(list[0]?.p ?? 0) ?? "Another device"} is on this desktop too`,
          forcePopup: true,
          timeoutMs: 9_000,
          action: { label: "Who is here", onClick: () => openPanel() },
        });
      }
    } else {
      hand.stop();
      keyboard.stop();
      window.clearInterval(looking);
      looking = undefined;
    }
    panel?.refresh();
  }

  function hangUpSoon(): void {
    aloneTimer = window.setTimeout(() => {
      aloneTimer = undefined;
      wanted = false;
      line.close();
    }, ALONE_MS);
  }

  function openPanel(): void {
    putNoteAway?.();
    putNoteAway = null;
    host.openPanel(() => {
      const built = buildPeoplePanel({
        me: () => people.get(you) ?? null,
        others,
        following: () => followed,
        follow: (p) => {
          follow(p);
          // What they do is behind the panel.
          if (p !== null) host.closePanel();
        },
        end: people.get(you)?.visit
          ? null
          : (who) =>
              void fetch(`/api/visits/${who.visit}`, { method: "DELETE", credentials: "same-origin", headers: { "X-CSRF-Token": host.csrf() } })
                .then((answer) => {
                  if (!answer.ok && answer.status !== 404) throw new Error(String(answer.status));
                })
                .catch(() => host.toast.error("The visit goes on: RAST did not answer. Try again.")),
        title: host.title,
        rename: (name) => {
          keep(NAME, name);
          const me = people.get(you);
          if (me) me.name = name;
          say({ t: "me", name });
          panel?.refresh();
        },
        say: (text) => {
          said.set(you, { text, until: Date.now() + SAID_MS });
          say({ t: "say", text });
          panel?.refresh();
        },
        said: (p) => {
          const words = said.get(p);
          return words && words.until > Date.now() ? words.text : null;
        },
        pointers: () => !layer.hidden,
        setPointers: (on) => {
          keep(POINTERS, on ? "on" : "off");
          layer.hidden = !on;
          if (!on) for (const p of [...writers.keys()]) writes(p, null);
          if (on) pointers.kick();
        },
      });
      panel = built;
      return {
        el: built.el,
        dispose: () => {
          if (panel === built) panel = null;
        },
      };
    }, button);
  }

  // -------------------------------------------------------------- following

  /** What somebody does here ends the following: they go their own way. */
  const ownWay = (event: Event): void => {
    if (event.target instanceof Element && event.target.closest(".together-follow, .together-panel, .together-button")) return;
    follow(null);
  };

  function follow(p: number | null): void {
    if (p === followed) return;
    followed = p;
    say({ t: "me", follow: p });
    const who = p === null ? undefined : people.get(p);
    frame.hidden = !who;
    for (const type of ["pointerdown", "wheel", "keydown"]) {
      window.removeEventListener(type, ownWay, true);
      if (who) window.addEventListener(type, ownWay, { capture: true, passive: true });
    }
    if (who) {
      frame.dataset.color = String(who.color);
      (frame.firstElementChild as HTMLElement).textContent = `Following ${labelOf(who.p)}`;
      lead();
    }
    panel?.refresh();
  }

  function lead(): void {
    const key = leadKey();
    if (key) host.lead(key);
  }

  function leadKey(): string | null {
    return followed === null ? null : (people.get(followed)?.focus ?? null);
  }

  function tellFocus(): void {
    if (!line.connected) return;
    const id = wm.focusedWindowId();
    const key = id ? host.keyOf(id) : null;
    if (key === toldFocus) return;
    toldFocus = key;
    say({ t: "me", focus: key });
  }

  function tellField(): void {
    if (typingIn === toldField || !beside()) return;
    toldField = typingIn;
    say({ t: "in", k: typingIn });
  }

  /** Who writes in the page of a window, and the frame around it that says so. */
  const writers = new Map<number, { key: string; el: HTMLElement }>();
  function writes(p: number, key: string | null): void {
    const now = writers.get(p);
    if ((now?.key ?? null) === key) return;
    now?.el.remove();
    writers.delete(p);
    if (layer.hidden) return;
    const id = key === null ? null : host.idOf(key);
    const around = id ? wm.element(id)?.querySelector("iframe")?.parentElement : null;
    if (key === null || !around) return;
    const el = h("div", { class: "together-writer", ariaHidden: true, dataset: { color: String(people.get(p)?.color ?? 0) } });
    around.append(el);
    writers.set(p, { key, el });
  }

  // ------------------------------------------------- windows on their way

  function hold(key: string, p: number): void {
    held.set(key, p);
    const id = host.idOf(key);
    if (!id) return;
    wm.holdElsewhere(id, true);
    const el = wm.element(id);
    if (el) el.dataset.heldBy = String(people.get(p)?.color ?? 0);
  }

  function letGo(key: string): void {
    held.delete(key);
    const way = ways.get(key);
    ways.delete(key);
    const id = host.idOf(key);
    if (!id) return;
    if (way) host.showFrame(id, { rect: way.to });
    wm.holdElsewhere(id, false);
    delete wm.element(id)?.dataset.heldBy;
    pointers.kick();
  }

  function onItsWay(word: Extract<Heard, { t: "move" }>): void {
    const id = host.idOf(word.w);
    if (!id) return;
    if (word.s) {
      const [x, y, w, height] = word.s;
      host.showFrame(id, { slot: { x, y, w, h: height } });
      pointers.kick();
      return;
    }
    if (!word.r) return;
    const [x, y, w, height] = word.r;
    const to = { x, y, w, h: height };
    const way = ways.get(word.w);
    if (way) way.to = to;
    else {
      const now = wm.rect(id) ?? to;
      ways.set(word.w, { p: word.p, x: now.x, y: now.y, to });
    }
    animate();
  }

  let animation = 0;
  let animatedAt = 0;
  function animate(): void {
    if (animation || ways.size === 0) return;
    animatedAt = 0;
    animation = window.requestAnimationFrame(step);
  }
  function step(now: number): void {
    animation = 0;
    const ms = animatedAt ? Math.min(100, now - animatedAt) : 16;
    animatedAt = now;
    let moving = false;
    for (const [key, way] of ways) {
      const id = host.idOf(key);
      if (!id) {
        ways.delete(key);
        continue;
      }
      const [x, y] = [glide(way.x, way.to.x, ms, 30), glide(way.y, way.to.y, ms, 30)];
      if (x !== way.x || y !== way.y) moving = true;
      way.x = x;
      way.y = y;
      host.showFrame(id, { rect: { ...way.to, x, y } });
    }
    pointers.kick();
    if (moving) animation = window.requestAnimationFrame(step);
  }

  /** Frames of the windows moved here, told together. */
  const frames = new Map<string, WindowFrame>();
  let frameTimer: number | undefined;
  let framedAt = 0;
  function tellFrames(): void {
    window.clearTimeout(frameTimer);
    frameTimer = undefined;
    framedAt = Date.now();
    for (const [key, at] of frames) {
      if (at.slot) line.murmur({ t: "move", w: key, s: [at.slot.x, at.slot.y, at.slot.w, at.slot.h] });
      else if (at.rect) line.murmur({ t: "move", w: key, r: [at.rect.x, at.rect.y, at.rect.w, at.rect.h] });
    }
    frames.clear();
  }

  // ------------------------------------------------------------- the page

  const onVisible = (): void => {
    const visible = document.visibilityState === "visible";
    window.clearTimeout(hiddenTimer);
    hiddenTimer = undefined;
    say({ t: "me", visible });
    if (visible) {
      if (wanted) line.open();
      pointers.kick();
      return;
    }
    // A tab behind others: gone after a while, back when it is looked at.
    hiddenTimer = window.setTimeout(() => line.close(), ALONE_MS);
  };
  const onOnline = (): void => line.hurry();
  const offDisplay = onDisplayChange(() => say({ t: "me", size: sizeHere() }));
  const onScroll = (): void => pointers.kick();
  document.addEventListener("visibilitychange", onVisible);
  window.addEventListener("online", onOnline);
  host.windows.addEventListener("scroll", onScroll, { capture: true, passive: true });

  return {
    meet() {
      wanted = true;
      if (disposed || document.visibilityState !== "visible") return;
      line.open();
      if (line.connected && others().length > 0) return;
      window.clearTimeout(aloneTimer);
      hangUpSoon();
    },
    beside,
    following: () => followed !== null,
    leadKey,
    speaker: () => (speaking ? labelOf(speaking) : "Another device"),
    grab(key) {
      if (!line.connected) return;
      say({ t: "grab", w: key });
    },
    frame(key, at) {
      if (!line.connected) return;
      frames.set(key, at);
      if (frameTimer !== undefined) return;
      const wait = framedAt + FRAME_MS - Date.now();
      if (wait <= 0) tellFrames();
      else frameTimer = window.setTimeout(tellFrames, wait);
    },
    release(key) {
      if (!line.connected) return;
      tellFrames();
      say({ t: "drop", w: key });
    },
    took: (frame) => keyboard.took(frame),
    changed() {
      keyboard.look();
      if (!line.connected) return;
      tellFocus();
      tellBar();
      pointers.kick();
      panel?.refresh();
    },
    closed(key) {
      texts.closed(key);
      ways.delete(key);
      held.delete(key);
    },
    hand: (name, at) => (at ? line.murmur({ t: "hand", name, at }) : say({ t: "hand", name })),
    typed: (key, field, before) => texts.typed(key, field, before),
    entered(key, field) {
      typingIn = field === null ? null : textKey(key, field);
      tellField();
    },
    writing(key, on) {
      const page = textKey(key, PAGE_FIELD);
      if (on) typingIn = page;
      else if (typingIn === page) typingIn = null;
      tellField();
    },
    composed: (key, field) => texts.composed(key, field),
    text: (what, key, field) => texts[what](key, field),
    saving: (key, field) => texts.saving(key, field),
    shares: (key, field) => line.connected && texts.shares(key, field),
    origin: (key, field) => {
      const origin = texts.origin(key, field);
      // (Words typed when nobody else was there are nobody else's.)
      return origin && { ...origin, all: origin.all && line.connected && others().length > 0 };
    },
    sent: (key, field) =>
      new Promise((resolve) => {
        const until = Date.now() + SENT_MS;
        const look = (): void => {
          if (!line.connected || texts.sent(key, field) || Date.now() > until) resolve();
          else window.setTimeout(look, 15);
        };
        look();
      }),
    live: () => line.connected,
    dispose() {
      disposed = true;
      follow(null);
      line.close();
      hand.stop();
      keyboard.stop();
      pointers.dispose();
      texts.clear();
      for (const timer of [aloneTimer, hiddenTimer, frameTimer]) window.clearTimeout(timer);
      window.clearInterval(looking);
      if (animation) window.cancelAnimationFrame(animation);
      document.removeEventListener("visibilitychange", onVisible);
      window.removeEventListener("online", onOnline);
      offDisplay();
      host.windows.removeEventListener("scroll", onScroll, true);
      layer.remove();
      frame.remove();
      button.remove();
    },
  };
}
