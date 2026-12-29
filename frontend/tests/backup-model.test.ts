import assert from "node:assert/strict";
import test from "node:test";

import { health, madeText, remoteText, scheduleText, scopeNames, whenText, type BackupSummary } from "../src/apps/backup/model";
import type { BackupRemoteConfig, BackupSchedule } from "../src/core/types";

const HOUR = 3_600_000;
const now = new Date(2026, 11, 29, 14, 0).getTime();
const at = (day: number, hour: number) => new Date(2026, 11, day, hour, 0).getTime();
const schedule: BackupSchedule = { enabled: true, frequency: "daily", timeOfDay: "03:00", weekday: 0, retentionCount: 7, retentionDays: 7, scopes: ["db", "config"], lastRunAt: null, nextRunAt: at(30, 3) };
const summary = (more: Partial<BackupSummary> = {}): BackupSummary => ({ totalBytes: 0, newest: { at: at(29, 3), sizeBytes: 2_306_415 }, failure: null, ...more });

test("a server that is backed up says so, and when it goes on", () => {
  const state = health(schedule, summary(), now);
  assert.equal(state.tone, "ok");
  assert.equal(state.action, undefined);
  assert.match(state.text, /tomorrow at 03:00/);
});

test("what is missing comes with the button that helps", () => {
  const off = { ...schedule, enabled: false };
  assert.deepEqual([health(off, summary({ newest: null }), now).tone, health(off, summary({ newest: null }), now).action], ["bad", "enable"]);
  assert.deepEqual([health(off, summary(), now).tone, health(off, summary(), now).action], ["warn", "enable"]);
  assert.equal(health(schedule, summary({ newest: { at: now - 80 * HOUR, sizeBytes: 1 } }), now).tone, "warn");
  assert.equal(health(schedule, summary({ newest: { at: now - 30 * HOUR, sizeBytes: 1 } }), now).tone, "ok", "one missed night is no alarm");
  assert.equal(health({ ...schedule, frequency: "weekly" }, summary({ newest: { at: now - 80 * HOUR, sizeBytes: 1 } }), now).tone, "ok");
});

test("a failed backup comes first, whatever the schedule says", () => {
  const state = health(schedule, summary({ failure: { at: at(29, 3), error: "No space left on device" } }), now);
  assert.equal(state.tone, "bad");
  assert.match(state.text, /^Today at 03:00: No space left on device\. The last backup is from /);
  assert.match(health(schedule, summary({ newest: null, failure: { at: at(29, 3), error: "" } }), now).text, /^Today at 03:00\.$/);
});

test("times are said like people say them", () => {
  assert.equal(whenText(at(29, 16), now), "today at 16:00");
  assert.equal(whenText(at(28, 23), now), "yesterday at 23:00");
  assert.equal(whenText(at(26, 5), now), "on Saturday at 05:00");
  assert.equal(madeText(at(29, 3), now), "Today, 03:00");
  assert.equal(madeText(at(26, 5), now), "Saturday, 05:00");
  assert.match(madeText(at(2, 5), now), /2.*, 05:00$/);
});

test("the schedule and the copies in a sentence", () => {
  assert.equal(scheduleText(schedule), "Every day at 03:00, kept for 7 days (up to 7)");
  assert.equal(scheduleText({ ...schedule, frequency: "weekly", weekday: 6, retentionDays: 1 }), "Every Saturday at 03:00, kept for 1 day (up to 7)");
  assert.equal(scheduleText({ ...schedule, frequency: "hourly" }), "Every hour, kept for 7 days (up to 7)");
  assert.equal(scopeNames(["db", "system", "new"]), "Database, Full server, new");
  const remote = { enabled: true, provider: "r2", endpoint: "", region: "auto", bucket: "safe", prefix: "rast", accessKeyId: "", hasSecretKey: true, autoUpload: true, pruneRemote: true, lastUploadAt: at(29, 3), lastError: null } as BackupRemoteConfig;
  assert.deepEqual(remoteText(remote, now), { tone: "ok", text: "Every backup is copied to safe/rast, last today at 03:00" });
  assert.equal(remoteText({ ...remote, lastError: "403" }, now).tone, "warn");
  assert.equal(remoteText(null, now).tone, "off");
});
