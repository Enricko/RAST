// Files pasted or dropped onto a terminal: the Terminal app's shells and the
// terminals in VS Code. A terminal takes text, so files reach it as their
// paths, typed at the cursor the way a computer's own terminal types the path
// of a file dropped on it. A program that takes a picture by its path (Claude
// Code) then shows the picture.
//
// * Files from the computer (a copied screenshot, files dropped from the
//   computer's desktop) are uploaded first, to `.cache/rast-paste/` in the
//   home folder, under a name of their own.
// * Files dragged from File Station or RAST's desktop are on the server
//   already: their own paths are typed.
//
// Ctrl+V types a copied picture's path. With anything else on the clipboard
// it stays the program's own key (^V: vim's block selection, the shell's
// quoted insert); text is pasted with the browser's paste key as before.

import { ApiError, type ApiClient } from "./api";
import { detectPlatform, type Platform } from "./os-key";

/** Where files from the computer are kept, in the home folder. */
export const PASTE_FOLDER = "/.cache/rast-paste";

/** Ctrl+V as a terminal program reads it. */
export const CTRL_V = "\x16";

/** Drag data type of files and folders dragged inside RAST (File Station, the desktop). */
export const RAST_FILES_TYPE = "application/x-rast-files";

/** The most files one paste or drop types. */
export const MAX_FILES = 20;

const EXTENSIONS: Record<string, string> = {
  "image/png": "png",
  "image/jpeg": "jpg",
  "image/gif": "gif",
  "image/webp": "webp",
  "image/bmp": "bmp",
  "image/svg+xml": "svg",
  "image/tiff": "tiff",
  "text/plain": "txt",
  "application/pdf": "pdf",
};

/** Files from the computer in a paste or a drop: a copied picture is one. */
export function filesOf(data: Pick<DataTransfer, "files" | "items"> | null | undefined): File[] {
  if (!data) return [];
  const files = Array.from(data.files ?? []);
  if (files.length) return files;
  // A picture copied from a page may come as an item only.
  const found: File[] = [];
  for (const item of Array.from(data.items ?? [])) {
    if (item.kind !== "file") continue;
    const file = item.getAsFile();
    if (file) found.push(file);
  }
  return found;
}

/** Whether a drag or a paste carries data of `type` ("Files": from the computer). */
export function carries(data: Pick<DataTransfer, "types"> | null | undefined, type: string): boolean {
  const types = data?.types;
  if (!types) return false;
  for (let i = 0; i < types.length; i += 1) if (types[i] === type) return true;
  return false;
}

/** RAST paths of files dragged from File Station or the desktop (absolute paths only). */
export function rastPathsOf(data: Pick<DataTransfer, "getData"> | null | undefined): string[] {
  let parsed: unknown;
  try {
    parsed = JSON.parse(data?.getData(RAST_FILES_TYPE) || "[]");
  } catch {
    return [];
  }
  return Array.isArray(parsed)
    ? parsed.filter((path): path is string => typeof path === "string" && path.startsWith("/") && path.length <= 4096)
    : [];
}

const pad = (n: number): string => String(n).padStart(2, "0");

/** The name a file from the computer is kept under: when it came, then its
 * own name with only letters, digits, `.`, `_` and `-` (no quoting needed). */
export function keptName(name: string, type: string, at: Date): string {
  const stamp = `${at.getFullYear()}${pad(at.getMonth() + 1)}${pad(at.getDate())}-${pad(at.getHours())}${pad(at.getMinutes())}${pad(at.getSeconds())}`;
  const dot = name.lastIndexOf(".");
  const own = dot > 0 ? name.slice(dot + 1) : "";
  const known = /^[A-Za-z0-9]{1,8}$/.test(own);
  const extension = known ? own : (EXTENSIONS[type.toLowerCase()] ?? "");
  let stem = (known ? name.slice(0, dot) : name)
    .normalize("NFKD")
    .replace(/\p{M}/gu, "")
    .replace(/[^A-Za-z0-9._-]+/g, "-")
    .replace(/-{2,}/g, "-")
    .replace(/^[-.]+|[-.]+$/g, "");
  if (stem.length > 80) stem = stem.slice(stem.length - 80).replace(/^[-.]+/, "");
  return `${stamp}-${stem || "file"}${extension ? `.${extension}` : ""}`;
}

