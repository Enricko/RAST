// Explorer-style behaviour for File Station that needs no DOM: type labels,
// sorting by type, back/forward history, the clipboard shared by every File
// Station window, drag-and-drop effects, Quick access pins and new names.

import type { FileEntry, FileRoot } from "../../core/types";
import { baseName, extension, joinPath, parentPath } from "./types";

export type ExplorerView = "details" | "list" | "medium" | "large" | "columns" | "gallery";
export type ExplorerSortKey = "name" | "size" | "modified" | "type";

export const EXPLORER_VIEWS: Array<{ id: ExplorerView; label: string; icon: string; shortcut: string }> = [
  { id: "large", label: "Large icons", icon: "largeIcons", shortcut: "Ctrl+Shift+2" },
  { id: "medium", label: "Medium icons", icon: "grid", shortcut: "Ctrl+Shift+3" },
  { id: "list", label: "List", icon: "list", shortcut: "Ctrl+Shift+5" },
  { id: "details", label: "Details", icon: "details", shortcut: "Ctrl+Shift+6" },
  { id: "columns", label: "Columns", icon: "columns", shortcut: "Ctrl+Shift+7" },
  { id: "gallery", label: "Gallery", icon: "gallery", shortcut: "Ctrl+Shift+8" },
];

/** The view a file dialog can have: a folder at a time, as a list or icons. */
export function pickView(view: ExplorerView): ExplorerView {
  return view === "columns" || view === "gallery" ? "details" : view;
}

/** The view a stored preference names; the old "list"/"grid" values map over. */
export function parseView(value: unknown): ExplorerView {
  const known = EXPLORER_VIEWS.find((view) => view.id === value);
  if (known) return known.id;
  if (value === "grid") return "medium";
  return "details";
}

const TYPE_NAMES: Record<string, string> = {
  txt: "Text Document",
  md: "Markdown File",
  log: "Log File",
  pdf: "PDF Document",
  doc: "Word Document",
  docx: "Word Document",
  odt: "OpenDocument Text",
  xls: "Excel Worksheet",
  xlsx: "Excel Worksheet",
  ods: "OpenDocument Spreadsheet",
  csv: "CSV File",
  ppt: "PowerPoint Presentation",
  pptx: "PowerPoint Presentation",
  zip: "Compressed (zipped) Folder",
  tar: "TAR Archive",
  gz: "GZ Archive",
  tgz: "TGZ Archive",
  "7z": "7-Zip Archive",
  rar: "RAR Archive",
  png: "PNG Image",
  jpg: "JPEG Image",
  jpeg: "JPEG Image",
  gif: "GIF Image",
  webp: "WebP Image",
  svg: "SVG Image",
  bmp: "Bitmap Image",
  ico: "Icon",
  mp3: "MP3 Audio",
  wav: "WAV Audio",
  flac: "FLAC Audio",
  ogg: "OGG Audio",
  mp4: "MP4 Video",
  mkv: "MKV Video",
  mov: "QuickTime Video",
  webm: "WebM Video",
  avi: "AVI Video",
  html: "HTML Document",
  htm: "HTML Document",
  css: "CSS Stylesheet",
  js: "JavaScript File",
  ts: "TypeScript File",
  json: "JSON File",
  xml: "XML Document",
  yaml: "YAML File",
  yml: "YAML File",
  toml: "TOML File",
  sh: "Shell Script",
  py: "Python File",
  rs: "Rust File",
  go: "Go File",
  java: "Java File",
  c: "C Source File",
  cpp: "C++ Source File",
  h: "C Header File",
  sql: "SQL File",
  iso: "Disc Image File",
  exe: "Application",
  deb: "Debian Package",
};

/** What Explorer would show in the Type column ("PNG Image", "File folder"). */
export function typeLabel(entry: Pick<FileEntry, "kind" | "name">): string {
  if (entry.kind === "dir") return "File folder";
  const ext = extension(entry.name);
  if (!ext) return "File";
  return TYPE_NAMES[ext] ?? `${ext.toUpperCase()} File`;
}

export type FileCategory =
  | "folder"
  | "image"
  | "video"
  | "audio"
  | "archive"
  | "pdf"
  | "doc"
  | "sheet"
  | "slides"
  | "code"
  | "text"
  | "file";

