import assert from "node:assert/strict";
import test from "node:test";

import {
  appTileLine,
  compareVersions,
  filterApps,
  filterPackages,
  groupByChannel,
  hostComing,
  hostInstallText,
  hostServiceDetails,
  hostServiceText,
  hostUpdate,
  hostUpdateText,
  installedLabel,
  isAppPackage,
  jobCancellable,
  jobFraction,
  linkLabel,
  monogram,
  onAppTiles,
  packageOfApp,
  someOf,
  sortForTiles,
  splitPackages,
  statusLine,
  suggestedVersion,
  systemSourceLabel,
  systemWideText,
  tileState,
  updateSummary,
  upToDateText,
  versionOptionLabel,
  worksWithNote,
} from "../src/apps/packages/format";
import type { AppPackage, HostService, PackageView, VersionChoice } from "../src/apps/packages/types";

function choice(version: string, extra: Partial<VersionChoice> = {}): VersionChoice {
  return {
    version,
    revision: 1,
    channel: version.split(".").slice(0, 2).join("."),
    prerelease: false,
    compatible: true,
    targets: ["linux-x86_64"],
    bundled: [],
    extensions: [],
    executables: [],
    ...extra,
  };
}

function pkg(id: string, extra: Partial<PackageView> = {}): PackageView {
  return {
    id,
    packageType: "runtime",
    name: id,
    description: "",
    publisher: { id: "rast", name: "RAST" },
    source: "official",
    official: true,
    verification: { kind: "signed-catalog", label: "", detail: "" },
    inCatalog: true,
    installed: [],
    defaultExecutables: [],
    versions: [],
    unsupported: [],
    updates: [],
    detected: [],
    updateState: "none",
    consumers: [],
    ...extra,
  };
}

test("an app's package shows on the app's tile", () => {
  const agent: AppPackage = { id: "agent", name: "RAST AI", description: "", installed: true, removable: true };
  const files: AppPackage = { id: "files", name: "File Station", description: "", installed: true, removable: false };
  const available = pkg("ai-agent", { packageType: "app", appId: "agent", versions: [choice("1.0.0")] });
  const runtime = pkg("go");
  assert.equal(packageOfApp(agent, [runtime, available])?.id, "ai-agent");
  assert.equal(packageOfApp(files, [runtime, available]), undefined);
  assert.deepEqual([...onAppTiles([agent, files], [runtime, available])], ["ai-agent"]);
  // In a view without the app's tile (Updates), the package keeps its own.
  assert.deepEqual([...onAppTiles([], [runtime, available])], []);

  assert.equal(appTileLine(files), "Built-in app");
  assert.equal(appTileLine(agent), "Optional app");
  assert.equal(appTileLine(agent, available), "1.0.0 available");
  const installed = pkg("ai-agent", { appId: "agent", installed: [{ version: "1.0.0", isDefault: true } as never] });
  assert.equal(appTileLine(agent, installed), "Version 1.0.0");
  const update = pkg("ai-agent", {
    appId: "agent",
    installed: [{ version: "1.0.0", isDefault: true } as never],
    updates: [{ channel: "stable", from: "1.0.0", to: "1.1.0", revision: 1, replacesDefault: true, fromSystem: false }],
  });
  assert.equal(appTileLine(agent, update), "1.0.0 → 1.1.0");
  assert.equal(tileState(update).action, "update");
});

test("views filter installed packages and packages with updates", () => {
  const installed = pkg("go", { installed: [{ version: "1.26.11" } as never], updateState: "ready" });
  const detectedOnly = pkg("python", { installed: [{ version: "3.14.10" } as never], updateState: "detected" });
  const fresh = pkg("php", { description: "PHP CLI" });
  const all = [installed, detectedOnly, fresh];
  assert.deepEqual(filterPackages(all, "all").map((p) => p.id), ["go", "python", "php"]);
  assert.deepEqual(filterPackages(all, "installed").map((p) => p.id), ["go", "python"]);
  assert.deepEqual(filterPackages(all, "updates").map((p) => p.id), ["go", "python"]);
  assert.deepEqual(filterPackages(all, "all", "cli").map((p) => p.id), ["php"]);
});

