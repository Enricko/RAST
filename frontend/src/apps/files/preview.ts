// Safe inline previews: images via <img>, videos and music in the browser's
// own player, PDFs via an iframe of the preview (served with a `sandbox` CSP)
// and text via /api/files/text rendered with textContent (never innerHTML).

import { ApiError } from "../../core/api";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import type { AppContext } from "../../core/app";
import type { FileEntry } from "../../core/types";
import { errorMessage, modal } from "../../core/ui";
import { isAbortError, type AppLifecycle } from "../../components/lifecycle";
import { isUnavailableError, unavailableReason, unavailableState } from "../../components/states";
import { formatBytes, formatDateTime } from "../../core/format";
import { ACCESS_CHANGED_ITEM_MESSAGE, openersFor, previewKind, type TextPayload } from "./types";

const TEXT_PREVIEW_BYTES = 262_144;

/**
 * Show a file. With `among` (the files around it that have a preview, in the
 * order they are shown), the ones before and after it are a key away.
 */
export function openPreview(ctx: AppContext, lifecycle: AppLifecycle, entry: FileEntry, among: FileEntry[] = []): void {
  let at = among.findIndex((item) => item.path === entry.path);
  let leave = (): void => undefined;
  const body = h("div", { class: "preview-body" });
  const place = h("span", { class: "preview-place" });
  const step = (by: number): void => {
    const next = among[at + by];
    if (!next) return;
    at += by;
    show(next);
  };
  const back = stepButton("arrowLeft", "Previous (Left Arrow)", () => step(-1));
  const forward = stepButton("arrowRight", "Next (Right Arrow)", () => step(1));
  const steps = among.length > 1 && at >= 0 ? h("div", { class: "preview-steps" }, back, place, forward) : null;

  const show = (item: FileEntry): void => {
    leave();
    const shown = drawPreview(ctx, lifecycle, item, () => closeModal());
    leave = shown.leave;
    place.textContent = `${at + 1} of ${among.length}`;
    back.disabled = at <= 0;
    forward.disabled = at >= among.length - 1;
    const title = `Preview — ${item.name}`;
    const dialog = body.closest<HTMLElement>(".modal");
    dialog?.setAttribute("aria-label", title);
    const heading = dialog?.querySelector(".modal-title");
    if (heading) heading.textContent = title;
    body.replaceChildren(...(steps ? [steps] : []), ...shown.parts);
    // A step to the last one leaves its button disabled: keep the keys here.
    if (dialog && !dialog.contains(document.activeElement)) (back.disabled ? forward : back).focus();
  };

  const onKey = (event: KeyboardEvent): void => {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    // In a player the arrows go through the film.
    if (event.target instanceof HTMLMediaElement) return;
    if (event.key === "ArrowLeft") step(-1);
    else if (event.key === "ArrowRight") step(1);
    else return;
    event.preventDefault();
  };
  const closeModal = modal({
    within: ctx.root,
    title: `Preview — ${entry.name}`,
    body,
    wide: true,
    onClose: () => leave(),
  });
  if (steps) body.closest<HTMLElement>(".modal")?.addEventListener("keydown", onKey);
  show(entry);
}

