// Browser: Google Chrome running on the server, one per account, shown here
// as live pictures of the active tab and driven with this window's mouse and
// keyboard (see `src/browser` on the server). Pages reach the public web
// only; downloads land in Home → Downloads; uploads come from File Station.

import type { AppContext, AppDefinition, AppInstance } from "../../core/app";
import { h } from "../../core/dom";
import { iconEl } from "../../core/icons";
import { formatBytes } from "../../core/format";
import { confirmDialog, contextMenu, promptDialog, type ContextMenuEntry } from "../../core/ui";
import { AppLifecycle } from "../../components/lifecycle";
import { pickFiles } from "../files/picker";
import {
  SEARCH_ENGINES,
  addressFor,
  keyText,
  modifiers,
  searchEngine,
  shownAddress,
  tabLabel,
  wheelPixels,
  type SearchEngine,
} from "./address";

const SEARCH_KEY = "rast.browser.search";
/** Reconnect tries after the connection drops. */
const RETRIES = 3;

export const browserApp: AppDefinition = {
  id: "browser",
  name: "Browser",
  icon: "globe",
  description: "Browse the web in Chrome running on this server, with your own sign-ins",
  defaultSize: { w: 1100, h: 720 },
  minSize: { w: 480, h: 360 },
  mount(ctx) {
    return mountBrowser(ctx);
  },
};

interface TabInfo {
  id: string;
  url: string;
  title: string;
  loading: boolean;
  back: boolean;
  forward: boolean;
  crashed: boolean;
}

interface Download {
  id: string;
  name: string;
  state: "progress" | "saving" | "done" | "failed" | "canceled";
  received?: number;
  total?: number;
  path?: string;
  message?: string;
}

function socketUrl(): string {
  return `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/api/browser/ws`;
}

