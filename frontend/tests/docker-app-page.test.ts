import assert from "node:assert/strict";
import test from "node:test";

import {
  appActionSet,
  appStatusLabel,
  appStatusTone,
  containerStateTone,
  hostIpOf,
  hostPortOf,
  listOf,
  normalizeContainers,
  normalizeStatus,
  portLabel,
  publishedPorts,
  recordTone,
  runningSummary,
} from "../src/apps/applications/app-model";

test("an app's page offers only the actions that fit its state", () => {
  assert.deepEqual(appActionSet("running", false), { start: false, stop: true, restart: true, working: false });
  assert.deepEqual(appActionSet("stopped", false), { start: true, stop: false, restart: false, working: false });
  assert.deepEqual(appActionSet("error", false), { start: true, stop: false, restart: false, working: false });
  assert.deepEqual(appActionSet("partial", false), { start: true, stop: true, restart: true, working: false });
  assert.equal(appActionSet("running", true).working, true);
  assert.equal(appActionSet("running", true).stop, false);
  assert.equal(appActionSet("deploying", false).working, true);
});

test("status labels and colours", () => {
  assert.equal(appStatusLabel("partial"), "Partly running");
  assert.equal(appStatusLabel("whatever"), "Unknown");
  assert.equal(appStatusTone("running"), "ok");
  assert.equal(appStatusTone("deploying"), "warn");
  assert.equal(appStatusTone("error"), "error");
  assert.equal(appStatusTone("stopped"), "idle");
  assert.equal(containerStateTone("restarting"), "warn");
  assert.equal(containerStateTone("dead"), "error");
  assert.equal(containerStateTone("exited"), "idle");
  assert.equal(recordTone("failed"), "error");
  assert.equal(recordTone("succeeded"), "ok");
  assert.equal(recordTone("cancelled"), "idle");
});

test("status from an event keeps the last known one when unrecognised", () => {
  assert.equal(normalizeStatus("running", "stopped"), "running");
  assert.equal(normalizeStatus("exploded", "stopped"), "stopped");
  assert.equal(normalizeStatus(undefined, "error"), "error");
});

test("ports: labels, published list and host port", () => {
  assert.equal(portLabel({ containerPort: 80, hostPort: 8080, protocol: "tcp" }), "8080:80");
  assert.equal(portLabel({ containerPort: 53, protocol: "udp" }), "53/udp");
  assert.equal(portLabel({}), null);
  assert.deepEqual(publishedPorts({ ports: ["8080:80"], containers: [{ ports: ["9000:9000"] }] }), ["8080:80"]);
  assert.deepEqual(publishedPorts({ containers: [{ ports: ["9000:9000"] }, { ports: ["9000:9000", "5432"] }] }), ["9000:9000", "5432"]);
  assert.equal(hostPortOf("8080:80"), 8080);
  assert.equal(hostPortOf("0.0.0.0:8443:443/tcp"), 8443);
  assert.equal(hostPortOf("80"), null);
  assert.equal(hostPortOf("abc:80"), null);
  assert.deepEqual(["8080:80", "80", "127.0.0.1:8080:80/tcp", "[::1]:8080:80"].map(hostIpOf), [undefined, undefined, "127.0.0.1", "[::1]"]);
});

test("containers and lists from loose server payloads", () => {
  assert.deepEqual(listOf([1, 2]), [1, 2]);
  assert.deepEqual(listOf({ items: ["a"] }), ["a"]);
  assert.deepEqual(listOf({ containers: ["b"] }), ["b"]);
  assert.deepEqual(listOf(null), []);
  assert.equal(normalizeContainers("nope"), undefined);
  assert.deepEqual(normalizeContainers([{ name: "web", state: "running", image: "nginx" }, { state: "x" }, null]), [
    { name: "web", state: "running", image: "nginx", ports: undefined },
  ]);
});

test("running summary", () => {
  assert.equal(runningSummary(undefined), "No containers");
  assert.equal(runningSummary([{ state: "running" }, { state: "exited" }, { state: "running" }]), "2 of 3 running");
});
