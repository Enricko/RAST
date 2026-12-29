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

/** All of both (`b` may name a page more than once). */
export function union(a: Seen, b: Seen): Seen {
  let all = a;
  for (const [page, n] of b) all = [...all.filter(([one]) => one !== page), [page, Math.max(n, lastOf(all, page))]];
  return all.slice(-MAX_PAGES);
}

/** What `some` has that `all` lacks. */
export const missing = (some: Seen, all: Seen): Seen => some.filter(([page, n]) => lastOf(all, page) < n);

/** Whether `all` has everything of `some`. */
export const covers = (all: Seen, some: Seen): boolean => missing(some, all).length === 0;