test("ready updates and detected upstream versions are described differently", () => {
  const ready = pkg("go", {
    updateState: "ready",
    updates: [{ channel: "1.26", from: "1.26.10", to: "1.26.11", revision: 1, replacesDefault: true, fromSystem: false }],
  });
  assert.deepEqual(updateSummary(ready), { kind: "ready", text: "Update ready: 1.26.10 → 1.26.11" });
  const detected = pkg("go", {
    updateState: "detected",
    detected: [{ version: "1.26.12", channel: "1.26", state: "verifying", detail: "", detectedAt: "", source: "catalog" }],
  });
  assert.equal(updateSummary(detected).kind, "detected");
  assert.match(updateSummary(detected).text, /New upstream 1\.26\.12 detected — being verified/);
  assert.equal(updateSummary(pkg("x")).kind, "none");
});

test("version picker groups by channel and suggests the newest stable compatible version", () => {
  const versions = [
    choice("3.15.0rc1", { channel: "3.15", prerelease: true }),
    choice("3.14.10", { installedRevision: 1 }),
    choice("3.13.18"),
    choice("3.12.1", { compatible: false, reason: "Requires glibc 2.40" }),
  ];
  assert.deepEqual(groupByChannel(versions).map((g) => g.channel), ["3.15", "3.14", "3.13", "3.12"]);
  assert.equal(suggestedVersion(pkg("python", { versions }))?.version, "3.13.18");
  assert.equal(versionOptionLabel(versions[0]!), "3.15.0rc1 · pre-release");
  assert.equal(versionOptionLabel(versions[1]!), "3.14.10 · installed");
  assert.equal(versionOptionLabel(versions[3]!), "3.12.1 · unavailable");
  assert.equal(versionOptionLabel(choice("3.14.10", { revision: 2, installedRevision: 1 })), "3.14.10 · rev 2 · installed (older revision)");
});

test("progress fraction is bounded and monograms are short", () => {
  assert.equal(jobFraction(5, 10), 0.5);
  assert.equal(jobFraction(20, 10), 1);
  assert.equal(jobFraction(3, 0), 0);
  assert.equal(monogram("Node.js", "nodejs"), "JS");
  assert.equal(monogram("Example Tool"), "Ex");
});

test("a runtime the system already has counts as installed and can be updated", () => {
  const system = {
    command: "php",
    path: "/usr/bin/php",
    realPath: "/usr/bin/php8.5",
    version: "8.5.4",
    versionCommand: "php -n --version",
    output: "PHP 8.5.4 (cli)",
    source: "apt",
    sourcePackage: "php8.5-cli",
    onPath: true,
    detectedAt: 0,
  };
  const php = pkg("php", {
    system,
    updateState: "ready",
    updates: [{ channel: "8.5", from: "8.5.4", to: "8.5.12", revision: 1, replacesDefault: true, fromSystem: true }],
  });
  const go = pkg("go");
  assert.deepEqual(filterPackages([php, go], "installed").map((p) => p.id), ["php"]);
  assert.deepEqual(updateSummary(php), { kind: "ready", text: "Update ready: 8.5.4 (system) → 8.5.12" });
  assert.equal(systemSourceLabel(system), "apt · php8.5-cli");
  assert.equal(systemSourceLabel({ source: "manual", sourcePackage: null }), "manual install");
  assert.equal(systemSourceLabel({ source: "snap" }), "snap");
});

