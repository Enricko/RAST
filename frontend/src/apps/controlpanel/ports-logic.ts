// Words and choices for Control Panel → Security → Ports: who reaches a
// port, the services people open, and how the list is grouped. No page here,
// so the tests can import it.

/** Who may use a port; `everyone` includes the other two. */
export interface Access {
  network: boolean;
  tailscale: boolean;
  everyone: boolean;
}

export interface Net {
  lan: Array<{ interface: string; network: string }>;
  tailscale: string | null;
  uplinks: string[];
  /** The server has an internet address of its own. */
  public: boolean;
}

export interface PortView {
  proto: string;
  port: number;
  name: string;
  program: string | null;
  container: string | null;
  listening: boolean;
  local: boolean;
  passing: boolean;
  docker: boolean;
  access: Access;
  allowed: Access;
  onlyTailscale: boolean;
  others: Array<{ from: string; comment: string | null }>;
  ruled: boolean;
  care: "ssh" | "rast" | "web" | null;
  fixed: string | null;
}

export interface PortsReport {
  checkedAt: number;
  helper: boolean;
  helperError?: string;
  firewall: "ufw" | "ufwOff" | "other" | "none";
  guard: boolean;
  net: Net;
  ports: PortView[];
  pending: Pending | null;
  /** ufw's install job, while it runs. */
  installing: string | null;
}

export interface Pending {
  secondsLeft: number;
  changes: string[];
}

export const NOBODY: Access = { network: false, tailscale: false, everyone: false };

/** `everyone` means the other two as well. */
export function normal(access: Access): Access {
  return { network: access.network || access.everyone, tailscale: access.tailscale || access.everyone, everyone: access.everyone };
}

export function sameAccess(a: Access, b: Access, net: Net): boolean {
  const [x, y] = [normal(a), normal(b)];
  return x.everyone === y.everyone && (!net.lan.length || x.network === y.network) && (!net.tailscale || x.tailscale === y.tailscale);
}

/** "My network + Tailscale": who gets in, for a row. */
export function whoLabel(access: Access, others = 0): string {
  if (access.everyone) return "Everyone";
  const parts = [access.network ? "My network" : "", access.tailscale ? "Tailscale" : ""].filter(Boolean);
  if (parts.length) return parts.join(" + ");
  return others ? "Certain addresses" : "Only this server";
}

/** The same inside a sentence. */
export function whoSentence(access: Access): string {
  if (access.everyone) return "everyone";
  if (access.network && access.tailscale) return "your network and Tailscale";
  if (access.network) return "your network";
  if (access.tailscale) return "Tailscale";
  return "nobody but this server";
}

export const reachable = (port: PortView): boolean =>
  port.access.everyone || port.access.network || port.access.tailscale || port.others.length > 0;

export type GroupId = "open" | "closed" | "idle" | "local";

/** The list's groups, in order. Passing ports of outgoing traffic drop out. */
export function groupPorts(ports: PortView[]): Record<GroupId, PortView[]> {
  const groups: Record<GroupId, PortView[]> = { open: [], closed: [], idle: [], local: [] };
  for (const port of ports) {
    if (port.passing) continue;
    if (port.local) groups.local.push(port);
    else if (!port.listening) groups.idle.push(port);
    else if (reachable(port)) groups.open.push(port);
    else groups.closed.push(port);
  }
  return groups;
}

export interface Service {
  id: string;
  name: string;
  port: number;
  proto: "tcp" | "udp";
}

/** What people open by name. */
export const SERVICES: Service[] = [
  { id: "ssh", name: "SSH", port: 22, proto: "tcp" },
  { id: "http", name: "Web", port: 80, proto: "tcp" },
  { id: "https", name: "Web (HTTPS)", port: 443, proto: "tcp" },
  { id: "minecraft", name: "Minecraft", port: 25565, proto: "tcp" },
  { id: "bedrock", name: "Minecraft Bedrock", port: 19132, proto: "udp" },
  { id: "homeassistant", name: "Home Assistant", port: 8123, proto: "tcp" },
  { id: "jellyfin", name: "Jellyfin", port: 8096, proto: "tcp" },
  { id: "plex", name: "Plex", port: 32400, proto: "tcp" },
  { id: "samba", name: "Windows file sharing", port: 445, proto: "tcp" },
  { id: "wireguard", name: "WireGuard", port: 51820, proto: "udp" },
  { id: "mysql", name: "MySQL", port: 3306, proto: "tcp" },
  { id: "postgres", name: "PostgreSQL", port: 5432, proto: "tcp" },
  { id: "rdp", name: "Remote Desktop", port: 3389, proto: "tcp" },
];

/** A port number as typed, or null. */
export function portNumber(text: string): number | null {
  const value = text.trim();
  if (!/^\d{1,5}$/.test(value)) return null;
  const port = Number(value);
  return port >= 1 && port <= 65535 ? port : null;
}

/** What "Everyone" means on this server. */
export function everyoneHint(net: Net, port: number | null): string {
  const number = port ? `port ${port}` : "the port";
  return net.public
    ? "Everyone on the internet."
    : `Every device that can reach this server. Visitors from the internet stop at your router: for them, use a domain, or let the router pass ${number} on to this server.`;
}

/** The networks "My network" stands for. */
export function networkHint(net: Net): string {
  const names = net.lan.map((lan) => lan.network).filter((name) => !name.includes(":"));
  return (names.length ? names : net.lan.map((lan) => lan.network)).join(", ");
}

/** Changes that deserve a second question, or null. */
export function secondQuestion(options: { care: PortView["care"]; name: string; before: Access; after: Access; you: boolean }): string | null {
  const [before, after] = [normal(options.before), normal(options.after)];
  const loses = (before.everyone && !after.everyone) || (before.network && !after.network) || (before.tailscale && !after.tailscale);
  if (!loses) return null;
  if (options.care === "ssh") {
    return `SSH is the way back in when RAST does not answer. After this change it is open to ${whoSentence(after)}. Is that still enough for you?`;
  }
  if (options.you || options.care === "rast") {
    return `You may be using this port right now. After this change ${options.name} is open to ${whoSentence(after)}. A domain or tunnel on this server keeps working.`;
  }
  return null;
}
