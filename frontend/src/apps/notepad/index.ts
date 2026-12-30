// Notepad: plain text in tabs, like Windows Notepad. It opens any text file
// the account can read (File Station opens text files in it), writes them
// back with RAST's files API as the person who opened it, and follows
// changes made elsewhere: RAST AI, another tab, a program writing a log.
// Unsaved words wait in this browser (drafts.ts) and come back when
// Notepad opens again; the window keeps only which tabs are open. While
// others are on the same desktop, everybody types in the same text
// (`ctx.shareText`): a save on one page is a save for all.

import "../../styles/notepad.css";
import { accountPrefs } from "../../core/prefs";
import { ApiError } from "../../core/api";
import type { AppContext, AppInstance, TextOrigin, TextShare } from "../../core/app";
import { canAskAi, askAi } from "../../core/ask-ai";
import { h } from "../../core/dom";
import { formatBytes, relativeTime } from "../../core/format";
import { iconSvg } from "../../core/icons";
import { getRealtime } from "../../core/realtime";
import type { FileEntry, FileRoot } from "../../core/types";
import { UndoSteps } from "../../core/undo";
import { hasAll } from "../../shell/together/diff";
import { spliceBetween } from "../../shell/together/text";
import { confirmDialog, contextMenu, errorMessage, modal, pickFiles, pickSave, promptDialog, type ContextMenuEntry } from "../../core/ui";
import { droppedPaths, FILES_DRAG_TYPE, hasDragType } from "../files/drag";
import { rootOf } from "../files/explorer";
import type { RecentFile } from "../files/marks";
import { revealParams } from "../files/reveal";
import { draftStore, DRAFT_DAYS, type Draft } from "./drafts";
import { FindBar, type FindPrefs } from "./find";
import { recentTexts } from "./kinds";
import { scrollToBox, textBox } from "./measure";
import {
  askAbout,
  baseName,
  characterCount,
  detectIndent,
  EOL_LABEL,
  fileText,
  indentText,
  lineAndColumn,
  lineCount,
  lineStart,
  loadText,
  marksOf,
  MAX_READ_BYTES,
  nextUntitled,
  parentOf,
  placeHas,
  placeWithin,
  readPlace,
  tabKey,
  tabMark,
  timeAndDate,
  untitledName,
  type Eol,
  type Indent,
  type Place,
  type SavedTab,
} from "./text";

// ------------------------------------------------------------------ prefs

type FontChoice = "mono" | "sans" | "serif";

interface Prefs extends FindPrefs {
  wrap: boolean;
  statusBar: boolean;
  zoom: number;
  font: FontChoice;
  size: number;
  spell: boolean;
}

const PREFS_KEY = "rast.notepad.prefs";
const DEFAULT_PREFS: Prefs = {
  wrap: true,
  statusBar: true,
  zoom: 100,
  font: "mono",
  size: 14,
  spell: true,
  matchCase: false,
  wholeWord: false,
  wrapAround: true,
};
const MIN_ZOOM = 50;
const MAX_ZOOM = 300;
const MIN_SIZE = 10;
const MAX_SIZE = 28;

function loadPrefs(): Prefs {
  try {
    const raw = JSON.parse(accountPrefs.getItem(PREFS_KEY) ?? "{}") as Partial<Prefs>;
    const prefs = { ...DEFAULT_PREFS };
    for (const key of Object.keys(DEFAULT_PREFS) as Array<keyof Prefs>) {
      if (typeof raw[key] === typeof DEFAULT_PREFS[key]) (prefs as Record<string, unknown>)[key] = raw[key];
    }
    prefs.zoom = clamp(Math.round(prefs.zoom / 10) * 10, MIN_ZOOM, MAX_ZOOM);
    prefs.size = clamp(Math.round(prefs.size), MIN_SIZE, MAX_SIZE);
    if (!["mono", "sans", "serif"].includes(prefs.font)) prefs.font = "mono";
    return prefs;
  } catch {
    return { ...DEFAULT_PREFS };
  }
}

function clamp(value: number, min: number, max: number): number {
  return Math.min(max, Math.max(min, value));
}

const PROSE = new Set(["txt", "text", "md", "markdown", "rst", "adoc", "org", "tex"]);

// ------------------------------------------------------------------- tabs

type Phase = "loading" | "ready" | "binary" | "missing" | "failed";

interface Notice {
  kind: "changed" | "gone" | "draft" | "info";
  text: string;
  actions: Array<{ label: string; primary?: boolean; run: () => void }>;
}

interface Tab {
  /** File tabs: "f:<path>"; new documents: "n:<draft id>". */
  key: string;
  path: string | null;
  /** A new document's id in this browser's drafts. */
  draftId: string;
  /** A new document's number ("Untitled 2"); 0 for files. */
  untitled: number;
  area: HTMLTextAreaElement;
  button: HTMLElement;
  phase: Phase;
  failure: string;
  /** What the file holds, or held at `fileAt`. */
  saved: string;
  fileAt: number;
  /** What it was before that, the oldest first (see `TextSource.before`). */
  files: Array<{ of: number; text: string }>;
  eol: Eol;
  savedEol: Eol;
  bom: boolean;
  savedBom: boolean;
  lossy: boolean;
  unlocked: boolean;
  truncated: boolean;
  writable: boolean;
  size: number;
  modifiedAt: number;
  indent: Indent;
  dirty: boolean;
  /** How the server's copy stands against what this tab read. */
  server: "current" | "changed" | "gone";
  notice: Notice | null;
  /** A line to show once the file is read. */
  line: number | null;
  checking: boolean;
  again: boolean;
  lastRead: number;
  readTimer: number | undefined;
  draftTimer: number | undefined;
  /** Where to go once the text is in (a restored session). */
  caret: number | null;
  /** The text as others on this desktop have it too. */
  share: TextShare | null;
  /** The file's time when this window saved it last, on whichever page. */
  savedAt: number;
  /** The file changed a moment ago: a page that saved it says so soon. */
  doubted: boolean;
  /** What the words here have of the others', when they were kept from before. */
  origin: TextOrigin | null;
  /** Saves of it that run, or ask something. */
  saving: number;
  /** When somebody typed in it here. */
  typedAt: number;
  /** A new document closed without saving on another screen: the words it had here, until somebody types in it again. */
  givenUp: Draft | null;
  /** What was typed here, to take it back while others type too. */
  steps: UndoSteps;
  /** The text before the last key. */
  before: string;
  /** Somebody else's words go in right now. */
  theirs: boolean;
  /** Others' words came in: the browser forgot its own steps. */
  mixed: boolean;
}

interface TextAnswer {
  content: string;
  truncated: boolean;
  encoding: string;
}

/** A log being written changes often: read it again at most this often. */
const REREAD_MS = 1500;
/** Another page that saves a file says so within this long. */
const SAID_MS = 1200;
/** Somebody who typed here a moment ago keeps the tab they type in. */
const IN_USE_MS = 8_000;
/** Earlier texts of a file kept, and their letters together. */
const MAX_FILES = 20;
const MAX_FILES_TEXT = 2_000_000;
/** Longer texts leave undo to the browser. */
const MAX_STEPS_TEXT = 400_000;
/** Server folders send no events: look at their files this often. */
const SERVER_LOOK_MS = 5000;

const numbers = new Intl.NumberFormat();

function newId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") return crypto.randomUUID();
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

export function mountNotepad(ctx: AppContext): AppInstance {
  const pad = new Notepad(ctx);
  void pad.start(ctx.params);
  return { destroy: () => pad.destroy() };
}

class Notepad {
  private readonly tabs: Tab[] = [];
  private active: Tab | null = null;
  private prefs = loadPrefs();
  private roots: FileRoot[] = [];
  private readonly drafts;
  private readonly find: FindBar;
  private readonly realtime;
  private disposed = false;
  private applyingPlace = false;
  private escaped = false;
  private sayTimer: number | undefined;
  private statusFrame = 0;
  private countTimer: number | undefined;
  private lookTimer: number | undefined;
  private closeMenu: (() => void) | null = null;
  private menuButton: HTMLButtonElement | null = null;
  private reclick: HTMLButtonElement | null = null;
  private closeSettings: (() => void) | null = null;
  /** Others are on this desktop now. */
  private live = false;
  /** New documents of the window whose words are on no page that is open now. */
  private unknown: SavedTab[] = [];
  private unknownTimer: number | undefined;
  /** Marks of tabs that another page has and that did not fit in the window's list (null: it may have some). */
  private others: string[] | null = [];
  private readonly cleanups: Array<() => void> = [];

  // DOM
  private readonly tabList: HTMLElement;
  private readonly newTabButton: HTMLButtonElement;
  private readonly menuBar: HTMLElement;
  private readonly menus: HTMLButtonElement[];
  private readonly settingsButton: HTMLButtonElement;
  private readonly noticeEl: HTMLElement;
  private readonly page: HTMLElement;
  private readonly stateEl: HTMLElement;
  private readonly statusBar: HTMLElement;
  private readonly placeEl: HTMLButtonElement;
  private readonly posEl: HTMLButtonElement;
  private readonly charsEl: HTMLElement;
  private readonly sayEl: HTMLElement;
  private readonly zoomEl: HTMLButtonElement;
  private readonly eolEl: HTMLButtonElement;
  private readonly encodingEl: HTMLButtonElement;

  constructor(private readonly ctx: AppContext) {
    this.drafts = draftStore(String(ctx.store.get().user?.id ?? "0"));
    this.realtime = getRealtime(ctx.events);
    ctx.root.classList.add("np");
    // The desktop keeps what is typed in a window's fields; Notepad keeps its
    // own words (drafts) and the window only which tabs are open.
    ctx.root.dataset.sync = "off";

    this.tabList = h("div", { class: "np-tabs", role: "tablist", ariaLabel: "Open documents" });
    this.newTabButton = h("button", { class: "np-newtab", type: "button", title: "New tab (Alt+N)", ariaLabel: "New tab" }, iconSvg("plus", 15));
    const tabBar = h("div", { class: "np-tabbar" }, this.tabList, this.newTabButton);

    this.menus = (["File", "Edit", "View"] as const).map((label) => {
      const button = h("button", { class: "np-menu", type: "button", role: "menuitem", tabIndex: label === "File" ? 0 : -1 }, label);
      button.setAttribute("aria-haspopup", "menu");
      button.setAttribute("aria-expanded", "false");
      button.dataset.menu = label.toLowerCase();
      return button;
    });
    this.settingsButton = h("button", { class: "np-iconbtn", type: "button", title: "Settings", ariaLabel: "Notepad settings" }, iconSvg("settings", 16));
    this.settingsButton.setAttribute("aria-haspopup", "dialog");
    this.settingsButton.setAttribute("aria-expanded", "false");
    this.menuBar = h("div", { class: "np-menubar" }, h("div", { class: "np-menus", role: "menubar", ariaLabel: "Notepad" }, ...this.menus), this.settingsButton);

    this.noticeEl = h("div", { class: "np-notice hidden", role: "status" });
    this.stateEl = h("div", { class: "np-state hidden" });
    this.find = new FindBar({
      area: () => (this.active?.phase === "ready" ? this.active.area : null),
      editable: () => Boolean(this.active && !this.readOnly(this.active)),
      edit: (start, end, text) => this.edit(start, end, text),
      replaceAll: (text) => this.edit(0, this.active?.area.value.length ?? 0, text),
      prefs: () => this.prefs,
      setPrefs: (next) => this.setPrefs({ ...this.prefs, ...next }),
      say: (text) => this.say(text),
    });
    this.page = h("div", { class: "np-page" }, this.find.hit, this.stateEl, this.find.el);

    this.placeEl = h("button", { class: "np-status-item np-place", type: "button" });
    this.posEl = h("button", { class: "np-status-item", type: "button", title: "Go to line (Ctrl+G)" });
    this.charsEl = h("span", { class: "np-status-item np-chars" });
    this.sayEl = h("span", { class: "np-status-say", ariaLive: "polite" });
    // On a narrow window the status bar keeps where the file is and the caret.
    this.zoomEl = h("button", { class: "np-status-item", type: "button", title: "Zoom", dataset: { wide: "" } });
    this.eolEl = h("button", { class: "np-status-item", type: "button", title: "Line endings", dataset: { wide: "" } });
    this.encodingEl = h("button", { class: "np-status-item", type: "button", title: "Encoding", dataset: { wide: "" } });
    this.statusBar = h(
      "div",
      { class: "np-status" },
      this.placeEl,
      this.posEl,
      this.charsEl,
      this.sayEl,
      h("span", { class: "np-status-fill" }),
      this.zoomEl,
      this.eolEl,
      this.encodingEl,
    );

    ctx.root.replaceChildren(tabBar, this.menuBar, this.noticeEl, this.page, this.statusBar);
    this.applyPrefs();
    // Chosen on another device.
    ctx.onDispose(
      accountPrefs.on(PREFS_KEY, () => {
        this.prefs = loadPrefs();
        this.applyPrefs();
      }),
    );
    this.wire();
  }

