// What one page changed (src/shell/together/changes.ts): found, merged as the
// server merges it, taken back.
import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { Pieces, difference, merged, putBack, without, type SessionChanges } from "../src/shell/together/changes";
import type { SavedSession, SavedWindow } from "../src/shell/window-session";

/** Lists inside a window compare by name, not by the order they were made in. */
function tidy(session: SavedSession): unknown {
  return JSON.parse(
    JSON.stringify({
      ...session,
      stage: undefined,
      dialogs: session.dialogs ?? [],
      windows: session.windows.map((window) => ({
        ...window,
        dialogs: window.dialogs ?? [],
        view: {
          scroll: [...(window.view?.scroll ?? [])].sort((a, b) => (a.path < b.path ? -1 : 1)),
          fields: [...(window.view?.fields ?? [])].sort((a, b) => (a.field < b.field ? -1 : 1)),
        },
      })),
    }),
  );
}

test("both sides merge the same", () => {
  const vectors = JSON.parse(readFileSync(join(process.cwd(), "../tests/fixtures/together-changes.json"), "utf8")) as Array<{
    name: string;
    session: SavedSession;
    changes: SessionChanges;
    merged: SavedSession;
  }>;
  assert.ok(vectors.length >= 4);
  for (const v of vectors) assert.deepEqual(tidy(merged(v.session, v.changes)), tidy(v.merged), v.name);
});

function dice(seed: number): (sides: number) => number {
  let state = (seed + 1) * 0x9e3779b1;
  return (sides) => {
    state = Math.imul(state ^ (state >>> 16), 0x45d9f3b);
    state = (state ^ (state >>> 15)) + 0x9e3779b9;
    return ((state >>> 0) % 1_000_003) % sides;
  };
}

/** A session with this and that changed. */
function shaken(session: SavedSession, roll: (sides: number) => number, name: string): SavedSession {
  let windows: SavedWindow[] = session.windows.map((window) => ({ ...window }));
  for (let step = 0; step < 3; step += 1) {
    const at = roll(Math.max(1, windows.length));
    const window = windows[at];
    const what = roll(8);
    if (what === 0 || !window) {
      windows.push({ key: `${name}${step}${roll(1000)}`, appId: "files", params: { path: `/${roll(9)}` }, rect: null, state: "normal", minimized: false });
    } else if (what === 1) windows.splice(at, 1);
    else if (what === 2) window.rect = { x: roll(900), y: 0, w: 300, h: 200 };
    else if (what === 3) window.minimized = !window.minimized;
    else if (what === 4) window.params = { path: `/${roll(9)}` };
    else if (what === 5) {
      const y = roll(3) * 100;
      const others = (window.view?.scroll ?? []).filter((area) => area.path !== "list");
      window.view = { ...window.view, scroll: y ? [...others, { path: "list", x: 0, y, ratio: 0.5, width: 800 }] : others };
    } else if (what === 6) window.view = { ...window.view, fields: [{ field: `f${roll(3)}`, value: `${name}${roll(99)}` }] };
    else windows = [...windows.filter((one) => one !== window), window];
  }
  const top = windows[windows.length - 1];
  return { ...session, windows, focused: top ? top.key : null };
}

test("what a page changed makes the one session of the other, and can be taken back", () => {
  for (let seed = 0; seed < 4000; seed += 1) {
    const roll = dice(seed);
    let from: SavedSession = { version: 1, windows: [], focused: null, stage: null };
    for (let i = 0; i < 3; i += 1) from = shaken(from, roll, `s${i}`);
    const to = shaken(from, roll, "t");
    const changes = difference(from, to);
    if (!changes) {
      assert.deepEqual(tidy(from), tidy(to));
      continue;
    }
    assert.deepEqual(tidy(merged(from, changes)), tidy(to), `seed ${seed}: ${JSON.stringify(changes)}`);
    assert.deepEqual(tidy(putBack(to, changes, from)), tidy(from), `seed ${seed}, back: ${JSON.stringify(changes)}`);
    assert.equal(difference(to, merged(from, changes)), null);
  }
});

test("two people at once keep what each did", () => {
  for (let seed = 0; seed < 2000; seed += 1) {
    const roll = dice(seed);
    let base: SavedSession = { version: 1, windows: [], focused: null, stage: null };
    for (let i = 0; i < 4; i += 1) base = shaken(base, roll, `s${i}`);
    const [one, two] = [difference(base, shaken(base, roll, "a")), difference(base, shaken(base, roll, "b"))];
    if (!one || !two) continue;
    const server = merged(merged(base, one), two);
    // Nobody's new window is lost, and what somebody closed is closed.
    for (const changes of [one, two]) {
      for (const change of changes.windows ?? []) {
        if (change.appId) assert.ok(server.windows.some((window) => window.key === change.key), `seed ${seed}`);
      }
      for (const key of changes.closed ?? []) assert.ok(!server.windows.some((window) => window.key === key));
    }
    // The page of the first hears of the second's; that of the second had
    // its own on the way, and takes the first's without what is its own.
    const theirs = without(one, new Pieces([two]));
    const page = theirs ? merged(merged(base, two), theirs) : merged(base, two);
    const left = difference(page, server);
    // Only how windows lie on each other may wait for the next word.
    assert.deepEqual(Object.keys(left ?? {}).filter((part) => part !== "order" && part !== "focused"), [], `seed ${seed}: ${JSON.stringify(left)}`);
  }
});

test("pieces of one's own are left out of what the others say", () => {
  const area = (path: string) => ({ path, x: 0, y: 10, ratio: 0.1, width: 800 });
  const place = { rect: null, state: "maximized" as const, minimized: false };
  const theirs: SessionChanges = {
    windows: [
      { key: "a", place, params: { path: "/x" }, scroll: [area("one"), area("two")], fields: [{ field: "f", value: "1" }] },
      { key: "b", place },
      { key: "c", params: null },
    ],
    closed: ["d"],
    order: ["a", "b"],
    focused: "a",
  };
  const mine = new Pieces([
    { windows: [{ key: "a", place, scroll: [area("two")], fields: [{ field: "f", value: "2" }] }], closed: ["b"], order: ["b", "a"] },
    null,
    { focused: null },
  ]);
  assert.deepEqual(without(theirs, mine), {
    windows: [
      { key: "a", params: { path: "/x" }, scroll: [area("one")] },
      { key: "c", params: null },
    ],
    closed: ["d"],
  });
  assert.equal(without({ focused: "a" }, mine), null);
});
