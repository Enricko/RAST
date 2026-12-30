// Somebody works on another account's desktop from this browser (docs/API.md,
// *Visits*): the panel that says whose it is, and the way back to one's own.
//
// Whoever signs this browser in (RAST Remote's window, or its page for people
// without an account) posts the ticket to `/api/visit/enter`, writes the note
// `rast.visit.at` in `localStorage` and opens `/`.
// The browser is signed in to that desktop then, in every tab, and its own
// sign-in waits at the server's visit routes until `/api/visit/leave`.
//
// - `rast.visit.back` (this tab's): the page to return to instead of `/`.
// - `rast.visit.end` (this tab's): "left" or "ended", for the app that brought
//   the person here; it takes the note away once it read it.

import "../styles/visit.css";
import { forgetDrafts } from "../apps/notepad/drafts";
import { h } from "../core/dom";
import { iconSvg } from "../core/icons";
import type { MeResponse } from "../core/types";
import { VISITS, VISIT_FLAG, goesHome } from "./visit-news";

const KEPT = "rast.visit.kept";
const BACK = "rast.visit.back";
const END = "rast.visit.end";
const AGAIN_MS = 2000;

/** What this browser keeps for RAST, but for the notes about the visit. */
function own(): Map<string, string> {
  const found = new Map<string, string>();
  for (let i = 0; i < localStorage.length; i += 1) {
    const name = localStorage.key(i);
    if (name?.startsWith("rast.") && !name.startsWith("rast.visit")) found.set(name, localStorage.getItem(name) ?? "");
  }
  return found;
}

/** The visitor's own choices wait here; the desktop they visit brings its own. */
export function begin(me: MeResponse): void {
  try {
    if (localStorage.getItem(KEPT) === null) localStorage.setItem(KEPT, JSON.stringify([...own()]));
    const hosts = new Set((localStorage.getItem(VISIT_FLAG) ?? "").split(",").filter((id) => /^\d+$/.test(id)));
    localStorage.setItem(VISIT_FLAG, [...hosts.add(String(me.user.id))].join());
  } catch {
    /* a browser that keeps nothing has nothing to put back */
  }
  new BroadcastChannel(VISITS).postMessage({ at: me.user.displayName || me.user.username });
}

/** Nothing of the desktops somebody visited stays in this browser. */
export async function putBack(): Promise<void> {
  try {
    const hosts = (localStorage.getItem(VISIT_FLAG) ?? "").split(",").filter(Boolean);
    const kept = localStorage.getItem(KEPT);
    if (kept !== null) {
      for (const name of own().keys()) localStorage.removeItem(name);
      for (const [name, value] of JSON.parse(kept) as Array<[string, string]>) localStorage.setItem(name, value);
      localStorage.removeItem(KEPT);
    }
    localStorage.removeItem(VISIT_FLAG);
    for (const host of hosts) await forgetDrafts(host);
  } catch {
    /* the same */
  }
}

/** The page this tab came from, when it is one for people without an account. */
function cameFrom(): string {
  try {
    const back = sessionStorage.getItem(BACK) ?? "";
    sessionStorage.removeItem(BACK);
    const url = new URL(back, location.origin);
    if (back && url.origin === location.origin && url.pathname.startsWith("/guest/")) return url.href;
  } catch {
    /* home */
  }
  return "/";
}

let going = false;

/** Back to one's own desktop, or to the page one came from. */
export async function goHome(root: HTMLElement, how: "left" | "ended"): Promise<void> {
  if (going) return;
  going = true;
  goesHome();
  cover(root, "Going back…", null);
  for (;;) {
    try {
      const answer = await fetch("/api/visit/leave", { method: "POST", credentials: "same-origin" });
      if (answer.ok) break;
    } catch {
      /* asked again: until then this browser stays signed in there */
    }
    await new Promise((resolve) => window.setTimeout(resolve, AGAIN_MS));
  }
  await putBack();
  const to = cameFrom();
  try {
    sessionStorage.setItem(END, how);
  } catch {
    /* the app asks the server */
  }
  new BroadcastChannel(VISITS).postMessage({ at: null });
  window.location.replace(to);
}

function cover(root: HTMLElement, text: string, leave: (() => void) | null): HTMLElement {
  root.querySelector(":scope > .visit-cover")?.remove();
  const el = h(
    "div",
    { class: "visit-cover", role: "status" },
    h("p", {}, text),
    leave && h("button", { class: "btn", type: "button", onClick: leave }, "Go back"),
  );
  root.append(el);
  return el;
}

/** Another tab of this browser is on somebody's desktop: this one waits. */
export function pause(root: HTMLElement, name: string): void {
  cover(root, `You are on ${name}'s desktop in another tab.`, () => void goHome(root, "left"));
}

/** The panel in the corner of the desktop somebody visits. */
export function visitPanel(root: HTMLElement, me: MeResponse, leave: () => void): void {
  const desktop = root.querySelector<HTMLElement>(".desktop");
  if (!desktop) return;
  const host = me.user.displayName || me.user.username;
  const body = h(
    "div",
    { class: "visit-body" },
    h("p", {}, `You work here as ${me.visit?.name ?? "a visitor"}.`),
    h("button", { class: "btn btn-danger", type: "button", onClick: leave }, "Leave"),
  );
  const toggle = h(
    "button",
    {
      class: "visit-head",
      type: "button",
      ariaExpanded: true,
      onClick: () => {
        body.hidden = !body.hidden;
        toggle.setAttribute("aria-expanded", String(!body.hidden));
      },
    },
    iconSvg("monitor", 18),
    h("span", {}, `${host}'s desktop`),
    iconSvg("chevronDown", 16),
  );
  const panel = h("aside", { class: "visit-panel", ariaLabel: "Your visit" }, toggle, body);
  desktop.append(panel);
  // Messages come up above it.
  const room = new ResizeObserver(() => desktop.style.setProperty("--corner-h", `${panel.offsetHeight + 8}px`));
  room.observe(panel);
}
