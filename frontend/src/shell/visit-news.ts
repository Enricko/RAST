// The little of visits every page needs (shell/visit.ts loads when one begins).

/** The channel on which this browser's tabs hear of a visit. */
export const VISITS = "rast.visit";
/** Kept while this browser is on somebody else's desktop: whose. */
export const VISIT_FLAG = "rast.visit.at";

export function onVisit(): boolean {
  try {
    return localStorage.getItem(VISIT_FLAG) !== null;
  } catch {
    return false;
  }
}

/** Tells this tab when another one enters somebody's desktop (its name), or is back (`null`). */
export function hearVisits(heard: (at: string | null) => void): void {
  if (typeof BroadcastChannel !== "function") return;
  new BroadcastChannel(VISITS).addEventListener("message", ({ data }: MessageEvent<{ at?: unknown }>) => {
    heard(typeof data?.at === "string" ? data.at : null);
  });
}
