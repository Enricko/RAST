// Background jobs a window in this tab tells the outcome of itself: the
// desktop's own notice and the bell's popup stay quiet about them here.

/** A quick job ends before its window knows its id: ask after this long. */
export const ANNOUNCE_GRACE_MS = 650;

const KEPT = 200;
const announced = new Set<string>();

/** This window says how the job ends. */
export function announceJob(jobId: string): void {
  announced.add(jobId);
  for (const oldest of announced) {
    if (announced.size <= KEPT) break;
    announced.delete(oldest);
  }
}

/** The window closed before the job ended: the desktop tells it after all. */
export function forgetJob(jobId: string): void {
  announced.delete(jobId);
}

export function isAnnounced(jobId: string | null | undefined): boolean {
  return typeof jobId === "string" && announced.has(jobId);
}