/** One file's preview, and what to do when it goes away. */
function drawPreview(
  ctx: AppContext,
  lifecycle: AppLifecycle,
  entry: FileEntry,
  close: () => void,
): { parts: HTMLElement[]; leave: () => void } {
  const kind = previewKind(entry);
  let controller: AbortController | null = null;
  let media: HTMLMediaElement | null = null;
  let closed = false;

  const meta = h(
    "div",
    { class: "preview-meta" },
    h("span", {}, entry.mime || "unknown type"),
    h("span", {}, formatBytes(entry.size)),
    h("span", {}, formatDateTime(entry.modifiedAt)),
  );
  const actions = h(
    "div",
    { class: "preview-actions" },
    actionButton("Download", () => ctx.api.download(entry.path)),
  );
  // Apps that open this file (e.g. Notepad for text).
  for (const app of openersFor(ctx.desktop.apps(), entry)) {
    actions.appendChild(
      actionButton(`Open in ${app.name}`, () => {
        ctx.openApp(app.id, { path: entry.path });
        close();
      }),
    );
  }
  if (kind === "image" || kind === "pdf") {
    const anchor = h(
      "a",
      {
        class: "btn btn-ghost",
        href: ctx.api.previewUrl(entry.path),
        target: "_blank",
        rel: "noopener noreferrer",
      },
      "Open in new tab",
    );
    actions.appendChild(anchor);
  }
  const frame = h("div", { class: "preview-frame" });

  if (kind === "image") {
    const image = h("img", { class: "preview-image" });
    image.loading = "lazy";
    image.decoding = "async";
    image.alt = entry.name;
    image.src = ctx.api.previewUrl(entry.path);
    image.addEventListener("error", () => {
      frame.replaceChildren(
        h(
          "div",
          { class: "preview-note" },
          "The image could not be displayed. It may have been moved, your access may have changed, or the file may be too large for the browser preview.",
        ),
      );
    });
    frame.appendChild(image);
  } else if (kind === "pdf") {
    const iframe = document.createElement("iframe");
    iframe.className = "preview-pdf";
    iframe.title = `PDF preview of ${entry.name}`;
    // The preview comes with a `sandbox` CSP, a PDF type and nosniff, so
    // nothing in it runs as this page. A `sandbox` attribute here would stop
    // Chrome from showing the PDF at all (it blocks its viewer in sandboxed
    // frames).
    iframe.setAttribute("referrerpolicy", "no-referrer");
    iframe.src = ctx.api.previewUrl(entry.path);
    frame.appendChild(iframe);
    frame.appendChild(
      h(
        "div",
        { class: "preview-note small muted" },
        "If the browser blocks the embedded PDF viewer, use “Open in new tab” or download the file.",
      ),
    );
  } else if (kind === "video" || kind === "audio") {
    const player = kind === "video" ? h("video", { class: "preview-video" }) : h("audio", { class: "preview-audio" });
    player.controls = true;
    player.preload = "metadata";
    player.setAttribute("aria-label", entry.name);
    if (player instanceof HTMLVideoElement) player.playsInline = true;
    player.addEventListener("error", () => {
      if (closed) return;
      frame.replaceChildren(
        h("div", { class: "preview-note" }, "This browser has no player for this file. Download it to play it on your computer."),
      );
    });
    player.src = ctx.api.previewUrl(entry.path);
    media = player;
    frame.appendChild(player);
  } else if (kind === "text") {
    frame.appendChild(
      h("div", { class: "spinner-wrap" }, h("span", { class: "spinner" }), "Loading text…"),
    );
    controller = lifecycle.trackController(new AbortController());
    const request = controller;
    ctx.api
      .get<TextPayload>(
        "/api/files/text",
        { path: entry.path, maxBytes: TEXT_PREVIEW_BYTES },
        { signal: request.signal },
      )
      .then((payload) => {
        if (closed) return;
        const pre = h("pre", { class: "preview-text" });
        pre.textContent = typeof payload?.content === "string" ? payload.content : "";
        frame.replaceChildren(pre);
        if (payload?.truncated) {
          frame.appendChild(
            h(
              "div",
              { class: "preview-note small muted" },
              `Preview truncated at ${formatBytes(TEXT_PREVIEW_BYTES)}. Download the file to see the full content.`,
            ),
          );
        }
      })
      .catch((error: unknown) => {
        if (closed || isAbortError(error)) return;
        if (isUnavailableError(error)) {
          frame.replaceChildren(
            unavailableState({
              title: "Text preview not available",
              reason: unavailableReason(error),
            }),
          );
          return;
        }
        if (error instanceof ApiError && (error.status === 403 || error.status === 404)) {
          frame.replaceChildren(h("div", { class: "preview-note" }, ACCESS_CHANGED_ITEM_MESSAGE));
          return;
        }
        frame.replaceChildren(
          h("div", { class: "preview-note" }, `Could not load preview: ${errorMessage(error)}`),
        );
      })
      .finally(() => lifecycle.releaseController(request));
  } else {
    frame.appendChild(
      h(
        "div",
        { class: "preview-note" },
        `No inline preview is available for “${entry.name}”. Download the file to open it locally.`,
      ),
    );
  }

  return {
    parts: [meta, actions, frame],
    leave: () => {
      closed = true;
      controller?.abort();
      // A player goes on loading, and playing, until it has nothing to play.
      if (media) {
        media.pause();
        media.removeAttribute("src");
        media.load();
      }
    },
  };
}

function stepButton(icon: string, label: string, onClick: () => void): HTMLButtonElement {
  const btn = h("button", { class: "btn btn-ghost btn-sm preview-step", type: "button", title: label, ariaLabel: label });
  btn.appendChild(iconSvg(icon, 16));
  btn.addEventListener("click", onClick);
  return btn;
}

function actionButton(label: string, onClick: () => void): HTMLButtonElement {
  const btn = h("button", { class: "btn btn-ghost", type: "button" }, label);
  btn.addEventListener("click", onClick);
  return btn;
}
