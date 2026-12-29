import assert from "node:assert/strict";
import test from "node:test";

import { matchScore, rankEntries } from "../src/shell/palette-match";

const entries = [
  { group: "Open Windows", title: "Documents — File Station", subtitle: "Open", keywords: "window switch focus files" },
  { group: "Applications", title: "File Station", subtitle: "Browse, upload, download and organise your files", keywords: "app files" },
  { group: "Applications", title: "Control Panel", subtitle: "Profile, users, shared folders, storage and system settings", keywords: "app controlpanel" },
  { group: "Applications", title: "Activity Logs", subtitle: "Audit trail of sign-ins, file operations and administrative actions", keywords: "app logs" },
  { group: "Applications", title: "Resource Monitor", subtitle: "CPU, memory, disks and network", keywords: "app monitor" },
  { group: "System", title: "Enter full screen (enables Windows Alt+Tab lock)", subtitle: "Locks browser OS shortcuts like Alt+Tab inside RAST", keywords: "windows" },
];
const titles = (query: string) => rankEntries(entries, query, 20).map((entry) => entry.title);

test("the app that was typed is first, and nothing that only shares letters with it is listed", () => {
  assert.deepEqual(titles("File Station"), ["File Station", "Documents — File Station"]);
  assert.equal(titles("control")[0], "Control Panel");
});

test("groups stay in one piece, the one with the best match first", () => {
  const groups = rankEntries(entries, "file", 20).map((entry) => entry.group);
  assert.deepEqual(groups, [...new Set(groups)].flatMap((group) => groups.filter((one) => one === group)));
  assert.equal(groups[0], "Applications");
});

test("words are found in any order, also in the description", () => {
  assert.equal(titles("panel control")[0], "Control Panel");
  assert.deepEqual(titles("memory cpu"), ["Resource Monitor"]);
});

test("initials find an app when nothing else fits", () => {
  assert.equal(titles("rm")[0], "Resource Monitor");
  assert.equal(titles("ctp").length, 0);
  assert.equal(titles("conpan")[0], "Control Panel");
});

test("without a query everything is listed as it stands", () => {
  assert.equal(matchScore(entries[0]!, "  "), 1);
  assert.equal(rankEntries(entries, "", 3).length, 3);
});
