// The Browser app's address bar and keyboard: what typing opens, what a key
// types and which modifiers reach the page.
import { test } from "node:test";
import assert from "node:assert/strict";
import { addressFor, keyText, modifiers, shownAddress, tabLabel, wheelPixels } from "../src/apps/browser/address";

test("the address bar opens addresses and searches the rest", () => {
  assert.equal(addressFor("https://example.com/a", "google"), "https://example.com/a");
  assert.equal(addressFor("example.com", "google"), "https://example.com");
  assert.equal(addressFor("news.ycombinator.com/item?id=1", "google"), "https://news.ycombinator.com/item?id=1");
  assert.equal(addressFor("1.1.1.1", "google"), "https://1.1.1.1");
  assert.equal(addressFor("about:blank", "google"), "about:blank");
  assert.equal(addressFor("check NVIDIA stock", "google"), "https://www.google.com/search?q=check%20NVIDIA%20stock");
  assert.equal(addressFor("rust", "duckduckgo"), "https://duckduckgo.com/?q=rust");
  assert.equal(addressFor("file:///etc/passwd", "bing"), "https://www.bing.com/search?q=file%3A%2F%2F%2Fetc%2Fpasswd");
  assert.equal(addressFor("   ", "google"), null);
});

test("empty tabs show no address and a readable label", () => {
  assert.equal(shownAddress("about:blank"), "");
  assert.equal(shownAddress("https://a.example/"), "https://a.example/");
  assert.equal(tabLabel({ title: "", url: "about:blank" }), "New tab");
  assert.equal(tabLabel({ title: "", url: "https://news.example.com/x" }), "news.example.com");
  assert.equal(tabLabel({ title: "Example Domain", url: "https://example.com/" }), "Example Domain");
});

test("keys type text, shortcuts type nothing, Cmd is Ctrl on a Mac", () => {
  const plain = { key: "a", altKey: false, ctrlKey: false, metaKey: false, shiftKey: false };
  assert.equal(keyText(plain, false), "a");
  assert.equal(keyText({ ...plain, key: "Enter" }, false), "\r");
  assert.equal(keyText({ ...plain, key: "Backspace" }, false), undefined);
  assert.equal(keyText({ ...plain, ctrlKey: true }, false), undefined);
  assert.equal(keyText({ ...plain, metaKey: true }, true), undefined);
  // AltGr (Ctrl+Alt) types its character.
  assert.equal(keyText({ ...plain, key: "@", ctrlKey: true, altKey: true }, false), "@");
  assert.equal(modifiers({ ...plain, metaKey: true }, true), 2);
  assert.equal(modifiers({ ...plain, metaKey: true }, false), 4);
  assert.equal(modifiers({ ...plain, altKey: true, shiftKey: true }, false), 9);
});

test("wheel lines and pages become pixels", () => {
  assert.equal(wheelPixels(3, 0, 600), 3);
  assert.equal(wheelPixels(3, 1, 600), 120);
  assert.equal(wheelPixels(1, 2, 600), 600);
});
