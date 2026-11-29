// Pure geometry helpers for non-destructive wallpaper display framing.
import type { WallpaperPosition } from "./appearance";

export interface Dimensions { width: number; height: number; }
export interface WallpaperFraming { cropX: number; cropY: number; cropZoom: number; }
export interface FramingPreviewRect { x: number; y: number; width: number; height: number; }

export const DEFAULT_FRAMING: WallpaperFraming = { cropX: 50, cropY: 50, cropZoom: 1 };
export const MIN_CROP_ZOOM = 1;
export const MAX_CROP_ZOOM = 4;

export function clamp(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min;
  if (max < min) return min;
  return Math.min(max, Math.max(min, value));
}

export function round2(value: number): number {
  return Math.round(value * 100) / 100;
}

export function normalizeFraming(input?: Partial<WallpaperFraming> | null): WallpaperFraming {
  return {
    cropX: round2(clamp(Number(input?.cropX ?? DEFAULT_FRAMING.cropX), 0, 100)),
    cropY: round2(clamp(Number(input?.cropY ?? DEFAULT_FRAMING.cropY), 0, 100)),
    cropZoom: round2(clamp(Number(input?.cropZoom ?? DEFAULT_FRAMING.cropZoom), MIN_CROP_ZOOM, MAX_CROP_ZOOM)),
  };
}

export function isDefaultFraming(framing: WallpaperFraming): boolean {
  return (
    Math.abs(framing.cropX - 50) <= 0.05 &&
    Math.abs(framing.cropY - 50) <= 0.05 &&
    framing.cropZoom <= 1.001
  );
}

export function positionToCropPercent(position: WallpaperPosition): { cropX: number; cropY: number } {
  switch (position) {
    case "top-left": return { cropX: 0, cropY: 0 };
    case "top": return { cropX: 50, cropY: 0 };
    case "top-right": return { cropX: 100, cropY: 0 };
    case "left": return { cropX: 0, cropY: 50 };
    case "right": return { cropX: 100, cropY: 50 };
    case "bottom-left": return { cropX: 0, cropY: 100 };
    case "bottom": return { cropX: 50, cropY: 100 };
    case "bottom-right": return { cropX: 100, cropY: 100 };
    case "center":
    default: return { cropX: 50, cropY: 50 };
  }
}

export function describeAspectRatio(width: number, height: number): string {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) return "16:9";
  const ratio = clamp(width / height, 0.4, 4);
  const known: Array<[number, string]> = [
    [16 / 9, "16:9"], [16 / 10, "16:10"], [21 / 9, "21:9"], [64 / 27, "21:9"], [43 / 18, "21:9"],
    [32 / 9, "32:9"], [3 / 2, "3:2"], [4 / 3, "4:3"], [5 / 4, "5:4"], [1, "1:1"],
    [9 / 16, "9:16"], [9 / 19.5, "9:19.5"], [3 / 4, "3:4"],
  ];
  for (const [target, label] of known) {
    if (Math.abs(ratio - target) <= 0.03) return label;
  }
  return `${ratio.toFixed(2)}:1`;
}

export function computePreviewFrame(stage: Dimensions, screen: Dimensions, padding = 16): FramingPreviewRect {
  const availW = Math.max(40, stage.width - padding * 2);
  const availH = Math.max(40, stage.height - padding * 2);
  const ratio = screen.width > 0 && screen.height > 0 ? clamp(screen.width / screen.height, 0.4, 4) : 16 / 9;
  let width = availW;
  let height = width / ratio;
  if (height > availH) {
    height = availH;
    width = height * ratio;
  }
  return { x: (stage.width - width) / 2, y: (stage.height - height) / 2, width, height };
}

export function panFramingByDrag(
  framing: WallpaperFraming,
  dx: number,
  dy: number,
  frame: Dimensions,
  image: Dimensions,
): WallpaperFraming {
  const norm = normalizeFraming(framing);
  const fw = Math.max(1, frame.width);
  const fh = Math.max(1, frame.height);
  const iw = image.width > 0 ? image.width : fw;
  const ih = image.height > 0 ? image.height : fh;
  const coverScale = Math.max(fw / iw, fh / ih);
  const renderedW = iw * coverScale * norm.cropZoom;
  const renderedH = ih * coverScale * norm.cropZoom;
  const travelX = Math.max(0, renderedW - fw);
  const travelY = Math.max(0, renderedH - fh);
  const nextX = travelX > 1 ? clamp(norm.cropX - (dx / travelX) * 100, 0, 100) : norm.cropX;
  const nextY = travelY > 1 ? clamp(norm.cropY - (dy / travelY) * 100, 0, 100) : norm.cropY;
  return { cropX: round2(nextX), cropY: round2(nextY), cropZoom: norm.cropZoom };
}
