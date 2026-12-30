// Activity Logs in plain words: what each entry says, the kinds they are
// sorted into, and long runs of the same thing folded into one row. Free of
// the DOM; tests/logs.test.ts checks that every entry the server writes has
// its words here.

import { formatBytes } from "../../core/format";
import type { LogEntry } from "../../core/types";

// ----------------------------------------------------------------- kinds

export type LogKind = "all" | "signin" | "files" | "apps" | "ai" | "people" | "server";

/** The kinds in the order they are shown, with how their actions begin. */
export const KINDS: ReadonlyArray<{ id: LogKind; label: string; icon: string; prefixes: readonly string[] }> = [
  { id: "all", label: "All", icon: "logs", prefixes: [] },
  { id: "signin", label: "Sign-ins", icon: "user", prefixes: ["auth."] },
  { id: "files", label: "Files", icon: "folder", prefixes: ["file.", "share.", "share_link."] },
  {
    id: "apps",
    label: "Apps",
    icon: "apps",
    prefixes: ["package.", "app.", "webapp.", "docker.", "terminal.", "code.", "editor.", "android.", "browser.", "rastweb.", "phpmyadmin.", "db.", "dbstudio.", "hardware."],
  },
  { id: "ai", label: "RAST AI", icon: "sparkle", prefixes: ["ai."] },
  { id: "people", label: "People", icon: "users", prefixes: ["user.", "group."] },
  { id: "server", label: "Server", icon: "settings", prefixes: ["settings.", "setup", "system.", "security.", "overload.", "alerts.", "backup.", "mail.", "appearance.", "job."] },
];

export function isLogKind(value: unknown): value is LogKind {
  return KINDS.some((kind) => kind.id === value);
}

/** The kind an action belongs to; what no kind names is the server's. */
export function kindOf(action: string): (typeof KINDS)[number] {
  return KINDS.find((kind) => kind.prefixes.some((prefix) => action.startsWith(prefix))) ?? KINDS[KINDS.length - 1]!;
}

// ----------------------------------------------------------------- words

/**
 * What was done, beginning with the verb. `%` stands for the name of the
 * thing; without one the sentence ends before it (or says `%` of the second
 * form, after a `/`).
 */