  // ------------------------------------------------------------ starting

  async start(params: unknown): Promise<void> {
    const place = readPlace(params);
    this.others = marksOf(place);
    void this.loadRoots();
    // What the window was asked for first, then unsaved work from before.
    if (place.tabs?.length) await this.restoreTabs(place.tabs, place.active ?? 0);
    if (this.disposed) return;
    if (place.path) await this.openPath(place.path, place.line ?? null);
    if (place.back) await this.bringBack(place.back);
    if (this.ctx.elsewhere && !place.tabs && this.tabs.length === 0) {
      // The page that opened this window says in a moment what it shows.
      for (let i = 0; i < 20 && this.tabs.length === 0; i += 1) await new Promise((resolve) => window.setTimeout(resolve, 100));
      if (this.disposed || this.tabs.length > 0) return;
    }
    await this.restoreDrafts(place);
    if (this.disposed) return;
    if (this.tabs.length === 0) {
      // (The document another page shows now, or one that had no words.)
      const first = this.unknown.shift();
      if (first) this.show(this.addOther(first));
      else this.newTab();
    } else if (!this.active) this.show(this.tabs[0] ?? null);
    this.remember();
    // A page that has their words is here by then.
    this.unknownTimer = window.setTimeout(() => {
      if (!this.live) this.unknown = this.others = [];
    }, 15_000);
  }

  private async loadRoots(): Promise<void> {
    try {
      this.roots = await this.ctx.api.get<FileRoot[]>("/api/files/roots");
      this.drawStatus();
    } catch {
      // The place chip then says the path alone.
    }
  }

  /** Tabs the window had (a reload, another device). */
  private async restoreTabs(saved: SavedTab[], active: number): Promise<void> {
    let show: Tab | null = null;
    for (const [index, entry] of saved.entries()) {
      let tab: Tab | null = null;
      if (entry.path) {
        tab = this.addFileTab(entry.path, null);
        tab.savedAt = entry.at ?? 0;
      } else tab = await this.addNew(entry);
      if (tab && index === active) show = tab;
    }
    this.show(show ?? this.tabs[0] ?? null);
  }

  /** A new document of the window: with its words from before, or from the page that has it open. */
  private async addNew(entry: SavedTab): Promise<Tab | null> {
    const key = `n:${entry.draft}`;
    const draft = await this.drafts.get(key);
    const open = this.tabs.find((t) => t.key === key);
    if (open) return open;
    if (draft) return this.addDraftTab(draft, entry);
    if (this.live || this.ctx.elsewhere) return this.addOther(entry);
    this.unknown.push(entry);
    return null;
  }

  /** A new document another page has open: its words come from there. */
  private addOther(entry: SavedTab): Tab {
    const tab = this.makeTab(null, this.untitledNumber(entry.n), entry.draft ?? newId());
    if (entry.name) tab.area.dataset.name = entry.name;
    this.drawTab(tab);
    this.shareTab(tab);
    return tab;
  }

  /** `wanted`, or the next number that is free. */
  private untitledNumber(wanted?: number): number {
    const used = this.tabs.filter((t) => t.untitled > 0).map((t) => t.untitled);
    return wanted && !used.includes(wanted) ? wanted : nextUntitled(used);
  }

  /** Unsaved work from before (Windows Notepad keeps it the same way). */
  private async restoreDrafts(place: Place): Promise<void> {
    const old = Date.now() - DRAFT_DAYS * 86_400_000;
    for (const draft of await this.drafts.all()) {
      if (this.disposed) return;
      if (draft.at < old) {
        void this.drafts.drop(draft.id);
        continue;
      }
      if (this.tabs.some((t) => t.key === draft.id)) continue;
      if (draft.origin?.all && place.tabs && placeHas(place, draft.id) === false) {
        // Another page went on with these words, and closed them.
        void this.drafts.drop(draft.id);
        continue;
      }
      if (draft.id.startsWith("n:")) this.addDraftTab(draft);
      else if (draft.id.startsWith("f:")) this.addFileTab(draft.id.slice(2), null);
    }
    if (!this.active && this.tabs.length) this.show(this.tabs[0] ?? null);
  }

  // ---------------------------------------------------------- making tabs

  private makeTab(path: string | null, untitled: number, draftId: string): Tab {
    const area = h("textarea", { class: "np-text hidden", ariaLabel: path ? baseName(path) : untitledName(untitled) });
    area.spellcheck = false;
    area.setAttribute("autocomplete", "off");
    area.setAttribute("autocapitalize", "off");
    area.setAttribute("autocorrect", "off");
    area.setAttribute("wrap", this.prefs.wrap ? "soft" : "off");
    const tab: Tab = {
      key: path ? `f:${path}` : `n:${draftId}`,
      path,
      draftId,
      untitled,
      area,
      button: h("div", { class: "np-tab", role: "tab", tabIndex: -1 }),
      phase: path ? "loading" : "ready",
      failure: "",
      saved: "",
      fileAt: 0,
      files: [],
      eol: "lf",
      savedEol: "lf",
      bom: false,
      savedBom: false,
      lossy: false,
      unlocked: false,
      truncated: false,
      writable: true,
      size: 0,
      modifiedAt: 0,
      indent: { tabs: true, size: 4 },
      dirty: false,
      server: "current",
      notice: null,
      line: null,
      checking: false,
      again: false,
      lastRead: 0,
      readTimer: undefined,
      draftTimer: undefined,
      caret: null,
      share: null,
      savedAt: 0,
      doubted: false,
      origin: null,
      saving: 0,
      typedAt: 0,
      givenUp: null,
      steps: new UndoSteps(),
      before: "",
      theirs: false,
      mixed: false,
    };
    tab.button.replaceChildren(
      h("span", { class: "np-tab-name" }),
      h("span", { class: "np-tab-dot", ariaHidden: true }),
      h("span", { class: "np-tab-close", role: "button", title: "Close tab (Alt+W)", ariaLabel: "Close tab" }, iconSvg("close", 12)),
    );
    this.wireArea(tab);
    this.tabs.push(tab);
    this.tabList.append(tab.button);
    this.page.insertBefore(area, this.find.hit);
    this.drawTab(tab);
    return tab;
  }

  /** A new, empty document. */
  private newTab(text = "", name?: string): Tab {
    const tab = this.makeTab(null, this.untitledNumber(), newId());
    this.fill(tab, text);
    tab.area.setSelectionRange(0, 0);
    if (name) tab.area.dataset.name = name;
    tab.indent = detectIndent(text, name ?? "");
    tab.dirty = text !== "";
    if (tab.dirty) this.keepDraft(tab);
    this.drawTab(tab);
    this.shareTab(tab);
    this.show(tab);
    return tab;
  }

  private addDraftTab(draft: Draft, entry: SavedTab = {}): Tab {
    const tab = this.makeTab(null, this.untitledNumber(entry.n ?? draft.untitled), draft.id.slice(2));
    this.fill(tab, draft.text);
    if (entry.name) tab.area.dataset.name = entry.name;
    tab.eol = draft.eol;
    tab.bom = draft.bom;
    tab.indent = detectIndent(draft.text, "");
    tab.dirty = draft.text !== "";
    tab.origin = draft.origin ? { text: draft.text, ...draft.origin } : null;
    this.drawTab(tab);
    this.shareTab(tab);
    return tab;
  }

  /** Put a text in the tab that nobody typed: there is nothing to take back. */
  private fill(tab: Tab, text: string): void {
    tab.area.value = text;
    tab.before = tab.area.value;
    tab.steps.clear();
    tab.mixed = false;
  }

  // ----------------------------------------------- others in the same text

  /** Everybody on this desktop types in this text. */
  private shareTab(tab: Tab): void {
    tab.share?.end();
    tab.share = null;
    if (!this.tabs.includes(tab) || this.readOnly(tab)) return;
    tab.share =
      this.ctx.shareText?.(tab.key, tab.area, {
        start: () => tab.saved,
        of: () => tab.fileAt,
        before: () => tab.files,
        changed: () => tab.area.value !== tab.saved,
        origin: () => tab.origin,
        theirs: (splice) => {
          tab.theirs = true;
          tab.mixed = true;
          tab.givenUp = null;
          tab.steps.theirs(splice);
        },
        taken: (of, instead) => this.taken(tab, of, instead),
        givenUp: () => this.givenUp(tab),
      }) ?? null;
  }

  /**
   * Somebody gave up the unsaved changes on another screen, for everybody.
   * (The field is without them at once: what stands in it counts as typed.)
   */
  private givenUp(tab: Tab): boolean {
    if (!tab.dirty) return true;
    // Somebody types in it here, or saves it: it stays, for all.
    if (this.inUse(tab)) return false;
    const words = this.wordsOf(tab);
    if (tab.path) {
      this.offerBack(tab, "Its unsaved changes were discarded on another screen.", words);
      void this.backToFile(tab);
    } else {
      // A new document: it was closed there, and is in a moment here.
      tab.givenUp = words;
      tab.dirty = false;
      this.dropDraft(tab);
      this.setText(tab, "", true);
      this.drawTab(tab);
    }
    return true;
  }

  /** The words of the tab as they stand here, for later. */
  private wordsOf(tab: Tab, text = tab.area.value): Draft {
    return { id: tab.key, text, eol: tab.eol, bom: tab.bom, base: tab.modifiedAt, at: Date.now() };
  }

  /** Somebody works with the words of the tab here: others do not take them away. */
  private inUse(tab: Tab): boolean {
    return tab.saving > 0 || (tab.dirty && Date.now() - tab.typedAt < IN_USE_MS);
  }

  /** While a save runs, or asks something, its words stay (see `inUse`). */
  private async keeping<T>(tab: Tab, work: () => Promise<T>): Promise<T> {
    tab.saving += 1;
    try {
      return await work();
    } finally {
      tab.saving -= 1;
    }
  }

  /** The tab was closed on another screen: its words, which both had, are saved or given up there. */
  private closedElsewhere(tab: Tab): void {
    if (tab.givenUp) this.offerBack(tab, "It was closed without saving on another screen.", tab.givenUp);
    this.dropDraft(tab);
  }

  /** Words that somebody else's choice took away here can come back, also when the window went with them. */
  private offerBack(tab: Tab, what: string, words: Draft): void {
    const name = tab.area.dataset.name;
    const entry: SavedTab = tab.path ? { path: tab.path } : { draft: tab.draftId, n: tab.untitled, ...(name ? { name } : {}) };
    const back = async (): Promise<void> => {
      await this.drafts.put(words);
      if (this.disposed) this.ctx.openApp("notepad", { back: entry });
      else await this.bringBack(entry);
    };
    this.ctx.toast.info(what, {
      title: this.tabName(tab),
      forcePopup: true,
      timeoutMs: 12_000,
      action: { label: "Bring them back", onClick: () => void back() },
    });
  }

