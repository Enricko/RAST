// Live window: an app's window that runs on the server (RAST AI works in
// WordCraft there while the person's browser is closed), shown as it
// happens. The window reads an app package's stream (`params.source`, a path
// of the package's API, put on the desktop by the package with host API 9):
// `status` (how the work stands, where it comes from, what it made),
// `frame` (a picture of the window) and `pointer` (where the worker
// pointed, clicked, dragged or typed), and draws the worker's pointer over
// the picture. It is for watching: its buttons open the chat, stop the work
// and open what the work made in the person's own app.

import type { AppContext, AppDefinition, AppInstance } from "../../core/app";
import { button, h } from "../../core/dom";
import { appIconSvg, iconSvg } from "../../core/icons";
import { errorMessage } from "../../core/ui";
import { fitRect, readFrame, readPointer, readStatus, sourceOf, type LivePointer, type LiveStatus } from "./live-view";

/** How long a closed stream waits before connecting again. */
const RETRY_MS = 5_000;
/** How long the pointer takes to glide to a new place (matches the CSS). */
const GLIDE_MS = 350;

export const liveApp: AppDefinition = {
  id: "live",
  name: "Live window",
  icon: "eye",
  description: "An app's window on the server, as it happens",
  defaultSize: { w: 1040, h: 720 },
  minSize: { w: 420, h: 320 },
  mount: (ctx) => mountLive(ctx),
};

const POINTER_SVG =
  '<svg viewBox="0 0 24 24" width="26" height="26" aria-hidden="true"><path d="M5 3.2 19.2 13.6l-6.4.9 3.7 6.6-2.6 1.4-3.7-6.6-4.4 4.6z" fill="#fff" stroke="#1d242c" stroke-width="1.4" stroke-linejoin="round"/></svg>';

