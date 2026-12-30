// Desktop files: the desktop shows the Desktop folder of the account's Home
// (`/Desktop`), like Windows and macOS. Every file and folder on the desktop
// is a real item in that folder, so File Station shows the same things.
//
//   * drag files from File Station onto the desktop and back, or onto a
//     folder on the desktop; within one location they move, between
//     locations they copy (Ctrl copies, Shift moves), as in File Station;
//   * drag icons around the desktop to arrange them (Ctrl/Shift+click picks
//     several, and they move together);
//   * drop files from the computer to upload them to the desktop;
//   * double-click opens a folder in File Station and a file with its app
//     (or a preview); the context menus have New folder, Paste, Upload,
//     Cut, Copy, Rename and Delete.
//
// The apps on the desktop are shortcut files in the same folder
// (`Terminal.desktop`, see apps/files/shortcuts.ts): they show the app's icon
// and open the app, and File Station shows them too. Accounts from before
// that still have their app icons (shell/desktop-icons.ts) until the desktop
// turns them into shortcuts (shell/desktop.ts); until then file icons take the
// free cells around them. Where each file sits is remembered on this device,
// per account (shell/desktop-file-layout.ts).

import { ApiError, type ApiClient } from "../core/api";
import { accountPrefs } from "../core/prefs";
import { APP_DRAG_TYPE, type AppContext, type AppDefinition } from "../core/app";
import { displayFactor } from "../core/display";
import { h } from "../core/dom";
import { appIconSvg } from "../core/icons";
import type { RealtimeStore } from "../core/realtime";
import type { EventStream } from "../core/sse";
import type { Store } from "../core/store";
import type { ToastCenter } from "../core/toast";
import type { FileEntry, FileListing, FileRoot, Job } from "../core/types";
import { confirmDialog, contextMenu, type ContextMenuEntry } from "../core/ui";
import { AppLifecycle } from "../components/lifecycle";
import { activeFileDrag, droppedPaths, FILES_DRAG_TYPE, hasDragType, noteMoved, setActiveFileDrag, startFileDrag } from "../apps/files/drag";
import { prepareDrag } from "../apps/files/drag-out";
import {
  dropEffect,
  fileCategory,
  forgetClipboardPaths,
  getClipboard,
  setClipboard,
  uniqueName,
} from "../apps/files/explorer";
import { fileTypeIcon } from "../apps/files/explorer-icons";
import { openPreview } from "../apps/files/preview";
import { revealParams } from "../apps/files/reveal";
import {
  isShortcutEntry,
  shortcutFileName,
  shortcutLabel,
  shortcutText,
  ShortcutResolver,
  SHORTCUT_EXTENSION,
} from "../apps/files/shortcuts";
import {
  baseName,
  friendlyFileError,
  joinPath,
  openersFor,
  parentPath,
  previewKind,
  validateFileName,
} from "../apps/files/types";
import { UploadManager } from "../apps/files/upload";
import { coveredCells, translate, type Rect } from "./desktop-space";
import {
  cellsFrom,
  DESKTOP_FOLDER,
  desktopOrder,
  moveFiles,
  parseCells,
  placeFiles,
  serializeCells,
  storageKey,
  type FileCells,
} from "./desktop-file-layout";
import { neighbour, readingOrder, type BlockedCells, type Cell, type FillOrder, type Grid } from "./icon-layout";
import type { DesktopIcon } from "../core/appearance";

const DEFAULT_CELL = { w: 104, h: 108 };
const CELL_GAP = 4;
const MAX_ITEMS = 500;
const RELOAD_DELAY_MS = 250;
const JOB_POLL_MS = 800;
const JOB_TIMEOUT_MS = 15 * 60 * 1000;
/** Drops over these go to them, not to the desktop. */
const NOT_DROPPABLE = ".window, .taskbar, .menu-panel, .context-menu, .modal-backdrop, .toast, .upload-tray, .widget";

export interface DesktopFilesOptions {
  /** The file icon layer: laid out like the app icon layer, over the same area. */
  layer: HTMLElement;
  /** The whole desktop: receives drops. */
  desktop: HTMLElement;
  api: ApiClient;
  store: Store;
  events: EventStream;
  realtime: RealtimeStore;
  toast: ToastCenter;
  /** Whether this account may use File Station (else the desktop shows no files). */
  enabled(): boolean;
  /** Apps this account may open (for "Open with"). */
  apps(): AppDefinition[];
  openApp(appId: string, params?: unknown): void;
  /** Cells the app shortcuts and widgets use, in the desktop's pixels. */
  blockedRects(): Rect[];
  /** The file icons were laid out again (widgets make room). */
  onLayout?(): void;
  /** True once the apps on the desktop are shortcut files here (drops of apps then make shortcuts). */
  shortcuts?(): boolean;
  /** Extra menu items for a shortcut to `app` (pin to the taskbar…). */
  appMenuItems?(app: AppDefinition): ContextMenuEntry[];
}

export interface DesktopFiles {
  /** Lay the icons out again (the app icons or widgets moved). */
  relayout(): void;
  /** Read the Desktop folder again. */
  reload(): void;
  /** The cells file icons use, in the desktop's pixels. */
  occupiedRects(): Rect[];
  /** Items for the desktop's own context menu at a point on screen. */
  menuItems(clientX: number, clientY: number): ContextMenuEntry[];
  /** True when a shortcut to the app is on the desktop. */
  hasShortcut(appId: string): boolean;
  /** Put a shortcut to `app` on the desktop (at `at`, else the first free cell); false when it failed. */
  addShortcut(app: AppDefinition, at?: Cell | null): Promise<boolean>;
  /** Move the desktop's shortcuts to the app to the recycle bin. */
  removeShortcuts(appId: string): Promise<void>;
  /**
   * Write a shortcut for each app at its cell (apps that already have one are
   * skipped). Resolves true when every app has a shortcut. Nothing is drawn
   * from then until the next `reload()`, so the icons appear in their places
   * at once (after the app icons made way).
   */
  seed(items: Array<{ app: AppDefinition; cell: Cell }>): Promise<boolean>;
  dispose(): void;
}

