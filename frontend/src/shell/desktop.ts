// Desktop shell: wallpaper, application icon grid, window layer, taskbar, tray,
// panels (start menu / account / status / clock), context menus and shortcuts.

import { appsForPermissions, findApp, isAppAllowed, isAppInstalled, permissionsSignature, setPackageApps } from "../apps/registry";
import { browserFor, followLinks, type Address } from "../core/links";
import { fetchPackageWindows, packageAppDefinition } from "../core/package-apps";
import {
  APP_DRAG_TYPE,
  type AppContext,
  type AppDefinition,
  type AppRequestHandler,
  type DesktopActions,
  type LookSource,
  type NewWindowPlace,
  type TextShare,
  type TextSource,
} from "../core/app";
import { activeFileDrag, FILES_DRAG_TYPE, hasDragType } from "../apps/files/drag";
import { displayFactor, rectToStage, showStageOf, stageSize } from "../core/display";
import { h } from "../core/dom";
import { formatClock } from "../core/format";
import { fullscreenShortcutLabel, fullscreenSupported, isFullscreen, isFullscreenShortcut, lockFullscreenKeys, onFullscreenChange, toggleFullscreen, unlockFullscreenKeys } from "../core/fullscreen";
import { accountPrefs } from "../core/prefs";
import { CUSTOM_BINDINGS_KEY, bridgeSameOriginIframes, followKeys, isInTerminal, isTextField, loadCustomKeybindings, matchDesktopShortcut, type CustomKeybindings, type DesktopShortcutAction } from "../core/desktop-shortcuts";
import { detectPlatform, startMenuHint, watchOsKeyTap } from "../core/os-key";
import { appIconSvg, iconSvg } from "../core/icons";
import type { MeResponse, Settings } from "../core/types";
import {
  DEFAULT_APPEARANCE,
  DEFAULT_TASKBAR_PINS,
  TASKBAR_POSITIONS,
  applyAppearance,
  getAppearanceService,
  getAppearanceSync,
  isAppearancePreviewActive,
  isStaleAppearanceError,
  type Appearance,
  type TaskbarPosition,
  type ThemeSetting,
} from "../core/appearance";
import { ToastCenter } from "../core/toast";
import { NotificationService } from "../core/notifications";
import { confirmDialog, contextMenu, dialogOpen, errorMessage, sessionsFor, type ContextMenuEntry } from "../core/ui";
import { getRealtime } from "../core/realtime";
import { runningEntryScript, servesNewVersion } from "../core/new-version";
import { keepParts, loadPart } from "../core/parts";
import { WindowManager, type SnapPlace, type WindowFrame, type WindowInfo, type WindowPlacement } from "../core/wm";
import { sameRect } from "../core/snap";
import { setFavicon } from "./brand";
import { forcePasswordChange, forceTwoFactorSetup, showAboutDialog, showShortcutsDialog } from "./dialogs";
import { createCommandPalette } from "./command-palette";
import { createWindowSwitcher } from "./window-switcher";
import {
  buildClockPanel,
  buildNotificationsPanel,
  buildStartMenu,
  buildStatusPanel,
  buildUserMenu,
  pushRecentApp,
  type PanelContext,
} from "./panels";
import type { DesktopController, DesktopOptions, SessionSnapshot, ShellDeps } from "./shared";
import { openDisplaySettings } from "./display-settings";
import { dropIndex, fitTaskbar, moveTo, taskbarSlots, type TaskbarDensity, type TaskbarSlot } from "./taskbar-order";
import { createDesktopIcons } from "./desktop-icons";
import type { PersonalizeOptions } from "./personalize";
import { createDesktopFiles, type DesktopFiles } from "./desktop-files";
import { bridgeFileDrops } from "./file-bridge";
import { watchDragsOut } from "../apps/files/drag-out";
import { createWidgetLayer, type WidgetLayer } from "./widgets";
import {
  agreedWithout,
  MAX_SESSION_WINDOWS,
  createSessionSaver,
  loadSession,
  newWindowKey,
  placementOf,
  savedRect,
  storableParams,
  type SavedSession,
  type SavedWindow,
  type SessionUpdate,
} from "./window-session";
import { ViewTracker, type WindowView } from "./window-view";
import { WindowClicks } from "./window-clicks";
import { WindowHold } from "./window-hold";
import { WindowDialogs, type SavedDialog } from "./window-dialogs";
import { mountCliAsks } from "./cli-asks";
import { CodedError, runRequest, takeRequest, type ClaimedRequest, type DesktopRequestEvent, type WindowAnswer, type WindowRequest } from "./desktop-requests";
import type { Hand } from "./hand";
import { merged, type SessionChanges, type WindowChange } from "./together/changes";
import type { SharedTextNews, Together } from "./together";

const MAX_PINNED = 8;
const MAX_TASKBAR_WINDOWS = 10;
const SESSION_WARNING_MS = 10 * 60_000;
/** A window somebody works in here stays in front this long when another comes forward elsewhere. */
const IN_HAND_MS = 8_000;

