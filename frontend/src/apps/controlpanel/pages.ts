// The Control Panel's pages and what its search finds, without the pages'
// renderers, so the start menu can search them too without loading them.

/** The colour of a page's icon tile in the sidebar, header and overview. */
export type PageTint = "blue" | "indigo" | "teal" | "green" | "orange" | "red" | "purple" | "pink" | "slate";

export interface PageInfo {
  id: string;
  label: string;
  /** The page's name for accounts that are not administrators. */
  userLabel?: string;
  icon: string;
  tint: PageTint;
  adminOnly: boolean;
}

export interface NavGroup {
  id: string;
  label: string;
  tabs: string[];
}

/** The start page: every page as a tile, by group. */
export const OVERVIEW = "overview";

export interface SearchEntry {
  tab: string;
  section?: string;
  /** Shown after the page's name, e.g. "Security › iptables". */
  label?: string;
  words: string;
  /**
   * A tab only administrators see, inside a page everyone can open: other
   * accounts get a page of their own there, so the hit would lead nowhere.
   */
  adminOnly?: true;
}

/** One setting on a page: search jumps to its row. */
export interface SettingEntry {
  tab: string;
  section?: string;
  /** The tabs it is on, after the page's name. */
  label?: string;
  /** The row's name, exactly as the page shows it (a test compares them). */
  row: string;
  /** Other words people look for it with. */
  words?: string;
}

/** A place in the Control Panel that a search found. */
export interface PageHit {
  tab: string;
  section?: string;
  /** The page's name as this account sees it. */
  page: string;
  /** The tab inside the page, when the hit is one. */
  sub?: string;
  /** The setting's row, when the hit is one. */
  row?: string;
  icon: string;
}

/** The pages, in the order the Control Panel builds them. */
export const PAGES: PageInfo[] = [
  { id: "profile", label: "Profile", icon: "user", tint: "blue", adminOnly: false },
  { id: "appearance", label: "Appearance", icon: "wallpaper", tint: "purple", adminOnly: false },
  { id: "users", label: "Users & Groups", userLabel: "My Groups", icon: "users", tint: "blue", adminOnly: false },
  { id: "shares", label: "Shared folders", icon: "share", tint: "orange", adminOnly: false },
  { id: "links", label: "Share links", icon: "link", tint: "teal", adminOnly: true },
  { id: "storage", label: "Storage", icon: "disk", tint: "slate", adminOnly: false },
  { id: "mail", label: "Mail", icon: "mail", tint: "indigo", adminOnly: false },
  { id: "components", label: "Components", icon: "activity", tint: "green", adminOnly: false },
  { id: "hardware", label: "Hardware", icon: "gpu", tint: "slate", adminOnly: true },
  { id: "network", label: "Network", icon: "network", tint: "teal", adminOnly: true },
  { id: "security", label: "Security", icon: "shield", tint: "red", adminOnly: true },
  { id: "alerts", label: "Alerts", icon: "bell", tint: "red", adminOnly: true },
  { id: "overload", label: "Overload protection", icon: "gauge", tint: "orange", adminOnly: true },
  { id: "update", label: "Update", icon: "download", tint: "green", adminOnly: true },
  { id: "settings", label: "Settings", icon: "settings", tint: "slate", adminOnly: true },
];

/**
 * The sidebar's and the overview's groups, in order. The first group's first
 * page (Profile) heads the sidebar as the account card.
 */
export const GROUPS: NavGroup[] = [
  { id: "personal", label: "Personal", tabs: ["profile", "appearance"] },
  { id: "sharing", label: "Users & Files", tabs: ["users", "shares", "links", "storage"] },
  { id: "connectivity", label: "Network & Security", tabs: ["network", "security"] },
  { id: "services", label: "Services", tabs: ["mail"] },
  { id: "system", label: "System", tabs: ["components", "hardware", "alerts", "overload", "update", "settings"] },
];

