// Desktop widget ids (shared by the appearance service and the widget host;
// no DOM here). The server checks the same rules (src/appearance/mod.rs).

/** Resource Monitor's widget ids from before apps brought their own. */
export const LEGACY_WIDGET_IDS: ReadonlyArray<string> = ["health", "cpu-memory", "storage", "network"];
/** Most widgets on one desktop (the server allows the same). */
export const MAX_WIDGETS = 12;

const TOKEN = /^[a-z0-9][a-z0-9-]*$/;

/**
 * The app a widget id belongs to (`monitor` for the older ids, the part
 * before `:` for `<app id>:<name>`), or null when it is not a widget id.
 */
export function widgetAppId(id: string): string | null {
  if (LEGACY_WIDGET_IDS.includes(id)) return "monitor";
  const parts = id.split(":");
  if (parts.length !== 2) return null;
  const [app, name] = parts as [string, string];
  if (app.length > 40 || name.length > 32 || !TOKEN.test(app) || !TOKEN.test(name)) return null;
  return app;
}
