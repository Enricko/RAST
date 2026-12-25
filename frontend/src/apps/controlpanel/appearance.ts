// Control Panel → Appearance: one editor shared with the Personalize dialog.
//
// Every change shows at once across the whole UI (CSS variables + data-accent
// on the document root, so open windows/dialogs update without remounting) and
// is saved to the account on its own a moment later. There is no Save or
// Discard button; leaving the tab saves whatever is still waiting.

import {
  applyAppearance,
  beginAppearancePreview,
  endAppearancePreview,
  getAppearanceService,
  getAppearanceSync,
  isStaleAppearanceError,
  normalizeAppearance,
  resolveTheme,
  type Appearance,
  type ThemeSetting,
} from "../../core/appearance";
import {
  createAppearanceAutoSave,
  createAppearanceEditor,
  validateAppearanceDraft,
} from "../../core/appearance-editor";
import { h } from "../../core/dom";
import { iconSvg } from "../../core/icons";
import { confirmDialog, errorMessage, pickUploads } from "../../core/ui";
import type { TabRenderContext } from "./common";
import { hint } from "./panel";

function setRootTheme(theme: ThemeSetting): void {
  const resolved = resolveTheme(theme);
  document.documentElement.dataset.theme = resolved;
  document.documentElement.style.colorScheme = resolved;
}

const INTRO_TEXT =
  "Choose how your desktop looks. Theme, accent and wallpaper are stored with your account, so they follow you to any browser. Changes apply and save automatically.";

export async function renderAppearanceTab(tab: TabRenderContext): Promise<() => void> {
  let cleanup: () => void = () => {};
  let disposed = false;
  const mount = async (): Promise<void> => {
    cleanup();
    cleanup = () => {};
    const next = await mountAppearance(tab, () => {
      if (!disposed) void mount();
    });
    if (disposed) next();
    else cleanup = next;
  };
  await mount();
  return () => {
    disposed = true;
    cleanup();
  };
}

/** Shown instead of the editor while the account's appearance is unknown. */
function renderLoadError(tab: TabRenderContext, error: unknown, retry: () => void): () => void {
  const retryButton = h(
    "button",
    { class: "btn btn-primary", type: "button", onClick: () => {
      retryButton.disabled = true;
      retry();
    } },
    iconSvg("refresh", 15),
    "Retry",
  );
  tab.host.replaceChildren(
    h("div", { class: "syn-page" }, h("div", { class: "syn-body" }, hint(INTRO_TEXT),
    h(
      "div",
      { class: "banner banner-error", role: "alert" },
      h("span", { class: "banner-icon" }, iconSvg("warning", 16)),
      h(
        "div",
        { class: "banner-body" },
        h("div", { class: "banner-title" }, "Your saved appearance could not be loaded"),
        h(
          "div",
          { class: "banner-message" },
          `${errorMessage(error)}. Nothing was changed: your theme, accent and wallpaper are still saved with your account.`,
        ),
        h("div", { class: "row wrap" }, retryButton),
      ),
    ),
    )),
  );
  return () => {};
}

