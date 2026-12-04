// The Browser's address bar and keyboard: pure helpers (tested in
// tests/browser.test.ts).

export type SearchEngine = "google" | "duckduckgo" | "bing" | "brave";

export const SEARCH_ENGINES: Array<{ id: SearchEngine; label: string; url: string }> = [
  { id: "google", label: "Google", url: "https://www.google.com/search?q=" },
  { id: "duckduckgo", label: "DuckDuckGo", url: "https://duckduckgo.com/?q=" },
  { id: "bing", label: "Bing", url: "https://www.bing.com/search?q=" },
  { id: "brave", label: "Brave Search", url: "https://search.brave.com/search?q=" },
];

export function searchEngine(id: string | null | undefined): (typeof SEARCH_ENGINES)[number] {
  return SEARCH_ENGINES.find((engine) => engine.id === id) ?? SEARCH_ENGINES[0]!;
}

/**
 * What the address bar opens for what was typed: the address itself
 * (`https://` added when it has none), or a search with `engine`.
 */
export function addressFor(typed: string, engine: SearchEngine): string | null {
  const text = typed.trim();
  if (!text) return null;
  if (/^https?:\/\//i.test(text)) return text;
  if (/^about:blank$/i.test(text)) return "about:blank";
  const looksLikeHost =
    !/\s/.test(text) &&
    (/^[a-z0-9-]+(\.[a-z0-9-]+)*\.[a-z]{2,}(:\d{1,5})?([/?#].*)?$/i.test(text) ||
      /^\d{1,3}(\.\d{1,3}){3}(:\d{1,5})?([/?#].*)?$/.test(text) ||
      /^localhost(:\d{1,5})?([/?#].*)?$/i.test(text));
  if (looksLikeHost) return `https://${text}`;
  return `${searchEngine(engine).url}${encodeURIComponent(text)}`;
}

/** The address shown for a page: nothing for an empty tab. */
export function shownAddress(url: string): string {
  return url === "about:blank" || url === "" ? "" : url;
}

/** A tab's label: its title, else its site, else "New tab". */
export function tabLabel(tab: { title: string; url: string }): string {
  const title = tab.title.trim();
  if (title && title !== tab.url && title !== "about:blank") return title;
  if (!tab.url || tab.url === "about:blank") return "New tab";
  try {
    return new URL(tab.url).host || tab.url;
  } catch {
    return tab.url;
  }
}

/** DevTools modifiers: Alt 1, Ctrl 2, Meta 4, Shift 8 (Cmd counts as Ctrl on a Mac). */
export function modifiers(
  event: { altKey: boolean; ctrlKey: boolean; metaKey: boolean; shiftKey: boolean },
  mac: boolean,
): number {
  let bits = 0;
  if (event.altKey) bits |= 1;
  if (event.ctrlKey || (mac && event.metaKey)) bits |= 2;
  if (event.metaKey && !mac) bits |= 4;
  if (event.shiftKey) bits |= 8;
  return bits;
}

/** The text a key types, if any (Enter types a return; shortcuts type nothing). */
export function keyText(
  event: { key: string; altKey: boolean; ctrlKey: boolean; metaKey: boolean },
  mac: boolean,
): string | undefined {
  if (event.key === "Enter") return "\r";
  if ([...event.key].length !== 1) return undefined;
  const shortcut = (mac ? event.metaKey : event.ctrlKey && !event.altKey) || (!mac && event.metaKey);
  return shortcut ? undefined : event.key;
}

/** Wheel distance in pixels. */
export function wheelPixels(delta: number, mode: number, page: number): number {
  if (mode === 1) return delta * 40;
  if (mode === 2) return delta * page;
  return delta;
}
