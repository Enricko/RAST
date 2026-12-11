import assert from "node:assert/strict";
import test from "node:test";

import { areaPath, indexAt, linePath, niceScale, tickIndexes } from "../src/apps/monitor/chart";
import {
  appendLive,
  attentionItems,
  field,
  formatMhz,
  isRangeId,
  level,
  loadText,
  mainVolume,
  memorySegments,
  parseHistory,
  percentOf,
  rangeSpan,
  ratio,
  sortProcesses,
} from "../src/apps/monitor/model";
import type { MonitorDisk, MonitorHost, MonitorProcess, MonitorSnapshot } from "../src/core/types";

const GIB = 1024 ** 3;

function host(extra: Partial<MonitorHost> = {}): MonitorHost {
  return {
    cpuPercent: 12,
    cpuCores: 4,
    loadAvg: [0.5, 0.4, 0.3],
    memoryUsed: 4 * GIB,
    memoryTotal: 16 * GIB,
    swapUsed: 0,
    swapTotal: 0,
    uptimeSecs: 3600,
    ...extra,
  } as MonitorHost;
}

function disk(mount: string, total: number, used: number, extra: Partial<MonitorDisk> = {}): MonitorDisk {
  return { mount, filesystem: "ext4", totalBytes: total, usedBytes: used, ...extra } as MonitorDisk;
}

test("ranges are known by id", () => {
  assert.equal(rangeSpan("1h"), 3_600_000);
  assert.equal(rangeSpan("30d"), 30 * 86_400_000);
  assert.ok(isRangeId("7d"));
  assert.ok(!isRangeId("1y"));
});

test("parseHistory reads points into series and skips bad timestamps", () => {
  const data = parseHistory(
    {
      points: [
        { ts: 1000, value: 10, swapUsedBytes: 1, swapTotalBytes: 4 },
        { ts: "bad", value: 99 },
        { ts: 2000, value: "x", swapUsedBytes: 0, swapTotalBytes: 0 },
      ],
    },
    { mem: field("value"), swap: ratio("swapUsedBytes", "swapTotalBytes") },
  );
  assert.deepEqual(data.ts, [1000, 2000]);
  assert.deepEqual(data.series.mem, [10, 0]);
  assert.deepEqual(data.series.swap, [25, 0]);
  // An old server or a failed request gives empty series, not an error.
  assert.deepEqual(parseHistory(null, { cpu: field("value") }), { ts: [], series: { cpu: [] } });
});

test("appendLive adds newer samples and drops points older than the span", () => {
  const data = parseHistory({ points: [{ ts: 0, value: 1 }, { ts: 50, value: 2 }] }, { cpu: field("value") });
  appendLive(data, 50, { cpu: 9 }, 100); // same timestamp: ignored
  appendLive(data, 120, { cpu: 3 }, 100);
  assert.deepEqual(data.ts, [50, 120]);
  assert.deepEqual(data.series.cpu, [2, 3]);
  appendLive(data, 130, {}, 100); // a missing value becomes 0
  assert.deepEqual(data.series.cpu, [2, 3, 0]);
});

test("levels and percentages", () => {
  assert.equal(level(50), "ok");
  assert.equal(level(80), "warn");
  assert.equal(level(95), "crit");
  assert.equal(level(Number.NaN), "ok");
  assert.equal(percentOf(5, 10), 50);
  assert.equal(percentOf(5, 0), 0);
  assert.equal(percentOf(20, 10), 100);
});

test("memory segments add up to the total", () => {
  const withBreakdown = memorySegments(
    host({ memory: { used: 4 * GIB, cache: 6 * GIB, free: 6 * GIB, available: 11 * GIB } } as Partial<MonitorHost>),
  );
  assert.deepEqual(
    withBreakdown.map((s) => [s.key, s.bytes / GIB]),
    [["used", 4], ["cache", 6], ["free", 6]],
  );
  const total = withBreakdown.reduce((sum, s) => sum + s.percent, 0);
  assert.ok(Math.abs(total - 100) < 1e-9);
  // An older server sends no breakdown: cache folds into free.
  assert.deepEqual(
    memorySegments(host()).map((s) => s.bytes / GIB),
    [4, 0, 12],
  );
  assert.deepEqual(memorySegments(host({ memoryTotal: 0 })), []);
});