export function startDesktop(deps: ShellDeps, me: MeResponse, options: DesktopOptions): DesktopController {
  deps.api.setCsrfToken(me.csrfToken);
  deps.store.patch({
    user: me.user,
    features: me.features,
    permissions: me.permissions ?? null,
    csrfToken: me.csrfToken,
    sessionExpiresAt: me.sessionExpiresAt,
  });
  const serverOffset = (me.serverTime ?? Date.now()) - Date.now();
  const store = deps.store;
  const isAdmin = store.isAdmin();

  deps.root.replaceChildren();
  deps.root.className = "shell";

  const desktop = h("div", { class: "desktop" });
  const wallpaperLayer = h(
    "div",
    { class: "wallpaper-layer", ariaHidden: true },
    h("div", { class: "wallpaper-media" }),
    h("div", { class: "wallpaper-overlay" }),
  );
  const iconLayer = h("div", { class: "desktop-icons", role: "listbox", ariaLabel: "Desktop applications" });
  // The Desktop folder of the account's Home, over the same area as the app
  // icons (shell/desktop-files.ts).
  const fileLayer = h("div", {
    class: "desktop-icons desktop-files",
    role: "listbox",
    ariaLabel: "Desktop files",
  });
  fileLayer.setAttribute("aria-multiselectable", "true");
  // Resource widgets sit above the icons and below windows; nothing else is
  // shown on an empty desktop (wallpaper, icons, taskbar and widgets only).
  const widgetLayer = h("div", { class: "widget-layer", role: "region", ariaLabel: "Desktop widgets" });
  const windowsLayer = h("div", { class: "windows-layer" });
  const taskbar = h("div", { class: "taskbar", role: "toolbar", ariaLabel: "Taskbar" });
  const toast = new ToastCenter(desktop);
  const notifications = new NotificationService(deps.api, deps.events, toast, (appId, params) => openApp(appId, params));
  desktop.append(wallpaperLayer, iconLayer, fileLayer, widgetLayer, windowsLayer, taskbar);
  if (options.solo) desktop.classList.add("desktop-solo");
  deps.root.appendChild(desktop);

  // The account's pins (saved with its appearance); defaults until loaded.
  let pinned: string[] = [...DEFAULT_TASKBAR_PINS];
  /** Windows of unpinned apps in the order the user dragged them into (this tab only). */
  let runningOrder: string[] = [];
  /** The taskbar of the screen this page shows (a visitor's page), until its own is put in order. */
  let theirBar: string[] = [];
  let panel: HTMLElement | null = null;
  let panelKind: string | null = null;
  let panelCleanup: (() => void) | null = null;
  let disposed = false;
  /** Where each window's app is (launch parameters, then `ctx.saveState`). */
  const windowParams = new Map<string, unknown>();
  const windowHolds = new Map<string, WindowHold>();
  /** Stable key of each window in the saved desktop session. */
  const windowKeys = new Map<string, string>();
  /** Saving starts once the saved session was opened (or there was none). */
  let sessionReady = false;
  /** Singleton windows that show new parameters when opened again. */
  const reopenListeners = new Map<string, (params: unknown) => void>();
  /** Windows whose app is still starting, with the addresses it gets then (see `browse`). */
  const starting = new Map<string, unknown[]>();
  /** Apps that follow another page moving them elsewhere. */
  const placeListeners = new Map<string, (params: unknown) => void>();
  /** Windows that answer other apps' requests (`ctx.onRequest`), by window. */
  const requestHandlers = new Map<string, { appId: string; handle: AppRequestHandler }>();
  /**
   * Windows opened or moved from a saved session, with the placement saved
   * and the one shown: a smaller screen moves windows to fit, and as long as
   * the window stays there the session keeps the saved placement (so this
   * screen does not move the windows on a larger one).
   */
  const sessionPlaces = new Map<string, { shown: WindowPlacement; saved: WindowPlacement }>();
  /** Scroll positions and typed text inside each window. */
  const windowViews = new Map<string, ViewTracker>();
  /** What was clicked in each window: a dialog without a name of its own is known by it. */
  const windowClicks = new WeakMap<HTMLElement, WindowClicks>();
  sessionsFor((owner) => windowClicks.get(owner)?.session() ?? null);
  /** Dialogs each window keeps (AppContext.dialog). */
  const windowDialogs = new Map<string, WindowDialogs>();
  const disposers: Array<() => void> = [() => notifications.dispose()];

  /** Other pages of the account that are open now, once there was one (shell/together). */
  let together: Together | null = null;
  /** Others are connected to this desktop now; apps hear it (`ctx.onLive`). */
  let othersHere = false;
  const liveListeners = new Set<(live: boolean) => void>();
  const withKey = (id: string, act: (key: string) => void): void => {
    const key = windowKeys.get(id);
    if (key) act(key);
  };

  const wm = new WindowManager(windowsLayer, {
    taskbarHeight: options.solo ? 0 : 58,
    onChange: () => {
      renderTaskbar();
      if (sessionReady) sessionSaver.schedule();
      together?.changed();
    },
    onGrab: (id) => withKey(id, (key) => together?.grab(key)),
    onFrame: (id, frame) => withKey(id, (key) => together?.frame(key, frame)),
    onRelease: (id) => withKey(id, (key) => together?.release(key)),
    onFrameFocus: (frame) => together?.took(frame) ?? true,
  });
  disposers.push(() => wm.destroy());
  // Open windows follow the account: a reload, another tab or another device
  // shows the same windows (see window-session.ts).
  const sessionSaver = createSessionSaver(deps.api, captureSession, {
    apply: applySession,
    busy: () => wm.isInteracting(),
  });
  // Dialogs of the desktop itself stay too ("Sign out?"): after a reload,
  // in another tab or on another device, and live.
  const desktopDialogs = new WindowDialogs(() => {
    if (sessionReady) sessionSaver.schedule();
  });
  desktopDialogs.register("sign-out", () => void requestSignOut());
  desktopDialogs.mounted();
  disposers.push(() => desktopDialogs.dispose());

  // ------------------------------------------------------ per-user appearance
  const appearance = getAppearanceService(deps.api);
  const appearanceSync = getAppearanceSync(deps.api, deps.events);
  // Desktop icons (arranged per account): created before the appearance
  // subscription below, which refreshes them. Icons and widgets share the
  // desktop's free space (shell/desktop-space.ts): icons keep their cells and
  // widgets make room; neither is ever dropped on the other.
  let widgetLayerRef: WidgetLayer | null = null;
  let desktopFilesRef: DesktopFiles | null = null;
  /** Whether the desktop shows files from the Desktop folder of the account's Home. */
  const filesOnDesktop = (): boolean => !options.solo && visibleApps().some((app) => app.id === "files");
  /**
   * True once the account's desktop apps are shortcut files in the Desktop
   * folder: the desktop shows that folder alone, like Windows and macOS.
   */
  const shortcutsOnDesktop = (): boolean =>
    appearance.isKnown && appearance.value.desktopShortcuts && filesOnDesktop();
  const desktopIcons = createDesktopIcons({
    layer: iconLayer,
    desktop,
    appearance,
    toast,
    visibleApps,
    openApp: (appId) => openApp(appId),
    menuItems: iconContextItems,
    dropOnTaskbar: (appId) => pinApp(appId),
    widgetRects: () => widgetLayerRef?.rects() ?? [],
    onLayout: () => {
      widgetLayerRef?.arrange();
      desktopFilesRef?.relayout();
    },
    hidden: shortcutsOnDesktop,
  });
  disposers.push(() => desktopIcons.dispose());
  const widgets = createWidgetLayer({
    layer: widgetLayer,
    api: deps.api,
    realtime: getRealtime(deps.events),
    appearance,
    toast,
    apps: () => visibleApps(),
    openApp: (appId, params) => openApp(appId, params),
    iconRects: () => [...desktopIcons.occupiedRects(), ...(desktopFilesRef?.occupiedRects() ?? [])],
  });
  widgetLayerRef = widgets;
  disposers.push(() => widgets.dispose());
  // Files on the desktop take the cells the app icons and widgets leave free.
  const desktopFiles = createDesktopFiles({
    layer: fileLayer,
    desktop,
    api: deps.api,
    store,
    events: deps.events,
    realtime: getRealtime(deps.events),
    toast,
    enabled: filesOnDesktop,
    apps: () => visibleApps(),
    openApp: (appId, params) => openApp(appId, params),
    blockedRects: () => [...desktopIcons.occupiedRects(), ...widgets.rects()],
    onLayout: () => widgets.arrange(),
    shortcuts: shortcutsOnDesktop,
    appMenuItems: (app) => [
      isPinned(app.id)
        ? { label: "Unpin from taskbar", icon: "unpin", onClick: () => unpinApp(app.id) }
        : { label: "Pin to taskbar", icon: "pin", onClick: () => pinApp(app.id) },
    ],
  });
  desktopFilesRef = desktopFiles;
  disposers.push(() => desktopFiles.dispose());

  // The app icons become shortcut files in the Desktop folder, once per
  // account, in the cells they had: from then on the desktop and File Station
  // show the same things. Only after the server confirmed the account's
  // appearance (a cached copy could be from before another page did this).
  let turningIntoShortcuts = false;
  let layoutWaits = 0;
  async function turnAppsIntoShortcuts(): Promise<void> {
    if (turningIntoShortcuts || disposed) return;
    if (appearance.status !== "ready" || appearance.value.desktopShortcuts || !filesOnDesktop()) return;
    if (iconLayer.clientWidth === 0 || iconLayer.clientHeight === 0) {
      // Not laid out yet: the icons' cells are not known. Try again shortly.
      if (layoutWaits < 30) {
        layoutWaits += 1;
        window.setTimeout(() => void turnAppsIntoShortcuts(), 1000);
      }
      return;
    }
    turningIntoShortcuts = true;
    try {
      desktopIcons.refresh();
      const items = desktopIcons.layout().flatMap((icon) => {
        const app = findApp(icon.id);
        return app ? [{ app, cell: { col: icon.col, row: icon.row } }] : [];
      });
      if (!(await desktopFiles.seed(items)) || disposed) return;
      await appearance.save({ desktopShortcuts: true });
    } catch {
      /* try again with the next appearance update or reload */
    } finally {
      turningIntoShortcuts = false;
      if (!disposed) {
        desktopIcons.refresh();
        desktopFiles.reload();
      }
    }
  }
  void turnAppsIntoShortcuts();
  /** Show the pins being saved, else the account's saved pins. */
  /** Apps that show what is on the taskbar and the desktop (the Applications folder). */
  const appsWatchers = new Set<() => void>();
  const appsMoved = (): void => appsWatchers.forEach((moved) => moved());
  function showSavedPins(): void {
    if (!appearance.isKnown) return;
    const next = appearance.pendingTaskbarPins ?? appearance.value.taskbarPins;
    if (JSON.stringify(next) === JSON.stringify(pinned)) return;
    pinned = [...next];
    renderTaskbar();
    appsMoved();
  }
  // The taskbar is built further down; its first render uses these pins.
  if (appearance.isKnown) pinned = [...(appearance.pendingTaskbarPins ?? appearance.value.taskbarPins)];
  let appliedSignature = JSON.stringify(appearance.value);
  applyAppearance(appearance.value);
  /** Show the account's saved theme (never while the user's own choice is still being saved). */
  const adoptSavedTheme = (theme: ThemeSetting): void => {
    if (!appearance.isKnown || appearance.savingTheme) return;
    if (store.get().themePreference !== theme) store.setThemePreference(theme);
  };
  disposers.push(
    appearance.subscribe((state) => {
      // Widgets are not part of any editor preview: always show the layout
      // being saved (newest first) or the saved one.
      if (appearance.isKnown) {
        widgets.showSaved();
        showSavedPins();
        desktopIcons.refresh();
        desktopFiles.relayout();
        void turnAppsIntoShortcuts();
      }
      // An open editor owns the document while it previews a draft.
      if (isAppearancePreviewActive()) return;
      appliedSignature = JSON.stringify(state);
      applyAppearance(state);
      setFavicon(state.theme);
      adoptSavedTheme(state.theme);
    }),
  );
  disposers.push(
    appearanceSync.onAdopt((state) => {
      const signature = JSON.stringify(state);
      const changed = signature !== appliedSignature;
      appliedSignature = signature;
      // A reconnect/resync can "adopt" an identical snapshot: only announce a
      // visible change, never toast on every reconnect.
      if (changed && !isAppearancePreviewActive()) {
        applyAppearance(state);
        setFavicon(state.theme);
        adoptSavedTheme(state.theme);
        toast.info("Appearance updated from another session");
      }
    }),
  );
  // This account's paint cache applies synchronously (through the
  // subscription above), then the server copy. Nothing here ever saves:
  // only explicit user actions (theme controls, editors) write appearance.
  void appearance.load(me.user.id).catch((error) => {
    if (isStaleAppearanceError(error)) return;
    console.warn("appearance settings unavailable", error);
  });

  /** The tray toggle and account menu: show the choice now, save only the theme. */
  function setShellTheme(preference: ThemeSetting): void {
    store.setThemePreference(preference);
    void appearance.saveTheme(preference).then((ok) => {
      if (!ok && !disposed) toast.warning("Could not save the theme to your account. It will apply in this browser until you reload.");
    });
  }

  // ------------------------------------------------------------ app launch
  function openApp(
    appId: string,
    params?: unknown,
    restore?: {
      key: string;
      placement: WindowPlacement;
      view?: WindowView | undefined;
      dialogs?: SavedDialog[] | undefined;
      /** Opened on another device just now: the focus stays where it is. */
      background?: boolean;
    },
    /** A window more, where the app may have several. */
    extra?: { placement?: WindowPlacement | undefined },
  ): void {
    const app: AppDefinition | undefined = findApp(appId);
    if (!app) {
      toast.error(`Unknown application: ${appId}`);
      return;
    }
    if (!isAppAllowed(app.id, store.get().permissions, store.isAdmin())) {
      toast.warning(`${app.name} is not available for your account`);
      return;
    }
    if (!restore) {
      closePanel();
      pushRecentApp(app.id);
    }
    const openBefore = new Set(wm.list().map((win) => win.id));
    const handle = wm.open(
      app,
      params,
      async (mount) => {
        const windowId = mount.window.id;
        starting.set(windowId, []);
        mount.onDispose(() => {
          withKey(windowId, (key) => together?.closed(key));
          starting.delete(windowId);
          windowParams.delete(windowId);
          windowKeys.delete(windowId);
          placeListeners.delete(windowId);
          requestHandlers.delete(windowId);
          sessionPlaces.delete(windowId);
        });
        mount.contentEl.replaceChildren();
        const frame = mount.contentEl.closest<HTMLElement>(".window") ?? mount.contentEl;
        const hold = new WindowHold(frame, app.apiPrefix);
        windowHolds.set(windowId, hold);
        mount.onDispose(() => {
          hold.dispose();
          windowHolds.delete(windowId);
        });
        const view = new ViewTracker(
          mount.contentEl,
          (what) => {
            if (sessionReady) sessionSaver.schedule(what === "text" ? "text" : undefined);
          },
          {
            typed: (field, before) => withKey(windowId, (key) => together?.typed(key, field, before)),
            entered: (field) => withKey(windowId, (key) => together?.entered(key, field)),
            composed: (field) => withKey(windowId, (key) => together?.composed(key, field)),
            shares: (field) => together?.shares(windowKeys.get(windowId) ?? "", field) ?? false,
            live: () => together?.live() ?? false,
          },
          hold,
        );
        windowViews.set(windowId, view);
        mount.onDispose(() => {
          view.dispose();
          windowViews.delete(windowId);
        });
        // Scrolled to and typed as saved, as soon as the app shows it.
        if (restore?.view) view.apply(restore.view, false);
        const dialogs = new WindowDialogs(() => {
          if (sessionReady) sessionSaver.schedule();
        }, mount.contentEl, hold);
        windowDialogs.set(windowId, dialogs);
        mount.onDispose(() => {
          dialogs.dispose();
          windowDialogs.delete(windowId);
        });
        const clicks = new WindowClicks(frame, dialogs, hold);
        windowClicks.set(frame, clicks);
        mount.onDispose(() => clicks.dispose());
        if (restore?.dialogs) dialogs.apply(restore.dialogs, false);
        const appHost = h("div", { class: "app" });
        mount.contentEl.appendChild(appHost);
        const busyLabel = h("span", { class: "busy-label" }, "Working…");
        const busy = h(
          "div",
          { class: "app-busy hidden", role: "status", ariaLive: "polite" },
          h("div", { class: "app-busy-inner" }, h("span", { class: "spinner" }), busyLabel),
        );
        mount.contentEl.appendChild(busy);
        let busyDepth = 0;

        const ctx: AppContext = {
          api: hold.guard(deps.api),
          store: deps.store,
          events: deps.events,
          toast: toast.forApp(app.id, app.name),
          notify: (options) =>
            notifications.notify({
              ...options,
              appId: app.id,
              appName: app.name,
              actionApp: options.actionApp ?? app.id,
            }),
          window: mount.window,
          root: appHost,
          params,
          ...(restore?.background ? { elsewhere: true } : {}),
          setTitle: (title: string) => mount.window.setTitle(title),
          refreshUser: async () => {
            const fresh = await deps.api.get<MeResponse>("/api/auth/me");
            deps.api.setCsrfToken(fresh.csrfToken);
            store.patch({
              user: fresh.user,
              features: fresh.features,
              permissions: fresh.permissions ?? null,
              csrfToken: fresh.csrfToken,
              sessionExpiresAt: fresh.sessionExpiresAt,
            });
          },
          openApp,
          desktop: desktopActions,
          withBusy: async <T,>(promise: Promise<T>, label?: string): Promise<T> => {
            busyDepth += 1;
            if (label) busyLabel.textContent = label;
            busy.classList.remove("hidden");
            try {
              return await promise;
            } finally {
              busyDepth = Math.max(0, busyDepth - 1);
              if (busyDepth === 0) busy.classList.add("hidden");
            }
          },
          onResize: (callback: () => void) => mount.onResize(callback),
          onDispose: (callback: () => void) => mount.onDispose(callback),
          onReopen: (callback: (next: unknown) => void) => {
            reopenListeners.set(windowId, callback);
            mount.onDispose(() => reopenListeners.delete(windowId));
          },
          saveState: (state: unknown) => {
            if (mount.window.isClosed()) return;
            windowParams.set(windowId, storableParams(state));
            if (sessionReady) sessionSaver.schedule();
          },
          onPlace: (callback: (next: unknown) => void) => {
            placeListeners.set(windowId, callback);
          },
          look: (name: string, source: LookSource) => view.look(name, source, Boolean(restore?.background)),
          dialog: (name: string, dialogParams?: unknown) => dialogs.session(name, dialogParams),
          onDialog: (name: string, reopen: (next: unknown) => void) => dialogs.register(name, reopen),
          onRequest: (handler: AppRequestHandler) => {
            if (!mount.window.isClosed()) requestHandlers.set(windowId, { appId: app.id, handle: handler });
          },
          onLive: (callback: (live: boolean) => void) => {
            liveListeners.add(callback);
            const stop = (): void => void liveListeners.delete(callback);
            mount.onDispose(stop);
            callback(othersHere);
            return stop;
          },
          writing: (on: boolean) => withKey(windowId, (key) => together?.writing(key, on)),
          shareText: (name: string, field: HTMLTextAreaElement, source: TextSource): TextShare => {
            const own = view.share(name, field, source);
            const tell = (what: SharedTextNews): void => withKey(windowId, (key) => together?.text(what, key, own.name));
            tell("shared");
            return {
              get live() {
                return together?.shares(windowKeys.get(windowId) ?? "", own.name) ?? false;
              },
              origin: () => together?.origin(windowKeys.get(windowId) ?? "", own.name) ?? null,
              typed: () => withKey(windowId, (key) => together?.typed(key, own.name, "")),
              sent: () => together?.sent(windowKeys.get(windowId) ?? "", own.name) ?? Promise.resolve(),
              saving: () => together?.saving(windowKeys.get(windowId) ?? "", own.name) ?? (() => undefined),
              settled: () => tell("settled"),
              fresh: () => tell("fresh"),
              dropped: () => tell("dropped"),
              moved: () => tell("moved"),
              end: () => {
                own.stop();
                tell("ended");
              },
            };
          },
        };
        let early: unknown[] = [];
        try {
          const instance = await app.mount(ctx);
          // What the app hands back ends with its window; at once when the
          // window was closed while the app was still loading.
          if (instance?.destroy) mount.onDispose(() => instance.destroy?.());
        } finally {
          early = starting.get(windowId) ?? [];
          starting.delete(windowId);
        }
        // Dialogs the window had open open again now that the app runs.
        dialogs.mounted();
        for (const next of early) reopenListeners.get(windowId)?.(next);
      },
      {
        // The windows of a saved session are all opened again.
        singleton: app.singleton && !(app.extraWindows && (restore || extra)),
        ...(restore ? { placement: restore.placement } : extra?.placement ? { placement: extra.placement } : {}),
        ...(restore?.background ? { background: true } : {}),
      },
    );
    if (!openBefore.has(handle.id)) {
      windowKeys.set(handle.id, restore?.key ?? newWindowKey());
      windowParams.set(handle.id, storableParams(params));
      if (restore) rememberPlace(handle.id, restore.placement);
      if (theirBar.length) renderTaskbar();
    } else if (params !== undefined) {
      // A singleton shown again with a new place to show.
      windowParams.set(handle.id, storableParams(params));
      reopenListeners.get(handle.id)?.(params);
    }
    if (sessionReady) sessionSaver.schedule();
  }

  function newWindow(appId: string, params?: unknown, place?: NewWindowPlace): void {
    const app = findApp(appId);
    if (!app?.extraWindows) {
      openApp(appId, params);
      return;
    }
    const windowsOf = (): string[] => {
      const own = new Set(wm.list().filter((win) => win.appId === appId).map((win) => win.id));
      return wm.stackOrder().filter((id) => own.has(id));
    };
    const before = windowsOf();
    if (place && "beside" in place) {
      // A second window that is there already is the one to share the screen with.
      if (!before.some((id) => id !== place.beside)) openApp(appId, params, undefined, {});
      const other = windowsOf().filter((id) => id !== place.beside).pop();
      if (other) wm.sideBySide(place.beside, other);
      return;
    }
    const placement = place ? wm.placeUnder(place.at.clientX, place.at.clientY, before[before.length - 1] ?? null) : undefined;
    openApp(appId, params, undefined, { placement });
  }

  // (An app's window on the server is alone there.)
  if (!options.solo) {
    disposers.push(
      bridgeFileDrops({ api: deps.api, toast, findApp, openApp: (appId, params) => openApp(appId, params) }),
      watchDragsOut({
        onAsked: (callback) => getRealtime(deps.events).on<{ id?: string }>("file.dragged", (data) => callback(data?.id ?? "")),
        hears: () => deps.events.status === "connected",
        toast,
      }),
    );
  }

  /**
   * Show an address in the web browser among the account's apps: in a window
   * of it that is open, the one in front first, or in a new one. False when
   * no app opens such addresses, so that the person's own browser does.
   */
  function browse({ url, kind }: Address): boolean {
    const app = browserFor(visibleApps(), kind, store.isAdmin());
    if (!app) return false;
    const windows = wm.list().filter((win) => win.appId === app.id).map((win) => win.id);
    const id = wm.stackOrder().reverse().find((one) => windows.includes(one)) ?? "";
    const reopen = reopenListeners.get(id);
    const early = starting.get(id);
    if (!reopen && !early) {
      openApp(app.id, { url });
      return true;
    }
    closePanel();
    wm.reveal(id);
    if (early) early.push({ url });
    else reopen?.({ url });
    return true;
  }
  // (An app's window on the server is alone there: its links stay as they are.)
  if (!options.solo) disposers.push(followLinks(window, browse));

  // ------------------------------------------------------- desktop session
  function samePlace(a: WindowPlacement, b: WindowPlacement): boolean {
    if (a.state !== b.state || a.minimized !== b.minimized || !a.hangs !== !b.hangs) return false;
    if (!sameSnap(a.snap, b.snap)) return false;
    if (!a.rect || !b.rect) return a.rect === b.rect;
    return (
      Math.round(a.rect.x) === Math.round(b.rect.x) &&
      Math.round(a.rect.y) === Math.round(b.rect.y) &&
      Math.round(a.rect.w) === Math.round(b.rect.w) &&
      Math.round(a.rect.h) === Math.round(b.rect.h)
    );
  }

  function sameSnap(a: SnapPlace | null | undefined, b: SnapPlace | null | undefined): boolean {
    if (!a || !b) return !a === !b;
    return sameRect(a, b) && (a.group ?? null) === (b.group ?? null);
  }

  function rememberPlace(id: string, saved: WindowPlacement): void {
    const shown = wm.placement(id);
    if (shown) sessionPlaces.set(id, { shown, saved: { ...saved, rect: saved.rect ? { ...saved.rect } : null } });
  }

  /**
   * A phone shows one window at a time: beside somebody at another device,
   * which one that is (and going home) is its own.
   */
  const ownScreen = (): boolean => wm.isMobile && (together?.beside() ?? false);

  /** Where a window is, for the session (see `sessionPlaces`). */
  function sessionPlacement(id: string): WindowPlacement | null {
    const placement = wm.placement(id);
    if (!placement) return null;
    const kept = sessionPlaces.get(id);
    if (kept) {
      // What a phone shows beside others is its own, also once they are gone:
      // only what somebody opens or puts away there later goes to the session.
      if (ownScreen()) kept.shown.minimized = placement.minimized;
      if (kept.shown.minimized !== placement.minimized) kept.shown.minimized = kept.saved.minimized = placement.minimized;
      const minimized = kept.saved.minimized;
      if (samePlace(kept.shown, placement)) return { ...kept.saved };
      sessionPlaces.delete(id);
      if (!ownScreen()) return placement;
      placement.minimized = minimized;
    }
    if (ownScreen()) rememberPlace(id, placement);
    return placement;
  }

  /** One window as the session keeps it (null: one it does not). */
  function captureWindow(id: string, appId: string): SavedWindow | null {
    const placement = sessionPlacement(id);
    const key = windowKeys.get(id);
    if (!placement || !key) return null;
    const rect = placement.rect;
    const entry: SavedWindow = {
      key,
      appId,
      rect:
        rect && rect.w > 0 && rect.h > 0
          ? savedRect(rect, placement.hangs ?? false)
          : null,
      state: placement.state,
      minimized: placement.minimized,
    };
    if (placement.state === "snapped" && placement.snap) {
      const { x, y, w, h: height, group } = placement.snap;
      entry.snap = group ? { x, y, w, h: height, group } : { x, y, w, h: height };
    }
    const params = windowParams.get(id);
    if (params !== undefined) entry.params = params;
    const view = windowViews.get(id)?.capture();
    if (view) entry.view = view;
    const dialogs = windowDialogs.get(id)?.capture();
    if (dialogs) entry.dialogs = dialogs;
    return entry;
  }

  /** The window in front as the others last heard it. */
  let toldFront: string | null = null;

  function captureSession(): SavedSession {
    const infos = new Map(wm.list().map((win) => [win.id, win]));
    const windows: SavedWindow[] = [];
    let focused: string | null = null;
    for (const id of wm.stackOrder().slice(-MAX_SESSION_WINDOWS)) {
      const info = infos.get(id);
      const entry = info ? captureWindow(id, info.appId) : null;
      if (!info || !entry) continue;
      windows.push(entry);
      if (info.focused && (!entry.minimized || ownScreen())) focused = entry.key;
    }
    // Going home on a phone is no change for the others.
    if (focused === null && ownScreen() && windows.some((entry) => entry.key === toldFront)) focused = toldFront;
    toldFront = focused;
    const stage = stageSize();
    const session: SavedSession = {
      version: 1,
      windows,
      focused,
      // (That of the account's own desktop: not of a phone, nor of a visitor's page.)
      stage: me.visit || wm.isMobile ? null : { w: Math.max(1, Math.round(stage.width)), h: Math.max(1, Math.round(stage.height)) },
    };
    const dialogs = desktopDialogs.capture();
    if (dialogs) session.dialogs = dialogs;
    return session;
  }

  /** The apps a session's windows need, as far as this page may open them. */
  const mayShow = (entry: SavedWindow | null | undefined): entry is SavedWindow =>
    Boolean(entry) &&
    typeof entry?.appId === "string" &&
    typeof entry.key === "string" &&
    isAppAllowed(entry.appId, store.get().permissions, store.isAdmin());

  /** A window of the same app, for apps that have only one. */
  function twinOf(entry: SavedWindow): string | null {
    const app = findApp(entry.appId);
    if (!app?.singleton || app.extraWindows) return null;
    return wm.list().find((win) => win.appId === entry.appId)?.id ?? null;
  }

  /**
   * Open a saved session's windows. Returns those of it that are open
   * already in another window (an app that has only one).
   */
  function restoreSession(session: SavedSession): SavedWindow[] {
    desktopDialogs.apply(session.dialogs ?? [], false);
    const twice: SavedWindow[] = [];
    for (const entry of session.windows.slice(-MAX_SESSION_WINDOWS)) {
      if (!mayShow(entry)) continue;
      if (twinOf(entry)) {
        twice.push(entry);
        continue;
      }
      openApp(entry.appId, entry.params, {
        key: entry.key,
        placement: placementOf(entry),
        view: entry.view,
        dialogs: entry.dialogs,
      });
    }
    if (session.focused) {
      for (const [id, key] of windowKeys) {
        if (key !== session.focused) continue;
        const win = wm.list().find((candidate) => candidate.id === id);
        if (win && !win.minimized) wm.focus(id);
      }
    }
    return twice;
  }

  /** Somebody works in this window here now, or did a moment ago. */
  function inHand(id: string): boolean {
    if (windowViews.get(id)?.inUse(IN_HAND_MS)) return true;
    const active = document.activeElement;
    return active instanceof HTMLIFrameElement && document.hasFocus() && (wm.element(id)?.contains(active) ?? false);
  }

  /** The window here that shows the session's window `key`. */
  function idOfKey(key: string): string | null {
    for (const [id, own] of windowKeys) if (own === key) return id;
    return null;
  }

  /**
   * Show what other pages changed: open, move, restack and close windows
   * until this page shows the same desktop. Windows stay mounted when they
   * only moved; their apps follow a new place (`ctx.onPlace`). Beside
   * somebody at another device, the window somebody works in here stays in
   * front. Returns what this page did not take over (see `SessionSyncOptions`).
   */
  function applySession(changes: SessionChanges, session: SavedSession): SessionChanges | null {
    const beside = together?.beside() ?? false;
    const follows = together?.following() ?? false;
    const front = wm.focusedWindowId();
    const mine = beside && !follows && front !== null && inHand(front);
    const kept: WindowChange[] = [];
    let twins = false;
    if (changes.dialogs) desktopDialogs.apply(changes.dialogs, true);

    for (const key of changes.closed ?? []) {
      const id = idOfKey(key);
      if (!id) continue;
      if (mine && id === front) offerAgain(id);
      wm.close(id);
    }

    const entries = new Map(session.windows.map((entry, at) => [entry.key, { entry, at }]));
    for (const change of changes.windows ?? []) {
      const saved = entries.get(change.key);
      let id = idOfKey(change.key);
      if (!id) {
        const entry = saved?.entry;
        if (!saved || !entry || !mayShow(entry)) continue;
        const twin = twinOf(entry);
        if (!twin) {
          openElsewhere(entry);
          continue;
        }
        // Opened here and there in the same moment, and the app has one
        // window: the one the server had first is that window everywhere.
        twins = true;
        const own = windowKeys.get(twin) ?? "";
        const ownAt = entries.get(own)?.at;
        if (ownAt !== undefined && ownAt < saved.at) {
          kept.push({ key: entry.key, appId: entry.appId, place: { rect: entry.rect, state: entry.state, minimized: entry.minimized } });
          continue;
        }
        if (ownAt !== undefined) kept.push({ key: own, appId: entry.appId });
        windowKeys.set(twin, entry.key);
        id = twin;
      }
      if (change.place && saved) {
        const target = placementOf(saved.entry);
        const current = sessionPlacement(id);
        if (!current || !samePlace(current, target)) {
          const shown = wm.placement(id);
          wm.arrange(id, ownScreen() && shown ? { ...target, minimized: shown.minimized } : target);
          rememberPlace(id, target);
        }
      }
      const params = "params" in change ? storableParams(change.params) : undefined;
      if (params !== undefined && JSON.stringify(params) !== JSON.stringify(windowParams.get(id))) {
        windowParams.set(id, params);
        try {
          placeListeners.get(id)?.(params);
        } catch (error) {
          console.error("an app could not show its new place", error);
        }
      }
      if (change.scroll || change.fields) {
        const fields = windowViews.get(id)?.follow({ scroll: change.scroll, fields: change.fields }, beside && !follows) ?? [];
        if (fields.length) kept.push({ key: change.key, fields });
      }
      if (change.dialogs) windowDialogs.get(id)?.apply(change.dialogs, true);
    }

    const stack = wm.stackOrder();
    let order = stack;
    if (changes.order) {
      const listed = changes.order.map(idOfKey).filter((id): id is string => id !== null);
      order = [...listed, ...stack.filter((id) => !listed.includes(id))];
    }
    const now = wm.focusedWindowId();
    let focus = now;
    if (front !== null && (mine || ownScreen()) && order.includes(front)) {
      order = [...order.filter((id) => id !== front), front];
      focus = front;
    } else if (follows) {
      const key = together?.leadKey();
      focus = (key ? idOfKey(key) : null) ?? now;
    } else if (!ownScreen() && ("focused" in changes || changes.order || (changes.windows ?? []).some((change) => change.appId))) {
      focus = session.focused ? idOfKey(session.focused) : null;
    }
    if (order.join() !== stack.join() || focus !== now) wm.setStack(order, focus);
    return kept.length || twins ? { windows: kept } : null;
  }

  /** A window somebody opened on another device. */
  function openElsewhere(entry: SavedWindow): void {
    const placement = placementOf(entry);
    // On a phone it waits in the taskbar.
    const own = ownScreen();
    openApp(entry.appId, entry.params, {
      key: entry.key,
      placement: own ? { ...placement, minimized: true } : placement,
      view: entry.view,
      dialogs: entry.dialogs,
      background: true,
    });
    const id = own ? idOfKey(entry.key) : null;
    if (id) rememberPlace(id, placement);
  }

  /** Somebody at another device closed the window that was in use here. */
  function offerAgain(id: string): void {
    const info = wm.list().find((win) => win.id === id);
    const entry = info && captureWindow(id, info.appId);
    if (!info || !entry) return;
    toast.info(`${together?.speaker() ?? "Another device"} closed it.`, {
      title: info.title,
      forcePopup: true,
      timeoutMs: 10_000,
      action: {
        label: "Open again",
        onClick: () =>
          openApp(entry.appId, entry.params, {
            key: newWindowKey(),
            placement: placementOf(entry),
            view: entry.view,
            dialogs: entry.dialogs,
          }),
      },
    });
  }

  async function startSession(fromMemory: SessionSnapshot | null): Promise<void> {
    // A failed load must not let the next change replace the saved windows
    // with whatever this page has open: try a few times first (once when
    // this page's own windows are at hand).
    let loaded: SessionUpdate | null = null;
    for (const wait of fromMemory ? [0] : [0, 2_000, 5_000]) {
      if (wait) await new Promise((resolve) => window.setTimeout(resolve, wait));
      if (disposed) return;
      try {
        loaded = await loadSession(deps.api);
        break;
      } catch {
        loaded = null;
      }
    }
    if (disposed) return;
    const newer = loaded?.session && (loaded.updatedAt ?? 0) > (fromMemory?.version ?? 0) ? loaded.session : null;
    if (fromMemory && !newer) {
      // Signed in again in this page: its windows, saved if they changed.
      restoreSession(fromMemory.session);
      sessionReady = true;
      sessionSaver.started({
        session: loaded?.session ?? null,
        version: loaded ? loaded.updatedAt : null,
        ...(loaded?.session ? { agreed: loaded.session } : {}),
      });
      sessionSaver.schedule();
      meetPages(pagesOpen);
      return;
    }
    // Somebody else's desktop is as large as it was on their screen.
    const stage = me.visit && loaded?.session?.stage;
    if (stage) showScreen({ width: stage.w, height: stage.h });
    // (On a slow line somebody opened windows already: they are not saved yet.)
    const early = captureSession().windows.map(({ key }) => key);
    const twice = loaded?.session ? restoreSession(loaded.session) : [];
    sessionReady = true;
    sessionSaver.started({
      session: loaded?.session ?? null,
      version: loaded ? loaded.updatedAt : null,
      // Windows saved twice (an app that has only one) are closed.
      ...(twice.length || early.length
        ? {
            agreed: agreedWithout(
              merged(captureSession(), { windows: twice.map(({ key, appId }) => ({ key, appId })) }),
              early,
              loaded?.session?.focused ?? null,
            ),
          }
        : {}),
    });
    if (!loaded || twice.length || early.length) sessionSaver.schedule();
    meetPages(pagesOpen);
  }

  // ------------------------------------------- others on the same desktop
  // Another page of the account is open (a second device, somebody else):
  // both show one desktop live, with everybody's pointers. That part of RAST
  // loads with the first other page.
  let pagesOpen = 0;
  let meeting = false;
  function meetPages(open: unknown): void {
    pagesOpen = typeof open === "number" ? open : 0;
    if (pagesOpen < 2 || !sessionReady || disposed || options.solo) return;
    if (together) {
      together.meet();
      return;
    }
    if (meeting) return;
    meeting = true;
    void loadPart(() => import("./together"))
      .then(async ({ startTogether, learnDevice }) => {
        await learnDevice();
        if (disposed) return;
        together = startTogether({
          csrf: () => store.get().csrfToken,
          saver: sessionSaver,
          desktop,
          windows: windowsLayer,
          tray: taskbarTray,
          wm,
          toast,
          idOf: idOfKey,
          keyOf: (id) => windowKeys.get(id) ?? null,
          view: (key) => windowViews.get(idOfKey(key) ?? "") ?? null,
          title: (key) => {
            const id = idOfKey(key);
            const info = id ? wm.list().find((win) => win.id === id) : undefined;
            return info ? (findApp(info.appId)?.name ?? info.title) : null;
          },
          showFrame: (id, frame) => showFrame(id, frame),
          putBack: (id) => {
            const saved = sessionPlaces.get(id)?.saved ?? wm.placement(id);
            if (!saved) return;
            wm.arrange(id, saved);
            rememberPlace(id, saved);
          },
          lead: (key) => {
            const id = idOfKey(key);
            if (id) wm.activate(id);
          },
          openPanel: (build, anchor) =>
            showPanel(
              "together",
              () => {
                const built = build();
                panelCleanup = built.dispose;
                return built.el;
              },
              anchor,
            ),
          closePanel,
          bar: () => shownBar().flatMap((id) => windowKeys.get(id) ?? []),
          showBar: (keys) => {
            theirBar = keys;
            renderTaskbar();
          },
          showScreen,
          live: (on) => {
            othersHere = on;
            for (const listener of [...liveListeners]) {
              try {
                listener(on);
              } catch (error) {
                console.error("an app could not hear who is here", error);
              }
            }
          },
        });
        together.meet();
      })
      .catch((error) => console.warn("the live desktop did not load", error))
      .finally(() => {
        meeting = false;
      });
  }
  disposers.push(() => {
    together?.dispose();
    together = null;
  });

  /** A window on its way in somebody else's hand: the session has it where it was until they let go. */
  function showFrame(id: string, frame: WindowFrame): void {
    const saved = sessionPlacement(id);
    wm.showFrame(id, frame);
    if (saved) rememberPlace(id, saved);
  }

  function openAccount(tab: string, section?: string): void {
    openApp("controlpanel", section ? { tab, section } : { tab });
  }

  const panelContext: PanelContext = {
    deps,
    desktop,
    serverOffset,
    openApp,
    openAccount,
    requestSignOut: () => void requestSignOut(),
    showShortcuts: () => showShortcuts(),
    showAbout: () => showAbout(),
    showPersonalize: () => showPersonalize(),
    setTheme: (preference) => setShellTheme(preference),
    showStatus: () => toggleStatusPanel(userButton),
    fullscreen: () =>
      fullscreenSupported()
        ? {
            label: isFullscreen() ? "Exit full screen" : "Full screen",
            icon: isFullscreen() ? "fullscreen-exit" : "fullscreen",
            toggle: () => switchFullscreen(),
          }
        : null,
    notify: (message, kind) => {
      if (kind === "error") toast.error(message);
      else if (kind === "warning") toast.warning(message);
      else if (kind === "success") toast.success(message);
      else toast.info(message);
    },
  };

  // ------------------------------------------------------------ desk icons
  function visibleApps(): AppDefinition[] {
    return appsForPermissions(store.get().permissions, store.isAdmin());
  }

  function isPinned(appId: string): boolean {
    return pinned.includes(appId);
  }

  function savePins(next: string[]): boolean {
    if (!appearance.isKnown) {
      toast.error("Your saved desktop could not be loaded yet, so the taskbar cannot be changed. Try again in a moment.");
      return false;
    }
    pinned = next;
    renderTaskbar();
    appsMoved();
    void appearance.saveTaskbarPins(next).then((ok) => {
      if (ok || disposed) return;
      toast.warning("Could not save the taskbar to your account. Showing the saved pins.");
      showSavedPins();
    });
    return true;
  }

  /** Pin an app at the end, or before the pin now at `index` (a drop on the taskbar). */
  function pinApp(appId: string, index?: number): void {
    if (isPinned(appId)) return;
    if (pinned.length >= MAX_PINNED) {
      toast.warning(`The taskbar holds ${MAX_PINNED} pinned apps. Unpin one first.`);
      return;
    }
    const next = index === undefined ? [...pinned, appId] : moveTo([...pinned, appId], appId, index);
    if (savePins(next)) toast.success(`Pinned ${findApp(appId)?.name ?? appId} to the taskbar`);
  }

  function unpinApp(appId: string): void {
    if (!isPinned(appId)) return;
    savePins(pinned.filter((id) => id !== appId));
  }

  function iconContextItems(app: AppDefinition): ContextMenuEntry[] {
    return [
      { label: "Open", icon: "arrowRight", onClick: () => openApp(app.id) },
      isPinned(app.id)
        ? { label: "Unpin from taskbar", icon: "unpin", onClick: () => unpinApp(app.id) }
        : { label: "Pin to taskbar", icon: "pin", onClick: () => pinApp(app.id) },
      { label: "Remove from desktop", icon: "close", onClick: () => removeFromDesktop(app.id) },
      "separator",
      { label: "Personalize…", icon: "wallpaper", onClick: () => showPersonalize() },
    ];
  }

  function removeFromDesktop(appId: string): void {
    if (shortcutsOnDesktop()) void desktopFiles.removeShortcuts(appId);
    else desktopIcons.remove(appId);
  }

  /** What apps (the Applications folder) may change on the desktop and taskbar. */
  const desktopActions: DesktopActions = {
    apps: visibleApps,
    isOnDesktop: (appId) => (shortcutsOnDesktop() ? desktopFiles.hasShortcut(appId) : desktopIcons.has(appId)),
    addToDesktop: (appId) => {
      const app = findApp(appId);
      if (shortcutsOnDesktop()) {
        if (app) void desktopFiles.addShortcut(app);
        return;
      }
      if (desktopIcons.add(appId)) toast.success(`Added ${app?.name ?? appId} to the desktop`);
    },
    removeFromDesktop: (appId) => removeFromDesktop(appId),
    isPinned,
    pin: pinApp,
    unpin: unpinApp,
    onChange: (changed) => {
      appsWatchers.add(changed);
      return () => void appsWatchers.delete(changed);
    },
    request: requestApp,
    newWindow,
  };

  /** The topmost window of `appId` that answers requests. */
  function requestTarget(appId: string): { id: string; handle: AppRequestHandler } | null {
    const order = wm.stackOrder();
    for (let index = order.length - 1; index >= 0; index -= 1) {
      const id = order[index] ?? "";
      const entry = requestHandlers.get(id);
      if (entry?.appId === appId) return { id, handle: entry.handle };
    }
    return null;
  }

  /** The window of `appId` with this key in the desktop session, when it answers requests. */
  function requestWindowByKey(appId: string, key: string): { id: string; handle: AppRequestHandler } | null {
    for (const [id, entryKey] of windowKeys) {
      if (entryKey !== key) continue;
      const entry = requestHandlers.get(id);
      if (entry?.appId === appId) return { id, handle: entry.handle };
    }
    return null;
  }

  /**
   * Hand `method` to a window of `appId`: the one with the session key
   * `key` (RAST AI keeps working in the window it started in), otherwise
   * the topmost, opening the app when none is open. Answers with the key of
   * the window that answered.
   */
  async function requestWindow(
    appId: string,
    method: string,
    params: unknown,
    key: string | null = null,
  ): Promise<{ result: unknown; window: string | null }> {
    const app = visibleApps().find((candidate) => candidate.id === appId);
    if (!app) throw new CodedError("no_app", `${findApp(appId)?.name ?? appId} is not available to this account`);
    let target = key ? requestWindowByKey(appId, key) : null;
    // A window the person closed took its document with it; only opening one
    // again goes to a new window.
    if (key && !target && method !== "rast.open" && method !== "rast.openFile") {
      throw new CodedError("window_closed", `${app.name}'s window was closed`);
    }
    if (!target) target = requestTarget(appId);
    if (!target) {
      // Open it, then wait for its window to start; a window already open
      // answers as soon as it has mounted, or not at all.
      const open = wm.list().some((win) => win.appId === appId);
      if (!open) openApp(appId);
      const until = Date.now() + (open ? 3000 : 20_000);
      while (!target && !disposed && Date.now() < until) {
        await new Promise((resolve) => setTimeout(resolve, 150));
        target = requestTarget(appId);
      }
    }
    if (!target) throw new Error(`${app.name} takes no commands`);
    const result = await target.handle(method, params ?? {});
    return { result, window: windowKeys.get(target.id) ?? null };
  }

  /** An AI program of the account's workspace uses the desktop (`rast desktop`). */
  let hand: Hand | null = null;
  async function requestByHand(claimed: ClaimedRequest, request: WindowRequest): Promise<WindowAnswer> {
    const name = (claimed.hand ?? "").slice(0, 40) || "A program";
    if (!hand) {
      const { startHand } = await loadPart(() => import("./hand"));
      if (disposed) throw new Error("the desktop closed");
      hand ??= startHand({
        desktop,
        windows: windowsLayer,
        wm,
        apps: visibleApps,
        openApp: (id, params) => openApp(id, params),
        idOf: idOfKey,
        keyOf: (id) => windowKeys.get(id) ?? null,
        // (Where a window is says so in its own words: `{ path: "/server/etc" }`.)
        guarded: (id) => (windowHolds.get(id)?.guarded ?? false) || /"\/server(\/|")/.test(JSON.stringify(windowParams.get(id) ?? null)),
        tell: (who, at) => together?.hand(who, at),
        stopped: () => void deps.api.del("/api/cli/asks").catch((error: unknown) => toast.error(errorMessage(error))),
      });
    }
    if (claimed.app === "rast.desktop") return { result: await hand.run(name, claimed.method, claimed.params), window: null };
    return hand.during(name, claimed.app, claimed.method, claimed.params, () => runRequest(request, claimed));
  }
  disposers.push(() => {
    hand?.dispose();
    hand = null;
  });

  async function requestApp(appId: string, method: string, params?: unknown): Promise<unknown> {
    return (await requestWindow(appId, method, params ?? {})).result;
  }

  /**
   * An app's window on the server (`options.solo`): the app's window alone,
   * maximized; the account's saved windows are neither opened nor saved.
   * The app's server reaches it through `window.__rastWindow`.
   */
  function startSolo(appId: string): void {
    const find = (): WindowInfo | undefined => wm.list().find((win) => win.appId === appId);
    const show = (params?: unknown): boolean => {
      if (!visibleApps().some((app) => app.id === appId)) return false;
      openApp(appId, params);
      const win = find();
      if (win && !win.maximized) wm.toggleMaximize(win.id);
      return Boolean(win);
    };
    (window as unknown as { __rastWindow?: unknown }).__rastWindow = {
      appId,
      open: (params?: unknown) => show(params),
      request: (method: string, params?: unknown) => requestApp(appId, method, params),
      answers: () => requestTarget(appId) !== null,
      state: () => {
        const win = find();
        return { open: Boolean(win), title: win?.title ?? "", dialogs: document.querySelectorAll(".modal-backdrop").length };
      },
      text: () => windowsLayer.innerText.slice(0, 200_000),
    };
    show();
  }

  // --------------------------------------------------------------- panels
  function closePanel(): void {
    panelCleanup?.();
    panelCleanup = null;
    if (panel) {
      panel.remove();
      panel = null;
      panelKind = null;
    }
    for (const trigger of desktop.querySelectorAll<HTMLElement>("[data-panel-trigger]")) {
      trigger.setAttribute("aria-expanded", "false");
    }
  }

  function showPanel(kind: string, builder: () => HTMLElement, anchor: HTMLElement): void {
    if (panelKind === kind) {
      closePanel();
      return;
    }
    closePanel();
    panel = builder();
    panel.dataset.panelKind = kind;
    panel.classList.add("panel-open");
    desktop.appendChild(panel);
    panelKind = kind;
    anchor.setAttribute("aria-expanded", "true");
  }

  function toggleStartPanel(anchor: HTMLElement): void {
    showPanel("start", () => buildStartMenu(panelContext, closePanel), anchor);
  }

  function toggleUserPanel(anchor: HTMLElement): void {
    showPanel("user", () => buildUserMenu(panelContext, closePanel), anchor);
  }

  function toggleStatusPanel(anchor: HTMLElement): void {
    showPanel("status", () => buildStatusPanel(panelContext, closePanel), anchor);
  }

  function toggleClockPanel(anchor: HTMLElement): void {
    showPanel("clock", () => buildClockPanel(panelContext, closePanel), anchor);
  }

  function toggleNotificationsPanel(anchor: HTMLElement): void {
    showPanel(
      "notifications",
      () => {
        const built = buildNotificationsPanel(panelContext, notifications, closePanel);
        panelCleanup = built.dispose;
        return built.el;
      },
      anchor,
    );
  }

  let customBindings: CustomKeybindings = loadCustomKeybindings();

  function showShortcuts(): void {
    showShortcutsDialog({
      onChange: () => {
        customBindings = loadCustomKeybindings();
      },
      onToggleFullscreen: () => switchFullscreen(),
      fullscreenSupported: fullscreenSupported(),
    });
  }

  function showAbout(): void {
    showAboutDialog(store.get().version, store.get().siteName);
  }

  function showPersonalize(): void {
    closePanel();
    if (!appearance.isKnown) {
      // Never open an editor seeded with defaults: saving it would replace
      // the account's real settings.
      void appearance
        .load(me.user.id)
        .then(() => {
          if (!disposed && appearance.isKnown) showPersonalize();
        })
        .catch((error) => {
          if (isStaleAppearanceError(error) || disposed) return;
          toast.error(`Could not load your saved appearance: ${errorMessage(error)}. Try again in a moment.`);
        });
      return;
    }
    void loadPart(() => import("./personalize")).then(({ openPersonalizeDialog }) => {
      if (!disposed) openPersonalizeDialog(personalizeOptions());
    }, (error) => toast.error(errorMessage(error)));
  }

  function personalizeOptions(): PersonalizeOptions {
    return {
      api: deps.api,
      events: deps.events,
      userId: me.user.id,
      toast,
      chooseFiles: async (wanted) => {
        const { chooseUploads } = await import("../apps/files/picker");
        const shell = { api: deps.api, store: deps.store, events: deps.events, toast, desktop: desktopActions, openApp };
        return (await chooseUploads(shell, wanted)) ?? [];
      },
      restoreTheme: () => {
        if (appearance.isKnown) store.setThemePreference(appearance.value.theme);
      },
      onApplied: (saved: Appearance) => {
        store.setThemePreference(saved.theme);
        applyAppearance(saved);
      },
    };
  }

  async function requestSignOut(): Promise<void> {
    closePanel();
    // Kept like a window's dialogs: confirming signs out the device it is
    // confirmed on, and closes it (as cancelled) everywhere else.
    const ok = await confirmDialog({
      title: "Sign out",
      message: "Sign out of RAST? Your windows, and what you typed in them, come back the next time you sign in.",
      confirmLabel: "Sign out",
      danger: true,
      session: desktopDialogs.session("sign-out"),
    });
    if (!ok) return;
    if (sessionReady) await sessionSaver.flush();
    try {
      await deps.api.post("/api/auth/logout");
    } catch {
      /* the session may already be gone */
    }
    appearance.clear();
    applyAppearance(DEFAULT_APPEARANCE);
    dispose();
    store.patch({ user: null, csrfToken: "" });
    options.onSignedOut("You have been signed out.");
  }

  // ------------------------------------------------------------- wallpaper
  desktop.addEventListener("contextmenu", (event) => {
    const target = event.target as HTMLElement;
    if (target.closest(".window, .taskbar, .menu-panel, .desktop-icon, .toast, .context-menu, .modal-backdrop")) return;
    event.preventDefault();
    const fileItems = desktopFiles.menuItems(event.clientX, event.clientY);
    const items: ContextMenuEntry[] = [
      ...fileItems,
      ...(fileItems.length > 0 ? (["separator"] as ContextMenuEntry[]) : []),
      { label: "Applications", icon: "apps", onClick: () => openApp("launcher") },
      ...(shortcutsOnDesktop()
        ? []
        : [
            {
              label: "Reset icon layout",
              icon: "grid",
              onClick: () => desktopIcons.reset(),
              disabled: !desktopIcons.isCustomized(),
            } as ContextMenuEntry,
          ]),
      "separator",
      { label: "Personalize…", icon: "wallpaper", onClick: () => showPersonalize() },
      { label: "Display settings…", icon: "monitor", onClick: () => openDisplaySettings() },
      { label: "Widgets…", icon: "activity", onClick: () => widgets.openCatalog() },
      { label: "Task View", icon: "sessions", shortcut: "Ctrl+Alt+Tab", onClick: () => switcher.toggleTaskView(true) },
      { label: "Show desktop", icon: "monitor", shortcut: "Alt+D", onClick: () => toggleShowDesktop(), disabled: wm.list().length === 0 },
      ...fullscreenMenuItem(),
      "separator",
      { label: "Open Control Panel", icon: "control", onClick: () => openAccount("profile") },
      { label: "Open Activity Logs", icon: "logs", onClick: () => openApp("logs") },
      "separator",
      { label: "Keyboard shortcuts", icon: "grid", shortcut: "?", onClick: () => showShortcuts() },
      { label: "About RAST", icon: "info", onClick: () => showAbout() },
      "separator",
      { label: "Sign out", icon: "logout", danger: true, onClick: () => void requestSignOut() },
    ];
    contextMenu(event.clientX, event.clientY, items, { ariaLabel: "Desktop menu" });
  });

  // -------------------------------------------------------------- taskbar
  const startButton = h(
    "button",
    {
      class: "taskbar-start",
      type: "button",
      ariaLabel: "Open start menu",
      ariaExpanded: false,
      dataset: { tip: `Start menu (${startMenuHint().tip})`, panelTrigger: "start" },
      onClick: () => toggleStartPanel(startButton),
    },
    iconSvg("logo", 23),
  );

  const taskbarApps = h("div", { class: "taskbar-apps" });

  const connectionButton = h("button", {
    class: "tray-button tray-connection",
    type: "button",
    ariaLabel: "Connection status",
    ariaExpanded: false,
    dataset: { panelTrigger: "status", tip: "Live connection status" },
    onClick: () => toggleStatusPanel(connectionButton),
  });

  const themeButton = h("button", {
    class: "tray-button tray-theme",
    type: "button",
    ariaLabel: "Switch theme",
    dataset: { tip: "Switch dark / light mode" },
    onClick: () => setShellTheme(store.get().theme === "dark" ? "light" : "dark"),
  });

  // Full screen for the whole desktop (also Ctrl+Shift+F and the menus).
  const platform = detectPlatform();
  const fullscreenButton = h("button", {
    class: "tray-button tray-fullscreen",
    type: "button",
    onClick: () => switchFullscreen(),
  });
  fullscreenButton.hidden = !fullscreenSupported();
  function showFullscreenState(): void {
    const on = isFullscreen();
    const label = on ? "Exit full screen" : "Full screen";
    const tip = `${label} (${fullscreenShortcutLabel(platform)}${on ? " or Esc" : ""})`;
    fullscreenButton.replaceChildren(iconSvg(on ? "fullscreen-exit" : "fullscreen", 18));
    fullscreenButton.setAttribute("aria-label", label);
    fullscreenButton.setAttribute("aria-pressed", String(on));
    fullscreenButton.dataset.tip = tip;
  }
  function switchFullscreen(): void {
    toggleFullscreen().catch((error) => toast.error(`Full screen is unavailable here: ${errorMessage(error)}`));
  }
  function fullscreenMenuItem(): ContextMenuEntry[] {
    if (!fullscreenSupported()) return [];
    const on = isFullscreen();
    return [
      {
        label: on ? "Exit full screen" : "Full screen",
        icon: on ? "fullscreen-exit" : "fullscreen",
        shortcut: fullscreenShortcutLabel(platform),
        onClick: () => switchFullscreen(),
      },
    ];
  }
  showFullscreenState();
  disposers.push(onFullscreenChange(showFullscreenState));

  const clockTime = h("span", { class: "tray-clock-time" });
  const clockDate = h("span", { class: "tray-clock-date" });
  const clockButton = h(
    "button",
    {
      class: "tray-clock",
      type: "button",
      ariaLabel: "Date and time",
      ariaExpanded: false,
      dataset: { panelTrigger: "clock", tip: "Date, time and server time" },
      onClick: () => toggleClockPanel(clockButton),
    },
    clockTime,
    clockDate,
  );

  const userAvatar = h("span", { class: "avatar" });
  const userName = h("span", { class: "user-chip-name" });
  const userRole = h("span", { class: "user-chip-role" });
  const userButton = h(
    "button",
    {
      class: "user-chip",
      type: "button",
      ariaLabel: "Account menu",
      ariaExpanded: false,
      dataset: { panelTrigger: "user", tip: "Account menu" },
      onClick: () => toggleUserPanel(userButton),
    },
    userAvatar,
    h("span", { class: "user-chip-text" }, userName, userRole),
  );

  const notifIcon = h("span", { class: "tray-notif-icon" }, iconSvg("bell", 18));
  const notifBadge = h("span", { class: "tray-notif-badge", hidden: true });
  const notificationButton = h(
    "button",
    {
      class: "tray-button tray-notifications",
      type: "button",
      ariaLabel: "Notifications",
      ariaExpanded: false,
      dataset: { panelTrigger: "notifications", tip: "Notifications" },
      onClick: () => toggleNotificationsPanel(notificationButton),
    },
    notifIcon,
    notifBadge,
  );
  disposers.push(
    notifications.subscribe((state) => {
      notifIcon.replaceChildren(iconSvg(state.dnd ? "bell-off" : "bell", 18));
      notificationButton.classList.toggle("is-dnd", state.dnd);
      if (state.unreadCount > 0) {
        notifBadge.textContent = state.unreadCount > 99 ? "99+" : String(state.unreadCount);
        notifBadge.hidden = false;
      } else {
        notifBadge.hidden = true;
      }
      const label = state.dnd
        ? `Notifications (Do Not Disturb${state.unreadCount > 0 ? `, ${state.unreadCount} unread` : ""})`
        : state.unreadCount > 0
          ? `Notifications (${state.unreadCount} unread)`
          : "Notifications";
      notificationButton.setAttribute("aria-label", label);
      notificationButton.dataset.tip = label;
    }),
  );
  if (!options.solo) void notifications.refresh();

  const paletteButton = h(
    "button",
    {
      class: "tray-button taskbar-palette-btn",
      type: "button",
      ariaLabel: "Command Palette",
      onClick: () => {
        closePanel();
        commandPalette.toggle();
      },
    },
    iconSvg("search", 16),
  );
  paletteButton.dataset.tip = "Command Palette (Ctrl+Shift+P / Alt+K)";

  const taskbarTray = h("div", { class: "taskbar-tray" }, connectionButton, notificationButton, themeButton, fullscreenButton, clockButton, userButton);
  taskbar.append(startButton, paletteButton, taskbarApps, taskbarTray);

  // ------------------------------------------------------ taskbar tooltips
  // One themed tooltip for every taskbar control (`data-tip`), shown on hover
  // after a short delay and immediately on keyboard focus, always kept inside
  // the viewport (above the control, or below if there is no room).
  const taskbarTooltip = h("div", { class: "taskbar-tooltip", role: "tooltip", ariaHidden: true });
  document.body.appendChild(taskbarTooltip);
  disposers.push(() => taskbarTooltip.remove());
  let tooltipAnchor: HTMLElement | null = null;
  let tooltipTimer: number | undefined;
  const TOOLTIP_DELAY_MS = 450;
  const TOOLTIP_MARGIN = 8;

  function placeTaskbarTooltip(anchor: HTMLElement): void {
    const text = anchor.dataset.tip;
    if (!text || !anchor.isConnected) {
      hideTaskbarTooltip();
      return;
    }
    taskbarTooltip.textContent = text;
    taskbarTooltip.style.left = "0px";
    taskbarTooltip.style.top = "0px";
    // Measured on screen, placed in desktop pixels (see core/display.ts).
    const anchorRect = rectToStage(anchor.getBoundingClientRect());
    const tipRect = rectToStage(taskbarTooltip.getBoundingClientRect());
    const stage = stageSize();
    const maxLeft = Math.max(TOOLTIP_MARGIN, stage.width - tipRect.width - TOOLTIP_MARGIN);
    const maxTop = Math.max(TOOLTIP_MARGIN, stage.height - tipRect.height - TOOLTIP_MARGIN);
    const edge = taskbarEdge();
    let left: number;
    let top: number;
    if (edge === "left" || edge === "right") {
      // Beside a vertical taskbar, on the desktop side.
      top = Math.min(Math.max(anchorRect.top + anchorRect.height / 2 - tipRect.height / 2, TOOLTIP_MARGIN), maxTop);
      left = edge === "left" ? anchorRect.right + TOOLTIP_MARGIN : anchorRect.left - tipRect.width - TOOLTIP_MARGIN;
      left = Math.min(Math.max(left, TOOLTIP_MARGIN), maxLeft);
    } else {
      left = Math.min(Math.max(anchorRect.left + anchorRect.width / 2 - tipRect.width / 2, TOOLTIP_MARGIN), maxLeft);
      top = edge === "top" ? anchorRect.bottom + TOOLTIP_MARGIN : anchorRect.top - tipRect.height - TOOLTIP_MARGIN;
      if (top < TOOLTIP_MARGIN) top = anchorRect.bottom + TOOLTIP_MARGIN;
      top = Math.min(top, maxTop);
    }
    taskbarTooltip.style.left = `${Math.round(left)}px`;
    taskbarTooltip.style.top = `${Math.round(top)}px`;
    taskbarTooltip.classList.add("is-visible");
  }

  function showTaskbarTooltip(anchor: HTMLElement, delay: number): void {
    window.clearTimeout(tooltipTimer);
    tooltipAnchor = anchor;
    // Moving between controls while a tooltip is open switches immediately.
    const wait = taskbarTooltip.classList.contains("is-visible") ? 0 : delay;
    tooltipTimer = window.setTimeout(() => {
      if (tooltipAnchor === anchor && !disposed) placeTaskbarTooltip(anchor);
    }, wait);
  }

  function hideTaskbarTooltip(): void {
    window.clearTimeout(tooltipTimer);
    tooltipTimer = undefined;
    tooltipAnchor = null;
    taskbarTooltip.classList.remove("is-visible");
  }

  const tipTarget = (target: EventTarget | null): HTMLElement | null =>
    target instanceof Element ? target.closest<HTMLElement>("[data-tip]") : null;
  taskbar.addEventListener("pointerover", (event) => {
    if (event.pointerType === "touch") return;
    const anchor = tipTarget(event.target);
    if (anchor && anchor !== tooltipAnchor) showTaskbarTooltip(anchor, TOOLTIP_DELAY_MS);
  });
  taskbar.addEventListener("pointerout", (event) => {
    const next = tipTarget(event.relatedTarget);
    if (next && next === tooltipAnchor) return;
    if (!next) hideTaskbarTooltip();
  });
  taskbar.addEventListener("focusin", (event) => {
    const anchor = tipTarget(event.target);
    if (anchor && anchor.matches(":focus-visible")) showTaskbarTooltip(anchor, 0);
  });
  taskbar.addEventListener("focusout", () => hideTaskbarTooltip());
  taskbar.addEventListener("pointerdown", () => hideTaskbarTooltip());
  const onTooltipKey = (event: KeyboardEvent): void => {
    if (event.key === "Escape" && tooltipAnchor) hideTaskbarTooltip();
  };
  document.addEventListener("keydown", onTooltipKey);
  disposers.push(() => document.removeEventListener("keydown", onTooltipKey));

  // ------------------------------------------------------- taskbar density
  // When the app strip runs out of room the tray drops its secondary text
  // (`is-tight`) or the buttons become icon-only (`is-compact`), see
  // fitTaskbar; past that the strip scrolls (`is-scrollable`). Names stay
  // available as tooltips and accessible names. Phones: taskbar.css.
  let densityFrame = 0;
  function updateTaskbarDensity(): void {
    densityFrame = 0;
    if (disposed) return;
    const apply = (density: TaskbarDensity): void => {
      taskbar.classList.toggle("is-tight", density.tight);
      taskbar.classList.toggle("is-compact", density.compact);
      taskbar.classList.toggle("is-scrollable", density.scrollable);
    };
    if (isVerticalTaskbar()) {
      // A vertical taskbar shows icons only (taskbar.css).
      apply({ tight: false, compact: false, scrollable: taskbarApps.scrollHeight > taskbarApps.clientHeight + 1 });
      return;
    }
    apply(
      fitTaskbar((density) => {
        apply(density);
        return taskbarApps.scrollWidth > taskbarApps.clientWidth + 1;
      }),
    );
  }
  function scheduleTaskbarDensity(): void {
    if (densityFrame || disposed) return;
    densityFrame = window.requestAnimationFrame(updateTaskbarDensity);
  }
  if (typeof ResizeObserver === "function") {
    const densityObserver = new ResizeObserver(() => scheduleTaskbarDensity());
    densityObserver.observe(taskbar);
    disposers.push(() => densityObserver.disconnect());
  } else {
    window.addEventListener("resize", scheduleTaskbarDensity);
    disposers.push(() => window.removeEventListener("resize", scheduleTaskbarDensity));
  }
  disposers.push(() => {
    if (densityFrame) window.cancelAnimationFrame(densityFrame);
  });

  function taskbarWindowButton(win: WindowInfo): HTMLButtonElement {
    const app = findApp(win.appId);
    const button = h(
      "button",
      {
        class: `taskbar-app${win.focused && !win.minimized ? " is-active" : ""}${win.minimized ? " is-minimized" : ""}`,
        type: "button",
        ariaLabel: `${app?.name ?? win.title}${win.minimized ? " (minimized)" : ""}`,
        dataset: {
          tip: win.minimized ? `${win.title} (minimized)` : win.title,
          // Pinned apps move among the pins, other windows among each other.
          reorderGroup: isPinned(win.appId) ? "pinned" : "running",
          reorderKey: isPinned(win.appId) ? win.appId : win.id,
          win: win.id,
        },
        onClick: () => {
          if (win.minimized) wm.toggleMinimize(win.id);
          else if (win.focused) wm.minimize(win.id);
          else wm.focus(win.id);
        },
      },
      h(
        "span",
        { class: "taskbar-app-icon", dataset: { app: win.appId } },
        appIconSvg(win.appId, win.icon || app?.icon || "grid", 17),
      ),
      // The application's name only; the window title (e.g. "Control Panel —
      // Profile") stays in the tooltip to tell several windows apart.
      h("span", { class: "taskbar-app-label" }, app?.name || win.title || "Window"),
      h("span", { class: "taskbar-app-indicator", ariaHidden: true }),
    );
    button.addEventListener("auxclick", (event) => {
      if (event.button === 1) wm.close(win.id);
    });
    button.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      const items: ContextMenuEntry[] = [
        { label: win.minimized ? "Restore" : "Focus", icon: "arrowRight", onClick: () => (win.minimized ? wm.toggleMinimize(win.id) : wm.focus(win.id)) },
        { label: "Minimize", icon: "minimize", onClick: () => wm.minimize(win.id), disabled: win.minimized },
        win.maximized
          ? { label: "Restore size", icon: "restore", onClick: () => wm.toggleMaximize(win.id) }
          : { label: "Maximize", icon: "maximize", onClick: () => wm.toggleMaximize(win.id) },
        ...(app?.extraWindows ? [{ label: "New window", icon: "new-window", onClick: () => newWindow(win.appId) }] : []),
        "separator",
        isPinned(win.appId)
          ? { label: "Unpin from taskbar", icon: "unpin", onClick: () => unpinApp(win.appId) }
          : { label: "Pin to taskbar", icon: "pin", onClick: () => pinApp(win.appId) },
        "separator",
        { label: "Close window", icon: "close", danger: true, onClick: () => wm.close(win.id) },
      ];
      contextMenu(event.clientX, event.clientY, items, { ariaLabel: `${app?.name ?? "Window"} menu` });
    });
    return button;
  }

  function pinnedButton(app: AppDefinition): HTMLButtonElement {
    const button = h(
      "button",
      {
        class: "taskbar-app is-pinned",
        type: "button",
        ariaLabel: `Open ${app.name}`,
        dataset: { tip: `${app.name} — ${app.description}`, reorderGroup: "pinned", reorderKey: app.id },
        onClick: () => openApp(app.id),
      },
      h(
        "span",
        { class: "taskbar-app-icon", dataset: { app: app.id } },
        appIconSvg(app.id, app.icon, 17),
      ),
      h("span", { class: "taskbar-app-label" }, app.name),
      h("span", { class: "taskbar-app-indicator", ariaHidden: true }),
    );
    button.addEventListener("contextmenu", (event) => {
      event.preventDefault();
      contextMenu(
        event.clientX,
        event.clientY,
        [
          { label: `Open ${app.name}`, icon: "arrowRight", onClick: () => openApp(app.id) },
          { label: "Unpin from taskbar", icon: "unpin", onClick: () => unpinApp(app.id) },
          "separator",
          { label: "Personalize…", icon: "wallpaper", onClick: () => showPersonalize() },
        ],
        { ariaLabel: app.name },
      );
    });
    return button;
  }

  // ------------------------------------------------------- taskbar order
  // Like Windows, buttons are dragged into a new order along the taskbar:
  // pinned apps among the pins (saved with the account), other windows among
  // each other. Alt+arrow moves the focused button one place.
  interface ReorderEntry {
    key: string;
    els: HTMLElement[];
    start: number;
    end: number;
  }
  interface Reorder {
    group: string;
    key: string;
    active: boolean;
    pointerId: number;
    vertical: boolean;
    startPoint: number;
    startCross: number;
    entries: ReorderEntry[];
    from: number;
    index: number;
    holdTimer: number | undefined;
    source: HTMLElement;
  }
  const TASKBAR_HOLD_MS = 500;
  const REORDER_THRESHOLD = 5;
  const REORDER_TOUCH_SLOP = 8;
  const REORDER_HOLD_MS = 400;
  let reorder: Reorder | null = null;
  let reorderClickGuard = 0;

  function taskbarEdge(): string {
    return document.documentElement.dataset.taskbar ?? "bottom";
  }
  function isVerticalTaskbar(): boolean {
    const edge = taskbarEdge();
    return edge === "left" || edge === "right";
  }

  /** The buttons of one group in taskbar order, one entry per key (an app's windows share one). */
  function reorderEntries(group: string, vertical: boolean): ReorderEntry[] {
    const entries: ReorderEntry[] = [];
    for (const el of taskbarApps.querySelectorAll<HTMLElement>(".taskbar-app[data-reorder-group]")) {
      if (el.dataset.reorderGroup !== group) continue;
      const key = el.dataset.reorderKey ?? "";
      const rect = el.getBoundingClientRect();
      const start = vertical ? rect.top : rect.left;
      const end = vertical ? rect.bottom : rect.right;
      const last = entries[entries.length - 1];
      if (last && last.key === key) {
        last.els.push(el);
        last.end = Math.max(last.end, end);
      } else {
        entries.push({ key, els: [el], start, end });
      }
    }
    return entries;
  }

  function shiftEntry(entry: ReorderEntry, by: number, vertical: boolean): void {
    const value = by === 0 ? "" : `translate${vertical ? "Y" : "X"}(${Math.round(by / displayFactor())}px)`;
    for (const el of entry.els) el.style.transform = value;
  }

  /** Save a new order of one group's keys (as shown). */
  function commitOrder(group: string, keys: string[]): void {
    if (group === "pinned") {
      // Pins not shown (an app this account cannot open now) keep their slots.
      const shown = new Set(keys);
      const queue = [...keys];
      const next = pinned.map((id) => (shown.has(id) ? (queue.shift() ?? id) : id));
      if (JSON.stringify(next) !== JSON.stringify(pinned)) savePins(next);
      else renderTaskbar();
    } else {
      runningOrder = keys;
      theirBar = [];
      renderTaskbar();
      together?.changed();
    }
  }

  /** Lay the desktop out as on a screen of this size: every window where it is there. */
  function showScreen(size: { width: number; height: number }): void {
    const places = wm.list().map(({ id, minimized }) => [id, sessionPlacement(id), minimized] as const);
    if (!showStageOf(size)) return;
    for (const [id, place, minimized] of places) {
      if (!place) continue;
      wm.arrange(id, ownScreen() ? { ...place, minimized } : place);
      rememberPlace(id, place);
    }
  }
  if (me.visit) disposers.push(() => showStageOf(null));

  function activateReorder(state: Reorder): void {
    state.active = true;
    state.entries = reorderEntries(state.group, state.vertical);
    state.from = state.entries.findIndex((entry) => entry.key === state.key);
    if (state.from === -1 || state.entries.length < 2) {
      reorder = null;
      return;
    }
    state.index = state.from;
    hideTaskbarTooltip();
    taskbarApps.classList.add("is-reordering");
    for (const el of state.entries[state.from]!.els) el.classList.add("is-dragging");
    try {
      state.source.setPointerCapture(state.pointerId);
    } catch {
      // The pointer is gone already; the next pointerup ends the drag.
    }
  }

  function moveReorder(state: Reorder, point: number): void {
    const { entries, from, vertical } = state;
    const dragged = entries[from]!;
    const first = entries[0]!;
    const last = entries[entries.length - 1]!;
    // The button stays within its group.
    const delta = Math.max(first.start - dragged.start, Math.min(last.end - dragged.end, point - state.startPoint));
    shiftEntry(dragged, delta, vertical);
    const others = entries.filter((_, i) => i !== from);
    const centre = (dragged.start + dragged.end) / 2 + delta;
    state.index = dropIndex(
      others.map((entry) => (entry.start + entry.end) / 2),
      centre,
    );
    const gap = entries.length > 1 ? Math.max(0, (entries[1]!.start - entries[0]!.end)) : 0;
    const span = dragged.end - dragged.start + gap;
    others.forEach((entry, i) => {
      let by = 0;
      if (i >= from && i < state.index) by = -span;
      else if (i < from && i >= state.index) by = span;
      shiftEntry(entry, by, vertical);
    });
  }

  function endReorder(commit: boolean): void {
    const state = reorder;
    reorder = null;
    if (!state) return;
    window.clearTimeout(state.holdTimer);
    if (!state.active) return;
    taskbarApps.classList.remove("is-reordering");
    for (const entry of state.entries) {
      shiftEntry(entry, 0, state.vertical);
      for (const el of entry.els) el.classList.remove("is-dragging");
    }
    // The click that ends a drag does not open or minimize anything.
    reorderClickGuard = Date.now() + 350;
    const keys = state.entries.map((entry) => entry.key);
    if (commit && state.index !== state.from) commitOrder(state.group, moveTo(keys, state.key, state.index));
    else renderTaskbar();
  }

  taskbarApps.addEventListener("pointerdown", (event) => {
    if (event.button !== 0 || !event.isPrimary || reorder) return;
    const button = event.target instanceof Element ? event.target.closest<HTMLElement>(".taskbar-app[data-reorder-group]") : null;
    if (!button) return;
    const vertical = isVerticalTaskbar();
    const state: Reorder = {
      group: button.dataset.reorderGroup ?? "",
      key: button.dataset.reorderKey ?? "",
      active: false,
      pointerId: event.pointerId,
      vertical,
      startPoint: vertical ? event.clientY : event.clientX,
      startCross: vertical ? event.clientX : event.clientY,
      entries: [],
      from: -1,
      index: -1,
      holdTimer: undefined,
      source: button,
    };
    reorder = state;
    // Touch: hold still first, so a swipe still scrolls the taskbar.
    if (event.pointerType === "touch") {
      state.holdTimer = window.setTimeout(() => {
        if (reorder === state && !state.active) activateReorder(state);
      }, REORDER_HOLD_MS);
    }
  });
  const onReorderMove = (event: PointerEvent): void => {
    const state = reorder;
    if (!state || event.pointerId !== state.pointerId) return;
    const point = state.vertical ? event.clientY : event.clientX;
    const cross = state.vertical ? event.clientX : event.clientY;
    if (!state.active) {
      const distance = Math.hypot(point - state.startPoint, cross - state.startCross);
      if (event.pointerType === "touch") {
        if (distance > REORDER_TOUCH_SLOP) endReorder(false);
        return;
      }
      if (distance < REORDER_THRESHOLD) return;
      activateReorder(state);
      if (!reorder) return;
    }
    event.preventDefault();
    moveReorder(state, point);
  };
  const onReorderUp = (event: PointerEvent): void => {
    if (reorder && event.pointerId === reorder.pointerId) endReorder(true);
  };
  const onReorderCancel = (event: PointerEvent): void => {
    if (reorder && event.pointerId === reorder.pointerId) endReorder(false);
  };
  document.addEventListener("pointermove", onReorderMove);
  document.addEventListener("pointerup", onReorderUp);
  document.addEventListener("pointercancel", onReorderCancel);
  disposers.push(() => {
    document.removeEventListener("pointermove", onReorderMove);
    document.removeEventListener("pointerup", onReorderUp);
    document.removeEventListener("pointercancel", onReorderCancel);
  });
  // While a touch drag runs the taskbar does not scroll.
  taskbarApps.addEventListener(
    "touchmove",
    (event) => {
      if (reorder?.active) event.preventDefault();
    },
    { passive: false },
  );
  taskbarApps.addEventListener(
    "click",
    (event) => {
      if (Date.now() >= reorderClickGuard) return;
      event.stopPropagation();
      event.preventDefault();
    },
    true,
  );
  taskbarApps.addEventListener(
    "contextmenu",
    (event) => {
      if (!reorder?.active && Date.now() >= reorderClickGuard) return;
      event.stopPropagation();
      event.preventDefault();
    },
    true,
  );
  const onReorderEscape = (event: KeyboardEvent): void => {
    if (event.key === "Escape" && reorder?.active) {
      event.preventDefault();
      endReorder(false);
    }
  };
  document.addEventListener("keydown", onReorderEscape);
  disposers.push(() => document.removeEventListener("keydown", onReorderEscape));

  // Alt+arrow: move the focused button one place (along the taskbar).
  taskbarApps.addEventListener("keydown", (event) => {
    if (!event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const step = event.key === "ArrowLeft" || event.key === "ArrowUp" ? -1 : event.key === "ArrowRight" || event.key === "ArrowDown" ? 1 : 0;
    if (step === 0) return;
    const button = event.target instanceof Element ? event.target.closest<HTMLElement>(".taskbar-app[data-reorder-group]") : null;
    if (!button) return;
    event.preventDefault();
    const group = button.dataset.reorderGroup ?? "";
    const key = button.dataset.reorderKey ?? "";
    const keys = reorderEntries(group, isVerticalTaskbar()).map((entry) => entry.key);
    const from = keys.indexOf(key);
    const to = from + step;
    if (from === -1 || to < 0 || to >= keys.length) return;
    commitOrder(group, moveTo(keys, key, to));
    const moved = [...taskbarApps.querySelectorAll<HTMLElement>(".taskbar-app[data-reorder-group]")].find(
      (el) => el.dataset.reorderGroup === group && el.dataset.reorderKey === key,
    );
    moved?.focus();
  });

  /** The focused window whose button was last scrolled into view. */
  let revealedWindow: string | null = null;

  const slotsOf = (windows: WindowInfo[]): Array<TaskbarSlot<WindowInfo>> =>
    taskbarSlots(
      pinned,
      windows,
      (appId) => Boolean(findApp(appId)) && isAppAllowed(appId, store.get().permissions, store.isAdmin()),
      runningOrder,
    );

  /** The windows as the taskbar has them. */
  const shownBar = (): string[] => slotsOf(wm.list()).flatMap((slot) => (slot.kind === "window" ? [slot.win.id] : []));

  function renderTaskbar(): void {
    if (disposed) return;
    const scrolled = { left: taskbarApps.scrollLeft, top: taskbarApps.scrollTop };
    taskbarApps.replaceChildren();
    if (reorder?.active) return;
    const windows = wm.list();
    const led = theirBar.map(idOfKey).filter((id): id is string => id !== null);
    runningOrder = [...led, ...runningOrder.filter((id) => !led.includes(id))].filter((id) => windows.some((win) => win.id === id));
    const slots = slotsOf(windows);
    let shownWindows = 0;
    for (const [index, slot] of slots.entries()) {
      if (slot.kind === "launcher") {
        taskbarApps.appendChild(pinnedButton(findApp(slot.appId)!));
        continue;
      }
      if (shownWindows >= MAX_TASKBAR_WINDOWS) {
        const remaining = slots
          .slice(index)
          .flatMap((entry) => (entry.kind === "window" ? [entry.win] : []));
        const more = h(
          "button",
          {
            class: "taskbar-app is-more",
            type: "button",
            ariaLabel: `${remaining.length} more windows`,
            dataset: { tip: `${remaining.length} more windows` },
          },
          iconSvg("more", 18),
          h("span", { class: "taskbar-app-label" }, `+${remaining.length}`),
        );
        more.addEventListener("click", () => {
          const rect = more.getBoundingClientRect();
          contextMenu(
            rect.left,
            rect.top,
            remaining.map<ContextMenuEntry>((entry) => ({
              label: entry.title || findApp(entry.appId)?.name || "Window",
              icon: entry.icon || "grid",
              onClick: () => wm.focus(entry.id),
            })),
            // Under the button, or above it when the taskbar is at the bottom.
            { ariaLabel: "More windows", anchor: more },
          );
        });
        taskbarApps.appendChild(more);
        break;
      }
      taskbarApps.appendChild(taskbarWindowButton(slot.win));
      shownWindows += 1;
    }
    for (const button of taskbarApps.querySelectorAll(".taskbar-app[data-reorder-group]")) {
      button.setAttribute("aria-keyshortcuts", "Alt+ArrowLeft Alt+ArrowRight");
    }
    // The anchor of an open tooltip may have been replaced by this render.
    if (tooltipAnchor && !tooltipAnchor.isConnected) hideTaskbarTooltip();
    updateTaskbarDensity();
    // A strip that scrolls stays where it was, and follows the focused window.
    taskbarApps.scrollTo(scrolled.left, scrolled.top);
    const focused = windows.find((win) => win.focused && !win.minimized)?.id ?? null;
    if (focused !== revealedWindow) {
      revealedWindow = focused;
      taskbarApps.querySelector(".taskbar-app.is-active")?.scrollIntoView({ block: "nearest", inline: "nearest" });
    }
  }

  function updateConnectionButton(): void {
    const state = deps.events.status;
    const label = state === "connected" ? "Live" : state === "offline" ? "Offline" : "Reconnecting";
    connectionButton.replaceChildren(iconSvg(state === "connected" ? "wifi" : "wifiOff", 18));
    connectionButton.dataset.state = state;
    connectionButton.classList.toggle("is-connected", state === "connected");
    connectionButton.classList.toggle("is-connecting", state === "connecting" || state === "reconnecting");
    connectionButton.classList.toggle("is-disconnected", state === "offline");
    connectionButton.setAttribute("aria-label", `Live connection: ${label}`);
    connectionButton.dataset.tip = `Live connection: ${label} — click for status and last update`;
    // On a phone this button shows only while the connection is down.
    scheduleTaskbarDensity();
  }

  function updateTray(): void {
    if (disposed) return;
    const user = store.get().user;
    const name = user?.displayName || user?.username || "User";
    userAvatar.textContent = name.slice(0, 1).toUpperCase();
    userName.textContent = name;
    userRole.textContent = user?.role === "admin" ? "Admin" : "User";
    userButton.setAttribute("aria-label", `Account menu for ${name}`);
    const theme = store.get().theme;
    themeButton.replaceChildren(iconSvg(theme === "dark" ? "sun" : "moon", 18));
    themeButton.setAttribute("aria-label", theme === "dark" ? "Switch to light mode" : "Switch to dark mode");
    themeButton.dataset.tip = theme === "dark" ? "Switch to light mode" : "Switch to dark mode";
    updateConnectionButton();
    setFavicon(theme);
    renderTaskbar();
  }

  // ------------------------------------------------------- clock & timers
  const pad = (value: number): string => String(value).padStart(2, "0");
  function updateClock(): void {
    const now = Date.now();
    clockTime.textContent = formatClock(now);
    const date = new Date(now);
    clockDate.textContent = `${date.toLocaleDateString(undefined, { weekday: "short" })}, ${pad(date.getDate())} ${date.toLocaleDateString(undefined, { month: "short" })}`;
    clockButton.dataset.tip = `${date.toLocaleDateString(undefined, { weekday: "long", day: "numeric", month: "long", year: "numeric" })} · ${formatClock(now)}`;
  }
  updateClock();
  const clockTimer = window.setInterval(updateClock, 1000);
  disposers.push(() => window.clearInterval(clockTimer));

  let expiryWarned = false;
  const expiryTimer = window.setInterval(() => {
    const expires = store.get().sessionExpiresAt;
    if (!expires || expiryWarned) return;
    const remaining = expires - Date.now();
    if (remaining > 0 && remaining <= SESSION_WARNING_MS) {
      expiryWarned = true;
      toast.warning("Your session expires in under 10 minutes.", {
        action: { label: "Sessions", onClick: () => openAccount("profile", "sessions") },
      });
    }
  }, 30_000);
  disposers.push(() => window.clearInterval(expiryTimer));

  // --------------------------------------------------------- realtime stream
  const realtime = getRealtime(deps.events);

  // ------------------------------------- idle sign-out (Control Panel → Security)
  // After the logout timer passes without keyboard, mouse or touch input on
  // any of this browser's RAST pages, sign out. Pages share the last input
  // time through localStorage.
  const IDLE_KEY = "rast.lastActivity";
  let idleMinutes = options.solo ? 0 : Math.max(0, me.idleLogoutMinutes ?? 0);
  let lastActivity = Date.now();
  let idleWarned = false;
  const storeActivity = (at: number): void => {
    try {
      localStorage.setItem(IDLE_KEY, String(at));
    } catch {
      /* private mode: this page counts on its own */
    }
  };
  storeActivity(lastActivity);
  const markActive = (): void => {
    const at = Date.now();
    if (at - lastActivity < 5_000) return;
    lastActivity = at;
    idleWarned = false;
    storeActivity(at);
  };
  const activityEvents = ["pointerdown", "pointermove", "keydown", "wheel", "touchstart"] as const;
  for (const name of activityEvents) document.addEventListener(name, markActive, { passive: true, capture: true });
  disposers.push(() => {
    for (const name of activityEvents) document.removeEventListener(name, markActive, { capture: true });
  });
  const onActivityElsewhere = (event: StorageEvent): void => {
    if (event.key !== IDLE_KEY || !event.newValue) return;
    const at = Number(event.newValue);
    if (at > lastActivity) {
      lastActivity = at;
      idleWarned = false;
    }
  };
  window.addEventListener("storage", onActivityElsewhere);
  disposers.push(() => window.removeEventListener("storage", onActivityElsewhere));
  const idleTimer = window.setInterval(() => {
    if (!idleMinutes || disposed) return;
    let last = lastActivity;
    try {
      last = Math.max(last, Number(localStorage.getItem(IDLE_KEY)) || 0);
    } catch {
      /* keep this page's own time */
    }
    const limit = idleMinutes * 60_000;
    const idleFor = Date.now() - last;
    if (idleFor >= limit) {
      void idleSignOut();
    } else if (!idleWarned && limit - idleFor <= 60_000) {
      idleWarned = true;
      toast.warning("You will be signed out in a minute. Move the mouse or press a key to stay signed in.");
    }
  }, 10_000);
  disposers.push(() => window.clearInterval(idleTimer));
  disposers.push(
    realtime.on<{ idleLogoutMinutes?: number }>("security.idle", (data) => {
      idleMinutes = options.solo ? 0 : Math.max(0, Number(data?.idleLogoutMinutes) || 0);
      lastActivity = Date.now();
      storeActivity(lastActivity);
    }),
  );

  async function idleSignOut(): Promise<void> {
    if (disposed || !idleMinutes) return;
    idleMinutes = 0;
    if (sessionReady) await sessionSaver.flush().catch(() => undefined);
    try {
      await deps.api.post("/api/auth/logout");
    } catch {
      /* the session may already be gone */
    }
    appearance.clear();
    applyAppearance(DEFAULT_APPEARANCE);
    dispose();
    store.patch({ user: null, csrfToken: "" });
    options.onSignedOut("You were signed out after a period without activity.");
  }
  // The account's other pages saved their windows: show them here too.
  disposers.push(
    realtime.on<Parameters<typeof accountPrefs.heard>[0]>("prefs.changed", (data) => accountPrefs.heard(data)),
    accountPrefs.on(CUSTOM_BINDINGS_KEY, () => (customBindings = loadCustomKeybindings())),
    () => accountPrefs.stop(),
  );
  const onLeaving = (): void => void accountPrefs.send(true);
  window.addEventListener("pagehide", onLeaving);
  disposers.push(() => window.removeEventListener("pagehide", onLeaving));
  if (!options.solo) {
    disposers.push(realtime.on<SessionUpdate>("desktop.session", (data) => sessionSaver.receive(data)));
    // How many pages of the account are open: when this one connects, and
    // when another one opens.
    disposers.push(
      realtime.on<{ pages?: number }>("hello", (data) => meetPages(data?.pages)),
      realtime.on<{ open?: number }>("desktop.pages", (data) => meetPages(data?.open)),
    );
    // RAST AI works in this page's own app windows (RAST host API 10).
    disposers.push(
      realtime.on<DesktopRequestEvent>("desktop.request", (data) => {
        if (disposed) return;
        void takeRequest(deps.api, requestWindow, data ?? {}, () => document.visibilityState === "hidden", requestByHand);
      }),
    );
    // Commands of the account's workspaces that wait for its word.
    const cliAsks = mountCliAsks(desktop, deps.api, (message) => toast.error(message));
    disposers.push(
      realtime.on("cli.ask", () => cliAsks.refresh()),
      realtime.onResync(() => cliAsks.refresh()),
      () => cliAsks.dispose(),
    );
  }
  disposers.push(
    realtime.onResync(() => {
      // Events may have been missed (asleep, offline): catch up.
      if (!sessionReady || disposed) return;
      void accountPrefs.refresh();
      loadSession(deps.api).then(
        (update) => sessionSaver.receive({ ...update, origin: null }),
        () => undefined,
      );
    }),
  );
  // RAST restarted while this page ran (it restarts when it is updated):
  // when it now serves a newer desktop, offer it.
  const runningBundle = runningEntryScript();
  // (An app's window on the server is alone there, and gone soon.)
  if (!options.solo) disposers.push(keepParts());
  let offeredReload = false;
  disposers.push(
    realtime.onResync(() => {
      if (offeredReload || disposed || options.solo) return;
      void servesNewVersion(runningBundle).then((changed) => {
        if (!changed || offeredReload || disposed) return;
        offeredReload = true;
        toast.info("Reload to use it. Your windows open again as they are.", {
          title: "RAST has a new version",
          persist: false,
          forcePopup: true,
          timeoutMs: 0,
          action: { label: "Reload", onClick: () => window.location.reload() },
        });
      });
    }),
  );
  let everConnected = deps.events.status === "connected";
  let warnedDisconnected = false;
  let disconnectTimer: number | undefined;
  updateConnectionButton();
  deps.events.start();
  disposers.push(
    realtime.onStatus((state) => {
      updateConnectionButton();
      if (state === "connected") {
        if (disconnectTimer !== undefined) {
          window.clearTimeout(disconnectTimer);
          disconnectTimer = undefined;
        }
        if (warnedDisconnected) {
          warnedDisconnected = false;
          toast.success("Live updates restored");
        }
        everConnected = true;
        return;
      }
      if (state !== "offline" || !everConnected || warnedDisconnected) return;
      if (disconnectTimer !== undefined) return;
      disconnectTimer = window.setTimeout(() => {
        disconnectTimer = undefined;
        if (deps.events.status === "connected") return;
        warnedDisconnected = true;
        toast.warning("Live updates are offline — reconnecting…");
      }, 6000);
    }),
  );
  disposers.push(() => {
    if (disconnectTimer !== undefined) window.clearTimeout(disconnectTimer);
  });

  // The server ends revoked/expired sessions with a dedicated event and then
  // closes the stream: show the login screen with a clear explanation.
  disposers.push(
    realtime.on<{ reason?: string }>("session.revoked", (data) => {
      if (disposed) return;
      options.onSessionRevoked?.(typeof data?.reason === "string" ? data.reason : "");
    }),
  );

  // A finished job says so once: the server puts it in the Notification
  // Center, which pops up here unless a window followed the job.

  // ------------------------------------------------------ access updates
  // Group/rule changes are pushed per affected user. We refetch the effective
  // permissions and apply them in place (launcher, taskbar, open windows).
  let accessRefreshTimer: number | undefined;
  // App installs/uninstalls reach every account: they update the desktop
  // quietly (a closed window still says why).
  const QUIET_ACCESS_REASONS = new Set(["app_installed", "app_uninstalled"]);
  let announceAccess = false;
  const refreshAccess = async (): Promise<void> => {
    const announce = announceAccess;
    announceAccess = false;
    try {
      const fresh = await deps.api.get<MeResponse>("/api/auth/me");
      if (disposed) return;
      deps.api.setCsrfToken(fresh.csrfToken);
      store.patch({
        user: fresh.user,
        features: fresh.features,
        permissions: fresh.permissions ?? null,
        csrfToken: fresh.csrfToken,
        sessionExpiresAt: fresh.sessionExpiresAt,
      });
      if (announce) toast.info("Your access was updated");
    } catch (error) {
      console.warn("could not refresh effective access", error);
    }
  };
  disposers.push(
    realtime.on<{ reason?: string; userId?: number; changedBy?: string }>("access.changed", (data) => {
      if (disposed) return;
      if (!QUIET_ACCESS_REASONS.has(data?.reason ?? "")) announceAccess = true;
      if (accessRefreshTimer !== undefined) window.clearTimeout(accessRefreshTimer);
      accessRefreshTimer = window.setTimeout(() => {
        accessRefreshTimer = undefined;
        void refreshAccess();
        // Package apps given or taken away show or go at once.
        void refreshPackageApps();
      }, 250);
    }),
  );
  // This account changed elsewhere (its name in another window or device,
  // its quota or role by an administrator): the taskbar, Start and every
  // window reading the store follow quietly.
  disposers.push(
    realtime.on<{ userId?: number; event?: string }>("user.changed", (data) => {
      if (disposed || data?.event === "signed_in" || data?.event === "locked") return;
      if (data?.userId !== store.get().user?.id) return;
      if (accessRefreshTimer !== undefined) window.clearTimeout(accessRefreshTimer);
      accessRefreshTimer = window.setTimeout(() => {
        accessRefreshTimer = undefined;
        void refreshAccess();
        // A new role opens or closes administrators' package apps.
        void refreshPackageApps();
      }, 250);
    }),
  );
  disposers.push(() => {
    if (accessRefreshTimer !== undefined) window.clearTimeout(accessRefreshTimer);
  });

  // ------------------------------------------------------ global bindings
  const onPointerDown = (event: PointerEvent): void => {
    if (!panel) return;
    const targetEl = event.target as HTMLElement;
    if (panel.contains(targetEl)) return;
    if (targetEl.closest("[data-panel-trigger]")) return;
    closePanel();
  };
  document.addEventListener("pointerdown", onPointerDown, true);
  disposers.push(() => document.removeEventListener("pointerdown", onPointerDown, true));

  const isInOverlay = (target: EventTarget | null): boolean => {
    const el = target as HTMLElement | null;
    if (!el) return Boolean(panel);
    return Boolean(panel || el.closest(".menu-panel, .context-menu, .modal-backdrop, .snap-flyout"));
  };

  // Smart Show Desktop toggle (Win+D / Alt+D):
  // remembers the visible windows and restores them on the next toggle.
  let desktopRestoreIds: string[] = [];
  let desktopRestoreFocus: string | null = null;
  function toggleShowDesktop(): void {
    const all = wm.list();
    if (all.length === 0) return;
    const visible = all.filter((w) => !w.minimized);
    if (visible.length > 0) {
      desktopRestoreIds = visible.map((w) => w.id);
      desktopRestoreFocus = wm.focusedWindowId();
      wm.minimizeAll();
      return;
    }
    const existing = new Set(all.map((w) => w.id));
    const toRestore = desktopRestoreIds.filter((id) => existing.has(id));
    const ids = toRestore.length > 0 ? toRestore : all.map((w) => w.id);
    for (const id of ids) wm.activate(id);
    if (desktopRestoreFocus && existing.has(desktopRestoreFocus)) {
      wm.activate(desktopRestoreFocus);
    }
    desktopRestoreIds = [];
    desktopRestoreFocus = null;
  }

  const switcher = createWindowSwitcher({
    host: desktop,
    wm,
    onShowDesktop: () => toggleShowDesktop(),
    onOpenStart: () => toggleStartPanel(startButton),
  });
  disposers.push(() => switcher.destroy());

  const commandPalette = createCommandPalette({
    host: desktop,
    wm,
    visibleApps,
    openApp: (appId, params) => openApp(appId, params),
    isAdmin: () => store.isAdmin(),
    actions: {
      showDesktop: () => toggleShowDesktop(),
      openTaskView: () => switcher.toggleTaskView(true),
      toggleFullscreen: () => switchFullscreen(),
      isFullscreen: () => isFullscreen(),
      fullscreenSupported: () => fullscreenSupported(),
      toggleTheme: () => themeButton.click(),
      showShortcuts: () => showShortcuts(),
      showPersonalize: () => showPersonalize(),
      showDisplay: () => openDisplaySettings(),
      showAbout: () => showAbout(),
    },
  });
  disposers.push(() => commandPalette.destroy());

  function runDesktopAction(action: DesktopShortcutAction): void {
    switch (action.kind) {
      case "command-palette":
        closePanel();
        if (switcher.isOpen()) switcher.close(false);
        commandPalette.toggle();
        return;
      case "switch-next":
        closePanel();
        switcher.step(1, action.holdKey);
        return;
      case "switch-prev":
        closePanel();
        switcher.step(-1, action.holdKey);
        return;
      case "task-view":
        closePanel();
        switcher.toggleTaskView();
        return;
      case "show-desktop":
        closePanel();
        if (switcher.isOpen()) switcher.close(false);
        toggleShowDesktop();
        return;
      case "start-menu":
        if (switcher.isOpen()) switcher.close(false);
        toggleStartPanel(startButton);
        return;
      case "close-window": {
        const id = wm.focusedWindowId();
        if (id) wm.close(id);
        return;
      }
      case "minimize-window": {
        const id = wm.focusedWindowId();
        if (id) wm.minimize(id);
        return;
      }
      case "toggle-maximize": {
        const id = wm.focusedWindowId();
        if (id) wm.toggleMaximize(id);
        return;
      }
      case "snap-left": {
        const id = wm.focusedWindowId();
        if (id) wm.snapTo(id, { x: 0, y: 0, w: 0.5, h: 1 }, { layout: "halves" });
        return;
      }
      case "snap-right": {
        const id = wm.focusedWindowId();
        if (id) wm.snapTo(id, { x: 0.5, y: 0, w: 0.5, h: 1 }, { layout: "halves" });
        return;
      }
      case "snap-up": {
        const id = wm.focusedWindowId();
        if (!id) return;
        const win = wm.list().find((w) => w.id === id);
        if (win && !win.maximized) wm.toggleMaximize(id);
        return;
      }
      case "snap-down": {
        const id = wm.focusedWindowId();
        if (!id) return;
        if (!wm.restoreFloating(id)) wm.minimize(id);
        return;
      }
      case "snap-top-left": {
        const id = wm.focusedWindowId();
        if (id) wm.snapTo(id, { x: 0, y: 0, w: 0.5, h: 0.5 }, { layout: "quarters" });
        return;
      }
      case "snap-top-right": {
        const id = wm.focusedWindowId();
        if (id) wm.snapTo(id, { x: 0.5, y: 0, w: 0.5, h: 0.5 }, { layout: "quarters" });
        return;
      }
      case "snap-bottom-left": {
        const id = wm.focusedWindowId();
        if (id) wm.snapTo(id, { x: 0, y: 0.5, w: 0.5, h: 0.5 }, { layout: "quarters" });
        return;
      }
      case "snap-bottom-right": {
        const id = wm.focusedWindowId();
        if (id) wm.snapTo(id, { x: 0.5, y: 0.5, w: 0.5, h: 0.5 }, { layout: "quarters" });
        return;
      }
      case "taskbar-slot": {
        const buttons = taskbarApps.querySelectorAll<HTMLButtonElement>(".taskbar-app");
        buttons[action.index]?.click();
        return;
      }
    }
  }

  if (fullscreenSupported()) {
    disposers.push(
      onFullscreenChange(() => {
        if (isFullscreen()) void lockFullscreenKeys();
        else unlockFullscreenKeys();
      }),
    );
  }

  let altConsumed = false;

  const onKeyDown = (event: KeyboardEvent): void => {
    if (dialogOpen()) return;
    if (commandPalette.isOpen()) {
      if (event.key === "Escape") {
        event.preventDefault();
        commandPalette.close();
      }
      return;
    }
    if (switcher.handleKeyDown(event)) return;
    if (event.key === "Escape") {
      if (panel) {
        closePanel();
        event.preventDefault();
      }
      return;
    }
    // Desktop-level Ctrl+K opens Command Palette when not inside an input, terminal, or app that owns Ctrl+K (e.g. RAST DB Studio).
    if (
      (event.ctrlKey || event.metaKey) &&
      !event.altKey &&
      !event.shiftKey &&
      (event.code === "KeyK" || event.key.toLowerCase() === "k") &&
      !isTextField(event.target) &&
      !isInOverlay(event.target) &&
      !isInTerminal(event.target) &&
      !(event.target instanceof Element && event.target.closest(".rdb"))
    ) {
      event.preventDefault();
      event.stopPropagation();
      runDesktopAction({ kind: "command-palette" });
      return;
    }
    if ((event.ctrlKey || event.metaKey) && event.code === "Space") {
      event.preventDefault();
      if (switcher.isOpen()) switcher.close(false);
      toggleStartPanel(startButton);
      return;
    }
    if (isFullscreenShortcut(event, platform) && fullscreenSupported()) {
      event.preventDefault();
      switchFullscreen();
      return;
    }
    const action = matchDesktopShortcut(
      event,
      platform,
      {
        editable: isTextField(event.target),
        inOverlay: isInOverlay(event.target),
        switcherOpen: switcher.isOpen(),
        inTerminal: isInTerminal(event.target),
      },
      customBindings,
    );
    if (action) {
      if (event.altKey) altConsumed = true;
      event.preventDefault();
      event.stopPropagation();
      runDesktopAction(action);
      return;
    }
    if (isTextField(event.target)) return;
    if (event.key === "?" || ((event.ctrlKey || event.metaKey) && event.key === "/")) {
      event.preventDefault();
      showShortcuts();
    }
  };

  const onKeyUp = (event: KeyboardEvent): void => {
    if (switcher.handleKeyUp(event)) {
      if (event.key === "Alt") altConsumed = false;
      return;
    }
    // Prevent Windows Chrome/Edge from focusing the browser menu bar after an Alt+* desktop shortcut.
    if (event.key === "Alt" && altConsumed) {
      altConsumed = false;
      event.preventDefault();
    }
  };

  disposers.push(followKeys(window, onKeyDown, () => switcher.isOpen() || commandPalette.isOpen() || panel !== null));
  window.addEventListener("keyup", onKeyUp, true);
  disposers.push(() => window.removeEventListener("keyup", onKeyUp, true));
  disposers.push(bridgeSameOriginIframes(windowsLayer, { onKeyDown, onKeyUp }));
  // Another window came forward from another device while somebody paused
  // here: what they type next goes on in their window, which comes forward.
  windowsLayer.addEventListener(
    "keydown",
    (event) => {
      if (event.ctrlKey || event.altKey || event.metaKey || !isTextField(event.target)) return;
      const id = wm.windowOf(event.target as Element);
      if (id && id !== wm.focusedWindowId()) wm.focus(id);
    },
    true,
  );
  // Tap ⌘ Cmd (Mac) / the Windows key: open or close the start menu.
  disposers.push(
    watchOsKeyTap(() => {
      if (dialogOpen()) return;
      toggleStartPanel(startButton);
    }),
  );

  /** Move the taskbar to another screen edge now and save it to the account. */
  function setTaskbarPosition(position: TaskbarPosition): void {
    if (!appearance.isKnown || taskbarEdge() === position) return;
    document.documentElement.dataset.taskbar = position;
    renderTaskbar();
    appearanceSync.markLocalSave();
    void appearance
      .save({ taskbarPosition: position })
      .then(() => appearanceSync.markLocalSave())
      .catch((error) => {
        if (disposed || isStaleAppearanceError(error)) return;
        document.documentElement.dataset.taskbar = appearance.value.taskbarPosition;
        renderTaskbar();
        toast.error(`Could not move the taskbar: ${errorMessage(error)}`);
      });
  }

  const onTaskbarContext = (event: MouseEvent): void => {
    const targetEl = event.target as HTMLElement;
    if (targetEl.closest(".taskbar-app, .taskbar-start, .tray-button, .tray-clock, .user-chip")) return;
    event.preventDefault();
    contextMenu(
      event.clientX,
      event.clientY,
      [
        { label: "Open start menu", icon: "logo", shortcut: startMenuHint().short, onClick: () => toggleStartPanel(startButton) },
        { label: "Command Palette", icon: "search", shortcut: "Ctrl+Shift+P", onClick: () => commandPalette.open() },
        { label: "Task View", icon: "sessions", shortcut: "Ctrl+Alt+Tab", onClick: () => switcher.toggleTaskView(true) },
      { label: "Show desktop", icon: "monitor", shortcut: "Alt+D", onClick: () => toggleShowDesktop(), disabled: wm.list().length === 0 },
        ...fullscreenMenuItem(),
        "separator",
        ...TASKBAR_POSITIONS.map((position) => ({
          label: `Taskbar on ${position.label.toLowerCase()}`,
          checked: taskbarEdge() === position.id,
          disabled: !appearance.isKnown,
          onClick: () => setTaskbarPosition(position.id),
        })),
        "separator",
        { label: "Keyboard shortcuts", icon: "grid", onClick: () => showShortcuts() },
        { label: "About RAST", icon: "info", onClick: () => showAbout() },
      ],
      { ariaLabel: "Taskbar menu" },
    );
  };
  taskbar.addEventListener("contextmenu", onTaskbarContext);

  // The edge can change from a preview (Appearance, Personalize) as well as a
  // save: lay the buttons out again for a row or a column.
  let shownEdge = taskbarEdge();
  const edgeObserver = new MutationObserver(() => {
    const edge = taskbarEdge();
    if (edge === shownEdge) return;
    shownEdge = edge;
    hideTaskbarTooltip();
    renderTaskbar();
  });
  edgeObserver.observe(document.documentElement, { attributes: true, attributeFilter: ["data-taskbar"] });
  disposers.push(() => edgeObserver.disconnect());

  // Apps dragged from the Applications folder (or a desktop icon) pin here.
  const carriesApp = (event: DragEvent): boolean => Boolean(event.dataTransfer?.types.includes(APP_DRAG_TYPE));
  // Files held over a window's button bring that window to the front.
  let heldOver: { id: string; timer: number } | null = null;
  const holdOver = (id: string | null): void => {
    if (heldOver?.id === id) return;
    if (heldOver) window.clearTimeout(heldOver.timer);
    heldOver = id ? { id, timer: window.setTimeout(() => wm.reveal(id), TASKBAR_HOLD_MS) } : null;
  };
  taskbar.addEventListener("dragover", (event) => {
    const button = event.target instanceof Element ? event.target.closest<HTMLElement>("[data-win]") : null;
    holdOver(activeFileDrag() || hasDragType(event, FILES_DRAG_TYPE) || hasDragType(event, "Files") ? (button?.dataset.win ?? null) : null);
    if (!carriesApp(event)) return;
    event.preventDefault();
    if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
    taskbar.classList.add("is-drop-target");
  });
  taskbar.addEventListener("dragleave", (event) => {
    if (event.relatedTarget instanceof Node && taskbar.contains(event.relatedTarget)) return;
    taskbar.classList.remove("is-drop-target");
    holdOver(null);
  });
  taskbar.addEventListener("drop", (event) => {
    if (!carriesApp(event)) return;
    event.preventDefault();
    taskbar.classList.remove("is-drop-target");
    const appId = event.dataTransfer?.getData(APP_DRAG_TYPE) ?? "";
    if (!appId || !findApp(appId)) return;
    // Pinned where it was dropped among the pins (else after them).
    const vertical = isVerticalTaskbar();
    const shownPins = reorderEntries("pinned", vertical);
    const point = vertical ? event.clientY : event.clientX;
    const before = shownPins[dropIndex(shownPins.map((entry) => (entry.start + entry.end) / 2), point)];
    const index = before ? pinned.indexOf(before.key) : undefined;
    pinApp(appId, index === -1 ? undefined : index);
  });
  const clearTaskbarDrop = (): void => {
    taskbar.classList.remove("is-drop-target");
    holdOver(null);
  };
  document.addEventListener("dragend", clearTaskbarDrop);
  disposers.push(() => document.removeEventListener("dragend", clearTaskbarDrop));

  // ------------------------------------------------------ store reactivity
  // Permission changes are applied in place: rebuild launcher/taskbar, close
  // windows that lost access and keep every other window exactly where it is.
  let accessSignature = permissionsSignature(store.get().permissions, store.isAdmin());

  function enforceEffectiveAccess(): void {
    if (disposed) return;
    const signature = permissionsSignature(store.get().permissions, store.isAdmin());
    if (signature === accessSignature) return;
    accessSignature = signature;
    closePanel();
    desktopIcons.refresh();
    desktopFiles.reload();
    void turnAppsIntoShortcuts();
    for (const win of wm.list()) {
      if (isAppAllowed(win.appId, store.get().permissions, store.isAdmin())) continue;
      const app = findApp(win.appId);
      wm.close(win.id);
      if (!isAppInstalled(win.appId, store.get().permissions)) {
        toast.warning(`${app?.name ?? "The application"} was uninstalled — its window has been closed.`);
      } else {
        toast.warning(`${app?.name ?? "Application"} access was revoked — the window has been closed.`);
      }
    }
    renderTaskbar();
    widgets.permissionsChanged();
  }

  disposers.push(
    store.subscribe(() => {
      enforceEffectiveAccess();
      updateTray();
    }),
  );
  updateTray();

  // Package Center apps installed, updated or removed: the launcher, the
  // taskbar and open windows follow (a removed app's windows close).
  let packagesTimer: number | undefined;
  async function refreshPackageApps(): Promise<void> {
    const windows = await fetchPackageWindows(deps.api);
    if (disposed) return;
    const before = new Map(windows.map((w) => [w.appId, findApp(w.appId)?.packageVersion]));
    if (!setPackageApps(windows.map(packageAppDefinition))) return;
    enforceEffectiveAccess();
    for (const w of windows) {
      const was = before.get(w.appId);
      if (was && was !== w.version) reopenWindows(w.appId);
    }
  }

  /**
   * An app's package changed version (updated in App Center or from the app
   * itself): its open windows open again on the new version, where they
   * were and with what they kept (parameters, scroll, typed text, dialogs).
   */
  function reopenWindows(appId: string): void {
    for (const info of wm.list()) {
      if (info.appId !== appId) continue;
      const entry = captureWindow(info.id, appId);
      if (!entry) continue;
      wm.close(info.id);
      openApp(appId, entry.params, { key: entry.key, placement: placementOf(entry), view: entry.view, dialogs: entry.dialogs });
      if (info.focused) {
        const fresh = wm.findWindow(appId);
        if (fresh) wm.focus(fresh.id);
      }
    }
  }
  const refreshPackagesSoon = (): void => {
    if (packagesTimer !== undefined) window.clearTimeout(packagesTimer);
    packagesTimer = window.setTimeout(() => {
      packagesTimer = undefined;
      void refreshPackageApps();
    }, 400);
  };
  disposers.push(
    realtime.on("package.changed", refreshPackagesSoon),
    // An app's web addresses were chosen: RAST Browser is ready for links.
    realtime.on("app.site", refreshPackagesSoon),
    () => {
      if (packagesTimer !== undefined) window.clearTimeout(packagesTimer);
    },
  );

  // --------------------------------------------------- session-expiry flow
  const runForcedTwoFactor = () => {
    if (disposed) return;
    forceTwoFactorSetup(deps, toast, {
      onDone: () => {
        window.location.reload();
      },
      onSignOut: () => {
        void deps.api
          .post("/api/auth/logout")
          .catch(() => {})
          .finally(() => {
            options.onSignedOut("You signed out.");
          });
      },
    });
  };

  if (me.user.mustChangePassword) {
    window.setTimeout(() => {
      if (disposed) return;
      forcePasswordChange(deps, toast, {
        onDone: () => {
          if (me.mustSetupTwoFactor) runForcedTwoFactor();
        },
      });
    }, 420);
  } else if (me.mustSetupTwoFactor) {
    window.setTimeout(runForcedTwoFactor, 420);
  }

  // Admin-only settings enrichment (site name shown in title/taskbar).
  if (isAdmin) {
    void deps.api
      .get<Settings>("/api/settings")
      .then((settings) => {
        if (disposed) return;
        if (settings.siteName && settings.siteName !== store.get().siteName) {
          store.patch({ siteName: settings.siteName });
        }
        if (settings.loginMessage) {
          toast.info(`Server notice: ${settings.loginMessage}`, { timeoutMs: 8000 });
        }
      })
      .catch(() => undefined);
  }

  // ------------------------------------------- reopen the account's windows
  // After an expired session, the windows of this page (newer than the last
  // save); otherwise the session saved on the server.
  const inMemory = options.restore && options.restore.userId === me.user.id ? options.restore : null;
  if (options.solo) startSolo(options.solo);
  else void startSession(inMemory);

  renderTaskbar();
  updateTray();

  // Tiny debug handle used by integration checks and troubleshooting.
  (window as unknown as { rast?: unknown }).rast = { store, wm, api: deps.api, openApp, toast };

  function snapshot(): SessionSnapshot {
    // Signing in again after the session was lost: the windows come back,
    // a "Sign out?" that was open does not.
    const session = captureSession();
    delete session.dialogs;
    return { userId: me.user.id, session, version: sessionSaver.version };
  }

  function dispose(): void {
    if (disposed) return;
    disposed = true;
    // Closing the desktop closes its windows; the saved session keeps them.
    sessionSaver.stop();
    closePanel();
    for (const disposer of disposers.splice(0)) {
      try {
        disposer();
      } catch {
        /* ignore */
      }
    }
    toast.clear();
    desktop.remove();
  }

  /** What is not at the server yet goes there; waits a little, never for long. */
  async function flush(): Promise<void> {
    if (!sessionReady) return;
    const saved = sessionSaver.flush().catch(() => undefined);
    await Promise.race([saved, new Promise((done) => setTimeout(done, 3000))]);
  }

  return { snapshot, flush, dispose };
}