  /** The words of `offerBack`, a draft by then. */
  private async bringBack(entry: SavedTab): Promise<void> {
    const words = await this.drafts.get(tabKey(entry));
    if (!words || this.disposed) return;
    const open = this.tabs.find((t) => t.key === words.id);
    if (open?.phase === "ready") {
      this.show(open);
      this.restoreDraft(open, words);
    } else if (entry.path) await this.openPath(entry.path, null); // (It goes on with them once it has read the file.)
    else this.show(this.addDraftTab(words, entry));
  }

  /** The text here is the others' now, with their changes of the file as it was at `at`. */
  private taken(tab: Tab, at: number, instead: string | null): void {
    // (Of the file read here: unless it changed since, and the changes here stay.)
    if (tab.path && at > 0 && (at !== tab.fileAt || tab.modifiedAt < at)) void this.rebase(tab, at, true);
    if (instead === null) return;
    const mine = this.wordsOf(tab, instead);
    tab.notice = {
      kind: "draft",
      text: "This text is being changed on another screen, and you see it as it is there. Your own unsaved changes are kept.",
      actions: [
        { label: "Restore my changes", primary: true, run: () => this.restoreDraft(tab, mine) },
        {
          label: "Discard mine",
          run: () => {
            tab.notice = this.infoNotice(tab);
            this.drawNotice();
          },
        },
      ],
    };
    if (tab === this.active) this.drawNotice();
  }

  /** Another page saved the file at `at`. `told`: with the words that are here, so that the text is a change of that now. */
  private async rebase(tab: Tab, at: number, told = false): Promise<void> {
    const path = tab.path;
    if (!path) return;
    if (tab.area.value !== tab.saved && !told) {
      // Maybe apart from the changes here: then somebody has to choose.
      this.lookAgain(tab);
      return;
    }
    let entry: FileEntry;
    let answer: TextAnswer | null = null;
    try {
      entry = await this.ctx.api.get<FileEntry>("/api/files/stat", { path });
      if (entry.modifiedAt === at) answer = await this.ctx.api.get<TextAnswer>("/api/files/text", { path, maxBytes: MAX_READ_BYTES });
    } catch {
      return; // the next look at the file says what became of it
    }
    if (!this.tabs.includes(tab) || tab.path !== path || tab.phase !== "ready") return;
    tab.modifiedAt = at;
    if (!answer || answer.encoding === "binary") {
      // It changed again since.
      this.lookAgain(tab);
      return;
    }
    const loaded = loadText(answer.content);
    if (tab.eol === tab.savedEol) tab.eol = loaded.eol;
    if (tab.bom === tab.savedBom) tab.bom = loaded.bom;
    const clean = tab.area.value === tab.saved;
    this.holds(tab, loaded.text, at);
    if (clean && tab.area.value !== loaded.text) this.renew(tab);
    tab.savedEol = loaded.eol;
    tab.savedBom = loaded.bom;
    tab.size = entry.size;
    tab.lastRead = Date.now();
    tab.server = "current";
    if (tab.notice?.kind === "changed") tab.notice = this.infoNotice(tab);
    this.settle(tab);
  }

  /** The file has another text than the one here, which nobody changed. */
  private renew(tab: Tab): void {
    this.setText(tab, tab.saved, true);
    if (tab.files.some((file) => file.of > tab.fileAt)) {
      // An older copy was put in its place: what all share is a change of the later file.
      tab.files = [];
      tab.share?.moved();
      this.shareTab(tab);
    } else tab.share?.fresh();
  }

  /** The file holds `text` since `at`. Another device may come back with changes of what it was before. */
  private holds(tab: Tab, text: string, at: number): void {
    if (tab.fileAt > 0 && at !== tab.fileAt) {
      tab.files.push({ of: tab.fileAt, text: tab.saved });
      let size = tab.files.reduce((sum, file) => sum + file.text.length, 0);
      while (tab.files.length > MAX_FILES || size > MAX_FILES_TEXT) size -= tab.files.shift()?.text.length ?? 0;
    }
    tab.saved = text;
    tab.fileAt = at;
  }

  /** What the file holds is known anew: is there still something to save? */
  private settle(tab: Tab): void {
    tab.doubted = false;
    tab.dirty = this.differs(tab);
    tab.share?.settled();
    if (!tab.dirty) {
      tab.origin = null;
      this.dropDraft(tab);
    } else this.writeDraft(tab);
    this.drawTab(tab);
    if (tab !== this.active) return;
    this.drawNotice();
    this.drawStatus();
    this.find.refresh();
  }

  private addFileTab(path: string, line: number | null): Tab {
    const open = this.tabs.find((t) => t.path === path);
    if (open) {
      if (line) open.line = line;
      return open;
    }
    const tab = this.makeTab(path, 0, "");
    tab.line = line;
    void this.read(tab);
    return tab;
  }

  /** Open `path` in a tab (or the tab it is in) and show it. */
  async openPath(path: string, line: number | null): Promise<void> {
    const open = this.tabs.find((t) => t.path === path);
    if (open) {
      this.show(open);
      if (line) {
        if (open.phase === "ready") this.goToLine(open, line);
        else open.line = line;
      }
      return;
    }
    // A fresh, empty Untitled tab gives its place to the file, as in Windows.
    const blank = this.tabs.length === 1 && this.tabs[0]?.path === null && !this.tabs[0].dirty ? this.tabs[0] : null;
    const tab = this.addFileTab(path, line);
    this.show(tab);
    if (blank) this.dropTab(blank);
  }

  // ------------------------------------------------------------ reading

  private async read(tab: Tab, quiet = false): Promise<void> {
    const path = tab.path;
    if (!path) return;
    if (!quiet) {
      tab.phase = "loading";
      if (tab === this.active) this.drawPage();
    }
    try {
      const entry = await this.ctx.api.get<FileEntry>("/api/files/stat", { path });
      if (!this.tabs.includes(tab) || tab.path !== path) return;
      if (entry.kind === "dir") {
        // A folder: File Station shows it.
        this.ctx.openApp("files", { path });
        this.dropTab(tab);
        if (this.tabs.length === 0) this.ctx.window.close();
        return;
      }
      const answer = await this.ctx.api.get<TextAnswer>("/api/files/text", { path, maxBytes: MAX_READ_BYTES });
      if (!this.tabs.includes(tab) || tab.path !== path) return;
      if (quiet && tab.phase === "ready" && tab.dirty) {
        // Somebody typed meanwhile: the file changed under these words.
        this.lookAgain(tab);
        return;
      }
      tab.size = entry.size;
      tab.writable = entry.writable;
      tab.modifiedAt = entry.modifiedAt;
      tab.lastRead = Date.now();
      tab.server = "current";
      if (answer.encoding === "binary") {
        tab.phase = "binary";
        tab.area.value = "";
        this.afterRead(tab);
        return;
      }
      const loaded = loadText(answer.content);
      const wasReady = tab.phase === "ready";
      tab.truncated = answer.truncated;
      tab.lossy = loaded.lossy;
      this.holds(tab, loaded.text, entry.modifiedAt);
      tab.savedEol = loaded.eol;
      tab.savedBom = loaded.bom;
      if (!tab.dirty || !wasReady) {
        tab.eol = loaded.eol;
        tab.bom = loaded.bom;
        if (wasReady) this.renew(tab);
        else this.setText(tab, loaded.text, false);
        tab.indent = detectIndent(loaded.text, baseName(path));
        tab.dirty = false;
      }
      tab.phase = "ready";
      // (It may be read-only now, or no longer.)
      if (wasReady && Boolean(tab.share) === this.readOnly(tab)) this.shareTab(tab);
      this.afterRead(tab);
      if (tab.line) {
        const line = tab.line;
        tab.line = null;
        this.goToLine(tab, line);
      } else if (tab.caret !== null) {
        tab.area.setSelectionRange(tab.caret, tab.caret);
        tab.caret = null;
      }
      // The text shows at once; changes kept from before follow, and those others make now.
      if (!wasReady) void this.offerDraft(tab).then(() => this.shareTab(tab));
    } catch (error) {
      if (!this.tabs.includes(tab) || tab.path !== path) return;
      if (quiet && tab.phase === "ready") {
        if (error instanceof ApiError && error.status === 404) this.markGone(tab);
        return;
      }
      tab.phase = error instanceof ApiError && error.status === 404 ? "missing" : "failed";
      tab.failure = errorMessage(error);
      this.afterRead(tab);
    }
  }

  private afterRead(tab: Tab): void {
    tab.notice = tab.notice?.kind === "draft" ? tab.notice : this.infoNotice(tab);
    this.applyArea(tab);
    this.drawTab(tab);
    if (tab === this.active) {
      this.drawPage();
      this.drawNotice();
      this.drawStatus();
      this.find.refresh();
    }
  }

  /** Put `text` in the tab, keeping the caret and the scroll (and the end of a log in view). */
  private setText(tab: Tab, text: string, keepPlace: boolean): void {
    const area = tab.area;
    if (area.value === text) {
      tab.before = text;
      return;
    }
    if (!keepPlace) {
      // A file opens at its start, as in Windows Notepad.
      this.fill(tab, text);
      area.setSelectionRange(0, 0);
      area.scrollTop = 0;
      return;
    }
    const atEnd = area.scrollTop + area.clientHeight >= area.scrollHeight - 4;
    const { selectionStart, selectionEnd, scrollTop, scrollLeft } = area;
    this.fill(tab, text);
    area.setSelectionRange(Math.min(selectionStart, text.length), Math.min(selectionEnd, text.length));
    area.scrollTop = atEnd ? area.scrollHeight : scrollTop;
    area.scrollLeft = scrollLeft;
  }

  /** Unsaved changes of this file kept from before. */
  private async offerDraft(tab: Tab): Promise<void> {
    const key = tab.key;
    const draft = await this.drafts.get(key);
    if (!draft || !this.tabs.includes(tab) || tab.key !== key || tab.phase !== "ready") return;
    // (Or another screen had these words too, and saved them.)
    const theirs = draft.origin?.all && draft.base !== tab.modifiedAt && hasAll(tab.saved, draft.text);
    if (theirs || (draft.text === tab.saved && draft.eol === tab.savedEol && draft.bom === tab.savedBom)) {
      if (!tab.dirty) void this.drafts.drop(key);
      return;
    }
    if (this.readOnly(tab) && !tab.lossy) return;
    if (draft.base === tab.modifiedAt && !tab.dirty) {
      // The file is as it was when the changes were made: carry on with them.
      tab.eol = draft.eol;
      tab.bom = draft.bom;
      tab.unlocked = tab.lossy;
      tab.origin = draft.origin ? { text: draft.text, ...draft.origin } : null;
      this.setText(tab, draft.text, true);
      tab.dirty = this.differs(tab);
      tab.notice = this.infoNotice(tab);
    } else {
      const after = draft.base === tab.modifiedAt ? "" : " The file itself changed since then.";
      tab.notice = {
        kind: "draft",
        text: `Unsaved changes from ${relativeTime(draft.at)} are kept for this file.${after}`,
        actions: [
          { label: "Restore my changes", primary: true, run: () => this.restoreDraft(tab, draft) },
          { label: "Discard", run: () => this.discardDraft(tab) },
        ],
      };
    }
    this.afterRead(tab);
  }

  private restoreDraft(tab: Tab, draft: Draft): void {
    tab.unlocked = tab.lossy;
    tab.notice = this.infoNotice(tab);
    tab.eol = draft.eol;
    tab.bom = draft.bom;
    this.applyArea(tab);
    this.edit(0, tab.area.value.length, draft.text, tab);
    this.drawNotice();
  }

  private discardDraft(tab: Tab): void {
    void this.drafts.drop(tab.key);
    tab.notice = this.infoNotice(tab);
    this.drawNotice();
  }

  // ----------------------------------------------------------- read-only

  private readOnly(tab: Tab): boolean {
    if (tab.phase !== "ready") return true;
    if (tab.path === null) return false;
    return tab.truncated || !tab.writable || (tab.lossy && !tab.unlocked);
  }

