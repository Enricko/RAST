// File Station: an Explorer-style file manager. Back/forward/up and an
// address bar, a command bar, a navigation pane (Quick access, a folder tree
// per location, Recycle bin, storage), Details/List/Icon views, a details
// pane with previews, a status bar, cut/copy/paste between folders and
// locations, drag and drop, inline rename, search across subfolders and
// Windows keyboard shortcuts. Tabs sit in the title bar (tabs.ts), Ctrl+Z
// takes changes back (undo.ts), and a new window starts at Quick access
// (quick-page.ts). From the Finder: columns, a gallery, Space for a quick look
// and color tags (marks.ts). Uploads, downloads, share links, the recycle
// bin, realtime updates and access checks work as before.
//
// All user data is rendered with textContent through h() — never innerHTML.

import { accountPrefs } from "../../core/prefs";
import type { AppContext, AppDefinition } from "../../core/app";
import { ApiError, apiErrorMessage, responseError } from "../../core/api";
import { clear, h } from "../../core/dom";
import { debounceTask, getRealtime, type RealtimeStore } from "../../core/realtime";
import { createLiveIndicator, NoticeBar, quotedPath, type LiveIndicator } from "../../components/live";
import { formatBytes, formatBytesShort, formatDateTime, relativeTime } from "../../core/format";
import { appIconSvg, iconSvg } from "../../core/icons";
import { isPhoneScreen } from "../../core/wm";
import {
  confirmDialog,
  contextMenu,
  copyText,
  dialogOpen,
  promptDialog,
  type ContextMenuEntry,
} from "../../core/ui";
import { displayFactor } from "../../core/display";
import type { FileEntry, FileListing, FileRoot, TrashEntry } from "../../core/types";
import { AppLifecycle, isAbortError } from "../../components/lifecycle";
import { announceJob, forgetJob } from "../../core/announced-jobs";
import { watchJob, jobProgressFraction, jobProgressLabel, type JobUpdate } from "../../components/jobs";
import { Pager } from "../../components/pager";
import {
  isUnavailableError,
  progressBar,
  renderLoadFailure,
  unavailableReason,
  type ProgressHandle,
} from "../../components/states";
import { activeFileDrag, FILES_DRAG_TYPE, hasDragType, movedAway, noteMoved, setActiveFileDrag, startFileDrag } from "./drag";
import { prepareDrag } from "./drag-out";
import { openPreview, previewStage, type OpenPreview, type QuickLook } from "./preview";
import { revealPlace, type RevealPlace } from "./reveal";
import { askAi, canAskAi } from "../../core/ask-ai";
import { pickDestination } from "./picker";
import { PICK_LIMIT, PICK_SEARCH_PAGE, type PickMode } from "./pick-mode";
import { UploadManager } from "./upload";
import {
  ACCESS_CHANGED_ITEM_MESSAGE,
  ACCESS_CHANGED_MESSAGE,
  baseName,
  friendlyFileError,
  isAccessError,
  joinPath,
  listingItems,
  mainOpener,
  openersFor,
  parentPath,
  previewKind,
  validateFileName,
  type JobRef,
  type TextPayload,
  type TrashPage,
  type UsageStats,
} from "./types";
import { archiveUrl, isExtractable, type ShareLinkList } from "./share-links";
import { openShareDialog, openShareLinksList } from "./share-dialogs";
import { askConflict, askRestoreBoth, type ConflictAnswer } from "./conflicts";
import { droppedEntries, readDropped } from "./folders";
import {
  EXPLORER_VIEWS,
  NavHistory,
  dropEffect,
  fileCategory,
  findByPrefix,
  forgetClipboardPaths,
  getClipboard,
  isWithin,
  itemCount,
  moveFocus,
  normalizeTypedPath,
  onClipboardChange,
  parseView,
  pinsKey,
  placeName,
  readPins,
  readPref,
  renameSelectionEnd,
  rootOf,
  sameEntries,
  serverSortKey,
  setClipboard,
  sortExplorer,
  totalFileBytes,
  typeLabel,
  pageBefore,
  pickView,
  uniqueName,
  writePins,
  writePref,
  type ExplorerSortKey,
  type ExplorerView,
} from "./explorer";
import { fileTypeIcon } from "./explorer-icons";
import { isShortcutEntry, ShortcutResolver } from "./shortcuts";
import { openProperties } from "./properties";
import { Columns } from "./columns";
import { FileMarks, isTagColor, tagLabel, TAGS, wouldTag, type RecentFile, type TagColor } from "./marks";
import { quickPage } from "./quick-page";
import { canAddTab, matchTabs, newTab, QUICK_PLACE, savedTabs, TabStrip, TAG_PLACE, TRASH_PLACE, type FileTab, type TabLook } from "./tabs";
import { canUndo, clearUndo, inTurn, lastUndo, onUndoChange, pushUndo, stepOfJob, takeUndo, undoLabel, waysBack } from "./undo";

type Section = "files" | "trash" | "quick";

/** What a tab showed when another one opened. */
interface KeptPlace {
  items: FileEntry[];
  listing: FileListing | null;
  search: SearchPayload | null;
  total: number;
  page: number;
  query: string;
  folderFilter: boolean;
  selection: string[];
  focusPath: string | null;
  scroll: number;
}
type JobOutcome = "done" | "failed" | "cancelled";

const VIEW_KEY = "rast.files.view";
/** The file dialog keeps a view of its own. */
const PICK_VIEW_KEY = "rast.files.pickView";
const PANE_KEY = "rast.files.pane";
const CHECKS_KEY = "rast.files.checkboxes";
const SORT_KEY = "rast.files.sort";
/** Folders open in the tree, or items of the bin, told to other pages at most. */
const MOST_OPEN = 200;
/** Items a dialog kept with the window is about, at most. */
const MOST_TOLD = 30;
const MOST_TOLD_LETTERS = 1200;
/** A selection is told by its paths up to this many characters; a longer one by where it is in the list. */
const SPOKEN_PATHS = 10_000;

/** A selection as the account's pages tell each other. */
interface SharedSelection {
  /** The place it is in. */
  at: string;
  paths?: string[];
  /** From and to, in the list. */
  runs?: Array<[number, number]>;
  focus?: string;
}

function sharedSelection(value: unknown): SharedSelection | null {
  const { at, paths, runs, focus } = (value ?? {}) as Record<string, unknown>;
  if (typeof at !== "string") return null;
  const between = (run: unknown): run is [number, number] => Array.isArray(run) && run.length === 2 && run.every((n) => Number.isInteger(n) && n >= 0);
  return {
    at,
    ...(Array.isArray(paths) ? { paths: paths.filter((path): path is string => typeof path === "string") } : {}),
    ...(Array.isArray(runs) ? { runs: runs.filter(between) } : {}),
    ...(typeof focus === "string" ? { focus } : {}),
  };
}
const PER_PAGE_DEFAULT = 100;
const PER_PAGE_CHOICES = [50, 100, 200, 500];
/** How often an open Server folder looks again (it changes outside RAST too). */
const SERVER_REFRESH_MS = 5000;
/** Image thumbnails load only for pictures up to this size. */
const THUMB_MAX_BYTES = 12 * 1024 * 1024;
/** How much of a text file the details pane shows. */
const TEXT_PEEK_BYTES = 4096;
/** Folder tree: deepest level opened automatically to show where you are. */
const TREE_REVEAL_DEPTH = 8;


const SPECIAL_LABELS: Record<string, string> = {
  socket: "socket",
  fifo: "pipe",
  char: "device",
  block: "disk device",
  broken: "dangling link",
};

const SORT_LABELS: Record<ExplorerSortKey, string> = {
  name: "Name",
  modified: "Date modified",
  type: "Type",
  size: "Size",
};

/** A Server folders entry's link and special kind; owner and mode in its tooltip. */
function appendServerDetails(name: HTMLElement, entry: FileEntry): void {
  const meta = entry.server;
  if (!meta) return;
  const owner = meta.owner === meta.group ? meta.owner : `${meta.owner}:${meta.group}`;
  const lines = [entry.name, `Owner ${owner} · mode ${meta.mode}`];
  if (meta.link) lines.push(`Link to ${meta.link}`);
  name.title = lines.join("\n");
  if (meta.link) name.appendChild(h("span", { class: "fx-kind" }, `→ ${meta.link}`));
  if (meta.special) {
    name.appendChild(h("span", { class: "badge warn fx-badge" }, SPECIAL_LABELS[meta.special] ?? meta.special));
  }
}

/** `file.changed` payload (docs/REALTIME.md). */
interface FileChangedEvent {
  op?: string;
  path?: string;
  paths?: string[];
  userId?: number | null;
  /** Stable id of the shared folder (shared-folder events only). */
  shareId?: string;
  entry?: { kind?: string } | null;
  source?: "api" | "external";
}

/** `file.quota` payload (docs/REALTIME.md). */
interface FileQuotaEvent {
  usedBytes?: number;
  quotaBytes?: number;
  trashBytes?: number;
  userId?: number;
}

/** GET /api/files/search */
interface SearchPayload {
  items: FileEntry[];
  page: number;
  perPage: number;
  total: number;
  truncated: boolean;
  scanned: number;
}

type TreeChildren = FileEntry[] | "loading" | "error";

export class FileStation {
  private readonly ctx: AppContext;
  private readonly lc: AppLifecycle;
  /** Set when this is a file dialog (picker.ts), not the File Station app. */
  private readonly pick: PickMode | null;
  /** The file dialog's folder has more entries than it lists. */
  private cut = false;

  // Persistent DOM (built in the constructor's helpers).
  private backButton!: HTMLButtonElement;
  private forwardButton!: HTMLButtonElement;
  private upButton!: HTMLButtonElement;
  private refreshButton!: HTMLButtonElement;
  private address!: HTMLElement;
  private crumbs!: HTMLElement;
  private addressInput!: HTMLInputElement;
  private searchInput!: HTMLInputElement;
  private filesCommands!: HTMLElement;
  private trashCommands!: HTMLElement;
  private newButton!: HTMLButtonElement;
  private uploadButton!: HTMLButtonElement;
  private cutButton!: HTMLButtonElement;
  private copyButton!: HTMLButtonElement;
  private pasteButton!: HTMLButtonElement;
  private renameButton!: HTMLButtonElement;
  private shareButton!: HTMLButtonElement;
  private deleteButton!: HTMLButtonElement;
  private sortButton!: HTMLButtonElement;
  private viewButton!: HTMLButtonElement;
  private moreButton!: HTMLButtonElement;
  private paneButton!: HTMLButtonElement;
  private restoreButton!: HTMLButtonElement;
  private purgeButton!: HTMLButtonElement;
  private emptyBinButton!: HTMLButtonElement;
  private navPane!: HTMLElement;
  private usageHost!: HTMLElement;
  private body!: HTMLElement;
  private panel!: HTMLElement;
  private detailPane!: HTMLElement;
  private statusCount!: HTMLElement;
  private statusSelection!: HTMLElement;
  private statusClipboard!: HTMLElement;
  private statusJob!: HTMLElement;
  private detailsViewButton!: HTMLButtonElement;
  private largeViewButton!: HTMLButtonElement;
  private readonly pager: Pager;
  private readonly fileInput: HTMLInputElement;
  private readonly folderInput: HTMLInputElement;
  private readonly dropOverlay: HTMLElement;
  private readonly dropTitle: HTMLElement;
  private readonly uploads: UploadManager;
  private readonly realtime: RealtimeStore;
  private readonly liveIndicator: LiveIndicator;
  private readonly notice: NoticeBar;
  private readonly jobBar: ProgressHandle;
  private readonly syncListing: { run: () => void; cancel: () => void };
  private readonly syncUsage: { run: () => void; cancel: () => void };
  private readonly syncTree: { run: () => void; cancel: () => void };
  private readonly syncShared: { run: () => void; cancel: () => void };
  private readonly accessCheck: { run: () => void; cancel: () => void };

  // State.
  private section: Section = "files";
  private path = "/";
  /** The color whose items show in place of a folder's. */
  private tag: TagColor | null = null;
  private tabs: Array<FileTab<KeptPlace>> = [newTab("/")];
  private tab = this.tabs[0] as FileTab<KeptPlace>;
  private readonly strip: TabStrip | null;
  private readonly marks: FileMarks;
  private readonly columns: Columns;
  /** Null until they were read. */
  private recents: RecentFile[] | null = null;
  /** The gallery's large picture, and what to do when it goes. */
  private stage: { el: HTMLElement; path: string; leave: () => void; timer: number } | null = null;
  private readonly syncMarks: { run: () => void; cancel: () => void };
  private readonly syncRecents: { run: () => void; cancel: () => void };
  private roots: FileRoot[] = [];
  private rootsError: unknown = null;
  private listing: FileListing | null = null;
  /** The items of the page shown: a folder's listing or search results. */
  private items: FileEntry[] = [];
  private search: SearchPayload | null = null;
  private loading = true;
  private loadError: unknown = null;
  private query = "";
  /** The query only filters this folder by name (opened at one item). */
  private folderFilter = false;
  private sortKey: ExplorerSortKey = "name";
  private order: "asc" | "desc" = "asc";
  private page = 1;
  private perPage = PER_PAGE_DEFAULT;
  private total = 0;
  private view: ExplorerView;
  private paneOpen: boolean;
  private showChecks: boolean;
  private selection = new Set<string>();
  private anchorPath: string | null = null;
  private focusPath: string | null = null;
  private itemEls = new Map<string, HTMLElement>();
  /** What this account shares with links, by path. */
  private shared = new Map<string, number>();
  /** Which app each shortcut file (`Name.desktop`) opens. */
  private shortcuts: ShortcutResolver | null = null;
  private selectAllBox: HTMLInputElement | null = null;
  private pins: string[] = [];
  private treeOpen = new Set<string>();
  private treeKids = new Map<string, TreeChildren>();
  private treeDirty = new Set<string>();
  private usage: UsageStats | null = null;
  private usageError: unknown = null;
  private trashItems: TrashEntry[] = [];
  private trashTotal = 0;
  private trashPage = 1;
  private trashSelection = new Set<string>();
  private trashRows = new Map<string, HTMLElement>();
  private listingRequest: AbortController | null = null;
  private trashRequest: AbortController | null = null;
  private detailRequest: AbortController | null = null;
  private detailKey = "";
  /** This window's running jobs, oldest first; the newest shows in the status bar. */
  private readonly jobs = new Map<string, JobUpdate>();
  private activeJobId: string | null = null;
  private jobUpdate: JobUpdate | null = null;
  private searchTimer = 0;
  private typeahead = "";
  private typeaheadTimer = 0;
  /** An item to select once the current folder is listed (and maybe rename). */
  private pendingSelect: { path: string; rename?: boolean } | null = null;
  private renaming: { path: string; input: HTMLInputElement } | null = null;
  private dropHighlight: HTMLElement | null = null;
  private dragDepth = 0;
  private disposed = false;
  /** Ignore realtime echoes for a short window after our own refetch. */
  private quietUntil = 0;
  /** Pending reconcile scheduled for the end of the quiet window. */
  private quietTimer: number | undefined;
  /** Says that the person changed how the window shows files: the account's other pages show the same (`shareLooks`). */
  private readonly told: Partial<Record<"view" | "sort" | "pane" | "checks" | "tree" | "page" | "filter" | "selection" | "large" | "bin", () => void>> = {};
  /** The preview that is open. */
  private largeAsked = 0;
  private large: { path: string; quick: boolean; dialog: OpenPreview } | null = null;
  /** It shows something: what is chosen now is drawn right away. */
  private started = false;
  /** What another page has selected, until this one shows the same items. */
  private wanted: SharedSelection | null = null;
  /** The page of a place that another page opened, until this one is there. */
  private wantedPage: { at: string; page: number; per: number } | null = null;
  /** A place opens that the other pages know already. */
  private quiet = false;
  /** Somebody chose whether there are boxes to tick; else it depends on the device. */
  private checksChosen = false;
  /** Identity of the view the panel currently shows (scroll is kept within it). */
  private renderedViewKey = "";
  /** Open edit context: background changes touching it are deferred. */
  private editContext: { paths: Set<string>; label: string } | null = null;
  private syncDeferred = false;
  /** Set when an event says the current directory disappeared. */
  private checkMissingCurrent = false;
  /** True when the backend revoked access to the current directory (files app). */
  private accessBlocked = false;
  private accessMessage = ACCESS_CHANGED_MESSAGE;
  private lastAccessSignature = "";
  private lastPermissionsRef: unknown = undefined;

  constructor(ctx: AppContext, pick: PickMode | null = null) {
    this.ctx = ctx;
    this.pick = pick;
    this.lc = new AppLifecycle(ctx);
    this.view = parseView(readPref(pick ? PICK_VIEW_KEY : VIEW_KEY));
    if (pick) this.view = pickView(this.view);
    this.marks = new FileMarks(ctx.api);
    this.columns = new Columns({
      api: ctx.api,
      roots: () => this.roots,
      sort: () => ({ key: this.sortKey, order: this.order }),
      icon: (entry) => this.entryIcon(entry, 16),
      select: (folder, entry) => this.selectIn(folder, entry),
      open: (entry) => this.openEntry(entry),
      menu: (folder, entry, event) => {
        const { clientX, clientY } = event;
        void this.selectIn(folder, entry).then(() => {
          if (!this.disposed) this.showItemMenu(entry, clientX, clientY);
        });
      },
    });
    this.strip = pick
      ? null
      : new TabStrip({
          open: (index) => void this.openTab(index),
          close: (index) => void this.closeTab(index),
          add: () => void this.addTab(QUICK_PLACE),
          drop: (index, event) => this.dropOnTab(index, event),
          menu: (index, event) => this.showTabMenu(index, event),
          move: (index, to) => {
            const [tab] = this.tabs.splice(index, 1);
            if (tab) this.tabs.splice(to, 0, tab);
            this.renderTabs();
            this.savePlace();
          },
          leave: (index, at) => this.tabToWindow(index, at),
          give: (index) => {
            if (this.tabs[index] === this.tab) this.keepTab();
            return this.tabs[index];
          },
          take: (tab) => this.takeTab(tab as FileTab<KeptPlace>),
          gone: (index) => void this.closeTab(index),
          beside: () => this.sideBySide(),
        });
    this.paneOpen = !pick && readPref(PANE_KEY) !== "0";
    const checks = readPref(CHECKS_KEY);
    this.checksChosen = checks !== null;
    this.showChecks = checks === null ? prefersCoarsePointer() : checks === "1";
    if (pick && !pick.multiple) this.showChecks = false;
    this.readSortPreference();
    this.pins = readPins(this.userId());
    this.jobBar = progressBar();
    this.realtime = getRealtime(ctx.events);
    this.notice = new NoticeBar(this.lc);
    this.liveIndicator = createLiveIndicator(this.realtime, this.lc);
    this.syncListing = debounceTask(() => this.runBackgroundSync(), 250);
    // Server folders change outside RAST too: an open one looks again every
    // few seconds while the page is in view.
    this.lc.setInterval(() => {
      if (this.section !== "files" || this.loading || !this.inServer(this.path)) return;
      if (document.visibilityState !== "visible") return;
      this.syncListing.run();
    }, SERVER_REFRESH_MS);
    this.syncUsage = debounceTask(() => void this.loadUsage(), 900);
    this.syncTree = debounceTask(() => this.reloadDirtyTree(), 400);
    this.syncShared = debounceTask(() => void this.loadShared(), 300);
    this.accessCheck = debounceTask(() => void this.onAccessChanged(), 200);
    this.syncMarks = debounceTask(() => void this.loadMarks(), 250);
    this.syncRecents = debounceTask(() => void this.loadRecents(), 250);
    this.lc.add(() => {
      this.syncMarks.cancel();
      this.syncRecents.cancel();
      this.strip?.stop();
      this.leaveStage();
      this.syncListing.cancel();
      this.syncUsage.cancel();
      this.syncTree.cancel();
      this.syncShared.cancel();
      this.accessCheck.cancel();
      if (this.quietTimer !== undefined) window.clearTimeout(this.quietTimer);
      this.quietTimer = undefined;
    });
    this.lastAccessSignature = `${this.ctx.store.get().user?.id ?? 0}|${this.ctx.store.get().user?.role ?? ""}`;
    this.lastPermissionsRef = this.ctx.store.get().permissions ?? null;
    this.lc.add(
      this.ctx.store.subscribe(() => {
        const state = this.ctx.store.get() as unknown as {
          permissions?: unknown;
          user?: { id?: number; role?: string } | null;
        };
        const permissionsRef = state.permissions ?? null;
        const signature = `${state.user?.id ?? 0}|${state.user?.role ?? ""}`;
        if (permissionsRef === this.lastPermissionsRef && signature === this.lastAccessSignature) return;
        this.lastPermissionsRef = permissionsRef;
        this.lastAccessSignature = signature;
        this.accessCheck.run();
      }),
    );
    this.lc.add(
      onClipboardChange(() => {
        if (this.disposed) return;
        this.updateSelectionUi();
      }),
    );

    this.fileInput = h("input", { type: "file", multiple: true, class: "hidden", tabIndex: -1 });
    this.fileInput.addEventListener("change", () => {
      const files = this.fileInput.files;
      if (files && files.length > 0) this.uploads.enqueue(files, this.path);
      this.fileInput.value = "";
    });
    // The same box for a whole folder: its files come with their paths in it.
    this.folderInput = h("input", { type: "file", multiple: true, class: "hidden", tabIndex: -1 });
    this.folderInput.webkitdirectory = true;
    this.folderInput.addEventListener("change", () => {
      const files = [...(this.folderInput.files ?? [])];
      this.folderInput.value = "";
      if (files.length > 0) {
        this.uploads.enqueueTree({ files: files.map((file) => ({ file, path: file.webkitRelativePath || file.name })), folders: [] }, this.path);
      }
    });

    this.pager = new Pager({
      onChange: (page, perPage) => {
        this.showPage(page, perPage);
        this.told.page?.();
      },
      perPageOptions: PER_PAGE_CHOICES,
      label: "File pages",
    });

    const addressBar = this.buildAddressBar();
    const commandBar = this.buildCommandBar();
    // (What is open in it is told by `shareLooks`: a click on a folder goes there.)
    this.navPane = h("nav", { class: "fx-navpane", ariaLabel: "Navigation pane", dataset: { looks: "own" } });
    this.usageHost = h("div", { class: "fx-usage" });
    this.panel = h("div", { class: "fx-panel", role: "region", ariaLabel: "Files", tabIndex: -1 });
    this.detailPane = h("aside", { class: "fx-detailpane", ariaLabel: "Details pane" });
    this.body = h("div", { class: "fx-body" }, this.navPane, this.panel, this.detailPane);
    const statusBar = this.buildStatusBar();

    this.dropTitle = h("div", { class: "fs-drop-title" }, "Drop files to upload");
    this.dropOverlay = h(
      "div",
      { class: "fs-drop-overlay fx-drop-overlay hidden" },
      iconSvg("upload", 34),
      this.dropTitle,
      h("div", { class: "small muted" }, "Drop on a folder to upload into it."),
    );

    this.uploads = new UploadManager(this.ctx, this.lc, {
      currentDir: () => this.path,
      onUploaded: (entry) => {
        /* refresh once the queue drains to keep requests bounded */
        if (this.pick && entry?.path) this.pendingSelect = { path: entry.path };
      },
      onDrained: () => this.refresh(),
      maxUploadBytes: () => this.ctx.store.get().maxUploadBytes,
    });

    ctx.root.classList.add("fs-app", "fx-app");
    if (pick) ctx.root.classList.add("fx-pick");
    if (this.strip) {
      ctx.window.setTitleTools?.(this.strip.el);
      this.lc.add(() => ctx.window.setTitleTools?.(null));
    }
    ctx.root.append(
      addressBar,
      commandBar,
      this.notice.el,
      this.body,
      statusBar,
      this.dropOverlay,
      this.uploads.el,
      this.fileInput,
      this.folderInput,
    );
    this.registerInteractions();
    this.subscribeRealtime();
    this.applyLayoutState();
    this.renderChrome();
  }

  /** Back and Forward belong to the open tab. */
  private get history(): NavHistory {
    return this.tab.history;
  }

  // ------------------------------------------------------------ chrome