/** `name` with `-2`, `-3` … before its extension (one paste may bring two of the same name). */
export function numbered(name: string, n: number): string {
  const dot = name.lastIndexOf(".");
  return dot > 0 ? `${name.slice(0, dot)}-${n}${name.slice(dot)}` : `${name}-${n}`;
}

/**
 * A path as a shell reads it: a backslash before each character a shell
 * treats specially, as a Mac's Terminal types a dropped file's path. Null for
 * a path that cannot be typed on one line.
 */
export function shellQuote(path: string): string | null {
  // eslint-disable-next-line no-control-regex
  if (!path || /[\u0000-\u001f\u007f]/.test(path)) return null;
  return path.replace(/[^A-Za-z0-9_\-.,/:@%+=]/g, (c) => `\\${c}`);
}

/** What is typed for some paths: each quoted, with a space after each. */
export function typedPaths(paths: readonly string[]): string {
  return paths
    .map(shellQuote)
    .filter((path): path is string => path !== null)
    .map((path) => `${path} `)
    .join("");
}

/**
 * Where VS Code's terminals find a RAST path: the home folder is
 * `/home/<name>`, a shared folder `/shared/<name>`. Null for Server folders,
 * which VS Code does not have.
 */
export function codePath(rastPath: string, username: string): string | null {
  const parts = rastPath.split("/").filter((part) => part !== "" && part !== ".");
  if (parts.includes("..") || parts[0] === "server") return null;
  if (parts[0] === "shared") return parts.length >= 2 ? `/${parts.join("/")}` : null;
  const home = `/home/${username.replace(/[A-Z]/g, (c) => c.toLowerCase())}`;
  return parts.length ? `${home}/${parts.join("/")}` : home;
}

/** Make PASTE_FOLDER (and `.cache`) when it is missing. */
async function makeFolder(api: ApiClient): Promise<void> {
  for (const path of ["/.cache", PASTE_FOLDER]) {
    try {
      await api.post("/api/files/mkdir", { path });
    } catch (error) {
      if (!(error instanceof ApiError && error.status === 409)) throw error;
    }
  }
}

/** Upload files from the computer to PASTE_FOLDER; their RAST paths, in order. */
export async function uploadForTerminal(api: ApiClient, files: readonly File[], at: Date = new Date()): Promise<string[]> {
  const paths: string[] = [];
  let folderMade = false;
  for (const file of files) {
    const name = keptName(file.name, file.type, at);
    let n = 1;
    for (;;) {
      const tried = n === 1 ? name : numbered(name, n);
      try {
        const entry = await api.upload(PASTE_FOLDER, file, { name: tried });
        paths.push(entry.path || `${PASTE_FOLDER}/${tried}`);
        break;
      } catch (error) {
        if (error instanceof ApiError && error.status === 404 && !folderMade) {
          folderMade = true;
          await makeFolder(api);
        } else if (error instanceof ApiError && error.status === 409 && n < 20) {
          n += 1;
        } else {
          throw error;
        }
      }
    }
  }
  return paths;
}

/** What the clipboard holds: pictures, or else text. */
export interface ClipboardFound {
  pictures: File[];
  text: string;
  /** The browser kept it closed (no permission, or no secure page). */
  closed: boolean;
}

/**
 * The clipboard, read with the browser's permission. It is asked for once:
 * an iPhone shows its Paste bubble for each time, and allows one for a tap.
 * Text beside a picture (a copied page or table) makes it a text.
 */
export async function readClipboard(clipboard: Partial<Pick<Clipboard, "read" | "readText">> | undefined): Promise<ClipboardFound> {
  const pictures: File[] = [];
  let text = "";
  try {
    if (!clipboard?.read) {
      if (!clipboard?.readText) return { pictures, text, closed: true };
      return { pictures, text: await clipboard.readText(), closed: false };
    }
    for (const item of await clipboard.read()) {
      const type = item.types.find((one) => one.startsWith("image/"));
      if (item.types.includes("text/plain")) text += await (await item.getType("text/plain")).text();
      else if (type) pictures.push(new File([await item.getType(type)], `image.${EXTENSIONS[type] ?? "png"}`, { type }));
    }
  } catch {
    return { pictures: [], text: "", closed: true };
  }
  return { pictures: text ? [] : pictures, text, closed: false };
}

