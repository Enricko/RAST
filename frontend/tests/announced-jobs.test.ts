import assert from "node:assert/strict";
import test from "node:test";

import { announceJob, forgetJob, isAnnounced } from "../src/core/announced-jobs";

test("a job is told once, by the window that follows it", () => {
  assert.equal(isAnnounced("a"), false);
  announceJob("a");
  assert.equal(isAnnounced("a"), true);
  // The window closed first: the desktop tells it.
  forgetJob("a");
  assert.equal(isAnnounced("a"), false);
  assert.equal(isAnnounced(null), false);
  assert.equal(isAnnounced(undefined), false);
});

test("only the latest jobs are remembered", () => {
  for (let i = 0; i < 500; i += 1) announceJob(`job-${i}`);
  assert.equal(isAnnounced("job-0"), false);
  assert.equal(isAnnounced("job-300"), true);
  assert.equal(isAnnounced("job-499"), true);
});