/** A group with the pages this account may open, in the group's order. */
export interface GroupPages {
  id: string;
  label: string;
  pages: PageInfo[];
}

/** The groups as this account sees them; groups left with no page drop out. */
export function groupsFor(isAdmin: boolean): GroupPages[] {
  const pages = pagesFor(isAdmin);
  return GROUPS.flatMap((group) => {
    const found = group.tabs.flatMap((id) => pages.filter((page) => page.id === id));
    return found.length ? [{ id: group.id, label: group.label, pages: found }] : [];
  });
}

/** One line on what a page holds, as this account sees it. */
export function pageDescription(id: string, isAdmin: boolean): string {
  switch (id) {
    case OVERVIEW:
      return "Every setting, by group";
    case "profile":
      return "Your account, password, 2-factor sign-in and active sessions";
    case "appearance":
      return "Theme, wallpaper, desktop layout and pinned apps";
    case "users":
      return isAdmin
        ? "Accounts, groups, quotas, sign-in activity and access rules"
        : "Your group memberships and the apps you may open (read-only)";
    case "shares":
      return isAdmin ? "Shared folders and who may open them" : "Shared folders available to your account (read-only)";
    case "links":
      return "Files and folders people share with a link, and who may do that";
    case "storage":
      return isAdmin ? "Storage locations, capacity and per-user usage" : "Your storage quota and space usage (read-only)";
    case "mail":
      return isAdmin ? "Mail domain, receiving, sending, DNS and addresses" : "Your email addresses and mail service status (read-only)";
    case "components":
      return isAdmin ? "System health, host resources and database" : "System status and basic server information (read-only)";
    case "network":
      return "Server name, gateway, DNS, network interfaces and routes";
    case "security":
      return "What needs a look, open ports, domains, certificates and sign-in protection";
    case "hardware":
      return "Video encoders, who uses them and which apps may";
    case "alerts":
      return "Rules for disks, CPU, memory and containers, and where alerts go: email and, with RAST Pro, chats and webhooks";
    case "overload":
      return "Keeps one program from taking the whole server down";
    case "update":
      return "RAST version and updates";
    case "settings":
      return "Server-wide preferences and read-only configuration";
    default:
      return "";
  }
}

