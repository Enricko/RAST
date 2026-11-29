import assert from "node:assert/strict";
import test from "node:test";

import {
  DEFAULT_FRAMING,
  computePreviewFrame,
  describeAspectRatio,
  isDefaultFraming,
  normalizeFraming,
  panFramingByDrag,
  positionToCropPercent,
} from "../src/core/wallpaper-crop-math";

test("normalizeFraming clamps focal point to 0..100 and zoom to 1..4", () => {
  assert.deepEqual(normalizeFraming(undefined), DEFAULT_FRAMING);
  assert.deepEqual(normalizeFraming({ cropX: -20, cropY: 140, cropZoom: 9 }), {
    cropX: 0,
    cropY: 100,
    cropZoom: 4,
  });
  assert.deepEqual(normalizeFraming({ cropX: 33.333, cropY: 66.666, cropZoom: 0.4 }), {
    cropX: 33.33,
    cropY: 66.67,
    cropZoom: 1,
  });
});

test("isDefaultFraming distinguishes untouched defaults from custom display crop", () => {
  assert.equal(isDefaultFraming({ cropX: 50, cropY: 50, cropZoom: 1 }), true);
  assert.equal(isDefaultFraming({ cropX: 50, cropY: 50, cropZoom: 1.25 }), false);
  assert.equal(isDefaultFraming({ cropX: 30, cropY: 50, cropZoom: 1 }), false);
});

test("positionToCropPercent aligns 9-point grid presets with focal coordinates", () => {
  assert.deepEqual(positionToCropPercent("top-left"), { cropX: 0, cropY: 0 });
  assert.deepEqual(positionToCropPercent("center"), { cropX: 50, cropY: 50 });
  assert.deepEqual(positionToCropPercent("bottom-right"), { cropX: 100, cropY: 100 });
  assert.deepEqual(positionToCropPercent("top"), { cropX: 50, cropY: 0 });
  assert.deepEqual(positionToCropPercent("right"), { cropX: 100, cropY: 50 });
});

test("describeAspectRatio recognises common screen ratios", () => {
  assert.equal(describeAspectRatio(1920, 1080), "16:9");
  assert.equal(describeAspectRatio(2560, 1600), "16:10");
  assert.equal(describeAspectRatio(3440, 1440), "21:9");
  assert.equal(describeAspectRatio(1600, 1200), "4:3");
});

test("computePreviewFrame centers the screen ratio inside the stage", () => {
  const frame = computePreviewFrame({ width: 600, height: 340 }, { width: 1920, height: 1080 }, 16);
  assert.ok(frame.x >= 16 - 1e-6);
  assert.ok(frame.y >= 16 - 1e-6);
  assert.ok(Math.abs(frame.width / frame.height - 16 / 9) < 1e-6);
  assert.ok(Math.abs(frame.x + frame.width / 2 - 300) < 1e-6);
  assert.ok(Math.abs(frame.y + frame.height / 2 - 170) < 1e-6);
});

test("dragging portrait wallpaper vertically pans cropY without modifying source image", () => {
  const frame = { width: 480, height: 270 };
  const portrait = { width: 2000, height: 3000 };
  const start = { cropX: 50, cropY: 50, cropZoom: 1 };

  const pannedUp = panFramingByDrag(start, 0, -100, frame, portrait);
  assert.equal(pannedUp.cropX, 50);
  assert.ok(pannedUp.cropY > 50 && pannedUp.cropY <= 100);

  const zoomed = { cropX: 50, cropY: 50, cropZoom: 2 };
  const pannedRight = panFramingByDrag(zoomed, 120, 0, frame, portrait);
  assert.ok(pannedRight.cropX < 50 && pannedRight.cropX >= 0);
});
