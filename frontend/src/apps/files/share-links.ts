// Share links and archives: pure helpers shared by File Station and the
// public share page. No DOM here, so the frontend tests can import it.

/** A share link as `/api/links` returns it. */
export interface ShareLink {
  id: string;
  /** `/s/<token>`; prefix the page's origin to get the full address. */
  url: string;
  path: string;
  name: string;
  kind: "file" | "dir";
  hasPassword: boolean;
  expiresAt: number;
  createdAt: number;
  downloads: number;
  lastUsedAt: number | null;
  ownerId: number;
  owner: string;
  /** Whether it works now; only in lists asked with `check=true`. */
  state?: "ok" | "paused" | "missing";
}

/** What the server's rules let this account do about share links. */
export interface ShareRules {
  /** This account may share at all. */
  allowed: boolean;
  passwordRequired: boolean;
  /** From a shared folder only what one may change. */
  onlyWritable: boolean;
  /** The longest a new link may last. */
  maxHours: number;
}

/** GET /api/links */
export interface ShareLinkList extends ShareRules {
  items: ShareLink[];
  total: number;
  page: number;
  perPage: number | null;
}

/** What `/api/public/links/{token}` returns once the link is open. */
export interface PublicLinkEntry {
  name: string;
  path: string;
  kind: "file" | "dir";
  size: number;
  modified: number;
}

export interface PublicLinkInfo {
  locked: boolean;
  name?: string;
  kind?: "file" | "dir";
  path?: string;
  expiresAt?: number;
  hasPassword?: boolean;
  size?: number;
  modified?: number;
  entries?: PublicLinkEntry[];
}

/** How long a new link lasts, in hours (the server allows up to 90 days). */
export const SHARE_EXPIRY_OPTIONS: ReadonlyArray<{ hours: number; label: string }> = [
  { hours: 1, label: "1 hour" },
  { hours: 24, label: "1 day" },
  { hours: 24 * 7, label: "7 days" },
  { hours: 24 * 30, label: "30 days" },
  { hours: 24 * 90, label: "90 days" },
];

export const DEFAULT_SHARE_EXPIRY_HOURS = 24 * 7;

/** A time a link lasts, in words ("1 hour", "36 hours", "10 days"). */
export function lastsFor(hours: number): string {
  if (hours % 24 !== 0) return `${hours} hour${hours === 1 ? "" : "s"}`;
  const days = hours / 24;
  return `${days} day${days === 1 ? "" : "s"}`;
}

/** What a link may last under the server's rules, its longest included. */
export function expiryOptions(maxHours: number): Array<{ hours: number; label: string }> {
  const options = SHARE_EXPIRY_OPTIONS.filter((option) => option.hours <= maxHours);
  if (maxHours >= 1 && !options.some((option) => option.hours === maxHours)) {
    options.push({ hours: maxHours, label: lastsFor(maxHours) });
  }
  return options;
}

/** The choice offered first: a week, or the longest when that is less. */
export function defaultExpiry(maxHours: number): number {
  return Math.min(DEFAULT_SHARE_EXPIRY_HOURS, maxHours);
}

/** What there is to know about a link, for the line under it. */
export function linkFacts(link: ShareLink, now = Date.now()): string[] {
  return [
    `Expires ${expiresIn(link.expiresAt, now)}`,
    `${link.downloads} download${link.downloads === 1 ? "" : "s"}`,
    ...(link.hasPassword ? ["password"] : []),
  ];
}

/** Why a link does not work now, or null when it does. */
export function linkProblem(link: ShareLink, mine: boolean): string | null {
  if (link.state === "missing") return "Not working: the item was moved or deleted.";
  if (link.state !== "paused") return null;
  return mine
    ? "Paused: your account may not share this right now."
    : `Paused: ${link.owner} may not share this right now.`;
}

const SHARE_PREFIX = "/s/";
const TOKEN_PATTERN = /^[A-Za-z0-9_-]{43}$/;

/** The full address of a link, for copying. */
export function shareLinkAddress(origin: string, url: string): string {
  return `${origin.replace(/\/+$/, "")}${url.startsWith("/") ? url : `/${url}`}`;
}

/** The link secret in a page address (`/s/<token>`), or null. */
export function shareTokenFromPath(pathname: string): string | null {
  if (!pathname.startsWith(SHARE_PREFIX)) return null;
  const token = pathname.slice(SHARE_PREFIX.length).replace(/\/+$/, "");
  return TOKEN_PATTERN.test(token) ? token : null;
}

/** When a link stops working, in words ("in 3 days", "in 45 min", "expired"). */
export function expiresIn(expiresAt: number, now = Date.now()): string {
  const left = expiresAt - now;
  if (left <= 0) return "expired";
  const minutes = Math.ceil(left / 60_000);
  if (minutes < 60) return `in ${minutes} min`;
  const hours = Math.round(left / 3_600_000);
  if (hours < 48) return `in ${hours} h`;
  return `in ${Math.round(left / 86_400_000)} days`;
}

const ARCHIVE_SUFFIXES = [".zip", ".tar", ".tar.gz", ".tgz", ".tar.xz", ".txz"];

/** Whether File Station can unpack a file with this name. */
export function isExtractable(name: string): boolean {
  const lower = name.toLowerCase();
  return ARCHIVE_SUFFIXES.some((suffix) => lower.endsWith(suffix) && lower.length > suffix.length);
}

/** The address that downloads several items (or a folder) as one zip. */
export function archiveUrl(paths: string[]): string {
  return `/api/files/archive?${paths.map((path) => `path=${encodeURIComponent(path)}`).join("&")}`;
}

/** Public API addresses for a link; `sub` is a path inside a folder link. */
export function publicLinkUrl(
  token: string,
  action: "info" | "download" | "unlock",
  sub = "",
  grant: string | null = null,
): string {
  const base = `/api/public/links/${encodeURIComponent(token)}`;
  const path = action === "info" ? base : `${base}/${action}`;
  if (action === "unlock") return path;
  const query: string[] = [];
  if (sub) query.push(`path=${encodeURIComponent(sub)}`);
  if (grant) query.push(`grant=${encodeURIComponent(grant)}`);
  return query.length ? `${path}?${query.join("&")}` : path;
}

/** The folders above `sub` inside a folder link, for its breadcrumb. */
export function linkCrumbs(rootName: string, sub: string): Array<{ label: string; path: string }> {
  const crumbs = [{ label: rootName, path: "" }];
  let path = "";
  for (const part of sub.split("/").filter(Boolean)) {
    path = path ? `${path}/${part}` : part;
    crumbs.push({ label: part, path });
  }
  return crumbs;
}
