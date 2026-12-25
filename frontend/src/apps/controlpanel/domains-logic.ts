// Words for Control Panel → Security → Domains: how far a domain's way
// stands and who may open it. No page here, so the tests can import it.

export type Who = "everyone" | "accounts" | "network";
export type Stop = "none" | "name" | "nameservers" | "record" | "rule" | "tunnel" | "server" | "certificate";

export interface ServerDomain {
  domain: string;
  label: string;
  port: number;
  who: Who;
  enabled: boolean;
  state: "waiting" | "insecure" | "live";
  detail: string;
  dns: { zone: string | null; cloudflare: boolean; stop: Stop };
  record: { kind: string; name: string; value: string } | null;
  /** null: unknown without the root helper. */
  running: boolean | null;
  checkedAt: number | null;
}

export interface DomainsView {
  domains: ServerDomain[];
  others: Array<{ domain: string; kind: "rast" | "app" | "tunnel"; to: string; state: string | null }>;
  programs: Array<{ port: number; name: string; local: boolean }>;
  tunnel: { id: string; connected: boolean; passes: boolean; dashboard: boolean; others: string } | null;
  ways: { tunnel: string | null; address: string | null; hostname: string | null };
  listening: boolean;
  cloudflare: boolean;
  rast: string | null;
  made?: boolean;
}

export const WHO: Array<{ value: Who; label: string; hint: string }> = [
  { value: "accounts", label: "People with a RAST account", hint: "They sign in to RAST first. Best for programs without a sign-in of their own." },
  { value: "network", label: "My network and Tailscale", hint: "Devices at home and on Tailscale; everybody else is turned away." },
  { value: "everyone", label: "Everyone", hint: "Anybody on the internet, for example a website." },
];

export const whoWords = (who: Who): string => WHO.find((entry) => entry.value === who)?.label ?? who;

/** A row's status: its words and its color. */
export function domainStatus(one: Pick<ServerDomain, "enabled" | "state" | "running" | "checkedAt" | "dns">): { tone: "ok" | "warn" | "error" | "off"; text: string } {
  if (!one.enabled) return { tone: "off", text: "Off" };
  if (one.state === "live") return one.running === false ? { tone: "warn", text: "Program stopped" } : { tone: "ok", text: "Open" };
  if (one.checkedAt === null) return { tone: "off", text: "Checking…" };
  if (one.state === "insecure") return { tone: "warn", text: "Waits for HTTPS" };
  switch (one.dns.stop) {
    case "name":
    case "nameservers":
    case "record":
      return { tone: "warn", text: "Waits for DNS" };
    case "certificate":
      return { tone: "warn", text: "Waits for HTTPS" };
    default:
      return { tone: "error", text: "Needs a look" };
  }
}

export interface Step {
  label: string;
  state: "done" | "stop" | "later";
}

/** The way from a browser to the program, and where it stops. */
export function domainSteps(one: Pick<ServerDomain, "state" | "running" | "label" | "dns" | "checkedAt">, tunnel: boolean): Step[] {
  const at: Record<Stop, number> = { none: 4, name: 0, nameservers: 0, record: 0, rule: 1, tunnel: 1, server: 1, certificate: 2 };
  const live = one.state === "live";
  const stop = live ? (one.running === false ? 3 : 4) : Math.min(at[one.dns.stop] ?? 0, one.dns.stop === "none" ? 0 : 3);
  const labels = ["DNS leads here", tunnel ? "Cloudflare Tunnel hands it to RAST" : "This server hands it to RAST", "HTTPS certificate", `${one.label} answers`];
  return labels.map((label, index) => ({ label, state: one.checkedAt === null ? "later" : index < stop ? "done" : index === stop ? "stop" : "later" }));
}

/** What was typed as a domain: an address from the browser works too. */
export function typedDomain(text: string): string {
  return text
    .trim()
    .toLowerCase()
    .replace(/^[a-z]+:\/\//, "")
    .replace(/[/?#].*$/, "")
    .replace(/:\d+$/, "")
    .replace(/\.+$/, "");
}

/** The known domain a name is under, the longest first. */
export function zoneOf(name: string, zones: string[]): string | null {
  return [...zones].sort((a, b) => b.length - a.length).find((zone) => name === zone || name.endsWith(`.${zone}`)) ?? null;
}