function mountBrowser(ctx: AppContext): AppInstance {
  const lifecycle = new AppLifecycle(ctx);
  const params = (ctx.params ?? {}) as { private?: unknown; url?: unknown };
  const privateWindow = params.private === true;
  const firstUrl = typeof params.url === "string" ? params.url : null;
  const mac = /Mac|iPhone|iPad/.test(navigator.platform);
  ctx.root.classList.add("app-browser");
  if (privateWindow) ctx.root.classList.add("is-private");
  // The page lives on the server: the desktop session keeps nothing of it.
  ctx.root.dataset.sync = "off";

  let socket: WebSocket | null = null;
  let tabs: TabInfo[] = [];
  let active: string | null = null;
  let viewport = { width: 1, height: 1 };
  let downloads: Download[] = [];
  let retries = 0;
  let stopped = false;
  let engine = searchEngine(localStorage.getItem(SEARCH_KEY)).id;
  let pendingMove: { x: number; y: number; buttons: number; modifiers: number } | null = null;
  let moveFrame = 0;
  let dialogOpen = false;

  // ------------------------------------------------------------- layout
  const tabStrip = h("div", { class: "browser-tabs", role: "tablist", ariaLabel: "Tabs" });
  const newTabButton = h(
    "button",
    { class: "browser-icon-btn", type: "button", title: "New tab", ariaLabel: "New tab", onClick: () => send({ type: "newTab" }) },
    iconEl("plus", 16),
  );
  const privateBadge = privateWindow ? h("span", { class: "browser-private-badge" }, "Private") : null;
  const tabRow = h("div", { class: "browser-tabrow" }, ...(privateBadge ? [privateBadge] : []), tabStrip, newTabButton);

  const backButton = toolButton("arrowLeft", "Back", () => send({ type: "back" }));
  const forwardButton = toolButton("arrowRight", "Forward", () => send({ type: "forward" }));
  const reloadButton = toolButton("refresh", "Reload", () => {
    const tab = activeTab();
    send({ type: tab?.loading ? "stopLoading" : "reload" });
  });
  const secure = h("span", { class: "browser-secure" });
  const address = h("input", {
    class: "browser-address",
    type: "text",
    placeholder: "Search or type a web address",
    autocomplete: "off",
    spellcheck: false,
    ariaLabel: "Address",
    onKeyDown: (event: KeyboardEvent) => {
      if (event.key === "Enter") {
        event.preventDefault();
        const url = addressFor(address.value, engine);
        if (url) {
          send({ type: "navigate", url });
          focusPage();
        }
      } else if (event.key === "Escape") {
        address.value = shownAddress(activeTab()?.url ?? "");
        focusPage();
      }
    },
    onFocus: () => address.select(),
  });
  const addressBox = h("div", { class: "browser-address-box" }, secure, address);
  const downloadsBadge = h("span", { class: "browser-badge", hidden: true });
  const downloadsButton = h(
    "button",
    { class: "browser-icon-btn browser-downloads-btn", type: "button", title: "Downloads", ariaLabel: "Downloads", hidden: true, onClick: () => showDownloads() },
    iconEl("download", 18),
    downloadsBadge,
  );
  const menuButton = h("button", {
    class: "browser-icon-btn",
    type: "button",
    title: "More",
    ariaLabel: "More",
    onClick: () => showMenu(),
  }, iconEl("more", 18));
  const toolbar = h("div", { class: "browser-toolbar" }, backButton, forwardButton, reloadButton, addressBox, downloadsButton, menuButton);

  const canvas = h("canvas", { class: "browser-canvas" }) as HTMLCanvasElement;
  const paint = canvas.getContext("2d");
  // Keys, typing in other languages and pasting go through this field.
  const keys = h("textarea", {
    class: "browser-keys",
    ariaLabel: "Web page",
    autocomplete: "off",
    spellcheck: false,
  }) as HTMLTextAreaElement;
  keys.setAttribute("autocapitalize", "off");
  keys.setAttribute("autocorrect", "off");
  const overlayText = h("p", { class: "browser-overlay-text" });
  const overlayAction = h("button", { class: "btn btn-primary", type: "button", hidden: true });
  const overlay = h("div", { class: "browser-overlay" }, h("div", { class: "browser-overlay-card" }, overlayText, overlayAction));
  const page = h("div", { class: "browser-page" }, canvas, keys, overlay);
  ctx.root.append(tabRow, toolbar, page);

  function toolButton(icon: string, label: string, onClick: () => void): HTMLButtonElement {
    return h("button", { class: "browser-icon-btn", type: "button", title: label, ariaLabel: label, onClick }, iconEl(icon, 18));
  }

  function activeTab(): TabInfo | undefined {
    return tabs.find((tab) => tab.id === active);
  }

  function focusPage(): void {
    keys.focus({ preventScroll: true });
  }

  function showOverlay(text: string, action?: { label: string; run: () => void }): void {
    overlay.hidden = false;
    overlayText.textContent = text;
    overlayAction.hidden = !action;
    if (action) {
      overlayAction.textContent = action.label;
      overlayAction.onclick = action.run;
    }
  }

  function hideOverlay(): void {
    overlay.hidden = true;
  }

  // ------------------------------------------------------------- socket
  function send(message: Record<string, unknown>): void {
    if (socket && socket.readyState === WebSocket.OPEN) socket.send(JSON.stringify(message));
  }

  function pageSize(): { width: number; height: number } {
    const rect = page.getBoundingClientRect();
    return { width: Math.max(1, Math.round(rect.width)), height: Math.max(1, Math.round(rect.height)) };
  }

  function connect(): void {
    stopped = false;
    showOverlay(privateWindow ? "Opening a private window…" : "Starting the browser…");
    const ws = new WebSocket(socketUrl());
    ws.binaryType = "blob";
    socket = ws;
    let opened = false;
    ws.onopen = () => {
      opened = true;
      const size = pageSize();
      let timezone = "";
      try {
        timezone = Intl.DateTimeFormat().resolvedOptions().timeZone ?? "";
      } catch {
        timezone = "";
      }
      ws.send(
        JSON.stringify({
          type: "start",
          csrf: ctx.api.getCsrfToken(),
          private: privateWindow,
          width: size.width,
          height: size.height,
          language: navigator.language || "en-US",
          ...(timezone ? { timezone } : {}),
        }),
      );
    };
    ws.onmessage = (event: MessageEvent) => {
      if (event.data instanceof Blob) {
        void drawFrame(event.data);
        return;
      }
      let message: Record<string, unknown>;
      try {
        message = JSON.parse(String(event.data)) as Record<string, unknown>;
      } catch {
        return;
      }
      onMessage(message);
    };
    ws.onclose = () => {
      if (socket !== ws) return;
      socket = null;
      if (lifecycle.isDisposed || stopped) return;
      if (opened && retries < RETRIES) {
        retries += 1;
        showOverlay("Connecting to the browser again…");
        lifecycle.setTimeout(connect, 1500 * retries);
        return;
      }
      showOverlay("The connection to the browser ended.", { label: "Connect again", run: () => { retries = 0; connect(); } });
    };
  }

  let drawing = false;
  let nextFrame: Blob | null = null;
  async function drawFrame(blob: Blob): Promise<void> {
    if (drawing) {
      nextFrame = blob;
      return;
    }
    drawing = true;
    try {
      let current: Blob | null = blob;
      while (current) {
        nextFrame = null;
        const bitmap = await createImageBitmap(current);
        if (canvas.width !== bitmap.width || canvas.height !== bitmap.height) {
          canvas.width = bitmap.width;
          canvas.height = bitmap.height;
        }
        paint?.drawImage(bitmap, 0, 0);
        bitmap.close();
        current = nextFrame;
      }
      if (tabs.length > 0) hideOverlay();
    } catch {
      // A picture that does not decode: the next one replaces it.
    } finally {
      drawing = false;
    }
  }

  function onMessage(message: Record<string, unknown>): void {
    switch (message.type) {
      case "starting":
        showOverlay(privateWindow ? "Opening a private window…" : "Starting the browser…");
        break;
      case "tabs": {
        retries = 0;
        tabs = Array.isArray(message.tabs) ? (message.tabs as TabInfo[]) : [];
        active = typeof message.active === "string" ? message.active : null;
        const size = message.viewport as { width?: number; height?: number } | undefined;
        if (size && typeof size.width === "number" && typeof size.height === "number") viewport = { width: size.width, height: size.height };
        if (firstUrl && tabs.length > 0) {
          const url = firstUrl;
          // Opened with an address (another app's link): once, in a new tab.
          (params as { url?: unknown }).url = undefined;
          send({ type: "newTab", url });
        }
        renderTabs();
        break;
      }
      case "dialog":
        if (message.open === true) void answerDialog(message);
        break;
      case "chooser":
        if (message.open === true) void chooseFiles(message.multiple === true);
        break;
      case "downloads":
        downloads = Array.isArray(message.items) ? (message.items as Download[]) : [];
        renderDownloads();
        break;
      case "notice":
        if (typeof message.text === "string") ctx.toast.info(message.text);
        break;
      case "clipboard":
        if (typeof message.text === "string" && message.text) void navigator.clipboard?.writeText(message.text).catch(() => undefined);
        break;
      case "stopped":
        stopped = true;
        tabs = [];
        renderTabs();
        showOverlay(typeof message.text === "string" ? message.text : "The browser stopped.", {
          label: "Start again",
          run: () => {
            retries = 0;
            connect();
          },
        });
        break;
      case "error":
        stopped = true;
        showOverlay(typeof message.message === "string" ? message.message : "The browser could not start.", {
          label: "Try again",
          run: () => {
            retries = 0;
            connect();
          },
        });
        break;
      default:
        break;
    }
  }

  // ------------------------------------------------------------- tabs
  function renderTabs(): void {
    tabStrip.replaceChildren(
      ...tabs.map((tab) => {
        const label = tabLabel(tab);
        const close = h(
          "button",
          {
            class: "browser-tab-close",
            type: "button",
            title: "Close tab",
            ariaLabel: `Close ${label}`,
            onClick: (event: MouseEvent) => {
              event.stopPropagation();
              send({ type: "closeTab", id: tab.id });
            },
          },
          iconEl("close", 12),
        );
        const item = h(
          "div",
          {
            class: `browser-tab${tab.id === active ? " is-active" : ""}${tab.loading ? " is-loading" : ""}`,
            role: "tab",
            title: tab.url ? `${label}\n${tab.url}` : label,
            ariaSelected: tab.id === active,
            tabIndex: 0,
            onClick: () => send({ type: "switchTab", id: tab.id }),
            onKeyDown: (event: KeyboardEvent) => {
              if (event.key === "Enter" || event.key === " ") {
                event.preventDefault();
                send({ type: "switchTab", id: tab.id });
              }
            },
          },
          h("span", { class: "browser-tab-dot" }),
          h("span", { class: "browser-tab-title" }, label),
          close,
        );
        item.addEventListener("auxclick", (event) => {
          if (event.button === 1) send({ type: "closeTab", id: tab.id });
        });
        return item;
      }),
    );
    newTabButton.disabled = tabs.length >= 10;
    const tab = activeTab();
    backButton.disabled = !tab?.back;
    forwardButton.disabled = !tab?.forward;
    reloadButton.replaceChildren(iconEl(tab?.loading ? "close" : "refresh", 18));
    reloadButton.title = tab?.loading ? "Stop" : "Reload";
    reloadButton.setAttribute("aria-label", reloadButton.title);
    if (document.activeElement !== address) address.value = shownAddress(tab?.url ?? "");
    const https = (tab?.url ?? "").startsWith("https://");
    secure.replaceChildren(iconEl(https ? "lock" : "search", 14));
    secure.title = https ? "Secure connection" : "";
    const title = tab ? tabLabel(tab) : "Browser";
    ctx.setTitle(privateWindow ? `${title} – Private` : title === "Browser" ? title : `${title} – Browser`);
    if (tab?.crashed) {
      showOverlay("This tab stopped working.", { label: "Reload", run: () => send({ type: "reload" }) });
    } else if (!stopped && tabs.length > 0 && overlayText.textContent === "This tab stopped working.") {
      hideOverlay();
    }
  }

  // ------------------------------------------------------------- downloads
  function renderDownloads(): void {
    const running = downloads.filter((d) => d.state === "progress" || d.state === "saving").length;
    downloadsButton.hidden = downloads.length === 0;
    downloadsBadge.hidden = running === 0;
    downloadsBadge.textContent = String(running);
    downloadsButton.classList.toggle("is-busy", running > 0);
  }

  function downloadLine(d: Download): string {
    switch (d.state) {
      case "progress":
        return d.total ? `${formatBytes(d.received ?? 0)} of ${formatBytes(d.total)}` : `${formatBytes(d.received ?? 0)}`;
      case "saving":
        return "Saving to Downloads…";
      case "done":
        return `Saved to Downloads · ${formatBytes(d.total ?? 0)}`;
      case "canceled":
        return "Canceled";
      default:
        return d.message ?? "This download stopped.";
    }
  }

  function showDownloads(): void {
    const rect = downloadsButton.getBoundingClientRect();
    const items: ContextMenuEntry[] = downloads.map((d) => ({
      label: d.name,
      icon: d.state === "done" ? "file" : "download",
      hint: downloadLine(d),
      disabled: d.state !== "done",
      onClick: () => ctx.openApp("files", { path: "/Downloads" }),
    }));
    items.push("separator", { label: "Open the Downloads folder", icon: "folder", onClick: () => ctx.openApp("files", { path: "/Downloads" }) });
    contextMenu(rect.left, rect.bottom, items, { ariaLabel: "Downloads", anchor: downloadsButton });
  }

  // ------------------------------------------------------------- menu
  function showMenu(): void {
    const rect = menuButton.getBoundingClientRect();
    const items: ContextMenuEntry[] = [
      { label: "New tab", icon: "plus", disabled: tabs.length >= 10, onClick: () => send({ type: "newTab" }) },
    ];
    if (!privateWindow) {
      items.push({ label: "New private window", icon: "lock", hint: "Keeps no history, cookies or sign-ins", onClick: () => ctx.openApp("browser", { private: true }) });
    }
    items.push("separator");
    for (const option of SEARCH_ENGINES) {
      items.push({
        label: `Search with ${option.label}`,
        checked: option.id === engine,
        onClick: () => {
          engine = option.id as SearchEngine;
          localStorage.setItem(SEARCH_KEY, engine);
        },
      });
    }
    items.push("separator");
    if (!privateWindow) {
      items.push({ label: "Clear browsing data…", icon: "trash", onClick: () => void clearData() });
    }
    items.push({ label: privateWindow ? "Close the private window" : "Close the browser", icon: "stop", hint: "Stops Chrome on the server", onClick: () => send({ type: "quit" }) });
    contextMenu(rect.right - 260, rect.bottom, items, { ariaLabel: "Browser menu", anchor: menuButton });
  }

  async function clearData(): Promise<void> {
    const ok = await confirmDialog({
      title: "Clear browsing data?",
      message: "This signs you out of every site and removes your history, cookies and cache in the Browser. Your files stay.",
      confirmLabel: "Clear",
      danger: true,
      within: ctx.root,
    });
    if (!ok) return;
    try {
      await ctx.api.post("/api/browser/clear", {});
      ctx.toast.success("Your browsing data is cleared.");
    } catch (error) {
      ctx.toast.error(error instanceof Error ? error.message : "The browsing data could not be cleared.");
    }
  }

  // ------------------------------------------------------------- dialogs and files
  async function answerDialog(message: Record<string, unknown>): Promise<void> {
    if (dialogOpen) return;
    dialogOpen = true;
    let site = "This page";
    try {
      site = new URL(String(message.url ?? "")).host || site;
    } catch {
      // keep "This page"
    }
    const text = typeof message.message === "string" ? message.message : "";
    try {
      switch (message.kind) {
        case "prompt": {
          const value = await promptDialog({
            title: `${site} asks`,
            label: text || "Your answer",
            value: typeof message.defaultPrompt === "string" ? message.defaultPrompt : "",
            confirmLabel: "OK",
            within: ctx.root,
          });
          send({ type: "dialog", accept: value !== null, ...(value !== null ? { text: value } : {}) });
          break;
        }
        case "confirm": {
          const ok = await confirmDialog({ title: `${site} asks`, message: text, confirmLabel: "OK", within: ctx.root });
          send({ type: "dialog", accept: ok });
          break;
        }
        case "beforeunload": {
          const ok = await confirmDialog({
            title: "Leave this page?",
            message: "Changes you made may not be saved.",
            confirmLabel: "Leave",
            cancelLabel: "Stay",
            within: ctx.root,
          });
          send({ type: "dialog", accept: ok });
          break;
        }
        default: {
          await confirmDialog({ title: `${site} says`, message: text, confirmLabel: "OK", cancelLabel: "Close", within: ctx.root });
          send({ type: "dialog", accept: true });
        }
      }
    } finally {
      dialogOpen = false;
      focusPage();
    }
  }

  let choosing = false;
  async function chooseFiles(multiple: boolean): Promise<void> {
    if (choosing) return;
    choosing = true;
    try {
      const entries = await pickFiles(ctx, lifecycle, {
        title: multiple ? "Choose files to upload" : "Choose a file to upload",
        confirmLabel: "Upload",
        startPath: "/",
        accept: "",
        multiple,
      });
      if (entries && entries.length > 0) send({ type: "files", paths: entries.map((entry) => entry.path) });
      else send({ type: "cancelFiles" });
    } finally {
      choosing = false;
      focusPage();
    }
  }

  // ------------------------------------------------------------- input
  function point(event: { clientX: number; clientY: number }): { x: number; y: number } {
    const rect = canvas.getBoundingClientRect();
    const sx = viewport.width / Math.max(1, rect.width);
    const sy = viewport.height / Math.max(1, rect.height);
    return { x: (event.clientX - rect.left) * sx, y: (event.clientY - rect.top) * sy };
  }

  const BUTTONS = ["left", "middle", "right", "back", "forward"];
  let touch: { id: number; x: number; y: number; lastY: number; lastX: number; scrolled: boolean } | null = null;

  function mouse(kind: "down" | "up" | "move" | "wheel", event: PointerEvent | WheelEvent | MouseEvent, extra: Record<string, unknown> = {}): void {
    const at = point(event);
    send({
      type: "mouse",
      kind,
      x: at.x,
      y: at.y,
      buttons: event.buttons,
      modifiers: modifiers(event, mac),
      ...extra,
    });
  }

  canvas.addEventListener("pointerdown", (event) => {
    focusPage();
    event.preventDefault();
    if (event.pointerType === "touch") {
      touch = { id: event.pointerId, x: event.clientX, y: event.clientY, lastX: event.clientX, lastY: event.clientY, scrolled: false };
      return;
    }
    canvas.setPointerCapture(event.pointerId);
    mouse("down", event, { button: BUTTONS[event.button] ?? "left", clicks: Math.max(1, event.detail || 1) });
  });
  canvas.addEventListener("pointermove", (event) => {
    if (event.pointerType === "touch") {
      if (!touch || touch.id !== event.pointerId) return;
      const dx = touch.lastX - event.clientX;
      const dy = touch.lastY - event.clientY;
      if (!touch.scrolled && Math.hypot(event.clientX - touch.x, event.clientY - touch.y) > 8) touch.scrolled = true;
      if (touch.scrolled) {
        mouse("wheel", event, { dx, dy });
        touch.lastX = event.clientX;
        touch.lastY = event.clientY;
      }
      return;
    }
    const at = point(event);
    pendingMove = { x: at.x, y: at.y, buttons: event.buttons, modifiers: modifiers(event, mac) };
    if (!moveFrame) {
      moveFrame = lifecycle.frame(() => {
        moveFrame = 0;
        if (pendingMove) send({ type: "mouse", kind: "move", ...pendingMove });
        pendingMove = null;
      });
    }
  });
  canvas.addEventListener("pointerup", (event) => {
    if (event.pointerType === "touch") {
      if (touch && touch.id === event.pointerId && !touch.scrolled) {
        mouse("down", event, { button: "left", buttons: 1, clicks: 1 });
        mouse("up", event, { button: "left", buttons: 0, clicks: 1 });
      }
      touch = null;
      return;
    }
    mouse("up", event, { button: BUTTONS[event.button] ?? "left", clicks: Math.max(1, event.detail || 1) });
  });
  canvas.addEventListener("pointercancel", () => {
    touch = null;
  });
  canvas.addEventListener(
    "wheel",
    (event) => {
      event.preventDefault();
      const pageHeight = canvas.getBoundingClientRect().height;
      mouse("wheel", event, {
        dx: wheelPixels(event.deltaX, event.deltaMode, pageHeight),
        dy: wheelPixels(event.deltaY, event.deltaMode, pageHeight),
      });
    },
    { passive: false },
  );
  canvas.addEventListener("contextmenu", (event) => event.preventDefault());

  function key(kind: "down" | "up", event: KeyboardEvent): void {
    const text = kind === "down" ? keyText(event, mac) : undefined;
    send({
      type: "key",
      kind,
      key: event.key,
      code: event.code,
      keyCode: event.keyCode,
      modifiers: modifiers(event, mac),
      repeat: event.repeat,
      location: event.location,
      ...(text ? { text } : {}),
    });
  }

  keys.addEventListener("keydown", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    const command = mac ? event.metaKey : event.ctrlKey;
    const letter = event.key.toLowerCase();
    if (command && letter === "v") return; // the paste event sends the text
    if (command && letter === "l") {
      event.preventDefault();
      address.focus();
      return;
    }
    event.preventDefault();
    key("down", event);
    if (command && (letter === "c" || letter === "x")) send({ type: "copy" });
  });
  keys.addEventListener("keyup", (event) => {
    if (event.isComposing || event.keyCode === 229) return;
    const command = mac ? event.metaKey : event.ctrlKey;
    if (command && event.key.toLowerCase() === "v") return;
    event.preventDefault();
    key("up", event);
  });
  keys.addEventListener("paste", (event) => {
    event.preventDefault();
    const text = event.clipboardData?.getData("text/plain") ?? "";
    if (text) send({ type: "text", text });
  });
  keys.addEventListener("compositionend", (event) => {
    if (event.data) send({ type: "text", text: event.data });
    keys.value = "";
  });
  keys.addEventListener("input", (event) => {
    const input = event as InputEvent;
    if (input.isComposing) return;
    // Typing that skipped key events (phones' keyboards): send what arrived.
    if (input.inputType === "deleteContentBackward") {
      for (const kind of ["down", "up"]) send({ type: "key", kind, key: "Backspace", code: "Backspace", keyCode: 8, modifiers: 0 });
    }
    const typed = keys.value;
    keys.value = "";
    if (typed) send({ type: "text", text: typed });
  });

  // ------------------------------------------------------------- size
  let resizeTimer = 0;
  const observer = new ResizeObserver(() => {
    lifecycle.clearTimeout(resizeTimer);
    resizeTimer = lifecycle.setTimeout(() => send({ type: "resize", ...pageSize() }), 120);
  });
  observer.observe(page);
  lifecycle.add(() => observer.disconnect());
  lifecycle.add(() => {
    const ws = socket;
    socket = null;
    ws?.close();
  });

  connect();

  return {
    destroy() {
      lifecycle.dispose();
    },
  };
}
