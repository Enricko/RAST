import assert from "node:assert/strict";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import test from "node:test";

import { findPages, GROUPS, groupsFor, OVERVIEW, pageDescription, pageLabel, PAGES, SETTINGS } from "../src/apps/controlpanel/pages";

test("every Control Panel page sits in exactly one group", () => {
  const grouped = GROUPS.flatMap((group) => group.tabs);
  assert.deepEqual([...grouped].sort(), PAGES.map((page) => page.id).sort());
  assert.equal(new Set(grouped).size, grouped.length);
  assert.ok(!grouped.includes(OVERVIEW));
});

test("the first group starts with Profile, which heads the sidebar as the account card", () => {
  assert.equal(GROUPS[0]?.tabs[0], "profile");
  assert.equal(groupsFor(false)[0]?.pages[0]?.id, "profile");
});

test("administrators see every group and page in order", () => {
  const groups = groupsFor(true);
  assert.deepEqual(
    groups.map((group) => group.id),
    GROUPS.map((group) => group.id),
  );
  assert.deepEqual(
    groups.flatMap((group) => group.pages.map((page) => page.id)),
    GROUPS.flatMap((group) => group.tabs),
  );
});

test("other accounts see no administrator page, and empty groups drop out", () => {
  const groups = groupsFor(false);
  const ids = groups.flatMap((group) => group.pages.map((page) => page.id));
  for (const page of PAGES.filter((candidate) => candidate.adminOnly)) {
    assert.ok(!ids.includes(page.id), `${page.id} is for administrators`);
  }
  for (const page of PAGES.filter((candidate) => !candidate.adminOnly)) {
    assert.ok(ids.includes(page.id), `${page.id} is for everyone`);
  }
  assert.ok(groups.every((group) => group.pages.length > 0));
  // Network & Security holds only administrator pages.
  assert.ok(!groups.some((group) => group.id === "connectivity"));
});

test("every page and All settings say what they hold", () => {
  for (const admin of [true, false]) {
    assert.notEqual(pageDescription(OVERVIEW, admin), "");
    for (const page of PAGES) {
      assert.notEqual(pageDescription(page.id, admin), "", `${page.id} has no description`);
    }
  }
  assert.match(pageDescription("users", false), /read-only/);
  assert.doesNotMatch(pageDescription("users", true), /read-only/);
  assert.equal(pageDescription("nope", true), "");
});

test("pages keep their names, with the other accounts' name for Users & Groups", () => {
  const users = PAGES.find((page) => page.id === "users");
  assert.ok(users);
  assert.equal(pageLabel(users, true), "Users & Groups");
  assert.equal(pageLabel(users, false), "My Groups");
  assert.ok(PAGES.every((page) => page.tint));
});

test("the search knows settings by the names on their rows", () => {
  // The tests run from the frontend folder.
  const folder = join(process.cwd(), "src/apps/controlpanel");
  const sources = readdirSync(folder)
    .filter((name) => name.endsWith(".ts") && name !== "pages.ts")
    .map((name) => readFileSync(join(folder, name), "utf8"))
    .join("\n");
  for (const entry of SETTINGS) {
    assert.ok(sources.includes(`"${entry.row}"`), `no row is called "${entry.row}"`);
    assert.ok(PAGES.some((page) => page.id === entry.tab), entry.tab);
  }
});

test("a setting is found by its name and by other words, a page by its own", () => {
  const [hit] = findPages("idle", true).filter((found) => found.row);
  assert.equal(hit?.row, "Sign out browsers after a period without activity");
  assert.deepEqual([hit?.tab, hit?.section, hit?.sub], ["security", "security", "Sign-in"]);
  assert.ok(findPages("login message", true).some((found) => found.row === "Login message"));
  // The page's name lists the page and its tabs, not every row on it.
  assert.ok(findPages("security", true).every((found) => !found.row));
  assert.ok(findPages("auto block", false).every((found) => !found.row));
});
