// The fonts RAST keeps for the web page apps (`/api/fonts`, see
// `src/fonts.rs`): Word's measures (Tinos, Arimo, Cousine, Carlito,
// Caladea), Google Docs' fonts and the ones an administrator added. A web
// page window gives them to its app as the fonts installed on "this
// computer" (`web-bridge.ts`); their bytes come from the browser's cache,
// kept under each font's version, so a changed file is fetched again.

import type { ApiClient } from "./api";

/** A font, as `/api/fonts` lists it. */
export interface AppFont {
  file: string;
  family: string;
  style: string;
  fullName: string;
  postscriptName: string;
  size: number;
  version: string;
}

export interface AppFonts {
  fonts: AppFont[];
  /** RAST is fetching fonts of its set now: more come. */
  getting: boolean;
}

/** The browser cache that keeps the fonts' bytes. */
export const FONT_CACHE = "rast-fonts";
/** How long a listing answers for (windows that start together ask once). */
const LIST_FOR_MS = 30_000;

let listed: { at: number; fonts: Promise<AppFonts> } | null = null;
let pruned = false;

/** A font's address, with its version (the browser keeps it for good). */
export function fontUrl(font: Pick<AppFont, "file" | "version">): string {
  return `/api/fonts/file/${encodeURIComponent(font.file)}?v=${encodeURIComponent(font.version)}`;
}

function readFonts(value: unknown): AppFonts {
  const record = (value ?? {}) as { fonts?: unknown; getting?: unknown };
  const fonts = Array.isArray(record.fonts) ? record.fonts : [];
  const text = (v: unknown) => (typeof v === "string" ? v : "");
  return {
    getting: record.getting === true,
    fonts: fonts
      .map((item) => (item ?? {}) as Record<string, unknown>)
      .filter((item) => text(item.file) && text(item.version))
      .map((item) => ({
        file: text(item.file),
        family: text(item.family),
        style: text(item.style),
        fullName: text(item.fullName),
        postscriptName: text(item.postscriptName),
        size: typeof item.size === "number" ? item.size : 0,
        version: text(item.version),
      })),
  };
}

/** The fonts the apps get (asked again after a while, or at once with `fresh`). */
export function appFonts(api: ApiClient, fresh = false): Promise<AppFonts> {
  const now = Date.now();
  if (!fresh && listed && now - listed.at < LIST_FOR_MS) return listed.fonts;
  const fonts = api.get<unknown>("/api/fonts").then(readFonts);
  listed = { at: now, fonts };
  // A failed look is not kept.
  fonts.catch(() => {
    if (listed?.fonts === fonts) listed = null;
  });
  return fonts;
}

/** A font's bytes, from the browser's cache (fetched and kept the first time). */
export async function fontBytes(api: ApiClient, file: string, signal?: AbortSignal): Promise<{ type: string; bytes: ArrayBuffer }> {
  const { fonts } = await appFonts(api);
  const font = fonts.find((item) => item.file === file);
  if (!font) throw new Error(`${file} is not one of the fonts`);
  const url = new URL(fontUrl(font), location.origin).href;
  const store = typeof caches === "undefined" ? null : await caches.open(FONT_CACHE).catch(() => null);
  if (store && !pruned) {
    // The fonts that left, or changed, go.
    pruned = true;
    const current = new Set(fonts.map((item) => new URL(fontUrl(item), location.origin).href));
    void store
      .keys()
      .then((requests) => Promise.all(requests.filter((r) => !current.has(r.url)).map((r) => store.delete(r))))
      .catch(() => undefined);
  }
  const kept = store ? await store.match(url).catch(() => undefined) : undefined;
  if (kept) return { type: kept.headers.get("content-type") ?? "", bytes: await kept.arrayBuffer() };
  const response = await fetch(url, { credentials: "same-origin", signal });
  if (!response.ok) throw new Error(`the server answered ${response.status} for ${file}`);
  if (store) await store.put(url, response.clone()).catch(() => undefined);
  return { type: response.headers.get("content-type") ?? "", bytes: await response.arrayBuffer() };
}