  private infoNotice(tab: Tab): Notice | null {
    if (tab.phase !== "ready" || tab.path === null) return null;
    if (tab.truncated) {
      return {
        kind: "info",
        text: `Notepad shows the first ${formatBytes(MAX_READ_BYTES)} of this ${formatBytes(tab.size)} file, read-only.`,
        actions: [{ label: "Download the whole file", run: () => this.download(tab) }],
      };
    }
    if (!tab.writable) {
      return {
        kind: "info",
        text: "Read-only: your account may read this file. Save as keeps a copy of your own.",
        actions: [{ label: "Save as…", run: () => void this.saveAs(tab) }],
      };
    }
    if (tab.lossy && !tab.unlocked) {
      return {
        kind: "info",
        text: "Some bytes of this file are outside UTF-8 and show as �. It opens read-only so they stay as they are.",
        actions: [{ label: "Edit anyway", run: () => this.unlock(tab) }],
      };
    }
    return null;
  }

  private unlock(tab: Tab): void {
    tab.unlocked = true;
    tab.notice = {
      kind: "info",
      text: "Saving writes � in place of the bytes outside UTF-8.",
      actions: [],
    };
    this.applyArea(tab);
    this.shareTab(tab);
    this.drawNotice();
    this.drawStatus();
    this.find.refresh();
    tab.area.focus();
  }

  // ---------------------------------------------------------------- view

  private show(tab: Tab | null): void {
    if (this.active && this.active !== tab) this.active.area.classList.add("hidden");
    this.active = tab;
    for (const t of this.tabs) this.drawTab(t);
    if (tab) {
      tab.button.scrollIntoView({ block: "nearest", inline: "nearest" });
      this.ctx.setTitle(`${this.tabName(tab)} — Notepad`);
      if (tab.path && this.inServer(tab.path) && Date.now() - tab.lastRead > SERVER_LOOK_MS) this.lookAgain(tab);
    } else {
      this.ctx.setTitle("Notepad");
    }
    this.drawPage();
    this.drawNotice();
    this.drawStatus();
    this.find.refresh();
    this.remember();
    if (tab?.phase === "ready" && !this.disposed) {
      window.setTimeout(() => {
        if (this.active === tab && !this.disposed && !this.ctx.root.querySelector(".np-find:focus-within, .np-pop")) tab.area.focus({ preventScroll: true });
      }, 0);
    }
  }

  private tabName(tab: Tab): string {
    if (tab.path) return baseName(tab.path);
    return tab.area.dataset.name || untitledName(tab.untitled);
  }

  private drawTab(tab: Tab): void {
    const on = tab === this.active;
    tab.button.classList.toggle("is-active", on);
    tab.button.classList.toggle("is-dirty", tab.dirty);
    tab.button.classList.toggle("is-server", Boolean(tab.path && this.inServer(tab.path)));
    tab.button.setAttribute("aria-selected", String(on));
    tab.button.tabIndex = on ? 0 : -1;
    tab.button.title = (tab.path ?? this.tabName(tab)) + (tab.dirty ? " (unsaved)" : "");
    const name = tab.button.querySelector<HTMLElement>(".np-tab-name");
    if (name) name.textContent = this.tabName(tab);
    tab.button.querySelector(".np-tab-close")?.setAttribute("aria-label", `Close ${this.tabName(tab)}`);
    if (on) this.ctx.setTitle(`${this.tabName(tab)} — Notepad`);
  }

  /** The text box, or what stands in for it (reading, not text, gone). */
  private drawPage(): void {
    const tab = this.active;
    for (const t of this.tabs) t.area.classList.toggle("hidden", t !== tab || t.phase !== "ready");
    if (!tab || tab.phase === "ready") {
      this.stateEl.classList.add("hidden");
      this.stateEl.replaceChildren();
      return;
    }
    this.stateEl.classList.remove("hidden");
    this.stateEl.dataset.phase = tab.phase;
    const name = this.tabName(tab);
    const button = (label: string, run: () => void, primary = false) => {
      const b = h("button", { class: `btn btn-sm${primary ? " btn-primary" : ""}`, type: "button" }, label);
      b.addEventListener("click", run);
      return b;
    };
    if (tab.phase === "loading") {
      this.stateEl.replaceChildren(
        h("div", { class: "np-skeleton", ariaLabel: `Opening ${name}`, role: "status" }, ...[72, 54, 88, 40, 66, 80, 32].map((w) => h("span", { style: `width:${w}%` }))),
      );
      return;
    }
    const lines: Record<Exclude<Phase, "loading" | "ready">, [string, string, string]> = {
      binary: ["file", `${name} holds binary data`, "Notepad shows text. File Station can download this file or open it with another app."],
      missing: ["folder", `${name} was moved or deleted`, tab.path ? `It was at ${tab.path}.` : ""],
      failed: ["warning", `${name} did not open`, tab.failure],
    };
    const [icon, title, detail] = lines[tab.phase];
    const actions = h("div", { class: "np-state-actions" });
    if (tab.phase === "failed") actions.append(button("Try again", () => void this.read(tab), true));
    if (tab.path) actions.append(button("Show in File Station", () => this.reveal(tab), tab.phase !== "failed"));
    if (tab.phase === "binary") actions.append(button("Download", () => this.download(tab)));
    actions.append(button("Close tab", () => void this.closeTab(tab)));
    this.stateEl.replaceChildren(
      h("div", { class: "np-state-card" }, h("span", { class: "np-state-icon" }, iconSvg(icon, 22)), h("h2", {}, title), detail ? h("p", {}, detail) : "", actions),
    );
  }

  private drawNotice(): void {
    const notice = this.active?.notice ?? null;
    this.noticeEl.classList.toggle("hidden", !notice);
    if (!notice) {
      this.noticeEl.replaceChildren();
      return;
    }
    this.noticeEl.className = `np-notice is-${notice.kind}`;
    const icon = notice.kind === "info" ? "lock" : notice.kind === "draft" ? "restore" : "warning";
    this.noticeEl.replaceChildren(
      iconSvg(icon, 14),
      h("span", { class: "np-notice-text" }, notice.text),
      ...notice.actions.map((action) => {
        const b = h("button", { class: `btn btn-sm${action.primary ? " btn-primary" : ""}`, type: "button" }, action.label);
        b.addEventListener("click", () => action.run());
        return b;
      }),
    );
  }

  /** The text box's attributes for its tab and the settings. */
  private applyArea(tab: Tab): void {
    const area = tab.area;
    area.readOnly = this.readOnly(tab);
    area.setAttribute("wrap", this.prefs.wrap ? "soft" : "off");
    const ext = tab.path ? baseName(tab.path).toLowerCase().split(".").pop() ?? "" : "txt";
    area.spellcheck = this.prefs.spell && (tab.path === null || PROSE.has(ext));
    area.setAttribute("aria-label", this.tabName(tab));
    area.setAttribute("aria-readonly", String(area.readOnly));
  }

  private applyPrefs(): void {
    const root = this.ctx.root;
    const size = (this.prefs.size * this.prefs.zoom) / 100;
    root.style.setProperty("--np-size", `${size}px`);
    root.dataset.font = this.prefs.font;
    root.classList.toggle("np-nowrap", !this.prefs.wrap);
    root.classList.toggle("np-nostatus", !this.prefs.statusBar);
    for (const tab of this.tabs) this.applyArea(tab);
    this.drawStatus();
    this.find.refresh();
  }

  private setPrefs(next: Prefs): void {
    this.prefs = {
      ...next,
      zoom: clamp(Math.round(next.zoom / 10) * 10, MIN_ZOOM, MAX_ZOOM),
      size: clamp(Math.round(next.size), MIN_SIZE, MAX_SIZE),
    };
    accountPrefs.setItem(PREFS_KEY, JSON.stringify(this.prefs));
    this.applyPrefs();
  }

  // ---------------------------------------------------------- status bar

  /** Paint the status bar once the current event is handled (several asks, one paint). */
  private drawStatus(): void {
    if (this.statusFrame) return;
    // A timer, not an animation frame: those wait while the page is hidden.
    this.statusFrame = window.setTimeout(() => {
      this.statusFrame = 0;
      this.paintStatus();
    }, 0);
  }

  private paintStatus(): void {
    if (this.disposed) return;
    const tab = this.active;
    const ready = tab?.phase === "ready";
    this.drawPlace(tab);
    this.posEl.classList.toggle("hidden", !ready);
    this.charsEl.classList.toggle("hidden", !ready);
    this.eolEl.classList.toggle("hidden", !ready);
    this.encodingEl.classList.toggle("hidden", !ready);
    this.zoomEl.textContent = `${this.prefs.zoom}%`;
    if (!tab || !ready) return;
    const area = tab.area;
    const text = area.value;
    const { line, column } = lineAndColumn(text, area.selectionEnd);
    this.posEl.textContent = `Ln ${numbers.format(line)}, Col ${numbers.format(column)}`;
    window.clearTimeout(this.countTimer);
    const count = () => {
      const all = characterCount(area.value);
      const picked = area.selectionEnd > area.selectionStart ? characterCount(area.value.slice(area.selectionStart, area.selectionEnd)) : 0;
      this.charsEl.textContent = picked ? `${numbers.format(picked)} of ${numbers.format(all)} characters` : `${numbers.format(all)} ${all === 1 ? "character" : "characters"}`;
    };
    // Counting a few megabytes on every key would slow typing down.
    if (text.length > 400_000) this.countTimer = window.setTimeout(count, 300);
    else count();
    this.eolEl.textContent = EOL_LABEL[tab.eol];
    this.encodingEl.textContent = tab.bom ? "UTF-8 with BOM" : "UTF-8";
    this.encodingEl.disabled = this.readOnly(tab);
    this.eolEl.disabled = this.readOnly(tab);
  }

  /** Where the file lives, and whether the server's copy is the one shown. */
  private drawPlace(tab: Tab | null): void {
    const el = this.placeEl;
    el.classList.toggle("hidden", !tab);
    if (!tab) return;
    let icon = "file";
    let label = "New document";
    let kind = "new";
    if (tab.path) {
      const root = rootOf(tab.path, this.roots);
      kind = root?.kind ?? "home";
      icon = kind === "server" ? "shield" : kind === "share" ? "users" : "home";
      label = kind === "server" ? "Server · root" : kind === "share" ? (root?.name ?? "Shared") : "Home";
    }
    const sync = tab.path === null ? null : tab.server;
    el.dataset.kind = kind;
    el.dataset.sync = sync ?? "none";
    const live = sync === "gone" ? "Moved or deleted" : sync === "changed" ? "Changed by someone else" : "Up to date";
    el.title = tab.path ? `${tab.path}\n${live}. Show in File Station.` : "Saved nowhere yet: Save picks a place.";
    el.setAttribute("aria-label", tab.path ? `${label}, ${tab.path}. ${live}. Show in File Station` : "New document, saved nowhere yet");
    el.replaceChildren(iconSvg(icon, 13), h("span", { class: "np-place-label" }, label), sync ? h("span", { class: "np-live", ariaHidden: true }) : "");
  }

  /** A short word in the status bar ("Saved", "3 replaced"). */
  private say(text: string): void {
    this.sayEl.textContent = text;
    this.sayEl.classList.add("is-on");
    window.clearTimeout(this.sayTimer);
    this.sayTimer = window.setTimeout(() => {
      this.sayEl.classList.remove("is-on");
    }, 2600);
  }

  /** The live dot's pulse: the server's copy changed and the text followed. */
  private pulse(tab: Tab): void {
    if (tab !== this.active) {
      tab.button.classList.remove("is-flash");
      void tab.button.offsetWidth;
      tab.button.classList.add("is-flash");
      return;
    }
    this.placeEl.classList.remove("is-pulse");
    void this.placeEl.offsetWidth;
    this.placeEl.classList.add("is-pulse");
  }

  // ------------------------------------------------------------ editing

