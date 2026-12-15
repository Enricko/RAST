export type AppStatus = "new" | "deploying" | "running" | "stopped" | "down" | "failed";

/** Where a deploy is, or where it stopped; empty for older deployments. */
export type Stage = "" | "copy" | "database" | "build" | "test" | "start" | "check" | "staged" | "promote" | "before" | "watch" | "live";

export interface Release {
  number: number;
  /** `staged`: passed its checks, waits for Promote. */
  state: "building" | "ready" | "staged" | "failed";
  stage: Stage;
  kind: string;
  mode: "static" | "server";
  command: string;
  publicDir: string;
  error: string | null;
  /** Its files are kept: it can be live again. */
  files: boolean;
  createdBy: string;
  createdAt: number;
  finishedAt: number | null;
  /** The commit it was made from, for apps from Git. */
  commit: string;
}

export interface DomainRecord {
  kind: "CNAME" | "A" | "AAAA";
  name: string;
  value: string;
}

/** The first thing that keeps a domain from its app; `none`: nothing, or it
 * was not checked yet. */
export type DomainStop = "none" | "name" | "nameservers" | "record" | "rule" | "tunnel" | "server" | "certificate";

export interface WebDomain {
  domain: string;
  /** `insecure`: leads here, its HTTPS certificate is missing. */
  state: "waiting" | "insecure" | "live";
  /** What the last check found, in a sentence. */
  detail: string;
  dns: {
    zone: string | null;
    nameservers: string[];
    cloudflare: boolean;
    cname: string | null;
    addresses: string[];
    /** Where a rule of the tunnel's own sends this name, instead of to RAST. */
    rule: string | null;
    stop: DomainStop;
  };
  record: DomainRecord | null;
  createdAt: number;
  checkedAt: number | null;
}

/** The Cloudflare Tunnel RAST finds on this server. */
export interface Tunnel {
  id: string;
  connected: boolean;
  /** Where it hands names that have no rule of their own, and whether that
   * is RAST. */
  others: string;
  passes: boolean;
  /** Its rules are kept at Cloudflare, not in a file on this server. */
  dashboard: boolean;
}

/** How domains reach this server, for every app. */
export interface DomainSetup {
  /** Where a domain has to lead: what was chosen, else the tunnel RAST found. */
  target: { kind: "tunnel" | "hostname" | "address"; value: string } | null;
  chosen: boolean;
  tunnel: Tunnel | null;
  listen: string | null;
  listening: boolean;
  /** Every app also answers at `<name>.<baseDomain>`. */
  baseDomain: string | null;
  /** The same, checked as a domain is; its record is for every name under it. */
  base: WebDomain | null;
  /** RAST has a Cloudflare API token to make DNS records with. */
  cloudflare: boolean;
}

/** Domains that need a record alone, and names there that are free for an app
 * (`GET /api/studio/domains/names`). */
export interface DomainNames {
  zones: string[];
  names: string[];
}

export interface ProjectView {
  id: string;
  ownerId: number;
  name: string;
  slug: string;
  folder: string;
  mode: "auto" | "static" | "server";
  buildCommand: string;
  command: string;
  publicDir: string;
  /** Run after the build; empty: no tests. */
  testCommand: string;
  /** Empty: any answer at / means the app works. */
  healthPath: string;
  /** Run in the new release before it goes live; empty: rast.toml's. */
  beforeLive: string;
  /** Paths kept in /data between deploys, one per line; empty: rast.toml's, else the framework's. */
  persist: string;
  /** Empty: the app comes from its folder. */
  gitUrl: string;
  gitBranch: string;
  /** The app package (its app id) that hands over the repository's files on
   * each deploy; empty: RAST fetches them itself. */
  filesFrom: string;
  /** Its name, while it is installed. */
  filesFromName: string | null;
  /** On a preview: the app it previews, and the app package that made it. */
  previewOf: string;
  madeBy: string;
  madeByName: string | null;
  /** The app package (its app id) that runs the app through the app engine; empty: Web Apps does. */
  runBy: string;
  /** Its name, while it is installed. */
  runByName: string | null;
  /** The folder is a Server folder. */
  onServer: boolean;
  /** `manual`: a deployment that passes its checks waits for Promote. */
  promote: "auto" | "manual";
  /** The deployment that waits for Promote. */
  staged: Release | null;
  /** Where to look at it. */
  stagingUrl: string | null;
  /** Its name under the base domain; `taken`: where a rule of the tunnel's
   * own sends that name instead. */
  base: { domain: string; state: WebDomain["state"]; taken: string | null } | null;
  /** The address of that name, once it opens the app. */
  baseUrl: string | null;
  /** Its next deployment gets a MySQL database. */
  mysql: boolean;
  /** On whose server: the owner's own, or the one the whole server uses. */
  mysqlServer: AppDatabase["server"];
  /** Its name; empty until RAST made one named after the app. */
  mysqlDatabase: string;
  /** The live deployment's database. */
  database: AppDatabase | null;
  /** The next deployment's. */
  nextDatabase: AppDatabase | null;
  /** The variable that has the live deployment show its errors to visitors. */
  showsErrors: string | null;
  /** Something was saved that the live deployment was not made with. */
  pending: boolean;
  visibility: "public" | "auth" | "private";
  deployed: boolean;
  deployedAt: number | null;
  liveRelease: number | null;
  stopped: boolean;
  packageId: string | null;
  createdAt: number;
  updatedAt: number;
  status: AppStatus;
  previewUrl: string;
  deployUrl: string;
  /** What a deploy would make of the folder; null for Server folders and repositories. */
  detected: Detected | null;
  folderError: string | null;
  latest: Release | null;
  live: Release | null;
  envNames: string[];
  domains: WebDomain[];
}