const CATEGORY_BY_EXT: Record<string, FileCategory> = {};
const addCategory = (category: FileCategory, list: string) => {
  for (const ext of list.split(" ")) CATEGORY_BY_EXT[ext] = category;
};
addCategory("image", "png jpg jpeg gif webp svg bmp ico tif tiff heic avif");
addCategory("video", "mp4 mkv mov webm avi m4v wmv");
addCategory("audio", "mp3 wav flac ogg m4a aac opus");
addCategory("archive", "zip tar gz tgz 7z rar bz2 xz zst iso deb rpm");
addCategory("pdf", "pdf");
addCategory("doc", "doc docx odt rtf");
addCategory("sheet", "xls xlsx ods csv tsv");
addCategory("slides", "ppt pptx odp key");
addCategory(
  "code",
  "js mjs cjs ts tsx jsx json html htm css scss rs py go java c h cpp hpp sh bash zsh sql yaml yml toml xml ini conf cfg env php rb kt swift lua",
);
addCategory("text", "txt md markdown log");

/** Which coloured icon an entry gets. */
export function fileCategory(entry: Pick<FileEntry, "kind" | "name"> & { mime?: string }): FileCategory {
  if (entry.kind === "dir") return "folder";
  const byExt = CATEGORY_BY_EXT[extension(entry.name)];
  if (byExt) return byExt;
  const mime = (entry.mime ?? "").toLowerCase();
  if (mime.startsWith("image/")) return "image";
  if (mime.startsWith("video/")) return "video";
  if (mime.startsWith("audio/")) return "audio";
  if (mime.startsWith("text/")) return "text";
  return "file";
}

/** Folders first, then by the key; ties by name (like Explorer). */
export function sortExplorer(entries: FileEntry[], key: ExplorerSortKey, order: "asc" | "desc"): FileEntry[] {
  const direction = order === "asc" ? 1 : -1;
  const byName = (a: FileEntry, b: FileEntry) =>
    a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true });
  return [...entries].sort((a, b) => {
    if (a.kind !== b.kind) return a.kind === "dir" ? -1 : 1;
    let diff = 0;
    if (key === "size") diff = (a.kind === "dir" ? 0 : a.size) - (b.kind === "dir" ? 0 : b.size);
    else if (key === "modified") diff = a.modifiedAt - b.modifiedAt;
    else if (key === "type") diff = typeLabel(a).localeCompare(typeLabel(b));
    if (diff === 0) return byName(a, b) * (key === "name" ? direction : 1);
    return diff * direction;
  });
}

/** Whether two lists show the same, in whatever order they came. */
export function sameEntries(a: FileEntry[], b: FileEntry[]): boolean {
  if (a.length !== b.length) return false;
  const mark = (entry: FileEntry): string =>
    [entry.path, entry.kind, entry.size, entry.modifiedAt, entry.readable, entry.writable, JSON.stringify(entry.server ?? null)].join("|");
  const marks = new Set(a.map(mark));
  return b.every((entry) => marks.has(mark(entry)));
}

/** The server sorts pages by name, size or date; "type" sorts by name there. */
export function serverSortKey(key: ExplorerSortKey): "name" | "size" | "modified" {
  return key === "type" ? "name" : key;
}

/** The last page with something on it, once `page` has nothing left (deleted, moved). */
export function pageBefore(page: number, perPage: number, total: number): number {
  return Math.max(1, Math.min(page - 1, Math.ceil(total / Math.max(1, perPage))));
}

// ---------------------------------------------------------------------------
// Back / forward history
// ---------------------------------------------------------------------------

const HISTORY_LIMIT = 50;

/** Explorer's Back and Forward: visiting a new place drops the forward list. */
export class NavHistory {
  private back: string[] = [];
  private forward: string[] = [];
  private current: string;

  constructor(start: string) {
    this.current = start;
  }

  get location(): string {
    return this.current;
  }

  visit(place: string): void {
    if (place === this.current) return;
    this.back.push(this.current);
    if (this.back.length > HISTORY_LIMIT) this.back.shift();
    this.forward = [];
    this.current = place;
  }

  /** Replace where we are without making a history step (e.g. a redirect). */
  replace(place: string): void {
    this.current = place;
  }

  canGoBack(): boolean {
    return this.back.length > 0;
  }

  canGoForward(): boolean {
    return this.forward.length > 0;
  }

  goBack(): string | null {
    const previous = this.back.pop();
    if (previous === undefined) return null;
    this.forward.push(this.current);
    this.current = previous;
    return previous;
  }

  goForward(): string | null {
    const next = this.forward.pop();
    if (next === undefined) return null;
    this.back.push(this.current);
    this.current = next;
    return next;
  }

