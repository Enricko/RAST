// The file dialog: File Station itself, in a window over the app that asks,
// where the person opens folders as usual and chooses a folder, files, or
// where a file is saved. Every app's Open, Save as and Browse uses it.

import type { AppContext, LookSource } from "../../core/app";
import { h } from "../../core/dom";
import { dialogWindow } from "../../core/dialog-window";
import type { FileEntry } from "../../core/types";
import { confirmDialog, errorMessage, takeSession, writes, type DialogSession } from "../../core/ui";
import type { AppLifecycle } from "../../components/lifecycle";
import type { PickMode } from "./pick-mode";
import { FileStation } from "./station";
import { baseName, joinPath, parentPath, validateFileName } from "./types";
import { normalizeTypedPath } from "./explorer";

/** What the dialog needs of the app (or the shell) that opens it. */
export type FileDialogHost = Pick<AppContext, "api" | "store" | "events" | "toast" | "desktop" | "openApp"> & Partial<AppContext>;

export interface FileDialogOptions {
  kind: "files" | "folder" | "save";
  title: string;
  confirmLabel: string;
  /** Where it starts; without one, where the app last chose something. */
  startPath?: string | undefined;
  /** Files: as a file input's `accept` (empty: every file). */
  accept?: string;
  multiple?: boolean;
  /** Offer files of the computer the person is using too. */
  computer?: boolean;
  /** Save: the name it starts with. */
  name?: string;
  /** The account must be able to write in the folder. */
  writes?: boolean;
  /** Folders that can be chosen (others are left out where possible). */
  allows?: ((path: string) => boolean) | undefined;
  /** Closes the dialog when aborted. */
  signal?: AbortSignal | undefined;
}

export interface FileDialogResult {
  /** Files chosen in File Station. */
  entries: FileEntry[];
  /** Files chosen on the person's computer instead. */
  files: File[];
  /** The folder chosen, or the one the file is saved in. */
  folder: string;
  /** Save: the whole path. */
  path: string;
}

/** Where each app last chose something, while the desktop is open. */
const lastPlaces = new Map<string, string>();

/** Whether `entry` is something an input with this `accept` takes (empty: everything). */
export function accepts(accept: string, entry: { name: string; mime?: string }): boolean {
  const kinds = accept
    .split(",")
    .map((kind) => kind.trim().toLowerCase())
    .filter(Boolean);
  if (kinds.length === 0) return true;
  const name = entry.name.toLowerCase();
  const mime = (entry.mime ?? "").toLowerCase();
  return kinds.some((kind) => {
    if (kind.startsWith(".")) return name.length > kind.length && name.endsWith(kind);
    if (kind === "*" || kind === "*/*") return true;
    if (kind.endsWith("/*")) return mime.startsWith(kind.slice(0, -1));
    return mime === kind;
  });
}

/** `"a.txt" "b.txt"` as typed for several files, or one name. */
export function typedNames(value: string): string[] {
  const text = value.trim();
  if (!text) return [];
  const quoted = [...text.matchAll(/"([^"]+)"/g)].map((match) => match[1]?.trim() ?? "").filter(Boolean);
  return quoted.length > 0 ? quoted : [text];
}

/** What the kinds of files shown are called in the list under the names. */
export function acceptLabel(accept: string): string {
  const kinds = accept
    .split(",")
    .map((kind) => kind.trim())
    .filter(Boolean);
  const families: Record<string, string> = { "image/*": "Pictures", "video/*": "Videos", "audio/*": "Sound", "text/*": "Text files" };
  if (kinds.length === 1 && families[kinds[0] ?? ""]) return families[kinds[0] ?? ""] ?? "";
  const names = kinds.map((kind) => families[kind] ?? (kind.startsWith(".") ? `*${kind}` : `*.${(kind.split("/")[1] ?? kind).replace(/^x-|\+.*$/g, "")}`));
  const shown = [...new Set(names)];
  const family = families[`${(kinds[0] ?? "").split("/")[0]}/*`];
  const called = family && kinds.every((kind) => kind.split("/")[0] === kinds[0]?.split("/")[0]) ? family : "Supported files";
  return `${called} (${shown.slice(0, 5).join(", ")}${shown.length > 5 ? ", …" : ""})`;
}

