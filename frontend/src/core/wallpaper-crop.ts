// Interactive crop modal for custom uploaded wallpapers.
//
// Lets the user pan, zoom, and pick an aspect ratio (Match screen, 16:9, 21:9,
// 4:3, Original) before uploading, or bypass cropping and upload the original
// image as-is.

import { segmented } from "./components";
import { h } from "./dom";
import { formatBytes } from "./format";
import { iconSvg } from "./icons";
import { modal } from "./ui";
import {
  CROP_ASPECT_PRESETS,
  clamp,
  computeCropGeometry,
  computeSourceCropRect,
  describeAspectRatio,
  panByPixels,
  type CropAspectId,
  type CropGeometry,
  type CropState,
  type Dimensions,
} from "./wallpaper-crop-math";

export interface WallpaperCropOptions {
  file: File;
  maxBytes: number;
  /** Opens the modal over the owner window when provided. */
  within?: HTMLElement;
}

export type WallpaperCropResult =
  | { kind: "cancel" }
  | { kind: "upload"; file: File; cropped: boolean };

const ACCEPTED_TYPES = new Set(["image/jpeg", "image/png", "image/webp"]);

function currentScreenSize(): Dimensions {
  const sw = window.screen?.width ?? 0;
  const sh = window.screen?.height ?? 0;
  if (sw >= 320 && sh >= 180) return { width: sw, height: sh };
  return {
    width: Math.max(320, window.innerWidth || 1920),
    height: Math.max(180, window.innerHeight || 1080),
  };
}

function loadImage(file: File): Promise<{ img: HTMLImageElement; url: string }> {
  return new Promise((resolve, reject) => {
    const url = URL.createObjectURL(file);
    const img = new Image();
    img.decoding = "async";
    img.onload = () => resolve({ img, url });
    img.onerror = () => {
      URL.revokeObjectURL(url);
      reject(new Error("Could not read image. Choose a valid JPEG, PNG, or WebP file."));
    };
    img.src = url;
  });
}

function canvasToBlob(canvas: HTMLCanvasElement, mime: string, quality?: number): Promise<Blob | null> {
  return new Promise((resolve) => {
    canvas.toBlob((blob) => resolve(blob), mime, quality);
  });
}

function extensionForMime(mime: string): string {
  if (mime === "image/png") return "png";
  if (mime === "image/webp") return "webp";
  return "jpg";
}

function outputFileName(originalName: string, mime: string): string {
  const stem = originalName.replace(/\.[^.]+$/, "").trim() || "wallpaper";
  return `${stem}-cropped.${extensionForMime(mime)}`;
}

async function renderCroppedFile(
  img: HTMLImageElement,
  originalFile: File,
  geometry: CropGeometry,
  maxBytes: number,
): Promise<File> {
  const rect = computeSourceCropRect(geometry, {
    width: img.naturalWidth,
    height: img.naturalHeight,
  });

  const canvas = document.createElement("canvas");
  canvas.width = rect.outWidth;
  canvas.height = rect.outHeight;
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("Canvas rendering is not available in this browser.");
  ctx.imageSmoothingEnabled = true;
  ctx.imageSmoothingQuality = "high";
  ctx.drawImage(img, rect.sx, rect.sy, rect.sw, rect.sh, 0, 0, rect.outWidth, rect.outHeight);

  const preferredMime = ACCEPTED_TYPES.has(originalFile.type) ? originalFile.type : "image/jpeg";
  const attempts: Array<{ mime: string; quality?: number }> = [];
  if (preferredMime === "image/png") {
    attempts.push({ mime: "image/png" });
    attempts.push({ mime: "image/webp", quality: 0.92 });
    attempts.push({ mime: "image/jpeg", quality: 0.92 });
    attempts.push({ mime: "image/jpeg", quality: 0.84 });
  } else if (preferredMime === "image/webp") {
    attempts.push({ mime: "image/webp", quality: 0.92 });
    attempts.push({ mime: "image/webp", quality: 0.84 });
    attempts.push({ mime: "image/jpeg", quality: 0.86 });
  } else {
    attempts.push({ mime: "image/jpeg", quality: 0.92 });
    attempts.push({ mime: "image/jpeg", quality: 0.85 });
    attempts.push({ mime: "image/jpeg", quality: 0.76 });
  }

  let fallbackBlob: Blob | null = null;
  for (const attempt of attempts) {
    const blob = await canvasToBlob(canvas, attempt.mime, attempt.quality);
    if (!blob || !ACCEPTED_TYPES.has(blob.type)) continue;
    fallbackBlob = blob;
    if (blob.size <= maxBytes) {
      return new File([blob], outputFileName(originalFile.name, blob.type), { type: blob.type });
    }
  }

  if (!fallbackBlob) {
    throw new Error("Could not encode cropped wallpaper.");
  }
  throw new Error(
    `Cropped image is still too large (${formatBytes(fallbackBlob.size)}). Maximum is ${formatBytes(maxBytes)}.`,
  );
}