  private buildAddressBar(): HTMLElement {
    this.backButton = navButton("arrowLeft", "Back (Alt+Left Arrow)", () => void this.goBack());
    this.forwardButton = navButton("arrowRight", "Forward (Alt+Right Arrow)", () => void this.goForward());
    this.upButton = navButton("arrowUp", "Up to the parent folder (Alt+Up Arrow)", () => void this.goUp());
    this.refreshButton = navButton("refresh", "Refresh (F5)", () => this.refresh());
    this.backButton.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      this.showHistoryMenu("back", this.backButton);
    });
    this.forwardButton.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      this.showHistoryMenu("forward", this.forwardButton);
    });

    this.crumbs = h("div", { class: "fx-crumbs", role: "navigation", ariaLabel: "Address" });
    this.addressInput = h("input", {
      class: "fx-address-input",
      type: "text",
      ariaLabel: "Address",
      spellcheck: false,
      autocomplete: "off",
    });
    this.address = h("div", { class: "fx-address", title: "Type a path (Ctrl+L)" }, this.crumbs, this.addressInput);
    this.address.addEventListener("click", (event) => {
      if (event.target instanceof Element && event.target.closest("button, input")) return;
      this.editAddress();
    });
    this.addressInput.addEventListener("keydown", (event) => {
      event.stopPropagation();
      if (event.key === "Enter") {
        event.preventDefault();
        void this.commitAddress();
      } else if (event.key === "Escape") {
        event.preventDefault();
        this.stopEditingAddress(true);
      }
    });
    this.addressInput.addEventListener("blur", () => this.stopEditingAddress(false));

    this.searchInput = h("input", {
      class: "fx-search",
      type: "search",
      placeholder: "Search",
      ariaLabel: "Search",
      spellcheck: false,
    });
    this.searchInput.addEventListener("input", () => {
      this.lc.clearTimeout(this.searchTimer);
      this.searchTimer = this.lc.setTimeout(() => this.applySearch(this.searchInput.value), 400);
    });
    this.searchInput.addEventListener("keydown", (event) => {
      if (event.key === "Enter") {
        event.preventDefault();
        this.lc.clearTimeout(this.searchTimer);
        this.applySearch(this.searchInput.value);
      } else if (event.key === "Escape") {
        event.preventDefault();
        event.stopPropagation();
        this.lc.clearTimeout(this.searchTimer);
        if (this.searchInput.value) {
          this.searchInput.value = "";
          this.applySearch("");
        }
        this.panel.focus({ preventScroll: true });
      }
    });
    const searchBox = h("label", { class: "fx-search-box" }, iconSvg("search", 14), this.searchInput);

    return h(
      "div",
      { class: "fx-addressbar" },
      this.backButton,
      this.forwardButton,
      this.upButton,
      this.refreshButton,
      this.address,
      searchBox,
    );
  }

  private buildCommandBar(): HTMLElement {
    this.newButton = commandButton("New", "newItem", "Create a folder or upload files", () => this.showNewMenu(), {
      label: true,
      caret: true,
      primary: true,
    });
    this.uploadButton = commandButton("Upload", "upload", "Upload files to this folder", () => this.fileInput.click(), {
      label: true,
    });
    this.cutButton = commandButton("Cut", "cut", "Cut (Ctrl+X)", () => this.clipSelection("cut"));
    this.copyButton = commandButton("Copy", "copy", "Copy (Ctrl+C)", () => this.clipSelection("copy"));
    this.pasteButton = commandButton("Paste", "paste", "Paste (Ctrl+V)", () => void this.paste());
    this.renameButton = commandButton("Rename", "rename", "Rename (F2)", () => this.renameSelected());
    this.shareButton = commandButton("Share", "link", "Share a link", () => this.shareSelected());
    this.deleteButton = commandButton("Delete", "trash", "Delete (Delete)", () => void this.deleteSelected(), {
      danger: true,
    });
    this.sortButton = commandButton("Sort", "sortBy", "Sort items", () => this.showSortMenu(this.sortButton), {
      label: true,
      caret: true,
    });
    this.viewButton = commandButton("View", "view", "Change the view", () => this.showViewMenu(this.viewButton), {
      label: true,
      caret: true,
    });
    this.moreButton = commandButton("See more", "more", "See more", () => this.showMoreMenu());
    this.paneButton = commandButton("Details", "pane", "Details pane (Alt+P)", () => this.togglePane(), {
      label: true,
    });

    this.filesCommands = h(
      "div",
      { class: "fx-cmd-group" },
      this.newButton,
      this.uploadButton,
      h("span", { class: "fx-cmd-sep", ariaHidden: true }),
      this.cutButton,
      this.copyButton,
      this.pasteButton,
      this.renameButton,
      this.shareButton,
      this.deleteButton,
      h("span", { class: "fx-cmd-sep", ariaHidden: true }),
      this.sortButton,
      this.viewButton,
      this.moreButton,
    );

    if (this.pick) {
      const computer = this.pick.computer;
      this.newButton = commandButton("New folder", "newItem", "New folder (Ctrl+Shift+N)", () => void this.createFolderHere(), { label: true });
      this.filesCommands.replaceChildren(
        this.newButton,
        ...(computer
          ? [commandButton("From this computer", "upload", "Choose files on the computer you are using", () => computer.browse(), { label: true })]
          : this.pick.kind === "folder"
            ? []
            : [this.uploadButton]),
        h("span", { class: "fx-cmd-sep", ariaHidden: true }),
        this.sortButton,
        this.viewButton,
      );
    }

    this.restoreButton = commandButton(
      "Restore",
      "restore",
      "Restore the selected items",
      () => void this.restoreSelected(),
      { label: true },
    );
    this.purgeButton = commandButton(
      "Delete forever",
      "trash",
      "Delete the selected items for good",
      () => void this.purgeSelected(),
      { label: true, danger: true },
    );
    this.emptyBinButton = commandButton(
      "Empty recycle bin",
      "trash",
      "Empty the recycle bin",
      () => void this.emptyBin(),
      { label: true, danger: true },
    );
    this.trashCommands = h("div", { class: "fx-cmd-group" }, this.restoreButton, this.purgeButton, this.emptyBinButton);

    return h(
      "div",
      { class: "fx-cmdbar", role: "toolbar", ariaLabel: "Commands" },
      this.filesCommands,
      this.trashCommands,
      h("div", { class: "fx-cmd-spacer" }),
      this.pick ? null : this.paneButton,
    );
  }

  private buildStatusBar(): HTMLElement {
    this.statusCount = h("span", { class: "fx-status-count" });
    this.statusSelection = h("span", { class: "fx-status-count" });
    this.statusClipboard = h("span", { class: "fx-status-count fx-status-clip" });
    this.statusJob = h("span", { class: "fx-status-job" });
    this.detailsViewButton = h("button", {
      class: "fx-viewbtn",
      type: "button",
      title: "Details (Ctrl+Shift+6)",
      ariaLabel: "Details view",
    });
    this.detailsViewButton.appendChild(iconSvg("details", 15));
    this.detailsViewButton.addEventListener("click", () => this.setView("details"));
    this.largeViewButton = h("button", {
      class: "fx-viewbtn",
      type: "button",
      title: "Large icons (Ctrl+Shift+2)",
      ariaLabel: "Large icons view",
    });
    this.largeViewButton.appendChild(iconSvg("largeIcons", 15));
    this.largeViewButton.addEventListener("click", () => this.setView("large"));
    return h(
      "div",
      { class: "fx-statusbar", role: "status" },
      this.statusCount,
      this.statusSelection,
      this.statusClipboard,
      this.statusJob,
      h("div", { class: "fx-status-spacer" }),
      this.liveIndicator.el,
      this.pager.el,
      h("div", { class: "fx-status-views" }, this.detailsViewButton, this.largeViewButton),
    );
  }

  async start(): Promise<void> {
    // A reopened window (reload, another device) shows the folder it showed.
    const saved = (this.ctx.params ?? {}) as { path?: unknown; section?: unknown };
    if (isSafePath(saved.path)) this.path = saved.path;
    // Opened at one item (the start menu's search): its folder, filtered to it.
    const reveal = revealPlace(saved);
    if (reveal) {
      this.path = reveal.folder;
      this.query = reveal.name;
      this.folderFilter = true;
      this.searchInput.value = reveal.name;
      this.pendingSelect = { path: reveal.path };
    }
    const several = this.pick ? null : savedTabs(this.ctx.params);
    const start = this.placeIn(this.ctx.params) ?? (this.pick || reveal ? this.path : QUICK_PLACE);
    this.history.replace(start);
    if (several && !reveal) {
      this.tabs = several.places.map((place) => newTab(place));
      this.tab = this.tabs[several.open] as FileTab<KeptPlace>;
    }
    if (reveal) this.savePlace();
    if (!this.pick || this.ctx.look) this.shareLooks();
    this.setWindowTitle();
    // The same window on another page (tab, device) went elsewhere.
    this.ctx.onPlace((params) => {
      void this.followPlace(params);
    });
    // Opened again while open, e.g. at a file the start menu found.
    this.ctx.onReopen((params) => {
      const found = revealPlace(params);
      if (found) {
        void this.navigate(found.folder, found);
        return;
      }
      const place = (params ?? {}) as { path?: unknown };
      if (isSafePath(place.path)) {
        if (this.history.location !== place.path) void this.navigate(place.path);
      }
    });
    // Dialogs that were open (a reload, another device) open again.
    const folderParam = (params: unknown, key: string): string | null => {
      const value = ((params ?? {}) as Record<string, unknown>)[key];
      return isSafePath(value) ? value : null;
    };
    this.ctx.onDialog("new-folder", (params) => {
      const folder = folderParam(params, "folder");
      if (folder) void this.newFolderDialog(folder);
    });
    // Confirmations open again only for what still exists.
    const stringList = (params: unknown, key: string): string[] | null => {
      const value = ((params ?? {}) as Record<string, unknown>)[key];
      return Array.isArray(value) && value.length > 0 && value.every((v) => typeof v === "string")
        ? (value as string[])
        : null;
    };
    this.ctx.onDialog("trash-items", (params) => {
      const paths = stringList(params, "paths");
      if (!paths) return;
      void Promise.all(
        paths.map((path) =>
          this.ctx.api.get("/api/files/stat", { path }).then(
            () => true,
            () => false,
          ),
        ),
      ).then((found) => {
        if (found.every(Boolean)) void this.trashPaths(paths);
      });
    });
    this.ctx.onDialog("purge-items", (params) => {
      const ids = stringList(params, "ids");
      if (ids && ids.every((id) => this.trashItems.some((item) => item.id === id))) void this.purgeIds(ids);
    });
    this.ctx.onDialog("empty-bin", () => void this.emptyBin());
    this.ctx.onDialog("properties", async (params) => {
      // (None: the folder itself. Without a list the dialog had more to say than a window keeps.)
      if (!Array.isArray((params as { paths?: unknown } | null)?.paths)) return;
      const paths = stringList(params, "paths") ?? [];
      const entries = await Promise.all(paths.map((path) => this.entryByPath(path) ?? this.ctx.api.get<FileEntry>("/api/files/stat", { path }).catch(() => null)));
      if (!this.disposed) this.openPropertiesOf(entries.filter((entry): entry is FileEntry => entry !== null));
    });
    this.ctx.onDialog("share-links", () => openShareLinksList(this.ctx));
    this.ctx.onDialog("share-link", (params) => {
      const path = folderParam(params, "path");
      const { name, kind } = (params ?? {}) as { name?: unknown; kind?: unknown };
      if (path && typeof name === "string") openShareDialog(this.ctx, path, name, kind === "dir" ? "dir" : "file");
    });
    this.ctx.onDialog("rename", (params) => {
      const path = folderParam(params, "path");
      const name = ((params ?? {}) as { name?: unknown }).name;
      if (path && typeof name === "string") void this.renameEntry(path, name);
    });
    this.renderUsage();
    if (!this.pick) void this.loadMarks();
    this.started = true;
    const place = this.history.location;
    if (!place.startsWith("/")) {
      // Loading: the page is drawn once, when its parts are there.
      const opened = this.quietly(() => this.openPlace(place));
      if (!this.pick || this.ctx.look) this.sharePlaceLooks();
      await Promise.all([this.loadRoots(), this.loadUsage(), this.loadShared(), opened]);
      return;
    }
    this.path = place;
    if (!this.pick || this.ctx.look) this.sharePlaceLooks();
    await Promise.all([this.loadRoots(), this.loadListing(), this.loadUsage(), this.loadShared()]);
    this.revealInTree(this.path);
  }

  // ------------------------------------------------- the same on every page

  /**
   * How the window shows files is the same on every page of the account: the
   * view and its order, the panes, the folders open in the tree, the filter,
   * the page and what is selected.
   */
  private shareLooks(): void {
    const look = (name: keyof typeof this.told, read: () => unknown, show: (value: unknown) => void): void => {
      this.told[name] = this.ctx.look?.(name, { read, show });
    };
    look("view", () => this.view, (value) => {
      const view = parseView(typeof value === "string" ? value : null);
      if (!this.started) this.view = view;
      else if (view !== this.view) this.setView(view);
    });
    look("sort", () => `${this.sortKey}:${this.order}`, (value) => {
      const [key, order] = String(value).split(":");
      if (key !== "name" && key !== "size" && key !== "modified" && key !== "type") return;
      const now = order === "desc" ? "desc" : "asc";
      if (key === this.sortKey && now === this.order) return;
      if (this.started) return this.changeSort(key, now);
      this.sortKey = key;
      this.order = now;
    });
    look("pane", () => this.paneOpen, (value) => {
      if (typeof value !== "boolean" || value === this.paneOpen) return;
      if (this.started) this.togglePane();
      else this.paneOpen = value;
    });
    look("checks", () => (this.checksChosen ? this.showChecks : undefined), (value) => {
      if (typeof value !== "boolean" || (value === this.showChecks && this.checksChosen)) return;
      this.checksChosen = true;
      if (this.started) this.setShowChecks(value);
      else this.showChecks = value;
    });
    look("tree", () => [...this.treeOpen].slice(0, MOST_OPEN), (value) => this.showTree(value));
    // Pinned or unpinned on another page.
    this.lc.add(
      accountPrefs.on(pinsKey(this.userId()), () => {
        this.pins = readPins(this.userId());
        this.renderNav();
        this.renderPanel();
        this.updateSelectionUi();
      }),
    );
  }

  /** The same for what belongs to the place that is shown: known once it is open. */
  private sharePlaceLooks(): void {
    const look = (name: keyof typeof this.told, read: () => unknown, show: (value: unknown) => void): void => {
      this.told[name] = this.ctx.look?.(name, { read, show });
    };
    look("page", () => ({ at: this.history.location, page: this.section === "trash" ? this.trashPage : this.page, per: this.perPage }), (value) => {
      const { at, page, per } = (value ?? {}) as { at?: unknown; page?: unknown; per?: unknown };
      if (typeof at !== "string" || typeof page !== "number" || typeof per !== "number") return;
      this.wantedPage = at === this.history.location ? null : { at, page, per };
      if (!this.wantedPage && (page !== (this.section === "trash" ? this.trashPage : this.page) || per !== this.perPage)) this.showPage(page, per);
    });
    // (Words typed in the search box are shared by the desktop.)
    look("filter", () => (this.folderFilter ? { at: this.path, name: this.query } : null), (value) => {
      const { at, name } = (value ?? {}) as { at?: unknown; name?: unknown };
      if (value === null && this.folderFilter) {
        this.folderFilter = false;
        this.query = "";
        this.searchInput.value = "";
        this.page = 1;
        void this.loadListing();
        return;
      }
      if (typeof name !== "string" || at !== this.path || (this.folderFilter && this.query === name)) return;
      this.query = name;
      this.folderFilter = true;
      this.searchInput.value = name;
      this.page = 1;
      if (this.started) void this.loadListing();
    });
    look("selection", () => this.wanted ?? this.selectionWords(), (value) => {
      this.wanted = sharedSelection(value);
      this.showWanted();
    });
    look("large", () => (this.large ? { path: this.large.path, quick: this.large.quick } : null), (value) => void this.showLarge(value));
    look("bin", () => [...this.trashSelection].slice(0, MOST_OPEN), (value) => {
      if (!Array.isArray(value)) return;
      this.trashSelection = new Set(value.filter((id): id is string => typeof id === "string"));
      if (this.section === "trash") this.updateSelectionUi();
    });
  }

  private showTree(value: unknown): void {
    if (!Array.isArray(value)) return;
    this.treeOpen = new Set(value.filter(isSafePath));
    for (const path of this.treeOpen) if (!Array.isArray(this.treeKids.get(path))) void this.loadTreeKids(path);
    this.renderNav();
  }

  private showPage(page: number, per: number): void {
    this.perPage = per;
    if (this.section === "trash") {
      this.trashPage = page;
      void this.loadTrash();
      return;
    }
    this.page = page;
    this.selection.clear();
    void this.loadListing();
  }

  /** The selection as another page takes it: paths, or for a long one its places in the list. */
  private selectionWords(): SharedSelection {
    const at = this.history.location;
    const focus = this.focusPath ?? undefined;
    const paths = [...this.selection];
    if (paths.join("").length <= SPOKEN_PATHS) return { at, paths, ...(focus ? { focus } : {}) };
    const runs: Array<[number, number]> = [];
    this.items.forEach((entry, index) => {
      if (!this.selection.has(entry.path)) return;
      const last = runs[runs.length - 1];
      if (last && last[1] === index - 1) last[1] = index;
      else runs.push([index, index]);
    });
    return { at, runs: runs.slice(0, 1000), ...(focus ? { focus } : {}) };
  }

  /** Select what another page has selected, once this one shows the same place. */
  private showWanted(): void {
    const { wanted } = this;
    if (!wanted || this.section !== "files" || this.loading || wanted.at !== this.history.location) return;
    // The gallery always has one in front: by itself the first, on every page.
    if (this.view === "gallery" && this.selection.size && !wanted.paths?.length && !wanted.runs?.length) {
      this.wanted = null;
      return;
    }
    const known = new Set(this.items.map((entry) => entry.path));
    // (One that was just made shows here with the next look at the folder.)
    this.wanted = wanted.paths?.some((path) => !known.has(path)) ? wanted : null;
    const paths = wanted.paths ?? (wanted.runs ?? []).flatMap(([from, to]) => this.items.slice(from, to + 1).map((entry) => entry.path));
    this.selection = new Set(paths.filter((path) => known.has(path)));
    this.focusPath = wanted.focus !== undefined && known.has(wanted.focus) ? wanted.focus : null;
    this.anchorPath = this.focusPath;
    this.updateSelectionUi();
  }

  /**
   * Open a place that is known on every page already: the window starts, or
   * another page went there. (What a place begins with is set before `open`
   * waits for anything.)
   */
  private quietly(open: () => Promise<void>): Promise<void> {
    this.quiet = true;
    try {
      return open();
    } finally {
      this.quiet = false;
    }
  }

  /** Somewhere else now: there, nothing is chosen yet. */
  private toldPlace(): void {
    const { wantedPage } = this;
    if (wantedPage?.at === this.history.location) {
      if (this.section === "trash") this.trashPage = wantedPage.page;
      else this.page = wantedPage.page;
      this.perPage = wantedPage.per;
    }
    this.wantedPage = null;
    if (this.quiet) return;
    this.wanted = null;
    for (const name of ["page", "filter", "selection", "bin"] as const) this.told[name]?.();
  }

  /** The person selected something else here. */
  private selected(): void {
    this.wanted = null;
    this.updateSelectionUi();
    if (this.section === "trash") this.told.bin?.();
    else this.told.selection?.();
  }

  /** The place that launch parameters or a saved window name, if they do. */
  private placeIn(params: unknown): string | null {
    const { path, section, tag } = (params ?? {}) as { path?: unknown; section?: unknown; tag?: unknown };
    if (section === "trash") return TRASH_PLACE;
    if (section === "quick" && !this.pick) return QUICK_PLACE;
    if (section === "tag" && isTagColor(tag) && !this.pick) return `${TAG_PLACE}${tag}`;
    return isSafePath(path) ? path : null;
  }

  /** Where File Station is, saved with its window: the open tab, and all of them when there are several. */
  private savePlace(): void {
    const here = this.paramsFor(this.history.location);
    this.ctx.saveState(
      this.tabs.length > 1
        ? { ...here, tabs: this.tabs.map((tab) => tab.history.location), tab: this.tabs.indexOf(this.tab) }
        : here,
    );
  }

  private setWindowTitle(): void {
    const place = this.history.location;
    if (place === "/" || place === QUICK_PLACE) this.ctx.setTitle("File Station");
    else this.ctx.setTitle(`File Station — ${place.startsWith("/") ? place : this.lookOf(place).label}`);
    this.renderTabs();
  }

  // ------------------------------------------------------------------ tabs

  private lookOf(place: string): TabLook {
    if (place === TRASH_PLACE) return { label: "Recycle bin", title: "Recycle bin", icon: "trash" };
    if (place === QUICK_PLACE) return { label: "Quick access", title: "Quick access", icon: "star" };
    if (place.startsWith(TAG_PLACE)) {
      const label = tagLabel(place.slice(TAG_PLACE.length) as TagColor);
      return { label, title: `Items tagged ${label}`, icon: "tag" };
    }
    const root = this.roots.find((candidate) => candidate.path === place);
    const icon = !root ? (place === "/" ? "home" : "folder") : root.kind === "home" ? "home" : root.kind === "server" ? "disk" : root.group ? "users" : "share";
    return { label: placeName(place, this.roots), title: place, icon };
  }

  private renderTabs(): void {
    this.strip?.render(
      this.tabs.map((tab) => this.lookOf(tab.history.location)),
      this.tabs.indexOf(this.tab),
    );
  }

  /** Keep what the open tab shows, for coming back to it. */
  private keepTab(): void {
    const kept = this.section === "files" && !this.loading && !this.loadError && !this.accessBlocked;
    this.tab.kept = kept
      ? {
          items: this.items,
          listing: this.listing,
          search: this.search,
          total: this.total,
          page: this.page,
          query: this.query,
          folderFilter: this.folderFilter,
          selection: [...this.selection],
          focusPath: this.focusPath,
          scroll: this.panel.scrollTop,
        }
      : null;
  }

  private async openTab(index: number): Promise<void> {
    const tab = this.tabs[index];
    if (!tab || tab === this.tab) return;
    if (this.renaming) this.cancelRename();
    this.keepTab();
    this.tab = tab;
    await this.showTab();
  }

  /** Show the open tab's place: what it held at once, then as it is now. */
  private async showTab(): Promise<void> {
    const place = this.history.location;
    const kept = this.tab.kept;
    this.tab.kept = null;
    if (!kept || (!place.startsWith("/") && !place.startsWith(TAG_PLACE))) {
      await this.openPlace(place);
      return;
    }
    this.listingRequest?.abort();
    this.section = "files";
    this.accessBlocked = false;
    this.loadError = null;
    this.loading = false;
    this.tag = place.startsWith(TAG_PLACE) ? (place.slice(TAG_PLACE.length) as TagColor) : null;
    this.path = this.tag ? "/" : place;
    this.items = kept.items;
    this.listing = kept.listing;
    this.search = kept.search;
    this.total = kept.total;
    this.page = kept.page;
    this.query = kept.query;
    this.folderFilter = kept.folderFilter;
    this.searchInput.value = kept.query;
    this.selection = new Set(kept.selection);
    this.focusPath = kept.focusPath;
    this.anchorPath = kept.focusPath;
    this.pendingSelect = null;
    this.pager.set(this.page, this.perPage, this.total);
    this.savePlace();
    this.setWindowTitle();
    this.renderChrome();
    this.panel.scrollTop = kept.scroll;
    if (!this.tag) this.revealInTree(this.path);
    this.renderUsage();
    await this.loadListing({ preserveScroll: true, silent: true });
  }

  private async addTab(place: string, open = true): Promise<void> {
    if (this.pick || !canAddTab(this.tabs.length)) {
      this.ctx.toast.info("Close a tab first: this window is full.");
      return;
    }
    const tab = newTab<KeptPlace>(place);
    this.tabs.splice(this.tabs.indexOf(this.tab) + 1, 0, tab);
    if (open) {
      await this.openTab(this.tabs.indexOf(tab));
    } else {
      this.renderTabs();
      this.savePlace();
    }
  }

  /** What a window needs to open at this place. */
  private paramsFor(place: string): Record<string, unknown> {
    if (place === TRASH_PLACE) return { section: "trash" };
    if (place === QUICK_PLACE) return { section: "quick" };
    return place.startsWith(TAG_PLACE) ? { section: "tag", tag: place.slice(TAG_PLACE.length) } : { path: place };
  }

  private newWindow(place: string): void {
    this.ctx.desktop.newWindow("files", this.paramsFor(place));
  }

  private besideItems(): ContextMenuEntry[] {
    if (this.pick || isPhoneScreen()) return [];
    return [{ label: "Two windows side by side", icon: "split", onClick: () => this.sideBySide() }];
  }

  /** This window and another one, half the screen each. */
  private sideBySide(): void {
    this.ctx.desktop.newWindow("files", this.paramsFor(this.history.location), { beside: this.ctx.window.id });
  }

  private tabToWindow(index: number, at: { clientX: number; clientY: number } | null): void {
    const place = this.tabs[index]?.history.location;
    if (!place || this.tabs.length < 2) return;
    void this.closeTab(index);
    this.ctx.desktop.newWindow("files", this.paramsFor(place), at ? { at } : undefined);
  }

  private takeTab(tab: FileTab<KeptPlace>): boolean {
    if (!canAddTab(this.tabs.length)) {
      this.ctx.toast.info("Close a tab first: this window is full.");
      return false;
    }
    // A tab of its own, with the way back it had.
    this.tabs.push({ ...tab });
    this.ctx.window.focus();
    void this.openTab(this.tabs.length - 1);
    return true;
  }

  private async closeTab(index: number): Promise<void> {
    const tab = this.tabs[index];
    if (!tab || this.tabs.length < 2) return;
    if (tab === this.tab && this.renaming) this.cancelRename();
    this.tabs.splice(index, 1);
    if (tab === this.tab) {
      this.tab = this.tabs[Math.min(index, this.tabs.length - 1)] as FileTab<KeptPlace>;
      await this.showTab();
    } else {
      this.renderTabs();
      this.savePlace();
    }
  }

  /** The same window on another page (tab, device) went elsewhere. */
  private async followPlace(params: unknown): Promise<void> {
    const several = this.pick ? null : savedTabs(params);
    const place = several ? several.places[several.open] : this.placeIn(params);
    if (!place) return;
    const at = several?.open ?? 0;
    const { tabs, went } = matchTabs(this.tabs, this.tab, several?.places ?? [place], at);
    if (went) {
      // The open tab went there: its way back stays.
      this.tabs = tabs;
      this.history.visit(place);
      await this.quietly(() => this.openPlace(place));
      return;
    }
    const open = tabs[at] as FileTab<KeptPlace>;
    const same = open === this.tab;
    this.tabs = tabs;
    if (same) {
      this.renderTabs();
      return;
    }
    this.tab = open;
    await this.showTab();
  }

  private showTabMenu(index: number, event: MouseEvent): void {
    const place = this.tabs[index]?.history.location;
    if (!place) return;
    const alone = this.tabs.length < 2;
    contextMenu(
      event.clientX,
      event.clientY,
      [
        { label: "New tab", icon: "plus", onClick: () => void this.addTab(QUICK_PLACE) },
        { label: "Duplicate tab", icon: "copy", onClick: () => void this.addTab(place) },
        "separator",
        alone
          ? { label: "New window", icon: "new-window", onClick: () => this.newWindow(place) }
          : { label: "Move to a new window", icon: "new-window", onClick: () => this.tabToWindow(index, null) },
        ...this.besideItems(),
        "separator",
        { label: "Close tab", icon: "close", disabled: alone, onClick: () => void this.closeTab(index) },
        {
          label: "Close other tabs",
          disabled: alone,
          onClick: () => {
            const kept = this.tabs[index];
            if (!kept) return;
            this.tabs = [kept];
            if (kept === this.tab) {
              this.renderTabs();
              this.savePlace();
            } else {
              this.tab = kept;
              void this.showTab();
            }
          },
        },
      ],
      { ariaLabel: "Tab menu" },
    );
  }

  /** Dropped on a tab: into the folder it shows. */
  private dropOnTab(index: number, event: DragEvent): void {
    const dest = this.tabs[index]?.history.location;
    const dragging = activeFileDrag();
    if (!dragging) return;
    event.preventDefault();
    const keys = { ctrl: event.ctrlKey || event.metaKey, shift: event.shiftKey };
    const effect = dest?.startsWith("/") ? dropEffect(dragging.paths, dest, this.roots, keys) : null;
    this.endItemDrag();
    if (dest && effect) void this.transferPaths(effect, dragging.paths, dest);
  }

  private userId(): number | undefined {
    return this.ctx.store.get().user?.id;
  }

  private readSortPreference(): void {
    const stored = readPref(SORT_KEY) ?? "";
    const [key, order] = stored.split(":");
    if (key === "name" || key === "size" || key === "modified" || key === "type") this.sortKey = key;
    if (order === "asc" || order === "desc") this.order = order;
  }

  // ------------------------------------------------------------- lifecycle

  private registerInteractions(): void {
    const keyHandler = (event: KeyboardEvent) => this.onKeyDown(event);
    document.addEventListener("keydown", keyHandler);
    this.lc.add(() => {
      this.disposed = true;
      document.removeEventListener("keydown", keyHandler);
      this.listingRequest?.abort();
      this.trashRequest?.abort();
      this.detailRequest?.abort();
    });

    // Mouse back/forward buttons, like Explorer (and not the browser's).
    const mouseNav = (event: MouseEvent) => {
      if (event.button !== 3 && event.button !== 4) return;
      event.preventDefault();
      if (event.type !== "mouseup") return;
      if (event.button === 3) void this.goBack();
      else void this.goForward();
    };
    this.ctx.root.addEventListener("mousedown", mouseNav);
    this.ctx.root.addEventListener("mouseup", mouseNav);

    // ---------------------------------------------------------- the panel
    this.panel.addEventListener("click", (event) => {
      if (this.section !== "files") return;
      if (event.target instanceof Element && event.target.closest(".fx-rename")) return;
      const entry = this.entryAt(event.target);
      if (!entry) return;
      if (event.target instanceof Element && event.target.closest(".fx-check")) {
        if (this.selection.has(entry.path)) this.selection.delete(entry.path);
        else this.selection.add(entry.path);
        this.anchorPath = entry.path;
        this.focusPath = entry.path;
        this.selected();
        return;
      }
      this.selectEntry(entry, event);
    });
    this.panel.addEventListener("dblclick", (event) => {
      if (this.section !== "files") return;
      if (event.target instanceof Element && event.target.closest(".fx-check, .fx-rename")) return;
      const entry = this.entryAt(event.target);
      if (entry) this.openEntry(entry);
    });
    // The middle button opens a folder in a new tab, as in a browser.
    this.panel.addEventListener("mousedown", (event) => {
      if (event.button === 1 && this.entryAt(event.target)) event.preventDefault();
    });
    this.panel.addEventListener("auxclick", (event) => {
      if (event.button !== 1 || this.section !== "files" || this.pick) return;
      const entry = this.entryAt(event.target);
      if (entry?.kind !== "dir") return;
      event.preventDefault();
      void this.addTab(entry.path, false);
    });
    this.panel.addEventListener("contextmenu", (event) => {
      if (this.section !== "files" || this.renaming) return;
      if (event.target instanceof Element && event.target.closest("thead, .fx-rename")) return;
      event.preventDefault();
      if (event.target instanceof Element && event.target.closest(".fx-column:not(.is-here)")) return;
      const entry = this.entryAt(event.target);
      if (entry) {
        if (!this.selection.has(entry.path)) this.selectSingle(entry);
        this.focusPath = entry.path;
        this.updateSelectionUi();
        this.showItemMenu(entry, event.clientX, event.clientY);
      } else {
        if (this.selection.size > 0) this.clearSelection();
        this.showBackgroundMenu(event.clientX, event.clientY);
      }
    });
    this.panel.addEventListener("pointerdown", (event) => {
      if (this.section !== "files" || event.button !== 0 || event.pointerType === "touch") return;
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (target.closest(".fx-item, thead, button, input, a, .fx-empty, .fs-access-state")) return;
      // The columns beside the middle one see to their own clicks.
      if (target.closest(".fx-column:not(.is-here), .fx-stage")) return;
      this.startMarquee(event);
    });
    this.panel.addEventListener("pointerdown", (event) => {
      const entry = event.button === 0 && event.pointerType === "mouse" && this.section === "files" && !this.pick ? this.entryAt(event.target) : null;
      if (entry) prepareDrag(this.selection.has(entry.path) ? this.selectedEntries() : [entry], this.path, true);
    });
    this.panel.addEventListener("dragstart", (event) => this.onItemDragStart(event));
    this.panel.addEventListener("dragend", () => this.endItemDrag());

    // --------------------------------------------------- drops everywhere
    this.ctx.root.addEventListener("dragenter", (event) => {
      if (this.section !== "files") return;
      if (!activeFileDrag() && hasDragType(event, "Files")) {
        event.preventDefault();
        this.dragDepth += 1;
        this.dropOverlay.classList.remove("hidden");
      }
      this.onDragOver(event);
    });
    this.ctx.root.addEventListener("dragover", (event) => {
      if (this.section !== "files") return;
      this.onDragOver(event);
    });
    this.ctx.root.addEventListener("dragleave", (event) => {
      if (this.section !== "files") return;
      if (!activeFileDrag() && hasDragType(event, "Files")) {
        this.dragDepth = Math.max(0, this.dragDepth - 1);
        if (this.dragDepth === 0) {
          this.dropOverlay.classList.add("hidden");
          this.setDropHighlight(null);
        }
      } else if (!(event.relatedTarget instanceof Node) || !this.ctx.root.contains(event.relatedTarget)) {
        this.setDropHighlight(null);
      }
    });
    this.ctx.root.addEventListener("drop", (event) => this.onDrop(event));
  }

  // -------------------------------------------------------------- realtime

  private subscribeRealtime(): void {
    this.lc.add(this.realtime.on<FileChangedEvent>("file.changed", (data) => this.onFileChanged(data)));
    this.lc.add(this.realtime.on<FileQuotaEvent>("file.quota", (data) => this.onFileQuota(data)));
    this.lc.add(this.realtime.on("files.resync", () => this.onFilesResync()));
    this.lc.add(this.realtime.on("links.changed", () => this.syncShared.run()));
    if (!this.pick) {
      this.lc.add(
        this.realtime.on<{ what?: string }>("file.marks", (data) => {
          if (data?.what === "recents") this.syncRecents.run();
          else this.syncMarks.run();
        }),
      );
      this.lc.add(onUndoChange(() => this.updateNavButtons()));
    }
    // Group/user policy changes: revalidate roots + the open directory.
    this.lc.add(this.realtime.on("access.changed", () => this.accessCheck.run()));
    // Reconnect, sequence gap, tab wake or sign-in refresh.
    this.lc.add(this.realtime.onResync(() => this.onFilesResync()));
  }

  private onFileChanged(data: FileChangedEvent | null): void {
    if (this.disposed || !data || typeof data !== "object") return;
    const changedPath = typeof data.path === "string" ? data.path : "";
    const parents = Array.isArray(data.paths)
      ? data.paths.filter((candidate): candidate is string => typeof candidate === "string")
      : [];
    this.noteTreeChange([changedPath, ...parents]);
    this.columns.stale([changedPath, ...parents]);
    // Tags and recent files went along on the server.
    if (["rename", "move", "delete", "restore"].includes(data.op ?? "")) {
      if (this.marks.tags.size > 0 || data.op === "restore") this.syncMarks.run();
      if (this.section === "quick") this.syncRecents.run();
    }
    if (this.section === "quick") return;
    if (this.isQuiet()) {
      // Usually the echo of our own change, but another account may have
      // changed the same folder meanwhile: reconcile once the window ends
      // instead of dropping the event.
      this.deferUntilQuietEnds();
      return;
    }
    const op = typeof data.op === "string" ? data.op : "";

    if (this.editContext && this.touchesEditContext(changedPath, parents)) {
      this.syncDeferred = true;
      if (!this.renaming) {
        this.notice.show(
          `A background change affected ${quotedPath(changedPath || parents[0] || this.path)} while the ${this.editContext.label} dialog is open. Review before applying.`,
          { kind: "warning", timeoutMs: 0 },
        );
      }
      return;
    }

    if (this.section === "trash") {
      this.requestListingSync();
      this.scheduleUsageSync();
      return;
    }

    if (changedPath === this.path && (op === "delete" || op === "rename" || op === "move")) {
      this.checkMissingCurrent = true;
    }
    // Search results span subfolders: any change below the searched folder counts.
    if (this.pathRelevant(changedPath, parents) || (this.search !== null && isWithin(changedPath, this.path))) {
      this.requestListingSync();
    }
    this.scheduleUsageSync();
  }

  private onFileQuota(data: FileQuotaEvent | null): void {
    if (this.disposed || !data || typeof data !== "object") return;
    if (this.isQuiet()) {
      this.deferUntilQuietEnds();
      return;
    }
    const fallback = this.usage ?? null;
    const quota = numberOr(data.quotaBytes, fallback?.quotaBytes ?? this.listing?.quota?.quotaBytes ?? 0);
    const used = numberOr(data.usedBytes, fallback?.usedBytes ?? this.listing?.quota?.usedBytes ?? 0);
    const trash = numberOr(data.trashBytes, fallback?.trashBytes ?? 0);
    this.usage = { quotaBytes: quota, usedBytes: used, trashBytes: trash, byType: fallback?.byType };
    this.usageError = null;
    this.renderUsage();
    this.scheduleUsageSync();
  }

  private onFilesResync(): void {
    if (this.disposed) return;
    for (const path of [...this.treeKids.keys()]) {
      if (this.treeOpen.has(path)) this.treeDirty.add(path);
      else this.treeKids.delete(path);
    }
    this.syncTree.run();
    this.syncShared.run();
    this.columns.forget();
    if (!this.pick) {
      this.syncMarks.run();
      this.syncRecents.run();
    }
    void this.onAccessChanged();
  }

  /** Access/groups changed (or the tab resynced): revalidate roots + current view. */
  private async onAccessChanged(): Promise<void> {
    if (this.disposed) return;
    await this.loadRoots();
    if (this.disposed) return;
    if (this.section === "trash") await this.loadTrash();
    else if (this.section === "quick") await this.loadRecents();
    else await this.loadListing({ preserveScroll: true, silent: true, accessCheck: true });
    if (!this.disposed) void this.loadUsage();
  }

  private requestListingSync(): void {
    this.syncListing.run();
  }

  private scheduleUsageSync(): void {
    this.syncUsage.run();
  }

  /** Run one silent listing + usage sync right after the quiet window. */
  private deferUntilQuietEnds(): void {
    if (this.quietTimer !== undefined) return;
    const wait = Math.max(0, this.quietUntil - Date.now()) + 50;
    this.quietTimer = window.setTimeout(() => {
      this.quietTimer = undefined;
      if (this.disposed) return;
      this.requestListingSync();
      this.scheduleUsageSync();
    }, wait);
  }

  /** Debounced 250 ms; defers while quiet, skips while an edit is open. */
  private runBackgroundSync(): void {
    if (this.disposed) return;
    if (this.isQuiet()) {
      this.deferUntilQuietEnds();
      return;
    }
    if (this.editContext) {
      this.syncDeferred = true;
      return;
    }
    if (this.section === "trash") void this.loadTrash();
    else void this.loadListing({ preserveScroll: true, silent: true });
  }

  private pathRelevant(changedPath: string, parents: string[]): boolean {
    if (changedPath === this.path || parents.includes(this.path)) return true;
    if (!changedPath) return false;
    if (this.path.startsWith(changedPath === "/" ? "/" : `${changedPath}/`)) return true;
    if (changedPath.startsWith(this.path === "/" ? "/" : `${this.path}/`)) return true;
    return false;
  }

  private touchesEditContext(changedPath: string, parents: string[]): boolean {
    const context = this.editContext;
    if (!context) return false;
    for (const candidate of [changedPath, ...parents]) {
      if (!candidate) continue;
      for (const edited of context.paths) {
        if (
          candidate === edited ||
          candidate.startsWith(edited === "/" ? "/" : `${edited}/`) ||
          edited.startsWith(candidate === "/" ? "/" : `${candidate}/`)
        ) {
          return true;
        }
      }
    }
    return false;
  }

  /** Run a dialog that edits `paths`; background changes are deferred meanwhile. */
  private async withEditContext<T>(label: string, paths: string[], run: () => Promise<T>): Promise<T> {
    this.editContext = { paths: new Set(paths), label };
    try {
      return await run();
    } finally {
      this.endEditContext();
    }
  }

  private endEditContext(): void {
    this.editContext = null;
    if (this.syncDeferred) {
      this.syncDeferred = false;
      this.syncListing.run();
    }
  }

  private isQuiet(): boolean {
    return Date.now() < this.quietUntil;
  }

  /** Our own materialised change; ignore the echo events that follow. */
  private markSelfChange(): void {
    this.quietUntil = Date.now() + 1200;
  }

  // -------------------------------------------------------------- keyboard

  private onKeyDown(event: KeyboardEvent): void {
    if (this.disposed) return;
    if (!this.windowFocused()) return;
    if (dialogOpen(this.ctx.root)) return;
    const ctrl = event.ctrlKey || event.metaKey;
    const key = event.key;
    const lower = key.length === 1 ? key.toLowerCase() : key;
    if (this.pick) {
      if (event.defaultPrevented) return;
      if (key === "Escape") {
        event.preventDefault();
        this.pick.cancel();
        return;
      }
      // Enter presses the dialog's own buttons; on empty space it confirms.
      const pressed = event.target instanceof Element ? event.target.closest("button, a, select") : null;
      if (pressed && !this.panel.contains(pressed) && key !== "F5") {
        if (!ctrl && !event.altKey) return;
      } else if (key === "Enter" && this.panel.contains(document.activeElement) && this.selection.size === 0) {
        event.preventDefault();
        this.pick.choose();
        return;
      }
      // Choosing files changes none of them.
      if (key === "Delete" || (ctrl && ["c", "x", "v"].includes(lower)) || (event.altKey && lower === "p")) return;
    }

    // Shortcuts that work even while typing in File Station's own boxes.
    if ((ctrl && !event.shiftKey && lower === "l") || (event.altKey && lower === "d") || key === "F4") {
      if (this.section !== "files") return;
      event.preventDefault();
      this.editAddress();
      return;
    }
    if (key === "F3" || (ctrl && !event.shiftKey && (lower === "f" || lower === "e"))) {
      event.preventDefault();
      this.searchInput.focus();
      this.searchInput.select();
      return;
    }
    if (key === "F5") {
      event.preventDefault();
      this.refresh();
      return;
    }

    const target = event.target;
    if (target instanceof Element && target.closest("input, textarea, select, [contenteditable='true']")) return;

    if (event.altKey && !ctrl) {
      if (key === "ArrowLeft") {
        event.preventDefault();
        void this.goBack();
      } else if (key === "ArrowRight") {
        event.preventDefault();
        void this.goForward();
      } else if (key === "ArrowUp") {
        event.preventDefault();
        void this.goUp();
      } else if (lower === "p") {
        event.preventDefault();
        this.togglePane();
      } else if (key === "Enter" && this.section === "files") {
        event.preventDefault();
        this.showProperties();
      }
      return;
    }
    if (key === "Backspace") {
      event.preventDefault();
      void this.goBack();
      return;
    }
    if (ctrl && event.shiftKey) {
      const views: Record<string, ExplorerView> = {
        "2": "large",
        "3": "medium",
        "5": "list",
        "6": "details",
        ...(this.pick ? {} : { "7": "columns", "8": "gallery" }),
      };
      const digit = event.code.startsWith("Digit") ? event.code.slice(5) : key;
      const view = views[digit];
      if (view && this.section === "files") {
        event.preventDefault();
        this.setView(view);
        return;
      }
      if (lower === "n" && this.section === "files") {
        event.preventDefault();
        void this.createFolderHere();
        return;
      }
    }

    if (ctrl && !event.shiftKey && !event.altKey && lower === "z" && !this.pick) {
      event.preventDefault();
      void this.undo();
      return;
    }
    if (this.section === "quick") return;
    if (this.section === "trash") {
      if (key === "Delete" && this.trashSelection.size > 0) {
        event.preventDefault();
        void this.purgeSelected();
      } else if (ctrl && lower === "a") {
        event.preventDefault();
        for (const item of this.trashItems) this.trashSelection.add(item.id);
        this.renderPanel();
        this.selected();
      } else if (key === "Escape" && this.trashSelection.size > 0) {
        this.trashSelection.clear();
        this.renderPanel();
        this.selected();
      }
      return;
    }

    if (key === "F2") {
      event.preventDefault();
      this.renameSelected();
      return;
    }
    if (key === "Delete") {
      if (this.selection.size > 0) {
        event.preventDefault();
        void this.deleteSelected();
      }
      return;
    }
    if (ctrl && !event.shiftKey && !event.altKey) {
      if (lower === "a") {
        event.preventDefault();
        this.selectAll();
        return;
      }
      if (lower === "c" || lower === "x") {
        if (this.selection.size === 0) return;
        event.preventDefault();
        this.clipSelection(lower === "c" ? "copy" : "cut");
        return;
      }
      if (lower === "v") {
        if (!getClipboard()) return;
        event.preventDefault();
        void this.paste();
        return;
      }
      if (key === " ") {
        event.preventDefault();
        const entry = this.focusedEntry();
        if (entry) {
          if (this.selection.has(entry.path)) this.selection.delete(entry.path);
          else this.selection.add(entry.path);
          this.anchorPath = entry.path;
          this.selected();
        }
        return;
      }
    }
    if (key === "Escape") {
      if (this.selection.size > 0) this.clearSelection();
      return;
    }
    if (key === "Enter") {
      const entry = this.focusedEntry() ?? this.selectedEntries()[0];
      if (entry) {
        event.preventDefault();
        this.openEntry(entry);
      }
      return;
    }
    if (key === " " && !this.pick) {
      const entry = this.focusedEntry() ?? this.selectedEntries()[0];
      if (!entry) return;
      event.preventDefault();
      this.quickLook(entry);
      return;
    }
    if (this.view === "columns" && !event.shiftKey && !ctrl && (key === "ArrowRight" || key === "ArrowLeft")) {
      event.preventDefault();
      const entry = this.focusedEntry();
      if (key === "ArrowLeft") void this.goUp();
      else if (entry?.kind === "dir") void this.enterColumn(entry);
      return;
    }
    if (["ArrowDown", "ArrowUp", "ArrowLeft", "ArrowRight", "Home", "End", "PageDown", "PageUp"].includes(key)) {
      event.preventDefault();
      this.moveKeyboardFocus(key, event.shiftKey, ctrl);
      return;
    }
    if (key.length === 1 && !ctrl && key !== " ") {
      this.typeAhead(key);
    }
  }

  private windowFocused(): boolean {
    const win = this.ctx.root.closest(".window");
    return win ? win.classList.contains("is-focused") : true;
  }

  private moveKeyboardFocus(key: string, shift: boolean, ctrl: boolean): void {
    const entries = this.entries();
    if (entries.length === 0) return;
    const index = this.focusPath ? entries.findIndex((entry) => entry.path === this.focusPath) : -1;
    // The gallery is one row: up and down go along it too.
    const along = this.view === "gallery" ? { ArrowUp: "ArrowLeft", ArrowDown: "ArrowRight" }[key] : undefined;
    const next = moveFocus(index, entries.length, along ?? key, this.columnsPerRow(), this.rowsPerPage());
    const entry = entries[next];
    if (!entry) return;
    this.focusPath = entry.path;
    if (shift) {
      if (!this.anchorPath) this.anchorPath = entries[Math.max(0, index)]?.path ?? entry.path;
      this.selection = new Set();
      this.rangeSelect(entry);
    } else if (!ctrl) {
      this.selectSingle(entry);
    }
    this.selected();
    const el = this.itemEls.get(entry.path);
    el?.scrollIntoView({ block: "nearest", inline: "nearest" });
    el?.focus({ preventScroll: true });
  }

  /** How many items one row holds in the current view. */
  private columnsPerRow(): number {
    if (this.view === "details" || this.view === "list" || this.view === "columns") return 1;
    const items = this.panel.querySelectorAll<HTMLElement>(".fx-item");
    const first = items[0];
    if (!first) return 1;
    let count = 0;
    for (const el of items) {
      if (el.offsetTop !== first.offsetTop) break;
      count += 1;
    }
    return Math.max(1, count);
  }

  private rowsPerPage(): number {
    const first = this.panel.querySelector<HTMLElement>(".fx-item");
    const height = first?.offsetHeight ?? 0;
    if (height <= 0) return 10;
    return Math.max(1, Math.floor(this.panel.clientHeight / height) - 1);
  }

  private typeAhead(char: string): void {
    this.lc.clearTimeout(this.typeaheadTimer);
    this.typeahead += char;
    this.typeaheadTimer = this.lc.setTimeout(() => {
      this.typeahead = "";
    }, 900);
    const entries = this.entries();
    const from = this.focusPath ? entries.findIndex((entry) => entry.path === this.focusPath) : -1;
    // "aaa" cycles through names starting with "a", like Explorer.
    const first = this.typeahead[0] ?? char;
    const repeated = [...this.typeahead].every((c) => c === first);
    const prefix = repeated ? char : this.typeahead;
    const index = findByPrefix(
      entries.map((entry) => entry.name),
      prefix,
      from,
    );
    const entry = entries[index];
    if (!entry) return;
    this.focusPath = entry.path;
    this.selectSingle(entry);
    this.selected();
    const el = this.itemEls.get(entry.path);
    el?.scrollIntoView({ block: "nearest" });
    el?.focus({ preventScroll: true });
  }

  // --------------------------------------------------------------- loading

  private async loadRoots(): Promise<void> {
    try {
      const roots = await this.ctx.api.get<FileRoot[]>("/api/files/roots");
      if (this.disposed) return;
      const list = Array.isArray(roots) ? roots : [];
      if (!list.some((root) => root.kind === "home")) {
        list.unshift({ name: "Home", path: "/", kind: "home" });
      }
      const pick = this.pick;
      this.roots = pick ? list.filter((root) => pick.offers(root)) : list;
      if (pick) this.pins = this.pins.filter((pin) => list.every((root) => pick.offers(root) || !isWithin(pin, root.path)));
      this.rootsError = null;
    } catch (error) {
      if (isAbortError(error) || this.disposed) return;
      this.roots = [{ name: "Home", path: "/", kind: "home" }];
      this.rootsError = error;
      if (isAccessError(error)) {
        this.accessBlocked = true;
        this.accessMessage = ACCESS_CHANGED_MESSAGE;
        this.notice.show(ACCESS_CHANGED_MESSAGE, { kind: "warning" });
      }
    }
    this.renderChrome();
  }

  /** Search looks through subfolders, except in Server folders (filter by name). */
  private searching(): boolean {
    return this.query.length > 0 && !this.folderFilter && !this.tag && !this.inServer(this.path);
  }

  private async loadListing(
    options: { preserveScroll?: boolean; silent?: boolean; accessCheck?: boolean } = {},
  ): Promise<void> {
    if (this.disposed || this.section !== "files") return;
    const previousScroll = options.preserveScroll ? this.panel.scrollTop : null;
    this.listingRequest?.abort();
    const request = this.lc.trackController(new AbortController());
    this.listingRequest = request;
    if (!options.silent) {
      this.loading = true;
      this.renderStatusLine();
    }
    let missingFolder: string | null = null;
    let accessLostPath: string | null = null;
    // Asked quietly, and the answer is what shows already.
    let unchanged = false;
    const shown = { items: this.items, total: this.total, page: this.page, error: this.loadError, blocked: this.accessBlocked };
    try {
      let items: FileEntry[];
      if (this.searching()) {
        if (this.pick) this.perPage = PICK_SEARCH_PAGE;
        const result = await this.ctx.api.get<SearchPayload>(
          "/api/files/search",
          { q: this.query, path: this.path, page: this.page, perPage: this.perPage },
          { signal: request.signal },
        );
        if (request.signal.aborted || this.disposed) return;
        items = Array.isArray(result?.items) ? result.items : [];
        this.search = { ...result, items };
        this.total = typeof result?.total === "number" ? result.total : items.length;
        this.page = typeof result?.page === "number" ? result.page : this.page;
      } else if (this.pick) {
        items = await this.listForPick(request.signal);
        if (request.signal.aborted || this.disposed) return;
      } else if (this.tag) {
        const tagged = await this.ctx.api.get<SearchPayload>(
          "/api/files/tagged",
          { color: this.tag, page: this.page, perPage: this.perPage },
          { signal: request.signal },
        );
        if (request.signal.aborted || this.disposed) return;
        items = Array.isArray(tagged?.items) ? tagged.items : [];
        this.search = { ...tagged, items, truncated: false, scanned: items.length };
        this.total = typeof tagged?.total === "number" ? tagged.total : items.length;
      } else {
        const listing = await this.ctx.api.get<FileListing>(
          "/api/files",
          {
            path: this.path,
            page: this.page,
            perPage: this.perPage,
            sort: serverSortKey(this.sortKey),
            order: this.order,
            q: this.query || undefined,
          },
          { signal: request.signal },
        );
        if (request.signal.aborted || this.disposed) return;
        this.listing = listing;
        this.search = null;
        items = listingItems(listing);
        this.page = typeof listing?.page === "number" ? listing.page : this.page;
        this.perPage = typeof listing?.perPage === "number" ? listing.perPage : this.perPage;
        this.total = typeof listing?.total === "number" ? listing.total : items.length;
      }
      if (items.length === 0 && this.page > 1 && !this.pick) {
        this.page = pageBefore(this.page, this.perPage, this.total);
        return this.loadListing(options);
      }
      const pick = this.pick;
      if (pick) {
        items = items.filter((entry) => pick.shows(entry));
        if (!this.search || this.total <= this.perPage) this.total = items.length;
      }
      unchanged =
        options.silent === true &&
        !shown.error &&
        !shown.blocked &&
        items.length > 0 &&
        shown.total === this.total &&
        shown.page === this.page &&
        sameEntries(shown.items, items);
      this.items = items;
      if (this.view === "columns" && !this.query && !this.tag) this.columns.keep(this.path, items, this.total);
      this.loadError = null;
      this.checkMissingCurrent = false;
      this.accessBlocked = false;
      const valid = new Set(items.map((entry) => entry.path));
      const lost = [...this.selection].filter((path) => !valid.has(path));
      this.selection = new Set([...this.selection].filter((path) => valid.has(path)));
      this.anchorPath = this.anchorPath && valid.has(this.anchorPath) ? this.anchorPath : null;
      this.focusPath = this.focusPath && valid.has(this.focusPath) ? this.focusPath : null;
      if (options.silent && lost.some((path) => !movedAway(path))) {
        this.notice.show("One or more selected items are no longer accessible.", { kind: "warning" });
      }
      this.pager.set(this.page, this.perPage, this.total);
    } catch (error) {
      if (isAbortError(error) || request.signal.aborted || this.disposed) return;
      if (error instanceof ApiError && error.status === 403) {
        accessLostPath = this.path;
      } else if (options.accessCheck && error instanceof ApiError && error.status === 404) {
        accessLostPath = this.path;
      } else if (this.checkMissingCurrent && error instanceof ApiError && error.status === 404 && this.path !== "/") {
        this.checkMissingCurrent = false;
        missingFolder = this.path;
      } else if (options.silent && (this.listing || this.search)) {
        // Background refresh failed: keep showing the last good page.
        this.notice.show(`Could not refresh this folder: ${friendlyFileError(error)}`, { kind: "warning" });
      } else {
        this.loadError = error;
        this.listing = null;
        this.search = null;
        this.items = [];
        this.selection.clear();
        this.anchorPath = null;
      }
    } finally {
      if (this.listingRequest === request) {
        this.listingRequest = null;
        this.loading = false;
      }
      this.lc.releaseController(request);
      if (!this.disposed && !request.signal.aborted) {
        if (!unchanged) this.renderPanel();
        this.renderCrumbs();
        this.renderStatusLine();
        this.updateSelectionUi();
        this.showWanted();
        if (previousScroll !== null && !unchanged) this.panel.scrollTop = previousScroll;
      }
    }
    if (accessLostPath && !this.disposed) {
      this.handleAccessLost(accessLostPath);
      return;
    }
    if (missingFolder && !this.disposed) {
      this.ctx.toast.warning(`The folder ${quotedPath(missingFolder)} is no longer available.`);
      await this.navigate(parentPath(missingFolder), undefined, false);
      return;
    }
    this.applyPendingSelect();
  }

  /**
   * A folder for the file dialog, whole: it shows some kinds of files only,
   * and a page of the server's might hold none of them.
   */
  private async listForPick(signal: AbortSignal): Promise<FileEntry[]> {
    const items: FileEntry[] = [];
    let total = 0;
    for (let page = 1; items.length < PICK_LIMIT; page += 1) {
      const listing = await this.ctx.api.get<FileListing>(
        "/api/files",
        { path: this.path, page, perPage: 500, sort: "name", order: "asc" },
        { signal },
      );
      if (page === 1) this.listing = listing;
      const got = listingItems(listing);
      items.push(...got);
      total = Number(listing?.total) || items.length;
      if (got.length === 0 || items.length >= total) break;
    }
    this.search = null;
    this.page = 1;
    this.perPage = PICK_LIMIT;
    this.cut = total > PICK_LIMIT;
    const wanted = this.query.toLowerCase();
    return wanted ? items.filter((entry) => entry.name.toLowerCase().includes(wanted)) : items.slice(0, PICK_LIMIT);
  }

  /** The file dialog's side: where it is, and what is chosen there. */
  get folder(): string {
    return this.path;
  }

  get chosen(): FileEntry[] {
    return this.selectedEntries();
  }

  /** Whether the account may only look at the folder shown. */
  get readOnly(): boolean {
    return this.readOnlyHere();
  }

  /** What a path is called in the address bar. */
  labelOf(path: string): string {
    return placeName(path, this.roots);
  }

  focusList(): void {
    this.panel.focus({ preventScroll: true });
  }

  /** Nothing to choose from yet, or the folder could not be opened. */
  get waiting(): boolean {
    return this.loading || this.failed;
  }

  get failed(): boolean {
    return this.loadError !== null || this.accessBlocked;
  }

  get incomplete(): boolean {
    return this.cut;
  }

  async show(path: string): Promise<void> {
    await this.navigate(path);
  }

  /** The kinds of files shown changed. */
  relist(): void {
    void this.loadListing();
  }

  /** Select the item File Station was asked to show, once its folder is listed. */
  private applyPendingSelect(): void {
    const pending = this.pendingSelect;
    this.pendingSelect = null;
    if (!pending || this.disposed || this.section !== "files") return;
    const entry = this.items.find((candidate) => candidate.path === pending.path);
    if (!entry) {
      if (pending.rename) this.ctx.toast.success(`Created ${quotedPath(baseName(pending.path))}`);
      return;
    }
    this.selectSingle(entry);
    this.focusPath = entry.path;
    this.selected();
    this.itemEls.get(entry.path)?.scrollIntoView({ block: "nearest" });
    if (pending.rename) this.startRename(entry);
  }

  /** A background revalidation found the current directory/selected data revoked. */
  private handleAccessLost(path: string): void {
    if (this.disposed) return;
    this.listing = null;
    this.search = null;
    this.items = [];
    this.total = 0;
    this.loadError = null;
    this.selection.clear();
    this.anchorPath = null;
    this.checkMissingCurrent = false;
    this.accessBlocked = true;
    this.accessMessage = ACCESS_CHANGED_MESSAGE;
    this.pager.set(1, this.perPage, 0);
    this.uploads.dismiss();
    this.notice.show(ACCESS_CHANGED_MESSAGE, {
      kind: "warning",
      timeoutMs: 0,
      action: path === "/" ? undefined : { label: "Go to Home", onClick: () => void this.navigate("/") },
    });
    this.ctx.toast.warning("Your access to this folder was changed.");
    if (path !== "/") {
      void this.navigate("/");
      return;
    }
    this.renderAccessLost(ACCESS_CHANGED_MESSAGE);
  }

  private renderAccessLost(message: string): void {
    clear(this.panel);
    this.itemEls.clear();
    this.trashRows.clear();
    this.selectAllBox = null;
    const home = toolButton("Go to Home", "home", () => void this.navigate("/"), "primary", undefined, false);
    this.panel.appendChild(
      h(
        "div",
        { class: "fs-access-state", role: "status" },
        iconSvg("lock", 26),
        h("div", { class: "fs-access-title" }, "Folder access changed"),
        h("div", { class: "fs-access-detail" }, message),
        home,
      ),
    );
    this.renderCrumbs();
    this.renderStatusLine();
    this.updateSelectionUi();
  }

  private async downloadFile(path: string): Promise<void> {
    // Probe first so an access revocation becomes a friendly message instead of
    // a browser error page from the streaming download endpoint.
    try {
      const probe = await fetch(this.ctx.api.downloadUrl(path), { method: "HEAD", credentials: "same-origin" });
      if (probe.status === 403 || probe.status === 404) {
        this.ctx.toast.warning(ACCESS_CHANGED_ITEM_MESSAGE);
        return;
      }
      if (probe.status === 401) {
        this.ctx.toast.error("Your session expired. Sign in again.");
        return;
      }
    } catch {
      // Network hiccup: still try the normal download path.
    }
    this.ctx.api.download(path);
  }

  /** Download files and folders as one zip (a single folder: named after it). */
  private async downloadArchive(paths: string[]): Promise<void> {
    const url = archiveUrl(paths);
    try {
      const probe = await fetch(url, { method: "HEAD", credentials: "same-origin" });
      if (probe.status === 403 || probe.status === 404) {
        this.ctx.toast.warning(ACCESS_CHANGED_ITEM_MESSAGE);
        return;
      }
      if (probe.status === 401) {
        this.ctx.toast.error("Your session expired. Sign in again.");
        return;
      }
      if (!probe.ok) {
        // The answer to a HEAD request has no body: ask again for the reason.
        const request = this.lc.trackController(new AbortController());
        const answer = await fetch(url, { credentials: "same-origin", signal: request.signal });
        if (!answer.ok) {
          this.lc.releaseController(request);
          this.ctx.toast.error(`Could not make the zip: ${apiErrorMessage(await responseError(answer))}`);
          return;
        }
        // It works by now: the browser downloads it itself, below.
        request.abort();
        this.lc.releaseController(request);
      }
    } catch {
      // Network hiccup: still try the download itself.
    }
    this.ctx.api.downloadFrom(url);
  }

  /** Unpack an archive next to itself as a background job. */
  private async extractArchive(path: string): Promise<void> {
    try {
      const job = await this.ctx.api.post<JobRef>("/api/files/extract", { path });
      this.markSelfChange();
      await this.runJob("Unzip", job.jobId);
      this.noteTreeChange([parentPath(path)]);
    } catch (error) {
      this.ctx.toast.error(`Could not unzip: ${friendlyFileError(error)}`);
    }
  }

  /** What this account shares, for the marks on its items. */
  private async loadShared(): Promise<void> {
    if (this.pick) return;
    let shared: Map<string, number>;
    try {
      const list = await this.ctx.api.get<ShareLinkList>("/api/links");
      shared = new Map();
      for (const link of list.items) shared.set(link.path, (shared.get(link.path) ?? 0) + 1);
    } catch {
      return; // The marks stay as they were.
    }
    if (this.disposed) return;
    const same = shared.size === this.shared.size && [...shared].every(([path, count]) => this.shared.get(path) === count);
    this.shared = shared;
    if (same || this.section !== "files" || this.loading || this.renaming) return;
    this.renderPanel();
    this.detailKey = "";
    this.renderDetailPane();
  }

  /** "Shared with a link", for an item that is. */
  private sharedTitle(path: string): string | null {
    const count = this.shared.get(path) ?? 0;
    if (count === 0) return null;
    return count === 1 ? "Shared with a link" : `Shared with ${count} links`;
  }

  /** Pack items into a new zip beside them. */
  private async compress(paths: string[]): Promise<void> {
    try {
      const { jobId } = await this.ctx.api.post<JobRef>("/api/files/compress", { paths });
      const made = await this.runJob("Zip", jobId, (result) => {
        const path = (result as { path?: unknown } | null)?.path;
        if (isSafePath(path) && parentPath(path) === this.path) this.pendingSelect = { path };
      });
      if (made === "done") this.noteTreeChange([this.path]);
    } catch (error) {
      this.ctx.toast.error(`Could not make the zip: ${friendlyFileError(error)}`);
    }
  }

  private async loadUsage(): Promise<void> {
    if (this.pick) return;
    try {
      const usage = await this.ctx.api.get<UsageStats>("/api/files/usage");
      if (this.disposed) return;
      this.usage = usage;
      this.usageError = null;
    } catch (error) {
      if (isAbortError(error) || this.disposed) return;
      this.usageError = error;
    }
    this.renderUsage();
  }

  private async loadTrash(): Promise<void> {
    if (this.disposed || this.section !== "trash") return;
    this.trashRequest?.abort();
    const request = this.lc.trackController(new AbortController());
    this.trashRequest = request;
    this.loading = true;
    this.loadError = null;
    this.renderStatusLine();
    try {
      const page = await this.ctx.api.get<TrashPage>(
        "/api/files/trash",
        { page: this.trashPage, perPage: this.perPage },
        { signal: request.signal },
      );
      if (request.signal.aborted || this.disposed) return;
      this.trashItems = Array.isArray(page?.items) ? page.items : [];
      this.trashTotal = typeof page?.total === "number" ? page.total : this.trashItems.length;
      this.trashPage = typeof page?.page === "number" ? page.page : this.trashPage;
      if (this.trashItems.length === 0 && this.trashPage > 1) {
        this.trashPage = pageBefore(this.trashPage, this.perPage, this.trashTotal);
        return this.loadTrash();
      }
      const valid = new Set(this.trashItems.map((item) => item.id));
      this.trashSelection = new Set([...this.trashSelection].filter((id) => valid.has(id)));
      this.pager.set(this.trashPage, this.perPage, this.trashTotal);
    } catch (error) {
      if (isAbortError(error) || request.signal.aborted || this.disposed) return;
      if (error instanceof ApiError && error.status === 403) {
        this.trashItems = [];
        this.trashTotal = 0;
        this.loading = false;
        this.renderAccessLost(ACCESS_CHANGED_MESSAGE);
        return;
      }
      this.loadError = error;
      this.trashItems = [];
    } finally {
      if (this.trashRequest === request) {
        this.trashRequest = null;
        this.loading = false;
      }
      this.lc.releaseController(request);
      if (!this.disposed && !request.signal.aborted && this.section === "trash") {
        this.renderPanel();
        this.renderCrumbs();
        this.renderStatusLine();
        this.updateSelectionUi();
      }
    }
  }

  private refresh(): void {
    if (this.disposed) return;
    this.markSelfChange();
    for (const path of this.treeOpen) this.treeDirty.add(path);
    this.syncTree.run();
    this.columns.forget();
    if (this.section === "trash") void this.loadTrash();
    else if (this.section === "quick") void this.loadRecents();
    else void this.loadListing({ preserveScroll: true });
    if (!this.pick) void this.loadMarks();
    void this.loadUsage();
  }

  /** Read the tags again, and show what changed. */
  private async loadMarks(): Promise<void> {
    try {
      if (!(await this.marks.load()) || this.disposed) return;
    } catch {
      // Tags are extra: the files show without them, and the next change asks again.
      return;
    }
    this.showMarks();
  }

  private showMarks(): void {
    this.renderNav();
    if (this.section !== "files") return;
    if (this.tag) {
      void this.loadListing({ preserveScroll: true, silent: true });
      return;
    }
    this.renderPanel();
    this.updateSelectionUi();
  }

  private async loadRecents(): Promise<void> {
    if (this.pick || this.disposed || this.section !== "quick") return;
    try {
      this.recents = await this.marks.recents();
    } catch {
      this.recents ??= [];
    }
    if (this.disposed || this.section !== "quick") return;
    this.loading = false;
    this.renderPanel();
    this.renderStatusLine();
  }

  // ------------------------------------------------------------ folder tree

  private async loadTreeKids(path: string): Promise<void> {
    const current = this.treeKids.get(path);
    if (current === "loading") return;
    if (current === undefined) {
      this.treeKids.set(path, "loading");
      this.renderNav();
    }
    try {
      const listing = await this.ctx.api.get<FileListing>("/api/files", {
        path,
        page: 1,
        perPage: 500,
        sort: "name",
        order: "asc",
      });
      if (this.disposed) return;
      const dirs = listingItems(listing).filter((entry) => entry.kind === "dir");
      this.treeKids.set(
        path,
        dirs.sort((a, b) => a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true })),
      );
    } catch (error) {
      if (isAbortError(error) || this.disposed) return;
      this.treeKids.set(path, "error");
    }
    this.renderNav();
  }

  private toggleTree(path: string): void {
    if (this.treeOpen.has(path)) {
      this.treeOpen.delete(path);
    } else {
      this.treeOpen.add(path);
      if (!Array.isArray(this.treeKids.get(path))) void this.loadTreeKids(path);
    }
    this.renderNav();
    this.told.tree?.();
  }

  /** Open the tree down to `path`'s parent so the current folder shows. */
  private revealInTree(path: string): void {
    const root = rootOf(path, this.roots);
    if (!root || path === root.path) return;
    const relative = root.path === "/" ? path.slice(1) : path.slice(root.path.length + 1);
    const parts = relative.split("/").filter(Boolean);
    let folder = root.path;
    const chain = [folder];
    for (const part of parts.slice(0, -1).slice(0, TREE_REVEAL_DEPTH)) {
      folder = joinPath(folder, part);
      chain.push(folder);
    }
    const known = this.treeOpen.size;
    for (const step of chain) {
      if (this.treeOpen.has(step)) continue;
      this.treeOpen.add(step);
      if (!Array.isArray(this.treeKids.get(step))) void this.loadTreeKids(step);
    }
    this.renderNav();
    if (this.treeOpen.size !== known) this.told.tree?.();
  }

  /** Folders whose contents changed: reload their tree branches soon. */
  private noteTreeChange(paths: string[]): void {
    let dirty = false;
    for (const path of paths) {
      if (!path) continue;
      for (const candidate of [path, parentPath(path)]) {
        if (this.treeKids.has(candidate)) {
          this.treeDirty.add(candidate);
          dirty = true;
        }
      }
    }
    if (dirty) this.syncTree.run();
  }

  private reloadDirtyTree(): void {
    if (this.disposed) return;
    const dirty = [...this.treeDirty];
    this.treeDirty.clear();
    for (const path of dirty) {
      if (this.treeOpen.has(path)) void this.loadTreeKids(path);
      else this.treeKids.delete(path);
    }
  }

  // ------------------------------------------------------------- rendering

  private applyLayoutState(): void {
    this.body.classList.toggle("has-detail", this.paneOpen);
    this.detailPane.classList.toggle("hidden", !this.paneOpen);
    this.paneButton.classList.toggle("is-active", this.paneOpen);
    this.paneButton.setAttribute("aria-pressed", String(this.paneOpen));
    this.detailsViewButton.classList.toggle("is-active", this.view === "details");
    this.largeViewButton.classList.toggle("is-active", this.view === "large");
    this.detailsViewButton.setAttribute("aria-pressed", String(this.view === "details"));
    this.largeViewButton.setAttribute("aria-pressed", String(this.view === "large"));
  }

  private renderChrome(): void {
    const inFiles = this.section === "files";
    this.filesCommands.classList.toggle("hidden", this.section === "trash");
    this.trashCommands.classList.toggle("hidden", this.section !== "trash");
    this.searchInput.placeholder = inFiles && !this.tag ? `Search ${placeName(this.path, this.roots)}` : "Search";
    this.renderTabs();
    this.renderNav();
    this.renderCrumbs();
    this.renderPanel();
    this.renderStatusLine();
    this.updateSelectionUi();
  }

  private renderNav(): void {
    const scroll = this.navPane.scrollTop;
    clear(this.navPane);
    // Quick access.
    const quick = h("div", { class: "fx-nav-section", role: "group", ariaLabel: "Quick access" });
    if (this.pick) {
      quick.appendChild(h("div", { class: "fx-nav-head" }, iconSvg("star", 13), h("span", {}, "Quick access")));
    } else {
      const page = this.placeItem("Quick access", "star", this.section === "quick", QUICK_PLACE);
      page.classList.add("fx-nav-page");
      quick.appendChild(page);
    }
    if (this.pins.length === 0 && !this.pick) {
      quick.appendChild(h("div", { class: "fx-nav-hint" }, "Right-click a folder and pick Pin to Quick access."));
    }
    for (const pin of this.pins) {
      const item = this.navItem(pin, placeName(pin, this.roots), "folder", 0);
      item.title = pin;
      item.addEventListener("contextmenu", (event) => {
        event.preventDefault();
        contextMenu(event.clientX, event.clientY, [
          { label: "Open", icon: "folder", onClick: () => void this.navigate(pin) },
          ...(this.pick ? [] : this.newTabItems(pin)),
          { label: "Unpin from Quick access", icon: "unpin", onClick: () => this.togglePin(pin) },
          { label: "Copy path", icon: "copy", onClick: () => void this.copyPaths([pin]) },
        ]);
      });
      quick.appendChild(item);
    }
    if (this.pins.length > 0 || !this.pick) this.navPane.appendChild(quick);

    // Locations with their folder trees.
    const places = h("div", { class: "fx-nav-section", role: "tree", ariaLabel: "Locations" });
    places.appendChild(h("div", { class: "fx-nav-head" }, iconSvg("disk", 13), h("span", {}, "Locations")));
    for (const root of this.roots) {
      places.appendChild(this.treeNode(root.path, root.name, 0, root));
    }
    if (this.rootsError) {
      places.appendChild(
        h(
          "div",
          { class: "fx-nav-hint" },
          isUnavailableError(this.rootsError)
            ? `Shared folders unavailable: ${unavailableReason(this.rootsError)}`
            : `Could not load locations: ${friendlyFileError(this.rootsError)}`,
        ),
      );
    }
    this.navPane.appendChild(places);
    if (this.pick) {
      this.navPane.scrollTop = scroll;
      return;
    }

    // The colors in use; a right-click on an item puts the first one on.
    const used = this.marks.used();
    if (used.length > 0) {
      const tags = h("div", { class: "fx-nav-section", role: "group", ariaLabel: "Tags" });
      tags.appendChild(h("div", { class: "fx-nav-head" }, iconSvg("tag", 13), h("span", {}, "Tags")));
      for (const color of used) {
        const item = this.placeItem(tagLabel(color), null, this.section === "files" && this.tag === color, `${TAG_PLACE}${color}`);
        item.querySelector(".fx-twisty")?.after(tagDot(color));
        tags.appendChild(item);
      }
      this.navPane.appendChild(tags);
    }

    this.navPane.appendChild(h("div", { class: "fx-nav-divider" }));
    const trash = this.placeItem("Recycle bin", "trash", this.section === "trash", TRASH_PLACE);
    trash.classList.add("fx-trash-nav");
    this.navPane.appendChild(trash);
    this.navPane.appendChild(h("div", { class: "fx-nav-spacer" }));
    this.navPane.appendChild(this.usageHost);
    this.navPane.scrollTop = scroll;
  }

  /** A place in the navigation pane that is not a folder. */
  private placeItem(label: string, icon: string | null, active: boolean, place: string): HTMLButtonElement {
    const item = h(
      "button",
      { class: `fx-nav-item${active ? " is-active" : ""}`, type: "button" },
      h("span", { class: "fx-twisty is-empty" }),
      icon ? iconSvg(icon, 16) : null,
      h("span", { class: "fx-nav-label" }, label),
    );
    if (active) item.setAttribute("aria-current", "page");
    item.addEventListener("click", (event) => {
      if (event.ctrlKey || event.metaKey) void this.addTab(place, false);
      else void this.visit(place);
    });
    this.opensTab(item, place);
    return item;
  }

  /** The middle button opens it in a new tab, as in a browser. */
  private opensTab(el: HTMLElement, place: string): void {
    if (this.pick) return;
    el.addEventListener("mousedown", (event) => {
      if (event.button === 1) event.preventDefault();
    });
    el.addEventListener("auxclick", (event) => {
      if (event.button !== 1) return;
      event.preventDefault();
      event.stopPropagation();
      void this.addTab(place, false);
    });
  }

  private navItem(path: string, label: string, icon: string, depth: number): HTMLButtonElement {
    const active = this.section === "files" && !this.tag && this.path === path;
    const item = h(
      "button",
      {
        class: `fx-nav-item${active ? " is-active" : ""}`,
        type: "button",
        dataset: { drop: path },
      },
      h("span", { class: "fx-twisty is-empty" }),
      iconSvg(icon, 16),
      h("span", { class: "fx-nav-label" }, label),
    );
    item.style.setProperty("--depth", String(depth));
    if (active) item.setAttribute("aria-current", "page");
    item.addEventListener("click", () => void this.navigate(path));
    this.opensTab(item, path);
    return item;
  }

  private treeNode(path: string, label: string, depth: number, root?: FileRoot): HTMLElement {
    const open = this.treeOpen.has(path);
    const kids = this.treeKids.get(path);
    const empty = Array.isArray(kids) && kids.length === 0;
    const active = this.section === "files" && !this.tag && this.path === path;
    const twisty = h("span", {
      class: `fx-twisty${open ? " is-open" : ""}${empty ? " is-empty" : ""}`,
      ariaHidden: true,
    });
    if (!empty) twisty.appendChild(iconSvg("chevronRight", 12));
    twisty.addEventListener("click", (event) => {
      event.stopPropagation();
      this.toggleTree(path);
    });
    const icon = root
      ? root.kind === "home"
        ? "home"
        : root.kind === "server"
          ? "disk"
          : root.group
            ? "users"
            : "share"
      : "folder";
    const row = h(
      "button",
      {
        class: `fx-nav-item fx-tree-item${root ? " is-root" : ""}${active ? " is-active" : ""}`,
        type: "button",
        role: "treeitem",
        dataset: { drop: path },
        title: path,
      },
      twisty,
      iconSvg(icon, 16),
      h("span", { class: "fx-nav-label" }, label),
    );
    if (!empty) row.setAttribute("aria-expanded", String(open));
    row.style.setProperty("--depth", String(depth));
    if (active) row.setAttribute("aria-current", "page");
    if (root?.group) {
      row.title = `${root.path} · shared workspace of ${root.group}`;
    } else if (root?.kind === "server") {
      row.title = "The server's own folders, as root";
      row.appendChild(h("span", { class: "badge warn fx-root-badge" }, "root"));
    } else if (root?.kind === "share" && root.perms) {
      row.appendChild(
        h(
          "span",
          { class: `badge${root.perms === "read" ? "" : " info"} fx-root-badge` },
          root.perms === "read" ? "read-only" : root.perms,
        ),
      );
    }
    row.addEventListener("click", () => void this.navigate(path));
    this.opensTab(row, path);
    row.addEventListener("keydown", (event) => {
      if ((event.key === "ArrowRight" && !open) || (event.key === "ArrowLeft" && open)) {
        event.preventDefault();
        event.stopPropagation();
        this.toggleTree(path);
      }
    });
    row.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      const pinned = this.pins.includes(path);
      const menu: ContextMenuEntry[] = [
        {
          label: open ? "Collapse" : "Expand",
          icon: open ? "chevronDown" : "chevronRight",
          onClick: () => this.toggleTree(path),
        },
        { label: "Open", icon: "folder", onClick: () => void this.navigate(path) },
        ...(this.pick ? [] : this.newTabItems(path)),
        {
          label: pinned ? "Unpin from Quick access" : "Pin to Quick access",
          icon: pinned ? "unpin" : "pin",
          onClick: () => this.togglePin(path),
        },
        "separator",
        { label: "Paste", icon: "paste", disabled: !getClipboard(), onClick: () => void this.paste(path) },
        { label: "Copy path", icon: "copy", onClick: () => void this.copyPaths([path]) },
      ];
      if (this.pick) menu.splice(3);
      contextMenu(event.clientX, event.clientY, menu, { ariaLabel: `${label} menu` });
    });
    const wrap = h("div", { class: "fx-tree-node", role: "none" }, row);
    if (open) {
      const children = h("div", { class: "fx-tree-children", role: "group" });
      if (kids === "loading" || kids === undefined) {
        children.appendChild(treeNote("Loading…", depth + 1));
      } else if (kids === "error") {
        children.appendChild(treeNote("Couldn't open this folder", depth + 1));
      } else {
        for (const kid of kids) children.appendChild(this.treeNode(kid.path, kid.name, depth + 1));
      }
      wrap.appendChild(children);
    }
    return wrap;
  }

  private renderUsage(): void {
    clear(this.usageHost);
    const quota = this.usage?.quotaBytes ?? this.listing?.quota?.quotaBytes ?? 0;
    const used = this.usage?.usedBytes ?? this.listing?.quota?.usedBytes ?? 0;
    const free = Math.max(0, quota - used);
    this.usageHost.appendChild(h("div", { class: "fx-usage-title" }, "Storage"));
    if (this.usageError && !this.usage) {
      this.usageHost.appendChild(
        h(
          "div",
          { class: "fx-nav-hint" },
          isUnavailableError(this.usageError)
            ? `Usage unavailable: ${unavailableReason(this.usageError)}`
            : `Usage unavailable: ${friendlyFileError(this.usageError)}`,
        ),
      );
      return;
    }
    const fraction = quota > 0 ? Math.min(1, used / quota) : 0;
    const bar = h("div", { class: "progress fx-usage-bar" });
    const fill = h("div", { class: "progress-bar" });
    fill.style.width = `${(fraction * 100).toFixed(1)}%`;
    if (fraction > 0.92) fill.classList.add("is-error");
    bar.appendChild(fill);
    this.usageHost.appendChild(bar);
    this.usageHost.appendChild(
      h(
        "div",
        { class: "fx-usage-line" },
        quota > 0 ? `${formatBytes(free)} free of ${formatBytes(quota)}` : `${formatBytes(used)} used · unlimited`,
      ),
    );
    if (this.usage) {
      const byType = Object.entries(this.usage.byType ?? {})
        .sort((a, b) => b[1] - a[1])
        .slice(0, 3)
        .map(([label, bytes]) => `${label} ${formatBytesShort(bytes)}`);
      const binLine = `Recycle bin: ${formatBytes(this.usage.trashBytes ?? 0)}`;
      this.usageHost.title = byType.length > 0 ? `${binLine}\n${byType.join(" · ")}` : binLine;
      this.usageHost.appendChild(h("div", { class: "fx-usage-line muted" }, binLine));
    }
  }

  private renderCrumbs(): void {
    clear(this.crumbs);
    if (this.section !== "files" || this.tag) {
      const look = this.lookOf(this.section === "trash" ? TRASH_PLACE : this.tag ? `${TAG_PLACE}${this.tag}` : QUICK_PLACE);
      this.crumbs.appendChild(this.placesButton(look.icon));
      this.crumbs.appendChild(h("span", { class: "fx-crumb is-current" }, this.tag ? `Tagged ${look.label}` : look.label));
      this.updateNavButtons();
      return;
    }
    const steps = this.crumbSteps();
    const root = rootOf(this.path, this.roots);
    const rootIcon =
      !root || root.kind === "home" ? "home" : root.kind === "server" ? "disk" : root.group ? "users" : "share";
    this.crumbs.appendChild(this.placesButton(rootIcon));
    steps.forEach((step, index) => {
      const isLast = index === steps.length - 1;
      const crumb = h(
        "button",
        {
          class: `fx-crumb${isLast ? " is-current" : ""}`,
          type: "button",
          dataset: { drop: step.path },
          title: step.path,
        },
        step.name,
      );
      if (isLast) crumb.setAttribute("aria-current", "page");
      crumb.addEventListener("click", () => {
        if (!isLast || this.query) void this.navigate(step.path);
        else this.editAddress();
      });
      this.crumbs.appendChild(crumb);
      const sep = h("button", {
        class: "fx-crumb-sep",
        type: "button",
        ariaLabel: `Folders in ${step.name}`,
        title: `Folders in ${step.name}`,
      });
      sep.appendChild(iconSvg("chevronRight", 12));
      sep.addEventListener("click", () => void this.showCrumbChildren(step.path, sep));
      this.crumbs.appendChild(sep);
    });
    if (this.query) {
      this.crumbs.appendChild(
        h(
          "span",
          { class: "fx-search-crumb" },
          this.searching() ? `Search results for “${this.query}”` : `Filtered by “${this.query}”`,
        ),
      );
    }
    this.updateNavButtons();
  }

  /**
   * The address bar's first button: every location, pin and the recycle bin.
   * Narrow windows hide the navigation pane, so this is the way there.
   */
  private placesButton(icon: string): HTMLButtonElement {
    const button = h("button", { class: "fx-crumb-icon", type: "button", ariaLabel: "Locations", title: "Locations" });
    button.setAttribute("aria-haspopup", "menu");
    button.appendChild(iconSvg(icon, 15));
    button.addEventListener("click", () => {
      const rect = button.getBoundingClientRect();
      const items: ContextMenuEntry[] = this.roots.map((root) => ({
        label: root.name,
        icon: root.kind === "home" ? "home" : root.kind === "server" ? "disk" : root.group ? "users" : "share",
        onClick: () => void this.navigate(root.path),
      }));
      if (this.pins.length > 0) items.push("separator");
      for (const pin of this.pins) {
        items.push({ label: placeName(pin, this.roots), icon: "pin", onClick: () => void this.navigate(pin) });
      }
      if (!this.pick) {
        items.unshift({ label: "Quick access", icon: "star", onClick: () => void this.showSection("quick") }, "separator");
        items.push("separator", { label: "Recycle bin", icon: "trash", onClick: () => void this.showSection("trash") });
      }
      contextMenu(rect.left, rect.bottom, items, { anchor: button, ariaLabel: "Locations" });
    });
    return button;
  }

  /** The address bar's steps from the location down to the current folder. */
  private crumbSteps(): Array<{ name: string; path: string }> {
    const listing = this.listing;
    if (listing && listing.path === this.path && Array.isArray(listing.breadcrumbs) && listing.breadcrumbs.length > 0) {
      return listing.breadcrumbs.map((crumb) => ({ name: crumb.name, path: crumb.path }));
    }
    const root = rootOf(this.path, this.roots);
    const rootPath = root?.path ?? "/";
    const steps = [{ name: root?.name ?? "Home", path: rootPath }];
    const rest = rootPath === "/" ? this.path.slice(1) : this.path.slice(rootPath.length + 1);
    let folder = rootPath;
    for (const part of rest.split("/").filter(Boolean)) {
      folder = joinPath(folder, part);
      steps.push({ name: part, path: folder });
    }
    return steps;
  }

  private updateNavButtons(): void {
    this.backButton.disabled = !this.history.canGoBack();
    this.forwardButton.disabled = !this.history.canGoForward();
    this.upButton.disabled = this.section !== "files" || this.tag !== null || this.path === "/";
  }

  private renderStatusLine(): void {
    clear(this.statusJob);
    if (this.activeJobId && this.jobUpdate) {
      const wrap = h(
        "div",
        { class: "fs-job" },
        this.jobBar.el,
        h("span", { class: "small" }, jobProgressLabel(this.jobUpdate)),
      );
      const cancel = h("button", { class: "btn btn-subtle btn-sm", type: "button" }, "Cancel");
      cancel.addEventListener("click", () => void this.cancelActiveJob());
      wrap.appendChild(cancel);
      this.jobBar.update(jobProgressFraction(this.jobUpdate));
      this.statusJob.appendChild(wrap);
    } else if (this.loading) {
      this.statusJob.append(h("span", { class: "spinner spinner-sm" }), h("span", {}, "Loading…"));
    }
    this.renderStatusCounts();
  }

  private renderStatusCounts(): void {
    if (this.section === "trash") {
      this.statusCount.textContent = itemCount(this.trashTotal);
      const count = this.trashSelection.size;
      this.statusSelection.textContent = count > 0 ? `${itemCount(count)} selected` : "";
      this.statusClipboard.textContent = "";
      this.pager.el.classList.toggle("hidden", this.trashTotal <= this.perPage && this.trashPage <= 1);
      return;
    }
    if (this.section === "quick") {
      for (const el of [this.statusCount, this.statusSelection, this.statusClipboard]) el.textContent = "";
      this.pager.el.classList.add("hidden");
      return;
    }
    const truncated = this.search?.truncated ? " (search stopped early)" : "";
    this.statusCount.textContent =
      this.loading && this.items.length === 0 ? "" : `${itemCount(this.total)}${truncated}`;
    const selected = this.selectedEntries();
    if (selected.length > 0) {
      const hasFiles = selected.some((entry) => entry.kind === "file");
      this.statusSelection.textContent = `${itemCount(selected.length)} selected${
        hasFiles ? `  ${formatBytes(totalFileBytes(selected))}` : ""
      }`;
    } else {
      this.statusSelection.textContent = "";
    }
    const clip = getClipboard();
    this.statusClipboard.textContent = clip
      ? `${itemCount(clip.paths.length)} ${clip.mode === "cut" ? "cut" : "copied"} from ${placeName(clip.from, this.roots)}`
      : "";
    this.pager.el.classList.toggle("hidden", this.total <= this.perPage && this.page <= 1);
  }

  /** Show how a job is doing; null when it ended. With several, the newest shows. */
  private setJob(update: JobUpdate | null, jobId: string): void {
    if (update) this.jobs.set(jobId, update);
    else this.jobs.delete(jobId);
    const newest = [...this.jobs].at(-1);
    this.activeJobId = newest?.[0] ?? null;
    this.jobUpdate = newest?.[1] ?? null;
    this.renderStatusLine();
  }

  private renderPanel(): void {
    if (this.renaming) {
      // Keep an inline rename open; the panel refreshes when it ends.
      this.syncDeferred = true;
      return;
    }
    // Re-rendering the same view (roots refresh, access re-check, background
    // sync) must not jump back to the top: keep the scroll offset.
    const viewKey = `${this.section}|${this.tag ?? ""}|${this.path}|${this.view}|${this.sortKey}|${this.order}|${this.page}|${this.query}`;
    const same = viewKey === this.renderedViewKey;
    const scroller = this.panel.querySelector<HTMLElement>(".fx-column.is-here, .fx-strip") ?? this.panel;
    const keepScroll = same ? { top: scroller.scrollTop, left: scroller.scrollLeft } : null;
    this.renderedViewKey = viewKey;
    this.renderPanelContent();
    if (keepScroll) {
      const again = this.panel.querySelector<HTMLElement>(".fx-column.is-here, .fx-strip") ?? this.panel;
      again.scrollTop = keepScroll.top;
      again.scrollLeft = keepScroll.left;
    }
  }

  private renderPanelContent(): void {
    if (this.accessBlocked && this.section === "files" && !this.loading) {
      this.renderAccessLost(this.accessMessage);
      return;
    }
    this.leaveStage();
    clear(this.panel);
    this.itemEls.clear();
    this.trashRows.clear();
    this.selectAllBox = null;
    this.panel.dataset.view = this.section === "files" ? this.view : this.section;
    if (this.section !== "files") {
      delete this.panel.dataset.drop;
      if (this.section === "trash") this.renderTrashPanel();
      else this.renderQuickPage();
      return;
    }
    if (this.tag) delete this.panel.dataset.drop;
    else this.panel.dataset.drop = this.path;
    if (this.loading && this.items.length === 0 && !this.loadError) {
      this.panel.appendChild(h("div", { class: "spinner-wrap" }, h("span", { class: "spinner" }), "Loading files…"));
      return;
    }
    if (this.loadError) {
      renderLoadFailure(this.panel, this.loadError, {
        title: this.searching() ? "Could not search this folder" : "Could not load this folder",
        retry: () => void this.loadListing(),
      });
      return;
    }
    const items = this.entries();
    if (this.view === "columns" && !this.search) {
      const single = this.selection.size === 1 ? (this.selectedEntries()[0] ?? null) : null;
      this.panel.appendChild(this.columns.render(this.path, this.listOf(items), single));
      const view = this.panel.lastElementChild;
      if (view) view.scrollLeft = view.scrollWidth;
      return;
    }
    if (items.length === 0) {
      this.renderEmpty();
      return;
    }
    if (this.view === "details") this.renderDetails(items);
    else if (this.view === "gallery") this.renderGallery(items);
    else if (this.view === "list" || this.view === "columns") this.panel.appendChild(this.listOf(items));
    else this.panel.appendChild(this.tilesOf(items, this.view === "large"));
  }

  private renderQuickPage(): void {
    if (this.loading) {
      this.panel.appendChild(h("div", { class: "spinner-wrap" }, h("span", { class: "spinner" }), "Loading…"));
      return;
    }
    this.panel.appendChild(
      quickPage(
        {
          icon: (file, size) => this.entryIcon(file, size),
          openFolder: (path, inTab) => void (inTab ? this.addTab(path, false) : this.navigate(path)),
          openFile: (file) => this.openEntry(file),
          folderMenu: (path, event) => {
            const pinned = this.pins.includes(path);
            contextMenu(event.clientX, event.clientY, [
              { label: "Open", icon: "folder", onClick: () => void this.navigate(path) },
              ...this.newTabItems(path),
              { label: pinned ? "Unpin from Quick access" : "Pin to Quick access", icon: pinned ? "unpin" : "pin", onClick: () => this.togglePin(path) },
            ]);
          },
          fileMenu: (file, event) => {
            const folder = parentPath(file.path);
            contextMenu(event.clientX, event.clientY, [
              { label: "Open", icon: "eye", onClick: () => this.openEntry(file) },
              { label: "Open file location", icon: "folder", onClick: () => void this.selectIn(folder, file) },
              "separator",
              { label: "Remove from this list", icon: "close", onClick: () => void this.forgetRecents(file.path) },
            ]);
          },
          clearRecents: () => void this.forgetRecents(),
        },
        this.roots,
        this.pins,
        this.recents,
      ),
    );
  }

  private async forgetRecents(path?: string): Promise<void> {
    try {
      await this.marks.forgetRecents(path);
      await this.loadRecents();
    } catch (error) {
      this.ctx.toast.error(apiErrorMessage(error));
    }
  }

  private newTabItems(path: string): ContextMenuEntry[] {
    return [
      { label: "Open in new tab", icon: "plus", onClick: () => void this.addTab(path) },
      { label: "Open in new window", icon: "new-window", onClick: () => this.newWindow(path) },
    ];
  }

  private renderEmpty(): void {
    if (this.pick && !this.query) {
      const [title, detail] =
        this.pick.kind === "folder"
          ? ["No folders in here", "You can choose this folder itself."]
          : this.pick.kind === "save"
            ? ["Nothing in here yet", "The file is saved in this folder."]
            : ["No files to choose here", "Open another folder, or show all files."];
      this.panel.appendChild(
        h("div", { class: "fx-empty" }, iconSvg("folder", 28), h("div", { class: "empty-title" }, title), h("div", { class: "empty-detail" }, detail)),
      );
      return;
    }
    if (this.query) {
      this.panel.appendChild(
        h(
          "div",
          { class: "fx-empty" },
          iconSvg("search", 28),
          h("div", { class: "empty-title" }, "No items match your search."),
          h(
            "div",
            { class: "empty-detail" },
            this.searching()
              ? `Nothing in ${placeName(this.path, this.roots)} or its subfolders is called “${this.query}”.`
              : `Nothing in this folder matches “${this.query}”.`,
          ),
        ),
      );
      return;
    }
    if (this.tag) {
      this.panel.appendChild(
        h(
          "div",
          { class: "fx-empty" },
          iconSvg("tag", 28),
          h("div", { class: "empty-title" }, `Nothing is tagged ${tagLabel(this.tag)}.`),
          h("div", { class: "empty-detail" }, "Right-click a file or folder and pick a color."),
        ),
      );
      return;
    }
    const readOnly = this.readOnlyHere();
    const actions = h("div", { class: "row" });
    if (!readOnly) {
      actions.append(
        toolButton("Upload files", "upload", () => this.fileInput.click(), "primary"),
        toolButton("New folder", "folder", () => void this.createFolderHere(), "ghost"),
      );
    }
    this.panel.appendChild(
      h(
        "div",
        { class: "fx-empty" },
        fileTypeIcon("folder", 56),
        h("div", { class: "empty-title" }, "This folder is empty."),
        readOnly ? null : h("div", { class: "empty-detail" }, "Drop files here, or use New and Upload."),
        actions,
      ),
    );
  }

  /** The items on this page, sorted like Explorer (folders first). */
  private entries(): FileEntry[] {
    return sortExplorer(this.items, this.sortKey, this.order);
  }

  private entryByPath(path: string): FileEntry | undefined {
    return this.items.find((entry) => entry.path === path);
  }

  private entryAt(target: EventTarget | null): FileEntry | undefined {
    if (!(target instanceof Element)) return undefined;
    const el = target.closest<HTMLElement>(".fx-item");
    const path = el?.dataset.path;
    return path ? this.entryByPath(path) : undefined;
  }

  private selectedEntries(): FileEntry[] {
    return this.entries().filter((entry) => this.selection.has(entry.path));
  }

  private focusedEntry(): FileEntry | undefined {
    return this.focusPath ? this.entryByPath(this.focusPath) : undefined;
  }

  private itemData(entry: FileEntry): Record<string, string> {
    return entry.kind === "dir" ? { path: entry.path, drop: entry.path } : { path: entry.path };
  }

  private renderDetails(items: FileEntry[]): void {
    const head = h("tr", {});
    if (this.showChecks) {
      const box = h("input", { type: "checkbox", ariaLabel: "Select all items on this page" });
      box.addEventListener("change", () => {
        if (box.checked) this.selectAll();
        else this.clearSelection();
      });
      this.selectAllBox = box;
      head.appendChild(h("th", { class: "fx-col-check" }, box));
    }
    head.appendChild(this.sortHeader("name", "fx-col-name"));
    if (this.search) head.appendChild(h("th", { class: "fx-col-location" }, "Folder"));
    head.appendChild(this.sortHeader("modified", "fx-col-date"));
    head.appendChild(this.sortHeader("type", "fx-col-type"));
    head.appendChild(this.sortHeader("size", "fx-col-size num"));
    const body = h("tbody");
    for (const entry of items) {
      const row = h("tr", { class: "fx-item", tabIndex: -1, dataset: this.itemData(entry) });
      if (this.showChecks) row.appendChild(h("td", { class: "fx-col-check" }, this.itemCheckbox(entry)));
      row.appendChild(h("td", { class: "fx-col-name" }, this.nameCell(entry, 16)));
      if (this.search) {
        const folder = parentPath(entry.path);
        row.appendChild(h("td", { class: "fx-col-location", title: folder }, folder));
      }
      row.appendChild(
        h("td", { class: "fx-col-date", title: relativeTime(entry.modifiedAt) }, formatDateTime(entry.modifiedAt)),
      );
      row.appendChild(h("td", { class: "fx-col-type" }, typeLabel(entry)));
      row.appendChild(
        h("td", { class: "fx-col-size num" }, entry.kind === "dir" ? "" : formatBytesShort(entry.size)),
      );
      this.registerItem(entry, row);
      body.appendChild(row);
    }
    this.panel.appendChild(h("table", { class: "fx-details", ariaLabel: "Files" }, h("thead", {}, head), body));
  }

  private listOf(items: FileEntry[]): HTMLElement {
    const list = h("div", { class: "fx-listview", role: "listbox", ariaLabel: "Files" });
    list.setAttribute("aria-multiselectable", "true");
    for (const entry of items) {
      const item = h("div", {
        class: "fx-item fx-list-item",
        role: "option",
        tabIndex: -1,
        dataset: this.itemData(entry),
      });
      if (this.showChecks) item.appendChild(this.itemCheckbox(entry));
      item.appendChild(this.nameCell(entry, 16));
      if (this.view === "columns" && entry.kind === "dir") item.appendChild(iconSvg("chevronRight", 11));
      this.registerItem(entry, item);
      list.appendChild(item);
    }
    if (this.view === "columns" && !this.search) {
      const more = this.total - items.length;
      if (items.length === 0) list.appendChild(h("div", { class: "fx-column-note" }, "This folder is empty."));
      else if (more > 0) list.appendChild(h("div", { class: "fx-column-note" }, `and ${more.toLocaleString()} more on the next pages`));
    }
    return list;
  }

  /** The gallery: the selected item large, all of them in a strip under it. */
  private renderGallery(items: FileEntry[]): void {
    if (this.selection.size === 0) {
      const first = (this.focusPath ? this.entryByPath(this.focusPath) : undefined) ?? items[0];
      if (first) {
        this.selectSingle(first);
        this.focusPath = first.path;
      }
    }
    const strip = this.tilesOf(items, false);
    strip.classList.add("fx-strip");
    this.panel.appendChild(h("div", { class: "fx-gallery" }, h("div", { class: "fx-stage" }), h("div", { class: "fx-stage-name" }), strip));
    this.showOnStage(0);
  }

  /** Put the item in focus on the gallery's stage, `wait` ms from now (keys held down pass many). */
  private showOnStage(wait: number): void {
    const host = this.panel.querySelector<HTMLElement>(".fx-stage");
    const entry = this.focusedEntry() ?? this.selectedEntries()[0];
    if (!host || !entry) return;
    if (this.stage?.path === entry.path && this.stage.el.isConnected) return;
    if (this.stage) window.clearTimeout(this.stage.timer);
    const show = (): void => {
      this.leaveStage();
      if (this.disposed || !host.isConnected) return;
      const { el, leave } = previewStage(this.ctx, this.lc, entry);
      host.replaceChildren(el);
      const name = this.panel.querySelector(".fx-stage-name");
      const facts = entry.kind === "dir" ? typeLabel(entry) : `${typeLabel(entry)} · ${formatBytes(entry.size)}`;
      name?.replaceChildren(h("strong", {}, entry.name), h("span", {}, `${facts} · ${formatDateTime(entry.modifiedAt)}`));
      this.stage = { el, path: entry.path, leave, timer: 0 };
    };
    if (wait === 0) show();
    else if (this.stage) this.stage.timer = window.setTimeout(show, wait);
    else show();
  }

  private leaveStage(): void {
    if (!this.stage) return;
    window.clearTimeout(this.stage.timer);
    this.stage.leave();
    this.stage = null;
  }

  private tilesOf(items: FileEntry[], large: boolean): HTMLElement {
    const grid = h("div", {
      class: `fx-tiles ${large ? "is-large" : "is-medium"}`,
      role: "listbox",
      ariaLabel: "Files",
    });
    grid.setAttribute("aria-multiselectable", "true");
    for (const entry of items) {
      const thumb = h("div", { class: "fx-thumb" });
      const category = fileCategory(entry);
      const size = large ? 84 : 48;
      if (category === "image" && entry.size <= THUMB_MAX_BYTES && entry.readable !== false && !entry.server?.special) {
        const img = h("img", { class: "fx-thumb-img" });
        img.alt = "";
        img.loading = "lazy";
        img.decoding = "async";
        img.draggable = false;
        img.addEventListener("error", () => img.replaceWith(fileTypeIcon(category, size)), { once: true });
        img.src = this.ctx.api.previewUrl(entry.path);
        thumb.appendChild(img);
      } else {
        thumb.appendChild(this.entryIcon(entry, size));
      }
      if (this.pins.includes(entry.path)) {
        thumb.appendChild(h("span", { class: "fx-tile-badge", title: "Pinned to Quick access" }, iconSvg("pin", 11)));
      }
      const shared = this.sharedTitle(entry.path);
      if (shared) thumb.appendChild(h("span", { class: "fx-tile-badge is-link", title: shared }, iconSvg("link", 12)));
      const tile = h(
        "div",
        {
          class: "fx-item fx-tile",
          role: "option",
          tabIndex: -1,
          title: tileTitle(entry),
          dataset: this.itemData(entry),
        },
        this.showChecks ? this.itemCheckbox(entry) : null,
        thumb,
        h("div", { class: "fx-label" }, ...this.marks.of(entry.path).map(tagDot), entry.name),
      );
      if (large) {
        tile.appendChild(
          h(
            "div",
            { class: "fx-kind" },
            entry.kind === "dir" ? typeLabel(entry) : `${typeLabel(entry)} · ${formatBytesShort(entry.size)}`,
          ),
        );
      }
      this.registerItem(entry, tile);
      grid.appendChild(tile);
    }
    return grid;
  }

  private nameCell(entry: FileEntry, iconSize: number): HTMLElement {
    const name = h(
      "span",
      { class: "fx-name", title: entry.name },
      h("span", { class: "fx-icon" }, this.entryIcon(entry, iconSize)),
      h("span", { class: "fx-label" }, entry.name),
    );
    const extras = h("span", { class: "fx-extras" });
    extras.append(...this.marks.of(entry.path).map(tagDot));
    if (entry.server) {
      appendServerDetails(extras, entry);
      if (extras.title) name.title = extras.title;
    } else {
      if (!entry.readable) extras.appendChild(h("span", { class: "badge warn fx-badge" }, "no read"));
      if (!entry.writable) extras.appendChild(h("span", { class: "badge fx-badge" }, "read-only"));
    }
    const shared = this.sharedTitle(entry.path);
    if (shared) extras.appendChild(h("span", { class: "fx-link-mark", title: shared }, iconSvg("link", 12)));
    if (this.pins.includes(entry.path)) {
      extras.appendChild(h("span", { class: "fx-pin-mark", title: "Pinned to Quick access" }, iconSvg("pin", 11)));
    }
    if (extras.childNodes.length > 0) name.appendChild(extras);
    return name;
  }

  private itemCheckbox(entry: FileEntry): HTMLElement {
    const box = h("input", { type: "checkbox", ariaLabel: `Select ${entry.name}`, tabIndex: -1 });
    box.checked = this.selection.has(entry.path);
    return h("span", { class: "fx-check" }, box);
  }

  private registerItem(entry: FileEntry, el: HTMLElement): void {
    el.draggable = true;
    el.setAttribute("aria-label", entry.name);
    this.itemEls.set(entry.path, el);
  }

  private sortHeader(key: ExplorerSortKey, className: string): HTMLTableCellElement {
    const active = this.sortKey === key;
    const btn = h("button", { class: `fx-sort${active ? " is-active" : ""}`, type: "button" }, SORT_LABELS[key]);
    if (active) {
      const arrow = h("span", { class: "fx-sort-arrow" });
      arrow.appendChild(iconSvg(this.order === "asc" ? "chevronUp" : "chevronDown", 11));
      btn.appendChild(arrow);
    }
    btn.addEventListener("click", () => this.changeSort(key));
    const th = h("th", { class: className });
    th.setAttribute("aria-sort", active ? (this.order === "asc" ? "ascending" : "descending") : "none");
    th.appendChild(btn);
    return th;
  }

  private renderTrashPanel(): void {
    if (this.loading && this.trashItems.length === 0) {
      this.panel.appendChild(
        h("div", { class: "spinner-wrap" }, h("span", { class: "spinner" }), "Loading recycle bin…"),
      );
      return;
    }
    if (this.loadError) {
      renderLoadFailure(this.panel, this.loadError, {
        title: "Could not load the recycle bin",
        retry: () => void this.loadTrash(),
      });
      return;
    }
    if (this.trashItems.length === 0) {
      this.panel.appendChild(
        h(
          "div",
          { class: "fx-empty" },
          iconSvg("trash", 30),
          h("div", { class: "empty-title" }, "Recycle bin is empty"),
          h("div", { class: "empty-detail" }, "Deleted files are kept here until you restore or permanently remove them."),
        ),
      );
      return;
    }
    const head = h(
      "tr",
      {},
      h("th", { class: "fx-col-check" }),
      h("th", { class: "fx-col-name" }, "Original location"),
      h("th", { class: "fx-col-type" }, "Type"),
      h("th", { class: "fx-col-size num" }, "Size"),
      h("th", { class: "fx-col-date" }, "Date deleted"),
      h("th", { class: "fs-actions-col" }, ""),
    );
    const body = h("tbody");
    for (const item of this.trashItems) {
      const checkbox = h("input", { type: "checkbox", ariaLabel: `Select ${item.originalPath}` });
      checkbox.checked = this.trashSelection.has(item.id);
      checkbox.addEventListener("change", () => {
        if (checkbox.checked) this.trashSelection.add(item.id);
        else this.trashSelection.delete(item.id);
        this.selected();
      });
      const restore = h("button", { class: "btn btn-subtle btn-sm", type: "button" }, "Restore");
      restore.addEventListener("click", () => void this.restoreIds([item.id]));
      const purge = h("button", { class: "btn btn-danger btn-sm", type: "button" }, "Delete");
      purge.addEventListener("click", () => void this.purgeIds([item.id]));
      const entryLike = {
        kind: item.kind === "dir" ? ("dir" as const) : ("file" as const),
        name: baseName(item.originalPath),
      };
      const row = h(
        "tr",
        {},
        h("td", { class: "fx-col-check" }, checkbox),
        h(
          "td",
          { class: "fx-col-name", title: item.originalPath },
          h(
            "span",
            { class: "fx-name" },
            h("span", { class: "fx-icon" }, fileTypeIcon(fileCategory(entryLike), 16)),
            h("span", { class: "fx-label" }, item.originalPath),
          ),
        ),
        h("td", { class: "fx-col-type" }, typeLabel(entryLike)),
        h("td", { class: "fx-col-size num" }, formatBytesShort(item.sizeBytes)),
        h("td", { class: "fx-col-date", title: relativeTime(item.deletedAt) }, formatDateTime(item.deletedAt)),
        h("td", { class: "fs-actions-col" }, h("div", { class: "row" }, restore, purge)),
      );
      row.addEventListener("click", (event) => {
        if (event.target instanceof Element && event.target.closest("button, input")) return;
        const additive = event.ctrlKey || event.metaKey;
        const had = this.trashSelection.has(item.id);
        if (!additive) this.trashSelection.clear();
        if (had && additive) this.trashSelection.delete(item.id);
        else this.trashSelection.add(item.id);
        for (const [id, el] of this.trashRows) {
          const box = el.querySelector<HTMLInputElement>("input[type=checkbox]");
          if (box) box.checked = this.trashSelection.has(id);
        }
        this.updateTrashSelectionUi();
      });
      this.trashRows.set(item.id, row);
      body.appendChild(row);
    }
    this.panel.appendChild(h("table", { class: "fx-details fx-trash-table" }, h("thead", {}, head), body));
  }

  private updateTrashSelectionUi(): void {
    for (const [id, row] of this.trashRows) row.classList.toggle("is-selected", this.trashSelection.has(id));
    const count = this.trashSelection.size;
    this.restoreButton.disabled = count === 0;
    this.purgeButton.disabled = count === 0;
    this.emptyBinButton.disabled = this.trashTotal === 0 && this.trashItems.length === 0;
    this.renderStatusCounts();
  }

  private updateSelectionUi(): void {
    if (this.section === "trash") {
      this.renderDetailPane();
      this.updateTrashSelectionUi();
      this.updateNavButtons();
      return;
    }
    if (this.pick && !this.pick.multiple && this.selection.size > 1) {
      const kept = this.focusPath && this.selection.has(this.focusPath) ? this.focusPath : [...this.selection][0];
      this.selection = new Set(kept ? [kept] : []);
    }
    if (this.selection.size > 0 && !this.pick) prepareDrag(this.selectedEntries(), this.path);
    const clip = getClipboard();
    const cut = clip?.mode === "cut" ? new Set(clip.paths) : null;
    for (const [path, el] of this.itemEls) {
      const selected = this.selection.has(path);
      el.classList.toggle("is-selected", selected);
      el.classList.toggle("is-focus", path === this.focusPath);
      el.classList.toggle("is-cut", cut?.has(path) ?? false);
      el.setAttribute("aria-selected", String(selected));
      el.tabIndex = path === this.focusPath || (!this.focusPath && selected) ? 0 : -1;
      const box = el.querySelector<HTMLInputElement>(".fx-check input");
      if (box) box.checked = selected;
    }
    if (this.selectAllBox) {
      const all = this.items.length > 0 && this.items.every((entry) => this.selection.has(entry.path));
      this.selectAllBox.checked = all;
      this.selectAllBox.indeterminate = !all && this.items.some((entry) => this.selection.has(entry.path));
    }
    if (this.view === "gallery") this.showOnStage(90);
    if (this.view === "columns") this.updatePeek();
    this.updateCommandState();
    this.renderStatusCounts();
    this.renderDetailPane();
    this.updateNavButtons();
    this.pick?.changed();
  }

  /** The column view's last column follows the selection. */
  private updatePeek(): void {
    const peek = this.panel.querySelector<HTMLElement>(".fx-column-peek");
    if (!peek) return;
    const selected = this.selection.size === 1 ? (this.selectedEntries()[0] ?? null) : null;
    const wanted = selected?.kind === "dir" ? selected.path : "";
    if ((peek.dataset.drop ?? "") === wanted) return;
    const next = this.columns.peek(selected);
    peek.replaceWith(next);
    if (wanted) next.scrollIntoView({ block: "nearest", inline: "end" });
  }

  private updateCommandState(): void {
    const selected = this.section === "files" ? this.selectedEntries() : [];
    const count = selected.length;
    const blocked = this.accessBlocked || this.section !== "files";
    const readOnly = this.readOnlyHere();
    const single = count === 1 ? selected[0] : undefined;
    this.sortButton.disabled = this.section === "quick";
    this.viewButton.disabled = this.section === "quick";
    this.newButton.disabled = blocked || readOnly;
    this.uploadButton.disabled = blocked || readOnly;
    this.cutButton.disabled = count === 0 || blocked;
    this.copyButton.disabled = count === 0 || blocked;
    this.pasteButton.disabled = !getClipboard() || blocked || readOnly;
    this.renameButton.disabled = count !== 1 || blocked;
    this.deleteButton.disabled = count === 0 || blocked;
    this.shareButton.disabled = !single || this.inServer(single.path) || blocked;
  }

  /** The folder shown is in a shared folder you may only read. */
  private readOnlyHere(): boolean {
    // A tag's items come from many folders: new ones have no place there.
    if (this.tag || this.section !== "files") return true;
    const root = rootOf(this.path, this.roots);
    return root?.kind === "share" && root.perms === "read";
  }

  // ---------------------------------------------------------- details pane

  private renderDetailPane(): void {
    if (!this.paneOpen) return;
    const selected = this.section === "files" ? this.selectedEntries() : [];
    const single = selected.length === 1 ? selected[0] : undefined;
    const key =
      this.section === "trash"
        ? `trash|${this.trashTotal}`
        : this.section === "quick"
          ? "quick"
          : single
          ? `one|${single.path}|${single.modifiedAt}|${single.size}`
          : selected.length > 1
            ? `many|${selected.map((entry) => entry.path).join("\n")}`
            : `folder|${this.path}|${this.total}|${this.query}|${this.loading}|${this.roots.length}`;
    if (key === this.detailKey && this.detailPane.childNodes.length > 0) return;
    this.detailKey = key;
    this.detailRequest?.abort();
    this.detailRequest = null;
    clear(this.detailPane);

    if (this.section === "trash") {
      this.detailPane.append(
        h("div", { class: "fx-preview fx-preview-icon" }, iconSvg("trash", 56)),
        h("div", { class: "fx-detail-name" }, "Recycle bin"),
        h(
          "div",
          { class: "fx-detail-hint" },
          `${itemCount(this.trashTotal)}. Deleted items wait here until you restore them or delete them for good.`,
        ),
      );
      return;
    }
    if (this.section === "quick") {
      this.detailPane.append(
        h("div", { class: "fx-preview fx-preview-icon" }, iconSvg("star", 56)),
        h("div", { class: "fx-detail-name" }, "Quick access"),
        h("div", { class: "fx-detail-hint" }, "Your folders, the ones you pinned, and the files you opened last."),
      );
      return;
    }
    if (selected.length === 0) {
      this.renderFolderDetails();
      return;
    }
    if (!single) {
      this.renderManyDetails(selected);
      return;
    }
    this.renderEntryDetails(single);
  }

  private renderFolderDetails(): void {
    const kv = h("dl", { class: "kv fx-detail-kv" });
    kv.append(h("dt", {}, "Items"), h("dd", {}, this.loading ? "…" : itemCount(this.total)));
    if (this.tag) {
      this.detailPane.append(
        h("div", { class: "fx-preview fx-preview-icon" }, iconSvg("tag", 56)),
        h("div", { class: "fx-detail-name" }, `Tagged ${tagLabel(this.tag)}`),
        kv,
        h("div", { class: "fx-detail-hint" }, "Tags are yours alone, also in shared folders."),
      );
      return;
    }
    const name = placeName(this.path, this.roots);
    const root = rootOf(this.path, this.roots);
    if (root) kv.append(h("dt", {}, "Location"), h("dd", {}, root.name));
    if (root?.perms) {
      kv.append(h("dt", {}, "Access"), h("dd", {}, root.perms === "read" ? "Read only" : root.perms));
    }
    this.detailPane.append(
      h("div", { class: "fx-preview fx-preview-icon" }, fileTypeIcon("folder", 72)),
      h("div", { class: "fx-detail-name" }, this.query ? `Search in ${name}` : name),
      h("div", { class: "fx-detail-path" }, this.path),
      kv,
      h("div", { class: "fx-detail-hint" }, "Select an item to see its details and a preview."),
    );
  }

  private renderManyDetails(selected: FileEntry[]): void {
    const kv = h("dl", { class: "kv fx-detail-kv" });
    const folders = selected.filter((entry) => entry.kind === "dir").length;
    kv.append(h("dt", {}, "Files"), h("dd", {}, String(selected.length - folders)));
    kv.append(h("dt", {}, "Folders"), h("dd", {}, String(folders)));
    kv.append(h("dt", {}, "Size of files"), h("dd", {}, formatBytes(totalFileBytes(selected))));
    const actions = h("div", { class: "fx-detail-actions" });
    if (this.canDownload()) {
      actions.appendChild(toolButton("Download as zip", "download", () => void this.downloadSelected(), "ghost"));
    }
    actions.appendChild(toolButton("Properties", "properties", () => this.showProperties(), "ghost"));
    actions.appendChild(toolButton("Delete", "trash", () => void this.deleteSelected(), "danger"));
    this.detailPane.append(
      h("div", { class: "fx-preview fx-preview-icon" }, fileTypeIcon("file", 64)),
      h("div", { class: "fx-detail-name" }, `${itemCount(selected.length)} selected`),
      kv,
      actions,
    );
  }

  private renderEntryDetails(entry: FileEntry): void {
    const preview = h("div", { class: "fx-preview" });
    const category = fileCategory(entry);
    if (category === "image" && entry.size <= THUMB_MAX_BYTES && entry.readable !== false && !entry.server?.special) {
      const img = h("img", { class: "fx-preview-img" });
      img.alt = "";
      img.decoding = "async";
      img.addEventListener(
        "error",
        () => {
          preview.classList.add("fx-preview-icon");
          img.replaceWith(fileTypeIcon(category, 72));
        },
        { once: true },
      );
      img.src = this.ctx.api.previewUrl(entry.path);
      preview.appendChild(img);
    } else {
      preview.classList.add("fx-preview-icon");
      preview.appendChild(fileTypeIcon(category, 72));
      if (
        entry.kind === "file" &&
        (category === "text" || category === "code") &&
        entry.readable !== false &&
        !entry.server?.special
      ) {
        void this.loadTextPeek(entry, preview);
      }
    }

    const rows: Array<[string, string]> = [
      ["Type", typeLabel(entry)],
      ["Size", entry.kind === "dir" ? "—" : formatBytes(entry.size)],
      ["Date modified", formatDateTime(entry.modifiedAt)],
      ["Location", rootOf(entry.path, this.roots)?.name ?? "Home"],
    ];
    if (entry.server) {
      const meta = entry.server;
      rows.push(["Owner", `${meta.owner} · group ${meta.group}`], ["Mode", meta.mode]);
      if (meta.link) rows.push(["Link to", meta.link]);
    } else {
      rows.push(["Access", `${entry.readable ? "Read" : "No read"} · ${entry.writable ? "write" : "read-only"}`]);
    }
    const links = this.shared.get(entry.path) ?? 0;
    if (links > 0) rows.push(["Shared", links === 1 ? "1 link" : `${links} links`]);
    const kv = h("dl", { class: "kv fx-detail-kv" });
    for (const [label, value] of rows) kv.append(h("dt", {}, label), h("dd", {}, value));

    const actions = h("div", { class: "fx-detail-actions" });
    const server = this.inServer(entry.path);
    if (entry.kind === "dir") {
      actions.appendChild(toolButton("Open", "folder", () => void this.navigate(entry.path), "primary"));
      if (!server) {
        actions.appendChild(
          toolButton("Download as zip", "download", () => void this.downloadArchive([entry.path]), "ghost"),
        );
      }
    } else {
      const hasPreview = Boolean(previewKind(entry));
      const apps = this.ctx.desktop.apps();
      const main = isShortcutEntry(entry) ? undefined : mainOpener(apps, entry);
      const others = openersFor(apps, entry).filter((app) => app !== main);
      if (main) {
        actions.appendChild(openInButton(main, () => this.ctx.openApp(main.id, { path: entry.path }), "primary"));
      }
      if (hasPreview) {
        actions.appendChild(
          toolButton("Preview", "eye", () => this.preview(entry), main ? "ghost" : "primary"),
        );
      }
      others.forEach((app, index) => {
        const style = index === 0 && !main && !hasPreview ? "primary" : "ghost";
        actions.appendChild(openInButton(app, () => this.ctx.openApp(app.id, { path: entry.path }), style));
      });
      actions.appendChild(toolButton("Download", "download", () => void this.downloadFile(entry.path), "ghost"));
      if (!server && isExtractable(entry.name)) {
        actions.appendChild(toolButton("Unzip here", "archive", () => void this.extractArchive(entry.path), "ghost"));
      }
    }
    if (!server) {
      actions.appendChild(
        toolButton(
          "Share link",
          "link",
          () => openShareDialog(this.ctx, entry.path, entry.name, entry.kind === "dir" ? "dir" : "file"),
          "ghost",
        ),
      );
    }
    actions.appendChild(toolButton("Properties", "properties", () => this.showProperties(), "ghost"));

    this.detailPane.append(
      preview,
      h("div", { class: "fx-detail-name", title: entry.name }, entry.name),
      h("div", { class: "fx-detail-path", title: entry.path }, entry.path),
      kv,
      actions,
    );
  }

  /** The first few KB of a text file, for the details pane. */
  private async loadTextPeek(entry: FileEntry, host: HTMLElement): Promise<void> {
    const request = this.lc.trackController(new AbortController());
    this.detailRequest = request;
    try {
      const payload = await this.ctx.api.get<TextPayload>(
        "/api/files/text",
        { path: entry.path, maxBytes: TEXT_PEEK_BYTES },
        { signal: request.signal },
      );
      if (request.signal.aborted || this.disposed || !host.isConnected) return;
      const text = typeof payload?.content === "string" ? payload.content : "";
      if (!text.trim()) return;
      clear(host);
      host.classList.remove("fx-preview-icon");
      host.appendChild(h("pre", { class: "fx-preview-text" }, text.slice(0, TEXT_PEEK_BYTES)));
    } catch {
      /* the icon stays */
    } finally {
      this.lc.releaseController(request);
      if (this.detailRequest === request) this.detailRequest = null;
    }
  }

  private togglePane(): void {
    this.paneOpen = !this.paneOpen;
    writePref(PANE_KEY, this.paneOpen ? "1" : "0");
    this.told.pane?.();
    this.detailKey = "";
    clear(this.detailPane);
    this.applyLayoutState();
    this.renderDetailPane();
  }

  // ------------------------------------------------------------- selection

  private selectEntry(entry: FileEntry, event: MouseEvent): void {
    if (event.shiftKey && this.anchorPath) {
      if (!(event.ctrlKey || event.metaKey)) this.selection = new Set();
      this.rangeSelect(entry);
    } else if (event.ctrlKey || event.metaKey) {
      if (this.selection.has(entry.path)) this.selection.delete(entry.path);
      else this.selection.add(entry.path);
      this.anchorPath = entry.path;
    } else {
      this.selectSingle(entry);
    }
    this.focusPath = entry.path;
    this.selected();
  }

  private selectSingle(entry: FileEntry): void {
    this.selection = new Set([entry.path]);
    this.anchorPath = entry.path;
  }

  private rangeSelect(entry: FileEntry): void {
    const items = this.entries();
    const anchorIndex = this.anchorPath ? items.findIndex((candidate) => candidate.path === this.anchorPath) : -1;
    const index = items.findIndex((candidate) => candidate.path === entry.path);
    if (index < 0) return;
    if (anchorIndex < 0) {
      this.selectSingle(entry);
      return;
    }
    const start = Math.min(anchorIndex, index);
    const end = Math.max(anchorIndex, index);
    for (let i = start; i <= end; i += 1) {
      const item = items[i];
      if (item) this.selection.add(item.path);
    }
  }

  private selectAll(): void {
    if (this.pick && !this.pick.multiple) return;
    for (const entry of this.items) this.selection.add(entry.path);
    this.selected();
  }

  private invertSelection(): void {
    const next = new Set<string>();
    for (const entry of this.items) if (!this.selection.has(entry.path)) next.add(entry.path);
    this.selection = next;
    this.selected();
  }

  private clearSelection(): void {
    this.selection.clear();
    this.anchorPath = null;
    this.selected();
  }

  private canDownload(): boolean {
    const entries = this.selectedEntries();
    if (entries.length === 0) return false;
    if (entries.length === 1 && entries[0]?.kind === "file") return true;
    // Zips are for your own and shared folders, not Server folders.
    return entries.every((entry) => !this.inServer(entry.path));
  }

  /** Drag a rectangle over empty space to select what it touches. */
  private startMarquee(event: PointerEvent): void {
    // These scroll sideways inside: a box to select with has its place elsewhere.
    if (this.view === "columns" || this.view === "gallery") {
      if (this.selection.size > 0 && this.view === "columns") this.clearSelection();
      return;
    }
    if (this.pick && !this.pick.multiple) {
      if (this.selection.size > 0) this.clearSelection();
      return;
    }
    const additive = event.ctrlKey || event.metaKey || event.shiftKey;
    const base = additive ? new Set(this.selection) : new Set<string>();
    const factor = displayFactor() || 1;
    const panelRect = this.panel.getBoundingClientRect();
    // A press on the scroll bar is not a marquee.
    if ((event.clientX - panelRect.left) / factor > this.panel.clientWidth) return;
    if ((event.clientY - panelRect.top) / factor > this.panel.clientHeight) return;
    const toContent = (x: number, y: number) => {
      const rect = this.panel.getBoundingClientRect();
      return {
        x: (x - rect.left) / factor + this.panel.scrollLeft,
        y: (y - rect.top) / factor + this.panel.scrollTop,
      };
    };
    const start = toContent(event.clientX, event.clientY);
    let lastX = event.clientX;
    let lastY = event.clientY;
    let moved = false;
    let finished = false;
    const box = h("div", { class: "fx-marquee", ariaHidden: true });
    const items = [...this.itemEls.entries()];
    const update = () => {
      const now = toContent(lastX, lastY);
      const left = Math.min(start.x, now.x);
      const top = Math.min(start.y, now.y);
      const right = Math.max(start.x, now.x);
      const bottom = Math.max(start.y, now.y);
      box.style.left = `${left}px`;
      box.style.top = `${top}px`;
      box.style.width = `${right - left}px`;
      box.style.height = `${bottom - top}px`;
      const next = new Set(base);
      for (const [path, el] of items) {
        const rect = el.getBoundingClientRect();
        const a = toContent(rect.left, rect.top);
        const b = toContent(rect.right, rect.bottom);
        if (a.x < right && b.x > left && a.y < bottom && b.y > top) {
          if (additive && base.has(path)) next.delete(path);
          else next.add(path);
        }
      }
      this.selection = next;
      this.selected();
    };
    const move = (ev: PointerEvent) => {
      lastX = ev.clientX;
      lastY = ev.clientY;
      if (!moved && Math.hypot(lastX - event.clientX, lastY - event.clientY) < 4) return;
      if (!moved) {
        moved = true;
        this.panel.appendChild(box);
      }
      // Scroll while the pointer is past an edge.
      const rect = this.panel.getBoundingClientRect();
      if (lastY > rect.bottom - 10) this.panel.scrollTop += 16;
      else if (lastY < rect.top + 10) this.panel.scrollTop -= 16;
      update();
    };
    const up = () => {
      if (finished) return;
      finished = true;
      window.removeEventListener("pointermove", move);
      window.removeEventListener("pointerup", up);
      window.removeEventListener("pointercancel", up);
      box.remove();
      if (this.disposed) return;
      if (!moved && !additive && this.selection.size > 0) this.clearSelection();
      this.panel.focus({ preventScroll: true });
    };
    window.addEventListener("pointermove", move);
    window.addEventListener("pointerup", up);
    window.addEventListener("pointercancel", up);
    this.lc.add(up);
  }

  // ------------------------------------------------------------ navigation

  /**
   * Show `entry` selected in `folder`. In the column view the folder's list is
   * known as a rule and shows at once.
   */
  private async selectIn(folder: string, entry: FileEntry): Promise<void> {
    if (this.section === "files" && !this.tag && !this.query && folder === this.path && this.entryByPath(entry.path)) {
      this.selectSingle(entry);
      this.focusPath = entry.path;
      this.selected();
      this.itemEls.get(entry.path)?.focus({ preventScroll: true });
      return;
    }
    await this.navigate(folder, undefined, true, entry.path);
  }

  /** Right Arrow in the column view: into the selected folder. */
  private async enterColumn(folder: FileEntry): Promise<void> {
    const first = this.columns.known(folder.path)?.[0];
    await this.navigate(folder.path, undefined, true, first?.path);
    if (first || this.path !== folder.path) return;
    const entry = this.entries()[0];
    if (entry) await this.selectIn(folder.path, entry);
  }

  /** Go to a place that may be something else than a folder. */
  private async visit(place: string): Promise<void> {
    if (place === TRASH_PLACE) await this.showSection("trash");
    else if (place === QUICK_PLACE) await this.showSection("quick");
    else if (place.startsWith(TAG_PLACE)) await this.showTag(place.slice(TAG_PLACE.length) as TagColor);
    else await this.navigate(place);
  }

  /** Everything with one color, from Home and shared folders. */
  private async showTag(color: TagColor, record = true): Promise<void> {
    await this.navigate("/", undefined, record, undefined, color);
  }

  private async navigate(path: string, reveal?: RevealPlace, record = true, select?: string, tag: TagColor | null = null): Promise<void> {
    if (this.renaming) this.cancelRename();
    const target = path || "/";
    const place = tag ? `${TAG_PLACE}${tag}` : target;
    this.section = "files";
    this.tag = tag;
    this.accessBlocked = false;
    this.path = target;
    if (!record) this.history.replace(place);
    else this.history.visit(place);
    this.savePlace();
    this.page = 1;
    this.query = reveal?.name ?? "";
    this.folderFilter = Boolean(reveal);
    this.searchInput.value = this.query;
    this.pendingSelect = reveal ? { path: reveal.path } : select ? { path: select } : null;
    this.selection.clear();
    this.anchorPath = null;
    this.focusPath = null;
    this.listing = null;
    this.search = null;
    this.items = [];
    this.total = 0;
    this.loading = true;
    // A column that is known already shows without a gap.
    const known = this.view === "columns" && !tag && !reveal && !this.pick ? this.columns.known(target) : null;
    if (known) {
      this.items = known;
      this.total = known.length;
      this.loading = false;
      if (select && known.some((entry) => entry.path === select)) {
        this.selection = new Set([select]);
        this.anchorPath = select;
        this.focusPath = select;
        this.pendingSelect = null;
      }
    }
    this.toldPlace();
    this.setWindowTitle();
    this.renderChrome();
    if (this.focusPath) this.itemEls.get(this.focusPath)?.focus({ preventScroll: true });
    if (!tag) this.revealInTree(this.path);
    await this.loadListing(known ? { silent: true, preserveScroll: true } : {});
    this.renderUsage();
  }

  private async showSection(section: Section, record = true): Promise<void> {
    if (this.renaming) this.cancelRename();
    if (section === "trash" && this.section === "trash" && record) {
      await this.loadTrash();
      return;
    }
    this.section = section;
    this.tag = null;
    this.selection.clear();
    this.anchorPath = null;
    this.trashSelection.clear();
    this.folderFilter = false;
    if (section === "quick") {
      this.listingRequest?.abort();
      this.path = "/";
      if (record) this.history.visit(QUICK_PLACE);
      else this.history.replace(QUICK_PLACE);
      this.savePlace();
      this.searchInput.value = "";
      this.query = "";
      this.items = [];
      this.accessBlocked = false;
      this.loadError = null;
      this.loading = this.recents === null;
      this.toldPlace();
      this.setWindowTitle();
      this.renderChrome();
      await this.loadRecents();
    } else if (section === "trash") {
      if (record) this.history.visit(TRASH_PLACE);
      else this.history.replace(TRASH_PLACE);
      this.savePlace();
      this.searchInput.value = "";
      this.query = "";
      this.trashPage = 1;
      this.trashItems = [];
      this.loading = true;
      this.toldPlace();
      this.setWindowTitle();
      this.renderChrome();
      await this.loadTrash();
    } else {
      if (record) this.history.visit(this.path);
      this.savePlace();
      this.loading = true;
      this.setWindowTitle();
      this.renderChrome();
      await this.loadListing();
    }
  }

  private async openPlace(place: string): Promise<void> {
    if (place === TRASH_PLACE) await this.showSection("trash", false);
    else if (place === QUICK_PLACE) await this.showSection("quick", false);
    else if (place.startsWith(TAG_PLACE)) await this.showTag(place.slice(TAG_PLACE.length) as TagColor, false);
    else await this.navigate(place, undefined, false);
  }

  private async goBack(): Promise<void> {
    const place = this.history.goBack();
    if (place !== null) await this.openPlace(place);
  }

  private async goForward(): Promise<void> {
    const place = this.history.goForward();
    if (place !== null) await this.openPlace(place);
  }

  private async goUp(): Promise<void> {
    if (this.section !== "files" || this.tag || this.path === "/") return;
    const root = rootOf(this.path, this.roots);
    // A shared folder's top goes up to Home, like a drive in "This PC".
    const parent = root && root.path === this.path ? "/" : parentPath(this.path);
    // The file dialog may offer some locations only.
    if (this.pick && !this.roots.some((place) => isWithin(parent, place.path))) return;
    const from = this.path;
    await this.navigate(parent, undefined, true, from);
    const entry = this.entryByPath(from);
    if (entry) {
      this.selectSingle(entry);
      this.focusPath = entry.path;
      this.selected();
      this.itemEls.get(entry.path)?.scrollIntoView({ block: "nearest" });
    }
  }

  private showHistoryMenu(direction: "back" | "forward", anchor: HTMLElement): void {
    const places = direction === "back" ? this.history.backList() : this.history.forwardList();
    if (places.length === 0) return;
    const items: ContextMenuEntry[] = places.slice(0, 12).map((place, index) => ({
      label: this.lookOf(place).label,
      hint: place.startsWith("/") ? place : "",
      icon: place.startsWith("/") ? "folder" : this.lookOf(place).icon,
      onClick: () => {
        let target: string | null = null;
        for (let step = 0; step <= index; step += 1) {
          target = direction === "back" ? this.history.goBack() : this.history.goForward();
        }
        if (target !== null) void this.openPlace(target);
      },
    }));
    const rect = anchor.getBoundingClientRect();
    contextMenu(rect.left, rect.bottom, items, {
      anchor,
      ariaLabel: direction === "back" ? "Back history" : "Forward history",
    });
  }

  private editAddress(): void {
    this.addressInput.value = this.section === "files" ? this.path : "";
    this.address.classList.add("is-editing");
    this.addressInput.focus();
    this.addressInput.select();
  }

  private stopEditingAddress(refocus: boolean): void {
    if (!this.address.classList.contains("is-editing")) return;
    this.address.classList.remove("is-editing");
    if (refocus) this.panel.focus({ preventScroll: true });
  }

  private async commitAddress(): Promise<void> {
    const typed = this.addressInput.value.trim();
    if (!this.pick && /^(recycle bin|trash)$/i.test(typed)) {
      this.stopEditingAddress(true);
      await this.showSection("trash");
      return;
    }
    const path = normalizeTypedPath(typed, this.path);
    if (!path) {
      this.ctx.toast.warning("Type a folder path such as /Documents.");
      return;
    }
    this.stopEditingAddress(true);
    if (path === this.path && this.section === "files") {
      this.refresh();
      return;
    }
    try {
      const entry = await this.ctx.api.get<FileEntry>("/api/files/stat", { path });
      if (this.disposed) return;
      if (entry?.kind === "file") {
        const folder = parentPath(path);
        await this.navigate(folder, { folder, name: baseName(path), path });
      } else {
        await this.navigate(path);
      }
    } catch (error) {
      if (this.disposed) return;
      if (error instanceof ApiError && error.status === 404) {
        this.ctx.toast.warning(`File Station can't find ${quotedPath(path)}. Check the spelling and try again.`);
      } else {
        this.ctx.toast.error(`Could not open ${quotedPath(path)}: ${friendlyFileError(error)}`);
      }
    }
  }

  /** The chevron after a crumb lists that folder's subfolders, like Explorer. */
  private async showCrumbChildren(path: string, anchor: HTMLElement): Promise<void> {
    if (!Array.isArray(this.treeKids.get(path))) {
      this.treeKids.delete(path);
      await this.loadTreeKids(path);
    }
    if (this.disposed || !anchor.isConnected) return;
    const kids = this.treeKids.get(path);
    const items: ContextMenuEntry[] = Array.isArray(kids)
      ? kids.slice(0, 40).map((kid) => ({
          label: kid.name,
          icon: "folder",
          checked: isWithin(this.path, kid.path),
          onClick: () => void this.navigate(kid.path),
        }))
      : [];
    if (items.length === 0) {
      items.push({
        label: kids === "error" ? "Couldn't open this folder" : "No subfolders",
        disabled: true,
        onClick: () => {},
      });
    }
    const rect = anchor.getBoundingClientRect();
    contextMenu(rect.left, rect.bottom, items, { anchor, ariaLabel: "Subfolders" });
  }

  private applySearch(value: string): void {
    const query = value.trim();
    if (query === this.query && !this.folderFilter && this.section === "files") return;
    if (this.section !== "files" || this.tag) {
      if (!query) return;
      this.section = "files";
      if (this.tag) this.path = "/";
      this.tag = null;
      this.history.visit(this.path);
      this.savePlace();
      this.setWindowTitle();
    }
    this.query = query;
    this.folderFilter = false;
    this.told.filter?.();
    this.page = 1;
    this.selection.clear();
    this.focusPath = null;
    this.items = [];
    this.search = null;
    this.loading = true;
    this.renderChrome();
    void this.loadListing();
  }

  private setView(view: ExplorerView): void {
    if (this.renaming) this.cancelRename();
    this.view = view;
    writePref(this.pick ? PICK_VIEW_KEY : VIEW_KEY, view);
    this.told.view?.();
    this.applyLayoutState();
    this.renderPanel();
    this.updateSelectionUi();
  }

  private changeSort(key: ExplorerSortKey, order?: "asc" | "desc"): void {
    if (order) {
      this.sortKey = key;
      this.order = order;
    } else if (this.sortKey === key) {
      this.order = this.order === "asc" ? "desc" : "asc";
    } else {
      this.sortKey = key;
      this.order = key === "name" || key === "type" ? "asc" : "desc";
    }
    writePref(SORT_KEY, `${this.sortKey}:${this.order}`);
    this.told.sort?.();
    if (this.total > this.items.length || this.page > 1) {
      // More than one page: the server has to sort.
      this.page = 1;
      void this.loadListing();
    } else {
      this.renderPanel();
      this.updateSelectionUi();
    }
  }

  private setShowChecks(value: boolean): void {
    this.showChecks = value;
    this.checksChosen = true;
    writePref(CHECKS_KEY, value ? "1" : "0");
    this.told.checks?.();
    this.renderPanel();
    this.updateSelectionUi();
  }

  private togglePin(path: string): void {
    this.pins = this.pins.includes(path) ? this.pins.filter((pin) => pin !== path) : [...this.pins, path];
    writePins(this.userId(), this.pins);
    this.renderNav();
    this.renderPanel();
    this.updateSelectionUi();
  }

  /** Pins follow a folder that was renamed or moved. */
  private movePins(from: string, to: string): void {
    let changed = false;
    this.pins = this.pins.map((pin) => {
      if (!isWithin(pin, from)) return pin;
      changed = true;
      return to + pin.slice(from.length);
    });
    if (changed) {
      writePins(this.userId(), this.pins);
      this.renderNav();
    }
  }

  // ------------------------------------------------------------------ menus

  private showNewMenu(): void {
    const rect = this.newButton.getBoundingClientRect();
    contextMenu(
      rect.left,
      rect.bottom,
      [
        { label: "Folder", icon: "folder", shortcut: "Ctrl+Shift+N", onClick: () => void this.createFolderHere() },
        "separator",
        { label: "Upload files…", icon: "upload", onClick: () => this.fileInput.click() },
        { label: "Upload folder…", icon: "folder", onClick: () => this.folderInput.click() },
      ],
      { anchor: this.newButton, ariaLabel: "New" },
    );
  }

  private sortMenuItems(): ContextMenuEntry[] {
    const keys: ExplorerSortKey[] = ["name", "modified", "type", "size"];
    const byKey: ContextMenuEntry[] = keys.map((key) => ({
      label: SORT_LABELS[key],
      checked: this.sortKey === key,
      onClick: () =>
        this.changeSort(key, this.sortKey === key ? this.order : key === "name" || key === "type" ? "asc" : "desc"),
    }));
    return [
      ...byKey,
      "separator",
      { label: "Ascending", checked: this.order === "asc", onClick: () => this.changeSort(this.sortKey, "asc") },
      { label: "Descending", checked: this.order === "desc", onClick: () => this.changeSort(this.sortKey, "desc") },
    ];
  }

  private viewOptionItems(): ContextMenuEntry[] {
    return EXPLORER_VIEWS.filter((option) => !this.pick || pickView(option.id) === option.id).map((option) => ({
      label: option.label,
      icon: option.icon,
      shortcut: option.shortcut,
      checked: this.view === option.id,
      onClick: () => this.setView(option.id),
    }));
  }

  private showSortMenu(anchor: HTMLElement): void {
    const rect = anchor.getBoundingClientRect();
    contextMenu(rect.left, rect.bottom, this.sortMenuItems(), { anchor, ariaLabel: "Sort by" });
  }

  private showViewMenu(anchor: HTMLElement): void {
    const rect = anchor.getBoundingClientRect();
    contextMenu(
      rect.left,
      rect.bottom,
      [
        ...this.viewOptionItems(),
        "separator",
        ...this.besideItems(),
        { label: "Details pane", icon: "pane", shortcut: "Alt+P", checked: this.paneOpen, onClick: () => this.togglePane() },
        {
          label: "Item check boxes",
          icon: "check",
          checked: this.showChecks,
          onClick: () => this.setShowChecks(!this.showChecks),
        },
      ],
      { anchor, ariaLabel: "View" },
    );
  }

  private showMoreMenu(): void {
    const count = this.selection.size;
    const rect = this.moreButton.getBoundingClientRect();
    const items: ContextMenuEntry[] = [
      this.undoItem(),
      "separator",
      { label: "Select all", icon: "selectAll", shortcut: "Ctrl+A", onClick: () => this.selectAll() },
      { label: "Select none", disabled: count === 0, onClick: () => this.clearSelection() },
      { label: "Invert selection", onClick: () => this.invertSelection() },
      "separator",
      { label: "Download", icon: "download", disabled: !this.canDownload(), onClick: () => void this.downloadSelected() },
      {
        label: "Copy to…",
        icon: "copy",
        disabled: count === 0 || this.accessBlocked,
        onClick: () => void this.transferSelected("copy"),
      },
      {
        label: "Move to…",
        icon: "move",
        disabled: count === 0 || this.accessBlocked,
        onClick: () => void this.transferSelected("move"),
      },
      {
        label: "Copy path",
        icon: "copy",
        onClick: () => void this.copyPaths(count > 0 ? this.selectedEntries().map((entry) => entry.path) : [this.path]),
      },
      "separator",
      { label: "Share links…", icon: "link", onClick: () => openShareLinksList(this.ctx) },
      { label: "Properties", icon: "properties", shortcut: "Alt+Enter", onClick: () => this.showProperties() },
    ];
    contextMenu(rect.left, rect.bottom, items, { anchor: this.moreButton, ariaLabel: "More commands" });
  }

  /** The menu of an item in the file dialog. */
  private showPickMenu(entry: FileEntry, x: number, y: number): void {
    const pick = this.pick;
    if (!pick) return;
    const items: ContextMenuEntry[] = [];
    if (entry.kind === "dir") {
      items.push({ label: "Open", icon: "folder", onClick: () => void this.navigate(entry.path) });
      if (pick.kind === "folder") items.push({ label: "Choose this folder", icon: "check", onClick: () => pick.choose() });
      const pinned = this.pins.includes(entry.path);
      items.push({
        label: pinned ? "Unpin from Quick access" : "Pin to Quick access",
        icon: pinned ? "unpin" : "pin",
        onClick: () => this.togglePin(entry.path),
      });
    } else {
      items.push({ label: "Choose", icon: "check", onClick: () => pick.choose() });
    }
    items.push(
      "separator",
      { label: "Rename", icon: "rename", shortcut: "F2", disabled: this.selection.size > 1, onClick: () => this.renameSelected() },
      { label: "Properties", icon: "properties", shortcut: "Alt+Enter", onClick: () => this.showProperties() },
    );
    contextMenu(x, y, items, { ariaLabel: `${entry.name} menu` });
  }

  private showItemMenu(entry: FileEntry, x: number, y: number): void {
    if (this.pick) {
      this.showPickMenu(entry, x, y);
      return;
    }
    const items: ContextMenuEntry[] = [];
    const openers = openersFor(this.ctx.desktop.apps(), entry);
    const several = this.selection.size > 1 && this.selection.has(entry.path);
    const server = this.inServer(entry.path);
    const selectedPaths = several ? this.selectedEntries().map((item) => item.path) : [entry.path];
    // Enter opens the file as a double-click does: in its first app (Notepad
    // for text), else in the preview. The other ways follow.
    const kind = previewKind(entry);
    const shortcut = isShortcutEntry(entry);
    const main = shortcut ? undefined : mainOpener(this.ctx.desktop.apps(), entry);
    if (main) {
      items.push({ label: `Open in ${main.name}`, app: main.id, icon: main.icon, shortcut: "Enter", onClick: () => this.openEntry(entry) });
    } else {
      items.push({
        label: entry.kind === "dir" || shortcut || !kind ? "Open" : "Preview",
        icon: entry.kind === "dir" ? "folder" : "eye",
        shortcut: "Enter",
        onClick: () => this.openEntry(entry),
      });
    }
    if (entry.kind === "dir") items.push(...this.newTabItems(entry.path));
    // Without an app of its own a picture opens in the same view anyway.
    if (!several && (main || !kind)) items.push({ label: "Quick look", icon: "eye", shortcut: "Space", onClick: () => this.quickLook(entry) });
    for (const app of openers) {
      if (app === main) continue;
      items.push({
        label: `Open in ${app.name}`,
        app: app.id,
        icon: app.icon,
        onClick: () => this.ctx.openApp(app.id, { path: entry.path }),
      });
    }
    if (this.search && !several) {
      items.push({
        label: "Open file location",
        icon: "folder",
        onClick: () => {
          const folder = parentPath(entry.path);
          void this.navigate(folder, { folder, name: entry.name, path: entry.path });
        },
      });
    }
    if (entry.kind === "dir" && !several) {
      const pinned = this.pins.includes(entry.path);
      items.push({
        label: pinned ? "Unpin from Quick access" : "Pin to Quick access",
        icon: pinned ? "unpin" : "pin",
        onClick: () => this.togglePin(entry.path),
      });
    }
    if (canAskAi(this.ctx)) {
      items.push({
        label: "Ask AI",
        icon: "sparkle",
        onClick: () =>
          askAi(
            this.ctx,
            selectedPaths.length > 1
              ? `About these items in my files:\n${selectedPaths.map((path) => `- ${path}`).join("\n")}\n\n`
              : `About my ${entry.kind === "dir" ? "folder" : "file"} ${entry.path}: `,
          ),
      });
    }
    if (!selectedPaths.some((path) => this.inServer(path))) {
      items.push("separator", {
        swatches: TAGS.map((tag) => ({
          label: tag.label,
          color: `var(--fx-tag-${tag.id})`,
          checked: !wouldTag(this.marks.tags, selectedPaths, tag.id),
          onClick: () => void this.toggleTag(selectedPaths, tag.id),
        })),
      });
    }
    items.push(
      "separator",
      { label: "Cut", icon: "cut", shortcut: "Ctrl+X", disabled: this.accessBlocked, onClick: () => this.clipSelection("cut") },
      { label: "Copy", icon: "copy", shortcut: "Ctrl+C", onClick: () => this.clipSelection("copy") },
    );
    if (entry.kind === "dir" && !several && getClipboard()) {
      items.push({ label: "Paste into folder", icon: "paste", onClick: () => void this.paste(entry.path) });
    }
    items.push("separator");
    if (several) {
      if (!server) items.push({ label: "Download as zip", icon: "download", onClick: () => void this.downloadSelected() });
    } else if (entry.kind === "file") {
      items.push({ label: "Download", icon: "download", onClick: () => void this.downloadFile(entry.path) });
    } else if (!server) {
      items.push({ label: "Download as zip", icon: "download", onClick: () => void this.downloadArchive([entry.path]) });
    }
    if (!server && !several && entry.kind === "file" && isExtractable(entry.name)) {
      items.push({ label: "Unzip here", icon: "archive", onClick: () => void this.extractArchive(entry.path) });
    }
    if (!server) {
      items.push({
        label: "Compress to zip",
        icon: "archive",
        disabled: this.readOnlyHere() || this.accessBlocked,
        onClick: () => void this.compress(selectedPaths),
      });
    }
    if (!server && !several) {
      items.push({
        label: "Share link…",
        icon: "link",
        onClick: () => openShareDialog(this.ctx, entry.path, entry.name, entry.kind === "dir" ? "dir" : "file"),
      });
    }
    items.push(
      { label: "Copy to…", icon: "copy", onClick: () => void this.transferSelected("copy") },
      { label: "Move to…", icon: "move", onClick: () => void this.transferSelected("move") },
      { label: "Copy path", icon: "copy", onClick: () => void this.copyPaths(selectedPaths) },
      "separator",
      { label: "Rename", icon: "rename", shortcut: "F2", disabled: several, onClick: () => this.renameSelected() },
      { label: "Delete", icon: "trash", shortcut: "Delete", danger: true, onClick: () => void this.deleteSelected() },
      "separator",
      { label: "Properties", icon: "properties", shortcut: "Alt+Enter", onClick: () => this.showProperties() },
    );
    contextMenu(x, y, items, { ariaLabel: `${entry.name} menu` });
  }

  private showBackgroundMenu(x: number, y: number): void {
    const readOnly = this.readOnlyHere() || this.accessBlocked;
    const pinned = this.pins.includes(this.path);
    const items: ContextMenuEntry[] = [
      ...this.viewOptionItems(),
      "separator",
      ...this.sortMenuItems().slice(0, 4),
      "separator",
      { label: "Refresh", icon: "refresh", shortcut: "F5", onClick: () => this.refresh() },
      ...(this.pick ? [] : [this.undoItem()]),
      "separator",
      {
        label: "Paste",
        icon: "paste",
        shortcut: "Ctrl+V",
        disabled: !getClipboard() || readOnly,
        onClick: () => void this.paste(),
      },
      {
        label: "New folder",
        icon: "folder",
        shortcut: "Ctrl+Shift+N",
        disabled: readOnly,
        onClick: () => void this.createFolderHere(),
      },
      { label: "Upload files…", icon: "upload", disabled: readOnly, onClick: () => this.fileInput.click() },
      { label: "Upload folder…", icon: "folder", disabled: readOnly, onClick: () => this.folderInput.click() },
      "separator",
      { label: "Select all", icon: "selectAll", shortcut: "Ctrl+A", onClick: () => this.selectAll() },
      {
        label: pinned ? "Unpin this folder from Quick access" : "Pin this folder to Quick access",
        icon: pinned ? "unpin" : "pin",
        onClick: () => this.togglePin(this.path),
      },
      { label: "Copy path", icon: "copy", onClick: () => void this.copyPaths([this.path]) },
      { label: "Properties", icon: "properties", onClick: () => this.showProperties() },
    ];
    if (this.pick) {
      const kept = ["Refresh", "New folder", "Upload files…", "Properties"];
      items.splice(0, items.length, ...items.filter((item) => typeof item !== "string" && "label" in item && kept.includes(item.label)));
    }
    contextMenu(x, y, items, { ariaLabel: "Folder menu" });
  }

  private shortcutResolver(): ShortcutResolver {
    this.shortcuts ??= new ShortcutResolver(this.ctx.api);
    return this.shortcuts;
  }

  /** The app a shortcut opens, when the account may open it. */
  private shortcutApp(appId: string | null | undefined): AppDefinition | undefined {
    return appId ? this.ctx.desktop.apps().find((app) => app.id === appId) : undefined;
  }

  /**
   * An entry's icon: its file type, or for a shortcut to an app the app's own
   * icon (the file is read once; the icon changes when it is known).
   */
  private entryIcon(entry: FileEntry, size: number): Element {
    const fallback = fileTypeIcon(fileCategory(entry), size);
    if (!isShortcutEntry(entry)) return fallback;
    const resolver = this.shortcutResolver();
    const appIcon = (appId: string | null | undefined): Element | null => {
      const app = this.shortcutApp(appId);
      return app ? appIconSvg(app.id, app.icon, size) : null;
    };
    const known = resolver.peek(entry);
    if (known !== undefined) return appIcon(known) ?? fallback;
    void resolver.resolve(entry).then((appId) => {
      const icon = appIcon(appId);
      if (icon && fallback.isConnected) fallback.replaceWith(icon);
    });
    return fallback;
  }

  private openEntry(entry: FileEntry): void {
    if (entry.kind === "dir") {
      void this.navigate(entry.path);
    } else if (!this.pick && isShortcutEntry(entry)) {
      void this.openShortcut(entry);
    } else {
      this.openFile(entry);
    }
  }

  /** A shortcut opens its app; a file that only looks like one opens as a file. */
  private async openShortcut(entry: FileEntry): Promise<void> {
    const appId = await this.shortcutResolver().resolve(entry);
    if (this.ctx.window.isClosed()) return;
    if (!appId) {
      this.openFile(entry);
      return;
    }
    if (this.shortcutApp(appId)) this.ctx.openApp(appId);
    else this.ctx.toast.info("This shortcut opens an app that isn't available to your account.");
  }

  private openFile(entry: FileEntry): void {
    if (this.pick) {
      if (!this.selection.has(entry.path)) {
        this.selectSingle(entry);
        this.selected();
      }
      this.pick.choose();
    } else {
      // Text opens in Notepad, as on Windows; pictures and PDFs in the preview.
      const app = mainOpener(this.ctx.desktop.apps(), entry);
      if ((app || previewKind(entry)) && !this.inServer(entry.path)) this.marks.opened(entry.path);
      if (app) this.ctx.openApp(app.id, { path: entry.path });
      else if (previewKind(entry)) this.preview(entry);
      else this.ctx.toast.info("Download saves this file to your computer, where its own app opens it.");
    }
  }

  /** The preview, with the other files here that have one a key away. */
  private preview(entry: FileEntry): void {
    this.showOne(entry, false);
  }

  /** One item large: the file that was opened, or (`quick`) any item, folders too. */
  private showOne(entry: FileEntry, quick: boolean): void {
    this.large?.dialog.close();
    this.largeAsked += 1;
    const large = { path: entry.path, quick, dialog: null as unknown as OpenPreview };
    this.large = large;
    const look: QuickLook = {
      shown: (item) => {
        if (this.disposed || !this.entryByPath(item.path)) return;
        this.selectSingle(item);
        this.focusPath = item.path;
        this.selected();
        this.itemEls.get(item.path)?.scrollIntoView({ block: "nearest", inline: "nearest" });
      },
      openFolder: (item) => void this.navigate(item.path),
    };
    const among = quick ? this.entries() : this.entries().filter((item) => previewKind(item) !== null);
    large.dialog = openPreview(this.ctx, this.lc, entry, among.some((item) => item.path === entry.path) ? among : [entry], quick ? look : null, {
      shown: (item) => {
        large.path = item.path;
        if (this.large === large) this.told.large?.();
      },
      closed: () => {
        if (this.large !== large) return;
        this.large = null;
        this.told.large?.();
      },
    });
  }

  /** What another page shows large (null: nothing). */
  private async showLarge(value: unknown): Promise<void> {
    const asked = ++this.largeAsked;
    const { path, quick } = (value ?? {}) as { path?: unknown; quick?: unknown };
    if (!isSafePath(path)) {
      this.large?.dialog.close();
      return;
    }
    if (this.large && this.large.quick === (quick === true)) {
      this.large.dialog.show(path);
      if (this.large?.path === path) return;
    }
    const entry = this.entryByPath(path) ?? (await this.ctx.api.get<FileEntry>("/api/files/stat", { path }).catch(() => null));
    // (Closed there meanwhile, or already at the next one.)
    if (entry && !this.disposed && asked === this.largeAsked) this.showOne(entry, quick === true);
  }

  /** Space: the item large; the arrows go on to the ones around it. */
  private quickLook(entry: FileEntry): void {
    this.showOne(entry, true);
  }

  private async toggleTag(paths: string[], color: TagColor): Promise<void> {
    try {
      await this.marks.toggle(paths, color);
      if (!this.disposed) this.showMarks();
    } catch (error) {
      this.ctx.toast.error(friendlyFileError(error));
    }
  }

  // ------------------------------------------------------------------ undo

  private undoItem(): ContextMenuEntry {
    const step = lastUndo();
    return { label: undoLabel(step), icon: "undo", shortcut: "Ctrl+Z", disabled: !step, onClick: () => void this.undo() };
  }

  /** A finished change has an Undo button for as long as its message shows. */
  private withUndo(): { action: { label: string; onClick: () => void }; timeoutMs: number } {
    const step = lastUndo();
    return {
      timeoutMs: 8000,
      action: {
        label: "Undo",
        onClick: () => {
          if (step && step === lastUndo()) void this.undo();
          else if (step && canUndo(step)) this.ctx.toast.info("Ctrl+Z takes your changes back, the last one first.");
          else this.ctx.toast.info("That is taken back already.");
        },
      },
    };
  }

  /** Take the last change back (Ctrl+Z), once the one before it is done. */
  private undo(): Promise<void> {
    return inTurn(() => this.takeBack());
  }

  private async takeBack(): Promise<void> {
    const step = takeUndo();
    if (!step) {
      this.ctx.toast.info("Nothing to undo.");
      return;
    }
    try {
      if (step.kind === "rename") {
        await this.ctx.api.post("/api/files/rename", { path: step.to, newName: baseName(step.from) });
        this.followed(step.to, step.from);
        await this.afterUndo([parentPath(step.from)], step.from);
        this.ctx.toast.success(`${quotedPath(baseName(step.from))} has its name back`);
      } else if (step.kind === "move") {
        for (const way of waysBack(step.items)) {
          const job = await this.ctx.api.post<JobRef>("/api/files/move", { paths: way.paths, destDir: way.dest });
          if (job?.jobId && (await this.runJob("Undo", job.jobId)) !== "done") return;
          for (const { path, name } of way.rename) await this.ctx.api.post("/api/files/rename", { path, newName: name });
        }
        for (const { from, to } of step.items) this.followed(to, from);
        await this.afterUndo(step.items.flatMap(({ from, to }) => [parentPath(from), parentPath(to)]));
      } else if (step.kind === "delete") {
        await this.restoreIds(step.ids);
        await this.afterUndo([]);
      } else {
        // What was made goes to the recycle bin: changed since, it is kept there.
        const paths = step.kind === "copy" ? step.paths : [step.path];
        const job = await this.ctx.api.post<JobRef>("/api/files/delete", { paths });
        if (job?.jobId) await this.runJob("Undo", job.jobId);
        await this.afterUndo(paths.map((path) => parentPath(path)));
      }
    } catch (error) {
      this.ctx.toast.error(`Undo failed: ${friendlyFileError(error)}`);
    }
  }

  private followed(from: string, to: string): void {
    this.movePins(from, to);
    forgetClipboardPaths([from]);
  }

  private async afterUndo(folders: string[], select?: string): Promise<void> {
    if (this.disposed) return;
    this.markSelfChange();
    this.noteTreeChange(folders);
    this.columns.stale(folders);
    if (!this.pick) this.syncMarks.run();
    if (this.section !== "files") return;
    // What was selected may be gone by our own hand: nothing to warn about.
    this.selection.clear();
    this.anchorPath = null;
    if (select && parentPath(select) === this.path) this.pendingSelect = { path: select };
    await this.loadListing({ preserveScroll: true, silent: true });
  }

  private showProperties(): void {
    if (this.section !== "files") return;
    this.openPropertiesOf(this.selectedEntries());
  }

  private openPropertiesOf(entries: FileEntry[]): void {
    openProperties(this.ctx, {
      entries,
      folder: { path: this.path, name: placeName(this.path, this.roots), itemCount: this.total },
      locationLabel: (path) => rootOf(path, this.roots)?.name ?? "Home",
      ...(entries.length <= MOST_TOLD && entries.reduce((sum, entry) => sum + entry.path.length + 3, 0) <= MOST_TOLD_LETTERS ? { session: this.ctx.dialog("properties", { paths: entries.map((entry) => entry.path) }) } : {}),
    });
  }

  private async copyPaths(paths: string[]): Promise<void> {
    const ok = await copyText(paths.join("\n"));
    if (ok) this.ctx.toast.success(paths.length === 1 ? "Path copied" : `${paths.length} paths copied`);
    else this.ctx.toast.error("Could not copy to the clipboard");
  }

  private shareSelected(): void {
    const selected = this.selectedEntries();
    const entry = selected[0];
    if (!entry || selected.length !== 1 || this.inServer(entry.path)) return;
    openShareDialog(this.ctx, entry.path, entry.name, entry.kind === "dir" ? "dir" : "file");
  }

  // ------------------------------------------------------- clipboard, drag

  private clipSelection(mode: "copy" | "cut"): void {
    const paths = this.selectedEntries().map((entry) => entry.path);
    if (paths.length === 0) return;
    setClipboard({ mode, paths, from: this.path });
  }

  /** Paste what was cut or copied into `dest` (the folder shown by default). */
  private async paste(dest = this.path): Promise<void> {
    const clip = getClipboard();
    if (!clip || this.section !== "files") return;
    const kind = clip.mode === "cut" ? "move" : "copy";
    if (kind === "move" && clip.paths.every((path) => parentPath(path) === dest)) {
      this.ctx.toast.info("Those items are already in this folder.");
      return;
    }
    const moved = await this.transferPaths(kind, clip.paths, dest);
    if (moved && kind === "move") forgetClipboardPaths(moved);
  }

  /**
   * Copy or move `paths` into `dest` as a job, after checking for names that
   * already exist there. Returns the paths that went, or null.
   */
  private async transferPaths(kind: "copy" | "move", paths: string[], dest: string): Promise<string[] | null> {
    if (paths.length === 0) return null;
    if (paths.some((path) => isWithin(dest, path))) {
      this.ctx.toast.warning("A folder can't be copied or moved into itself.");
      return null;
    }
    let list = paths.filter((path) => !(kind === "move" && parentPath(path) === dest));
    if (list.length === 0) return null;
    const there = await this.findConflicts(list, dest);
    if (this.disposed) return null;
    // Search results can hold namesakes from different folders.
    const twins = list.filter((path, at) => list.findIndex((other) => baseName(other) === baseName(path)) < at);
    const conflicts = list.filter((path) => there.includes(path) || twins.includes(path));
    let onConflict: ConflictAnswer = "fail";
    // Pasted where it came from: a copy beside it, as in any file manager.
    const beside = kind === "copy" && conflicts.every((path) => parentPath(path) === dest);
    if (conflicts.length > 0) {
      const server = this.inServer(dest) || list.some((path) => this.inServer(path));
      if (server && conflicts.length === list.length) {
        const place = quotedPath(placeName(dest, this.roots));
        this.ctx.toast.warning(
          list.length === 1 ? `${quotedPath(baseName(list[0] ?? ""))} is already in ${place}.` : `All ${list.length} items are already in ${place}.`,
        );
        return null;
      }
      const answer: ConflictAnswer | "skip" | null =
        beside && !server
          ? "rename"
          : await askConflict(this.ctx, {
              kind,
              names: conflicts.map((path) => baseName(path)),
              total: list.length,
              place: placeName(dest, this.roots),
              // The root helper only takes names that are free.
              keepBoth: !server,
              // Nothing takes its own place, or its namesake's from this lot.
              replace: !server && twins.length === 0 && !conflicts.some((path) => parentPath(path) === dest),
            });
      if (!answer || this.disposed) return null;
      if (answer === "skip") {
        const skip = new Set(conflicts);
        list = list.filter((path) => !skip.has(path));
      } else {
        onConflict = answer;
      }
      if (list.length === 0) return null;
    }
    if (kind === "move") noteMoved(list);
    try {
      const response = await this.ctx.api.post<JobRef>(kind === "copy" ? "/api/files/copy" : "/api/files/move", {
        paths: list,
        destDir: dest,
        ...(onConflict === "fail" ? {} : { onConflict }),
      });
      let outcome: JobOutcome = "done";
      if (response?.jobId) {
        outcome = await this.runJob(kind === "copy" ? "Copy" : "Move", response.jobId, (result) => this.noteUndo(kind, result));
      } else {
        this.markSelfChange();
        await this.loadListing({ preserveScroll: true });
      }
      this.noteTreeChange([dest, ...list.map((path) => parentPath(path))]);
      this.columns.stale([dest, ...list.map((path) => parentPath(path))]);
      if (kind === "move" && outcome === "done") {
        for (const path of list) this.movePins(path, joinPath(dest, baseName(path)));
      }
      return outcome === "done" ? list : null;
    } catch (error) {
      this.ctx.toast.error(`${kind === "copy" ? "Copy" : "Move"} failed: ${friendlyFileError(error)}`);
      return null;
    }
  }

  /** Whether a finished job can be undone; one that can't starts the list over. */
  private noteUndo(kind: "copy" | "move" | "delete", result: unknown): boolean {
    const step = stepOfJob(kind, result);
    if (step) pushUndo(step);
    else clearUndo();
    return step !== null;
  }

  /** Which of `paths` already have a namesake in `dest`. */
  private async findConflicts(paths: string[], dest: string): Promise<string[]> {
    if (!this.search && dest === this.path && this.listing && this.items.length >= this.total) {
      const names = new Set(this.items.map((entry) => entry.name));
      return paths.filter((path) => names.has(baseName(path)));
    }
    const checks = await Promise.all(
      paths.map((path) =>
        this.ctx.api.get("/api/files/stat", { path: joinPath(dest, baseName(path)) }).then(
          () => true,
          () => false,
        ),
      ),
    );
    return paths.filter((_, index) => checks[index]);
  }

  private onItemDragStart(event: DragEvent): void {
    if (this.section !== "files" || this.renaming || this.pick) {
      event.preventDefault();
      return;
    }
    const entry = this.entryAt(event.target);
    if (!entry || !event.dataTransfer) return;
    if (!this.selection.has(entry.path)) {
      this.selectSingle(entry);
      this.focusPath = entry.path;
      this.selected();
    }
    const entries = this.selectedEntries();
    const paths = entries.map((item) => item.path);
    startFileDrag(event.dataTransfer, entries, this.path);
    if (paths.length > 1) {
      const ghost = h("div", { class: "fx-drag-ghost" }, itemCount(paths.length));
      document.body.appendChild(ghost);
      event.dataTransfer.setDragImage(ghost, 12, 12);
      window.setTimeout(() => ghost.remove(), 0);
    }
    for (const path of paths) this.itemEls.get(path)?.classList.add("is-dragging");
  }

  private endItemDrag(): void {
    setActiveFileDrag(null);
    for (const el of this.itemEls.values()) el.classList.remove("is-dragging");
    this.setDropHighlight(null);
  }

  private dropTarget(target: EventTarget | null): HTMLElement | null {
    if (!(target instanceof Element)) return null;
    const el = target.closest<HTMLElement>("[data-drop]");
    return el && this.ctx.root.contains(el) ? el : null;
  }

  private onDragOver(event: DragEvent): void {
    const target = this.dropTarget(event.target);
    const dest = target?.dataset.drop;
    if (activeFileDrag() || hasDragType(event, FILES_DRAG_TYPE)) {
      if (this.pick || !dest || !event.dataTransfer) {
        this.setDropHighlight(null);
        return;
      }
      const dragging = activeFileDrag();
      const effect = dragging
        ? dropEffect(dragging.paths, dest, this.roots, { ctrl: event.ctrlKey || event.metaKey, shift: event.shiftKey })
        : "copy";
      if (!effect) {
        event.dataTransfer.dropEffect = "none";
        this.setDropHighlight(null);
        return;
      }
      event.preventDefault();
      event.dataTransfer.dropEffect = effect;
      this.setDropHighlight(target);
      return;
    }
    if (hasDragType(event, "Files")) {
      event.preventDefault();
      if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
      const folder = dest ?? this.path;
      this.dropTitle.textContent = this.pick?.computer
        ? "Drop to choose these files"
        : `Drop to upload to ${placeName(folder, this.roots)}`;
      this.setDropHighlight(target && target !== this.panel ? target : null);
    }
  }

  private onDrop(event: DragEvent): void {
    if (this.section !== "files") return;
    const target = this.dropTarget(event.target);
    const dest = target?.dataset.drop;
    const internal = activeFileDrag() !== null || hasDragType(event, FILES_DRAG_TYPE);
    this.setDropHighlight(null);
    if (internal && this.pick) return;
    if (internal) {
      event.preventDefault();
      let paths = activeFileDrag()?.paths ?? [];
      if (paths.length === 0) {
        try {
          const parsed: unknown = JSON.parse(event.dataTransfer?.getData(FILES_DRAG_TYPE) || "[]");
          paths = Array.isArray(parsed) ? parsed.filter(isSafePath) : [];
        } catch {
          paths = [];
        }
      }
      const effect = dest
        ? dropEffect(paths, dest, this.roots, { ctrl: event.ctrlKey || event.metaKey, shift: event.shiftKey })
        : null;
      this.endItemDrag();
      if (dest && effect) void this.transferPaths(effect, paths, dest);
      return;
    }
    if (!hasDragType(event, "Files")) return;
    event.preventDefault();
    this.dragDepth = 0;
    this.dropOverlay.classList.add("hidden");
    const files = event.dataTransfer?.files;
    if (this.pick?.computer) {
      if (files && files.length > 0) this.pick.computer.take([...files]);
      return;
    }
    const folder = dest ?? this.path;
    // The browser forgets what was dropped once this handler returns.
    const entries = droppedEntries(event.dataTransfer);
    if (entries.some((entry) => entry.isDirectory)) void this.uploadDropped(entries, folder);
    else if (files && files.length > 0) this.uploads.enqueue(files, folder);
  }

  private async uploadDropped(entries: FileSystemEntry[], folder: string): Promise<void> {
    this.uploads.announce("Looking through the folder…");
    const tree = await readDropped(entries);
    if (this.disposed) return;
    this.uploads.enqueueTree(tree, folder);
    if (tree.unread > 0) {
      this.ctx.toast.warning(`${tree.unread === 1 ? "1 item" : `${tree.unread} items`} on your computer could not be read.`);
    }
  }

  private setDropHighlight(el: HTMLElement | null): void {
    if (this.dropHighlight === el) return;
    this.dropHighlight?.classList.remove("is-drop-target");
    this.dropHighlight = el;
    el?.classList.add("is-drop-target");
  }

  // --------------------------------------------------------------- actions

  /** Explorer's New folder: make "New folder" (or "(2)", ...) and rename it in place. */
  private async createFolderHere(): Promise<void> {
    if (this.section !== "files" || this.accessBlocked || this.readOnlyHere()) return;
    if (this.query) {
      this.searchInput.value = "";
      this.query = "";
      this.folderFilter = false;
      this.told.filter?.();
    }
    const folder = this.path;
    const taken = new Set(this.items.map((entry) => entry.name));
    for (let attempt = 0; attempt < 6; attempt += 1) {
      const name = uniqueName("New folder", taken);
      try {
        await this.ctx.api.post("/api/files/mkdir", { path: joinPath(folder, name) });
        if (!this.inServer(folder)) pushUndo({ kind: "create", path: joinPath(folder, name) });
        if (this.disposed) return;
        this.markSelfChange();
        this.columns.stale([folder]);
        if (folder === this.path) this.pendingSelect = { path: joinPath(folder, name), rename: true };
        else this.ctx.toast.success(`Created ${quotedPath(name)}`);
        this.noteTreeChange([folder]);
        await this.loadListing({ preserveScroll: true });
        void this.loadUsage();
        return;
      } catch (error) {
        if (error instanceof ApiError && error.status === 409) {
          taken.add(name);
          // Namesakes can be on a page that is not shown.
          if (attempt === 0) for (const other of await this.namesLike("New folder", folder)) taken.add(other);
          continue;
        }
        this.ctx.toast.error(`Could not create folder: ${friendlyFileError(error)}`);
        return;
      }
    }
    this.ctx.toast.error("Could not find a free name for the new folder.");
  }

  private async namesLike(text: string, folder: string): Promise<string[]> {
    try {
      const query = { path: folder, q: text, perPage: 500 };
      return listingItems(await this.ctx.api.get<FileListing>("/api/files", query)).map((entry) => entry.name);
    } catch {
      return [];
    }
  }

  /** A New folder dialog reopened from an earlier session. */
  private async newFolderDialog(folder: string): Promise<void> {
    const name = await this.withEditContext("new folder", [folder], () =>
      promptDialog({
        title: "New folder",
        label: "Folder name",
        placeholder: "New folder",
        confirmLabel: "Create",
        validate: validateFileName,
        session: this.ctx.dialog("new-folder", { folder }),
      }),
    );
    if (!name) return;
    try {
      await this.ctx.api.post("/api/files/mkdir", { path: joinPath(folder, name.trim()) });
      this.ctx.toast.success("Folder created");
      this.markSelfChange();
      this.noteTreeChange([folder]);
      await this.loadListing();
      void this.loadUsage();
    } catch (error) {
      this.ctx.toast.error(`Could not create folder: ${friendlyFileError(error)}`);
    }
  }

  private renameSelected(): void {
    if (this.accessBlocked) return;
    const selected = this.selectedEntries();
    const entry = selected[0];
    if (!entry || selected.length !== 1) return;
    if (this.itemEls.has(entry.path)) this.startRename(entry);
    else void this.renameEntry(entry.path, entry.name);
  }

  /** Rename in place: the name becomes a text box (Enter keeps, Esc cancels). */
  private startRename(entry: FileEntry): void {
    if (this.renaming) this.cancelRename();
    const el = this.itemEls.get(entry.path);
    const label = el?.querySelector<HTMLElement>(".fx-label");
    if (!el || !label) {
      void this.renameEntry(entry.path, entry.name);
      return;
    }
    const input = h("input", {
      class: "fx-rename",
      type: "text",
      value: entry.name,
      ariaLabel: `New name for ${entry.name}`,
      spellcheck: false,
      autocomplete: "off",
    });
    label.classList.add("hidden");
    label.after(input);
    el.classList.add("is-renaming");
    el.draggable = false;
    this.renaming = { path: entry.path, input };
    this.editContext = { paths: new Set([entry.path, parentPath(entry.path)]), label: "rename" };
    input.focus();
    input.setSelectionRange(0, renameSelectionEnd(entry.name, entry.kind === "dir"));
    let done = false;
    const finish = (commit: boolean) => {
      if (done) return;
      done = true;
      void this.finishRename(entry, commit ? input.value : null);
    };
    input.addEventListener("keydown", (event) => {
      event.stopPropagation();
      if (event.key === "Enter") {
        event.preventDefault();
        finish(true);
      } else if (event.key === "Escape") {
        event.preventDefault();
        finish(false);
      }
    });
    for (const type of ["click", "dblclick", "pointerdown", "contextmenu", "dragstart"] as const) {
      input.addEventListener(type, (event) => event.stopPropagation());
    }
    input.addEventListener("blur", () => finish(true));
  }

  private cancelRename(): void {
    const current = this.renaming;
    if (!current) return;
    current.input.value = baseName(current.path);
    current.input.blur();
  }

  private async finishRename(entry: FileEntry, value: string | null): Promise<void> {
    const name = value?.trim() ?? "";
    const restore = () => {
      this.renaming = null;
      this.renderedViewKey = "";
      this.renderPanel();
      this.updateSelectionUi();
      this.endEditContext();
    };
    if (value === null || !name || name === entry.name) {
      restore();
      this.itemEls.get(entry.path)?.focus({ preventScroll: true });
      return;
    }
    const problem = validateFileName(name);
    if (problem) {
      this.ctx.toast.warning(problem);
      restore();
      return;
    }
    try {
      await this.ctx.api.post("/api/files/rename", { path: entry.path, newName: name });
      const renamed = joinPath(parentPath(entry.path), name);
      pushUndo({ kind: "rename", from: entry.path, to: renamed });
      this.markSelfChange();
      this.columns.stale([entry.path, parentPath(entry.path)]);
      if (!this.pick) this.syncMarks.run();
      this.movePins(entry.path, renamed);
      forgetClipboardPaths([entry.path]);
      this.selection = new Set();
      this.pendingSelect = { path: renamed };
      this.renaming = null;
      this.endEditContext();
      this.noteTreeChange([parentPath(entry.path)]);
      await this.loadListing({ preserveScroll: true });
    } catch (error) {
      this.ctx.toast.error(`Rename failed: ${friendlyFileError(error)}`);
      restore();
    }
  }

  /** Ask for a new name for `path` (now called `current`) and rename it. */
  private async renameEntry(path: string, current: string): Promise<void> {
    const name = await this.withEditContext("rename", [path], () =>
      promptDialog({
        title: "Rename",
        label: "New name",
        value: current,
        confirmLabel: "Rename",
        validate: validateFileName,
        session: this.ctx.dialog("rename", { path, name: current }),
      }),
    );
    if (!name || name.trim() === current) return;
    try {
      await this.ctx.api.post("/api/files/rename", { path, newName: name.trim() });
      this.ctx.toast.success("Renamed");
      pushUndo({ kind: "rename", from: path, to: joinPath(parentPath(path), name.trim()) });
      this.markSelfChange();
      this.movePins(path, joinPath(parentPath(path), name.trim()));
      forgetClipboardPaths([path]);
      this.selection.clear();
      this.noteTreeChange([parentPath(path)]);
      await this.loadListing();
      void this.loadUsage();
    } catch (error) {
      this.ctx.toast.error(`Rename failed: ${friendlyFileError(error)}`);
    }
  }

  private async downloadSelected(): Promise<void> {
    if (!this.canDownload()) {
      this.ctx.toast.warning("In Server folders, download one file at a time.");
      return;
    }
    const entries = this.selectedEntries();
    const single = entries.length === 1 ? entries[0] : undefined;
    if (single?.kind === "file") await this.downloadFile(single.path);
    else await this.downloadArchive(entries.map((entry) => entry.path));
  }

  private async transferSelected(kind: "copy" | "move"): Promise<void> {
    const entries = this.selectedEntries();
    if (entries.length === 0) return;
    const destDir = await this.withEditContext(kind, [this.path, ...entries.map((entry) => entry.path)], () =>
      pickDestination(this.ctx, this.lc, {
        title: kind === "copy" ? "Copy to folder" : "Move to folder",
        confirmLabel: kind === "copy" ? "Copy here" : "Move here",
        startPath: this.path,
        exclude: new Set(entries.filter((entry) => entry.kind === "dir").map((entry) => entry.path)),
      }),
    );
    if (!destDir) return;
    const done = await this.transferPaths(
      kind,
      entries.map((entry) => entry.path),
      destDir,
    );
    if (done) {
      this.selection.clear();
      this.selected();
      if (kind === "move") forgetClipboardPaths(done);
    }
  }

  private async deleteSelected(): Promise<void> {
    if (this.selection.size === 0) return;
    await this.trashPaths(this.selectedEntries().map((entry) => entry.path));
  }

  /** Whether `path` is in Server folders (the server's own files, as root). */
  private inServer(path: string): boolean {
    return this.roots.some(
      (root) => root.kind === "server" && (path === root.path || path.startsWith(`${root.path}/`)),
    );
  }

  /** Ask, then move `paths` to the recycle bin (Server folders: delete for good). */
  private async trashPaths(paths: string[]): Promise<void> {
    if (paths.length === 0) return;
    const count = paths.length;
    const forGood = paths.some((path) => this.inServer(path));
    const what = count === 1 ? quotedPath(baseName(paths[0] ?? "")) : `these ${count} items`;
    const confirmed = await this.withEditContext("delete", paths, () =>
      confirmDialog(
        forGood
          ? {
              title: "Delete for good",
              message:
                `Delete ${what} from the server for good? ` + "Server folders skip the recycle bin, so this is final.",
              confirmLabel: "Delete for good",
              danger: true,
              session: this.ctx.dialog("delete-server-items", { paths }),
            }
          : {
              title: "Move to recycle bin",
              message: `Move ${what} to the recycle bin? You can restore them later.`,
              confirmLabel: "Move to recycle bin",
              danger: true,
              session: this.ctx.dialog("trash-items", { paths }),
            },
      ),
    );
    if (!confirmed) return;
    try {
      noteMoved(paths);
      const response = await this.ctx.api.post<JobRef>("/api/files/delete", { paths });
      this.selection.clear();
      this.selected();
      forgetClipboardPaths(paths);
      if (response?.jobId) await this.runJob("Delete", response.jobId, (result) => this.noteUndo("delete", result));
      else {
        this.markSelfChange();
        await this.loadListing();
      }
      this.noteTreeChange(paths.map((path) => parentPath(path)));
      this.columns.stale([...paths, ...paths.map((path) => parentPath(path))]);
      void this.loadUsage();
    } catch (error) {
      this.ctx.toast.error(`Delete failed: ${friendlyFileError(error)}`);
    }
  }

  /**
   * `done` sees a finished job's result before the folder is listed again;
   * true from it: the message about it has an Undo button.
   */
  private async runJob(label: string, jobId: string, done?: (result: unknown) => boolean | void): Promise<JobOutcome> {
    announceJob(jobId);
    this.setJob({ progress: 0, total: 0, message: label }, jobId);
    const outcome = await watchJob(this.ctx, this.lc, jobId, (update) => this.setJob(update, jobId));
    this.setJob(null, jobId);
    if (this.disposed) {
      forgetJob(jobId);
      return "cancelled";
    }
    let status: JobOutcome;
    if (outcome.status === "done") {
      const undo = done?.(outcome.result) === true;
      const skipped = Number((outcome.result as { skipped?: unknown } | null | undefined)?.skipped) || 0;
      if (skipped > 0) {
        this.ctx.toast.warning(
          `${label} finished without ${skipped === 1 ? "1 item" : `${skipped} items`}: links and special files are left out`,
        );
      } else {
        this.ctx.toast.success(`${label} finished`, undo ? this.withUndo() : undefined);
      }
      status = "done";
    } else if (outcome.status === "failed") {
      this.ctx.toast.error(`${label} failed: ${outcome.error ?? "unknown error"}`);
      status = "failed";
    } else {
      this.ctx.toast.warning(`${label} was cancelled`);
      status = "cancelled";
    }
    this.markSelfChange();
    if (this.section === "files") await this.loadListing({ preserveScroll: true });
    void this.loadUsage();
    return status;
  }

  private async cancelActiveJob(): Promise<void> {
    const jobId = this.activeJobId;
    if (!jobId) return;
    try {
      await this.ctx.api.post(`/api/jobs/${encodeURIComponent(jobId)}/cancel`);
      this.ctx.toast.info("Cancellation requested");
    } catch (error) {
      this.ctx.toast.error(`Could not cancel: ${friendlyFileError(error)}`);
    }
  }

  // ------------------------------------------------------------ recycle bin

  private async restoreSelected(): Promise<void> {
    if (this.trashSelection.size === 0) return;
    await this.restoreIds([...this.trashSelection]);
  }

  private async restoreIds(ids: string[], onConflict: "fail" | "rename" = "fail"): Promise<void> {
    if (ids.length === 0) return;
    try {
      await this.ctx.api.post("/api/files/trash/restore", { ids, onConflict });
    } catch (error) {
      if (error instanceof ApiError && error.status === 409 && onConflict === "fail") {
        if (await askRestoreBoth(this.ctx, ids.length)) await this.restoreIds(ids, "rename");
        return;
      }
      this.ctx.toast.error(`Restore failed: ${friendlyFileError(error)}`);
      return;
    }
    this.ctx.toast.success(ids.length === 1 ? "Restored" : `${ids.length} items restored`);
    this.markSelfChange();
    this.trashSelection.clear();
    for (const path of this.treeOpen) this.treeDirty.add(path);
    this.syncTree.run();
    await this.loadTrash();
    void this.loadUsage();
  }

  private async purgeSelected(): Promise<void> {
    if (this.trashSelection.size === 0) return;
    await this.purgeIds([...this.trashSelection]);
  }

  private async purgeIds(ids: string[]): Promise<void> {
    if (ids.length === 0) return;
    const confirmed = await confirmDialog({
      title: "Delete permanently",
      message: `Permanently delete ${ids.length} item(s)? This cannot be undone.`,
      confirmLabel: "Delete permanently",
      danger: true,
      requireTyped: "DELETE",
      session: this.ctx.dialog("purge-items", { ids }),
    });
    if (!confirmed) return;
    try {
      await this.ctx.api.post("/api/files/trash/delete", { ids });
      this.ctx.toast.success("Permanently deleted");
      this.markSelfChange();
      this.trashSelection.clear();
      await this.loadTrash();
      void this.loadUsage();
    } catch (error) {
      this.ctx.toast.error(`Permanent delete failed: ${friendlyFileError(error)}`);
    }
  }

  private async emptyBin(): Promise<void> {
    if (this.section === "trash" && this.trashTotal === 0 && this.trashItems.length === 0) return;
    const confirmed = await confirmDialog({
      title: "Empty recycle bin",
      message: "Permanently delete every item in the recycle bin? This cannot be undone.",
      confirmLabel: "Empty recycle bin",
      danger: true,
      requireTyped: "EMPTY",
      session: this.ctx.dialog("empty-bin"),
    });
    if (!confirmed) return;
    try {
      await this.ctx.api.del("/api/files/trash");
      this.ctx.toast.success("Recycle bin emptied");
      this.markSelfChange();
      this.trashSelection.clear();
      await this.loadTrash();
      void this.loadUsage();
    } catch (error) {
      this.ctx.toast.error(`Could not empty recycle bin: ${friendlyFileError(error)}`);
    }
  }
}