/** What the search finds: pages, and the tabs inside them. */
export const SEARCH: SearchEntry[] = [
  { tab: "profile", section: "security", label: "Sign-in & security", words: "password change two-factor 2fa authenticator recovery codes" },
  { tab: "profile", section: "sessions", label: "Sessions", words: "sessions devices signed in sign out revoke" },
  { tab: "profile", section: "apps", label: "App access", words: "apps windows allow consent open as you" },
  { tab: "users", section: "groups", label: "Groups", words: "groups members shared folder rules application rules" },
  { tab: "profile", words: "account name avatar password two-factor 2fa authenticator sessions sign out devices" },
  { tab: "appearance", words: "theme dark light wallpaper desktop icons taskbar pinned apps colors" },
  { tab: "shares", words: "shared folders permissions access files" },
  { tab: "links", words: "share links public link download url stop expire outside people without account" },
  { tab: "links", section: "rules", label: "Rules", words: "share link rules who may share administrators only nobody password required longest days" },
  { tab: "users", words: "accounts users groups members roles admin quota sign-in activity" },
  { tab: "network", words: "network ip address gateway dns hostname server name proxy" },
  { tab: "network", section: "interface", label: "Network Interface", words: "interface ethernet wifi wireless lan tailscale docker bridge mac speed" },
  { tab: "network", section: "route", label: "Static Route", words: "route routing table gateway" },
  { tab: "security", section: "overview", label: "Overview", words: "security advisor check safe problems fix" },
  { tab: "security", section: "ports", label: "Ports", words: "open port close port ports in use who can reach program docker container ssh minecraft" },
  { tab: "security", section: "firewall", label: "Firewall", words: "firewall ufw rules allow deny blocked connections turn on off" },
  { tab: "security", section: "domains", label: "Domains", words: "domain name dns cloudflare tunnel reverse proxy address website subdomain" },
  { tab: "security", section: "certificate", label: "Certificates", words: "certificate ssl tls https expiry domain" },
  { tab: "security", section: "security", label: "Sign-in", words: "security sign-in session timeout idle logout cookies https trusted proxy" },
  { tab: "security", section: "account", label: "2-factor & lockout", words: "2fa two-factor authentication lockout password protection account" },
  { tab: "security", section: "protection", label: "Auto Block", words: "protection auto block allow list block list blocked addresses" },
  { tab: "security", section: "fail2ban", label: "fail2ban", words: "fail2ban ban unban jail ssh brute force failed sign-ins" },
  { tab: "security", section: "iptables", label: "iptables", words: "advanced iptables ip6tables chains nat port forwarding nftables rules" },
  { tab: "security", section: "advanced", label: "CPU protection", words: "advanced spectre meltdown cpu microcode mitigations" },
  { tab: "mail", words: "mail email smtp imap dkim spf dmarc dns domain addresses" },
  { tab: "mail", section: "receiving", label: "Receiving", words: "receive incoming mail cloudflare email routing imap webhook port 25", adminOnly: true },
  { tab: "mail", section: "sending", label: "Sending", words: "send outgoing mail smtp relay queue gmail", adminOnly: true },
  { tab: "mail", section: "dns", label: "DNS records", words: "dns records mx spf dkim check", adminOnly: true },
  { tab: "storage", words: "storage disk space volume capacity quota usage" },
  { tab: "storage", section: "locations", label: "Locations", words: "locations folders paths data directory storage directory homes recycle bin where files are kept", adminOnly: true },
  { tab: "storage", section: "usage", label: "Usage by account", words: "usage by account per user quota space used largest", adminOnly: true },
  { tab: "hardware", words: "hardware gpu graphics video encoder nvenc vaapi v4l2 codec h264 hevc av1 devices rescan" },
  { tab: "hardware", section: "devices", label: "Devices", words: "devices gpu cpu graphics card driver install missing software videos at once" },
  { tab: "hardware", section: "inuse", label: "In use", words: "in use encoders reservations end" },
  { tab: "hardware", section: "apps", label: "Apps", words: "apps allowed permission devices gpu cpu" },
  { tab: "components", words: "components health host resources database cpu memory install server" },
  { tab: "components", section: "resources", label: "Host resources", words: "host resources memory cpu disk uptime kernel", adminOnly: true },
  { tab: "components", section: "database", label: "Database", words: "database sqlite wal size records users jobs", adminOnly: true },
  { tab: "alerts", words: "alerts alarm notify notification email webhook slack discord disk full cpu memory container down stopped docker threshold cooldown" },
  { tab: "overload", words: "overload protection limit program memory ram full leak cpu processor disk busy slow server down crash hang freeze pause kill oom never limit" },
  { tab: "update", words: "update upgrade version release helper whats new" },
  { tab: "settings", words: "settings preferences site name login message retention quota server" },
  { tab: "settings", section: "resources", label: "App resources", words: "apps resources vscode vs code code-server android terminal memory ram limit cpu cores processor raise no limit" },
  { tab: "settings", section: "configuration", label: "Server configuration", words: "configuration read-only listen address public url data directory session upload docker cookies registration" },
];