  /** Recent places for the Back button's list, newest first. */
  backList(): string[] {
    return [...this.back].reverse();
  }

  forwardList(): string[] {
    return [...this.forward].reverse();
  }
}

// ---------------------------------------------------------------------------
// Clipboard (shared by every File Station window on this page)
// ---------------------------------------------------------------------------

export interface FileClipboard {
  mode: "copy" | "cut";
  paths: string[];
  /** The folder the items were cut or copied from. */
  from: string;
}

let clipboard: FileClipboard | null = null;
const clipboardListeners = new Set<() => void>();

export function getClipboard(): FileClipboard | null {
  return clipboard;
}

export function setClipboard(value: FileClipboard | null): void {
  clipboard = value && value.paths.length > 0 ? { ...value, paths: [...value.paths] } : null;
  for (const listener of clipboardListeners) listener();
}

export function onClipboardChange(listener: () => void): () => void {
  clipboardListeners.add(listener);
  return () => clipboardListeners.delete(listener);
}

/** Drop `paths` from a cut once they were moved (or are gone). */
export function forgetClipboardPaths(paths: string[]): void {
  if (!clipboard) return;
  const gone = new Set(paths);
  const left = clipboard.paths.filter((path) => !gone.has(path));
  setClipboard(left.length > 0 ? { ...clipboard, paths: left } : null);
}

// ---------------------------------------------------------------------------
// Paths and roots
// ---------------------------------------------------------------------------

/** Whether `path` is `folder` itself or inside it. */
export function isWithin(path: string, folder: string): boolean {
  if (folder === "/") return path.startsWith("/");
  return path === folder || path.startsWith(`${folder}/`);
}

/** The location (Home, a shared folder, Server folders) that holds `path`. */
export function rootOf(path: string, roots: FileRoot[]): FileRoot | null {
  let best: FileRoot | null = null;
  for (const root of roots) {
    if (isWithin(path, root.path) && (!best || root.path.length > best.path.length)) best = root;
  }
  return best;
}

/**
 * What dropping dragged items on `dest` does, like Explorer: within one
 * location it moves, between locations it copies; Ctrl copies and Shift moves.
 * Null when the drop makes no sense (onto itself or into its own subfolder).
 */
export function dropEffect(
  sources: string[],
  dest: string,
  roots: FileRoot[],
  keys: { ctrl?: boolean; shift?: boolean } = {},
): "copy" | "move" | null {
  if (sources.length === 0) return null;
  for (const source of sources) {
    if (isWithin(dest, source)) return null;
  }
  const sameFolder = sources.every((source) => parentPath(source) === dest);
  if (keys.ctrl) return sameFolder ? null : "copy";
  if (sameFolder) return null;
  if (keys.shift) return "move";
  const destRoot = rootOf(dest, roots)?.path ?? "/";
  const sameRoot = sources.every((source) => (rootOf(source, roots)?.path ?? "/") === destRoot);
  return sameRoot ? "move" : "copy";
}

/**
 * Turn what someone typed in the address bar into a path: "\" separators,
 * repeated slashes and a trailing slash are tidied; "." and ".." are refused.
 */
export function normalizeTypedPath(value: string, current: string): string | null {
  let text = value.trim().replace(/\\/g, "/");
  if (!text) return null;
  if (/^home$/i.test(text)) return "/";
  if (!text.startsWith("/")) text = joinPath(current, text);
  const parts = text.split("/").filter((part) => part.length > 0);
  if (parts.some((part) => part === "." || part === "..")) return null;
  return `/${parts.join("/")}`;
}

/** "photo.jpg", then "photo (2).jpg", ...: numbered as the server does it. */
export function uniqueFileName(name: string, taken: Iterable<string>): string {
  const names = new Set<string>();
  for (const other of taken) names.add(other.toLowerCase());
  const dot = name.lastIndexOf(".");
  const [stem, ending] = dot > 0 ? [name.slice(0, dot), name.slice(dot)] : [name, ""];
  let free = name;
  for (let n = 2; names.has(free.toLowerCase()); n += 1) free = `${stem} (${n})${ending}`;
  return free;
}

/** "New folder", then "New folder (2)", ... — a name not in `taken`. */
export function uniqueName(base: string, taken: Iterable<string>): string {
  const names = new Set<string>();
  for (const name of taken) names.add(name.toLowerCase());
  if (!names.has(base.toLowerCase())) return base;
  for (let n = 2; n < 10_000; n += 1) {
    const candidate = `${base} (${n})`;
    if (!names.has(candidate.toLowerCase())) return candidate;
  }
  return `${base} (${Date.now()})`;
}

