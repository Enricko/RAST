import assert from "node:assert/strict";
import test from "node:test";

import { containerLimit } from "../src/apps/monitor/model";
import { filterPrograms, sortPrograms, type ProgramUse } from "../src/apps/monitor/programs";
import { ruleText } from "../src/apps/monitor/uptime";

function program(label: string, more: Partial<ProgramUse> = {}): ProgramUse {
  return { sort: "service", name: `${label}.service`, label, cpuPercent: 0, memoryBytes: 0, swapBytes: 0, readBytesPerSec: 0, writeBytesPerSec: 0, tasks: 1, limited: false, ...more };
}
const names = (list: ProgramUse[]) => list.map((one) => one.label);

test("the busiest program is first, and equal ones stay in place", () => {
  const list = [
    program("cron", { cpuPercent: 0.01, memoryBytes: 1 }),
    program("mysql", { cpuPercent: 0.04, memoryBytes: 900 }),
    program("RAST AI", { cpuPercent: 12.4, memoryBytes: 500 }),
    program("docker", { cpuPercent: 0, memoryBytes: 80 }),
  ];
  // 0.01 and 0.04 are both shown as 0.0: their memory decides.
  assert.deepEqual(names(sortPrograms(list, "cpu", true)), ["RAST AI", "mysql", "docker", "cron"]);
  assert.deepEqual(names(sortPrograms(list, "memory", true)), ["mysql", "RAST AI", "docker", "cron"]);
  assert.deepEqual(names(sortPrograms(list, "name", false)), ["cron", "docker", "mysql", "RAST AI"]);
});

test("disk is what is read and written", () => {
  const list = [program("reader", { readBytesPerSec: 5 }), program("copy", { readBytesPerSec: 4, writeBytesPerSec: 4 })];
  assert.deepEqual(names(sortPrograms(list, "disk", true)), ["copy", "reader"]);
});

test("a search finds names people know, units and kinds", () => {
  const list = [program("RAST AI", { name: "rast-app-agent.service" }), program("shop", { sort: "container", name: "shop" }), program("lufria's programs", { sort: "account", name: "1000" })];
  assert.deepEqual(names(filterPrograms(list, "agent")), ["RAST AI"]);
  assert.deepEqual(names(filterPrograms(list, "container")), ["shop"]);
  assert.deepEqual(names(filterPrograms(list, "account lufria")), ["lufria's programs"]);
  assert.equal(filterPrograms(list, "  ").length, 3);
});

test("a container without a limit has none", () => {
  const server = 32_953_606_144;
  assert.equal(containerLimit({ memoryLimitBytes: 32_953_146_859 }, server), 0, "Docker names the server's memory");
  assert.equal(containerLimit({ memoryLimitBytes: 536_870_912 }, server), 536_870_912);
  assert.equal(containerLimit({}, server), 0);
});

test("a rule without minutes does not say 0 minutes", () => {
  assert.equal(ruleText({ enabled: true, percent: 90, minutes: 5 }), "Over 90% for 5 min");
  assert.equal(ruleText({ enabled: true, percent: 90, minutes: 0 }), "Over 90%");
  assert.equal(ruleText({ enabled: false, percent: 90, minutes: 0 }), "Off");
});