  private wireArea(tab: Tab): void {
    const area = tab.area;
    area.addEventListener("beforeinput", (event) => {
      // Undo from the browser's own menu.
      if (!tab.mixed || !/^history(Undo|Redo)$/.test(event.inputType)) return;
      event.preventDefault();
      this.step(tab, event.inputType === "historyUndo" ? "undo" : "redo");
    });
    area.addEventListener("input", () => {
      this.keepStep(tab);
      tab.dirty = this.differs(tab);
      this.drawTab(tab);
      this.keepDraft(tab);
      this.drawStatus();
      this.find.refresh();
    });
    for (const kind of ["keyup", "mouseup", "focus"]) area.addEventListener(kind, () => this.drawStatus());
    area.addEventListener("keydown", (event) => this.onAreaKey(tab, event));
  }

  /** What was typed here can be taken back, also once others typed. */
  private keepStep(tab: Tab): void {
    const now = tab.area.value;
    if (tab.theirs) tab.theirs = false;
    else {
      tab.typedAt = Date.now();
      tab.givenUp = null;
      if (tab.origin) tab.origin = { ...tab.origin, all: false };
      if (now.length > MAX_STEPS_TEXT) tab.steps.clear();
      else tab.steps.mine(tab.before, spliceBetween(tab.before, now));
    }
    tab.before = now;
  }

  /** Undo or redo among others: one's own words. */
  private step(tab: Tab, action: "undo" | "redo"): void {
    const area = tab.area;
    const splices = area.readOnly ? null : tab.steps[action](area.value);
    if (!splices) return;
    for (const { at, del, ins } of splices) {
      area.setRangeText(ins, at, at + del, "preserve");
      area.setSelectionRange(at + ins.length, at + ins.length);
    }
    tab.before = area.value;
    tab.typedAt = Date.now();
    tab.givenUp = null;
    area.dispatchEvent(new Event("input", { bubbles: true }));
    tab.share?.typed();
  }

  private differs(tab: Tab): boolean {
    if (tab.path === null) return tab.area.value !== "";
    return tab.eol !== tab.savedEol || tab.bom !== tab.savedBom || tab.area.value !== tab.saved;
  }

  private onAreaKey(tab: Tab, event: KeyboardEvent): void {
    if (event.key === "Escape") {
      // Escape, then Tab: the keyboard leaves the text (Tab alone indents).
      this.escaped = true;
      if (this.find.isOpen()) {
        event.preventDefault();
        this.find.close(true);
      }
      return;
    }
    if (event.key === "Tab" && !event.shiftKey && !event.ctrlKey && !event.metaKey && !event.altKey) {
      if (this.escaped || tab.area.readOnly) {
        this.escaped = false;
        return;
      }
      event.preventDefault();
      const { column } = lineAndColumn(tab.area.value, tab.area.selectionStart);
      this.edit(tab.area.selectionStart, tab.area.selectionEnd, indentText(tab.indent, column), tab);
      return;
    }
    this.escaped = false;
    const undo = /^[zy]$/i.test(event.key) && (event.ctrlKey || event.metaKey) && !event.altKey;
    if (undo && tab.mixed) {
      event.preventDefault();
      this.step(tab, event.key.toLowerCase() === "y" || event.shiftKey ? "redo" : "undo");
      return;
    }
    if (event.key === "F5" && !event.ctrlKey && !event.metaKey && !event.shiftKey && !event.altKey) {
      event.preventDefault();
      if (!tab.area.readOnly) this.edit(tab.area.selectionStart, tab.area.selectionEnd, timeAndDate(new Date()), tab);
    }
  }

  /**
   * Put `text` over start..end of the tab's text as one step Undo takes
   * back, the keyboard staying where it was.
   */
  private edit(start: number, end: number, text: string, tab: Tab | null = this.active): void {
    if (!tab || tab.area.readOnly) return;
    const area = tab.area;
    const had = document.activeElement as HTMLElement | null;
    area.focus({ preventScroll: true });
    area.setSelectionRange(start, end);
    let done = false;
    try {
      done = text === "" ? (start === end ? true : document.execCommand("delete")) : document.execCommand("insertText", false, text);
    } catch {
      done = false;
    }
    if (!done) {
      area.setRangeText(text, start, end, "end");
      area.dispatchEvent(new Event("input", { bubbles: true }));
      tab.share?.typed();
    }
    if (had && had !== area && had.isConnected && this.ctx.root.contains(had)) had.focus({ preventScroll: true });
  }

  private keepDraft(tab: Tab): void {
    window.clearTimeout(tab.draftTimer);
    tab.draftTimer = window.setTimeout(() => this.writeDraft(tab), 700);
  }

  private writeDraft(tab: Tab): void {
    window.clearTimeout(tab.draftTimer);
    tab.draftTimer = undefined;
    if (tab.phase !== "ready") return;
    if (!tab.dirty) {
      this.dropDraft(tab);
      return;
    }
    const origin = tab.share ? tab.share.origin() : tab.origin;
    void this.drafts.put({
      id: tab.key,
      text: tab.area.value,
      eol: tab.eol,
      bom: tab.bom,
      base: tab.modifiedAt,
      at: Date.now(),
      untitled: tab.untitled || undefined,
      ...(origin ? { origin } : {}),
    });
  }

  /** Nothing is kept of the tab's words, also not what was typed a moment ago. */
  private dropDraft(tab: Tab): void {
    window.clearTimeout(tab.draftTimer);
    tab.draftTimer = undefined;
    void this.drafts.drop(tab.key);
  }

  private goToLine(tab: Tab, line: number): void {
    const area = tab.area;
    const offset = lineStart(area.value, line);
    area.focus({ preventScroll: true });
    area.setSelectionRange(offset, offset);
    const box = textBox(area, offset, offset);
    if (box) scrollToBox(area, box);
    this.drawStatus();
  }

  private async askGoTo(): Promise<void> {
    const tab = this.active;
    if (!tab || tab.phase !== "ready") return;
    const last = lineCount(tab.area.value);
    const now = lineAndColumn(tab.area.value, tab.area.selectionEnd).line;
    const answer = await promptDialog({
      within: this.ctx.root,
      title: "Go to line",
      label: `Line number (1 to ${numbers.format(last)})`,
      value: String(now),
      type: "number",
      confirmLabel: "Go to",
      validate: (value) => {
        const n = Number(value);
        return Number.isInteger(n) && n >= 1 && n <= last ? null : `Type a line from 1 to ${numbers.format(last)}.`;
      },
    });
    if (answer !== null && this.active === tab) this.goToLine(tab, Number(answer));
  }

  private setEol(tab: Tab, eol: Eol): void {
    if (this.readOnly(tab) || tab.eol === eol) return;
    tab.eol = eol;
    tab.dirty = this.differs(tab);
    this.drawTab(tab);
    this.keepDraft(tab);
    this.drawStatus();
  }

  private setBom(tab: Tab, bom: boolean): void {
    if (this.readOnly(tab) || tab.bom === bom) return;
    tab.bom = bom;
    tab.dirty = this.differs(tab);
    this.drawTab(tab);
    this.keepDraft(tab);
    this.drawStatus();
  }

  private zoom(step: number | null): void {
    this.setPrefs({ ...this.prefs, zoom: step === null ? 100 : this.prefs.zoom + step });
    this.say(`Zoom ${this.prefs.zoom}%`);
  }

  // ------------------------------------------------------------- saving

  /** Write `content` to `path` (UTF-8), over what is there. */
  private writeFile(path: string, content: string): Promise<FileEntry> {
    const name = baseName(path);
    return this.ctx.api.upload(parentOf(path), new File([content], name, { type: "application/octet-stream" }), { name, overwrite: true });
  }

  /** Save the tab where it is; new documents and read-only files ask where. */
  async save(tab: Tab | null = this.active): Promise<boolean> {
    if (!tab || tab.phase !== "ready") return false;
    const { path } = tab;
    if (path === null || this.readOnly(tab)) return this.saveAs(tab);
    return this.keeping(tab, () => this.saveTo(tab, path));
  }

  private async saveTo(tab: Tab, path: string): Promise<boolean> {
    if (!tab.dirty && tab.server === "current") {
      this.say("Saved");
      return true;
    }
    try {
      // The others have every word of it before they hear that it is saved.
      await tab.share?.sent();
      const now = await this.ctx.api.get<FileEntry>("/api/files/stat", { path }).catch(() => null);
      if (now && tab.modifiedAt < now.modifiedAt && tab.share?.live) {
        // Saved on another screen a moment ago: that one says so.
        for (let i = 0; i < SAID_MS / 50 && tab.modifiedAt < now.modifiedAt; i += 1) await new Promise((resolve) => window.setTimeout(resolve, 50));
        if (!this.tabs.includes(tab) || tab.path !== path) return false;
        if (!tab.dirty && tab.modifiedAt === now.modifiedAt) {
          this.say("Saved");
          return true;
        }
      }
      if (now && tab.modifiedAt && now.modifiedAt !== tab.modifiedAt) {
        const mine = await confirmDialog({
          within: this.ctx.root,
          title: `${baseName(path)} changed since you opened it`,
          message: "Someone (or RAST AI, or a program) changed this file after Notepad read it. Save yours over it, or keep theirs and look at it first?",
          confirmLabel: "Save mine",
          cancelLabel: "Keep theirs",
          danger: true,
        });
        if (!mine) {
          this.markChanged(tab, now.modifiedAt);
          return false;
        }
      }
      const text = tab.area.value;
      const over = tab.share?.saving();
      try {
        this.afterSave(tab, text, await this.writeFile(path, fileText(text, tab.eol, tab.bom)));
      } finally {
        over?.();
      }
      this.say("Saved");
      return true;
    } catch (error) {
      this.ctx.toast.error(`${baseName(path)}: ${errorMessage(error)}`);
      return false;
    }
  }

  async saveAs(tab: Tab | null = this.active): Promise<boolean> {
    if (!tab || tab.phase !== "ready") return false;
    return this.keeping(tab, () => this.saveSomewhere(tab));
  }

  private async saveSomewhere(tab: Tab): Promise<boolean> {
    const name = tab.path ? baseName(tab.path) : tab.area.dataset.name || `${untitledName(tab.untitled)}.txt`;
    const startPath = tab.path ? parentOf(tab.path) : (this.lastFolder() ?? undefined);
    const path = await pickSave(this.ctx, { title: "Save as", name, startPath });
    if (!path || !this.tabs.includes(tab)) return false;
    try {
      const text = tab.area.value;
      const entry = await this.writeFile(path, fileText(text, tab.eol, tab.bom));
      const oldKey = tab.key;
      // Another tab on that file shows what is there now: this one.
      const other = this.tabs.find((t) => t !== tab && t.path === path);
      if (other && !other.dirty) this.dropTab(other);
      // The others show the file from now on.
      if (tab.key !== `f:${path}`) tab.share?.moved();
      this.noteOpened(path);
      tab.path = path;
      tab.key = `f:${path}`;
      tab.untitled = 0;
      tab.draftId = "";
      delete tab.area.dataset.name;
      tab.fileAt = 0;
      tab.files = [];
      tab.writable = true;
      tab.truncated = false;
      tab.lossy = false;
      tab.unlocked = false;
      void this.drafts.drop(oldKey);
      this.afterSave(tab, text, entry);
      this.shareTab(tab);
      this.say("Saved");
      return true;
    } catch (error) {
      this.ctx.toast.error(`${baseName(path)}: ${errorMessage(error)}`);
      return false;
    }
  }

  private afterSave(tab: Tab, text: string, entry: FileEntry): void {
    this.holds(tab, text, entry.modifiedAt);
    tab.savedEol = tab.eol;
    tab.savedBom = tab.bom;
    tab.modifiedAt = entry.modifiedAt;
    tab.size = entry.size;
    tab.lastRead = Date.now();
    tab.server = "current";
    tab.savedAt = entry.modifiedAt;
    tab.notice = this.infoNotice(tab);
    this.applyArea(tab);
    this.settle(tab);
    // The other pages know by it that it was this window.
    this.remember();
  }

  private async saveAll(): Promise<void> {
    for (const tab of this.tabs.filter((t) => t.dirty)) {
      this.show(tab);
      if (!(await this.save(tab))) return;
    }
  }

