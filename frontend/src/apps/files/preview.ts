// Safe inline previews: images via <img>, videos and music in the browser's
// own player, PDFs via an iframe of the preview (served with a `sandbox` CSP)
// and text via /api/files/text rendered with textContent (never innerHTML).

import { ApiError } from "../../core/api";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import type { AppContext } from "../../core/app";
import type { FileEntry, FileListing } from "../../core/types";
import { errorMessage, modal } from "../../core/ui";
import { isAbortError, type AppLifecycle } from "../../components/lifecycle";
import { isUnavailableError, unavailableReason, unavailableState } from "../../components/states";
import { formatBytes, formatDateTime } from "../../core/format";
import { fileCategory, itemCount, typeLabel } from "./explorer";
import { fileTypeIcon } from "./explorer-icons";
import { ACCESS_CHANGED_ITEM_MESSAGE, openersFor, previewKind, type TextPayload } from "./types";

const TEXT_PREVIEW_BYTES = 262_144;

export interface QuickLook {
  /** Another item shows now: File Station selects it too. */
  shown(entry: FileEntry): void;
  openFolder(entry: FileEntry): void;
}

/** An open preview. */
export interface OpenPreview {
  /** Show another one of the files around it. */
  show(path: string): void;
  close(): void;
}

/** What happens to a preview, for whoever opened it. */
export interface PreviewHooks {
  shown(entry: FileEntry): void;
  closed(): void;
}

/**
 * Show a file. With `among` (the files around it that have a preview, in the
 * order they are shown), the ones before and after it are a key away.
 *
 * With `quick` it is the Finder's Quick Look: any item, folders too, the
 * arrows go through all of them, and Space closes it again.
 */
export function openPreview(ctx: AppContext, lifecycle: AppLifecycle, entry: FileEntry, among: FileEntry[] = [], quick: QuickLook | null = null, hooks?: PreviewHooks): OpenPreview {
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
    const shown = drawPreview(ctx, lifecycle, item, () => closeModal(), quick);
    leave = shown.leave;
    quick?.shown(item);
    hooks?.shown(item);
    place.textContent = `${at + 1} of ${among.length}`;
    back.disabled = at <= 0;
    forward.disabled = at >= among.length - 1;
    const title = quick ? item.name : `Preview — ${item.name}`;
    const dialog = body.closest<HTMLElement>(".modal");
    dialog?.setAttribute("aria-label", title);
    const heading = dialog?.querySelector(".modal-title");
    if (heading) heading.textContent = title;
    const [meta, actions, frame] = shown.parts;
    body.replaceChildren(h("div", { class: "preview-bar" }, steps, meta, actions), frame ?? "");
    // A step to the last one leaves its button disabled: keep the keys here.
    if (dialog && !dialog.contains(document.activeElement)) (back.disabled ? forward : back).focus();
  };

  const onKey = (event: KeyboardEvent): void => {
    if (event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    // In a player the arrows go through the film.
    if (event.target instanceof HTMLMediaElement) return;
    if (event.key === "ArrowLeft" || (quick && event.key === "ArrowUp")) step(-1);
    else if (event.key === "ArrowRight" || (quick && event.key === "ArrowDown")) step(1);
    else if (quick && event.key === " ") closeModal();
    else return;
    event.preventDefault();
    // Space opens it as well: this one is spent.
    event.stopPropagation();
  };
  const closeModal = modal({
    within: ctx.root,
    title: quick ? entry.name : `Preview — ${entry.name}`,
    body,
    wide: true,
    onClose: () => {
      leave();
      hooks?.closed();
    },
  });
  if (steps || quick) body.closest<HTMLElement>(".modal")?.addEventListener("keydown", onKey);
  show(entry);
  return {
    show: (path) => {
      const index = among.findIndex((item) => item.path === path);
      if (index >= 0 && index !== at) step(index - at);
    },
    close: closeModal,
  };
}

