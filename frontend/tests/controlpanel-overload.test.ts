import assert from "node:assert/strict";
import test from "node:test";

import { needsAttention } from "../src/apps/controlpanel/attention";
import { episodeFacts, episodeTitle, heldFacts, heldWord, statusLine, usage, type Episode, type Held } from "../src/apps/controlpanel/overload-words";

const GIB = 1024 ** 3;
const held = (change: Partial<Held> = {}): Held => ({
  id: 1,
  label: "Terminal",
  who: "node in Terminal",
  kind: "memory",
  way: "paused",
  since: Date.now() - 5 * 60_000,
  used: 24 * GIB,
  limit: 25 * GIB,
  processes: 3,
  ending: false,
  ...change,
});

test("a program says what it takes, in the measure of what ran short", () => {
  assert.equal(usage(held()), "24.0 GiB of memory");
  assert.equal(usage(held({ kind: "disk", used: 48 * 1024 * 1024 })), "48.0 MiB/s on the disk");
  assert.equal(usage(held({ kind: "processor", used: 8740 })), "87% of the processor");
  assert.equal(usage(held({ kind: "processes", used: 3804 })), "3,804 processes");
  assert.equal(heldWord(held()), "Paused");
  assert.equal(heldWord(held({ ending: true })), "Ending");
  assert.match(heldFacts(held({ way: "ceiling" })), /^24\.0 GiB of memory, and gets no more · /);
  assert.match(heldFacts(held()), /^24\.0 GiB of memory · .+ · goes on when there is room$/);
  assert.doesNotMatch(heldFacts(held({ ending: true })), /goes on/);
});

test("what is over says how it ended, by whom and after how long", () => {
  const at = 1_000_000;
  const episode = (over: Episode["over"], change: Partial<Episode> = {}): Episode => ({ ...held(), at, total: 31 * GIB, over, ...change });
  const facts = (what: "ended" | "freed" | "gone" | "eased" | "killed", by?: string, ms = 7 * 60_000): string =>
    episodeFacts(episode({ at: at + ms, what, ...(by ? { by } : {}) }));
  assert.equal(facts("ended", "admin"), "Paused at 24.0 GiB of memory · ended by admin after 7 minutes");
  assert.equal(facts("freed", "admin", 60_000), "Paused at 24.0 GiB of memory · let go on by admin after a minute");
  assert.equal(facts("gone", undefined, 1000), "Paused at 24.0 GiB of memory · it ended after less than a minute");
  assert.equal(facts("gone", "admin"), "Paused at 24.0 GiB of memory · restarted by admin after 7 minutes");
  assert.equal(facts("eased", undefined, 3 * 3_600_000), "Paused at 24.0 GiB of memory · over after 3 hours");
  assert.equal(episodeTitle(episode(null)), "node in Terminal");
  const full: Episode = { at, total: 31 * GIB, kind: "memory", crowded: true, biggest: [["mysql", 8 * GIB], ["shop", 6 * GIB]], over: null };
  assert.equal(episodeTitle(full), "The memory was full");
  assert.equal(episodeFacts(full), "Several programs shared it: mysql 8.0 GiB, shop 6.0 GiB");
});

test("the start page lists programs that are held, not the ones that give way", () => {
  const needs = needsAttention({ overload: { holds: [held(), held({ id: 2, who: "make in Terminal", kind: "processor", way: "yields" })] } });
  assert.deepEqual(
    needs.map((need) => [need.title, need.tab, need.tone]),
    [["node in Terminal: paused", "overload", "warn"]],
  );
  assert.deepEqual(needsAttention({ overload: { holds: [] } }), []);
});

test("the line under the switch tells how protection does", () => {
  const line = (status: Parameters<typeof statusLine>[0]["status"], detail = "", pressure = true): string => statusLine({ status, detail, pressure });
  assert.match(line("on"), /^On\. /);
  assert.match(line("on", "", false), /PSI/);
  assert.equal(line("trouble", "no space left"), "no space left");
  for (const status of ["off", "starting", "helper"] as const) assert.ok(line(status).length > 5);
});
