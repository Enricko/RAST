import assert from "node:assert/strict";
import test from "node:test";

import {
  appsValue,
  checkedText,
  codecRows,
  deviceTile,
  driverText,
  endsText,
  engineLoadText,
  grantSwitches,
  inUseValue,
  leaseLine,
  memoryText,
  monitorFor,
  parseGrants,
  parseLeases,
  parseReport,
  parseSlotsInput,
  slotsFieldValue,
  defaultSlotsLabel,
} from "../src/apps/controlpanel/hardware-view";
import { parseGpus } from "../src/apps/monitor/gpu";

const GIB = 1024 ** 3;

const answer = {
  revision: 41,
  devices: [
    { key: "0000:00:02.0", id: "gpu0", kind: "gpu", vendor: "intel", label: "UHD Graphics 630", apis: ["vaapi"], codecs: ["h264", "hevc"], available: true, message: null, state: "awake", encoderPercent: 6.0, slots: 4, slotsDefault: 4, used: 1, apps: 1 },
    { key: "0000:01:00.0", id: "gpu1", kind: "gpu", vendor: "nvidia", label: "GeForce GTX 1660 Ti", apis: [], codecs: [], available: true, message: "Install libnvidia-encode-595 at 595.112.07", state: "asleep", encoderPercent: null, slots: 4, slotsDefault: 4, used: 0, apps: 0 },
    { key: "cpu", id: "cpu", kind: "cpu", vendor: null, label: "CPU · 6 cores", apis: ["software"], codecs: ["h264"], available: true, message: null, state: null, encoderPercent: null, slots: 1, slotsDefault: 1, used: 0, apps: 1 },
  ],
  leases: [
    { leaseId: "hl_a", app: { id: "browser", name: "RAST Browser" }, user: { id: 7, username: "maya", displayName: "Maya" }, kind: "video-encode", codec: "h264", width: 1920, height: 1080, fps: 60, api: "vaapi", element: "vah264enc", device: "0000:00:02.0", slots: 1, startedAt: 1796529600000 },
  ],
};

const monitor = parseGpus([
  { id: "gpu0", pciAddress: "0000:00:02.0", vendor: "intel", label: "UHD", state: "awake", loadPercent: 12.3, encoderPercent: 6, memoryShared: true },
  { id: "gpu1", pciAddress: "0000:01:00.0", vendor: "nvidia", label: "GTX", state: "asleep", memoryTotalBytes: 6 * GIB },
]);

test("parsing the leases answer reads devices and leases", () => {
  const parsed = parseLeases(answer);
  assert.equal(parsed.revision, 41);
  assert.equal(parsed.devices.length, 3);
  assert.equal(parsed.devices[0].slotsDefault, 4);
  assert.equal(parsed.devices[2].state, null);
  assert.equal(parsed.leases[0].user.displayName, "Maya");
  assert.deepEqual(parseLeases(null), { revision: 0, devices: [], leases: [] });
  assert.equal(parseLeases({ devices: [{}, 3, null], leases: [{ app: {} }] }).devices.length, 0);
});

test("a device tile with load and leases", () => {
  const [intel] = parseLeases(answer).devices;
  assert.equal(deviceTile(intel, monitorFor(intel, monitor)).value, "Load 12 % · 1 of 4 in use");
  assert.equal(deviceTile(intel, null).value, "1 of 4 in use");
});