test("each tile offers one action with one short line", () => {
  const system = {
    command: "php",
    path: "/usr/bin/php",
    realPath: "/usr/bin/php8.5",
    version: "8.5.4",
    versionCommand: "php -n --version",
    output: "",
    source: "apt",
    onPath: true,
    detectedAt: 0,
  };
  const update = pkg("php", {
    system,
    versions: [choice("8.5.12")],
    updates: [{ channel: "8.5", from: "8.5.4", to: "8.5.12", revision: 1, replacesDefault: true, fromSystem: true }],
  });
  assert.deepEqual(tileState(update), { action: "update", subtitle: "8.5.4 → 8.5.12", version: "8.5.12", makeDefault: true });
  assert.deepEqual(statusLine(update), { kind: "update", text: "Update available: 8.5.4 (system) → 8.5.12" });

  const fresh = pkg("go", { versions: [choice("1.27.4"), choice("1.26.11")] });
  assert.deepEqual(tileState(fresh), { action: "install", subtitle: "1.27.4", version: "1.27.4", makeDefault: true });
  assert.deepEqual(statusLine(fresh), { kind: "available", text: "Not installed" });

  const current = pkg("nodejs", {
    installed: [{ version: "22.23.5", isDefault: true, channel: "22" } as never, { version: "24.22.3", isDefault: false } as never],
    versions: [choice("26.13.1", { channel: "26" }), choice("22.23.5", { channel: "22", installedRevision: 1 })],
    latest: choice("26.13.1", { channel: "26" }),
  });
  assert.deepEqual(tileState(current), { action: "installed", subtitle: "22.23.5 +1" });
  assert.equal(upToDateText(current), "Up to date in 22");
  assert.deepEqual(statusLine(current), { kind: "installed", text: "Installed · up to date in 22" });
  assert.equal(statusLine(pkg("n", { ...current, versions: current.versions.map((v) => ({ ...v, channelLabel: `Node.js ${v.channel}` })) })).text, "Installed · up to date in Node.js 22");

  const systemOnly = pkg("python", { system: { ...system, command: "python3", version: "3.14.4" }, versions: [choice("3.14.4", { channel: "3.14" })], latest: choice("3.14.4", { channel: "3.14" }) });
  assert.equal(installedLabel(systemOnly), "3.14.4 · System");
  assert.deepEqual(statusLine(systemOnly), { kind: "installed", text: "Installed (system) · up to date" });

  const empty = pkg("lua", { unavailableReason: "No verified version is published in the catalog yet." });
  assert.deepEqual(tileState(empty), { action: "unavailable", subtitle: "Not available" });
  assert.equal(statusLine(empty).kind, "unavailable");
  // Third-party packages are installed release by release, never from the tile.
  assert.equal(tileState(pkg("tool", { official: false, versions: [choice("1.0.0")] })).action, "none");
});