/** Pictures on the clipboard (none: empty). */
export async function clipboardPictures(clipboard: Pick<Clipboard, "read"> | undefined): Promise<File[]> {
  return clipboard?.read ? (await readClipboard(clipboard)).pictures : [];
}

/** What a key pressed in a terminal means for pasting. */
export type PasteKey =
  /** The browser's own paste key: its paste event brings the clipboard. */
  | "paste"
  /** Plain Ctrl+V where it is not the paste key: a picture's path, else ^V. */
  | "ctrl-v"
  | null;

/**
 * The paste keys: Cmd+V on a Mac, Ctrl+Shift+V and Shift+Insert elsewhere,
 * also Ctrl+V on Windows when `ctrlVPastes` (VS Code's own key there). Plain
 * Ctrl+V is "ctrl-v" otherwise.
 */
export function pasteKey(
  event: Pick<KeyboardEvent, "type" | "ctrlKey" | "metaKey" | "shiftKey" | "altKey" | "code" | "key">,
  platform: Platform = detectPlatform(),
  ctrlVPastes = false,
): PasteKey {
  if (event.type !== "keydown" || event.altKey) return null;
  const v = event.code === "KeyV" || event.key === "v" || event.key === "V";
  if (event.key === "Insert" && event.shiftKey && !event.ctrlKey && !event.metaKey) return "paste";
  if (!v) return null;
  if (platform === "mac") {
    if (event.metaKey && !event.ctrlKey) return "paste";
    if (event.ctrlKey && !event.metaKey && !event.shiftKey) return "ctrl-v";
    return null;
  }
  if (event.metaKey || !event.ctrlKey) return null;
  if (event.shiftKey) return "paste";
  return platform === "windows" && ctrlVPastes ? "paste" : "ctrl-v";
}

/** Whether a paste with both files and text is about the files: a copied
 * screenshot has no text, files copied in Finder or Explorer come with their
 * names; a table or a page copied with a picture of it is pasted as text. */
export function prefersFiles(files: readonly Pick<File, "name" | "type">[], text: string): boolean {
  if (!files.length) return false;
  if (!text.trim()) return true;
  if (files.some((file) => !file.type.startsWith("image/"))) return true;
  const names = new Set(files.map((file) => file.name));
  return text
    .split(/\r?\n/)
    .map((line) => line.trim().split(/[\\/]/).pop() ?? "")
    .filter((line) => line !== "")
    .every((line) => names.has(line));
}

/** A terminal that takes pasted and dropped files. */
export interface PasteTarget {
  /** Type text at the cursor, bracketed when the program asks for it. */
  type(text: string): void;
  /** Send Ctrl+V to the program, as the key would. */
  sendCtrlV(): void;
  /** Where the terminal's shell finds RAST paths (null: out of its reach). */
  shellPaths(rastPaths: string[]): Promise<Array<string | null>>;
  /** Said when some paths are out of the shell's reach. */
  outOfReach: string;
}

interface Toasts {
  info(message: string): void;
  error(message: string): void;
}

/** Files bigger than this say that they are uploading. */
const LARGE_BYTES = 4 * 1024 * 1024;
/** How long Ctrl+V waits for the browser's paste event before it is ^V. */
const CTRL_V_WAIT_MS = 250;

/**
 * Pasting and dropping files for one terminal. The host passes it the
 * terminal's keys, paste events and drags; it types paths at the cursor.
 */
export class TerminalPaste {
  private ctrlVTimer = 0;
  /** A Ctrl+V is waiting for the paste event it brings. */
  private ctrlVWaiting = false;

  constructor(
    private readonly api: ApiClient,
    private readonly toast: Toasts,
    private readonly target: PasteTarget,
    private readonly platform: Platform = detectPlatform(),
    private readonly clipboard: () => Pick<Clipboard, "read" | "readText"> | undefined = () => navigator.clipboard,
  ) {}

