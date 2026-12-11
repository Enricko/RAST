import assert from "node:assert/strict";
import test from "node:test";

import { findPages, pagesFor } from "../src/apps/controlpanel/pages";
import { revealParams, revealPlace } from "../src/apps/files/reveal";
import {
  fileLocation,
  fileTarget,
  matchApps,
  nextResultIndex,
  wantsFileSearch,
} from "../src/shell/start-search";

const apps = [
  { id: "files", name: "File Station", description: "Browse, upload, download and organise your files" },
  { id: "terminal", name: "Terminal", description: "A shell on the server" },
  { id: "monitor", name: "Resource Monitor", description: "CPU, memory, disks and network" },
];

test("apps match every word of the query in name, description or id", () => {
  assert.deepEqual(matchApps(apps, "").map((app) => app.id), ["files", "terminal", "monitor"]);
  assert.deepEqual(matchApps(apps, "  station ").map((app) => app.id), ["files"]);
  assert.deepEqual(matchApps(apps, "MEMORY").map((app) => app.id), ["monitor"]);
  assert.deepEqual(matchApps(apps, "shell server").map((app) => app.id), ["terminal"]);
  assert.deepEqual(matchApps(apps, "shell files").map((app) => app.id), []);
});

test("settings search finds pages and the tabs inside them", () => {
  const hits = findPages("iptables", true);
  assert.deepEqual(hits, [{ tab: "security", section: "iptables", page: "Security", sub: "iptables", icon: "shield" }]);
  const twoFactor = findPages("2fa", true).map((hit) => `${hit.tab}/${hit.section ?? ""}`);
  assert.ok(twoFactor.includes("profile/security"));
  assert.ok(twoFactor.includes("security/account"));
  assert.deepEqual(findPages("   ", true), []);
});

test("settings search leaves administrator pages out for other accounts", () => {
  assert.deepEqual(findPages("iptables", false), []);
  assert.deepEqual(findPages("firewall", false), []);
  const twoFactor = findPages("2fa", false).map((hit) => hit.tab);
  assert.deepEqual([...new Set(twoFactor)], ["profile"]);
  assert.ok(pagesFor(false).every((page) => !page.adminOnly));
  // A page shows under the name the account sees.
  const groups = findPages("groups", false).find((hit) => hit.tab === "users" && !hit.section);
  assert.equal(groups?.page, "My Groups");
  assert.equal(findPages("groups", true).find((hit) => hit.tab === "users" && !hit.section)?.page, "Users & Groups");
});

test("settings search leaves administrator tabs out of pages everyone opens", () => {
  const sections = (query: string, isAdmin: boolean): string[] =>
    findPages(query, isAdmin).map((hit) => `${hit.tab}/${hit.section ?? ""}`);
  // Other accounts get their own Mail, Storage and Components views there.
  for (const [query, place] of [
    ["smtp relay", "mail/sending"],
    ["incoming mail", "mail/receiving"],
    ["mx records", "mail/dns"],
    ["recycle bin", "storage/locations"],
    ["usage by account", "storage/usage"],
    ["sqlite", "components/database"],
    ["kernel", "components/resources"],
  ] as const) {
    assert.ok(sections(query, true).includes(place), `${place} for administrators`);
    assert.ok(!sections(query, false).includes(place), `${place} hidden from others`);
  }
  // The pages themselves still show up.
  assert.ok(sections("smtp", false).includes("mail/"));
  assert.ok(sections("storage", false).includes("storage/"));
});

test("files are searched from three characters, up to the server's limit", () => {
  assert.equal(wantsFileSearch(""), false);
  assert.equal(wantsFileSearch(" a "), false);
  assert.equal(wantsFileSearch(" ab "), false);
  assert.equal(wantsFileSearch("abc"), true);
  assert.equal(wantsFileSearch("x".repeat(128)), true);
  assert.equal(wantsFileSearch("x".repeat(129)), false);
});

test("a found file opens its folder at the file; a folder opens itself", () => {
  assert.deepEqual(fileTarget({ path: "/docs/report.pdf", kind: "file" }), {
    appId: "files",
    params: { path: "/docs", reveal: "/docs/report.pdf" },
  });
  assert.deepEqual(fileTarget({ path: "/notes.txt", kind: "file" }), {
    appId: "files",
    params: { path: "/", reveal: "/notes.txt" },
  });
  assert.deepEqual(fileTarget({ path: "/photos/2026", kind: "dir" }), { appId: "files", params: { path: "/photos/2026" } });
  assert.equal(fileLocation("/notes.txt"), "Home");
  assert.equal(fileLocation("/docs/2026/report.pdf"), "Home/docs/2026");
});

test("File Station reads which item to show from its launch parameters", () => {
  assert.deepEqual(revealPlace(revealParams("/docs/report.pdf")), { folder: "/docs", name: "report.pdf", path: "/docs/report.pdf" });
  assert.deepEqual(revealPlace({ reveal: "/a.txt" }), { folder: "/", name: "a.txt", path: "/a.txt" });
  assert.equal(revealPlace({ path: "/docs" }), null);
  assert.equal(revealPlace(null), null);
  assert.equal(revealPlace({ reveal: "/" }), null);
  assert.equal(revealPlace({ reveal: "relative.txt" }), null);
  assert.equal(revealPlace({ reveal: "/docs/../etc/passwd" }), null);
  // A folder that is not the item's own is refused.
  assert.equal(revealPlace({ path: "/other", reveal: "/docs/report.pdf" }), null);
  assert.equal(revealPlace({ reveal: `/${"x".repeat(2048)}` }), null);
});

test("arrow keys walk the results and leave for the search box at the top", () => {
  assert.equal(nextResultIndex(0, 3, "ArrowDown"), 1);
  assert.equal(nextResultIndex(2, 3, "ArrowDown"), 2);
  assert.equal(nextResultIndex(1, 3, "ArrowUp"), 0);
  assert.equal(nextResultIndex(0, 3, "ArrowUp"), -1);
  assert.equal(nextResultIndex(2, 3, "Home"), 0);
  assert.equal(nextResultIndex(0, 3, "End"), 2);
  assert.equal(nextResultIndex(0, 3, "Enter"), null);
  assert.equal(nextResultIndex(0, 0, "ArrowDown"), null);
});

test("the Alerts page is found by administrators only", () => {
  assert.ok(findPages("webhook", true).some((hit) => hit.tab === "alerts" && hit.page === "Alerts"));
  assert.ok(!findPages("webhook", false).some((hit) => hit.tab === "alerts"));
});
