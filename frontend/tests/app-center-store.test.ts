import assert from "node:assert/strict";
import test from "node:test";

import {
  componentIcon,
  featuredPackage,
  installedSections,
  matchesQuery,
  parseView,
  publisherText,
  readyUpdates,
  sectionsEmpty,
  shortDescription,
  storeSections,
  toolCategory,
  waitingUpdates,
} from "../src/apps/packages/store";
import type { AppPackage, PackageView, ServerComponent } from "../src/apps/packages/types";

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

function component(id: string, extra: Partial<ServerComponent> = {}): ServerComponent {
  return {
    id,
    name: id,
    summary: "",
    about: "",
    usedBy: "",
    parts: [],
    installed: "none",
    version: null,
    packages: [],
    canInstall: true,
    jobId: null,
    ...extra,
  };
}

const update = { channel: "stable", from: "1.0.0", to: "1.1.0", revision: 1, replacesDefault: true, fromSystem: false };

test("saved and linked views map onto the store's pages", () => {
  assert.equal(parseView("home"), "home");
  assert.equal(parseView("updates"), "updates");
  // Views saved by the old App Center still open somewhere sensible.
  assert.equal(parseView("all"), "home");
  assert.equal(parseView("runtimes"), "tools");
  assert.equal(parseView("nonsense"), null);
  assert.equal(parseView(undefined), null);
});

test("developer tools are grouped into languages and build tools", () => {
  assert.equal(toolCategory(pkg("python")), "languages");
  assert.equal(toolCategory(pkg("flutter")), "languages");
  assert.equal(toolCategory(pkg("composer")), "build");
  assert.equal(toolCategory(pkg("gradle")), "build");
  assert.equal(toolCategory(pkg("postgresql")), "databases");
  assert.equal(toolCategory(pkg("something-new")), "other");
});

test("search matches every word, in any field", () => {
  assert.equal(matchesQuery("", "anything"), true);
  assert.equal(matchesQuery("vs code", "VS Code", "Code in the browser"), true);
  assert.equal(matchesQuery("code python", "VS Code", "Code in the browser"), false);
  assert.equal(matchesQuery("BROWSER", null, "Code in the browser"), true);
});

test("the store splits apps, tools and server components", () => {
  const agent: AppPackage = { id: "agent", name: "RAST AI", description: "", installed: false, removable: true };
  const files: AppPackage = { id: "files", name: "File Station", description: "", installed: true, removable: false };
  const agentPkg = pkg("ai-agent", { packageType: "app", appId: "agent", name: "RAST AI" });
  const vscode = pkg("code-server", { packageType: "app", name: "VS Code", installed: [{ version: "4.150.0.4" } as never] });
  const go = pkg("go", { name: "Go", description: "The Go toolchain" });
  const docker = component("docker", { name: "Docker Engine", installed: "all" });
  const ufw = component("ufw", { name: "Firewall" });

  const all = storeSections([agent, files], [agentPkg, vscode, go], [docker, ufw]);
  assert.deepEqual(all.apps.map((a) => a.id), ["agent"]);
  assert.deepEqual(all.builtIn.map((a) => a.id), ["files"]);
  // RAST AI's package shows on the RAST AI card, not on its own.
  assert.deepEqual(all.appPackages.map((p) => p.id), ["code-server"]);
  assert.deepEqual(all.tools.map((p) => p.id), ["go"]);
  assert.deepEqual(all.components.map((c) => c.id), ["docker", "ufw"]);

  const installed = installedSections(all);
  assert.deepEqual(installed.apps, []);
  assert.deepEqual(installed.appPackages.map((p) => p.id), ["code-server"]);
  assert.deepEqual(installed.tools, []);
  assert.deepEqual(installed.components.map((c) => c.id), ["docker"]);
  assert.equal(sectionsEmpty(installed), false);

  // The server's own MySQL is listed with what is installed; the app is not.
  const mysql = pkg("mysql", { name: "MySQL", packageType: "app", hostService: { name: "MySQL", running: true } as never });
  const withOwn = installedSections(storeSections([], [mysql, go], []));
  assert.deepEqual(withOwn.hostServices.map((p) => p.id), ["mysql"]);
  assert.deepEqual(withOwn.appPackages, []);
  assert.deepEqual(installed.hostServices, []);
  // Its update is one App Center installs, when apt has it.
  const waiting = pkg("mysql", { name: "MySQL", hostService: { name: "MySQL", source: "apt", version: "8.4.8", update: "8.4.13.1" } as never });
  const byHand = pkg("mysql", { name: "MySQL", hostService: { name: "MySQL", source: "manual", version: "8.4.8", update: "8.4.13.1" } as never });
  assert.deepEqual(readyUpdates([waiting, go]).map((p) => p.id), ["mysql"]);
  assert.deepEqual(readyUpdates([byHand, mysql]), []);

  // One search covers every page.
  const found = storeSections([agent, files], [agentPkg, vscode, go], [docker, ufw], "go toolchain");
  assert.deepEqual(found.tools.map((p) => p.id), ["go"]);
  assert.equal(found.components.length, 0);
  assert.equal(sectionsEmpty(found), false);
  const none = storeSections([agent, files], [agentPkg, vscode, go], [docker, ufw], "zzz");
  assert.equal(sectionsEmpty(none), true);
});

test("only verified updates count as ready; detected releases wait", () => {
  const ready = pkg("go", { name: "Go", installed: [{ version: "1.0.0" } as never], updates: [update], updateState: "ready" });
  const waiting = pkg("python", {
    name: "Python",
    installed: [{ version: "3.14.10" } as never],
    updateState: "detected",
    detected: [{ version: "3.14.11" } as never],
  });
  const fresh = pkg("php", { name: "PHP" });
  assert.deepEqual(readyUpdates([waiting, ready, fresh]).map((p) => p.id), ["go"]);
  assert.deepEqual(waitingUpdates([waiting, ready, fresh]).map((p) => p.id), ["python"]);
});

test("the banner shows an update first, then an app to try", () => {
  const vscode = pkg("code-server", { packageType: "app", installed: [{ version: "1" } as never], versions: [{ version: "1" } as never] });
  const emulator = pkg("android-emulator", { packageType: "app", versions: [{ version: "0.1.0" } as never] });
  const agent = pkg("ai-agent", { packageType: "app", installed: [{ version: "1" } as never], updates: [update] });
  assert.equal(featuredPackage([vscode, emulator])?.id, "android-emulator");
  assert.equal(featuredPackage([vscode, emulator, agent])?.id, "ai-agent");
  assert.equal(featuredPackage([vscode])?.id, "code-server");
  assert.equal(featuredPackage([pkg("go")]), null);
});

test("card text is short and names who makes the package", () => {
  assert.equal(shortDescription("VS Code in the browser. Runs on the server."), "VS Code in the browser.");
  const long = shortDescription("word ".repeat(60), 40);
  assert.ok(long.length <= 41);
  assert.ok(long.endsWith("…"));
  assert.equal(publisherText(pkg("go")), "RAST");
  assert.equal(
    publisherText(pkg("tool", { official: false, source: "github" as never, sourceRepo: "someone/tool" })),
    "someone/tool",
  );
});

test("server components get their own marks", () => {
  assert.equal(componentIcon("docker"), "docker");
  assert.equal(componentIcon("ufw"), "shield");
  assert.equal(componentIcon("intel-microcode"), "cpu");
  assert.equal(componentIcon("libreoffice"), "file");
  assert.equal(componentIcon("other"), "box");
});