  /**
   * Plain Ctrl+V was pressed (the host keeps the key from the program).
   * Where Ctrl+V is the browser's paste key (Windows, Linux) the paste event
   * it brings tells; on a Mac the clipboard is read, with permission.
   */
  ctrlV(): void {
    if (this.platform === "mac") {
      void clipboardPictures(this.clipboard()).then((pictures) => {
        if (pictures.length) void this.files(pictures);
        else this.target.sendCtrlV();
      });
      return;
    }
    this.ctrlVWaiting = true;
    window.clearTimeout(this.ctrlVTimer);
    this.ctrlVTimer = window.setTimeout(() => {
      if (!this.ctrlVWaiting) return;
      this.ctrlVWaiting = false;
      this.target.sendCtrlV();
    }, CTRL_V_WAIT_MS);
  }

  /**
   * A paste event on the terminal. True when it was taken here (the caller
   * stops it): files, or the paste a Ctrl+V brought. Text stays the
   * terminal's own paste.
   */
  paste(event: ClipboardEvent): boolean {
    const data = event.clipboardData;
    const found = filesOf(data);
    const text = data?.getData("text/plain") ?? "";
    if (this.ctrlVWaiting) {
      this.ctrlVWaiting = false;
      window.clearTimeout(this.ctrlVTimer);
      event.preventDefault();
      if (prefersFiles(found, text)) void this.files(found);
      else this.target.sendCtrlV();
      return true;
    }
    if (!found.length && !text) {
      // Chrome's Ctrl+Shift+V pastes plain text only: a picture comes empty.
      event.preventDefault();
      void this.pastePictures();
      return true;
    }
    if (!prefersFiles(found, text)) return false;
    event.preventDefault();
    void this.files(found);
    return true;
  }

  /** Whether a drag over the terminal is one it takes (the caller lets it drop). */
  accepts(data: Pick<DataTransfer, "types"> | null | undefined): boolean {
    return carries(data, RAST_FILES_TYPE) || carries(data, "Files");
  }

  /** A drop on the terminal (`accepts` said yes). */
  drop(event: DragEvent): void {
    event.preventDefault();
    const data = event.dataTransfer;
    const inRast = rastPathsOf(data);
    if (inRast.length) {
      void this.type(inRast);
      return;
    }
    const found = filesOf(data);
    if (found.length) void this.files(found);
  }

  /** The clipboard's pictures, from a Paste menu or button (with permission). */
  async pastePictures(): Promise<boolean> {
    const pictures = await clipboardPictures(this.clipboard());
    if (!pictures.length) return false;
    await this.files(pictures);
    return true;
  }

  /**
   * A Paste menu or button: pictures are typed as paths here; text and a
   * closed clipboard are the host's.
   */
  async pasteClipboard(): Promise<ClipboardFound> {
    const found = await readClipboard(this.clipboard());
    if (found.pictures.length) await this.files(found.pictures);
    return found;
  }

  dispose(): void {
    window.clearTimeout(this.ctrlVTimer);
    this.ctrlVWaiting = false;
  }

  private async files(found: File[]): Promise<void> {
    const files = found.slice(0, MAX_FILES);
    if (found.length > MAX_FILES) this.toast.info(`The first ${MAX_FILES} files are pasted`);
    const large = files.find((file) => file.size > LARGE_BYTES);
    if (large) this.toast.info(files.length > 1 ? `Uploading ${files.length} files…` : `Uploading ${large.name}…`);
    let paths: string[];
    try {
      paths = await uploadForTerminal(this.api, files);
    } catch (error) {
      this.toast.error(`Uploading for the terminal failed: ${error instanceof Error ? error.message : String(error)}`);
      return;
    }
    await this.type(paths);
  }

  private async type(rastPaths: string[]): Promise<void> {
    let found: Array<string | null>;
    try {
      found = await this.target.shellPaths(rastPaths.slice(0, MAX_FILES));
    } catch (error) {
      this.toast.error(error instanceof Error ? error.message : String(error));
      return;
    }
    const reached = found.filter((path): path is string => path !== null);
    if (reached.length < found.length) this.toast.info(this.target.outOfReach);
    const text = typedPaths(reached);
    if (text) this.target.type(text);
  }
}
