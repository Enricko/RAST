import assert from "node:assert/strict";
import test, { mock } from "node:test";

import type { AppLifecycle } from "../src/components/lifecycle";
import { watchJob } from "../src/components/jobs";
import type { AppContext } from "../src/core/app";

const MINUTE = 60_000;

/** A job that `answer` tells about, watched on a clock the test moves. */
function watch(answer: () => Promise<unknown>) {
  const ctx = { api: { get: answer }, events: { on: () => () => {} } } as unknown as AppContext;
  const lifecycle = {
    trackController: (controller: AbortController) => controller,
    releaseController: () => {},
    setTimeout: (run: () => void, ms: number) => setTimeout(run, ms),
    setInterval: (run: () => void, ms: number) => setInterval(run, ms),
    clearInterval: (id: NodeJS.Timeout) => clearInterval(id),
    add: () => {},
  } as unknown as AppLifecycle;
  let outcome: Awaited<ReturnType<typeof watchJob>> | null = null;
  void watchJob(ctx, lifecycle, "job-1").then((value) => (outcome = value));
  return {
    get outcome() {
      return outcome;
    },
    async pass(ms: number) {
      for (let at = 0; at < ms; at += 2_000) {
        mock.timers.tick(2_000);
        for (let i = 0; i < 6; i += 1) await Promise.resolve();
      }
    },
  };
}

test("a job is watched for as long as it takes", async () => {
  mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"] });
  try {
    let status = "running";
    const job = watch(async () => ({ status, progress: 1, total: 2, result: { copied: 2 } }));
    await job.pass(45 * MINUTE);
    assert.equal(job.outcome, null);
    status = "done";
    await job.pass(4_000);
    assert.deepEqual(job.outcome, { status: "done", result: { copied: 2 } });
  } finally {
    mock.timers.reset();
  }
});

test("a server that says nothing about a job for long ends the wait", async () => {
  mock.timers.enable({ apis: ["setTimeout", "setInterval", "Date"] });
  try {
    const job = watch(async () => {
      throw new Error("offline");
    });
    await job.pass(14 * MINUTE);
    assert.equal(job.outcome, null);
    await job.pass(2 * MINUTE);
    assert.match(JSON.stringify(job.outcome), /may still be running/);
  } finally {
    mock.timers.reset();
  }
});
