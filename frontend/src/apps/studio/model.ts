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

export interface WebDomain {
  domain: string;
  /** `insecure`: leads here, its HTTPS certificate is missing. */
  state: "waiting" | "insecure" | "live";
  detail: string;
  dns: { zone: string | null; nameservers: string[]; cloudflare: boolean; cname: string | null; addresses: string[] };
  record: DomainRecord | null;
  createdAt: number;
  checkedAt: number | null;
}

/** Where domains lead on this server, chosen once. */
export interface DomainSetup {
  target: { kind: "tunnel" | "hostname" | "address"; value: string } | null;
  listen: string | null;
  listening: boolean;
  /** Every app also answers at `<name>.<baseDomain>`. */
  baseDomain: string | null;
  /** RAST has a Cloudflare API token to make DNS records with. */
  cloudflare: boolean;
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
  /** An app from a folder in Home: deployed again when the folder changes. */
  watchFolder: boolean;
  /** The folder is a Server folder. */
  onServer: boolean;
  /** `manual`: a deployment that passes its checks waits for Promote. */
  promote: "auto" | "manual";
  /** The deployment that waits for Promote. */
  staged: Release | null;
  /** Where to look at it. */
  stagingUrl: string | null;
  /** The app's name under the base domain. */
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
  /** What RAST finds in the folder; null for Server folders. */
  detected: { kind: string; mode: "static" | "server"; buildCommand: string; command: string; publicDir: string } | null;
  folderError: string | null;
  latest: Release | null;
  live: Release | null;
  envNames: string[];
  domains: WebDomain[];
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

/** What is left to do at the domain's providers, in order. */
export function domainSteps(d: WebDomain, setup: DomainSetup): string[] {
  const r = d.record;
  if (!r || !setup.target || d.state === "live") return [];
  const zone = d.dns.zone ?? d.domain;
  const tunnel = setup.target.kind === "tunnel";
  const steps: string[] = [];
  if (tunnel && !d.dns.cloudflare) {
    const now = d.dns.nameservers.length ? ` in place of ${d.dns.nameservers.join(" and ")}` : "";
    steps.push(
      `Add ${zone} to the Cloudflare account of your tunnel (Add a domain; the free plan is enough).`,
      `Where you bought ${zone}, open its nameservers and enter the two that Cloudflare shows${now}. The domain stays registered there.`,
    );
  }
  const at = tunnel ? "In Cloudflare" : d.dns.nameservers.length ? `Where ${zone} has its DNS (${d.dns.nameservers[0]})` : `Where ${zone} has its DNS`;
  steps.push(`${at}, add the record below${tunnel ? " with its proxy on (orange cloud)" : ""}.`);
  if (r.kind === "CNAME" && r.name === "@" && !tunnel) steps.push("Some providers take a CNAME only for names such as www. Choose ALIAS or ANAME there, or use www and forward the bare domain to it.");
  return steps;
}

export const STATUS_LABEL: Record<AppStatus, string> = {
  new: "Ready to deploy",
  deploying: "Deploying…",
  running: "Live",
  stopped: "Stopped",
  down: "Down",
  failed: "Deploy failed",
};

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
  { id: "project.domains", label: "List the app's own domains, their state and the DNS record each needs", params: ID },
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