/** What a deploy would make of a folder. */
export interface Detected {
  kind: string;
  mode: "static" | "server";
  buildCommand: string;
  command: string;
  publicDir: string;
}

/** A folder that may become an app (`GET /api/studio/folder`). */
export interface FoundFolder {
  folder: string;
  /** null: a Server folder, which is looked at when it is deployed. */
  detected: Detected | null;
  /** It has pages, a build or a program RAST can start. */
  ready: boolean;
  projectFile: boolean;
  /** Why its rast.toml cannot be used. */
  problem: string | null;
  /** Its .env asks for MySQL: the database's name, empty when that is left open. */
  mysql: string | null;
  env: EnvFile[];
}

/** A `.env` file of a project: `.env`, `.env.example`, `.env.production`… */
export interface EnvFile {
  name: string;
  modifiedAt: number;
  text: string | null;
  /** Why there is no text. */
  problem: string | null;
}

/** An app's variables (`GET /api/studio/projects/<id>/env`). */
export interface EnvAnswer {
  /** Kept by RAST: they go before everything else. */
  env: Record<string, string>;
  /** What RAST gives the live deployment for its database. */
  given: Record<string, string>;
  /** The project's own files: from its folder, or for an app from Git as
   * deployment `release` got them. */
  files: {
    from: "folder" | "deployment" | "";
    release: number | null;
    items: EnvFile[];
    /** Why the folder cannot be read. */
    problem: string | null;
    /** The .env changed after the live deployment got its copy. */
    newer: boolean;
  };
}

/** An app's MySQL database: whose server it is on, and its name. */
export interface AppDatabase {
  server: "account" | "server";
  name: string;
  /** The app's MySQL user there, once there is one. */
  user?: string;
}

/** The MySQL servers an app's database can be on (`GET /api/studio/mysql`). */
export interface MysqlServers {
  account: { installed: boolean; version: string | null; databases: string[]; error: string | null };
  server: { installed: boolean; name: string | null; version: string | null; running: boolean; databases: string[]; error: string | null };
}

export type ViewportMode = "desktop" | "tablet" | "mobile";

/** Format the public deploy address for display/copying. */
export function fullDeployUrl(origin: string, deployPath: string): string {
  const cleanOrigin = origin.replace(/\/+$/, "");
  const cleanPath = deployPath.startsWith("/") ? deployPath : `/${deployPath}`;
  return `${cleanOrigin}${cleanPath}`;
}

/** The domain in what someone typed or pasted: an address works too, and
 * names in other scripts get their `xn--` form. */