test("the server's own MySQL installs and updates like a runtime, for every account and root", () => {
  const own: HostService = {
    name: "MySQL",
    path: "/usr/sbin/mysqld",
    version: "8.4.8",
    source: "apt",
    sourcePackage: "mysql-server-core",
    running: true,
    port: 3306,
    update: "8.4.13.1",
    automaticUpdates: true,
    detectedAt: 0,
  };
  const app = { name: "MySQL", packageType: "app", versions: [choice("8.4.13.1", { channel: "8.4" })], latest: choice("8.4.13.1", { channel: "8.4" }) };
  const old = pkg("mysql", { ...app, hostService: own });
  assert.deepEqual(hostUpdate(old), { from: "8.4.8", to: "8.4.13.1" });
  assert.deepEqual(tileState(old), { action: "update", subtitle: "8.4.8 → 8.4.13.1", version: "8.4.13.1", server: true });
  assert.deepEqual(statusLine(old), { kind: "update", text: "Update available: 8.4.8 → 8.4.13.1" });
  assert.equal(hostServiceText(own), "This server runs MySQL 8.4.8");
  assert.equal(hostServiceDetails(own), "apt · mysql-server-core · port 3306");
  // What the person agrees to: the backup first, a few minutes away, one way.
  const asked = hostUpdateText(own);
  for (const part of ["first saves every database", "8.4.13.1", "stops for a few minutes", "restore the backup"]) assert.ok(asked.includes(part), part);

  const now = { ...own, version: "8.4.13.1", update: null };
  const newest = pkg("mysql", { ...app, hostService: now });
  assert.equal(hostUpdate(newest), null);
  assert.deepEqual(tileState(newest), { action: "installed", subtitle: "8.4.13.1 · System", server: true });
  assert.deepEqual(statusLine(newest), { kind: "installed", text: "Installed for the whole server · up to date" });
  assert.equal(installedLabel(newest), null, "the app for each account is not installed");
  assert.equal(hostServiceDetails(now), "apt · mysql-server-core · port 3306 · kept up to date by the server");
  // Out, and not in the server's package sources yet.
  assert.equal(hostComing(newest), null);
  assert.equal(hostComing({ ...newest, latest: choice("8.4.14") }), "8.4.14");
  assert.equal(hostComing({ ...old, latest: choice("8.4.14") }), null, "an update is there already");

  // With the app installed too, the tile opens the app; the server's update comes first.
  const both = pkg("mysql", { ...newest, installed: [{ version: "8.4.13.1", isDefault: true, channel: "8.4" } as never] });
  assert.deepEqual(tileState(both), { action: "installed", subtitle: "8.4.13.1" });
  assert.equal(tileState({ ...both, hostService: own }).server, true);

  // A server without one: its package sources bring it.
  const offer = { name: "MySQL", version: "8.4.13.1", package: "mysql-server" };
  const none = pkg("mysql", { ...app, hostOffer: offer });
  assert.deepEqual(tileState(none), { action: "install", subtitle: "8.4.13.1", version: "8.4.13.1", server: true });
  assert.ok(hostInstallText(offer).startsWith("One MySQL for the whole server"));
  // Without apt, Install is the app for each account.
  assert.deepEqual(tileState(pkg("mysql", app)), { action: "install", subtitle: "8.4.13.1", version: "8.4.13.1", makeDefault: true });

  // Stopped, of an unknown version, or set up by hand (nothing App Center updates).
  const stopped = { ...now, running: false, port: null, version: null };
  assert.equal(hostServiceText(stopped), "This server has MySQL");
  assert.equal(statusLine({ ...newest, hostService: stopped }).text, "Installed for the whole server · up to date · stopped");
  assert.equal(hostServiceDetails({ ...now, automaticUpdates: false }), "apt · mysql-server-core · port 3306 · up to date");
  const manual = { ...own, source: "manual", sourcePackage: null };
  assert.equal(hostServiceDetails(manual), "manual install · port 3306");
  assert.equal(hostUpdate({ hostService: manual }), null);
  assert.equal(tileState({ ...old, hostService: manual }).action, "installed");

  // phpMyAdmin's page says which databases it opens.
  const phpmyadmin = pkg("phpmyadmin", { name: "phpMyAdmin", packageType: "app", versions: [choice("5.2.3")] });
  assert.equal(worksWithNote(phpmyadmin, [newest, phpmyadmin]), "Opens the databases of your MySQL app and, for administrators, of this server's own MySQL 8.4.13.1.");
  assert.equal(worksWithNote(phpmyadmin, [pkg("mysql")]), null);
  assert.equal(worksWithNote(pkg("go"), [newest]), null);
  assert.deepEqual(statusLine(phpmyadmin), { kind: "available", text: "Not installed" });
});

test("versions compare by their numbers", () => {
  assert.ok(compareVersions("8.4.14", "8.4.13.1") > 0);
  assert.ok(compareVersions("8.4.9", "8.4.13") < 0);
  assert.equal(compareVersions("8.4.13", "8.4.13.0"), 0);
});

