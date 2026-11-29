// Non-destructive display crop/framing modal for desktop wallpapers.
// Adjusts focal point (cropX, cropY) and display zoom (cropZoom) without
// modifying or re-uploading the stored image file.

import { h } from "./dom";
import { iconSvg } from "./icons";
import { modal } from "./ui";
import {
  DEFAULT_FRAMING,
  MAX_CROP_ZOOM,
  MIN_CROP_ZOOM,
  clamp,
  computePreviewFrame,
  describeAspectRatio,
  normalizeFraming,
  panFramingByDrag,
  round2,
  type Dimensions,
  type WallpaperFraming,
} from "./wallpaper-crop-math";

export interface WallpaperFrameDialogOptions {
  imageUrl: string;
  initial: WallpaperFraming;
  imageSize?: Dimensions;
  overlay?: number;
  onPreview?: (framing: WallpaperFraming) => void;
  within?: HTMLElement;
}

export type WallpaperFrameDialogResult =
  | { kind: "cancel" }
  | { kind: "apply"; framing: WallpaperFraming };

function currentScreenSize(): Dimensions {
  const sw = window.innerWidth || window.screen?.width || 1920;
  const sh = window.innerHeight || window.screen?.height || 1080;
  if (sw >= 320 && sh >= 180) return { width: sw, height: sh };
  return { width: 1920, height: 1080 };
}