/** The settings themselves, by the names on their rows. */
export const SETTINGS: SettingEntry[] = [
  { tab: "security", section: "security", label: "Sign-in", row: "Sign out browsers after a period without activity", words: "idle logout timer timeout" },
  { tab: "security", section: "security", label: "Sign-in", row: "Sign everyone out when RAST restarts", words: "clear sessions" },
  { tab: "security", section: "security", label: "Sign-in", row: "Trusted proxies", words: "reverse proxy forwarded address" },
  { tab: "security", section: "account", label: "2-factor & lockout", row: "Enforce 2-factor authentication for the following users", words: "2fa two-factor require everybody" },
  { tab: "security", section: "account", label: "2-factor & lockout", row: "Lock an account from an address after repeated failed sign-ins", words: "lockout wrong password" },
  { tab: "security", section: "protection", label: "Auto Block", row: "Enable auto block", words: "block address failed sign-in brute force" },
  { tab: "security", section: "protection", label: "Auto Block", row: "Enable block expiration", words: "unblock after days" },
  { tab: "security", section: "firewall", label: "Firewall", row: "Enable firewall", words: "ufw turn on off" },
  { tab: "security", section: "firewall", label: "Firewall", row: "Enable firewall notifications", words: "notify stops" },
  { tab: "security", section: "fail2ban", label: "fail2ban", row: "Enable fail2ban", words: "turn on off ban" },
  { tab: "security", section: "fail2ban", label: "fail2ban", row: "Protect SSH sign-ins", words: "sshd jail" },
  { tab: "links", section: "rules", label: "Rules", row: "Every new link needs a password", words: "share link" },
  { tab: "links", section: "rules", label: "Rules", row: "A new link works for at most", words: "share link expire days longest" },
  { tab: "links", section: "rules", label: "Rules", row: "From shared folders, only people who can change the files may share them", words: "share link" },
  { tab: "alerts", row: "Turn on alerts", words: "notifications off" },
  { tab: "alerts", row: "A Docker container stops", words: "container down unhealthy" },
  { tab: "alerts", row: "Send alerts by email", words: "mail notification" },
  { tab: "alerts", row: "Also tell me when an alert is over", words: "resolved" },
  { tab: "overload", row: "Protect this server from overload", words: "limit program automatically turn on off" },
  { tab: "settings", row: "Site name", words: "title brand name of this server" },
  { tab: "settings", row: "Login message", words: "sign-in page text" },
  { tab: "settings", row: "Activity log retention (days)", words: "audit log keep" },
  { tab: "settings", row: "Recycle bin retention (days)", words: "trash keep deleted files" },
  { tab: "settings", row: "Default quota for new users (GiB)", words: "space limit storage" },
];

/** The pages this account may open. */
export function pagesFor(isAdmin: boolean): PageInfo[] {
  return PAGES.filter((page) => !page.adminOnly || isAdmin);
}

/** A page's name as this account sees it. */
export function pageLabel(page: PageInfo, isAdmin: boolean): string {
  return !isAdmin && page.userLabel ? page.userLabel : page.label;
}

/**
 * The pages and tabs whose name or keywords hold every word of `query`, in
 * the search list's order. Administrator pages are left out for everyone else.
 */
export function findPages(query: string, isAdmin: boolean): PageHit[] {
  const words = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
  if (!words.length) return [];
  const pages = pagesFor(isAdmin);
  const hits: PageHit[] = [];
  for (const entry of SEARCH) {
    const page = pages.find((candidate) => candidate.id === entry.tab);
    if (!page || (entry.adminOnly && !isAdmin)) continue;
    const name = pageLabel(page, isAdmin);
    const text = `${name} ${entry.label ?? ""} ${entry.words}`.toLowerCase();
    if (!words.every((word) => text.includes(word))) continue;
    hits.push({
      tab: entry.tab,
      ...(entry.section ? { section: entry.section } : {}),
      page: name,
      ...(entry.label ? { sub: entry.label } : {}),
      icon: page.icon,
    });
  }
  // A page's own name finds the page, not every setting on it.
  for (const entry of SETTINGS) {
    const page = pages.find((candidate) => candidate.id === entry.tab);
    if (!page) continue;
    const text = `${entry.row} ${entry.words ?? ""}`.toLowerCase();
    if (!words.every((word) => text.includes(word))) continue;
    hits.push({
      tab: entry.tab,
      ...(entry.section ? { section: entry.section } : {}),
      page: pageLabel(page, isAdmin),
      ...(entry.label ? { sub: entry.label } : {}),
      row: entry.row,
      icon: page.icon,
    });
  }
  return hits;
}
