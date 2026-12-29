// Which words a text has: for each page that typed in it, the number of its
// last ones there. A page counts what it says, and the server takes that in
// order, so the number stands for all before it as well. By this, pages that
// come back with texts of different age, when nobody was there or RAST
// started again meanwhile, can tell what each has that the other lacks.

/** Pages and the number of their last words in the text, those that typed last at the end. */
export type Seen = ReadonlyArray<readonly [page: string, n: number]>;

/** Words that came with a file nobody told of here, by the file's time: of whom they are is not known. */
export const FILE = "p-file";

/** Pages kept (`MAX_SEEN` in src/together/mod.rs). Each time a page loads, it is another one. */
const MAX_PAGES = 48;

export const lastOf = (seen: Seen, page: string): number => seen.find(([one]) => one === page)?.[1] ?? 0;

function both(a: Seen, b: Seen): Seen {
  let all = a;
  for (const [page, n] of b) all = [...all.filter(([one]) => one !== page), [page, Math.max(n, lastOf(all, page))]];
  return all;
}

/** All of both (`b` may name a page more than once), as many as are kept. */
export const union = (a: Seen, b: Seen): Seen => both(a, b).slice(-MAX_PAGES);

/**
 * All that a text has which says `has`, for a page that knows `mine`. It is a
 * change of a file that had `file`. And a list that is full leaves out those
 * who typed before all that are in it: their words are there as well.
 */
export function allOf(has: Seen, file: Seen, mine: Seen): Seen {
  const first = has.length < MAX_PAGES ? 0 : mine.findIndex(([page]) => lastOf(has, page) > 0);
  return both(both(mine.slice(0, Math.max(first, 0)), file), has);
}

/** Of each page the first and the last of its words in `seen`, which may name it more often. */
export function ends(seen: Seen): Seen {
  const pages = new Map<string, number[]>();
  for (const [page, n] of seen) {
    const known = pages.get(page) ?? [];
    // (Who typed last comes last.)
    pages.delete(page);
    pages.set(page, [Math.min(n, ...known), Math.max(n, ...known)]);
  }
  return [...pages].flatMap(([page, numbers]) => [...new Set(numbers)].map((n) => [page, n] as const));
}

/** What `some` has that `all` lacks. */
export const missing = (some: Seen, all: Seen): Seen => some.filter(([page, n]) => lastOf(all, page) < n);

/** Whether `all` has everything of `some`. */
export const covers = (all: Seen, some: Seen): boolean => missing(some, all).length === 0;
