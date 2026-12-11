import assert from "node:assert/strict";
import test from "node:test";

import {
  archiveUrl,
  expiresIn,
  isExtractable,
  linkCrumbs,
  publicLinkUrl,
  shareLinkAddress,
  shareTokenFromPath,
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
