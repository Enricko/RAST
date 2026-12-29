import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";

import { actionLabel, dayLabel, isKnown, kindOf, nameOf, past, runActor, runDetail, runsOf, runTitle, sentence, shownDetail, toneOf } from "../src/apps/logs/words";
import type { LogEntry } from "../src/core/types";

let next = 1000;
const at = new Date(2026, 11, 28, 15, 0).getTime();
function entry(action: string, more: Partial<LogEntry> = {}): LogEntry {
  next -= 1;
  return { id: next, createdAt: at, userId: 1, username: "admin", action, objectType: "", objectId: "", objectPath: "", result: "success", detail: "", ip: "", ...more };
}
const say = (one: LogEntry): string => {
  const { before, name, after } = sentence(one);
  return [before, name, after].filter(Boolean).join(" ");
};

test("every entry the server writes has its words", () => {
  const root = join(process.cwd(), "..", "src");
  const files = readdirSync(root, { recursive: true, encoding: "utf8" }).filter((file) => file.endsWith(".rs"));
  assert.ok(files.length > 100, "the server's source is there");
  const missing = new Set<string>();
  for (const file of files) {
    const text = readFileSync(join(root, file), "utf8");
    for (const match of text.matchAll(/AuditLog::new\(\s*"([a-z0-9_.]+)"/g)) {
      const action = match[1]!;
      if (action !== "x" && !action.startsWith("test.") && !isKnown(action)) missing.add(`${action} (${file})`);
    }
  }
  assert.deepEqual([...missing], []);
});

test("a line reads as a sentence, with the name of the thing", () => {
  assert.equal(say(entry("auth.login", { objectId: "1" })), "Signed in");
  assert.equal(say(entry("share.create", { objectId: "df7da942-cf7a-47bb-8917-aaaaaaaaaaaa", objectPath: "/shared/photos" })), "Created the shared folder photos");
  assert.equal(say(entry("file.upload", { objectPath: "/Downloads/plan.pdf" })), "Uploaded plan.pdf");
  assert.equal(say(entry("user.password_reset", { objectPath: "budi" })), "Reset the password of budi");
  assert.equal(say(entry("group.permissions_update", { objectPath: "Design" })), "Changed what the group Design may open");
  assert.equal(say(entry("docker.container.stop", { objectPath: "shop-web" })), "Stopped the container shop-web");
  assert.equal(say(entry("ai.tool.run_command")), "RAST AI ran a command");
  assert.equal(say(entry("ai.tool.paint_picture")), "RAST AI used paint picture");
});

test("without a name the sentence still ends well", () => {
  assert.equal(say(entry("user.groups_update", { objectId: "97" })), "Changed an account's groups");
  assert.equal(say(entry("file.trash_delete", { objectPath: "/" })), "Deleted from the recycle bin");
  assert.equal(say(entry("ai.provider.rotation_all", { objectId: "rotation", objectPath: '{"mode":"round"}' })), "Changed how AI accounts take turns");
  assert.equal(say(entry("group.create", { objectId: "4" })), "Created the group");
});

test("what did not work out was tried", () => {
  assert.equal(say(entry("auth.login", { result: "failure" })), "Tried to sign in");
  assert.equal(say(entry("file.delete", { result: "denied", objectPath: "/a.txt" })), "Tried to delete a.txt");
  assert.equal(toneOf({ result: "done" }), "ok");
  assert.equal(toneOf({ result: "failure" }), "failed");
  assert.equal(toneOf({ result: "denied" }), "denied");
});

test("an action nobody named yet still says something", () => {
  assert.equal(say(entry("circuit.board_add", { objectPath: "Buoy" })), "Circuit · board add Buoy");
  assert.equal(kindOf("circuit.board_add").id, "server");
});

test("the verbs", () => {
  assert.equal(past("verify it"), "verified it");
  assert.equal(past("deploy it"), "deployed it");
  assert.equal(past("copy it"), "copied it");
  assert.equal(past("take over it"), "took over it");
});

test("the filter names actions by themselves", () => {
  assert.equal(actionLabel("group.create"), "Create a group");
  assert.equal(actionLabel("share_link.create"), "Make a share link");
  assert.equal(actionLabel("ai.tool.read_file"), "RAST AI: read a file");
  for (const action of ["user.create", "webapp.deploy", "backup.delete", "hardware.lease.end"]) assert.ok(!/[%/]/.test(actionLabel(action)), actionLabel(action));
});

test("details that are settings stay in the entry's window", () => {
  assert.equal(shownDetail(entry("user.create", { detail: "role=user, quota=5" })), "");
  assert.equal(shownDetail(entry("file.extract", { detail: '{"bytes":2}' })), "");
  assert.equal(shownDetail(entry("mail.smtp", { detail: "smtp.example.com:465" })), "smtp.example.com:465");
  assert.equal(shownDetail(entry("file.upload", { detail: "580728 bytes" })), "567 KiB");
  assert.equal(shownDetail(entry("file.upload", { detail: "chunked upload completed: 1048576 bytes" })), "1.0 MiB");
  assert.equal(shownDetail(entry("package.update", { result: "failure", detail: "error=the check failed" })), "error=the check failed");
});

test("names of files are short, ids are no names", () => {
  assert.equal(nameOf(entry("backup.delete", { objectPath: "/var/lib/rast/backups/rast-1.tar.gz" })), "rast-1.tar.gz");
  assert.equal(nameOf(entry("backup.create", { objectId: "9639b5c4-0ae5-4657-85c3-b1a2c3d4e5f6" })), "");
  assert.equal(nameOf(entry("hardware.lease.start", { objectId: "browser" })), "browser");
});

test("long runs fold, days and people stay apart", () => {
  const minutes = (n: number) => at - n * 60_000;
  const steps = [0, 1, 2, 3].map((n) => entry(n % 2 ? "ai.tool.read_file" : "ai.tool.run_command", { createdAt: minutes(n), result: n === 3 ? "failure" : "success" }));
  const uploads = [10, 11].map((n) => entry("file.upload", { createdAt: minutes(n), objectPath: `/f${n}.txt` }));
  const signIns = [20, 21, 22].map((n) => entry("auth.login", { createdAt: minutes(n), result: "failure", username: "root", userId: null }));
  const late = entry("auth.login", { createdAt: minutes(90), result: "failure", username: "root", userId: null });
  const runs = runsOf([...steps, ...uploads, ...signIns, late]);
  assert.deepEqual(runs.map((run) => run.length), [4, 1, 1, 3, 1]);
  assert.equal(runTitle(runs[0]!), "RAST AI took 4 steps");
  assert.equal(runDetail(runs[0]!), "ran a command ×2, read a file ×2");
  assert.equal(runTitle(runs[3]!), "Tried to sign in, 3 times");
  assert.equal(runActor(runs[3]!), "root");
  const guesses = ["root", "admin1", "oracle", "root"].map((username, n) => entry("auth.login", { createdAt: minutes(100 + n), result: "failure", username, userId: null }));
  assert.deepEqual(runsOf(guesses).map((run) => [run.length, runActor(run)]), [[4, "root and 2 more"]]);
  const often = (action: string, more: Partial<LogEntry> = {}) => runTitle(Array.from({ length: 12 }, () => entry(action, more)));
  assert.equal(often("file.upload"), "Uploaded 12 files");
  assert.equal(often("user.create"), "Created 12 accounts");
  assert.equal(often("auth.session_revoke"), "Signed out 12 devices");
  assert.equal(often("package.install", { result: "failure" }), "Tried to install 12 packages");
  assert.equal(often("user.groups_update"), "Changed an account's groups, 12 times");
  assert.equal(often("webapp.terminal"), "Opened a terminal in a web app, 12 times");
  assert.equal(often("appearance.update"), "Changed the desktop's look, 12 times");
});

test("days have the names people use", () => {
  const now = new Date(2026, 11, 29, 8, 0).getTime();
  assert.equal(dayLabel(new Date(2026, 11, 29, 0, 1).getTime(), now), "Today");
  assert.equal(dayLabel(new Date(2026, 11, 28, 23, 59).getTime(), now), "Yesterday");
  assert.match(dayLabel(new Date(2026, 11, 21).getTime(), now), /21/);
  assert.match(dayLabel(new Date(2025, 0, 2).getTime(), now), /2025/);
});
