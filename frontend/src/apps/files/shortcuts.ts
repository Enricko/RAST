// App shortcuts: small files that open a RAST app, like a Windows desktop
// shortcut or a Linux launcher.
//
// A shortcut is a freedesktop.org desktop entry (`Terminal.desktop`) whose
// `X-RAST-App` key names the app:
//
//   [Desktop Entry]
//   Type=Application
//   Name=Terminal
//   X-RAST-App=terminal
//
// The desktop and File Station show it with the app's icon, and opening it
// opens the app. It is an ordinary file otherwise: it can be renamed, moved,
// copied or deleted.

import type { ApiClient } from "../../core/api";
import type { AppDefinition } from "../../core/app";
import type { FileEntry } from "../../core/types";
import { validateFileName } from "./types";

export const SHORTCUT_EXTENSION = ".desktop";
/** Shortcut files are tiny; anything larger is not one of ours. */
const MAX_SHORTCUT_BYTES = 4096;
const APP_KEY = "X-RAST-App";
const APP_ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/;

/** True when the name looks like a shortcut file (`Name.desktop`). */
export function isShortcutName(name: string): boolean {
  return name.length > SHORTCUT_EXTENSION.length && name.toLowerCase().endsWith(SHORTCUT_EXTENSION);
}

/** A shortcut file entry worth reading (a small file with the right name). */
export function isShortcutEntry(entry: Pick<FileEntry, "kind" | "name" | "size">): boolean {
  return entry.kind === "file" && isShortcutName(entry.name) && entry.size <= MAX_SHORTCUT_BYTES;
}

/** The name shown for a shortcut: its file name without `.desktop`. */
export function shortcutLabel(name: string): string {
  return isShortcutName(name) ? name.slice(0, -SHORTCUT_EXTENSION.length) : name;
}

/** The file name of a new shortcut to `app`. */
export function shortcutFileName(app: Pick<AppDefinition, "id" | "name">): string {
  const cleaned = app.name
    // eslint-disable-next-line no-control-regex
    .replace(/[/\\\u0000-\u001f]/g, " ")
    .replace(/\s+/g, " ")
    .trim()
    .replace(/^\.+/, "")
    .slice(0, 120);
  const name = `${cleaned || app.id}${SHORTCUT_EXTENSION}`;
  return validateFileName(name) === null ? name : `${app.id}${SHORTCUT_EXTENSION}`;
}

/** The text of a shortcut file to `app`. */
export function shortcutText(app: Pick<AppDefinition, "id" | "name">): string {
  const name = app.name.replace(/[\r\n]+/g, " ").trim() || app.id;
  return ["[Desktop Entry]", "Type=Application", `Name=${name}`, `${APP_KEY}=${app.id}`, ""].join("\n");
}

/** The app a shortcut file opens, or null when the text is not a RAST shortcut. */
export function parseShortcut(text: string): string | null {
  let group = "";
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (line === "" || line.startsWith("#")) continue;
    if (line.startsWith("[") && line.endsWith("]")) {
      group = line.slice(1, -1).trim();
      continue;
    }
    if (group !== "Desktop Entry") continue;
    const equals = line.indexOf("=");
    if (equals <= 0) continue;
    if (line.slice(0, equals).trim() !== APP_KEY) continue;
    const id = line.slice(equals + 1).trim();
    return APP_ID_PATTERN.test(id) ? id : null;
  }
  return null;
}

interface Resolved {
  version: string;
  appId: string | null;
}

/**
 * Reads shortcut files once per version (size and modification time) and
 * remembers which app each opens.
 */
export class ShortcutResolver {
  private readonly known = new Map<string, Resolved>();
  private readonly reading = new Map<string, Promise<string | null>>();

  constructor(private readonly api: Pick<ApiClient, "get">) {}

  private static version(entry: Pick<FileEntry, "size" | "modifiedAt">): string {
    return `${entry.size}:${entry.modifiedAt}`;
  }

  /** The app id when this version of the file was read already (null: not a shortcut, undefined: not read yet). */
  peek(entry: Pick<FileEntry, "path" | "size" | "modifiedAt">): string | null | undefined {
    const hit = this.known.get(entry.path);
    return hit && hit.version === ShortcutResolver.version(entry) ? hit.appId : undefined;
  }

  /** Remember a shortcut written by this page (no need to read it back). */
  remember(entry: Pick<FileEntry, "path" | "size" | "modifiedAt">, appId: string): void {
    this.known.set(entry.path, { version: ShortcutResolver.version(entry), appId });
  }

  /** The app the shortcut opens, reading the file when needed; null when it is not a shortcut. */
  resolve(entry: FileEntry): Promise<string | null> {
    if (!isShortcutEntry(entry)) return Promise.resolve(null);
    const cached = this.peek(entry);
    if (cached !== undefined) return Promise.resolve(cached);
    const version = ShortcutResolver.version(entry);
    const key = `${entry.path}\n${version}`;
    const running = this.reading.get(key);
    if (running) return running;
    const read = this.api
      .get<{ content?: unknown; encoding?: unknown }>("/api/files/text", {
        path: entry.path,
        maxBytes: MAX_SHORTCUT_BYTES,
      })
      .then((payload) => (typeof payload?.content === "string" ? parseShortcut(payload.content) : null))
      .catch(() => null)
      .then((appId) => {
        this.known.set(entry.path, { version, appId });
        return appId;
      })
      .finally(() => this.reading.delete(key));
    this.reading.set(key, read);
    return read;
  }

  /** Forget files that are gone (keeps the cache small). */
  retain(paths: Iterable<string>): void {
    const keep = new Set(paths);
    for (const path of [...this.known.keys()]) {
      if (!keep.has(path)) this.known.delete(path);
    }
  }
}
