// Who is on this desktop now: their circles in the taskbar, and the panel
// they open, with what each one works in, whom to follow and what you are
// called here.

import { switchControl } from "../../core/components";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import type { Who } from "./line";

/** Circles in the taskbar before the rest become a number. */
const CIRCLES = 3;

interface NavigatorLike {
  userAgent?: string;
  maxTouchPoints?: number;
}

/** What a person calls the device in their hand. */
export function deviceName(nav: NavigatorLike = navigator): string {
  const agent = nav.userAgent ?? "";
  if (/iPhone/.test(agent)) return "iPhone";
  // An iPad says it is a Mac; a Mac has no touch screen.
  if (/iPad/.test(agent) || (/Macintosh/.test(agent) && (nav.maxTouchPoints ?? 0) > 1)) return "iPad";
  if (/Android/.test(agent)) return /Mobile/.test(agent) ? "Android phone" : "Android tablet";
  if (/Windows/.test(agent)) return "Windows";
  if (/CrOS/.test(agent)) return "Chromebook";
  if (/Mac/.test(agent)) return "Mac";
  if (/Linux/.test(agent)) return "Linux";
  return "Other device";
}

/** What each one is called on this screen: two of the same get a number. */
export function labelsOf(people: Who[]): Map<number, string> {
  const labels = new Map<number, string>();
  const used = new Map<string, number>();
  for (const who of [...people].sort((a, b) => a.p - b.p)) {
    const name = who.name || who.device || "Somebody";
    const count = (used.get(name) ?? 0) + 1;
    used.set(name, count);
    labels.set(who.p, count > 1 ? `${name} ${count}` : name);
  }
  return labels;
}

function initials(name: string): string {
  const words = name.split(/\s+/).filter(Boolean);
  return [words[0], words.length > 1 ? words[words.length - 1] : undefined].map((word) => (word ? (Array.from(word)[0] ?? "") : "")).join("").toUpperCase();
}

/** A person's circle: their initials, or their device. */
export function circle(who: Who): HTMLElement {
  const handheld = /phone|iPad|tablet/i.test(who.device);
  const el = h("span", { class: "together-circle", ariaHidden: true }, who.name ? initials(who.name) : iconSvg(handheld ? "smartphone" : "monitor", 13));
  el.dataset.color = String(who.color);
  if (!who.visible) el.classList.add("is-away");
  return el;
}

/** The circles in the taskbar. */
export function showCircles(button: HTMLElement, others: Who[]): void {
  const shown = others.length > CIRCLES + 1 ? others.slice(0, CIRCLES) : others;
  const rest = others.length - shown.length;
  button.replaceChildren(...shown.map(circle), ...(rest > 0 ? [h("span", { class: "together-circle is-rest", ariaHidden: true }, `+${rest}`)] : []));
}

export interface PeoplePanel {
  el: HTMLElement;
  /** Something changed about the people. */
  refresh(): void;
}

export interface PeopleHost {
  me(): Who | null;
  others(): Who[];
  following(): number | null;
  follow(p: number | null): void;
  /** What a window is called (null: it is not open here). */
  title(window: string): string | null;
  rename(name: string): void;
  say(text: string): void;
  /** What somebody said a moment ago. */
  said(p: number): string | null;
  pointers(): boolean;
  setPointers(on: boolean): void;
}

export function buildPeoplePanel(host: PeopleHost): PeoplePanel {
  const list = h("ul", { class: "together-list" });
  const me = host.me();
  const name = h("input", {
    class: "input together-rename",
    type: "text",
    value: me?.name ?? "",
    placeholder: me?.device ?? "",
    ariaLabel: "Your name on this desktop",
  });
  name.maxLength = 40;
  name.autocomplete = "off";
  name.addEventListener("change", () => host.rename(name.value.trim()));
  name.addEventListener("keydown", (event) => {
    if (event.key === "Enter") name.blur();
  });
  const words = h("input", {
    class: "input",
    type: "text",
    placeholder: "Say something beside your pointer",
    ariaLabel: "Say something beside your pointer",
  });
  words.maxLength = 280;
  words.autocomplete = "off";
  const form = h("form", { class: "together-say" }, words);
  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const text = words.value.trim();
    if (text) host.say(text);
    words.value = "";
  });
  const mine = h("span", { class: "together-mine" });
  const mySaid = h("span", { class: "small muted" });
  const el = h(
    "div",
    { class: "menu-panel status-panel together-panel", role: "dialog", ariaLabel: "On this desktop" },
    h("div", { class: "panel-header" }, h("div", { class: "panel-header-title" }, "On this desktop")),
    h("div", { class: "together-person is-me" }, mine, h("span", { class: "together-who" }, name, mySaid)),
    list,
    form,
    switchControl({ label: "Show their pointers", checked: host.pointers(), onChange: (on) => host.setPointers(on) }).el,
  );

  const refresh = (): void => {
    const now = host.me();
    if (now) {
      mine.replaceChildren(circle(now));
      const said = host.said(now.p);
      mySaid.textContent = said ? `You: “${said}”` : "You";
    }
    const others = host.others();
    const labels = labelsOf(others);
    const following = host.following();
    // The button somebody is on keeps the focus when its row is drawn again.
    const focused = document.activeElement instanceof HTMLElement ? document.activeElement.dataset.person : undefined;
    list.replaceChildren(
      ...others.map((who) => {
        const label = labels.get(who.p) ?? "";
        const works = who.focus ? host.title(who.focus) : null;
        const said = host.said(who.p);
        const follows = who.p === following;
        const button = h(
          "button",
          { class: `btn btn-sm${follows ? " btn-primary" : ""}`, type: "button", ariaPressed: follows, ariaLabel: `${follows ? "Stop following" : "Follow"} ${label}` },
          follows ? "Following" : "Follow",
        );
        button.dataset.person = String(who.p);
        button.disabled = !who.visible;
        button.addEventListener("click", () => host.follow(follows ? null : who.p));
        return h(
          "li",
          { class: "together-person" },
          circle(who),
          h(
            "span",
            { class: "together-who" },
            h("span", { class: "together-label" }, label),
            h("span", { class: "small muted" }, said ? `“${said}”` : !who.visible ? "Away" : works ? `In ${works}` : "On the desktop"),
          ),
          button,
        );
      }),
    );
    if (focused) list.querySelector<HTMLElement>(`[data-person="${CSS.escape(focused)}"]`)?.focus();
  };
  refresh();
  return { el, refresh };
}
