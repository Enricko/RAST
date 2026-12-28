// A desktop page loaded before RAST was updated keeps running the code it
// loaded (windows, apps, the pages' partners in web page windows) until it is
// reloaded. After live updates reconnect (RAST restarts when it is updated),
// the desktop compares the bundle it runs with the one RAST serves now and,
// when they differ, offers to reload.

/** The address of the page's main module script in an index.html. */
export function entryScript(html: string): string | null {
  for (const tag of html.match(/<script\b[^>]*>/gi) ?? []) {
    if (!/\btype\s*=\s*["']?module["']?/i.test(tag)) continue;
    const src = /\bsrc\s*=\s*["']([^"']+)["']/i.exec(tag);
    if (src?.[1]) return src[1];
  }
  return null;
}

/** The main module script this page runs. */
export function runningEntryScript(doc: Document = document): string | null {
  return doc.querySelector('script[type="module"][src]')?.getAttribute("src") ?? null;
}

/**
 * Whether RAST now serves another bundle than `running`: null when that
 * cannot be told (offline, a page without a module script).
 */
export async function servesNewVersion(running: string | null, fetcher: typeof fetch = fetch): Promise<boolean | null> {
  if (!running) return null;
  try {
    const response = await fetcher("/", { cache: "no-store", credentials: "same-origin" });
    if (!response.ok) return null;
    const served = entryScript(await response.text());
    return served === null ? null : served !== running;
  } catch {
    return null;
  }
}
