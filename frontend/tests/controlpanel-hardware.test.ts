import assert from "node:assert/strict";
import test from "node:test";

import {
  appsValue,
  checkedText,
  codecRows,
  deviceStatus,
  deviceTitle,
  deviceType,
  readyValue,
  driverText,
  endsText,
  engineLoadText,
  grantSwitches,
  inUseValue,
  installErrorText,
  leaseLine,
  manualNeeds,
  MANUAL_TEXT,
  memoryText,
  needsLine,
  nvidiaDownloadText,
  nvidiaFallbackText,
  packageLine,
  repositoryLine,
  repositoryOff,
  systemNote,
  systemText,
  usesNvidiaDownload,
  monitorFor,
  parseGrants,
  parseLeases,
  parseReport,
  parseSlotsInput,
  slotsFieldValue,
  defaultSlotsLabel,
  endsSessionsText,
  installFor,
  parseSessions,
  ranFor,
  requirementState,
  sessionHelperText,
  sessionLine,
  REQUIREMENT_WORDS,
  SESSIONS_SWITCH_TEXT,
  ENGINE_SWITCH_TEXT,
  WEB_APPS_SWITCH_TEXT,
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

test("a device's status says ready, in use, asleep or needs software", () => {
  const [intel, nvidia, cpu] = parseLeases(answer).devices;
  assert.equal(deviceStatus(intel, monitorFor(intel, monitor)).text, "1 of 4 in use");
  assert.equal(deviceStatus({ ...intel, used: 0 }, null).text, "Ready");
  assert.equal(deviceStatus({ ...intel, used: 0, state: "asleep" }, null).text, "Asleep, wakes when an app needs it");
  assert.equal(deviceStatus({ ...intel, used: 0, state: "unavailable" }, null).text, "No reading");
  assert.equal(deviceStatus({ ...intel, used: 0, state: "waiting" }, null).text, "Waiting for the first reading");
  const needs = deviceStatus(nvidia, monitorFor(nvidia, monitor));
  assert.equal(needs.text, "Needs software to encode video");
  assert.equal(needs.tone, "warn");
  assert.equal(needs.needsSoftware, true);
  assert.equal(deviceStatus({ ...nvidia, codecs: ["h264"], message: null }, monitorFor(nvidia, monitor)).text, "Asleep, wakes when an app needs it");
  assert.equal(deviceStatus(cpu).text, "Ready");
  assert.equal(deviceStatus({ ...cpu, used: 1 }).text, "1 of 1 in use");
  assert.equal(deviceStatus({ ...cpu, slots: 0 }).tone, "off");
  assert.equal(deviceStatus({ ...cpu, codecs: [] }).needsSoftware, false);
});

test("device headings and types avoid jargon", () => {
  const [intel, , cpu] = parseLeases(answer).devices;
  assert.equal(deviceTitle(intel), "UHD Graphics 630");
  assert.equal(deviceTitle(cpu), "Processor (CPU)");
  assert.equal(deviceType(intel), "Graphics card (GPU)");
  assert.equal(deviceType(cpu), "Processor, encodes in software (6 cores)");
  assert.deepEqual(readyValue(parseLeases(answer).devices), { ready: 2, text: "3 devices" });
});

test("In use and Apps values", () => {
  const { leases } = parseLeases(answer);
  assert.equal(inUseValue([]), "Nothing");
  assert.equal(inUseValue(leases), "1 video being encoded");
  assert.equal(inUseValue([...leases, ...leases]), "2 videos being encoded");
  const grants = parseGrants({
    devices: [{ key: "cpu", id: "cpu", kind: "cpu", label: "CPU", present: true }],
    apps: [{ appId: "browser", packageId: "rast-browser", name: "RAST Browser", running: true, devices: ["cpu"], leases: 0 }, { appId: "b", packageId: "b", name: "B", running: false, devices: [], leases: 0 }],
  });
  assert.equal(appsValue(grants.apps, grants.devices), "1 app");
  assert.equal(appsValue([], []), "None yet");
  assert.equal(appsValue([grants.apps[1]], grants.devices), "None yet");
});

test("lease line, ends text and checked text", () => {
  const { leases } = parseLeases(answer);
  assert.equal(leaseLine(leases[0]), "H.264 · 1920×1080 · 60 fps");
  assert.equal(leaseLine({ codec: "hevc", width: 1280, height: 720, fps: 30 }), "HEVC · 1280×720 · 30 fps");
  assert.equal(endsText(1), "Ends 1 video encode");
  assert.equal(endsText(3), "Ends 3 video encodes");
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
    { codec: "h264", status: "works", confirmed: true, label: "H.264", detail: "VA-API · vah264enc", install: null, hint: null },
    { codec: "hevc", status: "restart", confirmed: false, label: "HEVC", detail: "VA-API", install: null, hint: "Install intel-media-va-driver" },
  ]);
  assert.equal(codecRows({ key: "cpu", kind: "cpu" }, report.video)[0].detail, "Software · x264enc");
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

test("a missing codec offers Install, asks for a helper restart, or is not supported", () => {
  const base = { device: "/dev/dri/renderD128", pciAddress: "0000:01:00.0", api: "nvenc", direction: "encode", confirmed: false };
  const report = parseReport({
    gpus: [],
    video: [
      { ...base, codec: "h264", failure: "missing-element", hint: "Install libnvidia-encode-595 at 595.112.07", install: { package: "libnvidia-encode-595", version: "595.112.07" } },
      { ...base, codec: "hevc", failure: "missing-element", hint: "Install gstreamer1.0-plugins-bad" },
      { ...base, codec: "av1", failure: "missing-element" },
      { ...base, codec: "vp9", failure: "timeout", error: "no output" },
    ],
    install: [
      { package: "libnvidia-encode-595", version: "595.112.07", fixes: [{ device: "/dev/dri/renderD129", pciAddress: "0000:01:00.0", api: "nvenc", codec: "h264", direction: "encode" }], installing: true, jobId: "j1" },
      { version: "1" },
    ],
  });
  const rows = codecRows({ key: "0000:01:00.0", kind: "gpu" }, report.video);
  assert.deepEqual(
    rows.map((r) => [r.label, r.status, r.install?.package ?? null]),
    [["H.264", "needs", "libnvidia-encode-595"], ["HEVC", "restart", null], ["AV1", "unsupported", null], ["VP9", "other", null]],
  );
  assert.deepEqual(report.install, [
    {
      package: "libnvidia-encode-595",
      version: "595.112.07",
      need: null,
      label: null,
      upstream: null,
      manager: "apt",
      source: "distro",
      fallback: null,
      repository: null,
      licenseUrl: null,
      manual: null,
      for: "video",
      needs: [],
      labels: [],
      fixes: [{ device: "/dev/dri/renderD129", pciAddress: "0000:01:00.0", api: "nvenc", codec: "h264", direction: "encode" }],
      installing: true,
      jobId: "j1",
    },
  ]);
  assert.deepEqual(parseReport({}).install, []);
});

const FEDORA = {
  need: "intel-va-driver",
  label: "Intel VA-API driver",
  upstream: "Intel media-driver",
  package: "intel-media-driver",
  manager: "dnf",
  version: null,
  source: "distro",
  fallback: null,
  repository: { id: "rpmfusion-nonfree", name: "RPM Fusion nonfree", enabled: false, url: "https://rpmfusion.org/Configuration" },
};

test("the server system reads as a name and the package tool, with a plain note", () => {
  const ubuntu = parseReport({ system: { name: "Ubuntu 26.04 LTS", id: "ubuntu", versionId: "26.04", family: "apt", flavor: "debian", manager: "apt", immutable: false, nvidiaDownload: true } }).system;
  assert.equal(systemText(ubuntu), "Ubuntu 26.04 LTS · installs with apt");
  assert.equal(systemNote(ubuntu), "RAST installs encoder software with this system's own package tool.");
  const image = parseReport({ system: { name: "Fedora Silverblue 44", manager: null, immutable: true } }).system;
  assert.equal(systemText(image), "Fedora Silverblue 44 · image-based system");
  assert.equal(systemNote(image), "RAST shows what each encoder needs; NVIDIA's libraries install straight from NVIDIA.");
  assert.equal(systemText(parseReport({ system: { name: "Linux", manager: null } }).system), "Linux");
  assert.equal(parseReport({}).system, null);
  assert.equal(systemNote(null), systemNote(image));
});

test("a need is named in plain words with its package muted, and a repository that is off disables Install", () => {
  const report = parseReport({
    video: [{ device: "/dev/dri/renderD128", pciAddress: "0000:00:02.0", api: "vaapi", codec: "h264", direction: "encode", confirmed: false, failure: "missing-element", install: FEDORA }],
    install: [{ ...FEDORA, licenseUrl: null, needs: ["intel-va-driver"], labels: ["Intel VA-API driver"], fixes: [], installing: false, jobId: null }],
  });
  const entry = report.install[0];
  assert.equal(needsLine(entry), "Needs Intel VA-API driver");
  assert.equal(packageLine(entry), "intel-media-driver · dnf");
  assert.equal(repositoryOff(entry), true);
  assert.equal(repositoryLine(entry.repository!), "Turn on RPM Fusion nonfree first");
  assert.equal(entry.repository!.url, "https://rpmfusion.org/Configuration");
  assert.equal(repositoryOff({ ...entry, repository: { ...entry.repository!, enabled: true } }), false);
  assert.equal(needsLine({ ...entry, labels: ["Intel VA-API driver", "VA-API tools"] }), "Needs Intel VA-API driver and VA-API tools");
  assert.equal(codecRows({ key: "0000:00:02.0", kind: "gpu" }, report.video)[0].install?.label, "Intel VA-API driver");
});

test("NVIDIA's download, its fallback and its license are described before Install", () => {
  const download = parseReport({
    install: [{ need: "nvidia-encode", label: "NVIDIA video encoding library", package: "NVIDIA-Linux-x86_64-595.112.07", manager: null, version: "595.112.07", source: "nvidia", fallback: null, repository: null, licenseUrl: "https://download.nvidia.com/XFree86/Linux-x86_64/595.112.07/license.txt", needs: ["nvidia-encode"], labels: ["NVIDIA video encoding library"], fixes: [], installing: false, jobId: null }],
  }).install[0];
  assert.equal(packageLine(download), "Driver 595.112.07 · from NVIDIA");
  assert.equal(
    nvidiaDownloadText(download),
    "Downloads NVIDIA's libraries for driver 595.112.07 (about 350 MB) and keeps only the video parts. NVIDIA's installer itself never runs.",
  );
  assert.equal(usesNvidiaDownload(download), true);
  const distro = { ...download, package: "libnvidia-encode-595", manager: "apt", source: "distro" as const, fallback: "nvidia" as const };
  assert.equal(packageLine(distro), "libnvidia-encode-595 · apt");
  assert.equal(nvidiaFallbackText(distro), "If apt has no matching package, RAST downloads it from NVIDIA.");
  assert.equal(usesNvidiaDownload(distro), true);
  assert.equal(usesNvidiaDownload({ ...distro, fallback: null }), false);
});

test("only https links to the pages RAST names are kept", () => {
  const entry = (repository: unknown, licenseUrl: unknown) =>
    parseReport({
      install: [{ need: "intel-va-driver", label: "Intel VA-API driver", package: "p", manager: "dnf", source: "distro", repository, licenseUrl }],
    }).install[0];
  const repo = (url: unknown) => ({ id: "r", name: "R", enabled: false, url });
  assert.equal(entry(repo("https://rpmfusion.org/Configuration"), null).repository!.url, "https://rpmfusion.org/Configuration");
  assert.equal(entry(repo("https://en.opensuse.org/Openh264"), null).repository!.url, "https://en.opensuse.org/Openh264");
  for (const bad of [
    "javascript:alert(1)",
    "http://rpmfusion.org/Configuration",
    "https://evil.example/Configuration",
    "https://rpmfusion.org.evil.example/x",
    "https://user:pw@rpmfusion.org/x",
    "https://rpmfusion.org:8443/x",
    "//rpmfusion.org/x",
    "not a url",
  ]) {
    assert.equal(entry(repo(bad), null).repository!.url, null, bad);
  }
  const license = "https://download.nvidia.com/XFree86/Linux-x86_64/595.112.07/license.txt";
  assert.equal(entry(null, license).licenseUrl, license);
  for (const bad of ["http://download.nvidia.com/x", "https://rpmfusion.org/x", "data:text/html,x", "https://download.nvidia.com.evil.example/x"]) {
    assert.equal(entry(null, bad).licenseUrl, null, bad);
  }
});

test("a need with no package names its project and points to the system's tool", () => {
  const rows = parseReport({
    video: [
      { device: "cpu", api: "software", codec: "h264", direction: "encode", confirmed: false, install: { need: "x264", label: "H.264 software encoder", upstream: "x264", package: null, manager: null, source: null } },
      { device: "cpu", api: "software", codec: "hevc", direction: "encode", confirmed: false, install: { need: "x264", label: "H.264 software encoder", upstream: "x264", package: null, manager: null, source: null } },
      { device: "cpu", api: "software", codec: "av1", direction: "decode", confirmed: false, install: { need: "dav1d", label: "AV1 decoder", upstream: "dav1d", package: null } },
    ],
  }).video;
  const manual = manualNeeds(rows);
  assert.equal(manual.length, 1);
  assert.equal(needsLine(manual[0]), "Needs H.264 software encoder");
  assert.equal(packageLine(manual[0]), "x264");
  assert.equal(manual[0].package, null);
  assert.equal(MANUAL_TEXT, "Install it with your system's package tool.");
});

test("errors from the install request read in plain words", () => {
  assert.equal(installErrorText("helper_restart", "sudo systemctl restart …", null), "Restart rast-terminal.service on the server, then try again.");
  assert.equal(installErrorText("repository_off", "x", FEDORA.repository), "Turn on RPM Fusion nonfree first, then use Rescan.");
  assert.equal(installErrorText("in_progress", "x", null), "An install or a scan is running. Try again when it is done.");
  assert.equal(installErrorText("other", "Something specific", null), "Something specific");
});

// ---- Browser sessions ----------------------------------------------------------------

const sessionsAnswer = {
  revision: 12,
  limits: { perServer: 4, running: 1 },
  requirements: {
    ready: false,
    helper: "ok",
    browser: { state: "missing", need: "chromium", message: "An administrator installs Chromium or Google Chrome in Control Panel → Hardware" },
    network: { state: "missing", need: "pasta", message: "An administrator installs pasta in Control Panel → Hardware" },
    display: { state: "ok" },
    media: { state: "ok" },
    audio: { state: "missing", need: "pulseaudio", message: "Sessions run without sound" },
  },
  sessions: [
    { sessionId: "s1", app: { id: "browser", name: "RAST Browser" }, user: { id: 7, username: "maya", displayName: "Maya" }, kind: "browser", browser: "Google Chrome 158", encoder: "GeForce GTX 1660 Ti (nvenc)", width: 1920, height: 1080, audio: true, startedAt: 1796529600000 },
  ],
};

test("parsing the sessions answer reads sessions, limits and every requirement", () => {
  const parsed = parseSessions(sessionsAnswer);
  assert.equal(parsed.revision, 12);
  assert.deepEqual(parsed.limits, { perServer: 4, running: 1 });
  assert.equal(parsed.sessions[0].user.displayName, "Maya");
  assert.deepEqual(parsed.requirements.rows.map((r) => r.key), ["browser", "network", "display", "media", "audio", "users"]);
  assert.equal(parsed.requirements.rows[1].need, "pasta");
  assert.equal(parsed.requirements.helper, "ok");
  const empty = parseSessions(null);
  assert.deepEqual(empty.sessions, []);
  assert.equal(empty.requirements.helper, "unknown");
  assert.ok(empty.requirements.rows.every((r) => r.state === "unknown"));
  assert.equal(parseSessions({ sessions: [{}, 3, null] }).sessions.length, 0);
  const ready = parseSessions({ requirements: { helper: "ok", browser: { state: "ok", name: "Google Chrome", version: "158.0.8127.36" } } });
  assert.equal(requirementState(ready.requirements.rows[0]), "Ready · Google Chrome 158");
  const crowded = parseSessions({ requirements: { helper: "ok", users: { state: "missing", message: "Too few system user ids are free" } } });
  const users = crowded.requirements.rows.find((r) => r.key === "users")!;
  assert.equal(requirementState(users), "Too few free");
  assert.equal(users.message, "Too few system user ids are free");
  assert.equal(REQUIREMENT_WORDS.users.label, "Free user ids");
});

test("a session row says account, browser, encoder, size, sound and how long it ran", () => {
  const [session] = parseSessions(sessionsAnswer).sessions;
  assert.equal(sessionLine(session), "Google Chrome 158 · GeForce GTX 1660 Ti (nvenc) · 1920×1080 · Sound on");
  assert.equal(sessionLine({ ...session, audio: false }), "Google Chrome 158 · GeForce GTX 1660 Ti (nvenc) · 1920×1080 · Sound off");
  const t = 1_000_000_000_000;
  assert.equal(ranFor(t, t + 10_000), "Just started");
  assert.equal(ranFor(t, t + 12 * 60_000), "12 min");
  assert.equal(ranFor(t, t + 65 * 60_000), "1 h 5 min");
  assert.equal(endsSessionsText(1), "Ends 1 browser session");
  assert.equal(endsSessionsText(3), "Ends 3 browser sessions");
});

test("an app's switch shows only for an app that declares sessions", () => {
  const grants = parseGrants({
    devices: [],
    apps: [
      { appId: "browser", name: "RAST Browser", devices: [], sessions: true },
      { appId: "off", name: "Off", devices: [], sessions: false },
      { appId: "plain", name: "Plain", devices: [], sessions: null },
      { appId: "old", name: "Old", devices: [] },
    ],
  });
  assert.deepEqual(grants.apps.map((a) => a.sessions), [true, false, null, null]);
  assert.match(SESSIONS_SWITCH_TEXT, /real Chrome browser/);
  assert.match(SESSIONS_SWITCH_TEXT, /own user inside a sandbox/);
});

test("an app's Web apps switch shows only for an app that asks for web apps", () => {
  const grants = parseGrants({
    devices: [],
    apps: [
      { appId: "pro", name: "RAST Pro", devices: [], sessions: null, webApps: true },
      { appId: "off", name: "Off", devices: [], webApps: false },
      { appId: "plain", name: "Plain", devices: [], webApps: null },
      { appId: "old", name: "Old", devices: [] },
    ],
  });
  assert.deepEqual(grants.apps.map((a) => a.webApps), [true, false, null, null]);
  assert.match(WEB_APPS_SWITCH_TEXT, /deploy them/);
  assert.match(WEB_APPS_SWITCH_TEXT, /hand over a web app's files/);
  assert.match(WEB_APPS_SWITCH_TEXT, /run with that app's variables and database/);
});

test("an app's Run web apps switch shows only for an app that asks for the app engine", () => {
  const grants = parseGrants({
    devices: [],
    apps: [
      { appId: "pro", name: "RAST Pro", devices: [], webApps: true, engine: true },
      { appId: "off", name: "Off", devices: [], engine: false },
      { appId: "plain", name: "Plain", devices: [], webApps: true, engine: null },
      { appId: "old", name: "Old", devices: [], webApps: true },
    ],
  });
  assert.deepEqual(grants.apps.map((a) => a.engine), [true, false, null, null]);
  assert.match(ENGINE_SWITCH_TEXT, /take over the apps that Web Apps runs/);
  assert.match(ENGINE_SWITCH_TEXT, /keep running/);
  assert.match(ENGINE_SWITCH_TEXT, /read the folders it makes apps of/);
});

test("session installs read like video ones, with the page of a need that has no package", () => {
  const report = parseReport({
    install: [
      { for: "sessions", need: "pasta", label: "pasta network helper", upstream: "passt", package: "passt", manager: "apt", source: "distro", needs: ["pasta"], labels: ["pasta network helper"], fixes: [], repository: { id: "ubuntu-universe", name: "Ubuntu universe", enabled: false, url: "https://help.ubuntu.com/community/Repositories/Ubuntu" } },
      { for: "video", need: "gst-parsers", label: "GStreamer video parsers", package: "gstreamer1.0-plugins-bad", manager: "apt", source: "distro", needs: ["gst-parsers", "gst-webrtc"], fixes: [{ device: "cpu", api: "software", codec: "h264", direction: "encode" }] },
      { for: "sessions", need: "chromium", label: "Chromium or Google Chrome", upstream: "Chromium or Google Chrome", package: null, manager: null, source: null, needs: ["chromium"], manual: { name: "Google Chrome", url: "https://www.google.com/chrome/" } },
    ],
  });
  assert.deepEqual(report.install.map((i) => i.for), ["sessions", "video"]);
  assert.equal(report.sessionManual.length, 1);
  assert.deepEqual(report.sessionManual[0].manual, { name: "Google Chrome", url: "https://www.google.com/chrome/" });
  assert.equal(repositoryOff(report.install[0]), true);
  const rows = parseSessions(sessionsAnswer).requirements.rows;
  const [browser, network, , , audio] = rows;
  assert.equal(installFor(network, report)?.package, "passt");
  assert.equal(installFor(browser, report)?.manual?.name, "Google Chrome");
  assert.equal(installFor(browser, report)?.package, null);
  assert.equal(installFor(audio, report), null, "nothing offered for it: the row keeps its message");
  const webrtc = parseSessions({ requirements: { media: { state: "missing", need: "gst-webrtc" } } }).requirements.rows[3];
  assert.equal(installFor(webrtc, report)?.package, "gstreamer1.0-plugins-bad", "a package that serves a video need too");
  assert.equal(needsLine(report.install[0]), "Needs pasta network helper");
  assert.equal(requirementState(network), "Not installed");
  assert.equal(REQUIREMENT_WORDS.audio.label, "Sound");
});

test("a page to get software is kept only for Google Chrome's download page over https", () => {
  const manual = (url: unknown) =>
    parseReport({ install: [{ for: "sessions", need: "chromium", label: "Chromium", package: null, needs: ["chromium"], manual: { name: "Google Chrome", url } }] }).sessionManual[0].manual;
  assert.equal(manual("https://www.google.com/chrome/")?.url, "https://www.google.com/chrome/");
  assert.equal(manual("https://www.google.com/chrome")?.url, "https://www.google.com/chrome");
  assert.equal(manual("https://www.google.com/chrome/thank-you.html")?.url, "https://www.google.com/chrome/thank-you.html");
  for (const bad of [
    "http://www.google.com/chrome/",
    "https://www.google.com/search?q=x",
    "https://google.com/chrome/",
    "https://www.google.com.evil.example/chrome/",
    "https://user:pw@www.google.com/chrome/",
    "https://www.google.com:8443/chrome/",
    "javascript:alert(1)",
    "https://evil.example/chrome/",
    // Only /chrome and what is below it: not a longer name or a look-alike.
    "https://www.google.com/chromeevil",
    "https://www.google.com/chrome-os/",
    "https://www.google.com/chrome.html",
    "",
    null,
  ]) {
    assert.equal(manual(bad), null, String(bad));
  }
  assert.equal(parseReport({ install: [{ for: "sessions", need: "chromium", label: "C", package: null, manual: { name: "", url: "https://www.google.com/chrome/" } }] }).sessionManual[0].manual, null);
});

test("the helper's state is explained in plain words", () => {
  assert.equal(sessionHelperText("ok"), null);
  assert.match(sessionHelperText("old")!, /Restart rast-terminal\.service/);
  assert.match(sessionHelperText("off")!, /not running/);
});