/** How much of a name to select when renaming: the part before the extension. */
export function renameSelectionEnd(name: string, isDir: boolean): number {
  if (isDir) return name.length;
  const dot = name.lastIndexOf(".");
  return dot > 0 ? dot : name.length;
}

/** The folder name the address bar and window title show for `path`. */
export function placeName(path: string, roots: FileRoot[]): string {
  const root = rootOf(path, roots);
  if (root && root.path === path) return root.name;
  if (path === "/") return "Home";
  return baseName(path);
}

/**
 * The next item for an arrow key. `columns` is how many items a row holds in
 * icon views (1 in details).
 */
export function moveFocus(
  index: number,
  count: number,
  key: string,
  columns: number,
  pageRows = 10,
): number {
  if (count === 0) return -1;
  if (index < 0) return 0;
  const cols = Math.max(1, columns);
  let next = index;
  switch (key) {
    case "ArrowDown":
      next = index + cols;
      break;
    case "ArrowUp":
      next = index - cols;
      break;
    case "ArrowRight":
      next = cols > 1 ? index + 1 : index;
      break;
    case "ArrowLeft":
      next = cols > 1 ? index - 1 : index;
      break;
    case "Home":
      next = 0;
      break;
    case "End":
      next = count - 1;
      break;
    case "PageDown":
      next = index + cols * pageRows;
      break;
    case "PageUp":
      next = index - cols * pageRows;
      break;
    default:
      return index;
  }
  return Math.min(count - 1, Math.max(0, next));
}

/** Type-ahead: the next entry whose name starts with `prefix`, after `from`. */
export function findByPrefix(names: string[], prefix: string, from: number): number {
  if (!prefix || names.length === 0) return -1;
  const wanted = prefix.toLowerCase();
  // A repeated single letter cycles through matches; a longer prefix stays put.
  const start = prefix.length === 1 ? from + 1 : Math.max(0, from);
  for (let offset = 0; offset < names.length; offset += 1) {
    const index = (start + offset) % names.length;
    if ((names[index] ?? "").toLowerCase().startsWith(wanted)) return index;
  }
  return -1;
}

// ---------------------------------------------------------------------------
// Quick access pins (per account, in this browser)
// ---------------------------------------------------------------------------

const PINS_KEY = "rast.files.quickAccess";
const MAX_PINS = 30;

function pinsKey(userId: number | string | undefined): string {
  return `${PINS_KEY}.${userId ?? 0}`;
}

export function readPins(userId: number | string | undefined, storage: Pick<Storage, "getItem"> | null = safeStorage()): string[] {
  try {
    const raw = storage?.getItem(pinsKey(userId));
    const parsed: unknown = raw ? JSON.parse(raw) : [];
    if (!Array.isArray(parsed)) return [];
    return parsed
      .filter((value): value is string => typeof value === "string" && value.startsWith("/") && value.length <= 2048)
      .slice(0, MAX_PINS);
  } catch {
    return [];
  }
}

export function writePins(
  userId: number | string | undefined,
  pins: string[],
  storage: Pick<Storage, "setItem"> | null = safeStorage(),
): void {
  try {
    storage?.setItem(pinsKey(userId), JSON.stringify([...new Set(pins)].slice(0, MAX_PINS)));
  } catch {
    /* storage full or disabled */
  }
}

function safeStorage(): Storage | null {
  try {
    return typeof window !== "undefined" ? window.localStorage : null;
  } catch {
    return null;
  }
}

/** Read a small preference from localStorage. */
export function readPref(key: string): string | null {
  try {
    return safeStorage()?.getItem(key) ?? null;
  } catch {
    return null;
  }
}

export function writePref(key: string, value: string): void {
  try {
    safeStorage()?.setItem(key, value);
  } catch {
    /* storage disabled */
  }
}

/** Sum of the sizes of the files among `entries` (folders count as 0). */
export function totalFileBytes(entries: FileEntry[]): number {
  return entries.reduce((sum, entry) => sum + (entry.kind === "file" ? entry.size || 0 : 0), 0);
}

/** "3 items", "1 item". */
export function itemCount(count: number): string {
  return `${count.toLocaleString()} item${count === 1 ? "" : "s"}`;
}
