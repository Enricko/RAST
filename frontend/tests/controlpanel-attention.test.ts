import assert from "node:assert/strict";
import test from "node:test";

import { needsAttention, ownNeeds, volumes } from "../src/apps/controlpanel/attention";
import { daysOf, hoursOf } from "../src/apps/controlpanel/link-rules";
import type { DiskUsage } from "../src/core/types";

const disk = (mountPoint: string, used: number): DiskUsage => ({
  available: true,
  mountPoint,
  totalBytes: 1000,
  usedBytes: used,
  availableBytes: 1000 - used,
});
const titles = (facts: Parameters<typeof needsAttention>[0]) => needsAttention(facts).map((need) => need.title);

test("nothing to say while everything is fine, or unknown", () => {
  assert.deepEqual(needsAttention({}), []);
  assert.deepEqual(
    needsAttention({
      alerts: { active: [] },
      info: { storage: disk("/", 899), dataDisk: disk("/data", 10) },
      components: { components: [{ id: "docker", name: "Docker", status: "disabled", detail: "" }] },
      certificates: { items: [{ host: "a", status: "ok", daysLeft: 80 }, { host: "b", status: "error", daysLeft: null }] },
      users: [
        { username: "a", displayName: "A", usedBytes: 94, quotaBytes: 100 },
        { username: "b", displayName: "B", usedBytes: 9999, quotaBytes: 0 },
      ],
      update: { available: false, latest: null, current: "1.0.0", running: null },
    }),
    [],
  );
});

test("one disk is one line, whatever RAST keeps on it", () => {
  assert.equal(volumes({ storage: disk("/", 1), dataDisk: disk("/", 1) }).length, 1);
  assert.equal(volumes({ storage: disk("/", 1), dataDisk: disk("/data", 1) }).length, 2);
  assert.equal(volumes({ storage: { available: false }, dataDisk: { available: false } }).length, 2);
  assert.deepEqual(titles({ info: { storage: disk("/", 950), dataDisk: disk("/", 950) } }), ["Files and RAST's own data: 95% full"]);
  // The disk's alert says it already.
  assert.deepEqual(
    titles({
      info: { storage: disk("/", 950), dataDisk: disk("/", 950) },
      alerts: { active: [{ key: "disk:/", title: "/ is almost full", severity: "error" }] },
    }),
    ["/ is almost full"],
  );
});

test("the most pressing comes first, an update last", () => {
  const release = { version: "2.0.0", name: "", notes: "", url: "", publishedAt: "" };
  const facts = {
    update: { available: true, latest: release, current: "1.0.0", running: null },
    users: [{ username: "budi", displayName: "Budi", usedBytes: 96, quotaBytes: 100 }],
    components: { components: [{ id: "db", name: "Database", status: "error" as const, detail: "locked" }] },
  };
  assert.deepEqual(titles(facts), ["Database has a problem", "Budi is almost out of space", "RAST 2.0.0 is ready to install"]);
  assert.deepEqual(needsAttention(facts).map((need) => need.tab), ["components", "users", "update"]);
  const running = { runId: "1", username: "a", from: "1", to: "2", startedAt: 0 };
  assert.deepEqual(titles({ update: { ...facts.update, running } }), []);
  const more = [...facts.users, { username: "sari", displayName: "", usedBytes: 100, quotaBytes: 100 }];
  assert.equal(needsAttention({ users: more })[0]?.detail, "Budi, sari");
});

test("an account hears about its own space", () => {
  assert.deepEqual(ownNeeds(null), []);
  assert.deepEqual(ownNeeds({ usedBytes: 94, quotaBytes: 100 }), []);
  assert.deepEqual(ownNeeds({ usedBytes: 500, quotaBytes: 0 }), []);
  assert.equal(ownNeeds({ usedBytes: 95, quotaBytes: 100 })[0]?.tab, "storage");
});

test("saved hours stay when nobody touches the days", () => {
  assert.equal(daysOf(2160), 90);
  assert.equal(daysOf(1), 1);
  assert.equal(hoursOf(daysOf(36), 36), 36);
  assert.equal(hoursOf(7, 36), 168);
});