/** A context for File Station inside the dialog: it keeps nothing with the app's window. */
function stationContext(host: FileDialogHost, root: HTMLElement, path: string, shared: DialogSession | null, isClosed: () => boolean, onDispose: (callback: () => void) => () => void): AppContext {
  const session: DialogSession = { host: root, opened: () => {}, closed: () => {}, update: () => {} };
  // The folder it shows and how it shows it are the same on the account's other pages.
  let place: unknown = { path };
  let moved: () => void = () => {};
  return {
    ...host,
    window: { ...host.window, isClosed },
    root,
    params: { path },
    setTitle: () => {},
    refreshUser: host.refreshUser ?? (() => Promise.resolve()),
    withBusy: <T,>(promise: Promise<T>) => promise,
    onResize: () => () => {},
    onDispose,
    onReopen: () => {},
    saveState: (next: unknown) => {
      place = next;
      moved();
    },
    onPlace: (go: (next: unknown) => void) => {
      const chose = shared?.look?.("place", {
        read: () => place,
        show: (next) => {
          place = next;
          go(next);
        },
      });
      if (chose) moved = chose;
    },
    look: shared?.look ? (name: string, source: LookSource) => shared.look?.(name, source) ?? (() => {}) : undefined,
    dialog: () => session,
    onDialog: () => () => {},
    onRequest: () => {},
  } as unknown as AppContext;
}