export function domainFrom(raw: string): string {
  const text = raw.trim();
  if (!text) return "";
  try {
    return new URL(/^[a-z][a-z0-9+.-]*:\/\//i.test(text) ? text : `http://${text}`).hostname.replace(/\.$/, "");
  } catch {
    return text;
  }
}

/** Names are registered below these, as below `co.id` or `com.au`. */
const SECOND_LEVEL = ["ac", "biz", "co", "com", "desa", "edu", "go", "gov", "mil", "my", "ne", "net", "or", "org", "ponpes", "sch", "web"];

/** Whether a domain is one that is registered, with nothing in front of it. */
export function isBareDomain(domain: string): boolean {
  const labels = domain.split(".");
  if (labels.some((label) => !label)) return false;
  return labels.length === 2 || (labels.length === 3 && labels[2]!.length === 2 && SECOND_LEVEL.includes(labels[1]!));
}

const DNS_PROVIDERS: ReadonlyArray<readonly [RegExp, string]> = [
  [/\.ns\.cloudflare\.com$/, "Cloudflare"],
  [/\.domaincontrol\.com$/, "GoDaddy"],
  [/\.(dns-parking|hostinger)\.com$/, "Hostinger"],
  [/\.registrar-servers\.com$/, "Namecheap"],
  [/\.rumahweb\./, "Rumahweb"],
  [/\.niagahoster\./, "Niagahoster"],
  [/\.domainesia\./, "DomaiNesia"],
  [/\.idwebhost\./, "IDwebhost"],
  [/\.awsdns-\d+\./, "Amazon Route 53"],
  [/\.googledomains\.com$/, "Google Domains"],
  [/\.squarespacedns\.com$/, "Squarespace"],
  [/\.digitalocean\.com$/, "DigitalOcean"],
  [/\.vercel-dns\.com$/, "Vercel"],
  [/\.wixdns\.net$/, "Wix"],
  [/\.azure-dns\./, "Azure"],
  [/\.ui-dns\./, "IONOS"],
  [/\.gandi\.net$/, "Gandi"],
  [/\.(ovh\.net|anycast\.me)$/, "OVHcloud"],
  [/\.porkbun\.com$/, "Porkbun"],
];

/** Who answers for a domain's DNS, by the names of its nameservers; empty
 * when RAST does not know them. */
export function dnsProvider(nameservers: readonly string[]): string {
  for (const [pattern, name] of DNS_PROVIDERS) if (nameservers.some((server) => pattern.test(server.toLowerCase()))) return name;
  return "";
}

const WAITS_FOR: Record<DomainStop, string> = {
  none: "RAST looks where it leads",
  name: "Waits for its registration",
  nameservers: "Waits for its DNS to be at Cloudflare",
  record: "Waits for its DNS record",
  rule: "Waits for the tunnel",
  tunnel: "Waits for the tunnel",
  server: "Waits for this server",
  certificate: "Waits for HTTPS",
};

/** What a domain that is not live waits for, in a few words. */
export const waitsFor = (d: Pick<WebDomain, "dns">): string => WAITS_FOR[d.dns.stop];

/** A part of the way from a domain to its app; `todo`: it waits for someone. */
export interface WayStep {
  label: string;
  state: "done" | "todo" | "next";
}

/** The way from a domain to its app, and how far it is there. */
export function domainWay(d: WebDomain, setup: DomainSetup): WayStep[] {
  const tunnel = setup.target?.kind === "tunnel";
  const { stop } = d.dns;
  const parts: Array<[string, DomainStop[]]> = [
    ...(stop === "name" ? [["Domain registered", ["name"]] as [string, DomainStop[]]] : []),
    ...(tunnel ? [["DNS at Cloudflare", ["nameservers"]] as [string, DomainStop[]]] : []),
    ["DNS record", ["record"]],
    [tunnel ? "Tunnel to RAST" : "Web server to RAST", ["rule", "tunnel", "server"]],
    ["HTTPS", ["certificate"]],
  ];
  if (d.state === "live") return parts.map(([label]) => ({ label, state: "done" }));
  const now = parts.findIndex(([, stops]) => stops.includes(stop));
  return parts.map(([label], index) => ({ label, state: now < 0 || index > now ? "next" : index < now ? "done" : "todo" }));
}

/** What to do about the first thing in a domain's way. */
export interface DomainTodo {
  /** In order. */
  steps: string[];
  /** Good to know before or after that. */
  note: string;
  /** `record` is what is left to make. */
  record: boolean;
  /** Where in Cloudflare's dashboard. */
  cloudflare: "domains" | "records" | "tunnels" | null;
  /** To copy: what it is, and the text. */
  lines: Array<{ label: string; text: string }>;
}

/** Cloudflare's dashboard asks which account and zone these are for. */
export const CLOUDFLARE = {
  domains: "https://dash.cloudflare.com/?to=/:account/domains/overview",
  records: "https://dash.cloudflare.com/?to=/:account/:zone/dns/records",
  tunnels: "https://dash.cloudflare.com/?to=/:account/tunnels",
  /** A new token with the two permissions RAST needs filled in. */
  token: `https://dash.cloudflare.com/profile/api-tokens?permissionGroupKeys=${encodeURIComponent('[{"key":"zone","type":"read"},{"key":"dns","type":"edit"}]')}&accountId=*&zoneId=all&name=${encodeURIComponent("RAST web apps")}`,
} as const;

const RESTART = { label: "Restart the tunnel", text: "sudo systemctl restart cloudflared" };

/** Where RAST answers for the apps' domains. */
export const appsAddress = (setup: Pick<DomainSetup, "listen">): string => `http://${setup.listen ?? "127.0.0.1:8722"}`;

const nothing = (): DomainTodo => ({ steps: [], note: "", record: false, cloudflare: null, lines: [] });

/** What keeps the tunnel on this server from handing names to RAST; null:
 * nothing. */
export function tunnelTodo(setup: DomainSetup): DomainTodo | null {
  const { tunnel } = setup;
  if (setup.target?.kind !== "tunnel" || (tunnel && tunnel.id !== setup.target.value)) return null;
  const to = appsAddress(setup);
  if (!tunnel) {
    // Chosen by its ID, it may run on another machine.
    return setup.chosen ? null : { ...nothing(), steps: ["RAST does not see the tunnel run on this server now. Start it again; RAST notices by itself."], lines: [RESTART] };
  }
  if (!tunnel.connected) return { ...nothing(), steps: ["The tunnel is not connected to Cloudflare. Start it again; RAST notices by itself."], lines: [RESTART] };
  if (tunnel.passes) return null;
  if (tunnel.dashboard) return { ...nothing(), steps: ["In Cloudflare, open the tunnel's Routes and let the last one, for every other name, go to RAST."], cloudflare: "tunnels", lines: [{ label: "Service", text: to }] };
  return { ...nothing(), steps: ["Let the last rule of the tunnel (ingress in its config.yml) go to RAST, then restart it."], lines: [{ label: "Last rule", text: `- service: ${to}` }, RESTART] };
}

/** What to do about the first thing in a domain's way; with `base`, about the
 * record that gives every app a name under the domain. */
export function domainTodo(d: WebDomain, setup: DomainSetup, base = false): DomainTodo {
  const out = nothing();
  const tunnel = setup.target?.kind === "tunnel";
  const name = base ? `*.${d.domain}` : d.domain;
  const zone = d.dns.zone ?? d.domain;
  const at = dnsProvider(d.dns.nameservers);
  const to = appsAddress(setup);
  switch (d.dns.stop) {
    case "none":
      return out;
    case "name":
      out.steps.push("Look at the spelling. A domain registered just now can take an hour until DNS knows it.");
      break;
    case "nameservers":
      out.steps.push(
        `Add ${zone} to the Cloudflare account of the tunnel. The free plan is enough.`,
        `Where ${zone} is registered${at ? ` (its DNS is at ${at} now)` : ""}, put the two nameservers that Cloudflare shows in place of ${d.dns.nameservers.join(" and ") || "the ones there"}.`,
      );
      out.note = "The domain stays registered where it is. Before the change, see that Cloudflare copied its records, the ones for e-mail too, and turn DNSSEC off if it is on. It can take up to a day.";
      out.cloudflare = "domains";
      break;
    case "record": {
      const there = d.dns.cname !== null || d.dns.addresses.length > 0;
      const right = d.record !== null && d.dns.cname === d.record.value;
      if (tunnel && right) {
        out.steps.push("At Cloudflare, turn on the record's proxy (the orange cloud). When it is on already, the domain has to move to the Cloudflare account of the tunnel.");
      } else {
        out.record = d.record !== null;
        const where = tunnel ? "At Cloudflare" : at ? `At ${at}` : `Where ${zone} has its DNS`;
        out.steps.push(`${where}, ${there ? "change the record to this one" : "add this record"}${tunnel ? ", with its proxy on (the orange cloud)" : ""}.`);
        if (!tunnel && d.record?.kind === "CNAME" && d.record.name === "@") out.note = "Some providers take a CNAME only for names such as www. Choose ALIAS or ANAME there, or use www and forward the bare domain to it.";
      }
      if (tunnel) out.cloudflare = "records";
      break;
    }
    case "rule":
      out.steps.push(
        setup.tunnel?.dashboard
          ? `In Cloudflare, open the tunnel's Routes and delete the one for ${name}.`
          : `Take ${name} out of the tunnel's rules (ingress in its config.yml) and restart it.`,
      );
      out.note = `What is at ${d.dns.rule ?? "the other address"} keeps running, and is no longer at this name. Or choose another name for the app.`;
      if (setup.tunnel?.dashboard) out.cloudflare = "tunnels";
      else out.lines.push(RESTART);
      break;
    case "tunnel":
      // Nothing to do there: it was put right after the domain's last check.
      Object.assign(out, tunnelTodo(setup) ?? { steps: ["The tunnel hands names to RAST now. Check the domain again."] });
      break;
    case "server":
      if (!setup.listening) {
        out.steps.push(setup.listen ? `Another program uses ${setup.listen}. Choose another apps_bind in rast.toml and restart RAST.` : "Set apps_bind in rast.toml, such as 127.0.0.1:8722, and restart RAST.");
      } else {
        out.steps.push("Let the web server in front of RAST (Caddy, nginx) hand every name it does not know to RAST, with the Host header as it came.");
        out.lines.push({ label: "RAST answers at", text: to });
      }
      break;
    case "certificate":
      if (tunnel && levelsBelow(name, zone) > 1) {
        out.steps.push(base ? `Choose ${zone} itself, so that apps open at names such as shop.${zone}.` : `Use a name one level below ${zone}, such as ${oneLevel(name, zone)}.`);
        out.note = "Cloudflare sells certificates for deeper names (Advanced Certificate Manager).";
      } else if (tunnel) out.steps.push("Cloudflare makes it by itself, 15 minutes to a day after the domain is added.");
      else out.steps.push("Let the web server in front of RAST get a certificate for it. Caddy can do that by itself (on-demand TLS).");
      break;
  }
  if (d.dns.rule && d.dns.stop !== "rule") out.steps.push(`Take ${name} out of the tunnel's own rules too: it goes to ${d.dns.rule} there.`);
  return out;
}

/** How many levels a name is below its zone. */
function levelsBelow(name: string, zone: string): number {
  return name === zone ? 0 : name.slice(0, -zone.length - 1).split(".").length;
}

/** `a.shop.example.com` as a name one level below `example.com`. */
function oneLevel(name: string, zone: string): string {
  return `${name.slice(0, -zone.length - 1).split(".").join("-")}.${zone}`;
}

export const STATUS_LABEL: Record<AppStatus, string> = {
  new: "Ready to deploy",
  deploying: "Deploying…",
  running: "Live",
  stopped: "Stopped",
  down: "Down",
  failed: "Deploy failed",
};

/** How an app is, in a few words: what goes on now, else its state and what
 * waits for someone. */
export function statusLine(p: Pick<ProjectView, "status" | "latest" | "staged" | "pending">): string {
  if (p.status === "deploying" && p.latest) return releaseState(p.latest, false);
  if (p.status !== "running") return STATUS_LABEL[p.status];
  return p.staged ? "Live, one waits" : p.pending ? "Live, changes wait" : STATUS_LABEL.running;
}

const AT: Record<Stage, string> = {
  "": "",
  copy: "copying the project",
  database: "making the database",
  build: "the build",
  test: "the tests",
  start: "the start",
  check: "the check that it answers",
  staged: "",
  promote: "the promotion",
  before: "the command before it goes live",
  watch: "its first minutes live",
  live: "",
};

const NOW: Record<Stage, string> = {
  "": "Building…",
  copy: "Copying…",
  database: "Making the database…",
  build: "Building…",
  test: "Running the tests…",
  start: "Starting…",
  check: "Checking that it answers…",
  staged: "Building…",
  promote: "Promoting…",
  before: "Running the command before it goes live…",
  watch: "Building…",
  live: "Building…",
};

/** A deployment's state as its row says it. */
export function releaseState(r: Release, isLive: boolean): string {
  if (r.state === "building") return NOW[r.stage];
  if (r.state === "failed") return AT[r.stage] ? `Failed at ${AT[r.stage]}` : "Failed";
  if (isLive) return r.stage === "watch" ? "Live, watched for its first minutes" : "Live";
  if (r.state === "staged") {
    if (r.stage === "promote") return "Promoting…";
    if (r.stage === "before") return "Running the command before it goes live…";
    return r.files ? "Waits for Promote" : "Not promoted";
  }
  return "Earlier";
}

/** A commit's short name, as Git shows it. */
export function shortCommit(commit: string): string {
  return commit.slice(0, 7);
}

/** Whether a release can be made live in place of the one that is. */
export function canRollBack(release: Release, live: number | null): boolean {
  return release.state === "ready" && release.files && release.number !== live;
}

/** The variables in `.env` text: `KEY=value` lines, `export`, quotes, and
 * `#` comments. `bad` has the lines that are none of these. */
export function parseEnv(text: string): { env: Record<string, string>; bad: string[] } {
  const env: Record<string, string> = {};
  const bad: string[] = [];
  const lines = text.split(/\r?\n/);
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i]!.trim();
    if (!line || line.startsWith("#")) continue;
    const found = /^(?:export\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)$/.exec(line);
    if (!found) {
      bad.push(line);
      continue;
    }
    let value = found[2]!;
    const quote = value[0];
    if (quote === '"' || quote === "'") {
      let rest = value.slice(1);
      // A quoted value may go on over several lines (a private key).
      while (closingQuote(rest, quote) < 0 && i + 1 < lines.length) rest += `\n${lines[++i]!}`;
      const end = closingQuote(rest, quote);
      value = end < 0 ? rest : rest.slice(0, end);
      if (quote === '"') value = value.replace(/\\([nrt"\\$])/g, (_, c: string) => ({ n: "\n", r: "\r", t: "\t" })[c] ?? c);
    } else {
      value = value.replace(/\s+#.*$/, "").trim();
    }
    env[found[1]!] = value;
  }
  return { env, bad };
}

function closingQuote(text: string, quote: string): number {
  for (let i = 0; i < text.length; i++) {
    if (quote === '"' && text[i] === "\\") i++;
    else if (text[i] === quote) return i;
  }
  return -1;
}

/** Variables as `.env` text that `parseEnv` reads back the same. */
export function formatEnv(env: Record<string, string>): string {
  return Object.keys(env)
    .sort()
    .map((key) => {
      const value = env[key]!;
      if (/^[A-Za-z0-9_./:@%+,=?&~-]*$/.test(value)) return `${key}=${value}`;
      const escaped = value.replace(/[\\"]/g, "\\$&").replace(/\n/g, "\\n").replace(/\r/g, "\\r").replace(/\t/g, "\\t");
      return `${key}="${escaped}"`;
    })
    .join("\n");
}

// ------------------------------------------------------------ addresses

/** Where an app comes from, as a line of text. */
export function sourceText(p: Pick<ProjectView, "gitUrl" | "gitBranch" | "folder">): string {
  // Neither: an app package makes it, and sends its files.
  return p.gitUrl ? repositoryName(p.gitUrl) : p.folder || "Files from its app package";
}

/** A repository without `https://` and `.git`. */
export function repositoryName(url: string): string {
  return url.replace(/^https?:\/\//i, "").replace(/\.git$/i, "").replace(/\/+$/, "");
}

export interface Address {
  url: string;
  text: string;
  /** Its own domain, its name under the base domain, or RAST's own address. */
  kind: "domain" | "base" | "rast";
}

/** The addresses that open a deployed app, the one to show people first. An
 * app that is not for everyone opens at its RAST address only. */
export function addresses(p: Pick<ProjectView, "domains" | "baseUrl" | "visibility" | "deployUrl" | "slug" | "deployed">, origin: string): Address[] {
  if (!p.deployed) return [];
  const all: Address[] = [];
  if (p.visibility === "public") {
    for (const d of p.domains) if (d.state === "live") all.push({ url: `https://${d.domain}/`, text: d.domain, kind: "domain" });
    if (p.baseUrl) all.push({ url: p.baseUrl, text: p.baseUrl.replace(/^https?:\/\//, "").replace(/\/$/, ""), kind: "base" });
  }
  all.push({ url: fullDeployUrl(origin, p.deployUrl), text: `${new URL(origin).host}/app/${p.slug}`, kind: "rast" });
  return all;
}

/** A name as RAST would make an address of it (`/app/<this>`). */
export function slugFrom(name: string): string {
  let out = "";
  for (const ch of name.trim()) {
    if (/[a-z0-9]/i.test(ch)) out += ch.toLowerCase();
    else if (/[-_ .]/.test(ch) && out && !out.endsWith("-")) out += "-";
  }
  return out.slice(0, 48).replace(/-+$/, "");
}

/** Why an address cannot be used; empty: it can. */
export function slugProblem(slug: string, taken: readonly string[]): string {
  const clean = slugFrom(slug);
  if (clean.length < 2) return "Write at least two letters or digits.";
  if (["api", "assets", "app", "apps", "healthz", "login", "setup", "static", "favicon", "manifest", "robots", "ws"].includes(clean)) return `RAST uses "${clean}" itself. Choose another one.`;
  if (taken.includes(clean)) return `Another app is at /app/${clean} already.`;
  return "";
}

/** `slug`, or the first of `slug-2`, `slug-3`… that no app has. */
export function freeSlug(slug: string, taken: readonly string[]): string {
  if (!slug || !taken.includes(slug)) return slug;
  let n = 2;
  while (taken.includes(`${slug}-${n}`)) n++;
  return `${slug}-${n}`;
}

/** A folder's or repository's last part as a name people read. */
export function nameFrom(path: string): string {
  const last = path.trim().replace(/\.git$/i, "").replace(/\/+$/, "").split(/[/:]/).pop() ?? "";
  return last.replace(/[-_]+/g, " ").trim();
}

// ------------------------------------------------------------ what is going on

/** How many apps there are, and how they are, in a few words. */
export function summary(projects: ReadonlyArray<Pick<ProjectView, "status">>): string {
  const count = (...of: AppStatus[]): number => projects.filter((p) => of.includes(p.status)).length;
  const wrong = count("failed", "down");
  const parts = [
    `${count("running")} live`,
    ...(count("deploying") ? [`${count("deploying")} being deployed`] : []),
    ...(wrong ? [`${wrong} ${wrong === 1 ? "needs" : "need"} a look`] : []),
  ];
  return `${projects.length} app${projects.length === 1 ? "" : "s"}: ${parts.join(", ")}.`;
}

export interface DeployStep {
  id: Stage;
  label: string;
  state: "done" | "now" | "failed" | "next";
}

const STEP: Partial<Record<Stage, string>> = {
  copy: "Copy",
  database: "Database",
  build: "Build",
  test: "Tests",
  start: "Start",
  check: "Check",
  staged: "Promote",
  before: "Last command",
  live: "Live",
};

/** The steps a deployment takes, and where this one is. */
export function deploySteps(p: Pick<ProjectView, "mode" | "detected" | "live" | "nextDatabase" | "testCommand" | "beforeLive" | "promote">, r: Release): DeployStep[] {
  const at = r.stage;
  const server = (["start", "check", "before", "watch"] as Stage[]).includes(at) || (p.mode === "auto" ? (p.detected?.mode ?? p.live?.mode ?? r.mode) === "server" : p.mode === "server");
  const ids: Stage[] = ["copy"];
  if (at === "database" || (server && p.nextDatabase)) ids.push("database");
  ids.push("build");
  if (at === "test" || p.testCommand) ids.push("test");
  if (server) ids.push("start", "check");
  if (at === "staged" || at === "promote" || p.promote === "manual") ids.push("staged");
  if (at === "before" || (server && p.beforeLive)) ids.push("before");
  ids.push("live");
  // `promote` goes on from `staged`; a watched deployment is live.
  const here: Stage = at === "promote" ? "staged" : at === "watch" || r.state === "ready" ? "live" : at || "build";
  const now = ids.indexOf(here);
  return ids.map((id, index) => ({
    id,
    label: STEP[id] ?? id,
    state: index < now || (id === "live" && r.state === "ready") ? "done" : index > now ? "next" : r.state === "failed" ? "failed" : "now",
  }));
}

/** How long a deployment took, or has been going on. */
export function tookText(r: Pick<Release, "createdAt" | "finishedAt">, now: number): string {
  const seconds = Math.max(1, Math.round(((r.finishedAt ?? now) - r.createdAt) / 1000));
  // Not broken over two lines.
  return (seconds < 60 ? `${seconds} s` : `${Math.floor(seconds / 60)} min ${seconds % 60} s`).replaceAll(" ", "\u00a0");
}

// ------------------------------------------------------------ variables

export interface EnvRow {
  name: string;
  value: string;
}

export function envRows(env: Record<string, string>): EnvRow[] {
  return Object.keys(env)
    .sort()
    .map((name) => ({ name, value: env[name]! }));
}

/** Why a variable cannot have this name; empty: it can. RAST sets a few
 * itself, and others would reach the Docker command that starts the app. */
export function envNameProblem(name: string): string {
  if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(name)) return "Use letters, digits and _, and start with a letter.";
  if (["PATH", "HOME", "PORT", "HOST", "DATA_DIR", "SHELL", "USER", "TMPDIR"].includes(name) || /^(DOCKER_|LD_|RAST_|COMPOSE_|BUILDKIT_)/.test(name)) return `RAST sets ${name} itself.`;
  return "";
}

/** The rows as variables, or what is wrong with one of them. Empty rows are
 * left out. */
export function envFrom(rows: readonly EnvRow[]): { env: Record<string, string>; problem: { row: number; text: string } | null } {
  const env: Record<string, string> = {};
  for (const [row, one] of rows.entries()) {
    const name = one.name.trim();
    if (!name && !one.value) continue;
    const text = name ? envNameProblem(name) || (name in env ? `${name} is there twice.` : "") : "Give this value a name.";
    if (text) return { env, problem: { row, text } };
    env[name] = one.value;
  }
  return { env, problem: null };
}

/** My changes to `before`, made to what is there `now`: another page may have
 * saved variables since. */
export function rebaseEnv(before: Record<string, string>, mine: Record<string, string>, now: Record<string, string>): Record<string, string> {
  const out = { ...now };
  for (const name of Object.keys(before)) if (!(name in mine)) delete out[name];
  for (const [name, value] of Object.entries(mine)) if (before[name] !== value) out[name] = value;
  return out;
}

/** Whether two sets of variables are the same. */
export function sameEnv(a: Record<string, string>, b: Record<string, string>): boolean {
  const names = Object.keys(a);
  return names.length === Object.keys(b).length && names.every((name) => name in b && a[name] === b[name]);
}

/** Set by RAST in every app, whatever a file says. */
export const RAST_SETS: ReadonlyArray<readonly [name: string, what: string]> = [
  ["PORT", "The port the app listens on"],
  ["HOST", "0.0.0.0, the address it listens on"],
  ["DATA_DIR", "/data, the folder whose files stay between deployments"],
];

/** Whether a value stays hidden until someone asks for it. What a build puts
 * into pages is no secret, whatever its name. */
export function isSecret(name: string, value: string): boolean {
  if (!value || /^(NEXT_PUBLIC|VITE|PUBLIC|REACT_APP|NUXT_PUBLIC|EXPO_PUBLIC)_/.test(name)) return false;
  return (
    /(^|_)(PASS|PASSWD|PASSPHRASE|PWD|SECRETS?|TOKENS?|KEYS?|CREDENTIALS?|PRIVATE|SALT|DSN)(_|$)|(PASSWORD|KEY|SECRET|TOKEN)$/i.test(name) ||
    // A connection with its password in it.
    /^[a-z][a-z0-9+.-]*:\/\/[^/@\s]*:[^/@\s]+@/i.test(value)
  );
}

const MODES = ["APP_ENV", "NODE_ENV", "RAILS_ENV", "RACK_ENV", "FLASK_ENV", "ASPNETCORE_ENVIRONMENT", "DOTNET_ENVIRONMENT", "ENVIRONMENT"];
const DEBUGS = ["APP_DEBUG", "DEBUG", "DJANGO_DEBUG", "FLASK_DEBUG", "WP_DEBUG"];
const ADDRESSES = ["APP_URL", "SITE_URL", "BASE_URL", "PUBLIC_URL", "NEXTAUTH_URL", "AUTH_URL"];
const FOR_VISITORS: Record<string, string> = { local: "production", development: "production", dev: "production", true: "false", on: "off", yes: "no", "1": "0" };
const MY_COMPUTER = /^https?:\/\/(localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\]|[^/:]+\.(test|localhost|local))(:\d+)?(\/|$)/i;
const THIS_ONE = /^https?:\/\/(localhost|127\.0\.0\.1|\[::1\])(:\d+)?(\/|$)/i;

/** The settings made for a developer's computer, with what they should be
 * for visitors. `url`: the app's address, once it has one; an address that
 * RAST itself is opened at on one computer alone is none for visitors. */
export function forVisitors(env: Record<string, string>, url = ""): Record<string, string> {
  const out: Record<string, string> = {};
  const address = THIS_ONE.test(url) ? "" : url.replace(/\/+$/, "");
  for (const [name, value] of Object.entries(env)) {
    const now = value.trim();
    // Symfony has its own short names.
    const better = name === "APP_ENV" && now === "dev" ? "prod" : FOR_VISITORS[now.toLowerCase()];
    const mode = /^(local|dev|development)$/i.test(now);
    if (better && (mode ? MODES : DEBUGS).includes(name)) {
      // As it is written there: True, TRUE or true.
      out[name] = now === now.toUpperCase() ? better.toUpperCase() : now[0] === now[0]!.toUpperCase() ? better[0]!.toUpperCase() + better.slice(1) : better;
    } else if (address && now.replace(/\/+$/, "") !== address && ADDRESSES.includes(name) && MY_COMPUTER.test(now)) out[name] = address;
  }
  return out;
}

/** A project's `.env` file by its name, with its variables in its order. */
export function envOf(files: readonly EnvFile[], name = ".env"): Record<string, string> | null {
  const text = files.find((file) => file.name === name)?.text;
  return text == null ? null : parseEnv(text).env;
}

/** The file that shows which variables a project wants. */
export function exampleOf(files: readonly EnvFile[]): EnvFile | null {
  return files.find((file) => file.text !== null && /^\.env\.(example|sample|dist|template)$/.test(file.name)) ?? null;
}

// ------------------------------------------------------------ RAST AI

const ID = { idOrSlug: "string?" };
export const STUDIO_COMMANDS = [
  { id: "project.list", label: "List all web apps" },
  {
    id: "project.create",
    label: "Add a folder as a web app",
    params: {
      name: "string",
      folder: "string",
      slug: "string?",
      mode: "auto|static|server?",
      buildCommand: "string?",
      command: "string?",
      publicDir: "string?",
      visibility: "public|auth|private?",
    },
  },
  { id: "project.select", label: "Select a web app", params: { idOrSlug: "string" } },
  { id: "project.deploy", label: "Deploy the app's folder as it is now to /app/<slug>; a build goes on after the answer", params: { ...ID, slug: "string?", visibility: "public|auth|private?" } },
  { id: "project.releases", label: "List the app's deployments and their state", params: ID },
  { id: "project.buildLog", label: "Read the build log of a deployment", params: { ...ID, release: "number?" } },
  { id: "project.rollback", label: "Make an earlier deployment live again", params: { ...ID, release: "number" } },
  { id: "project.domains", label: "List the app's own domains: their state, what is in the way of each and what to do about it", params: ID },
  { id: "project.addDomain", label: "Give the app a domain of its own", params: { ...ID, domain: "string" } },
  { id: "project.checkDomain", label: "Check where a domain leads now", params: { ...ID, domain: "string" } },
  { id: "project.removeDomain", label: "Take a domain away from the app", params: { ...ID, domain: "string" } },
  { id: "project.start", label: "Start the deployed app again after a stop", params: ID },
  { id: "project.stop", label: "Stop the deployed app", params: ID },
  { id: "project.logs", label: "Read what the app's server printed last", params: ID },
  { id: "project.undeploy", label: "Unpublish the app from /app/<slug>", params: ID },
  { id: "project.package", label: "Package & install the app as a RAST app", params: { ...ID, version: "string?" } },
  { id: "project.reload", label: "Reload the preview" },
  { id: "project.viewport", label: "Switch the preview's size (desktop, tablet, mobile)", params: { viewport: "desktop|tablet|mobile" } },
];
