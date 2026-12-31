// Contracts between the desktop shell and the individual applications.

import type { ApiClient } from "./api";
import type { EventStream } from "./sse";
import type { Store } from "./store";
import type { ToastCenter, ToastKind } from "./toast";
import type { WindowHandle } from "./wm";
import type { DialogSession } from "./ui";
import type { WebAppTabDefinition } from "./web-app-tabs";
import type { AppWidgetDefinition } from "./widgets";

/** Drag-and-drop type carried by app tiles (Applications folder, desktop icons). */
export const APP_DRAG_TYPE = "application/x-rast-app";

/** Desktop and taskbar shortcuts an app may change (the Applications folder). */
export interface DesktopActions {
  /** Every app this account may open now (installed and allowed), in order. */
  apps(): AppDefinition[];
  isOnDesktop(appId: string): boolean;
  /** Put the app's icon in the first free desktop cell. */
  addToDesktop(appId: string): void;
  removeFromDesktop(appId: string): void;
  isPinned(appId: string): boolean;
  pin(appId: string): void;
  unpin(appId: string): void;
  /** Called when the taskbar's or the desktop's apps change, here or on another page. Returns a function that stops it. */
  onChange?(changed: () => void): () => void;
  /**
   * Ask an app's window to do something (RAST AI working in an app): the
   * topmost window of `appId` that answers requests (see
   * `AppContext.onRequest`) gets `method` and `params`, and the promise
   * settles with its answer. The app opens first when no window of it is
   * open. Rejects when the app answers no requests or fails.
   */
  request(appId: string, method: string, params?: unknown): Promise<unknown>;
  /**
   * Another window of an app that may have several (`extraWindows`): `at` puts
   * its title bar under that point of the page, `beside` shares the screen
   * with that window, half each. Other apps open as usual.
   */
  newWindow(appId: string, params?: unknown, place?: NewWindowPlace): void;
}

export type NewWindowPlace = { at: { clientX: number; clientY: number } } | { beside: string };

/** A window's answer to another app's request (see `DesktopActions.request`). */
export type AppRequestHandler = (method: string, params: unknown) => Promise<unknown>;

/** Where a copy of a text comes from that several typed in (`SharedText.origin` in src/shell/together/text.ts): the app keeps it with the copy as it is. */
export interface TextOrigin {
  /** Others have all of it. False once the person here typed more. */
  all: boolean;
  /** The text without what only this page has (none: it is the copy itself). */
  text?: string;
  /** Whose words that has. */
  seen: SeenWords;
  /** Words that others may have, too, and may not. */
  unsure: Array<{ seen: SeenWords; edits: Array<{ at: number; del: number; ins: string }> }>;
  /** The way back to what it began as. */
  past: Array<{ seen: SeenWords; back: Array<{ at: number; del: number; ins: string }> }>;
  /** The files it was, by their times. */
  files: Array<{ of: number; seen: SeenWords }>;
}

/** Pages, and the number of the last words of each. */
type SeenWords = ReadonlyArray<readonly [page: string, n: number]>;

/** A text that an app keeps itself (a document), as others may type in it too: see `AppContext.shareText`. */
export interface TextSource {
  /** The text without the changes made here: the file as it was read or saved. */
  start(): string;
  /** Which one `start` is, a later one having a higher number (the file's time). */
  of(): number;
  /**
   * What `start` was before it was saved here, the oldest first: another
   * device may come back with changes of one of those. The same objects each
   * time.
   */
  before?(): ReadonlyArray<{ of: number; text: string }>;
  /** There are changes that are not saved. */
  changed(): boolean;
  /** The text is a copy kept from before (a draft): what `TextShare.origin` said then, with a `text`. */
  origin?(): TextOrigin | null;
  /** Somebody else's words go into the field next: `del` characters at `at` give way to `ins`. */
  theirs(splice: { at: number; del: number; ins: string }): void;
  /**
   * The field shows the text as the others have it, with their changes of
   * `of`. `instead`: changes made here before, which gave way to theirs.
   */
  taken(of: number, instead: string | null): void;
  /**
   * Somebody gave the changes up, on another page, for everybody: the text is
   * `start` again (true). Or it stays as it is, for everybody too, because
   * somebody types in it here (false).
   */
  givenUp(): boolean;
}

