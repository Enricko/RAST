// What the Security overview says. No page here, so the tests can import it.

export interface Check {
  id: string;
  status: "danger" | "warn" | "info" | "ok";
  title: string;
  detail: string;
  fix: { label: string; tab: string | null; section: string | null; app: string | null; install: string | null; jobId: string | null } | null;
}

/** The sentence over the list. */
export function verdict(checks: Array<Pick<Check, "status">>): { tone: "error" | "warn" | "ok"; text: string } {
  const danger = checks.filter((check) => check.status === "danger").length;
  const warn = checks.filter((check) => check.status === "warn").length;
  const things = (n: number): string => (n === 1 ? "1 thing" : `${n} things`);
  if (danger) return { tone: "error", text: `${things(danger + warn)} to fix, ${danger === 1 ? "one of them" : `${danger} of them`} soon` };
  if (warn) return { tone: "warn", text: `${things(warn)} to fix` };
  return { tone: "ok", text: "This server looks safe" };
}
