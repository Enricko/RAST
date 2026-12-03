// The desktop offers a reload when RAST, restarted while the page ran, now
// serves another desktop bundle.
import { test } from "node:test";
import assert from "node:assert/strict";
import { entryScript, servesNewVersion } from "../src/shell/new-version";

const page = (bundle: string) =>
  `<!doctype html><html><head><script src="/boot-splash.js"></script>\n<script type="module" crossorigin src="${bundle}"></script>\n<link rel="stylesheet" crossorigin href="/assets/index-abc.css"></head><body></body></html>`;

function serving(html: string | Error, status = 200): typeof fetch {
  return (async (url: string, init?: RequestInit) => {
    assert.equal(url, "/");
    assert.equal(init?.cache, "no-store");
    if (html instanceof Error) throw html;
    return new Response(html, { status });
  }) as unknown as typeof fetch;
}

test("the page's module script is its bundle", () => {
  assert.equal(entryScript(page("/assets/index-B1x9.js")), "/assets/index-B1x9.js");
  assert.equal(entryScript(`<script type=module src='/src/main.ts'></script>`), "/src/main.ts");
  assert.equal(entryScript(`<script src="/boot-splash.js"></script>`), null);
});

test("a new bundle is a new version; the same one, or none to compare, is not", async () => {
  assert.equal(await servesNewVersion("/assets/index-old.js", serving(page("/assets/index-new.js"))), true);
  assert.equal(await servesNewVersion("/assets/index-new.js", serving(page("/assets/index-new.js"))), false);
  assert.equal(await servesNewVersion(null, serving(page("/assets/index-new.js"))), null);
  assert.equal(await servesNewVersion("/assets/index-old.js", serving("<html></html>")), null);
  assert.equal(await servesNewVersion("/assets/index-old.js", serving("down", 502)), null);
  assert.equal(await servesNewVersion("/assets/index-old.js", serving(new Error("offline"))), null);
});
