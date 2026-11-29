// Pure geometry helpers for the interactive custom wallpaper cropper.
//
// Keeps all coordinate transforms, zoom limits, pan clamping and output sizing
// deterministic and testable without a browser DOM.

export type CropAspectId = "screen" | "16:9" | "21:9" | "4:3" | "original";

export interface Dimensions {
  width: number;
  height: number;
}

export interface CropFrame {
  /** Frame origin inside the stage (CSS px). */
  x: number;
  y: number;
  /** Frame dimensions inside the stage (CSS px). */
  width: number;
  height: number;
}

export interface CropState {
  aspect: CropAspectId;
  /** Zoom multiplier >= 1 (1 = image tightly covers the crop frame). */
  zoom: number;
  /**
   * Normalized pan offset from the image center in [-1, 1] along each axis.
   * 0 centers the image in the crop frame; -1 / +1 aligns the image edges with
   * the crop frame edges without ever exposing empty space.
   */
  panX: number;
  panY: number;
}

export interface CropGeometry {
  frame: CropFrame;
  /** Rendered image size in stage CSS px at the clamped zoom. */
  imageWidth: number;
  imageHeight: number;
  /** Top-left of the rendered image in stage CSS px. */
  imageX: number;
  imageY: number;
  /** Clamped state values used for rendering. */
  zoom: number;
  maxZoom: number;
  panX: number;
  panY: number;
  /** Maximum travel distance from center in stage CSS px on each axis. */
  maxOffsetX: number;
  maxOffsetY: number;
}

export interface SourceCropRect {
  sx: number;
  sy: number;
  sw: number;
  sh: number;
  /** Recommended output pixel dimensions (clamped to server bounds). */
  outWidth: number;
  outHeight: number;
}

/** Matches backend `src/appearance/mod.rs` minimum dimensions. */
export const MIN_WALLPAPER_WIDTH = 320;
export const MIN_WALLPAPER_HEIGHT = 180;
/** Default upper bound on exported cropped wallpaper width/height (4K UHD). */
export const MAX_EXPORT_SIDE = 3840;
/** Hard upper bound on zoom slider regardless of image size. */
export const HARD_MAX_ZOOM = 4;

export interface CropAspectPreset {
  id: CropAspectId;
  label: string;
}

export const CROP_ASPECT_PRESETS: readonly CropAspectPreset[] = [
  { id: "screen", label: "Match screen" },
  { id: "16:9", label: "16:9" },
  { id: "21:9", label: "21:9" },
  { id: "4:3", label: "4:3" },
  { id: "original", label: "Original" },
];

export function clamp(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min;
  if (max < min) return min;
  return Math.min(max, Math.max(min, value));
}

export function resolveAspectRatio(
  aspect: CropAspectId,
  image: Dimensions,
  screen: Dimensions,
): number {
  switch (aspect) {
    case "16:9":
      return 16 / 9;
    case "21:9":
      return 21 / 9;
    case "4:3":
      return 4 / 3;
    case "original":
      return safeRatio(image.width, image.height, 16 / 9);
    case "screen":
    default:
      return safeRatio(screen.width, screen.height, 16 / 9);
  }
}

function safeRatio(width: number, height: number, fallback: number): number {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    return fallback;
  }
  return clamp(width / height, 0.4, 4);
}

/** Format a human-friendly ratio label like "16:9", "16:10", "3:2" or "1.78:1". */
export function describeAspectRatio(width: number, height: number): string {
  const ratio = safeRatio(width, height, 16 / 9);
  const known: Array<[number, string]> = [
    [16 / 9, "16:9"],
    [16 / 10, "16:10"],
    [21 / 9, "21:9"],
    [64 / 27, "21:9"],
    [43 / 18, "21:9"],
    [32 / 9, "32:9"],
    [3 / 2, "3:2"],
    [4 / 3, "4:3"],
    [5 / 4, "5:4"],
    [1, "1:1"],
    [9 / 16, "9:16"],
    [9 / 19.5, "9:19.5"],
    [3 / 4, "3:4"],
  ];
  for (const [target, label] of known) {
    if (Math.abs(ratio - target) <= 0.03) return label;
  }
  return `${ratio.toFixed(2)}:1`;
}

/**
 * Compute the largest centered crop frame inside `stage` matching `aspectRatio`
 * with breathing room `padding` around the edges.
 */
export function computeCropFrame(
  stage: Dimensions,
  aspectRatio: number,
  padding = 20,
): CropFrame {
  const availW = Math.max(40, stage.width - padding * 2);
  const availH = Math.max(40, stage.height - padding * 2);
  const ratio = clamp(aspectRatio, 0.4, 4);

  let width = availW;
  let height = width / ratio;
  if (height > availH) {
    height = availH;
    width = height * ratio;
  }
  return {
    x: (stage.width - width) / 2,
    y: (stage.height - height) / 2,
    width,
    height,
  };
}

/**
 * Maximum zoom factor that keeps the cropped source area at least
 * `MIN_WALLPAPER_WIDTH × MIN_WALLPAPER_HEIGHT` (always >= 1).
 */