test("tiles list updates first, then installed, then the rest", () => {
  const a = pkg("a", { name: "Alpha" });
  const b = pkg("b", { name: "Beta", installed: [{ version: "1" } as never] });
  const c = pkg("c", { name: "Gamma", updates: [{ channel: "1", from: "1", to: "2", revision: 1, replacesDefault: true, fromSystem: false }] });
  const d = pkg("d", { name: "Delta" });
  assert.deepEqual(sortForTiles([a, b, c, d]).map((p) => p.id), ["c", "b", "a", "d"]);
  assert.equal(linkLabel("https://www.python.org/downloads/"), "python.org");
  assert.equal(linkLabel("not a url"), "not a url");
});

test("an install can be cancelled until it moves into place", () => {
  for (const m of ["Queued: install 8.5.12", "Downloading 3.0 MB of 30.0 MB", "Extracting (120 files)", "Checking executables", "Verified SHA-256 and size"]) {
    assert.equal(jobCancellable(m), true, m);
  }
  for (const m of ["Moving into place", "Recording installation", "Making it the RAST default"]) {
    assert.equal(jobCancellable(m), false, m);
  }
});

test("sudo and services follow the system-wide links", () => {
  const terminal = { command: "php", source: "package-center", version: "8.5.12", path: "/var/lib/rast/packages/bin/php" };
  const system = {
    command: "php", path: "/usr/bin/php", realPath: "/usr/bin/php8.5", version: "8.5.4", versionCommand: "php -n --version",
    output: "PHP 8.5.4", source: "apt", sourcePackage: "php8.5-cli", onPath: true, detectedAt: 0,
  };
  const p = pkg("php", { defaultVersion: "8.5.12", terminal, system });
  const links = { enabled: true, linked: ["php"], pending: [], displaced: [], directory: "/usr/local/bin", watcher: true };
  assert.deepEqual(systemWideText(p, links), { text: "run 8.5.12", sub: "Linked in /usr/local/bin" });
  assert.equal(systemWideText(p, { ...links, enabled: false })?.text, "run the system 8.5.4");
  assert.equal(systemWideText(p, { ...links, linked: [], watcher: false })?.text, "Not linked yet");
  assert.equal(systemWideText(p, { ...links, linked: [] })?.text, "Linking…");
  assert.equal(systemWideText(pkg("php", { defaultVersion: null, terminal, system }), links), null, "no App Center default");
  assert.equal(systemSourceLabel({ source: "manual", sourcePackage: null, displaced: true }), "manual install · moved aside");
});

test("RAST apps: Installed hides uninstalled ones, Updates has none, search matches name and description", () => {
  const apps: AppPackage[] = [
    { id: "files", name: "File Station", description: "Browse files.", installed: true, removable: false },
    { id: "applications", name: "Docker", description: "Docker containers.", installed: false, removable: true },
    { id: "backup", name: "Backup Center", description: "Back up data.", installed: true, removable: true },
  ];
  assert.deepEqual(filterApps(apps, "installed", "").map((a) => a.id), ["files", "backup"]);
  assert.deepEqual(filterApps(apps, "all", "").map((a) => a.id), ["files", "applications", "backup"]);
  assert.deepEqual(filterApps(apps, "updates", ""), []);
  assert.deepEqual(filterApps(apps, "all", "docker").map((a) => a.id), ["applications"]);
  assert.deepEqual(filterApps(apps, "installed", "docker"), []);
});

// ---------------------------------------------------------------- package icons

import { packageIconDataUrl } from "../src/apps/packages/format";