async function mountAppearance(tab: TabRenderContext, retry: () => void): Promise<() => void> {
  const { ctx, host, actions } = tab;
  actions.replaceChildren();

  const service = getAppearanceService(ctx.api);
  const sync = getAppearanceSync(ctx.api, ctx.events);
  const userId = ctx.store.get().user?.id ?? 0;

  // Refresh from the server so another device's last save is reflected.
  try {
    await service.load(userId);
  } catch (error) {
    if (isStaleAppearanceError(error)) return () => {};
  }
  // Never seed the editor with defaults: saving them would replace the
  // account's real settings.
  if (!service.isKnown) return renderLoadError(tab, service.lastError, retry);
  // "Loading…" stays until there is something to show.
  host.replaceChildren();
  if (service.status === "cached") {
    ctx.toast.warning(`Showing the copy saved in this browser: ${errorMessage(service.lastError)}`);
  }

  // While a change is waiting to be saved, this page owns the document's look
  // (the desktop would otherwise repaint the saved one over it).
  let previewing = false;
  const enterPreview = (): void => {
    if (previewing) return;
    beginAppearancePreview();
    previewing = true;
  };
  const exitPreview = (): void => {
    if (!previewing) return;
    endAppearancePreview();
    previewing = false;
  };
  const applySaved = (): Appearance => {
    exitPreview();
    const saved = normalizeAppearance(service.value);
    applyAppearance(saved);
    if (service.isKnown) ctx.store.setThemePreference(saved.theme);
    return saved;
  };

  const resetButton = h(
    "button",
    { class: "btn", type: "button" },
    iconSvg("wallpaper", 15),
    "Reset to default",
  );
  let resetting = false;
  let autosave: ReturnType<typeof createAppearanceAutoSave> | null = null;
  const isSaving = (): boolean => autosave?.state === "saving";

  const editor = createAppearanceEditor({
    service,
    toast: ctx.toast,
    showTheme: true,
    showAccents: true,
    onLocalMutation: () => sync.markLocalSave(),
    chooseFiles: (wanted) => pickUploads(ctx, wanted),
    dialogs: { dialog: (name, params) => ctx.dialog(name, params), onDialog: (name, reopen) => ctx.onDialog(name, reopen) },
    onChange: (draft) => {
      if (editor.isDirty()) enterPreview();
      applyAppearance(draft);
      setRootTheme(draft.theme);
      autosave?.schedule();
    },
  });
  autosave = createAppearanceAutoSave({
    isDirty: () => editor.isDirty(),
    validate: () => validateAppearanceDraft(editor.getDraft()),
    save: () => {
      sync.markLocalSave();
      return editor.save();
    },
    showSaved: () => editor.discard(),
    onSaved: (_saved, idle) => {
      sync.markLocalSave();
      if (idle && !editor.isDirty()) applySaved();
    },
    onBackgroundError: (error) => {
      applySaved();
      ctx.toast.error(`Your last appearance change was not saved: ${errorMessage(error)}`);
    },
    onStateChange: (state) => {
      resetButton.disabled = resetting || state === "saving";
    },
    leading: [h("div", { class: "appearance-actions-leading" }, resetButton)],
  });

  const askReset = async (): Promise<void> => {
    const ok = await confirmDialog({
      title: "Reset appearance",
      message:
        "Restore the default wallpaper, fit, position and overlay? Your theme, accent and taskbar position are kept.",
      confirmLabel: "Reset wallpaper",
      session: ctx.dialog("appearance-reset"),
    });
    if (!ok || isSaving()) return;
    resetting = true;
    resetButton.disabled = true;
    autosave?.cancel();
    try {
      const reset = await editor.reset();
      sync.markLocalSave();
      exitPreview();
      applyAppearance(reset);
      ctx.store.setThemePreference(reset.theme);
      autosave?.schedule();
      ctx.toast.success("Wallpaper reset to default");
    } catch (error) {
      ctx.toast.error(errorMessage(error));
      autosave?.schedule();
    } finally {
      resetting = false;
      resetButton.disabled = isSaving();
    }
  };
  resetButton.addEventListener("click", () => {
    if (!resetButton.disabled) void askReset();
  });
  // The confirmation opens again (a reload, another device) unless a save runs.
  const stopDialog = ctx.onDialog("appearance-reset", () => {
    if (!resetButton.disabled) void askReset();
  });

  // --------------------------------------------------------- cross-session sync
  // Another session saved while a change here was still waiting: take theirs
  // as the new base (the editor keeps the waiting change on top of it) and
  // let the automatic save go ahead. The newest change wins.
  const unsubscribeConflict = sync.onConflict((external) => {
    service.adopt(external);
    autosave?.schedule();
  });
  const unsubscribeAdopt = sync.onAdopt(() => {
    if (!editor.isDirty()) applySaved();
  });
  const unsubscribeDirty = sync.registerDirtySource(() => editor.isDirty());

  // ------------------------------------------------------------------- layout
  const intro = hint(INTRO_TEXT);

  const saveHost = autosave.el;
  saveHost.classList.add("appearance-save-bar");
  editor.el.classList.add("syn-appearance");
  host.append(h("div", { class: "syn-page" }, h("div", { class: "syn-body" }, intro, saveHost, editor.el)));

  const cleanup = (): void => {
    stopDialog();
    unsubscribeConflict();
    unsubscribeAdopt();
    unsubscribeDirty();
    const waiting = autosave?.hasUnsaved() && autosave.state !== "error" && autosave.state !== "invalid";
    // A change that is still waiting is saved, not thrown away; the desktop
    // shows it once the save lands (or the saved look if it fails).
    autosave?.dispose();
    editor.dispose();
    if (waiting) exitPreview();
    else applySaved();
  };
  return cleanup;
}