export function computeMaxZoom(image: Dimensions, aspectRatio: number): number {
  const imgRatio = safeRatio(image.width, image.height, 16 / 9);
  const ratio = clamp(aspectRatio, 0.4, 4);
  // Source crop size at zoom = 1 (cover fit).
  const baseSourceW = imgRatio >= ratio ? image.height * ratio : image.width;
  const baseSourceH = imgRatio >= ratio ? image.height : image.width / ratio;
  const maxByW = baseSourceW / MIN_WALLPAPER_WIDTH;
  const maxByH = baseSourceH / MIN_WALLPAPER_HEIGHT;
  const limit = Math.min(HARD_MAX_ZOOM, maxByW, maxByH);
  return Math.max(1, Math.floor(limit * 100) / 100);
}

/** Compute full stage geometry for the current crop state. */
export function computeCropGeometry(
  stage: Dimensions,
  image: Dimensions,
  screen: Dimensions,
  state: CropState,
  padding = 20,
): CropGeometry {
  const aspectRatio = resolveAspectRatio(state.aspect, image, screen);
  const frame = computeCropFrame(stage, aspectRatio, padding);
  const maxZoom = computeMaxZoom(image, aspectRatio);
  const zoom = clamp(state.zoom, 1, maxZoom);

  // Scale needed so the image covers the crop frame at zoom = 1.
  const baseScale = Math.max(frame.width / image.width, frame.height / image.height);
  const scale = baseScale * zoom;
  const imageWidth = image.width * scale;
  const imageHeight = image.height * scale;

  const maxOffsetX = Math.max(0, (imageWidth - frame.width) / 2);
  const maxOffsetY = Math.max(0, (imageHeight - frame.height) / 2);

  const panX = maxOffsetX > 0 ? clamp(state.panX, -1, 1) : 0;
  const panY = maxOffsetY > 0 ? clamp(state.panY, -1, 1) : 0;

  const centerX = frame.x + frame.width / 2 + panX * maxOffsetX;
  const centerY = frame.y + frame.height / 2 + panY * maxOffsetY;

  return {
    frame,
    imageWidth,
    imageHeight,
    imageX: centerX - imageWidth / 2,
    imageY: centerY - imageHeight / 2,
    zoom,
    maxZoom,
    panX,
    panY,
    maxOffsetX,
    maxOffsetY,
  };
}

/** Apply a pointer drag delta (in stage CSS px) and return clamped pan values. */
export function panByPixels(
  geometry: CropGeometry,
  dx: number,
  dy: number,
): { panX: number; panY: number } {
  const panX =
    geometry.maxOffsetX > 0.5
      ? clamp(geometry.panX + dx / geometry.maxOffsetX, -1, 1)
      : 0;
  const panY =
    geometry.maxOffsetY > 0.5
      ? clamp(geometry.panY + dy / geometry.maxOffsetY, -1, 1)
      : 0;
  return { panX, panY };
}

/**
 * Convert the current crop geometry into source image pixels and export canvas
 * dimensions (never smaller than the backend minimum, never larger than
 * `MAX_EXPORT_SIDE`).
 */
export function computeSourceCropRect(
  geometry: CropGeometry,
  image: Dimensions,
  maxExportSide = MAX_EXPORT_SIDE,
): SourceCropRect {
  const scaleX = image.width / geometry.imageWidth;
  const scaleY = image.height / geometry.imageHeight;

  let sx = (geometry.frame.x - geometry.imageX) * scaleX;
  let sy = (geometry.frame.y - geometry.imageY) * scaleY;
  let sw = geometry.frame.width * scaleX;
  let sh = geometry.frame.height * scaleY;

  sw = clamp(sw, 1, image.width);
  sh = clamp(sh, 1, image.height);
  sx = clamp(sx, 0, Math.max(0, image.width - sw));
  sy = clamp(sy, 0, Math.max(0, image.height - sh));

  let outWidth = Math.round(sw);
  let outHeight = Math.round(sh);

  // Downscale very large crops (e.g. > 4K) while preserving aspect ratio.
  const largest = Math.max(outWidth, outHeight);
  if (largest > maxExportSide) {
    const factor = maxExportSide / largest;
    outWidth = Math.max(1, Math.round(outWidth * factor));
    outHeight = Math.max(1, Math.round(outHeight * factor));
  }

  // Ensure the exported canvas satisfies backend minimums even if a tiny image
  // was cropped to a different aspect ratio (upscales cleanly preserving ratio).
  if (outWidth < MIN_WALLPAPER_WIDTH || outHeight < MIN_WALLPAPER_HEIGHT) {
    const up = Math.max(MIN_WALLPAPER_WIDTH / outWidth, MIN_WALLPAPER_HEIGHT / outHeight);
    outWidth = Math.ceil(outWidth * up);
    outHeight = Math.ceil(outHeight * up);
  }

  return {
    sx: Math.round(sx),
    sy: Math.round(sy),
    sw: Math.max(1, Math.round(sw)),
    sh: Math.max(1, Math.round(sh)),
    outWidth,
    outHeight,
  };
}