  private lastFolder(): string | null {
    const file = [this.active, ...this.tabs].find((t) => t?.path);
    return file?.path ? parentOf(file.path) : null;
  }

  // ------------------------------------------------------- live changes

  private markChanged(tab: Tab, modifiedAt: number): void {
    tab.server = "changed";
    tab.notice = {
      kind: "changed",
      text: "Someone or something else changed this file while you were editing it here.",
      actions: [
        { label: "Show theirs", run: () => void this.takeTheirs(tab) },
        { label: "Keep mine", primary: true, run: () => this.keepMine(tab, modifiedAt) },
      ],
    };
    if (tab === this.active) {
      this.drawNotice();
      this.drawStatus();
    }
  }

  private markGone(tab: Tab): void {
    if (tab.server === "gone") return;
    tab.server = "gone";
    tab.notice = {
      kind: "gone",
      text: "This file was moved or deleted. Save here writes your text back in its place.",
      actions: [
        { label: "Save here", primary: true, run: () => void this.saveGone(tab) },
        { label: "Close tab", run: () => void this.closeTab(tab) },
      ],
    };
    this.drawTab(tab);
    if (tab === this.active) {
      this.drawNotice();
      this.drawStatus();
    }
  }

  private async saveGone(tab: Tab): Promise<void> {
    tab.modifiedAt = 0;
    tab.writable = true;
    if (await this.save(tab)) this.say("Saved");
  }

  private async takeTheirs(tab: Tab): Promise<void> {
    const back = this.backToFile(tab);
    tab.share?.dropped();
    await back;
  }

  /** The tab shows the file as it is, without the changes made here: at once as it was read last, then as it is now. */
  private async backToFile(tab: Tab): Promise<void> {
    tab.dirty = false;
    tab.notice = null;
    this.dropDraft(tab);
    tab.eol = tab.savedEol;
    tab.bom = tab.savedBom;
    this.setText(tab, tab.saved, true);
    await this.read(tab, true);
    this.drawTab(tab);
    this.pulse(tab);
  }

  private keepMine(tab: Tab, modifiedAt: number): void {
    tab.modifiedAt = modifiedAt;
    tab.server = "current";
    tab.notice = this.infoNotice(tab);
    this.drawNotice();
    this.drawStatus();
  }

  /** Something changed where the tab's file is: look at it again. */
  private lookAgain(tab: Tab): void {
    if (!tab.path || tab.phase === "loading") return;
    if (tab.checking) {
      tab.again = true;
      return;
    }
    tab.checking = true;
    void this.look(tab).finally(() => {
      tab.checking = false;
      if (tab.again && this.tabs.includes(tab)) {
        tab.again = false;
        this.lookAgain(tab);
      }
    });
  }

  private async look(tab: Tab): Promise<void> {
    const path = tab.path;
    if (!path) return;
    let entry: FileEntry | null = null;
    try {
      entry = await this.ctx.api.get<FileEntry>("/api/files/stat", { path });
    } catch (error) {
      if (error instanceof ApiError && error.status === 404 && this.tabs.includes(tab) && tab.path === path) {
        if (tab.phase === "ready") this.markGone(tab);
      }
      return;
    }
    if (!this.tabs.includes(tab) || tab.path !== path) return;
    if (tab.phase !== "ready") {
      // It was missing or did not open: it is there now.
      void this.read(tab);
      return;
    }
    if (tab.server === "gone") {
      tab.server = "current";
      tab.notice = this.infoNotice(tab);
      if (tab === this.active) this.drawNotice();
    }
    if (entry.modifiedAt === tab.modifiedAt && entry.writable === tab.writable) return;
    if (tab.dirty) {
      if (entry.modifiedAt === tab.modifiedAt || tab.server === "changed") return;
      if (tab.share?.live && !tab.doubted) {
        // Another page of this window may have saved it: that one says so.
        tab.doubted = true;
        window.setTimeout(() => {
          if (!this.disposed && this.tabs.includes(tab)) this.lookAgain(tab);
        }, SAID_MS);
        return;
      }
      tab.doubted = false;
      this.markChanged(tab, entry.modifiedAt);
      return;
    }
    tab.doubted = false;
    // Nothing unsaved here: show what is there now, at most every REREAD_MS.
    const wait = tab.lastRead + REREAD_MS - Date.now();
    if (wait > 0) {
      window.clearTimeout(tab.readTimer);
      tab.readTimer = window.setTimeout(() => this.lookAgain(tab), wait);
      return;
    }
    const before = tab.area.value;
    await this.read(tab, true);
    if (tab.area.value !== before) this.pulse(tab);
  }

  private onFileChanged(event: { op?: string; path?: string; paths?: string[] }): void {
    const changed = [event.path, ...(event.paths ?? [])].filter((p): p is string => typeof p === "string" && p.startsWith("/"));
    if (changed.length === 0) return;
    for (const tab of this.tabs) {
      if (!tab.path) continue;
      const folder = parentOf(tab.path);
      const hit = changed.some((p) => p === tab.path || p === folder || tab.path!.startsWith(`${p}/`));
      if (hit) this.lookAgain(tab);
    }
  }

  private inServer(path: string): boolean {
    return rootOf(path, this.roots)?.kind === "server";
  }

  // ------------------------------------------------------------- closing

  private async closeTab(tab: Tab): Promise<boolean> {
    if (tab.dirty && tab.phase === "ready") {
      this.show(tab);
      if (!(await this.keeping(tab, () => this.mayClose(tab)))) return false;
    } else if (tab.path === null) {
      this.dropDraft(tab);
    }
    if (!this.tabs.includes(tab)) return true;
    const last = this.tabs.length === 1;
    this.dropTab(tab);
    // Closing the last tab closes Notepad, as in Windows.
    if (last) this.ctx.window.close();
    return true;
  }

  /** What becomes of the words of a tab that is closed (false: it stays open). */
  private async mayClose(tab: Tab): Promise<boolean> {
    const answer = await this.askSave(tab);
    if (answer === "save") return this.save(tab);
    if (answer === "discard") {
      this.dropDraft(tab);
      tab.share?.dropped();
    }
    return answer === "discard";
  }

  /** Take a tab away (its words are saved or kept as a draft already). */
  private dropTab(tab: Tab): void {
    const at = this.tabs.indexOf(tab);
    if (at < 0) return;
    window.clearTimeout(tab.readTimer);
    if (tab.draftTimer !== undefined) this.writeDraft(tab);
    tab.share?.end();
    this.tabs.splice(at, 1);
    tab.button.remove();
    tab.area.remove();
    if (this.active === tab) {
      this.active = null;
      this.show(this.tabs[at] ?? this.tabs[at - 1] ?? null);
    } else {
      this.remember();
    }
  }

  private askSave(tab: Tab): Promise<"save" | "discard" | "cancel"> {
    return new Promise((resolve) => {
      let answer: "save" | "discard" | "cancel" = "cancel";
      modal({
        within: this.ctx.root,
        title: `Save changes to ${this.tabName(tab)}?`,
        body: h("p", {}, tab.path ? "Your changes here are kept until you save or discard them." : "This document is saved nowhere yet."),
        actions: [
          { label: "Discard changes", variant: "danger", onClick: () => void (answer = "discard") },
          { label: "Cancel", variant: "ghost", onClick: () => undefined },
          { label: "Save", variant: "primary", onClick: () => void (answer = "save") },
        ],
        onClose: () => resolve(answer),
      });
    });
  }

  private async closeTabs(list: Tab[]): Promise<void> {
    for (const tab of list) {
      if (!(await this.closeTab(tab))) return;
    }
  }

  // ------------------------------------------------------- other actions

  private async openDialog(): Promise<void> {
    const picked = await pickFiles(this.ctx, { title: "Open", confirmLabel: "Open", multiple: true, startPath: this.lastFolder() ?? undefined });
    for (const file of picked) {
      this.noteOpened(file.path);
      await this.openPath(file.path, null);
    }
  }

  /** The account's list of files opened last: File Station shows it too. */
  private noteOpened(path: string): void {
    if (path === "/server" || path.startsWith("/server/")) return;
    void this.ctx.api.post("/api/files/recents", { path }).catch(() => undefined);
  }

  private async openRecent(button: HTMLButtonElement): Promise<void> {
    let files: RecentFile[];
    try {
      files = (await this.ctx.api.get<{ items?: RecentFile[] }>("/api/files/recents")).items ?? [];
    } catch (error) {
      this.ctx.toast.error(errorMessage(error));
      return;
    }
    const items = recentTexts(files).map((file) => ({
      label: file.name,
      hint: parentOf(file.path) === "/" ? "Home" : parentOf(file.path),
      onClick: () => {
        this.noteOpened(file.path);
        void this.openPath(file.path, null);
      },
    }));
    if (items.length === 0) items.push({ label: "Files you open are listed here", hint: "", onClick: () => undefined });
    this.showMenu(button, items, "Recent files");
  }

  private reveal(tab: Tab): void {
    if (tab.path) this.ctx.openApp("files", revealParams(tab.path));
  }

