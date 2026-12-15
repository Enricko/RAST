// Tabs that apps add to each web app's page in Web Apps: which ones a package
// declares, which ones an account sees, and how their ids look.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { AppDefinition } from "../src/core/app";
import { packageAppDefinition, packageWebAppTabs, type PackageWindow } from "../src/core/package-apps";
import { isWebAppTabId, isWebAppTabName, MAX_WEB_APP_TABS, webAppTabsOf, type WebAppTabDefinition } from "../src/core/web-app-tabs";

const packageWindow = (extra: Partial<PackageWindow> = {}): PackageWindow => ({
  appId: "backups",
  packageId: "backups",
  name: "Backups",
  description: "",
  version: "1.2.0",
  entry: "/api/appfiles/backups/1.2.0/1/ui/app.js",
  styles: [],
  sdk: 1,
  ...extra,
});

const app = (id: string, webAppTabs: WebAppTabDefinition[] = []): AppDefinition =>
  ({ id, name: id, icon: "package", description: "", webAppTabs, mount: () => undefined }) as unknown as AppDefinition;

const tab = (appId: string, name: string): WebAppTabDefinition => ({ id: `${appId}:${name}`, appId, title: name, mount: () => undefined });

test("a package's tabs are named after their app, in the manifest's order", () => {
  const tabs = packageWebAppTabs(packageWindow({ webAppTabs: [{ name: "runs", title: " Backups " }, { name: "restore-2", title: "Restore" }] }));
  assert.deepEqual(
    tabs.map(({ id, appId, title, version }) => ({ id, appId, title, version })),
    [
      { id: "backups:runs", appId: "backups", title: "Backups", version: "1.2.0" },
      { id: "backups:restore-2", appId: "backups", title: "Restore", version: "1.2.0" },
    ],
  );
  const definition = packageAppDefinition(packageWindow({ webAppTabs: [{ name: "runs", title: "Backups" }] }));
  assert.deepEqual(definition.webAppTabs?.map((one) => one.id), ["backups:runs"]);
  assert.equal(packageAppDefinition(packageWindow()).webAppTabs, undefined);
});

test("tabs the manifest would refuse are left out, and no more than two show", () => {
  const tabs = packageWebAppTabs(
    packageWindow({
      webAppTabs: [
        { name: "Runs", title: "Upper case" },
        { name: "runs", title: "  " },
        { name: "-runs", title: "Leading dash" },
        { name: "runs", title: "Runs" },
        { name: "runs", title: "Twice" },
        { name: "logs", title: "Logs" },
        { name: "more", title: "More" },
        null as unknown as { name: string; title: string },
      ],
    }),
  );
  assert.deepEqual(tabs.map((one) => one.id), ["backups:runs", "backups:logs"]);
  assert.equal(tabs.length, MAX_WEB_APP_TABS);
  // A web page window reaches nothing of RAST: it adds no tabs.
  assert.deepEqual(packageWebAppTabs(packageWindow({ web: "/apps/backups/", webAppTabs: [{ name: "runs", title: "Runs" }] })), []);
  assert.deepEqual(packageWebAppTabs(packageWindow({ webAppTabs: null })), []);
});

test("an account sees the tabs of the apps it may open, each once and only from its own app", () => {
  const backups = app("backups", [tab("backups", "runs"), tab("backups", "runs")]);
  const uptime = app("uptime", [tab("uptime", "checks"), tab("backups", "fake")]);
  assert.deepEqual(webAppTabsOf([backups, app("files"), uptime]).map((one) => one.id), ["backups:runs", "uptime:checks"]);
  assert.deepEqual(webAppTabsOf([uptime]).map((one) => one.id), ["uptime:checks"]);
  assert.deepEqual(webAppTabsOf([]), []);
});

test("tab names and ids have one shape", () => {
  for (const good of ["pro", "a", "backups-2", "0day"]) assert.equal(isWebAppTabName(good), true, good);
  for (const bad of ["", "Pro", "-pro", "p ro", "p:ro", "a".repeat(33), 7, null]) assert.equal(isWebAppTabName(bad), false, String(bad));
  for (const good of ["pro:pro", "my-app2:runs"]) assert.equal(isWebAppTabId(good), true, good);
  for (const bad of ["overview", "pro:", ":pro", "Pro:pro", "pro:Pro", "a:b:c", `pro:${"a".repeat(33)}`]) assert.equal(isWebAppTabId(bad), false, bad);
});