const PHRASES: Record<string, string> = {
  "auth.login": "sign in",
  "auth.login_2fa": "sign in with the second step",
  "auth.qr_login": "sign in with a QR code",
  "auth.qr_approve": "approve a sign-in by QR code",
  "auth.logout": "sign out",
  "auth.password_change": "change the password",
  "auth.session_revoke": "sign out a device",
  "auth.session_revoke_all": "sign out every other device",
  "auth.2fa_enable": "turn on two-step sign-in",
  "auth.2fa_disable": "turn off two-step sign-in",
  "auth.2fa_recovery_regenerate": "make new recovery codes",
  "auth.window_consent": "let an app open windows",
  "auth.window_consent_withdraw": "stop an app from opening windows",
  "auth.window_session": "open a window for an app",

  "user.create": "create the account %",
  "user.create_admin": "create the administrator %",
  "user.update": "change the account %",
  "user.deactivate": "disable the account %",
  "user.password_reset": "reset the password of %/reset a password",
  "user.password_reset_cli": "reset the password of %/reset a password",
  "user.2fa_reset": "reset the two-step sign-in of %/reset a two-step sign-in",
  "user.2fa_reset_cli": "reset the two-step sign-in of %/reset a two-step sign-in",
  "user.sessions_revoke": "sign out every device of %/sign out an account's devices",
  "user.groups_update": "change the groups of %/change an account's groups",
  "user.access_update": "change what % may open/change what an account may open",
  "group.create": "create the group %",
  "group.update": "change the group %",
  "group.delete": "delete the group %",
  "group.members_update": "change who is in the group %/change who is in a group",
  "group.permissions_update": "change what the group % may open/change what a group may open",
  "group.workspace_update": "change the shared space of the group %/change a group's shared space",

  "file.upload": "upload %/upload a file",
  "file.download": "download %/download a file",
  "file.delete": "delete %/delete files",
  "file.rename": "rename %/rename a file",
  "file.move": "move %/move files",
  "file.copy": "copy %/copy files",
  "file.mkdir": "create the folder %",
  "file.restore": "restore %/restore files",
  "file.purge": "empty the recycle bin",
  "file.trash_delete": "delete from the recycle bin",
  "file.extract": "unpack %/unpack a zip",
  "file.compress": "make a zip of %/make a zip",
  "share_link.create": "share % with a link/make a share link",
  "share_link.update": "change the link to %/change a share link",
  "share_link.delete": "remove the link to %/remove a share link",
  "share_link.download": "open the link to %/open a share link",
  "share_link.unlock": "unlock the link to %/unlock a share link",
  "share.create": "create the shared folder %",
  "share.update": "change the shared folder %",
  "share.delete": "remove the shared folder %",

  "package.install": "install %/install a package",
  "package.reinstall": "install % again/install a package again",
  "package.update": "update %/update a package",
  "package.recover": "repair %/repair a package",
  "package.uninstall": "remove %/remove a package",
  "package.remove": "remove %/remove a package",
  "package.activate": "make % the default/change a package's default version",
  "package.app_install": "install %/install an app",
  "package.app_uninstall": "remove %/remove an app",
  "package.catalog_check": "check the app catalog",
  "package.component": "change the server component %",
  "package.host_install": "install % on the server",
  "package.host_update": "update % on the server",
  "package.source_approve": "approve the source %",
  "package.consumer_create": "let % use packages/add a package user",
  "package.consumer_update": "change what % may use/change a package user",
  "package.consumer_delete": "remove the package user %",

  "app.create": "install the container app %",
  "app.deploy": "deploy %/deploy a container app",
  "app.redeploy": "deploy % again/deploy a container app again",
  "app.start": "start %/start a container app",
  "app.stop": "stop %/stop a container app",
  "app.restart": "restart %/restart a container app",
  "app.delete": "delete the container app %",
  "app.site": "change the addresses of %/change an app's addresses",
  "app.guests": "change who opens the page of %/change who opens an app's page",
  "visit.enter": "let somebody work on the desktop",
  "visit.end": "end a visit to the desktop",
  "remote.open": "open the desktop to others",
  "remote.close": "close the desktop to others",
  "remote.lock": "change who may ask to come to the desktop",
  "remote.enter": "let somebody onto the desktop",
  "remote.end": "end a visit to the desktop",
  "remote.link": "change who may come to the desktop",
  "docker.container.exec": "open a terminal in the container %/open a terminal in a container",
  "docker.container.remove": "delete the container %",
  "docker.image.pull": "download the image %",
  "docker.image.remove": "delete the image %",
  "docker.image.prune": "delete unused images",
  "docker.volume.remove": "delete the volume %",
  "docker.import": "add the container %",

  "webapp.create": "create the web app %",
  "webapp.adopt": "take over the web app %",
  "webapp.deploy": "deploy %/deploy a web app",
  "webapp.stop": "stop %/stop a web app",
  "webapp.start": "start %/start a web app",
  "webapp.restart": "restart %/restart a web app",
  "webapp.delete": "delete the web app %",
  "webapp.env": "change the variables of %/change a web app's variables",
  "webapp.limits": "change the limits of %/change a web app's limits",
  "webapp.addresses": "change the addresses of %/change a web app's addresses",
  "webapp.terminal": "open a terminal in %/open a terminal in a web app",
  "webapp.domain.add": "add a domain to %/add a domain",
  "webapp.domain.remove": "remove a domain from %/remove a domain",
  "webapp.domain.base": "change the domain for web apps",
  "webapp.domain.target": "change where domains point",
  "webapp.domain.cloudflare": "set up a domain of % at Cloudflare/set up a domain at Cloudflare",
  "webapp.domain.cloudflare_token": "change the Cloudflare token",

  "terminal.open": "open a shell",
  "terminal.close": "close a shell",
  "code.start": "start VS Code",
  "code.keep": "change VS Code's Keep running",
  "code.limits": "change VS Code's limits",
  "editor.start": "start RAST Code",
  "editor.keep": "change RAST Code's Keep running",
  "editor.limits": "change RAST Code's limits",
  "android.start": "start the Android emulator",
  "android.keep": "change the emulator's Keep running",
  "android.limits": "change the emulator's limits",
  "browser.start": "start the browser",
  "browser.stop": "stop the browser",
  "rastweb.clear": "clear the browser's data",
  "phpmyadmin.start": "start phpMyAdmin",
  "phpmyadmin.server": "set up phpMyAdmin for the server's MySQL",
  "dbstudio.start": "start RAST DB Studio",
  "db.local_provision": "connect the server's databases",
  "db.backup": "back up the database %",
  "db.restore": "restore the database %",
  "db.database.create": "create the database %",
  "db.database.drop": "delete the database %",
  "db.user.create": "create the database user %",
  "db.user.update": "change the database user %",
  "db.user.drop": "delete the database user %",
  "db.user.access": "change what the database user % may do/change what a database user may do",

  "hardware.grant": "give % a permission/give an app a permission",
  "hardware.revoke": "take a permission from %/take a permission from an app",
  "hardware.install": "install a driver",
  "hardware.rescan": "look for hardware",
  "hardware.slots": "change how many programs share the GPU",
  "hardware.lease.start": "reserve the GPU for %/reserve the GPU",
  "hardware.lease.end": "release the GPU from %/release the GPU",
  "hardware.session.start": "start a session of %/start a session",
  "hardware.session.end": "end a session of %/end a session",

  setup: "set up RAST",
  "settings.update": "change the settings",
  "system.update": "update RAST",
  "system.update.finish": "finish the update of RAST",
  "system.terminal_helper.restart": "restart the terminal helper",
  "appearance.update": "change the desktop's look",
  "appearance.reset": "reset the desktop's look",
  "appearance.wallpaper_upload": "add a wallpaper",
  "appearance.wallpaper_delete": "remove a wallpaper",
  "job.cancel": "cancel a job",

  "backup.create": "start a backup",
  "backup.delete": "delete the backup %",
  "backup.download": "download the backup %",
  "backup.verify": "check the backup %",
  "backup.test_restore": "test restoring the backup %",
  "backup.schedule_update": "change the backup schedule",
  "backup.remote_update": "change the off-site storage",
  "backup.remote_test": "test the off-site storage",
  "backup.remote_upload": "copy the backup % off-site",

  "alerts.update": "change the alerts",
  "alerts.email": "change where alerts are sent",
  "alerts.test": "send a test alert",
  "mail.send": "send mail",
  "mail.domain": "change the mail domain",
  "mail.smtp": "change how mail is sent",
  "mail.sending": "change how mail is sent",
  "mail.server": "change the mail server",
  "mail.port": "change the mail port",
  "mail.dkim": "make a new DKIM key",
  "mail.inbound_secret": "make a new secret for incoming mail",
  "mail.hook_key": "make a new key for incoming mail",
  "mail.address.create": "add a mail address",
  "mail.address.update": "change a mail address",
  "mail.address.delete": "remove a mail address",
  "mail.fetch.create": "add a mailbox to fetch from",
  "mail.fetch.update": "change a mailbox to fetch from",
  "mail.fetch.delete": "remove a mailbox to fetch from",
  "mail.queue.cancel": "cancel a message",
  "mail.queue.retry": "send a message again",

  "security.policy.update": "change the sign-in rules",
  "security.firewall.enable": "turn on the firewall",
  "security.firewall.disable": "turn off the firewall",
  "security.firewall.keep": "keep a firewall change",
  "security.firewall.undo": "take back a firewall change",
  "security.firewall.rule.add": "add a firewall rule",
  "security.firewall.rule.delete": "delete a firewall rule",
  "security.fail2ban.ban": "ban an address",
  "security.fail2ban.unban": "unban an address",
  "security.fail2ban.service": "change fail2ban",
  "security.fail2ban.settings": "change fail2ban's settings",
  "security.autoblock.block": "block an address",
  "security.autoblock.unblock": "unblock an address",
  "security.autoblock.allow": "always allow an address",
  "security.autoblock.disallow": "stop always allowing an address",
  "security.certificate.add": "add a certificate",
  "security.certificate.remove": "remove a certificate",
  "security.certificate.restore": "restore a certificate",
  "security.certificate.settings": "change the certificate settings",
  "security.domains.add": "add a domain",
  "security.domains.change": "change a domain",
  "security.domains.remove": "remove a domain",
  "security.domains.record": "change a domain's DNS record",
  "security.domains.cloudflare": "change the Cloudflare token",

  "overload.limit": "limit %/limit a program",
  "overload.end": "end %/end a program",
  "overload.free": "let % go on/let a program go on",
  "overload.never": "choose to never limit %/choose a program that is never limited",
  "overload.restart": "restart %/restart a program",
  "overload.update": "change the overload protection",

  "ai.conversation.view": "look at another account's chat",
  "ai.provider.create": "add the AI provider %",
  "ai.provider.update": "change the AI provider %",
  "ai.provider.delete": "remove the AI provider %",
  "ai.provider.sign_in": "sign in to %/sign in to an AI provider",
  "ai.provider.sign_out": "sign out of %/sign out of an AI provider",
  "ai.provider.account_add": "add an account of %/add an AI account",
  "ai.provider.account_update": "change an account of %/change an AI account",
  "ai.provider.account_delete": "remove an account of %/remove an AI account",
  "ai.provider.account_limits": "read the limits of %/read an AI account's limits",
  "ai.provider.rotation": "change how accounts of % take turns/change how AI accounts take turns",
  "ai.provider.rotation_all": "change how AI accounts take turns",
  "ai.provider.price": "change the prices of %/change AI prices",
  "ai.prices.refresh": "update the AI prices",
  "ai.limit.update": "change the AI limit of %/change an AI limit",
  "ai.limit.delete": "remove the AI limit of %/remove an AI limit",
  "ai.file_limit.update": "change the size of chat files",
  "ai.agent.create": "create the agent %",
  "ai.agent.update": "change the agent %",
  "ai.agent.delete": "delete the agent %",
  "ai.agent.promote": "share the agent % with everyone/share an agent with everyone",
  "ai.skill.create": "create the skill %",
  "ai.skill.update": "change the skill %",
  "ai.skill.delete": "delete the skill %",
  "ai.top_recommendations.update": "change the recommended models",
  "ai.suggest_next.update": "change the suggested questions",
  "ai.search.update": "change how RAST AI searches the web",
  "ai.server_access.update": "change what RAST AI may do on the server",
  "ai.github.connect": "connect GitHub",
  "ai.github.disconnect": "disconnect GitHub",
  "ai.github.client_id.update": "change the GitHub connection",
};