test("awake, idle, asleep, unavailable and needs-a-driver tiles", () => {
  const [intel, nvidia, cpu] = parseLeases(answer).devices;
  const idle = { ...intel, used: 0, state: "idle" as const };
  assert.equal(deviceTile(idle, null).value, "Idle · 4 free");
  assert.equal(deviceTile({ ...intel, used: 0 }, monitorFor(intel, monitor)).value, "Load 12 % · 4 free");
  assert.equal(deviceTile({ ...intel, used: 0 }, null).value, "Idle · 4 free");
  const asleep = { ...intel, used: 0, codecs: ["h264"], state: "asleep" as const };
  assert.equal(deviceTile(asleep, null).value, "Asleep · 4 free");
  assert.equal(deviceTile({ ...nvidia, codecs: ["h264"], message: null }, monitorFor(nvidia, monitor)).value, "Asleep · 4 free");
  assert.equal(deviceTile({ ...intel, used: 0, state: "unavailable" }, null).value, "No reading");
  assert.equal(deviceTile({ ...intel, used: 0, state: "waiting" }, null).value, "Waiting · 4 free");
  const needs = deviceTile(nvidia, monitorFor(nvidia, monitor));
  assert.equal(needs.value, "Needs a driver package");
  assert.equal(needs.tone, "warn");
  assert.equal(needs.needsDriver, true);
  assert.equal(deviceTile(cpu).value, "Idle · 1 free");
  assert.equal(deviceTile({ ...cpu, used: 1 }).value, "1 of 1 in use");
  assert.equal(deviceTile({ ...cpu, slots: 0 }).value, "Not taking work");
});

test("a device that left no codec and no message is not a driver problem", () => {
  const [, , cpu] = parseLeases(answer).devices;
  assert.equal(deviceTile({ ...cpu, codecs: [] }).needsDriver, false);
});

test("In use and Apps tile values", () => {
  const { leases } = parseLeases(answer);
  assert.equal(inUseValue([]), "All free");
  assert.equal(inUseValue(leases), "1 encoder in use");
  assert.equal(inUseValue([...leases, ...leases]), "2 encoders in use");
  const grants = parseGrants({
    devices: [{ key: "cpu", id: "cpu", kind: "cpu", label: "CPU", present: true }],
    apps: [{ appId: "browser", packageId: "rast-browser", name: "RAST Browser", running: true, devices: ["cpu"], leases: 0 }, { appId: "b", packageId: "b", name: "B", running: false, devices: [], leases: 0 }],
  });
  assert.equal(appsValue(grants.apps, grants.devices), "1 app allowed");
  assert.equal(appsValue([], []), "Choose apps");
  assert.equal(appsValue([grants.apps[1]], grants.devices), "Choose apps");
});

test("lease line, ends text and checked text", () => {
  const { leases } = parseLeases(answer);
  assert.equal(leaseLine(leases[0]), "H.264 1920×1080 · 60 fps");
  assert.equal(leaseLine({ codec: "hevc", width: 1280, height: 720, fps: 30 }), "HEVC 1280×720 · 30 fps");
  assert.equal(endsText(1), "Ends 1 encode");
  assert.equal(endsText(3), "Ends 3 encodes");
  const now = Date.now();
  assert.equal(checkedText(now - 5 * 60_000, false), "Checked 5 min ago");
  assert.equal(checkedText(now - 1000, false), "Checked just now");
  assert.equal(checkedText(now, true), "Checking…");
  assert.equal(checkedText(null, false), "Not checked yet");
});

test("codec rows say what is confirmed and keep the hint of what is missing", () => {
  const report = parseReport({
    scannedAt: 1,
    scanning: false,
    gpus: [{ pciAddress: "0000:00:02.0", name: "UHD", vendor: "intel", driver: "i915", renderNode: "renderD128", available: true, problem: null, nvidia: null }],
    video: [
      { device: "/dev/dri/renderD128", pciAddress: "0000:00:02.0", api: "vaapi", codec: "h264", direction: "encode", element: "vah264enc", confirmed: true },
      { device: "/dev/dri/renderD128", pciAddress: "0000:00:02.0", api: "vaapi", codec: "hevc", direction: "encode", element: "vah265enc", confirmed: false, hint: "Install intel-media-va-driver", failure: "failed" },
      { device: "/dev/dri/renderD128", pciAddress: "0000:00:02.0", api: "vaapi", codec: "h264", direction: "decode", element: "vah264dec", confirmed: true },
      { device: "cpu", pciAddress: null, api: "software", codec: "h264", direction: "encode", element: "x264enc", confirmed: true },
    ],
    probe: { state: "done", skipping: ["0000:01:00.0"], kept: 2 },
  });
  assert.deepEqual(codecRows({ key: "0000:00:02.0", kind: "gpu" }, report.video), [
    { codec: "h264", confirmed: true, text: "H.264 · VA-API · vah264enc", hint: null },
    { codec: "hevc", confirmed: false, text: "HEVC · VA-API", hint: "Install intel-media-va-driver" },
  ]);
  assert.equal(codecRows({ key: "cpu", kind: "cpu" }, report.video)[0].text, "H.264 · Software · x264enc");
  assert.deepEqual(report.probe.skipping, ["0000:01:00.0"]);
  assert.equal(report.probe.kept, 2);
  assert.equal(driverText(report.gpus[0]), "i915");
  assert.equal(driverText(undefined), "—");
  assert.equal(parseReport(undefined).scanning, false);
});

