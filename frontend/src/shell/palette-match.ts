// What the command palette lists for a query, best first. Free of the DOM,
// so the tests can check it.

export interface PaletteEntry {
  group: string;
  title: string;
  subtitle?: string;
  keywords?: string;
}

/** Letters of `query` in `text`, in order, each at the start of a word or right after the last one found. */
function initials(text: string, query: string): boolean {
  let at = 0;
  let next = 0;
  while (at < query.length) {
    if (next > 0 && text[next] === query[at]) {
      next += 1;
      at += 1;
      continue;
    }
    let found = -1;
    for (let i = next; i < text.length; i += 1) {
      if (text[i] === query[at] && (i === 0 || !/[a-z0-9]/.test(text[i - 1] ?? ""))) {
        found = i;
        break;
      }
    }
    if (found < 0) return false;
    next = found + 1;
    at += 1;
  }
  return true;
}

/** How well an entry matches, 0 when it does not. */
export function matchScore(entry: PaletteEntry, query: string): number {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const title = entry.title.toLowerCase();
  if (title === q) return 100;
  if (title.startsWith(q)) return 80;
  if (title.split(/[^a-z0-9]+/).some((word) => word.startsWith(q))) return 70;
  if (title.includes(q)) return 60;
  const words = q.split(/\s+/);
  const all = `${title} ${entry.subtitle ?? ""} ${entry.keywords ?? ""}`.toLowerCase();
  if (words.every((word) => title.includes(word))) return 50;
  if (words.every((word) => all.includes(word))) return 40;
  // "rm" for Resource Monitor, "ctrlpan" for Control Panel.
  return initials(title, q.replace(/\s+/g, "")) ? 20 : 0;
}

/**
 * The entries that match, each group in one piece: the group with the best
 * match first, and the best of each group first. What only fits loosely is
 * left out when something fits well.
 */
export function rankEntries<T extends PaletteEntry>(entries: readonly T[], query: string, limit: number): T[] {
  const scored = entries.map((entry, order) => ({ entry, order, score: matchScore(entry, query) })).filter((one) => one.score > 0);
  const best = Math.max(0, ...scored.map((one) => one.score));
  const kept = scored.filter((one) => best < 40 || one.score >= 40);
  const groups = new Map<string, number>();
  for (const { entry, score } of kept) groups.set(entry.group, Math.max(groups.get(entry.group) ?? 0, score));
  const order = [...groups.keys()];
  return kept
    .sort(
      (a, b) =>
        (groups.get(b.entry.group) ?? 0) - (groups.get(a.entry.group) ?? 0) ||
        order.indexOf(a.entry.group) - order.indexOf(b.entry.group) ||
        b.score - a.score ||
        a.order - b.order,
    )
    .slice(0, limit)
    .map((one) => one.entry);
}