/** One step of RAST AI (`ai.tool.<name>`). */
const STEPS: Record<string, string> = {
  run_command: "run a command",
  start_background: "start a long command",
  job_output: "read a command's output",
  job_list: "list its commands",
  job_kill: "stop a command",
  read_file: "read a file",
  write_file: "write a file",
  edit_file: "change a file",
  list_files: "list files",
  search_files: "search files",
  create_folder: "create a folder",
  list_server_files: "list the server's files",
  read_server_file: "read a file of the server",
  fetch_url: "read a web page",
  web_search: "search the web",
  browser: "use the browser",
  open_app: "open an app",
  use_app: "work in an app",
  spawn_agent: "start an agent",
  wait_agents: "wait for its agents",
  message_agent: "write to an agent",
  list_agents: "list its agents",
  stop_agent: "stop an agent",
  manage_agent: "change an agent",
  skill: "use a skill",
  manage_skill: "change a skill",
  search_documents: "search documents",
  search_chats: "search chats",
  read_chat: "read a chat",
  memory: "use its memory",
  artifact: "make a page",
  ask: "ask a question",
};

const PAST: Record<string, string> = {
  ban: "banned",
  choose: "chose",
  give: "gave",
  keep: "kept",
  let: "let",
  make: "made",
  read: "read",
  reset: "reset",
  run: "ran",
  send: "sent",
  set: "set",
  stop: "stopped",
  take: "took",
  unban: "unbanned",
  write: "wrote",
};