/**
 * Open an interactive crop modal for a chosen wallpaper file.
 * Resolves with either the cropped file, the original file, or cancel.
 */
export async function openWallpaperCropDialog(
  options: WallpaperCropOptions,
): Promise<WallpaperCropResult> {
  const { img, url } = await loadImage(options.file);
  const imageSize: Dimensions = { width: img.naturalWidth, height: img.naturalHeight };
  if (imageSize.width <= 0 || imageSize.height <= 0) {
    URL.revokeObjectURL(url);
    throw new Error("Could not determine image dimensions.");
  }

  const screenSize = currentScreenSize();
  const screenRatioLabel = describeAspectRatio(screenSize.width, screenSize.height);

  return new Promise<WallpaperCropResult>((resolve) => {
    let settled = false;
    let busy = false;
    const state: CropState = {
      aspect: "screen",
      zoom: 1,
      panX: 0,
      panY: 0,
    };
    let latestGeometry: CropGeometry | null = null;

    const finish = (result: WallpaperCropResult) => {
      if (settled) return;
      settled = true;
      URL.revokeObjectURL(url);
      resolve(result);
    };

    const previewImg = h("img", { class: "wallpaper-crop-image" });
    previewImg.src = url;
    previewImg.alt = "Wallpaper preview to crop";
    previewImg.draggable = false;
    const frameEl = h(
      "div",
      { class: "wallpaper-crop-frame", ariaHidden: true },
      h("span", { class: "wallpaper-crop-grid-h1" }),
      h("span", { class: "wallpaper-crop-grid-h2" }),
      h("span", { class: "wallpaper-crop-grid-v1" }),
      h("span", { class: "wallpaper-crop-grid-v2" }),
    );
    const stageEl = h(
      "div",
      {
        class: "wallpaper-crop-stage",
        tabIndex: 0,
        role: "application",
        ariaLabel: "Wallpaper crop area. Drag to reposition, scroll or use +/- to zoom.",
      },
      previewImg,
      frameEl,
    );

    const aspectControl = segmented<CropAspectId>({
      items: CROP_ASPECT_PRESETS.map((preset) => ({
        value: preset.id,
        label: preset.id === "screen" ? `${preset.label} (${screenRatioLabel})` : preset.label,
      })),
      value: state.aspect,
      ariaLabel: "Crop aspect ratio",
      onChange: (aspect) => {
        state.aspect = aspect;
        state.zoom = 1;
        state.panX = 0;
        state.panY = 0;
        render();
      },
    });

    const zoomSlider = h("input", {
      type: "range",
      min: "1",
      max: "4",
      step: "0.02",
      value: "1",
      ariaLabel: "Zoom level",
    });
    const zoomValue = h("span", { class: "wallpaper-crop-zoom-value" }, "100%");
    const resetBtn = h(
      "button",
      {
        class: "btn btn-sm btn-subtle",
        type: "button",
        title: "Center image and reset zoom",
        onClick: () => {
          state.zoom = 1;
          state.panX = 0;
          state.panY = 0;
          render();
        },
      },
      iconSvg("refresh", 14),
      "Reset",
    );

    const metaEl = h("div", { class: "wallpaper-crop-meta" });
    const errorEl = h("div", { class: "banner banner-error", hidden: true, role: "alert" });

    const body = h(
      "div",
      { class: "wallpaper-crop" },
      errorEl,
      stageEl,
      h(
        "div",
        { class: "wallpaper-crop-controls" },
        h(
          "div",
          { class: "wallpaper-crop-row" },
          h("span", { class: "appearance-field-label" }, "Aspect ratio"),
          aspectControl.el,
        ),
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

    function setError(message: string | null): void {
      errorEl.hidden = !message;
      errorEl.textContent = message ?? "";
    }

    function stageDimensions(): Dimensions {
      const rect = stageEl.getBoundingClientRect();
      return {
        width: rect.width > 40 ? rect.width : 580,
        height: rect.height > 40 ? rect.height : 330,
      };
    }

    function render(): void {
      const stage = stageDimensions();
      const geom = computeCropGeometry(stage, imageSize, screenSize, state);
      latestGeometry = geom;
      state.zoom = geom.zoom;
      state.panX = geom.panX;
      state.panY = geom.panY;

      previewImg.style.width = `${geom.imageWidth}px`;
      previewImg.style.height = `${geom.imageHeight}px`;
      previewImg.style.transform = `translate3d(${geom.imageX}px, ${geom.imageY}px, 0)`;

      frameEl.style.left = `${geom.frame.x}px`;
      frameEl.style.top = `${geom.frame.y}px`;
      frameEl.style.width = `${geom.frame.width}px`;
      frameEl.style.height = `${geom.frame.height}px`;

      zoomSlider.max = String(geom.maxZoom);
      zoomSlider.disabled = geom.maxZoom <= 1.01;
      zoomSlider.value = String(geom.zoom);
      zoomValue.textContent = `${Math.round(geom.zoom * 100)}%`;

      const out = computeSourceCropRect(geom, imageSize);
      const ratioText = describeAspectRatio(out.outWidth, out.outHeight);
      metaEl.replaceChildren(
        h("span", undefined, `Output: ${out.outWidth} × ${out.outHeight} (${ratioText})`),
        h("span", { class: "wallpaper-crop-dot" }, "·"),
        h(
          "span",
          undefined,
          `Original: ${imageSize.width} × ${imageSize.height} (${formatBytes(options.file.size)})`,
        ),
        h("span", { class: "wallpaper-crop-dot" }, "·"),
        h("span", undefined, "Drag image to adjust framing"),
      );
    }

    zoomSlider.addEventListener("input", () => {
      state.zoom = Number(zoomSlider.value);
      render();
    });

    // Pointer dragging to pan the image inside the crop frame.
    let dragging = false;
    let activePointerId: number | null = null;
    let lastClientX = 0;
    let lastClientY = 0;

    stageEl.addEventListener("pointerdown", (event) => {
      if (event.button !== 0 || busy) return;
      dragging = true;
      activePointerId = event.pointerId;
      lastClientX = event.clientX;
      lastClientY = event.clientY;
      stageEl.classList.add("is-dragging");
      stageEl.setPointerCapture(event.pointerId);
      event.preventDefault();
    });

    stageEl.addEventListener("pointermove", (event) => {
      if (!dragging || event.pointerId !== activePointerId || !latestGeometry) return;
      const dx = event.clientX - lastClientX;
      const dy = event.clientY - lastClientY;
      lastClientX = event.clientX;
      lastClientY = event.clientY;
      const next = panByPixels(latestGeometry, dx, dy);
      state.panX = next.panX;
      state.panY = next.panY;
      render();
    });

    const endDrag = (event: PointerEvent) => {
      if (!dragging || event.pointerId !== activePointerId) return;
      dragging = false;
      activePointerId = null;
      stageEl.classList.remove("is-dragging");
      if (stageEl.hasPointerCapture(event.pointerId)) {
        stageEl.releasePointerCapture(event.pointerId);
      }
    };
    stageEl.addEventListener("pointerup", endDrag);
    stageEl.addEventListener("pointercancel", endDrag);

    // Wheel zoom.
    stageEl.addEventListener(
      "wheel",
      (event) => {
        if (busy || !latestGeometry) return;
        event.preventDefault();
        const step = event.deltaY < 0 ? 0.12 : -0.12;
        state.zoom = clamp(state.zoom + step, 1, latestGeometry.maxZoom);
        render();
      },
      { passive: false },
    );

    // Keyboard nudging & zoom when stage has focus.
    stageEl.addEventListener("keydown", (event) => {
      if (busy || !latestGeometry) return;
      const step = event.shiftKey ? 28 : 10;
      if (event.key === "ArrowLeft") {
        event.preventDefault();
        Object.assign(state, panByPixels(latestGeometry, -step, 0));
        render();
      } else if (event.key === "ArrowRight") {
        event.preventDefault();
        Object.assign(state, panByPixels(latestGeometry, step, 0));
        render();
      } else if (event.key === "ArrowUp") {
        event.preventDefault();
        Object.assign(state, panByPixels(latestGeometry, 0, -step));
        render();
      } else if (event.key === "ArrowDown") {
        event.preventDefault();
        Object.assign(state, panByPixels(latestGeometry, 0, step));
        render();
      } else if (event.key === "+" || event.key === "=") {
        event.preventDefault();
        state.zoom = clamp(state.zoom + 0.15, 1, latestGeometry.maxZoom);
        render();
      } else if (event.key === "-" || event.key === "_") {
        event.preventDefault();
        state.zoom = clamp(state.zoom - 0.15, 1, latestGeometry.maxZoom);
        render();
      } else if (event.key === "0") {
        event.preventDefault();
        state.zoom = 1;
        state.panX = 0;
        state.panY = 0;
        render();
      }
    });

    const resizeObserver =
      typeof ResizeObserver !== "undefined" ? new ResizeObserver(() => render()) : null;
    resizeObserver?.observe(stageEl);

    modal({
      title: "Crop wallpaper",
      body,
      wide: true,
      within: options.within,
      actions: [
        {
          label: "Cancel",
          variant: "ghost",
          onClick: () => finish({ kind: "cancel" }),
        },
        {
          label: "Use original",
          keepOpen: true,
          onClick: (close) => {
            if (busy) return;
            if (options.file.size > options.maxBytes) {
              setError(
                `Original image is too large (${formatBytes(options.file.size)}). Maximum is ${formatBytes(options.maxBytes)} — crop it to reduce the file size.`,
              );
              return;
            }
            finish({ kind: "upload", file: options.file, cropped: false });
            close();
          },
        },
        {
          label: "Crop & upload",
          variant: "primary",
          keepOpen: true,
          onClick: async (close) => {
            if (busy || !latestGeometry) return;
            busy = true;
            setError(null);
            try {
              const croppedFile = await renderCroppedFile(
                img,
                options.file,
                latestGeometry,
                options.maxBytes,
              );
              finish({ kind: "upload", file: croppedFile, cropped: true });
              close();
            } catch (error) {
              busy = false;
              setError(error instanceof Error ? error.message : "Could not crop image.");
            }
          },
        },
      ],
      onClose: () => {
        resizeObserver?.disconnect();
        finish({ kind: "cancel" });
      },
    });

    // Layout is settled once the modal is attached to the DOM.
    requestAnimationFrame(() => render());
  });
}
