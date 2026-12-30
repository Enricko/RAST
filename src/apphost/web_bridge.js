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
// - links to websites open from the window, in RAST's web browser or in a tab
//   of the person's own: a tab opened from this frame would be as closed off
//   as the frame is;
// - AutoSave in the app's own place: WordCraft's AutoSave switch (locked in
//   a browser) turns RAST's autosave on and off;
// - an app that follows ArtCraft's Craft web host contract (craft-web-host,
//   craft-web-api) runs in same-document host mode (`data-host="page"` on
//   its canvas): it takes documents from RAST and hands it what it saves, in
//   place of the browser's file dialogs and downloads;
// - pointers: while somebody else is on the same desktop, the page's pointer
//   is told to RAST, which shows it to them;
// - helpers: an app in RAST's page that shows or works the whole desktop (RAST
//   Remote) runs a module of its own in here (`run`), with a port to speak over;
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
  // An address outside RAST, for the window to open.
  const website = (address) => {
    try {
      const url = new URL(address, document.baseURI);
      return /^https?:$/.test(url.protocol) && url.origin !== rast ? url.href : "";
    } catch {
      return "";
    }
  };
  const open = window.open;
  window.open = (address, target, features) => {
    const url = /\b(noopener|noreferrer)\b/i.test(features || "") ? website(address) : "";
    if (!url) return open.call(window, address, target, features);
    post({ kind: "link", url, own: false });
    return null;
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
      const anchor = target instanceof Element ? target.closest("a[href]") : null;
      if (downloads(anchor)) {
        event.preventDefault();
        hand(anchor);
      } else if (anchor && website(anchor.href)) {
        event.preventDefault();
        post({ kind: "link", url: website(anchor.href), own: event.metaKey || event.ctrlKey || event.shiftKey });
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

  // ------------------------------------------------- AutoSave in the app
  // WordCraft's own AutoSave switch (in its title bar) stays locked in a
  // browser, where WordCraft writes no files. RAST's window keeps the
  // document's file and saves it, so its AutoSave takes that place: the
  // bridge finds the switch in a picture of the app (`screenshot()`),
  // wherever the app's language, theme and size put it, and lays RAST's
  // switch over it, with the app's own label in the app's colours. The
  // window says whether it offers AutoSave and whether it is on
  // (`autosave`); a click says what the person chose (`autosave-set`); the
  // bridge says whether it found the place (`autosave-placed`), and the
  // window keeps a switch in its own title bar when it did not. The app's
  // File screen and Focus mode hide it, as they hide the app's.
  const appAutosave = (() => {
    if (app !== "wordcraft" || !canvas) return null;
    let offered = false;
    let on = false;
    let spot = null;
    let state = null;
    let signature = "";
    let locating = false;
    let said = null;
    let element = null;
    const ACCENT = [59, 91, 219];
    const differ = (a, b) => Math.abs(a[0] - b[0]) + Math.abs(a[1] - b[1]) + Math.abs(a[2] - b[2]);
    const rgb = (c) => `rgb(${c[0]}, ${c[1]}, ${c[2]})`;
    const tell = (placed) => {
      if (said === placed) return;
      said = placed;
      post({ kind: "autosave-placed", placed });
    };
    // The switch in the top rows of the app's picture: its knob is the first
    // even disc of one colour (as tall as wide) in the title bar's middle row;
    // the switch and its label sit around it as the app draws them.
    const find = (data, width, height, per) => {
      const at = (x, y) => {
        const i = (y * width + x) * 4;
        return [data[i], data[i + 1], data[i + 2]];
      };
      const middle = Math.round(18.5 * per);
      if (middle + Math.round(8 * per) >= height) return null;
      const bg = at(Math.max(0, Math.round(2 * per)), middle);
      for (let x = Math.round(4 * per); x < width - 1; ) {
        const ink = at(x, middle);
        if (differ(ink, bg) < 30) {
          x += 1;
          continue;
        }
        let run = 1;
        while (x + run < width && differ(at(x + run, middle), ink) < 30 && differ(at(x + run, middle), bg) >= 30) run += 1;
        const across = run / per;
        if (across >= 7 && across <= 13) {
          const cx = x + Math.floor(run / 2);
          let up = 0;
          while (middle - up - 1 >= 0 && differ(at(cx, middle - up - 1), ink) < 30) up += 1;
          let down = 0;
          while (middle + down + 1 < height && differ(at(cx, middle + down + 1), ink) < 30) down += 1;
          const tall = (up + down + 1) / per;
          if (tall >= across * 0.7 && tall <= across * 1.4) {
            const cy = (middle - up + middle + down) / 2 / per;
            const knob = x / per;
            const labelEnd = knob - 5;
            if (labelEnd <= 6) return null;
            // The app's label, in the text colour of the title bar.
            const lx0 = Math.round(4 * per);
            const lx1 = Math.round(labelEnd * per);
            const ly0 = Math.max(0, Math.round((cy - 8) * per));
            const ly1 = Math.min(height, Math.round((cy + 8) * per));
            let darkest = bg;
            for (let yy = ly0; yy < ly1; yy += 1) {
              for (let xx = lx0; xx < lx1; xx += 1) {
                const c = at(xx, yy);
                if (differ(c, bg) > differ(darkest, bg)) darkest = c;
              }
            }
            const light = bg[0] + bg[1] + bg[2] > 384;
            const text = light ? [36, 36, 36] : [235, 235, 235];
            const label = document.createElement("canvas");
            label.width = Math.max(1, lx1 - lx0);
            label.height = Math.max(1, ly1 - ly0);
            const g = label.getContext("2d");
            const image = g.createImageData(label.width, label.height);
            const reach = Math.max(1, differ(darkest, bg));
            for (let yy = 0; yy < label.height; yy += 1) {
              for (let xx = 0; xx < label.width; xx += 1) {
                const t = Math.min(1, differ(at(lx0 + xx, ly0 + yy), bg) / reach);
                const i = (yy * label.width + xx) * 4;
                for (let k = 0; k < 3; k += 1) image.data[i + k] = Math.round(bg[k] + (text[k] - bg[k]) * t);
                image.data[i + 3] = 255;
              }
            }
            g.putImageData(image, 0, 0);
            return {
              bg,
              light,
              label,
              labelBox: [lx0 / per, ly0 / per, lx1 / per, ly1 / per],
              track: [knob - 2.5, cy - 7.5, knob + 26.5, cy + 7.5],
            };
          }
        }
        x += run;
      }
      return null;
    };
    const locate = async () => {
      const target = api();
      if (!target || typeof target.screenshot !== "function" || !state) return;
      locating = true;
      try {
        const shot = await target.screenshot();
        if (!shot || typeof shot.png !== "string" || !(shot.width > 0)) throw new Error("no picture");
        const bytes = Uint8Array.from(atob(shot.png), (c) => c.charCodeAt(0));
        const bitmap = await createImageBitmap(new Blob([bytes], { type: "image/png" }));
        const per = bitmap.width / state.window[0];
        const width = Math.min(bitmap.width, Math.ceil(480 * per));
        const height = Math.min(bitmap.height, Math.ceil(44 * per));
        const surface = document.createElement("canvas");
        surface.width = width;
        surface.height = height;
        const g = surface.getContext("2d", { willReadFrequently: true });
        g.drawImage(bitmap, 0, 0);
        const found = find(g.getImageData(0, 0, width, height).data, width, height, per);
        spot = found;
        tell(Boolean(found));
      } catch {
        spot = null;
        tell(false);
      } finally {
        locating = false;
        draw();
      }
    };
    const draw = () => {
      const show = offered && spot && state && !state.backstage && !state.focus;
      if (!show) {
        if (element) element.style.display = "none";
        return;
      }
      const k = innerWidth / state.window[0];
      if (!element) {
        element = document.createElement("button");
        element.type = "button";
        element.tabIndex = -1;
        element.setAttribute("role", "switch");
        element.setAttribute("aria-label", "AutoSave");
        element.title = "AutoSave: each change saves to your file in RAST";
        const track = document.createElement("span");
        const knob = document.createElement("span");
        track.appendChild(knob);
        element.append(document.createElement("canvas"), track);
        for (const type of ["pointerdown", "mousedown", "touchstart", "pointerup", "mouseup", "dblclick"]) {
          element.addEventListener(type, (event) => {
            event.stopPropagation();
            if (type !== "pointerup" && type !== "mouseup") event.preventDefault();
          });
        }
        element.addEventListener("click", (event) => {
          event.preventDefault();
          event.stopPropagation();
          on = !on;
          draw();
          post({ kind: "autosave-set", on });
        });
        document.body.appendChild(element);
      }
      const [lx0, ly0, lx1, ly1] = spot.labelBox;
      const [tx0, ty0, tx1, ty1] = spot.track;
      const left = lx0 - 1;
      const top = Math.min(ly0, ty0) - 1;
      const right = tx1 + 1.5;
      const bottom = Math.max(ly1, ty1) + 1;
      Object.assign(element.style, {
        display: "block",
        position: "fixed",
        zIndex: "2147483647",
        left: `${left * k}px`,
        top: `${top * k}px`,
        width: `${(right - left) * k}px`,
        height: `${(bottom - top) * k}px`,
        margin: "0",
        padding: "0",
        border: "0",
        background: rgb(spot.bg),
        cursor: "default",
        outline: "none",
      });
      element.setAttribute("aria-checked", on ? "true" : "false");
      const [label, track] = element.children;
      if (label !== spot.label) {
        spot.label.style.cssText = "";
        element.replaceChild(spot.label, label);
      }
      Object.assign(spot.label.style, {
        position: "absolute",
        left: `${(lx0 - left) * k}px`,
        top: `${(ly0 - top) * k}px`,
        width: `${(lx1 - lx0) * k}px`,
        height: `${(ly1 - ly0) * k}px`,
        pointerEvents: "none",
      });
      const tall = (ty1 - ty0) * k;
      Object.assign(track.style, {
        position: "absolute",
        left: `${(tx0 - left) * k}px`,
        top: `${(ty0 - top) * k}px`,
        width: `${(tx1 - tx0) * k}px`,
        height: `${tall}px`,
        borderRadius: `${tall / 2}px`,
        boxSizing: "border-box",
        background: on ? rgb(ACCENT) : spot.light ? "rgb(150, 150, 150)" : "rgb(110, 110, 110)",
        transition: "background-color 120ms ease",
      });
      const size = tall - 4 * k;
      Object.assign(track.firstChild.style, {
        position: "absolute",
        top: `${2 * k}px`,
        left: on ? `${(tx1 - tx0) * k - size - 2 * k}px` : `${2 * k}px`,
        width: `${size}px`,
        height: `${size}px`,
        borderRadius: "50%",
        background: "rgb(255, 255, 255)",
        transition: "left 120ms ease",
      });
    };
    const look = async () => {
      const target = api();
      if (!target || typeof target.uiInspect !== "function") return;
      let ui;
      try {
        ui = await target.uiInspect();
      } catch {
        return;
      }
      if (!ui || !Array.isArray(ui.window) || !(ui.window[0] > 0)) return;
      const settings = ui.ui || {};
      state = {
        window: ui.window,
        backstage: settings.backstage === true,
        focus: Boolean(ui.view && ui.view.focusMode),
      };
      // Where the app draws its switch changes with its language, theme and size, not its window.
      const next = JSON.stringify([
        settings.language,
        settings.theme,
        settings.uiScale,
        settings.quickAccessToolbar,
        Math.round((innerWidth / ui.window[0]) * 100),
        matchMedia("(prefers-color-scheme: dark)").matches,
      ]);
      if (!state.backstage && !state.focus && next !== signature && !locating) {
        signature = next;
        void locate();
      }
      draw();
    };
    setInterval(() => void look(), 1000);
    let soon = 0;
    const lookSoon = () => {
      clearTimeout(soon);
      soon = setTimeout(() => void look(), 150);
    };
    addEventListener("pointerup", lookSoon, true);
    addEventListener("keyup", lookSoon, true);
    addEventListener("resize", lookSoon);
    return {
      set(message) {
        offered = message.offered === true;
        on = message.on === true;
        draw();
      },
    };
  })();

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

  // A helper of an app in RAST's page works in here: a module whose default
  // export gets the port it speaks over. It has this page's rights and no more.
  const run = (code, port) => {
    if (typeof code !== "string" || !port) return;
    const url = URL.createObjectURL(new Blob([code], { type: "text/javascript" }));
    import(url)
      .then((helper) => helper.default(port))
      .catch((error) => console.warn("RAST: a helper could not run in this page", error))
      .finally(() => URL.revokeObjectURL(url));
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
    } else if (message.kind === "pointers") {
      pointers(message.on === true);
    } else if (message.kind === "run") {
      run(message.code, event.ports[0]);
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
    } else if (message.kind === "autosave") {
      if (appAutosave) appAutosave.set(message);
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

  // Somebody else is on the person's desktop (another device): RAST's page
  // asks where the pointer is in here (`pointers`), to show it to them, and
  // hears it at most 30 times a second (`pointer`).
  let pointing = null;
  let pointed = 0;
  const point = (event) => {
    if (!event.isTrusted) return;
    const waiting = pointing !== null;
    pointing = {
      kind: "pointer",
      x: event.clientX,
      y: event.clientY,
      w: innerWidth,
      h: innerHeight,
      d: (event.buttons & 1) === 1,
      touch: event.pointerType === "touch",
    };
    if (waiting) return;
    setTimeout(
      () => {
        const at = pointing;
        pointing = null;
        pointed = Date.now();
        post(at);
      },
      Math.max(0, pointed + 33 - Date.now()),
    );
  };
  const pointers = (on) => {
    for (const type of ["pointermove", "pointerdown", "pointerup"]) {
      if (on) addEventListener(type, point, { capture: true, passive: true });
      else removeEventListener(type, point, { capture: true });
    }
  };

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