function mountLive(ctx: AppContext): AppInstance {
  const params = (typeof ctx.params === "object" && ctx.params !== null ? ctx.params : {}) as Record<string, unknown>;
  const source = sourceOf(params);
  const appId = typeof params.app === "string" && /^[A-Za-z0-9_-]{1,64}$/.test(params.app) ? params.app : "";
  const app = ctx.desktop.apps().find((entry) => entry.id === appId);
  const appName = app?.name ?? (appId || "App");
  ctx.root.classList.add("live-root");

  const dot = h("span", { class: "live-dot" });
  const text = h("span", { class: "live-text" }, `Connecting to ${appName}…`);
  const picture = h("img", { class: "live-picture" });
  picture.alt = `${appName} on the server`;
  picture.draggable = false;
  picture.hidden = true;
  const pointer = h("div", { class: "live-pointer" });
  pointer.innerHTML = POINTER_SVG;
  pointer.append(h("span", { class: "live-typing" }, "Typing"));
  pointer.hidden = true;
  const ripples = h("div", { class: "live-ripples" });
  const placeholder = h(
    "div",
    { class: "live-placeholder" },
    h("div", { class: "live-placeholder-icon" }, appIconSvg(appId || "live", app?.icon ?? "package", 48)),
    h("div", { class: "live-placeholder-name" }, appName),
    h("div", { class: "live-placeholder-text" }, `${appName} shows here while it is being used on the server.`),
  );
  const stage = h("div", { class: "live-stage" }, placeholder, picture, ripples, pointer);
  const chatButton = button("Open chat", () => status?.chat && ctx.openApp(status.chat.appId, status.chat.params), {
    icon: iconSvg("sparkle", 16),
  });
  const stopButton = button("Stop", () => void stop(), { variant: "subtle", icon: iconSvg("stop", 14) });
  const openButton = button("", () => status?.open && ctx.openApp(status.open.appId, status.open.params), { variant: "primary" });
  for (const b of [chatButton, stopButton, openButton]) b.hidden = true;
  const foot = h("div", { class: "live-foot" }, chatButton, h("span", { class: "live-foot-gap" }), stopButton, openButton);
  ctx.root.replaceChildren(h("div", { class: "live-bar", role: "status" }, dot, text), stage, foot);
  ctx.setTitle(`${appName} · Live`);

  let status: LiveStatus | null = null;
  let size: { w: number; h: number } | null = null;
  let place: { x: number; y: number } | null = null;
  let stream: EventSource | null = null;
  let retry: ReturnType<typeof setTimeout> | null = null;
  let typing: ReturnType<typeof setTimeout> | null = null;
  let disposed = false;

  function show(next: LiveStatus): void {
    status = next;
    const by = next.by || "The app";
    dot.className = `live-dot is-${next.state}`;
    const fallback: Record<LiveStatus["state"], string> = {
      working: `${by} is working in ${appName}`,
      idle: `${by} keeps ${appName} open for more work`,
      done: `${by} finished in ${appName}`,
      closed: `${appName} on the server has closed`,
    };
    text.textContent = next.text || fallback[next.state];
    if (next.by) ctx.setTitle(`${appName} · ${next.by}`);
    chatButton.hidden = !next.chat;
    stopButton.hidden = !(next.stop && (next.state === "working" || next.state === "idle"));
    openButton.hidden = !next.open;
    if (next.open) {
      const openName = ctx.desktop.apps().find((entry) => entry.id === next.open?.appId)?.name ?? next.open.appId;
      openButton.textContent = next.open.label || `Open in ${openName}`;
    }
    if (next.state === "closed" || next.state === "done") pointer.hidden = true;
  }

  /** Put the picture and the pointer where the picture shows now. */
  function layout(animate = false): void {
    if (!size) return;
    const rect = fitRect(stage.clientWidth, stage.clientHeight, size.w, size.h);
    Object.assign(picture.style, { left: `${rect.x}px`, top: `${rect.y}px`, width: `${rect.w}px`, height: `${rect.h}px` });
    if (place) {
      pointer.classList.toggle("is-gliding", animate);
      pointer.style.transform = `translate(${rect.x + (place.x * rect.w) / size.w}px, ${rect.y + (place.y * rect.h) / size.h}px)`;
    }
  }

  function at(x: number, y: number): { left: number; top: number } {
    const rect = size ? fitRect(stage.clientWidth, stage.clientHeight, size.w, size.h) : { x: 0, y: 0, w: 0, h: 0 };
    return size ? { left: rect.x + (x * rect.w) / size.w, top: rect.y + (y * rect.h) / size.h } : { left: x, top: y };
  }

  function ripple(x: number, y: number, kind: string): void {
    const spot = at(x, y);
    const mark = h("span", { class: `live-ripple is-${kind}` });
    mark.style.left = `${spot.left}px`;
    mark.style.top = `${spot.top}px`;
    ripples.append(mark);
    setTimeout(() => mark.remove(), 700);
  }

  function point(event: LivePointer): void {
    if (event.action === "type" || event.action === "key") {
      pointer.classList.add("is-typing");
      if (typing) clearTimeout(typing);
      typing = setTimeout(() => pointer.classList.remove("is-typing"), 1200);
      if (!place) return;
    }
    if (event.action !== "type" && event.action !== "key") place = { x: event.x, y: event.y };
    pointer.hidden = false;
    layout(true);
    if (event.action === "click" || event.action === "double" || event.action === "right") {
      setTimeout(() => ripple(event.x, event.y, event.action), GLIDE_MS);
    }
    if (event.action === "drag" && event.toX !== undefined && event.toY !== undefined) {
      const to = { x: event.toX, y: event.toY };
      pointer.classList.add("is-pressed");
      setTimeout(() => {
        place = to;
        layout(true);
        setTimeout(() => pointer.classList.remove("is-pressed"), GLIDE_MS);
      }, GLIDE_MS);
    }
  }

  function connect(): void {
    if (disposed || !source) return;
    stream?.close();
    const next = new EventSource(source);
    stream = next;
    next.addEventListener("status", (event) => {
      const read = readStatus(parse((event as MessageEvent).data), source);
      if (read) show(read);
    });
    next.addEventListener("frame", (event) => {
      const frame = readFrame(parse((event as MessageEvent).data));
      if (!frame) return;
      const resized = !size || size.w !== frame.w || size.h !== frame.h;
      size = { w: frame.w, h: frame.h };
      picture.src = `data:image/jpeg;base64,${frame.jpeg}`;
      if (picture.hidden) {
        picture.hidden = false;
        placeholder.hidden = true;
      }
      if (resized) layout();
    });
    next.addEventListener("pointer", (event) => {
      const read = readPointer(parse((event as MessageEvent).data));
      if (read) point(read);
    });
    next.onerror = () => {
      if (disposed || stream !== next) return;
      if (next.readyState === EventSource.CLOSED) {
        text.textContent = `Connecting to ${appName} again…`;
        if (!retry) retry = setTimeout(() => ((retry = null), connect()), RETRY_MS);
      }
    };
  }

  async function stop(): Promise<void> {
    if (!status?.stop) return;
    stopButton.disabled = true;
    try {
      await ctx.api.post(status.stop);
      ctx.toast.info(`${status.by || "The work"} stops.`);
    } catch (error) {
      ctx.toast.error(`Could not stop it: ${errorMessage(error)}`);
    } finally {
      stopButton.disabled = false;
    }
  }

  // Watching only while the page shows: a hidden tab takes no pictures.
  const onVisibility = () => {
    if (document.hidden) {
      stream?.close();
      stream = null;
    } else if (!stream) connect();
  };
  document.addEventListener("visibilitychange", onVisibility);
  const offResize = ctx.onResize(() => layout());
  if (source) connect();
  else text.textContent = "This live window has nothing to show.";

  return {
    onResize: () => layout(),
    destroy() {
      disposed = true;
      stream?.close();
      if (retry) clearTimeout(retry);
      if (typing) clearTimeout(typing);
      document.removeEventListener("visibilitychange", onVisibility);
      offResize();
    },
  };
}

function parse(data: unknown): unknown {
  if (typeof data !== "string") return null;
  try {
    return JSON.parse(data);
  } catch {
    return null;
  }
}