interface Shown {
  entry: FileEntry;
  cell: Cell;
}

export function createDesktopFiles(options: DesktopFilesOptions): DesktopFiles {
  const { layer, desktop, api, toast } = options;
  const marker = h("div", { class: "desktop-icon-drop", ariaHidden: true, hidden: true });
  const buttons = new Map<string, HTMLButtonElement>();
  const disposers: Array<() => void> = [];
  const disposeCallbacks = new Set<() => void>();
  let entries: FileEntry[] = [];
  let shown: Shown[] = [];
  let grid: Grid = { cols: 1, rows: 1 };
  let cell = { ...DEFAULT_CELL };
  let order: FillOrder = "columns";
  let selected = new Set<string>();
  let focusPath: string | null = null;
  let signature = "";
  let disposed = false;
  let loading = false;
  let loadAgain = false;
  let reloadTimer: number | undefined;
  let renaming: string | null = null;
  let roots: FileRoot[] | null = null;
  /** True while shortcuts are being written (the icons appear when it is done). */
  let holding = false;
  const resolver = new ShortcutResolver(api);
  /** The app each shortcut on the desktop opens, by path. */
  let appOf = new Map<string, string>();
  const findApp = (id: string): AppDefinition | undefined => options.apps().find((app) => app.id === id);
  /** Cells for names that are about to appear (a drop, a new folder). */
  const pending: FileCells = {};
  let folderReady = false;

  // A small stand-in for an app's context, for the dialogs File Station's
  // preview and uploads open over the whole desktop.
  const hostContext = {
    api,
    store: options.store,
    events: options.events,
    toast,
    root: desktop,
    params: null,
    window: { isClosed: () => disposed },
    desktop: { apps: () => options.apps() },
    openApp: (id: string, params?: unknown) => options.openApp(id, params),
    onDispose(callback: () => void) {
      disposeCallbacks.add(callback);
      return () => disposeCallbacks.delete(callback);
    },
  } as unknown as AppContext;
  const lifecycle = new AppLifecycle(hostContext);
  let uploads: UploadManager | null = null;
  const uploader = (): UploadManager => {
    if (!uploads) {
      uploads = new UploadManager(hostContext, lifecycle, {
        currentDir: () => DESKTOP_FOLDER,
        onUploaded: () => scheduleReload(),
        onDrained: () => scheduleReload(),
        maxUploadBytes: () => options.store.get().maxUploadBytes,
      });
      uploads.el.classList.add("desktop-upload-tray");
      desktop.appendChild(uploads.el);
    }
    return uploads;
  };

  // ------------------------------------------------------------- positions
  const userKey = (): string | null => {
    const id = options.store.get().user?.id;
    return id === undefined || id === null ? null : storageKey(id);
  };
  function readCells(): FileCells {
    const key = userKey();
    if (!key) return {};
    return parseCells(accountPrefs.getItem(key));
  }
  function writeCells(cells: FileCells): void {
    const key = userKey();
    if (!key) return;
    accountPrefs.setItem(key, serializeCells(cells));
  }
  let cells = readCells();

  function saveCells(update: FileCells): void {
    cells = { ...cells, ...update };
    writeCells(cells);
  }

  // ---------------------------------------------------------------- layout
  function measure(): void {
    const style = getComputedStyle(layer);
    const width = layer.clientWidth;
    const height = layer.clientHeight;
    const columns = Number.parseInt(style.getPropertyValue("--icon-columns"), 10);
    const cellH = Number.parseFloat(style.getPropertyValue("--icon-cell-h")) || DEFAULT_CELL.h;
    let cellW = Number.parseFloat(style.getPropertyValue("--icon-cell-w")) || DEFAULT_CELL.w;
    let cols: number;
    if (Number.isInteger(columns) && columns > 0) {
      cols = columns;
      if (width > 0) cellW = width / columns;
      order = "rows";
    } else {
      cols = Math.floor(width / cellW);
      order = "columns";
    }
    grid = { cols: Math.max(1, cols), rows: Math.max(1, Math.floor(height / cellH)) };
    cell = { w: cellW, h: cellH };
  }

  function blockedCells(): BlockedCells {
    const rects = options.blockedRects();
    if (rects.length === 0) return new Set();
    const local = rects.map((rect) => translate(rect, -layer.offsetLeft, -layer.offsetTop));
    return coveredCells(local, cell, grid);
  }

  function position(el: HTMLElement, at: Cell): void {
    el.style.left = `${Math.round(at.col * cell.w + CELL_GAP / 2)}px`;
    el.style.top = `${Math.round(at.row * cell.h + CELL_GAP / 2)}px`;
    el.style.width = `${Math.round(cell.w - CELL_GAP)}px`;
    el.style.height = `${Math.round(cell.h - CELL_GAP)}px`;
  }

  const icons = (): DesktopIcon[] => shown.map((item) => ({ id: item.entry.name, ...item.cell }));

  function cellAt(clientX: number, clientY: number): Cell {
    const rect = layer.getBoundingClientRect();
    const f = displayFactor();
    const col = Math.floor((clientX - rect.left) / f / cell.w);
    const row = Math.floor((clientY - rect.top) / f / cell.h);
    return {
      col: Math.max(0, Math.min(grid.cols - 1, col)),
      row: Math.max(0, Math.min(grid.rows - 1, row)),
    };
  }

  function render(force = false): void {
    if (disposed || renaming || holding) return;
    // Keep the dragged icons in the page until the drag ends.
    if (!force && layer.classList.contains("is-arranging")) return;
    if (!options.enabled()) {
      shown = [];
      layer.replaceChildren();
      buttons.clear();
      signature = "";
      return;
    }
    measure();
    // Names that were just dropped or made take their cell.
    const fresh: FileCells = {};
    for (const entry of entries) {
      const at = pending[entry.name];
      if (at) {
        fresh[entry.name] = at;
        delete pending[entry.name];
      }
    }
    if (Object.keys(fresh).length > 0) saveCells(fresh);
    const sorted = desktopOrder(entries);
    const placed = placeFiles(
      sorted.map((entry) => entry.name),
      cells,
      grid,
      order,
      blockedCells(),
    );
    const byName = new Map(sorted.map((entry) => [entry.name, entry]));
    shown = placed.flatMap((icon) => {
      const entry = byName.get(icon.id);
      return entry ? [{ entry, cell: { col: icon.col, row: icon.row } }] : [];
    });
    const nextSignature = JSON.stringify([
      shown.map((item) => [item.entry.path, item.entry.kind, item.cell, appOf.get(item.entry.path) ?? null]),
      options.apps().map((app) => app.id),
      grid,
      cell,
    ]);
    if (!force && nextSignature === signature) {
      updateSelection();
      return;
    }
    signature = nextSignature;
    const active = document.activeElement;
    const focused = active instanceof HTMLElement && layer.contains(active) ? (active.dataset.path ?? null) : null;
    layer.replaceChildren(marker);
    buttons.clear();
    const paths = new Set(shown.map((item) => item.entry.path));
    selected = new Set([...selected].filter((path) => paths.has(path)));
    if (focusPath && !paths.has(focusPath)) focusPath = null;
    const ordered = readingOrder(icons(), order);
    const byId = new Map(shown.map((item) => [item.entry.name, item]));
    for (const icon of ordered) {
      const item = byId.get(icon.id);
      if (!item) continue;
      const button = iconButton(item.entry);
      position(button, item.cell);
      buttons.set(item.entry.path, button);
      layer.appendChild(button);
    }
    updateSelection();
    if (focused) buttons.get(focused)?.focus();
    options.onLayout?.();
  }

  function occupiedRects(): Rect[] {
    return shown.map((item) => ({
      left: layer.offsetLeft + item.cell.col * cell.w,
      top: layer.offsetTop + item.cell.row * cell.h,
      width: cell.w,
      height: cell.h,
    }));
  }

  // -------------------------------------------------------------- loading
  async function ensureFolder(): Promise<boolean> {
    if (folderReady) return true;
    try {
      await api.post("/api/files/mkdir", { path: DESKTOP_FOLDER });
    } catch (error) {
      // 409: it is already there.
      if (!(error instanceof ApiError && error.status === 409)) return false;
    }
    folderReady = true;
    return true;
  }

  async function load(): Promise<void> {
    if (disposed) return;
    if (!options.enabled()) {
      entries = [];
      render(true);
      return;
    }
    if (loading) {
      loadAgain = true;
      return;
    }
    loading = true;
    try {
      let listing: FileListing | null = null;
      try {
        listing = await api.get<FileListing>("/api/files", { path: DESKTOP_FOLDER, perPage: MAX_ITEMS });
        folderReady = true;
      } catch (error) {
        if (error instanceof ApiError && error.status === 404 && (await ensureFolder())) {
          listing = await api.get<FileListing>("/api/files", { path: DESKTOP_FOLDER, perPage: MAX_ITEMS });
        } else {
          throw error;
        }
      }
      if (disposed) return;
      const items = (listing?.items ?? []).filter((entry) => !entry.name.startsWith("."));
      // Which app each shortcut opens (read once per version of the file).
      const apps = new Map<string, string>();
      await Promise.all(
        items.filter(isShortcutEntry).map(async (entry) => {
          const appId = await resolver.resolve(entry);
          if (appId) apps.set(entry.path, appId);
        }),
      );
      if (disposed) return;
      entries = items;
      appOf = apps;
      resolver.retain(items.map((entry) => entry.path));
      // Forget the places of files that are gone.
      const names = new Set(entries.map((entry) => entry.name));
      const kept: FileCells = {};
      let dropped = false;
      for (const [name, at] of Object.entries(cells)) {
        if (names.has(name)) kept[name] = at;
        else dropped = true;
      }
      if (dropped) {
        cells = kept;
        writeCells(cells);
      }
      render();
    } catch {
      // No access to Home (or offline): the desktop shows no files for now.
      if (!disposed && entries.length > 0) {
        entries = [];
        render(true);
      }
    } finally {
      loading = false;
      if (loadAgain && !disposed) {
        loadAgain = false;
        void load();
      }
    }
  }

  function scheduleReload(): void {
    if (disposed) return;
    window.clearTimeout(reloadTimer);
    reloadTimer = window.setTimeout(() => void load(), RELOAD_DELAY_MS);
  }

  async function fileRoots(): Promise<FileRoot[]> {
    if (roots) return roots;
    try {
      const list = await api.get<FileRoot[]>("/api/files/roots");
      roots = Array.isArray(list) && list.length > 0 ? list : [{ name: "Home", path: "/", kind: "home" }];
    } catch {
      return [{ name: "Home", path: "/", kind: "home" }];
    }
    return roots;
  }
  const knownRoots = (): FileRoot[] => roots ?? [{ name: "Home", path: "/", kind: "home" }];

  // ------------------------------------------------------------ selection
  function updateSelection(): void {
    if (selected.size > 0) prepareDrag(selectedEntries(), DESKTOP_FOLDER);
    const tabTarget = focusPath && buttons.has(focusPath) ? focusPath : ([...buttons.keys()][0] ?? null);
    for (const [path, button] of buttons) {
      const isSelected = selected.has(path);
      button.classList.toggle("is-selected", isSelected);
      button.setAttribute("aria-selected", String(isSelected));
      button.tabIndex = path === tabTarget ? 0 : -1;
    }
  }

  function selectOnly(path: string, focus = false): void {
    selected = new Set([path]);
    focusPath = path;
    updateSelection();
    if (focus) buttons.get(path)?.focus();
  }

  function clickSelect(event: MouseEvent, entry: FileEntry): void {
    if (event.ctrlKey || event.metaKey) {
      if (selected.has(entry.path)) selected.delete(entry.path);
      else selected.add(entry.path);
      focusPath = entry.path;
      updateSelection();
      return;
    }
    if (event.shiftKey) {
      selected.add(entry.path);
      focusPath = entry.path;
      updateSelection();
      return;
    }
    selectOnly(entry.path);
  }

  const selectedEntries = (): FileEntry[] =>
    shown.filter((item) => selected.has(item.entry.path)).map((item) => item.entry);

  // ---------------------------------------------------------------- icons
  function iconButton(entry: FileEntry): HTMLButtonElement {
    const isDir = entry.kind === "dir";
    const appId = appOf.get(entry.path);
    const app = appId ? findApp(appId) : undefined;
    let button: HTMLButtonElement;
    if (appId) {
      // A shortcut: the app's own icon and name, like the app icons.
      const label = shortcutLabel(entry.name);
      button = h(
        "button",
        {
          class: `desktop-icon desktop-file is-shortcut${app ? "" : " is-unavailable"}`,
          type: "button",
          role: "option",
          ariaLabel: app ? `${label}, shortcut to ${app.name}` : `${label}, shortcut to an app you can't open`,
          title: app ? `${label}\n${app.description}` : `${label} (not available to your account)`,
          tabIndex: -1,
          dataset: { path: entry.path, kind: entry.kind, shortcut: appId },
        },
        h("span", { class: "desktop-icon-glyph" }, appIconSvg(appId, app?.icon ?? "apps", 30)),
        h("span", { class: "desktop-icon-label" }, label),
      );
    } else {
      button = h(
        "button",
        {
          class: `desktop-icon desktop-file${isDir ? " is-folder" : ""}`,
          type: "button",
          role: "option",
          ariaLabel: `${entry.name}${isDir ? ", folder" : ""}`,
          title: entry.name,
          tabIndex: -1,
          dataset: { path: entry.path, kind: entry.kind },
        },
        h("span", { class: "desktop-file-glyph" }, fileTypeIcon(fileCategory(entry), 44)),
        h("span", { class: "desktop-icon-label" }, entry.name),
      );
    }
    button.draggable = true;
    button.addEventListener("click", (event) => clickSelect(event, entry));
    button.addEventListener("dblclick", () => openEntry(entry));
    button.addEventListener("focus", () => {
      focusPath = entry.path;
    });
    button.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      event.stopPropagation();
      if (!selected.has(entry.path)) selectOnly(entry.path);
      openItemMenu(event.clientX, event.clientY);
    });
    button.addEventListener("keydown", (event) => onKey(event, entry, button));
    button.addEventListener("dragstart", (event) => startDrag(event, entry));
    button.addEventListener("dragend", () => {
      endDrag();
      render();
    });
    return button;
  }

  function onKey(event: KeyboardEvent, entry: FileEntry, button: HTMLButtonElement): void {
    if (renaming) return;
    if (event.key === "Enter") {
      event.preventDefault();
      for (const item of selected.has(entry.path) ? selectedEntries() : [entry]) openEntry(item);
      return;
    }
    if (event.key === " ") {
      event.preventDefault();
      clickSelect(event as unknown as MouseEvent, entry);
      return;
    }
    if (event.key === "F2") {
      event.preventDefault();
      startRename(entry);
      return;
    }
    if (event.key === "Delete") {
      event.preventDefault();
      if (!selected.has(entry.path)) selectOnly(entry.path);
      void deleteSelected();
      return;
    }
    if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
      event.preventDefault();
      if (!selected.has(entry.path)) selectOnly(entry.path);
      const rect = button.getBoundingClientRect();
      openItemMenu(rect.left, rect.bottom);
      return;
    }
    const mod = event.ctrlKey || event.metaKey;
    if (mod && event.key.toLowerCase() === "c") {
      event.preventDefault();
      clip("copy");
      return;
    }
    if (mod && event.key.toLowerCase() === "x") {
      event.preventDefault();
      clip("cut");
      return;
    }
    if (mod && event.key.toLowerCase() === "v") {
      event.preventDefault();
      void paste(null);
      return;
    }
    if (mod && event.key.toLowerCase() === "a") {
      event.preventDefault();
      selected = new Set(shown.map((item) => item.entry.path));
      updateSelection();
      return;
    }
    const directions: Record<string, "up" | "down" | "left" | "right"> = {
      ArrowUp: "up",
      ArrowDown: "down",
      ArrowLeft: "left",
      ArrowRight: "right",
    };
    const direction = directions[event.key];
    if (direction) {
      event.preventDefault();
      const from = shown.find((item) => item.entry.path === entry.path);
      if (!from) return;
      const next = neighbour(icons(), from.cell, direction);
      const target = next ? shown.find((item) => item.entry.name === next.id) : undefined;
      if (!target) return;
      if (event.shiftKey) {
        selected.add(target.entry.path);
        focusPath = target.entry.path;
        updateSelection();
        buttons.get(target.entry.path)?.focus();
      } else {
        selectOnly(target.entry.path, true);
      }
    }
  }

  // --------------------------------------------------------------- opening
  function openEntry(entry: FileEntry): void {
    if (entry.kind === "dir") {
      options.openApp("files", { path: entry.path });
      return;
    }
    const appId = appOf.get(entry.path);
    if (appId) {
      if (findApp(appId)) options.openApp(appId);
      else toast.info(`${shortcutLabel(entry.name)} opens an app that isn't available to your account.`);
      return;
    }
    const app = openersFor(options.apps(), entry)[0];
    if (app) {
      options.openApp(app.id, { path: entry.path });
    } else if (previewKind(entry)) {
      openPreview(hostContext, lifecycle, entry);
    } else {
      showInFileStation(entry.path);
    }
  }

  function showInFileStation(path: string): void {
    options.openApp("files", revealParams(path));
  }

  // ------------------------------------------------------------ the menus
  function openItemMenu(x: number, y: number): void {
    const list = selectedEntries();
    const first = list[0];
    if (!first) return;
    const single = list.length === 1;
    const items: ContextMenuEntry[] = [
      { label: "Open", icon: first.kind === "dir" ? "folder" : "file", onClick: () => list.forEach(openEntry) },
    ];
    const shortcutApp = single ? findApp(appOf.get(first.path) ?? "") : undefined;
    if (shortcutApp) items.push(...(options.appMenuItems?.(shortcutApp) ?? []));
    if (single && first.kind === "file" && !appOf.has(first.path)) {
      for (const app of openersFor(options.apps(), first)) {
        items.push({
          label: `Open with ${app.name}`,
          icon: app.icon,
          onClick: () => options.openApp(app.id, { path: first.path }),
        });
      }
      if (previewKind(first))
        items.push({ label: "Preview", icon: "eye", onClick: () => openPreview(hostContext, lifecycle, first) });
    }
    if (single)
      items.push({ label: "Show in File Station", icon: "files", onClick: () => showInFileStation(first.path) });
    items.push(
      "separator",
      { label: "Cut", icon: "cut", shortcut: "Ctrl+X", onClick: () => clip("cut") },
      { label: "Copy", icon: "copy", shortcut: "Ctrl+C", onClick: () => clip("copy") },
    );
    if (single && first.kind === "dir") {
      items.push({
        label: "Paste into folder",
        icon: "paste",
        disabled: !getClipboard(),
        onClick: () => void paste(first.path),
      });
    }
    items.push(
      "separator",
      {
        label: "Rename",
        icon: "edit",
        shortcut: "F2",
        disabled: !single || !first.writable,
        onClick: () => startRename(first),
      },
      { label: "Delete", icon: "trash", shortcut: "Del", danger: true, onClick: () => void deleteSelected() },
    );
    contextMenu(x, y, items, { ariaLabel: single ? first.name : `${list.length} items` });
  }

  function menuItems(clientX: number, clientY: number): ContextMenuEntry[] {
    if (!options.enabled()) return [];
    const at = cellAt(clientX, clientY);
    const clipboard = getClipboard();
    return [
      { label: "New folder", icon: "folder", onClick: () => void newFolder(at) },
      {
        label: clipboard && clipboard.paths.length > 1 ? `Paste ${clipboard.paths.length} items` : "Paste",
        icon: "paste",
        shortcut: "Ctrl+V",
        disabled: !clipboard,
        onClick: () => void paste(null, at),
      },
      { label: "Upload files…", icon: "upload", onClick: () => chooseUploads(at) },
      {
        label: "Open Desktop folder",
        icon: "files",
        onClick: () => options.openApp("files", { path: DESKTOP_FOLDER }),
      },
      { label: "Refresh", icon: "refresh", onClick: () => void load() },
    ];
  }

  // --------------------------------------------------------------- actions
  function clip(mode: "copy" | "cut"): void {
    const paths = selectedEntries().map((entry) => entry.path);
    if (paths.length === 0) return;
    setClipboard({ mode, paths, from: DESKTOP_FOLDER });
    toast.info(
      `${paths.length === 1 ? "1 item" : `${paths.length} items`} ${mode === "cut" ? "cut" : "copied"}. Paste in File Station or on the desktop.`,
    );
  }

  async function paste(into: string | null, at?: Cell): Promise<void> {
    const clipboard = getClipboard();
    if (!clipboard) return;
    const dest = into ?? DESKTOP_FOLDER;
    const kind = clipboard.mode === "cut" ? "move" : "copy";
    const done = await transfer(kind, clipboard.paths, dest, at ?? null);
    if (done && kind === "move") forgetClipboardPaths(done);
  }

  async function newFolder(at: Cell): Promise<void> {
    if (!(await ensureFolder())) {
      toast.error("Could not open the Desktop folder in your Home.");
      return;
    }
    const name = uniqueName(
      "New folder",
      entries.map((entry) => entry.name),
    );
    try {
      await api.post("/api/files/mkdir", { path: joinPath(DESKTOP_FOLDER, name) });
    } catch (error) {
      toast.error(`Could not make the folder: ${friendlyFileError(error)}`);
      return;
    }
    pending[name] = firstFree(at);
    await load();
    const made = shown.find((item) => item.entry.name === name);
    if (made) {
      selectOnly(made.entry.path, true);
      startRename(made.entry);
    }
  }

  function firstFree(at: Cell): Cell {
    return cellsFrom(icons(), ["_"], at, grid, blockedCells(), order)["_"] ?? at;
  }

  function startRename(entry: FileEntry): void {
    const button = buttons.get(entry.path);
    const label = button?.querySelector<HTMLElement>(".desktop-icon-label");
    if (!button || !label || renaming) return;
    renaming = entry.path;
    const input = h("input", { class: "desktop-file-rename", type: "text", ariaLabel: "New name", spellcheck: false });
    input.value = entry.name;
    label.replaceWith(input);
    button.draggable = false;
    button.classList.add("is-renaming");
    const dot = entry.kind === "file" ? entry.name.lastIndexOf(".") : -1;
    input.focus();
    input.setSelectionRange(0, dot > 0 ? dot : entry.name.length);
    let finished = false;
    const finish = async (commit: boolean): Promise<void> => {
      if (finished) return;
      finished = true;
      const next = input.value.trim();
      renaming = null;
      if (!commit || next === entry.name || next === "") {
        render(true);
        buttons.get(entry.path)?.focus();
        return;
      }
      const problem = validateFileName(next);
      if (problem) {
        toast.error(problem);
        render(true);
        return;
      }
      try {
        await api.post("/api/files/rename", { path: entry.path, newName: next });
        const at = cells[entry.name] ?? shown.find((item) => item.entry.path === entry.path)?.cell;
        if (at) pending[next] = at;
        selected = new Set([joinPath(DESKTOP_FOLDER, next)]);
        focusPath = joinPath(DESKTOP_FOLDER, next);
      } catch (error) {
        toast.error(`Rename failed: ${friendlyFileError(error)}`);
      }
      await load();
      render(true);
      if (focusPath) buttons.get(focusPath)?.focus();
    };
    input.addEventListener("keydown", (event) => {
      event.stopPropagation();
      if (event.key === "Enter") {
        event.preventDefault();
        void finish(true);
      } else if (event.key === "Escape") {
        event.preventDefault();
        void finish(false);
      }
    });
    input.addEventListener("blur", () => void finish(true));
    input.addEventListener("pointerdown", (event) => event.stopPropagation());
    input.addEventListener("click", (event) => event.stopPropagation());
    input.addEventListener("dblclick", (event) => event.stopPropagation());
  }

  async function deleteSelected(): Promise<void> {
    const list = selectedEntries();
    if (list.length === 0) return;
    const what = list.length === 1 ? `“${list[0]?.name ?? ""}”` : `these ${list.length} items`;
    const ok = await confirmDialog({
      title: "Move to recycle bin",
      message: `Move ${what} to the recycle bin? You can restore them later in File Station.`,
      confirmLabel: "Move to recycle bin",
      danger: true,
    });
    if (!ok) return;
    const paths = list.map((entry) => entry.path);
    try {
      noteMoved(paths);
      const response = await api.post<{ jobId?: string } | null>("/api/files/delete", { paths });
      forgetClipboardPaths(paths);
      selected.clear();
      if (response?.jobId) await waitForJob(response.jobId, "Delete");
    } catch (error) {
      toast.error(`Delete failed: ${friendlyFileError(error)}`);
    }
    await load();
  }

  function chooseUploads(at: Cell): void {
    const input = h("input", { type: "file", multiple: true, hidden: true });
    input.addEventListener("change", () => {
      const files = input.files;
      input.remove();
      if (files && files.length > 0) void upload(files, DESKTOP_FOLDER, at);
    });
    document.body.appendChild(input);
    input.click();
  }

  async function upload(files: FileList | File[], dest: string, at: Cell | null): Promise<void> {
    const list = Array.from(files);
    if (dest === DESKTOP_FOLDER) {
      if (!(await ensureFolder())) {
        toast.error("Could not open the Desktop folder in your Home.");
        return;
      }
      if (at)
        Object.assign(
          pending,
          cellsFrom(
            icons(),
            list.map((file) => file.name),
            at,
            grid,
            blockedCells(),
            order,
          ),
        );
    }
    uploader().enqueue(list, dest);
  }

  /**
   * Copy or move `paths` into `dest` as a job (items already there are
   * skipped); new desktop items land at `at`. Returns the paths that went.
   */
  async function transfer(
    kind: "copy" | "move",
    paths: string[],
    dest: string,
    at: Cell | null,
  ): Promise<string[] | null> {
    let list = paths.filter((path) => !(kind === "move" && parentPath(path) === dest));
    if (list.some((path) => dest === path || dest.startsWith(`${path}/`))) {
      toast.warning("A folder can't be copied or moved into itself.");
      return null;
    }
    if (list.length === 0) return null;
    if (dest === DESKTOP_FOLDER && !(await ensureFolder())) {
      toast.error("Could not open the Desktop folder in your Home.");
      return null;
    }
    let taken: Set<string>;
    try {
      const listing = await api.get<FileListing>("/api/files", { path: dest, perPage: MAX_ITEMS });
      taken = new Set((listing?.items ?? []).map((entry) => entry.name));
    } catch (error) {
      toast.error(`Could not open the folder: ${friendlyFileError(error)}`);
      return null;
    }
    const skipped = list.filter((path) => taken.has(baseName(path)));
    list = list.filter((path) => !taken.has(baseName(path)));
    if (skipped.length > 0) {
      toast.warning(
        skipped.length === 1
          ? `“${baseName(skipped[0] ?? "")}” is already there, so it was skipped.`
          : `${skipped.length} items are already there, so they were skipped.`,
      );
    }
    if (list.length === 0) return null;
    if (dest === DESKTOP_FOLDER && at) {
      Object.assign(pending, cellsFrom(icons(), list.map(baseName), at, grid, blockedCells(), order));
    }
    if (kind === "move") noteMoved(list);
    try {
      const response = await api.post<{ jobId?: string } | null>(
        kind === "copy" ? "/api/files/copy" : "/api/files/move",
        {
          paths: list,
          destDir: dest,
        },
      );
      if (response?.jobId && !(await waitForJob(response.jobId, kind === "copy" ? "Copy" : "Move"))) return null;
    } catch (error) {
      toast.error(`${kind === "copy" ? "Copy" : "Move"} failed: ${friendlyFileError(error)}`);
      return null;
    } finally {
      scheduleReload();
    }
    return list;
  }

  /** Wait for a file job; false when it failed or was cancelled (a toast says so). */
  async function waitForJob(jobId: string, label: string): Promise<boolean> {
    const started = Date.now();
    while (!disposed && Date.now() - started < JOB_TIMEOUT_MS) {
      await new Promise((resolve) => window.setTimeout(resolve, JOB_POLL_MS));
      let job: Job | null = null;
      try {
        job = await api.get<Job>(`/api/jobs/${encodeURIComponent(jobId)}`);
      } catch {
        continue;
      }
      if (job?.status === "done") return true;
      if (job?.status === "failed") {
        toast.error(`${label} failed: ${job.message || "unknown error"}`);
        return false;
      }
      if (job?.status === "cancelled") {
        toast.warning(`${label} was cancelled`);
        return false;
      }
    }
    return false;
  }

  // ------------------------------------------------------------ shortcuts
  /** `Name.desktop`, or `Name (2).desktop` when that name is taken. */
  function freeName(base: string, taken: Set<string>): string {
    if (!taken.has(base.toLowerCase())) return base;
    const stem = shortcutLabel(base);
    for (let n = 2; n < 1000; n += 1) {
      const candidate = `${stem} (${n})${SHORTCUT_EXTENSION}`;
      if (!taken.has(candidate.toLowerCase())) return candidate;
    }
    return `${stem} (${Date.now()})${SHORTCUT_EXTENSION}`;
  }

  /** Write a shortcut to `app` into the Desktop folder; resolves with its name. */
  async function writeShortcut(app: AppDefinition, taken: Set<string>): Promise<string> {
    const name = freeName(shortcutFileName(app), taken);
    taken.add(name.toLowerCase());
    const file = new File([shortcutText(app)], name, { type: "text/plain" });
    const entry = await api.upload(DESKTOP_FOLDER, file, { name });
    if (entry && typeof entry.path === "string") resolver.remember(entry, app.id);
    return name;
  }

  const hasShortcut = (appId: string): boolean => [...appOf.values()].includes(appId);

  async function addShortcut(app: AppDefinition, at: Cell | null = null): Promise<boolean> {
    if (!options.enabled()) return false;
    if (hasShortcut(app.id)) {
      toast.info(`${app.name} is already on the desktop.`);
      return true;
    }
    if (!(await ensureFolder())) {
      toast.error("Could not open the Desktop folder in your Home.");
      return false;
    }
    try {
      const taken = new Set(entries.map((entry) => entry.name.toLowerCase()));
      const name = await writeShortcut(app, taken);
      if (at) Object.assign(pending, cellsFrom(icons(), [name], at, grid, blockedCells(), order));
      toast.success(`Added ${app.name} to the desktop`);
      return true;
    } catch (error) {
      toast.error(`Could not add ${app.name} to the desktop: ${friendlyFileError(error)}`);
      return false;
    } finally {
      await load();
    }
  }

  async function removeShortcuts(appId: string): Promise<void> {
    const paths = entries.filter((entry) => appOf.get(entry.path) === appId).map((entry) => entry.path);
    if (paths.length === 0) return;
    const app = findApp(appId);
    const at = shown.find((item) => item.entry.path === paths[0])?.cell ?? null;
    try {
      noteMoved(paths);
      const response = await api.post<{ jobId?: string } | null>("/api/files/delete", { paths });
      forgetClipboardPaths(paths);
      for (const path of paths) selected.delete(path);
      if (response?.jobId && !(await waitForJob(response.jobId, "Delete"))) return;
      if (app) {
        toast.info(`${app.name} was removed from the desktop`, {
          action: { label: "Undo", onClick: () => void addShortcut(app, at) },
        });
      }
    } catch (error) {
      toast.error(`Could not remove the shortcut: ${friendlyFileError(error)}`);
    } finally {
      await load();
    }
  }

  async function seed(items: Array<{ app: AppDefinition; cell: Cell }>): Promise<boolean> {
    if (!options.enabled()) return false;
    holding = true;
    try {
      if (!(await ensureFolder())) return false;
      const listing = await api.get<FileListing>("/api/files", { path: DESKTOP_FOLDER, perPage: MAX_ITEMS });
      const existing = listing?.items ?? [];
      const have = new Set<string>();
      await Promise.all(
        existing.filter(isShortcutEntry).map(async (entry) => {
          const appId = await resolver.resolve(entry);
          if (appId) have.add(appId);
        }),
      );
      const taken = new Set(existing.map((entry) => entry.name.toLowerCase()));
      const placed: FileCells = {};
      let ok = true;
      for (const { app, cell: at } of items) {
        if (disposed) return false;
        if (have.has(app.id)) continue;
        try {
          placed[await writeShortcut(app, taken)] = at;
          have.add(app.id);
        } catch (error) {
          // 409: the name is taken now (another tab is doing the same); that tab writes it.
          if (!(error instanceof ApiError && error.status === 409)) ok = false;
        }
      }
      saveCells(placed);
      return ok;
    } catch {
      return false;
    }
  }

  // ---------------------------------------------------------- drag and drop
  let grabbed: string | null = null;

  function startDrag(event: DragEvent, entry: FileEntry): void {
    if (renaming || !event.dataTransfer) {
      event.preventDefault();
      return;
    }
    if (!selected.has(entry.path)) selectOnly(entry.path);
    const entries = selectedEntries();
    const paths = entries.map((item) => item.path);
    grabbed = entry.name;
    startFileDrag(event.dataTransfer, entries, DESKTOP_FOLDER);
    void fileRoots();
    // After the browser took its picture of the dragged icon.
    window.setTimeout(() => {
      if (!activeFileDrag()) return;
      for (const path of paths) buttons.get(path)?.classList.add("is-drag-source");
    }, 0);
    layer.classList.add("is-arranging");
  }

  function endDrag(): void {
    grabbed = null;
    setActiveFileDrag(null);
    layer.classList.remove("is-arranging");
    for (const button of buttons.values()) button.classList.remove("is-drag-source");
    clearDropTarget();
  }

  let dropFolder: HTMLElement | null = null;
  function clearDropTarget(): void {
    marker.hidden = true;
    dropFolder?.classList.remove("is-drop-target");
    dropFolder = null;
  }

  /** What a drop at this event would do (null: nothing). */
  function dropPlan(
    event: DragEvent,
  ):
    | { kind: "arrange"; at: Cell }
    | { kind: "transfer"; effect: "copy" | "move"; dest: string; at: Cell | null; folder: HTMLElement | null }
    | { kind: "upload"; dest: string; at: Cell | null; folder: HTMLElement | null }
    | { kind: "app"; at: Cell }
    | null {
    if (!options.enabled()) return null;
    const target = event.target instanceof Element ? event.target : null;
    if (target?.closest(NOT_DROPPABLE)) return null;
    // An app from the Applications folder: a new shortcut where it is dropped.
    if (options.shortcuts?.() && hasDragType(event, APP_DRAG_TYPE)) {
      return { kind: "app", at: cellAt(event.clientX, event.clientY) };
    }
    const folder = target?.closest<HTMLElement>(".desktop-file.is-folder") ?? null;
    const folderPath = folder?.dataset.path ?? null;
    const at = folder ? null : cellAt(event.clientX, event.clientY);
    if (hasDragType(event, FILES_DRAG_TYPE) || activeFileDrag()) {
      const drag = activeFileDrag();
      const paths = drag?.paths ?? [];
      if (folderPath && paths.includes(folderPath)) {
        // Over one of the dragged items itself: arranging, not a drop into it.
        return drag?.from === DESKTOP_FOLDER ? { kind: "arrange", at: cellAt(event.clientX, event.clientY) } : null;
      }
      const dest = folderPath ?? DESKTOP_FOLDER;
      if (!folderPath && drag?.from === DESKTOP_FOLDER && paths.every((path) => parentPath(path) === DESKTOP_FOLDER)) {
        return at ? { kind: "arrange", at } : null;
      }
      const effect = drag
        ? dropEffect(paths, dest, knownRoots(), { ctrl: event.ctrlKey || event.metaKey, shift: event.shiftKey })
        : "copy";
      return effect ? { kind: "transfer", effect, dest, at, folder } : null;
    }
    if (hasDragType(event, "Files")) return { kind: "upload", dest: folderPath ?? DESKTOP_FOLDER, at, folder };
    return null;
  }

  function showDropTarget(plan: NonNullable<ReturnType<typeof dropPlan>>): void {
    const folder = plan.kind === "arrange" || plan.kind === "app" ? null : plan.folder;
    if (folder !== dropFolder) {
      dropFolder?.classList.remove("is-drop-target");
      dropFolder = folder;
      folder?.classList.add("is-drop-target");
    }
    if (plan.at) {
      position(marker, plan.kind === "arrange" ? plan.at : firstFree(plan.at));
      marker.hidden = false;
    } else {
      marker.hidden = true;
    }
  }

  const onDragOver = (event: DragEvent): void => {
    const plan = dropPlan(event);
    if (!plan || !event.dataTransfer) {
      clearDropTarget();
      return;
    }
    event.preventDefault();
    event.dataTransfer.dropEffect =
      plan.kind === "arrange" ? "move" : plan.kind === "upload" || plan.kind === "app" ? "copy" : plan.effect;
    showDropTarget(plan);
  };

  const onDrop = (event: DragEvent): void => {
    const plan = dropPlan(event);
    clearDropTarget();
    if (!plan) return;
    event.preventDefault();
    if (plan.kind === "arrange") {
      const drag = activeFileDrag();
      const names = (drag?.paths ?? []).map(baseName);
      const grab = grabbed ?? names[0];
      if (grab) saveCells(moveFiles(icons(), names, grab, plan.at, grid, blockedCells()));
      endDrag();
      render(true);
      return;
    }
    if (plan.kind === "app") {
      const app = findApp(event.dataTransfer?.getData(APP_DRAG_TYPE) ?? "");
      if (app) void addShortcut(app, plan.at);
      return;
    }
    if (plan.kind === "upload") {
      const files = event.dataTransfer?.files;
      if (files && files.length > 0) void upload(files, plan.dest, plan.at);
      return;
    }
    const paths = droppedPaths(event);
    endDrag();
    void fileRoots()
      .then(() => transfer(plan.effect, paths, plan.dest, plan.at))
      .then((done) => {
        if (done && plan.effect === "move") forgetClipboardPaths(done);
      });
  };

  const onDragLeave = (event: DragEvent): void => {
    const next = event.relatedTarget;
    if (!(next instanceof Node) || !desktop.contains(next)) clearDropTarget();
  };
  desktop.addEventListener("dragover", onDragOver);
  desktop.addEventListener("drop", onDrop);
  desktop.addEventListener("dragleave", onDragLeave);
  const onDragEnd = (): void => {
    if (grabbed !== null) endDrag();
    else clearDropTarget();
  };
  document.addEventListener("dragend", onDragEnd);
  // Moved on another device.
  const kept = userKey();
  if (kept) {
    disposers.push(
      accountPrefs.on(kept, () => {
        cells = readCells();
        render(true);
      }),
    );
  }
  disposers.push(() => {
    desktop.removeEventListener("dragover", onDragOver);
    desktop.removeEventListener("drop", onDrop);
    desktop.removeEventListener("dragleave", onDragLeave);
    document.removeEventListener("dragend", onDragEnd);
  });

  // Clicking elsewhere on the desktop clears the selection.
  const onDesktopPointerDown = (event: PointerEvent): void => {
    if (event.target instanceof Element && event.target.closest(".desktop-file, .context-menu, .modal-backdrop"))
      return;
    if (event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (selected.size === 0) return;
    selected.clear();
    updateSelection();
  };
  desktop.addEventListener("pointerdown", onDesktopPointerDown);
  disposers.push(() => desktop.removeEventListener("pointerdown", onDesktopPointerDown));

  // ------------------------------------------------------------- realtime
  const touchesDesktop = (path: unknown): boolean =>
    typeof path === "string" && (path === DESKTOP_FOLDER || path.startsWith(`${DESKTOP_FOLDER}/`) || path === "/");
  disposers.push(
    options.realtime.on<{ path?: unknown; paths?: unknown; userId?: unknown; shareId?: unknown }>(
      "file.changed",
      (data) => {
        if (!data || typeof data !== "object" || data.shareId) return;
        const me = options.store.get().user?.id;
        if (typeof data.userId === "number" && data.userId !== me) return;
        const paths = Array.isArray(data.paths) ? data.paths : [];
        if (touchesDesktop(data.path) || paths.some(touchesDesktop)) scheduleReload();
      },
    ),
    options.realtime.on("files.resync", () => scheduleReload()),
  );

  if (typeof ResizeObserver === "function") {
    const observer = new ResizeObserver(() => render());
    observer.observe(layer);
    disposers.push(() => observer.disconnect());
  } else {
    const onResize = (): void => render();
    window.addEventListener("resize", onResize);
    disposers.push(() => window.removeEventListener("resize", onResize));
  }

  void load();

  return {
    relayout: () => render(),
    reload: () => {
      holding = false;
      cells = readCells();
      void load();
    },
    occupiedRects,
    menuItems,
    hasShortcut,
    addShortcut: (app, at) => addShortcut(app, at ?? null),
    removeShortcuts,
    seed,
    dispose() {
      disposed = true;
      window.clearTimeout(reloadTimer);
      endDrag();
      for (const dispose of disposers.splice(0)) dispose();
      for (const callback of [...disposeCallbacks]) callback();
      lifecycle.dispose();
      uploads?.el.remove();
      layer.replaceChildren();
    },
  };
}