export function openWallpaperFrameDialog(
  options: WallpaperFrameDialogOptions,
): Promise<WallpaperFrameDialogResult> {
  const screenSize = currentScreenSize();
  const screenRatioLabel = describeAspectRatio(screenSize.width, screenSize.height);
  const initial = normalizeFraming(options.initial);
  const overlayAlpha = clamp((options.overlay ?? 20) / 100, 0, 0.6);

  return new Promise<WallpaperFrameDialogResult>((resolve) => {
    let settled = false;
    let state: WallpaperFraming = { ...initial };
    let imageSize: Dimensions = options.imageSize ?? { width: 1920, height: 1080 };

    const finish = (result: WallpaperFrameDialogResult) => {
      if (settled) return;
      settled = true;
      resolve(result);
    };

    const probe = new Image();
    probe.decoding = "async";
    probe.onload = () => {
      if (probe.naturalWidth > 0 && probe.naturalHeight > 0) {
        imageSize = { width: probe.naturalWidth, height: probe.naturalHeight };
        render(false);
      }
    };
    probe.src = options.imageUrl;

    const previewMedia = h("div", {
      class: "wallpaper-frame-media",
      style: `background-image:url("${options.imageUrl}")`,
    });
    const previewOverlay = h("div", {
      class: "wallpaper-frame-overlay",
      style: `background:rgba(10,15,22,${overlayAlpha})`,
    });
    const grid = h(
      "div",
      { class: "wallpaper-crop-grid", ariaHidden: true },
      h("span", { class: "wallpaper-crop-grid-h1" }),
      h("span", { class: "wallpaper-crop-grid-h2" }),
      h("span", { class: "wallpaper-crop-grid-v1" }),
      h("span", { class: "wallpaper-crop-grid-v2" }),
    );
    const screenBox = h("div", { class: "wallpaper-frame-screen" }, previewMedia, previewOverlay, grid);
    const stageEl = h(
      "div",
      {
        class: "wallpaper-crop-stage wallpaper-frame-stage",
        tabIndex: 0,
        role: "application",
        ariaLabel: "Wallpaper framing area. Drag to reposition, scroll or use +/- to zoom.",
      },
      screenBox,
    );

    const zoomSlider = h("input", {
      type: "range",
      min: String(MIN_CROP_ZOOM),
      max: String(MAX_CROP_ZOOM),
      step: "0.02",
      value: String(state.cropZoom),
      ariaLabel: "Display zoom",
    });
    const zoomValue = h("span", { class: "wallpaper-crop-zoom-value" }, `${Math.round(state.cropZoom * 100)}%`);
    const resetBtn = h(
      "button",
      {
        class: "btn btn-sm btn-subtle",
        type: "button",
        title: "Center image and reset zoom",
        onClick: () => {
          state = { ...DEFAULT_FRAMING };
          render(true);
        },
      },
      iconSvg("refresh", 14),
      "Reset",
    );

    const metaEl = h("div", { class: "wallpaper-crop-meta" });
    const body = h(
      "div",
      { class: "wallpaper-crop" },
      stageEl,
      h(
        "div",
        { class: "wallpaper-crop-controls" },
        h(
          "div",
          { class: "wallpaper-crop-row wallpaper-crop-zoom-row" },
          h("span", { class: "appearance-field-label" }, "Zoom"),
          zoomSlider,
          zoomValue,
          resetBtn,
        ),
        metaEl,
      ),
    );

    let frameSize: Dimensions = { width: 520, height: 325 };

    function render(notifyPreview: boolean): void {
      state = normalizeFraming(state);
      const rect = stageEl.getBoundingClientRect();
      const stage: Dimensions = {
        width: rect.width > 40 ? rect.width : 580,
        height: rect.height > 40 ? rect.height : 340,
      };
      const frame = computePreviewFrame(stage, screenSize, 16);
      frameSize = { width: frame.width, height: frame.height };

      screenBox.style.left = `${frame.x}px`;
      screenBox.style.top = `${frame.y}px`;
      screenBox.style.width = `${frame.width}px`;
      screenBox.style.height = `${frame.height}px`;

      previewMedia.style.backgroundPosition = `${state.cropX}% ${state.cropY}%`;
      previewMedia.style.transformOrigin = `${state.cropX}% ${state.cropY}%`;
      previewMedia.style.transform = `scale(${state.cropZoom})`;

      zoomSlider.value = String(state.cropZoom);
      zoomValue.textContent = `${Math.round(state.cropZoom * 100)}%`;

      metaEl.replaceChildren(
        h("span", undefined, `Screen: ${screenSize.width} × ${screenSize.height} (${screenRatioLabel})`),
        h("span", { class: "wallpaper-crop-dot" }, "·"),
        h("span", undefined, `Focus: ${Math.round(state.cropX)}% × ${Math.round(state.cropY)}%`),
        h("span", { class: "wallpaper-crop-dot" }, "·"),
        h("span", undefined, "Non-destructive — original image stays intact"),
      );
      if (notifyPreview) options.onPreview?.({ ...state });
    }

    zoomSlider.addEventListener("input", () => {
      state = { ...state, cropZoom: round2(Number(zoomSlider.value)) };
      render(true);
    });

    let dragging = false;
    let activePointerId: number | null = null;
    let lastClientX = 0;
    let lastClientY = 0;

    stageEl.addEventListener("pointerdown", (event) => {
      if (event.button !== 0) return;
      dragging = true;
      activePointerId = event.pointerId;
      lastClientX = event.clientX;
      lastClientY = event.clientY;
      stageEl.classList.add("is-dragging");
      stageEl.setPointerCapture(event.pointerId);
      event.preventDefault();
    });
    stageEl.addEventListener("pointermove", (event) => {
      if (!dragging || event.pointerId !== activePointerId) return;
      const dx = event.clientX - lastClientX;
      const dy = event.clientY - lastClientY;
      lastClientX = event.clientX;
      lastClientY = event.clientY;
      state = panFramingByDrag(state, dx, dy, frameSize, imageSize);
      render(true);
    });
    const endDrag = (event: PointerEvent) => {
      if (!dragging || event.pointerId !== activePointerId) return;
      dragging = false;
      activePointerId = null;
      stageEl.classList.remove("is-dragging");
      if (stageEl.hasPointerCapture(event.pointerId)) stageEl.releasePointerCapture(event.pointerId);
    };
    stageEl.addEventListener("pointerup", endDrag);
    stageEl.addEventListener("pointercancel", endDrag);

    stageEl.addEventListener(
      "wheel",
      (event) => {
        event.preventDefault();
        const step = event.deltaY < 0 ? 0.12 : -0.12;
        state = { ...state, cropZoom: round2(clamp(state.cropZoom + step, MIN_CROP_ZOOM, MAX_CROP_ZOOM)) };
        render(true);
      },
      { passive: false },
    );

    stageEl.addEventListener("keydown", (event) => {
      const step = event.shiftKey ? 8 : 2;
      if (event.key === "ArrowLeft") { event.preventDefault(); state = { ...state, cropX: round2(clamp(state.cropX - step, 0, 100)) }; render(true); }
      else if (event.key === "ArrowRight") { event.preventDefault(); state = { ...state, cropX: round2(clamp(state.cropX + step, 0, 100)) }; render(true); }
      else if (event.key === "ArrowUp") { event.preventDefault(); state = { ...state, cropY: round2(clamp(state.cropY - step, 0, 100)) }; render(true); }
      else if (event.key === "ArrowDown") { event.preventDefault(); state = { ...state, cropY: round2(clamp(state.cropY + step, 0, 100)) }; render(true); }
      else if (event.key === "+" || event.key === "=") { event.preventDefault(); state = { ...state, cropZoom: round2(clamp(state.cropZoom + 0.15, MIN_CROP_ZOOM, MAX_CROP_ZOOM)) }; render(true); }
      else if (event.key === "-" || event.key === "_") { event.preventDefault(); state = { ...state, cropZoom: round2(clamp(state.cropZoom - 0.15, MIN_CROP_ZOOM, MAX_CROP_ZOOM)) }; render(true); }
      else if (event.key === "0") { event.preventDefault(); state = { ...DEFAULT_FRAMING }; render(true); }
    });

    const resizeObserver = typeof ResizeObserver !== "undefined" ? new ResizeObserver(() => render(false)) : null;
    resizeObserver?.observe(stageEl);

    modal({
      title: "Adjust wallpaper framing",
      body,
      wide: true,
      within: options.within,
      actions: [
        {
          label: "Cancel",
          variant: "ghost",
          onClick: () => {
            options.onPreview?.({ ...initial });
            finish({ kind: "cancel" });
          },
        },
        {
          label: "Apply framing",
          variant: "primary",
          onClick: () => finish({ kind: "apply", framing: { ...state } }),
        },
      ],
      onClose: () => {
        resizeObserver?.disconnect();
        if (!settled) {
          options.onPreview?.({ ...initial });
          finish({ kind: "cancel" });
        }
      },
    });

    requestAnimationFrame(() => render(false));
  });
}