/** "create the group" → "created the group". */
export function past(phrase: string): string {
  const [verb = "", ...rest] = phrase.split(" ");
  const irregular = PAST[verb];
  const done = irregular ?? (verb.endsWith("e") ? `${verb}d` : /[^aeiou]y$/.test(verb) ? `${verb.slice(0, -1)}ied` : `${verb}ed`);
  return [done, ...rest].join(" ");
}

export type LogTone = "ok" | "failed" | "denied";

export function toneOf(entry: Pick<LogEntry, "result">): LogTone {
  if (entry.result === "denied") return "denied";
  // Packages write "ok" and "done" for what RAST itself calls "success".
  return ["success", "ok", "done", ""].includes(entry.result) ? "ok" : "failed";
}

const ID = /^(\d+|u\d+|[0-9a-f]{12,}|[0-9a-f]{8}(-[0-9a-f]{2,12}){1,4}.*|default|settings|server)$/i;

/** The name of what an entry is about, when it has one people know. */
export function nameOf(entry: LogEntry): string {
  const path = entry.objectPath.trim();
  const name = path && !path.startsWith("{") ? path : ID.test(entry.objectId) ? "" : entry.objectId.trim();
  if (!name || name === "/") return "";
  if (/^(file|share_link|backup)\./.test(entry.action)) return name.replace(/\/+$/, "").split("/").pop() || name;
  return entry.action.startsWith("share.") ? name.replace(/^\/shared\//, "") : name;
}

function basePhrase(action: string): string | null {
  const known = PHRASES[action];
  if (known) return known;
  if (action.startsWith("ai.tool.")) {
    const tool = action.slice("ai.tool.".length);
    return STEPS[tool] ?? `use ${tool.replace(/_/g, " ")}`;
  }
  const container = /^docker\.container\.([a-z]+)$/.exec(action)?.[1];
  return container ? `${container} the container %` : null;
}

/** Whether an action has words of its own (the tests ask). */
export function isKnown(action: string): boolean {
  return basePhrase(action) !== null;
}

/** An action nobody named yet: "circuit.board_add" → "Circuit · board add". */
function plain(action: string): string {
  return action
    .split(".")
    .map((part, index) => (index ? part.replace(/_/g, " ") : part.charAt(0).toUpperCase() + part.slice(1).replace(/_/g, " ")))
    .join(" · ");
}

/** An action by itself, as the filter lists it: "Create a group". */
export function actionLabel(action: string): string {
  const phrase = basePhrase(action);
  if (!phrase) return plain(action);
  const [named = "", unnamed] = phrase.split("/");
  const words = unnamed ?? named.replace(/\bthe ([a-z ]+?) %/, (_all, thing: string) => `${/^[aeiou]/.test(thing) ? "an" : "a"} ${thing}`).replace(/ ?%/, "");
  const label = action.startsWith("ai.tool.") ? `RAST AI: ${words}` : words;
  return label.charAt(0).toUpperCase() + label.slice(1);
}

/** What an entry says, in three parts: the words around the name of the thing. */
export interface Sentence {
  before: string;
  name: string;
  after: string;
}

export function sentence(entry: LogEntry): Sentence {
  const phrase = basePhrase(entry.action);
  if (!phrase) return { before: plain(entry.action), name: nameOf(entry), after: "" };
  const name = nameOf(entry);
  const [named = "", unnamed] = phrase.split("/");
  const wanted = named.includes("%") && !name ? (unnamed ?? named.replace(/ ?%/, "")) : named;
  const done = toneOf(entry) === "ok" ? past(wanted) : `tried to ${wanted}`;
  const said = entry.action.startsWith("ai.tool.") ? `RAST AI ${done}` : done.charAt(0).toUpperCase() + done.slice(1);
  const [before = "", after = ""] = said.split("%");
  return { before: before.trim(), name: said.includes("%") ? name : "", after: after.trim() };
}

/**
 * The entry's detail when it reads like a sentence: settings as `key=value`
 * and JSON stay in the entry's own window. What went wrong always shows.
 */
export function shownDetail(entry: LogEntry): string {
  const detail = entry.detail.trim();
  if (!detail) return "";
  if (toneOf(entry) !== "ok") return detail;
  // An upload's size, as people read sizes.
  const size = /^(?:chunked upload completed: )?(\d+) bytes$/.exec(detail);
  if (size) return formatBytes(Number(size[1]));
  return /^[[{]|\b[\w-]+=\S/.test(detail) ? "" : detail;
}

/** Who did it; share links are opened by people without an account. */
export function actorOf(entry: LogEntry): string {
  return entry.username || (entry.action.startsWith("share_link.") ? "A visitor" : "Someone");
}

// ----------------------------------------------------------------- runs

/** Entries of one run, newest first; a run of one is a plain row. */
export type Run = LogEntry[];

/** Entries further apart are separate events. */
const RUN_GAP_MS = 30 * 60_000;
/** Fewer than this stay rows of their own. */
const RUN_MIN = 3;

function runKey(entry: LogEntry): string {
  const step = entry.action.startsWith("ai.tool.");
  // Someone who guesses passwords tries many names.
  const guess = entry.action === "auth.login" && toneOf(entry) !== "ok";
  return [guess ? "" : (entry.userId ?? entry.username), step ? "ai.tool" : entry.action, step ? "" : toneOf(entry), startOf(entry.createdAt)].join("|");
}

function startOf(ts: number): number {
  const date = new Date(ts);
  return new Date(date.getFullYear(), date.getMonth(), date.getDate()).getTime();
}

/** The same thing done over and over by one person, folded. Newest first. */
export function runsOf(entries: readonly LogEntry[]): Run[] {
  const runs: Run[] = [];
  let open: { key: string; run: Run } | null = null;
  for (const entry of entries) {
    const key = runKey(entry);
    const last = open?.run[open.run.length - 1];
    if (open && last && open.key === key && last.createdAt - entry.createdAt <= RUN_GAP_MS) {
      open.run.push(entry);
      continue;
    }
    open = { key, run: [entry] };
    runs.push(open.run);
  }
  return runs.flatMap((run) => (run.length >= RUN_MIN ? [run] : run.map((entry) => [entry])));
}

function plural(thing: string): string {
  if (/[^aeiou]y$/.test(thing)) return `${thing.slice(0, -1)}ies`;
  return /(s|x|ch|sh)$/.test(thing) ? `${thing}es` : `${thing}s`;
}

/** "create the account %" → "create 3 accounts", when the phrase ends with one thing. */
function countedPhrase(phrase: string, count: number): string | null {
  const [named = "", unnamed] = phrase.split("/");
  const one = unnamed ?? named.replace(/\bthe ([a-z ]+?) %$/, "a $1");
  const parts = /^([a-z -]*?)\ban? ([a-z ]+)$/i.exec(one);
  if (!parts || /\b(of|in|for|with|to|from|by|who|what)\b/.test(parts[2]!)) return null;
  return `${parts[1]}${count} ${plural(parts[2]!)}`;
}

/** "RAST AI took 37 steps", "Uploaded 12 files", "Tried to sign in, 57 times". */
export function runTitle(run: Run): string {
  const first = run[0]!;
  if (first.action.startsWith("ai.tool.")) return `RAST AI took ${run.length} steps`;
  const phrase = basePhrase(first.action);
  const counted = phrase ? countedPhrase(phrase, run.length) : null;
  if (counted) {
    const done = toneOf(first) === "ok" ? past(counted) : `tried to ${counted}`;
    return done.charAt(0).toUpperCase() + done.slice(1);
  }
  const words = phrase ? sentence({ ...first, objectPath: "", objectId: "" }).before : plain(first.action);
  return `${words}, ${run.length} times`;
}

/** What a run was about: the steps RAST AI took most, or the first names. */
export function runDetail(run: Run): string {
  if (run[0]!.action.startsWith("ai.tool.")) {
    const counts = new Map<string, number>();
    for (const entry of run) counts.set(entry.action, (counts.get(entry.action) ?? 0) + 1);
    return [...counts]
      .sort((a, b) => b[1] - a[1])
      .slice(0, 3)
      .map(([action, count]) => `${past(basePhrase(action) ?? action)}${count > 1 ? ` ×${count}` : ""}`)
      .join(", ");
  }
  const names = [...new Set(run.map(nameOf).filter(Boolean))];
  return names.length ? `${names.slice(0, 3).join(", ")}${names.length > 3 ? ` and ${names.length - 3} more` : ""}` : "";
}

/** Who did the things of a run: one person, or the names that were tried. */
export function runActor(run: Run): string {
  const names = [...new Set(run.map(actorOf))];
  return names.length > 1 ? `${names[0]} and ${names.length - 1} more` : names[0]!;
}

// ----------------------------------------------------------------- days

/** "Today", "Yesterday", "Monday, 21 December". */
export function dayLabel(ts: number, now = Date.now()): string {
  const day = startOf(ts);
  const today = startOf(now);
  if (day === today) return "Today";
  const before = new Date(today);
  before.setDate(before.getDate() - 1);
  if (day === before.getTime()) return "Yesterday";
  const date = new Date(ts);
  const sameYear = date.getFullYear() === new Date(now).getFullYear();
  return date.toLocaleDateString(undefined, { weekday: "long", day: "numeric", month: "long", ...(sameYear ? {} : { year: "numeric" }) });
}

export { startOf as dayStart };