// ---------------------------------------------------------------------------
// Small builders
// ---------------------------------------------------------------------------

/** "Open in <app>" with the app's own icon, as Explorer's "Open with" shows it. */
function openInButton(app: AppDefinition, onClick: () => void, variant: "primary" | "ghost"): HTMLButtonElement {
  const btn = toolButton(`Open in ${app.name}`, "external", onClick, variant);
  btn.firstElementChild?.replaceWith(appIconSvg(app.id, app.icon, 15));
  return btn;
}

function toolButton(
  label: string,
  iconName: string,
  onClick: () => void,
  variant: "primary" | "ghost" | "danger" | "subtle" = "ghost",
  ariaLabel?: string,
  small = true,
): HTMLButtonElement {
  const btn = h("button", { class: `btn btn-${variant}${small ? " btn-sm" : ""}`, type: "button" });
  btn.appendChild(iconSvg(iconName, 15));
  if (label) btn.appendChild(document.createTextNode(label));
  if (ariaLabel) btn.setAttribute("aria-label", ariaLabel);
  btn.addEventListener("click", onClick);
  return btn;
}

/** A Back/Forward/Up/Refresh button in the address row. */
function navButton(iconName: string, title: string, onClick: () => void): HTMLButtonElement {
  const btn = h("button", { class: "fx-navbtn", type: "button", title, ariaLabel: title.replace(/ \(.*\)$/, "") });
  btn.appendChild(iconSvg(iconName, 16));
  btn.addEventListener("click", onClick);
  return btn;
}