export interface TextShare {
  /** Other pages have the text as it stands here. */
  readonly live: boolean;
  /** What the text here has of the others', to be kept with a copy of it. */
  origin(): TextOrigin | null;
  /** The app changed the field for the person here (undo): tell the others. */
  typed(): void;
  /** The others have (within a moment) all that was typed here: before a save, so that it does not overtake its words. */
  sent(): Promise<void>;
  /** The text is saved as it stands now; call the answer when that is over (after `settled`, if it worked). */
  saving(): () => void;
  /** It was, here or on another page, and `TextSource` says what the text is a change of now. */
  settled(): void;
  /** The field shows another file (it was read anew), and `TextSource` says which. */
  fresh(): void;
  /** The changes are given up, on every page (`TextSource.givenUp`). */
  dropped(): void;
  /** The text goes on under another name (saved as a file): nobody needs this one any more. */
  moved(): void;
  /** The field is taken away; the others keep the text. */
  end(): void;
}

/** Something the person chose to see: see `AppContext.look`. */
export interface LookSource {
  /** What it is now, as JSON takes it (undefined: nothing to tell the others). */
  read(): unknown;
  /** Another page has it so, or this window had before a reload. */
  show(value: unknown): void;
}

export interface AppContext {
  api: ApiClient;
  store: Store;
  events: EventStream;
  toast: ToastCenter;
  /**
   * Send a structured bottom-right desktop notification (persisted to the
   * Notification Center by default). Available to built-in apps and SDK v1 apps.
   */
  notify?(options: {
    title: string;
    body?: string;
    kind?: ToastKind;
    actionApp?: string;
    actionParams?: unknown;
    persist?: boolean;
  }): void;
  window: WindowHandle;
  /** Content root inside the window (already scrollable). */
  root: HTMLElement;
  /** Parameters passed by the launcher (e.g. a path to open). */
  params: unknown;
  /**
   * Somebody opened this window on another of the account's pages just now,
   * and it shows here as well: what an app starts by itself (a shell, a new
   * document) starts there.
   */
  elsewhere?: boolean;
  setTitle(title: string): void;
  refreshUser(): Promise<void>;
  openApp(id: string, params?: unknown): void;
  desktop: DesktopActions;
  /** Wrap a promise with a busy overlay on the window content. */
  withBusy<T>(promise: Promise<T>, label?: string): Promise<T>;
  onResize(callback: () => void): () => void;
  onDispose(callback: () => void): () => void;
  /**
   * A singleton window was opened again with new parameters (e.g. a page to
   * show), or an app that opens addresses gets one (`{ url }`).
   */
  onReopen(callback: (params: unknown) => void): void;
  /**
   * Where the app is now (e.g. `{ path }` in File Station), in the shape its
   * `params` accept: the desktop saves it with the window and passes it back
   * as `params` when the window opens again (reload, another device).
   */
  saveState(state: unknown): void;
  /**
   * Another of the account's pages (a tab, another device) moved this
   * window's app elsewhere: show `params` (the shape `saveState` saves).
   */
  onPlace(callback: (params: unknown) => void): void;
  /**
   * Something the person chose to see in the window, besides where the app is
   * (`saveState`): an icon size, a filter, opened folders, a selection. It
   * stays with the window and is the same on every page of the account. The
   * app says what it is now (`read`, as JSON takes it) and shows what another
   * page has, or what the window had before a reload (`show`, called right
   * away when there is something). Call what this returns when the person
   * chose something else: the last choice counts, everywhere.
   */
  look?(name: string, source: LookSource): () => void;
  /**
   * A dialog that stays with the window: pass the result as `session` to
   * `modal()`, `promptDialog()` or `confirmDialog()`. A kept confirmation
   * never acts by itself: answering it on one page closes it (as cancelled)
   * on the others, and its `onDialog` handler should open it again only
   * while what it is about still exists. After a reload, in another tab or on
   * another device the dialog opens again, with what was typed in it, by
   * the handler registered with `onDialog(name, …)` called with `params`
   * (plain JSON naming what the dialog is about, e.g. `{ path }`). The
   * account's other open pages show it too, and close it when it closes.
   */
  dialog(name: string, params?: unknown): DialogSession;
  /**
   * Open the dialog `name` again for `params` (see `dialog`). Saved dialogs
   * open in the order they were opened; `reopen` may return a promise that
   * settles once its dialog is open (not when it closes) so that a dialog
   * opened over it comes after. Returns a function that stops it (e.g. when
   * a tab that opens the dialog closes).
   */
  onDialog(name: string, reopen: (params: unknown) => void | Promise<unknown>): () => void;
  /** Answer other apps' requests to this window (see `DesktopActions.request`). */
  onRequest(handler: AppRequestHandler): void;
  /**
   * Whether others are on this desktop now (another of the account's pages
   * is open): said at once, and when it changes.
   */
  onLive?(callback: (live: boolean) => void): () => void;
  /**
   * Several people may type in `field` at once, which holds a text the app
   * keeps itself: what is typed here goes to the pages that share `name` in
   * this window, and theirs into the field with an `input` event. (Fields the
   * desktop keeps, those without `data-sync="off"`, are shared as they are.)
   */
  shareText?(name: string, field: HTMLTextAreaElement, source: TextSource): TextShare;
  /**
   * The person writes in the window's page (a frame the desktop does not see
   * into), or stopped: the others here see it marked in the person's color.
   */
  writing?(on: boolean): void;
}

