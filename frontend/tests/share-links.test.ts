import assert from "node:assert/strict";
import test from "node:test";

import {
  archiveUrl,
  defaultExpiry,
  expiresIn,
  expiryOptions,
  isExtractable,
  lastsFor,
  linkCrumbs,
  linkFacts,
  linkProblem,
  publicLinkUrl,
  shareLinkAddress,
  shareTokenFromPath,
  type ShareLink,
} from "../src/apps/files/share-links";

const TOKEN = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJ0123-_6";

test("share link addresses", () => {
  assert.equal(shareLinkAddress("https://nas.home/", "/s/abc"), "https://nas.home/s/abc");
  assert.equal(shareLinkAddress("https://nas.home", "s/abc"), "https://nas.home/s/abc");
  assert.equal(shareTokenFromPath(`/s/${TOKEN}`), TOKEN);
  assert.equal(shareTokenFromPath(`/s/${TOKEN}/`), TOKEN);
  assert.equal(shareTokenFromPath("/s/short"), null);
  assert.equal(shareTokenFromPath(`/x/${TOKEN}`), null);
  assert.equal(shareTokenFromPath(`/s/${TOKEN}/../admin`), null);
});

test("expiry in words", () => {
  const now = 1_000_000_000_000;
  assert.equal(expiresIn(now - 1, now), "expired");
  assert.equal(expiresIn(now + 30 * 60_000, now), "in 30 min");
  assert.equal(expiresIn(now + 5 * 3_600_000, now), "in 5 h");
  assert.equal(expiresIn(now + 7 * 86_400_000, now), "in 7 days");
});

test("archives File Station can unpack", () => {
  for (const name of ["a.zip", "B.ZIP", "x.tar", "x.tar.gz", "x.tgz", "x.tar.xz", "x.txz"]) {
    assert.ok(isExtractable(name), name);
  }
  for (const name of ["a.gz", "a.rar", "a.7z", "zip", ".zip", "notes.txt"]) {
    assert.ok(!isExtractable(name), name);
  }
});

test("archive and public addresses are encoded", () => {
  assert.equal(archiveUrl(["/a b", "/c&d"]), "/api/files/archive?path=%2Fa%20b&path=%2Fc%26d");
  assert.equal(publicLinkUrl(TOKEN, "info"), `/api/public/links/${TOKEN}`);
  assert.equal(publicLinkUrl(TOKEN, "unlock", "x", "g"), `/api/public/links/${TOKEN}/unlock`);
  assert.equal(
    publicLinkUrl(TOKEN, "download", "Sub dir/a.txt", "1.x+y"),
    `/api/public/links/${TOKEN}/download?path=Sub%20dir%2Fa.txt&grant=1.x%2By`,
  );
});

test("breadcrumbs inside a folder link", () => {
  assert.deepEqual(linkCrumbs("Photos", ""), [{ label: "Photos", path: "" }]);
  assert.deepEqual(linkCrumbs("Photos", "2026/May"), [
    { label: "Photos", path: "" },
    { label: "2026", path: "2026" },
    { label: "May", path: "2026/May" },
  ]);
});

test("the server's longest time decides what is offered", () => {
  assert.deepEqual(expiryOptions(2160).map((option) => option.hours), [1, 24, 168, 720, 2160]);
  assert.deepEqual(expiryOptions(48).map((option) => option.label), ["1 hour", "1 day", "2 days"]);
  assert.deepEqual(expiryOptions(24).map((option) => option.hours), [1, 24]);
  assert.equal(defaultExpiry(2160), 168);
  assert.equal(defaultExpiry(48), 48);
  assert.equal(lastsFor(1), "1 hour");
  assert.equal(lastsFor(36), "36 hours");
  assert.equal(lastsFor(240), "10 days");
});

test("what is said about a link", () => {
  const now = 1_000_000_000_000;
  const link = { expiresAt: now + 5 * 3_600_000, downloads: 1, hasPassword: true, owner: "Budi", state: "ok" } as ShareLink;
  assert.deepEqual(linkFacts(link, now), ["Expires in 5 h", "1 download", "password"]);
  assert.equal(linkProblem(link, true), null);
  assert.equal(linkProblem({ ...link, state: undefined }, true), null);
  assert.match(linkProblem({ ...link, state: "paused" }, false) ?? "", /Budi/);
  assert.match(linkProblem({ ...link, state: "missing" }, true) ?? "", /moved or deleted/);
});