/** A big icon with what there is to say about an item that has no preview. */
function drawFacts(ctx: AppContext, entry: FileEntry): HTMLElement {
  const detail = h("div", { class: "preview-facts-detail" }, entry.kind === "dir" ? typeLabel(entry) : `${typeLabel(entry)} · ${formatBytes(entry.size)}`);
  if (entry.kind === "dir") {
    void ctx.api
      .get<FileListing>("/api/files", { path: entry.path, page: 1, perPage: 1 })
      .then((listing) => {
        if (typeof listing?.total === "number") detail.textContent = `${typeLabel(entry)} · ${itemCount(listing.total)}`;
      })
      .catch(() => undefined);
  }
  return h("div", { class: "preview-facts" }, fileTypeIcon(fileCategory(entry), 112), h("div", { class: "preview-facts-name" }, entry.name), detail);
}

/** What a file looks like, large: the gallery's stage. */
export function previewStage(ctx: AppContext, lifecycle: AppLifecycle, entry: FileEntry): { el: HTMLElement; leave: () => void } {
  if (previewKind(entry) === null) return { el: drawFacts(ctx, entry), leave: () => undefined };
  const { parts, leave } = drawPreview(ctx, lifecycle, entry, () => undefined, null);
  return { el: parts[2] ?? drawFacts(ctx, entry), leave };
}

/** One file's preview, and what to do when it goes away. */
function drawPreview(
  ctx: AppContext,
  lifecycle: AppLifecycle,
  entry: FileEntry,
  close: () => void,
  quick: QuickLook | null,
): { parts: HTMLElement[]; leave: () => void } {
  const kind = previewKind(entry);
  let controller: AbortController | null = null;
  let media: HTMLMediaElement | null = null;
  let closed = false;

  const meta = h(
    "div",
    { class: "preview-meta" },
    h("span", {}, entry.kind === "dir" ? typeLabel(entry) : entry.mime || "unknown type"),
    entry.kind === "dir" ? null : h("span", {}, formatBytes(entry.size)),
    h("span", {}, formatDateTime(entry.modifiedAt)),
  );
  const actions = h(
    "div",
    { class: "preview-actions" },
    entry.kind === "dir"
      ? actionButton("Open folder", () => {
          close();
          quick?.openFolder(entry);
        })
      : actionButton("Download", () => ctx.api.download(entry.path)),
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
    zoomable(frame, image);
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
  } else if (quick) {
    frame.appendChild(drawFacts(ctx, entry));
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

/** A click shows a picture in its real size, where it was clicked, and back. */
function zoomable(frame: HTMLElement, image: HTMLImageElement): void {
  const larger = (): boolean => image.naturalWidth > image.clientWidth + 1 || image.classList.contains("is-actual");
  image.addEventListener("load", () => image.classList.toggle("can-zoom", larger()));
  new ResizeObserver(() => image.classList.toggle("can-zoom", larger())).observe(frame);
  let from: { x: number; y: number; left: number; top: number } | null = null;
  let moved = false;
  image.addEventListener("click", (event) => {
    if (moved || !larger()) return;
    const box = image.getBoundingClientRect();
    const at = { x: (event.clientX - box.left) / box.width, y: (event.clientY - box.top) / box.height };
    image.classList.toggle("is-actual");
    const now = image.getBoundingClientRect();
    frame.scrollLeft += now.left + at.x * now.width - event.clientX;
    frame.scrollTop += now.top + at.y * now.height - event.clientY;
  });
  // Dragging moves a picture that is larger than its place.
  image.addEventListener("pointerdown", (event) => {
    moved = false;
    if (event.button !== 0 || event.pointerType === "touch" || !image.classList.contains("is-actual")) return;
    event.preventDefault();
    image.setPointerCapture(event.pointerId);
    from = { x: event.clientX, y: event.clientY, left: frame.scrollLeft, top: frame.scrollTop };
  });
  image.addEventListener("pointermove", (event) => {
    if (!from) return;
    if (Math.abs(event.clientX - from.x) + Math.abs(event.clientY - from.y) > 4) moved = true;
    frame.scrollLeft = from.left - (event.clientX - from.x);
    frame.scrollTop = from.top - (event.clientY - from.y);
  });
  for (const type of ["pointerup", "pointercancel"]) image.addEventListener(type, () => (from = null));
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
