import assert from "node:assert/strict";
import test from "node:test";

import { gpuAiLine, gpuCardView, gpuSeriesValue, hasGpus, parseGpuHistory, parseGpus } from "../src/apps/monitor/gpu";

const GIB = 1024 ** 3;

const intel = {
  id: "gpu0", pciAddress: "0000:00:02.0", vendor: "intel", label: "UHD Graphics 630",
  state: "awake", source: "pmu", loadPercent: 4.1, encoderPercent: 0, decoderPercent: null,
  engines: { render: 4.1, video: 0, videoEnhance: 0, copy: 0 },
  memoryUsedBytes: null, memoryTotalBytes: null, memoryShared: true,
  temperatureC: null, powerWatts: null, clockMhz: 350, needs: null, message: null,
};
const nvidiaAsleep = {
  id: "gpu1", pciAddress: "0000:01:00.0", vendor: "nvidia", label: "GeForce GTX 1660 Ti",
  state: "asleep", source: null, loadPercent: null, encoderPercent: null, decoderPercent: null, engines: null,
  memoryUsedBytes: null, memoryTotalBytes: 6 * GIB, memoryShared: false,
  temperatureC: null, powerWatts: null, clockMhz: null, needs: null, message: null,
};
const nvidiaLive = {
  ...nvidiaAsleep, state: "awake", source: "nvml", loadPercent: 9, encoderPercent: 6, decoderPercent: 0,
  memoryUsedBytes: 1.2 * GIB, temperatureC: 52, powerWatts: 21.4, clockMhz: 1455,
};

test("the panel hides when gpus is empty, missing or malformed", () => {
  assert.equal(hasGpus([]), false);
  assert.equal(hasGpus(undefined), false);
  assert.equal(hasGpus(null), false);
  assert.equal(hasGpus("gpu0"), false);
  assert.equal(hasGpus([null, 3, { state: "awake" }]), false);
  assert.equal(hasGpus([intel]), true);
  assert.deepEqual(parseGpus(undefined), []);
});

test("an asleep GPU reads Asleep with its memory size", () => {
  const view = gpuCardView(parseGpus([nvidiaAsleep])[0]);
  assert.equal(view.value, "Asleep");
  assert.equal(view.sub, "Sleeping · 6 GiB");
  assert.equal(view.memoryFraction, null);
  assert.equal(gpuSeriesValue(parseGpus([nvidiaAsleep])[0]), 0);
});

test("an idle (resting) GPU reads Idle and plots 0", () => {
  const gpu = parseGpus([{ ...nvidiaLive, state: "idle", loadPercent: 0, encoderPercent: 0 }])[0];
  assert.equal(gpuCardView(gpu).value, "Idle");
  assert.equal(gpuSeriesValue(gpu), 0);
});

test("live values: load, encoder, memory bar, temperature and power", () => {
  const gpu = parseGpus([nvidiaLive])[0];
  const view = gpuCardView(gpu);
  assert.equal(view.value, "9%");
  assert.equal(view.sub, "Encoder 6% · 1.2 GiB of 6 GiB · 52 °C · 21 W");
  assert.ok(view.memoryFraction !== null && Math.abs(view.memoryFraction - 0.2) < 1e-9);
  assert.equal(view.live, true);
  assert.equal(gpuSeriesValue(gpu), 9);
});

test("fields a vendor lacks stay out (Intel: no temperature, shared memory, clock)", () => {
  const view = gpuCardView(parseGpus([intel])[0]);
  assert.equal(view.value, "4%");
  assert.equal(view.sub, "Encoder 0% · Shared memory · 350 MHz");
  assert.equal(view.memoryFraction, null);
  assert.ok(!view.sub.includes("°C") && !view.sub.includes(" W"));
});

test("an administrator sees the helper notice, with the message as tooltip", () => {
  const message = "restart rast-terminal.service to read NVIDIA and Intel load; open root shells end";
  const gpu = parseGpus([{ ...intel, source: "sysfs", loadPercent: null, encoderPercent: null, needs: "helper-restart", message }])[0];
  const view = gpuCardView(gpu);
  assert.equal(view.value, "—");
  assert.equal(view.sub, "Load needs a helper restart · Shared memory · 350 MHz");
  assert.equal(view.tooltip, message);
  assert.equal(gpuCardView(parseGpus([{ ...gpu, needs: "helper" }])[0]).sub.startsWith("Load needs the root helper"), true);
  assert.equal(gpuCardView(parseGpus([{ ...gpu, needs: "unit" }])[0]).sub.startsWith("Load needs the GPU metrics unit"), true);
});

test("non-admins get null needs and message and see no notice", () => {
  const gpu = parseGpus([{ ...intel, label: "Intel GPU", pciAddress: undefined, loadPercent: null, needs: null, message: null }])[0];
  const view = gpuCardView(gpu);
  assert.equal(view.value, "—");
  assert.ok(!view.sub.includes("helper"));
  assert.equal(view.tooltip, "");
});

test("unavailable shows the message for administrators and No reading for others", () => {
  const admin = gpuCardView(parseGpus([{ ...nvidiaAsleep, state: "unavailable", message: "the driver version changed" }])[0]);
  assert.equal(admin.value, "—");
  assert.equal(admin.sub, "the driver version changed");
  const other = gpuCardView(parseGpus([{ ...nvidiaAsleep, state: "unavailable", message: null }])[0]);
  assert.equal(other.sub, "No reading");
});

test("waiting and unknown states read as no value yet", () => {
  assert.equal(gpuCardView(parseGpus([{ ...nvidiaAsleep, state: "waiting" }])[0]).value, "—");
  assert.equal(parseGpus([{ ...nvidiaAsleep, state: "bogus" }])[0].state, "waiting");
});

test("history parses per device, clamps and keeps the last 60 points", () => {
  const points = Array.from({ length: 80 }, (_, i) => ({ ts: i, value: i === 79 ? 250 : i, state: "awake" }));
  const out = parseGpuHistory({
    metric: "gpu", available: true,
    devices: [{ id: "gpu0", points }, { id: "gpu1", points: [{ value: null }] }, { points: [] }],
  });
  assert.equal(out.gpu0.length, 60);
  assert.equal(out.gpu0[59], 100);
  assert.deepEqual(out.gpu1, []);
  assert.deepEqual(parseGpuHistory({ available: false, devices: [] }), {});
  assert.deepEqual(parseGpuHistory(null), {});
});

test("Ask AI gets one line per GPU", () => {
  assert.equal(gpuAiLine(parseGpus([nvidiaAsleep])[0]), "GPU GeForce GTX 1660 Ti: Asleep (Sleeping · 6 GiB)");
});
