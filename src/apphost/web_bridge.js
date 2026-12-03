// RAST's side of a web page window, inside the page's sandboxed frame
// (served in the page by `/api/appweb`). It runs before the page's own
// modules and joins the RAST window to the page:
// - files: the page's file pickers choose from the person's RAST files (File
//   Station) and its downloads are saved there, so any web page app opens
//   and saves RAST files with its own Open and Save;
// - the app's own files (its WebAssembly) come from the window, which keeps
//   them in the browser's cache: the browser caches nothing for this frame,
//   so every start downloaded the whole app again;
// - fonts: the fonts installed on "this computer" (`queryLocalFonts`) are
//   the ones RAST keeps for the apps, so WordCraft draws Word's and Google
//   Docs' fonts;
// - an app that follows ArtCraft's Craft web host contract (craft-web-host,
//   craft-web-api) runs in same-document host mode (`data-host="page"` on
//   its canvas): it takes documents from RAST and hands it what it saves, in
//   place of the browser's file dialogs and downloads;
// - its page command API (`window.<app>.request`) answers RAST's requests,
//   so other apps (RAST AI) can work in it (RAST opens the page with
//   `?control`, which turns it on in the apps that wait for it).
// Any web page app may follow the contract: its element with an id and
// `data-rast-app` (the app's name, or the id) stands for the canvas, and
// its `ready` event says it started (a Craft app's is Trunk's start event).
// Messages go only to and from the RAST page that frames this one.
(() => {
  "use strict";
  const parent = window.parent;
  if (parent === window) return;
  // The frame's own origin is opaque; its address is RAST's.
  const rast = location.origin;

  const post = (message, transfer = []) => {
    try {
      parent.postMessage({ rastWeb: 1, ...message }, rast, transfer);
    } catch {
      // Something the browser cannot copy: send it as JSON.
      parent.postMessage({ rastWeb: 1, ...JSON.parse(JSON.stringify(message)) }, rast);
    }
  };

  // ---------------------------------------------------------------- files
  // A file input opens the window's File Station picker in place of the
  // browser's file dialog: the window says it opened it (`pick-open`), then
  // answers `picked` with the files the person chose, which fill the input
  // as a choice in the browser's dialog would (`input`, `change`), or with
  // none (`cancel`). Folder inputs keep the browser's dialog. A window that
  // does not say it opened a picker is a RAST page loaded before this script:
  // it is asked to tell the person to reload (`failed`, shown by every RAST
  // window), and the page's files stay RAST's.
  const native = {
    click: HTMLInputElement.prototype.click,
    showPicker: HTMLInputElement.prototype.showPicker,
    follow: HTMLAnchorElement.prototype.click,
  };
  const picks = new Map();
  let nextPick = 1;
  let picking = false;
  const choosesFiles = (input) =>
    input instanceof HTMLInputElement && input.type === "file" && !input.disabled && !input.webkitdirectory;
  const choose = (input) =>
    new Promise((resolve) => {
      const id = nextPick++;
      const unanswered = setTimeout(() => {
        picks.delete(id);
        resolve(null);
      }, 2000);
      picks.set(id, { resolve, unanswered });
      post({ kind: "pick", id, accept: String(input.accept || ""), multiple: Boolean(input.multiple) });
    });
  const fill = async (input) => {
    if (picking) {
      // One picker at a time: a second one ends as the person closing it.
      input.dispatchEvent(new Event("cancel", { bubbles: true }));
      return;
    }
    picking = true;
    try {
      const files = await choose(input);
      if (files === null) {
        post({ kind: "failed", error: "Reload RAST's page (F5) to open your File Station files here." });
        input.dispatchEvent(new Event("cancel", { bubbles: true }));
        return;
      }
      if (files.length === 0) {
        input.dispatchEvent(new Event("cancel", { bubbles: true }));
        return;
      }
      const list = new DataTransfer();
      for (const file of input.multiple ? files : files.slice(0, 1)) list.items.add(file);
      input.files = list.files;
      input.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
      input.dispatchEvent(new Event("change", { bubbles: true }));
    } finally {
      picking = false;
    }
  };
  HTMLInputElement.prototype.click = function click() {
    if (!choosesFiles(this)) return native.click.call(this);
    void fill(this);
  };
  if (typeof native.showPicker === "function") {
    HTMLInputElement.prototype.showPicker = function showPicker() {
      if (!choosesFiles(this)) return native.showPicker.call(this);
      void fill(this);
    };
  }
  // A download (a link to the page's own bytes) is handed to the window,
  // which saves it in the folder the person picks.
  const downloads = (anchor) =>
    anchor instanceof HTMLAnchorElement && anchor.hasAttribute("download") && /^(blob|data):/i.test(anchor.href);
  const hand = (anchor) => {
    const name = anchor.getAttribute("download") || "Download";
    fetch(anchor.href)
      .then((response) => response.arrayBuffer())
      .then(
        (bytes) => post({ kind: "save", name, bytes, download: true }, [bytes]),
        (error) => post({ kind: "failed", error: `${name} could not be handed over: ${String((error && error.message) || error)}` }),
      );
  };
  HTMLAnchorElement.prototype.click = function click() {
    if (!downloads(this)) return native.follow.call(this);
    hand(this);
  };
  // The same for a click on the page (a file input, its label, a link).
  addEventListener(
    "click",
    (event) => {
      if (event.defaultPrevented) return;
      const target = event.target;
      if (choosesFiles(target)) {
        event.preventDefault();
        void fill(target);
        return;
      }
      const anchor = target instanceof Element ? target.closest("a") : null;
      if (downloads(anchor)) {
        event.preventDefault();
        hand(anchor);
      }
    },
    true,
  );
  const pickOpen = (message) => {
    const pick = picks.get(message.id);
    if (pick) clearTimeout(pick.unanswered);
  };
  const picked = (message) => {
    const pick = picks.get(message.id);
    if (!pick) return;
    picks.delete(message.id);
    clearTimeout(pick.unanswered);
    const resolve = pick.resolve;
    const files = Array.isArray(message.files) ? message.files : [];
    resolve(
      files
        .filter((file) => file && typeof file.name === "string" && file.bytes instanceof ArrayBuffer)
        .map(
          (file) =>
            new File([file.bytes], file.name, {
              type: typeof file.type === "string" ? file.type : "",
              lastModified: Number.isFinite(file.lastModified) ? file.lastModified : Date.now(),
            }),
        ),
    );
  };

  // ---------------------------------------------------- the app's files
  // The page's fetches of files in its own folder (`/api/appweb/<key>/…`,
  // fixed for the app's version; not its pages) ask the window (`fetch`),
  // which says it has them in hand (`fetch-open`) and answers with the bytes
  // (`fetched`) from the browser's cache for RAST's address, filled on the
  // first start. Only a window that names the frame with `files` does
  // (RAST's own; RAST AI's windows on the server fetch for themselves); one
  // that does not say so in time, or cannot fetch the file, leaves it to the
  // network.
  const servesFiles = (() => {
    try {
      const name = window.name;
      return name.startsWith("rast-storage:") && JSON.parse(name.slice("rast-storage:".length)).files === 1;
    } catch {
      return false;
    }
  })();
  const own = servesFiles ? /^\/api\/appweb\/[^/]+\//.exec(location.pathname) : null;
  const fetches = new Map();
  let nextFetch = 1;
  const nativeFetch = window.fetch;
  const fromWindow = (url) =>
    new Promise((resolve) => {
      const id = nextFetch++;
      const unanswered = setTimeout(() => {
        fetches.delete(id);
        resolve(null);
      }, 3000);
      fetches.set(id, { resolve, unanswered });
      post({ kind: "fetch", id, url });
    });
  const ownFile = (input, init) => {
    if (!own) return null;
    const request = typeof Request === "function" && input instanceof Request ? input : null;
    const method = String((init && init.method) || (request && request.method) || "GET").toUpperCase();
    if (method !== "GET") return null;
    let url;
    try {
      url = new URL(request ? request.url : String(input), location.href);
    } catch {
      return null;
    }
    if (url.origin !== location.origin || url.search || !url.pathname.startsWith(own[0])) return null;
    if (/\.html?$/i.test(url.pathname)) return null;
    return url.origin + url.pathname;
  };
  if (typeof nativeFetch === "function") {
    window.fetch = function fetch(input, init) {
      const url = ownFile(input, init);
      if (!url) return nativeFetch.call(window, input, init);
      return fromWindow(url).then((response) => response || nativeFetch.call(window, input, init));
    };
  }
  const fetchOpen = (message) => {
    const waiting = fetches.get(message.id);
    if (waiting) clearTimeout(waiting.unanswered);
  };
  const fetched = (message) => {
    const waiting = fetches.get(message.id);
    if (!waiting) return;
    fetches.delete(message.id);
    clearTimeout(waiting.unanswered);
    if (message.ok !== true || !(message.bytes instanceof ArrayBuffer)) {
      waiting.resolve(null);
      return;
    }
    const type = typeof message.type === "string" && message.type ? message.type : "application/octet-stream";
    waiting.resolve(new Response(message.bytes, { status: 200, headers: { "Content-Type": type } }));
  };

  // ---------------------------------------------------------------- fonts
  // The fonts installed on "this computer" are the ones RAST keeps for the
  // apps (`/api/fonts`): `queryLocalFonts` asks the window for the list
  // (`fonts`, answered by `fonts-list`) and a font's `blob()` for its bytes
  // (`font`, answered by `font-bytes`), which the window keeps in the
  // browser's cache. A window that does not answer (a RAST page loaded
  // before this script) leaves the browser's own, which denies a sandboxed
  // frame.
  const nativeLocalFonts = typeof window.queryLocalFonts === "function" ? window.queryLocalFonts.bind(window) : null;
  const fontAsks = new Map();
  let nextFontAsk = 1;
  const askFonts = (message, limitMs) =>
    new Promise((resolve) => {
      const id = nextFontAsk++;
      const unanswered = setTimeout(() => {
        fontAsks.delete(id);
        resolve(null);
      }, limitMs);
      fontAsks.set(id, { resolve, unanswered });
      post({ ...message, id });
    });
  const fontAnswer = (message) => {
    const waiting = fontAsks.get(message.id);
    if (!waiting) return;
    fontAsks.delete(message.id);
    clearTimeout(waiting.unanswered);
    waiting.resolve(message);
  };
  const text = (value) => (typeof value === "string" ? value : "");
  window.queryLocalFonts = async function queryLocalFonts(options) {
    const answer = await askFonts({ kind: "fonts" }, 10000);
    if (!answer || answer.ok !== true || !Array.isArray(answer.fonts)) {
      if (nativeLocalFonts) return nativeLocalFonts(options);
      throw new DOMException("Local font access was denied.", "NotAllowedError");
    }
    const names = options && Array.isArray(options.postscriptNames) ? new Set(options.postscriptNames.map(String)) : null;
    return answer.fonts
      .filter((font) => font && text(font.file) && text(font.postscriptName))
      .filter((font) => !names || names.has(font.postscriptName))
      .map((font) =>
        Object.freeze({
          family: text(font.family),
          fullName: text(font.fullName),
          postscriptName: font.postscriptName,
          style: text(font.style),
          blob: async () => {
            const got = await askFonts({ kind: "font", file: font.file }, 120000);
            if (!got || got.ok !== true || !(got.bytes instanceof ArrayBuffer)) {
              throw new DOMException(`${text(font.fullName) || font.file} could not be read`, "NotReadableError");
            }
            return new Blob([got.bytes], { type: text(got.type) });
          },
        }),
      );
  };

  // ----------------------------------------------------------- the app
  const canvas = document.querySelector("canvas[id]") || document.querySelector("[data-rast-app][id]");
  // The contract names events and the API after the app: `wordcraft_canvas`
  // and `pdfcraft` are WordCraft's and PdfCraft's canvases.
  const app = canvas ? (canvas.getAttribute("data-rast-app") || canvas.id).replace(/_canvas$/, "") : "";
  if (canvas) {
    const parentMode = new URLSearchParams(location.search).has("host");
    if (!parentMode && !canvas.hasAttribute("data-host")) canvas.setAttribute("data-host", "page");
  }

  let ready = false;
  const api = () => {
    const found = app ? window[app] : null;
    return found && typeof found.request === "function" ? found : null;
  };
  // The page's modules ran (Trunk's start event): what the app offers now is
  // what it offers.
  let started = false;
  let told = "";
  const hello = () => {
    if (!canvas) return;
    const state = JSON.stringify([started, ready, Boolean(api())]);
    if (state === told) return;
    told = state;
    post({ kind: "hello", app, started, documents: ready, commands: Boolean(api()) });
  };

  const fields = {
    ready: ["version", "appVersion"],
    save: ["name", "bytes", "id", "saveAs"],
    dirty: ["dirty"],
    failed: ["error", "id"],
    notify: ["title", "body", "kind", "persist", "actionParams"],
  };

  // Convenience helper for any web page app (including apps without custom
  // canvas events) to post a RAST desktop notification.
  window.rastNotify = (detail) => {
    const payload =
      typeof detail === "string"
        ? { title: detail }
        : detail && typeof detail === "object"
          ? detail
          : null;
    if (!payload || !payload.title) return;
    post({
      kind: "notify",
      title: String(payload.title),
      body: payload.body ? String(payload.body) : "",
      level: payload.kind ? String(payload.kind) : "info",
      persist: payload.persist !== false,
      ...(payload.actionParams !== undefined ? { actionParams: payload.actionParams } : {}),
    });
  };
  if (canvas) {
    for (const [kind, keys] of Object.entries(fields)) {
      canvas.addEventListener(`${app}:${kind}`, (event) => {
        const detail = event.detail || {};
        const message = { kind };
        for (const key of keys) {
          if (detail[key] === undefined) continue;
          if (kind === "notify" && key === "kind") message.level = detail[key];
          else message[key] = detail[key];
        }
        if (kind === "ready") {
          ready = true;
          started = true;
        }
        post(message);
        if (kind === "ready") hello();
      });
    }
  }

  // An app that reads its page requests while it draws (eframe's apps draw
  // only when something happens) answers once it draws again: while a request
  // waits, wake it with `popstate`, which eframe draws on and which changes
  // nothing (PdfCraft 0.23 queues requests without waking itself).
  const wake = () => {
    try {
      dispatchEvent(new PopStateEvent("popstate", { state: history.state }));
    } catch {
      // A page without history: nothing to wake.
    }
  };

  addEventListener("message", (event) => {
    if (event.source !== parent || event.origin !== rast) return;
    const message = event.data;
    if (!message || message.rastWeb !== 1) return;
    if (message.kind === "pick-open") {
      pickOpen(message);
    } else if (message.kind === "fetch-open") {
      fetchOpen(message);
    } else if (message.kind === "fetched") {
      fetched(message);
    } else if (message.kind === "picked") {
      picked(message);
    } else if (message.kind === "fonts-list" || message.kind === "font-bytes") {
      fontAnswer(message);
    } else if (!canvas) {
      // The rest is for an app that follows the contract.
    } else if (message.kind === "open") {
      canvas.dispatchEvent(new CustomEvent(`${app}:open`, { detail: { name: String(message.name), bytes: message.bytes } }));
    } else if (message.kind === "saved") {
      canvas.dispatchEvent(new CustomEvent(`${app}:saved`, { detail: { id: message.id } }));
    } else if (message.kind === "request") {
      const id = message.id;
      const target = api();
      if (!target) {
        post({ kind: "reply", id, ok: false, error: "this app takes no commands" });
        return;
      }
      let wakes = 0;
      const waking = setInterval(() => {
        wakes += 1;
        wake();
        if (wakes >= 240) clearInterval(waking);
      }, 250);
      const asked = Promise.resolve().then(() => target.request(String(message.method), message.params ?? {}));
      // At once too: a page in the background runs its timers seldom.
      queueMicrotask(wake);
      asked
        .finally(() => clearInterval(waking))
        .then(
          (result) => post({ kind: "reply", id, ok: true, result: result === undefined ? null : result }),
          (error) => post({ kind: "reply", id, ok: false, error: String((error && error.message) || error) }),
        );
    } else if (message.kind === "hello") {
      told = "";
      hello();
    }
  });

  // The person's own clicks and keys in the page (not the app's events, nor
  // RAST AI's, which the app takes through its command API): RAST AI waits
  // until they pause before its next step in this window.
  let lastActivity = 0;
  const activity = (event) => {
    if (!event.isTrusted) return;
    const now = Date.now();
    if (now - lastActivity < 300) return;
    lastActivity = now;
    post({ kind: "activity" });
  };
  addEventListener("pointerdown", activity, { capture: true, passive: true });
  addEventListener("keydown", activity, { capture: true, passive: true });

  if (!canvas) return;
  // Say at once that an app that follows the contract is starting (the
  // window shows its cover until it runs).
  hello();
  // The app installs its API while it starts; say what it offers once it
  // runs, and keep looking for a while after.
  addEventListener("TrunkApplicationStarted", () => {
    started = true;
    hello();
  });
  let looks = 0;
  const look = setInterval(() => {
    looks += 1;
    hello();
    if ((ready && api()) || looks >= 240) clearInterval(look);
  }, 500);
})();
