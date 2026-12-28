// RAST's code in parts: which files count as parts, that they are fetched one
// after the other once the desktop is there, and what a page from before an
// update says when a part is gone.
import { test } from "node:test";
import assert from "node:assert/strict";
import { fromPart, keepParts, listedParts, loadPart } from "../src/core/parts";

const settle = (ms = 0): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

/** Until `done` holds (up to 5 s, however busy the machine is). */
async function eventually(done: () => boolean): Promise<void> {
  for (let i = 0; i < 1000 && !done(); i++) await settle(5);
  assert.ok(done());
}

/** A page whose build lists these parts and whose main script is `bundle`.
 * With `prepared`, its browser prepares scripts (`modulepreload`). */
function page(parts: string | null, bundle = "/assets/index-old.js", prepared?: string[]): Document {
  return {
    createElement: () => ({ relList: { supports: () => prepared !== undefined }, setAttribute: () => {} }),
    head: {
      append: (link: HTMLLinkElement) => {
        assert.equal(link.rel, "modulepreload");
        prepared?.push(link.href);
        setTimeout(() => (link.href.includes("gone") ? link.onerror : link.onload)?.call(link, {} as Event & string), 2);
      },
    },
    querySelector: (selector: string) => {
      if (selector === 'meta[name="rast-parts"]') return parts === null ? null : { getAttribute: () => parts };
      if (selector === 'script[type="module"][src]') return { getAttribute: () => bundle };
      return null;
    },
  } as unknown as Document;
}

function inBrowser<T>(run: () => Promise<T>, served = "/assets/index-old.js"): Promise<T> {
  const globals = globalThis as unknown as Record<string, unknown>;
  const kept = { window: globals.window, document: globals.document, fetch: globals.fetch, error: console.error };
  globals.window = globalThis;
  globals.document = page(null);
  globals.fetch = async () => new Response(`<script type="module" src="${served}"></script>`);
  console.error = () => {};
  return run().finally(() => {
    globals.window = kept.window;
    globals.document = kept.document;
    globals.fetch = kept.fetch;
    console.error = kept.error;
  });
}

test("only the build's own scripts and styles are parts", () => {
  assert.deepEqual(listedParts("/assets/logs-a_B-1.js /assets/mail-x.css"), ["/assets/logs-a_B-1.js", "/assets/mail-x.css"]);
  assert.deepEqual(listedParts("https://example.test/a.js /api/files/x.js /assets/../x.js /assets/a.png  "), []);
  assert.deepEqual(listedParts(null), []);
});

test("parts are kept one after the other, until it is stopped", async () => {
  await inBrowser(async () => {
    const asked: string[] = [];
    let open = 0;
    const fetcher = (async (url: string, init?: RequestInit) => {
      assert.equal((init as { priority?: string }).priority, "low");
      assert.equal(++open, 1, "one at a time");
      asked.push(url);
      await settle(5);
      open -= 1;
      return new Response("code");
    }) as unknown as typeof fetch;
    const stop = keepParts(page("/assets/a.js /assets/b.css /assets/c.js"), fetcher, 0);
    await eventually(() => asked.length === 3 && open === 0);
    assert.deepEqual(asked, ["/assets/a.js", "/assets/b.css", "/assets/c.js"]);
    stop();

    asked.length = 0;
    keepParts(page("/assets/a.js /assets/b.js"), fetcher, 20)();
    await settle(50);
    assert.deepEqual(asked, [], "stopped before it began");
  });
});

test("scripts are prepared where the browser can, sheets are fetched", async () => {
  await inBrowser(async () => {
    const fetched: string[] = [];
    const prepared: string[] = [];
    const fetcher = (async (url: string) => {
      fetched.push(url);
      return new Response("css");
    }) as unknown as typeof fetch;
    keepParts(page("/assets/a.js /assets/b.css /assets/c.js", undefined, prepared), fetcher, 0);
    await eventually(() => prepared.length === 2);
    assert.deepEqual(prepared, ["/assets/a.js", "/assets/c.js"]);
    assert.deepEqual(fetched, ["/assets/b.css"]);

    prepared.length = 0;
    keepParts(page("/assets/gone.js /assets/d.js", undefined, prepared), fetcher, 0);
    await eventually(() => prepared.length > 0);
    await settle(30);
    assert.deepEqual(prepared, ["/assets/gone.js"], "the rest is left for when it is needed");
  });
});

test("offline, the rest is left for when it is needed", async () => {
  await inBrowser(async () => {
    let asked = 0;
    const fetcher = (async () => {
      asked += 1;
      throw new TypeError("offline");
    }) as unknown as typeof fetch;
    keepParts(page("/assets/a.js /assets/b.js"), fetcher, 0);
    await eventually(() => asked > 0);
    await settle(20);
    assert.equal(asked, 1);
  });
});

test("a part loads as it is", async () => {
  assert.deepEqual(await loadPart(async () => ({ mount: 1 })), { mount: 1 });
});

test("what lives in a part loads once and then runs at once", async () => {
  let loads = 0;
  const greet = fromPart(
    async () => {
      loads += 1;
      return { hello: (name: string) => `hello ${name}` };
    },
    (part, name: string) => part.hello(name),
  );
  assert.equal(await greet("first"), "hello first");
  assert.equal(greet("again"), "hello again", "in the same frame");
  assert.equal(loads, 1);

  // One that did not load is asked for again.
  let online = false;
  const later = fromPart(
    async () => {
      if (!online) throw new TypeError("offline");
      return 7;
    },
    (part) => part,
  );
  await inBrowser(async () => {
    await assert.rejects(async () => later(), /did not load/);
  });
  online = true;
  assert.equal(await later(), 7);
});

test("a part that is gone says whether RAST was updated", async () => {
  const gone = async (): Promise<never> => {
    throw new TypeError("Failed to fetch dynamically imported module");
  };
  await inBrowser(async () => {
    await assert.rejects(loadPart(gone), /RAST was updated since this page was opened\. Reload the page/);
  }, "/assets/index-new.js");
  await inBrowser(async () => {
    await assert.rejects(loadPart(gone), /did not load\. Check the connection/);
  });
});
