// RAST's side of a web page window, inside the page's sandboxed frame
// (served in the page by `/api/appweb`). It runs before the page's own
// modules and joins the RAST window to an app that follows ArtCraft's Craft
// web host contract (craft-web-host, craft-web-api):
// - the app runs in same-document host mode (`data-host="page"` on its
//   canvas): it takes documents from RAST and hands it what it saves, in
//   place of the browser's file dialogs and downloads;
// - its page command API (`window.<app>.request`) answers RAST's requests,
//   so other apps (AI Agent) can work in it (RAST opens the page with
//   `?control`, which turns it on in the apps that wait for it).
// Any web page app may follow the contract: its element with an id and
// `data-rast-app` (the app's name, or the id) stands for the canvas, and
// its `ready` event says it started (a Craft app's is Trunk's start event).
// Messages go only to and from the RAST page that frames this one.
(() => {
  "use strict";
  const parent = window.parent;
  const canvas = document.querySelector("canvas[id]") || document.querySelector("[data-rast-app][id]");
  if (!canvas || parent === window) return;
  // The contract names events and the API after the app: `wordcraft_canvas`
  // and `pdfcraft` are WordCraft's and PdfCraft's canvases.
  const app = (canvas.getAttribute("data-rast-app") || canvas.id).replace(/_canvas$/, "");
  // The frame's own origin is opaque; its address is RAST's.
  const rast = location.origin;
  const parentMode = new URLSearchParams(location.search).has("host");
  if (!parentMode && !canvas.hasAttribute("data-host")) canvas.setAttribute("data-host", "page");

  const post = (message) => {
    try {
      parent.postMessage({ rastWeb: 1, ...message }, rast);
    } catch {
      // Something the browser cannot copy: send it as JSON.
      parent.postMessage({ rastWeb: 1, ...JSON.parse(JSON.stringify(message)) }, rast);
    }
  };

  let ready = false;
  const api = () => {
    const found = window[app];
    return found && typeof found.request === "function" ? found : null;
  };
  // The page's modules ran (Trunk's start event): what the app offers now is
  // what it offers.
  let started = false;
  let told = "";
  const hello = () => {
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

  addEventListener("message", (event) => {
    if (event.source !== parent || event.origin !== rast) return;
    const message = event.data;
    if (!message || message.rastWeb !== 1) return;
    if (message.kind === "open") {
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
      Promise.resolve()
        .then(() => target.request(String(message.method), message.params ?? {}))
        .then(
          (result) => post({ kind: "reply", id, ok: true, result: result === undefined ? null : result }),
          (error) => post({ kind: "reply", id, ok: false, error: String((error && error.message) || error) }),
        );
    } else if (message.kind === "hello") {
      told = "";
      hello();
    }
  });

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
