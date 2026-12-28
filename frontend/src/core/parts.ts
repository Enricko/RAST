// RAST's code comes in parts: the desktop is the first, and each app's window
// is one that loads when it opens. A page that stays open while RAST is
// updated may ask for a part of the earlier version, which the server no
// longer has: `loadPart` says so, and `keepParts` gets the parts into the
// browser's cache ahead of that, so that they are there and open at once.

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

/** The files of the parts, as the build lists them in the page (vite.config.ts). */
export function listedParts(content: string | null | undefined): string[] {
  return (content ?? "").split(" ").filter((name) => /^\/assets\/[\w.-]+\.(js|css)$/.test(name));
}

/**
 * Get every part into the browser's cache, one after the other and at low
 * priority, once the desktop is there. Returns a function that stops it.
 */
export function keepParts(doc: Document = document, fetcher: typeof fetch = fetch, after = 4000): () => void {
  const saver = (navigator as Navigator & { connection?: { saveData?: boolean } }).connection?.saveData === true;
  const parts = listedParts(doc.querySelector('meta[name="rast-parts"]')?.getAttribute("content"));
  if (saver || parts.length === 0) return () => {};
  const stop = new AbortController();
  const timer = window.setTimeout(() => {
    void (async () => {
      for (const part of parts) {
        if (stop.signal.aborted) return;
        try {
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