export interface AppInstance {
  destroy?(): void;
  onResize?(): void;
}

export interface AppDefinition {
  id: string;
  name: string;
  icon: string;
  description: string;
  adminOnly?: boolean;
  singleton?: boolean;
  /** On somebody else's desktop: its window is there, and works on theirs only. */
  stays?: boolean;
  /** With `singleton`: opening it shows the window there is, and the person may ask for more windows. */
  extraWindows?: boolean;
  defaultSize?: { w: number; h: number };
  minSize?: { w: number; h: number };
  /** Set for Package Center apps: the installed version. */
  packageVersion?: string;
  /** And where its own server listens (`/api/ai`), if it has one. */
  apiPrefix?: string;
  /**
   * Files the app opens, offered in File Station's "Open with": a kind
   * (`text`, `image`, `pdf`), an extension with its dot (`.py`), or
   * `other-text` for files of no kind File Station knows that may be text
   * (hosts, Dockerfile). The app is opened with the parameters `{ path }`.
   * And addresses, `web` and `localhost` (links.ts): links anywhere on the
   * desktop open in the app with `{ url }`, in a window that is open through
   * `AppContext.onReopen`.
   */
  opens?: string[];
  /**
   * Another app whose access this app has: it is open to whoever may open
   * that one (Notepad reads and writes with File Station's API, so it goes
   * with File Station's access and has no entry of its own).
   */
  accessOf?: string;
  /**
   * Desktop widgets the app offers (see core/widgets.ts): shown only while
   * the account may open the app, and put on desktops when the app is
   * installed when they say `addOnInstall`.
   */
  widgets?: AppWidgetDefinition[];
  /**
   * Tabs the app adds to each web app's page in Web Apps (see
   * core/web-app-tabs.ts): shown only while the account may open the app.
   */
  webAppTabs?: WebAppTabDefinition[];
  mount(ctx: AppContext): AppInstance | void | Promise<AppInstance | void>;
}
