// RAST's code comes in parts: the desktop is the first, and each app's window
// is one that loads when it opens. A page that stays open while RAST is
// updated may ask for a part of the earlier version, which the server no
// longer has: `loadPart` says so, and `keepParts` gets the parts ready ahead
// of that, so that they are there and a first window opens at once.

import { runningEntryScript, servesNewVersion } from "./new-version";

/** Load a part (`() => import("./part")`); it fails with what to do about it. */
export async function loadPart<T>(load: () => Promise<T>): Promise<T> {
  try {
    return await load();
  } catch (error) {
    console.error("a part of RAST did not load", error);
    const updated = await servesNewVersion(runningEntryScript());
    throw new Error(
      updated
        ? "RAST was updated since this page was opened. Reload the page: your windows open again as they are."
        : "This part of RAST did not load. Check the connection and reload the page.",
    );
  }
}

/**
 * A function that lives in a part: the first call loads it, and every later
 * one runs at once, so a window that opens again has its content in the same
 * frame.
 */
export function fromPart<Part, Args extends unknown[], Result>(
  load: () => Promise<Part>,
  run: (part: Part, ...args: Args) => Result | Promise<Result>,
): (...args: Args) => Result | Promise<Result> {
  let there: { part: Part } | undefined;
  return (...args) => {
    if (there) return run(there.part, ...args);
    return loadPart(load).then((part) => {
      there = { part };
      return run(part, ...args);
    });
  };
}

/** The files of the parts, as the build lists them in the page (vite.config.ts). */
export function listedParts(content: string | null | undefined): string[] {
  return (content ?? "").split(" ").filter((name) => /^\/assets\/[\w.-]+\.(js|css)$/.test(name));
}

/** The longest that one part may hold up the next. */
const PART_MS = 15_000;

/** A script the browser reads and compiles, to run when it is imported. */
function prepareScript(doc: Document, part: string): Promise<void> {
  return new Promise((resolve, reject) => {
    const link = doc.createElement("link");
    link.rel = "modulepreload";
    link.setAttribute("fetchpriority", "low");
    link.onload = () => resolve();
    link.onerror = () => reject(new Error(`${part} did not load`));
    link.href = part;
    doc.head.append(link);
    window.setTimeout(resolve, PART_MS);
  });
}

/**
 * Get every part ready, one after the other and at low priority, once the
 * desktop is there: scripts are compiled, sheets (and scripts, in a browser
 * without `modulepreload`) go into its cache. Returns a function that stops it.
 */
export function keepParts(doc: Document = document, fetcher: typeof fetch = fetch, after = 2000): () => void {
  const saver = (navigator as Navigator & { connection?: { saveData?: boolean } }).connection?.saveData === true;
  const parts = listedParts(doc.querySelector('meta[name="rast-parts"]')?.getAttribute("content"));
  if (saver || parts.length === 0) return () => {};
  const prepares = doc.createElement("link").relList?.supports?.("modulepreload") === true;
  const stop = new AbortController();
  const timer = window.setTimeout(() => {
    void (async () => {
      for (const part of parts) {
        if (stop.signal.aborted) return;
        try {
          if (prepares && part.endsWith(".js")) {
            await prepareScript(doc, part);
            continue;
          }
          const response = await fetcher(part, { priority: "low", signal: stop.signal });
          // A cached answer is one that was read to its end.
          await response.arrayBuffer();
        } catch {
          return; // Offline, or stopped: each part still loads when it is needed.
        }
      }
    })();
  }, after);
  return () => {
    window.clearTimeout(timer);
    stop.abort();
  };
}