test("package icons become safe data URLs and reject untrusted payloads", () => {
  const svg = btoa('<svg xmlns="http://www.w3.org/2000/svg"><circle r="4"/></svg>');
  assert.equal(
    packageIconDataUrl({ mediaType: "image/svg+xml", data: svg }),
    `data:image/svg+xml;base64,${svg}`,
  );
  const png = btoa("fake-png");
  assert.equal(packageIconDataUrl({ mediaType: "image/png", data: png }), `data:image/png;base64,${png}`);
  // Unknown types, script-capable types, bad/empty/oversized base64 and junk are refused.
  assert.equal(packageIconDataUrl({ mediaType: "text/html", data: png }), null);
  assert.equal(packageIconDataUrl({ mediaType: "image/svg+xml", data: "<svg/>" }), null);
  assert.equal(packageIconDataUrl({ mediaType: "image/png", data: "" }), null);
  assert.equal(packageIconDataUrl({ mediaType: "image/png", data: "a".repeat(96 * 1024 + 4) }), null);
  assert.equal(packageIconDataUrl(null), null);
});

test("app packages (Code Editor, Craft apps) group with Apps while runtimes stay in Runtimes", () => {
  const agent: AppPackage = { id: "agent", name: "RAST AI", description: "", installed: true, removable: true };
  const files: AppPackage = { id: "files", name: "File Station", description: "", installed: true, removable: false };
  const aiPkg = pkg("ai-agent", { packageType: "app", appId: "agent", name: "RAST AI", installed: [{ version: "1.9.0" } as never], updateState: "ready", updates: [{ channel: "stable", from: "1.9.0", to: "1.10.0", revision: 1, replacesDefault: true, fromSystem: false }] });
  const codeEditor = pkg("code-editor", { packageType: "app", appId: "code", name: "Code Editor", versions: [choice("1.0.0")] });
  const wordcraft = pkg("wordcraft", { packageType: "app", appId: "wordcraft", name: "WordCraft", installed: [{ version: "0.19.1" } as never] });
  const go = pkg("go", { packageType: "runtime", name: "Go", installed: [{ version: "1.27.4" } as never] });
  const php = pkg("php", { packageType: "runtime", name: "PHP CLI" });
  const all = [aiPkg, codeEditor, wordcraft, go, php];

  assert.equal(isAppPackage(codeEditor), true);
  assert.equal(isAppPackage(go), false);

  // All Packages: RAST AI stays on its RAST app tile; WordCraft + Code Editor go to appPackages; Go + PHP go to runtimes.
  const allSplit = splitPackages([agent, files], all, "all", "");
  assert.deepEqual(allSplit.appPackages.map((p) => p.id), ["wordcraft", "code-editor"]);
  assert.deepEqual(allSplit.runtimes.map((p) => p.id), ["go", "php"]);

  // Installed: only installed app packages (WordCraft) and installed runtimes (Go).
  const instSplit = splitPackages([agent, files], all, "installed", "");
  assert.deepEqual(instSplit.appPackages.map((p) => p.id), ["wordcraft"]);
  assert.deepEqual(instSplit.runtimes.map((p) => p.id), ["go"]);

  // Updates: no Apps section, so packages with updates (including ai-agent) appear in the single updates list.
  const updSplit = splitPackages([], all, "updates", "");
  assert.deepEqual(updSplit.appPackages, []);
  assert.deepEqual(updSplit.runtimes.map((p) => p.id), ["ai-agent"]);

  // Search for Code Editor finds it in appPackages and leaves runtimes empty.
  const searchSplit = splitPackages([], all, "all", "code editor");
  assert.deepEqual(searchSplit.appPackages.map((p) => p.id), ["code-editor"]);
  assert.deepEqual(searchSplit.runtimes, []);
});

test("a few names of many", () => {
  assert.equal(someOf(["VS Code"]), "VS Code");
  assert.equal(someOf(["VS Code", "RAST AI"]), "VS Code and RAST AI");
  // One more fits in the room that "and 1 more" takes.
  assert.equal(someOf(["VS Code", "RAST AI", "Mail"]), "VS Code, RAST AI and Mail");
  assert.equal(someOf(["VS Code", "RAST AI", "Mail", "Notes"]), "VS Code, RAST AI and 2 more");
});
