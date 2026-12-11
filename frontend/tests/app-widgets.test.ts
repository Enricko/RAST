// Widgets that apps bring: ids, which ones a desktop shows, starter widgets for
// accounts that never chose their own, and widgets declared by packages.
import { test } from "node:test";
import assert from "node:assert/strict";
import type { AppDefinition } from "../src/core/app";
import { normalizeWidgets } from "../src/core/appearance";
import { packageWidgets, type PackageWindow } from "../src/core/package-apps";
import { MAX_WIDGETS, widgetAppId, type AppWidgetDefinition } from "../src/core/widgets";
import { containerSummary } from "../src/apps/applications/widgets";
import { MONITOR_WIDGETS } from "../src/apps/monitor/widgets";
import { availableWidgets, effectiveWidgets, shownWidgets } from "../src/shell/widgets";

const widget = (id: string, extra: Partial<AppWidgetDefinition> = {}): AppWidgetDefinition => ({
  id,
  title: id,
  description: "",
  mount: () => undefined,
  ...extra,
});

const app = (id: string, widgets: AppWidgetDefinition[] = []): AppDefinition =>
  ({ id, name: id, icon: "apps", description: "", widgets, mount: () => undefined }) as unknown as AppDefinition;

test("widget ids name their app; the older Resource Monitor ids belong to monitor", () => {
  assert.equal(widgetAppId("health"), "monitor");
  assert.equal(widgetAppId("network"), "monitor");
  assert.equal(widgetAppId("files:usage"), "files");
  assert.equal(widgetAppId("my-app2:orders"), "my-app2");
  for (const bad of ["", "files", "Files:usage", "files:", ":usage", "a:b:c", "-x:y", "x:-y", "files:us age", `${"a".repeat(41)}:x`, `a:${"b".repeat(33)}`]) {
    assert.equal(widgetAppId(bad), null, bad);
  }
});

test("saved layouts keep app widgets, drop malformed ids and duplicates, and stop at the cap", () => {
  const widgets = normalizeWidgets([
    { id: "health", x: 1, y: 0 },
    { id: "files:usage", x: 0.5, y: 2 },
    { id: "files:usage", x: 0, y: 0 },
    { id: "not a widget", x: 0, y: 0 },
    { id: 7, x: 0, y: 0 },
  ]);
  assert.deepEqual(widgets, [
    { id: "health", x: 1, y: 0 },
    { id: "files:usage", x: 0.5, y: 1 },
  ]);
  const many = Array.from({ length: MAX_WIDGETS + 3 }, (_, index) => ({ id: `app${index}:w`, x: 0, y: 0 }));
  assert.equal(normalizeWidgets(many).length, MAX_WIDGETS);
});

test("a desktop offers only the widgets of apps the account may open", () => {
  const monitor = app("monitor", MONITOR_WIDGETS);
  const files = app("files", [widget("files:usage")]);
  const available = availableWidgets([monitor, files, app("logs")]);
  assert.deepEqual(
    available.map((entry) => `${entry.app.id}/${entry.widget.id}`),
    ["monitor/health", "monitor/cpu-memory", "monitor/storage", "monitor/network", "files/files:usage"],
  );
  const layout = [
    { id: "files:usage", x: 0, y: 0 },
    { id: "backup:status", x: 1, y: 1 },
    { id: "health", x: 1, y: 0 },
  ];
  assert.deepEqual(
    shownWidgets(layout, available).map((item) => item.id),
    ["files:usage", "health"],
    "an uninstalled or forbidden app's widget is hidden, not dropped from the layout",
  );
});

test("accounts that never chose widgets get the starter widgets of the apps they may open", () => {
  const fresh = { widgets: [], widgetsCustomized: false };
  const withMonitor = availableWidgets([app("monitor", MONITOR_WIDGETS), app("files", [widget("files:usage")])]);
  assert.deepEqual(effectiveWidgets(fresh, withMonitor), [
    { id: "health", x: 1, y: 0 },
    { id: "cpu-memory", x: 1, y: 1 },
  ]);
  const withoutMonitor = availableWidgets([app("files", [widget("files:usage")])]);
  assert.deepEqual(effectiveWidgets(fresh, withoutMonitor), [], "no cards nobody chose for an app they cannot open");
  const own = { widgets: [{ id: "files:usage", x: 0.5, y: 0.5 }], widgetsCustomized: true };
  assert.deepEqual(effectiveWidgets(own, withMonitor), own.widgets);
  assert.deepEqual(effectiveWidgets({ widgets: [], widgetsCustomized: true }, withMonitor), [], "an emptied desktop stays empty");
});

test("package windows turn their manifest widgets into desktop widgets", () => {
  const window: PackageWindow = {
    appId: "shop",
    packageId: "shop",
    name: "Shop",
    description: "",
    version: "1.0.0",
    entry: "/api/appfiles/shop/1.0.0/1/app.js",
    styles: [],
    sdk: 1,
    widgets: [
      { name: "orders", title: "Orders", description: "New orders", addOnInstall: true },
      { name: "stock", title: "Stock" },
    ],
  };
  const widgets = packageWidgets(window);
  assert.deepEqual(
    widgets.map((item) => [item.id, item.title, item.description, item.addOnInstall ?? false]),
    [
      ["shop:orders", "Orders", "New orders", true],
      ["shop:stock", "Stock", "", false],
    ],
  );
  assert.deepEqual(packageWidgets({ ...window, web: "https://shop.example/" }), [], "a web page window has no widgets");
  assert.deepEqual(packageWidgets({ ...window, widgets: null }), []);
});

test("the Containers widget counts running containers and lists stopped ones by name", () => {
  const container = (name: string, state: string) => ({ name, state }) as never;
  const summary = containerSummary([container("web", "running"), container("db", "exited"), container("cache", "created")]);
  assert.equal(summary.running, 1);
  assert.equal(summary.total, 3);
  assert.deepEqual(
    summary.stopped.map((item: { name: string }) => item.name),
    ["cache", "db"],
  );
});