/** Opens the dialog; resolves with what was chosen, or null when it was closed. */
export function openFileDialog(host: FileDialogHost, options: FileDialogOptions): Promise<FileDialogResult | null> {
  return new Promise((resolve) => {
    if (options.signal?.aborted) {
      resolve(null);
      return;
    }
    const app = host.root?.closest<HTMLElement>(".window")?.dataset.appId ?? "";
    const multiple = options.kind === "files" && options.multiple === true;
    const accept = options.kind === "files" ? (options.accept ?? "").trim() : "";
    const allowed = (path: string): boolean => options.allows?.(path) ?? true;
    const remembered = lastPlaces.get(app);
    const start = options.startPath ?? (remembered && allowed(remembered) ? remembered : "/");
    const disposers = new Set<() => void>();
    let everything = accept === "";
    let result: FileDialogResult | null = null;
    let closed = false;
    /** File Station reports while it is still being built. */
    let ready = false;
    /** The name box was typed in: it says what is chosen, not the list. */
    let typed = false;

    const shared = takeSession(host.root);
    const theirs = Boolean(shared?.elsewhere) && writes();
    const root = h("div", { class: "app" });
    const nameInput = h("input", { class: "input fx-pick-name", type: "text", spellcheck: false, autocomplete: "off", ariaLabel: options.kind === "folder" ? "Folder" : "File name" });
    const error = h("div", { class: "form-error fx-pick-error", role: "alert" });
    const cancel = h("button", { class: "btn btn-ghost", type: "button", onClick: () => dialog.close() }, "Cancel");
    const confirm = h("button", { class: "btn btn-primary", type: "button", onClick: () => void choose() }, options.confirmLabel);
    const kinds =
      accept === ""
        ? null
        : h("select", { class: "select fx-pick-kinds", ariaLabel: "Kinds of files" }, h("option", { value: "kinds" }, acceptLabel(accept)), h("option", { value: "all" }, "All files"));
    const foot = h(
      "div",
      { class: "fx-pick-foot" },
      h("label", { class: "fx-pick-line" }, h("span", { class: "fx-pick-label" }, options.kind === "folder" ? "Folder:" : "File name:"), nameInput),
      kinds,
      error,
      h("div", { class: "fx-pick-actions" }, confirm, cancel),
    );
    const computerInput = options.computer
      ? h("input", { type: "file", class: "hidden", tabIndex: -1, multiple, ...(accept ? { accept } : {}) })
      : null;

    const dialog = dialogWindow({
      title: options.title,
      icon: options.kind === "folder" ? "folder" : "files",
      within: host.root,
      size: { w: 900, h: 580 },
      minSize: { w: 420, h: 340 },
      raise: () => host.window?.focus(),
      onClose: () => {
        closed = true;
        shared?.closed();
        options.signal?.removeEventListener("abort", dialog.close);
        if (result && result.files.length === 0) lastPlaces.set(app, result.folder);
        for (const dispose of disposers) dispose();
        resolve(result);
      },
    });
    options.signal?.addEventListener("abort", dialog.close);
    dialog.el.classList.add("file-dialog");
    shared?.opened(dialog.el, dialog.close);
    // (It asked for something else on the other page.)
    if (closed) return;
    dialog.body.append(root, foot, ...(computerInput ? [computerInput] : []));

    const fail = (message: string): void => {
      error.textContent = message;
    };
    const finish = (chosen: Partial<FileDialogResult>): void => {
      result = { entries: [], files: [], folder: station.folder, path: "", ...chosen };
      dialog.close();
    };
    const takeFiles = (files: File[]): void => {
      const wanted = files.filter((file) => accepts(accept, { name: file.name, mime: file.type }));
      if (wanted.length === 0) {
        if (files.length > 0) fail(`Choose ${acceptLabel(accept).toLowerCase()}.`);
        return;
      }
      finish({ files: multiple ? wanted : wanted.slice(0, 1) });
    };
    computerInput?.addEventListener("change", () => {
      const files = [...(computerInput.files ?? [])];
      computerInput.value = "";
      takeFiles(files);
    });

    const pick: PickMode = {
      kind: options.kind,
      multiple,
      shows: (entry) => {
        if (entry.kind === "dir") return options.kind !== "folder" || allowed(entry.path) || !options.allows;
        if (options.kind === "folder") return false;
        return options.kind === "save" || everything || accepts(accept, entry);
      },
      offers: (root) => allowed(root.path),
      changed: () => changed(),
      choose: () => {
        typed = false;
        void choose();
      },
      cancel: () => dialog.close(),
      ...(computerInput ? { computer: { browse: () => computerInput.click(), take: takeFiles } } : {}),
    };
    const station: FileStation = new FileStation(
      stationContext(
        host,
        root,
        start,
        shared,
        () => closed,
        (callback) => {
          disposers.add(callback);
          return () => disposers.delete(callback);
        },
      ),
      pick,
    );
    ready = true;

    /** The box under the list names what is selected, as in other systems. */
    function changed(): void {
      if (closed || !ready) return;
      error.textContent = "";
      const chosen = station.chosen;
      if (options.kind === "save") {
        const file = chosen.find((entry) => entry.kind === "file");
        if (file) nameInput.value = file.name;
        if (chosen.length > 0) typed = false;
        return;
      }
      if (options.kind === "folder") {
        if (document.activeElement === nameInput && typed) return;
        typed = false;
        nameInput.value = chosen[0]?.name ?? station.labelOf(station.folder);
        return;
      }
      const files = chosen.filter((entry) => entry.kind === "file");
      if (files.length === 0 && typed) return;
      typed = false;
      nameInput.value = files.length > 1 ? files.map((entry) => `"${entry.name}"`).join(" ") : (files[0]?.name ?? "");
    }

    async function choose(): Promise<void> {
      if (closed || confirm.disabled) return;
      error.textContent = "";
      confirm.disabled = true;
      try {
        if (options.kind === "save") await chooseTarget();
        else if (options.kind === "folder") await chooseFolder();
        else await chooseFiles();
      } catch (err) {
        fail(errorMessage(err));
      } finally {
        confirm.disabled = false;
      }
    }

    const stat = (path: string): Promise<FileEntry | null> => host.api.get<FileEntry>("/api/files/stat", { path }).catch(() => null);

    async function chooseFolder(): Promise<void> {
      let folder = station.chosen.find((entry) => entry.kind === "dir")?.path ?? station.folder;
      if (typed && nameInput.value.trim()) {
        const path = normalizeTypedPath(nameInput.value, station.folder);
        const entry = path === "/" ? { path, kind: "dir" as const } : path ? await stat(path) : null;
        if (!entry || entry.kind !== "dir") return fail(`“${nameInput.value.trim()}” is not a folder here. Check the spelling.`);
        folder = entry.path;
      } else if (station.waiting) {
        return fail(station.failed ? "Open a folder first." : "Still loading the folder. Try again in a moment.");
      }
      if (!allowed(folder)) return fail("Choose another folder.");
      if (options.writes && station.readOnly) return fail("Your account can only look at this folder. Choose another one.");
      finish({ folder, path: folder });
    }

    async function chooseFiles(): Promise<void> {
      let entries = station.chosen;
      if (typed && nameInput.value.trim()) {
        const names = multiple ? typedNames(nameInput.value) : [nameInput.value.trim().replace(/^"(.*)"$/, "$1")];
        entries = [];
        for (const name of names) {
          const path = normalizeTypedPath(name, station.folder);
          const entry = path === "/" ? null : path ? await stat(path) : null;
          if (path === "/" || entry?.kind === "dir") {
            typed = false;
            return void station.show(path ?? "/");
          }
          if (!entry) return fail(`“${name}” is not here. Check the spelling.`);
          entries.push(entry);
        }
      }
      const files = entries.filter((entry) => entry.kind === "file");
      const folder = entries.find((entry) => entry.kind === "dir");
      // A folder is opened, not handed over.
      if (files.length === 0 && folder) return void station.show(folder.path);
      if (files.length === 0) return fail(multiple ? "Choose one or more files." : "Choose a file.");
      if (files.some((entry) => !allowed(parentPath(entry.path)))) return fail("Choose a file in another folder.");
      const closedFile = files.find((entry) => entry.readable === false);
      if (closedFile) return fail(`Your account can only see that “${closedFile.name}” is here. Choose another file.`);
      finish({ entries: files, path: files[0]?.path ?? "", folder: parentPath(files[0]?.path ?? "/") });
    }

    async function chooseTarget(): Promise<void> {
      const folder = station.chosen.find((entry) => entry.kind === "dir");
      if (folder && !typed) return void station.show(folder.path);
      const name = nameInput.value.trim();
      const target = name.includes("/") ? normalizeTypedPath(name, station.folder) : joinPath(station.folder, name);
      const problem = target ? validateFileName(baseName(target)) : "Type a name for the file.";
      if (!target || problem) return fail(problem ?? "Type a name for the file.");
      if (station.failed) return fail("Open a folder first.");
      const place = parentPath(target);
      if (!allowed(place)) return fail("Choose another folder.");
      if (place === station.folder && station.readOnly) return fail("Your account can only look at this folder. Choose another one.");
      const there = await stat(target);
      if (there?.kind === "dir") return void station.show(target);
      if (there) {
        const replace = await confirmDialog({
          title: "Replace the file?",
          message: `${baseName(target)} is already in ${station.labelOf(place)}. Replace it?`,
          confirmLabel: "Replace",
          danger: true,
          within: root,
        });
        if (!replace || closed) return;
      }
      finish({ path: target, folder: place });
    }

    kinds?.addEventListener("change", () => {
      everything = kinds.value === "all";
      station.relist();
    });
    nameInput.addEventListener("input", () => {
      typed = true;
      error.textContent = "";
    });
    nameInput.addEventListener("keydown", (event) => {
      if (event.key !== "Enter") return;
      event.preventDefault();
      event.stopPropagation();
      void choose();
    });

    if (options.kind === "save") {
      nameInput.value = options.name ?? "";
      const dot = nameInput.value.lastIndexOf(".");
      if (!theirs) {
        nameInput.focus({ preventScroll: true });
        nameInput.setSelectionRange(0, dot > 0 ? dot : nameInput.value.length);
      }
    } else if (!theirs) {
      station.focusList();
    }
    void station.start().then(() => {
      // The place it starts at may be gone, or no longer this account's.
      const top = allowed("/") ? "/" : "/server";
      if (!closed && station.failed && station.folder !== top) return station.show(top);
      return undefined;
    });
  });
}