/** A command bar button: icon, optional label and a caret for menus. */
function commandButton(
  label: string,
  iconName: string,
  title: string,
  onClick: () => void,
  options: { label?: boolean; caret?: boolean; danger?: boolean; primary?: boolean } = {},
): HTMLButtonElement {
  const classes = ["fx-cmd"];
  if (options.label) classes.push("has-label");
  if (options.danger) classes.push("is-danger");
  if (options.primary) classes.push("is-primary");
  const btn = h("button", { class: classes.join(" "), type: "button", title, ariaLabel: label });
  btn.appendChild(iconSvg(iconName, 16));
  if (options.label) btn.appendChild(h("span", { class: "fx-cmd-label" }, label));
  if (options.caret) {
    btn.setAttribute("aria-haspopup", "menu");
    const caret = h("span", { class: "fx-cmd-caret" });
    caret.appendChild(iconSvg("chevronDown", 11));
    btn.appendChild(caret);
  }
  btn.addEventListener("click", onClick);
  return btn;
}

function tagDot(color: TagColor): HTMLElement {
  const dot = h("span", { class: "fx-tag-dot", title: tagLabel(color) });
  dot.style.setProperty("--dot", `var(--fx-tag-${color})`);
  return dot;
}

function treeNote(text: string, depth: number): HTMLElement {
  const note = h("div", { class: "fx-tree-note" }, text);
  note.style.setProperty("--depth", String(depth));
  return note;
}

function tileTitle(entry: FileEntry): string {
  const lines = [entry.name, `Type: ${typeLabel(entry)}`];
  if (entry.kind === "file") lines.push(`Size: ${formatBytes(entry.size)}`);
  lines.push(`Date modified: ${formatDateTime(entry.modifiedAt)}`);
  return lines.join("\n");
}

function numberOr(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? value : fallback;
}

function isSafePath(value: unknown): value is string {
  return typeof value === "string" && value.startsWith("/") && value.length <= 2048;
}


function prefersCoarsePointer(): boolean {
  try {
    return window.matchMedia("(pointer: coarse)").matches;
  } catch {
    return false;
  }
}

/** Mount the File Station for the shell. */
export async function mountFileStation(ctx: AppContext): Promise<void> {
  const station = new FileStation(ctx);
  await station.start();
}
