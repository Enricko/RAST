// What Control Panel → Overload protection says about a program, from what
// the server answers (GET /api/overload). No page here, so the tests can
// import it.

import { formatAge, formatBytes, formatCount, formatSpeed } from "../../core/format";

export type Kind = "memory" | "disk" | "processor" | "processes";
export type Way = "ceiling" | "paused" | "yields" | "slowed" | "counted";

export interface Program {
  sort: "service" | "container" | "webapp" | "account";
  name: string;
}

/** A program that is limited now. */
export interface Held {
  id: number;
  /** The service, container or account it runs in. */
  label: string;
  /** The program itself: "node in Terminal". */
  who: string;
  kind: Kind;
  way: Way;
  since: number;
  used: number;
  limit: number;
  processes: number;
  ending: boolean;
}

/** A program with what can be done about it. */
export interface Limited extends Held {
  program: Program;
  canEnd: boolean;
  canRestart: boolean;
}

export type What = "eased" | "gone" | "killed" | "freed" | "ended";

/** Something that is over, or a server that was full with nobody to blame. */
export interface Episode extends Partial<Held> {
  at: number;
  total: number;
  kind: Kind;
  crowded?: true;
  biggest?: Array<[string, number]>;
  over: { at: number; what: What; by?: string } | null;
}

export interface OverloadView {
  enabled: boolean;
  status: "on" | "off" | "starting" | "helper" | "unsupported" | "trouble";
  detail: string;
  pressure: boolean;
  holds: Limited[];
  recent: Episode[];
  never: Array<{ program: Program; label: string }>;
  free: Array<{ program: Program; label: string; until: number }>;
}

const WORDS: Record<Way, string> = {
  paused: "Paused",
  ceiling: "Limited",
  slowed: "Slowed down",
  yields: "Lets others go first",
  counted: "Limited",
};

/** One or a few words on how it is held. */
export function heldWord(held: Pick<Held, "way" | "ending">): string {
  return held.ending ? "Ending" : WORDS[held.way];
}

/** What it uses: "24.3 GiB of memory". */
export function usage(held: Pick<Held, "kind" | "used" | "processes">): string {
  switch (held.kind) {
    case "memory":
      return `${formatBytes(held.used)} of memory`;
    case "disk":
      return `${formatSpeed(held.used)} on the disk`;
    case "processor":
      return `${Math.round(held.used / 100)}% of the processor`;
    case "processes":
      return `${formatCount(Math.max(held.used, held.processes))} processes`;
  }
}

/** The line under its name. */
export function heldFacts(held: Held): string {
  const more = held.kind === "memory" && held.way === "ceiling" ? ", and gets no more" : "";
  const next = held.kind === "memory" && held.way === "paused" && !held.ending ? " · goes on when there is room" : "";
  return `${usage(held)}${more} · ${formatAge(held.since)}${next}`;
}

function minutes(ms: number): string {
  const count = Math.round(ms / 60_000);
  if (count < 1) return "less than a minute";
  if (count < 120) return count === 1 ? "a minute" : `${count} minutes`;
  return `${Math.round(count / 60)} hours`;
}

const ENDS: Record<What, string> = {
  eased: "over",
  gone: "it ended",
  killed: "ended at its limit",
  freed: "let go on",
  ended: "ended",
};

/** What happened, and how it ended: "Paused at 24.3 GiB of memory · ended by admin after 7 minutes". */
export function episodeFacts(episode: Episode): string {
  if (episode.crowded) {
    const biggest = (episode.biggest ?? []).map(([label, bytes]) => `${label} ${formatBytes(bytes)}`).join(", ");
    return biggest ? `Several programs shared it: ${biggest}` : "Several programs shared it";
  }
  const how = WORDS[episode.way ?? "ceiling"];
  const at = usage({ kind: episode.kind, used: episode.used ?? 0, processes: episode.processes ?? 0 });
  const { over } = episode;
  if (!over) return `${how} at ${at}`;
  const by = over.by && (over.what === "ended" || over.what === "freed" || over.what === "gone") ? ` by ${over.by}` : "";
  const end = by && over.what === "gone" ? `restarted${by}` : `${ENDS[over.what]}${by}`;
  return `${how} at ${at} · ${end} after ${minutes(over.at - episode.at)}`;
}

export function episodeTitle(episode: Episode): string {
  return episode.crowded ? "The memory was full" : (episode.who ?? "A program");
}

/** The sentence under the switch. */
export function statusLine(view: Pick<OverloadView, "status" | "detail" | "pressure">): string {
  switch (view.status) {
    case "on":
      return view.pressure
        ? "On. A program that takes so much memory, disk or processor that others would stop is limited, and only that one."
        : "On for memory, processor and processes. This server's kernel keeps no record of waiting programs (PSI), which the disk needs.";
    case "off":
      return "Off. One program can take the whole server.";
    case "starting":
      return "Starting…";
    case "helper":
      return "It starts as soon as the root helper is on.";
    default:
      return view.detail;
  }
}