export interface FolderPickerOptions {
  title: string;
  confirmLabel: string;
  startPath: string;
  /** Paths being copied/moved: cannot be used as the destination. */
  exclude?: Set<string>;
}

/** Resolves with the chosen destination directory, or null when cancelled. */
export async function pickDestination(ctx: AppContext, lifecycle: AppLifecycle, options: FolderPickerOptions): Promise<string | null> {
  const exclude = [...(options.exclude ?? [])];
  const result = await openFileDialog(ctx, {
    kind: "folder",
    title: options.title,
    confirmLabel: options.confirmLabel,
    startPath: options.startPath,
    writes: true,
    ...(exclude.length > 0 ? { allows: (path: string) => !exclude.some((out) => path === out || path.startsWith(`${out}/`)) } : {}),
    signal: lifecycle.signal,
  });
  return result?.folder ?? null;
}

export interface FilePickerOptions {
  title: string;
  confirmLabel: string;
  startPath?: string;
  /** What the app opens, as a file input's `accept`: name extensions (`.pdf`) and media types (`image/*`). Empty: every file. */
  accept: string;
  multiple: boolean;
}

/** Resolves with the files the person chose, or null when they closed the dialog. */
export async function pickFiles(ctx: AppContext, lifecycle: AppLifecycle, options: FilePickerOptions): Promise<FileEntry[] | null> {
  const result = await openFileDialog(ctx, { kind: "files", ...options, signal: lifecycle.signal });
  return result?.entries ?? null;
}

/** Resolves with the path to save `name` at (the person agreed to replace what is there), or null. */
export async function pickSaveTarget(ctx: AppContext, lifecycle: AppLifecycle, options: { title: string; name: string; startPath?: string }): Promise<string | null> {
  const result = await openFileDialog(ctx, { kind: "save", confirmLabel: "Save", writes: true, ...options, signal: lifecycle.signal });
  return result?.path ?? null;
}

/**
 * Files to upload: from the person's RAST files or their computer, with
 * their bytes. Null when the dialog was closed.
 */
export async function chooseUploads(
  host: FileDialogHost,
  options: { title: string; confirmLabel: string; accept?: string; multiple?: boolean; startPath?: string | undefined; allows?: ((path: string) => boolean) | undefined; signal?: AbortSignal },
): Promise<File[] | null> {
  const result = await openFileDialog(host, { kind: "files", computer: true, ...options });
  if (!result) return null;
  if (result.files.length > 0) return result.files;
  const files: File[] = [];
  for (const entry of result.entries) {
    const response = await fetch(host.api.downloadUrl(entry.path), { credentials: "same-origin", signal: options.signal ?? null });
    if (!response.ok) throw new Error(response.status === 404 ? `${entry.name} is no longer there` : `the server answered ${response.status} for ${entry.name}`);
    files.push(new File([await response.blob()], entry.name, { type: entry.mime || "", lastModified: entry.modifiedAt || Date.now() }));
  }
  return files;
}
