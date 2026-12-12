// A dialog that is a small window of its own (the file dialog), like the
// Open and Save windows of other systems: it can be moved and resized, stays
// in front of the app window that opened it, and closes with it. That app
// window waits for it; the rest of the desktop stays usable. Without an app
// window (the shell's own dialogs) it waits in front of the whole desktop.

import { displayFactor } from "./display";
import { h } from "./dom";
import { iconSvg } from "./icons";
import { WINDOW_CLOSING } from "./ui";

export interface DialogWindowOptions {
  title: string;
  icon: string;
  /** Something inside the app window it belongs to. */
  within?: HTMLElement | undefined;
  size: { w: number; h: number };
  minSize: { w: number; h: number };
  /** Bring the app window to the front (the dialog comes with it). */
  raise?: (() => void) | undefined;
  onClose: () => void;
}

export interface DialogWindow {
  /** The dialog's content, below its title bar. */
  body: HTMLElement;
  el: HTMLElement;
  close(): void;
}

const EDGE = 8;
const DIRECTIONS = ["n", "s", "e", "w", "ne", "nw", "se", "sw"];

export function dialogWindow(options: DialogWindowOptions): DialogWindow {
  const owner = options.within?.closest<HTMLElement>(".window") ?? null;
  const previousFocus = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  const shade = h("div", { class: `modal-backdrop dialog-shade${owner ? " modal-in-window" : ""}`, role: "presentation" });
  const host: HTMLElement = owner?.parentElement ?? shade;

  const closeButton = h("button", { class: "win-control win-control-close", type: "button", ariaLabel: "Close", onClick: () => close() });
  closeButton.appendChild(iconSvg("close", 14));
  const icon = h("span", { class: "win-icon" });
  icon.appendChild(iconSvg(options.icon, 16));
  const titlebar = h(
    "header",
    { class: "win-titlebar" },
    icon,
    h("span", { class: "win-title" }, options.title),
    h("div", { class: "win-controls" }, closeButton),
  );
  const body = h("div", { class: "win-body" });
  const el = h(
    "section",
    { class: "window dialog-window entering", role: "dialog", ariaModal: true, ariaLabel: options.title, tabIndex: -1 },
    titlebar,
    body,
    ...DIRECTIONS.map((dir) => h("div", { class: `win-resize win-resize-${dir}`, dataset: { dir } })),
  );

  const place = (rect: { x: number; y: number; w: number; h: number }): void => {
    const space = { w: host.clientWidth, h: host.clientHeight };
    if (owner?.classList.contains("is-mobile") || space.w < options.minSize.w + 2 * EDGE) {
      el.classList.add("is-mobile", "is-maximized");
      Object.assign(el.style, { left: "0px", top: "0px", width: "100%", height: "100%" });
      return;
    }
    el.classList.remove("is-mobile", "is-maximized");
    const w = Math.min(rect.w, space.w - 2 * EDGE);
    const height = Math.min(rect.h, space.h - 2 * EDGE);
    const x = Math.min(Math.max(rect.x, EDGE), space.w - w - EDGE);
    const y = Math.min(Math.max(rect.y, EDGE), space.h - height - EDGE);
    Object.assign(el.style, { left: `${Math.round(x)}px`, top: `${Math.round(y)}px`, width: `${Math.round(w)}px`, height: `${Math.round(height)}px` });
  };
  const rect = () => ({ x: el.offsetLeft, y: el.offsetTop, w: el.offsetWidth, h: el.offsetHeight });

  const nudge = (): void => {
    el.classList.remove("modal-nudge");
    void el.offsetWidth;
    el.classList.add("modal-nudge");
    if (!el.contains(document.activeElement)) el.focus({ preventScroll: true });
  };
  shade.addEventListener("pointerdown", (event) => {
    if (event.target !== shade) return;
    event.preventDefault();
    nudge();
  });

  // Moving and resizing, like any window.
  let action: { dir: string | null; x: number; y: number; from: ReturnType<typeof rect>; target: HTMLElement } | null = null;
  el.addEventListener(
    "pointerdown",
    () => {
      if (owner && !owner.classList.contains("is-focused")) options.raise?.();
    },
    { capture: true },
  );
  el.addEventListener("pointerdown", (event) => {
    const target = event.target;
    if (!(target instanceof HTMLElement) || event.button !== 0 || el.classList.contains("is-mobile")) return;
    const dir = target.classList.contains("win-resize") ? (target.dataset.dir ?? "") : null;
    if (dir === null && (!titlebar.contains(target) || target.closest(".win-control"))) return;
    event.preventDefault();
    action = { dir, x: event.clientX, y: event.clientY, from: rect(), target: dir === null ? titlebar : target };
    action.target.setPointerCapture(event.pointerId);
    el.classList.add(dir === null ? "is-dragging" : "is-resizing");
  });
  el.addEventListener("pointermove", (event) => {
    if (!action) return;
    const factor = displayFactor() || 1;
    const dx = (event.clientX - action.x) / factor;
    const dy = (event.clientY - action.y) / factor;
    const { x, y, w, h: height } = action.from;
    const dir = action.dir;
    if (dir === null) {
      place({ x: x + dx, y: y + dy, w, h: height });
      return;
    }
    const wide = Math.max(options.minSize.w, dir.includes("e") ? w + dx : dir.includes("w") ? w - dx : w);
    const tall = Math.max(options.minSize.h, dir.includes("s") ? height + dy : dir.includes("n") ? height - dy : height);
    place({ x: dir.includes("w") ? x + w - wide : x, y: dir.includes("n") ? y + height - tall : y, w: wide, h: tall });
  });
  const release = (event: PointerEvent): void => {
    if (!action) return;
    if (action.target.hasPointerCapture(event.pointerId)) action.target.releasePointerCapture(event.pointerId);
    action = null;
    el.classList.remove("is-dragging", "is-resizing");
  };
  el.addEventListener("pointerup", release);
  el.addEventListener("pointercancel", release);

  // Tab stays in the dialog (a dialog opened over it keeps its own keys).
  el.addEventListener("keydown", (event) => {
    if (event.key !== "Tab" || event.defaultPrevented) return;
    const stops = [...el.querySelectorAll<HTMLElement>("button, input, select, textarea, a[href], [tabindex]")].filter(
      (stop) => stop.tabIndex >= 0 && !stop.matches(":disabled") && stop.offsetParent !== null,
    );
    const first = stops[0];
    const last = stops[stops.length - 1];
    if (!first || !last) return;
    if (event.shiftKey ? document.activeElement === first || document.activeElement === el : document.activeElement === last) {
      event.preventDefault();
      (event.shiftKey ? last : first).focus();
    }
  });

  // In front of its app window, focused and minimized with it.
  const follow = (): void => {
    if (!owner) return;
    el.style.zIndex = owner.style.zIndex;
    el.classList.toggle("is-focused", owner.classList.contains("is-focused"));
    el.classList.toggle("is-minimized", owner.classList.contains("is-minimized"));
  };
  const following = new MutationObserver(follow);
  const resized = new ResizeObserver(() => {
    if (!action) place(el.classList.contains("is-mobile") ? centred() : rect());
  });

  const centred = () => {
    const over = owner
      ? { x: owner.offsetLeft, y: owner.offsetTop, w: owner.offsetWidth, h: owner.offsetHeight }
      : { x: 0, y: 0, w: host.clientWidth, h: host.clientHeight };
    const { w, h: height } = options.size;
    return { x: over.x + (over.w - w) / 2, y: over.y + (over.h - height) / 2, w, h: height };
  };

  let closed = false;
  function close(): void {
    if (closed) return;
    closed = true;
    following.disconnect();
    resized.disconnect();
    owner?.removeEventListener(WINDOW_CLOSING, close);
    // Dialogs opened over this one close with it.
    el.dispatchEvent(new CustomEvent(WINDOW_CLOSING));
    shade.classList.add("modal-leaving");
    el.classList.add("closing");
    const active = document.activeElement;
    const focusBack = !active || active === document.body || el.contains(active);
    window.setTimeout(() => {
      el.remove();
      shade.remove();
      if (focusBack) previousFocus?.focus({ preventScroll: true });
    }, 120);
    options.onClose();
  }

  if (owner) {
    owner.appendChild(shade);
    host.appendChild(el);
    owner.addEventListener(WINDOW_CLOSING, close);
    following.observe(owner, { attributes: true, attributeFilter: ["class", "style"] });
    follow();
  } else {
    shade.appendChild(el);
    document.body.appendChild(shade);
    el.classList.add("is-focused");
  }
  place(centred());
  resized.observe(host);
  requestAnimationFrame(() => el.classList.remove("entering"));
  el.focus({ preventScroll: true });
  return { body, el, close };
}