test("engine load and memory read the monitor", () => {
  const [intel, nvidia] = parseLeases(answer).devices;
  assert.equal(engineLoadText(intel, monitorFor(intel, monitor)), "6 %");
  assert.equal(engineLoadText(nvidia, monitorFor(nvidia, monitor)), "Asleep");
  assert.equal(engineLoadText({ ...intel, encoderPercent: null }, null), "No reading");
  assert.equal(memoryText(monitorFor(intel, monitor)), "Shared with the system");
  assert.equal(memoryText(monitorFor(nvidia, monitor)), "6 GiB");
  assert.equal(memoryText(null), "No reading");
});

test("the At once field: default, range and whole numbers", () => {
  assert.deepEqual(parseSlotsInput("", 4), { ok: true, slots: null });
  assert.deepEqual(parseSlotsInput("4", 4), { ok: true, slots: null });
  assert.deepEqual(parseSlotsInput(" 2 ", 4), { ok: true, slots: 2 });
  assert.deepEqual(parseSlotsInput("0", 4), { ok: true, slots: 0 });
  assert.deepEqual(parseSlotsInput("32", 4), { ok: true, slots: 32 });
  for (const bad of ["33", "-1", "1.5", "abc", "1e1"]) assert.equal(parseSlotsInput(bad, 4).ok, false, bad);
  assert.equal(defaultSlotsLabel(4), "Default (4)");
  assert.equal(slotsFieldValue({ slots: 4, slotsDefault: 4 }), "");
  assert.equal(slotsFieldValue({ slots: 1, slotsDefault: 4 }), "1");
});

test("grant switches show a device that left while its grant stays", () => {
  const grants = parseGrants({
    devices: [
      { key: "0000:00:02.0", id: "gpu0", kind: "gpu", label: "UHD Graphics 630", present: true },
      { key: "0000:03:00.0", id: "gpu1", kind: "gpu", label: "Old card", present: false },
      { key: "video11", id: "video11", kind: "v4l2", label: "Video encoder", present: false },
      { key: "cpu", id: "cpu", kind: "cpu", label: "CPU · 6 cores", present: true },
    ],
    apps: [{ appId: "browser", packageId: "rast-browser", name: "RAST Browser", running: true, devices: ["0000:00:02.0", "0000:03:00.0"], leases: 1 }],
  });
  const rows = grantSwitches(grants.apps[0], grants.devices, parseLeases(answer).leases);
  assert.deepEqual(
    rows.map((r) => [r.key, r.allowed, r.present, r.leases]),
    [["0000:00:02.0", true, true, 1], ["0000:03:00.0", true, false, 0], ["cpu", false, true, 0]],
  );
  assert.equal(rows[1].label, "Old card (not present)");
  assert.deepEqual(parseGrants(undefined), { devices: [], apps: [] });
});

test("a stored probe's finish time stands in for the scan time", () => {
  assert.equal(parseReport({ scannedAt: null, probe: { state: "done", finishedAt: 5 } }).scannedAt, 5);
  assert.equal(parseReport({ scannedAt: 9, probe: { finishedAt: 5 } }).scannedAt, 9);
});
