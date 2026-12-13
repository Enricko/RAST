import assert from "node:assert/strict";
import test from "node:test";

import { appliedMessage, limitsError, limitsText, toGb, typedLimits } from "../src/apps/controlpanel/app-resources";
import { findPages } from "../src/apps/controlpanel/pages";

const host = { memoryMb: 31424, cpus: 12 };

test("memory is shown and taken in whole gigabytes", () => {
  assert.equal(toGb(8192), 8);
  assert.equal(toGb(host.memoryMb), 30);
  assert.deepEqual(typedLimits({ memoryMb: 8192, cpus: 4 }, 12, 6), { memoryMb: 12288, cpus: 6 });
  // Three quarters of a small server: left alone, it is sent back exactly.
  assert.deepEqual(typedLimits({ memoryMb: 2900, cpus: 1 }, 2, 2), { memoryMb: 2900, cpus: 2 });
});

test("no limit can be chosen for memory and cores", () => {
  assert.deepEqual(typedLimits({ memoryMb: 8192, cpus: 4 }, null, null), { memoryMb: null, cpus: null });
  assert.deepEqual(typedLimits({ memoryMb: null, cpus: null }, 12, null), { memoryMb: 12288, cpus: null });
  assert.equal(limitsError("Other users", null, null, host, 1024), null);
  assert.equal(limitsError("Other users", null, 4, host, 1024), null);
  assert.equal(limitsText({ memoryMb: null, cpus: null }), "no limit");
  assert.equal(limitsText({ memoryMb: 8192, cpus: null }), "8 GB and all cores");
  assert.equal(limitsText({ memoryMb: null, cpus: 1 }), "no memory limit and 1 core");
});

test("only what the server has can be typed", () => {
  assert.equal(limitsError("Other users", 8, 2, host, 1024), null);
  assert.equal(limitsError("Other users", 30, 12, host, 1024), null);
  for (const gb of [0, 31, 1.5, Number.NaN]) {
    assert.match(limitsError("Other users", gb, 2, host, 1024) ?? "", /Other users: memory is between 1 and 30 GB/);
  }
  for (const cpus of [0, 13, 2.5, Number.NaN]) {
    assert.match(limitsError("Administrators", 8, cpus, host, 1024) ?? "", /between 1 and 12 cores/);
  }
});

test("saving says when running apps get the limits", () => {
  assert.match(appliedMessage({ now: 0, later: 0, failed: 0 }), /start with these limits/);
  assert.match(appliedMessage({ now: 1, later: 0, failed: 0 }), /now/);
  assert.match(appliedMessage({ now: 1, later: 1, failed: 0 }), /next time each app starts/);
  assert.match(appliedMessage({ now: 1, later: 0, failed: 1 }), /next time they start/);
});

test("the search finds the page by what people look for", () => {
  for (const query of ["ram", "vs code", "android", "app resources", "memory limit", "cores"]) {
    assert.ok(
      findPages(query, true).some((hit) => hit.tab === "settings" && hit.section === "resources"),
      query,
    );
    assert.ok(!findPages(query, false).some((hit) => hit.section === "resources"), query);
  }
});