  private download(tab: Tab): void {
    if (tab.path && !tab.dirty) {
      this.ctx.api.download(tab.path);
      return;
    }
    // What is in the tab, unsaved changes included.
    const name = tab.path ? baseName(tab.path) : `${this.tabName(tab)}.txt`;
    const url = URL.createObjectURL(new Blob([fileText(tab.area.value, tab.eol, tab.bom)], { type: "text/plain;charset=utf-8" }));
    const link = h("a", { class: "hidden" });
    link.href = url;
    link.download = name;
    document.body.append(link);
    link.click();
    link.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 10_000);
  }

  private askRastAi(): void {
    const tab = this.active;
    if (!tab || tab.phase !== "ready") return;
    const area = tab.area;
    const text = area.value;
    const start = area.selectionStart;
    const end = area.selectionEnd;
    // A new document is in no file RAST AI could read: its words go along.
    const [from, to] = end > start ? [start, end] : tab.path ? [0, 0] : [0, text.length];
    const selection = to > from ? { text: text.slice(from, to), from: lineAndColumn(text, from).line, to: lineAndColumn(text, to).line } : undefined;
    askAi(this.ctx, askAbout(tab.path, selection));
  }

  private async clipboard(action: "cut" | "copy" | "paste"): Promise<void> {
    const tab = this.active;
    if (!tab || tab.phase !== "ready") return;
    const area = tab.area;
    area.focus({ preventScroll: true });
    if (action === "paste") {
      try {
        const text = await navigator.clipboard.readText();
        this.edit(area.selectionStart, area.selectionEnd, text, tab);
      } catch {
        this.say("Paste with Ctrl+V");
      }
      return;
    }
    if (!document.execCommand(action)) this.say(action === "cut" ? "Cut with Ctrl+X" : "Copy with Ctrl+C");
  }

  private undoRedo(action: "undo" | "redo"): void {
    const tab = this.active;
    if (!tab || tab.phase !== "ready") return;
    tab.area.focus({ preventScroll: true });
    if (tab.mixed) this.step(tab, action);
    else document.execCommand(action);
  }

  private openFind(mode: "find" | "replace"): void {
    const tab = this.active;
    if (!tab || tab.phase !== "ready") return;
    const area = tab.area;
    this.find.open(mode, area.value.slice(area.selectionStart, area.selectionEnd));
  }

  // --------------------------------------------------------------- menus

  private menuItems(name: string): ContextMenuEntry[] {
    const tab = this.active;
    const ready = tab?.phase === "ready";
    const editable = Boolean(tab && ready && !this.readOnly(tab));
    const selected = Boolean(tab && ready && tab.area.selectionEnd > tab.area.selectionStart);
    if (name === "file") {
      return [
        { label: "New tab", shortcut: "Alt+N", onClick: () => this.newTab() },
        { label: "Open…", shortcut: "Ctrl+O", onClick: () => void this.openDialog() },
        { label: "Open recent…", onClick: () => void this.openRecent(this.menus[0]!) },
        "separator",
        { label: "Save", shortcut: "Ctrl+S", disabled: !ready, onClick: () => void this.save() },
        { label: "Save as…", shortcut: "Ctrl+Shift+S", disabled: !ready, onClick: () => void this.saveAs() },
        { label: "Save all", shortcut: "Ctrl+Alt+S", disabled: !this.tabs.some((t) => t.dirty), onClick: () => void this.saveAll() },
        "separator",
        { label: "Show in File Station", disabled: !tab?.path, onClick: () => tab && this.reveal(tab) },
        { label: "Download", disabled: !tab || (tab.phase !== "ready" && tab.phase !== "binary"), onClick: () => tab && this.download(tab) },
        "separator",
        { label: "Close tab", shortcut: "Alt+W", disabled: !tab, onClick: () => tab && void this.closeTab(tab) },
      ];
    }
    if (name === "edit") {
      const items: ContextMenuEntry[] = [
        { label: "Undo", shortcut: "Ctrl+Z", disabled: !editable, onClick: () => this.undoRedo("undo") },
        { label: "Redo", shortcut: "Ctrl+Y", disabled: !editable, onClick: () => this.undoRedo("redo") },
        "separator",
        { label: "Cut", shortcut: "Ctrl+X", disabled: !editable || !selected, onClick: () => void this.clipboard("cut") },
        { label: "Copy", shortcut: "Ctrl+C", disabled: !selected, onClick: () => void this.clipboard("copy") },
        { label: "Paste", shortcut: "Ctrl+V", disabled: !editable, onClick: () => void this.clipboard("paste") },
        { label: "Delete", shortcut: "Del", disabled: !editable || !selected, onClick: () => tab && this.edit(tab.area.selectionStart, tab.area.selectionEnd, "") },
        "separator",
        { label: "Find…", shortcut: "Ctrl+F", disabled: !ready, onClick: () => this.openFind("find") },
        { label: "Find next", shortcut: "F3", disabled: !ready, onClick: () => this.find.next(false) },
        { label: "Find previous", shortcut: "Shift+F3", disabled: !ready, onClick: () => this.find.next(true) },
        { label: "Replace…", shortcut: "Ctrl+H", disabled: !editable, onClick: () => this.openFind("replace") },
        { label: "Go to…", shortcut: "Ctrl+G", disabled: !ready, onClick: () => void this.askGoTo() },
        "separator",
        { label: "Select all", shortcut: "Ctrl+A", disabled: !ready, onClick: () => tab && (tab.area.focus(), tab.area.select()) },
        { label: "Time/Date", shortcut: "F5", disabled: !editable, onClick: () => tab && this.edit(tab.area.selectionStart, tab.area.selectionEnd, timeAndDate(new Date())) },
      ];
      if (canAskAi(this.ctx)) {
        items.push("separator", { label: selected ? "Ask RAST AI about the selection" : "Ask RAST AI about this file", icon: "sparkle", disabled: !ready, onClick: () => this.askRastAi() });
      }
      return items;
    }
    return [
      { label: "Zoom in", shortcut: "Ctrl+Plus", disabled: this.prefs.zoom >= MAX_ZOOM, onClick: () => this.zoom(10) },
      { label: "Zoom out", shortcut: "Ctrl+Minus", disabled: this.prefs.zoom <= MIN_ZOOM, onClick: () => this.zoom(-10) },
      { label: "Restore default zoom", shortcut: "Ctrl+0", onClick: () => this.zoom(null) },
      "separator",
      { label: "Status bar", checked: this.prefs.statusBar, onClick: () => this.setPrefs({ ...this.prefs, statusBar: !this.prefs.statusBar }) },
      { label: "Word wrap", checked: this.prefs.wrap, onClick: () => this.setPrefs({ ...this.prefs, wrap: !this.prefs.wrap }) },
    ];
  }

  private openMenu(button: HTMLButtonElement): void {
    this.showMenu(button, this.menuItems(button.dataset.menu ?? "file"), `${button.textContent ?? "Notepad"} menu`);
  }

  private showMenu(button: HTMLButtonElement, items: ContextMenuEntry[], label: string): void {
    this.closeMenu?.();
    button.setAttribute("aria-expanded", "true");
    button.classList.add("is-open");
    this.menuButton = button;
    // The menu closes itself on a choice, Escape or a click elsewhere.
    this.closeMenu = contextMenu(0, 0, items, {
      anchor: button,
      ariaLabel: label,
      onClose: () => {
        if (this.menuButton !== button) return;
        this.menuButton = null;
        this.closeMenu = null;
        button.setAttribute("aria-expanded", "false");
        button.classList.remove("is-open");
      },
    });
  }

  private statusMenu(anchor: HTMLElement, items: ContextMenuEntry[], label: string): void {
    contextMenu(0, 0, items, { anchor, ariaLabel: label });
  }

  // ------------------------------------------------------------ settings

  private toggleSettings(): void {
    if (this.closeSettings) {
      this.closeSettings();
      return;
    }
    const pop = h("div", { class: "np-pop", role: "dialog", ariaLabel: "Notepad settings" });
    const render = () => {
      const segmented = <T extends string>(label: string, value: T, options: Array<[T, string]>, pick: (next: T) => void) => {
        const group = h("div", { class: "np-seg", role: "radiogroup", ariaLabel: label });
        for (const [id, text] of options) {
          const b = h("button", { class: `np-seg-btn${id === value ? " is-active" : ""}`, type: "button", role: "radio", ariaChecked: id === value }, text);
          b.addEventListener("click", () => pick(id));
          group.append(b);
        }
        return h("div", { class: "np-pop-row" }, h("span", { class: "np-pop-label" }, label), group);
      };
      const minus = h("button", { class: "np-iconbtn", type: "button", title: "Smaller text", ariaLabel: "Smaller text", disabled: this.prefs.size <= MIN_SIZE }, "A−");
      const plus = h("button", { class: "np-iconbtn", type: "button", title: "Larger text", ariaLabel: "Larger text", disabled: this.prefs.size >= MAX_SIZE }, "A+");
      minus.addEventListener("click", () => update({ size: this.prefs.size - 1 }));
      plus.addEventListener("click", () => update({ size: this.prefs.size + 1 }));
      const spell = h("input", { type: "checkbox", checked: this.prefs.spell });
      spell.addEventListener("change", () => update({ spell: spell.checked }));
      const reset = h("button", { class: "btn btn-ghost btn-sm", type: "button" }, "Reset to defaults");
      reset.addEventListener("click", () => update({ ...DEFAULT_PREFS }));
      pop.replaceChildren(
        h("p", { class: "np-pop-title" }, "Notepad settings"),
        segmented<FontChoice>("Font", this.prefs.font, [["mono", "Monospace"], ["sans", "Sans"], ["serif", "Serif"]], (font) => update({ font })),
        h("div", { class: "np-pop-row" }, h("span", { class: "np-pop-label" }, "Text size"), h("div", { class: "np-stepper" }, minus, h("span", { class: "np-stepper-value" }, `${this.prefs.size} px`), plus)),
        h("label", { class: "np-pop-check" }, spell, h("span", {}, "Check spelling in notes and text files")),
        h(
          "div",
          { class: "np-pop-keys small" },
          h("span", {}, h("kbd", {}, "Ctrl+F"), " find"),
          h("span", {}, h("kbd", {}, "Ctrl+G"), " go to line"),
          h("span", {}, h("kbd", {}, "Alt+N"), " new tab"),
          h("span", {}, h("kbd", {}, "Alt+W"), " close tab"),
          h("span", {}, h("kbd", {}, "F5"), " time and date"),
        ),
        h("div", { class: "np-pop-foot" }, reset),
      );
    };
    const update = (next: Partial<Prefs>) => {
      this.setPrefs({ ...this.prefs, ...next });
      render();
    };
    render();
    this.ctx.root.append(pop);
    this.settingsButton.classList.add("is-on");
    this.settingsButton.setAttribute("aria-expanded", "true");
    const outside = (event: PointerEvent) => {
      const target = event.target as Node;
      if (!pop.contains(target) && !this.settingsButton.contains(target)) close();
    };
    const keys = (event: KeyboardEvent) => {
      if (event.key === "Escape") {
        event.stopPropagation();
        close();
        this.settingsButton.focus();
      }
    };
    const close = () => {
      pop.remove();
      document.removeEventListener("pointerdown", outside, true);
      pop.removeEventListener("keydown", keys);
      this.settingsButton.classList.remove("is-on");
      this.settingsButton.setAttribute("aria-expanded", "false");
      this.closeSettings = null;
    };
    document.addEventListener("pointerdown", outside, true);
    pop.addEventListener("keydown", keys);
    this.closeSettings = close;
    pop.querySelector<HTMLElement>("button")?.focus();
  }

  // ------------------------------------------------------------- wiring

  private wire(): void {
    const ctx = this.ctx;
    this.newTabButton.addEventListener("click", () => this.newTab());

    // Tabs: click shows, the cross or a middle click closes, arrows move.
    this.tabList.addEventListener("click", (event) => {
      const target = event.target as HTMLElement;
      const tab = this.tabs.find((t) => t.button === target.closest(".np-tab"));
      if (!tab) return;
      if (target.closest(".np-tab-close")) void this.closeTab(tab);
      else this.show(tab);
    });
    this.tabList.addEventListener("auxclick", (event) => {
      if (event.button !== 1) return;
      const tab = this.tabs.find((t) => t.button === (event.target as HTMLElement).closest(".np-tab"));
      if (tab) {
        event.preventDefault();
        void this.closeTab(tab);
      }
    });
    this.tabList.addEventListener("keydown", (event) => {
      const tab = this.tabs.find((t) => t.button === document.activeElement);
      if (!tab) return;
      if (event.key === "ArrowRight" || event.key === "ArrowLeft") {
        event.preventDefault();
        const at = this.tabs.indexOf(tab) + (event.key === "ArrowRight" ? 1 : -1);
        const next = this.tabs[(at + this.tabs.length) % this.tabs.length];
        if (next) {
          this.show(next);
          next.button.focus();
        }
      } else if (event.key === "Delete") {
        event.preventDefault();
        void this.closeTab(tab);
      } else if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        this.show(tab);
        tab.area.focus();
      }
    });
    this.tabList.addEventListener("contextmenu", (event) => {
      const tab = this.tabs.find((t) => t.button === (event.target as HTMLElement).closest(".np-tab"));
      if (!tab) return;
      event.preventDefault();
      contextMenu(event.clientX, event.clientY, [
        { label: "Close tab", shortcut: "Alt+W", onClick: () => void this.closeTab(tab) },
        { label: "Close other tabs", disabled: this.tabs.length < 2, onClick: () => void this.closeTabs(this.tabs.filter((t) => t !== tab)) },
        "separator",
        { label: "Copy path", icon: "copy", disabled: !tab.path, onClick: () => void navigator.clipboard?.writeText(tab.path ?? "") },
        { label: "Show in File Station", icon: "files", disabled: !tab.path, onClick: () => this.reveal(tab) },
      ], { ariaLabel: `${this.tabName(tab)} menu` });
    });

    // The menu bar: click opens, hovering another while one is open moves
    // there, arrows go along.
    // A press on the button of the open menu closes it (the menu closes on
    // any press outside it, before the button hears of it): note which one.
    const pressed = (event: PointerEvent) => {
      const target = event.target as Node | null;
      this.reclick = this.menuButton && target && this.menuButton.contains(target) ? this.menuButton : null;
    };
    document.addEventListener("pointerdown", pressed, true);
    this.cleanups.push(() => document.removeEventListener("pointerdown", pressed, true));
    for (const button of this.menus) {
      button.addEventListener("click", () => {
        if (this.reclick === button) {
          this.reclick = null;
          return;
        }
        this.openMenu(button);
      });
      button.addEventListener("pointerenter", () => {
        if (this.menuButton && this.menuButton !== button) this.openMenu(button);
      });
      button.addEventListener("keydown", (event) => {
        const at = this.menus.indexOf(button);
        if (event.key === "ArrowRight" || event.key === "ArrowLeft") {
          event.preventDefault();
          const next = this.menus[(at + (event.key === "ArrowRight" ? 1 : this.menus.length - 1)) % this.menus.length];
          if (!next) return;
          for (const m of this.menus) m.tabIndex = m === next ? 0 : -1;
          next.focus();
        } else if (event.key === "ArrowDown") {
          event.preventDefault();
          this.openMenu(button);
        }
      });
    }
    // While a menu is open, Left and Right move to the next one.
    const menuKeys = (event: KeyboardEvent) => {
      if (!this.menuButton || (event.key !== "ArrowRight" && event.key !== "ArrowLeft")) return;
      const at = this.menus.indexOf(this.menuButton);
      const next = this.menus[(at + (event.key === "ArrowRight" ? 1 : this.menus.length - 1)) % this.menus.length];
      if (!next) return;
      event.preventDefault();
      event.stopPropagation();
      this.openMenu(next);
    };
    document.addEventListener("keydown", menuKeys, true);
    this.cleanups.push(() => document.removeEventListener("keydown", menuKeys, true));

    this.settingsButton.addEventListener("click", () => this.toggleSettings());

    // The status bar.
    this.placeEl.addEventListener("click", () => {
      const tab = this.active;
      if (tab?.path) this.reveal(tab);
      else if (tab) void this.saveAs(tab);
    });
    this.posEl.addEventListener("click", () => void this.askGoTo());
    this.zoomEl.addEventListener("click", () =>
      this.statusMenu(this.zoomEl, [
        { label: "Zoom in", shortcut: "Ctrl+Plus", disabled: this.prefs.zoom >= MAX_ZOOM, onClick: () => this.zoom(10) },
        { label: "Zoom out", shortcut: "Ctrl+Minus", disabled: this.prefs.zoom <= MIN_ZOOM, onClick: () => this.zoom(-10) },
        { label: "Restore default zoom", shortcut: "Ctrl+0", onClick: () => this.zoom(null) },
      ], "Zoom"),
    );
    this.eolEl.addEventListener("click", () => {
      const tab = this.active;
      if (!tab) return;
      this.statusMenu(this.eolEl, (["crlf", "lf", "cr"] as Eol[]).map((eol) => ({ label: EOL_LABEL[eol], checked: tab.eol === eol, onClick: () => this.setEol(tab, eol) })), "Line endings");
    });
    this.encodingEl.addEventListener("click", () => {
      const tab = this.active;
      if (!tab) return;
      this.statusMenu(this.encodingEl, [
        { label: "UTF-8", checked: !tab.bom, onClick: () => this.setBom(tab, false) },
        { label: "UTF-8 with BOM", checked: tab.bom, onClick: () => this.setBom(tab, true) },
      ], "Encoding");
    });

    // Keys for the whole window.
    ctx.root.addEventListener("keydown", (event) => this.onKey(event));
    // Ctrl and the wheel zoom the text.
    this.page.addEventListener(
      "wheel",
      (event) => {
        if (!event.ctrlKey && !event.metaKey) return;
        event.preventDefault();
        this.zoom(event.deltaY < 0 ? 10 : -10);
      },
      { passive: false },
    );
    document.addEventListener("selectionchange", this.onSelection);
    this.cleanups.push(() => document.removeEventListener("selectionchange", this.onSelection));

    // Files dropped from File Station or from the computer open in tabs.
    ctx.root.addEventListener("dragover", (event) => {
      if (hasDragType(event, FILES_DRAG_TYPE) || hasDragType(event, "Files")) {
        event.preventDefault();
        if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
        ctx.root.classList.add("is-drop");
      }
    });
    ctx.root.addEventListener("dragleave", (event) => {
      if (!ctx.root.contains(event.relatedTarget as Node | null)) ctx.root.classList.remove("is-drop");
    });
    ctx.root.addEventListener("drop", (event) => void this.onDrop(event));

    // Live: changes made elsewhere; Server folders send none, so look.
    this.cleanups.push(this.realtime.on<{ op?: string; path?: string; paths?: string[] }>("file.changed", (event) => this.onFileChanged(event ?? {})));
    this.cleanups.push(
      this.realtime.onResync(() => {
        for (const tab of this.tabs) this.lookAgain(tab);
      }),
    );
    this.lookTimer = window.setInterval(() => {
      const tab = this.active;
      if (!tab?.path || document.visibilityState !== "visible" || !this.inServer(tab.path)) return;
      this.lookAgain(tab);
    }, SERVER_LOOK_MS);

    // Where the window is, kept and followed across the account's pages.
    ctx.onReopen((params) => void this.reopen(params));
    ctx.onPlace((params) => void this.applyPlace(readPlace(params)));
    const stopLive = ctx.onLive?.((live) => {
      this.live = live;
      // Somebody is here who may have the documents this browser lacks.
      if (live) for (const entry of this.unknown.splice(0)) this.addOther(entry);
    });
    if (stopLive) this.cleanups.push(stopLive);
    const flush = () => {
      for (const tab of this.tabs) if (tab.draftTimer !== undefined) this.writeDraft(tab);
    };
    window.addEventListener("pagehide", flush);
    this.cleanups.push(() => window.removeEventListener("pagehide", flush), flush);
    this.cleanups.push(ctx.onResize(() => this.find.refresh()));
  }

  private readonly onSelection = () => {
    if (this.active && document.activeElement === this.active.area) this.drawStatus();
  };

  private onKey(event: KeyboardEvent): void {
    if ((event.target as HTMLElement | null)?.closest(".modal, .np-pop")) return;
    const mod = event.ctrlKey || event.metaKey;
    const key = event.key.toLowerCase();
    const run = (action: () => void) => {
      event.preventDefault();
      event.stopPropagation();
      action();
    };
    if (mod && !event.altKey && key === "s") return run(() => void (event.shiftKey ? this.saveAs() : this.save()));
    if (mod && event.altKey && event.code === "KeyS") return run(() => void this.saveAll());
    if (mod && !event.shiftKey && !event.altKey && key === "o") return run(() => void this.openDialog());
    if (event.altKey && !mod && !event.shiftKey && event.code === "KeyN") return run(() => this.newTab());
    if (event.altKey && !mod && !event.shiftKey && event.code === "KeyW") return run(() => this.active && void this.closeTab(this.active));
    if (mod && !event.altKey && !event.shiftKey && key === "f") return run(() => this.openFind("find"));
    if (mod && !event.altKey && !event.shiftKey && key === "h") return run(() => this.openFind("replace"));
    if (mod && !event.altKey && !event.shiftKey && key === "g") return run(() => void this.askGoTo());
    if (event.key === "F3" && !mod && !event.altKey) return run(() => this.find.next(event.shiftKey));
    if (mod && !event.altKey && (key === "=" || key === "+")) return run(() => this.zoom(10));
    if (mod && !event.altKey && (key === "-" || key === "_")) return run(() => this.zoom(-10));
    if (mod && !event.altKey && !event.shiftKey && key === "0") return run(() => this.zoom(null));
    if (event.key === "Escape" && this.find.isOpen() && !(event.target as HTMLElement).closest(".np-find")) return run(() => this.find.close(true));
  }

  private async onDrop(event: DragEvent): Promise<void> {
    this.ctx.root.classList.remove("is-drop");
    const paths = droppedPaths(event);
    if (paths.length) {
      event.preventDefault();
      for (const path of paths) await this.openPath(path, null);
      return;
    }
    const files = [...(event.dataTransfer?.files ?? [])];
    if (files.length === 0) return;
    event.preventDefault();
    for (const file of files) {
      if (file.size > MAX_READ_BYTES) {
        this.ctx.toast.info(`${file.name} is larger than ${formatBytes(MAX_READ_BYTES)}: File Station uploads it.`);
        continue;
      }
      const bytes = new Uint8Array(await file.arrayBuffer());
      if (bytes.includes(0)) {
        this.ctx.toast.info(`${file.name} holds binary data: File Station uploads it.`);
        continue;
      }
      const loaded = loadText(new TextDecoder().decode(bytes));
      const tab = this.newTab(loaded.text, file.name);
      tab.eol = loaded.eol;
      tab.bom = loaded.bom;
      this.drawStatus();
    }
  }

  private async reopen(params: unknown): Promise<void> {
    const place = readPlace(params);
    if (place.back) await this.bringBack(place.back);
    else if (place.path) await this.openPath(place.path, place.line ?? null);
    else if (place.tabs?.length) await this.applyPlace(place);
    else if (this.tabs.length === 0) this.newTab();
  }

  /** Another page of the account moved the window: follow it, keeping unsaved work. */
  private async applyPlace(place: Place): Promise<void> {
    if (place.path) {
      await this.openPath(place.path, place.line ?? null);
      return;
    }
    if (!place.tabs) return;
    this.applyingPlace = true;
    this.unknown = [];
    let kept = false;
    try {
      this.others = marksOf(place);
      for (const tab of [...this.tabs]) {
        if (placeHas(place, tab.key) !== false) continue;
        const used = this.inUse(tab);
        if (used || (tab.dirty && !tab.share?.live)) {
          kept ||= used;
          continue;
        }
        this.closedElsewhere(tab);
        this.dropTab(tab);
      }
      let show: Tab | null = null;
      for (const [index, entry] of place.tabs.entries()) {
        let tab: Tab | null = null;
        if (entry.path) {
          tab = this.tabs.find((t) => t.path === entry.path) ?? this.addFileTab(entry.path, null);
          const at = entry.at ?? 0;
          if (at > tab.savedAt) {
            // Saved on another page.
            tab.savedAt = at;
            if (tab.phase === "ready" && tab.modifiedAt < at) void this.rebase(tab, at);
          }
        } else if (entry.draft) {
          tab = this.tabs.find((t) => t.key === `n:${entry.draft}`) ?? (await this.addNew(entry));
        }
        if (tab && index === (place.active ?? 0)) show = tab;
      }
      if (this.tabs.length === 0) this.newTab();
      else if (show && show !== this.active && !(this.active && Date.now() - this.active.typedAt < IN_USE_MS)) this.show(show);
    } finally {
      this.applyingPlace = false;
      this.forgetOwnMarks();
    }
    // Somebody types here in a tab that was closed there: it stays, for all.
    // (Said once the desktop is done with what it shows now.)
    if (kept) window.setTimeout(() => this.remember(), 0);
  }

  /** What this page has by name it says itself: closed here, it is closed for all. */
  private forgetOwnMarks(): void {
    const own = new Set(this.tabs.map((tab) => tabMark(tab.key)));
    this.others = this.others?.filter((mark) => !own.has(mark)) ?? null;
  }

  /** Keep which tabs are open with the window (under the desktop's 4 KiB). */
  private remember(): void {
    if (this.disposed || this.applyingPlace) return;
    this.forgetOwnMarks();
    const saved = this.tabs.map((tab): SavedTab => {
      if (tab.path) return { path: tab.path, ...(tab.savedAt ? { at: tab.savedAt } : {}) };
      const name = tab.area.dataset.name;
      return { draft: tab.draftId, n: tab.untitled, ...(name ? { name: name.slice(0, 120) } : {}) };
    });
    const active = this.active ? this.tabs.indexOf(this.active) : 0;
    this.ctx.saveState(placeWithin([...saved, ...this.unknown], active, this.others));
  }

  destroy(): void {
    if (this.disposed) return;
    for (const tab of this.tabs) {
      window.clearTimeout(tab.readTimer);
      if (tab.givenUp) this.closedElsewhere(tab);
      else if (tab.draftTimer !== undefined) this.writeDraft(tab);
    }
    this.disposed = true;
    window.clearInterval(this.lookTimer);
    window.clearTimeout(this.sayTimer);
    window.clearTimeout(this.countTimer);
    window.clearTimeout(this.statusFrame);
    window.clearTimeout(this.unknownTimer);
    this.closeMenu?.();
    this.closeSettings?.();
    this.find.dispose();
    for (const cleanup of this.cleanups.splice(0)) cleanup();
  }
}