test("the main volume is / when listed, else the largest writable one", () => {
  assert.equal(mainVolume([disk("/data", 10, 1), disk("/", 5, 1)])?.mount, "/");
  assert.equal(
    mainVolume([disk("/media/cd", 100, 100, { readOnly: true }), disk("/data", 10, 1), disk("/backup", 20, 1)])?.mount,
    "/backup",
  );
  assert.equal(mainVolume([disk("/empty", 0, 0)]), null);
  assert.equal(mainVolume(undefined), null);
});

test("processes sort by any column, ties by PID", () => {
  const list = [
    { pid: 3, name: "beta", cpuPercent: 5, memoryBytes: 100 },
    { pid: 1, name: "Alpha", cpuPercent: 5, memoryBytes: 300 },
    { pid: 2, name: "gamma", cpuPercent: 40, memoryBytes: 200 },
  ] as MonitorProcess[];
  assert.deepEqual(sortProcesses(list, "cpu").map((p) => p.pid), [2, 1, 3]);
  assert.deepEqual(sortProcesses(list, "memory").map((p) => p.pid), [1, 2, 3]);
  assert.deepEqual(sortProcesses(list, "name", false).map((p) => p.name), ["Alpha", "beta", "gamma"]);
  assert.deepEqual(sortProcesses(list, "pid", false).map((p) => p.pid), [1, 2, 3]);
});

test("attention lists what is near a limit, worst first", () => {
  const snapshot = {
    ts: 1,
    host: host({ cpuPercent: 97, memoryUsed: 14 * GIB, swapUsed: 1 * GIB, swapTotal: 4 * GIB }),
    disks: [disk("/", 100, 90), disk("/media/cd", 10, 10, { readOnly: true })],
    temperatures: [{ label: "Package", celsius: 99, criticalCelsius: 100 }],
  } as unknown as MonitorSnapshot;
  const items = attentionItems(snapshot, [{ id: "docker", name: "Docker", status: "warning", detail: "slow" }] as never);
  assert.equal(items[0]?.level, "crit");
  const texts = items.map((i) => i.text);
  assert.ok(texts.includes("CPU is 97% busy"));
  assert.ok(texts.includes("Memory is 88% used"));
  assert.ok(texts.includes("/ is 90% full"));
  assert.ok(texts.includes("Docker: slow"));
  assert.ok(!texts.some((t) => t.includes("/media/cd")), "read-only volumes are full by design");
  assert.ok(!texts.some((t) => t.startsWith("Swap")), "25% swap is fine");
  assert.deepEqual(attentionItems({ ts: 1, host: host() } as MonitorSnapshot), []);
});

test("load and clock text", () => {
  assert.equal(loadText([1, 0.5, 0.25, 9]), "1.00 · 0.50 · 0.25");
  assert.equal(loadText([]), "—");
  assert.equal(formatMhz(3400), "3.40 GHz");
  assert.equal(formatMhz(800), "800 MHz");
  assert.equal(formatMhz(0), "—");
});

test("chart scale rounds up to a tidy top", () => {
  assert.deepEqual(niceScale(87), { max: 100, ticks: [0, 25, 50, 75, 100] });
  assert.equal(niceScale(1.3e6).max, 2e6);
  assert.equal(niceScale(0).max, 1);
  assert.equal(niceScale(Number.NaN).max, 1);
});

test("chart paths span the box with the scale's top at the top", () => {
  assert.equal(linePath([0, 50, 100], 100, 100, 10), "M0.0,10.00L50.0,5.00L100.0,0.00");
  assert.equal(linePath([200], 100, 100, 10), "M50.0,0.00");
  assert.equal(linePath([], 100), "");
  assert.equal(areaPath([0, 100], 100, 100, 10), "M0.0,10.00L100.0,0.00L100.0,10L0.0,10Z");
});

test("hover and axis positions", () => {
  assert.equal(indexAt(0, 10), 0);
  assert.equal(indexAt(1, 10), 9);
  assert.equal(indexAt(0.5, 11), 5);
  assert.equal(indexAt(2, 10), 9);
  assert.deepEqual(tickIndexes(240, 5), [0, 60, 120, 179, 239]);
  assert.deepEqual(tickIndexes(3, 5), [0, 1, 2]);
  assert.deepEqual(tickIndexes(0), []);
});
