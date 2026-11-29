import assert from "node:assert/strict";
import test from "node:test";

import {
  MIN_WALLPAPER_HEIGHT,
  MIN_WALLPAPER_WIDTH,
  computeCropFrame,
  computeCropGeometry,
  computeMaxZoom,
  computeSourceCropRect,
  describeAspectRatio,
  panByPixels,
  resolveAspectRatio,
} from "../src/core/wallpaper-crop-math";

test("aspect ratio presets resolve screen, fixed and original ratios", () => {
  const image = { width: 3000, height: 2000 }; // 3:2
  const screen = { width: 2560, height: 1440 }; // 16:9
  assert.ok(Math.abs(resolveAspectRatio("screen", image, screen) - 16 / 9) < 1e-6);
  assert.ok(Math.abs(resolveAspectRatio("16:9", image, screen) - 16 / 9) < 1e-6);
  assert.ok(Math.abs(resolveAspectRatio("21:9", image, screen) - 21 / 9) < 1e-6);
  assert.ok(Math.abs(resolveAspectRatio("4:3", image, screen) - 4 / 3) < 1e-6);
  assert.ok(Math.abs(resolveAspectRatio("original", image, screen) - 1.5) < 1e-6);
});

test("describeAspectRatio recognises common screen ratios", () => {
  assert.equal(describeAspectRatio(1920, 1080), "16:9");
  assert.equal(describeAspectRatio(2560, 1600), "16:10");
  assert.equal(describeAspectRatio(3440, 1440), "21:9");
  assert.equal(describeAspectRatio(1600, 1200), "4:3");
});

test("crop frame stays centered inside stage with requested aspect ratio", () => {
  const frame = computeCropFrame({ width: 600, height: 340 }, 16 / 9, 20);
  assert.ok(frame.x >= 20 - 1e-6);
  assert.ok(frame.y >= 20 - 1e-6);
  assert.ok(Math.abs(frame.width / frame.height - 16 / 9) < 1e-6);
  assert.ok(Math.abs(frame.x + frame.width / 2 - 300) < 1e-6);
  assert.ok(Math.abs(frame.y + frame.height / 2 - 170) < 1e-6);
});

test("portrait photo cropped to 16:9 screen covers frame completely and allows vertical panning", () => {
  const stage = { width: 600, height: 360 };
  const image = { width: 2000, height: 3000 };
  const screen = { width: 1920, height: 1080 };

  const centered = computeCropGeometry(stage, image, screen, {
    aspect: "screen",
    zoom: 1,
    panX: 0,
    panY: 0,
  });
  // Image covers the entire frame with no empty gaps.
  assert.ok(centered.imageX <= centered.frame.x + 1e-6);
  assert.ok(centered.imageY <= centered.frame.y + 1e-6);
  assert.ok(centered.imageX + centered.imageWidth >= centered.frame.x + centered.frame.width - 1e-6);
  assert.ok(centered.imageY + centered.imageHeight >= centered.frame.y + centered.frame.height - 1e-6);
  // At zoom 1, horizontal travel is 0 while vertical travel is positive.
  assert.ok(centered.maxOffsetX < 0.01);
  assert.ok(centered.maxOffsetY > 50);

  // Panning past the edge clamps cleanly inside the source image.
  const dragged = panByPixels(centered, 1000, -10000);
  assert.equal(dragged.panX, 0);
  assert.equal(dragged.panY, -1);

  const bottomEdge = computeCropGeometry(stage, image, screen, {
    aspect: "screen",
    zoom: 1,
    panX: dragged.panX,
    panY: dragged.panY,
  });
  const rect = computeSourceCropRect(bottomEdge, image);
  assert.equal(rect.sx, 0);
  assert.equal(rect.sw, 2000);
  assert.equal(rect.sy + rect.sh, 3000);
  assert.ok(Math.abs(rect.outWidth / rect.outHeight - 16 / 9) < 0.02);
});

test("zooming increases detail crop and clamps max zoom above server minimum dimensions", () => {
  const smallImage = { width: 800, height: 450 };
  const maxZoom = computeMaxZoom(smallImage, 16 / 9);
  assert.equal(maxZoom, 2.5);

  const geom = computeCropGeometry(
    { width: 600, height: 340 },
    smallImage,
    { width: 1920, height: 1080 },
    { aspect: "16:9", zoom: 10, panX: 0, panY: 0 },
  );
  assert.equal(geom.zoom, 2.5);
  const rect = computeSourceCropRect(geom, smallImage);
  assert.ok(rect.outWidth >= MIN_WALLPAPER_WIDTH);
  assert.ok(rect.outHeight >= MIN_WALLPAPER_HEIGHT);
});

test("very large source crops downscale to max export side preserving ratio", () => {
  const huge = { width: 7680, height: 4320 };
  const geom = computeCropGeometry(
    { width: 600, height: 340 },
    huge,
    { width: 1920, height: 1080 },
    { aspect: "16:9", zoom: 1, panX: 0, panY: 0 },
  );
  const rect = computeSourceCropRect(geom, huge, 3840);
  assert.equal(rect.outWidth, 3840);
  assert.equal(rect.outHeight, 2160);
});
